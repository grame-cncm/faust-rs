#![forbid(unsafe_code)]

//! Top-level compiler facade crate.
//!
//! # Source provenance (C++)
//! - `compiler/libcode.cpp` (compile entry points and orchestration)
//! - `compiler/global.cpp` (session lifecycle)
//!
//! # Canonical pipeline
//! Canonical pipeline (AGENTS.md): parse → boxes → eval → propagate →
//! normalize → type/interval → transform → fir → backend.
//!
//! Every backend entry point of this crate goes through signal→FIR
//! (`transform::signal_fir`) then `fir`; only the dump modes stop earlier.
//!
//! # Facade responsibilities
//! - Provide one orchestrator type ([`Compiler`]) for source- and file-based
//!   compilation.
//! - Aggregate typed stage errors into one top-level [`CompilerError`] surface.
//! - Provide test/golden-oriented helper outputs (box dump, signal dump, FIR dump).
//! - Route backend generation, with consistent options, to every emitter:
//!   C++, C, Cmajor, Codebox (RNBO), Rust, Julia, AssemblyScript, interpreter
//!   `.fbc`, WASM, the JSON description, and the Cranelift JIT status report.
//!   Every entry point returns source text or bytes; a caller that needs to
//!   *run* JIT-compiled code must own the generated module itself and so
//!   lowers through the FIR entry points instead (see `crates/cranelift-ffi`).
//!
//! # API mapping status
//! - External facade API is `adapted`: it targets behavior compatibility with
//!   C++ compile flows while using Rust structs/results and explicit lane options.
//!
//! # Signal→FIR lane
//! - [`SignalFirLane`] has one variant, [`SignalFirLane::TransformFastLane`]
//!   (lowering owned by `crates/transform`); the `*_with_lane` entry points
//!   keep the parameter for API stability.

// Every public item carries documentation, as in `crates/transform`.
//
// This must be `deny`, not `warn`: an inner `#![warn(...)]` attribute
// overrides the command-line `-D warnings` clippy and CI already pass, so a
// plain `warn` here was invisible to every existing gate — this comment
// claimed a hard CI failure that a rejecting mutation on 2026-08-18 showed did
// not happen. `deny` makes an undocumented `pub` item fail
// `cargo build`/`check`/`clippy`/`test` directly.
#![deny(missing_docs)]

// The `faust-rs` command line refers to this crate as `compiler::`, as it did
// when it lived in the binary alone.
extern crate self as compiler;

/// The `faust-rs` command line: argument parsing, the per-backend emission
/// ladders and the launcher ([`cli::launch`]).
///
/// In the library rather than in the binary so that a second `faust-rs`,
/// linked by a crate that may depend on an adapter, can run the same command
/// line with one more backend registered ([`cli::hooks`]): `llvm-ffi`'s
/// `faust-rs` adds `-lang llvm` this way (plan
/// `porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md` §7.10,
/// decision D1). Not a stable API.
#[doc(hidden)]
#[allow(missing_docs)]
#[cfg(not(target_arch = "wasm32"))]
pub mod cli;

pub mod diagnostics_human;
pub mod diagnostics_json;
pub mod enrobage;
pub mod expand;
#[cfg(all(feature = "network-imports", not(target_arch = "wasm32")))]
pub mod remote_fetch;

mod box_preview;
mod compile_options;
mod diagnostic_enrichment;
mod emitters;
mod error_mapping;
mod eval_guidance;
mod golden;
mod import_guidance;
mod json_naming;
mod legacy_args;
mod paths;
mod service;
mod signal_lowering;
mod ui_paths;

pub mod execution;

use box_preview::*;
pub use compile_options::{CompileOptionArgs, TableInitArg, table_init_name};
use diagnostic_enrichment::*;
use error_mapping::*;
use eval_guidance::*;
pub use golden::*;
use import_guidance::*;
pub use json_naming::*;
pub use legacy_args::normalize_legacy_args;
pub use paths::*;
#[cfg(not(target_arch = "wasm32"))]
pub use signal_lowering::render_cranelift_module_report;
use signal_lowering::*;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use boxes::{BoxId, BoxMatch, dump_box, match_box};
use codegen::backends::asc::{AscOptions, CodegenError as AscCodegenError, generate_asc_module};
use codegen::backends::c::{COptions, CodegenError as CCodegenError, generate_c_module};
use codegen::backends::cmajor::{
    CmajorOptions, CodegenError as CmajorCodegenError, generate_cmajor_module,
};
use codegen::backends::codebox::{
    CodeboxOptions, CodegenError as CodeboxCodegenError, generate_codebox_module,
};
use codegen::backends::cpp::{CodegenError as CppCodegenError, CppOptions, generate_cpp_module};
#[cfg(not(target_arch = "wasm32"))]
use codegen::backends::cranelift::{
    CraneliftBackendError, CraneliftOptions, JitDspModule, StructFieldKind,
    diagnose_cranelift_compute_subset_gap, generate_cranelift_module,
};
use codegen::backends::interp::{
    CodegenError as InterpCodegenError, CodegenErrorCode as InterpCodegenErrorCode, FbcDspFactory,
    FbcReal, InterpOptions, generate_interp_module, write_fbc,
};
use codegen::backends::julia::{
    CodegenError as JuliaCodegenError, JuliaOptions, JuliaRealType, generate_julia_module,
};
use codegen::backends::mojo::{
    CodegenError as MojoCodegenError, MojoOptions, MojoRealType, generate_mojo_module,
};
use codegen::backends::rust::{
    CodegenError as RustCodegenError, RustOptions, RustRealType, generate_rust_module,
};
use codegen::backends::wasm::layout::WasmMemoryLayout;
use codegen::backends::wasm::{WasmBackendError, WasmJsonContext, WasmModule, WasmOptions};
use codegen::json::{
    JsonBuildOptions, JsonDescription, JsonMemoryDescription, JsonMetaEntry,
    build_json_description_from_fir,
};
pub use codegen::memory_layout::MemoryLayoutFlavor;
use codegen::memory_layout::{Mem0AnalysisOptions, analyze_effective_mem0};
pub use diagnostics::{
    Applicability, ContentHash, DebugContext, DetailCode, Diagnostic, DiagnosticBundle,
    DiagnosticCategory, DiagnosticCode, DiagnosticTrace, DiagnosticValue, FactKey, HumanPosition,
    IrReference, Label, LabelRole, LabelStyle, LspPosition, RelatedDiagnostic, Severity,
    SourceCoordinateError, SourceFile, SourceId, SourceKind, SourceMap, SourceMapBuilder,
    SourceRange, SourceSpan, Stage, SuggestedFix, TextEdit, TraceFrame, TraceKind,
};
use diagnostics::{
    ToDiagnostic,
    codes::{
        COMP_TABLE_INIT_SAMPLE_RATE, COMP_TYPE_FAILED, EVAL_MODULATION_NO_MATCH,
        EVAL_SLIDER_SCALE_NOT_FOLLOWED,
    },
};
use fir::{
    FirId, FirStore,
    checker::{FirVerifyReport, Severity as FirVerifySeverity, verify_fir_module},
    inliner::sweep_scaffolding_drop_roots_with_mapping,
};
use parser::VirtualSourceMap;
use parser::{
    CompilationMetadataKey, CompilationMetadataSnapshot, ParseOutput, RemoteFetchPolicy,
    RemoteSourceFetcher, SourceReaderError,
};
use propagate::{ArityCache, BoxArity, PropagateError, PropagateUiOptions};
use signals::{SigId, SigMatch, match_sig};
pub use sigtype::InferenceError;
use sigtype::TypeAnnotator;
use tlib::{NodeKind, tree_to_str};
pub use transform::schedule::SchedulingStrategy;
pub use transform::signal_fir::{
    ComputeMode, ControlRateMode, ProcessingApi, RealType, TableInitMode, VectorEffectiveMode,
    VectorFallbackReason, VectorPipelineStatus,
};
use transform::signal_fir::{SignalFirError, SignalFirErrorCode, SignalFirOptions};
pub use transform::signal_prepare::FtzMode;
use ui::UiProgram;

/// Parse + eval + propagate output package.
///
/// This is the highest-level structural output of the box/signal pipeline
/// before any FIR lowering or backend selection happens.
///
/// Since the grouped-UI rewrite, this facade boundary owns both semantic
/// products of propagation:
/// - propagated DSP signals,
/// - canonical grouped UI layout/metadata.
#[derive(Debug)]
pub struct SignalCompileOutput {
    /// Full parser output (arena + metadata + diagnostics from parse stage).
    pub parse: ParseOutput,
    /// Aggregated top-level `declare key "value";` metadata visible after the
    /// whole parse + eval file-loading session.
    pub compilation_metadata: parser::CompilationMetadataSnapshot,
    /// Additional Faust source files loaded through evaluator-side
    /// `component(...)` / `library(...)` resolution during this session.
    pub loaded_files: Vec<PathBuf>,
    /// Evaluated `process` box expression after `eval`.
    pub process_box: BoxId,
    /// Definition-list root used for occurrence-aware diagnostic ownership.
    pub definitions_root: BoxId,
    /// Selected Faust entrypoint name for binding/source traces.
    pub entrypoint_name: Box<str>,
    /// Inferred process arity (`inputs`/`outputs`) from `propagate::box_arity_typed`.
    pub process_arity: BoxArity,
    /// Final propagated output signal list.
    ///
    /// Parity note:
    /// - for ordinary Faust programs, this usually matches
    ///   `process_arity.outputs`,
    /// - for `fad(expr)`, propagation expands the signal list to
    ///   `primal outputs + tangent outputs`, so `signals.len()` may be greater
    ///   than `process_arity.outputs`.
    pub signals: Vec<SigId>,
    /// Box-to-Signal provenance accumulated during propagation.
    ///
    /// This remains source-neutral; join it with
    /// [`parser::ParserCtx::box_provenance`] when rendering a source
    /// diagnostic.
    pub signal_origins: propagate::SignalOrigins,
    /// Canonical grouped UI artifact owned after the propagation boundary.
    ///
    /// Downstream FIR lowering/backends must treat this as the source of truth
    /// for `buildUserInterface`, rather than reconstructing groups from signal
    /// leaf widgets.
    pub ui: UiProgram,
    /// Evaluated `BoxId` → source definition name.
    ///
    /// Populated by the evaluator: when a named closure is forced to a concrete
    /// box, the result `BoxId` is recorded with the definition's string name.
    /// Used by the SVG draw module to label and fold named sub-diagrams.
    pub def_names: std::collections::HashMap<boxes::BoxId, String>,
    /// Clock-domain instances allocated by `ondemand` / `upsampling` /
    /// `downsampling` wrappers during propagation (roadmap P0.2).
    ///
    /// Empty for programs without clocked wrappers. In-graph `SIGCLOCKENV`
    /// tokens index into this table.
    pub clock_domains: propagate::ClockDomainTable,
    /// Non-blocking diagnostics produced by a successful compilation.
    ///
    /// Empty unless the caller opted in through
    /// [`Compiler::with_semantic_warnings`]. Warnings never change the
    /// compilation result: a caller that ignores this field gets exactly the
    /// behavior it had before the field existed.
    pub warnings: DiagnosticBundle,
}

/// Parse + eval output package, stopping before propagation.
///
/// This is what the compiler knows about a program at the point C++
/// `libcode.cpp:1378` branches for `-e`: the process box is evaluated, its
/// arity is known, and no signal has been propagated yet.
///
/// Mapping status: `adapted`. C++ has no such value — its `-e` branch reads
/// the same information from `gGlobal` and local variables inside one long
/// function. Naming the boundary is what lets the expansion path reuse the
/// evaluation rules instead of reimplementing them.
#[derive(Debug)]
pub struct BoxCompileOutput {
    /// Compiled source name, as reported in diagnostics and metadata keys.
    ///
    /// Carried on the value because the propagation half needs the same name
    /// the evaluation half used; deriving it twice from a path is how the two
    /// halves would silently disagree for remote and canonicalized sources.
    pub source_name: String,
    /// Full parser output (arena + metadata + diagnostics from parse stage).
    pub parse: ParseOutput,
    /// Aggregated top-level `declare key "value";` metadata visible after the
    /// whole parse + eval file-loading session.
    pub compilation_metadata: parser::CompilationMetadataSnapshot,
    /// Additional Faust source files loaded through evaluator-side
    /// `component(...)` / `library(...)` resolution during this session.
    pub loaded_files: Vec<PathBuf>,
    /// Evaluated `process` box expression after `eval`.
    pub process_box: BoxId,
    /// Definition-list root used for occurrence-aware diagnostic ownership.
    pub definitions_root: BoxId,
    /// Selected Faust entrypoint name for binding/source traces.
    pub entrypoint_name: Box<str>,
    /// Inferred process arity (`inputs`/`outputs`) from `propagate::box_arity_typed`.
    pub process_arity: BoxArity,
    /// Flattened box consumed by propagation.
    ///
    /// Private continuation state: it exists so completing the pipeline does
    /// not re-flatten, and it is not the tree a serializer should print —
    /// `process_box` is.
    process_flat: propagate::FlatBoxId,
    /// Arity memo shared with propagation, kept for the same reason.
    arity_cache: ArityCache,
    /// Evaluated `BoxId` → source definition name, forwarded to the signal
    /// output package.
    def_names: std::collections::HashMap<boxes::BoxId, String>,
    /// Evaluated composition box → the source composition it came from, for
    /// the source labels of propagation errors (`EvalStats::composition_origins`).
    composition_origins: std::collections::HashMap<boxes::BoxId, Option<boxes::BoxId>>,
    /// The evaluator's non-fatal findings as diagnostics, empty unless the
    /// semantic warnings are on; merged into [`SignalCompileOutput::warnings`].
    eval_warnings: DiagnosticBundle,
}

