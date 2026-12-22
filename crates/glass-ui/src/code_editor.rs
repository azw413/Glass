//! Rope-backed code editor widget — the foundation of script
//! editing in Glass, and (eventually) a replacement for the
//! popover-per-method smali editor.
//!
//! Built on Zed's `text::Buffer` (rope storage, anchors,
//! transactional edits, undo/redo). The renderer is Glass-native:
//! it owns a virtualized list of line rows, a small gutter for
//! line numbers, and integrates with our theme + scrollbar. No
//! workspace / project / client dependency — just `text`, `rope`,
//! and (later) `language` for syntax highlighting.
//!
//! ## What's here today
//!
//! - `CodeEditor` state: holds the `Buffer`, the file name, and a
//!   `dirty` flag.
//! - `render_code_editor` — renders the buffer line-by-line with a
//!   line-number gutter and our standard `list_scrollbar`.
//!
//! ## Coming next
//!
//! - Cursor + selection, keyboard input → buffer edits, undo/redo.
//! - Cmd-S save (driver lives in `scripts_actions::save_script_body`).
//! - Copy / paste via gpui clipboard.
//! - Find-in-buffer (Cmd-F).
//! - Tree-sitter syntax highlighting via the `language` registry.

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{px, ListAlignment, ListState};

mod analysis;
mod render;

#[cfg(test)]
mod tests;

pub(crate) use render::render_code_editor;

use analysis::{compute_bad_rows, format_parse_error};
pub(crate) use analysis::{compute_changed_rows, member_at_row_with_offset};

/// Monotonic source of `BufferId`s within the process. `text::Buffer`
/// uses these to dedupe operations in a collaborative-editing world;
/// Glass is single-user so any unique non-zero value will do.
fn next_buffer_id() -> text::BufferId {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    text::BufferId::from(NonZeroU64::new(n).expect("buffer id overflow"))
}

/// Per-tab editor state. One of these per open `TabKind::ScriptEditor`
/// — they share nothing, so closing a tab cleans up by drop.
pub(crate) struct CodeEditor {
    /// The underlying rope-backed buffer. Mutated through edit
    /// operations; read through `buffer.snapshot()`.
    pub buffer: text::Buffer,
    /// Virtualized list state — one row per visual line. Refreshed
    /// (length only) on every edit; row content streams from the
    /// buffer at render time.
    pub list_state: ListState,
    /// Whether the buffer has unsaved edits. Set on any edit,
    /// cleared by the save flow.
    pub dirty: bool,
    /// Cached line count of the buffer's current snapshot. Used
    /// to size the list + the line-number gutter width.
    cached_row_count: usize,
    /// Length in bytes of the longest line in the buffer.
    /// Drives the horizontal scrollbar's extent (`max_h_offset`)
    /// so the user can pan to the end of any line. Refreshed in
    /// `refresh_cache` after every edit.
    cached_max_line_bytes: u32,
    /// Caret offset, in bytes. `0..=buffer.len()`. Selection lives
    /// between `selection_anchor` (the side fixed when a drag /
    /// shift-extend started) and `cursor`; when they differ the
    /// renderer draws a highlight between them.
    cursor: usize,
    /// Other end of the selection. `None` means no selection (just
    /// the caret at `cursor`).
    selection_anchor: Option<usize>,
    /// "Sticky" target column for vertical motion. When the user
    /// presses Up/Down from a long line to a short one and back,
    /// we want to land back on the original column. Reset on any
    /// non-vertical motion.
    desired_column: Option<u32>,
    /// Most-recent save / parse-error message. Rendered in the
    /// footer; cleared on the next successful save or when the
    /// buffer changes. None = no message to surface.
    save_error: Option<String>,
    /// Window-coordinate bounds of the editor body (text area
    /// only — gutter excluded). Captured every paint via the
    /// `gpui::canvas` overlay; read at mouse-event time to
    /// translate window → buffer coords. Origin (0,0) until the
    /// first paint runs.
    pub(crate) body_bounds: gpui::Bounds<gpui::Pixels>,
    /// True between mouse-down and mouse-up inside the editor
    /// body. When set, subsequent mouse-move events extend the
    /// selection rather than just hovering.
    pub(crate) dragging: bool,
    /// Horizontal scroll offset, in pixels. The renderer
    /// shifts each row's body by `-h_offset` so long lines pan
    /// in / out of view. Updated by the scroll-wheel handler.
    pub(crate) h_offset: gpui::Pixels,
    /// Which highlighter to apply when painting line bodies.
    /// Set by the tab opener (`SmaliEditor` → Smali, plain
    /// scripts → None); the renderer branches on this.
    pub(crate) highlight: HighlightMode,
    /// Wall-clock time of the most recent edit. The idle-reparse
    /// loop reads this to decide when the buffer has settled
    /// long enough to reparse. `None` until the first edit.
    pub(crate) last_edit_at: Option<std::time::Instant>,
    /// Most-recent successful parse of the buffer text as a
    /// smali class. Used by features that need parsed state
    /// (per-row context menu, field/class link resolution).
    /// Stays at the previous good value while a new parse is
    /// failing, so the live UI doesn't flicker mid-edit.
    pub(crate) parsed_smali: Option<smali::types::SmaliClass>,
    /// Wall-clock time of the most recent reparse attempt
    /// (successful or not). Lets the idle loop skip when
    /// nothing has changed since the last attempt.
    pub(crate) last_reparse_at: Option<std::time::Instant>,
    /// Rows whose member (method or field) has been modified
    /// versus the original lifted class. Tinted in the
    /// renderer so the user can see what they've changed at a
    /// glance. Refreshed alongside `parsed_smali`.
    pub(crate) changed_rows: std::collections::HashSet<u32>,
    /// Rows whose line-prefix doesn't match any known smali
    /// directive / op shape. Tinted red so syntax errors are
    /// visible immediately — `.metho` instead of `.method` and
    /// the like. Recomputed alongside `parsed_smali`.
    pub(crate) bad_rows: std::collections::HashSet<u32>,
    /// Set of class JNIs (`Lcom/Foo;` form) that resolve to a
    /// smali class in the bundle. The renderer consults this
    /// before marking a token as a clickable link — so
    /// references to platform types (`Ljava/lang/Object;`,
    /// `Landroid/...;`) and other unresolved classes render
    /// plain. Empty on non-smali editors; refreshed when a
    /// smali editor opens.
    pub(crate) resolvable_classes: std::sync::Arc<std::collections::HashSet<String>>,
}

