use super::MemberId;

/// Return the `MemberId` covering buffer row `row`, if any.
/// Uses the same line-prefix scan as `compute_changed_rows`.
/// Returns `None` when the row is outside any `.method` / `.field`
/// declaration (e.g. class-level header, blank lines between
/// members).
///
/// Test-only thin wrapper; production code calls
/// `member_at_row_with_offset` directly.
#[cfg(test)]
pub(crate) fn member_at_row(buffer_text: &str, row: u32) -> Option<MemberId> {
    member_at_row_with_offset(buffer_text, row).map(|(m, _)| m)
}

/// Like [`member_at_row`] but also returns the row offset
/// within the member (0 = the `.method` / `.field` declaration
/// itself, 1 = first body line, etc.). Used by the editor's
/// context-menu builder to translate buffer rows to per-op
/// annotation keys.
pub(crate) fn member_at_row_with_offset(buffer_text: &str, row: u32) -> Option<(MemberId, u32)> {
    let row_usize = row as usize;
    let lines: Vec<&str> = buffer_text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        if let Some(rest) = trimmed.strip_prefix(".method ") {
            let block_start = i;
            let mut end = i + 1;
            while end < lines.len() && lines[end].trim_start() != ".end method" {
                end += 1;
            }
            let block_end = end.min(lines.len().saturating_sub(1));
            if row_usize >= block_start && row_usize <= block_end {
                let key = method_key_from_decl(rest)?;
                let (name, sig) = split_method_key(&key)?;
                let offset = (row_usize - block_start) as u32;
                return Some((
                    MemberId::Method {
                        name,
                        signature_jni: sig,
                    },
                    offset,
                ));
            }
            i = block_end + 1;
            continue;
        }
        if trimmed.starts_with(".field ") {
            if i == row_usize {
                let rest = trimmed.strip_prefix(".field ")?;
                let key = field_key_from_decl(rest)?;
                let (name, sig) = key.split_once(':')?;
                return Some((
                    MemberId::Field {
                        name: name.to_string(),
                        signature_jni: sig.to_string(),
                    },
                    0,
                ));
            }
            i += 1;
            continue;
        }
        i += 1;
    }
    None
}

/// Split a method key `foo(args)ret` into `(name, "(args)ret")`.
/// The JNI-form signature is everything from the `(` onwards.
pub(super) fn split_method_key(key: &str) -> Option<(String, String)> {
    let paren = key.find('(')?;
    Some((key[..paren].to_string(), key[paren..].to_string()))
}

/// Diff a buffer's text against the original lifted class and
/// return the set of buffer rows that sit inside a *changed*
/// `.method` / `.field`. A method is "changed" when its text in
/// the buffer differs (after trimming) from the original's
/// rendered form; a method that doesn't exist in the original
/// (newly-added) counts as changed wholesale.
///
/// The scan is line-prefix based — no full parse — so it stays
/// useful mid-edit when the buffer can't be parsed. Robust to
/// reordered methods (we match by `name(sig)return`, not
/// position).
pub(crate) fn compute_changed_rows(
    buffer_text: &str,
    original: &smali::types::SmaliClass,
) -> std::collections::HashSet<u32> {
    use std::collections::HashMap;
    // Index original members by their text key. Methods key on
    // `name(sig)return`; fields on `name:sig`.
    let mut orig_methods: HashMap<String, String> = HashMap::new();
    for m in &original.methods {
        let key = format!("{}{}", m.name, m.signature.to_jni(),);
        // Rendered method text — what the buffer should match
        // when unchanged.
        orig_methods.insert(key, format!("{m}"));
    }
    let mut orig_fields: HashMap<String, String> = HashMap::new();
    for f in &original.fields {
        let key = format!("{}:{}", f.name, f.signature.to_jni());
        orig_fields.insert(key, format!("{f}"));
    }

    let mut changed: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let lines: Vec<&str> = buffer_text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix(".method ") {
            // Find the matching .end method.
            let block_start = i;
            let mut end = i + 1;
            while end < lines.len() && lines[end].trim_start() != ".end method" {
                end += 1;
            }
            let block_end = end.min(lines.len().saturating_sub(1));
            // Parse the .method declaration's name + sig from
            // its tail: ` [modifiers...] name(sig)return`.
            let key = method_key_from_decl(rest);
            let buf_text = lines[block_start..=block_end].join("\n");
            let differs = match key.as_ref().and_then(|k| orig_methods.get(k)) {
                Some(orig_text) => normalise_member(orig_text) != normalise_member(&buf_text),
                None => true, // new method or unrecognised decl → changed
            };
            if differs {
                for row in block_start..=block_end {
                    changed.insert(row as u32);
                }
            }
            i = block_end + 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(".field ") {
            let key = field_key_from_decl(rest);
            let differs = match key.as_ref().and_then(|k| orig_fields.get(k)) {
                Some(orig_text) => normalise_member(orig_text) != normalise_member(line),
                None => true,
            };
            if differs {
                changed.insert(i as u32);
            }
            i += 1;
            continue;
        }
        i += 1;
    }
    changed
}

