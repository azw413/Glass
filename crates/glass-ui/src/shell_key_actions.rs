//! Window-level keyboard routing.
//!
//! The root element only wires GPUI actions to these methods. Keeping
//! the priority rules here makes the input ownership order explicit:
//! modal editors first, then the focused code editor / palette, then
//! listing or hex navigation underneath.

use gpui::{Context, KeyDownEvent};

use crate::{
    annotation_popover, class_decl_popover, field_popover, method_popover, op_editor,
    BinaryGrammar, PaletteMode, Shell,
};

impl Shell {
    fn annotation_stack_active(&self) -> bool {
        self.editing
            .annotation_stack
            .as_ref()
            .is_some_and(|stack| !stack.frames.is_empty())
    }

    /// Route left/right-style keys through the overlay stack. Returns
    /// true when an overlay consumed the key.
    fn route_overlay_named_key(&mut self, key: &'static str, cx: &mut Context<Self>) -> bool {
        if self.annotation_stack_active() {
            annotation_popover::handle_named_key(self, key, cx);
            return true;
        }
        if self.editing.class_decl.is_some() {
            class_decl_popover::handle_named_key(self, key, cx);
            return true;
        }
        if self.editing.field.is_some() {
            field_popover::handle_named_key(self, key, cx);
            return true;
        }
        if self.editing.method.is_some() {
            method_popover::handle_named_key(self, key, cx);
            return true;
        }
        if self.editing.op.is_some() {
            op_editor::handle_named_key(self, key, cx);
            return true;
        }
        false
    }

