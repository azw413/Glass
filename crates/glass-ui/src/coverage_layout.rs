use gpui::SharedString;

use crate::coverage_model::{
    ClassRect, DexContent, Island, IslandKind, MosaicLayout, PackageRect, WorldTile,
};
use crate::LoadedBundle;

/// Build the global mosaic. Each native artifact (in the
/// chosen ABI) becomes an island with a flat function tile
/// list. Each DEX artifact becomes an island with a nested
/// package → class tree. Outer treemap sizes the islands by
/// their total code volume — native bytes for .so, summed
/// smali op counts for .dex.
///
/// Empty bundle (no native code *and* no DEX) → empty layout.
pub fn build_mosaic_global(bundle: &LoadedBundle) -> MosaicLayout {
    // ---- Native candidates --------------------------------
    let mut all_native: Vec<(glass_db::ArtifactId, u64, SharedString, IslandKind)> = Vec::new();
    for (aid, sm) in bundle.symbol_maps.iter() {
        let symbol_bytes: u64 = sm
            .iter()
            .filter(|s| matches!(s.kind, glass_arch_arm::SymbolKind::Function))
            .filter(|s| s.size > 0)
            .map(|s| s.size)
            .sum();
        // Stripped binaries may expose no function symbols at all. Keep
        // them visible as coarse executable-range islands rather than
        // dropping them from the map entirely.
        let total_bytes: u64 = if symbol_bytes != 0 {
            symbol_bytes
        } else {
            bundle
                .text_sections
                .iter()
                .filter(|((other_aid, _), _)| other_aid == aid)
                .map(|(_, text)| text.bytes.len() as u64)
                .sum()
        };
        if total_bytes == 0 {
            continue;
        }
        let label = bundle
            .native_artifact_labels
            .get(aid)
            .cloned()
            .map(SharedString::from)
            .unwrap_or_else(|| SharedString::from(aid.to_string()));
        let kind = IslandKind::from_label(label.as_ref());
        all_native.push((aid.clone(), total_bytes, label, kind));
    }

    // Pick one ABI to show among native islands. Priority:
    // arm64 → arm → x86_64 → x86 → other. First match wins
    // even on a partial set; rooted Android is overwhelmingly
    // arm64. "Other" is the catch-all when no ABI label
    // applies (e.g. a standalone .so loaded outside an APK).
    let priority = [
        IslandKind::NativeArm64,
        IslandKind::NativeArm,
        IslandKind::NativeX86_64,
        IslandKind::NativeX86,
        IslandKind::NativeOther,
    ];
    let chosen_abi = priority.iter().copied().find(|k| {
        all_native
            .iter()
            .any(|(_, _, _, candidate_kind)| candidate_kind == k)
    });
    let native_total_count = all_native.len();
    let native_candidates: Vec<(glass_db::ArtifactId, u64, SharedString)> = match chosen_abi {
        Some(chosen) => all_native
            .into_iter()
            .filter(|(_, _, _, k)| *k == chosen)
            .map(|(a, b, l, _)| (a, b, l))
            .collect(),
        None => Vec::new(),
    };
    let hidden_artifact_count = native_total_count.saturating_sub(native_candidates.len());

    // ---- DEX candidates -----------------------------------
    // Group classes by artifact id; each artifact becomes one
    // DEX island. Skip artifacts whose smali class set is
    // empty (shouldn't normally happen).
    let mut dex_classes_by_artifact: std::collections::HashMap<
        glass_db::ArtifactId,
        Vec<(String, u64)>,
    > = std::collections::HashMap::new();
    for ((aid, class_jni), class) in bundle.smali_classes.iter() {
        let size = smali_class_size(class);
        if size == 0 {
            continue;
        }
        dex_classes_by_artifact
            .entry(aid.clone())
            .or_default()
            .push((class_jni.clone(), size));
    }

    // DEX-artifact size = sum of class sizes. Used by the
    // outer treemap to scale the island vs the native ones.
    let mut dex_candidates: Vec<(glass_db::ArtifactId, u64, SharedString)> = Vec::new();
    for (aid, classes) in &dex_classes_by_artifact {
        let total: u64 = classes.iter().map(|(_, s)| s).sum();
        if total == 0 {
            continue;
        }
        // Label: prefer a friendlier "classes.dex" derived
        // from the bundle tree if available; fall back to the
        // artifact id prefix.
        let label = SharedString::from(format!(
            "dex {}…",
            &aid.to_string()[..8.min(aid.to_string().len())]
        ));
        dex_candidates.push((aid.clone(), total, label));
    }

    if native_candidates.is_empty() && dex_candidates.is_empty() {
        return MosaicLayout::empty();
    }

    // ---- Outer treemap ------------------------------------
    let outer_world_w = 1200.0_f64;
    let outer_aspect = 4.0_f64 / 3.0;
    let outer_target_h = outer_world_w / outer_aspect;
    let outer_area = outer_world_w * outer_target_h;

    // Native bytes and DEX bytes are different units (native
    // .text bytes vs DEX op counts). Mixing them straight gives
    // DEX way too much area. Scale DEX so its total area
    // roughly matches a notional "size" that's comparable. The
    // simplest sane heuristic: scale DEX bytes so the largest
    // DEX island isn't bigger than the largest native island.
    // When there's no native code, DEX uses its raw totals.
    let max_native = native_candidates
        .iter()
        .map(|(_, b, _)| *b)
        .max()
        .unwrap_or(0);
    let max_dex = dex_candidates.iter().map(|(_, b, _)| *b).max().unwrap_or(0);
    let dex_scale: f64 = if max_native == 0 || max_dex == 0 {
        1.0
    } else {
        (max_native as f64 / max_dex as f64).max(0.0001)
    };

    // Build outer inputs: one row per candidate with the
    // origin kind so we know which content-builder to call.
    enum OuterCandidate {
        Native(glass_db::ArtifactId, SharedString, IslandKind),
        Dex(glass_db::ArtifactId, SharedString),
    }
    let mut all_outer: Vec<(OuterCandidate, f64)> = Vec::new();
    for (a, b, l) in &native_candidates {
        let kind = IslandKind::from_label(l.as_ref());
        all_outer.push((
            OuterCandidate::Native(a.clone(), l.clone(), kind),
            *b as f64,
        ));
    }
    for (a, b, l) in &dex_candidates {
        all_outer.push((
            OuterCandidate::Dex(a.clone(), l.clone()),
            (*b as f64) * dex_scale,
        ));
    }

    let total_units: f64 = all_outer.iter().map(|(_, u)| u).sum();
    if total_units <= 0.0 {
        return MosaicLayout::empty();
    }
    let mut outer_inputs: Vec<(usize, f64)> = all_outer
        .iter()
        .enumerate()
        .map(|(i, (_, u))| (i, *u / total_units * outer_area))
        .collect();
    outer_inputs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());

    let outer_rects = squarified_outer(
        outer_inputs.iter().map(|(_, a)| *a).collect(),
        outer_world_w,
    );
    let mut outer_world_h = 0.0_f64;
    for r in &outer_rects {
        let bottom = r.y + r.h;
        if bottom > outer_world_h {
            outer_world_h = bottom;
        }
    }

    // ---- Inner layout per island --------------------------
    let header_h_world = 24.0_f64;
    let margin_world = 4.0_f64;
    // Visible gap *between* islands. The squarified outer
    // treemap packs rects edge-to-edge; inset each one by
    // gap/2 on every side so neighbours don't share a border.
    let island_gap_world = 12.0_f64;
    let inset = island_gap_world / 2.0;

    let mut all_tiles: Vec<WorldTile> = Vec::new();
    let mut islands: Vec<Island> = Vec::new();
    let mut dex_content: Vec<Option<DexContent>> = Vec::new();
    let mut native_tile_ranges: Vec<Option<(u32, u32)>> = Vec::new();
    for (i, (orig_idx, _area)) in outer_inputs.iter().enumerate() {
        let r_raw = &outer_rects[i];
        // Inset the island's bounding rect for the gutter.
        // If a rect is too small to inset without disappearing,
        // skip it entirely — the treemap occasionally produces
        // razor-thin slivers for tiny artifacts.
        if r_raw.w <= island_gap_world || r_raw.h <= island_gap_world {
            continue;
        }
        let isl_x = r_raw.x + inset;
        let isl_y = r_raw.y + inset;
        let isl_w = r_raw.w - island_gap_world;
        let isl_h = r_raw.h - island_gap_world;
        // Per-island header height: shrink to fit when the
        // island is small, so the inner canvas is always
        // positive and tiles don't have to fight for vertical
        // space the header has eaten. A standard header is 24
        // world units; on a sliver-thin island (e.g. a small
        // library next to libg.so getting only a few units of
        // height in the outer treemap) we cap it at 30 % of the
        // island so 70 % stays for inner content. Without this
        // adjustment a tiny island has negative natural
        // inner_h, and the previous workarounds either clamped
        // it up — making the strip layout overflow into the
        // next island — or bailed out entirely, leaving the
        // island empty.
        let header_h_isl = (header_h_world).min(isl_h * 0.3).max(0.0);
        let inner_x = isl_x + margin_world;
        let inner_y = isl_y + header_h_isl + margin_world;
        let inner_w = (isl_w - 2.0 * margin_world).max(0.0);
        let inner_h = (isl_h - header_h_isl - 2.0 * margin_world).max(0.0);

        match &all_outer[*orig_idx].0 {
            OuterCandidate::Native(aid, label, kind) => {
                let inner_tiles = build_artifact_tiles(bundle, aid, inner_w, inner_h);
                let start = all_tiles.len() as u32;
                for mut t in inner_tiles {
                    t.wx += inner_x as f32;
                    t.wy += inner_y as f32;
                    all_tiles.push(t);
                }
                let end = all_tiles.len() as u32;
                islands.push(Island {
                    artifact: aid.clone(),
                    label: label.clone(),
                    kind: *kind,
                    wx: isl_x as f32,
                    wy: isl_y as f32,
                    ww: isl_w as f32,
                    wh: isl_h as f32,
                    header_h: header_h_isl as f32,
                });
                dex_content.push(None);
                native_tile_ranges.push(Some((start, end)));
            }
            OuterCandidate::Dex(aid, label) => {
                let classes = dex_classes_by_artifact
                    .get(aid)
                    .cloned()
                    .unwrap_or_default();
                let packages = build_dex_packages(&classes, inner_x, inner_y, inner_w, inner_h);
                islands.push(Island {
                    artifact: aid.clone(),
                    label: label.clone(),
                    kind: IslandKind::Dex,
                    wx: isl_x as f32,
                    wy: isl_y as f32,
                    ww: isl_w as f32,
                    wh: isl_h as f32,
                    header_h: header_h_isl as f32,
                });
                dex_content.push(Some(DexContent { packages }));
                native_tile_ranges.push(None);
            }
        }
    }

    MosaicLayout {
        tiles: all_tiles,
        islands,
        dex_content,
        native_tile_ranges,
        world_w: outer_world_w as f32,
        world_h: outer_world_h as f32,
        chosen_abi,
        hidden_artifact_count,
    }
}

