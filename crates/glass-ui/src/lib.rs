//! glass-ui: GPUI shell crate.
//!
//! The crate root wires modules together and re-exports the model types
//! used across the UI. Implementation is split by responsibility:
//! `model` owns bundle/tree/tab state, `shell_state` owns the Shell
//! controller state, actions and rendering live in their sibling modules.

use gpui::actions;

mod about;
mod about_panes;
mod analysis_sections;
mod annotation_editor;
mod annotations;
mod annotations_pane;
mod app;
mod app_menu;
mod cfg_block;
mod cfg_render;
mod changes_dialog;
mod checkbox;
mod code_editor;
mod colour_picker;
mod context_menu;
mod context_menu_dispatch;
mod context_menus;
mod copy;
mod coverage_actions;
mod coverage_layout;
mod coverage_model;
mod coverage_view;
mod debug_dock;
mod device_picker;
mod dex_callgraph;
mod dex_cg_render;
mod editor;
mod edits;
mod frida_dock;
mod frida_hooks;
mod frida_inject;
mod frida_server_install;
mod graph;
mod graph_canvas;
mod hex;
mod hooks;
mod hooks_dialog;
mod icons;
mod injection_dialog;
mod listing_model;
mod listing_render;
mod loader;
mod manifest;
mod manifest_editor;
mod manifest_edits;
mod model;
mod paged_hex;
mod paged_listing;
mod palette;
mod palette_actions;
mod plist_editor;
mod plist_edits;
mod scripts_actions;
mod scripts_panel;
mod shell_root_render;
mod shell_state;
mod traces;
mod traces_dialog;

/// Default width of the left navigator pane on first run, in
/// CSS pixels. Persisted on resize via `WindowSettings`.
pub(crate) const LEFT_PANE_DEFAULT_PX: f32 = 340.0;
/// Min/max bounds the splitter clamps the left pane to. Min
/// chosen so the chevron + tree icon stay visible; max so the
/// right pane keeps at least its scrollbars + footer.
pub(crate) const LEFT_PANE_MIN_PX: f32 = 160.0;
pub(crate) const LEFT_PANE_MAX_PX: f32 = 800.0;
mod annotation_popover;
mod class_decl_popover;
mod field_popover;
mod method_popover;
mod modifier_picker;
mod navigation;
mod objc_view;
mod op_edit;
mod op_editor;
mod scrollbar;
mod search;
mod section_map;
mod shell_actions;
mod shell_analysis;
mod shell_edit_actions;
mod shell_key_actions;
mod shell_persistence;
mod shell_render;
mod smali;
mod smali_annotation_editor;
mod smali_editor;
mod smali_edits;
mod smali_row_scope;
mod string_edit_popover;
mod swift_view;
mod tab_lifecycle;
mod text_input;
mod theme;
mod two_pane;
mod xref;
mod xref_openers;

pub use annotations::AnnotationIndex;
pub use app::launch;
pub use loader::snapshot_arm64;
pub use search::{build_search_index, SearchEntry, SearchIndex, SearchJump};
pub use xref::{PaletteScope, PaletteScopeSource, XrefIndexState, XrefProgress, XrefStore};

pub use hex::{build_hex_rows, hex_row_for_addr, HexRow};
pub use icons::IconAssets;
pub use listing_model::{
    build_listing_rows, listing_row_for_addr, ArrowDirection, ArrowRole, ArrowSegment, ArrowStyle,
    DataPeek, DataSectionMeta, ListingRow, ARROW_MAX_LANES,
};
pub use manifest::{flatten_info_plist, flatten_manifest, ManifestRow};

pub(crate) use model::{
    flatten, scroll_into_view_with_context, Expanded, RowKind, ShellState, Tab, TabKind, VisibleRow,
};
pub use model::{
    DataSectionBytes, LeafId, LeafKind, LoadedBundle, NativeSectionKind, Node, Progress,
    SectionInfo, SectionProvenance, TextSectionBytes, TextTooltip, Tree, HIGH_ENTROPY_THRESHOLD,
};
pub(crate) use shell_root_render::RowAction;
pub(crate) use shell_state::{
    AnnotationEdit, AnnotationFacet, BinaryGrammar, ColourPickerState, CoverageState,
    DebugDockState, DeviceState, DisasmEditState, EditSuggestion, EditSuggestionKind, EditingState,
    FridaProbeCache, HexEditKind, HexEditState, InjectionDialogState, InjectionPhase,
    InjectionProgress, PaletteMode, PaletteState, Shell,
};

actions!(
    glass,
    [
        TogglePalette,
        PaletteClose,
        PaletteUp,
        PaletteDown,
        PaletteActivate,
        ListingPageUp,
        ListingPageDown,
        HexCursorLeft,
        HexCursorRight,
        PaletteModeText,
        PaletteModeBinary,
        PaletteAsmTab,
        ToggleChangesDialog,
        OpenFile,
        CloseFile,
        Copy,
        NewWindow,
        CloseWindow,
        Quit,
        About,
        OpenCoverageMap,
        // Up to 10 recent-bundle slots. Each is a zero-sized action
        // wired to a separate handler that opens index N from the
        // recent list. Avoids needing serde-deriving payload actions
        // (gpui supports them but requires schemars + JSON deser
        // setup).
        OpenRecent0,
        OpenRecent1,
        OpenRecent2,
        OpenRecent3,
        OpenRecent4,
        OpenRecent5,
        OpenRecent6,
        OpenRecent7,
        OpenRecent8,
        OpenRecent9,
        // Up to 8 theme slots — same trick as OpenRecent: separate
        // zero-sized actions because gpui's payload actions need
        // additional setup. Theme list is read from `ThemeSet::load()`
        // at menu-build time; selecting one switches the active theme
        // for every Shell window.
        Theme0,
        Theme1,
        Theme2,
        Theme3,
        Theme4,
        Theme5,
        Theme6,
        Theme7,
        // Class-declaration popover. Open via double-click on the
        // `.class` line; commit/cancel via Enter/Esc inside the
        // popover. Dispatched explicitly because the popover's
        // text inputs swallow keys before any window-level key
        // binding has a chance to fire.
        ClassDeclCommit,
        ClassDeclCancel,
        FieldCommit,
        FieldCancel,
        MethodCommit,
        MethodCancel,
    ]
);
