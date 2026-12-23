//! Shell persistence: conversion between live tab/view state and the
//! stable records stored in glass-db.
//!
//! Runtime-only state (ListState, background build flags, editor ropes)
//! stays in `model`; this module owns the schema-facing conversion and
//! the restore-time rehydration policy.

use crate::coverage_model::CoverageCamera;
use crate::{LoadedBundle, Shell, Tab, TabKind};

/// Overlay runtime viewport state onto the stable kind identity
/// produced by `TabKind::to_state`.
fn snapshot_tab_state(tab: &Tab, coverage_camera: &CoverageCamera) -> Option<glass_db::TabState> {
    // Ephemeral tabs (ScriptEditor) opt out of persistence by
    // returning None from to_state; `filter_map` drops them silently
    // at the call site.
    let mut state = tab.kind.to_state()?;
    // Listing / Hex / Smali: capture the scroll position so
    // reopening returns to where the user was reading rather than
    // the top.
    let top_row = tab.scroll.logical_scroll_top().item_ix;
    match &mut state {
        glass_db::TabState::Cfg {
            pan_x, pan_y, zoom, ..
        } => {
            if let Some(view) = tab.cfg.as_ref() {
                *pan_x = view.pan_x();
                *pan_y = view.pan_y();
                *zoom = view.zoom();
            }
        }
        glass_db::TabState::DexCallGraph {
            pan_x, pan_y, zoom, ..
        } => {
            if let Some(view) = tab.dex_callgraph.as_ref() {
                *pan_x = view.pan_x();
                *pan_y = view.pan_y();
                *zoom = view.zoom();
            }
        }
        glass_db::TabState::CoverageMap { pan_x, pan_y, zoom } => {
            // Camera lives on Shell (singleton tab), not on the
            // Tab — read directly.
            *pan_x = coverage_camera.pan_x;
            *pan_y = coverage_camera.pan_y;
            *zoom = coverage_camera.zoom;
        }
        glass_db::TabState::Listing { scroll_top, .. } => {
            // Persist the byte-address of the top visible row.
            // Non-blocking lookup: if the row's page isn't cached
            // we record 0 rather than block at shutdown. Reopen
            // restore goes through pending_scroll_addr.
            *scroll_top = tab
                .listing_paged
                .as_ref()
                .and_then(|p| p.addr_at_if_cached(top_row as u32))
                .unwrap_or(0);
        }
        glass_db::TabState::Hex { scroll_top, .. } => {
            // Persist the byte-address of the top visible row so
            // reopening lands at the same place. Snapshot is
            // best-effort: if the row's page isn't cached we'll
            // record 0 rather than block here. Reopen-time restore
            // lives in `pending_scroll_addr`.
            *scroll_top = tab
                .hex_paged
                .as_ref()
                .and_then(|p| p.addr_at_if_cached(top_row as u32))
                .unwrap_or(0);
        }
        glass_db::TabState::SmaliClass { scroll_line, .. }
        | glass_db::TabState::ObjCClass { scroll_line, .. }
        | glass_db::TabState::SwiftType { scroll_line, .. } => {
            *scroll_line = top_row as u32;
        }
        _ => {}
    }
    Some(state)
}

fn nonzero_address(addr: u64) -> Option<u64> {
    (addr != 0).then_some(addr)
}

fn nonzero_line(line: u32) -> Option<usize> {
    (line != 0).then_some(line as usize)
}

fn restore_cfg_tab(shell: &mut Shell, state: &glass_db::TabState) -> bool {
    let glass_db::TabState::Cfg {
        artifact,
        entry_addr,
        pan_x,
        pan_y,
        zoom,
    } = state
    else {
        return false;
    };
    // CFG tabs are persisted with their camera state; restore both
    // the kind and the camera in one step.
    shell.tabs.push(Tab::new_cfg_with_camera(
        artifact.clone(),
        *entry_addr,
        *pan_x,
        *pan_y,
        *zoom,
    ));
    true
}

fn restore_dex_callgraph_tab(shell: &mut Shell, state: &glass_db::TabState) -> bool {
    let glass_db::TabState::DexCallGraph {
        class_jni,
        method_decl,
        pan_x,
        pan_y,
        zoom,
    } = state
    else {
        return false;
    };
    shell.tabs.push(Tab::new_dex_callgraph_with_camera(
        class_jni.clone(),
        method_decl.clone(),
        *pan_x,
        *pan_y,
        *zoom,
    ));
    true
}

