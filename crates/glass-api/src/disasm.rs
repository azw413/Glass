//! Disassembly verbs — section disassembly, per-function, single-word decode.

use anyhow::{Context, Result};
use glass_arch_arm::{format as fmt, DecodedInsn, SymbolKind, SymbolMap};
use mcforge::container::{Architecture, Container, SectionKind};
use mcforge::isa::aarch64;
use mcforge::isa::x86;
use mcforge::mc::InstructionInfo;
use serde::Serialize;

use crate::bundle::Bundle;

#[derive(Serialize, Debug, Clone)]
pub struct DisasmListing {
    pub artifact: String,
    pub section: String,
    pub base_address: String,
    pub total_instructions: usize,
    pub shown: usize,
    pub rows: Vec<DisasmRow>,
}

#[derive(Serialize, Debug, Clone)]
pub struct DisasmRow {
    pub address: String,
    pub bytes: String,
    pub mnemonic: String,
    pub operands: String,
    /// Only populated when the row's address starts a known symbol.
    pub symbol: Option<String>,
    /// Resolved branch / PC-relative target text — e.g. "foo+0x4" or `None`.
    pub comment: Option<String>,
    pub undecoded: bool,
}

impl Bundle {
    /// Disassemble a text section. Picks the first text section in
    /// `artifact_ref` when `section_filter` is None. AArch64 and x86
    /// use architecture-appropriate linear sweeps; ARMv7 uses
    /// symbol-driven recursive descent because Thumb is variable-width
    /// and literal pools are interleaved with code. `limit` caps the
    /// number of rows; subsequent rows are dropped silently (the
    /// `shown` field carries the actual count and `total_instructions`
    /// the decoded instruction count).
    pub fn disasm(
        &self,
        artifact_ref: &str,
        section_filter: Option<&str>,
        limit: Option<usize>,
    ) -> Result<DisasmListing> {
        let art = self
            .artifacts
            .iter()
            .find(|a| {
                a.label == artifact_ref
                    || a.id.to_string().starts_with(artifact_ref)
            })
            .with_context(|| format!("no artifact matches {artifact_ref:?}"))?;
        let container = &art.binary.container;
        if !matches!(
            container.architecture,
            Architecture::Aarch64
                | Architecture::Arm
                | Architecture::X86_64
                | Architecture::X86
        ) {
            anyhow::bail!(
                "artifact {:?} is an architecture Glass can't disassemble \
                 (supported: AArch64, ARMv7, x86, x86_64). Inspect its \
                 bytes with `sections` / the GUI hex viewer instead.",
                art.label,
            );
        }
        let (section_index, section) = pick_text_section(container, section_filter)
            .with_context(|| {
                if let Some(name) = section_filter {
                    format!("section {name:?} not found / not text")
                } else {
                    "no text section in this artifact".to_string()
                }
            })?;
        let symbols = SymbolMap::build(container);
        let cap = limit.unwrap_or(usize::MAX);
        let (total_instructions, rows) = match container.architecture {
            Architecture::Aarch64 => {
                let total = section.bytes.len() / 4;
                (total, sweep_section_aarch64(section, &symbols, cap))
            }
            Architecture::Arm => sweep_section_armv7(
                container,
                section_index,
                section,
                &symbols,
                cap,
            ),
            Architecture::X86_64 | Architecture::X86 => {
                sweep_section_x86(container.architecture, section, &symbols, cap)
            }
            // Unsupported architectures were rejected above.
            _ => (0, Vec::new()),
        };
        let shown = rows.len();
        Ok(DisasmListing {
            artifact: art.id.to_string(),
            section: section.name.clone(),
            base_address: format!("0x{:x}", section.address),
            total_instructions,
            shown,
            rows,
        })
    }
}

fn pick_text_section<'a>(
    container: &'a Container,
    name: Option<&str>,
) -> Option<(usize, &'a mcforge::container::Section)> {
    container
        .sections
        .iter()
        .enumerate()
        .find(|(_, s)| matches!(s.kind, SectionKind::Text) && name.is_none_or(|n| s.name == n))
}

