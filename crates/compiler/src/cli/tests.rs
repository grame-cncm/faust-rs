//! Unit tests for the CLI support modules.
//!
//! These tests intentionally live next to the extracted CLI implementation so
//! they can exercise parser normalization, diagnostic rendering helpers, and
//! output utilities without expanding the launcher in `main.rs`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{CommandFactory, Parser, ValueEnum};
use compiler::{Compiler, FaustInstallPaths};
use diagnostics::{
    Applicability, DebugContext, Diagnostic, DiagnosticBundle, DiagnosticCategory, DiagnosticCode,
    DiagnosticTrace, LabelRole, RelatedDiagnostic, Severity, SourceKind, SourceMapBuilder,
    SourceRange, SourceSpan, Stage, SuggestedFix, TextEdit, TraceFrame, TraceKind,
};
use serde_json::Value;
use signals::{SigMatch, match_sig};

use super::args::{CliArgs, CliLang, ErrorVerbosity, normalize_legacy_args};
use super::diagnostics::{
    format_diagnostics_human, format_diagnostics_human_with_verbosity, format_diagnostics_json,
    format_diagnostics_json_with_verbosity,
};
use super::runner::{
    emit_wasm_output, json_companion_path, render_directory_info, render_version_text,
    render_wast_output, version_line,
};
use super::validate::validate_memory_manager_options;

#[test]
fn normalize_legacy_args_maps_dash_ct_to_check_table() {
    let args = vec![
        "faust-rs".to_owned(),
        "-ct".to_owned(),
        "0".to_owned(),
        "foo.dsp".to_owned(),
    ];
    let normalized = normalize_legacy_args(args);
    assert_eq!(
        normalized,
        vec![
            "faust-rs".to_owned(),
            "--check-table".to_owned(),
            "0".to_owned(),
            "foo.dsp".to_owned()
        ]
    );
}

#[test]
fn check_table_defaults_to_on_and_parses_both_values() {
    let cli = CliArgs::parse_from(["faust-rs", "foo.dsp"]);
    assert_eq!(
        cli.compile.check_table, 1,
        "-ct defaults to 1 like the C++ compiler"
    );
    let cli = CliArgs::parse_from(["faust-rs", "--check-table", "0", "foo.dsp"]);
    assert_eq!(cli.compile.check_table, 0);
    let cli = CliArgs::parse_from(["faust-rs", "--check-table", "1", "foo.dsp"]);
    assert_eq!(cli.compile.check_table, 1);
    // Out-of-range values are rejected, not silently truncated.
    assert!(CliArgs::try_parse_from(["faust-rs", "--check-table", "2", "foo.dsp"]).is_err());
}

#[test]
fn normalize_legacy_args_maps_dash_fir_to_lang_fir() {
    let args = vec![
        "faust-rs".to_owned(),
        "-lang".to_owned(),
        "-fir".to_owned(),
        "foo.dsp".to_owned(),
    ];
    let normalized = normalize_legacy_args(args);
    assert_eq!(
        normalized,
        vec![
            "faust-rs".to_owned(),
            "--lang".to_owned(),
            "fir".to_owned(),
            "foo.dsp".to_owned()
        ]
    );
}

#[test]
fn vec_flags_map_to_compute_mode() {
    use compiler::ComputeMode;

    // Single-dash Faust style `-vec -vs 64 -lv 1` normalizes then parses.
    let normalized = normalize_legacy_args(vec![
        "faust-rs".to_owned(),
        "-vec".to_owned(),
        "-vs".to_owned(),
        "64".to_owned(),
        "-lv".to_owned(),
        "1".to_owned(),
        "foo.dsp".to_owned(),
    ]);
    let cli = CliArgs::parse_from(normalized);
    assert!(cli.compile.vec);
    assert_eq!(cli.compile.vs, 64);
    assert_eq!(cli.compile.lv, 1);
    assert_eq!(
        cli.compile.compute_mode(),
        ComputeMode::Vector {
            vec_size: 64,
            loop_variant: 1
        }
    );

    // No `-vec` → scalar (default), with the Faust default vector size (32).
    let cli = CliArgs::parse_from(["faust-rs", "foo.dsp"]);
    assert!(!cli.compile.vec);
    assert_eq!(cli.compile.vs, ComputeMode::DEFAULT_VEC_SIZE);
    assert_eq!(cli.compile.vs, 32);
    assert_eq!(cli.compile.compute_mode(), ComputeMode::Scalar);
}

#[test]
fn all_documented_mem0_aliases_select_one_typed_mode() {
    use codegen::memory_layout::MemoryManagerMode;

    for argv in [
        vec!["faust-rs", "-mem", "foo.dsp"],
        vec!["faust-rs", "-mem0", "foo.dsp"],
        vec!["faust-rs", "--memory-manager", "foo.dsp"],
        vec!["faust-rs", "--memory-manager0", "foo.dsp"],
    ] {
        let normalized = normalize_legacy_args(argv.iter().map(ToString::to_string));
        let cli = CliArgs::parse_from(normalized);
        assert!(cli.compile.memory_manager, "{argv:?}");
        assert_eq!(
            super::runner::selected_memory_manager_mode(&cli),
            MemoryManagerMode::Mem0,
            "{argv:?}"
        );
        assert_eq!(
            super::runner::compile_options_full_string(&cli, Some("cpp")),
            "-lang cpp -mem0 -single",
            "{argv:?}"
        );
    }
}

#[test]
fn mem0_capability_is_scalar_c_cpp_and_cranelift_only() {
    for backend in ["c", "cpp", "cranelift"] {
        let cli =
            CliArgs::parse_from(["faust-rs", "--memory-manager", "--lang", backend, "foo.dsp"]);
        validate_memory_manager_options(&cli)
            .unwrap_or_else(|error| panic!("{backend} should accept mem0: {error}"));
    }

    let vector = CliArgs::parse_from([
        "faust-rs",
        "--memory-manager",
        "--vec",
        "--lang",
        "cpp",
        "foo.dsp",
    ]);
    assert!(
        validate_memory_manager_options(&vector)
            .unwrap_err()
            .contains("scalar mode")
    );

    let rust = CliArgs::parse_from(["faust-rs", "--memory-manager", "--lang", "rust", "foo.dsp"]);
    assert!(
        validate_memory_manager_options(&rust)
            .unwrap_err()
            .contains("'rust' backend")
    );

    let parse = CliArgs::parse_from(["faust-rs", "--memory-manager", "--parse", "foo.dsp"]);
    assert!(
        validate_memory_manager_options(&parse)
            .unwrap_err()
            .contains("requires C, C++, or Cranelift")
    );
}

#[test]
fn unported_memory_manager_modes_are_parse_errors() {
    for spelling in ["-mem1", "-mem2", "-mem3", "--memory-manager3"] {
        let normalized = normalize_legacy_args(
            ["faust-rs", spelling, "foo.dsp"]
                .into_iter()
                .map(str::to_owned),
        );
        assert!(CliArgs::try_parse_from(normalized).is_err(), "{spelling}");
    }
}

// ── `-ss` / `--scheduling-strategy` (vectorization port plan P2) ─────────────
//
// Scope: these tests check parsing, defaulting, legacy `-ss` normalization,
// and `SchedulingStrategy::decode` mapping only. That the decoded strategy
// actually reorders emitted statements is covered by the transform-level
// scheduling tests, not here (no compiled-output assertions in this file).

#[test]
fn scheduling_strategy_flag_decodes_all_documented_values() {
    use compiler::SchedulingStrategy;

    let cases: [(u32, SchedulingStrategy); 6] = [
        (0, SchedulingStrategy::DepthFirst),
        (1, SchedulingStrategy::BreadthFirst),
        (2, SchedulingStrategy::Special),
        (3, SchedulingStrategy::ReverseBreadthFirst),
        (4, SchedulingStrategy::ReverseBreadthFirst),
        (42, SchedulingStrategy::ReverseBreadthFirst),
    ];
    for (n, expected) in cases {
        let cli = CliArgs::parse_from([
            "faust-rs",
            "--scheduling-strategy",
            &n.to_string(),
            "foo.dsp",
        ]);
        assert_eq!(cli.compile.scheduling_strategy, n);
        assert_eq!(
            cli.compile.scheduling(),
            expected,
            "-ss {n} should decode to {expected:?}"
        );
    }

    // `-ss 3` and `-ss 42` both decode to `ReverseBreadthFirst`.
    let cli3 = CliArgs::parse_from(["faust-rs", "--scheduling-strategy", "3", "foo.dsp"]);
    let cli42 = CliArgs::parse_from(["faust-rs", "--scheduling-strategy", "42", "foo.dsp"]);
    assert_eq!(cli3.compile.scheduling(), cli42.compile.scheduling());
}

#[test]
fn scheduling_strategy_defaults_to_depth_first_in_scalar_and_vector_modes() {
    use compiler::SchedulingStrategy;

    let scalar = CliArgs::parse_from(["faust-rs", "foo.dsp"]);
    assert_eq!(scalar.compile.scheduling_strategy, 0);
    assert_eq!(scalar.compile.scheduling(), SchedulingStrategy::DepthFirst);

    // `-vec` must not alter the `-ss` default.
    let vector = CliArgs::parse_from(["faust-rs", "--vec", "foo.dsp"]);
    assert_eq!(vector.compile.scheduling_strategy, 0);
    assert_eq!(vector.compile.scheduling(), SchedulingStrategy::DepthFirst);
}

#[test]
fn scheduling_strategy_flag_is_accepted_without_vec() {
    let cli = CliArgs::parse_from(["faust-rs", "--scheduling-strategy", "1", "foo.dsp"]);
    assert!(!cli.compile.vec);
    assert_eq!(cli.compile.scheduling_strategy, 1);
}

