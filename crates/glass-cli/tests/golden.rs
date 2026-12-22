//! Golden JSON regression tests for representative CLI verbs.
//!
//! The CLI envelope's `duration_ms` is inherently unstable, so the
//! golden files pin exactly the `data` payload. The same payloads are
//! used by the MCP golden tests, which makes CLI/MCP drift visible.

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn golden(name: &str) -> Value {
    let path = workspace_root().join("tests/golden").join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parsing {}: {e}", path.display()))
}

fn run_cli(args: &[String], golden_name: &str) {
    let output = Command::new(env!("CARGO_BIN_EXE_glass"))
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("running glass {args:?}: {e}"));
    assert!(
        output.status.success(),
        "glass {args:?} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("parsing CLI JSON for {args:?}: {e}"));
    assert!(
        envelope["meta"]["duration_ms"].is_number(),
        "CLI envelope lacks numeric duration_ms for {args:?}"
    );
    assert_eq!(
        envelope["data"],
        golden(golden_name),
        "CLI data payload drifted for {args:?}"
    );
}

fn corpus(rel: &str) -> String {
    workspace_root()
        .join("tests/corpus")
        .join(rel)
        .display()
        .to_string()
}

fn strings<I, S>(values: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    values.into_iter().map(Into::into).collect()
}

#[test]
fn cli_json_payloads_match_goldens() {
    let apk = corpus("android/glass_fixture.apk");
    run_cli(
        &strings([
            "dex-callers",
            apk.as_str(),
            "--method",
            "Lcom/example/Greeter;->greet()Ljava/lang/String;",
        ]),
        "dex-callers.json",
    );
    run_cli(
        &strings([
            "field-refs",
            apk.as_str(),
            "--field",
            "Lcom/example/Greeter;->message:Ljava/lang/String;",
        ]),
        "field-refs.json",
    );
    run_cli(
        &strings(["binary-info", corpus("pe/glass_pe.dll").as_str()]),
        "pe-binary-info.json",
    );
}
