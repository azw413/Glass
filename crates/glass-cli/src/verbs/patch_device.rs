//! Patch/export and device automation verbs.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context as _, Result};

use crate::output::{self, Format};

pub fn bin_search(
    path: PathBuf,
    artifact: String,
    pattern: String,
    section: Option<String>,
    limit: Option<usize>,
    format: Format,
) -> Result<()> {
    let envelope = output::measured(|| {
        let bundle = glass_api::open(&path)?;
        bundle.bin_search(&artifact, &pattern, section.as_deref(), limit)
    })?;
    output::emit(envelope, format, render_bin_search)
}

fn render_bin_search(
    data: &glass_api::BinSearchResult,
    out: &mut dyn Write,
) -> std::io::Result<()> {
    writeln!(
        out,
        "{}  {} of {} matches for pattern: {}",
        data.artifact, data.shown, data.total, data.pattern,
    )?;
    for m in &data.matches {
        writeln!(out, "  {:<22}  {:<14}  {}", m.section, m.address, m.preview,)?;
    }
    Ok(())
}

pub fn insn_search(
    path: PathBuf,
    artifact: String,
    pattern: String,
    section: Option<String>,
    limit: Option<usize>,
    format: Format,
) -> Result<()> {
    let envelope = output::measured(|| {
        let bundle = glass_api::open(&path)?;
        bundle.insn_search(&artifact, &pattern, section.as_deref(), limit)
    })?;
    output::emit(envelope, format, render_insn_search)
}

fn render_insn_search(
    data: &glass_api::InsnSearchResult,
    out: &mut dyn Write,
) -> std::io::Result<()> {
    writeln!(
        out,
        "{}  {} of {} matches for pattern: {}  (bytes: {})",
        data.artifact, data.shown, data.total, data.pattern, data.bytes_hex,
    )?;
    for m in &data.matches {
        writeln!(out, "  {:<22}  {:<14}  {}", m.section, m.address, m.preview,)?;
    }
    Ok(())
}

// ---- Patch verbs ---------------------------------------------------------

#[derive(serde::Serialize)]
pub struct PatchResult {
    pub patches: PathBuf,
    pub artifact: String,
    pub vaddr: String,
    pub new_bytes_hex: String,
    pub total_edits: usize,
}

pub fn patch(
    path: PathBuf,
    artifact_ref: String,
    addr: String,
    insn: Option<String>,
    bytes: Option<String>,
    patches: PathBuf,
    format: Format,
) -> Result<()> {
    let envelope = output::measured(|| -> Result<PatchResult> {
        // Resolve the bundle + artifact so we capture the exact
        // 64-char artifact id + grab the bytes-at to record
        // `original_bytes` for the patch entry.
        let bundle = glass_api::open(&path)?;
        let artifact_id = bundle
            .resolve_artifact(&artifact_ref)
            .ok_or_else(|| anyhow::anyhow!("no artifact matches {artifact_ref:?}"))?
            .clone();
        let vaddr = u64::from_str_radix(addr.trim_start_matches("0x"), 16)
            .with_context(|| format!("bad hex address {addr:?}"))?;

        // Encode the new bytes from --insn or --bytes.
        let (new_bytes, kind, source_text) = match (insn, bytes) {
            (Some(insn_src), None) => {
                // Build a symbol lookup so identifiers like `bl
                // decode_packet` resolve. We need the artifact's
                // SymbolMap — built lazily via glass-api's
                // disasm verb, but here we can reach for the
                // container's symbols directly through a one-off
                // build. Cheaper alternative: just rely on
                // mcforge's own decoder via a re-open after
                // staging. For v1 of the CLI verb we skip
                // symbol resolution — users can pass hex.
                let bytes_vec = glass_api::compile_insn_at(&insn_src, vaddr, None)?;
                (bytes_vec, glass_api::PatchKind::Instruction, insn_src)
            }
            (None, Some(hex_src)) => {
                let bytes_vec = parse_hex_bytes(&hex_src)?;
                let display = bytes_vec
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                (bytes_vec, glass_api::PatchKind::Bytes, display)
            }
            (Some(_), Some(_)) => anyhow::bail!("provide either --insn or --bytes, not both"),
            (None, None) => anyhow::bail!("provide --insn or --bytes"),
        };

        let new_bytes_hex = new_bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");

        // Load existing patch file (or default), upsert, save.
        let mut pf = glass_api::PatchFile::read_or_default(&patches)?;
        if pf.source_path.is_none() {
            pf.source_path = Some(path.clone());
        }
        let entry = glass_api::PatchEntry {
            artifact: artifact_id.to_hex(),
            vaddr,
            kind,
            new_bytes,
            original_bytes: Vec::new(),
            source_text,
        };
        pf.upsert(entry);
        let total_edits = pf.edits.len();
        pf.write(&patches)?;
        Ok(PatchResult {
            patches,
            artifact: artifact_id.to_hex(),
            vaddr: format!("0x{vaddr:x}"),
            new_bytes_hex,
            total_edits,
        })
    })?;
    output::emit(envelope, format, render_patch)
}