#[test]
fn scheduling_strategy_flag_rejects_missing_value() {
    // `--scheduling-strategy` as the trailing argument, with nothing after it.
    let result = CliArgs::try_parse_from(["faust-rs", "--scheduling-strategy"]);
    assert!(result.is_err());
}

#[test]
fn scheduling_strategy_flag_rejects_negative_value() {
    let result = CliArgs::try_parse_from(["faust-rs", "--scheduling-strategy", "-1", "foo.dsp"]);
    assert!(result.is_err());
}

#[test]
fn scheduling_strategy_flag_rejects_non_integer_value() {
    let result = CliArgs::try_parse_from(["faust-rs", "--scheduling-strategy", "abc", "foo.dsp"]);
    assert!(result.is_err());
}

#[test]
fn normalize_legacy_args_maps_dash_ss_to_scheduling_strategy() {
    let args = vec![
        "faust-rs".to_owned(),
        "-ss".to_owned(),
        "42".to_owned(),
        "foo.dsp".to_owned(),
    ];
    let normalized = normalize_legacy_args(args);
    assert_eq!(
        normalized,
        vec![
            "faust-rs".to_owned(),
            "--scheduling-strategy".to_owned(),
            "42".to_owned(),
            "foo.dsp".to_owned(),
        ]
    );

    let cli = CliArgs::parse_from(normalize_legacy_args(vec![
        "faust-rs".to_owned(),
        "-ss".to_owned(),
        "3".to_owned(),
        "foo.dsp".to_owned(),
    ]));
    assert_eq!(cli.compile.scheduling_strategy, 3);
}

#[test]
fn normalize_legacy_args_maps_dash_pn_to_process_name() {
    let args = vec![
        "faust-rs".to_owned(),
        "-pn".to_owned(),
        "dsp".to_owned(),
        "foo.dsp".to_owned(),
    ];
    let normalized = normalize_legacy_args(args);
    assert_eq!(
        normalized,
        vec![
            "faust-rs".to_owned(),
            "--process-name".to_owned(),
            "dsp".to_owned(),
            "foo.dsp".to_owned()
        ]
    );
}

/// The `-lang` tokens must be exactly this set, in alphabetical order.
///
/// Read from the value enum rather than from the rendered help, which was the
/// previous shape of this test: documenting a single `CliLang` variant makes
/// clap switch from a one-line `possible values: …` to a bulleted list with
/// per-variant help, and the test broke on that purely cosmetic change. The
/// accepted tokens are the contract; clap's layout is not.
///
/// Aliases are deliberately not listed — `c99`, `cxx`, `rs` and friends are
/// compatibility spellings, and `to_possible_value` reports only the canonical
/// name a user sees in the help.
#[test]
fn cli_lang_tokens_are_the_expected_set_in_alphabetical_order() {
    let listed: Vec<String> = CliLang::value_variants()
        .iter()
        .map(|lang| {
            lang.to_possible_value()
                .expect("no -lang variant is hidden")
                .get_name()
                .to_owned()
        })
        .collect();
    assert_eq!(
        listed,
        [
            "asc",
            "c",
            "cmajor",
            "codebox",
            "codebox-test",
            "cpp",
            "cranelift",
            "fir",
            "interp",
            "julia",
            "llvm",
            "mojo",
            "rust",
            "wasm",
            "wast",
        ]
    );
    let mut sorted = listed.clone();
    sorted.sort();
    assert_eq!(listed, sorted, "the -lang values must stay alphabetical");
}

#[test]
fn cli_parse_accepts_lang_fir() {
    let cli = CliArgs::parse_from(["faust-rs", "--lang", "fir", "foo.dsp"]);
    assert!(matches!(cli.lang, Some(CliLang::Fir)));
}

#[test]
fn cli_parse_accepts_lang_cranelift() {
    let cli = CliArgs::parse_from(["faust-rs", "--lang", "cranelift", "foo.dsp"]);
    assert!(matches!(cli.lang, Some(CliLang::Cranelift)));
}

#[test]
fn cli_parse_accepts_lang_rust() {
    let cli = CliArgs::parse_from(["faust-rs", "--lang", "rust", "foo.dsp"]);
    assert!(matches!(cli.lang, Some(CliLang::Rust)));
}

#[test]
fn cli_parse_accepts_lang_rs_alias() {
    let cli = CliArgs::parse_from(["faust-rs", "--lang", "rs", "foo.dsp"]);
    assert!(matches!(cli.lang, Some(CliLang::Rust)));
}

#[test]
fn cli_parse_accepts_lang_julia() {
    let cli = CliArgs::parse_from(["faust-rs", "--lang", "julia", "foo.dsp"]);
    assert!(matches!(cli.lang, Some(CliLang::Julia)));
}

#[test]
fn cli_parse_accepts_lang_wasm() {
    let cli = CliArgs::parse_from(["faust-rs", "--lang", "wasm", "foo.dsp"]);
    assert!(matches!(cli.lang, Some(CliLang::Wasm)));
}

#[test]
fn cli_parse_accepts_lang_wast() {
    let cli = CliArgs::parse_from(["faust-rs", "--lang", "wast", "foo.dsp"]);
    assert!(matches!(cli.lang, Some(CliLang::Wast)));
}

#[test]
fn cli_parse_accepts_json_flag() {
    let cli = CliArgs::parse_from(["faust-rs", "--json", "foo.dsp"]);
    assert!(cli.dump_json);
}

#[test]
fn cli_parse_accepts_json_with_lang() {
    let cli = CliArgs::parse_from(["faust-rs", "--json", "--lang", "cpp", "foo.dsp"]);
    assert!(cli.dump_json);
    assert!(matches!(cli.lang, Some(CliLang::Cpp)));
}

#[test]
fn json_companion_path_follows_cpp_make_draw_path() {
    // C++ `subst("$0.json", makeDrawPath())`: the input as given plus
    // `.json`, or `<-O dir>/<name>.dsp.json`; `-o` plays no part.
    let mut cli = CliArgs::parse_from(["faust-rs", "--json", "-o", "x.cpp", "foo.dsp"]);
    let input = Path::new("dir").join("foo.dsp");
    assert_eq!(
        json_companion_path(&cli, &input),
        Path::new("dir").join("foo.dsp.json")
    );
    cli.output_dir = Some(PathBuf::from("out"));
    assert_eq!(
        json_companion_path(&cli, &input),
        Path::new("out").join("foo.dsp.json")
    );
    let odd = Path::new("dir").join("bar.lib");
    assert_eq!(
        json_companion_path(&cli, &odd),
        Path::new("out").join("bar.dsp.json")
    );
}

#[test]
fn normalize_legacy_args_maps_dash_json_to_json_flag() {
    let args = vec![
        "faust-rs".to_owned(),
        "-json".to_owned(),
        "foo.dsp".to_owned(),
    ];
    let normalized = normalize_legacy_args(args);
    assert_eq!(
        normalized,
        vec![
            "faust-rs".to_owned(),
            "--json".to_owned(),
            "foo.dsp".to_owned()
        ]
    );
}

#[test]
fn emit_wasm_output_writes_companion_json_next_to_wasm_file() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock should be after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "faust_rs_wasm_emit_test_{}_{}",
        std::process::id(),
        unique
    ));
    fs::create_dir_all(&dir).expect("temp dir should be created");
    let wasm_path = dir.join("voice.wasm");

    emit_wasm_output(
        b"\0asm\x01\0\0\0",
        "{\"backend\":\"wasm\"}",
        Some(&wasm_path),
    );

    let json_path = dir.join("voice.json");
    assert_eq!(
        fs::read(&wasm_path).expect("wasm output should exist"),
        b"\0asm\x01\0\0\0"
    );
    assert_eq!(
        fs::read_to_string(&json_path).expect("json output should exist"),
        "{\"backend\":\"wasm\"}"
    );

    fs::remove_dir_all(&dir).expect("temp dir should be removed");
}

#[test]
fn render_wast_output_prints_valid_text_module() {
    let wast = render_wast_output(b"\0asm\x01\0\0\0");
    assert!(wast.contains("(module"));
}

#[test]
fn cli_parse_accepts_dump_cranelift() {
    let cli = CliArgs::parse_from(["faust-rs", "--dump-cranelift", "foo.dsp"]);
    assert!(cli.dump_cranelift);
}

#[test]
fn cli_parse_accepts_process_name() {
    let cli = CliArgs::parse_from(["faust-rs", "--process-name", "dsp", "foo.dsp"]);
    assert_eq!(cli.compile.process_name, "dsp");
}

#[test]
fn cli_parse_accepts_class_name() {
    let cli = CliArgs::parse_from(["faust-rs", "--class-name", "customdsp", "foo.dsp"]);
    assert_eq!(cli.class_name.as_deref(), Some("customdsp"));
}

#[test]
fn cli_parse_accepts_super_class_name() {
    let cli = CliArgs::parse_from(["faust-rs", "--super-class-name", "faust_dsp", "foo.dsp"]);
    assert_eq!(cli.super_class_name.as_deref(), Some("faust_dsp"));
}

#[test]
fn normalize_legacy_args_maps_dash_cn_to_class_name() {
    let normalized = normalize_legacy_args(vec![
        "faust-rs".to_owned(),
        "-cn".to_owned(),
        "customdsp".to_owned(),
        "foo.dsp".to_owned(),
    ]);
    assert_eq!(
        normalized,
        vec![
            "faust-rs".to_owned(),
            "--class-name".to_owned(),
            "customdsp".to_owned(),
            "foo.dsp".to_owned(),
        ]
    );
}

#[test]
fn normalize_legacy_args_maps_dash_scn_to_super_class_name() {
    let normalized = normalize_legacy_args(vec![
        "faust-rs".to_owned(),
        "-scn".to_owned(),
        "faust_dsp".to_owned(),
        "foo.dsp".to_owned(),
    ]);
    assert_eq!(
        normalized,
        vec![
            "faust-rs".to_owned(),
            "--super-class-name".to_owned(),
            "faust_dsp".to_owned(),
            "foo.dsp".to_owned(),
        ]
    );
}

