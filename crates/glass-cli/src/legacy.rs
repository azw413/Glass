//! Legacy diagnostic / GUI-launch subcommands.
//!
//! These predate the automation verb surface and are intentionally kept
//! out of `main.rs` so the clap/dispatch module stays below the project
//! size ceiling. They are text-output tools rather than JSON verbs.

use std::path::PathBuf;

use anyhow::Result;

pub(crate) fn plt_probe(path: PathBuf) -> Result<()> {
    let bin = glass_arch_arm::Arm64Binary::open(&path)?;
    let c = &bin.container;
    println!("=== plt-like sections ===");
    for s in &c.sections {
        if s.name.contains("plt") || s.name.contains("got") {
            println!(
                "  {:30} addr=0x{:08x} size=0x{:08x} bytes={}",
                s.name,
                s.address,
                s.size,
                s.bytes.len(),
            );
        }
    }
    // Group relocations by section name.
    use std::collections::HashMap;
    let mut by_sec: HashMap<&str, Vec<&mcforge::container::Relocation>> = HashMap::new();
    for r in &c.relocations {
        let name = c
            .sections
            .get(r.section.0)
            .map(|s| s.name.as_str())
            .unwrap_or("?");
        by_sec.entry(name).or_default().push(r);
    }
    println!("=== relocation counts by target section ===");
    let mut names: Vec<&&str> = by_sec.keys().collect();
    names.sort();
    for n in names {
        println!("  {} : {}", n, by_sec[n].len());
    }
    for target in [".got.plt", ".got", ".rela.plt"] {
        if let Some(relocs) = by_sec.get(target) {
            println!("=== first 10 relocations targeting {} ===", target);
            for r in relocs.iter().take(10) {
                let sym_name = r
                    .symbol
                    .and_then(|id| c.symbols.get(id.0).map(|s| s.name.as_str()))
                    .unwrap_or("(no sym)");
                println!(
                    "  offset=0x{:08x} kind={:?} addend={} sym={}",
                    r.offset, r.kind, r.addend, sym_name,
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn dump_string_comments(
    path: PathBuf,
    section_arg: Option<String>,
    limit: usize,
) -> Result<()> {
    use std::sync::Arc;
    let bin = glass_arch_arm::Arm64Binary::open(&path)?;
    let symbols = glass_arch_arm::SymbolMap::build(&bin.container);

    // Find the requested text section (keeping its index for the
    // precompute call below).
    let pick = section_arg.as_deref();
    let (section_index, text_sec) = bin
        .container
        .sections
        .iter()
        .enumerate()
        .find(|(_, s)| {
            matches!(s.kind, mcforge::container::SectionKind::Text)
                && pick.map(|p| p == s.name).unwrap_or(true)
        })
        .ok_or_else(|| anyhow::anyhow!("no matching text section"))?;
    println!(
        "# Disassembling {} ({} bytes)",
        text_sec.name,
        text_sec.bytes.len()
    );

    // Variable-length ISAs (ARMv7 Thumb, x86/x86_64) must be
    // precomputed so the listing renderer doesn't chunk by 4 bytes;
    // AArch64 decodes on demand and leaves the slot empty. Mirrors
    // `glass_ui::loader::build_text_section_bytes`.
    let symbol_addresses: Vec<u64> = symbols.iter().map(|s| s.address).collect();
    let precomputed =
        glass_arch_arm::precompute_section_insns(&bin.container, section_index, &symbol_addresses)
            .map(Arc::new);

    let text = glass_ui::TextSectionBytes {
        base: text_sec.address,
        bytes: Arc::new(text_sec.bytes.clone()),
        precomputed,
        arch: bin.container.architecture,
    };
    // Build a DataPeek from non-text non-debug non-zero-base sections.
    // See LoadedBundle::data_sections loader for matching filter.
    let mut data_sections = Vec::new();
    let mut section_meta = Vec::new();
    for s in &bin.container.sections {
        if matches!(s.kind, mcforge::container::SectionKind::Text)
            || matches!(s.kind, mcforge::container::SectionKind::Debug)
            || s.bytes.is_empty()
            || s.address == 0
        {
            continue;
        }
        data_sections.push((s.address, Arc::new(s.bytes.clone())));
        section_meta.push(glass_ui::DataSectionMeta {
            name: s.name.clone(),
            base: s.address,
            size: s.bytes.len() as u64,
        });
    }
    let data = glass_ui::DataPeek {
        sections: data_sections,
        code_sections: Vec::new(),
        section_meta,
    };
    println!("# DataPeek has {} sections", data.sections.len());
    for (b, bytes) in &data.sections {
        println!("#   0x{:x}  ({} bytes)", b, bytes.len());
    }

    let rows = glass_ui::build_listing_rows(&text, &symbols, &data, None);
    let mut found = 0usize;
    let mut rows_with_arrows = 0usize;
    let mut total_segments = 0usize;
    let mut max_lane = 0u8;
    let mut solid = 0usize;
    let mut dotted = 0usize;
    for r in &rows {
        if let glass_ui::ListingRow::Instruction {
            address,
            comment,
            mnemonic,
            arrows,
            ..
        } = r
        {
            if comment.contains('"') {
                found += 1;
                if found <= limit {
                    println!("0x{:016x}  {}  {}", address, mnemonic, comment);
                }
            }
            if !arrows.is_empty() {
                rows_with_arrows += 1;
                total_segments += arrows.len();
                for s in arrows.iter() {
                    if s.lane > max_lane {
                        max_lane = s.lane;
                    }
                    match s.style {
                        glass_ui::ArrowStyle::Solid => solid += 1,
                        glass_ui::ArrowStyle::Dotted => dotted += 1,
                    }
                }
            }
        }
    }
    println!("# Total string comments: {found}");
    println!(
        "# Arrow rows: {rows_with_arrows}  segments: {total_segments}  max_lane: {max_lane}  solid_segs: {solid}  dotted_segs: {dotted}"
    );
    Ok(())
}

pub(crate) fn db_inject_tab(path: PathBuf, class_jni: String) -> Result<()> {
    let bytes = std::fs::read(&path)?;
    let id = glass_db::BundleId::from_bytes(&bytes);
    let db = glass_db::Database::open(false)?;
    let mut rec = db.load_bundle(&id)?.unwrap_or(glass_db::BundleRecord {
        schema_version: 1,
        label: path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string(),
        last_opened_unix: 0,
        artifacts: vec![],
        open_tabs: vec![],
        active_tab: None,
        expanded_paths: vec![],
        source_path: None,
        annotations_pane_open: false,
        window_tint: 0,
    });
    rec.open_tabs.push(glass_db::TabState::SmaliClass {
        class_jni,
        scroll_line: 0,
    });
    rec.active_tab = Some(rec.open_tabs.len() - 1);
    db.save_bundle(id, rec);
    db.flush()?;
    println!(
        "injected tab; relaunch `glass gui {}` to restore",
        path.display()
    );
    Ok(())
}

pub(crate) fn run_gui(path: Option<PathBuf>, fresh: bool) -> Result<()> {
    // The UI handles loading itself (background + progress bar). All we do
    // here is hand it the path.
    glass_ui::launch(path, fresh)
}

pub(crate) fn dump_arm64(path: PathBuf, limit: usize) -> Result<()> {
    let binary = glass_arch_arm::Arm64Binary::open(&path)?;
    let rows = glass_arch_arm::linear_sweep(&binary.container)?;
    println!(
        "# {} ({} bytes) — {} rows",
        path.display(),
        binary.bytes.len(),
        rows.len()
    );
    for row in rows.iter().take(limit) {
        println!(
            "0x{:016x}  {:02x} {:02x} {:02x} {:02x}  {}",
            row.address, row.bytes[0], row.bytes[1], row.bytes[2], row.bytes[3], row.text,
        );
    }
    Ok(())
}

pub(crate) fn dump_bundle(path: PathBuf) -> Result<()> {
    use glass_mobile::Bundle;
    match Bundle::open(&path)? {
        Bundle::Apk(apk) => {
            println!("APK: {}", apk.path.display());
            println!("  DEX files: {}", apk.dex_files.len());
            for d in &apk.dex_files {
                println!("    {}", d.name);
            }
            println!("  Native libs: {}", apk.native_libs.len());
            for lib in &apk.native_libs {
                let sm = glass_arch_arm::SymbolMap::build(&lib.binary.container);
                println!("    {}/{}  ({} symbols)", lib.abi, lib.name, sm.len());
                let mut plt_examples: Vec<&glass_arch_arm::Symbol> = sm
                    .iter()
                    .filter(|s| s.display_name.ends_with("@plt"))
                    .take(5)
                    .collect();
                for sym in sm.iter().take(5) {
                    println!(
                        "      {:016x}  size={:#x}  src={:?}  {}",
                        sym.address, sym.size, sym.sources, sym.display_name,
                    );
                }
                if sm.len() > 5 {
                    println!("      … ({} more)", sm.len() - 5);
                }
                if !plt_examples.is_empty() {
                    println!("      sample @plt:");
                    while let Some(sym) = plt_examples.pop() {
                        println!(
                            "        {:016x}  size={:#x}  {}",
                            sym.address, sym.size, sym.display_name,
                        );
                    }
                }
            }
        }
        Bundle::Ipa(ipa) => {
            println!("IPA: {}", ipa.path.display());
            println!("  app dir       : {}", ipa.app_dir);
            println!("  bundle id     : {:?}", ipa.info.bundle_id);
            println!("  display name  : {:?}", ipa.info.display_name);
            println!("  executable    : {:?}", ipa.info.executable);
            println!(
                "  version       : {:?} (build {:?})",
                ipa.info.short_version, ipa.info.build_version
            );
            println!("  min iOS       : {:?}", ipa.info.min_os);
            println!("  platform      : {:?}", ipa.info.platform);
            match &ipa.main_executable {
                Some(bin) => {
                    let sm = glass_arch_arm::SymbolMap::build(&bin.container);
                    println!(
                        "  main exec     : loaded ({} bytes, {} symbols)",
                        bin.bytes.len(),
                        sm.len()
                    );
                    for sym in sm.iter().take(5) {
                        println!("      {:016x}  {}", sym.address, sym.display_name);
                    }
                    if sm.len() > 5 {
                        println!("      … ({} more)", sm.len() - 5);
                    }
                    let stub_examples: Vec<&glass_arch_arm::Symbol> = sm
                        .iter()
                        .filter(|s| s.display_name.ends_with("@stubs"))
                        .take(5)
                        .collect();
                    let total_stubs = sm
                        .iter()
                        .filter(|s| s.display_name.ends_with("@stubs"))
                        .count();
                    if !stub_examples.is_empty() {
                        println!("      sample @stubs ({} total):", total_stubs);
                        for sym in &stub_examples {
                            println!(
                                "        {:016x}  size={:#x}  {}",
                                sym.address, sym.size, sym.display_name,
                            );
                        }
                    }
                }
                None => println!("  main exec     : (not loaded)"),
            }
            println!("  frameworks    : {}", ipa.frameworks.len());
            for fw in &ipa.frameworks {
                println!(
                    "      {}  ({} bytes)  {}",
                    fw.name,
                    fw.bytes.len(),
                    fw.archive_path
                );
            }
        }
    }
    Ok(())
}
