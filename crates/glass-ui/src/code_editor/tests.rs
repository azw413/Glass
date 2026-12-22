use super::analysis::{
    field_key_from_decl, format_parse_error, member_at_row, method_key_from_decl, normalise_member,
    split_method_key,
};
use super::*;

#[test]
fn from_string_counts_lines() {
    let e = CodeEditor::from_string("one\ntwo\nthree");
    // 3 lines = row_count of last point + 1 = 3
    assert_eq!(e.line_count(), 3);
}

#[test]
fn from_string_empty() {
    let e = CodeEditor::from_string("");
    assert_eq!(e.line_count(), 1);
}

#[test]
fn nth_line_returns_each_line() {
    let e = CodeEditor::from_string("alpha\nbeta\ngamma");
    let snap = e.buffer.snapshot();
    assert_eq!(nth_line(snap, 0), "alpha");
    assert_eq!(nth_line(snap, 1), "beta");
    assert_eq!(nth_line(snap, 2), "gamma");
    assert_eq!(nth_line(snap, 3), "");
}

#[test]
fn typing_inserts_at_cursor() {
    let mut e = CodeEditor::from_string("hello");
    // Cursor starts at 0 — type "X" → "Xhello", cursor at 1.
    e.handle_key("x", false, false, Some("X"));
    assert_eq!(e.text(), "Xhello");
    assert_eq!(e.cursor(), 1);
    assert!(e.dirty);
}

#[test]
fn enter_splits_line_and_updates_row_count() {
    let mut e = CodeEditor::from_string("ab");
    // Move to between a and b, then Enter.
    e.handle_key("right", false, false, None);
    e.handle_key("enter", false, false, None);
    assert_eq!(e.text(), "a\nb");
    // Caret should be at start of the new line (row 1, col 0).
    let p = e.cursor_point();
    assert_eq!((p.row, p.column), (1, 0));
    assert_eq!(e.line_count(), 2);
}

#[test]
fn backspace_deletes_left() {
    let mut e = CodeEditor::from_string("abc");
    // Move to end, backspace once → "ab".
    for _ in 0..3 {
        e.handle_key("right", false, false, None);
    }
    e.handle_key("backspace", false, false, None);
    assert_eq!(e.text(), "ab");
    assert_eq!(e.cursor(), 2);
}

#[test]
fn arrow_down_uses_desired_column() {
    // Move down from a long line to a short one and back —
    // caret should return to the original column, not stay
    // clamped at the short line's end.
    let mut e = CodeEditor::from_string("hello world\nhi\nback again");
    // Move to column 7 of row 0 ("hello w|orld").
    for _ in 0..7 {
        e.handle_key("right", false, false, None);
    }
    assert_eq!(e.cursor_point().column, 7);
    // Down — short row, clamps to 2.
    e.handle_key("down", false, false, None);
    assert_eq!(e.cursor_point().row, 1);
    assert_eq!(e.cursor_point().column, 2);
    // Down again — long enough row, should restore column 7.
    e.handle_key("down", false, false, None);
    assert_eq!(e.cursor_point().row, 2);
    assert_eq!(e.cursor_point().column, 7);
}

#[test]
fn select_all_then_type_replaces() {
    let mut e = CodeEditor::from_string("old text");
    e.handle_key("a", false, true, None); // cmd-a
    e.handle_key("n", false, false, Some("N"));
    assert_eq!(e.text(), "N");
    assert_eq!(e.cursor(), 1);
}

#[test]
fn shift_left_extends_selection() {
    let mut e = CodeEditor::from_string("abc");
    // Move to end, then shift-left twice — selection should
    // span bytes 1..3 ("bc").
    e.handle_key("end", false, false, None);
    e.handle_key("left", true, false, None);
    e.handle_key("left", true, false, None);
    let (a, b) = e.selection_range();
    assert_eq!((a, b), (1, 3));
}

#[test]
fn selected_text_returns_only_selection() {
    let mut e = CodeEditor::from_string("hello world");
    // No selection yet → None.
    assert_eq!(e.selected_text(), None);
    // Select chars 6..11 ("world"): cursor at end then
    // shift-home then... easier: move to 6 then shift-end.
    for _ in 0..6 {
        e.handle_key("right", false, false, None);
    }
    e.handle_key("end", true, false, None);
    assert_eq!(e.selected_text().as_deref(), Some("world"));
}

#[test]
fn cut_removes_selection_and_returns_text() {
    let mut e = CodeEditor::from_string("hello world");
    for _ in 0..6 {
        e.handle_key("right", false, false, None);
    }
    e.handle_key("end", true, false, None);
    let cut = e.cut_selection();
    assert_eq!(cut.as_deref(), Some("world"));
    assert_eq!(e.text(), "hello ");
    assert_eq!(e.cursor(), 6);
    assert!(e.dirty);
}

