//! Address-ordered treemap of an artifact's functions, with
//! pan + zoom.
//!
//! Each native artifact's text-section symbols are laid out
//! once at tab-open as a mosaic in *world coordinates* — tile
//! area proportional to symbol size, tile order follows `.text`
//! address order so neighbours in the mosaic are neighbours in
//! the binary. Each frame we transform every tile through the
//! tab's camera (pan + zoom) to get its screen rect, cull
//! off-screen tiles, and render the rest.
//!
//! Tile colour states:
//!   * No recording          → neutral grey.
//!   * Recorded, hits == 0   → cold blue.
//!   * Recorded, hits > 0    → blue → yellow → red ramp.
//!
//! Layout is the *strip-treemap* variant of the squarified
//! algorithm: we don't size-sort the input, so spatial order
//! follows address order. The trade-off is slightly worse
//! aspect ratios per tile, which is fine — the win is that
//! the mosaic carries the binary's link-time structure as a
//! free hint at where subsystems sit.
//!
//! Interaction model:
//!   * Scroll wheel  → pan (drag the world under the cursor).
//!   * Mod+wheel     → zoom anchored at cursor.
//!   * Middle drag   → pan.
//!   * Left-drag on background → pan.
//!   * Left-click on tile      → open Listing at that address.
//!   * Shift-left-click on tile → open in new tab.

use std::sync::Arc;

use gpui::{div, prelude::*, px, rgb, App, Context, SharedString};

use crate::coverage_layout::build_mosaic_global;
use crate::coverage_model::{
    ClassRect, CoverageCamera, CoverageRecording, CoverageRecordingState, IslandKind, MosaicLayout,
    PackageRect, WorldTile,
};
use crate::{LoadedBundle, Shell};

/// One tile in screen-space after the camera transform. Used
/// by the renderer.
#[derive(Clone, Debug)]
struct ScreenTile {
    artifact: glass_db::ArtifactId,
    section: String,
    symbol_addr: u64,
    display_name: SharedString,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Island background tones. Muted enough that tile colours
/// read on top, distinct enough to tell native vs DEX apart
/// at a glance. DEX gets a slight purple tilt.
// Native = warm rusty-brown, DEX = cool forest-green. Both
// muted enough to keep the eventual coverage hot/cold ramp
// readable on top, but far enough apart on the colour wheel
// that the native-vs-DEX distinction is immediate.
const ISLAND_BG_NATIVE: u32 = 0x3a2a26;
const ISLAND_BG_DEX: u32 = 0x263a2a;

fn island_bg(kind: IslandKind) -> u32 {
    match kind {
        IslandKind::Dex => ISLAND_BG_DEX,
        _ => ISLAND_BG_NATIVE,
    }
}

/// Dim-grey border for package outlines drawn over the
/// class tiles. Faint enough that it doesn't fight the class
/// boundaries; visible enough to mark where packages begin.
/// 0xRRGGBBAA — alpha ~22%.
fn rgba_dim_border() -> gpui::Rgba {
    gpui::rgba(0x8c8c8c38)
}

/// Map hits to a colour using a log-scaled cold→hot ramp.
/// `max_hits` is the recording's max, used as the ramp's top.
pub fn tile_colour(hits: Option<u32>, max_hits: u32) -> u32 {
    const NEUTRAL: u32 = 0x2a2e35;
    const COLD: u32 = 0x1a2436;
    const BLUE: u32 = 0x1f3b8a;
    const YELLOW: u32 = 0xe1c542;
    const RED: u32 = 0xd13b3b;

    let Some(h) = hits else {
        return NEUTRAL;
    };
    if h == 0 {
        return COLD;
    }
    let t = if max_hits <= 1 {
        1.0
    } else {
        let num = (h as f32).max(1.0).log2();
        let den = (max_hits as f32).max(2.0).log2();
        (num / den).clamp(0.0, 1.0)
    };
    if t < 0.5 {
        lerp_rgb(BLUE, YELLOW, t * 2.0)
    } else {
        lerp_rgb(YELLOW, RED, (t - 0.5) * 2.0)
    }
}

fn lerp_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let chan = |sh: u32| {
        let ac = ((a >> sh) & 0xffu32) as f32;
        let bc = ((b >> sh) & 0xffu32) as f32;
        ((ac + (bc - ac) * t) as u32) & 0xffu32
    };
    (chan(16) << 16) | (chan(8) << 8) | chan(0)
}