/// Size proxy for a DEX class — sum of op counts across its
/// methods. Empty / abstract classes get a floor of 1 so they
/// still render as a clickable tile when the user zooms in.
fn smali_class_size(class: &::smali::types::SmaliClass) -> u64 {
    let s: u64 = class.methods.iter().map(|m| m.ops.len() as u64).sum();
    s.max(1)
}

/// Build the per-package and per-class tree inside one DEX
/// island. Returns absolute-world-coordinate `PackageRect`s
/// each containing `ClassRect`s. `inner_x/y/w/h` is the inner
/// area of the island (after header + margin).
fn build_dex_packages(
    classes: &[(String, u64)],
    inner_x: f64,
    inner_y: f64,
    inner_w: f64,
    inner_h: f64,
) -> Vec<PackageRect> {
    if classes.is_empty() || inner_w < 4.0 || inner_h < 4.0 {
        return Vec::new();
    }
    // Group classes by package. Package = everything before
    // the last '/' in the JNI form (`Lcom/example/Foo;` →
    // `com/example`). Classes at the default package go into
    // an empty-string package.
    let mut by_pkg: std::collections::BTreeMap<String, Vec<(String, u64)>> =
        std::collections::BTreeMap::new();
    for (jni, size) in classes {
        let pkg = package_of_jni(jni).to_string();
        by_pkg.entry(pkg).or_default().push((jni.clone(), *size));
    }

    // Outer (package) layout: squarified, sized by total
    // class bytes in the package.
    let pkg_totals: Vec<(String, f64)> = by_pkg
        .iter()
        .map(|(p, cs)| (p.clone(), cs.iter().map(|(_, s)| *s as f64).sum()))
        .collect();
    let total: f64 = pkg_totals.iter().map(|(_, t)| t).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let inner_area = inner_w * inner_h;
    let mut pkg_inputs: Vec<(usize, f64)> = pkg_totals
        .iter()
        .enumerate()
        .map(|(i, (_, t))| (i, *t / total * inner_area))
        .collect();
    pkg_inputs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());

    let pkg_rects = squarified_in_box(
        pkg_inputs.iter().map(|(_, a)| *a).collect(),
        inner_w,
        inner_h,
    );

    let mut out = Vec::with_capacity(pkg_totals.len());
    for (i, (orig_idx, _area)) in pkg_inputs.iter().enumerate() {
        let pr = &pkg_rects[i];
        let (pkg_name, _total) = &pkg_totals[*orig_idx];
        // Build the class layout inside this package rect.
        // No header strip for packages — the package's name
        // is shown only when the package tile itself is big
        // enough to render at the current zoom (renderer
        // decides). So the entire pkg rect is class area.
        let pkg_classes = by_pkg.get(pkg_name).cloned().unwrap_or_default();
        let class_total: f64 = pkg_classes.iter().map(|(_, s)| *s as f64).sum();
        let class_rects = if class_total > 0.0 && pr.w > 2.0 && pr.h > 2.0 {
            let class_areas: Vec<f64> = pkg_classes
                .iter()
                .map(|(_, s)| (*s as f64) / class_total * pr.w * pr.h)
                .collect();
            // Sort desc so squarified is well-behaved; we
            // don't care about class order within a package.
            let mut indexed: Vec<(usize, f64)> = class_areas.iter().copied().enumerate().collect();
            indexed.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
            let rects = squarified_in_box(indexed.iter().map(|(_, a)| *a).collect(), pr.w, pr.h);
            let mut out_classes = Vec::with_capacity(rects.len());
            for (k, (orig_class_idx, _a)) in indexed.iter().enumerate() {
                let cr = &rects[k];
                let (jni, _size) = &pkg_classes[*orig_class_idx];
                let display = simple_class_name(jni);
                out_classes.push(ClassRect {
                    class_jni: jni.clone(),
                    display_name: SharedString::from(display),
                    wx: (inner_x + pr.x + cr.x) as f32,
                    wy: (inner_y + pr.y + cr.y) as f32,
                    ww: cr.w as f32,
                    wh: cr.h as f32,
                });
            }
            out_classes
        } else {
            Vec::new()
        };

        out.push(PackageRect {
            name: SharedString::from(pkg_name.replace('/', ".")),
            wx: (inner_x + pr.x) as f32,
            wy: (inner_y + pr.y) as f32,
            ww: pr.w as f32,
            wh: pr.h as f32,
            classes: class_rects,
        });
    }
    out
}