/// Identifier for a class member within a smali class. Used to
/// label buffer ranges + route revert actions to the right
/// existing Shell method.
#[derive(Clone, Debug)]
pub(crate) enum MemberId {
    /// `.method` block, identified by `name(sig)return` for use
    /// with `revert_smali_method_edit`. `method_signature_jni`
    /// is the JNI-form sig — the underlying revert keys on it.
    Method { name: String, signature_jni: String },
    /// `.field` line. Same shape as methods, used with
    /// `revert_smali_field_edit`.
    Field { name: String, signature_jni: String },
}

/// Per-language highlighter selection. Line-local for v1: each
/// renderer paint re-tokenises only the visible rows, so even
/// large files stay cheap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HighlightMode {
    /// No highlighting — plain text. Default for ScriptEditor
    /// tabs until we add a JS tokeniser.
    None,
    /// Smali source (DEX classes). Uses `crate::smali::tokenize_smali_line`.
    Smali,
    /// XML — generic markup. Used by the plist editor and
    /// will also drive the AndroidManifest editor when that
    /// lands. Tokeniser is line-local; multi-line constructs
    /// (CDATA, multi-line comments) close at end-of-line and
    /// re-open on the next, which is good-enough for the
    /// plist files we'll be editing (single-line bodies).
    Xml,
}

impl CodeEditor {
    /// Build an editor from `text`. The buffer normalises line
    /// endings to `\n` internally; we keep the user-visible end-of-
    /// file behaviour identical to what they typed.
    pub fn from_string(text: impl Into<String>) -> Self {
        let buffer = text::Buffer::new(text::ReplicaId::LOCAL, next_buffer_id(), text);
        let snap = buffer.snapshot();
        let row_count = snap.row_count() as usize;
        let cached_max_line_bytes = compute_max_line_bytes(snap);
        Self {
            buffer,
            list_state: ListState::new(row_count, ListAlignment::Top, px(2000.)),
            dirty: false,
            cached_row_count: row_count,
            cached_max_line_bytes,
            cursor: 0,
            selection_anchor: None,
            desired_column: None,
            save_error: None,
            body_bounds: gpui::Bounds::default(),
            dragging: false,
            h_offset: gpui::Pixels::from(0.),
            highlight: HighlightMode::None,
            last_edit_at: None,
            parsed_smali: None,
            last_reparse_at: None,
            changed_rows: std::collections::HashSet::new(),
            bad_rows: std::collections::HashSet::new(),
            resolvable_classes: std::sync::Arc::new(std::collections::HashSet::new()),
        }
    }

    /// Pick the highlighter for this editor. Returns `self` for
    /// chained construction (`CodeEditor::from_string(body).with_highlight(HighlightMode::Smali)`).
    pub fn with_highlight(mut self, mode: HighlightMode) -> Self {
        self.highlight = mode;
        self
    }