/// Project a world rectangle to screen-pixel coords. Returns
/// `None` if the rect is fully outside the viewport. Used for
/// islands; tiles project through `project_tile` which carries
/// extra per-tile fields.
fn project_rect(wx: f32, wy: f32, ww: f32, wh: f32, camera: &CoverageCamera) -> Option<ScreenRect> {
    let bounds = camera.viewport_bounds;
    let vw = bounds.size.width.as_f32();
    let vh = bounds.size.height.as_f32();
    if vw <= 0. || vh <= 0. {
        return None;
    }
    let centre_x = vw / 2.;
    let centre_y = vh / 2.;
    let unit = camera.unit();
    let sx = centre_x + (wx - camera.pan_x) * unit;
    let sy = centre_y + (wy - camera.pan_y) * unit;
    let sw = ww * unit;
    let sh = wh * unit;
    if sx + sw < 0. || sx > vw || sy + sh < 0. || sy > vh {
        return None;
    }
    Some(ScreenRect {
        x: sx,
        y: sy,
        w: sw,
        h: sh,
    })
}

#[derive(Clone, Copy, Debug)]
struct ScreenRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

/// Transform a world tile to screen coords using the camera.
/// Returns `None` if the tile is fully outside the viewport.
fn project_tile(world: &WorldTile, camera: &CoverageCamera) -> Option<ScreenTile> {
    let bounds = camera.viewport_bounds;
    let vw = bounds.size.width.as_f32();
    let vh = bounds.size.height.as_f32();
    if vw <= 0. || vh <= 0. {
        return None;
    }
    let centre_x = vw / 2.;
    let centre_y = vh / 2.;
    let unit = camera.unit();
    let sx = centre_x + (world.wx - camera.pan_x) * unit;
    let sy = centre_y + (world.wy - camera.pan_y) * unit;
    let sw = world.ww * unit;
    let sh = world.wh * unit;
    // Cull tiles that don't intersect [0,vw]×[0,vh].
    if sx + sw < 0. || sx > vw || sy + sh < 0. || sy > vh {
        return None;
    }
    Some(ScreenTile {
        artifact: world.artifact.clone(),
        section: world.section.clone(),
        symbol_addr: world.symbol_addr,
        display_name: world.display_name.clone(),
        x: sx,
        y: sy,
        w: sw,
        h: sh,
    })
}

