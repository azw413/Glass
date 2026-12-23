//! Native analysis ranges used by the loader.
//!
//! Most containers describe their useful byte ranges with section headers.
//! Linked ELF binaries are different: section headers are optional linker
//! metadata, while PT_LOAD program headers are the runtime contract. This
//! module normalizes both cases into one loader-facing shape. Real section
//! headers remain authoritative; when an ELF has no sections at all, we
//! synthesize coarse ranges from PT_LOAD and exact table ranges from
//! PT_DYNAMIC so the artifact is still browsable.

use std::sync::Arc;

use mcforge::container::{BinaryFormat, Container, ElfDynamicRangeKind, ElfImage};

use crate::{NativeSectionKind, SectionProvenance};

const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

/// One contiguous native byte range the UI can display.
///
/// Bytes are shared in an `Arc` because the same range may participate in
/// section metadata, hex storage, and listing storage. `size` is the memory
/// size and may exceed `bytes.len()` for a range with a zero-filled tail.
#[derive(Clone)]
pub(crate) struct AnalysisSection {
    pub name: String,
    pub address: u64,
    pub size: u64,
    pub bytes: Arc<Vec<u8>>,
    pub kind: NativeSectionKind,
    pub provenance: SectionProvenance,
    /// File-backed extent for segment- or dynamic-table-synthesized ranges.
    /// `None` for real container sections because mcforge's neutral section model does not
    /// retain a format-independent file offset.
    pub file_offset: Option<u64>,
    pub file_size: Option<u64>,
}

impl AnalysisSection {
    pub fn is_text(&self) -> bool {
        matches!(self.kind, NativeSectionKind::Text)
    }

    pub fn contains_symbol_addr(&self, addr: u64) -> bool {
        let real = addr & !1u64;
        real >= self.address && real < self.address.saturating_add(self.size)
    }
}

