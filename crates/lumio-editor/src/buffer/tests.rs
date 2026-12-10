use super::*;

fn buf(s: &str) -> Buffer {
    // `|` marks the caret; `[`…`]` is not used to keep bracket tests unambiguous.
    let pos = s.chars().position(|c| c == '|');
    let text: String = s.chars().filter(|c| *c != '|').collect();
    let mut b = Buffer::new(&text);
    if let Some(p) = pos {
        b.set_cursor(p);
    }
    b
}
fn show(b: &Buffer) -> String {
    let mut t: Vec<char> = b.text().chars().collect();
    let s = b.selection();
    if s.is_empty() {
        t.insert(s.head, '|');
    } else {
        t.insert(s.to(), '>');
        t.insert(s.from(), '<');
    }
    t.into_iter().collect()
}

#[test]
fn insert_delete_multibyte_vietnamese() {
    let mut b = buf("Tiếng Việt|");
    b.insert_text(" có dấu");
    assert_eq!(b.text(), "Tiếng Việt có dấu");
    assert_eq!(b.len_chars(), 17);
    b.backspace();
    assert_eq!(b.text(), "Tiếng Việt có dấ");
    b.set_cursor(3); // after "Tiế"
    b.delete_forward();
    assert_eq!(b.text(), "Tiếg Việt có dấ");
    b.move_left(false);
    b.backspace();
    assert_eq!(show(&b), "T|ếg Việt có dấ");
}

#[test]
fn edits_report_bytes_and_points() {
    let mut b = buf("ệ\nab|");
    b.insert_text("ữ");
    let e = b.take_edits();
    assert_eq!(e.len(), 1);
    let e = e[0];
    // "ệ" = 3 bytes, "\n" = 1, "ab" = 2 → byte 6, row 1 col 2.
    assert_eq!((e.start_char, e.old_end_char, e.new_end_char), (4, 4, 5));
    assert_eq!((e.start_byte, e.old_end_byte, e.new_end_byte), (6, 6, 9));
    assert_eq!(e.start_point, BytePoint { row: 1, column: 2 });
    assert_eq!(e.new_end_point, BytePoint { row: 1, column: 5 });
    assert!(b.take_edits().is_empty());
}

#[test]
fn newline_normalisation() {
    let mut b = Buffer::new("a\r\nb\rc");
    assert_eq!(b.text(), "a\nb\nc");
    assert_eq!(b.line_count(), 3);
    b.set_cursor(b.len_chars());
    b.insert_text("\r\nd");
    assert_eq!(b.text(), "a\nb\nc\nd");
}

#[test]
fn line_col_conversion() {
    let b = buf("ab\nđẹp\n\nx");
    assert_eq!(b.line_count(), 4);
    assert_eq!(b.char_to_line_col(0), (0, 0));
    assert_eq!(b.char_to_line_col(3), (1, 0));
    assert_eq!(b.char_to_line_col(5), (1, 2));
    assert_eq!(b.char_to_line_col(7), (2, 0));
    assert_eq!(b.char_to_line_col(99), (3, 1));
    assert_eq!(b.line_col_to_char(1, 2), 5);
    assert_eq!(b.line_col_to_char(1, 99), 6, "column clamps to line length");
    assert_eq!(b.line_col_to_char(99, 0), 8, "line clamps to last line");
    assert_eq!(b.line_text(1), "đẹp");
    assert_eq!(b.line_len(2), 0);
}

#[test]
fn selection_and_movement() {
    let mut b = buf("hello wor|ld");
    b.move_left(true);
    b.move_left(true);
    assert_eq!(b.selected_text(), "or");
    b.move_right(false);
    assert_eq!(show(&b), "hello wor|ld", "collapses to selection end");
    b.move_line_start(false);
    assert_eq!(b.selection().head, 0);
    b.move_line_end(true);
    assert_eq!(b.selected_text(), "hello world");
}

#[test]
fn home_toggles_between_indent_and_column_zero() {
    let mut b = buf("    foo|");
    b.move_line_start(false);
    assert_eq!(b.selection().head, 4);
    b.move_line_start(false);
    assert_eq!(b.selection().head, 0);
    b.move_line_start(false);
    assert_eq!(b.selection().head, 4);
}