/// Render the CoverageMap tab body — global view with one
/// island per native artifact.
pub fn render_coverage_tab(
    shell: &mut Shell,
    bundle: LoadedBundle,
    panel: gpui::Rgba,
    border: gpui::Rgba,
    fg: gpui::Rgba,
    dim: gpui::Rgba,
    cx: &mut Context<Shell>,
) -> gpui::AnyElement {
    let any_native = !bundle.native_artifact_labels.is_empty();
    let any_dex = !bundle.smali_classes.is_empty();
    let any_code = any_native || any_dex;

    // Peek the cached layout (if any) for the chosen-ABI
    // header text. First paint on a fresh bundle has no
    // cached layout yet → use a generic header.
    let header_text = if !any_code {
        "Coverage Map — no native or DEX code".to_string()
    } else {
        let abi_summary = shell.coverage.layout.as_ref().and_then(|(_, l)| {
            l.chosen_abi.map(|k| {
                if l.hidden_artifact_count == 0 {
                    format!("ABI {}", k.short_label())
                } else {
                    format!(
                        "ABI {} ({} artifact{} hidden)",
                        k.short_label(),
                        l.hidden_artifact_count,
                        if l.hidden_artifact_count == 1 {
                            ""
                        } else {
                            "s"
                        },
                    )
                }
            })
        });
        match abi_summary {
            Some(s) => format!("Coverage Map — {s}"),
            None => "Coverage Map".to_string(),
        }
    };

    // Recording status string + record-button label depend
    // on the current recording state.
    let session_attached = shell
        .device
        .dock
        .as_ref()
        .and_then(|d| d.session.as_ref())
        .is_some();
    let (record_state_text, button_disabled, button_label, button_active) =
        match &shell.coverage.recording {
            CoverageRecordingState::Idle => (String::new(), !session_attached, "Record", false),
            CoverageRecordingState::Recording {
                duration_ms,
                started_at,
                ..
            } => {
                let elapsed = started_at.elapsed().as_millis() as u64;
                let remaining = duration_ms.saturating_sub(elapsed);
                (
                    format!("recording… {remaining}ms left"),
                    true,
                    "Recording…",
                    true,
                )
            }
            CoverageRecordingState::Loaded(r) => (
                format!(
                    "{} function{} touched, peak {} hits ({}ms){}",
                    r.fn_hits.len(),
                    if r.fn_hits.len() == 1 { "" } else { "s" },
                    r.max_hits,
                    r.duration_ms,
                    if r.unresolved == 0 {
                        String::new()
                    } else {
                        format!(", {} unresolved hits", r.unresolved)
                    },
                ),
                !session_attached,
                "Re-record",
                false,
            ),
            CoverageRecordingState::Failed(msg) => (
                format!("recording failed: {msg}"),
                !session_attached,
                "Record",
                false,
            ),
        };

    let duration_ms_for_button = shell.coverage.duration_ms;
    let header_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_3()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(border)
        .text_color(fg)
        .child(
            div()
                .flex_1()
                .text_xs()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(SharedString::from(header_text)),
        )
        // Status span — only rendered when there's something
        // to say (i.e. not while Idle). `.children` with an
        // Option iterator drops the element entirely when None
        // so it doesn't take any width in the flex row.
        .children((!record_state_text.is_empty()).then(|| {
            div()
                .text_color(dim)
                .text_xs()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(SharedString::from(record_state_text))
        }))
        .children(
            // Duration presets — three quick-pick buttons.
            // Each click sets `coverage_duration_ms` so the
            // next Record uses that value.
            [1000u64, 2000, 5000].into_iter().map(|preset| {
                let is_selected = duration_ms_for_button == preset;
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(if is_selected { fg } else { dim })
                    .bg(if is_selected {
                        rgb(0x3a3a45)
                    } else {
                        rgb(0x222228)
                    })
                    .border_1()
                    .border_color(border)
                    .cursor_pointer()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _ev: &gpui::MouseDownEvent, _w, cx| {
                            this.coverage.duration_ms = preset;
                            cx.notify();
                        }),
                    )
                    .child(SharedString::from(format!("{}ms", preset)))
            }),
        )
        .child({
            let label = SharedString::from(button_label.to_string());
            let mut btn = div()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(rgb(0xffffff))
                .bg(if button_active {
                    rgb(0xb04030)
                } else if button_disabled {
                    rgb(0x2a2a30)
                } else {
                    rgb(0x3a8a4a)
                })
                .border_1()
                .border_color(border)
                .child(label);
            if !button_disabled {
                btn = btn.cursor_pointer().on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev: &gpui::MouseDownEvent, _w, cx| {
                        let d = this.coverage.duration_ms;
                        this.start_coverage_recording(d, cx);
                    }),
                );
            }
            btn
        });
    let header = header_row;

    let body: gpui::AnyElement = if any_code {
        render_canvas(shell, bundle, panel, border, dim, fg, cx)
    } else {
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_color(dim)
            .child("This bundle has no code to map.")
            .into_any_element()
    };

    div()
        .flex_1()
        .flex()
        .flex_col()
        .min_h_0()
        .child(header)
        .child(body)
        .into_any_element()
}

enum CoverageLayoutResult {
    Ready(Arc<MosaicLayout>),
    Building,
}

