//! Right-click context-menu builders and dispatcher.
//!
//! Lifted out of `shell_actions.rs` so the file stays under the
//! module-size discipline. The methods are still defined on
//! `Shell` via a sibling `impl Shell` block — Rust allows
//! multiple `impl Shell` blocks across files in the same crate,
//! so the existing call sites continue to work without renames.
//!
//! Scope: the per-surface `open_*_context_menu` constructors
//! (listing rows, smali lines, smali class headers, address
//! links, fields, method headers, smali links), plus the small
//! `close_context_menu` dismissal glue. Activation dispatch lives
//! in `context_menu_dispatch`; the action handlers themselves
//! (`activate_follow`, `show_cfg`, `open_xrefs_to_address`,
//! `begin_annotation_edit`, …) live in the relevant shell-action
//! modules.

use gpui::{Context, Pixels, SharedString};

use crate::context_menu::{ContextMenuItem, ContextMenuState};
use crate::shell_analysis::preview_string_at;
use crate::{LeafId, Shell};

impl Shell {
    /// Right-click handler invoked from a Listing row. Offers Show
    /// CFG + Callers of function when the row is inside a known
    /// symbol; a generic References to address otherwise.
    pub(crate) fn open_listing_context_menu(
        &mut self,
        artifact: glass_db::ArtifactId,
        addr: u64,
        position: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(bundle) = self.bundle() else { return };
        let covering = bundle
            .symbol_maps
            .get(&artifact)
            .and_then(|sm| sm.covering(addr));
        let mut items = Vec::new();
        // Copy the formatted listing row, if we have rendered rows
        // for the active tab and the row at `addr` exists. Lives
        // at the top so it's the first item users see.
        if let Some(copy_text) = self.copy_text_for_listing_addr(&artifact, addr) {
            items.push(ContextMenuItem::CopyText {
                text: copy_text,
                label: SharedString::from(format!("0x{addr:x}")),
            });
        }
        // 1) Top items depend on what kind of thing the click
        //    landed on:
        //    - Function symbol → Show CFG + Callers of function
        //    - Object (data) symbol → References to <name>
        //    - No covering symbol → References to 0x<addr>
        match covering {
            Some(sym) if matches!(sym.kind, glass_arch_arm::SymbolKind::Function) => {
                let label = SharedString::from(sym.display_name.clone());
                let entry_addr = sym.address;
                items.push(ContextMenuItem::ShowCfg {
                    artifact: artifact.clone(),
                    entry_addr,
                    label: label.clone(),
                });
                items.push(ContextMenuItem::CallersOfFunction {
                    artifact: artifact.clone(),
                    entry_addr,
                    label,
                });
            }
            Some(sym) => {
                // Data symbol — xrefs scoped to the symbol's
                // entry address so e.g. ADRP+ADD pairs pointing
                // at this string show up.
                items.push(ContextMenuItem::XrefsToAddress {
                    artifact: artifact.clone(),
                    addr: sym.address,
                    label: SharedString::from(sym.display_name.clone()),
                });
            }
            None => {
                // No covering symbol — but if the click landed
                // inside a recognisable data item (e.g. a C string
                // in `__cstring` with no symtab entry), use the
                // item's start address so the xref query matches
                // the address recorded by ADRP+ADD resolution.
                let (query_addr, label) =
                    match crate::listing_render::item_extent_for(bundle, &artifact, addr) {
                        Some((start, _end)) if start != addr => {
                            // Show a short string preview when it's a
                            // strings-section item the user clicked
                            // into the middle of.
                            let preview = preview_string_at(bundle, &artifact, start);
                            let label_text = match preview {
                                Some(s) => format!("\"{s}\""),
                                None => format!("0x{start:x}"),
                            };
                            (start, SharedString::from(label_text))
                        }
                        Some((start, _end)) => {
                            let preview = preview_string_at(bundle, &artifact, start);
                            let label_text = match preview {
                                Some(s) => format!("\"{s}\""),
                                None => format!("0x{start:x}"),
                            };
                            (start, SharedString::from(label_text))
                        }
                        None => (addr, SharedString::from(format!("0x{addr:x}"))),
                    };
                items.push(ContextMenuItem::XrefsToAddress {
                    artifact: artifact.clone(),
                    addr: query_addr,
                    label,
                });
            }
        }
        // 1b) Open the same address as a hex view. Useful when the
        // typed-assembly editor can't express what the user wants
        // (custom byte sequences, padding NOPs, encodings the
        // grammar doesn't cover yet). The hex tab dedupes by
        // section, so a section's hex view + listing view can
        // coexist as two tabs.
        if let Some(section) = bundle.text_section_for_addr(&artifact, addr) {
            items.push(ContextMenuItem::OpenHexHere {
                artifact: artifact.clone(),
                section: section.to_string(),
                addr,
                label: SharedString::from(format!("0x{addr:x}")),
            });
        }
        // 2) Annotation items. Always address-keyed: the user
        //    right-clicked a specific row, so that row is the
        //    intent. Function-level tagging is still possible —
        //    just right-click the function's entry row (its
        //    address is the same one the SymbolHeader covers).
        let (annot_key, annot_label) = (
            glass_db::AnnotationKey::Address(addr),
            format!("0x{addr:x}"),
        );
        let existing = bundle
            .annotations
            .get(&artifact)
            .and_then(|idx| match &annot_key {
                glass_db::AnnotationKey::Address(a) => idx.at_address(*a),
                glass_db::AnnotationKey::Symbol(s) => idx.at_symbol(s),
                glass_db::AnnotationKey::Class(c) => idx.at_class(c),
                glass_db::AnnotationKey::Method(c, m) => idx.at_method(&format!("{c}->{m}")),
                glass_db::AnnotationKey::MethodLine(c, m, line) => {
                    idx.at_method_line(&format!("{c}->{m}"), *line)
                }
                glass_db::AnnotationKey::OpIndex {
                    class_jni,
                    method_decl,
                    op_index,
                } => idx.at_op_index(&format!("{class_jni}->{method_decl}"), *op_index),
            })
            .cloned()
            .unwrap_or_default();
        let comment_label = if existing.comment.is_some() {
            "Edit comment…"
        } else {
            "Add comment…"
        };
        items.push(ContextMenuItem::EditComment {
            artifact: artifact.clone(),
            key: annot_key.clone(),
            current: existing.comment.clone().unwrap_or_default(),
            label: SharedString::from(comment_label),
        });
        items.push(ContextMenuItem::PickColour {
            artifact: artifact.clone(),
            key: annot_key.clone(),
            current: existing.colour,
            label: SharedString::from("Set colour…"),
        });
        // 3) Revert staged disasm edit, if any.
        let has_edit = bundle.edits.get(&artifact, addr).is_some();
        if has_edit {
            items.push(ContextMenuItem::RevertDisasmEdit {
                artifact: artifact.clone(),
                vaddr: addr,
                label: SharedString::from(format!("Revert change ({annot_label})")),
            });
        }
        if !existing.is_empty() {
            items.push(ContextMenuItem::ClearAnnotation {
                artifact,
                key: annot_key,
                label: SharedString::from(format!("Clear annotation ({annot_label})")),
            });
        }
        self.context_menu = Some(ContextMenuState { position, items });
        cx.notify();
    }
    pub(crate) fn open_link_context_menu(
        &mut self,
        artifact: glass_db::ArtifactId,
        section: String,
        addr: u64,
        is_data: bool,
        display: String,
        position: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        use crate::context_menu::FollowTarget;
        let label = SharedString::from(display);
        let target = if is_data {
            FollowTarget::Hex {
                artifact: artifact.clone(),
                section: section.clone(),
                addr,
            }
        } else {
            FollowTarget::Listing {
                artifact: artifact.clone(),
                section: section.clone(),
                addr,
            }
        };
        let mut items = vec![
            ContextMenuItem::CopyText {
                text: label.to_string(),
                label: label.clone(),
            },
            ContextMenuItem::Follow {
                target: target.clone(),
                label: label.clone(),
            },
            ContextMenuItem::FollowInNewTab {
                target,
                label: label.clone(),
            },
        ];
        // Add Show CFG + Callers of function when the address has a
        // covering function in a text section; otherwise add a
        // generic References to address item.
        if !is_data {
            if let Some(bundle) = self.bundle() {
                if let Some(sym) = bundle
                    .symbol_maps
                    .get(&artifact)
                    .and_then(|sm| sm.covering(addr))
                {
                    items.push(ContextMenuItem::ShowCfg {
                        artifact: artifact.clone(),
                        entry_addr: sym.address,
                        label: SharedString::from(sym.display_name.clone()),
                    });
                    items.push(ContextMenuItem::CallersOfFunction {
                        artifact: artifact.clone(),
                        entry_addr: sym.address,
                        label: SharedString::from(sym.display_name.clone()),
                    });
                    // If the covering symbol is an ObjC method IMP
                    // (synthesised by the symbol_map pass-6), offer
                    // a jump to the class viewer for that class.
                    // The persistence-stable class_name key on the
                    // leaf uses the raw (mangled) form, so look up
                    // the leaf by `(artifact, raw_class_from_name)`
                    // — derived from the symbol's `name` field.
                    if let Some(raw_class) = parse_objc_class_from_symbol(&sym.name) {
                        let pretty = glass_arch_arm::objc_format::pretty_class_name(raw_class);
                        items.push(ContextMenuItem::OpenObjCClass {
                            artifact: artifact.clone(),
                            class_name: raw_class.to_string(),
                            label: SharedString::from(pretty),
                        });
                    }
                    // Swift equivalent: if the covering symbol was
                    // synthesised by the Swift pass — either a
                    // metadata accessor or a vtable slot — extract
                    // the mangled type name and offer a jump to
                    // the type viewer.
                    if let Some(raw_type) = parse_swift_type_from_symbol(&sym.name) {
                        let pretty = glass_arch_arm::swift_format::pretty_swift_type_name(raw_type);
                        items.push(ContextMenuItem::OpenSwiftType {
                            artifact: artifact.clone(),
                            mangled_name: raw_type.to_string(),
                            label: SharedString::from(pretty),
                        });
                    }
                } else {
                    items.push(ContextMenuItem::XrefsToAddress {
                        artifact: artifact.clone(),
                        addr,
                        label: label.clone(),
                    });
                }
            }
        } else {
            // Hex target — references to that byte (often a string
            // literal or data pointer).
            items.push(ContextMenuItem::XrefsToAddress {
                artifact: artifact.clone(),
                addr,
                label: label.clone(),
            });
        }
        self.context_menu = Some(ContextMenuState { position, items });
        cx.notify();
    }
    pub(crate) fn open_smali_link_context_menu(
        &mut self,
        leaf: LeafId,
        line: usize,
        method_key: Option<String>,
        display: String,
        position: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        use crate::context_menu::FollowTarget;
        let label = SharedString::from(display);
        let target = FollowTarget::SmaliMethod { leaf, line };
        let mut items = vec![
            ContextMenuItem::CopyText {
                text: label.to_string(),
                label: label.clone(),
            },
            ContextMenuItem::Follow {
                target: target.clone(),
                label: label.clone(),
            },
            ContextMenuItem::FollowInNewTab {
                target,
                label: label.clone(),
            },
        ];
        if let Some(key) = method_key {
            items.push(ContextMenuItem::CallersOfMethod {
                method_key: key,
                label,
            });
        }
        self.context_menu = Some(ContextMenuState { position, items });
        cx.notify();
    }

