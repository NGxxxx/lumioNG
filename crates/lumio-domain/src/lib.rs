//! Pure logic ported from `legacy/web/src/lib/domain`. No Slint, no tokio, no MongoDB driver.
mod js_compat;

// Wave 2: query/console/io
pub mod bulk;
pub mod completion;
pub mod destructive_counts;
pub mod explain_plan;
pub mod export_plan;
pub mod exporter;
pub mod import_batch;
pub mod import_plan;
pub mod index_advisor;
pub mod index_usage;
pub mod indexes;
pub mod json_schema_model;
pub mod mongo_ops;
pub mod mongosh;
pub mod mongosh_literal;
pub mod pipeline_complete;
pub mod pipeline_stages;
pub mod query_complete;
pub mod query_history;
pub mod query_statement;
pub mod query_templates;
pub mod query_tree;
pub mod queryseq;
pub mod script_outcome;
pub mod script_scan;
pub mod skeleton;
pub mod stage_forms;

// Phase 4: grid
pub mod bsonnum;
pub mod bsontree;
pub mod cell_preview;
pub mod celledit;
pub mod colwidth;
pub mod doc;
pub mod docid;
pub mod docparse;
pub mod edit_tree;
pub mod extjson;
pub mod field_info;
pub mod grid;
pub mod grid_nav;
pub mod grid_view;
pub mod keyset;
pub mod paging;
pub mod pending_edits;
pub mod schema;
pub mod selection;
pub mod tree_flatten;
pub mod undo;

// Phase 3: connections
pub mod breadcrumb;
pub mod connect_plan;
pub mod connection_diag;
pub mod connection_error;
pub mod connections;
pub mod connuri;
pub mod environment;
pub mod js;
pub mod namespaces;
pub mod nsfilter;
pub mod recency;
pub mod secret;
pub mod session;
pub mod uri;
pub mod vault;

// Wave 2: filters/refs/server
pub mod about_info;
pub mod atlas;
pub mod audit;
pub mod change_events;
pub mod chip_text;
pub mod collection_metadata;
pub mod command_log_budget;
pub mod commands;
pub mod compare;
pub mod confirm_policy;
pub mod csfle;
pub mod diagram_layout;
pub mod doc_diff;
pub mod filter;
pub mod filter_chips;
pub mod filter_history;
pub mod gridfs_bucket;
pub mod gridfs_files;
pub mod gridfs_preview;
pub mod host;
mod json_util;
pub mod local_time;
pub mod mcp;
pub mod menu_placement;
pub mod palette;
pub mod plural;
pub mod prefs_migration;
pub mod profile_entries;
pub mod raf_throttle;
pub mod ref_inference;
pub mod ref_target;
pub mod search;
pub mod server_health;
pub mod server_metrics;
pub mod shortcuts;
pub mod stats;
pub mod timing;
pub mod toolbar_layout;
pub mod topology;
pub mod users;
pub mod view_presets;
pub mod workspace_snapshot;

// Phase 2: shell
pub mod theme;
pub mod ui_size;
