//! Shell composition state.
//!
//! `Shell` is the GPUI window controller: it owns the loaded bundle model
//! plus the state for navigation, search, editing, device automation, and
//! modal surfaces. The smaller state structs after it are grouped here so
//! sibling action/render modules can share one cohesive state definition.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::{Bounds, FocusHandle, ListState, Pixels, SharedString};

use crate::context_menu::ContextMenuState;
use crate::search::SearchIndex;
use crate::{
    annotation_popover, app_menu, class_decl_popover, field_popover, frida_server_install, hooks,
    method_popover, op_editor, scripts_panel, theme,
};
use crate::{Expanded, Progress, ShellState, Tab};

pub(crate) struct CoverageState {
    /// Bounds of the section-map bar in window coordinates, captured by
    /// the canvas hook. Used to translate mouse positions into a section
    /// index for the hover cursor.
    pub(crate) section_bar_bounds: Bounds<Pixels>,
    /// Pan + zoom for the coverage map. The tab is a singleton
    /// so one camera here suffices. The camera also owns the
    /// canvas's viewport bounds (refreshed each frame by the
    /// measure-canvas hook).
    pub(crate) camera: crate::coverage_model::CoverageCamera,
    /// Cached world-space mosaic layout for the global view.
    /// The string key identifies the bundle (bundle_id when
    /// present, display_label as a fallback) so reopening a
    /// different bundle invalidates the cache. `Arc` so the
    /// per-frame render path doesn't clone the tile vec.
    pub(crate) layout: Option<(String, Arc<crate::coverage_model::MosaicLayout>)>,
    /// Cache key of the layout currently being built on a
    /// background task. Used to avoid kicking off multiple
    /// concurrent builds across rapid repaints — the render
    /// path checks this before spawning. Cleared once the
    /// build finishes (success or failure) and the cache is
    /// written.
    pub(crate) layout_building: Option<String>,
    /// Current coverage-recording state. `Idle` after open,
    /// `Recording` while a Stalker script is in flight,
    /// `Loaded` once results have come back. Mutually
    /// exclusive — starting a new recording replaces any
    /// existing result.
    pub(crate) recording: crate::coverage_model::CoverageRecordingState,
    /// User's last-chosen recording duration in ms.
    /// Persisted here so the toolbar field doesn't reset
    /// between recordings.
    pub(crate) duration_ms: u64,
    /// Index of the section the user is hovering on the bar — drives the
    /// vertical cursor line and the row highlight in the table.
    pub(crate) hovered_section: Option<usize>,
    /// Interpolated address under the bar cursor — used to look up the
    /// covering symbol for the tooltip. `None` when the source of hover
    /// is the table (no horizontal position there) or the cursor has
    /// left the bar.
    pub(crate) bar_cursor_addr: Option<u64>,
    /// Window-coordinate x of the bar cursor, for tooltip positioning.
    pub(crate) bar_cursor_x: Option<Pixels>,
    /// Section-map table scroll state — for auto-revealing the hovered row.
    pub(crate) section_table_scroll: ListState,
    pub(crate) section_table_len: usize,
}

impl CoverageState {
    pub(crate) fn new() -> Self {
        Self {
            section_bar_bounds: Bounds::default(),
            camera: crate::coverage_model::CoverageCamera::default(),
            layout: None,
            layout_building: None,
            recording: crate::coverage_model::CoverageRecordingState::Idle,
            duration_ms: 2000,
            hovered_section: None,
            bar_cursor_addr: None,
            bar_cursor_x: None,
            section_table_scroll: ListState::new(0, gpui::ListAlignment::Top, gpui::px(2000.)),
            section_table_len: 0,
        }
    }
}