fn sweep_section_aarch64(
    section: &mcforge::container::Section,
    symbols: &SymbolMap,
    cap: usize,
) -> Vec<DisasmRow> {
    let base = section.address;
    let bytes: &[u8] = &section.bytes;
    let n = bytes.len() / 4;
    let mut rows = Vec::with_capacity(n.min(cap));
    for i in 0..n {
        if rows.len() >= cap {
            break;
        }
        let addr = base + (i as u64) * 4;
        let word = u32::from_le_bytes([
            bytes[i * 4],
            bytes[i * 4 + 1],
            bytes[i * 4 + 2],
            bytes[i * 4 + 3],
        ]);
        let symbol = symbols
            .at(addr)
            .map(|s| s.display_name.clone());
        match aarch64::decode_instruction(addr, word) {
            Ok(insn) => {
                let mnemonic = fmt::mnemonic_chunk(&insn).text;
                let operands = fmt::operands_chunks(&insn)
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<Vec<_>>()
                    .join("");
                let comment = fmt::primary_address_operand(&insn).and_then(|t| {
                    let sym = symbols.covering(t)?;
                    let off = t - sym.address;
                    Some(if off == 0 {
                        sym.display_name.clone()
                    } else {
                        format!("{}+0x{off:x}", sym.display_name)
                    })
                });
                rows.push(DisasmRow {
                    address: format!("0x{:016x}", addr),
                    bytes: format!(
                        "{:02x} {:02x} {:02x} {:02x}",
                        bytes[i * 4],
                        bytes[i * 4 + 1],
                        bytes[i * 4 + 2],
                        bytes[i * 4 + 3],
                    ),
                    mnemonic,
                    operands,
                    symbol,
                    comment,
                    undecoded: false,
                });
            }
            Err(_) => {
                rows.push(DisasmRow {
                    address: format!("0x{:016x}", addr),
                    bytes: format!(
                        "{:02x} {:02x} {:02x} {:02x}",
                        bytes[i * 4],
                        bytes[i * 4 + 1],
                        bytes[i * 4 + 2],
                        bytes[i * 4 + 3],
                    ),
                    mnemonic: ".word".to_string(),
                    operands: format!("0x{word:08x}"),
                    symbol,
                    comment: None,
                    undecoded: true,
                });
            }
        }
    }
    rows
}

/// ARMv7 section disassembly. ARMv7 cannot be linear-swept safely:
/// ARM and Thumb instructions have different widths/modes and literal
/// pools are interleaved with code. Use the same symbol-driven
/// recursive-descent decode as the GUI, returning only bytes that are
/// reachable as instructions. Inline data and unreachable padding are
/// omitted rather than mis-decoded as AArch64 words.
fn sweep_section_armv7(
    container: &Container,
    section_index: usize,
    section: &mcforge::container::Section,
    symbols: &SymbolMap,
    cap: usize,
) -> (usize, Vec<DisasmRow>) {
    let section_end = section.address.saturating_add(section.size);
    let entry_points: Vec<u64> = symbols
        .iter()
        .filter(|symbol| matches!(symbol.kind, SymbolKind::Function))
        .filter(|symbol| {
            let address = symbol.address & !1u64;
            address >= section.address && address < section_end
        })
        .map(|symbol| symbol.address)
        .collect();
    let Some(decoded) =
        glass_arch_arm::precompute_section_insns(container, section_index, &entry_points)
    else {
        return (0, Vec::new());
    };
    let total = decoded.len();
    let rows = decoded
        .into_iter()
        .take(cap)
        .map(|insn| {
            let bytes_str = insn
                .raw_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            decoded_insn_row(insn, bytes_str, symbols, true)
        })
        .collect();
    (total, rows)
}

