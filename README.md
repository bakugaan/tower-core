# tower-core

The Rust kernel of the Tower stack, shipped as crates: core types and
schema/`Entity` tables, auth, the queue scheduler, file serving, the MCP
bridge, and the shared web UI framework (`tower-web`, whose `app.css`/`app.js`
the apps inherit).

Part of a four-repo system: **tower-core** → **tower-modules** → **triebwerk** /
**zwerk**. Everything runs on a single Arch machine ("the Tower").
