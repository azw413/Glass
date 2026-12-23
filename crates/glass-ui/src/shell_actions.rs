//! Shell state-mutation methods.
//!
//! Constructor, persistence, tab management, palette, context menus,
//! navigation. Lives in a separate file via a sibling `impl Shell`
//! block so the bodies don't need rewriting. All methods are still
//! defined on `Shell` exactly as before.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    px, Bounds, Context, ListAlignment, ListOffset, ListState, Pixels, SharedString, Window,
};

use crate::listing_model::DataPeek;
use crate::{
    flatten, scroll_into_view_with_context, Expanded, LeafId, LoadedBundle, NativeSectionKind,
    RowKind, SectionInfo, Shell, ShellState, TabKind,
};

impl Shell {
    /// Short-lived borrow of the persistence handle, if any. Lets
    /// the load-complete path hydrate annotations without exposing
    /// the field publicly.
    pub(crate) fn db_ref(&self) -> Option<&glass_db::Database> {
        self.db.as_ref()
    }

    pub(crate) fn new(
        path: Option<PathBuf>,
        db: Option<glass_db::Database>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        // Grab focus immediately so key bindings (cmd-F etc.) work
        // without the user clicking the window first.
        window.focus(&focus_handle, cx);
        let state = if path.is_some() {
            ShellState::Loading
        } else {
            ShellState::Empty
        };
        let source_path = path.clone();
        Self {
            focus_handle,
            source_path,
            state,
            progress: None,
            expanded: Expanded::default(),
            tabs: Vec::new(),
            active_tab: None,
            list_state: ListState::new(0, ListAlignment::Top, px(2000.)),
            visible_count: 0,
            tab_bar_width: px(0.),
            overflow_open: false,
            db,
            coverage: crate::CoverageState::new(),
            palette: crate::PaletteState::new(),
            context_menu: None,
            app_menu_open: None,
            about_open: false,
            annotations_pane_open: false,
            annotations_pane_h_offset: px(0.),
            editing: crate::EditingState::new(),
            device: crate::DeviceState::new(),
            changes_dialog_open: false,
            changes_dialog_confirm_abandon: false,
            export_status: None,
            export_in_progress: false,
            theme: {
                let settings = glass_db::load_window_settings();
                let set = crate::theme::ThemeSet::load();
                Arc::new(set.resolve(settings.theme.as_deref()).clone())
            },
            window_tint: 0,
            left_pane_width: {
                // Restore the persisted splitter position; fall
                // back to the built-in default. Clamp into the
                // sane range so a corrupted setting can't push
                // the pane out of reach.
                let settings = glass_db::load_window_settings();
                let raw = settings
                    .left_pane_width
                    .unwrap_or(crate::LEFT_PANE_DEFAULT_PX);
                gpui::Pixels::from(raw.clamp(crate::LEFT_PANE_MIN_PX, crate::LEFT_PANE_MAX_PX))
            },
            left_pane_resize_anchor: None,
        }
    }

    /// Stash the pointer X + current left-pane width on the
    /// splitter's mouse-down so subsequent moves resize
    /// relative to a stable anchor. Mirrors the debug-dock
    /// drag pattern.
    pub(crate) fn start_left_pane_resize(
        &mut self,
        pointer_x: gpui::Pixels,
        _cx: &mut Context<Self>,
    ) {
        self.left_pane_resize_anchor = Some((pointer_x, self.left_pane_width));
    }

    /// Apply the current drag delta against the stashed
    /// anchor. Pointer moving right grows the pane; left
    /// shrinks. Clamped to the sane bounds.
    pub(crate) fn update_left_pane_resize(
        &mut self,
        pointer_x: gpui::Pixels,
        cx: &mut Context<Self>,
    ) {
        let Some((anchor_x, anchor_w)) = self.left_pane_resize_anchor else {
            return;
        };
        let dx = pointer_x.as_f32() - anchor_x.as_f32();
        let new_w =
            (anchor_w.as_f32() + dx).clamp(crate::LEFT_PANE_MIN_PX, crate::LEFT_PANE_MAX_PX);
        let new_px = gpui::Pixels::from(new_w);
        if (new_px - self.left_pane_width).as_f32().abs() > 0.5 {
            self.left_pane_width = new_px;
            cx.notify();
        }
    }

