use gpui::{Bounds, Pixels, Point, SharedString};

use crate::LoadedBundle;

/// World-space layout — laid out once at tab open. Camera
/// transforms each tile to screen coords per frame.
///
/// World units are arbitrary; we lay tiles out in a 1000-wide
/// rect with height chosen by the strip-treemap. Camera zoom
/// converts world units to screen pixels.
#[derive(Clone, Debug)]
pub struct WorldTile {
    pub artifact: glass_db::ArtifactId,
    pub section: String,
    pub symbol_addr: u64,
    pub display_name: SharedString,
    pub wx: f32,
    pub wy: f32,
    pub ww: f32,
    pub wh: f32,
}

/// Pan + zoom state for the coverage view.
///
/// World → screen transform, with the world origin pinned to
/// the viewport centre at pan=(0,0). Pixels per world unit at
/// zoom=1 is `BASE_PX_PER_WORLD`; the user's zoom multiplies
/// that.
#[derive(Clone, Debug)]
pub struct CoverageCamera {
    pub pan_x: f32,
    pub pan_y: f32,
    pub zoom: f32,
    pub viewport_bounds: Bounds<Pixels>,
    /// `Some(start_pos, start_pan_x, start_pan_y)` mid-drag.
    pub drag_start: Option<(Point<Pixels>, f32, f32)>,
    /// True once we've seen a non-zero viewport; first frame
    /// computes a fit-to-view zoom + pan and flips this on.
    pub initialised: bool,
}

impl Default for CoverageCamera {
    fn default() -> Self {
        Self {
            pan_x: 0.,
            pan_y: 0.,
            zoom: 1.,
            viewport_bounds: Bounds::default(),
            drag_start: None,
            initialised: false,
        }
    }
}

/// Pixels per world unit at zoom = 1. World rectangles are
/// laid out at "natural" size in world units; this constant
/// turns that into a sensible-looking default screen size.
/// 1.0 ⇒ 1 world unit = 1 screen pixel; works because we lay
/// out a mosaic at a target world width of around 1000 and a
/// typical viewport is 600-1600 px wide.
const BASE_PX_PER_WORLD: f32 = 1.0;
const MIN_ZOOM: f32 = 0.05;
const MAX_ZOOM: f32 = 30.0;
/// Per-event multiplicative zoom factor. Was 1.1 — a single
/// wheel notch felt twice as fast as the rest of the GUI. The
/// CFG view uses the same constant; this one is local because
/// the coverage mosaic spans a much wider zoom range (whole
/// app → single function) and benefits from finer-grained
/// steps. sqrt(1.1) ≈ 1.0488 → two notches now give back the
/// old single-notch step.
const ZOOM_STEP: f32 = 1.0488;

impl CoverageCamera {
    /// World → screen pixels-per-world-unit at the current zoom.
    pub fn unit(&self) -> f32 {
        BASE_PX_PER_WORLD * self.zoom
    }

    pub fn pan_by(&mut self, dx_px: f32, dy_px: f32) {
        let unit = self.unit();
        if unit <= 0. {
            return;
        }
        self.pan_x -= dx_px / unit;
        self.pan_y -= dy_px / unit;
    }