fn ensure_coverage_layout(
    shell: &mut Shell,
    bundle: &LoadedBundle,
    cx: &mut Context<Shell>,
) -> CoverageLayoutResult {
    // Layout once per bundle, stash on Shell. Key the cache
    // by `bundle_id` (or `display_label` as a fallback) so a
    // reopen invalidates it.
    let cache_key = bundle
        .bundle_id
        .as_ref()
        .map(|id| id.to_string())
        .unwrap_or_else(|| bundle.display_label.clone());
    let have_layout = shell
        .coverage
        .layout
        .as_ref()
        .map(|(k, _)| k == &cache_key)
        .unwrap_or(false);
    if have_layout {
        return CoverageLayoutResult::Ready(
            shell
                .coverage
                .layout
                .as_ref()
                .map(|(_, layout)| layout.clone())
                .expect("checked coverage layout cache"),
        );
    }

    // The layout build can be expensive (squarified treemap
    // over thousands of native symbols + DEX class trees), so
    // we run it on a background task and show a progress
    // placeholder until the result lands. The render path
    // never blocks.
    let already_building = shell
        .coverage
        .layout_building
        .as_ref()
        .map(|k| k == &cache_key)
        .unwrap_or(false);
    if !already_building {
        shell.coverage.layout_building = Some(cache_key.clone());
        let bundle_for_build = bundle.clone();
        let key_for_build = cache_key.clone();
        cx.spawn(async move |this, cx| {
            let layout = cx
                .background_executor()
                .spawn(async move { build_mosaic_global(&bundle_for_build) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                // Only commit the result if the key still
                // matches — guards against a bundle swap
                // mid-build.
                if shell.coverage.layout_building.as_deref() == Some(key_for_build.as_str()) {
                    shell.coverage.layout = Some((key_for_build.clone(), Arc::new(layout)));
                    shell.coverage.layout_building = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }
    CoverageLayoutResult::Building
}

fn render_layout_building(
    panel: gpui::Rgba,
    border: gpui::Rgba,
    dim: gpui::Rgba,
    fg: gpui::Rgba,
) -> gpui::AnyElement {
    // First-frame: nothing to draw yet. Show a centred
    // progress placeholder; the next frame after the
    // background task finishes will have the layout.
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .gap_3()
        .flex_col()
        .text_color(dim)
        .child(
            div()
                .text_sm()
                .text_color(fg)
                .child(SharedString::from("Building coverage map…")),
        )
        .child(
            // Indeterminate-style bar: 25%-wide fill that
            // doesn't animate. Matches the disassembler's
            // "no total yet" treatment in render_progress.
            div()
                .w(px(360.))
                .h(px(6.))
                .bg(panel)
                .border_1()
                .border_color(border)
                .rounded_sm()
                .relative()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .h_full()
                        .bg(rgb(0x6a8eff))
                        .rounded_sm()
                        .w(gpui::relative(0.25)),
                ),
        )
        .into_any_element()
}

fn render_island_layer(
    layout: &MosaicLayout,
    camera: &CoverageCamera,
    panel: gpui::Rgba,
    border: gpui::Rgba,
) -> gpui::Div {
    // Island layer: bounding rect + header strip per island.
    // Drawn under the tile layer so tiles sit on top of the
    // header tint.
    let mut island_layer = div().absolute().top_0().left_0().size_full();
    for isl in &layout.islands {
        let Some(rect) = project_rect(isl.wx, isl.wy, isl.ww, isl.wh, camera) else {
            continue;
        };
        if rect.w < 4. || rect.h < 4. {
            continue;
        }
        // Outer border for the island. Background = panel
        // colour so the gaps between tiles show through as
        // water; the tiles themselves carry the kind tint.
        let outer = div()
            .absolute()
            .left(px(rect.x))
            .top(px(rect.y))
            .w(px(rect.w))
            .h(px(rect.h))
            .border_1()
            .border_color(border)
            .bg(panel);
        island_layer = island_layer.child(outer);

        // Header strip. Skip when zoomed out so far that
        // the header would dominate the island.
        let unit = camera.unit();
        let header_screen_h = isl.header_h * unit;
        if header_screen_h >= 10. && rect.w >= 40. {
            let hdr_h = header_screen_h.min(rect.h * 0.4);
            let label_visible = rect.w >= 80. && hdr_h >= 12.;
            let label_text =
                SharedString::from(format!("{}  ·  {}", isl.kind.short_label(), isl.label,));
            let mut hdr = div()
                .absolute()
                .left(px(rect.x))
                .top(px(rect.y))
                .w(px(rect.w))
                .h(px(hdr_h))
                .bg(rgb(island_bg(isl.kind)))
                .border_b_1()
                .border_color(border);
            if label_visible {
                hdr = hdr.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgb(0xeeeeee))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(label_text),
                );
            }
            island_layer = island_layer.child(hdr);
        }
    }

    island_layer
}

fn render_native_tile_layer(
    layout: &MosaicLayout,
    camera: &CoverageCamera,
    recording: Option<Arc<CoverageRecording>>,
    border: gpui::Rgba,
    cx: &mut Context<Shell>,
) -> gpui::Div {
    // Tile layer. Iterate islands (not the flat tile vec) so we
    // can apply a per-island level-of-detail cull before
    // emitting any per-tile div. Two thresholds:
    //
    //   * `ISLAND_TILE_LOD_PX`: the island's smaller projected
    //     dimension. Below this the island's individual symbols
    //     would average <4px on screen — well below readable —
    //     so we skip the tile loop entirely. The island bg
    //     already drawn in `island_layer` conveys "code lives
    //     here" without 5000 per-symbol quads. This is the
    //     headline LoD win: a single artifact with 50k symbols
    //     drops from 50k quads to 0 in this mode.
    //   * `TILE_CHROME_MIN_PX`: per-tile threshold below which
    //     we drop the border + click handler. Border is a
    //     separate quad in gpui and click handlers each carry a
    //     closure; both are wasted detail when a tile is too
    //     small to read or accurately click. Secondary win.
    const ISLAND_TILE_LOD_PX: f32 = 80.0;
    const TILE_CHROME_MIN_PX: f32 = 6.0;
    let mut tile_layer = div().absolute().top_0().left_0().size_full();
    for (idx, range_opt) in layout.native_tile_ranges.iter().enumerate() {
        let Some(&(start, end)) = range_opt.as_ref() else {
            continue;
        };
        let Some(isl) = layout.islands.get(idx) else {
            continue;
        };
        let Some(isl_screen) = project_rect(isl.wx, isl.wy, isl.ww, isl.wh, camera) else {
            continue;
        };
        if isl_screen.w < ISLAND_TILE_LOD_PX || isl_screen.h < ISLAND_TILE_LOD_PX {
            // Island too small to show per-symbol detail — the
            // island background + header already drawn above is
            // the LoD-out summary.
            continue;
        }
        for world in &layout.tiles[start as usize..end as usize] {
            let Some(s) = project_tile(world, camera) else {
                continue;
            };
            if s.w < 0.5 || s.h < 0.5 {
                continue;
            }
            let bg = match &recording {
                Some(r) => {
                    let hits = r.fn_hits.get(&(s.artifact.clone(), s.symbol_addr)).copied();
                    tile_colour(hits, r.max_hits)
                }
                None => ISLAND_BG_NATIVE,
            };
            let want_chrome = s.w >= TILE_CHROME_MIN_PX && s.h >= TILE_CHROME_MIN_PX;
            let label = if s.w >= 60. && s.h >= 14. {
                Some(s.display_name.clone())
            } else {
                None
            };
            let mut t = div()
                .absolute()
                .left(px(s.x))
                .top(px(s.y))
                .w(px(s.w.max(1.0)))
                .h(px(s.h.max(1.0)))
                .bg(rgb(bg));
            if want_chrome {
                let artifact_click = s.artifact.clone();
                let section_click = s.section.clone();
                let addr_click = s.symbol_addr;
                t = t
                    .border_1()
                    .border_color(border)
                    .cursor_pointer()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _w, cx| {
                            let new_tab = ev.modifiers.shift;
                            if new_tab {
                                this.open_listing_force_new_tab(
                                    artifact_click.clone(),
                                    section_click.clone(),
                                    addr_click,
                                    cx,
                                );
                            } else {
                                this.open_listing_at(
                                    artifact_click.clone(),
                                    section_click.clone(),
                                    addr_click,
                                    cx,
                                );
                            }
                            cx.stop_propagation();
                        }),
                    );
            }
            if let Some(text) = label {
                t = t.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(rgb(0xffffff))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(text),
                );
            }
            tile_layer = tile_layer.child(t);
        }
    }

    tile_layer
}

