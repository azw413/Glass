//! Bundle, tree, tab, and section model types for the GPUI shell.
//!
//! These types describe the loaded artifact snapshot and the user's
//! navigation state. They are deliberately independent of `Shell` so view
//! code can operate on model data without pulling in the whole window
//! controller.

use std::sync::Arc;

use gpui::{
    div, prelude::*, px, Context, ListAlignment, ListOffset, ListState, Pixels, Render,
    SharedString, Window,
};

use crate::dex_callgraph::DexCallGraphState;
use crate::listing_render::LISTING_ROW_HEIGHT;
use crate::manifest::ManifestRow;
use crate::{
    annotations, code_editor, edits, graph, hooks, manifest_edits, paged_hex, paged_listing,
    plist_edits, smali_edits, theme, traces, xref,
};

#[derive(Debug, Clone)]
pub struct Progress {
    pub label: String,
    pub phase: SharedString,
    pub current: usize,
    pub total: usize,
    pub done: bool,
}

impl Progress {
    pub(crate) fn starting(path: &std::path::Path) -> Self {
        Self {
            label: path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("(bundle)")
                .to_string(),
            phase: SharedString::from("Opening…"),
            current: 0,
            total: 0,
            done: false,
        }
    }
}

pub(crate) enum ShellState {
    Empty,
    Loading,
    Ready(LoadedBundle),
    Error(String),
}

// ---- snapshots --------------------------------------------------------------

#[derive(Clone)]
pub struct LoadedBundle {
    pub title: String,
    pub tree: Arc<Tree>,
    /// Pre-rendered bodies, keyed by `LeafId`.
    pub bodies: Arc<Vec<SharedString>>,
    /// Subtitle for each leaf (e.g. "classes.dex" or "lib/arm64-v8a").
    pub origins: Arc<Vec<SharedString>>,
    /// Short label for each leaf — used as the tab title. For DEX classes
    /// we keep just the simple name (`Foo` from `Lcom/example/Foo;`).
    pub labels: Arc<Vec<SharedString>>,
    /// What kind of view each leaf opens. Parallel to `bodies` etc.
    pub kinds: Arc<Vec<LeafKind>>,
    /// Icon asset path for each leaf — chosen at load time from
    /// the leaf kind (and, for smali classes, the parsed
    /// `SmaliClass.source` extension). One of the names
    /// registered by the `IconAssets` source — see `icons.rs`.
    pub leaf_icons: Arc<Vec<&'static str>>,
    /// blake3 of the source bytes — the persistence key. `None` for the
    /// standalone arm64 case until that grows real artifact identity.
    pub bundle_id: Option<glass_db::BundleId>,
    /// Artifact hashes parallel to whatever the snapshot considers an
    /// artifact: each DEX, each native lib. Indices are private to the
    /// snapshot — persistence stores the whole list in the BundleRecord.
    pub artifact_ids: Arc<Vec<glass_db::ArtifactId>>,
    /// Display label for the bundle in the title bar (just the filename).
    pub display_label: String,
    /// Per-native-artifact section info, keyed by ArtifactId.
    /// Empty for DEX-only artifacts.
    pub native_sections: Arc<std::collections::HashMap<glass_db::ArtifactId, Vec<SectionInfo>>>,
    /// Per-native-artifact label as it appears in the APK
    /// (`lib/arm64-v8a/libfoo.so`). Used by the coverage view
    /// to title each treemap section and to map Frida's
    /// basename-only module names back to an ArtifactId.
    /// Empty for DEX-only artifacts.
    pub native_artifact_labels: Arc<std::collections::HashMap<glass_db::ArtifactId, String>>,
    /// Per-native-artifact merged symbol map (symtab + DWARF + .eh_frame).
    pub symbol_maps:
        Arc<std::collections::HashMap<glass_db::ArtifactId, glass_arch_arm::SymbolMap>>,
    /// Text sections we can disassemble on demand. One entry per
    /// `SectionKind::Text` section per native artifact. Keyed by
    /// `(artifact, section_name)` so the Listing tab can look up by
    /// the same `(artifact, section)` it already carries.
    pub text_sections:
        Arc<std::collections::HashMap<(glass_db::ArtifactId, String), TextSectionBytes>>,
    /// Non-text section bytes (data / rodata / plt / etc.) for the hex
    /// view. Same `(artifact, section_name)` keying as `text_sections`.
    pub data_sections:
        Arc<std::collections::HashMap<(glass_db::ArtifactId, String), DataSectionBytes>>,
    /// Smali method-reference → location map. Keyed by the full
    /// `Class;->name(sig)ret` form (as it appears in source), valued
    /// with `(leaf_id, line_index)` — the SmaliClass leaf and the
    /// 0-based line within its body where the `.method` declaration
    /// starts. Built once at load, used by the smali renderer for
    /// method-ref deep links.
    pub method_lines: Arc<std::collections::HashMap<String, (LeafId, usize)>>,
    /// Per-method call index — for each `Class;->name(sig)ret` key,
    /// the deduplicated list of callee keys in first-occurrence
    /// order. Drives the DEX call-graph view.
    pub method_calls: Arc<std::collections::HashMap<String, Vec<String>>>,
    /// Pre-flattened AndroidManifest rows for the XML viewer. Empty
    /// for non-APK bundles or APKs without a parseable manifest.
    pub manifest_rows: Arc<Vec<ManifestRow>>,
    /// Raw parsed AndroidManifest. Kept alongside `manifest_rows`
    /// (which is for the read-only viewer) because the Frida
    /// injection planner walks the typed tree to pick a patch
    /// target. `None` for non-APK bundles and APKs whose manifest
    /// failed to decode.
    pub android_manifest: Option<Arc<::smali::android::binary_xml::AndroidManifest>>,
    /// Cross-reference store. Built on background threads after
    /// foreground load completes so first paint stays fast. Right-
    /// click "References / Callers" menus consult this; while a
    /// given index is `Building` the menu shows a progress chip.
    pub xrefs: xref::XrefStore,
    /// Per-artifact annotation index, loaded once at bundle open.
    /// Empty for artifacts with no annotations on disk; the whole
    /// map is empty for bundles that have never had any.
    pub annotations:
        Arc<std::collections::HashMap<glass_db::ArtifactId, annotations::AnnotationIndex>>,
    /// Staged instruction edits — keyed by (artifact, vaddr). Each
    /// entry replaces a 4-byte instruction with newly-encoded
    /// bytes. In-memory only; closing the bundle drops them.
    /// Listing renderer reads this to recolour + re-disassemble
    /// edited lines on the fly; export walks `entries()` to splice
    /// patched bytes back into the artifact.
    pub edits: edits::EditRegistry,
    /// Original parsed DEX classes, keyed by
    /// `(dex-artifact, class_jni)`. Kept on the snapshot so the
    /// smali editor has a typed value to clone before modifying;
    /// also the source the export path falls back to for unedited
    /// classes when re-emitting a DEX. Cheap shared `Arc`.
    pub smali_classes:
        Arc<std::collections::HashMap<(glass_db::ArtifactId, String), ::smali::types::SmaliClass>>,
    /// Pre-rendered Objective-C class viewer rows, keyed by
    /// `(artifact, class_name)`. Built once at load by walking
    /// `mcforge::container::read_objc_metadata` for every
    /// Mach-O artifact; the ObjC tab renderer reads from this map
    /// rather than re-parsing on every paint. Empty for bundles
    /// with no Mach-O artifacts (Android APKs, ELF dylibs).
    pub objc_classes: Arc<
        std::collections::HashMap<
            (glass_db::ArtifactId, String),
            Arc<Vec<glass_arch_arm::objc_format::ObjCRow>>,
        >,
    >,
    /// Pre-rendered Swift type viewer rows, keyed by
    /// `(artifact, mangled_name)`. Parallel to
    /// [`Self::objc_classes`] for the Swift side; populated by
    /// walking `mcforge::container::read_swift_metadata` at
    /// load time. The key uses the upstream mangled name verbatim
    /// so persistence + bundle-lookup stays stable across
    /// demangler updates.
    pub swift_types: Arc<
        std::collections::HashMap<
            (glass_db::ArtifactId, String),
            Arc<Vec<glass_arch_arm::swift_format::SwiftRow>>,
        >,
    >,
    /// Staged class-level smali edits — keyed by the same
    /// `(artifact, class_jni)` pair as `smali_classes`. In-memory
    /// only; closing the bundle drops them.
    pub smali_edits: smali_edits::SmaliEditRegistry,
    /// Source plist artifacts (Info.plist primarily). Keyed by
    /// the artifact id so the editor can fetch the source
    /// bytes + archive path it needs to render and later
    /// commit a replacement. Value is
    /// `(archive_path, original_bytes)`; the editor decides
    /// what to do with them.
    pub plist_sources: Arc<std::collections::HashMap<glass_db::ArtifactId, (String, Vec<u8>)>>,
    /// Staged plist edits. Lifecycle mirrors `smali_edits`:
    /// in-memory only, dropped on close, drained by the
    /// export path.
    pub plist_edits: plist_edits::PlistEditRegistry,
    /// Source AndroidManifest artifacts. Keyed by the manifest's
    /// ArtifactId; value is `(archive_path, original_axml_bytes)`
    /// so the editor can decode at open time and the export path
    /// can splice the edited bytes back into the right APK entry.
    /// Empty for non-APK bundles.
    pub manifest_sources: Arc<std::collections::HashMap<glass_db::ArtifactId, (String, Vec<u8>)>>,
    /// Staged manifest edits. Lifecycle mirrors `plist_edits`:
    /// in-memory only, dropped on close, drained by the export
    /// path.
    pub manifest_edits: manifest_edits::ManifestEditRegistry,
    /// Live Frida method-trace registry. Sibling of
    /// `smali_edits` — same `(artifact, class_jni)`-style
    /// keying. Populated by the dock when the user starts a
    /// trace from the smali view; closed when they stop the
    /// trace or disconnect.
    pub traces: traces::TraceRegistry,
    /// Live Frida method-hook registry. Hooks override
    /// method behaviour (return values, args, side effects)
    /// while traces just observe. Same key shape so a
    /// method can carry both at once.
    pub hooks: hooks::HookRegistry,
    /// Extra files to splice into the APK at export time —
    /// keyed by their zip-entry path
    /// (`lib/arm64-v8a/libfrida-gadget.so`, etc.). Used by the
    /// Frida gadget-injection flow to ship the gadget binary
    /// alongside the staged smali edit that loads it. Sorted
    /// (BTreeMap) for deterministic export ordering. In-memory
    /// only; closing the bundle drops them.
    pub pending_additions: std::collections::BTreeMap<String, Vec<u8>>,
}

