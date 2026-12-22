use crate::search::SearchJump;
use crate::{LoadedBundle, SearchEntry};

/// Best-effort short ASCII preview of the string at `addr`, used
/// as the chip label for "References to ..." menu items pointing
/// at strings-section addresses. Returns `None` when the address
/// isn't in a strings section, when the byte before the address
/// isn't a NUL (i.e. it's mid-string), or when the string is
/// non-printable.
pub(crate) fn preview_string_at(
    bundle: &LoadedBundle,
    artifact: &glass_db::ArtifactId,
    addr: u64,
) -> Option<String> {
    let section_name = bundle.data_section_for_addr(artifact, addr)?;
    let section = bundle
        .data_sections
        .get(&(artifact.clone(), section_name.to_string()))?;
    let off = addr.checked_sub(section.base)? as usize;
    if off >= section.bytes.len() {
        return None;
    }
    let end = section.bytes[off..]
        .iter()
        .position(|&b| b == 0)
        .map(|p| off + p)
        .unwrap_or(section.bytes.len());
    let raw = &section.bytes[off..end];
    if raw.is_empty() || !raw.iter().all(|&b| (0x20..=0x7e).contains(&b)) {
        return None;
    }
    let s = std::str::from_utf8(raw).ok()?;
    Some(if s.len() > 40 {
        format!("{}…", &s[..40])
    } else {
        s.to_string()
    })
}

// ---- Xref → SearchEntry adapters ------------------------------------------
//
// These convert raw xref-index hits into displayable palette
// SearchEntries — same data shape as the bundle-wide cmd-F results,
// so the existing palette filter / activate machinery handles them.

pub(crate) fn build_native_xref_entries(
    bundle: &LoadedBundle,
    artifact: &glass_db::ArtifactId,
    target_addr: u64,
    idx: &crate::xref::NativeXrefs,
) -> Vec<SearchEntry> {
    let Some(per_art) = idx.get(artifact) else {
        return Vec::new();
    };
    let Some(sites) = per_art.get(&target_addr) else {
        return Vec::new();
    };
    sites
        .iter()
        .filter_map(|&site| {
            let section = bundle.text_section_for_addr(artifact, site)?;
            let sym = bundle
                .symbol_maps
                .get(artifact)
                .and_then(|sm| sm.covering(site));
            let display = match sym {
                Some(s) if s.address == site => s.display_name.clone(),
                Some(s) => format!("{}+0x{:x}", s.display_name, site - s.address),
                None => format!("0x{:x}", site),
            };
            let chip = format!("{section} · 0x{site:x}");
            Some(SearchEntry {
                display,
                chip,
                kind_glyph: "→",
                jump: SearchJump::Listing {
                    artifact: artifact.clone(),
                    section: section.to_string(),
                    addr: site,
                },
            })
        })
        .collect()
}

pub(crate) fn build_dex_caller_entries(
    bundle: &LoadedBundle,
    callee_key: &str,
    idx: &crate::xref::DexCallers,
) -> Vec<SearchEntry> {
    let Some(callers) = idx.get(callee_key) else {
        return Vec::new();
    };
    callers
        .iter()
        .filter_map(|(caller_key, line_offset)| {
            let class_jni = caller_key.split("->").next()?.to_string();
            // Resolve absolute line within the smali leaf:
            // .method header line + line_offset. `resolve_method_line`
            // returns the staged header line when the class has
            // an edit, so xref lines stay accurate after edits.
            let header_line = bundle
                .resolve_method_line(caller_key)
                .map(|(_, l)| l)
                .unwrap_or(0);
            let line = header_line + *line_offset as usize;
            let cls = class_jni
                .trim_start_matches('L')
                .trim_end_matches(';')
                .rsplit('/')
                .next()
                .unwrap_or(&class_jni);
            let method_name = caller_key
                .split("->")
                .nth(1)
                .and_then(|m| m.split('(').next())
                .unwrap_or("?");
            let display = format!("{cls}.{method_name}:{line_offset}");
            Some(SearchEntry {
                display,
                chip: "method".to_string(),
                kind_glyph: "ƒ",
                jump: SearchJump::SmaliMethodLine { class_jni, line },
            })
        })
        .collect()
}

pub(crate) fn build_dex_field_entries(
    bundle: &LoadedBundle,
    field_ref: &str,
    idx: &crate::xref::DexFieldRefs,
) -> Vec<SearchEntry> {
    let Some(touchers) = idx.get(field_ref) else {
        return Vec::new();
    };
    touchers
        .iter()
        .filter_map(|(method_key, line_offset)| {
            let class_jni = method_key.split("->").next()?.to_string();
            let header_line = bundle
                .resolve_method_line(method_key)
                .map(|(_, l)| l)
                .unwrap_or(0);
            let line = header_line + *line_offset as usize;
            let cls = class_jni
                .trim_start_matches('L')
                .trim_end_matches(';')
                .rsplit('/')
                .next()
                .unwrap_or(&class_jni);
            let method_name = method_key
                .split("->")
                .nth(1)
                .and_then(|m| m.split('(').next())
                .unwrap_or("?");
            let display = format!("{cls}.{method_name}:{line_offset}");
            Some(SearchEntry {
                display,
                chip: "field-ref".to_string(),
                kind_glyph: "ᕀ",
                jump: SearchJump::SmaliMethodLine { class_jni, line },
            })
        })
        .collect()
}