    /// Pan the horizontal scroll by `dx`, clamped to [0, max].
    /// Called from the renderer's scroll-wheel handler.
    pub fn scroll_h_by(&mut self, dx: gpui::Pixels, max: gpui::Pixels) {
        use gpui::Pixels;
        let new_offset = (self.h_offset + dx).clamp(Pixels::from(0.), max);
        self.h_offset = new_offset;
    }

    /// Total bytes in the buffer's current visible text. Used to
    /// clamp cursor motion.
    fn len(&self) -> usize {
        self.buffer.snapshot().len()
    }

    /// Caret byte offset. Test-only accessor — the editor's
    /// production paths consult `self.cursor` internally.
    #[cfg(test)]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Caret as a `(row, column)` point, in **bytes** for the
    /// column (matching `rope::Point`). The renderer uses this to
    /// draw the caret on the correct line + position.
    pub fn cursor_point(&self) -> rope::Point {
        self.buffer.snapshot().offset_to_point(self.cursor)
    }

    /// Selection as a `(start, end)` byte range. When no selection
    /// is active, returns `(cursor, cursor)`.
    pub fn selection_range(&self) -> (usize, usize) {
        match self.selection_anchor {
            Some(anchor) if anchor != self.cursor => {
                if anchor < self.cursor {
                    (anchor, self.cursor)
                } else {
                    (self.cursor, anchor)
                }
            }
            _ => (self.cursor, self.cursor),
        }
    }

    /// Snapshot the buffer once and refresh the cached line count
    /// + max line width. Call after every mutation.
    fn refresh_cache(&mut self) {
        let snap = self.buffer.snapshot();
        let old_count = self.cached_row_count;
        let new_count = snap.row_count() as usize;
        self.cached_row_count = new_count;
        self.cached_max_line_bytes = compute_max_line_bytes(snap);
        // Splice only the count delta at the *end* of the list,
        // never the whole range. ListState::splice resets the
        // scroll-top whenever the spliced range contains the
        // current scroll-top — so splicing `0..old_count`
        // would slam the viewport back to row 0 on every
        // keystroke. Touching only the tail of the list lets
        // splice preserve the user's scroll position.
        //
        // For "content changed but count is the same" edits
        // (the common case of typing on one line) we splice
        // nothing — the renderer reads the current text from
        // the buffer per row, so the list doesn't need to be
        // told anything beyond "still N rows".
        match new_count.cmp(&old_count) {
            std::cmp::Ordering::Greater => {
                self.list_state
                    .splice(old_count..old_count, new_count - old_count);
            }
            std::cmp::Ordering::Less => {
                self.list_state.splice(new_count..old_count, 0);
            }
            std::cmp::Ordering::Equal => {}
        }
    }

    /// Total pixel width of the widest line — what the
    /// horizontal scrollbar can pan over. Used by the renderer.
    pub fn max_line_pixels(&self) -> f32 {
        self.cached_max_line_bytes as f32 * GLYPH_WIDTH
    }

    /// Apply an edit: replace `range` with `new_text`. Advances
    /// the cursor to the end of the inserted text.
    fn apply_edit(&mut self, range: std::ops::Range<usize>, new_text: &str) {
        let new_len = new_text.len();
        let start = range.start;
        self.buffer.edit([(range, new_text)]);
        self.cursor = start + new_len;
        self.selection_anchor = None;
        self.desired_column = None;
        self.dirty = true;
        // Any edit invalidates a stale save error — the next
        // save attempt will produce a fresh verdict.
        self.save_error = None;
        self.last_edit_at = Some(std::time::Instant::now());
        self.refresh_cache();
    }

    /// Re-parse the buffer text as a smali class and cache the
    /// result on `parsed_smali`. Driven by the idle-reparse loop
    /// in Shell once the buffer has been quiet long enough.
    /// On parse failure, keeps the previous good model so the
    /// UI doesn't flicker while the user is mid-edit.
    ///
    /// Also refreshes the line-shape error set (`bad_rows`)
    /// regardless of whether the whole-class parse succeeded —
    /// a class can be wholly parseable but still contain an
    /// unknown directive somewhere if the parser fell into a
    /// permissive arm; conversely a parse failure usually
    /// shows up as a row-shape mismatch we can locate. On
    /// success, clears `save_error`; on failure, sets it to
    /// the parser's message so the footer surfaces it.
    pub fn reparse_smali(&mut self) {
        self.last_reparse_at = Some(std::time::Instant::now());
        let body = self.text();
        self.bad_rows = compute_bad_rows(&body);
        match glass_api::parse_smali_class(&body) {
            Ok(c) => {
                self.parsed_smali = Some(c);
                self.save_error = None;
            }
            Err(e) => {
                // Hold onto the last good parse; users can keep
                // navigating links even while the syntax is
                // mid-edit and unparseable.
                self.save_error = Some(format_parse_error(&e.to_string()));
            }
        }
    }