/// Owned bytes + base address for a text section. Cheap to clone via Arc.
///
/// When the artifact is ARMv7 the loader pre-runs the upstream
/// recursive-descent disassembler against the section's symbol set
/// and stashes the result in `precomputed`. The listing renderer
/// walks that vector instead of decoding 4-byte chunks on demand —
/// Thumb is variable-width and literal pools are interleaved with
/// code, so the fixed-4-byte path used for AArch64 doesn't work.
/// AArch64 leaves `precomputed` as `None` and continues to decode on
/// demand for byte-identical legacy behavior.
#[derive(Clone)]
pub struct TextSectionBytes {
    pub base: u64,
    pub bytes: Arc<Vec<u8>>,
    pub precomputed: Option<Arc<Vec<glass_arch_arm::DecodedInsn>>>,
    /// The owning artifact's architecture. Consumers that need an
    /// ISA-specific decode/preview path (e.g. the binary-pattern
    /// palette search) read this rather than inferring it from
    /// `precomputed.is_some()` — that marker is now ambiguous because
    /// both ARMv7 and x86 populate the precomputed slot.
    pub arch: mcforge::container::Architecture,
}

/// Owned bytes + base address for a non-text section, used by the hex
/// view. We could fold this into a single SectionBytes type, but
/// keeping them separate makes the "code vs data" distinction explicit
/// at call sites that only want one or the other.
#[derive(Clone)]
pub struct DataSectionBytes {
    pub base: u64,
    pub bytes: Arc<Vec<u8>>,
    pub kind: NativeSectionKind,
}

impl DataSectionBytes {
    /// How many 16-byte rows the hex view will render.
    pub fn row_count(&self) -> usize {
        self.bytes.len().div_ceil(16)
    }

    /// Base address of the `n`-th row.
    pub fn row_addr(&self, row: usize) -> u64 {
        self.base + (row as u64) * 16
    }

    /// Row that contains `addr`, clamped to range.
    pub fn row_of(&self, addr: u64) -> usize {
        let off = addr.saturating_sub(self.base) as usize;
        (off / 16).min(self.row_count().saturating_sub(1))
    }

    /// Slice of bytes for the given row (1..=16 long).
    pub fn row_bytes(&self, row: usize) -> &[u8] {
        let start = row * 16;
        let end = (start + 16).min(self.bytes.len());
        &self.bytes[start..end]
    }
}