pub(crate) struct PaletteState {
    /// Search index for the current bundle, built lazily on a background
    /// thread the first time the palette is opened.
    pub(crate) search_index: Option<Arc<SearchIndex>>,
    /// Whether the index is currently being built.
    pub(crate) search_indexing: bool,
    /// Palette modal state. Survives close+reopen — the user's last
    /// query and selection come back when they click the icon again.
    pub(crate) open: bool,
    pub(crate) query: crate::text_input::TextInput,
    pub(crate) selected: usize,
    pub(crate) list_state: ListState,
    pub(crate) list_len: usize,
    /// Which mode the palette is in. The two modes share scaffolding
    /// (modal panel, scroll, Enter / Esc) but have separate input
    /// state and result renderers. State is preserved across mode
    /// switches so toggling back doesn't lose what you were typing.
    pub(crate) mode: PaletteMode,
    /// Binary-search mode state — query buffer, last result set,
    /// parse / lookup error (rendered inline under the input row).
    pub(crate) bin_query: crate::text_input::TextInput,
    pub(crate) bin_results: Option<std::sync::Arc<glass_api::BinSearchResult>>,
    /// One `(artifact_id, raw_section_name)` per entry in
    /// `bin_results.matches`. The palette scans every native
    /// artifact globally, so the match's `section` field (which is
    /// labelled `"<alabel> · <section>"` for display) isn't enough
    /// to re-open the right tab — we stash the typed identity
    /// alongside the rendered match here. Empty when there are no
    /// results.
    pub(crate) bin_match_sources: Vec<(glass_db::ArtifactId, String)>,
    pub(crate) bin_error: Option<String>,
    /// Persistent virtualised-list state for the bin-search
    /// results pane. Recreated on every search (with the new
    /// result count) so list internals see a fresh model; kept
    /// across render calls so scrolling actually works.
    pub(crate) bin_list_state: gpui::ListState,
    /// When true, bin-search and insn-search scan only text
    /// sections. Default true — keeps the result set focused on
    /// code so a stray ADRP-shaped data pattern doesn't drown
    /// the real hits.
    pub(crate) bin_code_only: bool,
    /// Which artifact bin-search runs against. Defaults to the
    /// bundle's first artifact at open; can be cycled later when we
    /// grow a dropdown.
    pub(crate) bin_artifact: Option<glass_db::ArtifactId>,
    /// Binary-mode sub-grammar. `Bytes` is the literal byte-mask
    /// language consumed by `bin-search`; `Asm` is the typed-assembly
    /// composer that compiles via `insn-search` before scanning.
    /// Persists across mode switches within the same session.
    pub(crate) bin_grammar: BinaryGrammar,
    /// Index of the currently-highlighted variant in the asm-mode
    /// autocomplete dropdown.
    pub(crate) asm_selected: usize,
    /// Cached candidate list. Rebuilt on every keystroke. Length 0
    /// when the input is empty AND the user hasn't activated asm mode.
    pub(crate) asm_candidates: Vec<glass_api::MatchCandidate>,
    /// When `Some`, the palette is showing a scoped result set
    /// (e.g. "Callers of foo") rather than the bundle-wide search.
    /// Esc clears the scope back to bundle-wide search rather than
    /// closing the palette outright.
    pub(crate) scope: Option<crate::PaletteScope>,
    /// Whether the palette's text input has focus. Set on open and on
    /// any click inside the input area.
    pub(crate) focused: bool,
}

impl PaletteState {
    pub(crate) fn new() -> Self {
        Self {
            search_index: None,
            search_indexing: false,
            open: false,
            query: crate::text_input::TextInput::new(),
            selected: 0,
            list_state: ListState::new(0, gpui::ListAlignment::Top, gpui::px(2000.)),
            list_len: 0,
            mode: PaletteMode::default(),
            bin_query: crate::text_input::TextInput::new(),
            bin_results: None,
            bin_match_sources: Vec::new(),
            bin_error: None,
            bin_list_state: ListState::new(0, gpui::ListAlignment::Top, gpui::px(2000.)),
            bin_code_only: true,
            bin_artifact: None,
            bin_grammar: BinaryGrammar::default(),
            asm_selected: 0,
            asm_candidates: Vec::new(),
            scope: None,
            focused: false,
        }
    }
}

