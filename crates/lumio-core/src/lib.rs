// Services keep the parameter lists of the former Tauri commands (one parameter per argument).
#![allow(clippy::too_many_arguments)]
// Tests use literals like 3.14 as ordinary sample values, not as approximations of PI.
#![cfg_attr(test, allow(clippy::approx_constant))]
pub mod atlas;
pub mod audit;
pub mod bson_import;
pub mod bson_json;
pub mod command_log_file;
pub mod services;
pub mod compare;
pub mod csfle;
pub mod csfle_guard;
#[cfg(feature = "csfle")]
pub mod csfle_engine;
pub mod csv_export;
pub mod csv_import;
pub mod error;
pub mod json_bson;
pub mod json_import;
pub mod json_stream;
pub mod http_client;
pub mod http_proxy_tunnel;
pub mod known_hosts;
pub mod logging;
pub mod mcp;
pub mod oidc_human;
pub mod prefs;
pub mod proxy;
pub mod query_library;
pub mod redact;
pub mod registry;
pub mod script;
pub mod secrets;
pub mod sql_export;
pub mod sql_import;
pub mod sql_stream;
pub mod ssh_tunnel;
pub mod state;
pub mod util;
pub mod value_infer;
pub mod vault;

pub mod core;
pub mod events;
pub mod paths;
pub mod sink;

pub use crate::core::Core;
pub use crate::events::{CoreEvent, EventSink};
pub use crate::paths::Paths;
pub use crate::sink::Sink;
