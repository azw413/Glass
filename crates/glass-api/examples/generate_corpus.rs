//! Regenerates the small synthetic APK/AAB/IPA corpus fixtures.
//!
//! Run from the workspace root with:
//!
//! ```sh
//! cargo run -p glass-api --example generate_corpus
//! ```
//!
//! The PE DLL is not regenerated here because it needs a host clang/lld
//! cross-compile setup; its exact source lives in `tests/corpus/pe`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use smali::android::binary_xml::AndroidManifest;
use smali::dex::builder::build_dex_file_bytes;
use smali::types::SmaliClass;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const MANIFEST_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="com.example.fixture"
    android:versionCode="1"
    android:versionName="1.0">
    <uses-sdk android:minSdkVersion="24" android:targetSdkVersion="35" />
    <application android:label="Glass Fixture" android:debuggable="true">
        <activity android:name="com.example.fixture.MainActivity" android:exported="true">
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
    </application>
</manifest>
"#;

const INFO_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>GlassFixture</string>
    <key>CFBundleIdentifier</key>
    <string>dev.glass.fixture</string>
    <key>CFBundleName</key>
    <string>GlassFixture</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>MinimumOSVersion</key>
    <string>15.0</string>
</dict>
</plist>
"#;

fn corpus_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("tests/corpus")
}

fn write_entry(zip: &mut ZipWriter<fs::File>, name: &str, bytes: &[u8]) -> Result<()> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file(name, options)
        .with_context(|| format!("starting zip entry {name}"))?;
    zip.write_all(bytes)
        .with_context(|| format!("writing zip entry {name}"))?;
    Ok(())
}

fn smali_classes(root: &Path) -> Result<Vec<SmaliClass>> {
    let mut classes = Vec::new();
    for name in ["Greeter.smali", "MainActivity.smali"] {
        let path = root.join("android/smali").join(name);
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        classes.push(
            SmaliClass::from_smali(&text).with_context(|| format!("parsing {}", path.display()))?,
        );
    }
    Ok(classes)
}

fn write_android_fixtures(root: &Path) -> Result<()> {
    let classes = smali_classes(root)?;
    let dex = build_dex_file_bytes(&classes).context("assembling fixture DEX")?;
    let manifest = AndroidManifest::from_string(MANIFEST_XML).context("parsing manifest XML")?;
    let apk_manifest = manifest.to_bytes().context("encoding APK manifest")?;
    let aab_manifest =
        smali::android::aab::encode_manifest(&manifest).context("encoding AAB manifest")?;
    let armv7 = fs::read(root.join("armv7/libtool-checker.so")).context("reading ARM fixture")?;
    let x86_64 = fs::read(root.join("x86_64/libglass_x86_64.so")).context("reading x86 fixture")?;

    let apk_path = root.join("android/glass_fixture.apk");
    let apk_file =
        fs::File::create(&apk_path).with_context(|| format!("creating {}", apk_path.display()))?;
    let mut zip = ZipWriter::new(apk_file);
    write_entry(&mut zip, "AndroidManifest.xml", &apk_manifest)?;
    write_entry(&mut zip, "classes.dex", &dex)?;
    write_entry(&mut zip, "lib/armeabi-v7a/libglass.so", &armv7)?;
    write_entry(&mut zip, "lib/x86_64/libglass.so", &x86_64)?;
    zip.finish().context("finishing APK")?;

    let aab_path = root.join("android/glass_fixture.aab");
    let aab_file =
        fs::File::create(&aab_path).with_context(|| format!("creating {}", aab_path.display()))?;
    let mut zip = ZipWriter::new(aab_file);
    write_entry(&mut zip, smali::android::aab::MANIFEST_PATH, &aab_manifest)?;
    write_entry(&mut zip, "base/dex/classes.dex", &dex)?;
    write_entry(&mut zip, "base/lib/armeabi-v7a/libglass.so", &armv7)?;
    write_entry(&mut zip, "base/lib/x86_64/libglass.so", &x86_64)?;
    zip.finish().context("finishing AAB")?;
    Ok(())
}

fn write_ipa_fixture(root: &Path) -> Result<()> {
    let main_binary =
        fs::read(root.join("macho/libgreet_objc.dylib")).context("reading ObjC fixture")?;
    let framework_binary =
        fs::read(root.join("macho/libgreet_swift.dylib")).context("reading Swift fixture")?;

    let ipa_path = root.join("ipa/GlassFixture.ipa");
    let ipa_file =
        fs::File::create(&ipa_path).with_context(|| format!("creating {}", ipa_path.display()))?;
    let mut zip = ZipWriter::new(ipa_file);
    write_entry(
        &mut zip,
        "Payload/GlassFixture.app/Info.plist",
        INFO_PLIST.as_bytes(),
    )?;
    write_entry(
        &mut zip,
        "Payload/GlassFixture.app/GlassFixture",
        &main_binary,
    )?;
    write_entry(
        &mut zip,
        "Payload/GlassFixture.app/Frameworks/GlassKit.framework/GlassKit",
        &framework_binary,
    )?;
    zip.finish().context("finishing IPA")?;
    Ok(())
}

fn main() -> Result<()> {
    let root = corpus_root();
    write_android_fixtures(&root)?;
    write_ipa_fixture(&root)?;
    println!("wrote corpus fixtures under {}", root.display());
    Ok(())
}