#[test]
fn vertical_movement_keeps_goal_column() {
    let mut b = buf("abcdef|\nab\nabcdefgh");
    b.move_vertical(1, false);
    assert_eq!(b.char_to_line_col(b.selection().head), (1, 2));
    b.move_vertical(1, false);
    assert_eq!(b.char_to_line_col(b.selection().head), (2, 6));
    b.move_vertical(5, false);
    assert_eq!(b.selection().head, b.len_chars());
    b.move_vertical(-10, false);
    assert_eq!(b.selection().head, 0);
}

#[test]
fn word_movement() {
    let mut b = buf("|db.users.find({ age: 1 })");
    b.move_word_right(false);
    assert_eq!(b.selection().head, 2); // "db"
    b.move_word_right(false);
    assert_eq!(b.selection().head, 3); // "."
    b.move_word_right(false);
    assert_eq!(b.selection().head, 8); // "users"
    b.set_cursor(b.len_chars());
    b.move_word_left(false);
    assert_eq!(b.selection().head, b.len_chars() - 2, "skips space then the closing brackets");
    let b2 = buf("café_ngon trời");
    assert_eq!(b2.word_right_of(0), 9);
    assert_eq!(b2.word_at(11), (10, 14));
    assert_eq!(b2.word_left_of(14), 10);
}

#[test]
fn word_movement_stops_at_line_breaks() {
    let b = buf("ab  \n  cd");
    assert_eq!(b.word_right_of(2), 4, "skip spaces, stop before the break");
    assert_eq!(b.word_right_of(4), 5, "the break itself is one step");
    assert_eq!(b.word_left_of(7), 5);
    assert_eq!(b.word_left_of(5), 4);
}

#[test]
fn typing_groups_into_one_undo_step() {
    let mut b = buf("|");
    for c in "hello".chars() {
        b.type_char(c);
    }
    b.type_char(' ');
    b.type_char('x');
    assert_eq!(b.text(), "hello x");
    assert!(b.undo());
    assert_eq!(b.text(), "");
    assert!(!b.undo());
    assert!(b.redo());
    assert_eq!(show(&b), "hello x|");
}

#[test]
fn cursor_move_breaks_typing_group() {
    let mut b = buf("|");
    b.type_char('a');
    b.type_char('b');
    b.move_left(false);
    b.move_right(false);
    b.type_char('c');
    assert_eq!(b.text(), "abc");
    b.undo();
    assert_eq!(b.text(), "ab");
    b.undo();
    assert_eq!(b.text(), "");
}

#[test]
fn backspaces_group_and_undo_restores_selection() {
    let mut b = buf("abcdef|");
    b.backspace();
    b.backspace();
    b.backspace();
    assert_eq!(b.text(), "abc");
    b.undo();
    assert_eq!(show(&b), "abcdef|");
    let mut b = buf("abcdef");
    b.set_selection(1, 4);
    b.insert_text("Z");
    assert_eq!(b.text(), "aZef");
    b.undo();
    assert_eq!(b.text(), "abcdef");
    assert_eq!(b.selection(), Selection::new(1, 4));
}

#[test]
fn delete_forward_groups() {
    let mut b = buf("|abcd");
    b.delete_forward();
    b.delete_forward();
    assert_eq!(show(&b), "|cd");
    b.undo();
    assert_eq!(b.text(), "abcd");
}

#[test]
fn new_edit_clears_redo() {
    let mut b = buf("|");
    b.insert_text("a");
    b.undo();
    assert!(b.can_redo());
    b.insert_text("b");
    assert!(!b.can_redo());
}

#[test]
fn newline_copies_indent_and_indents_after_bracket() {
    let mut b = buf("  foo|");
    b.newline();
    assert_eq!(show(&b), "  foo\n  |");
    let mut b = buf("db.c.find(|");
    b.newline();
    assert_eq!(show(&b), "db.c.find(\n  |");
    let mut b = buf("  x = [|");
    b.newline();
    assert_eq!(show(&b), "  x = [\n    |");
}

#[test]
fn newline_between_brackets_splits_pair() {
    let mut b = buf("find({|})");
    b.newline();
    assert_eq!(show(&b), "find({\n  |\n})");
    b.undo();
    assert_eq!(show(&b), "find({|})");
}

#[test]
fn newline_drops_trailing_spaces_before_caret() {
    let mut b = buf("  a   |");
    b.newline();
    assert_eq!(show(&b), "  a\n  |");
}