/// Package portion of a JNI class string. `Lcom/example/Foo;`
/// → `com/example`. Classes at the default package return
/// the empty string.
fn package_of_jni(jni: &str) -> &str {
    // Strip leading `L` and trailing `;` defensively.
    let inner = jni
        .strip_prefix('L')
        .and_then(|s| s.strip_suffix(';'))
        .unwrap_or(jni);
    match inner.rfind('/') {
        Some(i) => &inner[..i],
        None => "",
    }
}

/// Simple class name from a JNI string. `Lcom/example/Foo;` →
/// `Foo`. Nested classes (`Foo$Bar`) keep the dollar form.
fn simple_class_name(jni: &str) -> String {
    let inner = jni
        .strip_prefix('L')
        .and_then(|s| s.strip_suffix(';'))
        .unwrap_or(jni);
    match inner.rfind('/') {
        Some(i) => inner[i + 1..].to_string(),
        None => inner.to_string(),
    }
}

/// Squarified treemap inside an arbitrary-size box. Same
/// algorithm as `squarified_outer` but accepts a custom
/// width *and* height (returns rects that fit inside, with
/// the row-strip axis being width). Inputs are pre-sorted
/// desc; areas should be scaled so they sum to ≤ w*h.
fn squarified_in_box(areas: Vec<f64>, w: f64, h: f64) -> Vec<OuterRect> {
    // Reuse the existing strip algorithm. The total area
    // already equals w*h so the resulting rects naturally
    // fit; rows pack from top down. If the inputs slightly
    // under- or over-fill due to floating-point drift, the
    // last row absorbs the difference visually but it's
    // imperceptible at our scales.
    let _ = h;
    squarified_outer(areas, w)
}

