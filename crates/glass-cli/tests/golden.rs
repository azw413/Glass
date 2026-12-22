//! Golden JSON regression tests for CLI automation verbs.
//!
//! `tests/golden/automation-matrix.json` declaratively pairs each CLI
//! invocation with the equivalent MCP arguments and a golden `data`
//! payload. The MCP crate consumes the same matrix, so divergence
//! between the two automation surfaces fails one side or the other.

use std::path::PathBuf;
use std::process::Command;

use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct GoldenMatrix {
    cases: Vec<GoldenCase>,
}

#[derive(Deserialize)]
struct GoldenCase {
    id: String,
    fixture: String,
    cli_args: Vec<String>,
    golden: String,
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn golden_root() -> PathBuf {
    workspace_root().join("tests/golden")
}

fn matrix() -> GoldenMatrix {
    let path = golden_root().join("automation-matrix.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parsing {}: {e}", path.display()))
}

fn golden(name: &str) -> Value {
    let path = golden_root().join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parsing {}: {e}", path.display()))
}

fn cli_args(case: &GoldenCase) -> Vec<String> {
    let fixture = workspace_root()
        .join("tests/corpus")
        .join(&case.fixture)
        .display()
        .to_string();
    case.cli_args
        .iter()
        .map(|arg| {
            if arg == "{fixture}" {
                fixture.clone()
            } else {
                arg.clone()
            }
        })
        .collect()
}

fn run_cli(case: &GoldenCase) {
    let args = cli_args(case);
    let output = Command::new(env!("CARGO_BIN_EXE_glass"))
        .args(&args)
        .output()
        .unwrap_or_else(|e| panic!("{}: running glass {args:?}: {e}", case.id));
    assert!(
        output.status.success(),
        "{}: glass {args:?} failed\nstdout:\n{}\nstderr:\n{}",
        case.id,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("{}: parsing CLI JSON: {e}", case.id));
    assert!(
        envelope["meta"]["duration_ms"].is_number(),
        "{}: CLI envelope lacks numeric duration_ms",
        case.id
    );
    assert_eq!(
        envelope["data"],
        golden(&case.golden),
        "{}: CLI data payload drifted",
        case.id
    );
}

#[test]
fn cli_json_payloads_match_golden_matrix() {
    let matrix = matrix();
    assert!(
        matrix.cases.len() >= 10,
        "automation golden matrix should cover a representative verb set"
    );
    for case in &matrix.cases {
        run_cli(case);
    }
}
