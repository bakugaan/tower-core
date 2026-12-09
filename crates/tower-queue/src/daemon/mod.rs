//! The `tower-queued serve` daemon: axum routes per `platform/queue-contract.md`, one SQLite file, a 1 s
//! scheduler tick, the GPU/RAM poller and the release-hook caller around the pure [`Sched`].

pub mod config;
pub mod poll;
pub mod store;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as UrlPath, Query, State as AxState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tower_queue::http_client::blocking;
use tower_queue::sched::{HookCall, Sched, SchedErr};
use tower_queue::types::*;

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

pub struct Opts {
    pub port: u16,
    pub db: PathBuf,
    pub config: PathBuf,
    pub nvidia_smi: String,
}

struct Core {
    sched: Sched,
    store: store::Store,
    poll: PollStatus,
}

#[derive(Clone)]
struct App(Arc<Inner>);

struct Inner {
    core: Mutex<Core>,
    changed: watch::Sender<u64>,
    started: Instant,
    hook_timeout: Duration,
}

struct ApiError(u16, String, String);

impl From<SchedErr> for ApiError {
    fn from(e: SchedErr) -> Self {
        ApiError(e.status, e.code.into(), e.message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ApiErr { error: ErrBody { code: self.1, message: self.2 } };
        (StatusCode::from_u16(self.0).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), axum::Json(body)).into_response()
    }
}

fn not_found(id: u64) -> ApiError {
    ApiError(404, "not_found".into(), format!("no item {id}"))
}

fn body<T: DeserializeOwned>(b: &Bytes) -> Result<T, ApiError> {
    let raw: &[u8] = if b.iter().all(|c| c.is_ascii_whitespace()) { b"{}" } else { b };
    serde_json::from_slice(raw).map_err(|e| ApiError(400, "bad_request".into(), e.to_string()))
}

type Res<T> = Result<(StatusCode, axum::Json<T>), ApiError>;

fn ok<T>(t: T) -> Res<T> {
    Ok((StatusCode::OK, axum::Json(t)))
}

impl App {
    /// Run `f` on the scheduler, then tick, persist, fire hooks and wake waiters.
    fn with<T>(&self, f: impl FnOnce(&mut Sched, u64) -> Result<T, SchedErr>) -> Result<T, ApiError> {
        let now = now_ms();
        let (out, hooks) = {
            let mut c = self.0.core.lock().unwrap();
            let out = f(&mut c.sched, now);
            let hooks = c.sched.tick(now);
            let dirty = c.sched.take_dirty();
            if let Err(e) = c.store.save(&dirty) {
                eprintln!("tower-queued: store write failed: {e}");
                return Err(ApiError(500, "internal".into(), format!("store: {e}")));
            }
            (out, hooks)
        };
        self.fire(hooks);
        self.0.changed.send_modify(|v| *v += 1);
        Ok(out?)
    }

    fn fire(&self, hooks: Vec<HookCall>) {
        for h in hooks {
            let app = self.clone();
            let timeout = self.0.hook_timeout;
            tokio::spawn(async move {
                eprintln!("tower-queued: release hook for lease {} → {} {}", h.lease, h.hook.method, h.hook.url);
                let hk = h.hook.clone();
                let res = tokio::task::spawn_blocking(move || {
                    let body = hk.body.as_ref().map(|b| serde_json::to_vec(b).unwrap());
                    match blocking::call(&hk.method.to_uppercase(), &hk.url, body.as_deref(), timeout) {
                        Ok((s, _)) if (200..300).contains(&s) => Ok(()),
                        Ok((s, b)) => Err(format!("HTTP {s}: {}", String::from_utf8_lossy(&b).chars().take(200).collect::<String>())),
                        Err(e) => Err(e.to_string()),
                    }
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
                if let Err(e) = &res {
                    eprintln!("tower-queued: release hook for lease {} failed: {e}", h.lease);
                }
                let _ = app.with(|s, now| {
                    s.hook_result(h.lease, res, now);
                    Ok(())
                });
            });
        }
    }

    fn item(&self, id: u64) -> Result<Item, ApiError> {
        let c = self.0.core.lock().unwrap();
        if let Some(it) = c.sched.get(id) {
            return Ok(it.clone());
        }
        c.store.get(id).ok().flatten().ok_or_else(|| not_found(id))
    }

    fn kind(&self, id: u64, want: Kind) -> Result<(), ApiError> {
        let it = self.item(id)?;
        if it.kind != want {
            let k = if it.kind == Kind::Job { "a job" } else { "a lease" };
            return Err(ApiError(409, "wrong_kind".into(), format!("item {id} is {k}")));
        }
        Ok(())
    }

    /// Long-poll: return at a grant, a terminal state or the timeout.
    async fn wait(&self, id: u64, timeout_s: u64) -> Result<WaitResp, ApiError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_s.min(60));
        let mut rx = self.0.changed.subscribe();
        loop {
            let (item, grant) = self.with(|s, now| s.take(id, now))?;
            if grant.is_some() || item.state.is_terminal() {
                return Ok(WaitResp { item, grant });
            }
            // `with()` bumps the watch version on every call, so mark our own bump
            // as seen *after* the state read — otherwise `changed()` is always
            // instantly ready and this loop spins past its deadline.
            rx.borrow_and_update();
            if tokio::time::Instant::now() >= deadline
                || tokio::time::timeout_at(deadline, rx.changed()).await.is_err()
            {
                let (item, grant) = self.with(|s, now| s.take(id, now))?;
                if grant.is_some() || item.state.is_terminal() {
                    return Ok(WaitResp { item, grant });
                }
                return Ok(WaitResp { item, grant: None });
            }
        }
    }
}