    pub fn zoom_by(&mut self, anchor: Point<Pixels>, delta: f32) {
        let factor = if delta > 0. {
            ZOOM_STEP
        } else if delta < 0. {
            1. / ZOOM_STEP
        } else {
            return;
        };
        let old_zoom = self.zoom;
        let new_zoom = (old_zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (new_zoom - old_zoom).abs() < f32::EPSILON {
            return;
        }
        let bounds = self.viewport_bounds;
        let centre_x = bounds.origin.x.as_f32() + bounds.size.width.as_f32() / 2.;
        let centre_y = bounds.origin.y.as_f32() + bounds.size.height.as_f32() / 2.;
        let old_unit = BASE_PX_PER_WORLD * old_zoom;
        let new_unit = BASE_PX_PER_WORLD * new_zoom;
        let ax = anchor.x.as_f32();
        let ay = anchor.y.as_f32();
        // World point under the cursor stays under the cursor
        // post-zoom: zoom anchored at the cursor.
        let world_x = self.pan_x + (ax - centre_x) / old_unit;
        let world_y = self.pan_y + (ay - centre_y) / old_unit;
        self.zoom = new_zoom;
        self.pan_x = world_x - (ax - centre_x) / new_unit;
        self.pan_y = world_y - (ay - centre_y) / new_unit;
    }

    pub fn drag_start(&mut self, pos: Point<Pixels>) {
        self.drag_start = Some((pos, self.pan_x, self.pan_y));
    }

    pub fn drag_move(&mut self, pos: Point<Pixels>) {
        let Some((start_pos, start_pan_x, start_pan_y)) = self.drag_start else {
            return;
        };
        let unit = self.unit();
        if unit <= 0. {
            return;
        }
        let dx = (pos.x - start_pos.x).as_f32() / unit;
        let dy = (pos.y - start_pos.y).as_f32() / unit;
        self.pan_x = start_pan_x - dx;
        self.pan_y = start_pan_y - dy;
    }

    pub fn drag_end(&mut self) {
        self.drag_start = None;
    }

    /// Fit a `world_w × world_h` rect (origin at world (0,0))
    /// into the current viewport with a small margin. Called
    /// once on first paint after we have real bounds.
    pub fn fit_to(&mut self, world_w: f32, world_h: f32) {
        let bounds = self.viewport_bounds;
        let vw = bounds.size.width.as_f32();
        let vh = bounds.size.height.as_f32();
        if vw <= 0. || vh <= 0. || world_w <= 0. || world_h <= 0. {
            return;
        }
        let margin = 0.95;
        let zoom_x = vw * margin / (world_w * BASE_PX_PER_WORLD);
        let zoom_y = vh * margin / (world_h * BASE_PX_PER_WORLD);
        self.zoom = zoom_x.min(zoom_y).clamp(MIN_ZOOM, MAX_ZOOM);
        // Centre the world rect on the viewport: world centre
        // sits at pan = (world_w/2, world_h/2).
        self.pan_x = world_w / 2.;
        self.pan_y = world_h / 2.;
        self.initialised = true;
    }
}

/// Layout result: world tiles + the world bounding box. The
/// camera uses the bounding box for "fit to view".
#[derive(Clone, Debug)]
pub struct MosaicLayout {
    /// Function tiles for native islands. DEX islands don't
    /// appear here — their content lives in `dex_content`.
    /// Ordered by island (parallel to `native_tile_ranges`) so
    /// the renderer can fetch one island's tiles by slice
    /// without scanning.
    pub tiles: Vec<WorldTile>,
    pub islands: Vec<Island>,
    /// Per-island DEX content. Parallel to `islands` — index N
    /// here corresponds to island N. `None` for native
    /// islands. Defaults populated for all entries so callers
    /// can index without checking length.
    pub dex_content: Vec<Option<DexContent>>,
    /// Per-island slice of `tiles` for native islands. Index N
    /// here matches island N: `Some((start, end))` for native
    /// islands, `None` for DEX. The renderer iterates this per-
    /// island so it can apply a level-of-detail cull *before*
    /// emitting any per-tile `div`. Without it, large libraries
    /// emit 100k+ quads per frame just to render symbols that
    /// project to sub-pixel size.
    pub native_tile_ranges: Vec<Option<(u32, u32)>>,
    pub world_w: f32,
    pub world_h: f32,
    /// The ABI we chose to render for the native islands.
    /// `None` when the bundle has no native code.
    pub chosen_abi: Option<IslandKind>,
    /// Number of native artifacts in the bundle whose ABI we
    /// *didn't* pick. Shown in the header so the user knows
    /// the view is filtered. Does not count DEX artifacts.
    pub hidden_artifact_count: usize,
}

/// One island in the global view — one per native artifact
/// (flat function tiles) or one per DEX artifact (packages
/// containing classes). Contains the artifact's label and its
/// bounding rect in world space.
#[derive(Clone, Debug)]
#[allow(dead_code)] // `artifact` will drive click-to-zoom-into-island
pub struct Island {
    pub artifact: glass_db::ArtifactId,
    pub label: SharedString,
    pub kind: IslandKind,
    pub wx: f32,
    pub wy: f32,
    pub ww: f32,
    pub wh: f32,
    /// Header strip height in world units (scales with the
    /// camera). The header carries the island label and a
    /// kind-derived background tint (native = neutral grey,
    /// DEX = muted purple).
    pub header_h: f32,
}

/// A package rectangle inside a DEX island. Contains class
/// rectangles nested inside it. The package's `wx/wy/ww/wh`
/// are absolute in world space — the renderer doesn't have to
/// chase offsets up the tree.
#[derive(Clone, Debug)]
pub struct PackageRect {
    /// Dotted package name, e.g. `com.example.foo`. Empty
    /// string for classes at the default package.
    pub name: SharedString,
    pub wx: f32,
    pub wy: f32,
    pub ww: f32,
    pub wh: f32,
    pub classes: Vec<ClassRect>,
}

/// A class rectangle inside a package. World coordinates are
/// absolute (same convention as `PackageRect`).
#[derive(Clone, Debug)]
pub struct ClassRect {
    /// JNI form (`Lcom/example/Foo;`) — what `open_smali_editor_for_class`
    /// expects.
    pub class_jni: String,
    /// Just the simple name (`Foo`) for the tile label.
    pub display_name: SharedString,
    pub wx: f32,
    pub wy: f32,
    pub ww: f32,
    pub wh: f32,
}

/// Per-DEX-island package + class tree. Stored as a parallel
/// vec to `MosaicLayout.islands` — keyed by the same index.
/// Native islands have no entry here; their content is in
/// `MosaicLayout.tiles` instead.
#[derive(Clone, Debug, Default)]
pub struct DexContent {
    pub packages: Vec<PackageRect>,
}

/// What kind of code an island contains. Used today for the
/// ABI-filter priority order; once DEX islands land, also
/// for the header tint that distinguishes native vs DEX.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Dex reserved for once we have Java-side coverage
pub enum IslandKind {
    NativeArm64,
    NativeArm,
    NativeX86_64,
    NativeX86,
    NativeOther,
    Dex,
}

impl IslandKind {
    /// From an artifact path label like `lib/arm64-v8a/libfoo.so`.
    pub fn from_label(label: &str) -> Self {
        if label.contains("arm64-v8a") || label.contains("aarch64") {
            Self::NativeArm64
        } else if label.contains("armeabi") || label.contains("/arm/") {
            Self::NativeArm
        } else if label.contains("x86_64") || label.contains("/x86_64/") {
            Self::NativeX86_64
        } else if label.contains("x86") || label.contains("i686") {
            Self::NativeX86
        } else {
            Self::NativeOther
        }
    }

