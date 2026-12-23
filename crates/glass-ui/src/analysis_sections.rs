//! Native analysis ranges used by the loader.
//!
//! Most containers describe their useful byte ranges with section headers.
//! Linked ELF binaries are different: section headers are optional linker
//! metadata, while PT_LOAD program headers are the runtime contract. This
//! module normalizes both cases into one loader-facing shape. Real section
//! headers remain authoritative; when an ELF has no sections at all, we
//! synthesize coarse ranges from PT_LOAD so the artifact is still browsable.

use std::sync::Arc;

use mcforge::container::{BinaryFormat, Container};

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
    /// File-backed extent for segment-synthesized ranges. `None` for real
    /// container sections because mcforge's neutral section model does not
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
/// Sections always win when present. The fallback is deliberately narrow for
/// milestone 1: only an ELF whose container-wide section list is empty uses
/// PT_LOAD synthesis. Partially-corrupt or partially-stripped section tables
/// need more careful conflict resolution and are left to a later milestone.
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
    out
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
