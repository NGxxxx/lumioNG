# LumioNG — Structure & Conventions

MongoDB GUI, **pure Rust, native UI with Slint** (no webview). Positioning: lightweight, fast, table-first.
Migration from the old Tauri + SvelteKit app is in progress — read
`docs/superpowers/plans/2026-12-07-slint-migration-roadmap.md` and `docs/superpowers/HANDOFF.md` first.

---

## Workspace layout — one-way dependencies

```
crates/
  lumio-core/     # backend, UI-free: MongoDB, script (QuickJS), MCP, vault, audit, import/export, tunnels
    src/core.rs   #   Core: managed state, Paths, EventSink, URL opener (the former Tauri AppHandle)
    src/services/ #   one file per domain = the former Tauri commands, same names and parameters
  lumio-domain/   # (Phase 3+) PURE logic ported from legacy/web/src/lib/domain. No Slint, no tokio.
  lumio-editor/   # (Phase 5) code editor widget
  lumio-app/      # (Phase 2+) the binary: .slint UI, controllers (ported stores), core↔UI bridge
legacy/web/       # the old SvelteKit frontend — READ-ONLY porting reference, deleted in Phase 9
```

**Dependency direction (must not be violated):** `lumio-app → {lumio-editor, lumio-core, lumio-domain}`,
`lumio-editor → lumio-domain`. `lumio-domain` depends on nothing of ours. Slint types appear only in
`lumio-app` and `lumio-editor`; `lumio-core` never depends on Slint.

**Threading:** Slint owns the main thread; async work runs on a tokio runtime owned by `lumio-app`.
UI → core: spawn the service future on the runtime. Core → UI: `slint::invoke_from_event_loop` /
`Weak::upgrade_in_event_loop`. Never block the UI thread on I/O.

**Porting rule:** when porting a module from `legacy/web`, port its `.test.ts` cases to Rust tests in the same
change, and keep `prefs.json` key names unchanged (users upgrade from 0.6.0).

---

## Backend conventions (`lumio-core`)
- `Core::new(paths, events)` registers all managed state; services get it as `AppHandle` (= `Core`) and
  `State<'_, T>` (`core.state::<T>()`). Progress streams use `Channel<T>` (= `Sink<T>`).
- **Always get the client** via `state.client(&session_id).await?`. Writes use
  `state.writable_client(&session_id).await?` (enforces read-only) wrapped in `state.audited(...)`; data that must
  never be decrypted (MCP, compare/sync) uses `state.raw_client`.
- `error.rs` `AppError` — no `unwrap` in services.
- `Paths::for_identifier("LumioNG")` must keep resolving to the folders the Tauri builds used (connections,
  prefs, audit chain, keychain service `LumioNG`).
- `bson_json`/`json_bson` are the sharp edges — keep thorough round-trip tests for every BSON type.

---

## Workflow & testing
- Before reporting "done": run and verify **green** (never assume):
  - `cargo test --workspace`
  - `cargo clippy --workspace --all-targets -- -D warnings`
- `docs/MONGOSH_COMPAT.md` is generated: `UPDATE_COMPAT_DOC=1 cargo test -p lumio-core prelude_compat_doc_is_in_sync`.