    /// Whether an idle reparse is due — `true` if there's been
    /// an edit more recent than `last_reparse_at` *and* the
    /// most-recent edit is at least `min_idle` old. Used by the
    /// reparse loop to debounce.
    pub fn is_reparse_due(&self, min_idle: std::time::Duration) -> bool {
        let Some(edit) = self.last_edit_at else {
            return false;
        };
        if let Some(last) = self.last_reparse_at {
            if last >= edit {
                return false;
            }
        }
        edit.elapsed() >= min_idle
    }

    fn set_cursor(&mut self, offset: usize, extend_selection: bool) {
        let clamped = offset.min(self.len());
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
        } else {
            self.selection_anchor = None;
        }
        if clamped != self.cursor {
            self.cursor = clamped;
            self.desired_column = None;
        }
    }

    /// Move the caret by one character left/right (honouring char
    /// boundaries). Selection extends when `shift` is held.
    fn move_horizontal(&mut self, dir: i32, shift: bool) {
        let snap = self.buffer.snapshot();
        let len = snap.len();
        let target = if dir < 0 {
            // Walk left to the previous char boundary. We work
            // off the snapshot's chars stream rather than rolling
            // our own byte walker — keeps multi-byte UTF-8 safe.
            if self.cursor == 0 {
                0
            } else {
                prev_char_boundary(snap, self.cursor)
            }
        } else if self.cursor >= len {
            len
        } else {
            next_char_boundary(snap, self.cursor)
        };
        self.set_cursor(target, shift);
    }

    /// Move the caret one visual line up/down. Tries to land on
    /// `desired_column` (set when vertical motion started); falls
    /// back to the current column otherwise.
    fn move_vertical(&mut self, dir: i32, shift: bool) {
        let snap = self.buffer.snapshot();
        let here = snap.offset_to_point(self.cursor);
        let desired = self.desired_column.unwrap_or(here.column);
        let new_row = (here.row as i64 + dir as i64).max(0) as u32;
        let max_row = snap.max_point().row;
        if new_row > max_row {
            // Past the end — clamp to end of buffer, but remember
            // the column for further verticals.
            let end = snap.len();
            self.set_cursor(end, shift);
            self.desired_column = Some(desired);
            return;
        }
        // Pick min(desired, length of new row in bytes).
        let row_end_col = row_length_bytes(snap, new_row);
        let col = desired.min(row_end_col);
        let target = snap.point_to_offset(rope::Point::new(new_row, col));
        self.set_cursor(target, shift);
        self.desired_column = Some(desired);
    }

    fn move_line_start(&mut self, shift: bool) {
        let snap = self.buffer.snapshot();
        let here = snap.offset_to_point(self.cursor);
        let target = snap.point_to_offset(rope::Point::new(here.row, 0));
        self.set_cursor(target, shift);
    }

    fn move_line_end(&mut self, shift: bool) {
        let snap = self.buffer.snapshot();
        let here = snap.offset_to_point(self.cursor);
        let col = row_length_bytes(snap, here.row);
        let target = snap.point_to_offset(rope::Point::new(here.row, col));
        self.set_cursor(target, shift);
    }

    /// Move the caret by `dir * page_rows` lines. `page_rows` is
    /// supplied by the dispatcher from the renderer's body
    /// height — we don't know it here. Honours `desired_column`
    /// the same way Up/Down do.
    pub fn move_by_page(&mut self, dir: i32, page_rows: u32, shift: bool) {
        // Just repeated single-row motion — simple, and reuses
        // the existing clamp + desired-column logic.
        let steps = page_rows.max(1) as i32;
        for _ in 0..steps {
            self.move_vertical(dir, shift);
        }
    }

    /// Scroll the viewport so the caret's row is visible. Call
    /// after any motion or edit that could push the caret off
    /// screen (arrows, PageUp/Dn, Home/End, Enter, etc.).
    ///
    /// We don't use gpui's `scroll_to_reveal_item` because that
    /// snaps the viewport whenever the target row is at or
    /// above the current scroll-top — which means typing at the
    /// top of the buffer with the viewport scrolled down would
    /// yank the user back to row 0 on every keystroke. Our
    /// version is a no-op when the caret is already on a
    /// visible row.
    pub fn ensure_caret_visible(&self) {
        let row = self.cursor_point().row as usize;
        let body_h: f32 = self.body_bounds.size.height.into();
        // Fewer rows visible than the buffer claims when the
        // body is short — round down to whole rows so the last
        // partially-visible row is treated as "not really
        // visible." Min 1 so an unmeasured layout still has a
        // sensible reveal step.
        let visible_rows = ((body_h / LINE_HEIGHT).floor() as usize).max(1);
        let top = self.list_state.logical_scroll_top().item_ix;
        let bottom_exclusive = top + visible_rows;
        if row < top {
            // Above viewport: pull viewport up so caret row
            // sits at the top.
            self.list_state.scroll_to(gpui::ListOffset {
                item_ix: row,
                offset_in_item: gpui::Pixels::from(0.),
            });
        } else if row >= bottom_exclusive {
            // Below viewport: pull viewport down so caret row
            // sits at the bottom.
            let new_top = row.saturating_sub(visible_rows - 1);
            self.list_state.scroll_to(gpui::ListOffset {
                item_ix: new_top,
                offset_in_item: gpui::Pixels::from(0.),
            });
        }
        // else: already visible — no-op.
    }

    /// Select the entire buffer.
    fn select_all(&mut self) {
        let len = self.len();
        self.selection_anchor = Some(0);
        self.cursor = len;
        self.desired_column = None;
    }

    /// Replace the current selection (or insert at the caret if
    /// there's no selection) with `text`. Caret ends up at the
    /// end of the inserted text.
    fn insert_str(&mut self, text: &str) {
        let (a, b) = self.selection_range();
        self.apply_edit(a..b, text);
    }

    fn delete_left(&mut self) {
        let (a, b) = self.selection_range();
        if a != b {
            self.apply_edit(a..b, "");
            return;
        }
        if self.cursor == 0 {
            return;
        }
        let snap = self.buffer.snapshot();
        let prev = prev_char_boundary(snap, self.cursor);
        self.apply_edit(prev..self.cursor, "");
    }

    fn delete_right(&mut self) {
        let (a, b) = self.selection_range();
        if a != b {
            self.apply_edit(a..b, "");
            return;
        }
        let len = self.len();
        if self.cursor >= len {
            return;
        }
        let snap = self.buffer.snapshot();
        let next = next_char_boundary(snap, self.cursor);
        self.apply_edit(self.cursor..next, "");
    }

    /// Handle a keystroke. Returns true when the buffer changed
    /// (so the caller can flush dirty state, repaint, etc.).
    pub fn handle_key(
        &mut self,
        key: &str,
        shift: bool,
        cmd: bool,
        key_char: Option<&str>,
    ) -> bool {
        // Snapshot the cursor before so we can tell whether the
        // keystroke actually moved it. We don't want to scroll
        // the viewport when a key was a no-op (e.g. backspace
        // at offset 0): the user may have trackpad-scrolled the
        // viewport away from the caret on purpose.
        let cursor_before = self.cursor;
        let result = self.handle_key_inner(key, shift, cmd, key_char);
        let moved = self.cursor != cursor_before;
        if moved || result {
            // Either the caret moved or the buffer changed — in
            // both cases the user expects to see what they're
            // doing.
            self.ensure_caret_visible();
        }
        result
    }

    fn handle_key_inner(
        &mut self,
        key: &str,
        shift: bool,
        cmd: bool,
        key_char: Option<&str>,
    ) -> bool {
        if cmd {
            match key {
                "a" => {
                    self.select_all();
                    return false;
                }
                // c/x/v handled by caller (system clipboard);
                // s/f also caller-handled.
                _ => return false,
            }
        }
        match key {
            "left" => {
                self.move_horizontal(-1, shift);
                false
            }
            "right" => {
                self.move_horizontal(1, shift);
                false
            }
            "up" => {
                self.move_vertical(-1, shift);
                false
            }
            "down" => {
                self.move_vertical(1, shift);
                false
            }
            "home" => {
                self.move_line_start(shift);
                false
            }
            "end" => {
                self.move_line_end(shift);
                false
            }
            "backspace" => {
                self.delete_left();
                true
            }
            "delete" => {
                self.delete_right();
                true
            }
            "enter" => {
                self.insert_str("\n");
                true
            }
            "tab" => {
                // 4-space soft tab; matches our smali / disasm
                // editor convention. Real tab handling (insert
                // literal \t, indent-on-selection) can land
                // later.
                self.insert_str("    ");
                true
            }
            _ => {
                if let Some(s) = key_char {
                    if !s.is_empty() {
                        self.insert_str(s);
                        return true;
                    }
                }
                false
            }
        }
    }

    /// Read the buffer as a `String`. Used by the save flow.
    pub fn text(&self) -> String {
        self.buffer.snapshot().text()
    }

    /// Text inside the current selection. Returns `None` when
    /// there's no selection (just a caret). The Shell calls this
    /// to feed the system clipboard.
    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection_range();
        if a == b {
            return None;
        }
        let snap = self.buffer.snapshot();
        let mut s = String::with_capacity(b - a);
        for chunk in snap.as_rope().chunks_in_range(a..b) {
            s.push_str(chunk);
        }
        Some(s)
    }

    /// Cut the current selection out of the buffer. Returns the
    /// removed text so the Shell can place it on the clipboard.
    /// `None` when there's no selection — no-op.
    pub fn cut_selection(&mut self) -> Option<String> {
        let (a, b) = self.selection_range();
        if a == b {
            return None;
        }
        let s = {
            let snap = self.buffer.snapshot();
            let mut s = String::with_capacity(b - a);
            for chunk in snap.as_rope().chunks_in_range(a..b) {
                s.push_str(chunk);
            }
            s
        };
        self.apply_edit(a..b, "");
        Some(s)
    }

    /// Translate a window-coordinate point into a byte offset
    /// inside the buffer. Returns `None` when the body hasn't
    /// been laid out yet.
    ///
    /// Math: local_x — gutter — text_inset → column via
    /// `GLYPH_WIDTH`; local_y → row via `LINE_HEIGHT` plus the
    /// list's logical scroll top. Column clamps to the row's
    /// actual length so a click past the end snaps to end-of-
    /// line, and a click inside the gutter snaps to col 0 of the
    /// corresponding row.
    pub fn offset_for_window_point(&self, point: gpui::Point<gpui::Pixels>) -> Option<usize> {
        use gpui::Pixels;
        let b = self.body_bounds;
        if b.size.width <= Pixels::from(0.) || b.size.height <= Pixels::from(0.) {
            return None;
        }
        // Clamp into the bounds rather than reject outright —
        // a click 2px below the last line should still position
        // the caret at end of file; a click on the gutter snaps
        // to col 0 of the clicked row.
        let local_x: f32 = (point.x - b.origin.x)
            .clamp(Pixels::from(0.), b.size.width)
            .into();
        let local_y: f32 = (point.y - b.origin.y)
            .clamp(Pixels::from(0.), b.size.height)
            .into();

        // Subtract the gutter + text padding (`pl_2` = 8px) so
        // local_x is measured from the first character cell, then
        // add back the horizontal scroll so a click on the
        // visible line maps to the absolute column.
        let h: f32 = self.h_offset.into();
        let text_x = (local_x - self.gutter_width_px() - TEXT_INSET_PX).max(0.0) + h;

        // Visible-row index → buffer-row index via the list's
        // logical scroll top. ListState exposes the top item +
        // a sub-row pixel offset (the slice of the first row
        // that's been scrolled out of view); the row at the
        // top of the viewport is `top.item_ix`, and the
        // visible y=0 corresponds to buffer y = -offset_in_item
        // relative to that row's top edge.
        let top = self.list_state.logical_scroll_top();
        let offset_in_first: f32 = top.offset_in_item.into();
        let row_pixels = local_y + offset_in_first;
        let visible_row = (row_pixels / LINE_HEIGHT) as u32;
        let row = top.item_ix as u32 + visible_row;

        let snap = self.buffer.snapshot();
        let max_row = snap.max_point().row;
        let row = row.min(max_row);

        // Round to nearest glyph rather than floor — feels more
        // natural when the user clicks "between" characters.
        let col = ((text_x / GLYPH_WIDTH) + 0.5) as u32;
        let row_len = row_length_bytes(snap, row);
        let col = col.min(row_len);

        Some(snap.point_to_offset(rope::Point::new(row, col)))
    }

    /// Move the caret to `offset`, optionally extending the
    /// selection (shift-click) or starting a fresh one. Used by
    /// click + drag handlers. Bytes outside the buffer are
    /// clamped.
    pub fn move_cursor_to_offset(&mut self, offset: usize, extend: bool) {
        self.set_cursor(offset, extend);
    }

    /// Select the word containing `offset`. A "word" is a
    /// maximal run of alphanumeric / underscore bytes —
    /// matches the convention every other code editor uses for
    /// double-click. Cursor lands at the end of the word with
    /// the selection anchor at the start.
    pub fn select_word_at(&mut self, offset: usize) {
        let snap = self.buffer.snapshot();
        let len = snap.len();
        if len == 0 {
            return;
        }
        let start = offset.min(len);
        let bytes: Vec<u8> = snap.as_rope().chunks().flat_map(|c| c.bytes()).collect();
        // Expand left.
        let mut a = start;
        while a > 0 && is_word_byte(bytes[a - 1]) {
            a -= 1;
        }
        // Expand right.
        let mut b = start;
        while b < len && is_word_byte(bytes[b]) {
            b += 1;
        }
        if a == b {
            // Cursor isn't on a word char — leave caret in place.
            return;
        }
        self.selection_anchor = Some(a);
        self.cursor = b;
        self.desired_column = None;
        self.dragging = false;
    }

    /// Begin a click-drag: place the caret + anchor at `offset`.
    /// Subsequent mouse-move events while `dragging` is true
    /// call `move_cursor_to_offset(.., true)` to extend.
    pub fn begin_click_drag(&mut self, offset: usize, extend: bool) {
        if extend {
            // Shift-click: start the selection from the existing
            // caret rather than wherever the user is clicking.
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
            self.cursor = offset.min(self.len());
            self.desired_column = None;
        } else {
            self.selection_anchor = None;
            self.cursor = offset.min(self.len());
            self.desired_column = None;
        }
        self.dragging = true;
    }

    /// End a click-drag (mouse-up).
    pub fn end_click_drag(&mut self) {
        self.dragging = false;
    }

    /// Undo the last transaction (or group of transactions when
    /// they were merged within `transaction_group_interval`).
    /// Returns true when something was undone — caller refreshes
    /// the view.
    ///
    /// `text::Buffer` records a transaction per `buffer.edit` call,
    /// and each call to `CodeEditor::apply_edit` makes exactly one,
    /// so each typed character / paste / cut becomes its own undo
    /// step. Burst-typing groups by the buffer's own interval
    /// heuristic.
    pub fn undo(&mut self) -> bool {
        if self.buffer.undo().is_some() {
            self.after_history_step();
            true
        } else {
            false
        }
    }

    /// Redo the next transaction on the redo stack. Returns
    /// true when something was redone.
    pub fn redo(&mut self) -> bool {
        if self.buffer.redo().is_some() {
            self.after_history_step();
            true
        } else {
            false
        }
    }

    /// Refresh derived state after an undo/redo. Clears
    /// selection (Zed's text::Buffer doesn't restore anchors
    /// across undo for us), clamps cursor into the new buffer
    /// length, marks the editor dirty (undo doesn't get back to
    /// "saved" — the user has to Save to clear that), and
    /// resizes the visible-row list.
    fn after_history_step(&mut self) {
        let new_len = self.buffer.snapshot().len();
        self.cursor = self.cursor.min(new_len);
        self.selection_anchor = None;
        self.desired_column = None;
        self.save_error = None;
        // Undo/redo are themselves edits from the user's POV;
        // flag dirty so the footer reflects "buffer doesn't
        // match what's on disk".
        self.dirty = true;
        self.refresh_cache();
    }

    /// Insert `text` at the caret (or replace the selection
    /// when one is active). Used by the paste flow. Returns
    /// true when the buffer changed.
    pub fn paste_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        self.insert_str(text);
        true
    }

    /// Clear the dirty flag (the buffer is now in sync with
    /// disk). Called by the save flow after a successful write.
    pub fn mark_clean(&mut self) {
        self.dirty = false;
        self.save_error = None;
    }

    /// Replace the entire buffer with `text`. Used by the smali
    /// editor's revert flow to push the canonical (staged-or-
    /// original) text back into the editor after a revert
    /// outside the editor — e.g. the Changes dialog's "Revert"
    /// button. Resets cursor / selection to the start and
    /// crucially does NOT bump `last_edit_at`: this isn't a
    /// user edit and we don't want the auto-stage loop to
    /// pick it up.
    pub fn replace_all_text(&mut self, text: &str) {
        let snap_len = self.buffer.snapshot().len();
        self.buffer.edit([(0..snap_len, text)]);
        self.cursor = 0;
        self.selection_anchor = None;
        self.desired_column = None;
        self.save_error = None;
        // `last_edit_at` deliberately untouched — see doc above.
        // Updating cached_max_line_bytes + cached_row_count.
        let snap = self.buffer.snapshot();
        self.cached_row_count = snap.row_count() as usize;
        self.cached_max_line_bytes = compute_max_line_bytes(snap);
        self.list_state = ListState::new(self.cached_row_count, ListAlignment::Top, px(2000.));
    }

    /// Surface a save / parse error to the user. Cleared on the
    /// next edit or the next successful save.
    pub fn set_save_error(&mut self, msg: impl Into<String>) {
        self.save_error = Some(msg.into());
    }

    /// Current save error, if any.
    pub fn save_error(&self) -> Option<&str> {
        self.save_error.as_deref()
    }

    /// Total visual lines — used for the line-number gutter width
    /// and the list size.
    pub fn line_count(&self) -> usize {
        self.cached_row_count
    }

    /// Width of the gutter, in pixels, sized to fit the largest
    /// line number plus a small inset. 4 chars minimum so the
    /// gutter doesn't visually jitter as you scroll into bigger
    /// numbers.
    pub fn gutter_width_px(&self) -> f32 {
        let n_digits = digit_count(self.line_count().max(1)).max(4) as f32;
        // GLYPH_WIDTH per digit (matches the body font) + 12px inset.
        n_digits * GLYPH_WIDTH + 12.0
    }
}