#[test]
fn cut_with_no_selection_is_noop() {
    let mut e = CodeEditor::from_string("hello");
    assert_eq!(e.cut_selection(), None);
    assert_eq!(e.text(), "hello");
    assert!(!e.dirty);
}

#[test]
fn paste_inserts_at_cursor() {
    let mut e = CodeEditor::from_string("ac");
    e.handle_key("right", false, false, None);
    assert!(e.paste_text("b"));
    assert_eq!(e.text(), "abc");
    assert_eq!(e.cursor(), 2);
}

#[test]
fn paste_replaces_selection() {
    let mut e = CodeEditor::from_string("alpha beta gamma");
    // Select "beta" (chars 6..10).
    for _ in 0..6 {
        e.handle_key("right", false, false, None);
    }
    for _ in 0..4 {
        e.handle_key("right", true, false, None);
    }
    assert_eq!(e.selected_text().as_deref(), Some("beta"));
    assert!(e.paste_text("PASTED"));
    assert_eq!(e.text(), "alpha PASTED gamma");
}

#[test]
fn offset_for_window_point_maps_clicks() {
    use gpui::{Bounds, Pixels, Point, Size};
    let mut e = CodeEditor::from_string("alpha\nbeta\ngamma");
    // Fake a body laid out at (100, 50), 400x100 px.
    e.body_bounds = Bounds {
        origin: Point {
            x: Pixels::from(100.),
            y: Pixels::from(50.),
        },
        size: Size {
            width: Pixels::from(400.),
            height: Pixels::from(100.),
        },
    };
    let gutter = e.gutter_width_px();
    // Click in the middle of "beta" (row 1). LINE_HEIGHT=22,
    // so row 1's vertical centre is at y = 50 + 22 + 11 = 83.
    // Aim at column 2 — text_x = 2 * GLYPH_WIDTH.
    let click_x = 100.0 + gutter + TEXT_INSET_PX + 2.0 * GLYPH_WIDTH;
    let click = Point {
        x: Pixels::from(click_x),
        y: Pixels::from(83.0),
    };
    let off = e.offset_for_window_point(click).unwrap();
    let p = e.buffer.snapshot().offset_to_point(off);
    assert_eq!((p.row, p.column), (1, 2));
}

#[test]
fn offset_for_window_point_clicks_past_end_snap_to_eol() {
    use gpui::{Bounds, Pixels, Point, Size};
    let mut e = CodeEditor::from_string("hi\nworld");
    e.body_bounds = Bounds {
        origin: Point {
            x: Pixels::from(0.),
            y: Pixels::from(0.),
        },
        size: Size {
            width: Pixels::from(500.),
            height: Pixels::from(100.),
        },
    };
    let gutter = e.gutter_width_px();
    // Click at row 0, but 200px past where the text ends —
    // should clamp to col 2 (end of "hi").
    let click = Point {
        x: Pixels::from(gutter + TEXT_INSET_PX + 200.0),
        y: Pixels::from(11.0),
    };
    let off = e.offset_for_window_point(click).unwrap();
    let p = e.buffer.snapshot().offset_to_point(off);
    assert_eq!((p.row, p.column), (0, 2));
}

#[test]
fn offset_for_window_point_gutter_click_lands_at_col_zero() {
    use gpui::{Bounds, Pixels, Point, Size};
    let mut e = CodeEditor::from_string("hello\nworld");
    e.body_bounds = Bounds {
        origin: Point {
            x: Pixels::from(0.),
            y: Pixels::from(0.),
        },
        size: Size {
            width: Pixels::from(400.),
            height: Pixels::from(100.),
        },
    };
    // Click inside the gutter on row 1 (LINE_HEIGHT=22 → y=33).
    let click = Point {
        x: Pixels::from(3.0),
        y: Pixels::from(33.0),
    };
    let off = e.offset_for_window_point(click).unwrap();
    let p = e.buffer.snapshot().offset_to_point(off);
    assert_eq!((p.row, p.column), (1, 0));
}

#[test]
fn begin_click_drag_starts_selection() {
    let mut e = CodeEditor::from_string("abcdef");
    // Click at offset 2.
    e.begin_click_drag(2, false);
    assert_eq!(e.cursor(), 2);
    assert!(e.dragging);
    // Drag to offset 5 — selection should be 2..5.
    e.move_cursor_to_offset(5, true);
    assert_eq!(e.selection_range(), (2, 5));
    e.end_click_drag();
    assert!(!e.dragging);
}