fn render_dex_class_tile(
    class: &ClassRect,
    camera: &CoverageCamera,
    border: gpui::Rgba,
    cx: &mut Context<Shell>,
) -> Option<gpui::Div> {
    let cs = project_rect(class.wx, class.wy, class.ww, class.wh, camera)?;
    if cs.w < 0.5 || cs.h < 0.5 {
        return None;
    }
    let label = if cs.w >= 50. && cs.h >= 14. {
        Some(class.display_name.clone())
    } else {
        None
    };
    let jni_for_click = class.class_jni.clone();
    let mut tile = div()
        .absolute()
        .left(px(cs.x))
        .top(px(cs.y))
        .w(px(cs.w.max(1.0)))
        .h(px(cs.h.max(1.0)))
        .bg(rgb(ISLAND_BG_DEX))
        .border_1()
        .border_color(border)
        .cursor_pointer()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, _ev: &gpui::MouseDownEvent, _w, cx| {
                this.open_smali_editor_for_class(&jni_for_click, cx);
                cx.stop_propagation();
            }),
        );
    if let Some(text) = label {
        tile = tile.child(
            div()
                .px_1()
                .text_xs()
                .text_color(rgb(0xffffff))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(text),
        );
    }
    Some(tile)
}

fn dex_package_label(name: &SharedString) -> SharedString {
    if name.is_empty() {
        SharedString::from("(default)")
    } else {
        name.clone()
    }
}