/// Build just the tiles for one artifact's inner mosaic,
/// filling a `target_w × target_h` rect with the tile origin
/// at (0,0). Caller translates into the island's world
/// position.
fn build_artifact_tiles(
    bundle: &LoadedBundle,
    artifact: &glass_db::ArtifactId,
    target_w: f64,
    target_h: f64,
) -> Vec<WorldTile> {
    let Some(symbol_map) = bundle.symbol_maps.get(artifact) else {
        return Vec::new();
    };
    let mut inputs: Vec<LayoutInput> = symbol_map
        .iter()
        .filter(|s| matches!(s.kind, glass_arch_arm::SymbolKind::Function))
        .filter(|s| s.size > 0)
        .map(|s| {
            let section = find_containing_section(bundle, artifact, s.address)
                .unwrap_or_else(|| ".text".to_string());
            LayoutInput {
                artifact: artifact.clone(),
                section,
                addr: s.address,
                size: s.size,
                name: SharedString::from(s.display_name.clone()),
            }
        })
        .collect();
    // Coarse fallback for stripped binaries: no function symbols, but
    // executable byte ranges are still known. Render one tile per text
    // range; clicking it opens the range at its base address. This is
    // intentionally less precise than function tiles and matches the
    // milestone-1 segment fallback semantics.
    if inputs.is_empty() {
        inputs = bundle
            .text_sections
            .iter()
            .filter(|((other_aid, _), _)| other_aid == artifact)
            .map(|((_, section), text)| LayoutInput {
                artifact: artifact.clone(),
                section: section.clone(),
                addr: text.base,
                size: text.bytes.len() as u64,
                name: SharedString::from(section.clone()),
            })
            .collect();
    }
    if inputs.is_empty() || target_w <= 0. || target_h <= 0. {
        return Vec::new();
    }
    inputs.sort_by_key(|i| i.addr);

    let total_bytes: u64 = inputs.iter().map(|i| i.size).sum();
    if total_bytes == 0 {
        return Vec::new();
    }
    let target_area = target_w * target_h;
    let area_per_byte = target_area / (total_bytes as f64);
    // Floor: each tile gets at least `min_area` square world
    // units so single-instruction stubs are still clickable.
    // When a library has so many tiny functions that the floor
    // inflates the total beyond `target_area`, the strip layout
    // overflows the island's bounding box and paints over
    // neighbouring islands — observed on libg.so in coc.apk,
    // where ~50k functions × 4 sq-units >> the (small) inner
    // canvas area.
    let min_area = 4.0_f64;
    let mut areas: Vec<f64> = inputs
        .iter()
        .map(|i| ((i.size as f64) * area_per_byte).max(min_area))
        .collect();
    let total_area: f64 = areas.iter().sum();
    if total_area > target_area {
        // Uniform rescale so the strip layout fits. Sub-pixel
        // tiles get even smaller; the chrome / LoD cull in the
        // renderer drops them at draw time, so the visual cost
        // is invisible at the zoom level where this kicks in.
        let scale = target_area / total_area;
        for a in &mut areas {
            *a *= scale;
        }
    }

    let (tiles, _h) = strip_layout(&inputs, &areas, target_w, target_h);
    tiles
}