/// Walk every row of the buffer and return the longest line's
/// length in bytes. Used to size the horizontal scrollbar.
///
/// Cost: O(n_rows) point-to-offset lookups. Fine for the size
/// of files we expect; if profiling ever shows it as a hot
/// spot we can stream the rope instead.
fn compute_max_line_bytes(snap: &text::BufferSnapshot) -> u32 {
    let n_rows = snap.row_count();
    let mut max = 0u32;
    for row in 0..n_rows {
        let len = row_length_bytes(snap, row);
        if len > max {
            max = len;
        }
    }
    max
}

/// Length of the given row in **bytes**, excluding the trailing
/// newline. Used for cursor clamping on vertical motion + line-end.
fn row_length_bytes(snap: &text::BufferSnapshot, row: u32) -> u32 {
    let max = snap.max_point();
    if row >= max.row {
        return max.column;
    }
    // Length = offset(row+1, 0) - offset(row, 0) - 1 (the \n).
    let start = snap.point_to_offset(rope::Point::new(row, 0));
    let end = snap.point_to_offset(rope::Point::new(row + 1, 0));
    (end - start).saturating_sub(1) as u32
}

/// Walk the buffer's rope to the previous valid char boundary
/// before `offset`. Multi-byte UTF-8 safe.
fn prev_char_boundary(snap: &text::BufferSnapshot, offset: usize) -> usize {
    let mut o = offset;
    while o > 0 {
        o -= 1;
        if snap.as_rope().is_char_boundary(o) {
            return o;
        }
    }
    0
}

