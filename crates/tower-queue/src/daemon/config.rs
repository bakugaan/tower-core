//! `resources.toml` → [`Resources`]. Device and lane names are data; nothing here knows any holder.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;
use tower_queue::sched::{DevKind, Device, Resources, Timing};

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    lanes: Vec<String>,
    #[serde(default)]
    devices: BTreeMap<String, Dev>,
    #[serde(default)]
    timing: TimingFile,
}

#[derive(Deserialize)]
struct Dev {
    kind: String,
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    label: Option<String>,
    total: u64,
    #[serde(default)]
    margin: u64,
}

#[derive(Deserialize, Default)]
struct TimingFile {
    poll_s: Option<u64>,
    idle_ttl_s: Option<u64>,
    grant_ttl_s: Option<u64>,
    job_ttl_s: Option<u64>,
    lease_ttl_s: Option<u64>,
    hook_timeout_s: Option<u64>,
    hook_retry_s: Option<u64>,
}

pub fn parse(src: &str) -> Result<Resources, String> {
    let f: File = toml::from_str(src).map_err(|e| e.to_string())?;
    let mut devices = Vec::new();
    for (name, d) in f.devices {
        let kind = match d.kind.as_str() {
            "gpu" => DevKind::Gpu { index: d.index.ok_or_else(|| format!("device '{name}': kind gpu needs index"))? },
            "ram" => DevKind::Ram,
            "pool" => DevKind::Pool,
            k => return Err(format!("device '{name}': unknown kind '{k}' (gpu|ram|pool)")),
        };
        devices.push(Device { name, kind, label: d.label, total: d.total, margin: d.margin });
    }
    let t = Timing::default();
    let ft = f.timing;
    let timing = Timing {
        poll_s: ft.poll_s.unwrap_or(t.poll_s).max(1),
        idle_ttl_s: ft.idle_ttl_s.unwrap_or(t.idle_ttl_s),
        grant_ttl_s: ft.grant_ttl_s.unwrap_or(t.grant_ttl_s),
        job_ttl_s: ft.job_ttl_s.unwrap_or(t.job_ttl_s),
        lease_ttl_s: ft.lease_ttl_s.unwrap_or(t.lease_ttl_s),
        hook_timeout_s: ft.hook_timeout_s.unwrap_or(t.hook_timeout_s),
        hook_retry_s: ft.hook_retry_s.unwrap_or(t.hook_retry_s),
    };
    Ok(Resources { devices, lanes: f.lanes, timing })
}

pub fn load(path: &Path) -> Result<Resources, String> {
    let src = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&src).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_the_documented_shape() {
        let r = super::parse(
            "lanes = [\"a\"]\n[devices.gpu0]\nkind = \"gpu\"\nindex = 0\ntotal = 16303\nmargin = 512\n[devices.ram]\nkind = \"ram\"\ntotal = 60000\n[timing]\npoll_s = 2\n",
        )
        .unwrap();
        assert_eq!(r.devices.len(), 2);
        assert_eq!(r.lanes, vec!["a"]);
        assert_eq!(r.timing.poll_s, 2);
        assert_eq!(r.timing.lease_ttl_s, 60);
        assert!(super::parse("[devices.x]\nkind = \"gpu\"\ntotal = 1\n").is_err());
    }
}
