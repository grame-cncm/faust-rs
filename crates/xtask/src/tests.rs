//! Unit tests for extracted `xtask` workflow helpers.
//!
//! These tests stay in a separate module so `main.rs` can remain a small command
//! facade while still exercising option parsing, trace serialization, and ABI
//! export validation helpers.

use super::*;
use clap::{CommandFactory, Parser};
use std::collections::BTreeSet;

fn parse_xtask<I, T>(args: I) -> Result<XtaskCli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    XtaskCli::try_parse_from(
        std::iter::once(OsString::from("xtask")).chain(args.into_iter().map(Into::into)),
    )
}

fn parse_corpus_query<I, T>(args: I) -> Result<CorpusStatusQueryOptions, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let cli = parse_xtask(
        std::iter::once(OsString::from("corpus-status-query"))
            .chain(args.into_iter().map(Into::into)),
    )?;
    let XtaskCommand::CorpusStatusQuery(args) = cli.command else {
        unreachable!("requested corpus-status-query")
    };
    Ok(args.into())
}

#[test]
fn clap_definition_is_consistent() {
    XtaskCli::command().debug_assert();
}

#[test]
fn ci_command_names_are_accepted() {
    for command in [
        "cpp-backend-diff-report",
        "golden-check",
        "ffi-boundary-check",
        "structure-check",
        "vector-coverage-check",
        "vector-interp-opt-check",
        "compile-budget-check",
        "corpus-runtime-diff",
    ] {
        parse_xtask([command]).unwrap_or_else(|error| panic!("{command}: {error}"));
    }
    parse_xtask(["backend-align-smoke", "--skip-golden"]).unwrap();
}

#[test]
fn generated_reports_replace_checkout_local_paths() {
    let workspace_case = workspace_root().join("tests/corpus/example.dsp");
    let cpp_binary = cpp_source_root().join("build/bin/faust");
    let text = format!(
        "case={} cpp={} expr=clocked(0x12Ab90, IN[0])",
        workspace_case.display(),
        cpp_binary.display()
    );
    let portable = portable_report_text(&text);
    assert_eq!(
        portable,
        "case=tests/corpus/example.dsp cpp=../faust/build/bin/faust \
         expr=clocked(<ptr>, IN[0])"
    );
}

#[test]
fn generated_reports_normalize_windows_path_separators() {
    let portable =
        portable_report_text("case=tests\\corpus\\example.dsp cpp=..\\faust\\build\\bin\\faust");
    assert_eq!(
        portable,
        "case=tests/corpus/example.dsp cpp=../faust/build/bin/faust"
    );
}

#[test]
fn unknown_command_is_a_clap_error() {
    let error = parse_xtask(["definitely-unknown"]).unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
}

#[test]
fn golden_gen_cpp_preserves_hyphenated_passthrough_arguments() {
    let cli = parse_xtask(["golden-gen-cpp", "--", "-vec", "-I", "some dir"]).unwrap();
    let XtaskCommand::GoldenGenCpp(args) = cli.command else {
        unreachable!("requested golden-gen-cpp")
    };
    assert_eq!(
        args.extra_args,
        [
            OsString::from("-vec"),
            OsString::from("-I"),
            OsString::from("some dir")
        ]
    );
}

#[cfg(unix)]
#[test]
fn golden_gen_cpp_passthrough_preserves_non_utf8_arguments() {
    use std::os::unix::ffi::OsStringExt;

    let opaque = OsString::from_vec(vec![b'-', 0xff, b'x']);
    let cli = parse_xtask([
        OsString::from("golden-gen-cpp"),
        OsString::from("--"),
        opaque.clone(),
    ])
    .unwrap();
    let XtaskCommand::GoldenGenCpp(args) = cli.command else {
        unreachable!("requested golden-gen-cpp")
    };
    assert_eq!(args.extra_args, [opaque]);
}

#[test]
fn trace_scenarios_and_lane_aliases_are_clap_values() {
    for scenario in ["zeros", "impulse", "ramp", "sine"] {
        parse_xtask([
            "interp-trace-dump",
            "--case",
            "test.dsp",
            "--scenario",
            scenario,
            "--lane",
            "transform",
        ])
        .unwrap();
    }
}

#[test]
fn parse_interp_trace_dump_defaults_and_required_case() {
    let cli = parse_xtask([
        "interp-trace-dump",
        "--case",
        "tests/corpus/rep_31_extended_primitives.dsp",
    ])
    .unwrap();
    let XtaskCommand::InterpTraceDump(args) = cli.command else {
        unreachable!("requested interp-trace-dump")
    };
    let opts = InterpTraceDumpOptions::from(args);
    assert_eq!(opts.scenario, TraceScenario::Zeros);
    assert_eq!(opts.lane, TraceLane::Fast);
    assert_eq!(opts.sample_rate, 48_000);
    assert_eq!(opts.block_size, 64);
    assert_eq!(opts.num_blocks, 4);
    assert!(!opts.strict_fir_types);
}

