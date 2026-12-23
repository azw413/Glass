//! Architecture-aware disassembly entry points.
//!
//! Routes by the container's architecture: AArch64 uses the existing
//! linear sweep over fixed 4-byte chunks; ARMv7 uses the upstream
//! recursive-descent disassembler so literal pools and the ARM/Thumb
//! mode split are honored; x86/x86_64 uses mcforge's variable-length
//! linear sweep over the byte range.

use mcforge::container::{Architecture, Container, SectionKind};
use mcforge::isa::aarch64;
use mcforge::isa::armv7;
use mcforge::isa::x86;

use crate::facade::DecodedInsn;

/// Disassemble the function at `entry_addr` and return its
/// instructions in source order. Returns `None` when the address
/// isn't inside any text section.
///
/// AArch64 path: linear sweep from `entry_addr` to either the
/// covering symbol's end or the section end (whichever is smaller).
/// ARMv7 path: upstream's recursive-descent disassembler, picking
/// ARM vs Thumb mode from the low bit of the entry address.
pub fn disassemble_function_at(container: &Container, entry_addr: u64) -> Option<Vec<DecodedInsn>> {
    match container.architecture {
        Architecture::Aarch64 => disassemble_function_aarch64(container, entry_addr),
        Architecture::Arm => disassemble_function_arm(container, entry_addr),
        Architecture::X86_64 | Architecture::X86 => disassemble_function_x86(container, entry_addr),
        Architecture::Other => None,
        // mcforge marks Architecture non-exhaustive; unsupported future
        // architectures simply have no disassembly path here yet.
        _ => None,
    }
}