    /// End the drag and persist the new width. Persistence
    /// fires only on release, not on every move, so the
    /// settings file isn't rewritten dozens of times during a
    /// single drag.
    pub(crate) fn finish_left_pane_resize(&mut self, cx: &mut Context<Self>) {
        if self.left_pane_resize_anchor.take().is_some() {
            let mut settings = glass_db::load_window_settings();
            settings.left_pane_width = Some(self.left_pane_width.as_f32());
            let _ = glass_db::save_window_settings(&settings);
            cx.notify();
        }
    }

    pub(crate) fn set_section_bar_bounds(
        &mut self,
        bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        // Coarse change-detection — avoid notify loops.
        let cur = self.coverage.section_bar_bounds;
        let diff =
            (cur.origin.x - bounds.origin.x).abs() + (cur.size.width - bounds.size.width).abs();
        if diff > px(0.5) {
            self.coverage.section_bar_bounds = bounds;
            cx.notify();
        }
    }

    pub(crate) fn on_section_bar_move(
        &mut self,
        position: gpui::Point<Pixels>,
        sections: &[SectionInfo],
        cx: &mut Context<Self>,
    ) {
        let bounds = self.coverage.section_bar_bounds;
        if bounds.size.width <= px(0.) {
            return;
        }
        let local_x = (position.x - bounds.origin.x).as_f32();
        let width = bounds.size.width.as_f32();
        if local_x < 0. || local_x > width {
            return;
        }
        // Walk sections by accumulated fraction, tracking where each
        // begins so we can interpolate an address within the hit one.
        let mut acc_before = 0.0_f32;
        let target = local_x / width;
        let mut hit: Option<(usize, f32, f32)> = None; // (index, start_frac, frac)
        for (i, sec) in sections.iter().enumerate() {
            let f = sec.fraction.max(0.002);
            let next = acc_before + f;
            if target <= next {
                hit = Some((i, acc_before, f));
                break;
            }
            acc_before = next;
        }
        if hit.is_none() && !sections.is_empty() {
            let last = sections.len() - 1;
            let f = sections[last].fraction.max(0.002);
            hit = Some((last, 1.0 - f, f));
        }
        let (hit_idx, hit_addr) = match hit {
            Some((i, start, f)) => {
                let sec = &sections[i];
                let inner_frac = if f > 0. { (target - start) / f } else { 0. };
                let addr = sec.address + ((sec.size as f32) * inner_frac.clamp(0., 1.)) as u64;
                (Some(i), Some(addr))
            }
            None => (None, None),
        };

        let need_scroll = hit_idx != self.coverage.hovered_section;
        if need_scroll
            || self.coverage.bar_cursor_addr != hit_addr
            || self.coverage.bar_cursor_x != Some(position.x)
        {
            self.coverage.hovered_section = hit_idx;
            self.coverage.bar_cursor_addr = hit_addr;
            self.coverage.bar_cursor_x = Some(position.x);
            if need_scroll {
                if let Some(i) = hit_idx {
                    self.coverage.section_table_scroll.scroll_to_reveal_item(i);
                }
            }
            cx.notify();
        }
    }

    /// Clear bar-hover state when the mouse leaves the bar.
    pub(crate) fn on_section_bar_leave(&mut self, cx: &mut Context<Self>) {
        if self.coverage.hovered_section.is_some()
            || self.coverage.bar_cursor_addr.is_some()
            || self.coverage.bar_cursor_x.is_some()
        {
            self.coverage.hovered_section = None;
            self.coverage.bar_cursor_addr = None;
            self.coverage.bar_cursor_x = None;
            cx.notify();
        }
    }

