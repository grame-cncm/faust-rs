//! CLI argument model and legacy Faust-style flag normalization.
//!
//! This module owns the `clap` surface for the `faust-rs` binary.  It keeps the
//! typed command-line model in one place while preserving historical Faust
//! spelling such as `-lang`, `-cn`, `-pn`, and related short options through
//! [`normalize_legacy_args`].  Operational code should consume [`CliArgs`]
//! rather than re-reading raw process arguments.

use clap::{ArgAction, ColorChoice, Parser, ValueEnum};
use compiler::SignalFirLane;
pub use compiler::diagnostics_human::{DiagnosticPathStyle, ErrorVerbosity};
pub use compiler::normalize_legacy_args;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
/// Code generation language/backend selected from the CLI.
pub enum CliLang {
    Asc,
    #[value(alias = "c99")]
    C,
    /// Scalar Cmajor processor with intrinsic event control and one-sample I/O.
    Cmajor,
    /// RNBO codebox. Emits one sample at a time with external control,
    /// whether or not `-ec`/`-os` were passed; rejects `-vec`.
    Codebox,
    /// RNBO codebox with `RB_`-prefixed parameter names.
    ///
    /// A separate `-lang` value rather than a modifier flag, matching C++
    /// Faust. The prefix is what lets `rnbo-dsp.h` recover the Faust UI from a
    /// round-tripped patch, so it is the spelling used for manual validation.
    #[value(name = "codebox-test")]
    CodeboxTest,
    #[value(alias = "cxx", alias = "c++")]
    Cpp,
    #[value(alias = "clif")]
    Cranelift,
    Fir,
    #[value(alias = "interp-fbc")]
    Interp,
    #[value(alias = "jl")]
    Julia,
    /// LLVM IR (text on stdout, bitcode with `-o`), as C++ `faust -lang
    /// llvm`. Only in the `faust-rs` built by `llvm-ffi` (`--features llvm`),
    /// which registers the backend ([`super::hooks`]).
    Llvm,
    Mojo,
    #[value(alias = "rs")]
    Rust,
    Wasm,
    #[value(alias = "wat")]
    Wast,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
/// Structured error rendering format for CLI diagnostics.
pub enum ErrorFormat {
    #[default]
    Human,
    /// Typed, versioned diagnostics JSON contract.
    Json,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
/// Signal->FIR lane selected from the CLI.
pub enum CliSignalFirLane {
    #[default]
    Fast,
}

impl CliSignalFirLane {
    /// Converts the CLI lane selection into the internal [`SignalFirLane`] used
    /// by the compiler library.
    pub fn into_compiler_lane(self) -> SignalFirLane {
        match self {
            Self::Fast => SignalFirLane::TransformFastLane,
        }
    }
}

/// Command-line arguments for the compiler binary.
///
/// Legacy mode flags are intentionally kept (`--parse`, `--dump-box`, etc.)
/// to avoid breaking existing scripts while benefiting from robust `clap`
/// parsing and help generation.
#[derive(Debug, Parser)]
#[command(name = "faust-rs", disable_version_flag = true)]
/// Parsed CLI arguments for the `compiler` binary.
pub struct CliArgs {
    /// Generate the golden snapshot output for one DSP file.
    #[arg(long, action = ArgAction::SetTrue)]
    pub golden: bool,
    /// Parse one DSP file and print parser status.
    #[arg(long, action = ArgAction::SetTrue)]
    pub parse: bool,
    /// Parse and dump box IR.
    #[arg(long = "dump-box", action = ArgAction::SetTrue)]
    pub dump_box: bool,
    /// Expand the DSP into a self-contained program with every import inlined.
    ///
    /// Spelled `-e` / `--export-dsp` as in C++ Faust. The output is Faust
    /// source, not generated code, so it is a terminal mode: combining it with
    /// a backend selection is rejected rather than silently ignoring one.
    #[arg(short = 'e', long = "export-dsp", action = ArgAction::SetTrue)]
    pub export_dsp: bool,
    /// Compile to signals and dump signal IR.
    #[arg(long = "dump-sig", action = ArgAction::SetTrue)]
    pub dump_sig: bool,
    /// Compile to signals and dump the signal IR as a numbered DAG.
    ///
    /// Same information as `--dump-sig`, printed as one binding per interior
    /// node instead of one tree per output, so shared structure appears once
    /// and node identity is readable off the text.
    /// Note: dumps the *propagated* forest, before normal-form staging —
    /// promotion casts, simplification, and the `-ct` table clamps are not
    /// yet applied; use `--dump-sig-dag-prepared` to see those.
    #[arg(long = "dump-sig-dag", action = ArgAction::SetTrue)]
    pub dump_sig_dag: bool,
    /// Like `--dump-sig-dag`, but after the signal-preparation staging
    /// pipeline (`signal_prepare` steps 2.1-2.14): symbolic recursion,
    /// promotion casts, algebraic simplification, and — under the default
    /// `-ct 1` — the table clamps inserted by the check-table pass.
    ///
    /// This is the closest textual view of what FIR lowering actually
    /// consumes.
    #[arg(long = "dump-sig-dag-prepared", action = ArgAction::SetTrue)]
    pub dump_sig_dag_prepared: bool,
    /// Compile to C++ and print generated code.
    #[arg(long = "dump-cpp", action = ArgAction::SetTrue)]
    pub dump_cpp: bool,
    /// Read interpreter `.fbc` text and emit self-contained native C++.
    #[arg(long = "dump-cpp-from-fbc", action = ArgAction::SetTrue)]
    pub dump_cpp_from_fbc: bool,
    /// Compile to C and print generated code.
    #[arg(long = "dump-c", action = ArgAction::SetTrue)]
    pub dump_c: bool,
    /// Compile to FIR and dump FIR IR.
    #[arg(long = "dump-fir", action = ArgAction::SetTrue)]
    pub dump_fir: bool,
    /// Run FIR verifier and dump the verification report (no codegen).
    #[arg(long = "dump-fir-verify", action = ArgAction::SetTrue)]
    pub dump_fir_verify: bool,
    /// Run the full front-end (parse → eval → propagate → type) plus FIR
    /// verification, with no codegen; exit 0 with no errors, 1 otherwise.
    ///
    /// Unlike `--dump-fir-verify`, this mode prints no dump text: under
    /// `--error-format json` it always emits a diagnostics payload, with an
    /// empty `diagnostics` array on success, so success and failure share one
    /// schema (part of the P0 "clean machine channel" plan, see
    /// `porting/mcp-server-analysis-and-plan-2026-07-21-en.md`).
    #[arg(long = "check", action = ArgAction::SetTrue)]
    pub check: bool,
    /// Compile to interpreter bytecode and print `.fbc` text.
    #[arg(long = "dump-interp", action = ArgAction::SetTrue)]
    pub dump_interp: bool,
    /// Compile through the experimental Cranelift backend and print a backend report.
    #[arg(long = "dump-cranelift", action = ArgAction::SetTrue)]
    pub dump_cranelift: bool,
    /// Also write the strict C++-style JSON description of the DSP, as C++
    /// `-json`: the backend output (C++ by default) is produced as usual and
    /// the JSON goes to `<input>.json` (`foo.dsp` -> `foo.dsp.json`), or to
    /// `<dir>/<name>.dsp.json` under `-O <dir>`. Only the Rust-only
    /// `--fir-fixture` mode keeps a standalone JSON emission.
    #[arg(long = "json", action = ArgAction::SetTrue)]
    pub dump_json: bool,
    /// Select backend language (Faust-style), e.g. `-lang cpp`.
    ///
    /// For the backends that also have a dedicated flag, `-lang c`,
    /// `-lang cpp`, `-lang fir`, `-lang interp` and `-lang cranelift` are
    /// equivalent to `--dump-c`, `--dump-cpp`, `--dump-fir`, `--dump-interp`
    /// and `--dump-cranelift`. The rest are reachable only through `-lang`.
    #[arg(long = "lang", value_enum, allow_hyphen_values = true)]
    pub lang: Option<CliLang>,
    /// Print version information and exit.
    #[arg(short = 'v', long = "version", action = ArgAction::SetTrue)]
    pub version: bool,
    /// Print directory containing libfaust libraries and exit.
    #[arg(long = "libdir", action = ArgAction::SetTrue)]
    pub libdir: bool,
    /// Print directory containing Faust headers and exit.
    #[arg(long = "includedir", action = ArgAction::SetTrue)]
    pub includedir: bool,
    /// Print directory containing Faust architecture files and exit.
    #[arg(long = "archdir", action = ArgAction::SetTrue)]
    pub archdir: bool,
    /// Print directory containing Faust DSP libraries and exit.
    #[arg(long = "dspdir", action = ArgAction::SetTrue)]
    pub dspdir: bool,
    /// Print architecture and DSP library search paths and exit.
    #[arg(long = "pathslist", action = ArgAction::SetTrue)]
    pub pathslist: bool,
    /// Print dedicated help for diagnostic output formats and exit.
    #[arg(long = "help-error-format", action = ArgAction::SetTrue)]
    pub help_error_format: bool,
    /// List built-in FIR fixtures available for backend debugging and exit.
    #[arg(long = "list-fir-fixtures", action = ArgAction::SetTrue)]
    pub list_fir_fixtures: bool,
    /// Use a built-in FIR fixture instead of compiling a DSP input file.
    ///
    /// This is intended for backend debugging / bring-up. Combine with
    /// `-lang fir|c|cpp|interp|cranelift` (or corresponding `--dump-*` flags).
    #[arg(long = "fir-fixture")]
    pub fir_fixture: Option<String>,
    /// Optional DSP input file (required by operational modes).
    pub input: Option<PathBuf>,
    /// Optional output file. When omitted, generated text is written to stdout.
    #[arg(short = 'o', long = "output")]
    pub output: Option<PathBuf>,
    /// Output directory (`-O <dir>`, `--output-dir <dir>`), as C++ `-O`: the
    /// `-o` file and the `--json` companion are written under it. The
    /// directory must exist; it is resolved to an absolute path before use
    /// (C++ `global::processCmdline` applies `realpath`).
    #[arg(short = 'O', long = "output-dir")]
    pub output_dir: Option<PathBuf>,
    /// Specify the DSP class name used instead of `mydsp` (`-cn <name>`,
    /// `--class-name <name>`).
    #[arg(long = "class-name")]
    pub class_name: Option<String>,
    /// Specify the DSP superclass name used instead of `dsp`
    /// (`-scn <name>`, `--super-class-name <name>`).
    #[arg(long = "super-class-name")]
    pub super_class_name: Option<String>,
    /// Add the user interface macro definitions (`#ifdef FAUST_UIMACROS`)
    /// to the C and C++ output (`-uim`, `--user-interface-macros`); the C++
    /// class is then a `struct`. Ignored by the other backends, as in C++.
    #[arg(long = "user-interface-macros", action = ArgAction::SetTrue)]
    pub user_interface_macros: bool,
    /// Rust-only, C++ output: move the large blocks of the DSP methods
    /// (typically the `ondemand` blocks of the sample loop) into methods of
    /// their own (`--outline`), so that the C++ compiler, whose optimization
    /// time grows much faster than linearly with a function's size, builds
    /// large programs in useful time. A method above 2,000 FIR statements is
    /// outlined; a program under that budget is emitted unchanged.
    #[arg(long = "outline", action = ArgAction::SetTrue)]
    pub outline: bool,
    /// Override generated C++ class name for `--dump-cpp-from-fbc`.
    ///
    /// This applies only to `.fbc` -> native C++ emission, distinct from DSP generation
    /// `-cn/--class-name`.
    #[arg(long = "cpp-class-name")]
    pub cpp_class_name: Option<String>,
    /// Extra import search directories, as given; `run_main` reverses them into
    /// search order, the last one first, as the C++ compiler does.
    #[arg(short = 'I', long = "import-dir")]
    pub import_dir: Vec<PathBuf>,
    /// Permit explicit HTTP(S) entry sources and imports.
    ///
    /// This runtime opt-in is effective only in builds compiled with the
    /// `network-imports` Cargo feature. Ordinary builds never link an HTTP
    /// transport and all builds keep networking disabled by default.
    #[arg(long = "allow-network-imports", action = ArgAction::SetTrue)]
    pub allow_network_imports: bool,
    /// Wrapper architecture file (`-a` compatibility).
    #[arg(short = 'a', long = "architecture")]
    pub architecture: Option<PathBuf>,
    /// Additional architecture search directories.
    #[arg(short = 'A', long = "architecture-dir")]
    pub architecture_dir: Vec<PathBuf>,
    /// Inline `#include <faust/...>` architecture files.
    #[arg(short = 'i', long = "inline-architecture-files", action = ArgAction::SetTrue)]
    pub inline_architecture_files: bool,
    /// Diagnostic output format.
    #[arg(long = "error-format", value_enum, default_value_t = ErrorFormat::Human)]
    pub error_format: ErrorFormat,
    /// Diagnostic verbosity level.
    #[arg(
        long = "error-verbosity",
        value_enum,
        default_value_t = ErrorVerbosity::Standard
    )]
    pub error_verbosity: ErrorVerbosity,
    /// How source paths are spelled in human diagnostics.
    #[arg(
        long = "diagnostic-paths",
        value_enum,
        default_value_t = DiagnosticPathStyle::Absolute
    )]
    pub diagnostic_paths: DiagnosticPathStyle,
    /// When human diagnostics use color. `auto` follows `NO_COLOR`,
    /// `CLICOLOR`, `CLICOLOR_FORCE` and whether stderr is a terminal.
    #[arg(long = "color", value_enum, default_value_t = ColorChoice::Auto)]
    pub color: ColorChoice,
    /// Signal->FIR compilation lane.
    #[arg(long = "signal-fir-lane", value_enum)]
    pub signal_fir_lane: Option<CliSignalFirLane>,
    /// Disable FIR verification before codegen / FIR dump.
    #[arg(long = "no-fir-verify", action = ArgAction::SetTrue)]
    pub no_fir_verify: bool,
    /// Treat FIR verifier warnings as fatal.
    #[arg(long = "fir-verify-strict", action = ArgAction::SetTrue)]
    pub fir_verify_strict: bool,
    /// Report non-blocking semantic warnings, such as a math operation whose
    /// operand may leave its domain at run time.
    ///
    /// Covers the class the reference compiler reports under `-wall` / `-me`.
    /// Off by default: these warnings describe values that only exist at run
    /// time, so they are advisory and would otherwise be noise on programs that
    /// clamp their operands in ways interval inference cannot see. Warnings go
    /// to stderr in the selected `--error-format` and never change the exit
    /// status.
    #[arg(long = "warn", action = ArgAction::SetTrue)]
    pub warn: bool,
    /// The options that choose the program or shape its code, shared with
    /// `faustprobe`, the impulse runners and the C API `argv`.
    #[command(flatten)]
    pub compile: compiler::CompileOptionArgs,
    /// Display compilation phases timing information (`-time`).
    #[arg(long = "compilation-time", action = ArgAction::SetTrue)]
    pub compilation_time: bool,
    /// Maximum compilation time in seconds (default: 120; 0 disables it).
    #[arg(long = "timeout", default_value_t = 120)]
    pub timeout: u64,
    /// Generate SVG block-diagram files in `<name>-svg/` (`-svg`).
    #[arg(long = "svg", action = ArgAction::SetTrue)]
    pub svg: bool,
    /// SVG: add Gaussian drop-shadow to boxes (`-blur`).
    #[arg(long = "shadow-blur", action = ArgAction::SetTrue)]
    pub shadow_blur: bool,
    /// SVG: emit a viewBox-only (responsive) header instead of fixed mm size (`-sc`).
    #[arg(long = "scaled-svg", action = ArgAction::SetTrue)]
    pub scaled_svg: bool,
    /// SVG: draw a visible frame around route boxes (`-drf`).
    #[arg(long = "draw-route-frame", action = ArgAction::SetTrue)]
    pub draw_route_frame: bool,
    /// SVG: maximum label length before truncation (default 40) (`-mns N`).
    #[arg(long = "max-name-size", default_value_t = 40)]
    pub max_name_size: usize,
    /// SVG: fold diagrams with complexity above N into separate files (0 = off, default 25) (`-f N`).
    #[arg(long = "fold", default_value_t = 25)]
    pub fold: usize,
    /// SVG: minimum per-expression complexity to trigger folding (default 2) (`-fc N`).
    #[arg(long = "fold-complexity", default_value_t = 2)]
    pub fold_complexity: usize,
}