pub(crate) struct EditingState {
    /// In-progress annotation edit. `Some` flips the palette into
    /// single-row editor mode (no result list, query == initial
    /// value, Enter commits the write).
    pub(crate) annotation: Option<AnnotationEdit>,
    /// In-progress colour pick. Renders a small swatch popover at
    /// the saved position. `None` when closed.
    pub(crate) colour_picker: Option<ColourPickerState>,
    /// Active instruction-edit. `Some` when the user has double-
    /// clicked a disasm row; the listing renderer swaps the
    /// matching row to a `TextInput`. Enter encodes + stages,
    /// Esc cancels. Only one edit can be in flight at a time.
    pub(crate) disasm: Option<DisasmEditState>,
    /// Active hex-view edit. `Some` when the user has double-
    /// clicked a byte cell or a string item in the hex view.
    /// Mutually exclusive with `disasm` in practice.
    pub(crate) hex: Option<HexEditState>,
    /// Active class-declaration edit. `Some` when the user
    /// double-clicked the `.class` line in a smali tab. Holds the
    /// in-progress form values; nothing commits to the bundle's
    /// `smali_edits` registry until Save fires.
    pub(crate) class_decl: Option<class_decl_popover::ClassDeclEditState>,
    pub(crate) field: Option<field_popover::FieldEditState>,
    pub(crate) method: Option<method_popover::MethodEditState>,
    pub(crate) op: Option<op_editor::OpEditState>,
    pub(crate) annotation_stack: Option<annotation_popover::AnnotationStack>,
}

impl EditingState {
    pub(crate) fn new() -> Self {
        Self {
            annotation: None,
            colour_picker: None,
            disasm: None,
            hex: None,
            class_decl: None,
            field: None,
            method: None,
            op: None,
            annotation_stack: None,
        }
    }
}

pub(crate) struct DeviceState {
    /// Cross-platform device manager — populated once at Shell
    /// construction with both an ADB backend (for Android) and
    /// an iDevice backend (for iOS). `Arc` so the background
    /// poll task can hold a reference without keeping Shell
    /// alive.
    pub(crate) manager: std::sync::Arc<glass_device::DeviceManager>,
    /// Latest snapshot from the poll loop. Read at render time
    /// to populate the device picker dropdown; mutated only by
    /// the background task via `cx.update_entity`.
    pub(crate) snapshot: Vec<glass_device::DeviceInfo>,
    /// Cached backend status (ADB found / iOS reachable). Read
    /// alongside `snapshot` to surface install hints in
    /// the dropdown footer.
    pub(crate) backend_status: glass_device::BackendStatus,
    /// The device the user has currently selected. Persists as
    /// long as the device stays in the snapshot; reset to
    /// `None` if it disappears.
    pub(crate) selected: Option<glass_device::DeviceId>,
    /// Toolbar chip's dropdown visibility flag.
    pub(crate) picker_open: bool,
    /// Cached Frida probe per device, with a coarse TTL. The
    /// poll task refreshes the selected device's entry on a
    /// schedule (frida-server doesn't move). Probes off the
    /// gpui thread because frida-core calls block.
    pub(crate) frida_probes: std::collections::HashMap<glass_device::DeviceId, FridaProbeCache>,
    /// Active gadget-injection dialog. `Some` from the moment
    /// the user clicks "Inject Frida gadget" in the device
    /// picker until they Cancel or the executor finishes. The
    /// plan is snapshotted at open time so the dialog doesn't
    /// re-run the planner on every render.
    pub(crate) injection_dialog: Option<InjectionDialogState>,
    /// Progress + log lines for an in-flight Inject & Install
    /// pipeline. `Some` while export → sign → adb install is
    /// running; flips to `Some(Done(_))` so the user can read
    /// the final status, then they click Dismiss to clear it.
    pub(crate) injection_progress: Option<InjectionProgress>,
    /// Progress + log for an in-flight "push frida-server"
    /// install on a rooted device. Same lifecycle as
    /// `injection_progress`: `Some` while running, flips to
    /// `Some(Done)` for the user to read, cleared by Dismiss.
    pub(crate) frida_server_install: Option<frida_server_install::FridaServerInstallProgress>,
    /// Left-nav "Frida Scripts" section state — cached rows +
    /// expanded flag. Refreshed via `refresh_scripts()` after
    /// any in-GUI script write / delete / toggle, plus on load.
    pub(crate) scripts_panel: scripts_panel::ScriptsPanel,
    /// Bottom debug dock — `Some` after the user clicks
    /// Connect on the device picker for a Frida-reachable
    /// device with a loaded APK. Hosts Play / Stop controls
    /// and a small log column. Closing the dock disconnects
    /// the (logical) session — there's no long-lived Frida
    /// state to clean up yet; the dock is per-action today.
    pub(crate) dock: Option<DebugDockState>,
    /// Modal overlay showing the full list of active Frida
    /// traces. Toggled from the dock header. Same shape as
    /// `changes_dialog_open` — a bool, render conditionally
    /// at the root level.
    pub(crate) traces_open: bool,
    /// Modal listing every active Frida hook. Same shape as
    /// the traces dialog; opened from the dock header.
    pub(crate) hooks_open: bool,
    /// Key of the hook currently being edited in the dialog
    /// (when the user clicked Edit). `None` when the dialog
    /// is showing the list, `Some` when it's showing the
    /// inline JS editor.
    pub(crate) hook_editor_target: Option<hooks::HookKey>,
    /// Live text the user is typing into the JS editor.
    /// Mirrored from a TextInput entity managed by the
    /// dialog; persists across renders so partial edits
    /// survive blur/refresh.
    pub(crate) hook_editor_buffer: String,
    /// Transient anchor used while the user drags the dock's
    /// top handle. Holds (mouse_y_at_press, dock_height_at_press)
    /// so mouse-move can compute a delta. `None` outside of an
    /// active drag.
    pub(crate) dock_resize_anchor: Option<(Pixels, Pixels)>,
}