    /// Set the hovered section *without* scrolling the table — used when
    /// the source of the hover is the table itself (rows firing
    /// `on_mouse_move`), so we don't yank the row out from under the
    /// cursor.
    pub(crate) fn set_hovered_section_from_table(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.coverage.hovered_section != Some(index)
            || self.coverage.bar_cursor_x.is_some()
            || self.coverage.bar_cursor_addr.is_some()
        {
            self.coverage.hovered_section = Some(index);
            // Clear bar-source cursor data so the renderer's fallback
            // (section centre) kicks in — the table doesn't know a
            // specific address.
            self.coverage.bar_cursor_x = None;
            self.coverage.bar_cursor_addr = None;
            cx.notify();
        }
    }

    pub(crate) fn ensure_section_table_state(&mut self, len: usize) {
        if self.coverage.section_table_len != len {
            self.coverage.section_table_scroll = ListState::new(len, ListAlignment::Top, px(2000.));
            self.coverage.section_table_len = len;
        }
    }

    /// Set the per-bundle window-tint slot (0..=4). Persists on
    /// next flush and triggers a re-render.
    pub(crate) fn set_window_tint(&mut self, slot: u8, cx: &mut Context<Self>) {
        let slot = slot.min(4);
        if self.window_tint == slot {
            return;
        }
        self.window_tint = slot;
        self.save_state();
        cx.notify();
    }

    /// Switch the active theme by name. Persists to
    /// `WindowSettings.theme` and replaces `self.theme` so the next
    /// render uses it.
    pub(crate) fn set_theme(&mut self, name: &str, cx: &mut Context<Self>) {
        let set = crate::theme::ThemeSet::load();
        let chosen = set.resolve(Some(name)).clone();
        self.theme = Arc::new(chosen);
        let mut settings = glass_db::load_window_settings();
        settings.theme = Some(name.to_string());
        let _ = glass_db::save_window_settings(&settings);
        cx.notify();
    }

    pub(crate) fn bundle(&self) -> Option<&LoadedBundle> {
        match &self.state {
            ShellState::Ready(b) => Some(b),
            _ => None,
        }
    }

