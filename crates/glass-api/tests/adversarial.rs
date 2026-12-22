//! Adversarial input coverage for bundle opening and export.
//!
//! These inputs are generated rather than checked in: the point is
//! not the exact byte stream, but that malformed or unusual containers
//! either load through a documented compatibility path or return an
//! error without panicking / crashing the caller.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use glass_api::{export_to_path, EditMap, EditPatch};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

fn corpus(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests/corpus")
        .join(rel)
}

fn tempdir(test: &str) -> PathBuf {
    let n = NEXT_TEMP.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "glass-adversarial-{}-{test}-{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create adversarial tempdir");
    dir
}

fn write(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap_or_else(|e| panic!("writing {}: {e}", path.display()));
}

fn write_zip(path: &Path, entries: &[(&str, Vec<u8>)]) {
    let file = fs::File::create(path).expect("create test zip");
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, bytes) in entries {
        zip.start_file(*name, options).expect("start zip entry");
        zip.write_all(bytes).expect("write zip entry");
    }
    zip.finish().expect("finish test zip");
}

fn read_zip_entries(path: &Path) -> Vec<(String, Vec<u8>)> {
    let file = fs::File::open(path).expect("open source zip");
    let mut zip = zip::ZipArchive::new(file).expect("read source zip");
    let mut entries = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).expect("read zip entry");
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).expect("read zip entry bytes");
        entries.push((entry.name().to_string(), bytes));
    }
    entries
}

#[test]
fn truncated_and_corrupt_native_inputs_error_without_panicking() {
    let dir = tempdir("native");
    let elf = fs::read(corpus("x86_64/libglass_x86_64.so")).expect("read ELF fixture");
    let pe = fs::read(corpus("pe/glass_pe.dll")).expect("read PE fixture");

    let truncated_elf = dir.join("truncated.so");
    write(&truncated_elf, &elf[..256]);
    assert!(
        glass_api::open(&truncated_elf).is_err(),
        "truncated ELF should not open"
    );

    let mut bad_elf = elf.clone();
    bad_elf[1] = b'X';
    let corrupt_elf = dir.join("corrupt.so");
    write(&corrupt_elf, &bad_elf);
    assert!(
        glass_api::open(&corrupt_elf).is_err(),
        "ELF with corrupt magic should not open"
    );

    let truncated_pe = dir.join("truncated.dll");
    write(&truncated_pe, &pe[..128]);
    assert!(
        glass_api::open(&truncated_pe).is_err(),
        "truncated PE should not open"
    );

    let random = dir.join("random.so");
    write(&random, b"this is definitely not a native container");
    assert!(
        glass_api::open(&random).is_err(),
        "random bytes should not open as a native container"
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn malformed_archives_and_dex_inputs_error_without_panicking() {
    let dir = tempdir("archives");

    let not_zip_apk = dir.join("not-a-zip.apk");
    write(&not_zip_apk, b"not a zip archive");
    assert!(
        glass_api::open(&not_zip_apk).is_err(),
        "non-zip APK should not open"
    );

    let valid_apk = corpus("android/glass_fixture.apk");
    let apk_bytes = fs::read(&valid_apk).expect("read APK fixture");
    let truncated_apk = dir.join("truncated.apk");
    write(&truncated_apk, &apk_bytes[..apk_bytes.len() / 2]);
    assert!(
        glass_api::open(&truncated_apk).is_err(),
        "truncated APK zip should not open"
    );

    let corrupt_dex_apk = dir.join("corrupt-dex.apk");
    write_zip(
        &corrupt_dex_apk,
        &[("classes.dex", b"definitely not a dex file".to_vec())],
    );
    assert!(
        glass_api::open(&corrupt_dex_apk).is_err(),
        "APK containing a corrupt DEX should not open"
    );

    let empty_apk = dir.join("empty.apk");
    write_zip(
        &empty_apk,
        &[("res/raw/readme.txt", b"not an apk".to_vec())],
    );
    assert!(
        glass_api::open(&empty_apk).is_err(),
        "zip with no loadable APK artifacts should not open"
    );

    let empty_ipa = dir.join("empty.ipa");
    write_zip(&empty_ipa, &[("README.txt", b"not an ipa".to_vec())]);
    assert!(
        glass_api::open(&empty_ipa).is_err(),
        "zip without a Payload app should not open as an IPA"
    );

    let not_zip_ipa = dir.join("not-a-zip.ipa");
    write(&not_zip_ipa, b"not a zip archive");
    assert!(
        glass_api::open(&not_zip_ipa).is_err(),
        "non-zip IPA should not open"
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn multi_dex_apk_loads_every_dex_group() {
    let dir = tempdir("multidex");
    let source = corpus("android/glass_fixture.apk");
    let mut entries = read_zip_entries(&source);
    let classes = entries
        .iter()
        .find(|(name, _)| name == "classes.dex")
        .expect("fixture has classes.dex")
        .1
        .clone();
    entries.push(("classes2.dex".to_string(), classes));
    let entries: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.clone()))
        .collect();
    let path = dir.join("multidex.apk");
    write_zip(&path, &entries);

    let bundle = glass_api::open(&path).expect("open multi-DEX APK");
    let groups = bundle.dex_groups();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].name, "classes.dex");
    assert_eq!(groups[1].name, "classes2.dex");
    assert_eq!(groups[0].classes.len(), groups[1].classes.len());
    assert!(!groups[0].classes.is_empty());

    let _ = fs::remove_dir_all(dir);
}