#[test]
fn parse_interp_trace_dump_accepts_strict_fir_types_flag() {
    let cli = parse_xtask([
        "interp-trace-dump",
        "--case",
        "tests/runtime_corpus/trace_01_passthrough.dsp",
        "--strict-fir-types",
    ])
    .unwrap();
    let XtaskCommand::InterpTraceDump(args) = cli.command else {
        unreachable!("requested interp-trace-dump")
    };
    let opts = InterpTraceDumpOptions::from(args);
    assert!(opts.strict_fir_types);
}

#[test]
fn parse_interp_trace_batch_defaults() {
    let cli = parse_xtask(["interp-trace-gen"]).unwrap();
    let XtaskCommand::InterpTraceGen(args) = cli.command else {
        unreachable!("requested interp-trace-gen")
    };
    let opts = InterpTraceBatchOptions::from(args);
    assert_eq!(opts.case, None);
    assert_eq!(opts.lane, TraceLane::Fast);
    assert_eq!(opts.sample_rate, 48_000);
    assert_eq!(opts.block_size, 64);
    assert_eq!(opts.num_blocks, 4);
    assert!(!opts.strict_fir_types);
}

#[test]
fn parse_interp_trace_batch_accepts_strict_fir_types_flag() {
    let cli = parse_xtask(["interp-trace-check", "--strict-fir-types"]).unwrap();
    let XtaskCommand::InterpTraceCheck(args) = cli.command else {
        unreachable!("requested interp-trace-check")
    };
    let opts = InterpTraceBatchOptions::from(args);
    assert!(opts.strict_fir_types);
}

#[test]
fn corpus_runtime_diff_defaults_to_three_scenarios_and_accepts_bare_cases() {
    let cli = parse_xtask([
        "corpus-runtime-diff",
        "--case",
        "rep_01_passthrough.dsp",
        "--abs-tol",
        "0.000002",
    ])
    .unwrap();
    let XtaskCommand::CorpusRuntimeDiff(args) = cli.command else {
        unreachable!("requested corpus-runtime-diff")
    };
    let options = CorpusRuntimeDiffOptions::from(args);
    assert_eq!(
        options.scenarios,
        vec![
            TraceScenario::Impulse,
            TraceScenario::Ramp,
            TraceScenario::Sine
        ]
    );
    assert_eq!(options.tolerances.abs_tol, 2.0e-6);
    let cases = resolve_corpus_runtime_cases(&options.cases).unwrap();
    assert_eq!(cases.len(), 1);
    assert!(cases[0].ends_with("tests/corpus/rep_01_passthrough.dsp"));
}

#[test]
fn corpus_runtime_diff_rejects_negative_or_non_finite_tolerances() {
    for value in ["-1", "NaN", "inf"] {
        let error = parse_xtask(["corpus-runtime-diff", "--abs-tol", value]).unwrap_err();
        assert!(error.to_string().contains(value));
    }
}

#[test]
fn corpus_runtime_expectations_are_strict_and_strip_dsp_suffixes() {
    let entries = parse_corpus_runtime_expectations(
        "# known\nmismatch | rep_18_stream_wrappers.dsp | DIFF-GAP-001\n\
         oracle | rep_77_foreign_variable | unsupported by C++ interp\n",
    )
    .unwrap();
    assert_eq!(
        entries["rep_18_stream_wrappers"].kind,
        CorpusRuntimeExpectationKind::Mismatch
    );
    assert_eq!(
        entries["rep_77_foreign_variable"].kind,
        CorpusRuntimeExpectationKind::Oracle
    );

    for invalid in [
        "unknown | case | reason",
        "mismatch | case | free-form reason",
        "mismatch | case",
        "mismatch | case | one\noracle | case.dsp | two",
    ] {
        assert!(parse_corpus_runtime_expectations(invalid).is_err());
    }
}

#[test]
fn fir_type_diagnostic_code_filter_matches_expected_groups() {
    assert!(is_fir_type_diagnostic_code("FIR-B03"));
    assert!(is_fir_type_diagnostic_code("FIR-U02"));
    assert!(is_fir_type_diagnostic_code("FIR-C01"));
    assert!(is_fir_type_diagnostic_code("FIR-FC03"));
    assert!(is_fir_type_diagnostic_code("FIR-T02"));
    assert!(is_fir_type_diagnostic_code("FIR-MA04"));
    assert!(is_fir_type_diagnostic_code("FIR-L03"));
    assert!(is_fir_type_diagnostic_code("FIR-SW01"));
    assert!(!is_fir_type_diagnostic_code("FIR-M07"));
    assert!(!is_fir_type_diagnostic_code("FIR-SC01"));
}

#[test]
fn runtime_trace_scenario_mapping_for_typed_primitives() {
    let scenarios = trace_scenarios_for_runtime_case(Path::new(
        "tests/runtime_corpus/trace_31_extended_primitives_typed.dsp",
    ))
    .unwrap();
    assert_eq!(scenarios, vec![TraceScenario::Zeros]);
}