fn restore_coverage_tab(shell: &mut Shell, state: &glass_db::TabState) -> bool {
    let glass_db::TabState::CoverageMap { pan_x, pan_y, zoom } = state else {
        return false;
    };
    // CoverageMap is a singleton — only push if we don't already
    // have one (defensive against corrupt records with two
    // CoverageMap entries).
    if !shell
        .tabs
        .iter()
        .any(|t| matches!(t.kind, TabKind::CoverageMap))
    {
        shell.tabs.push(Tab::new(TabKind::CoverageMap));
    }
    // Seed the camera. `initialised = true` so the first paint
    // doesn't fit-to-view over the user's saved viewport.
    shell.coverage.camera.pan_x = *pan_x;
    shell.coverage.camera.pan_y = *pan_y;
    shell.coverage.camera.zoom = *zoom;
    shell.coverage.camera.initialised = true;
    true
}

fn smali_artifact_for_class(
    bundle: &LoadedBundle,
    class_jni: &str,
) -> Option<glass_db::ArtifactId> {
    bundle.smali_classes.iter().find_map(|((aid, jni), _)| {
        if jni == class_jni {
            Some(aid.clone())
        } else {
            None
        }
    })
}

/// Convert a persisted regular tab into its runtime kind plus the
/// scroll anchor that should be consumed on first paint. Graph and
/// coverage tabs are handled separately because their cameras live
/// outside the ordinary line/address scroll model.
fn regular_tab_parts(
    state: &glass_db::TabState,
    bundle: &LoadedBundle,
) -> Option<(TabKind, Option<u64>, Option<usize>)> {
    Some(match state {
        glass_db::TabState::SmaliClass {
            class_jni,
            scroll_line,
        } => {
            // Smali tabs persist as `SmaliClass` but at runtime
            // they're always `SmaliEditor` now. Look up the owning
            // artifact via the bundle's smali_classes map; skip the
            // tab if the class no longer exists.
            let artifact = smali_artifact_for_class(bundle, class_jni)?;
            (
                TabKind::SmaliEditor {
                    artifact,
                    class_jni: class_jni.clone(),
                },
                None,
                nonzero_line(*scroll_line),
            )
        }
        glass_db::TabState::Listing {
            artifact,
            section,
            scroll_top,
        } => (
            TabKind::Listing {
                artifact: artifact.clone(),
                section: section.clone(),
            },
            nonzero_address(*scroll_top),
            None,
        ),
        glass_db::TabState::Hex {
            artifact,
            section,
            scroll_top,
        } => (
            TabKind::Hex {
                artifact: artifact.clone(),
                section: section.clone(),
            },
            nonzero_address(*scroll_top),
            None,
        ),
        glass_db::TabState::SectionMap { artifact } => (
            TabKind::SectionMap {
                artifact: artifact.clone(),
            },
            None,
            None,
        ),
        glass_db::TabState::ObjCClass {
            artifact,
            class_name,
            scroll_line,
        } => (
            TabKind::ObjCClass {
                artifact: artifact.clone(),
                class_name: class_name.clone(),
            },
            None,
            nonzero_line(*scroll_line),
        ),
        glass_db::TabState::SwiftType {
            artifact,
            mangled_name,
            scroll_line,
        } => (
            TabKind::SwiftType {
                artifact: artifact.clone(),
                mangled_name: mangled_name.clone(),
            },
            None,
            nonzero_line(*scroll_line),
        ),
        // Unknown view kinds (Symbols, Strings, Manifest) are
        // silently dropped until their runtime lands.
        _ => return None,
    })
}

/// SmaliEditor tabs need their CodeEditor seeded from the bundle's
/// class body — the renderer reads from `tab.code_editor`, not from
/// any external store.
fn seed_smali_editor(tab: &mut Tab, bundle: &LoadedBundle, pending_line: Option<usize>) {
    let TabKind::SmaliEditor {
        artifact,
        class_jni,
    } = &tab.kind
    else {
        return;
    };
    let Some(class) = bundle.smali_class_for(artifact, class_jni) else {
        return;
    };
    let body = class.to_smali();
    let mut editor = crate::code_editor::CodeEditor::from_string(body)
        .with_highlight(crate::code_editor::HighlightMode::Smali);
    editor.reparse_smali();
    editor.resolvable_classes = std::sync::Arc::new(
        bundle
            .smali_classes
            .keys()
            .map(|(_, jni)| jni.clone())
            .collect(),
    );
    if let Some(line) = pending_line {
        let snap = editor.buffer.snapshot();
        let max_row = snap.max_point().row;
        let row = (line as u32).min(max_row);
        let off = snap.point_to_offset(rope::Point::new(row, 0));
        editor.move_cursor_to_offset(off, false);
        editor.ensure_caret_visible();
    }
    tab.code_editor = Some(editor);
    tab.pending_smali_scroll_line = None;
}