/// Returns [`CliArgs`] as `clap` would parse an empty command line.
///
/// This is the one place that knows "what a flag defaults to": rather than
/// re-typing a `default_value_t` as a literal everywhere it needs comparing
/// against (e.g. deciding whether `-mcd` differs from its default in
/// [`super::runner::compile_options_full_string`]), callers get the real
/// value clap resolved from the `#[arg(...)]` attribute itself. A plain
/// `#[derive(Default)]` on `CliArgs` looks like it would do the same thing
/// but does not — it fills every field with its type's `Default::default()`
/// (`0` for `mcd`, not `16`), silently ignoring `default_value_t`. Re-parsing
/// is the only way to get clap's actual answer without a second copy of
/// every default.
///
/// # Panics
/// Never in practice: `CliArgs` has no required positional or flag argument,
/// so an empty argument list always parses.
pub fn cli_defaults() -> CliArgs {
    CliArgs::try_parse_from(["faust-rs"]).expect("CliArgs has no required argument")
}

#[cfg(test)]
mod cli_defaults_tests {
    use super::*;

    /// Pins the actual values behind `-mcd`/`-pn`/etc. so a change to their
    /// `default_value_t` in `CliArgs` is a visible, intentional diff here
    /// rather than a silent shift in what `compile_options_full_string`
    /// considers "default" (and therefore omits from the header).
    #[test]
    fn cli_defaults_matches_documented_flag_defaults() {
        // The compile options' defaults are pinned where they are declared,
        // in `compiler::CompileOptionArgs`; here only that the CLI keeps them.
        let d = cli_defaults();
        assert_eq!(d.compile, compiler::CompileOptionArgs::default());
        assert!(d.class_name.is_none());
        assert!(d.super_class_name.is_none());
    }
}