/// Extract the method's `name + signature_jni` from a
/// `.method` declaration's tail (the part after `.method `).
/// e.g. for `.method public foo(I)V`, returns `Some("foo(I)V")`.
/// Returns None when the line doesn't end with `name(args)ret`.
pub(super) fn method_key_from_decl(rest: &str) -> Option<String> {
    // Strip modifiers (all the words before the one containing `(`).
    let tail = rest.split_whitespace().last()?;
    // Sanity: must contain `(` and `)`.
    if !tail.contains('(') || !tail.contains(')') {
        return None;
    }
    Some(tail.to_string())
}

/// Extract `name:signature_jni` from a `.field` declaration.
/// e.g. for `.field public static count:I`, returns
/// `Some("count:I")`. Handles trailing `= …` initialisers — we
/// search for the first whitespace-separated token containing
/// `:` rather than just taking the last word, which would
/// otherwise pick up the literal value.
pub(super) fn field_key_from_decl(rest: &str) -> Option<String> {
    let key = rest
        .split_whitespace()
        .find(|tok| tok.contains(':'))?
        .split('=')
        .next()?
        .trim();
    if key.is_empty() {
        return None;
    }
    Some(key.to_string())
}

/// Normalise smali member text for diff comparison. Trim
/// trailing whitespace from each line and drop trailing blank
/// lines so insignificant whitespace differences don't register
/// as changes.
/// Set of buffer rows whose line-prefix doesn't look like
/// valid smali. Catches surface-level structural typos like
/// `.metho` instead of `.method` — the kinds of single-line
/// errors that would otherwise be invisible because the
/// whole-class parser fails with a single error rather than
/// pointing at the bad line.
///
/// Lines counted as valid:
///   * Empty / whitespace-only.
///   * Comments (`#…`).
///   * Known `.directives` (allowlist below).
///   * Lines inside a `.method` body (i.e. between `.method`
///     and `.end method`). We don't try to validate ops here —
///     too many shapes, and the parser does it better.
///   * Lines inside an `.annotation` block.
///
/// Anything else is flagged.
pub(crate) fn compute_bad_rows(buffer_text: &str) -> std::collections::HashSet<u32> {
    let mut bad: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut in_method = false;
    let mut in_annotation = false;
    let mut in_array_data = false;
    for (i, raw) in buffer_text.lines().enumerate() {
        let row = i as u32;
        let trimmed = raw.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Track context transitions first — these always count
        // as valid regardless of what comes next.
        if trimmed.starts_with(".method ")
            || trimmed.starts_with(".method\t")
            || trimmed == ".method"
        {
            in_method = true;
            continue;
        }
        if trimmed.starts_with(".end method") {
            in_method = false;
            continue;
        }
        if trimmed.starts_with(".annotation") || trimmed.starts_with(".subannotation") {
            in_annotation = true;
            continue;
        }
        if trimmed.starts_with(".end annotation") || trimmed.starts_with(".end subannotation") {
            in_annotation = false;
            continue;
        }
        if trimmed.starts_with(".array-data")
            || trimmed.starts_with(".packed-switch")
            || trimmed.starts_with(".sparse-switch")
        {
            in_array_data = true;
            continue;
        }
        if trimmed.starts_with(".end array-data")
            || trimmed.starts_with(".end packed-switch")
            || trimmed.starts_with(".end sparse-switch")
        {
            in_array_data = false;
            continue;
        }
        // Inside a method body we don't validate op shapes —
        // there are too many and the parser handles them.
        if in_method || in_annotation || in_array_data {
            continue;
        }
        // Outside any block: must be a directive we know.
        if !is_known_top_level_directive(trimmed) {
            bad.insert(row);
        }
    }
    bad
}

/// Whether `line` starts with a directive valid at the class
/// or class-annotation level. Conservative — we'd rather miss
/// a typo than flag a real directive as bad. Add new
/// directives here as the smali grammar grows.
fn is_known_top_level_directive(line: &str) -> bool {
    const PREFIXES: &[&str] = &[
        ".class",
        ".super",
        ".source",
        ".implements",
        ".field",
        ".enum",
        ".annotation",
        ".subannotation",
        ".end",
    ];
    PREFIXES.iter().any(|p| {
        line.starts_with(p)
            && line[p.len()..]
                .chars()
                .next()
                .map(|c| c.is_whitespace())
                .unwrap_or(line.len() == p.len())
    })
}

/// Strip the noisy `parsing smali body:` prefix from the
/// editor's error message. The underlying nom-error format
/// changes between smali crate versions; trying to extract a
/// specific snippet is fragile. Just expose the rest verbatim —
/// the footer is wide enough to render it and the user can copy
/// it if needed.
pub(super) fn format_parse_error(raw: &str) -> String {
    let trimmed = raw.strip_prefix("parsing smali body: ").unwrap_or(raw);
    // Cap to a sensible length — gigantic nom debug strings
    // would otherwise blow out the footer.
    const MAX: usize = 220;
    if trimmed.len() > MAX {
        format!("{}…", &trimmed[..MAX.saturating_sub(1)])
    } else {
        trimmed.to_string()
    }
}

pub(super) fn normalise_member(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut lines: Vec<&str> = text.lines().map(|l| l.trim_end()).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}