#[test]
fn auto_close_brackets_and_quotes() {
    let mut b = buf("|");
    b.type_char('(');
    assert_eq!(show(&b), "(|)");
    b.type_char('{');
    assert_eq!(show(&b), "({|})");
    b.type_char('"');
    assert_eq!(show(&b), "({\"|\"})");
    b.type_char('a');
    b.type_char('"');
    assert_eq!(show(&b), "({\"a\"|})", "steps over the closing quote");
    b.type_char('}');
    b.type_char(')');
    assert_eq!(show(&b), "({\"a\"})|");
}

#[test]
fn no_auto_close_before_word_or_after_word_quote() {
    let mut b = buf("|abc");
    b.type_char('(');
    assert_eq!(show(&b), "(|abc");
    let mut b = buf("don|");
    b.type_char('\'');
    assert_eq!(show(&b), "don'|");
}

#[test]
fn bracket_wraps_selection() {
    let mut b = buf("x = abc");
    b.set_selection(4, 7);
    b.type_char('[');
    assert_eq!(b.text(), "x = [abc]");
    assert_eq!(b.selected_text(), "abc");
}

#[test]
fn backspace_deletes_empty_pair_and_indent_units() {
    let mut b = buf("f(|)");
    b.backspace();
    assert_eq!(show(&b), "f|");
    let mut b = buf("     |x");
    b.backspace();
    assert_eq!(show(&b), "    |x", "to previous indent stop");
    b.backspace();
    assert_eq!(show(&b), "  |x");
}

#[test]
fn word_deletion() {
    let mut b = buf("db.users|");
    b.delete_word_backward();
    assert_eq!(show(&b), "db.|");
    let mut b = buf("|foo bar");
    b.delete_word_forward();
    assert_eq!(show(&b), "| bar");
}

#[test]
fn matching_bracket_before_and_after_caret() {
    let b = buf("f({ a: [1] })|");
    assert_eq!(b.matching_bracket(), Some(BracketMatch { at: 12, partner: Some(1) }));
    let b = buf("f|({ a: [1] })");
    assert_eq!(b.matching_bracket(), Some(BracketMatch { at: 1, partner: Some(12) }));
    let b = buf("f({ a: [1] |");
    assert_eq!(b.matching_bracket(), None);
    let b = buf("(|");
    assert_eq!(b.matching_bracket(), Some(BracketMatch { at: 0, partner: None }));
    let mut b = buf("|(ab)");
    b.cursor_matching_bracket(false);
    assert_eq!(b.selection().head, 3, "before `(` -> before `)`");
    let mut b = buf("(ab)|");
    b.cursor_matching_bracket(false);
    assert_eq!(b.selection().head, 1, "after `)` -> after `(`");
}

#[test]
fn indent_more_and_less() {
    let mut b = buf("a\nb\nc");
    b.set_selection(0, 3); // lines 0..=1
    b.indent_more();
    assert_eq!(b.text(), "  a\n  b\nc");
    assert_eq!(b.selected_text(), "  a\n  b".chars().skip(2).collect::<String>());
    b.indent_less();
    assert_eq!(b.text(), "a\nb\nc");
    b.undo();
    assert_eq!(b.text(), "  a\n  b\nc");
}

#[test]
fn tab_inserts_to_next_stop_or_indents_selection() {
    let mut b = buf("a|b");
    b.insert_tab();
    assert_eq!(show(&b), "a |b", "col 1 -> next stop at 2");
    b.insert_tab();
    assert_eq!(show(&b), "a   |b");
    let mut b = buf("x\ny");
    b.set_selection(0, 3);
    b.insert_tab();
    assert_eq!(b.text(), "  x\n  y", "selection indents whole lines");
    b.undo();
    assert_eq!(b.text(), "x\ny");
}

#[test]
fn toggle_comment_adds_and_removes() {
    let mut b = buf("  a|\n    b");
    b.set_selection(0, b.len_chars());
    b.toggle_line_comment();
    assert_eq!(b.text(), "  // a\n  //   b");
    b.toggle_line_comment();
    assert_eq!(b.text(), "  a\n    b");
    let mut b = buf("x|");
    b.toggle_line_comment();
    assert_eq!(show(&b), "// x|");
    b.toggle_line_comment();
    assert_eq!(show(&b), "x|");
}