async fn create_job(AxState(app): AxState<App>, b: Bytes) -> Res<Item> {
    let j: NewJob = body(&b)?;
    let it = app.with(|s, now| s.enqueue(j, now))?;
    let it = app.item(it.id)?;
    Ok((StatusCode::CREATED, axum::Json(it)))
}

#[derive(Deserialize, Default)]
struct ListQ {
    kind: Option<String>,
    state: Option<String>,
    /// Cursor mode: every item with `updated_ms >= ms`, ascending by `(updated_ms, id)`.
    updated_since: Option<u64>,
    /// Page size of the cursor mode (default 500, max 2000).
    limit: Option<usize>,
}

fn list(app: &App, q: &ListQ) -> ItemList {
    let kind = q.kind.as_deref().map(|k| if k == "job" { Kind::Job } else { Kind::Lease });
    let active_only = q.state.as_deref() == Some("active");
    let c = app.0.core.lock().unwrap();
    if let Some(ms) = q.updated_since {
        let limit = q.limit.unwrap_or(500).clamp(1, 2000);
        let stored = if active_only { Vec::new() } else { c.store.since(ms, kind, limit).unwrap_or_default() };
        return ItemList { items: since_page(c.sched.active(), stored, ms, kind, limit) };
    }
    let mut items = c.sched.active();
    if !active_only {
        items.extend(c.store.history(200).unwrap_or_default());
    }
    if let Some(k) = kind {
        items.retain(|i| i.kind == k);
    }
    ItemList { items }
}

/// One cursor page: `stored` (ascending, at most `limit` rows) merged with the in-memory `active` items
/// updated since `ms` — in-memory wins on equal id. When the store filled its page, items sorting after its
/// last row are cut, because store rows past the page could sort before them: the page stays a gap-free
/// prefix, so the caller's next cursor is its last `updated_ms`.
fn since_page(active: Vec<Item>, stored: Vec<Item>, ms: u64, kind: Option<Kind>, limit: usize) -> Vec<Item> {
    let bound = if stored.len() == limit { stored.last().map(|i| (i.updated_ms, i.id)) } else { None };
    let mut by_id: std::collections::HashMap<u64, Item> = stored.into_iter().map(|i| (i.id, i)).collect();
    for it in active.into_iter().filter(|i| i.updated_ms >= ms && kind.is_none_or(|k| i.kind == k)) {
        by_id.insert(it.id, it);
    }
    let mut items: Vec<Item> = by_id.into_values().filter(|i| bound.is_none_or(|b| (i.updated_ms, i.id) <= b)).collect();
    items.sort_unstable_by_key(|i| (i.updated_ms, i.id));
    items.truncate(limit);
    items
}

async fn list_jobs(AxState(app): AxState<App>, Query(q): Query<ListQ>) -> Res<ItemList> {
    ok(list(&app, &q))
}

async fn get_item(AxState(app): AxState<App>, UrlPath(id): UrlPath<u64>) -> Res<Item> {
    ok(app.item(id)?)
}

async fn job_wait(AxState(app): AxState<App>, UrlPath(id): UrlPath<u64>, b: Bytes) -> Res<WaitResp> {
    let w: WaitReq = body(&b)?;
    app.kind(id, Kind::Job)?;
    ok(app.wait(id, w.timeout_s.unwrap_or(25)).await?)
}

async fn lease_wait(AxState(app): AxState<App>, UrlPath(id): UrlPath<u64>, b: Bytes) -> Res<WaitResp> {
    let w: WaitReq = body(&b)?;
    app.kind(id, Kind::Lease)?;
    ok(app.wait(id, w.timeout_s.unwrap_or(25)).await?)
}

async fn renew(AxState(app): AxState<App>, UrlPath(id): UrlPath<u64>) -> Res<Item> {
    ok(app.with(|s, now| s.renew(id, now))?)
}