/// One rectangle returned by the outer-island treemap.
#[derive(Clone, Debug)]
struct OuterRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// Squarified treemap of the outer islands. Inputs are areas
/// (sorted desc by caller); output is a packed set of rects
/// fitting a width-`canvas_w` strip whose total height comes
/// out of the layout. Classic squarified algo: greedily build
/// row strips that minimise the worst aspect ratio.
fn squarified_outer(areas: Vec<f64>, canvas_w: f64) -> Vec<OuterRect> {
    let mut out: Vec<OuterRect> = Vec::with_capacity(areas.len());
    let mut cursor_y = 0.0_f64;
    let mut i = 0;
    while i < areas.len() {
        // Find the best strip: keep adding tiles while worst
        // aspect ratio improves.
        let mut best_k = 1;
        let mut best_score = f64::INFINITY;
        let mut running = 0.0;
        for k in 0..areas.len() - i {
            running += areas[i + k];
            let h = running / canvas_w;
            if h <= 0. {
                continue;
            }
            let smallest = areas[i..=i + k]
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min);
            let smallest_w = smallest / h;
            let aspect = (h / smallest_w).max(smallest_w / h);
            if aspect < best_score {
                best_score = aspect;
                best_k = k + 1;
            } else {
                // Aspect got worse — stop extending.
                break;
            }
        }
        let row_areas = &areas[i..i + best_k];
        let row_sum: f64 = row_areas.iter().sum();
        let h = (row_sum / canvas_w).max(8.0);
        let mut cursor_x = 0.0_f64;
        for a in row_areas {
            let w = a / h;
            out.push(OuterRect {
                x: cursor_x,
                y: cursor_y,
                w,
                h,
            });
            cursor_x += w;
        }
        cursor_y += h;
        i += best_k;
    }
    out
}