/// x86/x86_64 path: linear-sweep decode from `entry_addr` to the end of
/// its covering text section. x86 is variable-length and has no
/// recursive-descent disassembler in `mcforge`; callers that know
/// the function's extent (via a `SymbolMap`) clamp the result, but the
/// bare entry-point case sweeps to the section end. Returns `None` when
/// `entry_addr` is outside every text section.
fn disassemble_function_x86(container: &Container, entry_addr: u64) -> Option<Vec<DecodedInsn>> {
    let bitness = x86::bitness_for_architecture(container.architecture)?;
    let section = container.sections.iter().find(|s| {
        matches!(s.kind, SectionKind::Text)
            && entry_addr >= s.address
            && entry_addr < s.address.saturating_add(s.size)
    })?;
    let off = (entry_addr - section.address) as usize;
    let bytes = section.bytes.get(off..)?;
    let decoded = x86::disassemble_bytes(entry_addr, bytes, bitness).ok()?;
    let out: Vec<DecodedInsn> = decoded.into_iter().map(DecodedInsn::X86).collect();
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn disassemble_function_aarch64(
    container: &Container,
    entry_addr: u64,
) -> Option<Vec<DecodedInsn>> {
    let section = container.sections.iter().find(|s| {
        matches!(s.kind, SectionKind::Text)
            && entry_addr >= s.address
            && entry_addr < s.address + s.size
    })?;
    // Same heuristic the CFG uses: walk to the section end.
    // Callers that have a SymbolMap can clamp further by checking
    // sym.size — but for the bare entry-point case we sweep until
    // we hit a return-shaped terminator (best-effort).
    let off = (entry_addr - section.address) as usize;
    let mut out = Vec::new();
    let mut cursor = off;
    while cursor + 4 <= section.bytes.len() {
        let addr = section.address + cursor as u64;
        let word = u32::from_le_bytes([
            section.bytes[cursor],
            section.bytes[cursor + 1],
            section.bytes[cursor + 2],
            section.bytes[cursor + 3],
        ]);
        match aarch64::decode_instruction(addr, word) {
            Ok(insn) => {
                let mnem = insn.mnemonic;
                out.push(DecodedInsn::Aarch64(insn));
                if crate::format::is_terminator(mnem) && !crate::format::is_call(mnem) {
                    // Stop at the first non-call terminator (ret,
                    // unconditional branch, brk, …). Conditional
                    // branches are also terminators per `is_terminator`
                    // but we keep walking past them — the section may
                    // have another block immediately after.
                    if matches!(
                        mnem,
                        mcforge::isa::aarch64::Aarch64Mnemonic::Ret
                            | mcforge::isa::aarch64::Aarch64Mnemonic::Eret
                            | mcforge::isa::aarch64::Aarch64Mnemonic::B
                    ) {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
        cursor += 4;
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn disassemble_function_arm(container: &Container, entry_addr: u64) -> Option<Vec<DecodedInsn>> {
    let fd = armv7::disassemble_function_at(container, entry_addr)?;
    let mut out: Vec<DecodedInsn> = Vec::new();
    match fd {
        armv7::FunctionDisassembly::Arm(a) => {
            for i in a.instructions {
                out.push(DecodedInsn::Arm(i));
            }
        }
        armv7::FunctionDisassembly::Thumb(t) => {
            for i in t.instructions {
                out.push(DecodedInsn::Thumb(i));
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Disassemble every reachable instruction in `section`, given a
/// list of function entry addresses. Used by the loader to
/// pre-compute the per-section `Vec<DecodedInsn>` that the ARMv7
/// listing renders from. For AArch64 the loader currently
/// continues to decode on demand, so this returns `None` for
/// AArch64 to keep the AArch64 path byte-identical with today.
pub fn precompute_section_insns(
    container: &Container,
    section_index: usize,
    entry_points: &[u64],
) -> Option<Vec<DecodedInsn>> {
    let section = container.sections.get(section_index)?;
    if !matches!(section.kind, SectionKind::Text) {
        return None;
    }
    precompute_range_insns(
        container.architecture,
        section.address,
        section.size,
        &section.bytes,
        entry_points,
    )
}

/// Disassemble a byte range that the UI is treating as text.
///
/// This is the range-shaped counterpart to [`precompute_section_insns`].
/// It exists because a stripped ELF may have no section table: the UI can
/// still synthesize executable analysis ranges from PT_LOAD program headers,
/// but those ranges intentionally are not forged into mcforge `Section`s.
/// For x86 the entry-point list is ignored and the whole range is linearly
/// swept. For ARMv7 the list seeds recursive descent, exactly as for real
/// sections.
pub fn precompute_range_insns(
    architecture: Architecture,
    base: u64,
    memory_size: u64,
    bytes: &[u8],
    entry_points: &[u64],
) -> Option<Vec<DecodedInsn>> {
    match architecture {
        Architecture::Arm => precompute_arm_range(base, memory_size, bytes, entry_points),
        Architecture::X86_64 | Architecture::X86 => precompute_x86_range(architecture, base, bytes),
        _ => None,
    }
}

/// Linear-sweep every instruction in an x86 byte range. Unlike the
/// ARMv7 path there is no mode split and no recursive descent, so the
/// `entry_points` list isn't needed — mcforge decodes the range as one
/// contiguous stream from its base address. A mid-range decode failure
/// rejects the range (the tail is typically data/padding).
fn precompute_x86_range(
    architecture: Architecture,
    base: u64,
    bytes: &[u8],
) -> Option<Vec<DecodedInsn>> {
    let bitness = x86::bitness_for_architecture(architecture)?;
    let decoded = match x86::disassemble_bytes(base, bytes, bitness) {
        Ok(d) => d,
        // `disassemble_bytes` is all-or-nothing on error; fall back to
        // None so the loader treats the range as non-precomputed
        // rather than dropping it silently.
        Err(_) => return None,
    };
    Some(decoded.into_iter().map(DecodedInsn::X86).collect())
}

fn precompute_arm_range(
    base: u64,
    memory_size: u64,
    bytes: &[u8],
    entry_points: &[u64],
) -> Option<Vec<DecodedInsn>> {
    use armv7::arm::recursive::disassemble_recursive as arm_recursive;
    use armv7::recursive::disassemble_recursive as thumb_recursive;

    // Partition entry points by mode (low-bit set = Thumb).
    let end = base.saturating_add(memory_size);
    let in_section = |a: u64| {
        let real = a & !1u64;
        real >= base && real < end
    };
    let arm_entries: Vec<u64> = entry_points
        .iter()
        .copied()
        .filter(|&a| a & 1 == 0 && in_section(a))
        .collect();
    let thumb_entries: Vec<u64> = entry_points
        .iter()
        .copied()
        .filter(|&a| a & 1 == 1 && in_section(a))
        .collect();

    let mut by_addr: std::collections::BTreeMap<u64, DecodedInsn> =
        std::collections::BTreeMap::new();

    if !arm_entries.is_empty() {
        let dis = arm_recursive(base, bytes, &arm_entries);
        for i in dis.instructions {
            by_addr.insert(i.address, DecodedInsn::Arm(i));
        }
    }
    if !thumb_entries.is_empty() {
        let dis = thumb_recursive(base, bytes, &thumb_entries);
        for i in dis.instructions {
            by_addr.insert(i.address, DecodedInsn::Thumb(i));
        }
    }
    Some(by_addr.into_values().collect())
}
