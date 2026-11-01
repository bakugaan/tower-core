//! zwerk-files: content-addressed file store + thumbnails.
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
    pub fn put(&self, c: &Connection, bytes: &[u8], orig_name: Option<&str>, source_key: Option<&str>) -> Result<Stored> {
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
            params![sha, ext, mime, bytes.len() as i64, w, h, orig_name, source_key, zwerk_core::now()],
        )?;
        Ok(Stored { id: c.last_insert_rowid(), sha, ext: ext.to_string(), new: true })
    }

    /// Decode + downscale. Returns original dimensions. Non-images (PDF, HEIC) get no thumbnail.
    pub fn make_thumbs(&self, sha: &str, bytes: &[u8]) -> Result<(Option<i64>, Option<i64>)> {
        let img = image::load_from_memory(bytes)?;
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
        let mime = match ext {
            "jpg" => "image/jpeg",
            "png" => "image/png",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "pdf" => "application/pdf",
            "heic" => "image/heic",
            _ => "application/octet-stream",
        };
        p.exists().then_some((p, mime))
    }
}

pub fn exists(p: &Path) -> bool {
    p.exists()
}