    /// Short label for the header chip — "arm64", "arm", etc.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::NativeArm64 => "arm64",
            Self::NativeArm => "arm",
            Self::NativeX86_64 => "x86_64",
            Self::NativeX86 => "x86",
            Self::NativeOther => "native",
            Self::Dex => "dex",
        }
    }
}

impl MosaicLayout {
    pub fn empty() -> Self {
        Self {
            tiles: Vec::new(),
            islands: Vec::new(),
            dex_content: Vec::new(),
            native_tile_ranges: Vec::new(),
            world_w: 0.,
            world_h: 0.,
            chosen_abi: None,
            hidden_artifact_count: 0,
        }
    }
}

/// State of the coverage recording lifecycle. Owned by Shell.
/// Single recording at a time — starting a new one replaces
/// the previous result.
#[derive(Default)]
pub enum CoverageRecordingState {
    /// No active recording, no prior result.
    #[default]
    Idle,
    /// In-flight: a stalker script is running on the target.
    /// `script_id` is the live frida ScriptId so the global
    /// event pump can route the final result back to us.
    /// `duration_ms` is informational (UI shows a spinner /
    /// progress hint).
    Recording {
        script_id: glass_frida::ScriptId,
        started_at: std::time::Instant,
        duration_ms: u64,
    },
    /// A finished recording. Used to colour tiles; the next
    /// Record click replaces this.
    Loaded(std::sync::Arc<CoverageRecording>),
    /// Last recording failed. Surfaces in the toolbar; next
    /// Record click clears it.
    Failed(String),
}

