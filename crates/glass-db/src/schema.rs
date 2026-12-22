//! On-disk records and the user-facing state types they hold.
//!
//! These are deliberately string-keyed (class JNI signatures, section
//! names) rather than runtime indices, so they survive bundle reloads
//! and even shuffles like classes moving between DEX files.

use serde::{Deserialize, Serialize};

use crate::ids::ArtifactId;

/// Bumped whenever the on-disk shape changes in a non-additive way.
/// Records with a higher version than this binary supports are
/// skipped on read; older versions still load (`decode_versioned`
/// in store.rs accepts any `v <= SCHEMA_VERSION`).
/// v2: `Annotation` became a struct of three optionals (rename /
/// comment / colour) instead of an enum, so a single key can carry
/// all three.
/// v3: `AnnotationKey` grew a new `OpIndex` variant — same role as
/// `MethodLine` but keyed on the index into `SmaliMethod.ops`
/// rather than a line offset in the rendered body. Survives the
/// per-op editor's insertions / deletions, which line offsets
/// don't. `MethodLine` is preserved on read for backward compat;
/// the glass-ui loader walks any `MethodLine` records and
/// upgrades them to `OpIndex` on first open.
pub const SCHEMA_VERSION: u32 = 3;

/// Metadata for one Frida script. The script body itself lives on
/// disk under `<script_dir>/<name>.js`; this record holds only the
/// human-edited bits (description, tags) plus timestamps. Keyed
/// by script name (the filename without `.js`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScriptMeta {
    /// Free-form one-liner. Shown in the picker / scripts panel.
    #[serde(default)]
    pub description: String,
    /// Lightweight tags for filtering (`anti-root`, `tls`, `crypto`).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Unix seconds. 0 when unknown.
    #[serde(default)]
    pub created_unix: u64,
    /// Unix seconds. 0 when unknown.
    #[serde(default)]
    pub modified_unix: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BundleRecord {
    pub schema_version: u32,
    /// Human-readable name (apk filename when last seen). Pure UI.
    pub label: String,
    pub last_opened_unix: u64,
    pub artifacts: Vec<ArtifactId>,
    pub open_tabs: Vec<TabState>,
    pub active_tab: Option<usize>,
    /// Tree expansion state as a list of node paths (per the tree
    /// flatten algorithm in glass-ui). Encoded as opaque ints — if the
    /// tree shape changes between loads, stale paths are dropped on
    /// the restore side and that's fine.
    pub expanded_paths: Vec<Vec<usize>>,
    /// Last filesystem path the bundle was opened from. Used to power
    /// the Open Recent menu. Missing (`None`) for older records that
    /// pre-date this field.
    #[serde(default)]
    pub source_path: Option<String>,
    /// Whether the user had the right-side annotations pane open
    /// last time. Default false on first open; toggled in the UI.
    /// `#[serde(default)]` so old v2 records keep loading.
    #[serde(default)]
    pub annotations_pane_open: bool,
    /// Per-bundle window-tint slot (0..=4), indexing into the active
    /// theme's `window_tints` array. Lets each window be visually
    /// distinct at a glance. Default 0 → first tint. `#[serde(default)]`
    /// so old records load.
    #[serde(default)]
    pub window_tint: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub schema_version: u32,
    pub label: String,
    pub last_opened_unix: u64,
    /// Subtree expansion state — used when a future revision lets you
    /// open an artifact standalone (without its parent bundle).
    pub expanded_paths: Vec<Vec<usize>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BookmarkRecord {
    pub name: String,
    pub key: AnnotationKey,
}

// ---- Tab state --------------------------------------------------------------
//
// Mirrors the runtime `Tab` enum in glass-ui but uses stable string
// identifiers. The conversion between the two lives in glass-ui.

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum TabState {
    /// A lifted smali class. `class_jni` is the JNI signature
    /// (e.g. "Lcom/example/Foo;") — stable across DEX shuffles.
    SmaliClass {
        class_jni: String,
        /// Line index the user was scrolled to when the tab was
        /// last saved. 0 = top. `#[serde(default)]` so v2 records
        /// that pre-date this field still load.
        #[serde(default)]
        scroll_line: u32,
    },
    /// Linear AArch64 listing over a section of a native artifact.
    Listing {
        artifact: ArtifactId,
        section: String,
        scroll_top: u64,
    },
    /// Hex view of a section.
    Hex {
        artifact: ArtifactId,
        section: String,
        scroll_top: u64,
    },
    /// Section map (default view for a native lib).
    SectionMap { artifact: ArtifactId },
    /// Symbol table, optionally filtered.
    Symbols {
        artifact: ArtifactId,
        filter: SymbolFilter,
    },
    /// Discovered strings within an artifact.
    Strings {
        artifact: ArtifactId,
        scroll_top: u64,
    },
    /// Android manifest viewer (the host APK's, not an artifact).
    /// Legacy variant — replaced by `ManifestEditor` once the
    /// APK loader started keying manifests by ArtifactId. Kept so
    /// stored snapshots that predate the change still parse; the
    /// resolve path promotes them to a `ManifestEditor` on the
    /// bundle's first manifest leaf.
    Manifest,
    /// Editable AndroidManifest.xml. Keyed by the manifest's
    /// ArtifactId so split-APK bundles can round-trip per
    /// manifest. `scroll_line` is the editor's last cursor row.
    ManifestEditor {
        artifact: ArtifactId,
        #[serde(default)]
        scroll_line: u32,
    },
    /// Editable Info.plist or other plist artifact in an IPA.
    /// Keyed by the plist's ArtifactId so a bundle with several
    /// plist tabs round-trips correctly.
    PlistEditor {
        artifact: ArtifactId,
        #[serde(default)]
        scroll_line: u32,
    },
    /// Control-flow graph for a function. `entry_addr` is the
    /// function's entry-point virtual address; the runtime resolves
    /// it against the artifact's symbol map.
    Cfg {
        artifact: ArtifactId,
        entry_addr: u64,
        /// World-space pan (in CFG units). Persisted so reopening a
        /// tab restores the viewport.
        pan_x: f32,
        pan_y: f32,
        /// Camera zoom (1.0 = native pixel scale).
        zoom: f32,
    },
    /// An Objective-C class lifted from a Mach-O artifact's
    /// `__objc_classlist`. `class_name` is the bare class name as
    /// reported by `ObjCMetadata` (e.g. `"NSString"` or
    /// `"MyViewController"`) — stable across reloads for a given
    /// artifact.
    ObjCClass {
        artifact: ArtifactId,
        class_name: String,
        #[serde(default)]
        scroll_line: u32,
    },
    /// A Swift nominal type (class / struct / enum) lifted from a
    /// Mach-O artifact's `__swift5_types`. `mangled_name` is the
    /// raw upstream form, stable across reloads for a given
    /// artifact.
    SwiftType {
        artifact: ArtifactId,
        mangled_name: String,
        #[serde(default)]
        scroll_line: u32,
    },
    /// DEX method call graph rooted on a specific method. Uses the
    /// JNI signature so it survives DEX reshuffles.
    DexCallGraph {
        /// Class JNI sig, e.g. `Lcom/example/Foo;`.
        class_jni: String,
        /// `name(sig)ret` token (everything after `->`).
        method_decl: String,
        pan_x: f32,
        pan_y: f32,
        zoom: f32,
    },
    /// App-global coverage map — one tab per shell. Persists
    /// the camera so reopening a bundle lands on the same
    /// zoom + pan position the user left it at. The layout
    /// itself is rebuilt deterministically at load, so we
    /// only have to persist the camera; world coordinates
    /// are stable across reopens of the same bundle.
    CoverageMap { pan_x: f32, pan_y: f32, zoom: f32 },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum SymbolFilter {
    #[default]
    All,
    Exports,
    Imports,
}

// ---- Annotations ------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum AnnotationKey {
    /// A raw address within a native artifact.
    Address(u64),
    /// A symbol by name (resolved via the artifact's symtab).
    Symbol(String),
    /// A DEX class by JNI signature.
    Class(String),
    /// A DEX method: (class JNI, method name + descriptor).
    Method(String, String),
    /// A specific line within a DEX method body. `line_offset` is
    /// 0-indexed relative to the `.method` directive line itself
    /// (so 0 is the header, 1 is the first body line).
    ///
    /// Legacy v2 shape, kept for backward read compat. New writes
    /// always produce [`OpIndex`](Self::OpIndex), which survives
    /// editing the method body. The glass-ui loader upgrades any
    /// remaining `MethodLine` records to `OpIndex` on first open.
    MethodLine(String, String, u32),
    /// A specific op within a DEX method. `op_index` is the index
    /// into `SmaliMethod.ops` — the parsed structure — so
    /// inserting / deleting ops in the per-op editor shifts the
    /// index by a known amount and the annotation can be re-keyed
    /// atomically.
    OpIndex {
        class_jni: String,
        method_decl: String,
        op_index: u32,
    },
}

/// All three facets that can live on one annotation key. The
/// renderer overlays whichever fields are `Some` — a row can carry
/// a rename + comment + colour simultaneously. Writers merge into
/// the existing record rather than replacing it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Annotation {
    /// User-chosen display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename: Option<String>,
    /// Free-form note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// RGBA tag colour, e.g. `0xff0000ff` = opaque red.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colour: Option<u32>,
}

impl Annotation {
    pub fn is_empty(&self) -> bool {
        self.rename.is_none() && self.comment.is_none() && self.colour.is_none()
    }
}
