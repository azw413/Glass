//! Corpus-driven regression tests for the automation API.
//!
//! Cases are data-driven from `tests/corpus/manifest.json` at the
//! workspace root. The intent is that upgrading a decoder or touching
//! bundle loading either preserves the manifest contract exactly or
//! forces a deliberate golden update in the same commit.

use std::path::{Path, PathBuf};
use std::time::Instant;

use glass_api::SymbolQuery;
use serde::Deserialize;

#[derive(Deserialize)]
struct Manifest {
    cases: Vec<CorpusCase>,
}

#[derive(Deserialize)]
struct CorpusCase {
    id: String,
    path: String,
    blake3: String,
    bundle_kind: String,
    artifact_count: usize,
    architecture: String,
    format: String,
    size_bytes: usize,
    section_count: usize,
    text_section: String,
    #[serde(default)]
    primary_artifact: Option<String>,
    #[serde(default)]
    required_artifacts: Vec<String>,
    #[serde(default)]
    dex: Option<DexExpectation>,
    #[serde(default)]
    native_xref_probes: Vec<NativeXrefProbe>,
    #[serde(default)]
    dex_caller_probes: Vec<DexCallerProbe>,
    #[serde(default)]
    field_ref_probes: Vec<FieldRefProbe>,
    disassembly: Vec<DisassemblyExpectation>,
    symbols: Vec<SymbolExpectation>,
    types: TypesExpectation,
    cfg_probes: Vec<CfgProbe>,
    instruction_probes: Vec<InstructionProbe>,
    performance_budget_ms: PerformanceBudget,
}

#[derive(Deserialize)]
struct DisassemblyExpectation {
    section: String,
    instruction_count: usize,
    first_bytes: String,
    first_mnemonic: String,
}

#[derive(Deserialize)]
struct SymbolExpectation {
    name: String,
    demangled: String,
}

#[derive(Deserialize)]
struct TypesExpectation {
    total: usize,
    entries: Vec<TypeExpectation>,
}

#[derive(Deserialize)]
struct TypeExpectation {
    kind: String,
    name: String,
    method_count: usize,
    field_count: usize,
}

#[derive(Deserialize)]
struct CfgProbe {
    function: String,
    min_blocks: usize,
    min_edges: usize,
}

#[derive(Deserialize)]
struct InstructionProbe {
    pattern: String,
    bytes_hex: String,
    min_matches: usize,
}

#[derive(Deserialize)]
struct PerformanceBudget {
    open: u64,
    disassembly: u64,
    cfg: u64,
}

#[derive(Deserialize)]
struct DexExpectation {
    total: usize,
    classes: Vec<DexClassExpectation>,
}

#[derive(Deserialize)]
struct DexClassExpectation {
    jni: String,
    java: String,
    super_class: String,
    field_count: usize,
    method_count: usize,
    methods: Vec<DexMethodExpectation>,
    fields: Vec<DexFieldExpectation>,
}

#[derive(Deserialize)]
struct DexMethodExpectation {
    name: String,
    descriptor: String,
    constructor: bool,
    op_count: usize,
}

#[derive(Deserialize)]
struct DexFieldExpectation {
    name: String,
    type_jni: String,
}

#[derive(Deserialize)]
struct NativeXrefProbe {
    target: String,
    target_symbol: String,
    sites: Vec<NativeXrefSite>,
}

#[derive(Deserialize)]
struct NativeXrefSite {
    address: String,
    function: String,
}

#[derive(Deserialize)]
struct DexCallerProbe {
    method_key: String,
    callers: Vec<String>,
}

#[derive(Deserialize)]
struct FieldRefProbe {
    field_ref: String,
    methods: Vec<String>,
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn manifest() -> Manifest {
    let path = workspace_root()
        .join("tests")
        .join("corpus")
        .join("manifest.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parsing {}: {e}", path.display()))
}