/// Result of one Stalker recording, rolled up to function
/// granularity for the heatmap.
#[derive(Debug)]
pub struct CoverageRecording {
    pub duration_ms: u64,
    /// `(artifact, function_start_addr) → hits`. Function
    /// start address is the symbol's `address` (ARM symbols
    /// use bit 0 as a Thumb marker — Stalker rows report the
    /// plain address, so the lookup masks bit 0 internally).
    pub fn_hits: std::collections::HashMap<(glass_db::ArtifactId, u64), u32>,
    /// `max(fn_hits.values())` — used as the top of the
    /// log-scaled heat ramp.
    pub max_hits: u32,
    /// Number of raw Stalker rows that didn't resolve to any
    /// known function. Surfaced in the UI so the user knows
    /// some coverage is unaccounted for (typically PLT stubs
    /// or addresses in libraries we don't have a bundle
    /// artifact for).
    pub unresolved: u32,
}

impl CoverageRecording {
    /// Build a recording from the raw `{module, offset, hits}`
    /// rows the JS script `send`s back. `bundle.symbol_maps`
    /// provides the address→function lookup, keyed by the
    /// artifact whose basename matches the row's module.
    pub fn from_rows(duration_ms: u64, rows: &[serde_json::Value], bundle: &LoadedBundle) -> Self {
        // Index artifacts by basename so we can match Frida's
        // module names ("libsqliteX.so") back to bundle
        // artifact ids regardless of bundle-internal path.
        let mut by_basename: std::collections::HashMap<&str, glass_db::ArtifactId> =
            std::collections::HashMap::new();
        for (aid, label) in bundle.native_artifact_labels.iter() {
            let basename = label.rsplit('/').next().unwrap_or(label.as_str());
            by_basename.insert(basename, aid.clone());
        }

        let mut fn_hits: std::collections::HashMap<(glass_db::ArtifactId, u64), u32> =
            std::collections::HashMap::new();
        let mut unresolved = 0_u32;

        for row in rows {
            let Some(module) = row.get("module").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(offset_str) = row.get("offset").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(hits) = row.get("hits").and_then(|v| v.as_u64()) else {
                continue;
            };
            let hits = hits as u32;
            let Some(addr) = u64::from_str_radix(offset_str.trim_start_matches("0x"), 16).ok()
            else {
                continue;
            };
            let basename = module.rsplit('/').next().unwrap_or(module);
            let Some(aid) = by_basename.get(basename) else {
                unresolved = unresolved.saturating_add(hits);
                continue;
            };
            let Some(sm) = bundle.symbol_maps.get(aid) else {
                unresolved = unresolved.saturating_add(hits);
                continue;
            };
            // ARM Thumb symbols have bit 0 set — Stalker
            // reports the plain address. Try both forms.
            let sym = sm
                .covering(addr)
                .or_else(|| sm.covering(addr | 1))
                .or_else(|| sm.at(addr))
                .or_else(|| sm.at(addr | 1));
            match sym {
                Some(s) => {
                    let key = (aid.clone(), s.address);
                    *fn_hits.entry(key).or_insert(0) += hits;
                }
                None => unresolved = unresolved.saturating_add(hits),
            }
        }

        let max_hits = fn_hits.values().copied().max().unwrap_or(0);
        Self {
            duration_ms,
            fn_hits,
            max_hits,
            unresolved,
        }
    }
}