/// Project one architecture-neutral decoded instruction into the CLI's
/// row shape. `armv7_mode_bits` controls whether symbol lookup also
/// checks the Thumb low-bit form; x86 functions may legitimately start
/// at odd addresses, so their symbol addresses must not be masked.
fn decoded_insn_row(
    insn: DecodedInsn,
    bytes: String,
    symbols: &SymbolMap,
    armv7_mode_bits: bool,
) -> DisasmRow {
    let addr = insn.address();
    let branch_target = insn.branch_target();
    let pcrel_target = insn.pcrel_target();
    let line = insn.format_text();
    let symbol = if armv7_mode_bits {
        symbols.at(addr).or_else(|| symbols.at(addr | 1))
    } else {
        symbols.at(addr)
    }
    .map(|symbol| symbol.display_name.clone());
    let comment = branch_target
        .and_then(|target| symbol_comment(symbols, target, armv7_mode_bits))
        .or_else(|| {
            // PC-relative targets are data addresses (literal pools,
            // RIP-relative data); unlike branch targets they do not
            // carry ARMv7's Thumb mode marker convention.
            pcrel_target.and_then(|target| symbol_comment(symbols, target, false))
        });
    let (mnemonic, operands) = match line.split_once(' ') {
        Some((mnemonic, rest)) => (mnemonic.to_string(), rest.to_string()),
        None => (line, String::new()),
    };
    DisasmRow {
        address: format!("0x{addr:016x}"),
        bytes,
        mnemonic,
        operands,
        symbol,
        comment,
        undecoded: false,
    }
}

/// Resolve `target` against exact and covering symbols. ARMv7 Thumb
/// symbol-table addresses carry the low-bit mode marker, while decoded
/// branch targets are real instruction addresses with that bit clear;
/// when `armv7_mode_bits` is set, check both forms and report offsets
/// from the real entry address.
fn symbol_comment(
    symbols: &SymbolMap,
    target: u64,
    armv7_mode_bits: bool,
) -> Option<String> {
    let exact = if armv7_mode_bits {
        symbols.at(target).or_else(|| symbols.at(target | 1))
    } else {
        symbols.at(target)
    };
    let symbol = exact.or_else(|| {
        if armv7_mode_bits {
            symbols
                .covering(target)
                .or_else(|| symbols.covering(target | 1))
        } else {
            symbols.covering(target)
        }
    })?;
    let entry = if armv7_mode_bits && matches!(symbol.kind, SymbolKind::Function) {
        symbol.address & !1u64
    } else {
        symbol.address
    };
    let offset = target.saturating_sub(entry);
    Some(if offset == 0 {
        symbol.display_name.clone()
    } else {
        format!("{}+0x{offset:x}", symbol.display_name)
    })
}

/// Variable-length sweep for x86/x86_64. Returns `(total_instruction
/// count, capped rows)`. mcforge decodes the section as one contiguous
/// stream; if a mid-section byte fails to decode (data/padding mixed
/// into `.text`), we keep the valid prefix rather than dropping the
/// whole listing. Branch and RIP-relative targets are resolved through
/// the symbol map for the comment column.
fn sweep_section_x86(
    arch: Architecture,
    section: &mcforge::container::Section,
    symbols: &SymbolMap,
    cap: usize,
) -> (usize, Vec<DisasmRow>) {
    let Some(bitness) = x86::bitness_for_architecture(arch) else {
        return (0, Vec::new());
    };
    let base = section.address;
    let bytes: &[u8] = &section.bytes;
    let decoded = match x86::disassemble_bytes(base, bytes, bitness) {
        Ok(d) => d,
        // `disassemble_bytes` errors on the first invalid byte; re-decode
        // the valid prefix [base, failure) so we still show real code.
        Err(x86::DisassembleError::DecodeFailed { address, .. }) => {
            let off = address.saturating_sub(base) as usize;
            x86::disassemble_bytes(base, &bytes[..off.min(bytes.len())], bitness)
                .unwrap_or_default()
        }
        // Future upstream error kinds do not carry a failure address we
        // can recover a prefix from.
        Err(_) => Vec::new(),
    };
    let total = decoded.len();
    let mut rows = Vec::with_capacity(total.min(cap));
    for insn in decoded.into_iter().take(cap) {
        let addr = insn.address;
        let off = (addr - base) as usize;
        let end = (off + insn.size_bytes() as usize).min(bytes.len());
        let bytes_str = bytes[off..end]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let di = DecodedInsn::X86(insn);
        rows.push(decoded_insn_row(di, bytes_str, symbols, false));
    }
    (total, rows)
}

