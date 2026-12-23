//! Lazy per-tab initialization.
//!
//! Tabs are cheap to construct when opened; their potentially expensive
//! row caches, paged views, and scroll restoration are materialized only
//! when the tab becomes active. This module keeps that lifecycle policy
//! out of the general shell-action surface.

use std::sync::Arc;

use gpui::{px, Context, ListAlignment, ListOffset, ListState, SharedString};

use crate::listing_model::DataPeek;
use crate::{
    scroll_into_view_with_context, LeafId, LoadedBundle, NativeSectionKind, Shell, Tab, TabKind,
};

/// Apply a pending address scroll once the target row is known.
/// Returns true when the viewport is still zero-sized and the caller
/// should notify so the scroll is retried on the next paint.
///
/// We hold the pending addr until the list element has a real viewport
/// (`viewport_bounds().size.height > 0`) so `scroll_into_view_with_context`
/// lands at the right place. On the very first paint after the tab was
/// created, the viewport is still zero and the scroll either clamps
/// weirdly or lands without enough context above the target. Peeking +
/// retrying on the next paint, then taking, fixes both.
fn apply_pending_scroll(tab: &mut Tab, row: Option<u32>, selected_byte_addr: Option<u64>) -> bool {
    let Some(idx) = row else {
        tab.pending_scroll_addr = None;
        return false;
    };
    let idx = idx as usize;
    let viewport_ready = tab.scroll.viewport_bounds().size.height > px(0.);
    scroll_into_view_with_context(&tab.scroll, idx);
    tab.selected_row = Some(idx);
    if let Some(addr) = selected_byte_addr {
        tab.selected_byte_addr = Some(addr);
    }
    if viewport_ready {
        tab.pending_scroll_addr = None;
        false
    } else {
        true
    }
}

/// Hex: cheap to build (one row per 16 bytes), do it inline on first
/// activation.
fn ensure_hex_tab(
    tab: &mut Tab,
    bundle: &LoadedBundle,
    artifact: &glass_db::ArtifactId,
    section: &str,
    cx: &mut Context<Shell>,
) {
    // `hex_view_section` looks up the data section first and falls
    // through to `text_sections` if the user asked for `.text` (the
    // "Open hex view here" context menu does this). We hold an owned
    // `DataSectionBytes` either way; the Arc inside is the only real
    // cost.
    let Some(data) = bundle.hex_view_section(artifact, section) else {
        return;
    };
    if tab.hex_paged.is_none() {
        let empty = glass_arch_arm::SymbolMap::default();
        let symbols: Arc<glass_arch_arm::SymbolMap> =
            Arc::new(bundle.symbol_maps.get(artifact).cloned().unwrap_or(empty));
        let paged = Arc::new(crate::paged_hex::PagedHex::new(
            data,
            symbols,
            crate::paged_hex::DEFAULT_MAX_PAGES,
        ));
        tab.scroll = ListState::new(paged.total_rows() as usize, ListAlignment::Top, px(2000.));
        tab.hex_paged = Some(paged);
    }
    // Pending scroll-to address — typically from a palette search hit
    // ("string" in rodata, etc.) or a follow from a Listing's
    // resolved-symbol comment.
    if let Some(addr) = tab.pending_scroll_addr {
        let row = tab
            .hex_paged
            .as_ref()
            .and_then(|paged| paged.row_for_addr(addr));
        if apply_pending_scroll(tab, row, Some(addr)) {
            cx.notify();
        }
    }
}

fn listing_data_peek(bundle: &LoadedBundle, artifact: &glass_db::ArtifactId) -> Arc<DataPeek> {
    let mut data_sections = Vec::new();
    let mut section_meta = Vec::new();
    for ((aid, name), ds) in bundle.data_sections.iter() {
        if aid != artifact {
            continue;
        }
        if ds.kind == NativeSectionKind::Debug {
            continue;
        }
        if ds.base == 0 {
            continue;
        }
        data_sections.push((ds.base, ds.bytes.clone()));
        section_meta.push(crate::listing_model::DataSectionMeta {
            name: name.clone(),
            base: ds.base,
            size: ds.bytes.len() as u64,
        });
    }
    if let Some(sections) = bundle.native_sections.get(artifact) {
        for sec in sections.iter() {
            if section_meta.iter().any(|m| m.base == sec.address) {
                continue;
            }
            section_meta.push(crate::listing_model::DataSectionMeta {
                name: sec.name.to_string(),
                base: sec.address,
                size: sec.size,
            });
        }
    }
    let mut code_sections = Vec::new();
    for ((aid, _name), ts) in bundle.text_sections.iter() {
        if aid != artifact {
            continue;
        }
        code_sections.push((ts.base, ts.bytes.clone()));
    }
    Arc::new(DataPeek {
        sections: data_sections,
        code_sections,
        section_meta,
    })
}