/// Suggest a filename for the patched output. We keep the source
/// extension intact (so the patched output still looks like an
/// Parse `(name, signature_jni)` out of a `.method` line.
/// Smali shape: `.method <modifiers> [constructor ]<name>(<JNI-sig>)<ret>`.
/// We split at the first `(` to recover the name, then the
/// signature is `(args)ret` from that `(` through end-of-line.
/// Returns `None` if the line doesn't match.
pub(crate) fn parse_method_decl_line(line: &str) -> Option<(String, String)> {
    let rest = line.trim_start().strip_prefix(".method ")?.trim_start();
    // Drop modifier tokens — the name is the last whitespace-
    // separated token *before* the `(`.
    let paren = rest.find('(')?;
    let head = &rest[..paren];
    let sig_part = &rest[paren..];
    let name = head.split_whitespace().last()?;
    if name.is_empty() {
        return None;
    }
    // `.method` lines have nothing after the return type on the
    // same line; safe to take through end-of-string.
    Some((name.to_string(), sig_part.to_string()))
}

/// Parse `(name, signature_jni)` out of a `.field` line.
/// Smali shape: `.field <modifiers> <name>:<JNI-sig> [= <init>]`.
/// Returns `None` if the line doesn't match.
pub(crate) fn parse_field_decl_line(line: &str) -> Option<(String, String)> {
    let rest = line.trim_start().strip_prefix(".field ")?.trim_start();
    // `name:Sig` is the last whitespace-separated token before an
    // optional ` = <init>`. Split off the initial first.
    let head = match rest.find(" = ") {
        Some(eq) => &rest[..eq],
        None => rest,
    };
    let token = head.split_whitespace().last()?;
    let (name, sig) = token.split_once(':')?;
    if name.is_empty() || sig.is_empty() {
        return None;
    }
    Some((name.to_string(), sig.to_string()))
}

/// Stdlib type signatures surfaced by the op-edit autocomplete
/// when the user is typing a class ref slot. Bundle classes
/// always take priority — these are only appended if a prefix
/// match isn't already in the loaded DEX. Kept short on purpose;
/// users can type the rest out by hand.
pub(crate) const COMMON_EXTERNAL_TYPES: &[&str] = &[
    "Ljava/lang/Object;",
    "Ljava/lang/String;",
    "Ljava/lang/Integer;",
    "Ljava/lang/Long;",
    "Ljava/lang/Float;",
    "Ljava/lang/Double;",
    "Ljava/lang/Boolean;",
    "Ljava/lang/Byte;",
    "Ljava/lang/Short;",
    "Ljava/lang/Character;",
    "Ljava/lang/Class;",
    "Ljava/lang/Throwable;",
    "Ljava/lang/Exception;",
    "Ljava/lang/RuntimeException;",
    "Ljava/util/List;",
    "Ljava/util/Map;",
    "Ljava/util/Set;",
    "Ljava/util/ArrayList;",
    "Ljava/util/HashMap;",
    "Ljava/util/HashSet;",
    "Ljava/util/Iterator;",
    "Landroid/content/Context;",
    "Landroid/os/Bundle;",
    "Landroid/view/View;",
    "Landroid/util/Log;",
];

/// Kind passed to `navigate_to_smali_member` — distinguishes
/// field navigation from method navigation. Lives at file scope
/// so the Changes dialog can name it from its render module.
pub(crate) enum SmaliMemberKind {
    Field { name: String, signature: String },
    Method { name: String, signature: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple_field_decl() {
        let (n, s) = parse_field_decl_line(".field private count:I").unwrap();
        assert_eq!(n, "count");
        assert_eq!(s, "I");
    }

    #[test]
    fn parses_field_decl_with_initial() {
        let (n, s) =
            parse_field_decl_line(".field public static final MAX:I = 0x7fffffff").unwrap();
        assert_eq!(n, "MAX");
        assert_eq!(s, "I");
    }

    #[test]
    fn parses_field_decl_with_object_sig() {
        let (n, s) = parse_field_decl_line(".field protected name:Ljava/lang/String;").unwrap();
        assert_eq!(n, "name");
        assert_eq!(s, "Ljava/lang/String;");
    }

    #[test]
    fn parses_indented_field_decl() {
        let (n, _) = parse_field_decl_line("    .field public id:I").unwrap();
        assert_eq!(n, "id");
    }

    #[test]
    fn rejects_non_field_lines() {
        assert!(parse_field_decl_line(".class public Lcom/Foo;").is_none());
        assert!(parse_field_decl_line("    invoke-virtual {p0}, …").is_none());
    }

    #[test]
    fn parses_simple_method_decl() {
        let (n, s) = parse_method_decl_line(".method public foo()V").unwrap();
        assert_eq!(n, "foo");
        assert_eq!(s, "()V");
    }

    #[test]
    fn parses_constructor_method_decl() {
        let (n, s) =
            parse_method_decl_line(".method public constructor <init>(Landroid/content/Context;)V")
                .unwrap();
        assert_eq!(n, "<init>");
        assert_eq!(s, "(Landroid/content/Context;)V");
    }

    #[test]
    fn parses_static_method_decl() {
        let (n, s) = parse_method_decl_line(".method public static bar(I)Z").unwrap();
        assert_eq!(n, "bar");
        assert_eq!(s, "(I)Z");
    }

    #[test]
    fn rejects_non_method_lines() {
        assert!(parse_method_decl_line(".class public Lcom/Foo;").is_none());
        assert!(parse_method_decl_line(".field private count:I").is_none());
        assert!(parse_method_decl_line("    .end method").is_none());
    }
}