fn wrap_in_fat_macho(slice: &[u8]) -> Vec<u8> {
    const CPU_TYPE_ARM64: u32 = 0x0100_000C;
    let offset = 0x1000usize;
    let mut out = Vec::new();
    out.extend_from_slice(&0xCAFE_BABEu32.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes()); // one architecture
    out.extend_from_slice(&CPU_TYPE_ARM64.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // plain arm64 subtype
    out.extend_from_slice(&(offset as u32).to_be_bytes());
    out.extend_from_slice(&(slice.len() as u32).to_be_bytes());
    out.extend_from_slice(&12u32.to_be_bytes()); // 4096-byte alignment
    out.resize(offset, 0);
    out.extend_from_slice(slice);
    out
}

#[test]
fn fat_macho_loads_through_arm64_slice_and_truncated_wrapper_errors() {
    let dir = tempdir("fat-macho");
    let thin = fs::read(corpus("macho/libgreet_objc.dylib")).expect("read Mach-O fixture");
    let fat = wrap_in_fat_macho(&thin);
    let fat_path = dir.join("libgreet_fat.dylib");
    write(&fat_path, &fat);

    let bundle = glass_api::open(&fat_path).expect("open synthetic fat Mach-O");
    let inspect = bundle.inspect();
    assert_eq!(inspect.artifacts.len(), 1);
    assert_eq!(inspect.artifacts[0].architecture, "Aarch64");
    let rows = bundle
        .disasm("libgreet_fat.dylib", Some("__text"), Some(4))
        .expect("disassemble thinned arm64 slice")
        .rows;
    assert!(!rows.is_empty());

    let truncated = dir.join("truncated-fat.dylib");
    write(&truncated, &fat[..64]);
    assert!(
        glass_api::open(&truncated).is_err(),
        "truncated fat wrapper should not open"
    );

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn export_rejects_empty_unknown_and_out_of_range_patch_inputs() {
    let dir = tempdir("export");
    let bundle = glass_api::open(corpus("pe/glass_pe.dll")).expect("open PE fixture");

    let out = dir.join("empty.dll");
    let err = export_to_path(&bundle, &EditMap::new(), &out)
        .expect_err("empty edit map must be rejected");
    assert!(format!("{err:#}").contains("no edits"));

    let mut unknown = EditMap::new();
    unknown.insert(
        glass_db::ArtifactId::from_bytes(b"not an artifact in this bundle"),
        vec![EditPatch {
            vaddr: 0x180001000,
            new_bytes: vec![0x90],
        }],
    );
    let err =
        export_to_path(&bundle, &unknown, &out).expect_err("unknown artifact id must be rejected");
    assert!(format!("{err:#}").contains("no artifact"));

    let artifact = bundle
        .resolve_artifact("glass_pe.dll")
        .expect("resolve PE artifact")
        .clone();
    let mut out_of_range = EditMap::new();
    out_of_range.insert(
        artifact,
        vec![EditPatch {
            vaddr: 0xdead_beef,
            new_bytes: vec![0x90],
        }],
    );
    let err = export_to_path(&bundle, &out_of_range, &out)
        .expect_err("out-of-range patch must be rejected");
    let message = format!("{err:#}");
    assert!(
        message.contains("doesn't land inside") || message.contains("no section covers"),
        "unexpected error: {message}"
    );

    let _ = fs::remove_dir_all(dir);
}