/// Return the ranges that should drive native analysis for `container`.
///
/// Sections always win when present. The fallback is deliberately narrow:
/// only an ELF whose container-wide section list is empty uses PT_LOAD /
/// PT_DYNAMIC synthesis. Partially-corrupt or partially-stripped section
/// tables need more careful conflict resolution and are left to a later
/// milestone.
pub(crate) fn analysis_sections(
    binary_bytes: &[u8],
    container: &Container,
) -> Vec<AnalysisSection> {
    if !container.sections.is_empty() {
        return container
            .sections
            .iter()
            .map(|sec| AnalysisSection {
                name: sec.name.clone(),
                address: sec.address,
                size: sec.size,
                bytes: Arc::new(sec.bytes.clone()),
                kind: NativeSectionKind::from_container(sec.kind),
                provenance: SectionProvenance::SectionHeader,
                file_offset: None,
                file_size: None,
            })
            .collect();
    }

    if !matches!(container.format, BinaryFormat::Elf) {
        return Vec::new();
    }
    let Some(elf) = container.elf_image.as_ref() else {
        return Vec::new();
    };

    // Valid PT_LOAD file extents are essentially disjoint, so their total
    // file-backed size is proportional to the input size. A malformed ELF
    // can however declare many overlapping whole-file segments; copying each
    // range independently would turn a small file into a large memory
    // amplification. Allow normal overlap slack but keep total copied bytes
    // linear in the input size.
    let copy_budget = (binary_bytes.len() as u64).saturating_mul(2);
    let mut copied_bytes = 0u64;
    let mut out = Vec::new();
    for (index, ph) in elf.program_headers.iter().enumerate() {
        let Some(section) = segment_section(binary_bytes, index, ph) else {
            continue;
        };
        let file_size = section.file_size.unwrap_or(0);
        if copied_bytes.saturating_add(file_size) > copy_budget {
            continue;
        }
        copied_bytes += file_size;
        out.push(section);
    }

    // PT_DYNAMIC points at the dynamic linker tables even when no section
    // headers name them. mcforge recovers exact file-backed extents for the
    // tables it can size; expose those as their own hex-viewable ranges so
    // users can inspect dynsym/dynstr/relocations rather than only the
    // containing coarse LOAD segment. They overlap the LOAD ranges by
    // construction, so keep them inside the same copy-safety budget.
    for range in &elf.dynamic_ranges {
        let Some(section) = dynamic_range_section(binary_bytes, range) else {
            continue;
        };
        if copied_bytes.saturating_add(range.size) > copy_budget {
            continue;
        }
        copied_bytes += range.size;
        out.push(section);
    }
    out.sort_by(|a, b| a.address.cmp(&b.address).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Seed addresses used for ISA-dependent precomputation.
///
/// Symbol tables are the normal source; mcforge recovers `.dynsym` through
/// PT_DYNAMIC when section headers are absent. `e_entry` is still useful for
/// executables with no exported entry symbols and costs nothing to include
/// when it is zero or outside every text range.
pub(crate) fn analysis_entry_points(
    binary_bytes: &[u8],
    container: &mcforge::container::Container,
    symbols: Option<&glass_arch_arm::SymbolMap>,
) -> Vec<u64> {
    let mut out: Vec<u64> = symbols
        .map(|sm| sm.iter().map(|s| s.address).collect())
        .unwrap_or_default();
    if container.sections.is_empty() {
        if let Some(elf) = container.elf_image.as_ref() {
            if elf.e_entry != 0 {
                out.push(elf.e_entry);
            }
            out.extend(dynamic_initializer_entry_points(binary_bytes, elf));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

// ELF dynamic tags whose values are function entry points. `object` does
// not re-export these through mcforge's neutral API; the numbers are part
// of the stable ELF ABI.
const DT_INIT: u64 = 12;
const DT_FINI: u64 = 13;

/// Recover constructor/destructor entry points from a sectionless ELF.
///
/// ELF32 REL relocations use the array slot itself as an implicit addend,
/// so reading the file bytes is sufficient there. ELF64 RELA relocations
/// instead keep the target in the relocation's explicit addend and the
/// array slot is commonly zero in the file. Consult both representations;
/// deduplication happens in the caller. This is one of the places the
/// recovered relocation metadata directly improves analysis rather than
/// being merely inspectable bytes.
fn dynamic_initializer_entry_points(binary_bytes: &[u8], elf: &ElfImage) -> Vec<u64> {
    use mcforge::container::ElfDynamicRangeKind as K;

    let is_64 = match binary_bytes.get(4) {
        Some(1) => false,
        Some(2) => true,
        _ => return Vec::new(),
    };
    let little_endian = match binary_bytes.get(5) {
        Some(1) => true,
        Some(2) => false,
        _ => return Vec::new(),
    };
    let word_size = if is_64 { 8 } else { 4 };
    let read_word = |bytes: &[u8]| -> Option<u64> {
        if is_64 {
            let raw: [u8; 8] = bytes.try_into().ok()?;
            Some(if little_endian {
                u64::from_le_bytes(raw)
            } else {
                u64::from_be_bytes(raw)
            })
        } else {
            let raw: [u8; 4] = bytes.try_into().ok()?;
            Some(u64::from(if little_endian {
                u32::from_le_bytes(raw)
            } else {
                u32::from_be_bytes(raw)
            }))
        }
    };

    let mut out = Vec::new();
    for entry in &elf.dynamic {
        if matches!(entry.tag, DT_INIT | DT_FINI) && entry.value != 0 {
            out.push(entry.value);
        }
    }

    for range in &elf.dynamic_ranges {
        if !matches!(range.kind, K::InitArray | K::FiniArray | K::PreinitArray) {
            continue;
        }
        let Ok(start) = usize::try_from(range.file_offset) else {
            continue;
        };
        let Ok(len) = usize::try_from(range.size) else {
            continue;
        };
        let Some(end) = start.checked_add(len) else {
            continue;
        };
        let Some(table) = binary_bytes.get(start..end) else {
            continue;
        };
        for word in table.chunks_exact(word_size) {
            if let Some(value) = read_word(word) {
                if value != 0 {
                    out.push(value);
                }
            }
        }
        let Some(range_end) = range.vaddr.checked_add(range.size) else {
            continue;
        };
        for relocation in &elf.recovered_dynamic_relocations {
            if relocation.address >= range.vaddr && relocation.address < range_end {
                if let Some(addend) = relocation.addend {
                    if let Ok(addend) = u64::try_from(addend) {
                        if addend != 0 {
                            out.push(addend);
                        }
                    }
                }
            }
        }
    }
    out
}

fn dynamic_range_section(
    binary_bytes: &[u8],
    range: &mcforge::container::ElfDynamicRange,
) -> Option<AnalysisSection> {
    range.vaddr.checked_add(range.size)?;
    let start = usize::try_from(range.file_offset).ok()?;
    let len = usize::try_from(range.size).ok()?;
    let end = start.checked_add(len)?;
    if end > binary_bytes.len() {
        return None;
    }

    Some(AnalysisSection {
        name: dynamic_range_name(range.kind).to_string(),
        address: range.vaddr,
        size: range.size,
        bytes: Arc::new(binary_bytes[start..end].to_vec()),
        kind: dynamic_range_section_kind(range.kind),
        provenance: SectionProvenance::ElfDynamic,
        file_offset: Some(range.file_offset),
        file_size: Some(range.size),
    })
}

fn dynamic_range_name(kind: ElfDynamicRangeKind) -> &'static str {
    match kind {
        ElfDynamicRangeKind::Dynamic => ".dynamic",
        ElfDynamicRangeKind::DynSym => ".dynsym",
        ElfDynamicRangeKind::DynStr => ".dynstr",
        ElfDynamicRangeKind::SysVHash => ".hash",
        ElfDynamicRangeKind::GnuHash => ".gnu.hash",
        ElfDynamicRangeKind::RelaDyn => ".rela.dyn",
        ElfDynamicRangeKind::RelDyn => ".rel.dyn",
        ElfDynamicRangeKind::PltRelocations => "PLT relocations",
        ElfDynamicRangeKind::InitArray => ".init_array",
        ElfDynamicRangeKind::FiniArray => ".fini_array",
        ElfDynamicRangeKind::PreinitArray => ".preinit_array",
        ElfDynamicRangeKind::Versym => ".gnu.version",
        _ => "dynamic table",
    }
}

fn dynamic_range_section_kind(kind: ElfDynamicRangeKind) -> NativeSectionKind {
    match kind {
        ElfDynamicRangeKind::Dynamic
        | ElfDynamicRangeKind::InitArray
        | ElfDynamicRangeKind::FiniArray
        | ElfDynamicRangeKind::PreinitArray => NativeSectionKind::Data,
        ElfDynamicRangeKind::DynSym
        | ElfDynamicRangeKind::DynStr
        | ElfDynamicRangeKind::SysVHash
        | ElfDynamicRangeKind::GnuHash
        | ElfDynamicRangeKind::RelaDyn
        | ElfDynamicRangeKind::RelDyn
        | ElfDynamicRangeKind::PltRelocations
        | ElfDynamicRangeKind::Versym => NativeSectionKind::Rodata,
        _ => NativeSectionKind::Other,
    }
}

fn segment_section(
    binary_bytes: &[u8],
    index: usize,
    ph: &mcforge::container::ProgramHeader,
) -> Option<AnalysisSection> {
    if ph.p_type != PT_LOAD || ph.p_memsz == 0 || ph.p_filesz > ph.p_memsz {
        return None;
    }
    ph.p_vaddr.checked_add(ph.p_memsz)?;
    let start = usize::try_from(ph.p_offset).ok()?;
    let file_size = usize::try_from(ph.p_filesz).ok()?;
    let end = start.checked_add(file_size)?;
    if end > binary_bytes.len() {
        return None;
    }

    let permissions = elf_permissions(ph.p_flags);
    let kind = if ph.p_filesz == 0 {
        NativeSectionKind::Bss
    } else if ph.p_flags & PF_X != 0 {
        NativeSectionKind::Text
    } else if ph.p_flags & PF_W != 0 {
        NativeSectionKind::Data
    } else {
        NativeSectionKind::Rodata
    };

    Some(AnalysisSection {
        name: format!("LOAD[{index}] {permissions}"),
        address: ph.p_vaddr,
        size: ph.p_memsz,
        bytes: Arc::new(binary_bytes[start..end].to_vec()),
        kind,
        provenance: SectionProvenance::ElfProgramHeader,
        file_offset: Some(ph.p_offset),
        file_size: Some(ph.p_filesz),
    })
}

fn elf_permissions(flags: u32) -> String {
    let mut out = String::with_capacity(3);
    out.push(if flags & PF_R != 0 { 'r' } else { '-' });
    out.push(if flags & PF_W != 0 { 'w' } else { '-' });
    out.push(if flags & PF_X != 0 { 'x' } else { '-' });
    out
}

#[cfg(test)]
mod tests {
    use super::elf_permissions;

    #[test]
    fn permissions_are_rendered_in_rwx_order() {
        assert_eq!(elf_permissions(4), "r--");
        assert_eq!(elf_permissions(5), "r-x");
        assert_eq!(elf_permissions(6), "rw-");
        assert_eq!(elf_permissions(0), "---");
    }
}
