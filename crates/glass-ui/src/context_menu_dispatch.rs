//! Dispatch for right-click context-menu actions.
//!
//! The menu model intentionally stays a flat enum so menu builders can
//! append items without knowing which subsystem ultimately handles
//! them. Activation groups that flat enum by responsibility before
//! dispatching, keeping this module's top-level command router small.

use gpui::Context;

use crate::context_menu::ContextMenuItem;
use crate::{LeafId, LeafKind, LoadedBundle, Shell};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuItemCategory {
    Navigation,
    Annotation,
    Revert,
    Instrumentation,
    Script,
    Editor,
}

fn category(item: &ContextMenuItem) -> MenuItemCategory {
    match item {
        ContextMenuItem::CopyText { .. }
        | ContextMenuItem::Follow { .. }
        | ContextMenuItem::FollowInNewTab { .. }
        | ContextMenuItem::ShowCfg { .. }
        | ContextMenuItem::ShowDexCallGraph { .. }
        | ContextMenuItem::XrefsToAddress { .. }
        | ContextMenuItem::CallersOfFunction { .. }
        | ContextMenuItem::CallersOfMethod { .. }
        | ContextMenuItem::RefsToField { .. }
        | ContextMenuItem::OpenHexHere { .. }
        | ContextMenuItem::OpenSwiftType { .. }
        | ContextMenuItem::OpenObjCClass { .. } => MenuItemCategory::Navigation,
        ContextMenuItem::EditRename { .. }
        | ContextMenuItem::EditComment { .. }
        | ContextMenuItem::PickColour { .. }
        | ContextMenuItem::ClearAnnotation { .. } => MenuItemCategory::Annotation,
        ContextMenuItem::RevertDisasmEdit { .. }
        | ContextMenuItem::RevertSmaliClassEdit { .. }
        | ContextMenuItem::RevertSmaliFieldEdit { .. }
        | ContextMenuItem::RevertSmaliMethodEdit { .. } => MenuItemCategory::Revert,
        ContextMenuItem::StartTrace { .. }
        | ContextMenuItem::StopTrace { .. }
        | ContextMenuItem::StartHook { .. }
        | ContextMenuItem::StopHook { .. } => MenuItemCategory::Instrumentation,
        ContextMenuItem::ToggleScriptEnabled { .. } | ContextMenuItem::DeleteScript { .. } => {
            MenuItemCategory::Script
        }
        ContextMenuItem::EditorCut
        | ContextMenuItem::EditorPaste
        | ContextMenuItem::EditSmaliClassDeclInTemplate
        | ContextMenuItem::EditSmaliFieldInTemplate { .. }
        | ContextMenuItem::EditSmaliMethodInTemplate { .. } => MenuItemCategory::Editor,
    }
}

fn find_leaf(bundle: &LoadedBundle, predicate: impl Fn(&LeafKind) -> bool) -> Option<LeafId> {
    bundle
        .kinds
        .iter()
        .enumerate()
        .find_map(|(i, kind)| predicate(kind).then_some(LeafId(i)))
}

