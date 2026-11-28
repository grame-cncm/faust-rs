//! The normal mode: compile a `.dsp` source and emit the selected output.
//!
//! This is the per-backend emission ladder reached from a DSP file, the
//! counterpart of [`super::fixture_mode`].

use boxes::dump_box;
use codegen::backends::asc::AscOptions;
use codegen::backends::c::COptions;
use codegen::backends::cmajor::{CmajorOptions, CmajorRealType};
use codegen::backends::codebox::CodeboxOptions;
use codegen::backends::cpp::CppOptions;
use codegen::backends::cranelift::CraneliftOptions;
use codegen::backends::interp::{FbcCppOptions, InterpOptions, generate_cpp_from_fbc, read_fbc};
use codegen::backends::julia::JuliaOptions;
use codegen::backends::mojo::MojoOptions;
use codegen::backends::rust::RustOptions;
use codegen::backends::wasm::WasmOptions;
use compiler::{Compiler, FirVerifyOptions, golden_snapshot_from_file};
use fir::{checker::verify_fir_module, dump_fir};
use signals::{dump_sig_annotated, dump_sig_dag};

use super::args::{CliArgs, CliLang};
use super::runner::*;
use super::timer::CompilationTimer;

/// Runs the normal mode: compile the DSP source at `input_path` and emit
/// whatever the selected output mode asks for.
pub(crate) fn run_source_mode(
    cli: &CliArgs,
    input_path: &std::path::Path,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    mode_count: usize,
) {
    report_semantic_warnings(cli, input_path, cancel);

    if cli.dump_cpp_from_fbc {
        let text = match std::fs::read_to_string(input_path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("Cannot read .fbc file '{}': {e}", input_path.display());
                std::process::exit(1);
            }
        };
        let mut reader = std::io::BufReader::new(text.as_bytes());
        let factory = match read_fbc::<f32>(&mut reader) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("Failed to parse .fbc: {e}");
                std::process::exit(1);
            }
        };
        let opts = FbcCppOptions {
            class_name: cli.cpp_class_name.clone(),
            pragma_once: true,
            namespace: None,
        };
        match generate_cpp_from_fbc(&factory, &opts) {
            Ok(cpp) => emit_output(&cpp, cli.output.as_ref()),
            Err(e) => {
                eprintln!("Native C++ generation from FBC failed: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if cli.golden {
        if !cli.import_dir.is_empty() {
            eprintln!("--import-dir is not supported with --golden");
            std::process::exit(2);
        }
        match golden_snapshot_from_file(input_path) {
            Ok(snapshot) => {
                emit_output(&snapshot, cli.output.as_ref());
            }
            Err(err) => {
                eprintln!("Failed to create golden snapshot: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    if cli.parse {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let result = compiler.compile_file(input_path, &cli.import_dir);
        timer.phase("parse");

        match result {
            Ok(out) => {
                println!(
                    "Parsed OK: root={:?} parse_errors={} recoveries={}",
                    out.root,
                    out.errors.len(),
                    out.state.ctx.recovery_count()
                );
            }
            Err(err) => report_pipeline_failure("Parse failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_box {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let result = compiler.compile_file(input_path, &cli.import_dir);
        timer.phase("parse");

        match result {
            Ok(out) => {
                let Some(root) = out.root else {
                    eprintln!("Parse failed: no root node produced");
                    std::process::exit(1);
                };
                let rendered = format!("{}\n", dump_box(&out.state.arena, root));
                timer.phase("dump-box");
                emit_output(&rendered, cli.output.as_ref());
            }
            Err(err) => report_pipeline_failure("Parse failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.export_dsp {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        // The recorded `compile_options` are rebuilt from the parsed model
        // rather than read back from `std::env::args`. C++ records its raw
        // argv, which is why its expansions carry the input and output file
        // names; the effective options are what the declaration is for, and
        // deriving them keeps this path inside the typed CLI contract.
        let argv = expansion_option_argv(cli);
        match compiler.expand_file_to_dsp(input_path, &cli.import_dir, &argv) {
            Ok(expanded) => {
                timer.phase("export-dsp");
                emit_output(&expanded, cli.output.as_ref());
            }
            Err(err) => report_pipeline_failure("Expansion failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.svg {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        // Use eval+propagate to get the evaluated process box (post-eval form).
        let result = compiler.compile_file_to_signals(input_path, &cli.import_dir);
        timer.phase("eval");

        match result {
            Ok(out) => {
                // Derive output directory name from input stem: "<name>-svg/"
                let stem = input_path
                    .file_stem()
                    .unwrap_or(std::ffi::OsStr::new("process"))
                    .to_string_lossy();
                let dir = std::path::PathBuf::from(format!("{stem}-svg"));
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    eprintln!("SVG: cannot create output directory {}: {e}", dir.display());
                    std::process::exit(1);
                }
                timer.phase("svg-setup");

                let draw_config = draw::DrawConfig {
                    shadow_blur: cli.shadow_blur,
                    scaled_svg: cli.scaled_svg,
                    draw_route_frame: cli.draw_route_frame,
                    max_name_size: cli.max_name_size,
                    fold_threshold: cli.fold,
                    fold_complexity: cli.fold_complexity,
                    file_naming: draw::FileNaming::BoxIdentity,
                    float_size: if cli.compile.double {
                        draw::FloatSize::Double
                    } else {
                        draw::FloatSize::Single
                    },
                };
                if let Err(e) = draw::draw_schema(
                    &out.parse.state.arena,
                    out.process_box,
                    &cli.compile.process_name,
                    &dir,
                    &draw_config,
                    &out.def_names,
                ) {
                    eprintln!("SVG generation failed: {e}");
                    std::process::exit(1);
                }
                timer.phase("svg-render");
                eprintln!("SVG written to {}", dir.display());
            }
            Err(err) => report_pipeline_failure("SVG: compile failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_sig {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let result = compiler.compile_file_to_signals(input_path, &cli.import_dir);
        timer.phase("signals");

        match result {
            Ok(out) => {
                let mut rendered = format!(
                    "Signals OK: inputs={} outputs={}",
                    out.process_arity.inputs, out.process_arity.outputs
                );
                for (index, sig) in out.signals.iter().enumerate() {
                    rendered.push('\n');
                    rendered.push_str(&format!(
                        "[{index}] {}",
                        dump_sig_annotated(&out.parse.state.arena, *sig, &out.ui)
                    ));
                }
                rendered.push('\n');
                emit_output(&rendered, cli.output.as_ref());
            }
            Err(err) => report_pipeline_failure("Signal pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_sig_dag {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let result = compiler.compile_file_to_signals(input_path, &cli.import_dir);
        timer.phase("signals");

        match result {
            Ok(out) => {
                let mut rendered = format!(
                    "Signals OK: inputs={} outputs={}\n",
                    out.process_arity.inputs, out.process_arity.outputs
                );
                rendered.push_str(&dump_sig_dag(
                    &out.parse.state.arena,
                    &out.signals,
                    Some(&out.ui),
                ));
                emit_output(&rendered, cli.output.as_ref());
            }
            Err(err) => report_pipeline_failure("Signal pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_sig_dag_prepared {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let result = compiler.compile_file_to_signals(input_path, &cli.import_dir);
        timer.phase("signals");

        match result {
            Ok(out) => {
                // Same staging pipeline FIR lowering runs (promotion casts,
                // simplification, and the -ct table clamps), so the dump
                // shows what lowering actually consumes.
                let prepare =
                    transform::signal_prepare::prepare_signals_for_fir_verified_with_options(
                        &out.parse.state.arena,
                        &out.signals,
                        &out.ui,
                        &transform::signal_prepare::PrepareOptions {
                            check_table: cli.compile.check_table != 0,
                            drop_clock_annotations: false,
                            ftz: cli.compile.ftz_mode(),
                            ftz_precision: cli.compile.real_type().ftz_precision(),
                        },
                    );
                timer.phase("prepare");
                match prepare {
                    Ok(prepared) => {
                        let mut rendered = format!(
                            "Signals OK: inputs={} outputs={}\n",
                            out.process_arity.inputs, out.process_arity.outputs
                        );
                        rendered.push_str(&dump_sig_dag(
                            prepared.arena(),
                            prepared.outputs(),
                            Some(&out.ui),
                        ));
                        emit_output(&rendered, cli.output.as_ref());
                    }
                    Err(err) => {
                        eprintln!("Signal preparation failed: {err}");
                        std::process::exit(1);
                    }
                }
            }
            Err(err) => report_pipeline_failure("Signal pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_fir_verify {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = Compiler::new()
            .with_fir_verify_options(FirVerifyOptions {
                enabled: false,
                strict: false,
            })
            .with_process_name(cli.compile.process_name.clone())
            .with_real_type(cli.compile.real_type())
            .with_cancel(std::sync::Arc::clone(cancel));
        let result = compiler.compile_file_to_fir_with_lane(
            input_path,
            &cli.import_dir,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("FIR");

        match result {
            Ok(out) => {
                let rendered =
                    render_fir_verify_report(&out.store, out.module, cli.fir_verify_strict);
                let report = verify_fir_module(&out.store, out.module);
                let fatal = report.has_errors()
                    || (cli.fir_verify_strict && report.warnings().next().is_some());
                timer.phase("verify");
                emit_output(&rendered, cli.output.as_ref());
                if fatal {
                    std::process::exit(1);
                }
            }
            Err(err) => report_pipeline_failure("FIR pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.check {
        // D2: full front-end (parse → eval → propagate → type) plus FIR
        // verification, no codegen. `compiler_from_cli` wires FIR-verify
        // from `--no-fir-verify`/`--fir-verify-strict`, and the validation
        // block above rejects `--check --no-fir-verify`, so verification
        // always actually runs here -- unlike `--dump-fir-verify`, which
        // disables the built-in verify to report it manually.
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let result = compiler.compile_file_to_fir_with_lane(
            input_path,
            &cli.import_dir,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("check");

        match result {
            Ok(_) => emit_check_success(cli.error_format, cli.error_verbosity),
            Err(err) => report_pipeline_failure("Check failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_fir || matches!(cli.lang, Some(CliLang::Fir)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let result = compiler.compile_file_to_fir_with_lane(
            input_path,
            &cli.import_dir,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("FIR");

        match result {
            Ok(out) => {
                let mut rendered = dump_fir(&out.store, out.module);
                if !rendered.ends_with('\n') {
                    rendered.push('\n');
                }
                emit_output(&rendered, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(&compiler, cli, input_path, CliLang::Fir);
                }
            }
            Err(err) => report_pipeline_failure("FIR pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_interp || matches!(cli.lang, Some(CliLang::Interp)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        // Honor `-cn`/`--class-name` like every other textual backend; this
        // used to be a hardcoded default, so the flag was silently ignored.
        let options = InterpOptions {
            module_name: selected_class_name(cli).or_else(|| Some("mydsp".to_owned())),
            compile_options: Some(compile_options_full_string(
                cli,
                Some(cli_lang_name(CliLang::Interp)),
            )),
            ..InterpOptions::default()
        };
        let result = compiler.compile_file_to_interp_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("interp");

        match result {
            Ok(fbc_text) => {
                emit_output(&fbc_text, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(
                        &compiler,
                        cli,
                        input_path,
                        CliLang::Interp,
                    );
                }
            }
            Err(err) => report_pipeline_failure("Interp pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_cranelift || matches!(cli.lang, Some(CliLang::Cranelift)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let lane = selected_codegen_lane(cli).into_compiler_lane();
        // Strict: a `compute` the JIT cannot lower is an error, not a no-op
        // stub reported as a successful compilation.
        let options = CraneliftOptions {
            memory_manager_mode: selected_memory_manager_mode(cli),
            fail_on_subset_gap: true,
            ..CraneliftOptions::default()
        };
        let result = compiler.compile_file_to_cranelift_report_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            lane,
        );
        timer.phase("cranelift-codegen");

        match result {
            Ok(rendered) => {
                emit_output(&rendered, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(
                        &compiler,
                        cli,
                        input_path,
                        CliLang::Cranelift,
                    );
                }
            }
            Err(err) => report_pipeline_failure("Cranelift FIR pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if matches!(cli.lang, Some(CliLang::Llvm)) {
        // The backend is in `llvm-ffi`, an adapter `compiler` may not depend
        // on: its `faust-rs` registers it (`hooks`), this one does not.
        let Some(emit) = super::hooks::llvm_emitter() else {
            eprintln!("{}", super::hooks::LLVM_NOT_BUILT);
            std::process::exit(2);
        };
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let result = compiler.compile_file_to_fir_with_lane(
            input_path,
            &cli.import_dir,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("FIR");
        match result {
            // D5 of `porting/nffunction-jit-support-plan-2026-11-28-en.md`:
            // the command line has no host to bind an `nffunction` function,
            // so it is refused by name, as for `-lang cranelift`.
            Ok(out) if crate::execution::fir_calls_nffunction(&out.store, out.module) => {
                let error = crate::error_mapping::execution_error_to_compiler(
                    &input_path.to_string_lossy(),
                    "llvm",
                    crate::execution::ExecutionOptionsError::NFFunctionUnsupportedBackend {
                        backend: "llvm".to_owned(),
                    },
                );
                report_pipeline_failure("LLVM FIR pipeline failed", &error, cli);
            }
            Ok(out) => {
                // C++ `faust -lang llvm`: the IR text on stdout, the bitcode
                // in an `-o` file whatever its extension (`compileLLVM`).
                let textual = cli.output.is_none();
                let request = super::hooks::LlvmRequest {
                    store: &out.store,
                    module: out.module,
                    double: cli.compile.double,
                    textual,
                };
                match emit(&request) {
                    Ok(bytes) => {
                        timer.phase("llvm-codegen");
                        emit_binary_output(&bytes, cli.output.as_ref());
                        if cli.dump_json {
                            emit_cli_json_companion_for_backend(
                                &compiler,
                                cli,
                                input_path,
                                CliLang::Llvm,
                            );
                        }
                    }
                    Err(message) => {
                        eprintln!("LLVM backend failed: {message}");
                        std::process::exit(1);
                    }
                }
            }
            Err(err) => report_pipeline_failure("LLVM FIR pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if matches!(cli.lang, Some(CliLang::Asc)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        // Route through the facade helper, exactly like the Julia branch below.
        // The previous code lowered to FIR generically and called
        // `generate_asc_module` directly, which named the FIR module after the
        // source file — so `-lang asc foo.dsp` emitted `class foo` and a
        // `// name: foo` header while every other backend emitted `mydsp`.
        // Sharing one route makes CLI and facade output identical by
        // construction rather than by convention.
        let options = AscOptions {
            class_name: selected_class_name(cli).or_else(|| Some("mydsp".to_owned())),
            double_precision: cli.compile.double,
            compile_options: Some(compile_options_full_string(
                cli,
                Some(cli_lang_name(CliLang::Asc)),
            )),
            ..AscOptions::default()
        };
        let result = compiler.compile_file_to_asc_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("asc-codegen");

        match result {
            Ok(asc) => {
                emit_output(&asc, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(&compiler, cli, input_path, CliLang::Asc);
                }
            }
            Err(err) => report_pipeline_failure("AssemblyScript pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if let Some(lang @ (CliLang::Codebox | CliLang::CodeboxTest)) = cli.lang {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        // No `class_name`: a codebox file is flat and declares no class, so
        // `-cn` has nothing to name here.
        let options = CodeboxOptions {
            double_precision: cli.compile.double,
            test_labels: lang == CliLang::CodeboxTest,
            compile_options: Some(compile_options_full_string(cli, Some(cli_lang_name(lang)))),
        };
        let result = compiler.compile_file_to_codebox_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("codebox-codegen");

        match result {
            Ok(codebox) => {
                emit_output(&codebox, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(&compiler, cli, input_path, lang);
                }
            }
            Err(err) => report_pipeline_failure("Codebox pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if matches!(cli.lang, Some(CliLang::Cmajor)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let options = CmajorOptions {
            class_name: selected_class_name(cli).unwrap_or_else(|| "mydsp".to_owned()),
            real_type: if cli.compile.double {
                CmajorRealType::Float64
            } else {
                CmajorRealType::Float32
            },
            compile_options: Some(compile_options_full_string(
                cli,
                Some(cli_lang_name(CliLang::Cmajor)),
            )),
            ..CmajorOptions::default()
        };
        let result = compiler.compile_file_to_cmajor_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("cmajor-codegen");

        match result {
            Ok(cmajor) => {
                let rendered = wrap_backend_with_architecture(&cmajor, cli);
                emit_output(&rendered, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(
                        &compiler,
                        cli,
                        input_path,
                        CliLang::Cmajor,
                    );
                }
            }
            Err(err) => report_pipeline_failure("Cmajor pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if matches!(cli.lang, Some(CliLang::Julia)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let options = JuliaOptions {
            class_name: selected_class_name(cli),
            real_type: selected_julia_real_type(cli),
            compile_options: Some(compile_options_full_string(
                cli,
                Some(cli_lang_name(CliLang::Julia)),
            )),
            // Metadata transport and the embedded JSON description are filled
            // by the lowering, which is where the compilation snapshot lives.
            ..JuliaOptions::default()
        };
        let result = compiler.compile_file_to_julia_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("julia-codegen");

        match result {
            Ok(julia) => {
                let rendered = wrap_backend_with_architecture(&julia, cli);
                emit_output(&rendered, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(&compiler, cli, input_path, CliLang::Julia);
                }
            }
            Err(err) => report_pipeline_failure("Julia pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if matches!(cli.lang, Some(CliLang::Mojo)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let options = MojoOptions {
            class_name: selected_class_name(cli),
            real_type: selected_mojo_real_type(cli),
            compile_options: Some(compile_options_full_string(
                cli,
                Some(cli_lang_name(CliLang::Mojo)),
            )),
            // Metadata transport and the embedded JSON description are filled
            // by the lowering, which is where the compilation snapshot lives.
            ..MojoOptions::default()
        };
        let result = compiler.compile_file_to_mojo_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("mojo-codegen");

        match result {
            Ok(mojo) => {
                let rendered = wrap_backend_with_architecture(&mojo, cli);
                emit_output(&rendered, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(&compiler, cli, input_path, CliLang::Mojo);
                }
            }
            Err(err) => report_pipeline_failure("Mojo pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if matches!(cli.lang, Some(CliLang::Rust)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        // Through the signal lowering, as c, cpp, julia and cmajor: it fills
        // the compilation metadata (DSP name, file name, `declare` entries)
        // the banner and `metadata()` report.
        let options = RustOptions {
            class_name: selected_class_name(cli).or_else(|| Some("mydsp".to_owned())),
            faust_float_type: selected_rust_real_type(cli),
            compile_options: Some(compile_options_full_string(
                cli,
                Some(cli_lang_name(CliLang::Rust)),
            )),
            ..RustOptions::default()
        };
        let result = compiler.compile_file_to_rust_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("rust-codegen");

        match result {
            Ok(rust) => {
                emit_output(&rust, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(&compiler, cli, input_path, CliLang::Rust);
                }
            }
            Err(err) => report_pipeline_failure("Rust pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if matches!(cli.lang, Some(CliLang::Wasm)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let options = WasmOptions {
            double_precision: cli.compile.double,
            ..WasmOptions::default()
        };
        let result = compiler.compile_file_to_wasm_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("wasm-codegen");

        match result {
            Ok(wasm) => {
                // `-o x.wasm` always gets its `x.json` helper (C++
                // `createHelperFile`); `--json` adds the `<input>.json`
                // companion every backend writes (C++ `generateJSONFile`).
                emit_wasm_output(&wasm.wasm_binary, &wasm.dsp_json, cli.output.as_ref());
                if cli.dump_json {
                    emit_output(&wasm.dsp_json, Some(&json_companion_path(cli, input_path)));
                }
            }
            Err(err) => report_pipeline_failure("WASM pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if matches!(cli.lang, Some(CliLang::Wast)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let options = WasmOptions {
            double_precision: cli.compile.double,
            ..WasmOptions::default()
        };
        let result = compiler.compile_file_to_wasm_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("wast-codegen");

        match result {
            Ok(wasm) => {
                let wast = render_wast_output(&wasm.wasm_binary);
                emit_output(&wast, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(&compiler, cli, input_path, CliLang::Wast);
                }
            }
            Err(err) => report_pipeline_failure("WAST pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_cpp || matches!(cli.lang, Some(CliLang::Cpp)) || mode_count == 0 {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let options = CppOptions {
            memory_manager_mode: selected_memory_manager_mode(cli),
            class_name: selected_class_name(cli),
            super_class_name: selected_super_class_name(cli),
            compile_options: Some(compile_options_full_string(
                cli,
                Some(cli_lang_name(CliLang::Cpp)),
            )),
            ui_macros: cli.user_interface_macros,
            outline: cli.outline.then_some(fir::outline::OutlinePolicy {
                pointer_params: true,
                promote_references: true,
                ..fir::outline::OutlinePolicy::default()
            }),
            ..CppOptions::default()
        };
        let result = compiler.compile_file_to_cpp_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("cpp-codegen");

        match result {
            Ok(cpp) => {
                let rendered = wrap_backend_with_architecture(&cpp, cli);
                emit_output(&rendered, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(&compiler, cli, input_path, CliLang::Cpp);
                }
            }
            Err(err) => report_pipeline_failure("C++ pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    if cli.dump_c || matches!(cli.lang, Some(CliLang::C)) {
        let mut timer = CompilationTimer::new(
            cli.timeout,
            cli.compilation_time,
            cli.error_format,
            cli.error_verbosity,
        );
        let compiler = compiler_from_cli(cli, Some(std::sync::Arc::clone(cancel)));
        let options = COptions {
            memory_manager_mode: selected_memory_manager_mode(cli),
            class_name: selected_class_name(cli),
            compile_options: Some(compile_options_full_string(
                cli,
                Some(cli_lang_name(CliLang::C)),
            )),
            ui_macros: cli.user_interface_macros,
            ..COptions::default()
        };
        let result = compiler.compile_file_to_c_with_lane(
            input_path,
            &cli.import_dir,
            &options,
            selected_codegen_lane(cli).into_compiler_lane(),
        );
        timer.phase("c-codegen");

        match result {
            Ok(c_code) => {
                let rendered = wrap_backend_with_architecture(&c_code, cli);
                emit_output(&rendered, cli.output.as_ref());
                if cli.dump_json {
                    emit_cli_json_companion_for_backend(&compiler, cli, input_path, CliLang::C);
                }
            }
            Err(err) => report_pipeline_failure("C pipeline failed", &err, cli),
        }
        timer.total();
        return;
    }

    print_global_usage_and_exit();
}

/// Rebuilds the compilation options an expansion records, from the parsed CLI.
///
/// C++ writes its raw `argv` into `declare compile_options`, which is why an
/// expansion produced on the command line carries the input and output file
/// names it was invoked with. Those say nothing about how the program was
/// compiled. This rebuilds the options that actually shaped the compilation,
/// in the spelling the normalizer expects, so the declaration answers the
/// question it exists for and this path stays inside the typed CLI contract
/// rather than re-reading process arguments.
fn expansion_option_argv(cli: &CliArgs) -> Vec<String> {
    let mut argv: Vec<String> = Vec::new();
    // `-lang` selects a backend the expansion does not use, but recording it
    // keeps the document honest about the command line that produced it
    // rather than dropping the flag without trace.
    if let Some(lang) = cli.lang {
        argv.push("-lang".to_owned());
        argv.push(format!("{lang:?}").to_lowercase());
    }
    if cli.compile.double {
        argv.push("-double".to_owned());
    }
    if cli.compile.vec {
        argv.push("-vec".to_owned());
        argv.push("-vs".to_owned());
        argv.push(cli.compile.vs.to_string());
        argv.push("-lv".to_owned());
        argv.push(cli.compile.lv.to_string());
    }
    if cli.compile.scheduling_strategy != 0 {
        argv.push("-ss".to_owned());
        argv.push(cli.compile.scheduling_strategy.to_string());
    }
    if cli.compile.external_control {
        argv.push("-ec".to_owned());
    }
    if cli.compile.one_sample {
        argv.push("-os".to_owned());
    }
    argv.push("-mcd".to_owned());
    argv.push(cli.compile.mcd.to_string());
    if cli.compile.dlt != u32::MAX {
        argv.push("-dlt".to_owned());
        argv.push(cli.compile.dlt.to_string());
    }
    if cli.compile.bra_tape != 8192 {
        argv.push("-bra-tape".to_owned());
        argv.push(cli.compile.bra_tape.to_string());
    }
    argv
}