#[test]
fn cli_parse_accepts_list_fir_fixtures() {
    let cli = CliArgs::parse_from(["faust-rs", "--list-fir-fixtures"]);
    assert!(cli.list_fir_fixtures);
}

#[test]
fn cli_parse_accepts_fir_fixture_with_lang() {
    let cli = CliArgs::parse_from(["faust-rs", "--fir-fixture", "sine_phasor", "--lang", "cpp"]);
    assert_eq!(cli.fir_fixture.as_deref(), Some("sine_phasor"));
    assert!(matches!(cli.lang, Some(CliLang::Cpp)));
}

#[test]
fn cli_parse_accepts_dump_cpp_from_fbc() {
    let cli = CliArgs::parse_from(["faust-rs", "--dump-cpp-from-fbc", "foo.fbc"]);
    assert!(cli.dump_cpp_from_fbc);
    assert_eq!(cli.input.as_deref(), Some(Path::new("foo.fbc")));
}

#[test]
fn cli_parse_accepts_cpp_class_name_with_dump_cpp_from_fbc() {
    let cli = CliArgs::parse_from([
        "faust-rs",
        "--dump-cpp-from-fbc",
        "--cpp-class-name",
        "my_dsp",
        "foo.fbc",
    ]);
    assert_eq!(cli.cpp_class_name.as_deref(), Some("my_dsp"));
}

#[test]
fn help_mentions_faust_naming_aliases() {
    let mut command = CliArgs::command();
    let rendered = command.render_long_help().to_string();
    assert!(rendered.contains("-cn <name>"));
    assert!(rendered.contains("-scn <name>"));
    assert!(rendered.contains("-pn <name>"));
}

#[test]
fn version_mentions_faust_copyright() {
    let rendered = render_version_text();
    assert!(rendered.starts_with("faust-rs "));
    assert!(rendered.contains(
        "Copyright (C) 2002-2026, GRAME - Centre National de Creation Musicale. All rights reserved."
    ));
}

#[test]
fn version_line_names_the_commit_of_a_git_build() {
    let commit = "2199d069e462b34d960321da06d7b0ebbc08d0aa";
    assert_eq!(
        version_line("0.8.0", Some(commit), Some("2026-10-06")),
        "0.8.0 (2199d069 2026-10-06)"
    );
    // Outside a Git checkout, or with one of the two missing: the version alone.
    assert_eq!(version_line("0.8.0", None, None), "0.8.0");
    assert_eq!(version_line("0.8.0", Some(commit), None), "0.8.0");
}

#[test]
fn version_text_reports_this_build_commit() {
    let first = render_version_text()
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    match (Compiler::commit(), Compiler::commit_date()) {
        (Some(commit), Some(date)) => {
            assert_eq!(commit.len(), 40, "full hash expected, got {commit}");
            assert!(commit.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(is_iso_date(date), "YYYY-MM-DD expected, got {date}");
            assert_eq!(
                first,
                format!("faust-rs {} ({} {date})", Compiler::version(), &commit[..8])
            );
        }
        (None, None) => assert_eq!(first, format!("faust-rs {}", Compiler::version())),
        other => panic!("commit and date must be known together, got {other:?}"),
    }
}

fn is_iso_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| match i {
            4 | 7 => *b == b'-',
            _ => b.is_ascii_digit(),
        })
}

#[test]
fn normalize_legacy_args_maps_directory_info_flags() {
    let normalized = normalize_legacy_args(vec![
        "faust-rs".to_owned(),
        "-includedir".to_owned(),
        "-libdir".to_owned(),
        "-dspdir".to_owned(),
        "-archdir".to_owned(),
        "-pathslist".to_owned(),
    ]);
    assert_eq!(
        normalized,
        vec![
            "faust-rs".to_owned(),
            "--includedir".to_owned(),
            "--libdir".to_owned(),
            "--dspdir".to_owned(),
            "--archdir".to_owned(),
            "--pathslist".to_owned(),
        ]
    );
}

#[test]
fn cli_parse_accepts_directory_info_flags() {
    let cli = CliArgs::parse_from(["faust-rs", "--includedir", "--pathslist"]);
    assert!(cli.includedir);
    assert!(cli.pathslist);
}

#[test]
fn render_directory_info_uses_cpp_precedence() {
    let cli = CliArgs::parse_from(["faust-rs", "--includedir", "--libdir"]);
    let paths = FaustInstallPaths::from_parts(
        Some(PathBuf::from("/opt/faust/bin/faust-rs")),
        Some("custom-dsp".into()),
        Some("custom-arch".into()),
    );
    assert_eq!(
        render_directory_info(&cli, &paths),
        Some(FaustInstallPaths::render_path(&paths.lib_dir))
    );
}

#[test]
fn render_directory_info_pathslist_matches_cpp_shape() {
    let cli = CliArgs::parse_from(["faust-rs", "--pathslist"]);
    let paths = FaustInstallPaths::from_parts(
        Some(PathBuf::from("/opt/faust/bin/faust-rs")),
        Some("custom-dsp".into()),
        Some("custom-arch".into()),
    );
    let rendered = render_directory_info(&cli, &paths).expect("pathslist should render");
    assert!(rendered.starts_with("FAUST dsp library paths:\ncustom-dsp\n"));
    assert!(rendered.contains("\nFAUST architectures paths:\ncustom-arch\n"));
    assert!(rendered.ends_with('\n'));
}

#[test]
fn diagnostics_human_renderer_keeps_code_and_location() {
    let mut bundle = DiagnosticBundle::new();
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Eval,
            DiagnosticCode("FRS-EVAL-0001"),
            "missing process",
        )
        .with_label(diagnostics::Label::new(
            diagnostics::LabelStyle::Primary,
            SourceSpan::new("test.dsp", 3, 7, 3, 12),
            "here",
        )),
    );

    let rendered = format_diagnostics_human(&bundle);
    assert!(rendered.contains("test.dsp:3:7"));
    assert!(rendered.contains("[FRS-EVAL-0001]"));
    assert!(rendered.contains("missing process"));
}

#[test]
fn diagnostics_json_renderer_exposes_structured_fields() {
    let compiler = Compiler::new();
    let err = compiler
        .compile_source_to_signals("missing_process.dsp", "foo = _;")
        .expect_err("missing process should fail");
    let diagnostics = err.diagnostic_bundle();

    let rendered = format_diagnostics_json(diagnostics);
    let value: Value =
        serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
    let first = &value["diagnostics"][0];
    assert_eq!(first["severity"], "error");
    assert_eq!(first["stage"], "eval");
    let code = first["code"].as_str().expect("code should be a string");
    assert!(code.starts_with("FRS-EVAL-"));
    assert!(first["message"].is_string());
    assert!(first["labels"].is_array());
}

#[test]
fn diagnostics_human_renderer_snapshot_with_snippet_and_caret() {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "faust_rs_diag_human_{}_{}.dsp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time should move forward")
            .as_nanos()
    ));
    std::fs::write(&path, "process = _,_ <: _,_,_;\n").expect("fixture should be written");

    let mut bundle = DiagnosticBundle::new();
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Propagate,
            DiagnosticCode("FRS-PROP-0002"),
            "split composition mismatch",
        )
        .with_label(diagnostics::Label::new(
            diagnostics::LabelStyle::Primary,
            SourceSpan::new(&path, 1, 13, 1, 15),
            "related source",
        ))
        .with_note("rule: split(A, B) requires inputs(B) % outputs(A) == 0")
        .with_note("computed: 3 % 2 = 1")
        .with_help("make B input count a multiple of A output count"),
    );

    let rendered = format_diagnostics_human(&bundle);
    let path_text = path.to_string_lossy().to_string();
    let normalized = rendered.replace(&path_text, "$TMPFILE");
    let expected = "\
$TMPFILE:1:13: error [FRS-PROP-0002] split composition mismatch
  1 | process = _,_ <: _,_,_;
    |             ^^ related source
  = note: computed: 3 % 2 = 1
  = help: make B input count a multiple of A output count
";
    assert_eq!(normalized, expected);

    std::fs::remove_file(path).expect("fixture should be removed");
}

#[test]
fn diagnostics_human_renderer_uses_the_compiled_snapshot_after_file_changes() {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "faust_rs_diag_snapshot_{}_{}.dsp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time should move forward")
            .as_nanos()
    ));
    let compiled = "process = missing;\n";
    std::fs::write(&path, compiled).expect("fixture should be written");

    let mut sources = SourceMapBuilder::new();
    sources.add(&path, SourceKind::File, compiled);
    let mut bundle = DiagnosticBundle::new();
    bundle.set_source_map(sources.finish());
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Eval,
            DiagnosticCode("FRS-EVAL-0002"),
            "undefined symbol",
        )
        .with_label(diagnostics::Label::new(
            diagnostics::LabelStyle::Primary,
            SourceSpan::new(&path, 1, 11, 1, 18),
            "not found",
        )),
    );

    std::fs::write(&path, "process = changed_after_compile;\n").expect("fixture should be changed");
    let rendered = format_diagnostics_human(&bundle);
    assert!(rendered.contains("1 | process = missing;"));
    assert!(!rendered.contains("changed_after_compile"));

    let json_with_snapshot: Value =
        serde_json::from_str(&format_diagnostics_json(&bundle)).expect("v2 JSON should be valid");
    assert_eq!(json_with_snapshot["sources"][0]["kind"], "file");
    assert_eq!(
        json_with_snapshot["diagnostics"][0]["labels"][0]["range"]["start"],
        10
    );
    bundle.set_source_map(diagnostics::SourceMap::new());
    let json_without_snapshot: Value =
        serde_json::from_str(&format_diagnostics_json(&bundle)).expect("v2 JSON should be valid");
    assert!(
        json_without_snapshot["diagnostics"][0]["labels"][0]["range"].is_null(),
        "legacy labels without a registered source keep their compatibility span"
    );

    std::fs::remove_file(path).expect("fixture should be removed");
}