impl DeviceState {
    pub(crate) fn new() -> Self {
        let settings = glass_db::load_window_settings();
        let adb_override = settings.adb_path.as_ref().map(std::path::PathBuf::from);
        Self {
            manager: Arc::new(glass_device::DeviceManager::with_adb_override(adb_override)),
            snapshot: Vec::new(),
            backend_status: glass_device::BackendStatus {
                adb: Err(glass_device::DeviceError::AdbNotFound),
                ios: Err(glass_device::DeviceError::IosBackendUnavailable(
                    "not probed yet".into(),
                )),
            },
            selected: None,
            picker_open: false,
            frida_probes: std::collections::HashMap::new(),
            injection_dialog: None,
            injection_progress: None,
            frida_server_install: None,
            scripts_panel: scripts_panel::ScriptsPanel::new(),
            dock: None,
            traces_open: false,
            hooks_open: false,
            hook_editor_target: None,
            hook_editor_buffer: String::new(),
            dock_resize_anchor: None,
        }
    }
}

pub(crate) struct Shell {
    /// Root focus — the bound key combos (cmd-F etc.) and the
    /// palette's on_key_down only fire when this is focused.
    pub(crate) focus_handle: FocusHandle,
    /// Source path the bundle was loaded from. Used so save_state can
    /// remember where to reopen it from (Open Recent).
    pub(crate) source_path: Option<PathBuf>,
    pub(crate) state: ShellState,
    /// Set while loading. UI reads this on every paint to render the bar.
    pub(crate) progress: Option<Arc<Mutex<Progress>>>,
    pub(crate) expanded: Expanded,
    /// Open tabs in display order.
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active_tab: Option<usize>,
    pub(crate) list_state: ListState,
    pub(crate) visible_count: usize,
    /// Most recently measured pixel width of the tab bar container. Written
    /// by a `canvas` prepaint hook each frame so the next render can decide
    /// how many fixed-width tabs fit.
    pub(crate) tab_bar_width: Pixels,
    /// Whether the overflow dropdown is open.
    pub(crate) overflow_open: bool,
    /// Persistence handle. `None` if the DB couldn't be opened — we still
    /// run, just without restore-on-reopen.
    pub(crate) db: Option<glass_db::Database>,
    pub(crate) coverage: CoverageState,
    pub(crate) palette: PaletteState,
    /// Right-click context menu state. `None` when no menu is open.
    pub(crate) context_menu: Option<ContextMenuState>,
    /// Which in-window app menu (File / View / …) is open, if any.
    /// Only used off macOS — macOS draws the native menu bar. See
    /// [`crate::app_menu`].
    pub(crate) app_menu_open: Option<app_menu::AppMenu>,
    /// Whether the About-Glass modal is currently shown.
    pub(crate) about_open: bool,
    /// Whether the right-side annotations pane is visible. Persisted
    /// to the bundle record; default false. Auto-opens on write or
    /// when the user clicks an edge-icon (Phase 4).
    pub(crate) annotations_pane_open: bool,
    /// Width of the left navigator pane in pixels. Persisted in
    /// `WindowSettings`; the user drags the splitter between
    /// the nav and the right pane to resize. Clamped to a
    /// sensible range so the pane can't disappear or take over.
    pub(crate) left_pane_width: gpui::Pixels,
    /// Transient drag-anchor for the splitter: `(pointer_x_at_press,
    /// pane_width_at_press)`. `None` outside an active drag.
    /// Same pattern as `debug_dock_resize_anchor`.
    pub(crate) left_pane_resize_anchor: Option<(gpui::Pixels, gpui::Pixels)>,
    /// Active theme for this window. Cloned from the global `ThemeSet`
    /// when the window opens. Re-cloning happens when the user picks a
    /// different theme in settings.
    pub(crate) theme: Arc<theme::Theme>,
    /// Per-bundle window-tint slot (0..=4) — indexes `theme.window_tints`.
    /// Persisted on `BundleRecord`; default 0 (no tint).
    pub(crate) window_tint: u8,
    /// Horizontal scroll offset inside the annotations pane. Same
    /// pattern as the listing's `h_offset` — the row's content area
    /// shifts by -h_offset and a scrollbar at the bottom of the
    /// pane shows position. Not persisted; resets on app restart.
    pub(crate) annotations_pane_h_offset: Pixels,
    pub(crate) editing: EditingState,
    pub(crate) device: DeviceState,
    /// Whether the "N changes" modal dialog is showing.
    pub(crate) changes_dialog_open: bool,
    /// True after the first click of "Abandon all" inside the
    /// changes dialog; the second click actually wipes. Reset on
    /// dialog close so a stale-armed state doesn't carry over.
    pub(crate) changes_dialog_confirm_abandon: bool,
    /// Result of the most recent export attempt. `Ok(path)` =
    /// success, `Err(message)` = failure. Surfaced as a small
    /// status chip in the toolbar until the user dismisses it
    /// or runs another export.
    pub(crate) export_status: Option<Result<std::path::PathBuf, String>>,
    /// True while an export is running (bundle re-open + splice
    /// + write). Drives the progress overlay so the user knows
    /// Glass is working — large APKs can take a couple of
    /// seconds to re-pack.
    pub(crate) export_in_progress: bool,
}