/// Listing: kick off a background build the first time the tab is
/// activated. Paged build: prepass only — formatted rows materialize
/// lazily as the user scrolls. No worker thread, no progress bar; the
/// upfront cost is a single decode-only walk of the section bytes plus
/// a section-wide arrow pass.
fn ensure_listing_tab(
    tab: &mut Tab,
    bundle: &LoadedBundle,
    artifact: &glass_db::ArtifactId,
    section: &str,
    cx: &mut Context<Shell>,
) {
    let artifact = artifact.clone();
    let section = section.to_string();
    let key = (artifact.clone(), section.clone());
    let Some(text) = bundle.text_sections.get(&key).cloned() else {
        return;
    };
    // Already built — handle pending scroll only.
    if tab.listing_paged.is_some() {
        if let Some(addr) = tab.pending_scroll_addr {
            let row = tab
                .listing_paged
                .as_ref()
                .and_then(|paged| paged.row_for_addr(addr));
            if apply_pending_scroll(tab, row, None) {
                cx.notify();
            }
        }
        return;
    }
    // Background prepass already running — wait for it.
    if tab.listing_build_in_flight {
        return;
    }
    tab.listing_build_in_flight = true;
    let tab_id = tab.id;
    let empty = glass_arch_arm::SymbolMap::default();
    let symbols_arc: Arc<glass_arch_arm::SymbolMap> =
        Arc::new(bundle.symbol_maps.get(&artifact).cloned().unwrap_or(empty));
    let data_arc = listing_data_peek(bundle, &artifact);
    // Off-thread prepass: PagedListing::new walks the section once
    // (O(n_insns)) plus a section-wide arrow pass. Both can take 100s
    // of ms on a big .text; running them on the main thread freezes
    // the UI. Install the result on completion via cx.update_entity.
    let text_for_bg = text.clone();
    let symbols_for_bg = symbols_arc.clone();
    let data_for_bg = data_arc.clone();
    cx.spawn(async move |this, cx| {
        let paged = cx
            .background_executor()
            .spawn(async move {
                Arc::new(crate::paged_listing::PagedListing::new(
                    text_for_bg,
                    symbols_for_bg,
                    data_for_bg,
                    crate::paged_listing::DEFAULT_MAX_PAGES,
                ))
            })
            .await;
        let _ = this.update(cx, |shell, cx| {
            let Some(idx) = shell.tabs.iter().position(|t| t.id == tab_id) else {
                return;
            };
            if let Some(tab) = shell.tabs.get_mut(idx) {
                tab.scroll =
                    ListState::new(paged.total_rows() as usize, ListAlignment::Top, px(2000.));
                tab.listing_paged = Some(paged);
                tab.listing_build_in_flight = false;
            }
            cx.notify();
        });
    })
    .detach();
}