impl TextSectionBytes {
    /// Number of "rows" the listing should render. For AArch64 (and
    /// any section with no precomputed disassembly) this is the
    /// fixed-4-byte instruction count. For ARMv7 it's the length of
    /// the precomputed instruction vector — Thumb/ARM mixed code
    /// can't be addressed by `byte_offset / 4`.
    pub fn instruction_count(&self) -> usize {
        if let Some(p) = &self.precomputed {
            p.len()
        } else {
            self.bytes.len() / 4
        }
    }

    /// Address of the `index`-th row. AArch64: `base + index * 4`.
    /// ARMv7: the address of the `index`-th precomputed instruction
    /// (variable-width).
    pub fn addr_of(&self, index: usize) -> u64 {
        if let Some(p) = &self.precomputed {
            use mcforge::mc::InstructionInfo as _;
            p.get(index).map(|i| i.address()).unwrap_or(self.base)
        } else {
            self.base + (index as u64) * 4
        }
    }

    /// Row containing `addr`, clamped to range. ARMv7 binary-searches
    /// the precomputed vector; AArch64 uses fixed-4-byte arithmetic.
    pub fn index_of(&self, addr: u64) -> usize {
        if let Some(p) = &self.precomputed {
            use mcforge::mc::InstructionInfo as _;
            // Greatest index with address <= addr.
            let pos = p.binary_search_by(|i| i.address().cmp(&addr));
            match pos {
                Ok(i) => i,
                Err(i) => i.saturating_sub(1),
            }
            .min(p.len().saturating_sub(1))
        } else {
            let off = addr.saturating_sub(self.base) as usize;
            (off / 4).min(self.instruction_count().saturating_sub(1))
        }
    }

    /// `(address, 4-byte chunk, word)` of the `index`-th row.
    /// Returns `None` when the index is past the end OR when the
    /// row is a >4-byte instruction (which can't fit the
    /// `[u8; 4]` slot). Callers that need variable-width support
    /// should use [`Self::precomputed_at`] instead.
    pub fn word_at(&self, index: usize) -> Option<(u64, [u8; 4], u32)> {
        if let Some(p) = &self.precomputed {
            use mcforge::mc::InstructionInfo as _;
            let insn = p.get(index)?;
            let raw = insn.size() as usize;
            if raw > 4 {
                return None;
            }
            let off = (insn.address() - self.base) as usize;
            if off + raw > self.bytes.len() {
                return None;
            }
            // Pad short Thumb instructions out to 4 bytes; the high
            // bytes stay zero so consumers that interpret the word
            // as `u32::from_le_bytes` still get a meaningful value
            // for the 16-bit halfword.
            let mut chunk = [0u8; 4];
            chunk[..raw].copy_from_slice(&self.bytes[off..off + raw]);
            Some((insn.address(), chunk, u32::from_le_bytes(chunk)))
        } else {
            let off = index * 4;
            if off + 4 > self.bytes.len() {
                return None;
            }
            let chunk = &self.bytes[off..off + 4];
            let bytes = [chunk[0], chunk[1], chunk[2], chunk[3]];
            Some((self.addr_of(index), bytes, u32::from_le_bytes(bytes)))
        }
    }

    /// Precomputed instruction at `index`, if any. ARMv7 only —
    /// AArch64 returns `None` so call sites that want the typed
    /// decode fall back to their own `decode_instruction` call.
    pub fn precomputed_at(&self, index: usize) -> Option<&glass_arch_arm::DecodedInsn> {
        self.precomputed.as_ref().and_then(|p| p.get(index))
    }
}

/// Scroll a list so `target_row` sits roughly 10% down the viewport.
/// Leaves room above for the preceding symbol header / last few rows of
/// the previous function. Falls back to ~5 rows of context when the
/// viewport size isn't known yet (first paint).
pub(crate) fn scroll_into_view_with_context(state: &ListState, target_row: usize) {
    let viewport_h = state.viewport_bounds().size.height;
    let row_h = px(LISTING_ROW_HEIGHT);
    let context_rows = if viewport_h > px(0.) {
        let visible = (viewport_h / row_h) as usize;
        (visible / 10).max(3)
    } else {
        5
    };
    let top = target_row.saturating_sub(context_rows);
    state.scroll_to(ListOffset {
        item_ix: top,
        offset_in_item: px(0.),
    });
}

// ---- AndroidManifest XML viewer --------------------------------------------

/// Bytes-per-byte Shannon entropy at or above which a section is
/// flagged as "probably encrypted/packed". Compressed and encrypted
/// data both approach the 8.0 bits/byte ceiling; ordinary code and
/// data sit well below (native `.text` is typically ~6.0–6.6, strings
/// and tables lower still). 7.4 keeps false positives off normal
/// sections while catching packed/encrypted payloads.
pub const HIGH_ENTROPY_THRESHOLD: f32 = 7.4;

/// Lightweight, GPU-friendly section descriptor used by the SectionMap
/// view and (later) the SymbolTable / HexDump views.
#[derive(Clone, Debug)]
pub struct SectionInfo {
    pub name: SharedString,
    pub address: u64,
    pub size: u64,
    pub kind: NativeSectionKind,
    /// Where this range came from. Real containers usually use section
    /// headers; stripped ELFs fall back to loadable program segments.
    pub provenance: SectionProvenance,
    /// File-backed extent when the range was synthesized from a program
    /// header. The difference between `size` and `file_size` is the
    /// zero-filled memory tail.
    pub file_offset: Option<u64>,
    pub file_size: Option<u64>,
    /// Convenience: this section's percentage of the artifact's total
    /// section span. Precomputed so the renderer is O(N).
    pub fraction: f32,
    /// Shannon entropy of the section's on-disk bytes, in bits/byte
    /// (0.0–8.0). 0.0 for sections with no file content (e.g. `.bss`).
    /// Drives the encrypted-section tint in the overview bar and the
    /// warning banner in the disassembly / hex views.
    pub entropy: f32,
}

impl SectionInfo {
    /// True when this range was synthesized rather than read from a
    /// container section header.
    pub fn is_inferred(&self) -> bool {
        self.provenance.is_inferred()
    }

    /// True when this section's entropy crosses
    /// [`HIGH_ENTROPY_THRESHOLD`] — i.e. its contents look encrypted or
    /// packed and any disassembly is probably meaningless.
    pub fn likely_encrypted(&self) -> bool {
        self.entropy >= HIGH_ENTROPY_THRESHOLD
    }
}

