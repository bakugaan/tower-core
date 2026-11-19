//! Reality check: `nvidia-smi` per GPU index + `MemAvailable` from `/proc/meminfo`.

use std::collections::BTreeMap;
use std::time::Duration;
use tower_queue::sched::{DevKind, Device, Real};

pub enum GpuRead {
    Ok(BTreeMap<u32, Real>),
    /// binary not installed
    Absent,
    Error(String),
}

/// Parse `index, memory.used, memory.total` lines (csv,noheader,nounits).
pub fn parse_smi(out: &str) -> BTreeMap<u32, Real> {
    let mut m = BTreeMap::new();
    for l in out.lines() {
        let f: Vec<&str> = l.split(',').map(str::trim).collect();
        if f.len() < 3 {
            continue;
        }
        if let (Ok(i), Ok(used), Ok(total)) = (f[0].parse::<u32>(), f[1].parse::<u64>(), f[2].parse::<u64>()) {
            m.insert(i, Real { total, used, free: total.saturating_sub(used) });
        }
    }
    m
}

pub async fn read_gpus(bin: &str) -> GpuRead {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["--query-gpu=index,memory.used,memory.total", "--format=csv,noheader,nounits"]).kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
        Err(_) => GpuRead::Error("nvidia-smi timed out".into()),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => GpuRead::Absent,
        Ok(Err(e)) => GpuRead::Error(e.to_string()),
        Ok(Ok(o)) if !o.status.success() => GpuRead::Error(format!("nvidia-smi exit {}: {}", o.status, String::from_utf8_lossy(&o.stderr).trim())),
        Ok(Ok(o)) => GpuRead::Ok(parse_smi(&String::from_utf8_lossy(&o.stdout))),
    }
}

/// (MemTotal, MemAvailable) in MiB.
pub fn read_mem() -> Option<(u64, u64)> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb = |key: &str| s.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok());
    Some((kb("MemTotal:")? / 1024, kb("MemAvailable:")? / 1024))
}

/// Readings per configured device name.
pub fn by_device(devices: &[Device], gpus: Option<&BTreeMap<u32, Real>>, mem: Option<(u64, u64)>) -> BTreeMap<String, Real> {
    let mut out = BTreeMap::new();
    for d in devices {
        match d.kind {
            DevKind::Gpu { index } => {
                if let Some(r) = gpus.and_then(|g| g.get(&index)) {
                    out.insert(d.name.clone(), *r);
                }
            }
            DevKind::Ram => {
                if let Some((total, avail)) = mem {
                    out.insert(d.name.clone(), Real { total, used: total.saturating_sub(avail), free: avail });
                }
            }
            DevKind::Pool => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn smi_lines() {
        let m = super::parse_smi("0, 12128, 16303\n1, 21005, 24576\ngarbage\n");
        assert_eq!(m[&0].free, 16303 - 12128);
        assert_eq!(m[&1].total, 24576);
        assert_eq!(m.len(), 2);
    }
}