impl BoxCompileOutput {
    /// Returns the source name this program was compiled under.
    #[must_use]
    pub fn source_name(&self) -> &str {
        &self.source_name
    }
}

impl SignalCompileOutput {
    /// Returns the effective propagated output arity seen by FIR/backends.
    ///
    /// This differs from [`Self::process_arity`] for forward-mode AD:
    /// `box_arity_typed(...)` intentionally keeps `fad(expr)` transparent at the
    /// box level, while propagation expands the concrete signal forest.
    #[must_use]
    pub fn propagated_output_count(&self) -> usize {
        self.signals.len()
    }
}

/// Parse + eval + propagate + FIR lowering output package.
///
/// This bundle is used by FIR-oriented backends and verifier integration.
#[derive(Debug)]
pub struct FirCompileOutput {
    /// FIR storage arena.
    pub store: FirStore,
    /// FIR module root id.
    pub module: FirId,
    /// Signal/Box derivations remapped into the canonical FIR store.
    pub origins: transform::signal_fir::FirOrigins,
    /// Checked signal-level vector activation or named fallback status.
    pub vector_pipeline_status: VectorPipelineStatus,
    /// Effective scalar or checked-vector compute shape in the returned FIR.
    pub vector_effective_mode: VectorEffectiveMode,
    /// Complete first-failure diagnostic when vector selection fell back.
    pub vector_pipeline_detail: Option<String>,
    /// Widgets of the interface the module shows, for the C/C++ `-uim`
    /// macros.
    pub ui_macros: Vec<transform::signal_fir::UiMacroWidget>,
    /// The program's global `declare`s, in the JSON `meta` order: FIR
    /// `metadata` does not carry them, and a JIT's `metadata()` replay and
    /// factory JSON need them.
    pub top_level_meta: Vec<codegen::json::JsonMetaEntry>,
}

/// Request payload for the artifact-centric WASM compile service used by the
/// `faustwasm` Rust integration.
///
/// # Role
/// This request intentionally avoids the historical C++ `cfactory` model.
/// Callers provide one self-contained compilation request and receive one owned
/// [`WasmArtifactBundle`] back. JS/host-side caches can then own the resulting
/// `{ wasm, json }` pair directly.
///
/// # Mapping status
/// `adapted` relative to the C++ `createDSPFactory(...)` entry point:
/// - preserved semantics: DSP name/source, WASM backend options, and
///   signal->FIR lane selection;
/// - intentionally omitted: factory pointer lifetime and explicit deletion.
#[derive(Debug, Clone)]
pub struct WasmArtifactRequest {
    /// Logical source name reported in diagnostics and JSON provenance.
    pub source_name: String,
    /// Faust DSP source text to compile.
    pub source: String,
    /// Extra import search directories, mirroring CLI/FFI `-I`.
    pub import_dirs: Vec<PathBuf>,
    /// Optional in-memory source bundle used to resolve `import("...")` and
    /// evaluator-side `library(...)` / `component(...)` without a host
    /// filesystem dependency.
    pub virtual_sources: VirtualSourceMap,
    /// WASM backend configuration (`-double`, memory model, etc.).
    pub wasm_options: WasmOptions,
    /// Signal->FIR lowering lane used before WASM code generation.
    pub lane: SignalFirLane,
}

impl WasmArtifactRequest {
    /// Builds a source-backed request with default import search paths, default
    /// WASM options, and the production JSON/WASM lowering lane.
    ///
    /// Mapping status: `adapted`.
    /// The artifact-oriented faustwasm service needs the full FIR module shape
    /// (`metadata`, `buildUserInterface`, lifecycle methods), so its default
    /// lane follows the transform fast lane rather than the temporary legacy
    /// summary bridge.
    #[must_use]
    pub fn new(source_name: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            source_name: source_name.into(),
            source: source.into(),
            import_dirs: Vec::new(),
            virtual_sources: VirtualSourceMap::default(),
            wasm_options: WasmOptions::default(),
            lane: SignalFirLane::TransformFastLane,
        }
    }
}

/// Owned `{ wasm, json }` bundle returned by the Rust-side WASM compile service.
///
/// This is the first Phase 1 artifact contract from
/// `porting/faustwasm-dual-mode-rust-interface-plan-2026-03-26-en.md`.
/// The bundle is designed to be consumed directly by a future JS/WASM binding
/// layer or by Rust-native tests without any factory-pointer semantics.
///
/// # ABI contract
/// - [`Self::wasm_bytes`] and [`Self::dsp_json`] are a matched pair and must be
///   consumed together.
/// - [`Self::compile_options`] mirrors the JSON `compile_options` field so a
///   binding layer does not need to re-parse the JSON merely to discover the
///   emitted float/backend mode.
///
/// # Mapping status
/// `adapted` relative to the C++ `FaustWasm { data, json, ... }` result:
/// - preserved semantics: owned WASM bytes plus companion JSON;
/// - adapted: compile provenance is exposed as a dedicated field in addition to
///   the JSON payload;
/// - adapted: opted-in warnings are retained beside the successful artifacts;
/// - deferred: auxiliary files until the corresponding Rust service is ported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmArtifactBundle {
    /// Binary WebAssembly module bytes.
    pub wasm_bytes: Vec<u8>,
    /// Companion Faust JSON description for the same module.
    pub dsp_json: String,
    /// High-level compilation provenance mirrored from the JSON payload.
    pub compile_options: String,
    /// Non-blocking diagnostics retained from a successful compilation.
    ///
    /// This is empty unless the compiler was configured with
    /// [`Compiler::with_semantic_warnings`]. Its presence never changes
    /// success/failure semantics.
    pub warnings: DiagnosticBundle,
}

/// One auxiliary file produced by [`Compiler::generate_aux_files`].
///
/// Mapping status: `adapted` — the C++ API writes the files to disk, while
/// this surface returns them in memory so wasm32 hosts without a writable
/// filesystem can consume them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuxFileArtifact {
    /// Logical relative output path.
    pub path: String,
    /// Raw file contents. Text files use UTF-8 bytes.
    pub content: Vec<u8>,
    /// Whether the payload should be interpreted as binary.
    pub binary: bool,
}

impl AuxFileArtifact {
    /// One generated text file, named `<stem>.<extension>`.
    fn text(stem: &str, extension: &str, content: String) -> Self {
        Self {
            path: format!("{stem}.{extension}"),
            content: content.into_bytes(),
            binary: false,
        }
    }

    /// One generated binary file, named `<stem>.<extension>`.
    fn binary(stem: &str, extension: &str, content: Vec<u8>) -> Self {
        Self {
            path: format!("{stem}.{extension}"),
            content,
            binary: true,
        }
    }
}

/// Request payload for [`Compiler::expand_dsp`].
///
/// Mapping status: `adapted` — see [`crate::expand`] for the values that
/// legitimately differ from a C++ expansion of the same program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandDspRequest {
    /// Logical source name reported in diagnostics.
    pub source_name: String,
    /// Faust DSP source text to expand.
    pub source: String,
    /// Raw Faust-CLI-style argument string; only `-I <dir>` is read here.
    pub args: String,
}

/// Request payload for [`Compiler::generate_aux_files`].
///
/// Mapping status: `adapted`.
#[derive(Debug, Clone, Default)]
pub struct GenerateAuxFilesRequest {
    /// Logical source name reported in diagnostics.
    pub source_name: String,
    /// Faust DSP source text used to generate the outputs.
    pub source: String,
    /// Raw Faust-CLI-style argument string selecting the outputs and the
    /// compilation options; see [`Compiler::generate_aux_files`] for the
    /// flags that are read.
    pub args: String,
    /// Optional in-memory library sources (e.g. embedded standard library
    /// bundle from the `wasm-ffi` build).  When non-empty these take
    /// precedence over filesystem resolution so `import("stdfaust.lib")`
    /// works without a writable host filesystem.
    pub virtual_sources: VirtualSourceMap,
}

/// Structured error returned by the helper-service methods of this facade
/// ([`Compiler::get_faustwasm_info`], [`Compiler::expand_dsp`],
/// [`Compiler::generate_aux_files`]).
///
/// These methods carry a service-shaped error instead of [`CompilerError`]
/// because their callers are host bindings (the `wasm-ffi` exports, and
/// through them `faustwasm`) that propagate a code plus a message rather
/// than a typed stage error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaustwasmServiceError {
    /// Stable machine-readable reason code.
    pub code: FaustwasmServiceErrorCode,
    /// User-facing explanation intended for JS-side propagation.
    pub message: String,
    /// Typed compiler diagnostics, retained when the failure came from a
    /// [`CompilerError`] (the common case: the DSP failed to compile).
    ///
    /// `None` for transport/argument failures, which have no compiler
    /// diagnostic to carry. Host bindings render this through the
    /// diagnostics-v2 JSON channel instead of re-parsing `message`.
    pub diagnostics: Option<DiagnosticBundle>,
}

/// The complete diagnostics-v2 report of `bundle`, as a native FFI surface
/// returns it (`getC...ErrorDiagnostics`).
fn ffi_diagnostics_report(bundle: &DiagnosticBundle, backend: &str) -> String {
    diagnostics_json::render_complete_diagnostics_v2_json(
        bundle,
        diagnostics_json::DiagnosticsCompilerMetadata::default(),
        diagnostics_json::DiagnosticsRequestMetadata {
            mode: Some("ffi".to_owned()),
            backend: Some(backend.to_owned()),
            normalized_options: Vec::new(),
        },
        diagnostics_json::SourceTextPolicy::AllMemorySources,
    )
}

/// Stable error codes for the helper-service surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaustwasmServiceErrorCode {
    /// The request could not be fulfilled: either the DSP failed to compile
    /// (the common case — the message carries the rendered diagnostic), or
    /// the requested operation is recognized but not implemented yet.
    Unsupported,
    /// The caller passed an unknown query key.
    InvalidArgument,
}

impl FaustwasmServiceError {
    /// The retained compiler diagnostics rendered for a terminal, empty when
    /// the failure carries none. See [`CompilerError::rendered_diagnostics`].
    #[must_use]
    pub fn rendered_diagnostics(&self) -> String {
        self.diagnostics
            .as_ref()
            .map_or_else(String::new, |bundle| {
                diagnostics_human::format_bundle(
                    bundle,
                    diagnostics_human::HumanRenderOptions::default(),
                )
            })
    }

    /// The retained compiler diagnostics as the complete diagnostics-v2 JSON
    /// report, `None` when the failure carries none. See
    /// [`CompilerError::diagnostics_report_json`].
    #[must_use]
    pub fn diagnostics_report_json(&self, backend: &str) -> Option<String> {
        self.diagnostics
            .as_ref()
            .map(|bundle| ffi_diagnostics_report(bundle, backend))
    }

    /// Builds an error tagged [`FaustwasmServiceErrorCode::Unsupported`].
    ///
    /// Takes any [`Display`](std::fmt::Display) value so a fallible stage can
    /// be mapped without a closure: `.map_err(FaustwasmServiceError::unsupported)?`.
    /// Use it for failures that carry no typed compiler diagnostics (backend
    /// codegen errors, `draw` errors); [`CompilerError`] sources go through
    /// [`FaustwasmServiceError::compile_failure`] instead so the typed
    /// [`DiagnosticBundle`] survives to the host bindings.
    fn unsupported(message: impl std::fmt::Display) -> Self {
        Self {
            code: FaustwasmServiceErrorCode::Unsupported,
            message: message.to_string(),
            diagnostics: None,
        }
    }

