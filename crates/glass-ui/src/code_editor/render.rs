use gpui::{div, list, prelude::*, px, App, Context, SharedString};

use super::{nth_line, CodeEditor, HighlightMode, GLYPH_WIDTH, LINE_HEIGHT};
use crate::Shell;

/// Editor monospace font. Same family the smali / listing views
/// use so it feels consistent.
const EDITOR_FONT: &str = "Courier New";

/// Render the editor as a flex column: gutter on the left, body on
/// the right, scrollbar overlaid. The caller drops this into the
/// active-tab body slot in `two_pane.rs`.
pub fn render_code_editor(
    editor: &CodeEditor,
    panel: gpui::Rgba,
    border: gpui::Rgba,
    fg: gpui::Rgba,
    dim: gpui::Rgba,
    cx: &mut Context<Shell>,
) -> gpui::AnyElement {
    let _ = cx;
    let theme = crate::theme::current();
    let gutter_w = px(editor.gutter_width_px());
    let h_offset = editor.h_offset;
    let max_line_pixels = editor.max_line_pixels();
    // Snapshot the buffer once per render; `list` holds the
    // closure for the lifetime of the visible-row callbacks, so
    // we own an `Arc<BufferSnapshot>` (the underlying rope is
    // already Arc-internally; cloning a snapshot is cheap).
    let snapshot = std::sync::Arc::new(editor.buffer.snapshot().clone());
    let row_count = editor.cached_row_count;
    // Caret + selection state — captured so each row can decide
    // whether to draw a caret / highlight a segment.
    let cursor_point = editor.cursor_point();
    let (sel_start_off, sel_end_off) = editor.selection_range();
    let selection: Option<(rope::Point, rope::Point)> = if sel_start_off == sel_end_off {
        None
    } else {
        Some((
            snapshot.offset_to_point(sel_start_off),
            snapshot.offset_to_point(sel_end_off),
        ))
    };
    let caret_colour = theme.shell.text_bright.rgba();
    let selection_colour = theme.modals.palette_hover.rgba();
    let highlight = editor.highlight;
    // Soft "changed" row tint — committed-bg colour at low
    // alpha so the syntax-highlighted text on top stays
    // readable. Cloned into the row closure as a plain Rgba.
    let mut changed_tint = theme.state.committed_bg.rgba();
    changed_tint.a = 0.18;
    let changed_rows = std::sync::Arc::new(editor.changed_rows.clone());
    // Resolvable class set — used by the per-row token loop
    // below to decide whether a Method/Field/Type token should
    // get the hover-underline link affordance. References to
    // out-of-bundle classes (`Ljava/lang/Object;`, etc.) render
    // plain since there's nowhere to navigate to.
    let resolvable_classes = editor.resolvable_classes.clone();
    // "Bad row" tint — same translucent treatment but in the
    // errors-highlight colour. Wins over the changed tint when
    // both apply, since a parse error is the more pressing
    // signal.
    let mut bad_tint = theme.errors.highlight.rgba();
    bad_tint.a = 0.25;
    let bad_rows = std::sync::Arc::new(editor.bad_rows.clone());

    // gpui's list takes the list_state by value; we clone here so
    // the editor keeps owning its copy.
    let list_state = editor.list_state.clone();

    let body = list(list_state, {
        let snapshot = snapshot.clone();
        let resolvable_classes = resolvable_classes.clone();
        move |index, _window, _cx| {
            // Pull the line text from the rope. `Lines::next` is a
            // streaming iterator; we advance to `index` then take
            // the next line. This is O(line index) per render, but
            // the virtualized list only fetches visible rows, so
            // typical N is <100. For very large files we'll cache
            // line offsets later.
            let line_text = nth_line(&snapshot, index);
            let line_no = index + 1;
            let line_no_str = SharedString::from(format!("{line_no}"));
            let row = index as u32;
            // Build the body span as a chunk row so we can layer
            // selection highlight + caret without resorting to
            // absolute positioning. Three spans:
            //   * before the caret/selection start
            //   * the selection range (or just the caret)
            //   * after
            let body_el = render_line_body(
                &line_text,
                row,
                cursor_point,
                selection,
                fg,
                caret_colour,
                selection_colour,
                highlight,
                &resolvable_classes,
            );
            // Row tint: bad (parse error) > changed (staged) >
            // nothing. Parse errors are the more pressing
            // signal so they win when both apply.
            let is_bad = bad_rows.contains(&row);
            let is_changed = changed_rows.contains(&row);
            let mut row_div = div()
                .h(px(LINE_HEIGHT))
                .w_full()
                .flex()
                .flex_row()
                .items_center();
            if is_bad {
                row_div = row_div.bg(bad_tint);
            } else if is_changed {
                row_div = row_div.bg(changed_tint);
            }
            row_div
                .child(
                    // Right-aligned line-number gutter, dim text,
                    // bordered on the right to separate from the
                    // body.
                    div()
                        .w(gutter_w)
                        .flex_shrink_0()
                        .h_full()
                        .pr_2()
                        .flex()
                        .items_center()
                        .justify_end()
                        .text_base()
                        .text_color(dim)
                        .font_family(EDITOR_FONT)
                        .child(line_no_str),
                )
                .child(
                    // Outer clips; inner content is positioned
                    // absolutely and offset by `-h_offset` so
                    // long lines pan. min_w(0) on a flex child
                    // is what actually allows the row to be
                    // narrower than its content (flex children
                    // default to min-content-width).
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .pl_2()
                        .h_full()
                        .text_base()
                        .font_family(EDITOR_FONT)
                        .relative()
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left(-h_offset)
                                .h_full()
                                .child(body_el),
                        ),
                )
                .into_any()
        }
    });

    let scrollbar = crate::scrollbar::list_scrollbar(&editor.list_state, border, dim);

    // Bounds-capture canvas — fills the body region, calls back
    // into Shell with its own measured bounds so click handlers
    // can map window coords → body-local.
    let weak = cx.entity().downgrade();
    let bounds_canvas = gpui::canvas(
        {
            let weak = weak.clone();
            move |bounds, _window, cx| {
                if let Some(entity) = weak.upgrade() {
                    cx.update_entity(&entity, |shell, _cx| {
                        if let Some(editor) = shell.active_code_editor_mut() {
                            editor.body_bounds = bounds;
                        }
                    });
                }
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();

    // Horizontal scroll extent — the user can pan up to the
    // widest line's end. Clamped to ≥ 0 so very short files
    // don't try to scroll past 0.
    let max_h = gpui::Pixels::from(max_line_pixels.max(0.0));

    // Inner body wrapper: relative so the canvas overlay can
    // size to it, holds the click + drag + scroll-wheel
    // handlers, and wraps the virtualised list.
    let weak_md = weak.clone();
    let weak_mm = weak.clone();
    let weak_mu = weak.clone();
    let weak_sw = weak.clone();
    let weak_rc = weak.clone();
    let body_wrapper = div()
        .flex_1()
        .relative()
        .overflow_hidden()
        .child(bounds_canvas)
        .child(body.size_full())
        .on_mouse_down(
            gpui::MouseButton::Left,
            move |ev: &gpui::MouseDownEvent, _w, cx: &mut App| {
                if let Some(entity) = weak_md.upgrade() {
                    let pos = ev.position;
                    let extend = ev.modifiers.shift;
                    let cmd = ev.modifiers.platform || ev.modifiers.control;
                    let click_count = ev.click_count;
                    cx.update_entity(&entity, |shell, cx| {
                        shell.code_editor_mouse_down(pos, extend, cmd, click_count, cx);
                    });
                }
            },
        )
        .on_mouse_down(
            gpui::MouseButton::Right,
            move |ev: &gpui::MouseDownEvent, _w, cx: &mut App| {
                if let Some(entity) = weak_rc.upgrade() {
                    let pos = ev.position;
                    cx.update_entity(&entity, |shell, cx| {
                        shell.code_editor_open_context_menu(pos, cx);
                    });
                }
            },
        )
        .on_mouse_move(move |ev: &gpui::MouseMoveEvent, _w, cx: &mut App| {
            if ev.pressed_button != Some(gpui::MouseButton::Left) {
                return;
            }
            if let Some(entity) = weak_mm.upgrade() {
                let pos = ev.position;
                cx.update_entity(&entity, |shell, cx| {
                    shell.code_editor_mouse_drag(pos, cx);
                });
            }
        })
        .on_mouse_up(gpui::MouseButton::Left, move |_ev, _w, cx: &mut App| {
            if let Some(entity) = weak_mu.upgrade() {
                cx.update_entity(&entity, |shell, cx| {
                    shell.code_editor_mouse_up(cx);
                });
            }
        })
        .on_scroll(move |ev: &gpui::ScrollEvent, _w, cx: &mut App| {
            // Horizontal scroll only — vertical is handled by
            // the inner list. Trackpad delta is fine to forward
            // directly; mouse-wheel scroll-h is rare.
            let dx = ev.delta.pixel_delta(px(22.)).x;
            if dx == gpui::Pixels::from(0.) {
                return;
            }
            if let Some(entity) = weak_sw.upgrade() {
                cx.update_entity(&entity, |shell, cx| {
                    if let Some(editor) = shell.active_code_editor_mut() {
                        editor.scroll_h_by(-dx, max_h);
                        cx.notify();
                    }
                });
            }
        });

    let h_scrollbar =
        crate::scrollbar::horizontal_scrollbar_offset(editor.h_offset, max_h, border, dim);

    div()
        .size_full()
        .bg(panel)
        .relative()
        .child(
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(body_wrapper)
                .child(h_scrollbar)
                .child({
                    // Footer chip: line count + dirty / save-state.
                    // When the editor has a save_error message
                    // (parse failure, write failure, etc.) it
                    // takes over the right-hand slot tinted with
                    // the error highlight colour so it's
                    // impossible to miss.
                    let theme = crate::theme::current();
                    let (right_text, right_colour) = if let Some(err) = editor.save_error() {
                        (
                            SharedString::from(err.to_string()),
                            theme.errors.highlight.rgba(),
                        )
                    } else if editor.dirty {
                        (SharedString::from("● modified"), dim)
                    } else {
                        (SharedString::from("saved"), dim)
                    };
                    div()
                        .h(px(20.))
                        .w_full()
                        .px_3()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .text_color(dim)
                        .bg(theme.shell.panel.rgba())
                        .border_t_1()
                        .border_color(border)
                        .child(SharedString::from(format!("{row_count} lines")))
                        .child(gpui::div().text_color(right_colour).child(right_text))
                }),
        )
        .child(scrollbar)
        .into_any_element()
}

/// Build the body element for one row: text + (optional)
/// selection-highlight overlay + (optional) caret. Rendering is
/// span-based so the highlight tints only the selected bytes,
/// not the whole row.
fn render_line_body(
    text: &str,
    row: u32,
    cursor: rope::Point,
    selection: Option<(rope::Point, rope::Point)>,
    fg: gpui::Rgba,
    caret_colour: gpui::Rgba,
    selection_colour: gpui::Rgba,
    highlight: HighlightMode,
    resolvable_classes: &std::collections::HashSet<String>,
) -> gpui::Div {
    let line_len_bytes = text.len();
    // Selection range for this row, in byte columns. None when
    // the selection doesn't touch this row.
    let row_sel = selection.and_then(|(start, end)| {
        if row < start.row || row > end.row {
            return None;
        }
        let s = if row == start.row {
            start.column as usize
        } else {
            0
        };
        let e = if row == end.row {
            end.column as usize
        } else {
            line_len_bytes
        };
        Some((s.min(line_len_bytes), e.min(line_len_bytes)))
    });
    let caret_col = if row == cursor.row {
        Some((cursor.column as usize).min(line_len_bytes))
    } else {
        None
    };

    // Build a list of coloured token spans
    // (byte_start, byte_end, colour, is_link). `is_link` is set
    // for tokens that cmd-click can follow (smali MethodName
    // tokens) so the renderer can give them an underline-on-
    // hover affordance.
    let token_spans: Vec<(usize, usize, gpui::Rgba, bool)> = match highlight {
        HighlightMode::None => {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![(0, line_len_bytes, fg, false)]
            }
        }
        HighlightMode::Smali => {
            let chunks = crate::smali::tokenize_smali_line(text);
            let mut spans = Vec::with_capacity(chunks.len());
            let mut at = 0usize;
            for c in chunks {
                let len = c.text.len();
                let kind_rgb = crate::palette::chunk_colour(c.kind);
                // Materialise the palette's rgb into the editor's
                // Rgba form. The palette returns a packed 0xRRGGBB
                // with no alpha; build an opaque colour.
                let colour = gpui::Rgba {
                    r: ((kind_rgb >> 16) & 0xff) as f32 / 255.0,
                    g: ((kind_rgb >> 8) & 0xff) as f32 / 255.0,
                    b: (kind_rgb & 0xff) as f32 / 255.0,
                    a: 1.0,
                };
                // Link-eligible tokens:
                //   * MethodName / FieldName with a target_text
                //     (the tokeniser fills these for any
                //     `Class;->name(sig)ret` or `Class;->name:Sig`).
                //   * Type tokens that contain a class JNI
                //     (`L...;`) — primitives like `I` are not
                //     links.
                // Only mark a token as a link when its target
                // actually resolves in this bundle — references
                // to platform types (`Ljava/lang/Object;` etc.)
                // would otherwise underline + cursor-pointer
                // without any navigation behind them.
                let is_link = match c.kind {
                    glass_arch_arm::ChunkKind::MethodName
                    | glass_arch_arm::ChunkKind::FieldName => {
                        // target_text shape: `Lcom/Foo;->name(sig)`
                        // (method) or `Lcom/Foo;->name:Sig` (field).
                        // Extract the class JNI prefix and check
                        // membership.
                        c.target_text
                            .as_deref()
                            .and_then(|t| t.split("->").next())
                            .map(|cls| resolvable_classes.contains(cls))
                            .unwrap_or(false)
                    }
                    glass_arch_arm::ChunkKind::Type => crate::smali::extract_class_jni(&c.text)
                        .map(|jni| resolvable_classes.contains(jni))
                        .unwrap_or(false),
                    _ => false,
                };
                spans.push((at, at + len, colour, is_link));
                at += len;
            }
            if spans.is_empty() && !text.is_empty() {
                spans.push((0, line_len_bytes, fg, false));
            }
            spans
        }
        HighlightMode::Xml => {
            let mut spans = Vec::new();
            for span in tokenize_xml_line(text) {
                let kind_rgb = crate::palette::chunk_colour(span.kind);
                let colour = gpui::Rgba {
                    r: ((kind_rgb >> 16) & 0xff) as f32 / 255.0,
                    g: ((kind_rgb >> 8) & 0xff) as f32 / 255.0,
                    b: (kind_rgb & 0xff) as f32 / 255.0,
                    a: 1.0,
                };
                spans.push((span.start, span.end, colour, false));
            }
            if spans.is_empty() && !text.is_empty() {
                spans.push((0, line_len_bytes, fg, false));
            }
            spans
        }
    };

    // Compose a flex row of spans. We always emit at least one
    // child so empty lines still register a row height.
    let mut row_el = gpui::div()
        .flex()
        .flex_row()
        .items_center()
        .h_full()
        .text_color(fg)
        // Allow horizontal overflow on long lines — gpui's flex
        // row wraps without this.
        .whitespace_nowrap();

    use gpui::prelude::*;
    let sel_range = row_sel.filter(|(s, e)| s < e);
    // We need each link-span to have a stable element id so
    // hover styling can attach; collisions are unlikely (row +
    // start position is unique) but using both keeps the id
    // deterministic.
    let mut link_id_counter = 0usize;
    for (mut start, end, colour, is_link) in token_spans {
        // For each token span, walk through the optional
        // selection boundaries inside it so a selection that
        // overlaps part of a token splits the token into
        // selected + unselected halves preserving the token
        // colour. The selection background sits *behind* the
        // text colour — readability stays intact.
        while start < end {
            let mut chunk_end = end;
            let mut selected = false;
            if let Some((s, e)) = sel_range {
                if start < s {
                    // We're before the selection — render up to
                    // the selection's start.
                    chunk_end = end.min(s);
                } else if start < e {
                    // We're inside the selection — render up to
                    // the selection's end.
                    chunk_end = end.min(e);
                    selected = true;
                }
                // else: past the selection, full span unselected.
            }
            let slice = safe_slice(text, start, chunk_end);
            if !slice.is_empty() {
                let mut child = gpui::div()
                    .text_color(colour)
                    .child(SharedString::from(slice.to_string()));
                if selected {
                    child = child.bg(selection_colour);
                }
                if is_link {
                    // Give every link-eligible span a unique
                    // id so the hover-underline lands; the
                    // editor body already takes the cmd-click
                    // and dispatches via `try_follow_smali_link_at`,
                    // so we don't add a per-span click handler —
                    // the row-level handler is sufficient.
                    let id = SharedString::from(format!("code-link-{row}-{link_id_counter}",));
                    link_id_counter += 1;
                    row_el = row_el.child(child.id(id).cursor_pointer().hover(|s| s.underline()));
                } else {
                    row_el = row_el.child(child);
                }
            }
            start = chunk_end;
        }
    }
    // Empty line + active selection that spans this row — render
    // a thin highlight strip so the user can see the line is
    // selected. (The token loop emits nothing for an empty line.)
    if text.is_empty() && sel_range.is_some() {
        row_el = row_el.child(gpui::div().w(px(GLYPH_WIDTH)).h_full().bg(selection_colour));
    }

    // Caret — same as before, positioned absolutely inside the
    // relative wrapper.
    if let Some(col) = caret_col {
        let x = col as f32 * GLYPH_WIDTH;
        row_el = row_el.child(
            gpui::div()
                .absolute()
                .left(px(x))
                .top(px(2.))
                .w(px(1.))
                .h(px(LINE_HEIGHT - 4.0))
                .bg(caret_colour),
        );
    }
    gpui::div().relative().h_full().w_full().child(row_el)
}

/// UTF-8 safe slice — clamps the requested byte range to char
/// boundaries on either side. Returns an empty &str if the
/// range collapses.
fn safe_slice(text: &str, mut start: usize, mut end: usize) -> &str {
    start = start.min(text.len());
    end = end.min(text.len());
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    while end < text.len() && !text.is_char_boundary(end) {
        end += 1;
    }
    if start >= end {
        return "";
    }
    &text[start..end]
}

/// Byte-range span emitted by the XML tokeniser, paired with
/// a `ChunkKind` so the renderer can pull a palette colour.
struct XmlSpan {
    start: usize,
    end: usize,
    kind: glass_arch_arm::ChunkKind,
}

/// Tokenise one line of XML. Line-local state machine: comments
/// and tag bodies that don't close on this line still get
/// reasonable colouring, but multi-line constructs (CDATA, big
/// comment blocks) reset at end-of-line. Good enough for the
/// plist files we'll be editing — typical bodies are single-line
/// `<key>X</key><string>Y</string>`.
///
/// Tokens emitted:
///   * `<`, `>`, `/`, `=`, `?`, `!`, `[`, `]`  → `Punct`
///   * Tag name immediately after `<` or `</`  → `Directive`
///   * Attribute name = `value`                → `Plain` for the
///     name, `String` for the quoted value.
///   * `<!-- ... -->`                          → `Comment`
///   * Text between tags                       → `Plain`
fn tokenize_xml_line(text: &str) -> Vec<XmlSpan> {
    use glass_arch_arm::ChunkKind;
    let bytes = text.as_bytes();
    let mut spans = Vec::<XmlSpan>::new();
    let mut i = 0;
    let n = bytes.len();
    // True between `<...>` (i.e. inside a tag body, parsing
    // attributes). False in element content or between tags.
    let mut in_tag = false;
    // True immediately after `<` until we emit the tag name
    // (so the next identifier renders as `Directive`).
    let mut want_tag_name = false;
    // Renderer paints spans only; gaps between spans are
    // dropped entirely. To keep spaces, indentation, and any
    // other whitespace/punct in element content visible, we
    // emit a `Plain` filler span between each pair of recognised
    // tokens (and at the start/end of the line). `last_end`
    // tracks the byte position immediately after the most-
    // recent emitted span.
    let mut last_end = 0usize;

    let push =
        |spans: &mut Vec<XmlSpan>, last_end: &mut usize, s: usize, e: usize, k: ChunkKind| {
            if e <= s {
                return;
            }
            if *last_end < s {
                spans.push(XmlSpan {
                    start: *last_end,
                    end: s,
                    kind: ChunkKind::Plain,
                });
            }
            spans.push(XmlSpan {
                start: s,
                end: e,
                kind: k,
            });
            *last_end = e;
        };

    while i < n {
        let b = bytes[i];
        // Comment: <!-- ... -->. Eat through the matching --> or
        // to end-of-line.
        if !in_tag && i + 3 < n && &bytes[i..i + 4] == b"<!--" {
            let start = i;
            let mut j = i + 4;
            while j + 2 < n && &bytes[j..j + 3] != b"-->" {
                j += 1;
            }
            let end = if j + 2 < n { j + 3 } else { n };
            push(&mut spans, &mut last_end, start, end, ChunkKind::Comment);
            i = end;
            continue;
        }
        if !in_tag && b == b'<' {
            // Opening punctuation. The next non-`/` byte starts
            // the tag name.
            let mut tag_punct_end = i + 1;
            // Absorb leading `/` (closing tag) or `?` (XML decl)
            // or `!` (DOCTYPE) so the tag-name highlight starts
            // at the next letter.
            if tag_punct_end < n && matches!(bytes[tag_punct_end], b'/' | b'?' | b'!') {
                tag_punct_end += 1;
            }
            push(
                &mut spans,
                &mut last_end,
                i,
                tag_punct_end,
                ChunkKind::Punct,
            );
            i = tag_punct_end;
            in_tag = true;
            want_tag_name = true;
            continue;
        }
        if in_tag && b == b'>' {
            push(&mut spans, &mut last_end, i, i + 1, ChunkKind::Punct);
            i += 1;
            in_tag = false;
            want_tag_name = false;
            continue;
        }
        if in_tag && (b == b'/' || b == b'?') && i + 1 < n && bytes[i + 1] == b'>' {
            push(&mut spans, &mut last_end, i, i + 2, ChunkKind::Punct);
            i += 2;
            in_tag = false;
            want_tag_name = false;
            continue;
        }
        if in_tag && b == b'=' {
            push(&mut spans, &mut last_end, i, i + 1, ChunkKind::Punct);
            i += 1;
            continue;
        }
        if in_tag && (b == b'"' || b == b'\'') {
            // Quoted attribute value. Eat to the matching quote
            // or end-of-line.
            let quote = b;
            let start = i;
            let mut j = i + 1;
            while j < n && bytes[j] != quote {
                j += 1;
            }
            let end = if j < n { j + 1 } else { n };
            push(&mut spans, &mut last_end, start, end, ChunkKind::String);
            i = end;
            continue;
        }
        if (b as char).is_whitespace() {
            // Whitespace inside a tag still ends the tag-name
            // expectation (the name itself was already emitted),
            // but we don't push a span for it — uncoloured bytes
            // just fall through to the default text fill.
            want_tag_name = false;
            i += 1;
            continue;
        }
        // Identifier-ish run: tag name, attribute name, or
        // text-between-tags.
        let is_name_byte =
            |c: u8| -> bool { c.is_ascii_alphanumeric() || matches!(c, b':' | b'-' | b'_' | b'.') };
        if is_name_byte(b) {
            let start = i;
            let mut j = i;
            while j < n && is_name_byte(bytes[j]) {
                j += 1;
            }
            let kind = if in_tag && want_tag_name {
                want_tag_name = false;
                ChunkKind::Directive
            } else if in_tag {
                ChunkKind::Plain
            } else {
                ChunkKind::Plain
            };
            push(&mut spans, &mut last_end, start, j, kind);
            i = j;
            continue;
        }
        // Unknown byte (e.g. punctuation inside text). Skip it
        // without emitting a span so the row-fg colour shows
        // through.
        i += 1;
    }
    // Trailing filler so any unrecognised tail (whitespace,
    // raw text after the last tag) actually renders. Without
    // this the row builder drops the final gap entirely.
    if last_end < n {
        spans.push(XmlSpan {
            start: last_end,
            end: n,
            kind: ChunkKind::Plain,
        });
    }
    spans
}

#[cfg(test)]
mod xml_tokeniser_tests {
    use super::tokenize_xml_line;
    use glass_arch_arm::ChunkKind;

    fn kinds(text: &str) -> Vec<(&'static str, &'static str)> {
        tokenize_xml_line(text)
            .iter()
            .map(|s| {
                let slice = &text[s.start..s.end];
                let k = match s.kind {
                    ChunkKind::Punct => "punct",
                    ChunkKind::Directive => "directive",
                    ChunkKind::String => "string",
                    ChunkKind::Comment => "comment",
                    ChunkKind::Plain => "plain",
                    _ => "other",
                };
                // Workaround: the `&'static str` map is just
                // for human-readable test output; leak the slice.
                let s_static: &'static str = Box::leak(slice.to_string().into_boxed_str());
                (k, s_static)
            })
            .collect()
    }

    /// Drop "plain" whitespace fillers so tests focus on
    /// recognised tokens. Spaces between tags / attributes are
    /// emitted as Plain-kind spans now (so the renderer paints
    /// them visibly) but they don't carry useful structural
    /// information for these tests.
    fn meaningful(spans: Vec<(&'static str, &'static str)>) -> Vec<(&'static str, &'static str)> {
        spans
            .into_iter()
            .filter(|(k, t)| !(*k == "plain" && t.chars().all(|c| c.is_whitespace())))
            .collect()
    }

    #[test]
    fn tokenises_simple_element() {
        let spans = meaningful(kinds(r#"<key>CFBundleVersion</key>"#));
        assert_eq!(spans[0], ("punct", "<"));
        assert_eq!(spans[1], ("directive", "key"));
        assert_eq!(spans[2], ("punct", ">"));
        assert_eq!(spans[3], ("plain", "CFBundleVersion"));
        assert_eq!(spans[4], ("punct", "</"));
        assert_eq!(spans[5], ("directive", "key"));
        assert_eq!(spans[6], ("punct", ">"));
    }

    #[test]
    fn tokenises_attribute() {
        let spans = meaningful(kinds(r#"<plist version="1.0">"#));
        assert_eq!(spans[0].0, "punct");
        assert_eq!(spans[1], ("directive", "plist"));
        assert_eq!(spans[2], ("plain", "version"));
        assert_eq!(spans[3], ("punct", "="));
        assert_eq!(spans[4], ("string", r#""1.0""#));
        assert_eq!(spans[5], ("punct", ">"));
    }

    #[test]
    fn tokenises_self_closing() {
        let spans = meaningful(kinds(r#"<true/>"#));
        assert_eq!(spans[0], ("punct", "<"));
        assert_eq!(spans[1], ("directive", "true"));
        assert_eq!(spans[2], ("punct", "/>"));
    }

    #[test]
    fn tokenises_comment() {
        let spans = meaningful(kinds(r#"<!-- skip this -->"#));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0], ("comment", "<!-- skip this -->"));
    }

    #[test]
    fn tokenises_xml_decl() {
        let spans = meaningful(kinds(r#"<?xml version="1.0"?>"#));
        assert_eq!(spans[0], ("punct", "<?"));
        assert_eq!(spans[1], ("directive", "xml"));
        assert_eq!(spans[2], ("plain", "version"));
        assert_eq!(spans[3], ("punct", "="));
        assert_eq!(spans[4], ("string", r#""1.0""#));
        assert_eq!(spans[5], ("punct", "?>"));
    }

    #[test]
    fn preserves_whitespace_between_tokens() {
        // The buggy version dropped these spaces entirely.
        let spans = kinds(r#"<plist version="1.0">"#);
        // There must be at least one whitespace-only span
        // between `plist` and `version`.
        let has_ws = spans
            .iter()
            .any(|(k, t)| *k == "plain" && !t.is_empty() && t.chars().all(|c| c.is_whitespace()));
        assert!(has_ws, "expected a whitespace span, got {spans:?}");
    }
}
