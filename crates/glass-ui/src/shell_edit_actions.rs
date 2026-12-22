use gpui::Context;

use crate::shell_analysis::{parse_field_decl_line, parse_method_decl_line};
use crate::{Shell, TabKind};

impl Shell {
    // ---- Annotation write helpers (Phase 4) -----------------------

    /// Merge-mutate an annotation slot. Read whatever's currently
    /// stored, apply `mutate`, persist via `set_annotation` (or
    /// `clear_annotation` if the result has every facet unset),
    /// then refresh the in-memory index on `LoadedBundle` so the
    /// renderer + pane pick up the change immediately. Auto-opens
    /// the annotations pane on a successful first-write.
    pub(crate) fn write_annotation(
        &mut self,
        artifact: glass_db::ArtifactId,
        key: glass_db::AnnotationKey,
        mutate: impl FnOnce(&mut glass_db::Annotation),
    ) -> anyhow::Result<()> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no glass-db handle"))?;
        let mut current = db
            .load_annotations(&artifact)?
            .into_iter()
            .find(|(k, _)| k == &key)
            .map(|(_, v)| v)
            .unwrap_or_default();
        mutate(&mut current);
        if current.is_empty() {
            db.clear_annotation(artifact.clone(), key.clone());
        } else {
            db.set_annotation(artifact.clone(), key.clone(), current.clone());
        }
        db.flush()?;
        self.refresh_artifact_annotations(&artifact)?;
        if !self.annotations_pane_open {
            self.annotations_pane_open = true;
            self.save_state();
        }
        Ok(())
    }

    /// Remove every facet at a key. Used by "Clear annotation".
    pub(crate) fn clear_annotation_full(
        &mut self,
        artifact: glass_db::ArtifactId,
        key: glass_db::AnnotationKey,
    ) -> anyhow::Result<()> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no glass-db handle"))?;
        db.clear_annotation(artifact.clone(), key);
        db.flush()?;
        self.refresh_artifact_annotations(&artifact)?;
        Ok(())
    }

    /// Re-read annotations for every artifact in the loaded
    /// bundle. Called by the DB-mtime poller so writes made via
    /// CLI / MCP land in the GUI without a bundle reload.
    pub(crate) fn refresh_all_annotations(&mut self, cx: &mut Context<Self>) {
        let Some(ids) = self.bundle().map(|b| b.artifact_ids.as_ref().clone()) else {
            return;
        };
        for aid in ids.iter() {
            if let Err(e) = self.refresh_artifact_annotations(aid) {
                tracing::warn!(artifact = %aid, "annotation reload failed: {e:#}");
            }
        }
        cx.notify();
    }

    /// Rebuild the per-artifact AnnotationIndex from the DB and
    /// splice it back into the LoadedBundle. The bundle's
    /// `annotations` map is Arc-wrapped, so we make_mut the outer
    /// and only the one artifact's entry is rebuilt.
    pub(crate) fn refresh_artifact_annotations(
        &mut self,
        artifact: &glass_db::ArtifactId,
    ) -> anyhow::Result<()> {
        // Compute the new index while only the DB is borrowed,
        // then drop that borrow before mutably grabbing the bundle.
        let new_index = match self.db.as_ref() {
            Some(db) => crate::annotations::load_for_artifacts(db, std::slice::from_ref(artifact)),
            None => return Ok(()),
        };
        let Some(bundle) = self.bundle_mut() else {
            return Ok(());
        };
        let map = std::sync::Arc::make_mut(&mut bundle.annotations);
        if let Some((aid, idx)) = new_index.into_iter().next() {
            map.insert(aid, idx);
        } else {
            map.remove(artifact);
        }
        Ok(())
    }

    // ---- Disasm-row instruction editor moved to `crate::editor` ---
    // Methods (still on `Shell` via a sibling `impl Shell` block in
    // that module): begin_disasm_edit_at_address, begin_disasm_edit,
    // disasm_edit_handle_key, click_disasm_suggestion,
    // move_disasm_suggestion(_pub), commit_disasm_suggestion(_pub),
    // refresh_disasm_edit_suggestions, commit_disasm_edit,
    // cancel_disasm_edit, revert_disasm_edit. Call sites use the
    // same `self.foo(…)` syntax — no renames needed.

    // ---- Hex edit -----------------------------------------------------

    /// Open a string-item edit at `addr`. Uses the existing
    /// `item_extent_for` heuristic to determine the item bounds
    /// (covering symbol size, or NUL-scan in strings sections),
    /// reads up to the first NUL within that range as the
    /// initial text, then displays a popover.
    pub(crate) fn begin_hex_string_edit(
        &mut self,
        artifact: glass_db::ArtifactId,
        addr: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(bundle) = self.bundle() else { return };
        let Some((start, end)) = crate::listing_render::item_extent_for(bundle, &artifact, addr)
        else {
            return;
        };
        let length = end.saturating_sub(start) as usize;
        if length == 0 {
            return;
        }
        // Decode bytes [start, end) up to first NUL as the
        // editable text. Reuses data_byte_at so already-staged
        // edits show their live content in the popover.
        let mut decoded = String::new();
        for off in 0..length {
            let Some(b) = bundle.data_byte_at(&artifact, start + off as u64) else {
                break;
            };
            if b == 0 {
                break;
            }
            if (0x20..=0x7e).contains(&b) {
                decoded.push(b as char);
            } else {
                decoded.push('·');
            }
        }
        self.editing.hex = Some(crate::HexEditState {
            artifact,
            address: start,
            length,
            input: crate::text_input::TextInput::from_text(decoded),
            error: None,
            kind: crate::HexEditKind::String,
        });
        cx.notify();
    }

    /// Open a single-byte edit at `addr`. Pre-populates the
    /// input with the current byte's hex pair (which may already
    /// be a staged edit — `bundle.data_byte_at` is the source of
    /// truth, not the underlying file bytes).
    pub(crate) fn begin_hex_byte_edit(
        &mut self,
        artifact: glass_db::ArtifactId,
        addr: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(bundle) = self.bundle() else { return };
        let Some(b) = bundle.data_byte_at(&artifact, addr) else {
            return;
        };
        self.editing.hex = Some(crate::HexEditState {
            artifact,
            address: addr,
            length: 1,
            input: crate::text_input::TextInput::from_text(format!("{b:02x}")),
            error: None,
            kind: crate::HexEditKind::Byte,
        });
        cx.notify();
    }

    pub(crate) fn hex_edit_handle_key(
        &mut self,
        k: &gpui::Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(edit) = self.editing.hex.as_mut() else {
            return false;
        };
        let shift = k.modifiers.shift;
        let cmd = k.modifiers.platform || k.modifiers.control;
        let alt = k.modifiers.alt;
        let key_char = k.key_char.as_deref();
        let app: &mut gpui::App = &mut *cx;
        let _ = edit
            .input
            .handle_key(&k.key, shift, cmd, alt, key_char, app);
        edit.error = None;
        cx.notify();
        true
    }

    /// Commit the in-flight hex edit. Validates the input
    /// against `kind` (1 hex pair for Byte, length-bounded
    /// string for String) and stages an Edit. Closes the edit
    /// on success; leaves it open with an error chip on failure.
    pub(crate) fn commit_hex_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.editing.hex.clone() else {
            return;
        };
        let source = edit.input.text().trim().to_string();
        let Some(bundle) = self.bundle() else { return };
        // Look up the original bytes for this span.
        let mut original = Vec::with_capacity(edit.length);
        for off in 0..edit.length {
            let Some(b) = bundle.data_byte_at(&edit.artifact, edit.address + off as u64) else {
                if let Some(e) = self.editing.hex.as_mut() {
                    e.error = Some("address span runs past section end".to_string());
                }
                cx.notify();
                return;
            };
            original.push(b);
        }
        let new_bytes_result: Result<Vec<u8>, String> = match edit.kind {
            crate::HexEditKind::Byte => {
                let s = source.replace(' ', "");
                if s.len() != 2 {
                    Err("expected 2 hex digits".to_string())
                } else if let Ok(b) = u8::from_str_radix(&s, 16) {
                    Ok(vec![b])
                } else {
                    Err(format!("not hex: {s:?}"))
                }
            }
            crate::HexEditKind::String => {
                // The new bytes occupy exactly the original
                // item length (`edit.length`). Anything shorter
                // gets NUL-padded — and since the buffer is
                // zero-initialised, that's automatic. We only
                // reject inputs that would fill the whole span
                // with no room for a NUL terminator, which
                // would break readers scanning for one.
                let raw = source.as_bytes();
                if raw.len() > edit.length {
                    Err(format!(
                        "string is {} bytes; max {}",
                        raw.len(),
                        edit.length
                    ))
                } else if raw.len() == edit.length && !raw.contains(&0) {
                    Err(format!(
                        "string is {} bytes — no room for the trailing NUL; \
                         shorten by 1 byte",
                        raw.len()
                    ))
                } else {
                    let mut v = vec![0u8; edit.length];
                    v[..raw.len()].copy_from_slice(raw);
                    Ok(v)
                }
            }
        };
        let new_bytes = match new_bytes_result {
            Ok(v) => v,
            Err(msg) => {
                if let Some(e) = self.editing.hex.as_mut() {
                    e.error = Some(msg);
                }
                cx.notify();
                return;
            }
        };
        let (kind_label, display) = match edit.kind {
            crate::HexEditKind::Byte => (
                crate::edits::EditKind::Bytes,
                format!("{:02x}", new_bytes[0]),
            ),
            crate::HexEditKind::String => (crate::edits::EditKind::String, source.clone()),
        };
        let staged = crate::edits::Edit {
            artifact: edit.artifact.clone(),
            vaddr: edit.address,
            kind: kind_label,
            new_bytes,
            original_bytes: original,
            source_text: source,
            display,
            absorbed_following: 0,
        };
        if let Some(b) = self.bundle_mut() {
            b.edits.insert(staged);
        }
        self.editing.hex = None;
        cx.notify();
    }

    pub(crate) fn cancel_hex_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing.hex.take().is_some() {
            cx.notify();
        }
    }

    // ---- Class-declaration popover ----------------------------------

    /// If the active smali tab's selected row is part of the class
    /// declaration (`.class`, `.super`, `.implements`, `.source`),
    /// open the popover and return `true`. Otherwise return `false`
    /// so the caller can try another Enter behaviour.
    pub(crate) fn smali_open_class_decl_at_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(active) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(active) else {
            return false;
        };
        if !matches!(tab.kind, TabKind::SmaliEditor { .. }) {
            return false;
        }
        let Some(row) = tab.selected_row else {
            return false;
        };
        let Some(lines) = tab.lines.as_ref() else {
            return false;
        };
        let mask = crate::class_decl_popover::class_decl_row_mask(lines.as_slice());
        if !mask.get(row).copied().unwrap_or(false) {
            return false;
        }
        self.open_class_decl_edit(cx);
        true
    }

    /// Open the class-decl editor for the currently-active smali
    /// tab. Looks up the typed `SmaliClass` (preferring any staged
    /// edit) and seeds the popover state with its current values.
    pub(crate) fn open_class_decl_edit(&mut self, cx: &mut Context<Self>) {
        let Some(bundle) = self.bundle() else { return };
        let Some(active) = self.active_tab else {
            return;
        };
        let Some(class_jni) = self.tabs.get(active).and_then(|t| match &t.kind {
            TabKind::SmaliEditor { class_jni, .. } => Some(class_jni.clone()),
            _ => None,
        }) else {
            return;
        };
        // Find the (artifact, jni) pair that owns this class — we
        // index `smali_classes` by both, so walk to recover the
        // artifact id for the picked jni.
        let owner = bundle.smali_classes.iter().find_map(|((aid, jni), c)| {
            if jni == &class_jni {
                Some((aid.clone(), c.clone()))
            } else {
                None
            }
        });
        let Some((artifact, original)) = owner else {
            return;
        };
        // If an edit is staged, seed from that instead so re-opening
        // shows the in-progress edits.
        let class = bundle
            .smali_edits
            .get(&artifact, &class_jni)
            .map(|e| e.modified.clone())
            .unwrap_or(original);
        self.editing.class_decl = Some(crate::class_decl_popover::ClassDeclEditState::from_class(
            artifact, class_jni, &class,
        ));
        cx.notify();
    }

    pub(crate) fn cancel_class_decl_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing.class_decl.take().is_some() {
            cx.notify();
        }
    }

    /// Save the in-progress class-decl form into the bundle's
    /// `smali_edits` registry. Invalidates the active smali tab's
    /// line cache so the next paint re-renders from the modified
    /// class.
    pub(crate) fn commit_class_decl_edit(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.editing.class_decl.take() else {
            return;
        };
        if state.validate().is_err() {
            // Validation should already gate the Save button, but
            // a key-route can also reach here. Put the state back
            // and notify so the validation message shows.
            self.editing.class_decl = Some(state);
            cx.notify();
            return;
        }
        let artifact = state.artifact.clone();
        let class_jni = state.class_jni.clone();
        // Build the modified SmaliClass from the original. We have
        // to pull `original` out of `bundle.smali_classes` while
        // we hold an immutable view, then transition to a mutable
        // borrow to stage the edit. Clone to avoid the borrow split.
        let modified = {
            let Some(bundle) = self.bundle() else {
                self.editing.class_decl = Some(state);
                cx.notify();
                return;
            };
            let key = (artifact.clone(), class_jni.clone());
            let Some(original) = bundle.smali_classes.get(&key) else {
                self.editing.class_decl = Some(state);
                cx.notify();
                return;
            };
            state.build_modified(original)
        };
        let resync_artifact = artifact.clone();
        if let Some(bundle) = self.bundle_mut() {
            bundle.smali_edits.insert(crate::smali_edits::SmaliEdit {
                key: crate::smali_edits::SmaliEditKey {
                    artifact,
                    class_jni: class_jni.clone(),
                },
                modified,
            });
        }
        // Invalidate the active smali tab's line cache so the
        // next paint re-renders from the modified class.
        if let Some(active) = self.active_tab {
            if let Some(tab) = self.tabs.get_mut(active) {
                if matches!(tab.kind, TabKind::SmaliEditor { .. }) {
                    tab.lines = None;
                }
            }
        }
        // Resync any open SmaliEditor buffer.
        self.resync_smali_editor_buffer(&resync_artifact, &class_jni);
        cx.notify();
    }

    // ---- Changes dialog ----------------------------------------------

    pub(crate) fn toggle_changes_dialog(&mut self, cx: &mut Context<Self>) {
        self.changes_dialog_open = !self.changes_dialog_open;
        self.changes_dialog_confirm_abandon = false;
        cx.notify();
    }

    pub(crate) fn open_changes_dialog(&mut self, cx: &mut Context<Self>) {
        self.changes_dialog_open = true;
        self.changes_dialog_confirm_abandon = false;
        cx.notify();
    }

    pub(crate) fn close_changes_dialog(&mut self, cx: &mut Context<Self>) {
        if self.changes_dialog_open {
            self.changes_dialog_open = false;
            self.changes_dialog_confirm_abandon = false;
            cx.notify();
        }
    }

    pub(crate) fn arm_abandon_confirm(&mut self, cx: &mut Context<Self>) {
        self.changes_dialog_confirm_abandon = true;
        cx.notify();
    }

    pub(crate) fn abandon_all_disasm_edits(&mut self, cx: &mut Context<Self>) {
        if let Some(b) = self.bundle_mut() {
            b.edits.clear();
            b.smali_edits.clear();
        }
        self.changes_dialog_confirm_abandon = false;
        self.changes_dialog_open = false;
        // Smali tabs cache their rendered lines — invalidate every
        // smali tab so the next paint re-renders from the original
        // class body. Snapshot scroll first so the user lands
        // where they were once the lines are rebuilt.
        for tab in &mut self.tabs {
            if matches!(tab.kind, TabKind::SmaliEditor { .. }) {
                tab.pending_scroll_restore = Some(tab.scroll.logical_scroll_top());
                tab.lines = None;
            }
        }
        cx.notify();
    }

    /// Drop the staged smali-class edit for `(artifact, class_jni)`
    /// and invalidate any open smali tab for the same class so the
    /// next paint re-renders from the original body.
    pub(crate) fn revert_smali_class_edit(
        &mut self,
        artifact: glass_db::ArtifactId,
        class_jni: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(b) = self.bundle_mut() {
            b.smali_edits.remove(&artifact, &class_jni);
        }
        for tab in &mut self.tabs {
            if let TabKind::SmaliEditor { class_jni: jni, .. } = &tab.kind {
                if jni == &class_jni {
                    tab.pending_scroll_restore = Some(tab.scroll.logical_scroll_top());
                    tab.lines = None;
                }
            }
        }
        // Also resync any open SmaliEditor for this class: the
        // buffer needs to drop back to the original text, else
        // the next auto-stage will simply re-stage it.
        self.resync_smali_editor_buffer(&artifact, &class_jni);
        cx.notify();
    }

    /// Revert a single field's staged changes. Restores that
    /// field to its original lifted version inside the staged
    /// class. If the result happens to equal the original class
    /// in full, the class-level staged edit is dropped entirely.
    pub(crate) fn revert_smali_field_edit(
        &mut self,
        artifact: glass_db::ArtifactId,
        class_jni: String,
        field_name: String,
        field_signature_jni: String,
        cx: &mut Context<Self>,
    ) {
        self.revert_member_edit(artifact, class_jni, cx, |original, modified| {
            let Some(orig_field) = original
                .fields
                .iter()
                .find(|f| f.name == field_name && f.signature.to_jni() == field_signature_jni)
            else {
                return;
            };
            if let Some(slot) = modified
                .fields
                .iter_mut()
                .position(|f| f.name == field_name && f.signature.to_jni() == field_signature_jni)
            {
                modified.fields[slot] = orig_field.clone();
            }
        });
    }

    /// Revert a single method's staged changes. Symmetric to
    /// `revert_smali_field_edit`.
    pub(crate) fn revert_smali_method_edit(
        &mut self,
        artifact: glass_db::ArtifactId,
        class_jni: String,
        method_name: String,
        method_signature_jni: String,
        cx: &mut Context<Self>,
    ) {
        self.revert_member_edit(artifact, class_jni, cx, |original, modified| {
            let Some(orig_method) = original
                .methods
                .iter()
                .find(|m| m.name == method_name && m.signature.to_jni() == method_signature_jni)
            else {
                return;
            };
            if let Some(slot) = modified
                .methods
                .iter_mut()
                .position(|m| m.name == method_name && m.signature.to_jni() == method_signature_jni)
            {
                modified.methods[slot] = orig_method.clone();
            }
        });
    }

    /// Shared revert helper for fields and methods. Takes a
    /// closure that mutates the staged class to roll back one
    /// member, then either re-stages the trimmed class or drops
    /// the class edit entirely when it becomes a no-op.
    fn revert_member_edit<F>(
        &mut self,
        artifact: glass_db::ArtifactId,
        class_jni: String,
        cx: &mut Context<Self>,
        mutate: F,
    ) where
        F: FnOnce(&smali::types::SmaliClass, &mut smali::types::SmaliClass),
    {
        let (original, mut modified) = {
            let Some(bundle) = self.bundle() else { return };
            let Some(original) = bundle
                .smali_classes
                .get(&(artifact.clone(), class_jni.clone()))
                .cloned()
            else {
                return;
            };
            let modified = bundle
                .smali_edits
                .get(&artifact, &class_jni)
                .map(|e| e.modified.clone())
                .unwrap_or_else(|| original.clone());
            (original, modified)
        };
        mutate(&original, &mut modified);
        // If the result is identity-equal to the original (via
        // writer output, same trick the class-decl tint uses),
        // drop the edit entirely. Otherwise re-stage.
        if original.to_smali() == modified.to_smali() {
            self.revert_smali_class_edit(artifact, class_jni, cx);
            return;
        }
        self.stage_smali_class_edit(artifact.clone(), class_jni.clone(), modified, cx);
        // Resync any open SmaliEditor buffer so it matches the
        // post-revert staged text — without this, the editor
        // would still hold the un-reverted member and the next
        // auto-stage would re-stage the same change.
        self.resync_smali_editor_buffer(&artifact, &class_jni);
    }

    // ---- Field popover -------------------------------------------------

    /// Enter-on-row entry point. If the selected row in the active
    /// smali tab is a `.field` line, opens the field popover and
    /// returns `true` so the caller short-circuits the normal Enter
    /// chain.
    pub(crate) fn smali_open_field_at_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(active) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(active) else {
            return false;
        };
        if !matches!(tab.kind, TabKind::SmaliEditor { .. }) {
            return false;
        }
        let Some(row) = tab.selected_row else {
            return false;
        };
        let line = tab.lines.as_ref().and_then(|v| v.get(row)).cloned();
        let Some(line) = line else { return false };
        if !crate::field_popover::line_is_field_decl(line.as_ref()) {
            return false;
        }
        self.open_field_edit_for_line(line.as_ref(), cx)
    }

    /// Double-click / Enter handler called once we already know the
    /// row text is a `.field` line. Parses the field name +
    /// signature out of the line text to identify which field in
    /// the active class to open. Returns whether the popover opened.
    pub(crate) fn open_field_edit_for_line(&mut self, line: &str, cx: &mut Context<Self>) -> bool {
        let Some(bundle) = self.bundle() else {
            return false;
        };
        let Some(active) = self.active_tab else {
            return false;
        };
        let Some(class_jni) = self.tabs.get(active).and_then(|t| match &t.kind {
            TabKind::SmaliEditor { class_jni, .. } => Some(class_jni.clone()),
            _ => None,
        }) else {
            return false;
        };
        // Recover (name, signature) from the `.field` line —
        // shape is `.field <mods> <name>:<sig>[ = <init>]`.
        let Some((field_name, field_sig)) = parse_field_decl_line(line) else {
            return false;
        };
        // Find the owning artifact + class. Prefer the staged
        // edit so re-opening shows in-progress edits.
        let owner = bundle.smali_classes.iter().find_map(|((aid, jni), c)| {
            if jni == &class_jni {
                Some((aid.clone(), c.clone()))
            } else {
                None
            }
        });
        let Some((artifact, original)) = owner else {
            return false;
        };
        let class = bundle
            .smali_edits
            .get(&artifact, &class_jni)
            .map(|e| e.modified.clone())
            .unwrap_or(original);
        let field = class
            .fields
            .iter()
            .find(|f| f.name == field_name && f.signature.to_jni() == field_sig);
        let Some(field) = field else { return false };
        self.editing.field = Some(crate::field_popover::FieldEditState::from_field(
            artifact, class_jni, &class, field,
        ));
        cx.notify();
        true
    }

    pub(crate) fn cancel_field_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing.field.take().is_some() {
            cx.notify();
        }
    }

    /// Save the in-progress field form into the bundle's
    /// `smali_edits` registry. Replaces the matching field on a
    /// clone of the parent class; if a class edit already exists,
    /// the new field overlay is layered on top of it.
    pub(crate) fn commit_field_edit(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.editing.field.take() else {
            return;
        };
        if state.validate().is_err() {
            self.editing.field = Some(state);
            cx.notify();
            return;
        }
        let artifact = state.artifact.clone();
        let class_jni = state.class_jni.clone();
        let modified = {
            let Some(bundle) = self.bundle() else {
                self.editing.field = Some(state);
                cx.notify();
                return;
            };
            // Start from the staged class if any, else the original.
            let base = bundle
                .smali_edits
                .get(&artifact, &class_jni)
                .map(|e| e.modified.clone())
                .or_else(|| {
                    bundle
                        .smali_classes
                        .get(&(artifact.clone(), class_jni.clone()))
                        .cloned()
                });
            let Some(base) = base else {
                self.editing.field = Some(state);
                cx.notify();
                return;
            };
            match state.build_modified(&base) {
                Some(c) => c,
                None => {
                    self.editing.field = Some(state);
                    cx.notify();
                    return;
                }
            }
        };
        let resync_artifact = artifact.clone();
        if let Some(bundle) = self.bundle_mut() {
            bundle.smali_edits.insert(crate::smali_edits::SmaliEdit {
                key: crate::smali_edits::SmaliEditKey {
                    artifact,
                    class_jni: class_jni.clone(),
                },
                modified,
            });
        }
        if let Some(active) = self.active_tab {
            if let Some(tab) = self.tabs.get_mut(active) {
                if matches!(tab.kind, TabKind::SmaliEditor { .. }) {
                    tab.lines = None;
                }
            }
        }
        // Resync any open SmaliEditor buffer so its text matches
        // the freshly staged field — otherwise the editor's
        // buffer still has the pre-popover text and the next
        // auto-stage tick will overwrite the popover's change.
        self.resync_smali_editor_buffer(&resync_artifact, &class_jni);
        cx.notify();
    }

    // ---- Method header popover ----------------------------------------

    /// Enter-on-row entry point. If the selected row in the active
    /// smali tab is a `.method` header, opens the method popover
    /// and returns `true` so the caller short-circuits the normal
    /// Enter chain.
    pub(crate) fn smali_open_method_at_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(active) = self.active_tab else {
            return false;
        };
        let Some(tab) = self.tabs.get(active) else {
            return false;
        };
        if !matches!(tab.kind, TabKind::SmaliEditor { .. }) {
            return false;
        }
        let Some(row) = tab.selected_row else {
            return false;
        };
        let line = tab.lines.as_ref().and_then(|v| v.get(row)).cloned();
        let Some(line) = line else { return false };
        if !crate::method_popover::line_is_method_decl(line.as_ref()) {
            return false;
        }
        self.open_method_edit_for_line(line.as_ref(), cx)
    }

    /// Double-click / Enter handler called once we already know
    /// the row text is a `.method` line. Parses the method name +
    /// signature out of the line text and opens the popover.
    /// Returns whether it opened.
    pub(crate) fn open_method_edit_for_line(&mut self, line: &str, cx: &mut Context<Self>) -> bool {
        let Some(bundle) = self.bundle() else {
            return false;
        };
        let Some(active) = self.active_tab else {
            return false;
        };
        let Some(class_jni) = self.tabs.get(active).and_then(|t| match &t.kind {
            TabKind::SmaliEditor { class_jni, .. } => Some(class_jni.clone()),
            _ => None,
        }) else {
            return false;
        };
        let Some((method_name, method_sig)) = parse_method_decl_line(line) else {
            return false;
        };
        let owner = bundle.smali_classes.iter().find_map(|((aid, jni), c)| {
            if jni == &class_jni {
                Some((aid.clone(), c.clone()))
            } else {
                None
            }
        });
        let Some((artifact, original)) = owner else {
            return false;
        };
        let class = bundle
            .smali_edits
            .get(&artifact, &class_jni)
            .map(|e| e.modified.clone())
            .unwrap_or(original);
        let method = class
            .methods
            .iter()
            .find(|m| m.name == method_name && m.signature.to_jni() == method_sig);
        let Some(method) = method else { return false };
        self.editing.method = Some(crate::method_popover::MethodEditState::from_method(
            artifact, class_jni, &class, method,
        ));
        cx.notify();
        true
    }

    pub(crate) fn cancel_method_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing.method.take().is_some() {
            cx.notify();
        }
    }

    /// Save the in-progress method header form. Replaces the
    /// matching method in the staged-or-original class with the
    /// new metadata; body / params / annotations are preserved
    /// from the original.
    pub(crate) fn commit_method_edit(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.editing.method.take() else {
            return;
        };
        if state.validate().is_err() {
            self.editing.method = Some(state);
            cx.notify();
            return;
        }
        let artifact = state.artifact.clone();
        let class_jni = state.class_jni.clone();
        let modified = {
            let Some(bundle) = self.bundle() else {
                self.editing.method = Some(state);
                cx.notify();
                return;
            };
            let base = bundle
                .smali_edits
                .get(&artifact, &class_jni)
                .map(|e| e.modified.clone())
                .or_else(|| {
                    bundle
                        .smali_classes
                        .get(&(artifact.clone(), class_jni.clone()))
                        .cloned()
                });
            let Some(base) = base else {
                self.editing.method = Some(state);
                cx.notify();
                return;
            };
            match state.build_modified(&base) {
                Some(c) => c,
                None => {
                    self.editing.method = Some(state);
                    cx.notify();
                    return;
                }
            }
        };
        let resync_artifact = artifact.clone();
        let resync_class_jni = class_jni.clone();
        self.stage_smali_class_edit(artifact, class_jni, modified, cx);
        // Resync any open SmaliEditor so its buffer matches the
        // freshly staged method — otherwise the editor's
        // pre-popover text wins on the next auto-stage tick.
        self.resync_smali_editor_buffer(&resync_artifact, &resync_class_jni);
    }
}
