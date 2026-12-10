//! `tower-queued` — the machine-wide admission daemon and its CLI.
//!
//! ```text
//! tower-queued serve [--port 8799] [--db PATH] [--config PATH] [--nvidia-smi BIN]
//! tower-queued run --needs gpu0=12000,ram=8000,lane=L [--name N] [--origin O] [--priority P] [--ttl S] -- <cmd> [args…]
//! tower-queued lease acquire --holder H --needs … [--origin O] [--ttl S] [--wait S] [--hook-url U] [--hook-method M] [--drop-on-hook]
//! tower-queued lease renew|release ID
//! tower-queued lease list
//! tower-queued status | jobs
//! ```
//! Client subcommands talk to `--url` / `TOWER_QUEUE_URL` (default `http://127.0.0.1:8799`).

mod daemon;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tower_queue::http_client::{ClientError, blocking::Client};
use tower_queue::types::*;

const USAGE: &str = "usage:
  tower-queued serve [--port 8799] [--db PATH] [--config PATH] [--nvidia-smi BIN]
  tower-queued run --needs gpu0=12000,ram=8000,lane=L [--name N] [--origin O] [--priority P] [--ttl S] -- <cmd> [args…]
  tower-queued lease acquire --holder H --needs … [--origin O] [--ttl S] [--wait S] [--hook-url U] [--hook-method M] [--drop-on-hook]
  tower-queued lease renew ID | lease release ID | lease list
  tower-queued status | jobs
common: --url http://127.0.0.1:8799 (env TOWER_QUEUE_URL); --origin O = the item's meta.origin (where it came from;
  run defaults to the command's file name)
env (serve): TOWER_QUEUE_PORT, TOWER_QUEUE_DB, TOWER_QUEUE_CONFIG, TOWER_QUEUE_NVIDIA_SMI";

struct Args {
    pos: Vec<String>,
    flags: Vec<(String, Option<String>)>,
    rest: Vec<String>,
}

const BOOL_FLAGS: &[&str] = &["--drop-on-hook", "--help"];

fn parse(argv: Vec<String>) -> Args {
    let mut a = Args { pos: vec![], flags: vec![], rest: vec![] };
    let mut it = argv.into_iter();
    while let Some(x) = it.next() {
        if x == "--" {
            a.rest = it.collect();
            break;
        }
        if let Some((k, v)) = x.split_once('=').filter(|_| x.starts_with("--")) {
            a.flags.push((k.into(), Some(v.into())));
        } else if x.starts_with("--") {
            if BOOL_FLAGS.contains(&x.as_str()) {
                a.flags.push((x, None));
            } else {
                let v = it.next();
                a.flags.push((x, v));
            }
        } else {
            a.pos.push(x);
        }
    }
    a
}

impl Args {
    fn get(&self, k: &str) -> Option<String> {
        self.flags.iter().rev().find(|(f, _)| f == k).and_then(|(_, v)| v.clone())
    }
    fn has(&self, k: &str) -> bool {
        self.flags.iter().any(|(f, _)| f == k)
    }
    fn num<T: std::str::FromStr>(&self, k: &str) -> Result<Option<T>, String> {
        self.get(k).map(|v| v.parse::<T>().map_err(|_| format!("{k}: not a number: {v}"))).transpose()
    }
}

fn env_or(flag: Option<String>, env: &str) -> Option<String> {
    flag.or_else(|| std::env::var(env).ok().filter(|v| !v.is_empty()))
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

fn print<T: serde::Serialize>(t: &T) {
    println!("{}", serde_json::to_string_pretty(t).unwrap());
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let a = parse(argv);
    if a.has("--help") || a.pos.is_empty() {
        eprintln!("{USAGE}");
        return if a.has("--help") { ExitCode::SUCCESS } else { ExitCode::from(2) };
    }
    let r = match a.pos[0].as_str() {
        "serve" => serve(&a),
        "run" => return run(&a),
        "lease" => lease(&a),
        "status" => caller(&a).status().map(|s| print(&s)).map_err(|e| e.to_string()),
        "jobs" => caller(&a).list().map(|s| print(&s)).map_err(|e| e.to_string()),
        x => Err(format!("unknown subcommand '{x}'\n{USAGE}")),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tower-queued: {e}");
            ExitCode::FAILURE
        }
    }
}

fn caller(a: &Args) -> Client {
    match a.get("--url") {
        Some(u) => Client::new(&u),
        None => Client::default(),
    }
}

fn serve(a: &Args) -> Result<(), String> {
    let port = env_or(a.get("--port"), "TOWER_QUEUE_PORT").map(|p| p.parse::<u16>().map_err(|_| format!("bad port {p}"))).transpose()?.unwrap_or(DEFAULT_PORT);
    let db = env_or(a.get("--db"), "TOWER_QUEUE_DB").map(PathBuf::from).unwrap_or_else(|| home().join(".local/share/tower-queue/queue.db"));
    let config = env_or(a.get("--config"), "TOWER_QUEUE_CONFIG").map(PathBuf::from).unwrap_or_else(|| home().join(".config/tower-queue/resources.toml"));
    let nvidia_smi = env_or(a.get("--nvidia-smi"), "TOWER_QUEUE_NVIDIA_SMI").unwrap_or_else(|| "nvidia-smi".into());
    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    rt.block_on(daemon::serve(daemon::Opts { port, db, config, nvidia_smi }))
}