async fn lease_renew(AxState(app): AxState<App>, UrlPath(id): UrlPath<u64>) -> Res<Item> {
    app.kind(id, Kind::Lease)?;
    ok(app.with(|s, now| s.renew(id, now))?)
}

async fn step_done(AxState(app): AxState<App>, UrlPath(id): UrlPath<u64>, b: Bytes) -> Res<Item> {
    let d: StepDone = body(&b)?;
    app.with(|s, now| s.step_done(id, d.ok, d.error, now))?;
    ok(app.item(id)?)
}

async fn cancel(AxState(app): AxState<App>, UrlPath(id): UrlPath<u64>) -> Res<Item> {
    if app.0.core.lock().unwrap().sched.get(id).is_none() {
        let it = app.item(id)?;
        return Err(ApiError(409, "wrong_state".into(), format!("item {id} is already {}", it.state.as_str())));
    }
    ok(app.with(|s, now| s.cancel(id, now))?)
}

async fn move_item(AxState(app): AxState<App>, UrlPath(id): UrlPath<u64>, b: Bytes) -> Res<Item> {
    let m: MoveReq = body(&b)?;
    ok(app.with(|s, now| s.move_item(id, &m.dir, now))?)
}

async fn create_lease(AxState(app): AxState<App>, b: Bytes) -> Res<Item> {
    let l: NewLease = body(&b)?;
    let wait_s = l.wait_s.unwrap_or(0);
    let it = app.with(|s, now| s.acquire(l, now))?;
    let it = if wait_s > 0 && it.state == State::Queued { app.wait(it.id, wait_s).await?.item } else { app.item(it.id)? };
    Ok((StatusCode::CREATED, axum::Json(it)))
}

async fn list_leases(AxState(app): AxState<App>) -> Res<ItemList> {
    ok(list(&app, &ListQ { kind: Some("lease".into()), state: Some("active".into()), ..Default::default() }))
}

async fn release(AxState(app): AxState<App>, UrlPath(id): UrlPath<u64>) -> Res<Item> {
    app.kind(id, Kind::Lease)?;
    if app.0.core.lock().unwrap().sched.get(id).is_none() {
        return Err(ApiError(409, "wrong_state".into(), format!("lease {id} is already finished")));
    }
    ok(app.with(|s, now| s.release(id, now))?)
}

async fn status(AxState(app): AxState<App>) -> Res<Status> {
    let c = app.0.core.lock().unwrap();
    ok(Status {
        version: VERSION.into(),
        uptime_s: app.0.started.elapsed().as_secs(),
        head: c.sched.head(),
        counts: c.sched.counts(),
        devices: c.sched.device_status(),
        lanes: c.sched.lane_status(),
        poll: c.poll.clone(),
    })
}

