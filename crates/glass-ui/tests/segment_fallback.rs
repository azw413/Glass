//! Regression coverage for ELF binaries whose section-header table was
//! stripped. The UI should fall back to PT_LOAD-backed analysis ranges
//! instead of presenting the artifact as empty.

use std::path::Path;

use glass_arch_arm::Arm64Binary;
use glass_ui::{LeafKind, NativeSectionKind, SectionProvenance};
use mcforge::mc::InstructionInfo;

#[test]
fn sectionless_elf_uses_load_segments_for_listing_and_hex() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus/x86_64/libglass_x86_64-noshtab.so");
    let bin = Arm64Binary::open(&path).expect("open stripped-section ELF");
    assert!(
        bin.container.sections.is_empty(),
        "fixture must really have no container sections"
    );

    let bundle = glass_ui::snapshot_arm64(bin).expect("snapshot sectionless ELF");
    let artifact = bundle.artifact_ids[0].clone();
    let sections = bundle
        .native_sections
        .get(&artifact)
        .expect("native section metadata");

    assert!(bundle.uses_segment_fallback(&artifact));
    let load_sections: Vec<_> = sections
        .iter()
        .filter(|s| s.provenance == SectionProvenance::ElfProgramHeader)
        .collect();
    assert!(load_sections.len() >= 3, "expected multiple PT_LOAD ranges");
    assert!(
        load_sections.iter().all(|s| s.name.starts_with("LOAD[")),
        "fallback ranges should carry segment-style names: {sections:?}"
    );

    let text = load_sections
        .iter()
        .copied()
        .find(|s| matches!(s.kind, NativeSectionKind::Text))
        .expect("an executable PT_LOAD range");
    assert!(text.name.contains("r-x"));
    assert_eq!(text.address, 0x1000);
    assert_eq!(text.size, 0x159);
    assert_eq!(text.file_offset, Some(0x1000));
    assert_eq!(text.file_size, Some(0x159));

    let dynamic_names: Vec<_> = sections
        .iter()
        .filter(|s| s.provenance == SectionProvenance::ElfDynamic)
        .map(|s| s.name.as_ref())
        .collect();
    for expected in [".dynamic", ".dynsym", ".dynstr", ".gnu.hash"] {
        assert!(
            dynamic_names.contains(&expected),
            "missing recovered {expected}; dynamic ranges were {dynamic_names:?}"
        );
    }
    let dynsym = sections
        .iter()
        .find(|s| s.name.as_ref() == ".dynsym")
        .expect("recovered dynsym range");
    assert!(dynsym.file_offset.is_some());
    assert!(dynsym.file_size.is_some_and(|size| size > 0));
    assert!(
        bundle
            .data_sections
            .contains_key(&(artifact.clone(), ".dynsym".to_string())),
        "recovered dynsym table should be hex-viewable"
    );

    let symbols = bundle
        .symbol_maps
        .get(&artifact)
        .expect("merged symbol map");
    assert!(
        symbols.iter().any(|symbol| symbol.name == "glass_add"),
        "recovered dynamic symbols should seed analysis: {:?}",
        symbols
            .iter()
            .map(|symbol| &symbol.name)
            .collect::<Vec<_>>()
    );

    let text_name = text.name.to_string();
    let key = (artifact.clone(), text_name.clone());
    let text_bytes = bundle
        .text_sections
        .get(&key)
        .expect("fallback text range registered for listing");
    assert_eq!(text_bytes.bytes.len(), 0x159);
    assert!(
        text_bytes
            .precomputed
            .as_ref()
            .is_some_and(|insns| !insns.is_empty()),
        "x86-64 fallback listing should have linearly swept instructions"
    );
    let rows = glass_ui::build_listing_rows(
        text_bytes,
        bundle
            .symbol_maps
            .get(&artifact)
            .expect("merged symbol map"),
        &glass_ui::DataPeek::empty(),
        None,
    );
    assert!(
        rows.iter().any(|row| matches!(
            row,
            glass_ui::ListingRow::SymbolHeader { name } if name.as_ref() == "glass_add"
        )),
        "recovered dynamic symbols should label the listing"
    );

    assert!(
        sections
            .iter()
            .filter(|s| !matches!(s.kind, NativeSectionKind::Text))
            .any(|s| bundle
                .data_sections
                .contains_key(&(artifact.clone(), s.name.to_string()))),
        "at least one non-executable fallback range should be hex-viewable"
    );

    assert!(
        bundle.kinds.iter().any(|kind| matches!(
            kind,
            LeafKind::Listing { section, .. } if section == &text_name
        )),
        "the tree should expose the executable segment as a listing leaf"
    );
    assert!(
        bundle.kinds.iter().any(|kind| matches!(
            kind,
            LeafKind::Hex { section, .. }
                if section.starts_with("LOAD[") && !section.contains("r-x")
        )),
        "the tree should expose non-executable segments as hex leaves"
    );
    assert!(
        bundle.kinds.iter().any(|kind| matches!(
            kind,
            LeafKind::Hex { section, .. } if section == ".dynsym"
        )),
        "the tree should expose the recovered dynsym table as a hex leaf"
    );

    let search = glass_ui::build_search_index(&bundle);
    assert!(
        search
            .entries
            .iter()
            .any(|entry| entry.display == text_name),
        "fallback ranges should be searchable by their segment names"
    );
}