#[test]
fn diagnostics_json_renderer_snapshot_shape_stable() {
    let mut bundle = DiagnosticBundle::new();
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Eval,
            DiagnosticCode("FRS-EVAL-0003"),
            "too many arguments",
        )
        .with_note("application accepts at most 1 argument(s), got 2")
        .with_help("remove one argument"),
    );

    let rendered = format_diagnostics_json(&bundle);
    let value: Value =
        serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
    let diag = &value["diagnostics"][0];

    assert_eq!(diag["severity"], "error");
    assert_eq!(diag["stage"], "eval");
    assert_eq!(diag["code"], "FRS-EVAL-0003");
    assert_eq!(diag["message"], "too many arguments");
    assert!(diag["labels"].is_array());
    assert_eq!(
        diag["notes"][0],
        "application accepts at most 1 argument(s), got 2"
    );
    assert_eq!(diag["help"][0], "remove one argument");
}

#[test]
fn diagnostics_json_v2_serializes_typed_fields_without_parsing_notes() {
    let mut sources = SourceMapBuilder::new();
    let source_id = sources.add("typed.dsp", SourceKind::Memory, "process = typo;\n");
    let mut bundle = DiagnosticBundle::new();
    bundle.set_source_map(sources.finish());
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Eval,
            DiagnosticCode("FRS-EVAL-0002"),
            "undefined symbol",
        )
        .with_category(DiagnosticCategory::UserCode)
        .with_detail_code("undefined-binding")
        .with_fact("symbol", "typo")
        .with_note("backend_code=must-not-be-parsed")
        .with_label(
            diagnostics::Label::new(
                diagnostics::LabelStyle::Primary,
                SourceSpan::new("typed.dsp", 1, 11, 1, 15),
                "unknown name",
            )
            .with_role(LabelRole::UseSite),
        )
        .with_fix(SuggestedFix {
            title: "replace the symbol".into(),
            applicability: Applicability::MachineApplicable,
            edits: vec![TextEdit {
                range: SourceRange::new(source_id, 10, 14),
                replacement: "known".into(),
            }],
            explanation: None,
        }),
    );

    let standard: Value =
        serde_json::from_str(&format_diagnostics_json(&bundle)).expect("v2 must be valid JSON");
    assert_eq!(standard["schema_version"], 2);
    assert_eq!(standard["status"], "failed");
    assert_eq!(
        standard["sources"][0]["content_hash"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    let diagnostic = &standard["diagnostics"][0];
    assert_eq!(diagnostic["category"], "user_code");
    assert_eq!(diagnostic["detail_code"], "undefined-binding");
    assert_eq!(diagnostic["labels"][0]["role"], "use_site");
    assert_eq!(diagnostic["labels"][0]["range"]["start"], 10);
    assert_eq!(diagnostic["facts"]["symbol"]["type"], "string");
    assert_eq!(diagnostic["facts"]["symbol"]["value"], "typo");
    assert_eq!(
        diagnostic["fixes"][0]["applicability"],
        "machine_applicable"
    );
    assert!(
        diagnostic["facts"].get("backend_code").is_none(),
        "v2 must not derive a fact by parsing note prose"
    );
    assert!(diagnostic["debug"].is_null());

    let debug: Value = serde_json::from_str(&format_diagnostics_json_with_verbosity(
        &bundle,
        ErrorVerbosity::Debug,
    ))
    .expect("debug v2 must be valid JSON");
    assert_eq!(debug["schema_version"], 2);
}

#[test]
fn diagnostics_json_renderer_debug_mode_exposes_internal_fields() {
    let mut bundle = DiagnosticBundle::new();
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Propagate,
            DiagnosticCode("FRS-PROP-0002"),
            "split mismatch",
        )
        .with_note("node_id=42")
        .with_note("box_expr=3(1(), 1())")
        .with_debug_context(
            DebugContext::new()
                .with_field("node_id", 42_u64)
                .with_field("box_expr", "3(1(), 1())"),
        ),
    );
    let rendered = format_diagnostics_json_with_verbosity(&bundle, ErrorVerbosity::Debug);
    let value: Value =
        serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
    let diag = &value["diagnostics"][0];
    assert_eq!(diag["debug"]["node_id"]["type"], "unsigned");
    assert_eq!(diag["debug"]["node_id"]["value"], 42);
    assert_eq!(diag["debug"]["box_expr"]["type"], "string");
    assert_eq!(diag["debug"]["box_expr"]["value"], "3(1(), 1())");
}

#[test]
fn diagnostics_json_renderer_standard_mode_omits_internal_debug_fields() {
    let mut bundle = DiagnosticBundle::new();
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Propagate,
            DiagnosticCode("FRS-PROP-0002"),
            "split mismatch",
        )
        .with_note("node_id=42")
        .with_note("box_expr=3(1(), 1())"),
    );
    let rendered = format_diagnostics_json_with_verbosity(&bundle, ErrorVerbosity::Standard);
    let value: Value =
        serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
    let diag = &value["diagnostics"][0];
    assert!(diag["debug"].is_null());
}

#[test]
fn diagnostics_human_renderer_renders_cpp_style_a_b_block() {
    let mut bundle = DiagnosticBundle::new();
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Propagate,
            DiagnosticCode("FRS-PROP-0002"),
            "split composition mismatch",
        )
        .with_note("A (split left) = (_, _)")
        .with_note("B (split right) = (_, (_, _))")
        .with_note("A arity: inputs=2 outputs=2")
        .with_note("B arity: inputs=3 outputs=3"),
    );

    let rendered = format_diagnostics_human(&bundle);
    assert!(rendered.contains("Here  A = (_, _)"));
    assert!(rendered.contains("while B = (_, (_, _))"));
    assert!(rendered.contains("has inputs=2 outputs=2"));
    assert!(rendered.contains("has inputs=3 outputs=3"));
    assert!(!rendered.contains("A (split left) = "));
}

#[test]
fn diagnostics_human_renderer_hides_internal_machine_notes() {
    let mut bundle = DiagnosticBundle::new();
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Eval,
            DiagnosticCode("FRS-EVAL-0002"),
            "undefined symbol `x`",
        )
        .with_note("node_id=42")
        .with_note("box_expr=0(sym(\"x\"))")
        .with_note("expr=x"),
    );
    let rendered = format_diagnostics_human(&bundle);
    assert!(
        !rendered.contains("node_id=42"),
        "human mode should hide internal node ids"
    );
    assert!(
        !rendered.contains("box_expr=0(sym(\"x\"))"),
        "human mode should hide internal box previews"
    );
    assert!(
        rendered.contains("expr=x"),
        "human mode should keep readable expression context"
    );
}

#[test]
fn diagnostics_human_renderer_debug_mode_keeps_internal_machine_notes() {
    let mut bundle = DiagnosticBundle::new();
    bundle.push(
        Diagnostic::new(
            Severity::Error,
            Stage::Eval,
            DiagnosticCode("FRS-EVAL-0002"),
            "undefined symbol `x`",
        )
        .with_note("node_id=42")
        .with_note("box_expr=0(sym(\"x\"))")
        .with_note("expr=x"),
    );
    let rendered = format_diagnostics_human_with_verbosity(&bundle, ErrorVerbosity::Debug);
    assert!(rendered.contains("node_id=42"));
    assert!(rendered.contains("box_expr=0(sym(\"x\"))"));
    assert!(rendered.contains("expr=x"));
}

/// Resolves `file` against the workspace `tests/corpus` directory for snapshot tests.
fn corpus_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("corpus")
        .join(file)
}

/// Returns the index of the first note starting with `prefix`, panicking with
/// a descriptive message if none matches.
fn note_index<'a>(notes: &'a [&'a str], prefix: &str) -> usize {
    notes
        .iter()
        .position(|note| note.starts_with(prefix))
        .unwrap_or_else(|| panic!("missing note prefix `{prefix}` in {:?}", notes))
}

#[test]
fn diagnostics_human_renderer_snapshots_cover_complex_phase4_failures() {
    let fixtures = [
        (
            "err_06_propagate_split_mismatch_chain.dsp",
            vec![
                "error [FRS-PROP-0002] split composition mismatch",
                "error originates from definition 'foo'",
                "binding_trace=process -> baz -> bar -> foo",
                "Here  A = (_, _)",
                "while B = (_, (_, _))",
                "suggested target: set inputs(B) to 4",
            ],
        ),
        (
            "err_07_propagate_rec_mismatch_alias.dsp",
            vec![
                "error [FRS-PROP-0003] recursive composition mismatch",
                "error originates from definition 'foo'",
                "binding_trace=process -> bar -> foo",
                "Here  A = _",
                "while B = (_, (_, _))",
                "suggested target: set outputs(A) >= 3 and inputs(A) >= 3",
            ],
        ),
        (
            "err_08_propagate_seq_ui_mismatch.dsp",
            vec![
                "error [FRS-PROP-0002] sequential composition mismatch",
                "error originates from definition 'foo'",
                "binding_trace=process -> foo",
                "Here  A = hslider(\"gain\", 0.5, 0, 1, 0.01)",
                "while B = ",
                "suggested target: make outputs(A) and inputs(B) equal (common target: 2)",
            ],
        ),
        (
            "err_16_propagate_compound_with_letrec_split.dsp",
            vec![
                "error [FRS-PROP-0002] split composition mismatch",
                "error originates from definition 'foo'",
                "binding_trace=process -> baz -> bar -> foo",
                "Here  A = (_, _)",
                "while B = (_, (_, _))",
            ],
        ),
    ];

    let compiler = Compiler::new();
    for (file, expected_lines) in fixtures {
        let path = corpus_path(file);
        let err = compiler
            .compile_file_default_to_signals(&path)
            .expect_err("fixture should fail in signal pipeline");
        let diagnostics = err.diagnostic_bundle();
        let rendered = format_diagnostics_human(diagnostics);
        let path_text = path.to_string_lossy().to_string();
        let normalized = rendered.replace(&path_text, "$FIXTURE");
        for expected in expected_lines {
            assert!(
                normalized.contains(expected),
                "{file} human snapshot should contain: {expected}\nrendered:\n{normalized}"
            );
        }
        let source = fs::read_to_string(&path).expect("fixture source should be readable");
        let first_line = source
            .lines()
            .next()
            .expect("fixture should contain at least one line");
        assert!(
            normalized.contains(first_line),
            "{file} human snapshot should include source snippet line"
        );
    }
}