/// Walk the buffer's rope to the next valid char boundary at or
/// after `offset + 1`.
fn next_char_boundary(snap: &text::BufferSnapshot, offset: usize) -> usize {
    let len = snap.len();
    let mut o = offset + 1;
    while o < len {
        if snap.as_rope().is_char_boundary(o) {
            return o;
        }
        o += 1;
    }
    len
}

/// Byte counts as part of a "word" for double-click selection.
/// Matches the convention used by most code editors: letters,
/// digits, underscore. Non-ASCII bytes (UTF-8 continuation +
/// leading bytes for chars ≥ U+0080) are included so identifiers
/// in non-Latin scripts still select cleanly; punctuation /
/// whitespace / control bytes are excluded.
fn is_word_byte(b: u8) -> bool {
    if b >= 0x80 {
        return true;
    }
    b.is_ascii_alphanumeric() || b == b'_'
}

fn digit_count(n: usize) -> usize {
    let mut n = n;
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

/// Approximate per-glyph width in the editor font, in pixels.
/// Courier New at `text_base` (16px) renders close to monospace
/// at ~9.6px per glyph. Tuned by eye to align the caret with the
/// underlying text; if it drifts we'll measure at runtime.
const GLYPH_WIDTH: f32 = 9.6;

/// Height of a single editor line. Matches the listing view's
/// row height so disassembly, smali, and the editor all share a
/// vertical rhythm. `pub` so the Shell-side PgUp/PgDn dispatcher
/// can convert pixel heights into row counts.
pub(crate) const LINE_HEIGHT: f32 = 22.0;

/// Horizontal inset between the gutter and the first character
/// of the line body. Matches `pl_2` (gpui's 0.5rem = 8px) on
/// the body span — kept as a const so click hit-testing in
/// `offset_for_window_point` stays in sync with the renderer.
const TEXT_INSET_PX: f32 = 8.0;

/// Fetch the text of the `index`-th line in the snapshot. Returns
/// an empty string if `index` is past the end (the virtualized
/// list can briefly request rows beyond `cached_row_count` during
/// resizes — better to return empty than panic).
fn nth_line(snapshot: &text::BufferSnapshot, index: usize) -> String {
    let target = index as u32;
    // Range over the single line: from `Point(target, 0)` to
    // `Point(target+1, 0)`, clamped to the buffer.
    let max = snapshot.max_point();
    if target > max.row {
        return String::new();
    }
    let start = rope::Point::new(target, 0);
    let end = if target == max.row {
        rope::Point::new(target, max.column)
    } else {
        rope::Point::new(target + 1, 0)
    };
    let start_off = snapshot.point_to_offset(start);
    let end_off = snapshot.point_to_offset(end);
    let mut s = String::with_capacity(end_off.saturating_sub(start_off));
    for chunk in snapshot.as_rope().chunks_in_range(start_off..end_off) {
        s.push_str(chunk);
    }
    // Strip the trailing newline so the row doesn't render an
    // extra blank slot.
    if s.ends_with('\n') {
        s.pop();
    }
    if s.ends_with('\r') {
        s.pop();
    }
    s
}
