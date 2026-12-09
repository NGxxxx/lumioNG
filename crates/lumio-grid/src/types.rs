//! The Rust side of the `.slint` type contract (see the header of `ui/data_grid.slint`).
//!
//! Slint maps an anonymous struct to a tuple of its fields **sorted by field name**. These aliases
//! spell out that order; the comment on each alias lists the Slint field names in tuple order.
//! Only built-in types appear here, so the glue compiles without any host-generated type.
use lumio_domain::cell_preview::{Align, CellPreview};
use lumio_domain::extjson::BsonType;
use slint::SharedString;

/// `{col, follow, kind, pending, pinned, right, text, w, x}` — one drawn table cell. `follow`: the
/// cell holds a reference the "→" button can follow (`ref_target::followable_value`).
pub type CellData = (i32, bool, i32, bool, bool, bool, SharedString, f32, f32);

/// `{badge, col, pinned, sort, sort-rank, title, w, x}` — one header cell.
pub type HeaderData = (SharedString, i32, bool, i32, i32, SharedString, f32, f32);

/// `{content-w, cursor-col, cursor-row, fixed-w, row-h, row-offset, rownum-w, scroll-seq, scroll-x, scroll-y}`
/// — scalar view state, exposed as a one-row model so a host never has to route scalars.
/// `scroll-x/y` are a scroll *request*, applied by the component whenever `scroll-seq` changes.
pub type StateData = (f32, i32, i32, f32, f32, i32, f32, i32, f32, f32);

/// `{col, row, saving, text}` — the table cell open in the inline editor (`row` -1: none; `col`
/// display index, -1 when hidden; `text` the draft to start from).
pub type EditData = (i32, i32, bool, SharedString);

/// `{depth, expandable, key, kind, meta, open, text}` — one Tree view row.
pub type TreeRowData = (i32, bool, SharedString, i32, SharedString, bool, SharedString);

/// `{index, lines, text}` — one JSON view block (a document).
pub type JsonRowData = (i32, i32, SharedString);

/// `{col, h, kind, mods, row, text, w, x, y}` — the single event callback's argument.
pub type EventData = (i32, f32, i32, i32, i32, SharedString, f32, f32, f32);

/// Event kinds sent by the components (`kind` of [`EventData`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// Scroll position / viewport size changed: x, y = scroll offsets, w, h = viewport size.
    Viewport,
    /// Left button down on a table row: row, x = content x, w = horizontal scroll.
    CellPress,
    /// Double click: row (+ x/w like `CellPress` in the table).
    CellDouble,
    /// Right button down on a table row: like `CellPress`, text = "screenX,screenY".
    CellContext,
    /// Header click: col (display index), mods.
    HeaderClick,
    /// Header right click: col, x/y window position.
    HeaderContext,
    /// Column resize drag: col, w = new width.
    Resize,
    /// Column dropped after a header drag: col, x = drop centre (header x space).
    Move,
    /// Key press: text (Slint key text), mods.
    Key,
    /// Column resize finished: col.
    ResizeEnd,
    /// The copy button of a table cell (ObjectId cells, 0.6.0 `cell-copy`): row, col.
    CellCopy,
    /// The "→" follow button of a reference cell (0.6.0 `ref-go`): row, col, x/y = window position
    /// of the button's bottom-left corner (where the reference menu opens).
    CellFollow,
    /// Inline editor Enter: text = the typed value, mods (Ctrl / Cmd = commit and stay).
    EditCommit,
    /// Inline editor Escape.
    EditCancel,
    /// Inline editor lost focus: text = the typed value.
    EditBlur,
    /// Inline editor text changed: text.
    EditChanged,
    /// Tree: expand/collapse row.
    Toggle,
    /// Tree/JSON: left button down on a row: row, mods.
    RowPress,
    /// Tree/JSON: right button down: row, x/y window position.
    RowContext,
    Unknown(i32),
}

impl EventKind {
    pub fn from_i32(k: i32) -> Self {
        match k {
            1 => Self::Viewport,
            2 => Self::CellPress,
            3 => Self::CellDouble,
            4 => Self::CellContext,
            5 => Self::HeaderClick,
            6 => Self::HeaderContext,
            7 => Self::Resize,
            8 => Self::Move,
            9 => Self::Key,
            10 => Self::ResizeEnd,
            11 => Self::CellCopy,
            12 => Self::CellFollow,
            13 => Self::EditCommit,
            14 => Self::EditCancel,
            15 => Self::EditBlur,
            16 => Self::EditChanged,
            20 => Self::Toggle,
            21 => Self::RowPress,
            22 => Self::RowContext,
            other => Self::Unknown(other),
        }
    }
}

/// Modifier keys of an event (`mods` bitfield: 1 ctrl, 2 shift, 4 alt, 8 meta).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Mods {
    pub fn from_bits(b: i32) -> Self {
        Mods { ctrl: b & 1 != 0, shift: b & 2 != 0, alt: b & 4 != 0, meta: b & 8 != 0 }
    }
    /// Ctrl, or Cmd on macOS (the legacy grid treated both as the "mod" key).
    pub fn command(self) -> bool {
        self.ctrl || self.meta
    }
}