#[test]
fn diagnostics_json_renderer_snapshots_cover_complex_phase4_failures() {
    let fixtures = [
        (
            "err_06_propagate_split_mismatch_chain.dsp",
            "binding_trace=process -> baz -> bar -> foo",
            "A (split left) = ",
            "B (split right) = ",
            "error originates from definition 'foo'",
            "suggested target: set inputs(B) to 4",
        ),
        (
            "err_07_propagate_rec_mismatch_alias.dsp",
            "binding_trace=process -> bar -> foo",
            "A (rec left) = ",
            "B (rec right) = ",
            "error originates from definition 'foo'",
            "suggested target: set outputs(A) >= 3 and inputs(A) >= 3",
        ),
        (
            "err_08_propagate_seq_ui_mismatch.dsp",
            "binding_trace=process -> foo",
            "A (seq left) = ",
            "B (seq right) = ",
            "error originates from definition 'foo'",
            "suggested target: make outputs(A) and inputs(B) equal (common target: 2)",
        ),
        (
            "err_16_propagate_compound_with_letrec_split.dsp",
            "binding_trace=process -> baz -> bar -> foo",
            "A (split left) = ",
            "B (split right) = ",
            "error originates from definition 'foo'",
            "suggested target: set inputs(B) to 4",
        ),
    ];

    let compiler = Compiler::new();
    for (file, trace, left_prefix, right_prefix, owner_note, suggestion_note) in fixtures {
        let path = corpus_path(file);
        let err = compiler
            .compile_file_default_to_signals(&path)
            .expect_err("fixture should fail in signal pipeline");
        let diagnostics = err.diagnostic_bundle();
        let rendered = format_diagnostics_json(diagnostics);
        let value: Value =
            serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
        let diag = &value["diagnostics"][0];
        let notes = diag["notes"]
            .as_array()
            .expect("notes should be an array")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        assert!(
            notes.contains(&trace),
            "{file} json snapshot should contain trace note"
        );
        assert!(
            notes.iter().any(|note| note.starts_with(left_prefix)),
            "{file} json snapshot should contain left-side note"
        );
        assert!(
            notes.iter().any(|note| note.starts_with(right_prefix)),
            "{file} json snapshot should contain right-side note"
        );
        assert!(
            notes.contains(&owner_note),
            "{file} json snapshot should contain owner note"
        );
        assert!(
            notes.iter().any(|note| note.starts_with(suggestion_note)),
            "{file} json snapshot should contain numeric suggestion note"
        );
    }
}

#[test]
fn diagnostics_human_renderer_snapshot_for_eval_undefined_symbol() {
    let compiler = Compiler::new();
    let path = corpus_path("err_09_eval_undefined_symbol.dsp");
    let err = compiler
        .compile_file_default_to_signals(&path)
        .expect_err("fixture should fail in eval stage");
    let diagnostics = err.diagnostic_bundle();
    let rendered = format_diagnostics_human(diagnostics);
    let path_text = path.to_string_lossy().to_string();
    let normalized = rendered.replace(&path_text, "$FIXTURE");

    assert!(normalized.contains("error [FRS-EVAL-0002] undefined symbol `bar`"));
    assert!(normalized.contains("error originates from definition 'foo'"));
    assert!(normalized.contains("binding_trace=process -> foo"));
    assert!(!normalized.contains("expr="));
    // what holds for every undefined symbol is for who asks
    assert!(!normalized.contains("define the symbol in scope or fix the identifier name"));
    let debug = format_diagnostics_human_with_verbosity(diagnostics, ErrorVerbosity::Debug);
    assert!(debug.contains("general: define the symbol in scope or fix the identifier name"));
}

#[test]
fn diagnostics_human_renderer_snapshot_for_eval_undefined_symbol_alias_chain() {
    let compiler = Compiler::new();
    let path = corpus_path("err_13_eval_undefined_symbol_alias_chain_nested.dsp");
    let err = compiler
        .compile_file_default_to_signals(&path)
        .expect_err("fixture should fail in eval stage");
    let diagnostics = err.diagnostic_bundle();
    let rendered = format_diagnostics_human(diagnostics);
    let path_text = path.to_string_lossy().to_string();
    let normalized = rendered.replace(&path_text, "$FIXTURE");

    assert!(normalized.contains("error [FRS-EVAL-0002] undefined symbol `z`"));
    assert!(normalized.contains("error originates from definition 'foo'"));
    assert!(normalized.contains("binding_trace=process -> baz -> bar -> foo"));
    // words for the header and what holds for every undefined symbol: at
    // `debug`, each level a superset of the one below
    for text in [
        "cause: unresolved identifier in current lexical scope",
        "rule: referenced identifier must be present in visible lexical scope",
        "template: z = ...; // define before use",
    ] {
        assert!(!normalized.contains(text), "{normalized}");
        let debug = format_diagnostics_human_with_verbosity(diagnostics, ErrorVerbosity::Debug);
        assert!(debug.contains(text), "{debug}");
    }
    let concise = format_diagnostics_human_with_verbosity(diagnostics, ErrorVerbosity::Concise);
    assert!(!concise.contains("help:"), "{concise}");
}

#[test]
fn diagnostics_json_renderer_snapshot_for_eval_undefined_symbol() {
    let compiler = Compiler::new();
    let path = corpus_path("err_09_eval_undefined_symbol.dsp");
    let err = compiler
        .compile_file_default_to_signals(&path)
        .expect_err("fixture should fail in eval stage");
    let diagnostics = err.diagnostic_bundle();
    let rendered = format_diagnostics_json(diagnostics);
    let value: Value =
        serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
    let diag = &value["diagnostics"][0];
    let notes = diag["notes"]
        .as_array()
        .expect("notes should be an array")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    assert_eq!(diag["code"], "FRS-EVAL-0002");
    assert!(!notes.iter().any(|n| n.starts_with("expr=")));
    assert!(notes.contains(&"error originates from definition 'foo'"));
    assert!(notes.contains(&"binding_trace=process -> foo"));
}

#[test]
fn diagnostics_json_renderer_snapshot_for_eval_undefined_symbol_alias_chain() {
    let compiler = Compiler::new();
    let path = corpus_path("err_13_eval_undefined_symbol_alias_chain_nested.dsp");
    let err = compiler
        .compile_file_default_to_signals(&path)
        .expect_err("fixture should fail in eval stage");
    let diagnostics = err.diagnostic_bundle();
    let rendered = format_diagnostics_json(diagnostics);
    let value: Value =
        serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
    let diag = &value["diagnostics"][0];
    let labels = diag["labels"]
        .as_array()
        .expect("labels should be an array");
    let notes = diag["notes"]
        .as_array()
        .expect("notes should be an array")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();

    assert_eq!(diag["code"], "FRS-EVAL-0002");
    assert_eq!(labels[0]["role"], "use_site");
    assert_eq!(labels[1]["role"], "definition_site");
    assert_eq!(labels[2]["role"], "call_site");
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("cause: unresolved identifier"))
    );
    assert!(notes.contains(&"binding_trace=process -> baz -> bar -> foo"));

    let cause_i = note_index(&notes, "cause:");
    let rule_i = note_index(&notes, "rule:");
    let context_i = note_index(&notes, "scope.visible=");
    assert!(
        cause_i < rule_i && rule_i < context_i,
        "eval JSON note ordering should be cause -> rule -> context"
    );
}

#[test]
fn diagnostics_json_renderer_note_order_for_propagate_split_compound() {
    let compiler = Compiler::new();
    let path = corpus_path("err_16_propagate_compound_with_letrec_split.dsp");
    let err = compiler
        .compile_file_default_to_signals(&path)
        .expect_err("fixture should fail in propagate stage");
    let diagnostics = err.diagnostic_bundle();
    let rendered = format_diagnostics_json(diagnostics);
    let value: Value =
        serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
    let diag = &value["diagnostics"][0];
    let notes = diag["notes"]
        .as_array()
        .expect("notes should be an array")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let cause_i = note_index(&notes, "cause:");
    let rule_i = note_index(&notes, "rule:");
    let computed_i = note_index(&notes, "computed:");
    let context_i = note_index(&notes, "A (split left) = ");
    assert!(
        cause_i < rule_i && rule_i < computed_i && computed_i < context_i,
        "propagate JSON note ordering should be cause -> rule -> computed -> context"
    );
}

