# LumioNG Architecture

This document describes how LumioNG is put together: the crates and the direction of their
dependencies, the threading model, the data contract, and how the main features (query console,
pipeline builder, import / export, change streams, the built-in MCP server) flow through those
layers. The day-to-day coding rules live in [`CLAUDE.md`](../CLAUDE.md); building and packaging in
[`BUILDING.md`](BUILDING.md); this is the map.

LumioNG is **one native process written in Rust** with a [Slint](https://slint.dev) UI: there is no
webview and no IPC. (Up to 0.6.0 it was a Tauri app with a SvelteKit frontend; that code is kept
only in git, at tag `v0.6.0`.)

## 1. Big picture

```mermaid
flowchart LR
  subgraph App["lumio-app (binary lumio-ng)"]
    UI["lumio-ui: ui/*.slint (generated)"] <--> CTL[controllers/*]
    CTL --> BR[bridge: tokio runtime and UI thread]
  end
  GRID[lumio-grid: data grid widget]
  ED[lumio-editor: code editor widget]
  DOM[lumio-domain: pure logic]
  subgraph Core["lumio-core (no UI)"]
    SVC[services/*] --> ST[AppState: sessions, cancel flags, watches]
    SVC --> CONV[bson_json / json_bson]
    ST --> DRV[mongodb driver]
    SCR[script/ QuickJS engine] --> DRV
    MCP[mcp/ local MCP server] --> ST
  end
  UI --> GRID
  UI --> ED
  CTL --> DOM
  ED --> DOM
  BR --> SVC
  DRV <--> DB[(MongoDB)]
  AI[AI client: Claude, Cursor, VS Code] -- "HTTP JSON-RPC (127.0.0.1)" --> MCP
```

### Crates and dependency direction

```
crates/
  lumio-core/     backend, UI-free: MongoDB, script (QuickJS), MCP, vault, audit, import/export, tunnels
    src/core.rs   Core: managed state, Paths, event sink, URL opener
    src/services/ one file per domain (the former Tauri commands, same names and parameters)
  lumio-domain/   pure logic (parsing, transforms, inference, planning). No Slint, no tokio.
  lumio-grid/     virtualized data grid widget (.slint library + Rust glue: table, tree, JSON views)
  lumio-editor/   code editor widget (ropey buffer, tree-sitter highlighting, IME, completion, search)
  lumio-ui/       ui/*.slint + po/ catalogs compiled to Rust (generated components, globals, structs)
  lumio-app/      the binary: controllers (state + actions per screen), core/UI bridge
```

Dependencies point one way: `lumio-app -> {lumio-ui, lumio-core, lumio-domain, lumio-grid, lumio-editor}`,
`lumio-ui -> {lumio-grid, lumio-editor}` (their `.slint` libraries), `lumio-editor -> lumio-domain`;
`lumio-domain` depends on no crate of ours. Slint types appear only in `lumio-ui`, `lumio-app` and the
widget crates; `lumio-core` never depends on Slint. The widget crates publish their `.slint` folder
(`links` + `DEP_*_UI_DIR`, resolved in `lumio-ui/build.rs`). `lumio-ui` is its own crate so rustc
compiles the large generated UI module apart from the controllers (build memory); `lumio-app`
re-exports it at its root (`use lumio_ui::*;`).

| Concern | Lives in | Why |
|---|---|---|
| Connections, SSH tunnels, TLS, auth | `lumio-core` (`services/connection.rs`, `ssh_tunnel.rs`) | sockets and the official driver |
| Running queries / commands / scripts | `lumio-core` (`services/*`, `script/`) | driver access, cancellation, timeouts |
| BSON / JSON conversion | `lumio-core` (`bson_json.rs`, `json_bson.rs`) | lossless type round-trip |
| Columns, cells, trees, filters, forms, plans | `lumio-domain` | pure functions, unit-tested without a server or a window |
| Screens and their state | `lumio-ui` (`ui/`), `lumio-app` (`src/controllers/`) | Slint components + Rust controllers |
| Preferences | `prefs.json` in the app config dir (`lumio-core/src/prefs.rs`, `lumio-app/src/prefs.rs`); key names unchanged since 0.6.0 | users upgrade from 0.6.0 |
| Connections / saved queries | `lumio-core` (`registry.rs`, `query_library.rs`) in the app config dir | same folders as the Tauri builds (`Paths::for_identifier("LumioNG")`) |
| Saved passwords and passphrases | OS credential store via `secrets.rs` (Keychain / Credential Manager / Secret Service) | never written to disk in the app's own files when a store is available |

### Threading

- **Slint owns the main thread.** Every model, property and callback is touched there only.
- **Async work runs on a tokio runtime** created in `main.rs` and owned by the app. A controller
  starts work with `Bridge::run(future, done)`: the future (a `lumio-core` service call) runs on the
  runtime, and `done` gets its result back on the UI thread through
  `slint::Weak::upgrade_in_event_loop`. Only plain `Send` data crosses threads.
- **Never block the UI thread on I/O.** Streams (script console output, change streams, import /
  export progress, MCP activity) arrive through `Sink<T>` callbacks and are batched before they
  touch a model (at most once per event-loop turn, or a few times per second).
- Controller state lives behind a `Mutex` (`bridge::lock` recovers from poisoning); widgets that are
  `Rc` (editors, grids) live in thread-local registries on the UI thread.

## 2. The contract: Canonical Extended JSON

Every document crossing the core / UI boundary is a **Canonical Extended JSON** string
(`{"$oid": …}`, `{"$date": {"$numberLong": …}}`, `{"$numberDecimal": …}`…). Canonical (not
Relaxed) is used because it is lossless: an `Int64` stays an `Int64`, a `Decimal128` keeps its
precision, and a document edited in the grid is written back with the same BSON types it was read
with.

- **core → UI:** `bson_json::doc_to_raw` / `bson_to_raw` produce `RawValue`s, so a page of
  documents is handed over as pre-serialized JSON without a second encode.
- **UI → core:** filters, sorts, pipelines and documents are passed as Extended JSON strings and are
  parsed by `json_bson::canonical_string_to_*`.
- Round-trip tests for every BSON type guard this edge (`bson_json.rs`, `json_bson.rs`,
  `lumio-domain/src/extjson.rs`, `lumio-domain/src/bsonnum.rs`, and the tree-editor gate in
  `lumio-app/src/controllers/docs`).

## 3. UI layering (`lumio-ui` + `lumio-app`)

```
crates/lumio-ui/
  ui/app.slint          the window: menu bar, sidebar, tab strips, status bar, dialogs
  ui/components/        shell pieces (session manager, connection form, collection view, dialogs...)
  ui/screens/           docs/ (document form, import/export, admin), query/, server/ (host, GridFS,
                        watch, compare, tools)
  ui/messages.slint     generated from the message catalog (scripts/messages_slint.sh)
  po/                   en.json / vi.json (0.6.0 catalogs) + extra.json → Vietnamese catalog
                        (vi/LC_MESSAGES/lumio-ui.po, generated, scripts/messages_to_po.sh)
crates/lumio-app/
  src/controllers/      one controller per screen: state, actions, async calls, model building
  src/bridge.rs         Bridge: tokio handle + Core + weak window
```

- Each screen exposes a Slint `global` (`QueryUi`, `ServerUi`, `DocsUi`...) with properties and
  callbacks; its controller wires the callbacks in `wire()` and pushes state to the window. Logic
  that does not need the window goes into `lumio-domain`, where it is tested.
- **Tabs:** collection tabs, server tabs (Host, GridFS, Watch, Compare, Tools) and query tabs have
  their own strips; a shown server or query tab covers the content area.
- **Translations:** the 0.6.0 message keys are kept; the `po/` catalogs are compiled into the binary
  and the language is switched at run time.
- **Tests:** a headless window test (`src/ui_tests.rs`, Slint testing backend) drives the real
  window through accessible labels; pure logic is tested in the crate that owns it.

### State and memory

- Grid pages are kept as Extended JSON text in one arena (`lumio_grid::DocStore`); visible rows are
  parsed on demand with a small LRU, so 25 000 documents cost tens of MB, not hundreds.
- The grid virtualizes **rows and columns**, so render cost depends on the viewport, not on the
  result size.

## 4. Backend structure (`lumio-core`)

```
crates/lumio-core/src/
  core.rs           Core: managed state (AppHandle / State / Channel-shaped API), Paths, event sink
  state.rs          AppState: sessions (client, read-only flag, SSH tunnel), cancel flags, watches
  error.rs          AppError -> { kind, message }; no unwrap in services
  bson_json.rs      BSON -> Canonical Extended JSON
  json_bson.rs      Canonical Extended JSON -> BSON
  registry.rs       saved connection profiles (connections.json)
  secrets.rs vault.rs   connection secrets in the OS credential store / master-password vault
  services/         one file per domain (the former Tauri commands)
    connection.rs   connect / disconnect / namespaces / saved profiles / SSH host keys
    query.rs        find pages, aggregate, count, distinct, explain
    mutation.rs     insert / replace / update / delete (one and many)
    admin.rs index.rs users.rs server.rs stats.rs   DDL, indexes, users & roles, server status
    import_export.rs csv.rs sql.rs gridfs.rs         streamed jobs with progress sinks
    script.rs       runs the query console through the QuickJS engine
    watch.rs profiler.rs                             change streams, live profiler
    mcp.rs          on/off + session list for the built-in MCP server
  script/           sandboxed JavaScript (rquickjs) with a mongosh-like host API
  mcp/              local MCP server (HTTP transport + tool implementations)
  *_import.rs *_export.rs *_stream.rs   format-specific streaming readers/writers
```

Conventions:

- Get a client with `state.client(session_id).await?`; write services use
  `state.writable_client(...)`, which enforces the connection's read-only flag, wrapped in
  `state.audited(...)`; data that must never be decrypted (MCP, compare / sync) uses `state.raw_client`.
- Long operations take a **cancel flag** scoped per session (`CancelScope::Interactive` for grid /
  console work, `CancelScope::Job` for imports, exports and downloads) so Stop in one place never
  aborts the other.
- Streaming work (exports, imports, change streams, MCP activity) reports through `Sink<T>`
  (the former `tauri::ipc::Channel`), batched to avoid one UI update per event.

## 5. Feature flows

### Query console

The Query tab's editor (`lumio-editor`) holds a mongosh-style script. `services/script.rs` runs it in a fresh QuickJS
context (`script/engine.rs`) whose host functions (`script/host/*`) map `db.coll.find(…)`,
`aggregate`, writes and admin helpers onto the driver, honouring the session's read-only flag, a
timeout and the cancel flag. The outcome (documents, counts, write results, printed output) comes
back as one structured value that `lumio_domain::script_outcome` and
`lumio-app/src/controllers/query/outcome.rs` turn into result views (Grid / Tree / JSON / Console /
Explain). Finished runs are recorded in the query history and the command log.

### Pipeline builder

The builder (`lumio-app/src/controllers/query/builder.rs`, `ui/screens/query/builder_view.slint`)
is a two-way view of an `aggregate([...])` script:

- `lumio_domain::pipeline_stages` parses the script into stages and regenerates it after every edit.
- Each stage type with a form has a **codec** in `lumio_domain::stage_forms` (`parse` / `build` /
  `summarize`). A codec only accepts bodies it can rebuild *exactly*; anything else falls back to the
  JSON editor, so the builder never silently rewrites a pipeline.
- Selecting a card previews the pipeline up to that stage. Stages that write (`$out`, `$merge`) are
  never run by previews.
- Templates, next-step suggestions and warnings are pure functions in `stage_forms` with their own
  tests. Every card shows how many documents leave it (the pipeline up to the card plus `$count`).

### Import / export

Exports and imports are background jobs (`lumio-app/src/controllers/server/jobs.rs`) that stream
through `lumio-core` in chunks, report progress through a `Sink`, and can be cancelled. Formats: JSON / JSONL, CSV, BSON (mongodump-compatible
`.bson`), and SQL `INSERT` statements.

### Change streams and profiler

The Watch tab opens a change stream (collection, database or deployment) or tails the profiler, and
receives batched events through a `Sink` until it is stopped or its session closes.

### Saved connection secrets

Profiles live in `connections.json`; their secrets (password, certificate-key password, SSH
password, SSH key passphrase) live in the OS credential store — macOS Keychain, Windows Credential
Manager, or the Secret Service on Linux (gnome-keyring, KWallet) — one credential per connection
(service `LumioNG`, account `connection-<id>`), through the `keyring` crate.

- **Transparent to the UI:** the registry services fill the secrets back in on load and take
  them out on save (`secrets::fill` / `secrets::sync`). A profile
  carries `secretsInKeychain` so the file says where its secrets are.
- **Migration:** a file written by an older version is moved to the store on first load.
- **Fallback:** with no usable store (no Secret Service, unlock prompt dismissed, store locked),
  secrets stay in the file, sealed by the master-password vault (`vault.rs`) once it is set up and
  obfuscated until then; after the first failure the store is left alone
  until the next launch so the user isn't prompted on every action. A credential that can't be read
  is never deleted by an unrelated save. The connection form shows which mode is active.

## 6. Built-in MCP server

LumioNG can act as a **Model Context Protocol** server so an AI assistant can explore and query the
connections the user already has open. It is off by default and toggled from **Tools → MCP server**.

```mermaid
sequenceDiagram
  participant AI as AI client
  participant H as mcp/http.rs
  participant P as mcp/mod.rs (JSON-RPC)
  participant T as mcp/tools.rs
  participant S as AppState
  AI->>H: POST /mcp  (Authorization: Bearer …)
  H->>P: origin + token checks, parse JSON
  P->>T: tools/call {name, arguments}
  T->>S: client(session) → driver
  S-->>T: documents
  T-->>P: Relaxed Extended JSON text (capped)
  P-->>AI: JSON-RPC result
  P-->>App: Activity (Sink) → Tools → MCP settings
```

- **Transport:** MCP Streamable HTTP in its JSON-response form — `POST /mcp` with one JSON-RPC
  message (or a batch), `202` for notifications, `405` for `GET`/`DELETE` (no server-initiated
  stream, no stateful sessions). Protocol versions `2025-06-18`, `2025-03-26` and `2024-11-05` are
  negotiated. It is a deliberately small hand-written HTTP/1.1 reader (`mcp/http.rs`) — one request
  per connection, `Content-Length` bodies, size and time limits — so the feature adds no
  dependencies.
- **Security:** binds `127.0.0.1` only; every request needs the bearer token (constant-time
  compare); a browser `Origin` that is not local is refused (DNS-rebinding guard).
- **What is exposed:** only connections that are open in the app, as the UI lists them
  (`mcp_set_sessions`), addressed by id or label.
- **Tools:** `list_connections`, `list_databases`, `list_collections`, `find`, `aggregate`,
  `count_documents`, `collection_schema`, `list_indexes`, `explain`; with **Allow writes** on, also
  `insert_documents`, `update_documents`, `delete_documents`. Writes are refused on read-only
  connections and on connections labelled *production*, and updates / deletes require a non-empty
  filter. `$out` / `$merge` count as writes.
- **Limits:** at most 100 documents per call, a 30 s server-side `maxTimeMS`, and output capped at
  200 KB with a note telling the model to narrow its query.

See [`MCP.md`](MCP.md) for setup instructions per client.

## 7. Testing

| Gate | Command | Scope |
|---|---|---|
| All tests | `cargo test --workspace` | domain logic, conversions, parsers, script engine, MCP, widgets, headless window test |
| Lints | `cargo clippy --workspace --all-targets -- -D warnings` | CI fails on warnings |
| Editor embedding | `cargo test --offline --manifest-path crates/lumio-editor/host-check/Cargo.toml` | the editor widget binds from another crate |
| Live-server tests (opt-in) | `cargo test -p lumio-core -- --ignored` | needs MongoDB at `LUMIO_TEST_MONGO_URI` (default `mongodb://localhost:27017`) |
| mongosh compat doc | `UPDATE_COMPAT_DOC=1 cargo test -p lumio-core prelude_compat_doc_is_in_sync` | regenerates `docs/MONGOSH_COMPAT.md` |