fn render_dex_package_summary(
    pkg: &PackageRect,
    pkg_screen: ScreenRect,
    border: gpui::Rgba,
) -> gpui::Div {
    // Zoomed-out branch: one tile per package.
    // Drop the border quad on tiles too small to
    // read — same TILE_CHROME_MIN_PX reasoning as
    // the native side.
    const PKG_CHROME_MIN_PX: f32 = 12.0;
    let want_chrome = pkg_screen.w >= PKG_CHROME_MIN_PX && pkg_screen.h >= PKG_CHROME_MIN_PX;
    let label = if pkg_screen.w >= 60. && pkg_screen.h >= 14. {
        Some(dex_package_label(&pkg.name))
    } else {
        None
    };
    let mut tile = div()
        .absolute()
        .left(px(pkg_screen.x))
        .top(px(pkg_screen.y))
        .w(px(pkg_screen.w.max(1.0)))
        .h(px(pkg_screen.h.max(1.0)))
        .bg(rgb(ISLAND_BG_DEX));
    if want_chrome {
        tile = tile.border_1().border_color(border);
    }
    if let Some(text) = label {
        tile = tile.child(
            div()
                .px_1()
                .text_xs()
                .text_color(rgb(0xffffff))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(text),
        );
    }
    tile
}

fn render_dex_package_detail(
    mut tile_layer: gpui::Div,
    pkg: &PackageRect,
    pkg_screen: ScreenRect,
    camera: &CoverageCamera,
    panel: gpui::Rgba,
    border: gpui::Rgba,
    cx: &mut Context<Shell>,
) -> gpui::Div {
    // Zoomed-in branch: render every class.
    for class in &pkg.classes {
        if let Some(tile) = render_dex_class_tile(class, camera, border, cx) {
            tile_layer = tile_layer.child(tile);
        }
    }
    // Faint package outline so the user can see
    // where packages start/end when classes fill
    // them. No bg — just a border.
    let outline = div()
        .absolute()
        .left(px(pkg_screen.x))
        .top(px(pkg_screen.y))
        .w(px(pkg_screen.w))
        .h(px(pkg_screen.h))
        .border_1()
        .border_color(rgba_dim_border());
    tile_layer = tile_layer.child(outline);
    // Package label badge if the package rect is
    // big enough — drawn at the top-left as a
    // small chip so it doesn't fight the class
    // labels.
    if pkg_screen.w >= 100. && pkg_screen.h >= 24. {
        let pkg_label = dex_package_label(&pkg.name);
        // Chip = panel-colour pill so it reads as
        // a label badge over the green tiles
        // underneath.
        let chip = div()
            .absolute()
            .left(px(pkg_screen.x + 2.))
            .top(px(pkg_screen.y + 2.))
            .px_1()
            .text_xs()
            .text_color(rgb(0xcccccc))
            .bg(panel)
            .child(pkg_label);
        tile_layer = tile_layer.child(chip);
    }
    tile_layer
}

