//! App-wide events the core raises without being asked (e.g. a CSFLE read fell back to ciphertext).
use crate::sink::Sink;

/// `name` keeps the event names the webview listened to (`csfle-decrypt-unavailable`, `csfle-decrypt-ok`).
#[derive(Clone, Debug, PartialEq)]
pub struct CoreEvent {
    pub name: String,
    pub payload: serde_json::Value,
}

pub type EventSink = Sink<CoreEvent>;
