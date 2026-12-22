//! Edit → export → reopen round-trips for every container family in
//! the corpus. These tests exercise the exporter as a mutating
//! pipeline rather than only checking that replacement bytes land in
//! a zip entry.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;

use glass_api::{
    export_to_path, export_to_path_full, export_to_path_with_smali, ApkAdditions, EditMap,
    EditPatch, ManifestEditMap, PlistEditMap, SmaliEditMap,
};

fn corpus(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests/corpus")
        .join(rel)
}

fn output(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("glass-roundtrip-{}-{name}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

fn first_row(bundle: &glass_api::Bundle, artifact: &str, section: &str) -> glass_api::DisasmRow {
    bundle
        .disasm(artifact, Some(section), Some(1))
        .expect("disassemble exported artifact")
        .rows
        .into_iter()
        .next()
        .expect("exported text section has rows")
}

#[test]
fn pe_native_export_roundtrip() {
    let bundle = glass_api::open(corpus("pe/glass_pe.dll")).expect("open PE fixture");
    let artifact = bundle
        .resolve_artifact("glass_pe.dll")
        .expect("resolve PE artifact")
        .clone();
    let mut edits = EditMap::new();
    edits.insert(
        artifact,
        vec![EditPatch {
            vaddr: 0x180001000,
            // xor eax,eax ; ret — exactly replaces the first lea.
            new_bytes: vec![0x31, 0xc0, 0xc3],
        }],
    );

    let out = output("pe.dll");
    export_to_path(&bundle, &edits, &out).expect("export patched PE");
    let reopened = glass_api::open(&out).expect("reopen patched PE");
    let exported_label = out
        .file_name()
        .and_then(|name| name.to_str())
        .expect("exported PE filename");
    let first = first_row(&reopened, exported_label, ".text");
    assert_eq!(first.bytes, "31 c0");
    assert_eq!(first.mnemonic, "xor");
    let _ = std::fs::remove_file(out);
}

#[test]
fn apk_and_aab_native_and_dex_export_roundtrip() {
    for (fixture, out_name) in [
        ("android/glass_fixture.apk", "patched.apk"),
        ("android/glass_fixture.aab", "patched.aab"),
    ] {
        let bundle = glass_api::open(corpus(fixture)).expect("open Android fixture");
        let artifact = bundle
            .resolve_artifact("x86_64/libglass.so")
            .expect("resolve x86 artifact")
            .clone();
        let mut edits = EditMap::new();
        edits.insert(
            artifact,
            vec![EditPatch {
                vaddr: 0x1060,
                // xor rax,rax ; ret ; nop padding — replaces the first
                // seven-byte lea without shifting the section.
                new_bytes: vec![0x48, 0x31, 0xc0, 0xc3, 0x90, 0x90, 0x90],
            }],
        );

        let (dex_artifact, class_jni) = bundle
            .resolve_smali_class("Lcom/example/Greeter;")
            .expect("resolve Greeter DEX owner");
        let original = bundle
            .smali(&class_jni)
            .expect("read original Greeter smali")
            .smali;
        let rewritten = original.replace("hello from glass", "patched from glass");
        assert_ne!(original, rewritten);
        let rewritten_class = smali::types::SmaliClass::from_smali(&rewritten)
            .expect("parse rewritten Greeter smali");
        let mut class_edits = HashMap::new();
        class_edits.insert(class_jni, rewritten_class);
        let mut smali_edits = SmaliEditMap::new();
        smali_edits.insert(dex_artifact, class_edits);

        let out = output(out_name);
        export_to_path_with_smali(&bundle, &edits, &smali_edits, &ApkAdditions::new(), &out)
            .expect("export patched Android bundle");

        let reopened = glass_api::open(&out).expect("reopen patched Android bundle");
        assert_eq!(reopened.inspect().artifacts.len(), 2);
        let first = first_row(&reopened, "x86_64/libglass.so", ".text");
        assert_eq!(first.bytes, "48 31 c0");
        assert_eq!(first.mnemonic, "xor");
        let smali = reopened
            .smali("Lcom/example/Greeter;")
            .expect("read exported Greeter smali")
            .smali;
        assert!(smali.contains("patched from glass"));
        assert!(!smali.contains("hello from glass"));
        let _ = std::fs::remove_file(out);
    }
}

#[test]
fn ipa_plist_export_roundtrip() {
    let bundle = glass_api::open(corpus("ipa/GlassFixture.ipa")).expect("open IPA fixture");
    let plist_path = "Payload/GlassFixture.app/Info.plist";
    let edited_plist = edited_fixture_plist();
    let mut plist_edits = PlistEditMap::new();
    plist_edits.insert(plist_path.to_string(), edited_plist.into_bytes());

    let out = output("plist-only.ipa");
    export_to_path_full(
        &bundle,
        &EditMap::new(),
        &SmaliEditMap::new(),
        &ApkAdditions::new(),
        &plist_edits,
        &ManifestEditMap::new(),
        &out,
    )
    .expect("export plist-edited IPA");

    let reopened = glass_api::open(&out).expect("reopen plist-edited IPA");
    assert_eq!(reopened.inspect().artifacts.len(), 2);
    assert_eq!(exported_plist_version(&out), Some("2".to_string()));
    let _ = std::fs::remove_file(out);
}

// mcforge's linked Mach-O writer deliberately re-signs through the
// platform `codesign` tool, so the native-splice half of IPA export is
// macOS-only. The archive/plist path above is platform-independent.
#[cfg(target_os = "macos")]
#[test]
fn ipa_native_export_roundtrip() {
    let bundle = glass_api::open(corpus("ipa/GlassFixture.ipa")).expect("open IPA fixture");
    let artifact = bundle
        .resolve_artifact("GlassFixture")
        .expect("resolve main executable")
        .clone();
    let mut edits = EditMap::new();
    edits.insert(
        artifact,
        vec![EditPatch {
            vaddr: 0x818,
            new_bytes: vec![0xc0, 0x03, 0x5f, 0xd6], // ret
        }],
    );

    let plist_path = "Payload/GlassFixture.app/Info.plist";
    let mut plist_edits = PlistEditMap::new();
    plist_edits.insert(plist_path.to_string(), edited_fixture_plist().into_bytes());

    let out = output("patched.ipa");
    export_to_path_full(
        &bundle,
        &edits,
        &SmaliEditMap::new(),
        &ApkAdditions::new(),
        &plist_edits,
        &ManifestEditMap::new(),
        &out,
    )
    .expect("export patched IPA");

    let reopened = glass_api::open(&out).expect("reopen patched IPA");
    assert_eq!(reopened.inspect().artifacts.len(), 2);
    let first = first_row(&reopened, "GlassFixture", "__text");
    assert_eq!(first.bytes, "c0 03 5f d6");
    assert_eq!(first.mnemonic, "ret");
    assert_eq!(exported_plist_version(&out), Some("2".to_string()));
    let _ = std::fs::remove_file(out);
}

fn edited_fixture_plist() -> String {
    let plist_path = "Payload/GlassFixture.app/Info.plist";
    let source = std::fs::File::open(corpus("ipa/GlassFixture.ipa")).expect("open source zip");
    let mut zip = zip::ZipArchive::new(source).expect("read source IPA zip");
    let mut plist_text = String::new();
    zip.by_name(plist_path)
        .expect("source Info.plist")
        .read_to_string(&mut plist_text)
        .expect("read source Info.plist");
    let edited_plist = plist_text.replacen(
        "<key>CFBundleVersion</key>
    <string>1</string>",
        "<key>CFBundleVersion</key>
    <string>2</string>",
        1,
    );
    assert_ne!(plist_text, edited_plist);
    edited_plist
}

fn exported_plist_version(path: &std::path::Path) -> Option<String> {
    let exported = std::fs::File::open(path).expect("open exported IPA");
    let mut zip = zip::ZipArchive::new(exported).expect("read exported IPA zip");
    let mut exported_plist = String::new();
    zip.by_name("Payload/GlassFixture.app/Info.plist")
        .expect("exported Info.plist")
        .read_to_string(&mut exported_plist)
        .expect("read exported Info.plist");
    let marker = "<key>CFBundleVersion</key>
    <string>";
    let start = exported_plist.find(marker)? + marker.len();
    let end = exported_plist[start..].find("</string>")? + start;
    Some(exported_plist[start..end].to_string())
}