    /// True when no bundle has been loaded into this window yet. The
    /// Open / Open Recent paths reuse an empty window in preference
    /// to spawning a new one — see `app::open_path`.
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self.state, ShellState::Empty)
    }

    /// Close the currently-loaded bundle and return the window to the
    /// just-launched empty state. Any staged edits / tabs / dialogs
    /// belonging to the bundle are dropped along with the bundle
    /// itself. The window stays open so the Open / Open Recent menu
    /// can repopulate it. No-op when already empty.
    pub(crate) fn close_file(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state, ShellState::Empty) {
            return;
        }
        self.state = ShellState::Empty;
        self.source_path = None;
        self.progress = None;
        self.tabs.clear();
        self.active_tab = None;
        self.expanded = crate::Expanded::default();
        self.list_state = gpui::ListState::new(0, gpui::ListAlignment::Top, gpui::px(2000.));
        self.visible_count = 0;
        self.tab_bar_width = gpui::px(0.);
        self.overflow_open = false;
        self.coverage.section_bar_bounds = gpui::Bounds::default();
        self.coverage.hovered_section = None;
        self.coverage.bar_cursor_addr = None;
        self.coverage.bar_cursor_x = None;
        self.coverage.section_table_scroll =
            gpui::ListState::new(0, gpui::ListAlignment::Top, gpui::px(2000.));
        self.coverage.section_table_len = 0;
        self.palette.search_index = None;
        self.palette.search_indexing = false;
        self.palette.open = false;
        self.palette.query = crate::text_input::TextInput::new();
        self.palette.selected = 0;
        self.palette.list_state =
            gpui::ListState::new(0, gpui::ListAlignment::Top, gpui::px(2000.));
        self.palette.list_len = 0;
        self.palette.mode = crate::PaletteMode::default();
        self.palette.bin_query = crate::text_input::TextInput::new();
        self.palette.bin_list_state =
            gpui::ListState::new(0, gpui::ListAlignment::Top, gpui::px(2000.));
        self.palette.bin_results = None;
        self.palette.bin_match_sources.clear();
        self.palette.bin_error = None;
        self.palette.bin_artifact = None;
        self.palette.bin_grammar = crate::BinaryGrammar::default();
        self.palette.asm_selected = 0;
        self.palette.asm_candidates.clear();
        self.palette.scope = None;
        self.palette.focused = false;
        self.context_menu = None;
        self.about_open = false;
        self.editing.annotation = None;
        self.editing.colour_picker = None;
        self.editing.disasm = None;
        self.editing.hex = None;
        self.editing.class_decl = None;
        self.editing.field = None;
        self.editing.method = None;
        self.editing.op = None;
        self.editing.annotation_stack = None;
        self.device.frida_probes.clear();
        self.device.injection_dialog = None;
        self.device.injection_progress = None;
        self.device.dock = None;
        self.device.dock_resize_anchor = None;
        self.device.traces_open = false;
        self.device.hooks_open = false;
        self.device.hook_editor_target = None;
        self.device.hook_editor_buffer.clear();
        self.changes_dialog_open = false;
        self.changes_dialog_confirm_abandon = false;
        self.export_status = None;
        self.export_in_progress = false;
        self.window_tint = 0;
        cx.notify();
    }

    /// Resolve a tab to its current `LeafId` (which may change across
    /// bundle reloads even though the `TabKind` identity is stable).
    pub(crate) fn tab_leaf(&self, index: usize) -> Option<LeafId> {
        let bundle = self.bundle()?;
        let tab = self.tabs.get(index)?;
        // ScriptEditor tabs return None — they have no leaf id;
        // map them to None here.
        let state = tab.kind.to_state()?;
        bundle.resolve(&state)
    }

    pub(crate) fn active_leaf(&self) -> Option<LeafId> {
        self.active_tab.and_then(|i| self.tab_leaf(i))
    }

    /// Tab label as shown in the tab bar.
    ///
    /// We drive the label directly from `TabKind` rather than from
    /// `bundle.labels` so views that don't correspond to a tree leaf
    /// (e.g. a Listing for `.rodata`, opened via the SectionMap) still
    /// have a sensible name. `bundle.labels` is consulted only as a
    /// fallback for SmaliClass when we want the simple class name.
    ///
    /// When multiple tabs share the same `TabKind`, suffix with `#N`.
    pub(crate) fn tab_display_label(&self, bundle: &LoadedBundle, index: usize) -> SharedString {
        let Some(tab) = self.tabs.get(index) else {
            return SharedString::from(format!("#{}", index));
        };
        let base: SharedString = match &tab.kind {
            TabKind::Listing { section, .. } => SharedString::from(section.clone()),
            TabKind::Hex { section, .. } => SharedString::from(section.clone()),
            TabKind::SectionMap { .. } => {
                // SectionMap leaves carry a "<lib> (overview)" label
                // already; fall back to the leaf label when we can.
                self.tab_leaf(index)
                    .and_then(|LeafId(i)| bundle.labels.get(i).cloned())
                    .unwrap_or_else(|| SharedString::from("overview"))
            }
            TabKind::ManifestEditor { .. } => self
                .tab_leaf(index)
                .and_then(|LeafId(i)| bundle.labels.get(i).cloned())
                .unwrap_or_else(|| SharedString::from("manifest")),
            TabKind::Cfg {
                artifact,
                entry_addr,
            } => {
                let name = bundle
                    .symbol_maps
                    .get(artifact)
                    .and_then(|sm| sm.at(*entry_addr))
                    .map(|s| s.display_name.clone())
                    .unwrap_or_else(|| format!("sub_{entry_addr:x}"));
                SharedString::from(format!("CFG: {name}"))
            }
            TabKind::DexCallGraph { method_decl, .. } => {
                let name = method_decl.split('(').next().unwrap_or(method_decl);
                SharedString::from(format!("Call graph: {name}"))
            }
            TabKind::ObjCClass { class_name, .. } => self
                .tab_leaf(index)
                .and_then(|LeafId(i)| bundle.labels.get(i).cloned())
                .unwrap_or_else(|| SharedString::from(class_name.clone())),
            TabKind::SwiftType { mangled_name, .. } => self
                .tab_leaf(index)
                .and_then(|LeafId(i)| bundle.labels.get(i).cloned())
                .unwrap_or_else(|| SharedString::from(mangled_name.clone())),
            // Script editor: tab title is the script name + `.js`
            // suffix (no leaf id since these tabs aren't bundle-
            // backed). Append `*` when the buffer is dirty so the
            // user sees unsaved-state in the tab bar.
            TabKind::ScriptEditor { name } => {
                let dirty = self
                    .tabs
                    .get(index)
                    .and_then(|t| t.code_editor.as_ref())
                    .map(|e| e.dirty)
                    .unwrap_or(false);
                let star = if dirty { "*" } else { "" };
                SharedString::from(format!("{name}.js{star}"))
            }
            // Smali editor: simple class name (`Foo` rather than
            // `com.example.Foo`), plus `*` when dirty. No
            // `.smali` suffix — every smali tab is `.smali`, so
            // showing it everywhere just steals tab-bar width.
            // The full package name shows in the tooltip / Open
            // Recent / Changes dialog so it's still discoverable.
            TabKind::SmaliEditor { class_jni, .. } => {
                let dirty = self
                    .tabs
                    .get(index)
                    .and_then(|t| t.code_editor.as_ref())
                    .map(|e| e.dirty)
                    .unwrap_or(false);
                let star = if dirty { "*" } else { "" };
                let dotted = crate::search::jni_to_dotted(class_jni);
                let short = dotted.rsplit('.').next().unwrap_or(dotted.as_str());
                SharedString::from(format!("{short}{star}"))
            }
            TabKind::CoverageMap => SharedString::from("Coverage Map"),
            TabKind::PlistEditor { .. } => {
                // Title comes from the leaf label ("Info.plist"
                // for the canonical case; framework plists get
                // their archive-relative name when we add them).
                let dirty = self
                    .tabs
                    .get(index)
                    .and_then(|t| t.code_editor.as_ref())
                    .map(|e| e.dirty)
                    .unwrap_or(false);
                let star = if dirty { "*" } else { "" };
                let base = self
                    .tab_leaf(index)
                    .and_then(|LeafId(i)| bundle.labels.get(i).cloned())
                    .unwrap_or_else(|| SharedString::from("plist"));
                SharedString::from(format!("{base}{star}"))
            }
        };
        // Count tabs of the same kind. Number only when ≥2 exist.
        let total = self.tabs.iter().filter(|t| t.kind == tab.kind).count();
        if total <= 1 {
            return base;
        }
        let nth = 1 + self.tabs[..index]
            .iter()
            .filter(|t| t.kind == tab.kind)
            .count();
        SharedString::from(format!("{base} #{nth}"))
    }

    pub(crate) fn set_tab_bar_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        // Only notify on real change to avoid an infinite re-render loop —
        // canvas writes width → notify → render → canvas writes width → ...
        if (self.tab_bar_width - width).abs() > px(0.5) {
            self.tab_bar_width = width;
            cx.notify();
        }
    }

    pub(crate) fn toggle_overflow(&mut self, cx: &mut Context<Self>) {
        self.overflow_open = !self.overflow_open;
        cx.notify();
    }

    /// Lazily populate the active tab's line cache. Returns `None` if
    pub(crate) fn ensure_active_tab_lines(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active_tab else {
            return;
        };
        let Some(bundle) = self.bundle().cloned() else {
            return;
        };
        let Some(tab) = self.tabs.get_mut(active) else {
            return;
        };
        match &tab.kind {
            // SectionMap renders its own widget — no setup here.
            TabKind::SectionMap { .. } => {}
            // ManifestEditor uses CodeEditor (seeded at open time);
            // nothing to do here.
            TabKind::ManifestEditor { .. } => {}
            // Hex: cheap to build (one row per 16 bytes), do it inline
            // on first activation.
            TabKind::Hex { artifact, section } => {
                // `hex_view_section` looks up the data section first
                // and falls through to `text_sections` if the user
                // asked for `.text` (the "Open hex view here" context
                // menu does this). We hold an owned `DataSectionBytes`
                // either way; the Arc inside is the only real cost.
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
                    tab.scroll =
                        ListState::new(paged.total_rows() as usize, ListAlignment::Top, px(2000.));
                    tab.hex_paged = Some(paged);
                }
                // Pending scroll-to address — typically from a palette
                // search hit ("string" in rodata, etc.) or a follow
                // from a Listing's resolved-symbol comment. We hold
                // the pending addr until the list element has a real
                // viewport (`viewport_bounds().size.height > 0`) so
                // `scroll_into_view_with_context` lands at the right
                // place. On the very first paint after the tab was
                // created, the viewport is still zero and the scroll
                // either clamps weirdly or lands without enough
                // context above the target. Peeking + retrying on the
                // next paint, then taking, fixes both.
                if let Some(addr) = tab.pending_scroll_addr {
                    if let Some(paged) = tab.hex_paged.as_ref() {
                        if let Some(idx) = paged.row_for_addr(addr) {
                            let idx = idx as usize;
                            let viewport_ready = tab.scroll.viewport_bounds().size.height > px(0.);
                            scroll_into_view_with_context(&tab.scroll, idx);
                            tab.selected_row = Some(idx);
                            tab.selected_byte_addr = Some(addr);
                            if viewport_ready {
                                tab.pending_scroll_addr = None;
                            } else {
                                cx.notify();
                            }
                        } else {
                            tab.pending_scroll_addr = None;
                        }
                    }
                }
            }
            // Listing: kick off a background build the first time the
            // tab is activated. Paged build: prepass only —
            // formatted rows materialise lazily as the user
            // scrolls. No worker thread, no progress bar; the
            // upfront cost is a single decode-only walk of the
            // section bytes plus a section-wide arrow pass.
            TabKind::Listing { artifact, section } => {
                let artifact = artifact.clone();
                let section = section.clone();
                let key = (artifact.clone(), section.clone());
                let Some(text) = bundle.text_sections.get(&key).cloned() else {
                    return;
                };
                // Already built — handle pending scroll only.
                if tab.listing_paged.is_some() {
                    if let Some(addr) = tab.pending_scroll_addr {
                        if let Some(paged) = tab.listing_paged.as_ref() {
                            if let Some(idx) = paged.row_for_addr(addr) {
                                let idx = idx as usize;
                                let viewport_ready =
                                    tab.scroll.viewport_bounds().size.height > px(0.);
                                scroll_into_view_with_context(&tab.scroll, idx);
                                tab.selected_row = Some(idx);
                                if viewport_ready {
                                    tab.pending_scroll_addr = None;
                                } else {
                                    cx.notify();
                                }
                            } else {
                                tab.pending_scroll_addr = None;
                            }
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
                let mut data_sections = Vec::new();
                let mut section_meta = Vec::new();
                for ((aid, name), ds) in bundle.data_sections.iter() {
                    if aid != &artifact {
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
                if let Some(sections) = bundle.native_sections.get(&artifact) {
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
                    if aid != &artifact {
                        continue;
                    }
                    code_sections.push((ts.base, ts.bytes.clone()));
                }
                let data_arc = Arc::new(DataPeek {
                    sections: data_sections,
                    code_sections,
                    section_meta,
                });
                // Off-thread prepass: PagedListing::new walks the
                // section once (O(n_insns)) plus a section-wide
                // arrow pass. Both can take 100s of ms on a big
                // .text; running them on the main thread freezes
                // the UI. Install the result on completion via
                // cx.update_entity.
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
                            tab.scroll = ListState::new(
                                paged.total_rows() as usize,
                                ListAlignment::Top,
                                px(2000.),
                            );
                            tab.listing_paged = Some(paged);
                            tab.listing_build_in_flight = false;
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            // SmaliClass: pre-built line cache. If the user has
            // staged a typed edit for this class, re-render from the
            // modified `SmaliClass` rather than the original
            // `bundle.bodies[leaf]` string. Renderer falls back to the
            // pre-rendered body for unedited classes.
            TabKind::SmaliEditor { class_jni, .. } => {
                let class_jni = class_jni.clone();
                let Some(leaf) = self
                    .tabs
                    .get(active)
                    .and_then(|t| t.kind.to_state().and_then(|s| bundle.resolve(&s)))
                else {
                    return;
                };
                let tab = self.tabs.get_mut(active).unwrap();
                if tab.lines.is_none() {
                    let edited_text = bundle.smali_classes.iter().find_map(|((aid, jni), _)| {
                        if jni == &class_jni {
                            bundle
                                .smali_edits
                                .get(aid, jni)
                                .map(|e| e.modified.to_smali())
                        } else {
                            None
                        }
                    });
                    let lines: Vec<SharedString> = if let Some(text) = edited_text {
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
                    };
                    tab.scroll = ListState::new(lines.len(), ListAlignment::Top, px(2000.));
                    tab.lines = Some(Arc::new(lines));
                }
                // Consume any pending deep-link line target now that
                // the body's line count is known (so scroll-to clamps
                // correctly). An explicit deep-link target wins over
                // the scroll-restore snapshot — the user asked to
                // jump.
                if let Some(line_no) = tab.pending_smali_scroll_line.take() {
                    let len = tab.lines.as_ref().map(|v| v.len()).unwrap_or(0);
                    if line_no < len {
                        scroll_into_view_with_context(&tab.scroll, line_no);
                        tab.selected_row = Some(line_no);
                    }
                    // A deep-link supersedes any prior restore.
                    tab.pending_scroll_restore = None;
                } else if let Some(offset) = tab.pending_scroll_restore.take() {
                    // Clamp item_ix to the new line count so a
                    // shortened body doesn't scroll past the end.
                    let len = tab.lines.as_ref().map(|v| v.len()).unwrap_or(0);
                    let clamped_ix = offset.item_ix.min(len.saturating_sub(1));
                    tab.scroll.scroll_to(ListOffset {
                        item_ix: clamped_ix,
                        offset_in_item: offset.offset_in_item,
                    });
                }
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
            // directly. Reuse `lines` as a "did initial setup"
            // marker (Manifest does the same).
            TabKind::ObjCClass {
                artifact,
                class_name,
            } => {
                let key = (artifact.clone(), class_name.clone());
                let len = bundle.objc_classes.get(&key).map(|r| r.len()).unwrap_or(0);
                if tab.lines.is_none() {
                    tab.scroll = ListState::new(len, ListAlignment::Top, px(2000.));
                    tab.lines = Some(Arc::new(Vec::new()));
                }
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
                if tab.lines.is_none() {
                    tab.scroll = ListState::new(len, ListAlignment::Top, px(2000.));
                    tab.lines = Some(Arc::new(Vec::new()));
                }
            }
            // Script editor: the CodeEditor owns its own
            // ListState (one row per line). It's seeded at open
            // time, so there's nothing to do here.
            TabKind::ScriptEditor { .. } => {}
            // Coverage map renders directly from `LoadedBundle`
            // each frame — no line/scroll setup needed.
            TabKind::CoverageMap => {}
            // Plist editor sets its CodeEditor up on tab open
            // (via `open_plist_editor_for_artifact`); no
            // per-paint reseed needed.
            TabKind::PlistEditor { .. } => {}
        }
    }

    pub(crate) fn rebuild_list_state(&mut self) {
        let visible = self
            .bundle()
            .map(|b| flatten(&b.tree, &self.expanded).len())
            .unwrap_or(0);
        if visible != self.visible_count {
            self.list_state = ListState::new(visible, ListAlignment::Top, px(2000.));
            self.visible_count = visible;
        }
    }

    pub(crate) fn toggle_group(&mut self, path: Vec<usize>, cx: &mut Context<Self>) {
        self.expanded.toggle(&path);
        self.rebuild_list_state();

        // On expand: pin the just-expanded group to the top of the viewport
        // so its newly-revealed children flow down into view. ListState's
        // own bottom-clamp keeps short tail expansions from over-scrolling.
        if self.expanded.contains(&path) {
            if let Some(bundle) = self.bundle() {
                let rows = flatten(&bundle.tree, &self.expanded);
                if let Some(group_idx) = rows
                    .iter()
                    .position(|r| matches!(&r.kind, RowKind::Group { path: p, .. } if p == &path))
                {
                    self.list_state.scroll_to(ListOffset {
                        item_ix: group_idx,
                        offset_in_item: px(0.),
                    });
                }
            }
        }

        cx.notify();
        self.save_state();
    }
}