/// Stage a typed smali class rewrite into a patch file. The body
/// is the full class text (everything `glass smali --class …`
/// returns); we parse + validate it against the bundle so the
/// caller gets a fast failure on a malformed body. `body_source`
/// is one of `Inline(text)`, `File(path)`, or `Stdin` —
/// resolved by the CLI layer before calling here.
#[derive(serde::Serialize)]
pub struct SmaliSetResult {
    pub patches: PathBuf,
    pub artifact: String,
    pub class_jni: String,
    pub body_bytes: usize,
    pub total_smali_edits: usize,
}

pub enum SmaliBodySource {
    Inline(String),
    File(PathBuf),
    Stdin,
}

pub fn smali_set(
    path: PathBuf,
    class_ref: String,
    body_source: SmaliBodySource,
    patches: PathBuf,
    format: Format,
) -> Result<()> {
    let envelope = output::measured(|| -> Result<SmaliSetResult> {
        // Pull the body in first so we fail fast if e.g. the file
        // can't be read — opening the bundle is the expensive step.
        let body = match body_source {
            SmaliBodySource::Inline(s) => s,
            SmaliBodySource::File(p) => std::fs::read_to_string(&p)
                .with_context(|| format!("reading body file {}", p.display()))?,
            SmaliBodySource::Stdin => {
                use std::io::Read;
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .context("reading body from stdin")?;
                buf
            }
        };
        if body.trim().is_empty() {
            anyhow::bail!("smali body is empty");
        }
        // Parse the body so we catch syntax errors here rather
        // than at export time.
        let parsed = glass_api::parse_smali_class(&body)?;

        let bundle = glass_api::open(&path)?;
        let (artifact_id, class_jni) = bundle.resolve_smali_class(&class_ref)?;
        // Make sure the body's `.class` line agrees with what the
        // caller asked to replace — accidental mismatches here
        // would silently overwrite the wrong slot.
        let body_jni = glass_api::smali_class_jni(&parsed);
        if body_jni != class_jni {
            anyhow::bail!(
                "smali body declares class {body_jni:?} but --class resolves to {class_jni:?}"
            );
        }

        let mut pf = glass_api::PatchFile::read_or_default(&patches)?;
        if pf.source_path.is_none() {
            pf.source_path = Some(path.clone());
        }
        let body_bytes = body.len();
        pf.upsert_smali(glass_api::SmaliPatchEntry {
            artifact: artifact_id.to_hex(),
            class_jni: class_jni.clone(),
            body,
        });
        let total_smali_edits = pf.smali_edits.len();
        pf.write(&patches)?;
        Ok(SmaliSetResult {
            patches,
            artifact: artifact_id.to_hex(),
            class_jni,
            body_bytes,
            total_smali_edits,
        })
    })?;
    output::emit(envelope, format, render_smali_set)
}