impl Shell {
    /// Save the current bundle's UI state to the staged-write set.
    /// The flush timer turns it into a real DB write within 500ms.
    pub(crate) fn save_state(&self) {
        let (Some(db), Some(bundle)) = (&self.db, self.bundle()) else {
            return;
        };
        let Some(bundle_id) = bundle.bundle_id.clone() else {
            return;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let rec = glass_db::BundleRecord {
            schema_version: 1,
            label: bundle.display_label.clone(),
            last_opened_unix: now,
            artifacts: bundle.artifact_ids.as_ref().clone(),
            open_tabs: self
                .tabs
                .iter()
                .filter_map(|t| snapshot_tab_state(t, &self.coverage.camera))
                .collect(),
            active_tab: self.active_tab,
            expanded_paths: self.expanded.open.iter().cloned().collect(),
            source_path: self
                .source_path
                .as_ref()
                .and_then(|p| p.to_str().map(|s| s.to_string())),
            annotations_pane_open: self.annotations_pane_open,
            window_tint: self.window_tint,
        };
        db.save_bundle(bundle_id, rec);
    }

    /// Restore previously-saved tabs + expansion for this bundle, if any.
    pub(crate) fn restore_state(&mut self, bundle: &LoadedBundle) {
        let (Some(db), Some(bundle_id)) = (&self.db, bundle.bundle_id.as_ref()) else {
            return;
        };
        let rec = match db.load_bundle(bundle_id) {
            Ok(Some(r)) => r,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("glass-db read failed: {e:#}");
                return;
            }
        };
        self.annotations_pane_open = rec.annotations_pane_open;
        self.window_tint = rec.window_tint.min(4);
        // Tabs.
        for state in &rec.open_tabs {
            if restore_cfg_tab(self, state)
                || restore_dex_callgraph_tab(self, state)
                || restore_coverage_tab(self, state)
            {
                continue;
            }
            // Capture both the kind and the persisted scroll anchor
            // (address for listing/hex, line index for smali). Seed
            // the new tab's pending_* field so the first paint
            // scrolls to where the user left off.
            let Some((kind, pending_addr, pending_line)) = regular_tab_parts(state, bundle) else {
                continue;
            };
            // Only restore tabs whose target still exists in this
            // bundle. Restore paths never produce ScriptEditor
            // (those don't round-trip), so to_state is always Some
            // here in practice — but the explicit check keeps the
            // intent obvious.
            let Some(state) = kind.to_state() else {
                continue;
            };
            if bundle.resolve(&state).is_none() {
                continue;
            }
            let mut tab = Tab::new(kind);
            tab.pending_scroll_addr = pending_addr;
            tab.pending_smali_scroll_line = pending_line;
            seed_smali_editor(&mut tab, bundle, pending_line);
            self.tabs.push(tab);
        }
        if let Some(idx) = rec.active_tab {
            if idx < self.tabs.len() {
                self.active_tab = Some(idx);
            }
        }
        // Expansion. We overwrite any default expansion the caller may
        // have set so the user's last state wins.
        let restored: std::collections::HashSet<Vec<usize>> =
            rec.expanded_paths.into_iter().collect();
        if !restored.is_empty() {
            self.expanded.open = restored;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_preserves_cfg_camera() {
        let artifact = glass_db::ArtifactId::from_bytes(b"cfg artifact");
        let tab = Tab::new_cfg_with_camera(artifact.clone(), 0x1234, 2.5, 3.5, 2.5);
        let state = snapshot_tab_state(&tab, &CoverageCamera::default()).unwrap();
        let glass_db::TabState::Cfg {
            artifact: saved_artifact,
            entry_addr,
            pan_x,
            pan_y,
            zoom,
        } = state
        else {
            panic!("expected CFG state");
        };
        assert_eq!(saved_artifact, artifact);
        assert_eq!(entry_addr, 0x1234);
        assert_eq!((pan_x, pan_y, zoom), (2.5, 3.5, 2.5));
    }

    #[test]
    fn snapshot_uses_shell_coverage_camera() {
        let tab = Tab::new(TabKind::CoverageMap);
        let camera = CoverageCamera {
            pan_x: 10.,
            pan_y: 20.,
            zoom: 2.,
            ..Default::default()
        };
        let state = snapshot_tab_state(&tab, &camera).unwrap();
        let glass_db::TabState::CoverageMap { pan_x, pan_y, zoom } = state else {
            panic!("expected coverage state");
        };
        assert_eq!((pan_x, pan_y, zoom), (10., 20., 2.));
    }

    #[test]
    fn ephemeral_script_editor_does_not_persist() {
        let tab = Tab::new(TabKind::ScriptEditor {
            name: "test".to_string(),
        });
        assert!(snapshot_tab_state(&tab, &CoverageCamera::default()).is_none());
    }

    #[test]
    fn zero_scroll_values_do_not_restore_as_pending_targets() {
        assert_eq!(nonzero_address(0), None);
        assert_eq!(nonzero_address(9), Some(9));
        assert_eq!(nonzero_line(0), None);
        assert_eq!(nonzero_line(9), Some(9));
    }
}