/// Bottom debug-dock state. Captured at Connect time so the
/// dock stays attached to a specific device + package even if
/// the user changes the chip selection.
#[derive(Clone, Debug)]
pub(crate) struct DebugDockState {
    pub device: glass_device::DeviceInfo,
    pub package: String,
    /// Frida agent version captured from the probe at connect
    /// time. Surfaces in the dock header as informational
    /// context.
    pub agent_version: Option<String>,
    /// Append-only log of action outputs. Each entry is a
    /// single line ready to render in the dock's log column.
    pub log: Vec<String>,
    /// Dock height in pixels. Default 180; the user drags the
    /// top edge to resize.
    pub height: Pixels,
    /// Frida session for the gadgeted app. `None` until the
    /// attach completes (or fails); `Some` once it's live.
    /// All script lifecycle goes through this.
    pub session: Option<glass_frida::Session>,
    /// True while we're still attempting the attach. Distinct
    /// from `session = None` so the UI can show a spinner /
    /// disable the Play button before the session is ready.
    pub attaching: bool,
}

/// In-flight Inject & Install pipeline state. Single struct
/// for the whole run; the executor pushes log lines + phase
/// updates onto it through `cx.update_entity`, the dialog
/// reads them at render time.
#[derive(Clone, Debug)]
pub(crate) struct InjectionProgress {
    /// Which step we're currently on. Reads as the headline
    /// in the progress overlay.
    pub phase: InjectionPhase,
    /// Combined stdout / stderr / diagnostic lines from each
    /// step. Rendered as a small log panel under the phase.
    pub log: Vec<String>,
    /// `None` while running, `Some(Ok(path))` once the APK is
    /// on the device (or just on disk when no install), or
    /// `Some(Err(msg))` on any failure.
    pub result: Option<Result<std::path::PathBuf, String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InjectionPhase {
    Exporting,
    Signing,
    Installing,
    Done,
}

impl InjectionPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Exporting => "Exporting patched APK…",
            Self::Signing => "Signing patched APK…",
            Self::Installing => "Installing on device…",
            Self::Done => "Done.",
        }
    }
}

/// State for the gadget-injection dialog. Holds the snapshot
/// of the plan, the target device id, and any in-flight
/// execution status (a stub for now — fills in M3.2c with the
/// real executor).
#[derive(Clone, Debug)]
pub(crate) struct InjectionDialogState {
    pub plan: glass_frida::InjectionPlan,
    /// The device the patched APK is destined for. Persisted
    /// so the dialog can show "Inject & install on Pixel 7"
    /// even after the chip's selection changes. `None` means
    /// the user opened the dialog without a device selected
    /// — Inject is disabled.
    pub target_device: Option<glass_device::DeviceInfo>,
}