fn render_smali_set(data: &SmaliSetResult, out: &mut dyn Write) -> std::io::Result<()> {
    writeln!(
        out,
        "staged smali: {} on {} ({} byte{} body) — {} smali edit{} total in {}",
        data.class_jni,
        &data.artifact[..16.min(data.artifact.len())],
        data.body_bytes,
        if data.body_bytes == 1 { "" } else { "s" },
        data.total_smali_edits,
        if data.total_smali_edits == 1 { "" } else { "s" },
        data.patches.display(),
    )
}

fn render_patch(data: &PatchResult, out: &mut dyn Write) -> std::io::Result<()> {
    writeln!(
        out,
        "staged: {} @ {} = {}   ({} edit{} total in {})",
        &data.artifact[..16.min(data.artifact.len())],
        data.vaddr,
        data.new_bytes_hex,
        data.total_edits,
        if data.total_edits == 1 { "" } else { "s" },
        data.patches.display(),
    )
}

#[derive(serde::Serialize)]
pub struct ExportPatchedResult {
    pub out: PathBuf,
    pub edits_applied: usize,
}

pub fn export_patched(path: PathBuf, patches: PathBuf, out: PathBuf, format: Format) -> Result<()> {
    let envelope = output::measured(|| -> Result<ExportPatchedResult> {
        let pf = glass_api::PatchFile::read_or_default(&patches)?;
        if pf.edits.is_empty() && pf.smali_edits.is_empty() {
            anyhow::bail!("patch file {} contains no edits", patches.display());
        }
        let edits_applied = pf.edits.len() + pf.smali_edits.len();
        let bundle = glass_api::open(&path)?;
        let edit_map = pf.to_edit_map();
        let smali_map = pf.to_smali_edit_map()?;
        // CLI export doesn't have an "add new file" surface yet
        // — the patch-file format only carries replacements.
        // Pass an empty additions map; the GUI's gadget-injection
        // flow is the only producer of additions today.
        let additions = glass_api::ApkAdditions::new();
        glass_api::export_to_path_with_smali(&bundle, &edit_map, &smali_map, &additions, &out)?;
        Ok(ExportPatchedResult { out, edits_applied })
    })?;
    output::emit(envelope, format, render_export_patched)
}

fn render_export_patched(data: &ExportPatchedResult, out: &mut dyn Write) -> std::io::Result<()> {
    writeln!(
        out,
        "wrote patched bundle to {} ({} edit{} applied)",
        data.out.display(),
        data.edits_applied,
        if data.edits_applied == 1 { "" } else { "s" },
    )
}

pub fn patch_schema(format: Format) -> Result<()> {
    let envelope =
        output::measured(|| -> Result<serde_json::Value> { Ok(glass_api::patch_file_schema()) })?;
    output::emit(envelope, format, |data, out| {
        let pretty = serde_json::to_string_pretty(data).unwrap_or_default();
        writeln!(out, "{pretty}")
    })
}

// ---- Device verbs --------------------------------------------------

pub fn device_list(format: Format) -> Result<()> {
    let envelope = output::measured(|| -> Result<serde_json::Value> {
        let mgr = glass_device::DeviceManager::new();
        let devices: Vec<serde_json::Value> = mgr
            .list()
            .into_iter()
            .map(|d| {
                serde_json::json!({
                    "platform": d.id.platform.label(),
                    "serial": d.id.serial,
                    "model": d.model,
                    "os_version": d.os_version,
                    "state": format!("{:?}", d.state),
                })
            })
            .collect();
        Ok(serde_json::json!({ "devices": devices }))
    })?;
    output::emit(envelope, format, |data, out| {
        let devs = data.get("devices").and_then(|v| v.as_array());
        match devs {
            Some(d) if !d.is_empty() => {
                for dev in d {
                    let s = |k: &str| -> String {
                        dev.get(k)
                            .and_then(|v| v.as_str())
                            .unwrap_or("-")
                            .to_string()
                    };
                    writeln!(
                        out,
                        "{:<10} {:<20} {:<20} {:<12} {}",
                        s("platform"),
                        s("serial"),
                        s("model"),
                        s("os_version"),
                        s("state"),
                    )?;
                }
                Ok(())
            }
            _ => writeln!(out, "(no devices)"),
        }
    })
}