impl Shell {
    fn activate_navigation_menu_item(&mut self, item: ContextMenuItem, cx: &mut Context<Self>) {
        match item {
            ContextMenuItem::CopyText { text, .. } => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
            ContextMenuItem::Follow { target, .. } => {
                self.activate_follow(target, false, cx);
            }
            ContextMenuItem::FollowInNewTab { target, .. } => {
                self.activate_follow(target, true, cx);
            }
            ContextMenuItem::ShowCfg {
                artifact,
                entry_addr,
                label,
            } => {
                self.show_cfg(artifact, entry_addr, label, cx);
            }
            ContextMenuItem::ShowDexCallGraph {
                class_jni,
                method_decl,
                label,
            } => {
                self.show_dex_callgraph(class_jni, method_decl, label, cx);
            }
            ContextMenuItem::XrefsToAddress {
                artifact,
                addr,
                label,
            } => {
                self.open_xrefs_to_address(artifact, addr, label, cx);
            }
            ContextMenuItem::CallersOfFunction {
                artifact,
                entry_addr,
                label,
            } => {
                self.open_xrefs_to_address(artifact, entry_addr, label, cx);
            }
            ContextMenuItem::CallersOfMethod { method_key, label } => {
                self.open_callers_of_method(method_key, label, cx);
            }
            ContextMenuItem::RefsToField { field_ref, label } => {
                self.open_refs_to_field(field_ref, label, cx);
            }
            ContextMenuItem::OpenHexHere {
                artifact,
                section,
                addr,
                ..
            } => {
                // Open in a fresh tab rather than reusing an
                // existing Hex tab on the same section — the
                // user explicitly asked to see this address,
                // and the existing tab might be scrolled
                // elsewhere. (open_hex_in_new_tab dedupes by
                // section so we'd lose the scroll target on
                // reuse anyway.)
                self.open_hex_in_new_tab(artifact, section, addr, cx);
            }
            ContextMenuItem::OpenSwiftType {
                artifact,
                mangled_name,
                ..
            } => {
                let leaf = self.bundle().and_then(|bundle| {
                    find_leaf(bundle, |kind| {
                        matches!(
                            kind,
                            LeafKind::SwiftType {
                                artifact: a,
                                mangled_name: n,
                            } if a == &artifact && n == &mangled_name
                        )
                    })
                });
                if let Some(leaf) = leaf {
                    self.open_leaf(leaf, cx);
                }
            }
            ContextMenuItem::OpenObjCClass {
                artifact,
                class_name,
                ..
            } => {
                // Locate the existing ObjC class leaf and open it.
                // The loader populates these whenever a Mach-O
                // artifact has parseable __objc_classlist
                // metadata — if the leaf isn't there, the user
                // is on a binary that didn't yield ObjC metadata
                // and we silently no-op.
                let leaf = self.bundle().and_then(|bundle| {
                    find_leaf(bundle, |kind| {
                        matches!(
                            kind,
                            LeafKind::ObjCClass {
                                artifact: a,
                                class_name: c,
                            } if a == &artifact && c == &class_name
                        )
                    })
                });
                if let Some(leaf) = leaf {
                    self.open_leaf(leaf, cx);
                }
            }
            _ => {}
        }
    }

    fn activate_annotation_menu_item(&mut self, item: ContextMenuItem, cx: &mut Context<Self>) {
        match item {
            ContextMenuItem::EditRename {
                artifact,
                key,
                current,
                ..
            } => {
                self.begin_annotation_edit(
                    artifact,
                    key,
                    crate::AnnotationFacet::Rename,
                    current,
                    cx,
                );
            }
            ContextMenuItem::EditComment {
                artifact,
                key,
                current,
                ..
            } => {
                self.begin_annotation_edit(
                    artifact,
                    key,
                    crate::AnnotationFacet::Comment,
                    current,
                    cx,
                );
            }
            ContextMenuItem::PickColour {
                artifact,
                key,
                current,
                ..
            } => {
                self.open_colour_picker(artifact, key, current, cx);
            }
            ContextMenuItem::ClearAnnotation { artifact, key, .. } => {
                self.clear_annotation_at(artifact, key, cx);
            }
            _ => {}
        }
    }

    fn activate_revert_menu_item(&mut self, item: ContextMenuItem, cx: &mut Context<Self>) {
        match item {
            ContextMenuItem::RevertDisasmEdit {
                artifact, vaddr, ..
            } => {
                self.revert_disasm_edit(artifact, vaddr, cx);
            }
            ContextMenuItem::RevertSmaliClassEdit {
                artifact,
                class_jni,
                ..
            } => {
                self.revert_smali_class_edit(artifact, class_jni, cx);
            }
            ContextMenuItem::RevertSmaliFieldEdit {
                artifact,
                class_jni,
                field_name,
                field_signature_jni,
                ..
            } => {
                self.revert_smali_field_edit(
                    artifact,
                    class_jni,
                    field_name,
                    field_signature_jni,
                    cx,
                );
            }
            ContextMenuItem::RevertSmaliMethodEdit {
                artifact,
                class_jni,
                method_name,
                method_signature_jni,
                ..
            } => {
                self.revert_smali_method_edit(
                    artifact,
                    class_jni,
                    method_name,
                    method_signature_jni,
                    cx,
                );
            }
            _ => {}
        }
    }