    /// Route printable/editing keystrokes through the overlay stack.
    /// Returns true when an overlay consumed the key.
    fn route_overlay_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) -> bool {
        // Annotation stack sits on top of any parent popover, so it
        // grabs keys first when active.
        if self.annotation_stack_active() {
            annotation_popover::handle_key(self, keystroke, cx);
            return true;
        }
        if self.editing.class_decl.is_some() {
            class_decl_popover::handle_key(self, keystroke, cx);
            return true;
        }
        if self.editing.field.is_some() {
            field_popover::handle_key(self, keystroke, cx);
            return true;
        }
        if self.editing.method.is_some() {
            method_popover::handle_key(self, keystroke, cx);
            return true;
        }
        if self.editing.op.is_some() {
            op_editor::handle_key(self, keystroke, cx);
            return true;
        }
        false
    }

    pub(crate) fn route_escape_key(&mut self, cx: &mut Context<Self>) {
        // Esc cancels an in-flight disasm / hex edit before doing
        // anything else — the inline TextInput visually dominates so
        // it should be the first thing dismissed.
        if self.editing.disasm.is_some() {
            self.cancel_disasm_edit(cx);
            return;
        }
        if self.editing.hex.is_some() {
            self.cancel_hex_edit(cx);
            return;
        }
        if self.annotation_stack_active() {
            self.cancel_annotation_frame(cx);
            return;
        }
        if self.editing.class_decl.is_some() {
            self.cancel_class_decl_edit(cx);
            return;
        }
        if self.editing.field.is_some() {
            self.cancel_field_edit(cx);
            return;
        }
        if self.editing.method.is_some() {
            self.cancel_method_edit(cx);
            return;
        }
        if self.editing.op.is_some() {
            // Progressive cancel: if the dropdown is up, collapse it
            // first so the user can keep typing in the editor. A
            // second Esc closes the editor proper.
            let has_suggestions = self
                .editing
                .op
                .as_ref()
                .is_some_and(|e| !e.suggestions.is_empty());
            if has_suggestions {
                if let Some(state) = self.editing.op.as_mut() {
                    state.suggestions.clear();
                    state.suggestion_selected = 0;
                    cx.notify();
                }
                return;
            }
            self.cancel_op_edit(cx);
            return;
        }
        if self.changes_dialog_open {
            self.close_changes_dialog(cx);
            return;
        }
        // Esc closes any annotation-edit cleanly first; the
        // palette-as-editor case is unambiguous because the edit's
        // chip is already showing in place of the normal results list.
        if self.editing.annotation.is_some() {
            self.cancel_annotation_edit(cx);
            return;
        }
        // Esc on a scoped palette first clears the scope — back to
        // bundle-wide search. Only a second Esc closes the palette
        // outright.
        if self.palette.open && self.palette.scope.is_some() {
            self.clear_palette_scope(cx);
            return;
        }
        self.close_palette(cx);
        self.close_context_menu(cx);
        self.close_about(cx);
        self.close_colour_picker(cx);
    }

    pub(crate) fn route_vertical_key(
        &mut self,
        key: &'static str,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        // Priority order: disasm suggestions → op/code editors →
        // palette → listing-row selection.
        if self.editing.disasm.is_some() {
            self.move_disasm_suggestion_pub(delta, cx);
            return;
        }
        // While the op-edit inline editor is open the arrow keys
        // should stay inside its TextInput — without this guard they
        // fall through and shift the row selection underneath the
        // editor.
        if self.editing.op.is_some() {
            op_editor::handle_named_key(self, key, cx);
            return;
        }
        // Code editor (script / smali) wants vertical motion to move
        // the caret, not the palette / listing selection.
        if self.active_tab_is_code_editor() {
            self.code_editor_handle_named_key(key, cx);
            return;
        }
        if self.palette.open {
            self.palette_move(delta, cx);
            return;
        }
        self.move_listing_selection(delta, cx);
    }

    pub(crate) fn route_page_scroll_key(&mut self, direction: i32, cx: &mut Context<Self>) {
        if self.active_tab_is_code_editor() {
            self.code_editor_page_scroll(direction, cx);
            return;
        }
        self.listing_page_scroll(direction, cx);
    }

    pub(crate) fn route_hex_cursor_key(
        &mut self,
        key: &'static str,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        // Class-decl / field popovers steal Left/Right for caret
        // movement inside the focused input. Other edits / palette
        // also need the key for their own buffers.
        if self.route_overlay_named_key(key, cx) {
            return;
        }
        if self.active_tab_is_code_editor() {
            self.code_editor_handle_named_key(key, cx);
            return;
        }
        if self.editing.disasm.is_some() || self.editing.hex.is_some() || self.palette.open {
            return;
        }
        self.hex_move_byte(delta, cx);
    }

    pub(crate) fn route_activate_key(&mut self, cx: &mut Context<Self>) {
        // Priority order:
        //   1. Disasm suggestion highlight (insert it)
        //   2. Disasm edit in flight (commit it)
        //   3. Hex edit in flight (commit it)
        //   4. Palette open (activate selection)
        //   5. Listing row selected (open it for editing)
        if let Some(e) = self.editing.disasm.as_ref() {
            if !e.suggestions.is_empty() {
                self.commit_disasm_suggestion_pub(cx);
                return;
            }
            self.commit_disasm_edit(cx);
            return;
        }
        if self.editing.hex.is_some() {
            self.commit_hex_edit(cx);
            return;
        }
        // The inline op-edit's Enter has to win against the
        // listing-row "edit selected line" handler below. Without
        // this, the action keymap routes Enter straight past us into
        // `edit_selected_listing_row` and the op-edit input never
        // sees it. The action binding is plain `enter` only (no
        // modifiers), so Cmd-Enter still flows through the
        // on_key_down listener and gets the "commit + insert below"
        // treatment there.
        if self.editing.op.is_some() {
            // Enter inside the op editor: if the autocomplete
            // dropdown is open, accept the highlighted suggestion.
            // Only commit the edit when there's nothing to accept —
            // otherwise pressing Enter to pick e.g. a register would
            // also try to parse the half-finished line.
            let has_suggestions = self
                .editing
                .op
                .as_ref()
                .is_some_and(|e| !e.suggestions.is_empty());
            if has_suggestions {
                self.accept_op_edit_suggestion(cx);
            } else {
                self.commit_op_edit(cx);
            }
            return;
        }
        if self.palette.open {
            self.palette_activate(cx);
            return;
        }
        if self.hex_open_edit_at_selection(cx) {
            return;
        }
        // If the selected row in the active smali tab is a
        // class-declaration line, Enter opens the class-decl popover —
        // mirrors the double-click behaviour.
        if self.smali_open_class_decl_at_selection(cx) {
            return;
        }
        if self.smali_open_field_at_selection(cx) {
            return;
        }
        if self.smali_open_method_at_selection(cx) {
            return;
        }
        if self.smali_open_op_edit_at_selection(cx) {
            return;
        }
        self.edit_selected_listing_row(cx);
    }

    pub(crate) fn route_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &ev.keystroke;
        // Escape always closes the About modal first if it's up —
        // beats palette handling.
        if self.about_open && keystroke.key == "escape" {
            self.close_about(cx);
            return;
        }
        // Disasm + hex edits capture all printable keystrokes while
        // active. Enter/Esc are handled by their own actions above
        // (PaletteActivate / PaletteClose) so they don't fall through
        // here.
        if self.editing.disasm.is_some() {
            self.disasm_edit_handle_key(keystroke, cx);
            return;
        }
        if self.editing.hex.is_some() {
            self.hex_edit_handle_key(keystroke, cx);
            return;
        }
        if self.route_overlay_key(keystroke, cx) {
            return;
        }
        // Script editor — when the active tab is a ScriptEditor,
        // route all keystrokes (typing, arrows, backspace, etc.)
        // into its rope-backed buffer. Wraps the chain *after* the
        // popovers/op-edit because those overlay surfaces should win
        // when both are active.
        if self.code_editor_handle_key(ev, cx) {
            return;
        }
        if !self.palette.open {
            return;
        }
        // Palette-global chords that beat the editor:
        //   Tab in Binary+Asm → commit autocomplete template
        //   ⌘B in Binary → toggle bytes / asm grammar
        // Everything else (typing, ⌘V, arrows, etc.) is forwarded to
        // the active TextInput.
        if keystroke.key == "tab"
            && self.palette.mode == PaletteMode::Binary
            && self.palette.bin_grammar == BinaryGrammar::Asm
            && self.editing.annotation.is_none()
        {
            self.palette_asm_commit_template(cx);
            return;
        }
        if keystroke.modifiers.platform
            && keystroke.key == "b"
            && self.palette.mode == PaletteMode::Binary
            && self.editing.annotation.is_none()
        {
            self.palette_toggle_bin_grammar(cx);
            return;
        }
        self.palette_handle_key(keystroke, cx);
    }
}
