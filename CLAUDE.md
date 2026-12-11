# LumioNG — Structure & Conventions

MongoDB GUI, **pure Rust, native UI with Slint** (no webview). Positioning: lightweight, fast, table-first.
Up to 0.6.0 it was a Tauri + SvelteKit app; that source is kept only in git, at tag `v0.6.0`.
Architecture: `docs/ARCHITECTURE.md`; build, packaging and releases: `docs/BUILDING.md`.

---

## Workspace layout — one-way dependencies

```
crates/
  lumio-core/     # backend, UI-free: MongoDB, script (QuickJS), MCP, vault, audit, import/export, tunnels
    src/core.rs   #   Core: managed state, Paths, EventSink, URL opener (the former Tauri AppHandle)
    src/services/ #   one file per domain = the former Tauri commands, same names and parameters
  lumio-domain/   # PURE logic (ported from the 0.6.0 src/lib/domain). No Slint, no tokio.
  lumio-editor/   # code editor widget (ropey + tree-sitter), `.slint` library `@lumio-editor`
  lumio-grid/     # virtualized data grid + DocStore, `.slint` library `@lumio-grid`
  lumio-ui/       # the .slint UI (ui/) + po/ catalogs (en/vi.json from 0.6.0, extra.json, generated vi .po)
  lumio-app/      # the binary `lumio-ng`: controllers (ported stores), core↔UI bridge
```

**Dependency direction (must not be violated):** `lumio-app → {lumio-ui, lumio-editor, lumio-grid, lumio-core, lumio-domain}`,
`lumio-ui → {lumio-grid, lumio-editor}` (only for their `.slint` libraries), `lumio-editor → lumio-domain`,
`lumio-grid → lumio-domain`. `lumio-domain` depends on nothing of ours. Slint types appear only in
`lumio-ui`, `lumio-app`, `lumio-editor` and `lumio-grid`; `lumio-core` never depends on Slint. `lumio-ui` holds no Rust
logic (just `slint::include_modules!()`); `lumio-app` names its items as `crate::X` through `use lumio_ui::*;`.

**Threading:** Slint owns the main thread; async work runs on a tokio runtime owned by `lumio-app`.
UI → core: spawn the service future on the runtime. Core → UI: `slint::invoke_from_event_loop` /
`Weak::upgrade_in_event_loop`. Never block the UI thread on I/O.

**Porting rule:** when porting 0.6.0 behaviour (`git show v0.6.0:src/lib/…`), port its `.test.ts`
cases to Rust tests in the same change, and keep `prefs.json` key names unchanged (users upgrade from 0.6.0).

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
- The generated UI crate (`lumio-ui`) needs ≈ 6 GB in one rustc: on a 16 GB machine limit parallelism
  (`CARGO_BUILD_JOBS=2`) and run clippy per crate.
- Icons are vector paths from `crates/lumio-ui/ui/icons.slint` (`Icon`, `IconText`, the widgets' `icon` / `caret`), never symbol
  characters (▾ ✓ ✕ ⚠…): the bundled Geist fonts lack them and the system fallback differs per OS.
- `crates/lumio-ui/ui/messages.slint` is generated (`scripts/messages_slint.sh`); new message keys go in
  `crates/lumio-ui/po/extra.json` (then `scripts/messages_to_po.sh`).
- `docs/MONGOSH_COMPAT.md` is generated: `UPDATE_COMPAT_DOC=1 cargo test -p lumio-core prelude_compat_doc_is_in_sync`.