#[test]
fn diagnostics_json_renderer_note_order_for_propagate_merge_alias() {
    let compiler = Compiler::new();
    let path = corpus_path("err_05_propagate_merge_mismatch_alias.dsp");
    let err = compiler
        .compile_file_default_to_signals(&path)
        .expect_err("fixture should fail in propagate stage");
    let diagnostics = err.diagnostic_bundle();
    let rendered = format_diagnostics_json(diagnostics);
    let value: Value =
        serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
    let diag = &value["diagnostics"][0];
    let notes = diag["notes"]
        .as_array()
        .expect("notes should be an array")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let cause_i = note_index(&notes, "cause:");
    let rule_i = note_index(&notes, "rule:");
    let computed_i = note_index(&notes, "computed:");
    let context_i = note_index(&notes, "A (merge left) = ");
    assert!(cause_i < rule_i && rule_i < computed_i && computed_i < context_i);
}

#[test]
fn diagnostics_json_renderer_note_order_for_propagate_rec_alias() {
    let compiler = Compiler::new();
    let path = corpus_path("err_07_propagate_rec_mismatch_alias.dsp");
    let err = compiler
        .compile_file_default_to_signals(&path)
        .expect_err("fixture should fail in propagate stage");
    let diagnostics = err.diagnostic_bundle();
    let rendered = format_diagnostics_json(diagnostics);
    let value: Value =
        serde_json::from_str(&rendered).expect("JSON diagnostics output should be valid");
    let diag = &value["diagnostics"][0];
    let notes = diag["notes"]
        .as_array()
        .expect("notes should be an array")
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let cause_i = note_index(&notes, "cause:");
    let rule_i = note_index(&notes, "rule:");
    let computed_i = note_index(&notes, "computed:");
    let context_i = note_index(&notes, "A (rec left) = ");
    assert!(cause_i < rule_i && rule_i < computed_i && computed_i < context_i);
}

#[test]
fn diagnostics_human_renderer_snapshot_for_pipeline_origin_fallback() {
    let compiler = Compiler::new();
    let source = fs::read_to_string(corpus_path("err_17_origin_fallback_missing_props_eval.dsp"))
        .expect("fixture should be readable");
    let mut parsed =
        parser::parse_program(&source, "err_17_origin_fallback_missing_props_eval.dsp");
    parsed.state.ctx = parser::ParserCtx::new();
    let err = compiler
        .compile_parsed_to_signals("err_17_origin_fallback_missing_props_eval.dsp", parsed)
        .expect_err("fixture should fail in eval stage");
    let diagnostics = err.diagnostic_bundle();
    let rendered = format_diagnostics_human(diagnostics);
    assert!(rendered.contains("origin span unavailable; pointing to nearest call/owner site"));
}

#[test]
fn diagnostics_human_renderer_compound_case_fixture_now_compiles() {
    let compiler = Compiler::new();
    let path = corpus_path("err_15_eval_compound_with_letrec_case_arity.dsp");
    let out = compiler
        .compile_file_default_to_signals(&path)
        .expect("fixture should now compile to signals");
    assert_eq!(out.process_arity.inputs, 1);
    assert_eq!(out.process_arity.outputs, 1);
    assert_eq!(out.signals.len(), 1);
    assert_eq!(
        match_sig(&out.parse.state.arena, out.signals[0]),
        SigMatch::Int(1)
    );
}

// ─── D3: frozen FRS-* code table (porting/mcp-server-analysis-and-plan-2026-07-21-en.md, P0) ───

#[test]
fn diagnostics_json_renderer_handles_lex_family_code_shape() {
    // FRS-LEX-0001's call site (crates/parser/src/lib.rs:1926) is live code,
    // but it is not reachable from any DSP text: the lexer's catch-all
    // `. 'EXTRA'` rule (crates/parser/src/grammar/faustlexer.l) matches
    // every byte, so a genuine `lrpar::LexParseError::LexError` never
    // occurs in practice -- the failure surfaces one layer up as
    // FRS-PARSE-0001 instead (see docs/diagnostics-codes-reference-en.md for the full
    // writeup). There is therefore no `.dsp` fixture that can drive this
    // code through the CLI end to end (unlike the other seven families,
    // covered by `crates/compiler/tests/cli_diagnostics_channel.rs`). This
    // test substitutes a synthetic diagnostic and proves the JSON renderer
    // -- the actual "clean machine channel" contract under test -- handles
    // the LEX code shape identically to every other family: valid JSON,
    // stable field names, no special-casing by code prefix.
    let mut bundle = DiagnosticBundle::new();
    bundle.push(Diagnostic::new(
        Severity::Error,
        Stage::Parser,
        DiagnosticCode("FRS-LEX-0001"),
        "lexer encountered an invalid token sequence",
    ));
    let rendered = format_diagnostics_json(&bundle);
    let value: Value =
        serde_json::from_str(&rendered).expect("LEX-family diagnostics must render as valid JSON");
    assert_eq!(value["diagnostics"][0]["code"], "FRS-LEX-0001");
    assert_eq!(value["diagnostics"][0]["stage"], "parser");
    assert_eq!(value["diagnostics"][0]["severity"], "error");
}

/// Recursively collects every `FRS-[A-Z]+-[0-9]+` code literal from `.rs`
/// files under `dir`, mirroring
/// `grep -rhoE 'FRS-[A-Z]+-[0-9]+' --include=*.rs crates/` without shelling
/// out (portable across the GNU/BSD/ugrep differences observed across dev
/// machines and CI).
fn collect_frs_codes(dir: &Path, out: &mut std::collections::BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name == "target" {
                continue;
            }
            collect_frs_codes(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs")
            && let Ok(text) = fs::read_to_string(&path)
        {
            extract_frs_codes_into(&text, out);
        }
    }
}

/// Extracts every substring matching `FRS-[A-Z]+-[0-9]+` from `text` into
/// `out`. Manual scan equivalent to the extended regex, greedy on both the
/// family-letters run and the digit run, matching `grep -oE` semantics.
fn extract_frs_codes_into(text: &str, out: &mut std::collections::BTreeSet<String>) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while let Some(rel) = text[i..].find("FRS-") {
        let start = i + rel;
        let mut j = start + 4;
        let fam_start = j;
        while j < bytes.len() && bytes[j].is_ascii_uppercase() {
            j += 1;
        }
        if j == fam_start || j >= bytes.len() || bytes[j] != b'-' {
            i = start + 4;
            continue;
        }
        j += 1;
        let num_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == num_start {
            i = start + 4;
            continue;
        }
        out.insert(text[start..j].to_owned());
        i = j;
    }
}

