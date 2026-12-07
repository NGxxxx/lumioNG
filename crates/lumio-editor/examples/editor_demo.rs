//! Interactive prototype of the editor widget.
//!
//! `cargo run -p lumio-editor --example editor_demo [-- --light] [-- --lines N]`
//!
//! `--lines N` appends N generated mongosh lines to stress scrolling/highlighting.

use lumio_editor::completion::{CompletionItem, CompletionResult};
use lumio_editor::theme::EditorTheme;
use lumio_editor::ui::EditorDemo;
use slint::ComponentHandle;

const SAMPLE: &str = r#"// Vietnamese IME test: gõ "tiếng Việt" bằng telex ở đây ->
const minAge = 30;
db.users.find({ age: { $gt: minAge }, tên: "Nguyễn Văn A" }).sort({ name: 1 }).limit(20);

db.orders.aggregate([
  { $match: { status: "A", total: { $gte: 100 } } },
  { $group: { _id: "$cust_id", total: { $sum: "$amount" } } },
  { $sort: { total: -1 } },
]);

function bump(id) {
  return db.counters.updateOne({ _id: id }, { $inc: { seq: 1 } }, { upsert: true });
}
"#;

fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().collect();
    let light = args.iter().any(|a| a == "--light");
    let extra: usize = args
        .iter()
        .position(|a| a == "--lines")
        .and_then(|i| args.get(i + 1))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let mut text = SAMPLE.to_string();
    for i in 0..extra {
        text.push_str(&format!("db.c{i}.find({{ n: {i}, s: \"dòng {i}\" }});\n"));
    }

    let ui = EditorDemo::new()?;
    // ASSUMPTION: "JetBrains Mono" is installed (it is on the dev machine; the legacy --mono stack
    // lists it). Slint 1.19 resolves the family by name; a generic "monospace" is not mapped.
    ui.set_font_family("JetBrains Mono".into());
    let theme = if light { EditorTheme::light() } else { EditorTheme::dark() };
    let editor = lumio_editor::attach_code_editor!(&ui, EditorDemo, &text, theme);

    let weak = ui.as_weak();
    editor.on_change(move |core| {
        if let Some(ui) = weak.upgrade() {
            let sel = core.buffer.selection();
            let (l, c) = core.buffer.char_to_line_col(sel.head);
            let status = format!(
                "Ln {}, Col {}  |  {} lines  |  sel {}  |  preedit {:?}",
                l + 1,
                c + 1,
                core.buffer.line_count(),
                sel.to() - sel.from(),
                ui.get_preedit().as_str()
            );
            ui.set_status(status.into());
        }
    });
    // Toy completion source (the app plugs in the queryComplete/pipelineComplete ports): cursor
    // methods after a `.`, replacing the word being typed.
    editor.set_completion_source(Some(Box::new(|text: &str, caret: usize, _explicit: bool| {
        let chars: Vec<char> = text.chars().take(caret).collect();
        let from = chars.iter().rposition(|c| !c.is_alphanumeric()).map_or(0, |i| i + 1);
        if from == 0 || chars[from - 1] != '.' {
            return None;
        }
        let methods = [("find", "cursor"), ("findOne", "document"), ("aggregate", "cursor"), ("sort", "cursor"), ("limit", "cursor")];
        let items = methods.iter().map(|(m, d)| CompletionItem::method(m, Some(d))).collect();
        Some(CompletionResult { from, to: caret, items })
    })));
    let weak = ui.as_weak();
    editor.on_host_command(move |cmd| {
        if let Some(ui) = weak.upgrade() {
            ui.set_status(format!("host command: {cmd:?}").into());
        }
    });
    editor.focus();
    ui.run()
}
