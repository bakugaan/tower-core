//! tower-files: content-addressed file store + thumbnails.
//! Originals: `<root>/files/<aa>/<sha>.<ext>`; thumbnails: `<root>/thumbs/<sha>_<w>.jpg` (w = 160, 640).

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const THUMB_SIZES: [u32; 2] = [160, 640];

#[derive(Clone)]
pub struct Store {
    pub root: PathBuf,
}

pub struct Stored {
    pub id: i64,
    pub sha: String,
    pub ext: String,
    pub new: bool,
}

pub fn sniff(bytes: &[u8]) -> (&'static str, &'static str) {
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => ("jpg", "image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => ("png", "image/png"),
        [b'G', b'I', b'F', b'8', ..] => ("gif", "image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ("webp", "image/webp"),
        [b'%', b'P', b'D', b'F', ..] => ("pdf", "application/pdf"),
        _ if bytes.len() > 12 && &bytes[4..8] == b"ftyp" && (&bytes[8..12] == b"heic" || &bytes[8..12] == b"heix" || &bytes[8..12] == b"mif1") => {
            ("heic", "image/heic")
        }
        _ => ("bin", "application/octet-stream"),
    }
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Store { root: root.into() }
    }

    pub fn original_path(&self, sha: &str, ext: &str) -> PathBuf {
        self.root.join("files").join(&sha[..2]).join(format!("{sha}.{ext}"))
    }

    pub fn thumb_path(&self, sha: &str, w: u32) -> PathBuf {
        self.root.join("thumbs").join(format!("{sha}_{w}.jpg"))
    }

    /// Store bytes (dedup by hash), write thumbnails, register in `files`.
    /// HEIC and camera RAW are stored as JPEG (see `normalize`); empty files are refused.
    pub fn put(&self, c: &Connection, bytes: &[u8], orig_name: Option<&str>, source_key: Option<&str>) -> Result<Stored> {
        anyhow::ensure!(!bytes.is_empty(), "empty file (0 bytes)");
        let converted = normalize(bytes)?;
        let bytes = converted.as_deref().unwrap_or(bytes);
        let sha = hex::encode(Sha256::digest(bytes));
        if let Some((id, ext)) = c
            .query_row("SELECT id, ext FROM files WHERE sha256 = ?", [&sha], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .optional()?
        {
            return Ok(Stored { id, sha, ext, new: false });
        }
        let (ext, mime) = sniff(bytes);
        let path = self.original_path(&sha, ext);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
        let (w, h) = self.make_thumbs(&sha, bytes).unwrap_or((None, None));
        c.execute(
            "INSERT INTO files (sha256, ext, mime, bytes, width, height, orig_name, source_url_key, created_at) VALUES (?,?,?,?,?,?,?,?,?)",
            params![sha, ext, mime, bytes.len() as i64, w, h, orig_name, source_key, tower_core::now()],
        )?;
        Ok(Stored { id: c.last_insert_rowid(), sha, ext: ext.to_string(), new: true })
    }

    /// Store a document (dedup by hash). Camera pictures normalize like in `put` — HEIC and camera RAW with an
    /// embedded JPEG preview become JPEG, so they get thumbnails and can be covers (ADR 0040); real documents
    /// (PDF, Office, plain TIFF scans, …) keep their bytes. The extension comes from the content when
    /// recognised, else from the file name (docx, xlsx, txt, …). Images get thumbnails.
    pub fn put_document(&self, c: &Connection, bytes: &[u8], orig_name: Option<&str>) -> Result<Stored> {
        anyhow::ensure!(!bytes.is_empty(), "empty file (0 bytes)");
        let converted = normalize_camera(bytes)?;
        let bytes = converted.as_deref().unwrap_or(bytes);
        let sha = hex::encode(Sha256::digest(bytes));
        if let Some((id, ext)) = c
            .query_row("SELECT id, ext FROM files WHERE sha256 = ?", [&sha], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .optional()?
        {
            return Ok(Stored { id, sha, ext, new: false });
        }
        let sniffed = sniff(bytes).0;
        let ext = if sniffed != "bin" {
            sniffed.to_string()
        } else {
            orig_name
                .and_then(|n| n.rsplit_once('.'))
                .map(|(_, e)| e.to_ascii_lowercase())
                .filter(|e| !e.is_empty() && e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
                .unwrap_or_else(|| "bin".into())
        };
        let path = self.original_path(&sha, &ext);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
        let (w, h) = match ext.as_str() {
            "jpg" | "png" | "gif" | "webp" => self.make_thumbs(&sha, bytes).unwrap_or((None, None)),
            // SketchUp: the embedded preview picture becomes the thumbnail (ADR 0013 §5); width/height = the preview's
            "skp" => skp_preview(bytes).and_then(|p| self.make_thumbs(&sha, p).ok()).unwrap_or((None, None)),
            _ => (None, None),
        };
        c.execute(
            "INSERT INTO files (sha256, ext, mime, bytes, width, height, orig_name, source_url_key, created_at) VALUES (?,?,?,?,?,?,?,?,?)",
            params![sha, ext, mime_for(&ext), bytes.len() as i64, w, h, orig_name, Option::<&str>::None, tower_core::now()],
        )?;
        Ok(Stored { id: c.last_insert_rowid(), sha, ext, new: true })
    }

    /// Decode + downscale. Returns original dimensions. Non-images (PDF, HEIC) get no thumbnail.
    pub fn make_thumbs(&self, sha: &str, bytes: &[u8]) -> Result<(Option<i64>, Option<i64>)> {
        // apply the EXIF orientation (phone photos are stored sideways + a rotate flag; thumbnails
        // carry no EXIF, so without this they showed rotated — 2026-11-01, e.g. AD-1310)
        use image::ImageDecoder;
        let mut dec = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
        let orient = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut img = image::DynamicImage::from_decoder(dec)?;
        img.apply_orientation(orient);
        let (w, h) = (img.width(), img.height());
        std::fs::create_dir_all(self.root.join("thumbs"))?;
        for size in THUMB_SIZES {
            let t = if w > size || h > size { img.thumbnail(size, size) } else { img.clone() };
            let rgb = t.to_rgb8();
            let mut out = std::io::BufWriter::new(std::fs::File::create(self.thumb_path(sha, size))?);
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82);
            rgb.write_with_encoder(enc)?;
        }
        Ok((Some(w as i64), Some(h as i64)))
    }

    /// Path to serve for "<sha>.<ext>" at the requested size (0 = original). Falls back to the original.
    pub fn resolve(&self, name: &str, size: u32) -> Option<(PathBuf, &'static str)> {
        let (sha, ext) = name.split_once('.')?;
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        if size > 0 {
            let s = THUMB_SIZES.iter().copied().find(|s| *s >= size).unwrap_or(640);
            let p = self.thumb_path(sha, s);
            if p.exists() {
                return Some((p, "image/jpeg"));
            }
        }
        let p = self.original_path(sha, ext);
        p.exists().then_some((p, mime_for(ext)))
    }
}

/// Content type for a stored extension. Script-capable types (html, svg, xml) stay octet-stream on purpose.
/// Types a browser shows itself (served `inline`; the UI's document viewer shows them, the rest goes to the system
/// program or downloads). The ONE rule for both — the UI reads it as `inline` on each document.
pub fn shows_inline(mime: &str) -> bool {
    mime == "application/pdf" || ["image/", "text/", "video/", "audio/"].iter().any(|p| mime.starts_with(p))
}

pub fn mime_for(ext: &str) -> &'static str {
    match ext {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "rtf" => "application/rtf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "zip" => "application/zip",
        "eml" => "message/rfc822",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

/// Edge of a door icon (`icon_png`): square, sharp on a 2× screen at the largest door surface (64 px CSS).
pub const ICON_SIZE: u32 = 128;

/// A door icon from an uploaded picture (PNG, JPEG, GIF, WebP; the first frame of an animation): EXIF orientation
/// applied, scaled down to fit `ICON_SIZE` (never up), centred on a transparent square → PNG bytes. Anything else
/// (SVG, PDF, …) is refused, so no script-capable file ever becomes an icon.
pub fn icon_png(bytes: &[u8]) -> Result<Vec<u8>> {
    use image::ImageDecoder;
    anyhow::ensure!(matches!(sniff(bytes).0, "png" | "jpg" | "gif" | "webp"), "not a PNG, JPEG, GIF or WebP picture");
    let mut dec = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
    let orient = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orient);
    if img.width() > ICON_SIZE || img.height() > ICON_SIZE {
        img = img.thumbnail(ICON_SIZE, ICON_SIZE);
    }
    let (w, h) = (img.width(), img.height());
    let side = w.max(h);
    let mut sq = image::RgbaImage::new(side, side);
    image::imageops::overlay(&mut sq, &img.to_rgba8(), ((side - w) / 2) as i64, ((side - h) / 2) as i64);
    let mut out = vec![];
    sq.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)?;
    Ok(out)
}

/// Browsers cannot display HEIC (iPhone) or camera RAW (Canon CR2), so those became blank tiles
/// (2026-11-01, e.g. AD-1565). Returns JPEG bytes for them, `None` for everything else.
pub fn normalize(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    if sniff(bytes).0 == "heic" {
        return ffmpeg_to_jpeg(bytes, "heic").map(Some);
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        if let Some(j) = tiff_preview(bytes) {
            return Ok(Some(j.to_vec()));
        }
        return ffmpeg_to_jpeg(bytes, "tif").map(Some);
    }
    Ok(None)
}

/// `normalize` for documents: HEIC and camera RAW (TIFF container with an embedded JPEG preview) become JPEG;
/// a TIFF without that preview is a scanned document (maybe multi-page) and keeps its bytes.
fn normalize_camera(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    if sniff(bytes).0 == "heic" {
        return ffmpeg_to_jpeg(bytes, "heic").map(Some);
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Ok(tiff_preview(bytes).map(<[u8]>::to_vec));
    }
    Ok(None)
}

/// Embedded full-size JPEG preview in IFD0 of a TIFF-based RAW (CR2: StripOffsets/StripByteCounts).
fn tiff_preview(b: &[u8]) -> Option<&[u8]> {
    let le = b[0] == b'I';
    let u16_ = |o: usize| b.get(o..o + 2).map(|s| if le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) });
    let u32_ = |o: usize| b.get(o..o + 4).map(|s| { let a = [s[0], s[1], s[2], s[3]]; if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) } });
    let ifd = u32_(4)? as usize;
    let n = u16_(ifd)? as usize;
    let (mut off, mut len) = (None, None);
    for i in 0..n {
        let e = ifd + 2 + 12 * i;
        let (tag, ty) = (u16_(e)?, u16_(e + 2)?);
        let v = if ty == 3 { u16_(e + 8)? as u32 } else { u32_(e + 8)? };
        match tag { 0x111 => off = Some(v as usize), 0x117 => len = Some(v as usize), _ => {} }
    }
    let (o, l) = (off?, len?);
    let j = b.get(o..o.checked_add(l)?)?;
    j.starts_with(&[0xFF, 0xD8, 0xFF]).then_some(j)
}