/// Provenance of a native analysis range shown as a "section" in the UI.
///
/// ELF section headers are optional in linked binaries. When they are
/// absent, Glass synthesizes display ranges from PT_LOAD program headers
/// and recovers dynamic-linker tables through PT_DYNAMIC instead of
/// treating the artifact as empty. Keeping the provenance on the model
/// lets the UI label those ranges rather than silently presenting them
/// as real sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionProvenance {
    /// Range came from a real container section header.
    SectionHeader,
    /// Range was synthesized from an ELF PT_LOAD program header.
    ElfProgramHeader,
    /// Range was recovered from ELF `.dynamic` tags rather than a section header.
    ElfDynamic,
}

impl SectionProvenance {
    pub fn is_inferred(self) -> bool {
        !matches!(self, Self::SectionHeader)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SectionHeader => "section",
            Self::ElfProgramHeader => "segment",
            Self::ElfDynamic => "dynamic",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeSectionKind {
    Text,
    Data,
    Rodata,
    Bss,
    Debug,
    Other,
}

impl NativeSectionKind {
    pub(crate) fn from_container(k: mcforge::container::SectionKind) -> Self {
        use mcforge::container::SectionKind as K;
        match k {
            K::Text => Self::Text,
            K::Data => Self::Data,
            K::Rodata => Self::Rodata,
            K::Bss => Self::Bss,
            K::Debug => Self::Debug,
            K::Other => Self::Other,
            // Future section kinds are display-only here; bucket them
            // with Other rather than failing to load the artifact.
            _ => Self::Other,
        }
    }

    /// IDA-ish palette. Picked so adjacent sections in the strip remain
    /// distinguishable at small widths on a dark background.
    pub(crate) fn colour(self) -> u32 {
        match self {
            Self::Text => 0x4f7cff,   // blue
            Self::Data => 0x4cb964,   // green
            Self::Rodata => 0x4cc8b9, // teal
            Self::Bss => 0x6b6b75,    // grey
            Self::Debug => 0xa57ad6,  // violet
            Self::Other => 0x8a8a92,  // pale grey
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Text => "code",
            Self::Data => "data",
            Self::Rodata => "rodata",
            Self::Bss => "bss",
            Self::Debug => "debug",
            Self::Other => "other",
        }
    }
}

/// Minimal text-only tooltip view. gpui's `tooltip()` API wants an
/// `AnyView`, so we build a tiny entity that just renders its string.
pub struct TextTooltip {
    pub text: SharedString,
}

impl Render for TextTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .bg({
                // Tooltip uses a darker variant of the panel background.
                let t = theme::current();
                let p = t.shell.bg.rgba();
                gpui::Rgba {
                    r: p.r * 0.8,
                    g: p.g * 0.8,
                    b: p.b * 0.8,
                    a: 1.0,
                }
            })
            .border_1()
            .border_color(theme::current().shell.border.rgba())
            .rounded_sm()
            .text_xs()
            .text_color(theme::current().shell.text_bright.rgba())
            .font_family("Menlo")
            .child(self.text.clone())
    }
}

/// What clicking a leaf in the tree should open.
#[derive(Debug, Clone)]
pub enum LeafKind {
    /// Lifted smali for a DEX class. The string is the JNI signature —
    /// stable across DEX reshuffles, so it's also the persistence key.
    SmaliClass { class_jni: String },
    /// AArch64 linear listing over a native artifact's `__text`.
    Listing {
        artifact: glass_db::ArtifactId,
        section: String,
    },
    /// Tabulated hex view of a non-text section.
    Hex {
        artifact: glass_db::ArtifactId,
        section: String,
    },
    /// Section map (overview) for a native artifact.
    SectionMap { artifact: glass_db::ArtifactId },
    /// AndroidManifest.xml editor. Carries the artifact id of the
    /// manifest (computed by hashing the binary AXML bytes) so the
    /// editor can persist edits against the right manifest in a
    /// multi-APK bundle.
    Manifest { artifact: glass_db::ArtifactId },
    /// iOS plist editor (Info.plist or a framework's plist).
    /// Carries the artifact id so the editor can persist
    /// edits against the right plist in a bundle with several.
    Plist { artifact: glass_db::ArtifactId },
    /// Control-flow graph for the function whose entry is `entry_addr`.
    Cfg {
        artifact: glass_db::ArtifactId,
        entry_addr: u64,
    },
    /// DEX method call graph rooted on a specific method.
    DexCallGraph {
        class_jni: String,
        method_decl: String,
    },
    /// Objective-C class lifted from a Mach-O artifact's
    /// `__objc_classlist`. The `class_name` is the bare class
    /// name as `ObjCMetadata` reports it (e.g. `"NSString"`).
    /// Same role as `SmaliClass`'s `class_jni`: a stable
    /// persistence key paired with the originating artifact.
    ObjCClass {
        artifact: glass_db::ArtifactId,
        class_name: String,
    },
    /// Swift nominal type lifted from a Mach-O artifact's
    /// `__swift5_types`. `mangled_name` is the upstream raw name;
    /// stable persistence + bundle-lookup key, paralleling
    /// `ObjCClass.class_name`.
    SwiftType {
        artifact: glass_db::ArtifactId,
        mangled_name: String,
    },
}

impl LoadedBundle {
    /// True when this artifact's native ranges were synthesized from ELF
    /// program headers because no section table was available.
    pub fn uses_segment_fallback(&self, artifact: &glass_db::ArtifactId) -> bool {
        self.native_sections
            .get(artifact)
            .map(|sections| sections.iter().any(SectionInfo::is_inferred))
            .unwrap_or(false)
    }

    /// The smali class to render for `(artifact, class_jni)` —
    /// returns the staged edit if any, otherwise the original
    /// parsed class. `None` if the artifact / jni pair isn't a
    /// DEX class known to this bundle.
    ///
    /// Both branches return `&SmaliClass` from differently-owned
    /// containers, so we return a reference into whichever map
    /// has it.
    pub fn smali_class_for(
        &self,
        artifact: &glass_db::ArtifactId,
        class_jni: &str,
    ) -> Option<&::smali::types::SmaliClass> {
        if let Some(edit) = self.smali_edits.get(artifact, class_jni) {
            return Some(&edit.modified);
        }
        let key = (artifact.clone(), class_jni.to_string());
        self.smali_classes.get(&key)
    }