fn render_dex_tile_layer(
    layout: &MosaicLayout,
    camera: &CoverageCamera,
    panel: gpui::Rgba,
    border: gpui::Rgba,
    cx: &mut Context<Shell>,
) -> gpui::Div {
    let mut tile_layer = div().absolute().top_0().left_0().size_full();
    // DEX content layer. For each DEX island, render its
    // packages — and within each package, either the
    // individual class tiles (when zoomed in enough that
    // classes are visible) or a single package summary tile
    // (when zoomed out). Two LoD thresholds:
    //
    //   * `DEX_ISLAND_LOD_PX`: mirror of the native island
    //     threshold. Below this, packages would average sub-
    //     readable size; skip the package loop entirely. The
    //     island bg + header already drawn in `island_layer` is
    //     the LoD-out summary. Without this, a single DEX file
    //     with hundreds of packages emits hundreds of quads per
    //     frame at zoom-out.
    //   * `CLASS_LOD_PX`: per-package threshold for switching
    //     between the per-class branch and the package-summary
    //     branch.
    //   * `PKG_TILE_MIN_PX`: below this a package summary tile
    //     wouldn't be visible at all; skip emitting it.
    const DEX_ISLAND_LOD_PX: f32 = 80.0;
    const CLASS_LOD_PX: f32 = 60.0;
    const PKG_TILE_MIN_PX: f32 = 6.0;
    for (idx, content_opt) in layout.dex_content.iter().enumerate() {
        let Some(content) = content_opt.as_ref() else {
            continue;
        };
        let Some(isl) = layout.islands.get(idx) else {
            continue;
        };
        // Per-island culling — if the island isn't on screen
        // at all, or is too small for per-package detail, skip
        // its content entirely.
        let Some(isl_screen) = project_rect(isl.wx, isl.wy, isl.ww, isl.wh, camera) else {
            continue;
        };
        if isl_screen.w < DEX_ISLAND_LOD_PX || isl_screen.h < DEX_ISLAND_LOD_PX {
            continue;
        }
        for pkg in &content.packages {
            let Some(pkg_screen) = project_rect(pkg.wx, pkg.wy, pkg.ww, pkg.wh, camera) else {
                continue;
            };
            if pkg_screen.w < PKG_TILE_MIN_PX || pkg_screen.h < PKG_TILE_MIN_PX {
                continue;
            }
            let render_classes = pkg_screen.w >= CLASS_LOD_PX && pkg_screen.h >= CLASS_LOD_PX;
            if render_classes {
                tile_layer = render_dex_package_detail(
                    tile_layer, pkg, pkg_screen, camera, panel, border, cx,
                );
            } else {
                tile_layer = tile_layer.child(render_dex_package_summary(pkg, pkg_screen, border));
            }
        }
    }

    tile_layer
}