// ---- single-word decode ----------------------------------------------------

#[derive(Serialize, Debug, Clone)]
pub struct DecodeResult {
    pub word: String,
    pub mnemonic: String,
    pub operands: String,
    pub undecoded: bool,
}

/// Decode one 32-bit AArch64 instruction word. `addr` is the
/// instruction's address — affects PC-relative branch decoding.
pub fn decode_word(word: u32, addr: u64) -> DecodeResult {
    match aarch64::decode_instruction(addr, word) {
        Ok(insn) => DecodeResult {
            word: format!("0x{word:08x}"),
            mnemonic: fmt::mnemonic_chunk(&insn).text,
            operands: fmt::operands_chunks(&insn)
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>()
                .join(""),
            undecoded: false,
        },
        Err(_) => DecodeResult {
            word: format!("0x{word:08x}"),
            mnemonic: ".word".to_string(),
            operands: format!("0x{word:08x}"),
            undecoded: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::symbol_comment;
    use glass_arch_arm::{Symbol, SymbolKind, SymbolMap, SymbolSources};
    use std::path::PathBuf;

    fn armv7_fixture_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("glass-arch-arm")
            .join("tests")
            .join("libtool-checker.so")
    }

    #[test]
    fn disasm_armv7_text_uses_armv7_decoder() {
        let bundle = crate::open(armv7_fixture_path()).expect("open fixture");
        let listing = bundle
            .disasm("libtool-checker.so", Some(".text"), None)
            .expect("disassemble .text");

        // Thumb `bx lr` is a two-byte instruction. The previous
        // implementation chunked every ARMv7 section into four-byte
        // AArch64 words, so this row could never appear with the
        // correct width or operands.
        let bx_lr = listing
            .rows
            .iter()
            .find(|row| row.bytes == "70 47")
            .unwrap_or_else(|| {
                panic!(
                    "expected a Thumb bx lr row; first rows: {:?}",
                    listing.rows.iter().take(12).collect::<Vec<_>>()
                )
            });
        assert_eq!(bx_lr.mnemonic, "bx");
        assert_eq!(bx_lr.operands, "lr");
        assert!(!bx_lr.undecoded);
    }

    #[test]
    fn disasm_armv7_plt_uses_arm_mode_decoder() {
        let bundle = crate::open(armv7_fixture_path()).expect("open fixture");
        let listing = bundle
            .disasm("libtool-checker.so", Some(".plt"), None)
            .expect("disassemble .plt");

        // `00 c6 8f e2` is the first A32 instruction of each PLT
        // stub. The AArch64 decoder rejects it and used to render
        // `.word 0xe28fc600` instead.
        let plt_entry = listing
            .rows
            .iter()
            .find(|row| row.bytes == "00 c6 8f e2")
            .unwrap_or_else(|| {
                panic!(
                    "expected an A32 PLT row; rows: {:?}",
                    listing.rows.iter().take(12).collect::<Vec<_>>()
                )
            });
        assert_eq!(plt_entry.mnemonic, "add");
        assert!(!plt_entry.undecoded);
    }

    #[test]
    fn symbol_comment_masks_thumb_mode_bit_only_for_function_entries() {
        let make = |name: &str, address, size, kind| Symbol {
            name: name.to_string(),
            display_name: name.to_string(),
            address,
            size,
            kind,
            sources: SymbolSources::SYMTAB,
        };
        let symbols = SymbolMap::from_symbols([
            make("thumb_fn", 0x1001, 0x20, SymbolKind::Function),
            make("odd_data", 0x2001, 4, SymbolKind::Object),
        ]);

        assert_eq!(
            symbol_comment(&symbols, 0x1000, true).as_deref(),
            Some("thumb_fn")
        );
        assert_eq!(
            symbol_comment(&symbols, 0x1002, true).as_deref(),
            Some("thumb_fn+0x2")
        );
        assert_eq!(
            symbol_comment(&symbols, 0x2001, false).as_deref(),
            Some("odd_data")
        );
    }
}