async fn health(AxState(app): AxState<App>) -> Response {
    let c = app.0.core.lock().unwrap();
    let db = c.store.ping();
    let h = Health { ok: db, db, gpu_poll: c.poll.gpu.clone(), version: VERSION.into() };
    let code = if db { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (code, axum::Json(h)).into_response()
}

fn router(app: App) -> Router {
    Router::new()
        .route("/jobs", post(create_job).get(list_jobs))
        .route("/jobs/{id}", get(get_item))
        .route("/jobs/{id}/wait", post(job_wait))
        .route("/jobs/{id}/renew", post(renew))
        .route("/jobs/{id}/step-done", post(step_done))
        .route("/jobs/{id}/cancel", post(cancel))
        .route("/jobs/{id}/move", post(move_item))
        .route("/leases", post(create_lease).get(list_leases))
        .route("/leases/{id}", get(get_item).delete(release))
        .route("/leases/{id}/wait", post(lease_wait))
        .route("/leases/{id}/renew", post(lease_renew))
        .route("/status", get(status))
        .route("/health", get(health))
        .with_state(app)
}

pub async fn serve(o: Opts) -> Result<(), String> {
    let res = config::load(&o.config)?;
    let poll_every = Duration::from_secs(res.timing.poll_s);
    let hook_timeout = Duration::from_secs(res.timing.hook_timeout_s);
    let store = store::Store::open(&o.db).map_err(|e| format!("{}: {e}", o.db.display()))?;
    let (items, max_id) = store.load_active().map_err(|e| e.to_string())?;
    let n = items.len();
    let mut sched = Sched::new(res);
    sched.recover(items, max_id, now_ms());
    let (tx, _) = watch::channel(0u64);
    let app = App(Arc::new(Inner {
        core: Mutex::new(Core { sched, store, poll: PollStatus { gpu: "pending".into(), at_ms: None, error: None } }),
        changed: tx,
        started: Instant::now(),
        hook_timeout,
    }));
    app.with(|_, _| Ok(())).map_err(|e| e.2)?;
    eprintln!("tower-queued {VERSION}: db {}, config {}, {n} active item(s) recovered", o.db.display(), o.config.display());

    // scheduler tick (expiry) + memory prune
    let a = app.clone();
    tokio::spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(1));
        loop {
            t.tick().await;
            let _ = a.with(|s, now| {
                s.prune(now, 600_000);
                Ok(())
            });
        }
    });

    // reality check
    let a = app.clone();
    let smi = o.nvidia_smi.clone();
    tokio::spawn(async move {
        let mut t = tokio::time::interval(poll_every);
        loop {
            t.tick().await;
            let g = poll::read_gpus(&smi).await;
            let mem = poll::read_mem();
            let (gpus, st) = match g {
                poll::GpuRead::Ok(m) => (Some(m), PollStatus { gpu: "ok".into(), at_ms: Some(now_ms()), error: None }),
                poll::GpuRead::Absent => (None, PollStatus { gpu: "absent".into(), at_ms: Some(now_ms()), error: None }),
                poll::GpuRead::Error(e) => (None, PollStatus { gpu: "error".into(), at_ms: Some(now_ms()), error: Some(e) }),
            };
            {
                let mut c = a.0.core.lock().unwrap();
                let real = poll::by_device(&c.sched.res.devices, gpus.as_ref(), mem);
                c.sched.set_reality(real);
                c.poll = st;
            }
            let _ = a.with(|_, _| Ok(()));
        }
    });

    let addr = format!("127.0.0.1:{}", o.port);
    let l = tokio::net::TcpListener::bind(&addr).await.map_err(|e| format!("bind {addr}: {e}"))?;
    eprintln!("tower-queued: listening on http://{addr}");
    axum::serve(l, router(app)).await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let sched = Sched::new(config::parse("lanes = [\"a\", \"b\"]\n").unwrap());
        let store = store::Store::open(std::path::Path::new(":memory:")).unwrap();
        App(Arc::new(Inner {
            core: Mutex::new(Core { sched, store, poll: PollStatus::default() }),
            changed: watch::channel(0).0,
            started: Instant::now(),
            hook_timeout: Duration::from_secs(1),
        }))
    }

    fn save(app: &App) {
        let mut c = app.0.core.lock().unwrap();
        let dirty = c.sched.take_dirty();
        c.store.save(&dirty).unwrap();
    }

    fn ids(app: &App, since: Option<u64>, limit: Option<usize>, kind: Option<&str>, state: Option<&str>) -> Vec<u64> {
        let q = ListQ { kind: kind.map(Into::into), state: state.map(Into::into), updated_since: since, limit };
        list(app, &q).items.iter().map(|i| i.id).collect()
    }

    #[test]
    fn updated_since_pages_store_and_memory_ascending_without_gaps() {
        let app = app();
        let (j1, j2, l) = {
            let mut c = app.0.core.lock().unwrap();
            let lane = |l: &str| Needs::parse(&format!("lane={l}")).unwrap();
            let j = |name: &str| NewJob { name: name.into(), steps: vec![lane("a")], ..Default::default() };
            let j1 = c.sched.enqueue(j("j1"), 100).unwrap().id;
            let l = c.sched.acquire(NewLease { holder: "h".into(), needs: lane("b"), ..Default::default() }, 105).unwrap().id;
            let j2 = c.sched.enqueue(j("j2"), 110).unwrap().id;
            c.sched.tick(120); // j1 granted, the lease running, both at 120; j2 waits for lane a
            (j1, j2, l)
        };
        save(&app);
        {
            let mut c = app.0.core.lock().unwrap();
            c.sched.take(j1, 130).unwrap();
            c.sched.step_done(j1, true, None, 140).unwrap();
        }
        save(&app);
        // not saved yet: j2 granted at 150 lives only in memory (the store still says queued at 110)
        app.0.core.lock().unwrap().sched.tick(150);

        let all = list(&app, &ListQ { updated_since: Some(0), ..Default::default() }).items;
        assert_eq!(all.iter().map(|i| (i.id, i.updated_ms)).collect::<Vec<_>>(), [(l, 120), (j1, 140), (j2, 150)]);
        assert_eq!(all[2].state, State::Granted, "in-memory wins on equal id");
        assert_eq!(all[2].started_ms, Some(150));
        // a full store page cuts what sorts after its last row: j1 (store row 3) would be skipped otherwise
        assert_eq!(ids(&app, Some(0), Some(2), None, None), [l]);
        assert_eq!(ids(&app, Some(120), Some(2), None, None), [l, j1]);
        assert_eq!(ids(&app, Some(140), Some(2), None, None), [j1, j2]);
        assert_eq!(ids(&app, Some(0), None, Some("job"), None), [j1, j2]);
        assert_eq!(ids(&app, Some(0), None, None, Some("active")), [l, j2]);
        // without the cursor the answer is unchanged: active (holders by grant time), then history
        assert_eq!(ids(&app, None, None, None, None), [l, j2, j1]);
    }
}