#[test]
fn delete_move_copy_lines() {
    let mut b = buf("one\ntw|o\nthree");
    b.delete_line();
    assert_eq!(b.text(), "one\nthree");
    assert_eq!(b.char_to_line_col(b.selection().head), (1, 2));
    let mut b = buf("one\ntwo|");
    b.delete_line();
    assert_eq!(b.text(), "one");

    let mut b = buf("one\ntw|o\nthree");
    b.move_lines(-1);
    assert_eq!(show(&b), "tw|o\none\nthree");
    b.move_lines(1);
    b.move_lines(1);
    assert_eq!(show(&b), "one\nthree\ntw|o");
    b.move_lines(1);
    assert_eq!(b.text(), "one\nthree\ntwo", "no-op at the end");

    let mut b = buf("a|b\nc");
    b.copy_lines(1);
    assert_eq!(show(&b), "ab\na|b\nc");
    let mut b = buf("a|b\nc");
    b.copy_lines(-1);
    assert_eq!(show(&b), "a|b\nab\nc");
}

#[test]
fn select_line_and_all() {
    let mut b = buf("ab\nc|d\nef");
    b.select_line();
    assert_eq!(b.selected_text(), "cd\n");
    b.select_all();
    assert_eq!(b.selected_text(), "ab\ncd\nef");
}

#[test]
fn insert_blank_line_below() {
    let mut b = buf("  a|bc\nd");
    b.insert_blank_line();
    assert_eq!(show(&b), "  abc\n  |\nd");
}

#[test]
fn set_text_is_one_undo_step() {
    let mut b = buf("old|");
    b.set_text("new text");
    assert_eq!(b.text(), "new text");
    b.undo();
    assert_eq!(b.text(), "old");
}

#[test]
fn set_text_records_only_the_changed_span() {
    let mut b = buf("{ \"a\": 1, \"b\": 2 }|");
    b.set_text("{ \"a\": 10, \"b\": 2 }");
    assert_eq!(b.undo_bytes, 1, "only the inserted \"0\" is recorded");
    assert_eq!(b.selection(), Selection::caret(b.len_chars()), "caret at the end");
    let e = b.take_edits();
    assert_eq!((e.len(), e[0].start_char, e[0].old_end_char, e[0].new_end_char), (1, 8, 8, 9));
    b.undo();
    assert_eq!(b.text(), "{ \"a\": 1, \"b\": 2 }");
    b.redo();
    assert_eq!(b.text(), "{ \"a\": 10, \"b\": 2 }");
    // Overlapping prefix and suffix ("aa" -> "aaa"), multi-byte chars, and an identical text.
    for (old, new) in [("aa", "aaa"), ("aaa", "aa"), ("héé", "hé"), ("xé", "xéé"), ("same", "same"), ("", "abc"), ("abc", "")] {
        let mut b = Buffer::new(old);
        b.set_text(new);
        assert_eq!(b.text(), new, "{old} -> {new}");
        b.undo();
        assert_eq!(b.text(), old, "{old} -> {new} undone");
    }
}

#[test]
fn undo_history_is_bounded_by_groups_and_bytes() {
    let mut b = buf("|");
    for i in 0..UNDO_MAX_GROUPS + 20 {
        b.replace(0, 0, if i % 2 == 0 { "a" } else { "b" }, EditKind::Other);
    }
    assert_eq!(b.undo.len(), UNDO_MAX_GROUPS);
    assert_eq!(b.undo_bytes, UNDO_MAX_GROUPS);
    let big = "x".repeat(UNDO_MAX_BYTES / 2 + 1);
    b.set_text(&big);
    b.set_text("");
    assert_eq!(b.undo.len(), 1, "older groups drop past the byte budget; the newest stays");
    assert_eq!(b.undo_bytes, big.len());
    assert!(b.undo());
    assert_eq!(b.text(), big);
    assert_eq!((b.undo_bytes, b.can_undo()), (0, false));
    assert!(b.redo());
    assert_eq!(b.undo_bytes, big.len());
}

#[test]
fn undo_redo_emit_edits_for_highlighter() {
    let mut b = buf("|");
    b.insert_text("abc");
    b.take_edits();
    b.undo();
    let e = b.take_edits();
    assert_eq!(e.len(), 1);
    assert_eq!((e[0].start_byte, e[0].old_end_byte, e[0].new_end_byte), (0, 3, 0));
}