#[test]
fn shift_click_extends_existing_selection() {
    let mut e = CodeEditor::from_string("abcdefgh");
    // Place caret at 3 (no selection).
    e.begin_click_drag(3, false);
    e.end_click_drag();
    // Shift-click at 6 — selection should be 3..6.
    e.begin_click_drag(6, true);
    assert_eq!(e.selection_range(), (3, 6));
}

#[test]
fn undo_redo_round_trip() {
    let mut e = CodeEditor::from_string("abc");
    e.handle_key("end", false, false, None);
    e.handle_key("d", false, false, Some("d"));
    e.handle_key("e", false, false, Some("e"));
    assert_eq!(e.text(), "abcde");
    // Undo each character. text::Buffer's group_interval is
    // long enough that synchronous tests bundle bursts into
    // one transaction, but our test executes serially fast
    // and they may merge. Just keep undoing until empty of
    // those edits.
    let mut undone = false;
    while e.text() != "abc" && e.undo() {
        undone = true;
    }
    assert!(undone, "expected at least one undo to succeed");
    assert_eq!(e.text(), "abc");
    // Now redo back.
    while e.text() != "abcde" && e.redo() {}
    assert_eq!(e.text(), "abcde");
}

#[test]
fn undo_with_no_history_returns_false() {
    let mut e = CodeEditor::from_string("nothing edited");
    assert!(!e.undo());
    assert_eq!(e.text(), "nothing edited");
}

#[test]
fn undo_marks_dirty_clamps_cursor() {
    let mut e = CodeEditor::from_string("");
    e.handle_key("a", false, false, Some("a"));
    e.handle_key("b", false, false, Some("b"));
    assert_eq!(e.cursor(), 2);
    e.mark_clean();
    assert!(!e.dirty);
    // Undo — must reflect dirty again, cursor clamped to
    // the shorter buffer.
    e.undo();
    assert!(e.dirty);
    assert!(e.cursor() <= e.text().len());
}

#[test]
fn max_line_pixels_grows_with_longest_line() {
    let e = CodeEditor::from_string("hi\nhello world\nx");
    // "hello world" is 11 bytes; width = 11 * GLYPH_WIDTH.
    assert_eq!(e.max_line_pixels(), 11.0 * GLYPH_WIDTH);
}

#[test]
fn scroll_h_by_clamps() {
    let mut e = CodeEditor::from_string("");
    let max = gpui::Pixels::from(200.);
    // Past the right end clamps to max.
    e.scroll_h_by(gpui::Pixels::from(500.), max);
    let h: f32 = e.h_offset.into();
    assert_eq!(h, 200.);
    // Past the left end clamps to 0.
    e.scroll_h_by(gpui::Pixels::from(-1000.), max);
    let h: f32 = e.h_offset.into();
    assert_eq!(h, 0.);
}

#[test]
fn click_hit_test_accounts_for_h_offset() {
    use gpui::{Bounds, Pixels, Point, Size};
    let mut e = CodeEditor::from_string("x".repeat(200));
    e.body_bounds = Bounds {
        origin: Point {
            x: Pixels::from(0.),
            y: Pixels::from(0.),
        },
        size: Size {
            width: Pixels::from(400.),
            height: Pixels::from(100.),
        },
    };
    // Pan right by 50 glyphs' worth.
    let pan = 50.0 * GLYPH_WIDTH;
    e.h_offset = Pixels::from(pan);
    // Click in the middle of the visible area — say 10
    // glyphs past the gutter+inset.
    let gutter = e.gutter_width_px();
    let click_x = gutter + TEXT_INSET_PX + 10.0 * GLYPH_WIDTH;
    let click = Point {
        x: Pixels::from(click_x),
        y: Pixels::from(11.0),
    };
    let off = e.offset_for_window_point(click).unwrap();
    let p = e.buffer.snapshot().offset_to_point(off);
    // Visible col 10 + h_offset 50 → buffer col ≈ 60.
    assert_eq!((p.row, p.column), (0, 60));
}

#[test]
fn select_word_at_expands_both_ways() {
    let mut e = CodeEditor::from_string("foo bar_baz qux");
    // Click inside "bar_baz" (offset 6, the 'r').
    e.select_word_at(6);
    let (a, b) = e.selection_range();
    // "bar_baz" is bytes 4..11.
    assert_eq!((a, b), (4, 11));
}

#[test]
fn select_word_at_punctuation_is_noop() {
    let mut e = CodeEditor::from_string("foo + bar");
    e.cursor = 5; // start of "bar"
                  // Click on the space (offset 4).
    e.select_word_at(4);
    // Cursor unchanged; no selection started.
    assert_eq!(e.cursor(), 5);
    assert_eq!(e.selection_range(), (5, 5));
}

#[test]
fn select_word_at_underscore_included() {
    let mut e = CodeEditor::from_string("hello_world rest");
    e.select_word_at(3);
    let (a, b) = e.selection_range();
    assert_eq!((a, b), (0, 11));
}