#[test]
fn runtime_trace_scenario_mapping_for_int_plus_one() {
    let scenarios = trace_scenarios_for_runtime_case(Path::new(
        "tests/runtime_corpus/trace_40_int_plus_one.dsp",
    ))
    .unwrap();
    assert_eq!(scenarios, vec![TraceScenario::Ramp]);
}

#[test]
fn runtime_trace_snapshot_path_uses_case_and_scenario() {
    let path = runtime_trace_snapshot_path("trace_01_passthrough", TraceScenario::Impulse);
    let expected = runtime_trace_snapshot_root()
        .join("trace_01_passthrough")
        .join("impulse.json");
    assert_eq!(path, expected);
}

#[test]
fn generate_impulse_inputs_sets_first_sample_only() {
    let inputs = generate_trace_inputs(TraceScenario::Impulse, 2, 5, 48_000);
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0], vec![1.0, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(inputs[1], vec![1.0, 0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn render_runtime_trace_json_contains_expected_keys() {
    let trace = RuntimeTrace {
        dsp_path: "tests/corpus/example.dsp".into(),
        lane: "fast-lane".into(),
        scenario: "zeros".into(),
        sample_rate: 48_000,
        block_size: 64,
        num_blocks: 1,
        num_inputs: 1,
        num_outputs: 1,
        outputs: vec![vec![0.0, 1.0]],
    };
    let json = render_runtime_trace_json(&trace);
    assert!(json.contains("\"backend\": \"interp\""));
    assert!(json.contains("\"signal_fir_lane\": \"fast-lane\""));
    assert!(json.contains("\"scenario\""));
    assert!(json.contains("\"outputs\""));
}

#[test]
fn parse_runtime_trace_json_roundtrip() {
    let trace = RuntimeTrace {
        dsp_path: "tests/runtime_corpus/trace_01_passthrough.dsp".into(),
        lane: "fast-lane".into(),
        scenario: "impulse".into(),
        sample_rate: 48_000,
        block_size: 64,
        num_blocks: 1,
        num_inputs: 1,
        num_outputs: 1,
        outputs: vec![vec![1.0, 0.0]],
    };
    let parsed = parse_runtime_trace_json(&render_runtime_trace_json(&trace)).unwrap();
    assert_eq!(parsed, trace);
}

#[test]
fn compare_runtime_traces_tolerates_small_float_delta() {
    let a = RuntimeTrace {
        dsp_path: "x".into(),
        lane: "normalized".into(),
        scenario: "zeros".into(),
        sample_rate: 48_000,
        block_size: 64,
        num_blocks: 1,
        num_inputs: 0,
        num_outputs: 1,
        outputs: vec![vec![1.0]],
    };
    let mut b = a.clone();
    b.outputs[0][0] = 1.0 + 1.0e-7;
    assert!(compare_runtime_traces(&a, &b, TraceCompareTolerances::default()).is_ok());
}

#[test]
fn compare_runtime_traces_reports_large_float_delta() {
    let a = RuntimeTrace {
        dsp_path: "x".into(),
        lane: "normalized".into(),
        scenario: "zeros".into(),
        sample_rate: 48_000,
        block_size: 64,
        num_blocks: 1,
        num_inputs: 0,
        num_outputs: 1,
        outputs: vec![vec![1.0]],
    };
    let mut b = a.clone();
    b.outputs[0][0] = 1.1;
    let mismatch = compare_runtime_traces(&a, &b, TraceCompareTolerances::default()).unwrap_err();
    assert_eq!(mismatch.field, "outputs");
    assert_eq!(mismatch.channel, Some(0));
    assert_eq!(mismatch.sample, Some(0));
}

#[test]
fn cross_compiler_trace_comparison_ignores_only_the_lane() {
    let cpp = RuntimeTrace {
        dsp_path: "tests/corpus/x.dsp".into(),
        lane: "cpp-fbc".into(),
        scenario: "impulse".into(),
        sample_rate: 48_000,
        block_size: 64,
        num_blocks: 1,
        num_inputs: 1,
        num_outputs: 1,
        outputs: vec![vec![1.0, 0.0]],
    };
    let mut rust = cpp.clone();
    rust.lane = "fast-lane".into();
    assert!(compare_runtime_traces(&cpp, &rust, TraceCompareTolerances::default()).is_err());
    assert!(
        compare_cross_compiler_runtime_traces(&cpp, &rust, TraceCompareTolerances::default())
            .is_ok()
    );
    rust.num_outputs = 2;
    assert!(
        compare_cross_compiler_runtime_traces(&cpp, &rust, TraceCompareTolerances::default())
            .is_err()
    );
}

#[test]
fn interp_trace_opt_level_diff_matches_on_passthrough_case() {
    let case = workspace_root().join("tests/runtime_corpus/trace_01_passthrough.dsp");
    interp_trace_diff_opt_levels_cases(&[case], false).unwrap();
}

#[test]
fn parse_faustwasm_compiler_module_options_defaults_to_release() {
    let cli = parse_xtask(["build-faustwasm-compiler-module"]).unwrap();
    let XtaskCommand::BuildFaustwasmCompilerModule(args) = cli.command else {
        unreachable!("requested build-faustwasm-compiler-module")
    };
    let options = FaustwasmCompilerModuleOptions::from(args);
    assert!(options.release);
}

#[test]
fn parse_faustwasm_compiler_module_options_accepts_debug_flag() {
    let cli = parse_xtask(["build-faustwasm-compiler-module", "--debug"]).unwrap();
    let XtaskCommand::BuildFaustwasmCompilerModule(args) = cli.command else {
        unreachable!("requested build-faustwasm-compiler-module")
    };
    let options = FaustwasmCompilerModuleOptions::from(args);
    assert!(!options.release);
}

#[test]
fn publish_wasm_compiler_module_uses_distribution_name_and_replaces_old_output() {
    let root = std::env::temp_dir().join(format!(
        "faust-rs-xtask-wasm-publish-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let cargo_module = root.join("faust_wasm_ffi.wasm");
    let distributed_module = root.join("libfaust-rs.wasm");
    fs::write(&cargo_module, b"new module").unwrap();
    fs::write(&distributed_module, b"old module").unwrap();

    publish_wasm_compiler_module(&cargo_module, &distributed_module).unwrap();

    assert!(!cargo_module.exists());
    assert_eq!(fs::read(&distributed_module).unwrap(), b"new module");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn publish_wasm_compiler_module_accepts_an_already_published_module() {
    let root = std::env::temp_dir().join(format!(
        "faust-rs-xtask-wasm-existing-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let cargo_module = root.join("faust_wasm_ffi.wasm");
    let distributed_module = root.join("libfaust-rs.wasm");
    fs::write(&distributed_module, b"published module").unwrap();

    publish_wasm_compiler_module(&cargo_module, &distributed_module).unwrap();

    assert_eq!(fs::read(&distributed_module).unwrap(), b"published module");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn publish_libfaust_native_artifacts_uses_hyphenated_distribution_names() {
    let root = std::env::temp_dir().join(format!(
        "faust-rs-xtask-native-publish-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    let raw_static = root.join(native_static_library_name("faust_rs"));
    let raw_dynamic = root.join(native_dynamic_library_name("faust_rs"));
    fs::write(&raw_static, b"static").unwrap();
    fs::write(&raw_dynamic, b"dynamic").unwrap();

    let dynamic = publish_libfaust_native_artifacts(&root).unwrap();
    assert_eq!(
        dynamic.file_name().unwrap().to_string_lossy(),
        native_dynamic_library_name("faust-rs")
    );
    assert_eq!(
        fs::read(root.join(native_static_library_name("faust-rs"))).unwrap(),
        b"static"
    );
    assert_eq!(fs::read(dynamic).unwrap(), b"dynamic");
    assert!(!raw_static.exists());
    assert!(!raw_dynamic.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn verify_wasm_ffi_exports_accepts_expected_surface() {
    let bytes = wat::parse_str(
        r#"
            (module
              (memory (export "memory") 1)
              (func (export "faust_wasm_alloc"))
              (func (export "faust_wasm_dealloc"))
              (func (export "faust_wasm_version_ptr"))
              (func (export "faust_wasm_version_len"))
              (func (export "faust_wasm_compile_dsp"))
              (func (export "faust_wasm_result_is_ok"))
              (func (export "faust_wasm_result_wasm_ptr"))
              (func (export "faust_wasm_result_wasm_len"))
              (func (export "faust_wasm_result_json_ptr"))
              (func (export "faust_wasm_result_json_len"))
              (func (export "faust_wasm_result_compile_options_ptr"))
              (func (export "faust_wasm_result_compile_options_len"))
              (func (export "faust_wasm_result_error_ptr"))
              (func (export "faust_wasm_result_error_len"))
              (func (export "faust_wasm_result_get_error_diagnostics"))
              (func (export "faust_wasm_result_get_diagnostics"))
              (func (export "faust_wasm_result_free"))
              (func (export "faust_wasm_get_info"))
              (func (export "faust_wasm_expand_dsp"))
              (func (export "faust_wasm_generate_aux_files"))
              (func (export "faust_wasm_generate_aux_files_json"))
              (func (export "faust_wasm_text_result_is_ok"))
              (func (export "faust_wasm_text_result_ptr"))
              (func (export "faust_wasm_text_result_len"))
              (func (export "faust_wasm_text_result_diagnostics_ptr"))
              (func (export "faust_wasm_text_result_diagnostics_len"))
              (func (export "faust_wasm_text_result_free"))
            )
            "#,
    )
    .unwrap();

    verify_wasm_ffi_exports(&bytes).unwrap();
}

#[test]
fn verify_wasm_ffi_exports_rejects_missing_exports() {
    let bytes = wat::parse_str(
        r#"
            (module
              (memory (export "memory") 1)
              (func (export "faust_wasm_alloc"))
            )
            "#,
    )
    .unwrap();

    let error = verify_wasm_ffi_exports(&bytes).unwrap_err().to_string();
    assert!(error.contains("faust_wasm_compile_dsp"));
    assert!(error.contains("faust_wasm_text_result_free"));
}

// ---------------------------------------------------------------------------
// corpus-status-query (C3): option parsing, pure classification, and full
// end-to-end checks against the real C++ reference binary.
// ---------------------------------------------------------------------------

#[test]
fn corpus_status_query_options_require_case_or_all() {
    let error = parse_corpus_query(std::iter::empty::<String>())
        .unwrap_err()
        .to_string();
    assert!(error.contains("--case") && error.contains("--all"));
}

#[test]
fn corpus_status_query_options_reject_case_and_all_together() {
    let error = parse_corpus_query(["--case", "tests/corpus/fad_basic.dsp", "--all"])
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot be used with"));
}

#[test]
fn corpus_status_query_options_accept_repeated_case_and_format() {
    let options = parse_corpus_query([
        "--case",
        "tests/corpus/fad_basic.dsp",
        "--case",
        "tests/corpus/rep_01_passthrough.dsp",
        "--format",
        "human",
    ])
    .unwrap();
    assert_eq!(options.cases.len(), 2);
    assert!(!options.all);
    assert_eq!(options.format, QueryFormat::Human);
}

#[test]
fn corpus_status_query_options_reject_unknown_format() {
    let error = parse_corpus_query(["--all", "--format", "yaml"])
        .unwrap_err()
        .to_string();
    assert!(error.contains("yaml"));
}

/// The exact C++ reference wording for an unresolved `fad`/`rad` symbol,
/// confirmed against `porting/phases/phase-4-corpus-status-diff-report-en.md`
/// (e.g. the `fad_basic` row: `tests/corpus/fad_basic.dsp:1 : ERROR :
/// undefined symbol : fad`).
#[test]
fn is_expected_divergence_detects_fad_and_rad_undefined_symbol() {
    assert!(is_expected_divergence(
        "tests/corpus/fad_basic.dsp:1 : ERROR : undefined symbol : fad"
    ));
    assert!(is_expected_divergence(
        "tests/corpus/err_rad_delay_temporal_unsupported.dsp:5 : ERROR : undefined symbol : rad"
    ));
}

#[test]
fn is_expected_divergence_detects_ondemand_undefined_symbol() {
    // Found by measurement: every one of the 21 `real_divergence` cases in
    // the full 218-file corpus run was `undefined symbol : ondemand`, not a
    // genuine regression. See the doc comment on `EXPECTED_DIVERGENCE_SYMBOLS`.
    assert!(is_expected_divergence(
        "interleave.lib:90 : ERROR : undefined symbol : ondemand"
    ));
    assert!(is_expected_divergence(
        "tests/corpus/rep_18_stream_wrappers.dsp:1 : ERROR : undefined symbol : ondemand"
    ));
}

#[test]
fn is_expected_divergence_rejects_unrelated_undefined_symbols() {
    // A hypothetical symbol that merely starts with the same letters must not
    // match: the check stops at the first non-identifier character.
    assert!(!is_expected_divergence(
        "some.dsp:1 : ERROR : undefined symbol : radius"
    ));
    assert!(!is_expected_divergence(
        "some.dsp:1 : ERROR : undefined symbol : fadeout"
    ));
    assert!(!is_expected_divergence(
        "some.dsp:1 : ERROR : undefined symbol : ondemandish"
    ));
    assert!(!is_expected_divergence("some.dsp:1 : ERROR : syntax error"));
}

/// `nffunction` stops the reference parser on a syntax error, which
/// `cpp_case_status` marks with the keyword the source applies.
#[test]
fn is_expected_divergence_detects_marked_extension_syntax() {
    assert!(is_expected_divergence(
        "nf.dsp:3 : ERROR : syntax error, unexpected INT (faust-rs extension syntax : nffunction)"
    ));
    assert!(!is_expected_divergence(
        "nf.dsp:3 : ERROR : syntax error, unexpected INT (faust-rs extension syntax : nffunctionx)"
    ));
    assert_eq!(
        crate::corpus_status_query::extension_syntax_keyword(
            "op = nffunction ((float[2]) f(float), \"h.h\", \"\");"
        ),
        Some("nffunction")
    );
    assert_eq!(
        crate::corpus_status_query::extension_syntax_keyword("my_nffunction(x) = x;"),
        None
    );
    assert_eq!(
        crate::corpus_status_query::extension_syntax_keyword("// nffunction, a comment"),
        None
    );
}

#[test]
fn classify_divergence_covers_all_four_buckets() {
    assert_eq!(classify_divergence(true, true, "ok"), DivergenceClass::OkOk);
    assert_eq!(
        classify_divergence(false, false, "some other error"),
        DivergenceClass::ErrErr
    );
    assert_eq!(
        classify_divergence(false, true, "undefined symbol : fad"),
        DivergenceClass::ExpectedDivergence
    );
    assert_eq!(
        classify_divergence(false, true, "undefined symbol : somethingelse"),
        DivergenceClass::RealDivergence
    );
    // C++ ok, Rust fails: always a real (Rust) regression, never "expected",
    // even if the C++ reason string happens to mention fad/rad incidentally.
    assert_eq!(
        classify_divergence(true, false, "undefined symbol : fad"),
        DivergenceClass::RealDivergence
    );
}

/// Best-effort guard for the end-to-end tests below: they need a working C++
/// reference binary (either `FAUST_CPP_BIN` or the checked-out build tree
/// `resolve_cpp_faust_bin` falls back to). If neither resolves to something
/// runnable, the tests are skipped rather than failed, mirroring how the
/// existing `xtask` report generators depend on an external checkout without
/// a bundled fixture binary.
fn cpp_reference_binary_available() -> bool {
    let (bin, is_fallback) = resolve_cpp_faust_bin();
    if is_fallback {
        return false;
    }
    bin.exists()
}

#[test]
fn corpus_status_query_json_response_carries_staleness_metadata() {
    if !cpp_reference_binary_available() {
        eprintln!("skipping: no C++ reference binary available (set FAUST_CPP_BIN)");
        return;
    }
    let options = parse_corpus_query(["--case", "tests/corpus/fad_basic.dsp"]).unwrap();
    let response = run_corpus_status_query(&options).unwrap();

    // Round-trip through JSON: the schema must actually parse, not merely
    // serialize.
    let json = serde_json::to_string(&response).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

    assert_eq!(parsed["schema_version"], CORPUS_STATUS_QUERY_SCHEMA_VERSION);
    assert!(parsed["generated_at_unix"].as_u64().unwrap() > 0);
    assert!(parsed["corpus_file_count_seen"].as_u64().unwrap() > 0);
    assert!(!parsed["cpp_binary"]["path"].as_str().unwrap().is_empty());
    assert!(
        !parsed["cpp_binary"]["resolved_via"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    // The corpus is much larger than the one requested case: proves the
    // staleness signal (corpus size actually seen) is independent of, and
    // does not collapse into, the query scope.
    assert!(response.corpus_file_count_seen > response.cases.len());
}

#[test]
fn corpus_status_query_classifies_fad_basic_as_expected_divergence() {
    if !cpp_reference_binary_available() {
        eprintln!("skipping: no C++ reference binary available (set FAUST_CPP_BIN)");
        return;
    }
    let options = parse_corpus_query(["--case", "tests/corpus/fad_basic.dsp"]).unwrap();
    let response = run_corpus_status_query(&options).unwrap();

    assert_eq!(response.cases.len(), 1);
    let case = &response.cases[0];
    assert_eq!(case.case, "fad_basic");
    assert_eq!(case.cpp_status, "ERR");
    assert_eq!(case.rust_status, "OK");
    assert_eq!(case.classification, DivergenceClass::ExpectedDivergence);
    assert_eq!(response.counts.expected_divergence, 1);
    assert_eq!(response.counts.real_divergence, 0);
}

#[test]
fn corpus_status_query_case_list_compiles_only_requested_cases() {
    if !cpp_reference_binary_available() {
        eprintln!("skipping: no C++ reference binary available (set FAUST_CPP_BIN)");
        return;
    }
    let requested = [
        "tests/corpus/fad_basic.dsp",
        "tests/corpus/rep_01_passthrough.dsp",
        "tests/corpus/rep_05_one_pole_lowpass.dsp",
    ];
    let mut args = Vec::new();
    for case in requested {
        args.push("--case".to_string());
        args.push(case.to_string());
    }
    let options = parse_corpus_query(args).unwrap();
    let response = run_corpus_status_query(&options).unwrap();

    assert_eq!(response.query_scope, QueryScope::Cases);
    assert_eq!(response.requested_cases.len(), requested.len());
    assert_eq!(response.cases.len(), requested.len());
    assert_eq!(response.counts.total, requested.len());
    // The corpus holds far more than 3 files; a query for 3 cases must not
    // silently expand to the whole corpus.
    assert!(response.corpus_file_count_seen > requested.len());
    let names: Vec<&str> = response.cases.iter().map(|c| c.case.as_str()).collect();
    assert_eq!(
        names,
        vec!["fad_basic", "rep_01_passthrough", "rep_05_one_pole_lowpass"]
    );
}

#[test]
fn corpus_status_query_counts_are_internally_consistent() {
    if !cpp_reference_binary_available() {
        eprintln!("skipping: no C++ reference binary available (set FAUST_CPP_BIN)");
        return;
    }
    let requested = [
        "tests/corpus/fad_basic.dsp",
        "tests/corpus/rep_01_passthrough.dsp",
        "tests/corpus/rep_05_one_pole_lowpass.dsp",
        "tests/corpus/err_rad_delay_temporal_unsupported.dsp",
    ];
    let mut args = Vec::new();
    for case in requested {
        args.push("--case".to_string());
        args.push(case.to_string());
    }
    let options = parse_corpus_query(args).unwrap();
    let response = run_corpus_status_query(&options).unwrap();

    let c = &response.counts;
    assert_eq!(
        c.total,
        c.ok_ok + c.err_err + c.expected_divergence + c.real_divergence
    );
    assert_eq!(c.total, response.cases.len());

    // The staleness field must reflect what this run actually observed, not
    // a cached or hardcoded figure: recompute the corpus size independently
    // (a fresh directory listing) and require the response to agree.
    let actual_corpus_file_count = corpus_files().unwrap().len();
    assert_eq!(response.corpus_file_count_seen, actual_corpus_file_count);
}

/// The public-API baseline must be blind to code motion.
///
/// Two scans of the same crate whose items differ only by source line render
/// identical baselines; otherwise the gate fires on every commit a
/// restructuring produces and gets disabled.
#[test]
fn public_api_baseline_ignores_source_locations() {
    let at_line = |line: usize| PublicItem {
        kind: "fn".to_owned(),
        name: "lower_signal".to_owned(),
        path: PathBuf::from("crates/transform/src/lib.rs"),
        line,
    };

    assert_eq!(
        render_baseline_section("transform", vec![at_line(12)]),
        render_baseline_section("transform", vec![at_line(4210)]),
        "moving an item must not change the baseline"
    );
}

/// The baseline must still react to the surface itself changing.
///
/// This is the `pub` leak: a helper widened to `pub` so a code move compiles.
#[test]
fn public_api_baseline_detects_a_widened_item() {
    let item = |name: &str| PublicItem {
        kind: "fn".to_owned(),
        name: name.to_owned(),
        path: PathBuf::from("crates/transform/src/lib.rs"),
        line: 12,
    };

    let before = render_baseline_section("transform", vec![item("lower_signal")]);
    let after = render_baseline_section(
        "transform",
        vec![item("lower_signal"), item("leaked_helper")],
    );

    assert_ne!(before, after, "a new public item must change the baseline");
    assert!(after.contains("fn leaked_helper"));
}

/// Duplicate `(kind, name)` pairs collapse, so re-exporting an item under two
/// paths does not make the baseline churn.
#[test]
fn public_api_baseline_deduplicates_entries() {
    let item = |line: usize| PublicItem {
        kind: "fn".to_owned(),
        name: "lower_signal".to_owned(),
        path: PathBuf::from("crates/transform/src/lib.rs"),
        line,
    };

    let section = render_baseline_section("transform", vec![item(12), item(99)]);
    assert_eq!(section.matches("fn lower_signal").count(), 1);
}

/// `--check` is opt-in: the bare command still regenerates.
#[test]
fn code_graphs_check_flag_parses() {
    let cli = parse_xtask(["code-graphs", "--check"]).unwrap();
    match cli.command {
        XtaskCommand::CodeGraphs(args) => assert!(args.check),
        other => panic!("unexpected command: {other:?}"),
    }

    let cli = parse_xtask(["code-graphs"]).unwrap();
    match cli.command {
        XtaskCommand::CodeGraphs(args) => assert!(!args.check),
        other => panic!("unexpected command: {other:?}"),
    }
}

/// Methods are recorded under their implementing type.
///
/// Without qualification every constructor collapses onto the single name
/// `new` — 18 of the 31 crates already had a bare `fn new` entry — so adding a
/// constructor to a new type produced no baseline diff and `--check` stayed
/// silent. This is the blind spot P1 exposed on 2026-08-18.
#[test]
fn impl_headers_name_the_implementing_type() {
    assert_eq!(
        parse_impl_header("impl SignalFirRequest<'_> {").as_deref(),
        Some("SignalFirRequest")
    );
    assert_eq!(
        parse_impl_header("impl<'a> SignalFirRequest<'a> {").as_deref(),
        Some("SignalFirRequest")
    );
    assert_eq!(
        parse_impl_header("impl std::fmt::Display for CodegenError {").as_deref(),
        Some("CodegenError"),
        "a trait impl is looked up by its type, not its trait"
    );
    assert_eq!(parse_impl_header("    impl Nested {"), None);
    assert_eq!(parse_impl_header("pub fn new() -> Self {"), None);
}

/// Brace counting must ignore braces inside strings and line comments,
/// otherwise one format string desynchronises every `impl` after it.
#[test]
fn brace_balance_ignores_strings_and_comments() {
    assert_eq!(brace_balance("impl Foo {"), 1);
    assert_eq!(brace_balance("}"), -1);
    assert_eq!(brace_balance(r#"write!(f, "[{}] {}", a, b);"#), 0);
    assert_eq!(brace_balance("let x = 1; // a { brace in a comment"), 0);
    assert_eq!(brace_balance(r#"let s = "{";"#), 0);
}

/// A `KNOWN_OVERSIZED_FILES` entry naming a file the scan never found is a
/// typo or a stale rename — it must be flagged, not silently ignored.
#[test]
fn stale_oversized_exceptions_flags_a_path_absent_from_the_scan() {
    let known = [("crates/does/not/exist.rs", "reason")];
    let scanned: BTreeSet<String> = BTreeSet::new();
    let seen: BTreeSet<&str> = BTreeSet::new();
    let findings = stale_oversized_exceptions(&known, &scanned, &seen, 2000);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].contains("does not exist"));
}

/// A file that shrank below the threshold no longer needs its exception; the
/// exception must be flagged for removal instead of lingering forever.
#[test]
fn stale_oversized_exceptions_flags_a_resolved_split() {
    let known = [("crates/codegen/src/backends/cmajor/mod.rs", "reason")];
    let scanned: BTreeSet<String> = ["crates/codegen/src/backends/cmajor/mod.rs".to_owned()].into();
    let seen: BTreeSet<&str> = BTreeSet::new(); // present but not over threshold this run
    let findings = stale_oversized_exceptions(&known, &scanned, &seen, 2000);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].contains("no longer over"));
}

/// An exception that still names a real, still-oversized file is not a
/// finding: this is the ordinary steady state, not a mutation.
#[test]
fn stale_oversized_exceptions_accepts_a_live_exception() {
    let known = [("crates/codegen/src/backends/rust/mod.rs", "reason")];
    let scanned: BTreeSet<String> = ["crates/codegen/src/backends/rust/mod.rs".to_owned()].into();
    let seen: BTreeSet<&str> = ["crates/codegen/src/backends/rust/mod.rs"].into();
    assert!(stale_oversized_exceptions(&known, &scanned, &seen, 2000).is_empty());
}

/// `#![warn(missing_docs)]` compiles clean but enforces nothing, since an
/// inner attribute overrides the command-line `-D warnings` clippy and CI
/// already pass. This is the exact regression a rejecting mutation caught on
/// 2026-08-18: the check must reject `warn`, not just accept any mention of
/// `missing_docs`.
#[test]
fn missing_deny_attribute_rejects_warn_instead_of_deny() {
    let finding = missing_deny_attribute(
        "transform",
        "crates/transform/src/lib.rs",
        Some("#![warn(missing_docs)]\n"),
    );
    assert!(finding.is_some());
    assert!(finding.unwrap().contains("verbatim"));
}

/// `#![deny(missing_docs)]` verbatim passes.
#[test]
fn missing_deny_attribute_accepts_deny() {
    let finding = missing_deny_attribute(
        "transform",
        "crates/transform/src/lib.rs",
        Some("#![deny(missing_docs)]\n"),
    );
    assert!(finding.is_none());
}

/// A `DOCUMENTED_CRATES` entry whose `lib.rs` cannot be read is itself a
/// finding, not a silent pass.
#[test]
fn missing_deny_attribute_flags_an_unreadable_lib_rs() {
    let finding = missing_deny_attribute("ghost", "crates/ghost/src/lib.rs", None);
    assert!(finding.is_some());
    assert!(finding.unwrap().contains("does not exist"));
}

#[test]
fn golden_eligibility_excludes_project_local_library_fixtures() {
    let root = std::env::temp_dir().join(format!(
        "faust-rs-golden-eligibility-{}",
        std::process::id()
    ));
    fs::create_dir_all(&root).unwrap();
    let plain = root.join("plain.dsp");
    let interleave = root.join("interleave.dsp");
    let optimizers = root.join("optimizers.dsp");
    let remote = root.join("remote.dsp");
    fs::write(&plain, b"process = _;\n").unwrap();
    fs::write(
        &interleave,
        b"il = library(\"interleave.lib\");\nprocess = il.frame_clock(8);\n",
    )
    .unwrap();
    fs::write(
        &optimizers,
        b"op = library(\"optimizers.lib\");\nprocess = op.sgn;\n",
    )
    .unwrap();
    fs::write(
        &remote,
        b"import(\"https://example.org/lib.lib\");\nprocess = _;\n",
    )
    .unwrap();

    assert!(is_rust_golden_eligible(&plain));
    assert!(!is_rust_golden_eligible(&interleave));
    assert!(!is_rust_golden_eligible(&optimizers));
    assert!(!is_rust_golden_eligible(&remote));
    // A missing file is left to the golden run itself to report.
    assert!(is_rust_golden_eligible(&root.join("missing.dsp")));

    fs::remove_dir_all(&root).unwrap();
}