fn smali_lines(bundle: &LoadedBundle, leaf: LeafId, class_jni: &str) -> Vec<SharedString> {
    let edited_text = bundle.smali_classes.iter().find_map(|((aid, jni), _)| {
        if jni == class_jni {
            bundle
                .smali_edits
                .get(aid, jni)
                .map(|e| e.modified.to_smali())
        } else {
            None
        }
    });
    if let Some(text) = edited_text {
        text.lines()
            .map(|l| SharedString::from(l.to_string()))
            .collect()
    } else {
        bundle
            .bodies
            .get(leaf.0)
            .map(|s| {
                s.lines()
                    .map(|l| SharedString::from(l.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn consume_smali_scroll_target(tab: &mut Tab) {
    // Consume any pending deep-link line target now that the body's
    // line count is known (so scroll-to clamps correctly). An explicit
    // deep-link target wins over the scroll-restore snapshot — the
    // user asked to jump.
    if let Some(line_no) = tab.pending_smali_scroll_line.take() {
        let len = tab.lines.as_ref().map(|v| v.len()).unwrap_or(0);
        if line_no < len {
            scroll_into_view_with_context(&tab.scroll, line_no);
            tab.selected_row = Some(line_no);
        }
        // A deep-link supersedes any prior restore.
        tab.pending_scroll_restore = None;
    } else if let Some(offset) = tab.pending_scroll_restore.take() {
        // Clamp item_ix to the new line count so a shortened body
        // doesn't scroll past the end.
        let len = tab.lines.as_ref().map(|v| v.len()).unwrap_or(0);
        let clamped_ix = offset.item_ix.min(len.saturating_sub(1));
        tab.scroll.scroll_to(ListOffset {
            item_ix: clamped_ix,
            offset_in_item: offset.offset_in_item,
        });
    }
}

/// SmaliClass: pre-built line cache. If the user has staged a typed
/// edit for this class, re-render from the modified `SmaliClass`
/// rather than the original `bundle.bodies[leaf]` string. Renderer
/// falls back to the pre-rendered body for unedited classes.
fn ensure_smali_editor_lines(tab: &mut Tab, bundle: &LoadedBundle, class_jni: &str) {
    let Some(state) = tab.kind.to_state() else {
        return;
    };
    let Some(leaf) = bundle.resolve(&state) else {
        return;
    };
    if tab.lines.is_none() {
        let lines = smali_lines(bundle, leaf, class_jni);
        tab.scroll = ListState::new(lines.len(), ListAlignment::Top, px(2000.));
        tab.lines = Some(Arc::new(lines));
    }
    consume_smali_scroll_target(tab);
}

fn ensure_precomputed_row_scroll(tab: &mut Tab, len: usize) {
    if tab.lines.is_none() {
        tab.scroll = ListState::new(len, ListAlignment::Top, px(2000.));
        tab.lines = Some(Arc::new(Vec::new()));
    }
}

impl Shell {
    /// Lazily populate the active tab's line cache.
    pub(crate) fn ensure_active_tab_lines(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active_tab else {
            return;
        };
        let Some(bundle) = self.bundle().cloned() else {
            return;
        };
        let Some(kind) = self.tabs.get(active).map(|tab| tab.kind.clone()) else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(active) else {
            return;
        };
        match kind {
            // SectionMap renders its own widget — no setup here.
            TabKind::SectionMap { .. } => {}
            // ManifestEditor uses CodeEditor (seeded at open time);
            // nothing to do here.
            TabKind::ManifestEditor { .. } => {}
            TabKind::Hex { artifact, section } => {
                ensure_hex_tab(tab, &bundle, &artifact, &section, cx);
            }
            TabKind::Listing { artifact, section } => {
                ensure_listing_tab(tab, &bundle, &artifact, &section, cx);
            }
            TabKind::SmaliEditor { class_jni, .. } => {
                ensure_smali_editor_lines(tab, &bundle, &class_jni);
            }
            // CFG: the data is built lazily on first paint inside
            // render_cfg (it has a borrow of the bundle there); no
            // up-front setup needed here.
            TabKind::Cfg { .. } => {}
            // DexCallGraph: seeded on first paint with the root
            // method + its direct callees.
            TabKind::DexCallGraph { .. } => {}
            // ObjC class: rows are precomputed at load time into
            // `bundle.objc_classes`. Size the scroll state once on
            // first activation; the renderer walks the cached rows
            // directly. Reuse `lines` as a "did initial setup" marker
            // (Manifest does the same).
            TabKind::ObjCClass {
                artifact,
                class_name,
            } => {
                let key = (artifact.clone(), class_name.clone());
                let len = bundle.objc_classes.get(&key).map(|r| r.len()).unwrap_or(0);
                ensure_precomputed_row_scroll(tab, len);
            }
            // Swift type: same shape as ObjC — rows precomputed at
            // load time into `bundle.swift_types`; size scroll state
            // once on first activation.
            TabKind::SwiftType {
                artifact,
                mangled_name,
            } => {
                let key = (artifact.clone(), mangled_name.clone());
                let len = bundle.swift_types.get(&key).map(|r| r.len()).unwrap_or(0);
                ensure_precomputed_row_scroll(tab, len);
            }
            // Script editor: the CodeEditor owns its own ListState
            // (one row per line). It's seeded at open time, so there's
            // nothing to do here.
            TabKind::ScriptEditor { .. } => {}
            // Coverage map renders directly from `LoadedBundle` each
            // frame — no line/scroll setup needed.
            TabKind::CoverageMap => {}
            // Plist editor sets its CodeEditor up on tab open (via
            // `open_plist_editor_for_artifact`); no per-paint reseed
            // needed.
            TabKind::PlistEditor { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_pending_row_clears_scroll_target() {
        let artifact = glass_db::ArtifactId::from_bytes(b"artifact");
        let mut tab = Tab::new(TabKind::Hex {
            artifact,
            section: ".rodata".to_string(),
        });
        tab.pending_scroll_addr = Some(0x1234);
        assert!(!apply_pending_scroll(&mut tab, None, None));
        assert_eq!(tab.pending_scroll_addr, None);
        assert_eq!(tab.selected_row, None);
    }

    #[test]
    fn zero_viewport_retries_pending_scroll_and_marks_selection() {
        let artifact = glass_db::ArtifactId::from_bytes(b"artifact");
        let mut tab = Tab::new(TabKind::Hex {
            artifact,
            section: ".rodata".to_string(),
        });
        tab.pending_scroll_addr = Some(0x1234);
        assert!(apply_pending_scroll(&mut tab, Some(7), Some(0x1234)));
        assert_eq!(tab.pending_scroll_addr, Some(0x1234));
        assert_eq!(tab.selected_row, Some(7));
        assert_eq!(tab.selected_byte_addr, Some(0x1234));
    }

    #[test]
    fn precomputed_rows_are_initialised_once() {
        let artifact = glass_db::ArtifactId::from_bytes(b"artifact");
        let mut tab = Tab::new(TabKind::ObjCClass {
            artifact,
            class_name: "Foo".to_string(),
        });
        ensure_precomputed_row_scroll(&mut tab, 3);
        assert!(tab.lines.is_some());
        let original = tab.lines.as_ref().unwrap().clone();
        ensure_precomputed_row_scroll(&mut tab, 9);
        assert!(Arc::ptr_eq(tab.lines.as_ref().unwrap(), &original));
    }
}