/// Build (or fetch the cached) global layout, project each
/// tile + island header through the camera, and render the
/// resulting screen elements plus the pan/zoom event handlers.
fn render_canvas(
    shell: &mut Shell,
    bundle: LoadedBundle,
    panel: gpui::Rgba,
    border: gpui::Rgba,
    dim: gpui::Rgba,
    fg: gpui::Rgba,
    cx: &mut Context<Shell>,
) -> gpui::AnyElement {
    let layout = match ensure_coverage_layout(shell, &bundle, cx) {
        CoverageLayoutResult::Ready(layout) => layout,
        CoverageLayoutResult::Building => {
            return render_layout_building(panel, border, dim, fg);
        }
    };

    // First fit-to-view: defer until the canvas hook has
    // written real bounds. Once we've seen bounds and layout
    // has dimensions, snap zoom + pan so the whole mosaic is
    // visible.
    if !shell.coverage.camera.initialised
        && shell.coverage.camera.viewport_bounds.size.width.as_f32() > 0.
        && layout.world_w > 0.
        && layout.world_h > 0.
    {
        shell.coverage.camera.fit_to(layout.world_w, layout.world_h);
    }

    let camera = shell.coverage.camera.clone();

    // Coverage recording — for native tiles, swap the kind
    // tint for the hot/cold ramp keyed by (artifact, addr).
    // DEX tiles can't be coloured this way (Stalker doesn't
    // see DEX), so they keep their kind tint regardless.
    let recording: Option<Arc<CoverageRecording>> = match &shell.coverage.recording {
        CoverageRecordingState::Loaded(r) => Some(r.clone()),
        _ => None,
    };

    // Project tiles. Empty layout → placeholder text.
    if layout.tiles.is_empty() {
        return div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_color(dim)
            .child("No function symbols in this artifact.")
            .into_any_element();
    }

    let weak = cx.entity().downgrade();

    // Measure: capture bounds → push to camera.
    let measure_weak = weak.clone();
    let measure = gpui::canvas(
        move |bounds, _window, cx| {
            if let Some(entity) = measure_weak.upgrade() {
                cx.update_entity(&entity, |shell, cx| {
                    let cur = shell.coverage.camera.viewport_bounds;
                    let changed = (cur.size.width.as_f32() - bounds.size.width.as_f32()).abs()
                        + (cur.size.height.as_f32() - bounds.size.height.as_f32()).abs();
                    shell.coverage.camera.viewport_bounds = bounds;
                    if changed > 0.5 {
                        cx.notify();
                    }
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();

    let island_layer = render_island_layer(&layout, &camera, panel, border);

    let native_tile_layer = render_native_tile_layer(&layout, &camera, recording, border, cx);
    let dex_tile_layer = render_dex_tile_layer(&layout, &camera, panel, border, cx);

    // Event-handler wrapper: wheel pan / mod-wheel zoom /
    // middle-drag pan / left-drag-on-background pan.
    let wheel_weak = weak.clone();
    let down_weak = weak.clone();
    let mid_down_weak = weak.clone();
    let move_weak = weak.clone();
    let up_weak = weak.clone();

    div()
        .flex_1()
        .relative()
        .overflow_hidden()
        .child(measure)
        .child(island_layer)
        .child(native_tile_layer)
        .child(dex_tile_layer)
        .on_scroll(move |ev: &gpui::ScrollEvent, _w, cx: &mut App| {
            let Some(entity) = wheel_weak.upgrade() else {
                return;
            };
            let pos = ev.position;
            let delta = ev.delta.pixel_delta(px(20.));
            let zoom = ev.modifiers.shift || ev.modifiers.platform || ev.modifiers.control;
            cx.update_entity(&entity, |shell, cx| {
                if zoom {
                    let raw = if delta.y.as_f32().abs() > 0. {
                        delta.y.as_f32()
                    } else {
                        delta.x.as_f32()
                    };
                    shell.coverage.camera.zoom_by(pos, raw);
                } else {
                    shell
                        .coverage
                        .camera
                        .pan_by(delta.x.as_f32(), delta.y.as_f32());
                }
                cx.notify();
            });
        })
        .on_mouse_down(
            gpui::MouseButton::Left,
            move |ev: &gpui::MouseDownEvent, _w, cx: &mut App| {
                // Background drag: only fires when the tile's
                // own handler did NOT stop_propagation, so a
                // click on a tile won't start a drag here.
                let Some(entity) = down_weak.upgrade() else {
                    return;
                };
                let pos = ev.position;
                cx.update_entity(&entity, |shell, _cx| {
                    shell.coverage.camera.drag_start(pos);
                });
            },
        )
        .on_mouse_down(
            gpui::MouseButton::Middle,
            move |ev: &gpui::MouseDownEvent, _w, cx: &mut App| {
                let Some(entity) = mid_down_weak.upgrade() else {
                    return;
                };
                let pos = ev.position;
                cx.update_entity(&entity, |shell, _cx| {
                    shell.coverage.camera.drag_start(pos);
                });
            },
        )
        .on_mouse_move(move |ev: &gpui::MouseMoveEvent, _w, cx: &mut App| {
            let Some(entity) = move_weak.upgrade() else {
                return;
            };
            let pos = ev.position;
            cx.update_entity(&entity, |shell, cx| {
                if shell.coverage.camera.drag_start.is_some() {
                    shell.coverage.camera.drag_move(pos);
                    cx.notify();
                }
            });
        })
        .on_mouse_up(gpui::MouseButton::Left, {
            let up_weak = up_weak.clone();
            move |_ev: &gpui::MouseUpEvent, _w, cx: &mut App| {
                let Some(entity) = up_weak.upgrade() else {
                    return;
                };
                cx.update_entity(&entity, |shell, _cx| {
                    shell.coverage.camera.drag_end();
                });
            }
        })
        .on_mouse_up(
            gpui::MouseButton::Middle,
            move |_ev: &gpui::MouseUpEvent, _w, cx: &mut App| {
                let Some(entity) = up_weak.upgrade() else {
                    return;
                };
                cx.update_entity(&entity, |shell, _cx| {
                    shell.coverage.camera.drag_end();
                });
            },
        )
        .into_any_element()
}