/// A decoded [`EventData`].
#[derive(Debug, Clone, PartialEq)]
pub struct GridEvent {
    pub kind: EventKind,
    pub row: i32,
    pub col: i32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub mods: Mods,
    pub text: SharedString,
}

impl From<EventData> for GridEvent {
    fn from((col, h, kind, mods, row, text, w, x, y): EventData) -> Self {
        GridEvent { kind: EventKind::from_i32(kind), row, col, x, y, w, h, mods: Mods::from_bits(mods), text }
    }
}

/// Kind code drawn by the components (colour class), from a cell preview's BSON type.
pub mod kind {
    pub const OTHER: i32 = 0;
    pub const STRING: i32 = 1;
    pub const NUMBER: i32 = 2;
    pub const BOOL: i32 = 3;
    pub const DATE: i32 = 4;
    pub const NULL: i32 = 5;
    pub const MISSING: i32 = 6;
    pub const OBJECT_ID: i32 = 7;
    pub const CONTAINER: i32 = 8;
    /// A `status` string drawn as a pill (0.6.0 `statusPill`): neutral, then per hue.
    pub const PILL: i32 = 9;
    pub const PILL_GREEN: i32 = 10;
    pub const PILL_YELLOW: i32 = 11;
    pub const PILL_BLUE: i32 = 12;
    pub const PILL_RED: i32 = 13;
}

/// 0.6.0 ResultGrid: a string in the top-level `status` column is a pill coloured by `theme::status_pill`.
pub fn status_kind(path: &str, kind: i32, text: &str) -> i32 {
    use lumio_domain::theme::{status_pill, ColorRef, Hue};
    if path != "status" || kind != kind::STRING {
        return kind;
    }
    match status_pill(text).color {
        ColorRef::Hue(Hue::Green) => kind::PILL_GREEN,
        ColorRef::Hue(Hue::Yellow) => kind::PILL_YELLOW,
        ColorRef::Hue(Hue::Blue) => kind::PILL_BLUE,
        ColorRef::Hue(Hue::Red) => kind::PILL_RED,
        _ => kind::PILL,
    }
}

/// Colour class of a value type; `None` = missing field.
pub fn kind_code(t: Option<BsonType>) -> i32 {
    use BsonType as B;
    match t {
        None => kind::MISSING,
        Some(B::String | B::Symbol | B::Code) => kind::STRING,
        Some(B::Int | B::Long | B::Double | B::Decimal) => kind::NUMBER,
        Some(B::Bool) => kind::BOOL,
        Some(B::Date | B::Timestamp) => kind::DATE,
        Some(B::Null | B::Undefined) => kind::NULL,
        Some(B::ObjectId) => kind::OBJECT_ID,
        Some(B::Object | B::Array) => kind::CONTAINER,
        Some(_) => kind::OTHER,
    }
}

/// `(kind, right-aligned)` of a preview.
pub fn preview_style(p: &CellPreview) -> (i32, bool) {
    (kind_code(p.kind), p.align == Align::Right)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_strings_are_pills_like_0_6_0() {
        assert_eq!(status_kind("status", kind::STRING, "paid"), kind::PILL_GREEN);
        assert_eq!(status_kind("status", kind::STRING, "pending"), kind::PILL_YELLOW);
        assert_eq!(status_kind("status", kind::STRING, "shipped"), kind::PILL_BLUE);
        assert_eq!(status_kind("status", kind::STRING, "cancelled"), kind::PILL_RED);
        assert_eq!(status_kind("status", kind::STRING, "refunded"), kind::PILL);
        assert_eq!(status_kind("status", kind::NUMBER, "1"), kind::NUMBER);
        assert_eq!(status_kind("state", kind::STRING, "paid"), kind::STRING);
        assert_eq!(status_kind("a.status", kind::STRING, "paid"), kind::STRING);
    }

    #[test]
    fn event_tuple_decodes_in_sorted_field_order() {
        let ev: EventData = (3, 40.0, 7, 2 | 8, 12, "k".into(), 130.0, 1.5, 2.5);
        let e = GridEvent::from(ev);
        assert_eq!(e.col, 3);
        assert_eq!(e.h, 40.0);
        assert_eq!(e.kind, EventKind::Resize);
        assert_eq!(e.mods, Mods { ctrl: false, shift: true, alt: false, meta: true });
        assert!(e.mods.command());
        assert_eq!(e.row, 12);
        assert_eq!(e.text, "k");
        assert_eq!((e.w, e.x, e.y), (130.0, 1.5, 2.5));
    }

    #[test]
    fn kind_codes() {
        assert_eq!(kind_code(None), kind::MISSING);
        assert_eq!(kind_code(Some(BsonType::Long)), kind::NUMBER);
        assert_eq!(kind_code(Some(BsonType::Array)), kind::CONTAINER);
        assert_eq!(kind_code(Some(BsonType::Regex)), kind::OTHER);
        assert_eq!(EventKind::from_i32(99), EventKind::Unknown(99));
    }
}
