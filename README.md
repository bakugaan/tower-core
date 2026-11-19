# tower-core

The shared kernel for Philip's local data apps: one Rust workspace of five crates that every app on the
platform compiles against, plus `tower-queue`, the machine-wide admission daemon.

| Crate | What it is |
|---|---|
| `tower-core` | SQLite store (WAL, one writer + readers), entity registry assembled from modules, the write door (`write`: version check, audit log, undo, batches), views, prefs, query, wiki generator, the module contract (`module.rs`), the app identity (`app.rs`) |
| `tower-files` | content-addressed file store, thumbnails, image/video conversion |
| `tower-auth` | users, argon2 passwords, sessions, CSRF tokens |
| `tower-web` | the HTTP shell (axum): auth, REST over the registry, SSE, wiki, `/api/m/<id>` module nesting, the embedded UI frame (`ui/`) |
| `tower-mcp` | the stdio MCP server (JSON-RPC 2.0) with the kernel's tools |
| `tower-queue` | admission queue (ADR 0016 §5): lib = wire types, pure scheduler, HTTP caller (`blocking` / `async` features); bin `tower-queued` = daemon (axum `127.0.0.1:8799`, SQLite `~/.local/share/tower-queue/queue.db`, `nvidia-smi` reality check, lease release hooks) + CLI (`run --needs … -- <cmd>`, `lease …`). Resources: `~/.config/tower-queue/resources.toml`. Contract: `zwerk-doc/platform/queue-contract.md`. Deployed as user unit `tower-queue.service` from `data/bin/tower-queued` (gitignored) |

An app is its own repo: a server binary, an MCP binary and its module crates. It hands the kernel its
identity (`tower_core::app::App` + `tower_web::AppSpec`: name, env prefix, binary prefix, port, DB file, doc
dir, brand) and its modules (`tower_core::module::Module`).

- **Module contract:** `crates/tower-core/src/module.rs` is the source of truth; summary and the architecture
  docs live in the platform docs (`~/cmd-center/projects/zwerk-doc/platform/module-contract.md`,
  `architecture.md`, `development.md`), decisions in its `decisions/` (ADR 0016: one kernel, two module families).
- **No app vocabulary:** the kernel names no app and no business concept. `cargo test -p tower-core --test purity`
  fails on an app name in any file of the five crates (comments included, no allow-list) and on business words
  in code, migrations and UI.

## Using it from an app

```toml
[workspace.dependencies]
tower-core = { git = "file:///home/julian/projects/tower-core", tag = "v0.1.0" }
tower-web  = { git = "file:///home/julian/projects/tower-core", tag = "v0.1.0" }
```

Kernel change loop: edit here → `cargo test --workspace` → commit → tag `v0.x.y` (never move a tag) → bump the
tag in each app that wants it (`cargo update -p tower-core`) → test → deploy that app.

## Licence

No licence yet — local only. Nothing in this repo is published; a publish decision comes first.