    fn activate_instrumentation_menu_item(
        &mut self,
        item: ContextMenuItem,
        cx: &mut Context<Self>,
    ) {
        match item {
            ContextMenuItem::StartTrace {
                artifact,
                class_jni,
                method_name,
                method_signature_jni,
                ..
            } => {
                self.start_trace(artifact, class_jni, method_name, method_signature_jni, cx);
            }
            ContextMenuItem::StopTrace {
                artifact,
                class_jni,
                method_name,
                method_signature_jni,
                ..
            } => {
                self.stop_trace(artifact, class_jni, method_name, method_signature_jni, cx);
            }
            ContextMenuItem::StartHook {
                artifact,
                class_jni,
                method_name,
                method_signature_jni,
                ..
            } => {
                // Default action: LogOnly. User flips via the
                // Hooks dialog's Cycle button.
                self.start_hook(
                    artifact,
                    class_jni,
                    method_name,
                    method_signature_jni,
                    crate::hooks::HookAction::LogOnly,
                    cx,
                );
            }
            ContextMenuItem::StopHook {
                artifact,
                class_jni,
                method_name,
                method_signature_jni,
                ..
            } => {
                self.stop_hook(artifact, class_jni, method_name, method_signature_jni, cx);
            }
            _ => {}
        }
    }

    fn activate_script_menu_item(&mut self, item: ContextMenuItem, cx: &mut Context<Self>) {
        match item {
            ContextMenuItem::ToggleScriptEnabled {
                name,
                currently_enabled,
                ..
            } => {
                self.set_script_enabled_for_bundle(&name, !currently_enabled, cx);
            }
            ContextMenuItem::DeleteScript { name, .. } => {
                self.delete_script_and_close_tab(&name, cx);
            }
            _ => {}
        }
    }

    fn activate_editor_menu_item(&mut self, item: ContextMenuItem, cx: &mut Context<Self>) {
        match item {
            ContextMenuItem::EditorCut => {
                let cut = self
                    .active_code_editor_mut()
                    .and_then(|editor| editor.cut_selection());
                if let Some(text) = cut {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    cx.notify();
                }
            }
            ContextMenuItem::EditSmaliClassDeclInTemplate => {
                self.open_class_decl_edit(cx);
            }
            ContextMenuItem::EditSmaliFieldInTemplate { line } => {
                self.open_field_edit_for_line(&line, cx);
            }
            ContextMenuItem::EditSmaliMethodInTemplate { line } => {
                self.open_method_edit_for_line(&line, cx);
            }
            ContextMenuItem::EditorPaste => {
                let text = cx.read_from_clipboard().and_then(|item| item.text());
                if let Some(text) = text {
                    if let Some(editor) = self.active_code_editor_mut() {
                        if editor.paste_text(&text) {
                            cx.notify();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn activate_context_menu_item(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.as_ref() else {
            return;
        };
        let Some(item) = menu.items.get(index).cloned() else {
            return;
        };
        self.context_menu = None;
        match category(&item) {
            MenuItemCategory::Navigation => self.activate_navigation_menu_item(item, cx),
            MenuItemCategory::Annotation => self.activate_annotation_menu_item(item, cx),
            MenuItemCategory::Revert => self.activate_revert_menu_item(item, cx),
            MenuItemCategory::Instrumentation => self.activate_instrumentation_menu_item(item, cx),
            MenuItemCategory::Script => self.activate_script_menu_item(item, cx),
            MenuItemCategory::Editor => self.activate_editor_menu_item(item, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn artifact() -> glass_db::ArtifactId {
        glass_db::ArtifactId::from_bytes(b"context-menu-test")
    }

    #[test]
    fn category_routes_representative_dispatch_groups() {
        assert_eq!(
            category(&ContextMenuItem::CopyText {
                text: "text".to_string(),
                label: "label".into(),
            }),
            MenuItemCategory::Navigation
        );
        assert_eq!(
            category(&ContextMenuItem::EditComment {
                artifact: artifact(),
                key: glass_db::AnnotationKey::Address(0x1000),
                current: String::new(),
                label: "label".into(),
            }),
            MenuItemCategory::Annotation
        );
        assert_eq!(
            category(&ContextMenuItem::RevertDisasmEdit {
                artifact: artifact(),
                vaddr: 0x1000,
                label: "label".into(),
            }),
            MenuItemCategory::Revert
        );
        assert_eq!(
            category(&ContextMenuItem::ToggleScriptEnabled {
                name: "script".to_string(),
                currently_enabled: true,
                label: "label".into(),
            }),
            MenuItemCategory::Script
        );
        assert_eq!(
            category(&ContextMenuItem::EditorCut),
            MenuItemCategory::Editor
        );
    }
}