    /// Builds an error tagged [`FaustwasmServiceErrorCode::InvalidArgument`] for
    /// an unknown query key.
    fn invalid_argument(message: impl std::fmt::Display) -> Self {
        Self {
            code: FaustwasmServiceErrorCode::InvalidArgument,
            message: message.to_string(),
            diagnostics: None,
        }
    }

    /// Builds an [`FaustwasmServiceErrorCode::Unsupported`] error that keeps
    /// the typed compiler diagnostics alongside the rendered message.
    ///
    /// Use this — not [`FaustwasmServiceError::unsupported`] — wherever the
    /// source error is a [`CompilerError`], so host bindings can serve the
    /// complete diagnostics-v2 report instead of one flattened string.
    fn compile_failure(error: CompilerError) -> Self {
        Self {
            code: FaustwasmServiceErrorCode::Unsupported,
            message: error.to_string(),
            diagnostics: Some(error.diagnostic_bundle().clone()),
        }
    }
}

impl std::fmt::Display for FaustwasmServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FaustwasmServiceError {}

/// FIR verifier configuration used at the compiler facade / CLI integration layer.
///
/// The facade keeps verifier policy explicit because different workflows need
/// different failure semantics: local exploration may allow warnings, while CI
/// or strict lane validation should fail on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FirVerifyOptions {
    /// Run FIR verifier after FIR generation and before backend codegen.
    pub enabled: bool,
    /// Treat warnings as fatal in addition to errors.
    pub strict: bool,
}

/// Main façade orchestrating the current production compilation pipeline.
///
/// Current canonical flow:
/// `parse -> eval -> propagate -> (optional signal->FIR lowering) -> codegen`.
#[derive(Clone)]
pub struct Compiler {
    fir_verify: FirVerifyOptions,
    /// Whether a successful compilation reports non-blocking semantic
    /// observations such as potential out-of-domain math.
    semantic_warnings: bool,
    /// Optional, session-scoped capability for explicit HTTP(S) sources.
    remote_fetcher: Option<Arc<dyn RemoteSourceFetcher>>,
    /// Resource limits passed unchanged to the injected transport.
    remote_fetch_policy: RemoteFetchPolicy,
    entrypoint_name: Box<str>,
    /// Floating-point precision used for internal DSP computation in the
    /// transform fast lane. `Float32` (single precision) is the default;
    /// set to `Float64` to activate double-precision mode (`--double`).
    ///
    /// This controls the internal FIR real type only. Backend interface types
    /// such as C/C++ `FAUSTFLOAT` remain architecture-controlled.
    real_type: RealType,
    /// Maximum delay (inclusive) for which the shift/copy strategy is used.
    /// Mirrors Faust `-mcd N`. Default: 16.
    max_copy_delay: u32,
    /// Delay above which the if-based wrapping strategy is used.
    /// Mirrors Faust `-dlt N`. Default: `u32::MAX` (disabled).
    delay_line_threshold: u32,
    /// Samples one `BlockReverseAD` tape holds, the largest compute block
    /// over which `rad` gradients are exact (`-bra-tape N`). Default: 8192.
    bra_tape_block_size: usize,
    /// How generated-table content is produced (`--table-init`).
    table_init_mode: TableInitMode,
    /// Explicit host sample rate used when `--table-init const` folds a
    /// generator that reads `ma.SR`.
    table_init_sample_rate: Option<i32>,
    /// Signal-level table access protection (`-ct`, default on). Mirrors the
    /// reference compiler's `gGlobal->gCheckTable`: unprovable table indexes
    /// are clamped at the signal level; off emits raw accesses (`-ct 0`).
    check_table: bool,
    /// Flush-to-zero wrapping of the real recursive definitions (`-ftz`,
    /// default off). Mirrors the reference compiler's `gGlobal->gFTZMode`.
    ftz: FtzMode,
    /// Codegen strategy for `compute()`: scalar (default) or vector mode
    /// (`-vec`/`-vs`/`-lv`).
    ///
    /// `Vector` runs the checked vector pipeline, which either certifies the
    /// chunked-loop module or fails closed to scalar lowering; the outcome is
    /// reported per compilation through [`FirCompileOutput`]'s
    /// [`VectorPipelineStatus`] / [`VectorEffectiveMode`], so a caller never
    /// has to guess which shape was emitted.
    compute_mode: ComputeMode,
    /// Signal/loop dependency scheduling policy (`-ss` /
    /// `--scheduling-strategy`), threaded through to [`SignalFirOptions`] and
    /// applied to the lowered dependency graph — the four documented values
    /// generally emit different (equivalent) statement orders.
    ///
    /// Independent of [`ComputeMode`]; defaults to
    /// [`SchedulingStrategy::DepthFirst`] in scalar and vector modes alike.
    scheduling_strategy: SchedulingStrategy,
    /// Control-rate evaluation scheduling (`-ec` / `--external-control`):
    /// [`ControlRateMode::External`] emits a separate `control` entry point.
    /// The default reproduces the classic inline-per-block contract.
    control_rate_mode: ControlRateMode,
    /// Public processing-API shape (`-os` / `--one-sample`):
    /// [`ProcessingApi::OneSample`] emits a `frame` entry point and keeps the
    /// canonical block `compute` empty. Scalar mode only, and subject to
    /// per-backend capability validation. The default reproduces the classic
    /// block contract.
    processing_api: ProcessingApi,
    /// Optional cooperative cancellation flag.
    ///
    /// When set, the evaluator checks this flag on every recursive call and
    /// returns `EvalError::Cancelled` if it has been set to `true`. The CLI
    /// uses this with a watchdog thread for `--timeout`; libfaust hosts can
    /// set it from any thread to abort compilation without killing the process.
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Optional sink for phase timings, used by the CLI `-time` flag and by
    /// embedding layers that want Faust-style internal compilation timings.
    timing_sink: Option<TimingSink>,
}

type TimingSink = Arc<dyn Fn(&str, Duration) + Send + Sync + 'static>;

/// Selects which signal->FIR lowering route is used before backend emission.
///
/// The only remaining public route is the transform-owned fast lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignalFirLane {
    /// Lowering lane owned by `crates/transform`.
    #[default]
    TransformFastLane,
}

fn parser_float_size(real_type: RealType) -> u8 {
    match real_type {
        RealType::Float32 => 1,
        RealType::Float64 => 2,
    }
}

fn explicit_remote_path(path: &Path) -> Option<&str> {
    path.to_str()
        .filter(|value| value.starts_with("http://") || value.starts_with("https://"))
}

impl WasmArtifactBundle {
    /// Repackages a compiled [`WasmModule`] into the public artifact bundle,
    /// pairing its binary and JSON with the formatted `compile_options` string.
    fn from_wasm_module(
        module: WasmModule,
        compile_options: String,
        warnings: DiagnosticBundle,
    ) -> Self {
        Self {
            wasm_bytes: module.wasm_binary,
            dsp_json: module.dsp_json,
            compile_options,
            warnings,
        }
    }
}

impl Compiler {
    #[must_use]
    /// Creates a new top-level compiler facade instance.
    pub fn new() -> Self {
        Self {
            fir_verify: FirVerifyOptions::default(),
            entrypoint_name: "process".into(),
            real_type: RealType::default(),
            max_copy_delay: 16,
            table_init_mode: TableInitMode::default(),
            table_init_sample_rate: None,
            check_table: true,
            ftz: FtzMode::Off,
            delay_line_threshold: u32::MAX,
            bra_tape_block_size: transform::signal_fir::DEFAULT_BRA_TAPE_BLOCK_SIZE,
            compute_mode: ComputeMode::Scalar,
            scheduling_strategy: SchedulingStrategy::DepthFirst,
            control_rate_mode: ControlRateMode::InlinePerBlock,
            processing_api: ProcessingApi::Block,
            cancel: None,
            timing_sink: None,
            semantic_warnings: false,
            remote_fetcher: None,
            remote_fetch_policy: RemoteFetchPolicy::default(),
        }
    }

    /// Enables explicit HTTP(S) entry sources and imports for this compiler.
    ///
    /// # Source provenance and adaptation
    ///
    /// This replaces C++ Faust's process-global `http_fetch` configuration
    /// (`compiler/parser/sourcefetcher.hh`) with a per-compiler capability.
    /// It is intentionally more general: native, test, browser-prefetched, and
    /// policy-restricted hosts can inject different transports without global
    /// state. No network access occurs unless this method is called.
    #[must_use]
    pub fn with_remote_source_fetcher(
        mut self,
        fetcher: Arc<dyn RemoteSourceFetcher>,
        policy: RemoteFetchPolicy,
    ) -> Self {
        self.remote_fetcher = Some(fetcher);
        self.remote_fetch_policy = policy;
        self
    }

    /// Enables the built-in native HTTP(S) transport with unrestricted host
    /// selection and bounded default resource limits.
    ///
    /// Server applications should normally call
    /// [`Self::with_remote_source_fetcher`] with a restricted
    /// [`remote_fetch::RemoteUrlPolicy`] instead.
    #[cfg(all(feature = "network-imports", not(target_arch = "wasm32")))]
    #[must_use]
    pub fn with_native_network_imports(self) -> Self {
        self.with_remote_source_fetcher(
            Arc::new(remote_fetch::UreqSourceFetcher::new(Arc::new(
                remote_fetch::AllowAllRemoteUrls,
            ))),
            RemoteFetchPolicy::default(),
        )
    }

    /// Returns a compiler facade that collects non-blocking semantic warnings.
    ///
    /// Off by default, mirroring the C++ policy where the potential
    /// out-of-domain class is reported only when the caller asks for it. When
    /// enabled, warnings land in [`SignalCompileOutput::warnings`]; they never
    /// affect whether compilation succeeds.
    #[must_use]
    pub fn with_semantic_warnings(mut self, enabled: bool) -> Self {
        self.semantic_warnings = enabled;
        self
    }

    /// Returns a compiler facade configured with FIR verifier settings.
    #[must_use]
    pub fn with_fir_verify_options(mut self, fir_verify: FirVerifyOptions) -> Self {
        self.fir_verify = fir_verify;
        self
    }

    /// Returns a compiler facade configured to use a custom top-level DSP
    /// entry-point name instead of the default `process`.
    #[must_use]
    pub fn with_process_name(mut self, entrypoint_name: impl Into<Box<str>>) -> Self {
        self.entrypoint_name = entrypoint_name.into();
        self
    }

    /// Returns a compiler facade configured to use the given floating-point
    /// precision for internal DSP computation (transform fast lane only).
    ///
    /// This mirrors Faust `-double` semantics for the C/C++ backends: the
    /// generated DSP core uses `double`, while the external `FAUSTFLOAT`
    /// interface remains controlled by the architecture layer.
    #[must_use]
    pub fn with_real_type(mut self, real_type: RealType) -> Self {
        self.real_type = real_type;
        self
    }

    /// Selects how generated-table content is produced (`--table-init`).
    ///
    /// `Runtime` compiles each table generator into a sub-module filled at
    /// initialization time (the C++ reference behavior); `Const` folds it into
    /// a literal initializer list at compile time.
    #[must_use]
    pub fn with_table_init_mode(mut self, mode: TableInitMode) -> Self {
        self.table_init_mode = mode;
        self
    }

    /// Sets the sample rate used to fold `ma.SR`-dependent generated tables
    /// under `--table-init const`.
    ///
    /// The value is deliberately explicit: it is embedded in the table at
    /// compilation time and is not replaced by the host's `init` sample rate.
    #[must_use]
    pub fn with_table_init_sample_rate(mut self, sample_rate: i32) -> Self {
        self.table_init_sample_rate = Some(sample_rate);
        self
    }

    #[must_use]
    /// Sets signal-level table access protection (`-ct`; default `true`).
    ///
    /// `false` reproduces the reference compiler's `-ct 0` contract: table
    /// indexes the interval analysis cannot prove in-bounds reach the
    /// generated code unclamped.
    pub fn with_check_table(mut self, enabled: bool) -> Self {
        self.check_table = enabled;
        self
    }

    #[must_use]
    /// Sets the flush-to-zero wrapping of the real recursive definitions
    /// (`-ftz 0|1|2`; default [`FtzMode::Off`]).
    ///
    /// `-ftz 2` reads the exponent bits through a real-to-integer bitcast,
    /// which only some backends implement: [`ftz_mode_backend_error`] is the
    /// check the command line applies before compiling.
    pub fn with_ftz(mut self, mode: FtzMode) -> Self {
        self.ftz = mode;
        self
    }