    pub(crate) fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.is_some() {
            self.context_menu = None;
            cx.notify();
        }
    }
}

/// Extract the class name from an ObjC method symbol name
/// (`-[Class selector:]` / `+[Class selector:]`). For category
/// methods (`-[Base(Cat) sel]`) the returned slice includes the
/// parens — that's the form the loader uses as the persistence
/// key for the category leaf, so the lookup matches.
///
/// Returns `None` for names that don't look like ObjC IMP
/// symbols. The class name is returned as a slice of the input
/// (raw / possibly mangled), since the caller decides whether
/// to demangle for display.
fn parse_objc_class_from_symbol(name: &str) -> Option<&str> {
    let rest = name
        .strip_prefix("-[")
        .or_else(|| name.strip_prefix("+["))?;
    // Class part runs to the space before the selector. (Selectors
    // can't contain spaces; categories' parens come before the
    // space, so they're included in the class part.)
    let space = rest.find(' ')?;
    Some(&rest[..space])
}

/// Extract the raw Swift mangled-name from a symbol synthesised by
/// the Swift pass in `glass_arch_arm::symbol_map`. Recognises both
/// shapes the synthesis emits:
///
///   * `type metadata accessor for <raw>` — produced for each
///     type's metadata-accessor function.
///   * `<raw>.vtable[<n>]` — produced for each vtable slot.
///
/// Returns the raw mangled-name slice (the same string used as the
/// persistence key on `LeafKind::SwiftType`), or `None` for symbols
/// that don't match either shape.
fn parse_swift_type_from_symbol(name: &str) -> Option<&str> {
    const META_PREFIX: &str = "type metadata accessor for ";
    if let Some(rest) = name.strip_prefix(META_PREFIX) {
        return Some(rest);
    }
    // `<raw>.vtable[<n>]` — `<raw>` may itself contain dots
    // (`module.Type`), so split on the last `.vtable[` literal.
    if let Some(idx) = name.rfind(".vtable[") {
        if name.ends_with(']') {
            return Some(&name[..idx]);
        }
    }
    None
}

#[cfg(test)]
mod swift_symbol_parse_tests {
    use super::parse_swift_type_from_symbol;

    #[test]
    fn parse_metadata_accessor() {
        assert_eq!(
            parse_swift_type_from_symbol("type metadata accessor for blackjack.ContentView"),
            Some("blackjack.ContentView"),
        );
    }

    #[test]
    fn parse_vtable_slot() {
        assert_eq!(
            parse_swift_type_from_symbol("blackjack.ContentView.vtable[3]"),
            Some("blackjack.ContentView"),
        );
    }

    #[test]
    fn non_swift_symbol_returns_none() {
        assert_eq!(parse_swift_type_from_symbol("-[NSString length]"), None);
        assert_eq!(parse_swift_type_from_symbol("sub_1000"), None);
    }
}