fn needs(a: &Args) -> Result<Needs, String> {
    Needs::parse(&a.get("--needs").ok_or("--needs is required")?)
}

/// The default `meta.origin` of a `run` job: the command's file name (`/usr/bin/python3` → `python3`).
fn command_name(cmd: &str) -> String {
    std::path::Path::new(cmd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| cmd.into())
}

/// Enqueue, wait for the grant, run the command (renewing while it runs), report. Daemon unreachable ⇒ run
/// directly (fallback rule). Exits with the command's code.
fn run(a: &Args) -> ExitCode {
    let go = || -> Result<ExitCode, String> {
        if a.rest.is_empty() {
            return Err(format!("run needs a command after --\n{USAGE}"));
        }
        let c = caller(a);
        let job = NewJob {
            name: a.get("--name").unwrap_or_else(|| a.rest.join(" ").chars().take(80).collect()),
            holder: Some(format!("pid {}", std::process::id())),
            priority: a.num("--priority")?.unwrap_or(0),
            steps: vec![needs(a)?],
            ttl_s: a.num("--ttl")?,
            // the command runs as our child: a model gate (ADR 0038) admits its calls under this job
            meta: Some(serde_json::json!({ "pid": std::process::id(), "origin": a.get("--origin").unwrap_or_else(|| command_name(&a.rest[0])) })),
        };
        let id = match c.enqueue(&job) {
            Ok(it) => Some(it.id),
            Err(ClientError::Unreachable(e)) => {
                eprintln!("tower-queued: queue unreachable ({e}) — running without it");
                None
            }
            Err(e) => return Err(e.to_string()),
        };
        let mut ttl = 300;
        if let Some(id) = id {
            eprintln!("tower-queued: job {id} queued");
            loop {
                match c.wait(id, 25) {
                    Ok(w) if w.grant.is_some() => {
                        ttl = w.item.ttl_s;
                        break;
                    }
                    Ok(w) if w.item.state.is_terminal() => return Err(format!("job {id} ended {} ({})", w.item.state.as_str(), w.item.reason.unwrap_or_default())),
                    Ok(_) => {}
                    Err(ClientError::Unreachable(e)) => {
                        eprintln!("tower-queued: queue unreachable while waiting ({e}) — running without it");
                        break;
                    }
                    Err(e) => return Err(e.to_string()),
                }
            }
            eprintln!("tower-queued: job {id} granted");
        }
        let stop = Arc::new(AtomicBool::new(false));
        let hb = id.map(|id| {
            let (c, stop) = (c.clone(), stop.clone());
            let every = Duration::from_secs((ttl / 3).max(1));
            std::thread::spawn(move || {
                let mut slept = Duration::ZERO;
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(200));
                    slept += Duration::from_millis(200);
                    if slept >= every {
                        slept = Duration::ZERO;
                        let _ = c.renew(id);
                    }
                }
            })
        });
        let status = std::process::Command::new(&a.rest[0]).args(&a.rest[1..]).status();
        stop.store(true, Ordering::Relaxed);
        if let Some(h) = hb {
            let _ = h.join();
        }
        let (ok, code, err) = match &status {
            Ok(s) => (s.success(), s.code().unwrap_or(1), (!s.success()).then(|| s.to_string())),
            Err(e) => (false, 127, Some(format!("spawn: {e}"))),
        };
        if let Some(id) = id
            && let Err(e) = c.step_done(id, ok, err.clone())
        {
            eprintln!("tower-queued: step-done for job {id} failed: {e}");
        }
        if let Err(e) = status {
            return Err(format!("{}: {e}", a.rest[0]));
        }
        Ok(ExitCode::from(code.clamp(0, 255) as u8))
    };
    match go() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tower-queued: {e}");
            ExitCode::FAILURE
        }
    }
}

fn lease(a: &Args) -> Result<(), String> {
    let c = caller(a);
    let id = || -> Result<u64, String> { a.pos.get(2).ok_or("lease id missing")?.parse::<u64>().map_err(|e| e.to_string()) };
    match a.pos.get(1).map(String::as_str) {
        Some("acquire") => {
            let hook = a.get("--hook-url").map(|url| Hook { url, method: a.get("--hook-method").unwrap_or_else(|| "POST".into()), body: None, drop_on_ok: a.has("--drop-on-hook") });
            let l = NewLease {
                holder: a.get("--holder").ok_or("--holder is required")?,
                needs: needs(a)?,
                ttl_s: a.num("--ttl")?,
                hook,
                priority: a.num("--priority")?.unwrap_or(0),
                wait_s: a.num("--wait")?,
                meta: a.get("--origin").map(|o| serde_json::json!({ "origin": o })),
            };
            c.acquire(&l).map(|it| print(&it)).map_err(|e| e.to_string())
        }
        Some("renew") => c.lease_renew(id()?).map(|it| print(&it)).map_err(|e| e.to_string()),
        Some("release") => c.release(id()?).map(|it| print(&it)).map_err(|e| e.to_string()),
        Some("list") => c.leases().map(|it| print(&it)).map_err(|e| e.to_string()),
        _ => Err(format!("lease acquire|renew|release|list\n{USAGE}")),
    }
}