    /// The flush-to-zero mode (`-ftz`) this compiler applies.
    #[must_use]
    pub fn ftz(&self) -> FtzMode {
        self.ftz
    }

    fn prepare_policy(&self) -> signal_lowering::PreparePolicy {
        signal_lowering::PreparePolicy {
            check_table: self.check_table,
            ftz: self.ftz,
        }
    }

    /// Sets the max-copy-delay threshold (`-mcd N`).
    ///
    /// Delays ≤ `n` use the shift/copy strategy (no `fIOTA`).  Default: 16.
    #[must_use]
    pub fn with_mcd(mut self, n: u32) -> Self {
        self.max_copy_delay = n;
        self
    }

    /// Sets the `BlockReverseAD` tape size (`-bra-tape N`): the largest
    /// compute block over which `rad` gradients are exact. Must be a power
    /// of two; validated when the FIR is built. Default: 8192.
    #[must_use]
    pub fn with_bra_tape(mut self, samples: usize) -> Self {
        self.bra_tape_block_size = samples;
        self
    }

    /// Sets the delay-line threshold (`-dlt N`).
    ///
    /// Delays > `n` use the if-based wrapping strategy (per-line counter,
    /// exact buffer size).  Default: `u32::MAX` (disabled).
    #[must_use]
    pub fn with_dlt(mut self, n: u32) -> Self {
        self.delay_line_threshold = n;
        self
    }

    /// Selects the `compute()` codegen strategy (`-vec` / scalar).
    ///
    /// [`ComputeMode::Vector`] restructures `compute` into an outer chunk loop
    /// (`-vs` size, `-lv` driver variant). Selection is checked, not blind: a
    /// shape the vector pipeline cannot certify falls back to scalar lowering
    /// rather than emitting unverified code, and either way the result is
    /// bit-exact against scalar output for the same program. Inspect
    /// [`FirCompileOutput::vector_effective_mode`] to see which shape was
    /// emitted.
    #[must_use]
    pub fn with_compute_mode(mut self, mode: ComputeMode) -> Self {
        self.compute_mode = mode;
        self
    }

    /// Selects the control-rate evaluation scheduling (`-ec`).
    ///
    /// [`ControlRateMode::External`] moves block-rate control work into a
    /// separate `control` entry point that the host schedules explicitly.
    /// Subject to per-backend capability validation at compile time.
    #[must_use]
    pub fn with_control_rate_mode(mut self, mode: ControlRateMode) -> Self {
        self.control_rate_mode = mode;
        self
    }

    /// Selects the public processing-API shape (`-os`).
    ///
    /// [`ProcessingApi::OneSample`] requests the flat-array `frame` entry
    /// point with an empty canonical `compute`. Rejected in vector mode and
    /// subject to per-backend capability validation at compile time.
    #[must_use]
    pub fn with_processing_api(mut self, api: ProcessingApi) -> Self {
        self.processing_api = api;
        self
    }

    /// Selects the signal/loop dependency scheduling strategy (`-ss` /
    /// `--scheduling-strategy`).
    ///
    /// Scalar lowering applies the strategy to the hierarchical signal DAG;
    /// vector lowering applies the same strategy to each completed loop-DAG
    /// epoch. Fixed reverse-AD epochs remain outside this pluggable order.
    /// Independent of [`ComputeMode`]: selecting `-vec` does not change the
    /// default or decode a second scheduling option.
    #[must_use]
    pub fn with_scheduling_strategy(mut self, strategy: SchedulingStrategy) -> Self {
        self.scheduling_strategy = strategy;
        self
    }

