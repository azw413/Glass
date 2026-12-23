//! Root `Shell` render implementation and full-window overlays.
//!
//! Kept separate from `shell_render.rs`, which contains reusable render
//! helpers for individual shell regions. This module composes those regions
//! into the final window tree.

use gpui::{div, prelude::*, px, rgb, Context, Render, SharedString, Window};

use crate::*;

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Publish the active theme so leaf renderers can reach it without
        // every render fn taking a `&Theme` parameter.
        theme::set_active(&self.theme);
        // Theme-derived shell colours. `bg` includes the per-bundle
        // window tint so each window stands out from the others.
        let bg = self.theme.window_bg(self.window_tint);
        let panel = self.theme.shell.panel.rgba();
        let border = self.theme.shell.border.rgba();
        let fg = self.theme.shell.text.rgba();
        let dim = self.theme.shell.text_dim.rgba();
        let accent = self.theme.shell.accent.rgba();
        let hover_bg = self.theme.hovers.standard.rgba();

        let header_text: String = match &self.state {
            ShellState::Ready(b) => b.title.clone(),
            ShellState::Loading => self
                .progress
                .as_ref()
                .and_then(|p| {
                    p.lock()
                        .ok()
                        .map(|p| format!("Glass — Loading {}", p.label))
                })
                .unwrap_or_else(|| "Glass — Loading…".to_string()),
            ShellState::Error(_) => "Glass — load failed".to_string(),
            ShellState::Empty => "Glass — no bundle loaded".to_string(),
        };
        // Push the same string to the OS window title so the Window
        // menu (and Dock tooltip, and Mission Control card) reads
        // "Glass — …" rather than the binary's lower-case executable
        // name. set_window_title is cheap and idempotent at the
        // platform level, so calling it every render is fine.
        window.set_window_title(&header_text);

        let header = div()
            .h(px(28.))
            .flex_shrink_0()
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(border)
            .bg(panel)
            .text_sm()
            .text_color(dim)
            // In-window menu bar — only off macOS, where gpui draws no
            // native menu bar. macOS keeps its native bar.
            .children(if cfg!(target_os = "macos") {
                None
            } else {
                Some(app_menu::render_menu_bar(self, fg, hover_bg, cx))
            })
            .child(div().flex_1().child(header_text))
            // Search affordance — clicking is equivalent to ⌘F.
            .child(
                div()
                    .id("palette-icon")
                    .px_3()
                    .h(px(24.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .rounded_sm()
                    .text_sm()
                    .text_color(fg)
                    .border_1()
                    .border_color(border)
                    .hover(|s| s.bg(hover_bg))
                    .cursor_pointer()
                    .child("Search")
                    .child(div().text_xs().text_color(dim).child("⌘F"))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _ev, window, cx| {
                            this.toggle_palette(window, cx);
                        }),
                    ),
            );
        // Annotations toggle — same chip style as Search. Renders
        // a small dot in the brand colour when the pane is open so
        // the on/off state reads at a glance.
        let header = if matches!(self.state, ShellState::Ready(_)) {
            let pane_open = self.annotations_pane_open;
            header.child(
                div()
                    .id("annotations-icon")
                    .px_3()
                    .h(px(24.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .rounded_sm()
                    .text_sm()
                    .text_color(fg)
                    .border_1()
                    .border_color(border)
                    .hover(|s| s.bg(rgb(0x36363c)))
                    .cursor_pointer()
                    .child("Annotations")
                    .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(if pane_open {
                        accent
                    } else {
                        hover_bg
                    }))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _ev, _w, cx| {
                            if this.annotations_pane_open {
                                this.close_annotations_pane(cx);
                            } else {
                                this.open_annotations_pane(cx);
                            }
                        }),
                    ),
            )
        } else {
            header
        };
        // Device picker chip — sits to the left of the Edit File
        // affordance so it's always present, regardless of which
        // tab is active. Driven by the background poll task in
        // app.rs::spawn_device_poll.
        let header = header.child(device_picker::render_chip(self, fg, dim, cx));

        // Staged-edits chip. Only renders when the loaded bundle
        // has at least one staged edit; clicking opens the
        // Changes dialog (same as ⌘E).
        let edit_count = self
            .bundle()
            .map(|b| {
                b.edits.len() + b.smali_edits.len() + b.plist_edits.len() + b.manifest_edits.len()
            })
            .unwrap_or(0);
        let header = if edit_count > 0 {
            header.child(
                div()
                    .id("changes-icon")
                    .px_3()
                    .h(px(24.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .rounded_sm()
                    .text_sm()
                    .text_color(fg)
                    .border_1()
                    .border_color(self.theme.state.committed_change.rgba())
                    .bg(self.theme.state.committed_bg.rgba())
                    .hover(|s| s.bg(self.theme.state.committed_hover.rgba()))
                    .cursor_pointer()
                    .child(SharedString::from(format!(
                        "{edit_count} change{}",
                        if edit_count == 1 { "" } else { "s" }
                    )))
                    .child(div().text_xs().text_color(dim).child("⌘E"))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _ev, _w, cx| {
                            this.open_changes_dialog(cx);
                        }),
                    ),
            )
        } else {
            header
        };

        // Window-tint swatches. Five small dots; clicking sets
        // `self.window_tint`, which selects which entry of the
        // active theme's `window_tints` array tints the window
        // background. Slot 0 is the neutral baseline. Persisted on
        // the BundleRecord, so each window remembers its tint.
        let current_slot = self.window_tint;
        let theme_for_swatch = self.theme.clone();
        let header = {
            let mut row = div().flex().flex_row().items_center().gap_1().px_2();
            for slot in 0u8..5 {
                // The on-window tints are near-black and unreadable at
                // 14px. Use a punched-up preview instead so the user
                // can tell the slots apart in the picker.
                let tint = theme_for_swatch.swatch_preview(slot);
                let is_sel = slot == current_slot;
                let border_color = if is_sel { accent } else { border };
                row = row.child(
                    div()
                        .id(("window-tint-swatch", slot as usize))
                        .w(px(14.))
                        .h(px(14.))
                        .rounded_full()
                        .bg(tint)
                        .border_1()
                        .border_color(border_color)
                        .cursor_pointer()
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _ev, _w, cx| {
                                this.set_window_tint(slot, cx);
                            }),
                        ),
                );
            }
            header.child(row)
        };

        let body = match &self.state {
            ShellState::Ready(bundle) => {
                let bundle = bundle.clone();
                self.render_two_pane(bundle, cx, panel, border, fg, dim, accent)
                    .into_any_element()
            }
            ShellState::Loading => self
                .render_loading(panel, border, fg, dim, accent)
                .into_any_element(),
            ShellState::Error(msg) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(self.theme.errors.highlight.rgba())
                .child(format!("Load failed: {msg}"))
                .into_any_element(),
            // No native menu bar exists on Linux (gpui only renders
            // the app menu on macOS), so the empty state must offer
            // its own way in: a clickable Open button that dispatches
            // the same OpenFile action the menu / shortcut use.
            ShellState::Empty => {
                let open_hint = if cfg!(target_os = "macos") {
                    "⌘O"
                } else {
                    "Ctrl+O"
                };
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_4()
                    .text_color(dim)
                    .child("No bundle loaded")
                    .child(
                        div()
                            .id("empty-open")
                            .px_4()
                            .py_2()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .rounded_md()
                            .border_1()
                            .border_color(border)
                            .bg(panel)
                            .text_color(fg)
                            .hover(|s| s.bg(hover_bg))
                            .cursor_pointer()
                            .child("Open file…")
                            .child(div().text_xs().text_color(dim).child(open_hint))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|_this, _ev, window, cx| {
                                    window.dispatch_action(Box::new(OpenFile), cx);
                                }),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim)
                            .child("or pass a path: glass <file.apk|file.ipa>"),
                    )
                    .into_any_element()
            }
        };

        let palette_overlay: Option<gpui::AnyElement> = if self.palette.open {
            Some(
                self.render_palette(panel, border, fg, dim, accent, cx)
                    .into_any_element(),
            )
        } else {
            None
        };

        let viewport = window.viewport_size();
        let context_menu_overlay: Option<gpui::AnyElement> =
            self.context_menu.as_ref().map(|menu| {
                self.render_context_menu(menu, viewport, panel, border, fg, accent, cx)
                    .into_any_element()
            });

        let colour_picker_overlay: Option<gpui::AnyElement> =
            self.editing.colour_picker.as_ref().map(|state| {
                colour_picker::render_colour_picker(state, panel, border, fg, cx).into_any_element()
            });

        let changes_overlay: Option<gpui::AnyElement> = if self.changes_dialog_open {
            Some(changes_dialog::render_changes_dialog(
                self, panel, border, fg, dim, accent, cx,
            ))
        } else {
            None
        };

        let injection_overlay: Option<gpui::AnyElement> =
            self.device.injection_dialog.as_ref().map(|state| {
                injection_dialog::render_injection_dialog(
                    self, state, panel, border, fg, dim, accent, cx,
                )
            });

        let injection_progress_overlay: Option<gpui::AnyElement> =
            self.device.injection_progress.as_ref().map(|progress| {
                injection_dialog::render_injection_progress(
                    progress, panel, border, fg, dim, accent, cx,
                )
            });

        let frida_server_install_overlay: Option<gpui::AnyElement> =
            self.device.frida_server_install.as_ref().map(|progress| {
                frida_server_install::render_frida_server_install(
                    progress, panel, border, fg, dim, accent, cx,
                )
            });

        let export_progress_overlay: Option<gpui::AnyElement> = if self.export_in_progress {
            Some(render_export_progress(panel, border, fg, dim))
        } else {
            None
        };

        let string_edit_overlay: Option<gpui::AnyElement> = self
            .editing
            .hex
            .as_ref()
            .filter(|e| e.kind == HexEditKind::String)
            .map(|state| string_edit_popover::render(state, panel, border, fg, dim, cx));

        let class_decl_overlay: Option<gpui::AnyElement> =
            self.editing.class_decl.as_ref().map(|state| {
                let annotations =
                    self.class_annotation_summaries(&state.artifact, &state.class_jni);
                class_decl_popover::render(state, &annotations, panel, border, fg, dim, accent, cx)
            });

        let field_edit_overlay: Option<gpui::AnyElement> =
            self.editing.field.as_ref().map(|state| {
                let annotations = self.field_annotation_summaries(
                    &state.artifact,
                    &state.class_jni,
                    &state.original_name,
                    &state.original_signature_jni,
                );
                field_popover::render(state, &annotations, panel, border, fg, dim, accent, cx)
            });

        let method_edit_overlay: Option<gpui::AnyElement> =
            self.editing.method.as_ref().map(|state| {
                let annotations = self.method_annotation_summaries(
                    &state.artifact,
                    &state.class_jni,
                    &state.original_name,
                    &state.original_signature_jni,
                );
                method_popover::render(state, &annotations, panel, border, fg, dim, accent, cx)
            });

        let annotation_overlay: Option<gpui::AnyElement> = self
            .editing
            .annotation_stack
            .as_ref()
            .filter(|s| !s.frames.is_empty())
            .map(|stack| annotation_popover::render(stack, panel, border, fg, dim, accent, cx));

        let disasm_edit_suggestions_overlay: Option<gpui::AnyElement> = self
            .editing
            .disasm
            .as_ref()
            .filter(|e| !e.suggestions.is_empty())
            .map(|state| render_disasm_edit_suggestions(state, panel, border, dim, cx));

        let op_edit_suggestions_overlay: Option<gpui::AnyElement> = self
            .editing
            .op
            .as_ref()
            .filter(|e| !e.suggestions.is_empty())
            .map(|state| op_editor::render_suggestions(state, panel, border, dim, cx));

        let about_overlay: Option<gpui::AnyElement> = if self.about_open {
            Some(about::render_about(panel, border, fg, dim, cx))
        } else {
            None
        };

        let mut root = div()
            .id("glass-root")
            .track_focus(&self.focus_handle)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(bg)
            .text_color(fg)
            .font_family("Menlo")
            // Cmd-F toggles. Bound globally so it works whatever pane
            // has focus.
            .on_action(cx.listener(|this, _: &TogglePalette, window, cx| {
                this.toggle_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PaletteClose, _w, cx| {
                this.route_escape_key(cx);
            }))
            .on_action(cx.listener(|this, _: &PaletteUp, _w, cx| {
                this.route_vertical_key("up", -1, cx);
            }))
            .on_action(cx.listener(|this, _: &PaletteDown, _w, cx| {
                this.route_vertical_key("down", 1, cx);
            }))
            .on_action(cx.listener(|this, _: &ListingPageUp, _w, cx| {
                this.route_page_scroll_key(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &ListingPageDown, _w, cx| {
                this.route_page_scroll_key(1, cx);
            }))
            .on_action(cx.listener(|this, _: &HexCursorLeft, _w, cx| {
                this.route_hex_cursor_key("left", -1, cx);
            }))
            .on_action(cx.listener(|this, _: &HexCursorRight, _w, cx| {
                this.route_hex_cursor_key("right", 1, cx);
            }))
            // ⌘1 / ⌘2 switch palette modes when the palette is
            // open. Only the palette-open guard prevents the
            // chord from firing in other contexts.
            .on_action(cx.listener(|this, _: &PaletteModeText, _w, cx| {
                if this.palette.open {
                    this.palette_set_mode_text(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PaletteModeBinary, _w, cx| {
                if this.palette.open {
                    this.palette_set_mode_binary(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleChangesDialog, _w, cx| {
                this.toggle_changes_dialog(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCoverageMap, _w, cx| {
                this.open_coverage_map(cx);
            }))
            .on_action(cx.listener(|this, _: &ClassDeclCommit, _w, cx| {
                this.commit_class_decl_edit(cx);
            }))
            .on_action(cx.listener(|this, _: &ClassDeclCancel, _w, cx| {
                this.cancel_class_decl_edit(cx);
            }))
            .on_action(cx.listener(|this, _: &FieldCommit, _w, cx| {
                this.commit_field_edit(cx);
            }))
            .on_action(cx.listener(|this, _: &FieldCancel, _w, cx| {
                this.cancel_field_edit(cx);
            }))
            .on_action(cx.listener(|this, _: &MethodCommit, _w, cx| {
                this.commit_method_edit(cx);
            }))
            .on_action(cx.listener(|this, _: &MethodCancel, _w, cx| {
                this.cancel_method_edit(cx);
            }))
            // Enter activates the palette when it's open. Bound
            // globally because the action keymap consumes Enter
            // before our on_key_down listener has a chance to see it.
            .on_action(cx.listener(|this, _: &PaletteActivate, _w, cx| {
                this.route_activate_key(cx);
            }))
            // Capture printable keystrokes for the palette query when
            // it's open. gpui doesn't have a turnkey text input for
            // arbitrary unicode in this revision — this is enough
            // for the palette.
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _w, cx| {
                this.route_key_down(ev, cx);
            }))
            // Window-wide mouse tracking for the debug-dock
            // resize gesture. The 6px handle moves with the
            // dock during a drag — a flick that exceeded
            // 6px/event used to leave the pointer outside its
            // hit zone and drop the gesture. Listening here
            // (the root spans the whole window) lets the
            // pointer travel freely; `debug_dock_resize_anchor`
            // gates the handlers so they're no-ops outside a
            // drag.
            .on_mouse_move(cx.listener(|shell, ev: &gpui::MouseMoveEvent, _w, cx| {
                if shell.device.dock_resize_anchor.is_some()
                    && ev.pressed_button == Some(gpui::MouseButton::Left)
                {
                    shell.update_dock_resize(ev.position.y, cx);
                }
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|shell, _ev, _w, cx| {
                    if shell.device.dock_resize_anchor.is_some() {
                        shell.finish_dock_resize(cx);
                    }
                }),
            )
            .child(header)
            .child(body);
        // Snapshot once and share between the dock + dialog.
        let traces: Vec<traces::TraceEntry> = self
            .bundle()
            .map(|b| b.traces.entries().iter().map(|&e| e.clone()).collect())
            .unwrap_or_default();
        if let Some(dock_state) = self.device.dock.as_ref() {
            root = root.child(debug_dock::render_debug_dock(
                dock_state, &traces, panel, border, fg, dim, accent, cx,
            ));
        }
        if self.device.traces_open {
            root = root.child(traces_dialog::render_traces_dialog(
                &traces, panel, border, fg, dim, accent, cx,
            ));
        }
        if self.device.hooks_open {
            let hooks: Vec<hooks::HookEntry> = self
                .bundle()
                .map(|b| b.hooks.entries().iter().map(|&e| e.clone()).collect())
                .unwrap_or_default();
            root = root.child(hooks_dialog::render_hooks_dialog(
                &hooks, panel, border, fg, dim, accent, cx,
            ));
        }
        if let Some(o) = palette_overlay {
            root = root.child(o);
        }
        if let Some(o) = context_menu_overlay {
            root = root.child(o);
        }
        if let Some(o) = colour_picker_overlay {
            root = root.child(o);
        }
        if let Some(o) = about_overlay {
            root = root.child(o);
        }
        if let Some(o) = changes_overlay {
            root = root.child(o);
        }
        if let Some(o) = injection_overlay {
            root = root.child(o);
        }
        if let Some(o) = injection_progress_overlay {
            root = root.child(o);
        }
        if let Some(o) = frida_server_install_overlay {
            root = root.child(o);
        }
        if let Some(o) = export_progress_overlay {
            root = root.child(o);
        }
        if let Some(o) = string_edit_overlay {
            root = root.child(o);
        }
        if let Some(o) = class_decl_overlay {
            root = root.child(o);
        }
        if let Some(o) = field_edit_overlay {
            root = root.child(o);
        }
        if let Some(o) = method_edit_overlay {
            root = root.child(o);
        }
        if let Some(o) = annotation_overlay {
            root = root.child(o);
        }
        if let Some(o) = disasm_edit_suggestions_overlay {
            root = root.child(o);
        }
        if let Some(o) = op_edit_suggestions_overlay {
            root = root.child(o);
        }
        if self.device.picker_open {
            root = root.child(device_picker::render_dropdown(
                self, panel, border, fg, dim, accent, cx,
            ));
        }
        // In-window app-menu dropdown (off macOS). Rendered last so it
        // sits above all other chrome.
        if let Some(o) =
            app_menu::render_dropdown(self, panel, border, fg, dim, accent, hover_bg, cx)
        {
            root = root.child(o);
        }
        root
    }
}

#[derive(Clone)]
pub(crate) enum RowAction {
    Toggle(Vec<usize>),
    Select(LeafId),
}

/// Centred modal saying "Saving patched bundle…". Renders while
/// `Shell::export_in_progress` is true; the click backdrop is
/// inert (no cancel — the re-pack runs uninterruptibly on the
/// background executor). The bar is indeterminate: a shorter
/// coloured chunk slides left↔right inside a track on a 1.4 s
/// loop driven by wall-clock time. Shell's animation pump
/// re-renders at ~30 fps so the position updates smoothly.
fn render_export_progress(
    panel: gpui::Rgba,
    border: gpui::Rgba,
    fg: gpui::Rgba,
    dim: gpui::Rgba,
) -> gpui::AnyElement {
    use gpui::prelude::*;
    const TRACK_WIDTH: f32 = 320.;
    const CHUNK_WIDTH: f32 = 96.;
    const PERIOD_MS: f32 = 1400.;
    // Wall-clock-driven oscillator in [0, 1] with triangle wave
    // so the chunk pauses briefly at each end.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f32)
        .unwrap_or(0.);
    let t = (now_ms % PERIOD_MS) / PERIOD_MS; // 0..1
    let triangle = if t < 0.5 { t * 2. } else { (1. - t) * 2. }; // 0..1..0
    let chunk_x = triangle * (TRACK_WIDTH - CHUNK_WIDTH);
    let card = gpui::div()
        .id("export-progress-card")
        .w(gpui::px(360.))
        .bg(panel)
        .border_1()
        .border_color(border)
        .rounded_md()
        .shadow_lg()
        .p_5()
        .flex()
        .flex_col()
        .gap_3()
        .occlude()
        .child(
            gpui::div()
                .text_lg()
                .text_color(fg)
                .child(gpui::SharedString::from("Saving patched bundle…")),
        )
        .child(
            gpui::div()
                .text_xs()
                .text_color(dim)
                .child(gpui::SharedString::from(
                    "Re-serialising native artifacts and re-packing the archive.",
                )),
        )
        .child(
            // Track + sliding chunk. The track is full-width and
            // the chunk is positioned absolutely inside it; the
            // outer wrapper supplies a relative anchor.
            gpui::div()
                .relative()
                .w(gpui::px(TRACK_WIDTH))
                .h(gpui::px(6.))
                .rounded_sm()
                .bg(theme::current().shell.panel_alt.rgba())
                .child(
                    gpui::div()
                        .absolute()
                        .left(gpui::px(chunk_x))
                        .top(gpui::px(0.))
                        .w(gpui::px(CHUNK_WIDTH))
                        .h(gpui::px(6.))
                        .rounded_sm()
                        .bg(theme::current().shell.accent.rgba()),
                ),
        )
        .on_mouse_down(gpui::MouseButton::Left, |_ev, _w, cx: &mut gpui::App| {
            cx.stop_propagation();
        });
    gpui::div()
        .absolute()
        .inset_0()
        .bg(theme::current().modals.overlay_dark.rgba())
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .child(card)
        .into_any_element()
}

/// Suggestions panel for the active disasm edit. Renders at
/// top-right of the window (out of the way of the listing
/// itself). Up/Down navigates, Tab commits the highlight; key
/// handling lives in Shell::disasm_edit_handle_key.
fn render_disasm_edit_suggestions(
    state: &DisasmEditState,
    panel: gpui::Rgba,
    border: gpui::Rgba,
    dim: gpui::Rgba,
    cx: &mut Context<Shell>,
) -> gpui::AnyElement {
    use gpui::prelude::*;
    let selected = state.suggestion_selected;
    let mut list = gpui::div()
        .id("disasm-edit-suggestions")
        .w(px(420.))
        .bg(panel)
        .border_1()
        .border_color(border)
        .rounded_sm()
        .shadow_lg()
        .flex()
        .flex_col()
        .occlude()
        // Eat clicks on the panel itself so the parent overlay
        // doesn't intercept; per-row clickers run on top.
        .on_mouse_down(gpui::MouseButton::Left, |_ev, _w, cx: &mut gpui::App| {
            cx.stop_propagation();
        });
    let header_text = match state.suggestions.first().map(|s| s.kind) {
        Some(EditSuggestionKind::Mnemonic) => "Mnemonics  (Tab to insert)",
        Some(EditSuggestionKind::Symbol) => "Symbols  (Tab to insert)",
        Some(EditSuggestionKind::Register) => "Registers  (Tab to insert)",
        None => "Suggestions",
    };
    list = list.child(
        gpui::div()
            .px_2()
            .py_1()
            .text_xs()
            .text_color(dim)
            .border_b_1()
            .border_color(border)
            .child(SharedString::from(header_text)),
    );
    for (i, sugg) in state.suggestions.iter().enumerate().take(12) {
        let is_sel = i == selected;
        let t = theme::current();
        let bg = if is_sel {
            t.modals.palette_selected.rgba()
        } else {
            gpui::rgba(0x00000000)
        };
        let label_color = if is_sel {
            t.shell.text_bright.rgba()
        } else {
            t.shell.text.rgba()
        };
        list = list.child(
            gpui::div()
                .id(("suggestion-row", i))
                .px_2()
                .py_1()
                .bg(bg)
                .flex()
                .flex_row()
                .gap_3()
                .cursor_pointer()
                .hover(|s| s.bg(theme::current().modals.palette_hover.rgba()))
                .child(
                    gpui::div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_color(label_color)
                        .font_family("Courier New")
                        .child(sugg.label.clone()),
                )
                .child(
                    gpui::div()
                        .text_xs()
                        .text_color(theme::current().disasm.address.rgba())
                        .child(sugg.detail.clone()),
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _w, cx| {
                        this.click_disasm_suggestion(i, cx);
                    }),
                ),
        );
    }
    gpui::div()
        .absolute()
        .top(px(72.))
        .right(px(20.))
        .child(list)
        .into_any_element()
}