fn check_budget(case: &str, operation: &str, elapsed_ms: u64, budget_ms: u64) {
    if matches!(std::env::var("GLASS_CORPUS_PERF").as_deref(), Ok("off")) {
        return;
    }
    assert!(
        elapsed_ms <= budget_ms,
        "corpus case {case}: {operation} took {elapsed_ms}ms, over budget {budget_ms}ms"
    );
}

fn assert_fixture_hash(case: &CorpusCase, path: &Path) {
    let bytes = std::fs::read(path)
        .unwrap_or_else(|e| panic!("{}: reading fixture {}: {e}", case.id, path.display()));
    let actual = blake3::hash(&bytes).to_hex().to_string();
    assert_eq!(
        actual, case.blake3,
        "{}: fixture hash mismatch — was the binary changed without updating the manifest?",
        case.id
    );
}

#[test]
fn corpus_cases_match_manifest_contract() {
    let root = workspace_root();
    let manifest = manifest();
    assert!(
        !manifest.cases.is_empty(),
        "corpus manifest must contain at least one case"
    );

    for case in &manifest.cases {
        let fixture = root.join("tests").join("corpus").join(&case.path);
        assert!(
            fixture.exists(),
            "{}: missing fixture {}",
            case.id,
            fixture.display()
        );
        assert_fixture_hash(case, &fixture);

        let started = Instant::now();
        let bundle = glass_api::open(&fixture)
            .unwrap_or_else(|e| panic!("{}: opening fixture: {e:#}", case.id));
        let open_ms = started.elapsed().as_millis() as u64;
        check_budget(&case.id, "open", open_ms, case.performance_budget_ms.open);

        let inspect = bundle.inspect();
        assert_eq!(inspect.kind, case.bundle_kind, "{}", case.id);
        assert_eq!(inspect.artifacts.len(), case.artifact_count, "{}", case.id);
        let artifact = match &case.primary_artifact {
            Some(label) => inspect
                .artifacts
                .iter()
                .find(|artifact| artifact.label == *label)
                .unwrap_or_else(|| panic!("{}: primary artifact {label} not found", case.id)),
            None => inspect
                .artifacts
                .first()
                .unwrap_or_else(|| panic!("{}: no artifacts", case.id)),
        };
        for label in &case.required_artifacts {
            assert!(
                inspect
                    .artifacts
                    .iter()
                    .any(|artifact| artifact.label == *label),
                "{}: required artifact {label} not found",
                case.id
            );
        }
        assert_eq!(artifact.architecture, case.architecture, "{}", case.id);
        assert_eq!(artifact.size_bytes, case.size_bytes, "{}", case.id);
        assert_eq!(artifact.section_count, case.section_count, "{}", case.id);

        let binary_info = bundle.binary_info();
        assert_eq!(binary_info.len(), case.artifact_count, "{}", case.id);
        let primary_info = binary_info
            .iter()
            .find(|info| info.label == artifact.label)
            .unwrap_or_else(|| panic!("{}: binary info for {} not found", case.id, artifact.label));
        assert_eq!(primary_info.format, case.format, "{}", case.id);

        let sections = bundle.sections(Some(&artifact.label));
        assert_eq!(sections.len(), 1, "{}", case.id);
        assert!(
            sections[0]
                .sections
                .iter()
                .any(|s| s.name == case.text_section && s.kind == "Text"),
            "{}: missing text section {}",
            case.id,
            case.text_section
        );

        for expected in &case.symbols {
            let listings = bundle.symbols(SymbolQuery {
                artifact: Some(&artifact.label),
                filter: Some(&expected.name),
                kind: None,
                limit: None,
            });
            let symbol = listings
                .first()
                .and_then(|l| l.symbols.first())
                .unwrap_or_else(|| panic!("{}: symbol {} not found", case.id, expected.name));
            assert_eq!(symbol.name, expected.name, "{}", case.id);
            assert_eq!(symbol.demangled, expected.demangled, "{}", case.id);
        }

        let types = bundle
            .types(Some(&artifact.label), None, None, None)
            .unwrap_or_else(|e| panic!("{}: reading type metadata: {e:#}", case.id));
        assert_eq!(
            types.total, case.types.total,
            "{}: type-metadata entry count changed",
            case.id
        );
        for expected in &case.types.entries {
            let entry = types
                .entries
                .iter()
                .find(|entry| entry.name == expected.name)
                .unwrap_or_else(|| panic!("{}: type {} not found", case.id, expected.name));
            assert_eq!(
                format!("{:?}", entry.kind),
                expected.kind,
                "{}: type {} kind changed",
                case.id,
                expected.name
            );
            assert_eq!(
                entry.method_count, expected.method_count,
                "{}: type {} method count changed",
                case.id, expected.name
            );
            assert_eq!(
                entry.field_count, expected.field_count,
                "{}: type {} field count changed",
                case.id, expected.name
            );
        }

        if let Some(expected_dex) = &case.dex {
            let classes = bundle.classes(None);
            assert_eq!(
                classes.total, expected_dex.total,
                "{}: DEX class count changed",
                case.id
            );
            for expected_class in &expected_dex.classes {
                let class = classes
                    .classes
                    .iter()
                    .find(|class| class.jni == expected_class.jni)
                    .unwrap_or_else(|| {
                        panic!("{}: DEX class {} not found", case.id, expected_class.jni)
                    });
                assert_eq!(class.java, expected_class.java, "{}", case.id);
                assert_eq!(class.super_class, expected_class.super_class, "{}", case.id);
                assert_eq!(class.field_count, expected_class.field_count, "{}", case.id);
                assert_eq!(
                    class.method_count, expected_class.method_count,
                    "{}",
                    case.id
                );

                let methods = bundle.methods(&expected_class.jni).unwrap_or_else(|e| {
                    panic!("{}: methods for {}: {e:#}", case.id, expected_class.jni)
                });
                assert_eq!(
                    methods.methods.len(),
                    expected_class.methods.len(),
                    "{}: DEX method list length changed for {}",
                    case.id,
                    expected_class.jni
                );
                for expected_method in &expected_class.methods {
                    let method = methods
                        .methods
                        .iter()
                        .find(|method| {
                            method.name == expected_method.name
                                && method.descriptor == expected_method.descriptor
                        })
                        .unwrap_or_else(|| {
                            panic!(
                                "{}: DEX method {}{} not found",
                                case.id, expected_method.name, expected_method.descriptor
                            )
                        });
                    assert_eq!(
                        method.constructor, expected_method.constructor,
                        "{}: DEX method {} constructor flag changed",
                        case.id, expected_method.name
                    );
                    assert_eq!(
                        method.op_count, expected_method.op_count,
                        "{}: DEX method {} opcode count changed",
                        case.id, expected_method.name
                    );
                }

                let fields = bundle.fields(&expected_class.jni).unwrap_or_else(|e| {
                    panic!("{}: fields for {}: {e:#}", case.id, expected_class.jni)
                });
                assert_eq!(
                    fields.fields.len(),
                    expected_class.fields.len(),
                    "{}: DEX field list length changed for {}",
                    case.id,
                    expected_class.jni
                );
                for expected_field in &expected_class.fields {
                    assert!(
                        fields.fields.iter().any(|field| {
                            field.name == expected_field.name
                                && field.type_jni == expected_field.type_jni
                        }),
                        "{}: DEX field {}:{} not found",
                        case.id,
                        expected_field.name,
                        expected_field.type_jni
                    );
                }
            }
        }

        for probe in &case.native_xref_probes {
            let target = u64::from_str_radix(probe.target.trim_start_matches("0x"), 16)
                .unwrap_or_else(|e| panic!("{}: bad xref target {}: {e}", case.id, probe.target));
            let xrefs = bundle
                .xref_addr(&artifact.label, target)
                .unwrap_or_else(|e| panic!("{}: xref lookup {}: {e:#}", case.id, probe.target));
            assert_eq!(
                xrefs.target_symbol.as_deref(),
                Some(probe.target_symbol.as_str()),
                "{}: xref target symbol changed",
                case.id
            );
            assert_eq!(
                xrefs.sites.len(),
                probe.sites.len(),
                "{}: xref site count changed for {}",
                case.id,
                probe.target
            );
            for (actual, expected) in xrefs.sites.iter().zip(&probe.sites) {
                assert_eq!(actual.address, expected.address, "{}", case.id);
                assert_eq!(
                    actual.function.as_deref(),
                    Some(expected.function.as_str()),
                    "{}: xref site function changed",
                    case.id
                );
            }
        }

        for probe in &case.dex_caller_probes {
            let actual = bundle.dex_callers(&probe.method_key);
            assert_eq!(
                actual.callers, probe.callers,
                "{}: DEX callers changed for {}",
                case.id, probe.method_key
            );
        }

        for probe in &case.field_ref_probes {
            let actual = bundle.field_refs(&probe.field_ref);
            assert_eq!(
                actual.methods, probe.methods,
                "{}: DEX field references changed for {}",
                case.id, probe.field_ref
            );
        }

        let mut disasm_ms = 0;
        for expected in &case.disassembly {
            let started = Instant::now();
            let listing = bundle
                .disasm(&artifact.label, Some(&expected.section), None)
                .unwrap_or_else(|e| {
                    panic!("{}: disassembling {}: {e:#}", case.id, expected.section)
                });
            disasm_ms += started.elapsed().as_millis() as u64;
            assert_eq!(
                listing.total_instructions, expected.instruction_count,
                "{}: {} instruction count changed",
                case.id, expected.section
            );
            assert_eq!(
                listing.shown, expected.instruction_count,
                "{}: {} shown count changed",
                case.id, expected.section
            );
            assert!(
                listing.rows.iter().all(|row| !row.undecoded),
                "{}: {} contains undecoded rows",
                case.id,
                expected.section
            );
            let first = listing
                .rows
                .first()
                .unwrap_or_else(|| panic!("{}: {} has no rows", case.id, expected.section));
            assert_eq!(first.bytes, expected.first_bytes, "{}", case.id);
            assert_eq!(first.mnemonic, expected.first_mnemonic, "{}", case.id);
        }
        check_budget(
            &case.id,
            "disassembly",
            disasm_ms,
            case.performance_budget_ms.disassembly,
        );

        let mut cfg_ms = 0;
        for probe in &case.cfg_probes {
            let started = Instant::now();
            let cfg = bundle
                .cfg(&artifact.label, &probe.function)
                .unwrap_or_else(|e| {
                    panic!("{}: building CFG for {}: {e:#}", case.id, probe.function)
                });
            cfg_ms += started.elapsed().as_millis() as u64;
            assert!(
                cfg.blocks.len() >= probe.min_blocks,
                "{}: CFG {} has {} blocks, expected at least {}",
                case.id,
                probe.function,
                cfg.blocks.len(),
                probe.min_blocks
            );
            assert!(
                cfg.edges.len() >= probe.min_edges,
                "{}: CFG {} has {} edges, expected at least {}",
                case.id,
                probe.function,
                cfg.edges.len(),
                probe.min_edges
            );
        }
        check_budget(&case.id, "cfg", cfg_ms, case.performance_budget_ms.cfg);

        for probe in &case.instruction_probes {
            let result = bundle
                .insn_search(&artifact.label, &probe.pattern, None, Some(256))
                .unwrap_or_else(|e| {
                    panic!("{}: instruction search {:?}: {e:#}", case.id, probe.pattern)
                });
            assert_eq!(result.bytes_hex, probe.bytes_hex, "{}", case.id);
            assert!(
                result.total >= probe.min_matches,
                "{}: pattern {:?} had {} matches, expected at least {}",
                case.id,
                probe.pattern,
                result.total,
                probe.min_matches
            );
        }

        eprintln!(
            "corpus {}: open={}ms disassembly={}ms cfg={}ms",
            case.id, open_ms, disasm_ms, cfg_ms
        );
    }
}