/// The frozen set documented in `docs/diagnostics-codes-reference-en.md`.
///
/// Keep this list and that document's tables in sync by construction: any
/// change here must be mirrored there in the same commit, and vice versa.
fn documented_frs_codes() -> std::collections::BTreeSet<String> {
    [
        "FRS-COMP-0004",
        "FRS-COMP-0005",
        "FRS-COMP-0006",
        "FRS-COMP-0007",
        "FRS-COMP-0008",
        "FRS-CODEGEN-0001",
        "FRS-EVAL-0001",
        "FRS-EVAL-0002",
        "FRS-EVAL-0003",
        "FRS-EVAL-0004",
        "FRS-EVAL-0005",
        "FRS-EVAL-0006",
        "FRS-EVAL-0007",
        "FRS-EVAL-0008",
        "FRS-EVAL-0009",
        "FRS-EVAL-0010",
        "FRS-EVAL-0011",
        "FRS-EVAL-0012",
        "FRS-EVAL-0013",
        "FRS-EVAL-0014",
        "FRS-EVAL-0015",
        "FRS-EVAL-0099",
        "FRS-FIR-0001",
        "FRS-FIR-0002",
        "FRS-LEX-0001",
        "FRS-PARSE-0001",
        "FRS-PARSE-0002",
        "FRS-PARSE-0003",
        "FRS-PROP-0001",
        "FRS-PROP-0002",
        "FRS-PROP-0003",
        "FRS-PROP-0004",
        "FRS-PROP-0005",
        "FRS-PROP-0099",
        "FRS-SFIR-0001",
        "FRS-SFIR-0002",
        "FRS-SFIR-0003",
        "FRS-SFIR-0004",
        "FRS-SFIR-0005",
        "FRS-SFIR-0006",
        "FRS-SFIR-0007",
        "FRS-SFIR-0008",
        "FRS-SFIR-0009",
        "FRS-SFIR-0010",
        "FRS-SRC-0001",
        "FRS-SRC-0002",
        "FRS-SRC-0003",
        "FRS-SRC-0004",
        "FRS-SRC-0005",
        "FRS-SRC-0006",
        "FRS-UI-0001",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

#[test]
fn frozen_frs_code_table_matches_source() {
    // The freeze rule (D3): adding a code is fine, renumbering one is not.
    // This test is the enforcement point -- it re-derives the code set
    // straight from source (the same extraction
    // `porting/mcp-server-analysis-and-plan-2026-07-21-en.md` §1.4.5 and the
    // task itself specify: `grep -rhoE 'FRS-[A-Z]+-[0-9]+' --include=*.rs
    // crates/ | sort -u`) and diffs it against the frozen table documented
    // in docs/diagnostics-codes-reference-en.md. Both adding an undocumented code and
    // renumbering a documented one make this fail.
    let crates_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("crates");
    let mut found = std::collections::BTreeSet::new();
    collect_frs_codes(&crates_dir, &mut found);

    let documented = documented_frs_codes();

    let missing_from_docs = found.difference(&documented).collect::<Vec<_>>();
    let stale_in_docs = documented.difference(&found).collect::<Vec<_>>();
    assert!(
        missing_from_docs.is_empty() && stale_in_docs.is_empty(),
        "FRS-* code set drifted from docs/diagnostics-codes-reference-en.md \
         (present in source but undocumented: {missing_from_docs:?}; \
         documented but no longer present in source -- e.g. a renumbering: \
         {stale_in_docs:?}). Update docs/diagnostics-codes-reference-en.md and this \
         test's `documented_frs_codes` in the same change."
    );
}

/// The runtime registry `diagnostics::codes::all_codes()` must list exactly the
/// frozen set.
///
/// Nothing compared the two before, and they had silently diverged:
/// `FRS-EVAL-0006` (`EVAL_SLIDER_INIT_OUT_OF_RANGE`) was declared and really
/// emitted from `crates/eval/src/error.rs`, yet was missing from
/// `all_codes()` — so any consumer enumerating codes through the registry
/// would never have seen it. That is precisely the drift these two structures
/// exist to prevent, so it is now checked rather than assumed.
///
/// Retired codes are deliberately absent from both sides: they are recorded
/// only in the "Retired codes" table of `docs/diagnostics-codes-reference-en.md`.
#[test]
fn code_registry_matches_frozen_table() {
    let registry: std::collections::BTreeSet<String> = diagnostics::codes::all_codes()
        .iter()
        .map(|code| code.0.to_owned())
        .collect();
    let documented = documented_frs_codes();

    let missing_from_registry = documented.difference(&registry).collect::<Vec<_>>();
    let extra_in_registry = registry.difference(&documented).collect::<Vec<_>>();
    assert!(
        missing_from_registry.is_empty() && extra_in_registry.is_empty(),
        "diagnostics::codes::all_codes() drifted from the frozen table \
         (documented but absent from the registry: {missing_from_registry:?}; \
         in the registry but undocumented: {extra_in_registry:?})."
    );
}

#[test]
fn cli_parse_accepts_execution_option_flags_and_spellings() {
    // Long forms and both C++ `-ec` spellings (plan §2.1).
    for argv in [
        ["faust-rs", "--ec", "foo.dsp"],
        ["faust-rs", "--external-control", "foo.dsp"],
        ["faust-rs", "--ext-control", "foo.dsp"],
    ] {
        let cli = CliArgs::parse_from(argv);
        assert!(cli.compile.external_control, "{argv:?}");
        assert!(!cli.compile.one_sample, "{argv:?}");
    }
    for argv in [
        ["faust-rs", "--os", "foo.dsp"],
        ["faust-rs", "--one-sample", "foo.dsp"],
    ] {
        let cli = CliArgs::parse_from(argv);
        assert!(cli.compile.one_sample, "{argv:?}");
        assert!(!cli.compile.external_control, "{argv:?}");
    }
    let cli = CliArgs::parse_from(["faust-rs", "foo.dsp"]);
    assert!(!cli.compile.external_control);
    assert!(!cli.compile.one_sample);
}

#[test]
fn network_import_opt_in_is_parsed_and_recorded_in_compile_options() {
    let cli = CliArgs::parse_from([
        "faust-rs",
        "--allow-network-imports",
        "https://example.test/main.dsp",
    ]);
    assert!(cli.allow_network_imports);
    assert_eq!(
        cli.input.as_deref(),
        Some(std::path::Path::new("https://example.test/main.dsp"))
    );
    assert!(
        super::runner::compile_options_full_string(&cli, Some("cpp"))
            .contains("--allow-network-imports")
    );
}

#[test]
fn normalize_legacy_args_maps_single_dash_execution_options() {
    let args = ["faust-rs", "-ec", "-os", "foo.dsp"]
        .into_iter()
        .map(str::to_owned);
    let normalized = normalize_legacy_args(args);
    assert_eq!(normalized, ["faust-rs", "--ec", "--os", "foo.dsp"]);
}

#[test]
fn selected_execution_options_map_cli_flags() {
    use compiler::{ControlRateMode, ProcessingApi};

    let cli = CliArgs::parse_from(["faust-rs", "--ec", "--os", "foo.dsp"]);
    assert_eq!(cli.compile.control_rate_mode(), ControlRateMode::External);
    assert_eq!(cli.compile.processing_api(), ProcessingApi::OneSample);
    let cli = CliArgs::parse_from(["faust-rs", "foo.dsp"]);
    assert_eq!(
        cli.compile.control_rate_mode(),
        ControlRateMode::InlinePerBlock
    );
    assert_eq!(cli.compile.processing_api(), ProcessingApi::Block);
}

// ─── G8: human renderer policy ────────────────────────────────────────────────

/// Builds a bundle over one in-memory source with the given labels.
fn bundle_over_source(source: &str, labels: Vec<diagnostics::Label>) -> DiagnosticBundle {
    let mut builder = SourceMapBuilder::new();
    builder.add(
        PathBuf::from("mem.dsp"),
        SourceKind::Memory,
        source.to_owned(),
    );
    let mut diagnostic = Diagnostic::new(
        Severity::Error,
        Stage::Eval,
        DiagnosticCode("FRS-EVAL-0002"),
        "boom",
    );
    for label in labels {
        diagnostic = diagnostic.with_label(label);
    }
    let mut bundle = DiagnosticBundle::new();
    bundle.push(diagnostic);
    bundle.set_source_map(builder.finish());
    bundle
}

#[test]
fn human_renderer_shows_secondary_labels_above_concise() {
    let bundle = bundle_over_source(
        "process = a;\nb = 1;\n",
        vec![
            diagnostics::Label::new(
                diagnostics::LabelStyle::Primary,
                SourceSpan::new("mem.dsp", 1, 11, 1, 12),
                "failing use",
            ),
            diagnostics::Label::new(
                diagnostics::LabelStyle::Secondary,
                SourceSpan::new("mem.dsp", 2, 1, 2, 2),
                "related declaration",
            ),
        ],
    );

    let concise = format_diagnostics_human_with_verbosity(&bundle, ErrorVerbosity::Concise);
    assert!(!concise.contains("related declaration"), "{concise}");

    let standard = format_diagnostics_human(&bundle);
    assert!(standard.contains("failing use"), "{standard}");
    assert!(standard.contains("related declaration"), "{standard}");
}

#[test]
fn human_renderer_shares_one_snippet_between_labels_on_the_same_line() {
    let bundle = bundle_over_source(
        "process = a + a;\n",
        vec![
            diagnostics::Label::new(
                diagnostics::LabelStyle::Primary,
                SourceSpan::new("mem.dsp", 1, 11, 1, 12),
                "first",
            ),
            diagnostics::Label::new(
                diagnostics::LabelStyle::Secondary,
                SourceSpan::new("mem.dsp", 1, 15, 1, 16),
                "second",
            ),
        ],
    );

    let rendered = format_diagnostics_human(&bundle);
    assert_eq!(
        rendered.matches("process = a + a;").count(),
        1,
        "the shared source line must be printed once: {rendered}"
    );
    assert!(rendered.contains("first"));
    assert!(rendered.contains("second"));
}

#[test]
fn human_renderer_places_carets_by_display_width_on_tabbed_lines() {
    // One leading tab expands to four columns, so the caret for scalar column
    // two must sit at display offset four.
    let bundle = bundle_over_source(
        "\tprocess = _;\n",
        vec![diagnostics::Label::new(
            diagnostics::LabelStyle::Primary,
            SourceSpan::new("mem.dsp", 1, 2, 1, 9),
            "here",
        )],
    );

    let rendered = format_diagnostics_human(&bundle);
    let caret_line = rendered
        .lines()
        .find(|line| line.contains('^'))
        .expect("a caret row");
    let carets = caret_line.find('^').expect("caret offset");
    let bar = caret_line.find('|').expect("gutter");
    assert_eq!(carets - bar - 2, 4, "caret misaligned in: {rendered}");
}

#[test]
fn human_renderer_marks_a_multi_line_span_with_an_elision() {
    let bundle = bundle_over_source(
        "process = (\n  _\n);\n",
        vec![diagnostics::Label::new(
            diagnostics::LabelStyle::Primary,
            SourceSpan::new("mem.dsp", 1, 11, 3, 2),
            "this group",
        )],
    );

    let rendered = format_diagnostics_human(&bundle);
    assert!(rendered.contains("process = ("), "{rendered}");
    assert!(rendered.contains("..."), "{rendered}");
    assert!(rendered.contains(");"), "{rendered}");
}

#[test]
fn human_renderer_shows_fixes_with_their_applicability() {
    let mut bundle = bundle_over_source(
        "process = a;\n",
        vec![diagnostics::Label::new(
            diagnostics::LabelStyle::Primary,
            SourceSpan::new("mem.dsp", 1, 11, 1, 12),
            "here",
        )],
    );
    let source_map = bundle.source_map().clone();
    let mut with_fix = DiagnosticBundle::new();
    let mut diagnostic = bundle.as_slice()[0].clone();
    diagnostic = diagnostic.with_fix(SuggestedFix {
        title: "insert `;`".into(),
        applicability: Applicability::MachineApplicable,
        edits: vec![TextEdit {
            range: SourceRange {
                source: source_map.iter().next().expect("one source").id(),
                start: 11,
                end: 11,
            },
            replacement: ";".into(),
        }],
        explanation: None,
    });
    with_fix.push(diagnostic);
    with_fix.set_source_map(source_map);
    bundle = with_fix;

    let rendered = format_diagnostics_human(&bundle);
    assert!(
        rendered.contains("= fix (machine-applicable): insert `;`"),
        "{rendered}"
    );
}

#[test]
fn human_renderer_respects_the_selected_path_style() {
    let bundle = bundle_over_source(
        "process = a;\n",
        vec![diagnostics::Label::new(
            diagnostics::LabelStyle::Primary,
            SourceSpan::new("some/dir/mem.dsp", 1, 11, 1, 12),
            "here",
        )],
    );
    let rendered = super::human::format_bundle(
        &bundle,
        super::human::HumanRenderOptions {
            verbosity: ErrorVerbosity::Standard,
            path_style: super::args::DiagnosticPathStyle::Basename,
            color: false,
        },
    );
    assert!(rendered.starts_with("mem.dsp:1:11:"), "{rendered}");
}

/// One diagnostic of the given severity using every section the renderer has.
fn fully_populated_bundle(severity: Severity) -> DiagnosticBundle {
    let mut builder = SourceMapBuilder::new();
    let source = "process =\tfoo : \u{97f3} : bar;\nnext\nlast;\n";
    builder.add(
        PathBuf::from("mem.dsp"),
        SourceKind::Memory,
        source.to_owned(),
    );
    builder.add(
        PathBuf::from("other.dsp"),
        SourceKind::Memory,
        "other = 1;\n".to_owned(),
    );
    let label = |style, span, message| diagnostics::Label::new(style, span, message);
    let diagnostic = Diagnostic::new(
        severity,
        Stage::Propagate,
        DiagnosticCode("FRS-PROP-0002"),
        "two\nlines",
    )
    .with_label(label(
        diagnostics::LabelStyle::Primary,
        SourceSpan::new("mem.dsp", 1, 11, 1, 14),
        "blamed",
    ))
    .with_label(label(
        diagnostics::LabelStyle::Secondary,
        SourceSpan::new("mem.dsp", 1, 1, 1, 8),
        "context",
    ))
    .with_label(label(
        diagnostics::LabelStyle::Secondary,
        SourceSpan::new("mem.dsp", 2, 1, 3, 5),
        "multi-line",
    ))
    .with_label(label(
        diagnostics::LabelStyle::Secondary,
        SourceSpan::new("other.dsp", 1, 1, 1, 6),
        "elsewhere",
    ))
    .with_note("A = foo")
    .with_note("A arity: inputs=0 outputs=1")
    .with_note("B = bar")
    .with_note("B arity: inputs=2 outputs=1")
    .with_note("plain note")
    .with_help("do this")
    .with_trace(DiagnosticTrace {
        kind: TraceKind::Binding,
        frames: vec![TraceFrame {
            name: Some("process".into()),
            description: "frame".into(),
            span: None,
            ir: None,
        }],
    })
    .with_fix(SuggestedFix {
        title: "insert it".into(),
        explanation: Some("because".into()),
        applicability: Applicability::Manual,
        edits: Vec::new(),
    })
    .with_related(RelatedDiagnostic {
        code: DiagnosticCode("FRS-PROP-0001"),
        message: "linked".into(),
        labels: Vec::new(),
    })
    .with_debug_fact("node_id", "42");
    let mut bundle = DiagnosticBundle::new();
    bundle.push(diagnostic);
    bundle.set_source_map(builder.finish());
    bundle
}

/// Renders `bundle` at the given color setting and [`ErrorVerbosity::Full`].
fn render_full(bundle: &DiagnosticBundle, color: bool) -> String {
    super::human::format_bundle(
        bundle,
        super::human::HumanRenderOptions {
            verbosity: ErrorVerbosity::Full,
            color,
            ..Default::default()
        },
    )
}

#[test]
fn colored_diagnostics_are_the_plain_text_plus_escapes_only() {
    for severity in [Severity::Error, Severity::Warning, Severity::Remark] {
        let bundle = fully_populated_bundle(severity);
        let plain = render_full(&bundle, false);
        let colored = render_full(&bundle, true);
        assert!(!plain.contains('\u{1b}'), "{plain}");
        assert!(colored.contains('\u{1b}'), "{colored}");
        assert_eq!(anstream::adapter::strip_str(&colored).to_string(), plain);
    }
}

/// Renders `process = foo;` on line `line`, labeled, with a second label on
/// line `other` to set the gutter width.
fn render_with_foo_on_line(line: u32, other: u32) -> String {
    let source = (1..=line.max(other))
        .map(|n| {
            if n == line {
                "process = foo;\n"
            } else {
                "// x\n"
            }
        })
        .collect::<String>();
    let label = |style, at: u32, col, end_col, message| {
        diagnostics::Label::new(
            style,
            SourceSpan::new("mem.dsp", at, col, at, end_col),
            message,
        )
    };
    let bundle = bundle_over_source(
        &source,
        vec![
            label(diagnostics::LabelStyle::Primary, line, 11, 14, "blamed"),
            label(diagnostics::LabelStyle::Secondary, other, 1, 3, "context"),
        ],
    );
    format_diagnostics_human(&bundle)
}

#[test]
fn carets_sit_under_their_code_whatever_the_line_number_width() {
    for (line, other) in [(1, 2), (9, 10), (12, 13), (99, 100), (1000, 3), (3, 1000)] {
        let rendered = render_with_foo_on_line(line, other);
        let source_row = rendered
            .lines()
            .find(|row| row.contains("process = foo;"))
            .unwrap();
        let caret_row = rendered.lines().find(|row| row.contains("blamed")).unwrap();
        assert_eq!(
            caret_row.find('^'),
            source_row.find("foo"),
            "line {line}:\n{rendered}"
        );
        let bars = rendered
            .lines()
            .filter(|row| row.contains(" | ") || row.ends_with(" |"))
            .map(|row| row.find('|'));
        assert_eq!(
            bars.collect::<BTreeSet<_>>().len(),
            1,
            "every gutter must have one width:\n{rendered}"
        );
    }
}

#[test]
fn one_digit_line_numbers_keep_the_four_column_gutter() {
    let rendered = render_with_foo_on_line(1, 2);
    assert!(rendered.contains("\n  1 | process = foo;\n"), "{rendered}");
    assert!(
        rendered.contains("\n    |           ^^^ blamed\n"),
        "{rendered}"
    );
}

#[test]
fn multi_line_span_counts_its_last_line_in_the_gutter_width() {
    let source = "a\n".repeat(10);
    let bundle = bundle_over_source(
        &source,
        vec![diagnostics::Label::new(
            diagnostics::LabelStyle::Primary,
            SourceSpan::new("mem.dsp", 9, 1, 10, 2),
            "span",
        )],
    );
    let rendered = format_diagnostics_human(&bundle);
    assert!(rendered.contains("\n   9 | a\n"), "{rendered}");
    assert!(rendered.contains("\n     | ...\n"), "{rendered}");
    assert!(rendered.contains("\n  10 | a\n"), "{rendered}");
}

#[test]
fn library_rendering_stays_plain_for_ffi_hosts() {
    let bundle = fully_populated_bundle(Severity::Error);
    let rendered = super::human::format_bundle(&bundle, Default::default());
    assert!(!rendered.contains('\u{1b}'), "{rendered:?}");
}

#[test]
fn color_tells_severities_and_label_styles_apart() {
    const RED: &str = "\u{1b}[31m";
    const YELLOW: &str = "\u{1b}[33m";
    const CYAN: &str = "\u{1b}[36m";
    let header = |severity| {
        let rendered = render_full(&fully_populated_bundle(severity), true);
        rendered.lines().next().unwrap().to_owned()
    };
    assert!(header(Severity::Error).contains(RED));
    assert!(header(Severity::Warning).contains(YELLOW));
    assert!(header(Severity::Remark).contains(CYAN));

    let rendered = render_full(&fully_populated_bundle(Severity::Error), true);
    let line_with = |needle: &str| rendered.lines().find(|l| l.contains(needle)).unwrap();
    assert!(line_with("blamed").contains(RED), "{rendered}");
    assert!(!line_with("context").contains(RED), "{rendered}");
}

#[test]
fn color_option_defaults_to_auto_and_rejects_unknown_values() {
    assert_eq!(
        CliArgs::parse_from(["faust-rs", "foo.dsp"]).color,
        clap::ColorChoice::Auto
    );
    assert_eq!(
        CliArgs::parse_from(["faust-rs", "--color", "never", "foo.dsp"]).color,
        clap::ColorChoice::Never
    );
    assert!(CliArgs::try_parse_from(["faust-rs", "--color", "sometimes", "foo.dsp"]).is_err());
}

#[test]
fn dash_uim_enables_user_interface_macros_and_is_echoed() {
    let cli = CliArgs::parse_from(normalize_legacy_args(
        ["faust-rs", "-uim", "foo.dsp"].map(ToString::to_string),
    ));
    assert!(cli.user_interface_macros);
    assert!(
        super::runner::compile_options_full_string(&cli, Some("cpp"))
            .split(' ')
            .any(|part| part == "-uim")
    );

    let long = CliArgs::parse_from(["faust-rs", "--user-interface-macros", "foo.dsp"]);
    assert!(long.user_interface_macros);
    let off = CliArgs::parse_from(["faust-rs", "foo.dsp"]);
    assert!(!off.user_interface_macros);
}

/// One place gets one caret, and a definition on the line of the error gets
/// none. The labels stay in the bundle, and the debug level prints them.
#[test]
fn a_label_that_adds_nothing_is_not_printed() {
    let err = Compiler::new()
        .compile_source_to_signals("f.dsp", "process = nope;\n")
        .expect_err("the undefined symbol should fail");
    let diagnostics = err.diagnostic_bundle();
    let messages: Vec<&str> = diagnostics.as_slice()[0]
        .labels
        .iter()
        .map(|label| label.message.as_ref())
        .collect();
    assert_eq!(
        messages,
        ["failing use", "enclosing definition", "call site"]
    );
    let rendered = format_diagnostics_human(diagnostics);
    assert!(!rendered.contains("enclosing definition"), "{rendered}");
    assert!(!rendered.contains("call site"), "{rendered}");
    let debug = format_diagnostics_human_with_verbosity(diagnostics, ErrorVerbosity::Debug);
    assert!(debug.contains("enclosing definition"), "{debug}");
    assert!(debug.contains("call site"), "{debug}");
    // a definition elsewhere is worth its line, once
    let err = Compiler::new()
        .compile_source_to_signals("f.dsp", "foo =\n  nope;\nprocess = foo;\n")
        .expect_err("the undefined symbol should fail");
    let rendered = format_diagnostics_human(err.diagnostic_bundle());
    assert_eq!(
        rendered.matches("enclosing definition").count(),
        1,
        "{rendered}"
    );
}