#[test]
fn sectionless_armv7_dynamic_symbols_seed_precomputation() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus/armv7/libtool-checker-noshtab.so");
    let bin = Arm64Binary::open(&path).expect("open sectionless ARM fixture");
    assert!(
        bin.container.sections.is_empty(),
        "ARM fixture must really have no container sections"
    );
    assert!(
        bin.container
            .defined_symbols()
            .any(|symbol| symbol.name == "_Z6existsPKc"),
        "mcforge should recover the exported ARM dynamic symbol"
    );
    assert!(
        !bin.container
            .elf_image
            .as_ref()
            .expect("elf image")
            .recovered_dynamic_relocations
            .is_empty(),
        "mcforge should recover sectionless ARM dynamic relocations"
    );

    let bundle = glass_ui::snapshot_arm64(bin).expect("snapshot sectionless ARM ELF");
    let artifact = bundle.artifact_ids[0].clone();
    let symbols = bundle
        .symbol_maps
        .get(&artifact)
        .expect("merged symbol map");
    assert!(symbols.iter().any(|symbol| symbol.display_name == "exists"));

    let sections = bundle
        .native_sections
        .get(&artifact)
        .expect("native section metadata");
    let text = sections
        .iter()
        .find(|section| matches!(section.kind, NativeSectionKind::Text))
        .expect("executable PT_LOAD range");
    let key = (artifact.clone(), text.name.to_string());
    let text_bytes = bundle
        .text_sections
        .get(&key)
        .expect("ARM text range registered for listing");
    let precomputed = text_bytes
        .precomputed
        .as_ref()
        .expect("ARM text range should carry recursive-descent instructions");
    assert!(
        precomputed
            .iter()
            .any(|instruction| instruction.address() == 0x11b8),
        "recursive descent should decode from the recovered exported function"
    );
    assert!(
        precomputed
            .iter()
            .any(|instruction| matches!(instruction.address(), 0x113c | 0x1150)),
        "fini-array entries should seed additional sectionless analysis"
    );
}

#[test]
fn normal_elf_sections_remain_authoritative() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus/x86_64/libglass_x86_64.so");
    let bin = Arm64Binary::open(&path).expect("open sectioned ELF");
    let artifact = glass_db::ArtifactId::from_bytes(&bin.bytes);
    let bundle = glass_ui::snapshot_arm64(bin).expect("snapshot sectioned ELF");
    let sections = bundle
        .native_sections
        .get(&artifact)
        .expect("native section metadata");

    assert!(!bundle.uses_segment_fallback(&artifact));
    assert!(sections
        .iter()
        .all(|s| s.provenance == SectionProvenance::SectionHeader));
    assert!(sections.iter().any(|s| s.name.as_ref() == ".text"));
    assert!(bundle
        .text_sections
        .contains_key(&(artifact, ".text".to_string())));
}

#[test]
fn overlapping_segment_extents_do_not_amplify_memory() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus/x86_64/libglass_x86_64-noshtab.so");
    let mut bytes = std::fs::read(path).expect("read fixture");
    let phoff = u64::from_le_bytes(bytes[0x20..0x28].try_into().unwrap()) as usize;
    let phentsize = u16::from_le_bytes(bytes[0x36..0x38].try_into().unwrap()) as usize;
    let phnum = u16::from_le_bytes(bytes[0x38..0x3a].try_into().unwrap()) as usize;
    let first_load = (0..phnum)
        .map(|i| phoff + i * phentsize)
        .find(|&off| u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) == 1)
        .expect("fixture has a PT_LOAD header");

    // Turn every program header into the same whole-remaining-file LOAD.
    // The fallback must not copy that overlapping extent once per header.
    let mut template = bytes[first_load..first_load + phentsize].to_vec();
    let file_offset = u64::from_le_bytes(template[8..16].try_into().unwrap()) as usize;
    let extent = (bytes.len() - file_offset) as u64;
    template[32..40].copy_from_slice(&extent.to_le_bytes());
    template[40..48].copy_from_slice(&extent.to_le_bytes());
    for i in 0..phnum {
        let off = phoff + i * phentsize;
        bytes[off..off + phentsize].copy_from_slice(&template);
    }

    let bin = Arm64Binary::from_bytes("overlapping-segments.so".into(), bytes)
        .expect("parse overlapping-segment ELF");
    let bundle = glass_ui::snapshot_arm64(bin).expect("snapshot overlapping-segment ELF");
    let artifact = bundle.artifact_ids[0].clone();
    let sections = bundle
        .native_sections
        .get(&artifact)
        .expect("native section metadata");
    assert_eq!(
        sections.len(),
        2,
        "copy budget should admit overlap slack but drop repeated whole-file extents"
    );
}