    /// Resolve a method navigation target — `class_jni->name(sig)ret`
    /// — to `(leaf, line_no)` in the *current* class body
    /// (staged when there's an edit, else original). The static
    /// `method_lines` index is built once at load and lines drift
    /// after edits; this re-scans the live body so inbound
    /// navigation lands on the right row even when the user has
    /// added / removed / moved methods.
    ///
    /// Falls back to the static `method_lines` entry when no
    /// staged edit applies — same behaviour as before for
    /// untouched classes, no extra cost on the hot path.
    pub fn resolve_method_line(&self, method_key: &str) -> Option<(LeafId, usize)> {
        // Parse the class JNI out of the method key.
        let (class_jni, method_decl) = method_key.split_once("->")?;
        // Find the leaf via the static map first — gives us the
        // LeafId regardless of edits, and shortcuts to the fast
        // path when the class is untouched.
        let static_hit = self.method_lines.get(method_key).copied();
        let staged_text = {
            // Walk smali_edits looking for a staged version of
            // this class. `smali_edits` is keyed on
            // (artifact, class_jni); we just need *any* match
            // since a JNI is globally unique within a bundle.
            self.smali_edits.entries().iter().find_map(|edit| {
                if edit.key.class_jni == class_jni {
                    Some(edit.modified.to_smali())
                } else {
                    None
                }
            })
        };
        let Some(text) = staged_text else {
            return static_hit;
        };
        // Re-scan the staged text for the .method declaration.
        for (line_no, raw) in text.lines().enumerate() {
            let trimmed = raw.trim_start();
            let Some(after) = trimmed.strip_prefix(".method ") else {
                continue;
            };
            let Some(decl) = after.split_whitespace().last() else {
                continue;
            };
            if decl == method_decl {
                let leaf = static_hit.map(|(l, _)| l).or_else(|| {
                    self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                        LeafKind::SmaliClass { class_jni: this } if this == class_jni => {
                            Some(LeafId(i))
                        }
                        _ => None,
                    })
                })?;
                return Some((leaf, line_no));
            }
        }
        // Method no longer exists in the staged class — fall back
        // to the static entry so a stale link at least lands in
        // the right *class*. Caller can decide what to do with a
        // missing method.
        static_hit
    }

    /// Find the leaf that backs a given persisted tab state. Returns
    /// `None` if the bundle no longer contains it (e.g. a class
    /// disappeared between sessions).
    pub fn resolve(&self, state: &glass_db::TabState) -> Option<LeafId> {
        use glass_db::TabState as TS;
        match state {
            TS::SmaliClass { class_jni, .. } => {
                self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                    LeafKind::SmaliClass { class_jni: this } if this == class_jni => {
                        Some(LeafId(i))
                    }
                    _ => None,
                })
            }
            TS::Listing {
                artifact, section, ..
            } => self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                LeafKind::Listing {
                    artifact: a,
                    section: s,
                } if a == artifact && s == section => Some(LeafId(i)),
                _ => None,
            }),
            TS::Hex {
                artifact, section, ..
            } => self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                LeafKind::Hex {
                    artifact: a,
                    section: s,
                } if a == artifact && s == section => Some(LeafId(i)),
                _ => None,
            }),
            TS::SectionMap { artifact } => {
                self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                    LeafKind::SectionMap { artifact: a } if a == artifact => Some(LeafId(i)),
                    _ => None,
                })
            }
            TS::Manifest => self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                // Legacy variant — promote to the first manifest
                // leaf the bundle exposes.
                LeafKind::Manifest { .. } => Some(LeafId(i)),
                _ => None,
            }),
            TS::ManifestEditor { artifact, .. } => {
                self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                    LeafKind::Manifest { artifact: a } if a == artifact => Some(LeafId(i)),
                    _ => None,
                })
            }
            TS::PlistEditor { artifact, .. } => {
                self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                    LeafKind::Plist { artifact: a } if a == artifact => Some(LeafId(i)),
                    _ => None,
                })
            }
            TS::ObjCClass {
                artifact,
                class_name,
                ..
            } => self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                LeafKind::ObjCClass {
                    artifact: a,
                    class_name: n,
                } if a == artifact && n == class_name => Some(LeafId(i)),
                _ => None,
            }),
            TS::SwiftType {
                artifact,
                mangled_name,
                ..
            } => self.kinds.iter().enumerate().find_map(|(i, k)| match k {
                LeafKind::SwiftType {
                    artifact: a,
                    mangled_name: n,
                } if a == artifact && n == mangled_name => Some(LeafId(i)),
                _ => None,
            }),
            _ => None,
        }
    }

    /// Find which section of a native artifact contains `addr`. Only
    /// returns sections we can disassemble (`Text` kind today).
    /// Resolve a `(artifact, section)` key into a `DataSectionBytes`
    /// view usable by the hex renderer. Falls through `data_sections`
    /// first (the common case — non-text sections live there); for
    /// text sections we synthesise a fresh `DataSectionBytes` over
    /// the text bytes so the user can hex-view (and hex-edit) code
    /// without our having to duplicate the bytes. The `Arc<Vec<u8>>`
    /// clone is cheap.
    pub fn hex_view_section(
        &self,
        artifact: &glass_db::ArtifactId,
        section: &str,
    ) -> Option<DataSectionBytes> {
        let key = (artifact.clone(), section.to_string());
        if let Some(d) = self.data_sections.get(&key) {
            return Some(d.clone());
        }
        let t = self.text_sections.get(&key)?;
        Some(DataSectionBytes {
            base: t.base,
            bytes: t.bytes.clone(),
            kind: NativeSectionKind::Text,
        })
    }

    /// Read the 4 bytes at `addr` in a text section of `artifact`,
    /// honouring any staged edit at that address. Returns None if
    /// the address doesn't fall inside a known text section or is
    /// too close to the section's end to hold a full instruction.
    pub fn bytes_at(&self, artifact: &glass_db::ArtifactId, addr: u64) -> Option<[u8; 4]> {
        if let Some(edit) = self.edits.get(artifact, addr) {
            let n = edit.new_bytes.len().min(4);
            let mut out = [0u8; 4];
            out[..n].copy_from_slice(&edit.new_bytes[..n]);
            return Some(out);
        }
        let section_name = self.text_section_for_addr(artifact, addr)?;
        let key = (artifact.clone(), section_name.to_string());
        let section = self.text_sections.get(&key)?;
        let off = addr.checked_sub(section.base)? as usize;
        if off + 4 > section.bytes.len() {
            return None;
        }
        let bytes: &[u8] = section.bytes.as_ref();
        Some([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    }

    /// Read the byte at `addr` in any data section of `artifact`,
    /// honouring any staged edit at that address. Returns None if
    /// `addr` doesn't fall inside a known data section.
    pub fn data_byte_at(&self, artifact: &glass_db::ArtifactId, addr: u64) -> Option<u8> {
        if let Some(edit) = self.edits.covering(artifact, addr) {
            let off = (addr - edit.vaddr) as usize;
            return edit.new_bytes.get(off).copied();
        }
        let section_name = self.data_section_for_addr(artifact, addr)?;
        let key = (artifact.clone(), section_name.to_string());
        let section = self.data_sections.get(&key)?;
        let off = addr.checked_sub(section.base)? as usize;
        section.bytes.as_ref().get(off).copied()
    }

    pub fn text_section_for_addr(
        &self,
        artifact: &glass_db::ArtifactId,
        addr: u64,
    ) -> Option<&str> {
        let sections = self.native_sections.get(artifact)?;
        for sec in sections {
            if sec.kind == NativeSectionKind::Text
                && addr >= sec.address
                && addr < sec.address.saturating_add(sec.size)
            {
                return Some(sec.name.as_ref());
            }
        }
        None
    }

    /// ARMv7-only: look up the precomputed `DecodedInsn` whose
    /// `address()` equals `addr` in any text section of `artifact`.
    /// Returns `None` for AArch64 sections (no precomputed
    /// vector) or when no instruction starts at exactly `addr`
    /// — mid-instruction addresses don't match.
    ///
    /// Used by the disasm editor to discover the *width* of the
    /// existing instruction so it can classify a same-size /
    /// shrink / grow edit, and to inspect adjacent rows for the
    /// nop-absorption case.
    pub fn precomputed_insn_at(
        &self,
        artifact: &glass_db::ArtifactId,
        addr: u64,
    ) -> Option<&glass_arch_arm::DecodedInsn> {
        use mcforge::mc::InstructionInfo;
        let section_name = self.text_section_for_addr(artifact, addr)?;
        let key = (artifact.clone(), section_name.to_string());
        let section = self.text_sections.get(&key)?;
        let p = section.precomputed.as_ref()?;
        let pos = p.binary_search_by(|i| i.address().cmp(&addr)).ok()?;
        p.get(pos)
    }

    /// True when the text section containing `addr` is the
    /// ARMv7 (precomputed) flavour. Used by the editor to pick
    /// which encoder dispatch path to take.
    pub fn is_armv7_text(&self, artifact: &glass_db::ArtifactId, addr: u64) -> bool {
        let Some(section_name) = self.text_section_for_addr(artifact, addr) else {
            return false;
        };
        let key = (artifact.clone(), section_name.to_string());
        self.text_sections
            .get(&key)
            .map(|s| s.precomputed.is_some())
            .unwrap_or(false)
    }

    /// True when there is a staged edit that *absorbed* the row at
    /// `addr` — i.e. some edit at `vaddr < addr` consumed a
    /// trailing slot covering this address. The listing renderer
    /// uses this to hide the row at `addr` (its bytes are now
    /// owned by the predecessor edit's `new_bytes`).
    pub fn is_absorbed_row(&self, artifact: &glass_db::ArtifactId, addr: u64) -> bool {
        for edit in self.edits.entries() {
            if &edit.artifact != artifact {
                continue;
            }
            if edit.absorbed_following == 0 {
                continue;
            }
            let absorbed_start = edit.vaddr.saturating_add(edit.original_bytes.len() as u64);
            let absorbed_end = absorbed_start.saturating_add(edit.absorbed_following as u64);
            if addr >= absorbed_start && addr < absorbed_end {
                return true;
            }
        }
        false
    }

    /// Mirror of `text_section_for_addr` for non-text sections that we
    /// could open in the hex view. BSS is excluded (no on-disk bytes).
    pub fn data_section_for_addr(
        &self,
        artifact: &glass_db::ArtifactId,
        addr: u64,
    ) -> Option<&str> {
        let sections = self.native_sections.get(artifact)?;
        for sec in sections {
            if sec.kind != NativeSectionKind::Text
                && sec.kind != NativeSectionKind::Bss
                && addr >= sec.address
                && addr < sec.address.saturating_add(sec.size)
            {
                return Some(sec.name.as_ref());
            }
        }
        None
    }
}

/// Tree of groups + leaves. Groups can nest arbitrarily (package hierarchy);
/// leaves are the clickable items that have a body.
#[derive(Debug)]
pub struct Tree {
    pub roots: Vec<Node>,
}

#[derive(Debug)]
pub enum Node {
    Group {
        label: SharedString,
        children: Vec<Node>,
    },
    Leaf {
        label: SharedString,
        leaf_id: LeafId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeafId(pub usize);

// ---- visible row flattening -------------------------------------------------

#[derive(Clone)]
pub(crate) enum RowKind {
    Group {
        path: Vec<usize>,
        expanded: bool,
        label: SharedString,
    },
    Leaf {
        leaf_id: LeafId,
        label: SharedString,
    },
}

#[derive(Clone)]
pub(crate) struct VisibleRow {
    pub(crate) depth: usize,
    pub(crate) kind: RowKind,
}

pub(crate) fn flatten(tree: &Tree, expanded: &Expanded) -> Vec<VisibleRow> {
    let mut out = Vec::new();
    for (idx, node) in tree.roots.iter().enumerate() {
        walk(node, &mut vec![idx], 0, expanded, &mut out);
    }
    out
}

fn walk(
    node: &Node,
    path: &mut Vec<usize>,
    depth: usize,
    expanded: &Expanded,
    out: &mut Vec<VisibleRow>,
) {
    match node {
        Node::Group { label, children } => {
            let is_open = expanded.contains(path);
            out.push(VisibleRow {
                depth,
                kind: RowKind::Group {
                    path: path.clone(),
                    expanded: is_open,
                    label: label.clone(),
                },
            });
            if is_open {
                for (i, child) in children.iter().enumerate() {
                    path.push(i);
                    walk(child, path, depth + 1, expanded, out);
                    path.pop();
                }
            }
        }
        Node::Leaf { label, leaf_id } => {
            out.push(VisibleRow {
                depth,
                kind: RowKind::Leaf {
                    leaf_id: *leaf_id,
                    label: label.clone(),
                },
            });
        }
    }
}

#[derive(Default, Clone)]
pub(crate) struct Expanded {
    /// Set of node paths that are expanded.
    pub(crate) open: std::collections::HashSet<Vec<usize>>,
}

impl Expanded {
    pub(crate) fn contains(&self, path: &[usize]) -> bool {
        self.open.contains(path)
    }
    pub(crate) fn toggle(&mut self, path: &[usize]) {
        if !self.open.remove(path) {
            self.open.insert(path.to_vec());
        }
    }
}

// ---- view -------------------------------------------------------------------

/// Runtime tab. Mirrors `glass_db::TabState` but holds the live `ListState`
/// for scrolling — that's why it can't itself be serialized.
///
/// Per-tab scroll memory is automatic: each tab owns its own `ListState`,
/// preserving position across tab switches.
/// Process-unique identifier for a tab. Used by background workers
/// (the listing-row builder, etc.) so they can install their results
/// into the tab that requested them — even when two tabs share the
/// same `TabKind` (e.g. two Listing tabs on the same section opened
/// via "Follow in new tab").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TabId(u64);

impl TabId {
    pub(crate) fn next() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

pub(crate) struct Tab {
    /// Unique id minted at construction. Stable across kind/state
    /// mutations but **not** persisted — restored tabs get fresh ids.
    pub(crate) id: TabId,
    /// What this tab represents. Stable across reloads.
    pub(crate) kind: TabKind,
    /// Scroll state for the right pane when this tab is active.
    pub(crate) scroll: ListState,
    /// SmaliClass: cached line split of the body.
    /// Listing: unused (see `listing_paged`).
    pub(crate) lines: Option<Arc<Vec<SharedString>>>,
    /// Listing: paged row cache. `None` until the tab's
    /// background prepass lands; once built, the `PagedListing`
    /// is held for the tab's lifetime but its page LRU evicts
    /// under memory pressure — see `paged_listing`.
    pub(crate) listing_paged: Option<Arc<paged_listing::PagedListing>>,
    /// Listing: `true` while the background prepass is running.
    /// Prevents `ensure_active_tab_lines` from kicking off
    /// duplicate builds on successive render frames. Cleared
    /// when the result is installed into `listing_paged`.
    pub(crate) listing_build_in_flight: bool,
    /// Horizontal scroll offset for the right-pane body.
    pub(crate) h_offset: Pixels,
    /// One-shot scroll target consumed on the next active-tab paint.
    pub(crate) pending_scroll_addr: Option<u64>,
    /// Smali deep-link target — the line index to scroll to once the
    /// tab's smali body is materialised.
    pub(crate) pending_smali_scroll_line: Option<usize>,
    /// Preserved scroll offset captured just before a re-render
    /// that invalidates `tab.lines` (e.g. staging a smali edit).
    /// Consumed by `ensure_active_tab_lines` after the new line
    /// cache is built — restores the exact viewport position so
    /// the user doesn't get yanked back to the top.
    pub(crate) pending_scroll_restore: Option<gpui::ListOffset>,
    /// Index of the currently-selected row in this tab's row list.
    pub(crate) selected_row: Option<usize>,
    /// Hex view: the absolute address of the byte under the user's
    /// cursor, when one is selected.
    pub(crate) selected_byte_addr: Option<u64>,
    /// Hex view: paged row cache. `None` until the tab is first
    /// activated; once built, the `PagedHex` is held for the
    /// tab's lifetime but its internal page cache evicts under
    /// LRU pressure — see `paged_hex` for the policy.
    pub(crate) hex_paged: Option<Arc<paged_hex::PagedHex>>,
    /// CFG view state. `Some` only for tabs with `TabKind::Cfg`.
    pub(crate) cfg: Option<CfgViewState>,
    /// DEX call-graph view state.
    pub(crate) dex_callgraph: Option<DexCallGraphState>,
    /// Script-editor state. `Some` only for tabs with
    /// `TabKind::ScriptEditor`.
    pub(crate) code_editor: Option<code_editor::CodeEditor>,
}

/// Per-tab state for a CFG view. Holds the camera (pan + zoom in
/// world units), the lazily-computed `FunctionCfg` for the tab's
/// entry address, and bookkeeping for pan-drag interaction.
#[derive(Clone)]
pub(crate) struct CfgViewState {
    pub(crate) camera: graph::GraphCamera,
    pub(crate) cfg: Option<Arc<glass_arch_arm::FunctionCfg>>,
}

impl CfgViewState {
    pub(crate) fn new(pan_x: f32, pan_y: f32, zoom: f32) -> Self {
        Self {
            camera: graph::GraphCamera::new(pan_x, pan_y, zoom),
            cfg: None,
        }
    }

    pub(crate) fn pan_x(&self) -> f32 {
        self.camera.pan_x
    }
    pub(crate) fn pan_y(&self) -> f32 {
        self.camera.pan_y
    }
    pub(crate) fn zoom(&self) -> f32 {
        self.camera.zoom
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TabKind {
    Listing {
        artifact: glass_db::ArtifactId,
        section: String,
    },
    Hex {
        artifact: glass_db::ArtifactId,
        section: String,
    },
    SectionMap {
        artifact: glass_db::ArtifactId,
    },
    /// Editable AndroidManifest.xml. Backed by `CodeEditor` over
    /// a decoded XML representation of the binary AXML;
    /// edits stage into the bundle's `manifest_edits` registry
    /// for the export path.
    ManifestEditor {
        artifact: glass_db::ArtifactId,
    },
    /// Editable Info.plist (or any other plist found in the
    /// bundle). Backed by `CodeEditor` over an XML
    /// representation of the plist; edits stage into the
    /// bundle's `plist_edits` registry for the export path.
    PlistEditor {
        artifact: glass_db::ArtifactId,
    },
    Cfg {
        artifact: glass_db::ArtifactId,
        entry_addr: u64,
    },
    DexCallGraph {
        class_jni: String,
        method_decl: String,
    },
    ObjCClass {
        artifact: glass_db::ArtifactId,
        class_name: String,
    },
    SwiftType {
        artifact: glass_db::ArtifactId,
        mangled_name: String,
    },
    /// Frida-script editor. Backed by `Tab::code_editor` (rope-
    /// backed buffer + virtualized renderer). Ephemeral — not
    /// round-tripped through glass-db; reopening a bundle drops
    /// any open script editors.
    ScriptEditor {
        /// Script name (with no `.js` suffix). Matches the row
        /// in `scripts_panel`.
        name: String,
    },
    /// Smali class editor. Same widget as `ScriptEditor` but
    /// scoped to a DEX class — auto-stages buffer changes via
    /// the smali parser into the bundle's `smali_edits` so the
    /// export-patched flow picks them up. Persisted as a
    /// `TabState::SmaliClass` (the schema predates the editor);
    /// the restore path looks up the artifact and rehydrates
    /// into this kind.
    SmaliEditor {
        artifact: glass_db::ArtifactId,
        class_jni: String,
    },
    /// Address-ordered treemap of an artifact's functions.
    /// Singleton (one tab at a time across the whole shell);
    /// auto-picks the largest native artifact for v0.
    CoverageMap,
}

impl TabKind {
    /// Persistable form — round-trips through `glass-db`. Returns
    /// `None` for ephemeral kinds (`ScriptEditor`) that
    /// intentionally don't survive a reopen.
    pub(crate) fn to_state(&self) -> Option<glass_db::TabState> {
        Some(match self {
            TabKind::Listing { artifact, section } => glass_db::TabState::Listing {
                artifact: artifact.clone(),
                section: section.clone(),
                scroll_top: 0,
            },
            TabKind::Hex { artifact, section } => glass_db::TabState::Hex {
                artifact: artifact.clone(),
                section: section.clone(),
                scroll_top: 0,
            },
            TabKind::SectionMap { artifact } => glass_db::TabState::SectionMap {
                artifact: artifact.clone(),
            },
            TabKind::ManifestEditor { artifact } => glass_db::TabState::ManifestEditor {
                artifact: artifact.clone(),
                scroll_line: 0,
            },
            TabKind::PlistEditor { artifact } => glass_db::TabState::PlistEditor {
                artifact: artifact.clone(),
                scroll_line: 0,
            },
            TabKind::Cfg {
                artifact,
                entry_addr,
            } => glass_db::TabState::Cfg {
                artifact: artifact.clone(),
                entry_addr: *entry_addr,
                // Camera is owned by the Tab's CfgViewState (set at
                // resolve time); 0/0/1 is the open-fresh default.
                pan_x: 0.,
                pan_y: 0.,
                zoom: 1.,
            },
            TabKind::DexCallGraph {
                class_jni,
                method_decl,
            } => glass_db::TabState::DexCallGraph {
                class_jni: class_jni.clone(),
                method_decl: method_decl.clone(),
                pan_x: 0.,
                pan_y: 0.,
                zoom: 1.,
            },
            TabKind::ObjCClass {
                artifact,
                class_name,
            } => glass_db::TabState::ObjCClass {
                artifact: artifact.clone(),
                class_name: class_name.clone(),
                scroll_line: 0,
            },
            TabKind::SwiftType {
                artifact,
                mangled_name,
            } => glass_db::TabState::SwiftType {
                artifact: artifact.clone(),
                mangled_name: mangled_name.clone(),
                scroll_line: 0,
            },
            // ScriptEditor is ephemeral — doesn't round-trip.
            TabKind::ScriptEditor { .. } => return None,
            // CoverageMap persists; the real camera values
            // are written by `save_state` which has access to
            // `Shell::coverage_camera`. This default fires
            // when `to_state` is called outside that path
            // (e.g. from `resolve_tab_state` migrations).
            TabKind::CoverageMap => glass_db::TabState::CoverageMap {
                pan_x: 0.,
                pan_y: 0.,
                zoom: 1.,
            },
            // SmaliEditor persists as a `SmaliClass` TabState so
            // the schema (which predates the editor) stays
            // compatible. Restored on reopen, the
            // `migrate_smali_class_tabs_to_editor` pass swaps
            // these back into `SmaliEditor` tabs.
            TabKind::SmaliEditor { class_jni, .. } => glass_db::TabState::SmaliClass {
                class_jni: class_jni.clone(),
                scroll_line: 0,
            },
        })
    }

    /// Tab-kind for a tree leaf. Smali classes are special:
    /// they need the owning artifact (which `LeafKind` doesn't
    /// carry), so this function returns `None` for them and the
    /// caller routes to `open_smali_editor_for_class` instead.
    /// See `Shell::open_leaf` for the dispatch.
    pub(crate) fn from_kind(kind: &LeafKind) -> Option<Self> {
        Some(match kind {
            LeafKind::SmaliClass { .. } => return None,
            LeafKind::Listing { artifact, section } => TabKind::Listing {
                artifact: artifact.clone(),
                section: section.clone(),
            },
            LeafKind::Hex { artifact, section } => TabKind::Hex {
                artifact: artifact.clone(),
                section: section.clone(),
            },
            LeafKind::SectionMap { artifact } => TabKind::SectionMap {
                artifact: artifact.clone(),
            },
            LeafKind::Manifest { artifact } => TabKind::ManifestEditor {
                artifact: artifact.clone(),
            },
            LeafKind::Plist { artifact } => TabKind::PlistEditor {
                artifact: artifact.clone(),
            },
            LeafKind::Cfg {
                artifact,
                entry_addr,
            } => TabKind::Cfg {
                artifact: artifact.clone(),
                entry_addr: *entry_addr,
            },
            LeafKind::DexCallGraph {
                class_jni,
                method_decl,
            } => TabKind::DexCallGraph {
                class_jni: class_jni.clone(),
                method_decl: method_decl.clone(),
            },
            LeafKind::ObjCClass {
                artifact,
                class_name,
            } => TabKind::ObjCClass {
                artifact: artifact.clone(),
                class_name: class_name.clone(),
            },
            LeafKind::SwiftType {
                artifact,
                mangled_name,
            } => TabKind::SwiftType {
                artifact: artifact.clone(),
                mangled_name: mangled_name.clone(),
            },
        })
    }
}

impl Tab {
    pub(crate) fn new(kind: TabKind) -> Self {
        let cfg = matches!(kind, TabKind::Cfg { .. }).then(|| CfgViewState::new(0., 0., 1.));
        let dex_callgraph = matches!(kind, TabKind::DexCallGraph { .. })
            .then(|| DexCallGraphState::new(0., 0., 1.));
        Self {
            id: TabId::next(),
            kind,
            pending_scroll_addr: None,
            pending_smali_scroll_line: None,
            pending_scroll_restore: None,
            scroll: ListState::new(0, ListAlignment::Top, px(2000.)),
            lines: None,
            listing_paged: None,
            listing_build_in_flight: false,
            h_offset: px(0.),
            selected_row: None,
            selected_byte_addr: None,
            hex_paged: None,
            cfg,
            dex_callgraph,
            code_editor: None,
        }
    }

    /// Constructor that seeds the camera from persisted state. Used
    /// by the restore path so reopening a CFG tab puts the viewport
    /// back where the user left it.
    pub(crate) fn new_cfg_with_camera(
        artifact: glass_db::ArtifactId,
        entry_addr: u64,
        pan_x: f32,
        pan_y: f32,
        zoom: f32,
    ) -> Self {
        let mut tab = Self::new(TabKind::Cfg {
            artifact,
            entry_addr,
        });
        tab.cfg = Some(CfgViewState::new(pan_x, pan_y, zoom));
        tab
    }

    pub(crate) fn new_dex_callgraph_with_camera(
        class_jni: String,
        method_decl: String,
        pan_x: f32,
        pan_y: f32,
        zoom: f32,
    ) -> Self {
        let mut tab = Self::new(TabKind::DexCallGraph {
            class_jni,
            method_decl,
        });
        tab.dex_callgraph = Some(DexCallGraphState::new(pan_x, pan_y, zoom));
        tab
    }
}