/// Input row for the layout algorithm.
struct LayoutInput {
    artifact: glass_db::ArtifactId,
    section: String,
    addr: u64,
    size: u64,
    name: SharedString,
}

/// Strip treemap. Lays out rectangles row-by-row, left-to-right
/// within each row, top-to-bottom across rows. Hard-bounded by
/// `canvas_h`: if a row would push past the canvas, its height
/// is squeezed to whatever's left and the layout terminates.
/// Returns the tiles + the actual mosaic height (which equals
/// `canvas_h` when clamping kicks in).
///
/// The hard clamp is a backstop. The natural fit comes from
/// `areas.sum() == canvas_w * canvas_h`, which is what
/// `build_artifact_tiles` rescales the input areas to. Without
/// the backstop, any drift between the natural row heights and
/// the canvas geometry stacks up over thousands of rows and
/// produces overflow — observed on libg.so where the tiles spill
/// over into the next island.
fn strip_layout(
    inputs: &[LayoutInput],
    areas: &[f64],
    canvas_w: f64,
    canvas_h: f64,
) -> (Vec<WorldTile>, f64) {
    let mut tiles = Vec::with_capacity(inputs.len());

    let mut cursor_y = 0.0_f64;
    let mut idx = 0;

    while idx < inputs.len() {
        let row_start = idx;
        let mut row_height = best_strip_height(&areas[idx..], canvas_w);
        // Backstop: never let a row push past the canvas bottom.
        // If we still have rows to lay out but no vertical space
        // for a natural-height row, squeeze the remaining work
        // into the leftover slice. Last-row tiles get shorter;
        // the chrome / LoD cull at draw time hides the
        // resulting sub-pixel slivers.
        let remaining_h = (canvas_h - cursor_y).max(0.0);
        if remaining_h <= 0.0 {
            break;
        }
        if row_height > remaining_h {
            row_height = remaining_h;
        }
        let mut cursor_x = 0.0_f64;
        while idx < inputs.len() {
            let a = areas[idx];
            let tile_w = a / row_height;
            if cursor_x + tile_w > canvas_w + 0.5 && idx > row_start {
                break;
            }
            tiles.push(WorldTile {
                artifact: inputs[idx].artifact.clone(),
                section: inputs[idx].section.clone(),
                symbol_addr: inputs[idx].addr,
                display_name: inputs[idx].name.clone(),
                wx: cursor_x as f32,
                wy: cursor_y as f32,
                ww: tile_w as f32,
                wh: row_height as f32,
            });
            cursor_x += tile_w;
            idx += 1;
            if cursor_x >= canvas_w {
                break;
            }
        }
        cursor_y += row_height;
    }

    (tiles, cursor_y)
}