#[test]
fn method_key_from_decl_extracts_tail() {
    assert_eq!(
        method_key_from_decl("public foo(I)V"),
        Some("foo(I)V".to_string()),
    );
    assert_eq!(
        method_key_from_decl("public static constructor <init>()V"),
        Some("<init>()V".to_string()),
    );
    assert_eq!(method_key_from_decl("public static"), None);
}

#[test]
fn field_key_from_decl_strips_initialiser() {
    assert_eq!(
        field_key_from_decl("public static count:I"),
        Some("count:I".to_string()),
    );
    // With initialiser.
    assert_eq!(
        field_key_from_decl("public static MAX:I = 0xff"),
        Some("MAX:I".to_string()),
    );
    // No colon → not a field key.
    assert_eq!(field_key_from_decl("public static"), None);
}

#[test]
fn normalise_member_trims_trailing_whitespace() {
    assert_eq!(
        normalise_member(".method foo()V  \n  return-void   \n.end method\n\n\n"),
        ".method foo()V\n  return-void\n.end method",
    );
}

#[test]
fn member_at_row_finds_method_block() {
    let body = ".class Lcom/A;\n.method foo(I)V\n  return-void\n.end method\n";
    // row 0 = .class (outside)
    assert!(member_at_row(body, 0).is_none());
    // rows 1..=3 = method block
    for row in 1..=3 {
        let m = member_at_row(body, row).expect("method here");
        match m {
            MemberId::Method {
                name,
                signature_jni,
            } => {
                assert_eq!(name, "foo");
                assert_eq!(signature_jni, "(I)V");
            }
            _ => panic!("expected method"),
        }
    }
    // row past end = none
    assert!(member_at_row(body, 99).is_none());
}

#[test]
fn member_at_row_finds_field_line() {
    let body = ".class Lcom/A;\n.field count:I\n.method foo()V\n.end method\n";
    let f = member_at_row(body, 1).expect("field here");
    match f {
        MemberId::Field {
            name,
            signature_jni,
        } => {
            assert_eq!(name, "count");
            assert_eq!(signature_jni, "I");
        }
        _ => panic!("expected field"),
    }
}

#[test]
fn split_method_key_splits_at_paren() {
    assert_eq!(
        split_method_key("foo(I)V"),
        Some(("foo".to_string(), "(I)V".to_string())),
    );
    assert_eq!(
        split_method_key("<init>()V"),
        Some(("<init>".to_string(), "()V".to_string())),
    );
    assert_eq!(split_method_key("nope"), None);
}

#[test]
fn compute_bad_rows_flags_unknown_top_level_directive() {
    let body = ".class Lcom/A;\n.metho foo()V\n.end method\n";
    let bad = compute_bad_rows(body);
    // Row 1 = `.metho ...` — unknown directive at class level.
    assert!(bad.contains(&1));
    // Row 0 (`.class`) is fine.
    assert!(!bad.contains(&0));
}

#[test]
fn compute_bad_rows_ignores_method_body_lines() {
    let body = ".class Lcom/A;\n.method foo()V\n  return-void\n  garbage qux\n.end method\n";
    let bad = compute_bad_rows(body);
    // Method-body lines aren't validated — we'd false-flag
    // legit ops. Only top-level directives get scrutinised.
    assert!(bad.is_empty());
}

#[test]
fn compute_bad_rows_clean_class_is_clean() {
    let body = ".class Lcom/A;\n.super Ljava/lang/Object;\n.source \"A.java\"\n.field count:I\n.method foo()V\n.end method\n";
    assert!(compute_bad_rows(body).is_empty());
}

#[test]
fn format_parse_error_strips_prefix() {
    let raw = "parsing smali body: something completely different";
    assert_eq!(format_parse_error(raw), "something completely different",);
}

#[test]
fn format_parse_error_caps_at_max_length() {
    let raw = format!("parsing smali body: {}", "x".repeat(500));
    let formatted = format_parse_error(&raw);
    // The ellipsis is 3 bytes but 1 char in UTF-8 — count
    // chars so the assertion reads naturally.
    assert!(formatted.chars().count() <= 220);
    assert!(formatted.ends_with('…'));
}

#[test]
fn gutter_width_floors_at_four_digits() {
    let short = CodeEditor::from_string("one");
    let long = CodeEditor::from_string("x\n".repeat(99_999));
    // Width grows with digit count but never below the 4-digit
    // floor.
    let w_short = short.gutter_width_px();
    let w_long = long.gutter_width_px();
    assert!(w_short < w_long, "{w_short} should be < {w_long}");
    assert!(w_short >= 4.0 * 7.5 + 12.0);
}