/// Per-device cache entry for the Frida probe. The chip reads
/// the most recent successful result; the poll task overwrites
/// it when a fresh probe completes. `pending` lets the chip
/// show "probing…" the first time we look at a newly-selected
/// device.
#[derive(Clone, Debug)]
pub(crate) struct FridaProbeCache {
    pub result: Result<glass_frida::ProbeReport, glass_frida::FridaError>,
    pub probed_at: std::time::Instant,
}

#[derive(Debug, Clone)]
pub(crate) struct DisasmEditState {
    pub artifact: glass_db::ArtifactId,
    pub address: u64,
    /// What the user is typing. Pre-populated with the original
    /// disasm text on entry.
    pub input: crate::text_input::TextInput,
    /// Pretty error from the most recent compile attempt; cleared
    /// on the next keystroke. Rendered as a small chip on the
    /// edit row.
    pub error: Option<String>,
    /// Candidate suggestions for the cursor's current position
    /// — mnemonic templates, symbol names, or registers,
    /// depending on classifier. Refreshed on every keystroke.
    pub suggestions: Vec<EditSuggestion>,
    /// Index of the currently-highlighted suggestion. Up/Down
    /// move; Tab commits it into the input.
    pub suggestion_selected: usize,
}

/// One row in the edit-mode autocomplete dropdown. The label
/// is what the user sees; `commit_text` is what gets spliced
/// into the input when the user accepts (commit_text == label
/// except where we want to insert a decorated form).
#[derive(Debug, Clone)]
pub(crate) struct EditSuggestion {
    pub label: SharedString,
    pub commit_text: String,
    pub detail: SharedString,
    pub kind: EditSuggestionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditSuggestionKind {
    Mnemonic,
    Symbol,
    Register,
}

/// Active hex-view edit. Either a single byte (`length == 1`,
/// the user double-clicked a byte cell) or a multi-byte string
/// run (`length > 1`, the user double-clicked a string item).
#[derive(Debug, Clone)]
pub(crate) struct HexEditState {
    pub artifact: glass_db::ArtifactId,
    pub address: u64,
    pub length: usize,
    pub input: crate::text_input::TextInput,
    pub error: Option<String>,
    pub kind: HexEditKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HexEditKind {
    /// User is editing a single byte's hex pair.
    Byte,
    /// User is editing a NUL-terminated string item; `length`
    /// is the original item length including the trailing NUL.
    String,
}

/// Active inline edit driven by the palette input. Set by an
/// `EditRename` / `EditComment` context-menu activation and
/// cleared on commit or Esc.
#[derive(Clone, Debug)]
pub(crate) struct AnnotationEdit {
    pub artifact: glass_db::ArtifactId,
    pub key: glass_db::AnnotationKey,
    pub facet: AnnotationFacet,
    /// Cached label for the palette chip ("Rename foo" / "Comment
    /// on 0x…").
    pub chip_label: SharedString,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnnotationFacet {
    Rename,
    Comment,
}

/// Which mode the palette is operating in. Each mode keeps its
/// own input + result state so toggling back doesn't lose work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum PaletteMode {
    /// Bundle-wide fuzzy text search: symbols, classes, fields,
    /// methods, strings. Live-filtered as the user types.
    #[default]
    Text,
    /// Byte-level pattern search (`bin-search`). Pattern compiles
    /// + scans on Enter; results show as a table.
    Binary,
}

/// Sub-grammar within Binary mode. Shares result rendering and
/// artifact selection with Bytes; differs only in how the input
/// query is parsed before scanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum BinaryGrammar {
    /// Literal byte-mask pattern (`c0 03 5f d6`, `e? ?? ff *`).
    #[default]
    Bytes,
    /// Typed assembly (`mov w0, #1 ; ret`) compiled via
    /// `glass_api::compile_insn_pattern`. Drives an autocomplete
    /// dropdown of matching variants.
    Asm,
}

#[derive(Clone, Debug)]
pub(crate) struct ColourPickerState {
    pub artifact: glass_db::ArtifactId,
    pub key: glass_db::AnnotationKey,
    pub position: gpui::Point<gpui::Pixels>,
    pub current: Option<u32>,
}