/// Pick a strip height that gives the best worst-aspect-ratio
/// over the first few tiles in the strip. Bounded look-ahead
/// (16) keeps this O(n).
fn best_strip_height(areas_remaining: &[f64], canvas_w: f64) -> f64 {
    if areas_remaining.is_empty() {
        return 1.0;
    }
    let look = areas_remaining.len().min(16);
    let mut best_k = 1;
    let mut best_score = f64::INFINITY;
    let mut running_sum = 0.0;
    for k in 0..look {
        running_sum += areas_remaining[k];
        let h = running_sum / canvas_w;
        if h <= 0.0 {
            continue;
        }
        let smallest_area = areas_remaining[..=k]
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min);
        let smallest_w = smallest_area / h;
        let aspect = (h / smallest_w).max(smallest_w / h);
        if aspect < best_score {
            best_score = aspect;
            best_k = k + 1;
        }
    }
    let chosen_sum: f64 = areas_remaining[..best_k].iter().sum();
    // Tiny epsilon floor to avoid a degenerate zero-height row;
    // do NOT clamp to a visible value here. A 2.0 floor caused
    // overflow on libraries with tens of thousands of tiny
    // functions: rescaled areas produce row heights well below
    // 1, and forcing each row to >= 2 stacks `n_rows × 2` of
    // height into a canvas that's only `n_rows × ~0.5` tall —
    // the strip ends up overflowing into the next island.
    (chosen_sum / canvas_w).max(f64::EPSILON)
}

fn find_containing_section(
    bundle: &LoadedBundle,
    artifact: &glass_db::ArtifactId,
    addr: u64,
) -> Option<String> {
    let sections = bundle.native_sections.get(artifact)?;
    for sec in sections {
        if addr >= sec.address && addr < sec.address + sec.size {
            return Some(sec.name.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::build_mosaic_global;
    use glass_arch_arm::Arm64Binary;
    use std::path::PathBuf;

    fn sectionless_x86_fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/x86_64/libglass_x86_64-noshtab.so")
    }

    fn sectionless_x86_without_dynamic_bytes() -> Vec<u8> {
        let mut bytes = std::fs::read(sectionless_x86_fixture()).expect("read fixture");
        let phoff = u64::from_le_bytes(bytes[0x20..0x28].try_into().unwrap()) as usize;
        let phentsize = u16::from_le_bytes(bytes[0x36..0x38].try_into().unwrap()) as usize;
        let phnum = u16::from_le_bytes(bytes[0x38..0x3a].try_into().unwrap()) as usize;
        for index in 0..phnum {
            let offset = phoff + index * phentsize;
            if u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) == 2 {
                bytes[offset..offset + 4].fill(0);
            }
        }
        bytes
    }

    #[test]
    fn stripped_binary_without_dynamic_metadata_gets_coarse_executable_coverage_tile() {
        let bin = Arm64Binary::from_bytes(
            "libglass_x86_64-no-dynamic.so".into(),
            sectionless_x86_without_dynamic_bytes(),
        )
        .expect("open fixture");
        let bundle = crate::loader::snapshot_arm64(bin).expect("snapshot");
        let layout = build_mosaic_global(&bundle);
        assert_eq!(layout.islands.len(), 1, "one native artifact island");
        assert!(
            layout
                .tiles
                .iter()
                .any(|t| t.section.starts_with("LOAD[") && t.section.contains("r-x")),
            "expected a coarse executable segment tile: {:?}",
            layout
                .tiles
                .iter()
                .map(|t| (&t.section, t.symbol_addr))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn stripped_binary_recovers_dynamic_symbol_coverage_tiles() {
        let bin = Arm64Binary::open(sectionless_x86_fixture()).expect("open fixture");
        let bundle = crate::loader::snapshot_arm64(bin).expect("snapshot");
        let layout = build_mosaic_global(&bundle);
        assert_eq!(layout.islands.len(), 1, "one native artifact island");
        assert!(
            layout
                .tiles
                .iter()
                .any(|tile| tile.display_name.as_ref() == "glass_add"),
            "expected a recovered dynamic-symbol tile: {:?}",
            layout
                .tiles
                .iter()
                .map(|tile| (&tile.display_name, tile.symbol_addr))
                .collect::<Vec<_>>()
        );
    }
}