pub fn device_pidof(serial: String, name: String, format: Format) -> Result<()> {
    let envelope = output::measured(|| -> Result<serde_json::Value> {
        let mgr = glass_device::DeviceManager::new();
        let pids = mgr
            .android_pidof(&serial, &name)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(serde_json::json!({ "pids": pids }))
    })?;
    output::emit(envelope, format, |data, out| {
        let pids = data
            .get("pids")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if pids.is_empty() {
            writeln!(out, "(no matching pids)")
        } else {
            for p in pids {
                writeln!(out, "{p}")?;
            }
            Ok(())
        }
    })
}

pub fn device_launch(serial: String, package: String, format: Format) -> Result<()> {
    let envelope = output::measured(|| -> Result<serde_json::Value> {
        let mgr = glass_device::DeviceManager::new();
        let out = mgr
            .android_launch(&serial, &package)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(serde_json::json!({ "output": out }))
    })?;
    output::emit(envelope, format, |data, out| {
        let s = data.get("output").and_then(|v| v.as_str()).unwrap_or("");
        write!(out, "{s}")
    })
}

pub fn device_force_stop(serial: String, package: String, format: Format) -> Result<()> {
    let envelope = output::measured(|| -> Result<serde_json::Value> {
        let mgr = glass_device::DeviceManager::new();
        let out = mgr
            .android_force_stop(&serial, &package)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(serde_json::json!({ "output": out }))
    })?;
    output::emit(envelope, format, |data, out| {
        let s = data.get("output").and_then(|v| v.as_str()).unwrap_or("");
        write!(out, "{s}")
    })
}

pub fn device_pull(serial: String, remote: String, local: PathBuf, format: Format) -> Result<()> {
    let envelope = output::measured(|| -> Result<serde_json::Value> {
        let mgr = glass_device::DeviceManager::new();
        let out = mgr
            .android_pull(&serial, &remote, &local)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(serde_json::json!({
            "output": out,
            "local": local.display().to_string(),
        }))
    })?;
    output::emit(envelope, format, |data, out| {
        let s = data.get("output").and_then(|v| v.as_str()).unwrap_or("");
        write!(out, "{s}")
    })
}

pub fn device_push(serial: String, local: PathBuf, remote: String, format: Format) -> Result<()> {
    let envelope = output::measured(|| -> Result<serde_json::Value> {
        let mgr = glass_device::DeviceManager::new();
        let out = mgr
            .android_push(&serial, &local, &remote)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(serde_json::json!({
            "output": out,
            "remote": remote,
        }))
    })?;
    output::emit(envelope, format, |data, out| {
        let s = data.get("output").and_then(|v| v.as_str()).unwrap_or("");
        write!(out, "{s}")
    })
}

pub fn device_shell(serial: String, args: Vec<String>, format: Format) -> Result<()> {
    let envelope = output::measured(|| -> Result<serde_json::Value> {
        let mgr = glass_device::DeviceManager::new();
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = mgr
            .android_shell(&serial, &refs)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(serde_json::json!({ "stdout": out }))
    })?;
    output::emit(envelope, format, |data, out| {
        let s = data.get("stdout").and_then(|v| v.as_str()).unwrap_or("");
        write!(out, "{s}")
    })
}

/// Parse a hex byte string like `"20 00 80 52"` (whitespace
/// optional) into a Vec<u8>. Used by the `patch --bytes` path.
fn parse_hex_bytes(s: &str) -> Result<Vec<u8>> {
    let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !cleaned.len().is_multiple_of(2) {
        anyhow::bail!("hex byte string has odd length: {s:?}");
    }
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    for i in (0..cleaned.len()).step_by(2) {
        let pair = &cleaned[i..i + 2];
        let byte =
            u8::from_str_radix(pair, 16).with_context(|| format!("non-hex pair {pair:?}"))?;
        out.push(byte);
    }
    Ok(out)
}