    /// Returns a compiler facade with a cooperative cancellation flag.
    ///
    /// The caller retains an `Arc<AtomicBool>` clone and can set it to `true`
    /// from any thread to request cancellation. The evaluator checks the flag
    /// on every recursive call and returns a `Cancelled` error.
    ///
    /// This is the library-safe alternative to `process::exit`: the CLI uses
    /// a watchdog thread for `--timeout`; libfaust hosts can set the flag on
    /// user abort without killing the process.
    #[must_use]
    pub fn with_cancel(mut self, cancel: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Returns a compiler facade that reports internal phase timings.
    #[must_use]
    pub fn with_timing_sink<F>(mut self, sink: F) -> Self
    where
        F: Fn(&str, Duration) + Send + Sync + 'static,
    {
        self.timing_sink = Some(Arc::new(sink));
        self
    }

    /// Runs `f`, reporting its wall-clock duration as phase `name` to the
    /// configured timing sink (a no-op when [`with_timing_sink`](Self::with_timing_sink)
    /// was never called). Returns `f`'s result unchanged.
    fn time_phase<T>(&self, name: &'static str, f: impl FnOnce() -> T) -> T {
        time_phase_with_sink(self.timing_sink.as_ref(), name, f)
    }

    /// Bundles the facade-owned lowering knobs into a [`SignalLoweringContext`]
    /// for the given lane. Shared by every native-backend emitter so they all
    /// observe the same FIR verify policy, real type, delay parameters, and
    /// timing sink.
    fn lowering_ctx(&self, lane: SignalFirLane) -> SignalLoweringContext {
        SignalLoweringContext {
            lane,
            fir_verify: self.fir_verify,
            real_type: self.real_type,
            max_copy_delay: self.max_copy_delay,
            delay_line_threshold: self.delay_line_threshold,
            bra_tape_block_size: self.bra_tape_block_size,
            compute_mode: self.compute_mode,
            scheduling_strategy: self.scheduling_strategy,
            control_rate_mode: self.control_rate_mode,
            processing_api: self.processing_api,
            table_init_mode: self.table_init_mode,
            table_init_sample_rate: self.table_init_sample_rate,
            prepare: self.prepare_policy(),
            timing_sink: self.timing_sink.clone(),
        }
    }

    /// Lowers propagated signals to a FIR module using the facade-owned verify
    /// policy, real type, and delay parameters, mapping the lowering error into
    /// the top-level [`CompilerError`] surface.
    fn lower_to_fir(
        &self,
        source: &str,
        signals: &SignalCompileOutput,
        lane: SignalFirLane,
    ) -> Result<FirCompileOutput, CompilerError> {
        self.lower_to_fir_with_name(source, signals, lane, None)
    }

    /// [`Self::lower_to_fir`] with an optional module-name override; `None`
    /// derives the name from `source`, as the FIR dump and the Cranelift JIT
    /// identity expect. Native-backend-flavored JSON passes an explicit name
    /// so its `-mem0` `memory_layout` describes the identifiers that backend
    /// really emits — see [`signal_lowering::json_memory_layout_module_name`].
    fn lower_to_fir_with_name(
        &self,
        source: &str,
        signals: &SignalCompileOutput,
        lane: SignalFirLane,
        module_name: Option<String>,
    ) -> Result<FirCompileOutput, CompilerError> {
        lower_signals_to_fir(
            source,
            signals,
            lane,
            self.fir_verify,
            self.real_type,
            self.max_copy_delay,
            self.delay_line_threshold,
            self.bra_tape_block_size,
            self.compute_mode,
            self.scheduling_strategy,
            self.control_rate_mode,
            self.processing_api,
            self.table_init_mode,
            self.table_init_sample_rate,
            self.prepare_policy(),
            module_name,
        )
        .map_err(|error| lower_fir_error_to_compiler(source, signals, error))
    }

    /// Runs the check-table pass on an already compiled signal forest and
    /// returns its out-of-range warnings as printable messages.
    ///
    /// This is the `--warn` surface of the `-ct` clamp (the reference
    /// compiler reports the same class under `-wall` from
    /// `SignalTablePromotion`): each message describes one table access
    /// whose index interval could not be proven in-bounds and was clamped.
    /// Runs the signal-preparation staging pipeline once; preparation
    /// failures yield an empty list here because the subsequent real
    /// compilation reports them as errors.
    #[must_use]
    pub fn table_range_warning_messages(&self, signals: &SignalCompileOutput) -> Vec<String> {
        if !self.check_table {
            return Vec::new();
        }
        let options = transform::signal_prepare::PrepareOptions {
            check_table: true,
            drop_clock_annotations: false,
            ftz: self.ftz,
            ftz_precision: self.real_type.ftz_precision(),
        };
        match transform::signal_prepare::prepare_signals_for_fir_verified_with_options(
            &signals.parse.state.arena,
            &signals.signals,
            &signals.ui,
            &options,
        ) {
            Ok(prepared) => prepared
                .table_warnings()
                .iter()
                .map(|warning| format!("WARNING : {warning}"))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    #[must_use]
    /// Returns the crate package version used by this binary/library build.
    pub fn version() -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    #[must_use]
    /// Returns the full hash of the Git commit this build comes from, or
    /// `None` when it was not built from a Git checkout of the repository
    /// (see `crates/compiler/build.rs`).
    ///
    /// The package version is the same for every commit between two
    /// releases; the commit tells them apart. It is reported by `--version`
    /// and the diagnostics JSON, never written into generated code.
    pub fn commit() -> Option<&'static str> {
        option_env!("FAUST_RS_COMMIT")
    }

    #[must_use]
    /// Returns the committer date (`YYYY-MM-DD`) of [`Compiler::commit`],
    /// present exactly when the commit is.
    pub fn commit_date() -> Option<&'static str> {
        option_env!("FAUST_RS_COMMIT_DATE")
    }

    /// Parses one source string through the production parser crate.
    ///
    /// Returns [`CompilerError::Parse`] when parser recovery/errors are present.
    pub fn compile_source(
        &self,
        source_name: &str,
        source: &str,
    ) -> Result<ParseOutput, CompilerError> {
        let output = self.time_phase("parser", || {
            parser::parse_program_with_options(
                source,
                source_name,
                &parser::ParseOptions::default()
                    .with_float_size(parser_float_size(self.real_type))
                    .with_metadata_store(parser::CompilationMetadataStore::new(source_name)),
            )
        });
        ensure_parse_success(source_name, output)
    }

    /// Parses one source file and expands local imports using `search_paths`.
    ///
    /// `search_paths` are treated like C++ `-I/--import-dir` entries: they are
    /// searched before the built-in file-backed defaults (`master` directory,
    /// `FAUST_LIB_PATH`, executable-relative `share/faust`, and the usual
    /// system install roots).
    ///
    /// Returns [`CompilerError::Import`] for import resolution/cycle failures.
    pub fn compile_file(
        &self,
        path: &Path,
        search_paths: &[PathBuf],
    ) -> Result<ParseOutput, CompilerError> {
        let remote_url = explicit_remote_path(path);
        let search_path_anchor = if remote_url.is_some() {
            Path::new("remote.dsp")
        } else {
            path
        };
        let import_search_paths = merge_import_search_paths(search_path_anchor, search_paths);
        let output = self
            .time_phase("parser", || {
                if let Some(url) = remote_url {
                    let metadata = parser::CompilationMetadataStore::new(url);
                    if let Some(fetcher) = self.remote_fetcher.clone() {
                        parser::parse_url(
                            url,
                            &parser::ParseOptions::default()
                                .with_search_paths(&import_search_paths)
                                .with_metadata_store(metadata)
                                .with_float_size(parser_float_size(self.real_type))
                                .with_remote(parser::RemoteSourceCapability::new(
                                    fetcher,
                                    self.remote_fetch_policy,
                                )),
                        )
                    } else {
                        parser::parse_url(
                            url,
                            &parser::ParseOptions::default()
                                .with_search_paths(&import_search_paths)
                                .with_metadata_store(metadata)
                                .with_float_size(parser_float_size(self.real_type)),
                        )
                    }
                } else if let Some(fetcher) = self.remote_fetcher.clone() {
                    parser::parse_file(
                        path,
                        &parser::ParseOptions::default()
                            .with_search_paths(&import_search_paths)
                            .with_metadata_store(parser::CompilationMetadataStore::new(
                                &path.display().to_string(),
                            ))
                            .with_float_size(parser_float_size(self.real_type))
                            .with_remote(parser::RemoteSourceCapability::new(
                                fetcher,
                                self.remote_fetch_policy,
                            )),
                    )
                } else {
                    parser::parse_file(
                        path,
                        &parser::ParseOptions::default()
                            .with_search_paths(&import_search_paths)
                            .with_float_size(parser_float_size(self.real_type)),
                    )
                }
            })
            .map_err(CompilerError::import)?;
        let source_name = remote_url
            .map(str::to_owned)
            .unwrap_or_else(|| path.display().to_string());
        ensure_parse_success(&source_name, output)
    }

    /// Parses one source file using the same default library search model as the
    /// C++ compiler frontend.
    pub fn compile_file_default(&self, path: &Path) -> Result<ParseOutput, CompilerError> {
        self.compile_file(path, &[])
    }

    /// Parses, evaluates `process`, then propagates boxes to output signals.
    ///
    /// This in-memory entry point is the closest Rust equivalent of compiling a
    /// standalone Faust string in the C++ frontend. It still installs a shared
    /// top-level metadata store so parser-stage `declare` metadata and any
    /// evaluator-driven loads performed later in the same session contribute to
    /// one coherent compilation snapshot.
    pub fn compile_source_to_signals(
        &self,
        source_name: &str,
        source: &str,
    ) -> Result<SignalCompileOutput, CompilerError> {
        self.compile_source_to_signals_with_search_paths(source_name, source, &[])
    }

    /// Parses, evaluates `process`, then propagates boxes to output signals
    /// using explicit evaluator import search paths.
    ///
    /// This is the string-backed counterpart of
    /// [`Self::compile_file_to_signals`]. It exists so embedding/binding layers
    /// can compile source strings while still honoring `-I` search paths.
    pub fn compile_source_to_signals_with_search_paths(
        &self,
        source_name: &str,
        source: &str,
        search_paths: &[PathBuf],
    ) -> Result<SignalCompileOutput, CompilerError> {
        self.compile_source_to_signals_with_import_context(
            source_name,
            source,
            search_paths,
            &VirtualSourceMap::default(),
        )
    }

    /// Shared core of the `compile_*_to_signals*` family.
    ///
    /// Parses `source` (with import resolution when `search_paths` or
    /// `virtual_sources` are non-empty), evaluates the `process` entry point, and
    /// propagates the resulting boxes to output signals. `virtual_sources` lets
    /// callers supply in-memory library files instead of on-disk ones.
    fn compile_source_to_signals_with_import_context(
        &self,
        source_name: &str,
        source: &str,
        search_paths: &[PathBuf],
        virtual_sources: &VirtualSourceMap,
    ) -> Result<SignalCompileOutput, CompilerError> {
        let boxes = self.compile_source_to_boxes_with_import_context(
            source_name,
            source,
            search_paths,
            virtual_sources,
        )?;
        self.pipeline_boxes_to_signals(source_name, boxes)
    }

    /// Parses one source string and evaluates its entry point, stopping before
    /// propagation.
    ///
    /// The box-level counterpart of
    /// [`Self::compile_source_to_signals_with_import_context`].
    pub(crate) fn compile_source_to_boxes_with_import_context(
        &self,
        source_name: &str,
        source: &str,
        search_paths: &[PathBuf],
        virtual_sources: &VirtualSourceMap,
    ) -> Result<BoxCompileOutput, CompilerError> {
        let metadata_store = parser::CompilationMetadataStore::new(source_name);
        // Merge the built-in import search paths, exactly as
        // `compile_file_to_boxes` does for a file. Without this a string
        // source took the branch below, whose parser does not resolve
        // `import(...)` at all: the statement survived into the box tree and
        // the evaluator rejected it as "malformed definition node N", with N
        // tracking its position. The name of the imported library was
        // irrelevant — a non-existent one failed identically — and passing
        // `-I` did not help, because nothing forwarded it this far.
        //
        // `source_name` is the anchor. It is not a real path for a string
        // source, so it contributes only its parent directory (`.`), while the
        // defaults and any caller-supplied paths do the real work.
        let search_paths = crate::paths::merge_import_search_paths(
            std::path::Path::new(source_name),
            search_paths,
        );
        let search_paths = search_paths.as_slice();
        let output = if search_paths.is_empty()
            && virtual_sources.is_empty()
            && self.remote_fetcher.is_none()
        {
            ensure_parse_success(
                source_name,
                self.time_phase("parser", || {
                    parser::parse_program_with_options(
                        source,
                        source_name,
                        &parser::ParseOptions::default()
                            .with_float_size(parser_float_size(self.real_type))
                            .with_metadata_store(metadata_store.clone()),
                    )
                }),
            )?
        } else if let Some(fetcher) = self.remote_fetcher.clone() {
            ensure_parse_success(
                source_name,
                self.time_phase("parser", || {
                    parser::parse_program_with_imports(
                        source,
                        source_name,
                        &parser::ParseOptions::default()
                            .with_search_paths(search_paths)
                            .with_virtual_sources(virtual_sources.clone())
                            .with_metadata_store(metadata_store.clone())
                            .with_float_size(parser_float_size(self.real_type))
                            .with_remote(parser::RemoteSourceCapability::new(
                                fetcher,
                                self.remote_fetch_policy,
                            )),
                    )
                })
                .map_err(CompilerError::import)?,
            )?
        } else {
            ensure_parse_success(
                source_name,
                self.time_phase("parser", || {
                    parser::parse_program_with_imports(
                        source,
                        source_name,
                        &parser::ParseOptions::default()
                            .with_search_paths(search_paths)
                            .with_virtual_sources(virtual_sources.clone())
                            .with_metadata_store(metadata_store.clone())
                            .with_float_size(parser_float_size(self.real_type)),
                    )
                })
                .map_err(CompilerError::import)?,
            )?
        };
        let mut eval_source_context = if search_paths.is_empty() && virtual_sources.is_empty() {
            eval::EvalSourceContext::memory_with_metadata(metadata_store)
        } else {
            eval::EvalSourceContext::memory_with_search_paths_metadata_and_virtual_sources(
                search_paths,
                virtual_sources.clone(),
                metadata_store,
            )
        };
        eval_source_context.sample_precision = match self.real_type {
            RealType::Float32 => eval::SamplePrecision::Float32,
            RealType::Float64 => eval::SamplePrecision::Float64,
        };
        self.pipeline_to_boxes(source_name, output, Some(eval_source_context))
    }

    /// Parses one file, evaluates `process`, then propagates boxes to output signals.
    ///
    /// Unlike [`compile_source_to_signals`](Self::compile_source_to_signals),
    /// this file-backed entry point also installs an [`eval::EvalSourceContext`]
    /// so Phase 4 can resolve `component("...")` and `library("...")` with the
    /// same relative-file/import-search semantics as the C++ compiler.
    pub fn compile_file_to_signals(
        &self,
        path: &Path,
        search_paths: &[PathBuf],
    ) -> Result<SignalCompileOutput, CompilerError> {
        let boxes = self.compile_file_to_boxes(path, search_paths)?;
        let source_name = boxes.source_name().to_owned();
        self.pipeline_boxes_to_signals(&source_name, boxes)
    }

    /// Parses one file and evaluates its entry point, stopping before propagation.
    ///
    /// The box-level counterpart of [`Self::compile_file_to_signals`], sharing
    /// its import-resolution, remote-source and metadata behavior exactly
    /// because both run the same body up to the evaluation boundary.
    pub fn compile_file_to_boxes(
        &self,
        path: &Path,
        search_paths: &[PathBuf],
    ) -> Result<BoxCompileOutput, CompilerError> {
        let remote_url = explicit_remote_path(path);
        let search_path_anchor = if remote_url.is_some() {
            Path::new("remote.dsp")
        } else {
            path
        };
        let import_search_paths = merge_import_search_paths(search_path_anchor, search_paths);
        let source_name = remote_url.map(str::to_owned).unwrap_or_else(|| {
            path.canonicalize()
                .unwrap_or_else(|_| path.to_path_buf())
                .to_string_lossy()
                .into_owned()
        });
        let metadata_store = parser::CompilationMetadataStore::new(&source_name);
        let output = ensure_parse_success(
            &source_name,
            self.time_phase("parser", || {
                if let Some(url) = remote_url {
                    if let Some(fetcher) = self.remote_fetcher.clone() {
                        parser::parse_url(
                            url,
                            &parser::ParseOptions::default()
                                .with_search_paths(&import_search_paths)
                                .with_metadata_store(metadata_store.clone())
                                .with_float_size(parser_float_size(self.real_type))
                                .with_remote(parser::RemoteSourceCapability::new(
                                    fetcher,
                                    self.remote_fetch_policy,
                                )),
                        )
                    } else {
                        parser::parse_url(
                            url,
                            &parser::ParseOptions::default()
                                .with_search_paths(&import_search_paths)
                                .with_metadata_store(metadata_store.clone())
                                .with_float_size(parser_float_size(self.real_type)),
                        )
                    }
                } else if let Some(fetcher) = self.remote_fetcher.clone() {
                    parser::parse_file(
                        path,
                        &parser::ParseOptions::default()
                            .with_search_paths(&import_search_paths)
                            .with_metadata_store(metadata_store.clone())
                            .with_float_size(parser_float_size(self.real_type))
                            .with_remote(parser::RemoteSourceCapability::new(
                                fetcher,
                                self.remote_fetch_policy,
                            )),
                    )
                } else {
                    parser::parse_file(
                        path,
                        &parser::ParseOptions::default()
                            .with_search_paths(&import_search_paths)
                            .with_metadata_store(metadata_store.clone())
                            .with_float_size(parser_float_size(self.real_type)),
                    )
                }
            })
            .map_err(CompilerError::import)?,
        )?;
        let mut eval_source_context = if remote_url.is_some() {
            eval::EvalSourceContext::memory_with_metadata(metadata_store)
        } else {
            eval::EvalSourceContext::for_file_with_metadata(
                path,
                &paths::with_imported_file_dirs(path, &import_search_paths, &output.used_files),
                metadata_store,
            )
        };
        eval_source_context.sample_precision = match self.real_type {
            RealType::Float32 => eval::SamplePrecision::Float32,
            RealType::Float64 => eval::SamplePrecision::Float64,
        };
        self.pipeline_to_boxes(&source_name, output, Some(eval_source_context))
    }

    /// Parses one file with default import search path, then runs eval+propagate.
    ///
    /// The default search set follows the C++ frontend model:
    /// current file directory, `FAUST_LIB_PATH`, executable-relative
    /// `share/faust`, then standard system install roots.
    pub fn compile_file_default_to_signals(
        &self,
        path: &Path,
    ) -> Result<SignalCompileOutput, CompilerError> {
        self.compile_file_to_signals(path, &[])
    }

    /// Runs eval+propagate on an already parsed Faust program.
    ///
    /// This is an advanced entry point used by tooling/tests that need to alter
    /// parse metadata before Phase 4 (for example diagnostics fallback checks).
    /// No file-backed evaluator source context is installed here, so nested
    /// `component(...)` / `library(...)` resolution keeps the in-memory
    /// semantics of [`eval::EvalSourceContext::memory`].
    pub fn compile_parsed_to_signals(
        &self,
        source_name: &str,
        output: ParseOutput,
    ) -> Result<SignalCompileOutput, CompilerError> {
        self.pipeline_to_signals(source_name, output, None)
    }

    /// Runs the shared `parse output -> eval -> arity -> propagate` pipeline.
    ///
    /// This is the semantic heart of the facade. All higher-level helpers
    /// (`compile_*_to_signals`, backend emitters, FIR dump paths) eventually
    /// flow through this function so they observe the same:
    /// - evaluator source-loading semantics,
    /// - top-level metadata aggregation rules,
    /// - diagnostic enrichment policy,
    /// - process arity inference and signal propagation contract.
    ///
    /// It is the composition of [`Self::pipeline_to_boxes`] and
    /// [`Self::pipeline_boxes_to_signals`]; callers that stop at the box level
    /// — `-e` expansion is the one in tree — use the first half directly and
    /// still observe every rule above that applies before propagation.
    fn pipeline_to_signals(
        &self,
        source: &str,
        output: ParseOutput,
        eval_source_context: Option<eval::EvalSourceContext>,
    ) -> Result<SignalCompileOutput, CompilerError> {
        let boxes = self.pipeline_to_boxes(source, output, eval_source_context)?;
        self.pipeline_boxes_to_signals(source, boxes)
    }

    /// Runs the `parse output -> eval -> arity` prefix of the pipeline.
    ///
    /// Stops where C++ `libcode.cpp:1378` branches for `-e`: after the process
    /// box has been evaluated and its arity inferred, before any signal is
    /// propagated. Every diagnostic enrichment rule that applies to evaluation
    /// lives here, so a caller that stops at this boundary reports evaluation
    /// failures exactly as a full compilation would.
    fn pipeline_to_boxes(
        &self,
        source: &str,
        output: ParseOutput,
        eval_source_context: Option<eval::EvalSourceContext>,
    ) -> Result<BoxCompileOutput, CompilerError> {
        tlib::on_compile_stack(|| self.pipeline_to_boxes_step(source, output, eval_source_context))
    }

    fn pipeline_to_boxes_step(
        &self,
        source: &str,
        mut output: ParseOutput,
        eval_source_context: Option<eval::EvalSourceContext>,
    ) -> Result<BoxCompileOutput, CompilerError> {
        let source_map = output.diagnostics.source_map().clone();
        let root = output.root.ok_or_else(|| {
            CompilerError::missing_root(source).with_source_map(source_map.clone())
        })?;

        let eval_result = self.time_phase("evaluation", || {
            match (&eval_source_context, &self.cancel) {
                (Some(source_context), Some(cancel)) => eval::eval(
                    &mut output.state.arena,
                    root,
                    &eval::EvalRequest::default()
                        .with_entrypoint(self.entrypoint_name.as_ref())
                        .with_source_context(source_context.clone())
                        .with_cancel(std::sync::Arc::clone(cancel)),
                ),
                (Some(source_context), None) => eval::eval(
                    &mut output.state.arena,
                    root,
                    &eval::EvalRequest::default()
                        .with_entrypoint(self.entrypoint_name.as_ref())
                        .with_source_context(source_context.clone()),
                ),
                (None, _) => eval::eval(
                    &mut output.state.arena,
                    root,
                    &eval::EvalRequest::default().with_entrypoint(self.entrypoint_name.as_ref()),
                ),
            }
        });
        let (process_box, eval_stats) = eval_result.map_err(|error| {
            let diagnostic_of = |error: &eval::EvalError| {
                let node = eval_error_node(error);
                // The use that closes a cycle is in the body of its last
                // definition, `c` in `a → b → c → a`: the identifier is shared by
                // every use of `a`, so a search for its owner could find another.
                let cycle_owner = match &error {
                    eval::EvalError::LoopDetected { cycle, .. } => cycle
                        .len()
                        .checked_sub(2)
                        .map(|last| cycle[last].as_str())
                        .filter(|name| {
                            find_definition_name_and_expr(&output.state.arena, root, name).is_some()
                        })
                        .map(Box::<str>::from),
                    _ => None,
                };
                let owner = cycle_owner.or_else(|| {
                    node.and_then(|n| {
                        reachable_owner_definition_name_for_node(
                            &output.state.arena,
                            root,
                            n,
                            self.entrypoint_name.as_ref(),
                        )
                    })
                });
                let mut diagnostic = error.to_diagnostic();
                if let Some(n) = node {
                    diagnostic = enrich_diagnostic_with_node(
                        diagnostic,
                        &output.state.arena,
                        root,
                        n,
                        owner.as_deref(),
                        self.entrypoint_name.as_ref(),
                    );
                    diagnostic = if matches!(error, eval::EvalError::CaseArgumentNotConstant { .. })
                        && owner.is_none()
                    {
                        add_library_recursion_call_label(
                            diagnostic,
                            &output.state.ctx,
                            &output.state.arena,
                            root,
                            self.entrypoint_name.as_ref(),
                        )
                    } else {
                        maybe_add_eval_source_labels(
                            diagnostic,
                            &output.state.ctx,
                            &output.state.arena,
                            root,
                            n,
                            owner.as_deref(),
                            self.entrypoint_name.as_ref(),
                        )
                    };
                }
                if matches!(error, eval::EvalError::MissingProcessDefinition { .. }) {
                    diagnostic = maybe_add_missing_entrypoint_label(
                        diagnostic,
                        error,
                        &output.state.ctx,
                        &output.state.arena,
                        root,
                    );
                }
                if let eval::EvalError::PatternMatchFailed {
                    node: rules,
                    application: Some(_),
                    ..
                } = &error
                {
                    diagnostic = add_case_rules_label(
                        diagnostic,
                        &output.state.ctx,
                        &output.state.arena,
                        root,
                        *rules,
                    );
                }
                // Guidance runs after labeling: a rename edit needs the primary
                // label that `maybe_add_eval_source_labels` (or, for a missing
                // entry point, `maybe_add_missing_entrypoint_label`) just resolved.
                add_eval_guidance(
                    diagnostic,
                    error,
                    &output.state.ctx,
                    &output.state.arena,
                    root,
                    self.entrypoint_name.as_ref(),
                    &source_map,
                )
            };
            let diagnostic = diagnostic_of(&error);
            let mut diagnostics =
                if let eval::EvalError::SourceParseFailure { diagnostics, .. } = &error {
                    let mut preserved = diagnostics.clone();
                    preserved.push(diagnostic);
                    preserved
                } else {
                    let mut bundle = bundle_from_diagnostic(diagnostic);
                    bundle.set_source_map(source_map.clone());
                    bundle
                };
            if let eval::EvalError::UndefinedSymbol { further, .. } = &error {
                for other in further {
                    diagnostics.push(diagnostic_of(other).with_note(
                        "found by evaluating on, with the undefined symbols before it read as `_`",
                    ));
                }
            }
            if diagnostics.source_map().is_empty() {
                diagnostics.set_source_map(source_map.clone());
            }
            CompilerError::Eval {
                source: source.into(),
                error: Box::new(error),
                diagnostics,
            }
        })?;

        let eval_warnings = if self.semantic_warnings {
            eval_warning_diagnostics(
                &eval_stats.warnings,
                &output.state.ctx,
                &output.state.arena,
                root,
                self.entrypoint_name.as_ref(),
            )
        } else {
            DiagnosticBundle::new()
        };

        let ep = self.entrypoint_name.as_ref();
        let process_flat = self
            .time_phase("box-flatten", || {
                propagate::try_build_flat_box(&output.state.arena, process_box)
            })
            .map_err(|e| {
                make_propagate_compiler_error(
                    source,
                    e.into(),
                    &output.state.arena,
                    &output.state.ctx,
                    root,
                    ep,
                    false,
                    &eval_stats.composition_origins,
                )
                .with_source_map(source_map.clone())
            })?;

        let mut arity_cache = ArityCache::new();
        let process_arity = self
            .time_phase("arity", || {
                propagate::box_arity_typed(&output.state.arena, process_flat, &mut arity_cache)
            })
            .map_err(|e| {
                make_propagate_compiler_error(
                    source,
                    e,
                    &output.state.arena,
                    &output.state.ctx,
                    root,
                    ep,
                    true,
                    &eval_stats.composition_origins,
                )
                .with_source_map(source_map.clone())
            })?;

        let compilation_metadata = eval_source_context.as_ref().map_or_else(
            || output.compilation_metadata.clone(),
            eval::EvalSourceContext::metadata_snapshot,
        );

        Ok(BoxCompileOutput {
            source_name: source.to_owned(),
            parse: output,
            compilation_metadata,
            loaded_files: eval_source_context
                .as_ref()
                .map_or_else(Vec::new, eval::EvalSourceContext::loaded_files),
            process_box,
            definitions_root: root,
            entrypoint_name: ep.into(),
            process_arity,
            process_flat,
            arity_cache,
            def_names: eval_stats.def_names,
            composition_origins: eval_stats.composition_origins,
            eval_warnings,
        })
    }

    /// Runs the `propagate -> validate` suffix of the pipeline.
    ///
    /// Consumes the [`BoxCompileOutput`] produced by [`Self::pipeline_to_boxes`],
    /// reusing its arity cache and flattened box so the split costs no repeated
    /// work.
    fn pipeline_boxes_to_signals(
        &self,
        source: &str,
        boxes: BoxCompileOutput,
    ) -> Result<SignalCompileOutput, CompilerError> {
        tlib::on_compile_stack(|| self.pipeline_boxes_to_signals_step(source, boxes))
    }

    fn pipeline_boxes_to_signals_step(
        &self,
        source: &str,
        boxes: BoxCompileOutput,
    ) -> Result<SignalCompileOutput, CompilerError> {
        let BoxCompileOutput {
            source_name: _,
            mut parse,
            compilation_metadata,
            loaded_files,
            process_box,
            definitions_root: root,
            entrypoint_name,
            process_arity,
            process_flat,
            mut arity_cache,
            def_names,
            composition_origins,
            eval_warnings,
        } = boxes;
        let output = &mut parse;
        let source_map = output.diagnostics.source_map().clone();
        let ep = entrypoint_name.as_ref();

        let ui_options =
            PropagateUiOptions::new(resolve_ui_root_label(source, &compilation_metadata));
        let inputs = propagate::make_sig_input_list(&mut output.state.arena, process_arity.inputs);
        let propagated = self
            .time_phase("propagation", || {
                propagate::propagate_typed_with_ui(
                    &mut output.state.arena,
                    process_flat,
                    &inputs,
                    &mut arity_cache,
                    &ui_options,
                )
            })
            .map_err(|e| {
                make_propagate_compiler_error(
                    source,
                    e,
                    &output.state.arena,
                    &output.state.ctx,
                    root,
                    ep,
                    true,
                    &composition_origins,
                )
                .with_source_map(source_map.clone())
            })?;
        let mut warnings = self
            .time_phase("signal-type-validation", || {
                validate_signal_types(
                    source,
                    &output.state.arena,
                    &propagated.signals,
                    &propagated.ui,
                    &propagated.signal_origins,
                    &output.state.ctx,
                    root,
                    ep,
                    self.semantic_warnings,
                )
            })
            .map_err(|error| error.with_source_map(source_map.clone()))?;
        if self.semantic_warnings {
            let table_warnings = const_table_sample_rate_warnings(
                &output.state.arena,
                &propagated.signals,
                &propagated.signal_origins,
                &output.state.ctx,
                root,
                ep,
                self.table_init_mode,
                self.table_init_sample_rate,
            );
            warnings.extend(table_warnings.as_slice().iter().cloned());
            warnings.extend(eval_warnings.as_slice().iter().cloned());
            warnings.set_source_map(source_map);
        }

        Ok(SignalCompileOutput {
            compilation_metadata,
            parse,
            definitions_root: root,
            entrypoint_name,
            loaded_files,
            process_box,
            process_arity,
            signals: propagated.signals,
            signal_origins: propagated.signal_origins,
            ui: propagated.ui,
            def_names,
            clock_domains: propagated.clock_domains,
            warnings,
        })
    }
}

/// The warning of a slider that cannot follow its `[scale:...]` metadata
/// ([`eval::EvalWarning::SliderScaleNotFollowed`]), worded as the C++
/// `SignalChecker::checkScale` warnings (`compiler/transform/sigPromotion.cpp`).
fn slider_scale_diagnostic(
    kind: &str,
    label: &str,
    scale: &str,
    issue: eval::ScaleIssue,
    min: f64,
    max: f64,
) -> Diagnostic {
    let widget = format!("{kind}(\"{label}\")");
    let (message, cause, help) = match issue {
        eval::ScaleIssue::LogZeroMinimum => (
            format!("[scale:log] with min = 0 in `{widget}`: log(0) is not defined"),
            "cause: a logarithmic scale needs a range of positive values",
            "the C++ architectures use a floor 60 dB under max, so that 0 is reached; give a positive min to choose the floor",
        ),
        eval::ScaleIssue::LogNotPositive => (
            format!(
                "[scale:log] needs positive values, but the range is [{min}, {max}] in `{widget}`"
            ),
            "cause: the logarithm of a value <= 0 is not defined, the scale has no meaning here",
            "the C++ architectures use a linear scale; a range in dB, for instance, is already logarithmic: remove [scale:log]",
        ),
        eval::ScaleIssue::ExpTooWide => (
            format!(
                "[scale:exp] over a range of width {} in `{widget}`: the lower half of the range takes less than 0.1% of the travel of the slider",
                max - min
            ),
            "cause: exp(value) is linear in the position of the slider, so the lower half of the range takes 1/(1+exp((max-min)/2)) of its travel",
            "use [scale:exp] over a range of a few units, or [scale:log] for a range of positive values",
        ),
        eval::ScaleIssue::Unknown => (
            format!("unknown [scale:{scale}] in `{widget}`: lin, log or exp expected"),
            "cause: the architectures know the scales lin, log and exp, and treat any other one as linear",
            "write [scale:lin], [scale:log] or [scale:exp]",
        ),
    };
    Diagnostic::new(
        Severity::Warning,
        Stage::Eval,
        EVAL_SLIDER_SCALE_NOT_FOLLOWED,
        message,
    )
    .with_category(DiagnosticCategory::UserCode)
    .with_note(cause)
    .with_note(format!("computed: scale `{scale}`, range [{min}, {max}]"))
    .with_note("the widget is kept as it is")
    .with_fact("widget_scale", scale)
    .with_fact("widget_min", min.to_string())
    .with_fact("widget_max", max.to_string())
    .with_help(help)
}

/// Warns when a literal table embeds `ma.SR` instead of observing the host's
/// initialization sample rate. The actual folding is performed by transform;
/// keeping the advisory here gives every backend the same diagnostic channel.
/// The evaluator's non-fatal findings as diagnostics, each tied to its box
/// node and to the source through the same labels an eval error gets.
///
/// Only called under the semantic warnings option: the class the reference
/// compiler prints under `-wall`.
fn eval_warning_diagnostics(
    warnings: &[eval::EvalWarning],
    ctx: &parser::ParserCtx,
    arena: &tlib::TreeArena,
    defs_root: BoxId,
    entrypoint_name: &str,
) -> DiagnosticBundle {
    let mut bundle = DiagnosticBundle::new();
    for warning in warnings {
        let (node, diagnostic) = match warning {
            eval::EvalWarning::ModulationNoMatch { node, target } => (*node, Diagnostic::new(
            Severity::Warning,
            Stage::Eval,
            EVAL_MODULATION_NO_MATCH,
            format!("no modulation of `{target}` took place: no widget of the expression matches"),
        )
        .with_note("cause: a modulation target is matched against the widgets' labels and groups, metadata removed, name first")
        .with_note(format!("computed: target `{target}`, matching widgets = 0"))
        .with_note("the expression is kept as it is; a two-input modulator still adds its extra input, unconnected, as the reference compiler does")
        .with_fact("modulation_target", target.as_str())
        .with_help("check the label as the interface shows it (`--json`, `faustprobe --list-params`), or name one of its groups, `group/label`")),
            eval::EvalWarning::SliderScaleNotFollowed {
                node,
                kind,
                label,
                scale,
                issue,
                min_bits,
                max_bits,
            } => (*node, slider_scale_diagnostic(
                kind,
                label,
                scale,
                *issue,
                f64::from_bits(*min_bits),
                f64::from_bits(*max_bits),
            )),
        };
        let node = &node;
        let owner =
            reachable_owner_definition_name_for_node(arena, defs_root, *node, entrypoint_name);
        let diagnostic = enrich_diagnostic_with_node(
            diagnostic,
            arena,
            defs_root,
            *node,
            owner.as_deref(),
            entrypoint_name,
        );
        let diagnostic = maybe_add_eval_source_labels(
            diagnostic,
            ctx,
            arena,
            defs_root,
            *node,
            owner.as_deref(),
            entrypoint_name,
        );
        bundle.push(diagnostic);
    }
    bundle
}

#[allow(clippy::too_many_arguments)]
fn const_table_sample_rate_warnings(
    arena: &tlib::TreeArena,
    signals: &[SigId],
    signal_origins: &propagate::SignalOrigins,
    ctx: &parser::ParserCtx,
    defs_root: BoxId,
    entrypoint_name: &str,
    table_init_mode: TableInitMode,
    table_init_sample_rate: Option<i32>,
) -> DiagnosticBundle {
    if table_init_mode != TableInitMode::Const {
        return DiagnosticBundle::new();
    }
    let Some(sample_rate) = table_init_sample_rate else {
        return DiagnosticBundle::new();
    };

    let mut seen = HashSet::new();
    let mut reported = HashSet::new();
    let mut warnings = DiagnosticBundle::new();
    for &signal in signals {
        collect_const_table_sample_rate_reads(
            arena,
            signal,
            &mut seen,
            &mut reported,
            &mut warnings,
            signal_origins,
            ctx,
            defs_root,
            entrypoint_name,
            sample_rate,
        );
    }
    warnings
}

#[allow(clippy::too_many_arguments)]
fn collect_const_table_sample_rate_reads(
    arena: &tlib::TreeArena,
    signal: SigId,
    seen: &mut HashSet<SigId>,
    reported: &mut HashSet<SigId>,
    warnings: &mut DiagnosticBundle,
    signal_origins: &propagate::SignalOrigins,
    ctx: &parser::ParserCtx,
    defs_root: BoxId,
    entrypoint_name: &str,
    sample_rate: i32,
) {
    if !seen.insert(signal) {
        return;
    }
    if let SigMatch::WrTbl(_, generator, _, _) = match_sig(arena, signal)
        && let Some(sr_read) = find_sampling_frequency_read(arena, generator, &mut HashSet::new())
        && reported.insert(sr_read)
    {
        let diagnostic = Diagnostic::new(
            Severity::Warning,
            Stage::Transform,
            COMP_TABLE_INIT_SAMPLE_RATE,
            format!(
                "--table-init const folds ma.SR as {sample_rate} Hz into this table"
            ),
        )
        .with_category(DiagnosticCategory::InvalidOptions)
        .with_note("cause: the table generator reads ma.SR")
        .with_note(format!("computed: compile-time sample rate = {sample_rate} Hz"))
        .with_fact("table_init", "const")
        .with_fact("table_init_sample_rate", i64::from(sample_rate))
        .with_fact("sample_rate_frozen", true)
        .with_help("use --table-init runtime to evaluate the table with the host initialization sample rate");
        warnings.push(add_signal_source_labels(
            diagnostic,
            sr_read,
            signal_origins,
            ctx,
            arena,
            defs_root,
            entrypoint_name,
        ));
    }
    if let Some(children) = arena.children(signal) {
        for &child in children {
            collect_const_table_sample_rate_reads(
                arena,
                child,
                seen,
                reported,
                warnings,
                signal_origins,
                ctx,
                defs_root,
                entrypoint_name,
                sample_rate,
            );
        }
    }
}

fn find_sampling_frequency_read(
    arena: &tlib::TreeArena,
    signal: SigId,
    seen: &mut HashSet<SigId>,
) -> Option<SigId> {
    if !seen.insert(signal) {
        return None;
    }
    if let SigMatch::FConst(_, name, _) = match_sig(arena, signal)
        && matches!(
            tree_to_str(arena, name),
            Some("fSamplingFreq" | "fSamplingRate")
        )
    {
        return Some(signal);
    }
    arena
        .children(signal)?
        .iter()
        .find_map(|&child| find_sampling_frequency_read(arena, child, seen))
}

impl Default for Compiler {
    fn default() -> Self {
        Self::new()
    }
}

/// Collects the JSON `library_list` for a compiled program: every used parse
/// file except the primary source (`skip(1)`), followed by evaluator-loaded
/// `component`/`library` files not already present.
fn collect_library_list(signals: &SignalCompileOutput) -> Vec<String> {
    let mut library_list: Vec<String> = signals
        .parse
        .used_files
        .iter()
        .skip(1)
        .map(|file| file.to_string_lossy().into_owned())
        .collect();
    for file in &signals.loaded_files {
        let file = file.to_string_lossy().into_owned();
        if !library_list.iter().any(|existing| existing == &file) {
            library_list.push(file);
        }
    }
    library_list
}

/// Top-level compiler error surface aggregating every stage failure.
///
/// # Shared field convention
///
/// Almost every variant carries the same three pieces, so they are documented
/// once here rather than restated at each field:
///
/// - `source` — provenance for messages only: the display path for the
///   file-based entry points, or the caller-supplied logical source name for
///   the in-memory ones. It is not a key and not guaranteed to name a file that
///   exists on disk.
/// - `error` — the typed error from the stage that failed, kept so callers can
///   inspect the failure instead of parsing a string. `FirVerify` has no such
///   field (the verifier reports through the bundle) and carries `strict`
///   instead.
/// - `diagnostics` — the rendered [`DiagnosticBundle`] for that same failure.
///
/// The invariant that matters: `diagnostics` is *derived from* `error`, so the
/// two can never describe different failures. Variants whose bundle takes real
/// work to build expose a constructor ([`CompilerError::import`],
/// [`CompilerError::missing_root`], [`CompilerError::codegen_wasm`]) — prefer
/// them over building the variant by hand, which is how the two fields drift
/// apart.
#[derive(Debug)]
pub enum CompilerError {
    /// Import resolution/read failure before parse completion.
    ///
    /// Carries the structured `FRS-SRC-*` bundle built by
    /// [`SourceReaderError::to_diagnostics`]; build it with
    /// [`CompilerError::import`] rather than constructing the variant directly,
    /// so the bundle and the error can never disagree.
    ///
    /// The reader error is boxed because it is by far the widest payload in
    /// this enum, and `CompilerError` is returned by value from every facade
    /// entry point — see `compiler_error_stays_narrow_enough_for_every_platform`.
    Import(Box<SourceReaderError>, DiagnosticBundle),
    /// Parse output did not expose a root node.
    ///
    /// Build with [`CompilerError::missing_root`] so the bundle is attached.
    MissingRoot {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// `-e` expansion could not serialize the evaluated program.
    Expand {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// What blocked serialization, carried on the variant so the `Display`
        /// form is actionable for callers that only propagate a message.
        reason: Box<str>,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Parse failed (`errors` or `recoveries` present).
    Parse {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Number of hard parse errors reported by the parser.
        parse_errors: usize,
        /// Number of error recoveries the parser performed.
        recoveries: u32,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Eval stage failed while reducing boxes.
    Eval {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: Box<eval::EvalError>,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Propagate stage failed while lowering boxes to signals.
    Propagate {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: PropagateError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Two or more UI controls the interface shows claim the same runtime
    /// address.
    ///
    /// Found by the transform's fast lane once dead widgets are pruned
    /// (`SignalFirErrorCode::UiDuplicatePath`) and rendered by
    /// `ui_paths::ui_layout_error`, which derives the bundle from the same
    /// conflict list it stores here so the two cannot disagree.
    UiLayout {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Every address claimed more than once, ordered by address.
        conflicts: Vec<ui::DuplicateControlPath>,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Signal type validation failed after propagation.
    Type {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: Box<InferenceError>,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Execution-option request (`-ec`/`-os`) rejected by the backend
    /// capability model before any parsing or lowering work.
    ExecutionOptions {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: crate::execution::ExecutionOptionsError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Transform stage failed while lowering signals to FIR.
    Transform {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: Box<SignalFirError>,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// FIR verifier rejected a lowered FIR module before backend codegen.
    FirVerify {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Whether warnings were fatal (`--fir-verify-strict`).
        strict: bool,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// C++ backend emission failed from FIR.
    CodegenCpp {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: CppCodegenError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// C backend emission failed from FIR.
    CodegenC {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: CCodegenError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Julia backend emission failed from FIR.
    CodegenJulia {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: JuliaCodegenError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Mojo backend emission failed from FIR.
    CodegenMojo {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: MojoCodegenError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// AssemblyScript backend emission failed from FIR.
    CodegenAsc {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: AscCodegenError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Codebox (RNBO) backend emission failed from FIR.
    CodegenCodebox {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: CodeboxCodegenError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Cmajor backend emission failed from FIR.
    CodegenCmajor {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: CmajorCodegenError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Rust backend emission failed from FIR.
    CodegenRust {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: RustCodegenError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// Interpreter backend emission failed from FIR.
    CodegenInterp {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: InterpCodegenError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    #[cfg(not(target_arch = "wasm32"))]
    /// Cranelift JIT backend emission failed from FIR.
    CodegenCranelift {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: CraneliftBackendError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
    /// WASM backend emission failed from FIR.
    CodegenWasm {
        /// Program provenance; see the shared field convention.
        source: Box<str>,
        /// Typed error from the stage that failed.
        error: WasmBackendError,
        /// Rendered diagnostics for this failure.
        diagnostics: DiagnosticBundle,
    },
}

impl std::fmt::Display for CompilerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Import(err, _) => write!(f, "{err}"),
            Self::MissingRoot { source, .. } => write!(f, "parse returned no root for {source}"),
            Self::Expand { source, reason, .. } => {
                write!(f, "cannot expand {source}: {reason}")
            }
            Self::Parse {
                source,
                parse_errors,
                recoveries,
                diagnostics,
            } => write!(
                f,
                "parse failed for {source}: errors={parse_errors}, recoveries={recoveries}, diagnostics={}",
                diagnostics.len()
            ),
            Self::ExecutionOptions { source, error, .. } => {
                write!(f, "execution options rejected for {source}: {error}")
            }
            Self::Eval { source, error, .. } => {
                write!(f, "evaluation failed for {source}: {error}")
            }
            Self::Propagate { source, error, .. } => {
                write!(f, "propagation failed for {source}: {error}")
            }
            Self::UiLayout {
                source, conflicts, ..
            } => write!(
                f,
                "UI layout rejected for {source}: {} duplicated control path(s)",
                conflicts.len()
            ),
            Self::Type { source, error, .. } => {
                write!(f, "type validation failed for {source}: {error}")
            }
            Self::Transform { source, error, .. } => {
                write!(f, "transform failed for {source}: {error}")
            }
            Self::FirVerify {
                source,
                strict,
                diagnostics,
            } => write!(
                f,
                "FIR verification failed for {source}{}: diagnostics={}",
                if *strict { " (strict mode)" } else { "" },
                diagnostics.len()
            ),
            Self::CodegenCpp { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            Self::CodegenC { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            Self::CodegenJulia { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            Self::CodegenMojo { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            Self::CodegenAsc { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            Self::CodegenCodebox { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            Self::CodegenCmajor { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            Self::CodegenRust { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            Self::CodegenInterp { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            #[cfg(not(target_arch = "wasm32"))]
            Self::CodegenCranelift { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
            Self::CodegenWasm { source, error, .. } => {
                write!(f, "code generation failed for {source}: {error}")
            }
        }
    }
}

impl std::error::Error for CompilerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Import(error, _) => Some(error.as_ref()),
            // Expansion failures are self-describing: the reason lives in the
            // diagnostic, not in a wrapped error.
            Self::Expand { .. } => None,
            Self::Eval { error, .. } => Some(error.as_ref()),
            Self::Propagate { error, .. } => Some(error),
            Self::Type { error, .. } => Some(error.as_ref()),
            Self::ExecutionOptions { error, .. } => Some(error),
            Self::Transform { error, .. } => Some(error.as_ref()),
            Self::CodegenCpp { error, .. } => Some(error),
            Self::CodegenC { error, .. } => Some(error),
            Self::CodegenJulia { error, .. } => Some(error),
            Self::CodegenMojo { error, .. } => Some(error),
            Self::CodegenAsc { error, .. } => Some(error),
            Self::CodegenCodebox { error, .. } => Some(error),
            Self::CodegenCmajor { error, .. } => Some(error),
            Self::CodegenRust { error, .. } => Some(error),
            Self::CodegenInterp { error, .. } => Some(error),
            #[cfg(not(target_arch = "wasm32"))]
            Self::CodegenCranelift { error, .. } => Some(error),
            Self::CodegenWasm { error, .. } => Some(error),
            Self::MissingRoot { .. }
            | Self::Parse { .. }
            | Self::UiLayout { .. }
            | Self::FirVerify { .. } => None,
        }
    }
}

impl CompilerError {
    /// Attaches the immutable compilation snapshots to an already classified
    /// pipeline failure without changing its typed error or v1 JSON fields.
    fn with_source_map(mut self, source_map: SourceMap) -> Self {
        let diagnostics = match &mut self {
            Self::Import(_, diagnostics)
            | Self::Parse { diagnostics, .. }
            | Self::Eval { diagnostics, .. }
            | Self::Propagate { diagnostics, .. }
            | Self::UiLayout { diagnostics, .. }
            | Self::Type { diagnostics, .. }
            | Self::Transform { diagnostics, .. }
            | Self::ExecutionOptions { diagnostics, .. }
            | Self::CodegenCpp { diagnostics, .. }
            | Self::CodegenC { diagnostics, .. }
            | Self::CodegenJulia { diagnostics, .. }
            | Self::CodegenMojo { diagnostics, .. }
            | Self::CodegenAsc { diagnostics, .. }
            | Self::CodegenCodebox { diagnostics, .. }
            | Self::CodegenCmajor { diagnostics, .. }
            | Self::CodegenRust { diagnostics, .. }
            | Self::CodegenInterp { diagnostics, .. }
            | Self::CodegenWasm { diagnostics, .. }
            | Self::MissingRoot { diagnostics, .. }
            | Self::Expand { diagnostics, .. }
            | Self::FirVerify { diagnostics, .. } => diagnostics,
            #[cfg(not(target_arch = "wasm32"))]
            Self::CodegenCranelift { diagnostics, .. } => diagnostics,
        };
        diagnostics.set_source_map(source_map);
        self
    }

    /// Builds an [`CompilerError::Import`] with its structured `FRS-SRC-*`
    /// bundle attached.
    #[must_use]
    pub fn import(err: SourceReaderError) -> Self {
        let mut diagnostics = DiagnosticBundle::new();
        for diagnostic in err.to_diagnostics().as_slice() {
            diagnostics.push(add_import_guidance(diagnostic.clone(), &err));
        }
        Self::Import(Box::new(err), diagnostics)
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Builds the [`CompilerError::CodegenCranelift`] of a Cranelift backend
    /// failure on `source`, with the `FRS-CODEGEN-0001` diagnostic the CLI
    /// reports (`detail_code` the backend's `FRS-CGEN-CLIF-*` code).
    ///
    /// For the embedding layers, which compile FIR to Cranelift themselves:
    /// the C factory constructors publish its diagnostics-v2 report. The
    /// backend's errors name no FIR node, so the error carries no source
    /// label, through the CLI either.
    #[must_use]
    pub fn from_cranelift_backend(source: &str, error: CraneliftBackendError) -> Self {
        Self::CodegenCranelift {
            source: source.into(),
            diagnostics: Self::cranelift_backend_diagnostics(source, &error),
            error,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// The diagnostics of a Cranelift backend failure, before any FIR trace.
    pub(crate) fn cranelift_backend_diagnostics(
        source: &str,
        error: &CraneliftBackendError,
    ) -> DiagnosticBundle {
        Self::codegen_diagnostics(
            source,
            "cranelift",
            error.code.as_str(),
            &error.message,
            DiagnosticCategory::UnsupportedFeature,
        )
    }

    /// Builds the `FRS-CODEGEN-0001` bundle for one backend emission failure.
    ///
    /// `backend` is the `-lang` name (`cpp`, `c`, `julia`, `interp`, `wasm`),
    /// `backend_code` the backend's own stable `FRS-CGEN-<LANG>-NNNN` code, and
    /// `message` its text without the bracketed code prefix.
    ///
    /// The backend code travels as the typed `detail_code` and `codegen_code`
    /// fact rather than becoming its own top-level `FRS-*` code. Backends
    /// already own that taxonomy, and duplicating it here would create two
    /// competing schemes for the same events.
    fn codegen_diagnostics(
        source: &str,
        backend: &str,
        backend_code: &str,
        message: &str,
        category: DiagnosticCategory,
    ) -> DiagnosticBundle {
        let mut bundle = DiagnosticBundle::new();
        let mut diagnostic = Diagnostic::new(
            Severity::Error,
            Stage::Codegen,
            diagnostics::codes::CODEGEN_EMISSION_FAILED,
            format!("{backend} backend code generation failed: {message}"),
        )
        .with_category(category)
        .with_detail_code(backend_code)
        .with_fact("backend", backend)
        .with_fact("source", source)
        .with_fact("codegen_code", backend_code);
        diagnostic = match category {
            DiagnosticCategory::UnsupportedFeature => diagnostic
                .with_help("this backend does not support the generated construct")
                .with_help("try another `-lang` backend or rewrite the reported Faust construct"),
            DiagnosticCategory::CompilerBug => diagnostic
                .with_help("this is an internal compiler invariant failure, not a DSP syntax error")
                .with_help("report a minimal reproducer with the backend and detail code"),
            _ => diagnostic,
        };
        bundle.push(diagnostic);
        bundle
    }

    /// Builds a [`CompilerError::CodegenWasm`] with its `FRS-CODEGEN-0001`
    /// bundle attached.
    #[must_use]
    pub fn codegen_wasm(source: &str, error: WasmBackendError) -> Self {
        let diagnostics = Self::codegen_diagnostics(
            source,
            "wasm",
            error.code().as_str(),
            error.message(),
            DiagnosticCategory::UnsupportedFeature,
        );
        Self::CodegenWasm {
            source: source.into(),
            error,
            diagnostics,
        }
    }

    /// Builds a [`CompilerError::MissingRoot`] with its bundle attached.
    ///
    /// Internal invariant guard: a parse that reports no errors always exposes
    /// a root, so reaching this means a compiler bug rather than bad DSP input
    /// (an empty file, for instance, fails later with `FRS-EVAL-0001`).
    #[must_use]
    pub fn missing_root(source: &str) -> Self {
        let mut diagnostics = DiagnosticBundle::new();
        diagnostics.push(
            Diagnostic::new(
                Severity::Error,
                Stage::Compiler,
                diagnostics::codes::COMP_MISSING_ROOT,
                format!("parse returned no root for {source}"),
            )
            .with_note("the parser reported no errors yet exposed no root node")
            .with_note("this indicates a compiler bug, not a DSP mistake")
            .with_help("please report this with the input DSP"),
        );
        Self::MissingRoot {
            source: source.into(),
            diagnostics,
        }
    }

    /// Builds the error raised when `-e` cannot serialize a program.
    ///
    /// The message states what blocked serialization; the notes say why the
    /// expansion refuses to emit anything rather than approximate.
    #[must_use]
    pub fn expand_failed(source: &str, reason: impl std::fmt::Display) -> Self {
        let reason = reason.to_string();
        let mut diagnostics = DiagnosticBundle::new();
        diagnostics.push(
            Diagnostic::new(
                Severity::Error,
                Stage::Compiler,
                diagnostics::codes::COMP_EXPAND_FAILED,
                format!("cannot expand {source}: {reason}"),
            )
            .with_note("expansion must produce a DSP that compiles on its own")
            .with_help("compile the program normally to see the underlying error"),
        );
        Self::Expand {
            source: source.into(),
            reason: reason.into(),
            diagnostics,
        }
    }

    /// Returns the structured diagnostics carried by this error.
    ///
    /// The exhaustive match is deliberate: adding a variant without a bundle
    /// becomes a compile error instead of silently reaching an unstructured
    /// renderer fallback.
    #[must_use]
    pub fn diagnostic_bundle(&self) -> &DiagnosticBundle {
        match self {
            Self::Parse { diagnostics, .. } => diagnostics,
            Self::Eval { diagnostics, .. } => diagnostics,
            Self::Propagate { diagnostics, .. } => diagnostics,
            Self::UiLayout { diagnostics, .. } => diagnostics,
            Self::Type { diagnostics, .. } => diagnostics,
            Self::Transform { diagnostics, .. } => diagnostics,
            Self::Expand { diagnostics, .. } => diagnostics,
            Self::ExecutionOptions { diagnostics, .. } => diagnostics,
            Self::FirVerify { diagnostics, .. } => diagnostics,
            Self::Import(_, diagnostics) => diagnostics,
            Self::CodegenCpp { diagnostics, .. } => diagnostics,
            Self::CodegenC { diagnostics, .. } => diagnostics,
            Self::CodegenJulia { diagnostics, .. } => diagnostics,
            Self::CodegenMojo { diagnostics, .. } => diagnostics,
            Self::CodegenAsc { diagnostics, .. } => diagnostics,
            Self::CodegenCodebox { diagnostics, .. } => diagnostics,
            Self::CodegenCmajor { diagnostics, .. } => diagnostics,
            Self::CodegenRust { diagnostics, .. } => diagnostics,
            Self::CodegenInterp { diagnostics, .. } => diagnostics,
            #[cfg(not(target_arch = "wasm32"))]
            Self::CodegenCranelift { diagnostics, .. } => diagnostics,
            Self::CodegenWasm { diagnostics, .. } => diagnostics,
            Self::MissingRoot { diagnostics, .. } => diagnostics,
        }
    }

    /// Every diagnostic of this error rendered for a terminal (location,
    /// source snippet, notes, fixes), at the default verbosity and with
    /// absolute paths: what the `faust-rs` binary prints under
    /// `--error-format human` below its one-line summary.
    ///
    /// The FFI layers hand it to hosts that ask for more than the summary
    /// their 4096-byte `error_msg` buffer receives.
    #[must_use]
    pub fn rendered_diagnostics(&self) -> String {
        diagnostics_human::format_bundle(
            self.diagnostic_bundle(),
            diagnostics_human::HumanRenderOptions::default(),
        )
    }

    /// This error as the complete diagnostics-v2 JSON report the native FFI
    /// surfaces hand to their hosts: every label, fact, trace, fix and note,
    /// the text of in-memory sources, and `request.backend` naming the
    /// surface that failed. The field set is the one the WebAssembly bindings
    /// return; the document carries its own `schema_version`.
    #[must_use]
    pub fn diagnostics_report_json(&self, backend: &str) -> String {
        ffi_diagnostics_report(self.diagnostic_bundle(), backend)
    }

    /// Compatibility wrapper for callers that still expect an optional bundle.
    #[deprecated(since = "0.5.0", note = "use diagnostic_bundle()")]
    #[must_use]
    pub fn diagnostics(&self) -> Option<&DiagnosticBundle> {
        Some(self.diagnostic_bundle())
    }
}

#[cfg(test)]
mod tests;