fn ffmpeg_bin() -> PathBuf {
    if let Some(p) = tower_core::app::var_os("FFMPEG") {
        return p.into();
    }
    // a scheduled task may not inherit the interactive PATH
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        let pk = Path::new(&la).join("Microsoft").join("WinGet").join("Packages");
        if let Ok(rd) = std::fs::read_dir(&pk) {
            for d in rd.flatten().filter(|d| d.file_name().to_string_lossy().starts_with("Gyan.FFmpeg")) {
                if let Ok(inner) = std::fs::read_dir(d.path()) {
                    for i in inner.flatten() {
                        let exe = i.path().join("bin").join("ffmpeg.exe");
                        if exe.exists() {
                            return exe;
                        }
                    }
                }
            }
        }
    }
    "ffmpeg".into()
}

fn ffmpeg_to_jpeg(bytes: &[u8], ext: &str) -> Result<Vec<u8>> {
    let tag = format!("{}-conv-{}-{}", tower_core::app::get().name.to_lowercase(), std::process::id(), hex::encode(&Sha256::digest(bytes)[..6]));
    let src = std::env::temp_dir().join(format!("{tag}.{ext}"));
    let dst = std::env::temp_dir().join(format!("{tag}.jpg"));
    std::fs::write(&src, bytes)?;
    let out = std::process::Command::new(ffmpeg_bin())
        .args(["-v", "error", "-y", "-i"]).arg(&src).args(["-frames:v", "1", "-q:v", "2"]).arg(&dst)
        .output()
        .with_context(|| format!("ffmpeg not found (set {})", tower_core::app::env("FFMPEG")));
    let _ = std::fs::remove_file(&src);
    let out = out?;
    let jpg = std::fs::read(&dst);
    let _ = std::fs::remove_file(&dst);
    match jpg {
        Ok(j) if out.status.success() && j.starts_with(&[0xFF, 0xD8, 0xFF]) => Ok(j),
        _ => anyhow::bail!("{ext} → jpeg failed: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("")),
    }
}

/// One-off repair for files stored before `normalize`: convert HEIC/RAW to JPEG and drop empty files,
/// repointing every registry image table and the note links of every registry entity. Returns (converted, dropped, failed).
pub fn repair_unviewable(store: &Store, c: &Connection) -> Result<(usize, usize, Vec<String>)> {
    let reg = tower_core::registry();
    let img_tables: Vec<&str> = reg.entities.iter().filter_map(|e| e.image_table.map(|(t, _)| t)).collect();
    let note_tables: Vec<&str> = reg.entities.iter().map(|e| e.table).collect();
    let rows: Vec<(i64, String, String, i64, Option<String>)> = c
        .prepare("SELECT id, sha256, ext, bytes, source_url_key FROM files WHERE ext IN ('heic', 'bin') OR bytes = 0")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let (mut conv, mut drop, mut failed) = (0, 0, vec![]);
    for (id, sha, ext, size, key) in rows {
        let old = format!("/f/{sha}.{ext}");
        if size == 0 {
            for t in &img_tables {
                c.execute(&format!("DELETE FROM {t} WHERE file_id = ?"), [id])?;
            }
            for t in &note_tables {
                c.execute(&format!("UPDATE {t} SET note_md = replace(replace(note_md, '![](' || ?1 || ')' || char(10), ''), '![](' || ?1 || ')', '') WHERE note_md LIKE '%' || ?1 || '%'"), [&old])?;
            }
            drop += 1;
            continue;
        }
        let bytes = std::fs::read(store.original_path(&sha, &ext))?;
        if normalize(&bytes).map(|o| o.is_none()).unwrap_or(false) {
            continue; // e.g. a real .bin attachment
        }
        let st = match store.put(c, &bytes, None, key.as_deref()) {
            Ok(s) => s,
            Err(e) => { failed.push(format!("{sha}.{ext}: {e:#}")); continue; }
        };
        for t in &img_tables {
            c.execute(&format!("UPDATE OR IGNORE {t} SET file_id = ?1 WHERE file_id = ?2"), [st.id, id])?;
            c.execute(&format!("DELETE FROM {t} WHERE file_id = ?"), [id])?;
        }
        let new = format!("/f/{}.{}", st.sha, st.ext);
        for t in &note_tables {
            c.execute(&format!("UPDATE {t} SET note_md = replace(note_md, ?1, ?2) WHERE note_md LIKE '%' || ?1 || '%'"), [&old, &new])?;
        }
        conv += 1;
    }
    Ok((conv, drop, failed))
}

/// Regenerate thumbnails (and stored width/height) for images whose EXIF orientation is not upright.
/// Returns (fixed, failed).
pub fn repair_orientation(store: &Store, c: &Connection) -> Result<(usize, Vec<String>)> {
    use image::ImageDecoder;
    use image::metadata::Orientation;
    let rows: Vec<(i64, String, String)> = c
        .prepare("SELECT id, sha256, ext FROM files WHERE ext IN ('jpg', 'png', 'webp')")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let (mut fixed, mut failed) = (0, vec![]);
    for (id, sha, ext) in rows {
        let Ok(bytes) = std::fs::read(store.original_path(&sha, &ext)) else { continue };
        let o = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format().ok()
            .and_then(|r| r.into_decoder().ok())
            .and_then(|mut d| d.orientation().ok());
        if matches!(o, None | Some(Orientation::NoTransforms)) {
            continue;
        }
        match store.make_thumbs(&sha, &bytes) {
            Ok((w, h)) => {
                c.execute("UPDATE files SET width = ?1, height = ?2 WHERE id = ?3", params![w, h, id])?;
                fixed += 1;
            }
            Err(e) => failed.push(format!("{sha}.{ext}: {e:#}")),
        }
    }
    Ok((fixed, failed))
}

/// The preview picture embedded in a SketchUp file: the first complete PNG (signature … `IEND` chunk), walked
/// chunk by chunk. Checked on a real file (2026-11-16, SketchUp 2024): PNG at byte 148, 256 × 256 px; later PNGs
/// in the file are textures. None = no preview → the tile keeps its type icon.
pub fn skp_preview(b: &[u8]) -> Option<&[u8]> {
    const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let start = b.windows(SIG.len()).position(|w| w == SIG)?;
    let mut i = start + SIG.len();
    loop {
        let len = u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize;
        let kind = b.get(i + 4..i + 8)?;
        let end = i.checked_add(12)?.checked_add(len)?;   // length + type + data + crc
        if end > b.len() {
            return None;
        }
        if kind == b"IEND" {
            return Some(&b[start..end]);
        }
        i = end;
    }
}

/// One-off backfill (0.10.x, ADR 0013 §5): SKP documents stored before the preview extraction get their
/// thumbnails + width/height. Idempotent — only files without width are touched. Returns (done, no preview, failed).
pub fn backfill_skp_previews(store: &Store, c: &Connection) -> Result<(usize, usize, Vec<String>)> {
    let rows: Vec<(i64, String)> = c
        .prepare("SELECT id, sha256 FROM files WHERE ext = 'skp' AND width IS NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let (mut done, mut none, mut failed) = (0, 0, vec![]);
    for (id, sha) in rows {
        let bytes = match std::fs::read(store.original_path(&sha, "skp")) {
            Ok(b) => b,
            Err(e) => { failed.push(format!("{sha}.skp: {e}")); continue; }
        };
        let Some(png) = skp_preview(&bytes) else { none += 1; continue };
        match store.make_thumbs(&sha, png) {
            Ok((w, h)) => {
                c.execute("UPDATE files SET width = ?1, height = ?2 WHERE id = ?3", params![w, h, id])?;
                done += 1;
            }
            Err(e) => failed.push(format!("{sha}.skp: {e:#}")),
        }
    }
    Ok((done, none, failed))
}

pub fn exists(p: &Path) -> bool {
    p.exists()
}

#[cfg(test)]
mod tests {
    #[test]
    fn plain_jpeg_untouched_and_empty_refused() {
        assert!(super::normalize(&[0xFF, 0xD8, 0xFF, 0xE0]).unwrap().is_none());
        let dir = std::env::temp_dir().join(format!("tower-files-test-{}", std::process::id()));
        let c = rusqlite::Connection::open_in_memory().unwrap();
        assert!(super::Store::new(&dir).put(&c, &[], None, None).is_err());
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![];
        image::RgbImage::from_pixel(w, h, image::Rgb([200, 30, 30]))
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn skp_preview_is_first_whole_png() {
        let (a, b) = (png(256, 256), png(8, 8));
        let mut f = b"\xff\xfe\xff\x0eS\x00k\x00e\x00t\x00c\x00h\x00U\x00p\x00".to_vec();
        f.extend_from_slice(&a);
        f.extend_from_slice(b"model data");
        f.extend_from_slice(&b);
        let p = super::skp_preview(&f).expect("preview");
        assert_eq!(p, &a[..]);
        assert_eq!(image::load_from_memory(p).unwrap().width(), 256);
        // truncated PNG → none; no PNG → none
        assert!(super::skp_preview(&f[..20 + a.len() / 2]).is_none());
        assert!(super::skp_preview(b"SketchUp Model without preview").is_none());
    }

    #[test]
    fn skp_document_gets_thumbnails() {
        let dir = std::env::temp_dir().join(format!("tower-files-skp-{}", std::process::id()));
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE files (id INTEGER PRIMARY KEY, sha256 TEXT UNIQUE, ext TEXT, mime TEXT, bytes INTEGER, width INTEGER, height INTEGER, orig_name TEXT, source_url_key TEXT, created_at TEXT)").unwrap();
        let mut f = b"\xff\xfe\xff\x0eS\x00k\x00".to_vec();
        f.extend_from_slice(&png(256, 200));
        let store = super::Store::new(&dir);
        let st = store.put_document(&c, &f, Some("Sideboard.skp")).unwrap();
        assert_eq!(st.ext, "skp");
        let wh: (i64, i64) = c.query_row("SELECT width, height FROM files WHERE id = ?", [st.id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(wh, (256, 200));
        assert!(store.thumb_path(&st.sha, 160).exists() && store.thumb_path(&st.sha, 640).exists());
        // backfill finds nothing left to do
        assert_eq!(super::backfill_skp_previews(&store, &c).unwrap().0, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn icon_is_a_centred_square_png_never_upscaled() {
        let size = |b: &[u8]| { let i = image::load_from_memory(b).unwrap(); (i.width(), i.height()) };
        // wide picture → scaled to fit, padded to a square with transparent bands above and below
        let wide = super::icon_png(&png(400, 200)).unwrap();
        assert_eq!(super::sniff(&wide).0, "png");
        assert_eq!(size(&wide), (super::ICON_SIZE, super::ICON_SIZE));
        let px = image::load_from_memory(&wide).unwrap().to_rgba8();
        assert_eq!(px.get_pixel(64, 2)[3], 0, "padding is transparent");
        assert_eq!(px.get_pixel(64, 64).0, [200, 30, 30, 255], "picture in the middle");
        // small picture keeps its pixels (square of its longer edge)
        assert_eq!(size(&super::icon_png(&png(20, 32)).unwrap()), (32, 32));
        // not a picture → refused
        assert!(super::icon_png(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_err());
        assert!(super::icon_png(b"%PDF-1.4").is_err());
    }
}
