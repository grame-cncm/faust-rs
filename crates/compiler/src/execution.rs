//! Declarative backend capability model for the execution options
//! (`-ec` / `--external-control` and `-os` / `--one-sample`).
//!
//! Single source of truth required by the execution-options port plan §4.2
//! (`porting/external-control-one-sample-port-plan-2026-07-23-en.md`): CLI
//! validation, programmatic compilation, diagnostics, and tests all consult
//! this table instead of reconstructing the matrix in scattered `match`
//! statements. Validation runs before expensive parsing/lowering and is also
//! enforced at the per-backend lowering dispatch, so no programmatic entry
//! point can bypass it.
//!
//! Reference behavior at the pinned C++ commit (`8eebea429`, plan §2.1):
//! `-os` is accepted for c/cpp/dlang/cmajor/fir/rust; `-ec` for
//! c/cpp/cmajor/rust. faust-rs additionally accepts `-ec` for the FIR text
//! backend as the approved D1 diagnostic extension. `-os` is rejected in
//! vector mode; unsupported backends must fail with a stable diagnostic
//! rather than silently ignoring a flag.
//!
//! The table also carries a `vector` column, so that a backend whose output is
//! inherently per-sample (codebox) can refuse `-vec` by name instead of
//! emitting scalar code under a flag that asked for something else.

use std::fmt;

use transform::signal_fir::{ComputeMode, ControlRateMode, ProcessingApi};

/// Support level of one execution dimension for one backend (plan §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionCapability {
    /// The flag is rejected for this backend with a capability diagnostic.
    Unsupported,
    /// The flag changes the emitted output shape for this backend.
    Explicit,
    /// The backend's native contract already has a tick/control split; the
    /// flag is accepted as an output-invariant compatibility alias.
    Intrinsic,
}

impl ExecutionCapability {
    /// Whether the flag is accepted (explicitly or intrinsically).
    #[must_use]
    pub fn is_supported(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

/// Execution-option capabilities of one backend (plan §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendExecutionCaps {
    /// Stable backend identifier used in diagnostics (matches `-lang`).
    pub backend: &'static str,
    /// `-ec` / `--external-control` support.
    pub external_control: ExecutionCapability,
    /// `-os` / `--one-sample` support.
    pub one_sample: ExecutionCapability,
    /// Combined `-ec -os` support.
    pub combined: ExecutionCapability,
    /// `-vec` support.
    ///
    /// `Explicit` here means only "validation does not reject `-vec` for this
    /// backend", which is what every pre-codebox row did. It is not a claim
    /// that the emitter has a certified vector lane — that is the scheduling
    /// and vectorization stream's business. `Unsupported` is the load-bearing
    /// value: it is how a backend whose output shape is inherently per-sample
    /// refuses the flag instead of silently emitting scalar code.
    pub vector: ExecutionCapability,
    /// Whether the backend must keep emitting the canonical block `compute`
    /// entry point (empty in one-sample mode) so the ordinary DSP interface
    /// stays satisfied.
    ///
    /// Enforced against the emitted output by
    /// `canonical_compute_matches_every_capability_row` in
    /// `crates/compiler/tests/execution_options.rs`, which is driven by this
    /// table: a row added here with `one_sample` support must state what its
    /// canonical `compute` looks like, or that test fails closed.
    pub canonical_compute_required: bool,
}

/// One row per active `-lang` backend. Scaffolded backends get
/// rows when they become active, initialized from plan §5.8.
const BACKEND_CAPS: &[BackendExecutionCaps] = &[
    BackendExecutionCaps {
        backend: "c",
        external_control: ExecutionCapability::Explicit,
        one_sample: ExecutionCapability::Explicit,
        combined: ExecutionCapability::Explicit,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    BackendExecutionCaps {
        backend: "cpp",
        external_control: ExecutionCapability::Explicit,
        one_sample: ExecutionCapability::Explicit,
        combined: ExecutionCapability::Explicit,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    BackendExecutionCaps {
        backend: "rust",
        external_control: ExecutionCapability::Explicit,
        one_sample: ExecutionCapability::Explicit,
        combined: ExecutionCapability::Explicit,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    // `-ec` for FIR text is the approved D1 diagnostic extension: FIR is the
    // verified representation every supporting source backend consumes, so
    // observing the external-control shape there is intentional (plan §5.3).
    BackendExecutionCaps {
        backend: "fir",
        external_control: ExecutionCapability::Explicit,
        one_sample: ExecutionCapability::Explicit,
        combined: ExecutionCapability::Explicit,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    BackendExecutionCaps {
        backend: "interp",
        external_control: ExecutionCapability::Unsupported,
        one_sample: ExecutionCapability::Unsupported,
        combined: ExecutionCapability::Unsupported,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    BackendExecutionCaps {
        backend: "cranelift",
        external_control: ExecutionCapability::Unsupported,
        one_sample: ExecutionCapability::Unsupported,
        combined: ExecutionCapability::Unsupported,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    BackendExecutionCaps {
        backend: "wasm",
        external_control: ExecutionCapability::Unsupported,
        one_sample: ExecutionCapability::Unsupported,
        combined: ExecutionCapability::Unsupported,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    BackendExecutionCaps {
        backend: "wast",
        external_control: ExecutionCapability::Unsupported,
        one_sample: ExecutionCapability::Unsupported,
        combined: ExecutionCapability::Unsupported,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    // Plan §5.7 (merged amendment): the AssemblyScript one-sample target.
    // An `adapted` faust-rs contract decision — C++ Faust has no `-os`
    // AssemblyScript reference; the emitted shapes mirror the c/cpp/rust
    // contract over flat StaticArray channels, additive to the block
    // `compute` default.
    BackendExecutionCaps {
        backend: "asc",
        external_control: ExecutionCapability::Explicit,
        one_sample: ExecutionCapability::Explicit,
        combined: ExecutionCapability::Explicit,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    BackendExecutionCaps {
        backend: "julia",
        external_control: ExecutionCapability::Unsupported,
        one_sample: ExecutionCapability::Unsupported,
        combined: ExecutionCapability::Unsupported,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    // `-vec` is accepted and the vector FIR emitted as plain loops: correct,
    // but not SIMD, since Mojo does not autovectorize. C++ Mojo `-vec` emits
    // explicit SIMD and requires `-double` (DIFF-BACK-010); `-ec`/`-os` have
    // no C++ Mojo reference.
    BackendExecutionCaps {
        backend: "mojo",
        external_control: ExecutionCapability::Unsupported,
        one_sample: ExecutionCapability::Unsupported,
        combined: ExecutionCapability::Unsupported,
        vector: ExecutionCapability::Explicit,
        canonical_compute_required: true,
    },
    // Codebox is the one row where the execution options are not a choice.
    // RNBO calls the generated code once per sample and sets controls through
    // `@param` identifiers, so external control and the one-sample API are the
    // target's own contract, not a mode it can be put into. `Intrinsic` says
    // exactly that: passing `-ec`/`-os` or omitting them produces identical
    // output, because `lower_signals_to_codebox` forces both regardless.
    //
    // `-vec` is therefore `Unsupported` rather than ignored. There is no block
    // loop to vectorize, so accepting the flag would emit per-sample code that
    // silently is not what was asked for.
    BackendExecutionCaps {
        backend: "codebox",
        external_control: ExecutionCapability::Intrinsic,
        one_sample: ExecutionCapability::Intrinsic,
        combined: ExecutionCapability::Intrinsic,
        vector: ExecutionCapability::Unsupported,
        // No canonical block `compute`: a codebox file has no DSP class to
        // satisfy, only RNBO's per-sample entry point.
        canonical_compute_required: false,
    },
    // C++ `compileCmajor` forces these same two modes. A Cmajor processor owns
    // a one-sample `main` loop and event-based controls, so flags are accepted
    // compatibility aliases and vector code would contradict the target ABI.
    BackendExecutionCaps {
        backend: "cmajor",
        external_control: ExecutionCapability::Intrinsic,
        one_sample: ExecutionCapability::Intrinsic,
        combined: ExecutionCapability::Intrinsic,
        vector: ExecutionCapability::Unsupported,
        canonical_compute_required: false,
    },
];

/// Returns the capability row for a stable backend identifier.
///
/// Identifiers match the primary `-lang` value (`"c"`, `"cpp"`, `"rust"`,
/// `"fir"`, `"interp"`, `"cranelift"`, `"wasm"`, `"wast"`, `"asc"`,
/// `"julia"`, `"mojo"`, `"codebox"`, `"cmajor"`). Unknown identifiers return `None` so callers fail
/// closed.
#[must_use]
pub fn backend_execution_caps(backend: &str) -> Option<&'static BackendExecutionCaps> {
    BACKEND_CAPS.iter().find(|caps| caps.backend == backend)
}

/// Every capability row, in table order.
///
/// Exposed so contract tests can be *driven by* the table rather than restate
/// the backend list beside it. That is the difference between a row that is
/// documentation and a row that is enforced: with this accessor, adding a
/// backend here obliges the contract tests to account for it, and they fail
/// closed when they cannot.
#[must_use]
pub fn all_backend_execution_caps() -> &'static [BackendExecutionCaps] {
    BACKEND_CAPS
}

/// Backends currently accepting `-os`, for diagnostics.
fn one_sample_backends() -> String {
    supported_list(|caps| caps.one_sample)
}

/// Backends currently accepting `-ec`, for diagnostics.
fn external_control_backends() -> String {
    supported_list(|caps| caps.external_control)
}

fn supported_list(dim: impl Fn(&BackendExecutionCaps) -> ExecutionCapability) -> String {
    let names: Vec<&str> = BACKEND_CAPS
        .iter()
        .filter(|caps| dim(caps).is_supported())
        .map(|caps| caps.backend)
        .collect();
    names.join("', '")
}

/// Typed rejection of an execution-option request (stable diagnostics).
///
/// The messages mirror the pinned C++ compiler's phrasing where a C++
/// equivalent exists, with the backend list driven by the capability table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionOptionsError {
    /// `-os` requested for a backend whose capability is `Unsupported`.
    OneSampleUnsupportedBackend {
        /// The rejected backend identifier.
        backend: String,
    },
    /// `-ec` requested for a backend whose capability is `Unsupported`.
    ExternalControlUnsupportedBackend {
        /// The rejected backend identifier.
        backend: String,
    },
    /// `-os` requested together with vector mode (plan §2.1: scalar only).
    OneSampleWithVectorMode,
    /// `-vec` requested for a backend whose capability is `Unsupported`.
    ///
    /// Distinct from [`Self::OneSampleWithVectorMode`], which is the general
    /// scalar-only rule for `-os`. This one fires for a backend that has no
    /// block loop at all, and so must name the backend rather than blame a
    /// `-os` the caller may never have typed.
    VectorModeUnsupportedBackend {
        /// The rejected backend identifier.
        backend: String,
    },
    /// The program calls an `nffunction`, which only the C and C++ backends
    /// can emit: the others have no ABI for its two array pointers.
    NFFunctionUnsupportedBackend {
        /// The rejected backend identifier.
        backend: String,
    },
    /// The combination is accepted by the capability table but its lowering
    /// has not landed yet (execution-options port phases 2+). Emitting the
    /// classic block output would silently ignore the flag, which the plan
    /// forbids (Phase 1 pass criteria).
    NotYetImplemented {
        /// The backend identifier.
        backend: String,
        /// The accepted-but-pending option spelling (`-ec`, `-os`, `-ec -os`).
        options: &'static str,
    },
    /// `-ftz 2` requested for a backend that does not implement the
    /// real-to-integer bitcast it needs (or, for `interp`, not in double
    /// precision). See [`validate_ftz_mode`].
    FlushToZeroMaskUnsupportedBackend {
        /// The rejected backend identifier.
        backend: String,
    },
}

impl ExecutionOptionsError {
    /// Stable diagnostic code for this rejection.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::OneSampleUnsupportedBackend { .. } => "FRS-EXEC-OS-BACKEND",
            Self::ExternalControlUnsupportedBackend { .. } => "FRS-EXEC-EC-BACKEND",
            Self::OneSampleWithVectorMode => "FRS-EXEC-OS-VECTOR",
            Self::VectorModeUnsupportedBackend { .. } => "FRS-EXEC-VEC-BACKEND",
            Self::NotYetImplemented { .. } => "FRS-EXEC-UNIMPLEMENTED",
            Self::FlushToZeroMaskUnsupportedBackend { .. } => "FRS-EXEC-FTZ2-BACKEND",
            Self::NFFunctionUnsupportedBackend { .. } => "FRS-EXEC-NFFUNCTION-BACKEND",
        }
    }
}

impl fmt::Display for ExecutionOptionsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OneSampleUnsupportedBackend { backend } => write!(
                f,
                "'-os' option can only be used with '{}' backends (got '{backend}')",
                one_sample_backends()
            ),
            Self::ExternalControlUnsupportedBackend { backend } => write!(
                f,
                "'-ec' option can only be used with '{}' backends (got '{backend}')",
                external_control_backends()
            ),
            Self::OneSampleWithVectorMode => {
                write!(f, "'-os' option can only be used in scalar mode")
            }
            Self::VectorModeUnsupportedBackend { backend } => write!(
                f,
                "'-vec' option cannot be used with the '{backend}' backend, \
                 which emits one sample at a time"
            ),
            Self::NFFunctionUnsupportedBackend { backend }
                if matches!(backend.as_str(), "cranelift" | "llvm") =>
            {
                write!(
                    f,
                    "'nffunction' can only be compiled with the 'c' and 'cpp' backends (got '{backend}'); \
                 the {backend} JIT runs it only when embedded, with the function bound by the host"
                )
            }
            Self::NFFunctionUnsupportedBackend { backend } => write!(
                f,
                "'nffunction' can only be compiled with the 'c' and 'cpp' backends (got '{backend}')"
            ),
            Self::NotYetImplemented { backend, options } => write!(
                f,
                "'{options}' is accepted for the '{backend}' backend but its lowering \
                 is not implemented yet (execution-options port in progress)"
            ),
            Self::FlushToZeroMaskUnsupportedBackend { backend } => write!(
                f,
                "'-ftz 2' can only be used with the {} backends, or 'interp' with -single \
                 (got '{backend}')",
                FTZ_MASK_BACKENDS
                    .iter()
                    .map(|name| format!("'{name}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

impl std::error::Error for ExecutionOptionsError {}

/// The backends whose emitter implements the real-to-integer bitcast of
/// `-ftz 2` in both precisions: `float` to `int32`, `double` to `int64`.
///
/// C++ reference (`global.cpp`, fixed for issue #1407): c, cpp, ocpp, llvm,
/// rust, fir and wast/wasm, and interp in single precision only. faust-rs
/// has no `ocpp` nor `llvm` backend, and adds `asc` (as upstream does after
/// #1407) and `cranelift`. `julia`, `mojo`, `codebox` and `cmajor` refuse the
/// bitcast at code generation and are rejected here first.
pub const FTZ_MASK_BACKENDS: &[&str] = &[
    "c",
    "cpp",
    "rust",
    "fir",
    "asc",
    "wasm",
    "wast",
    "cranelift",
];

/// Validates `-ftz` against the backend: `-ftz 2` needs a bitcast that only
/// the [`FTZ_MASK_BACKENDS`] implement in both precisions, and `interp` in
/// single precision (its integer stack is 32-bit). `-ftz 0` and `-ftz 1`
/// are valid everywhere.
///
/// # Errors
/// [`ExecutionOptionsError::FlushToZeroMaskUnsupportedBackend`].
pub fn validate_ftz_mode(
    backend: &str,
    ftz: transform::signal_prepare::FtzMode,
    real_type: transform::signal_fir::RealType,
) -> Result<(), ExecutionOptionsError> {
    use transform::signal_fir::RealType;
    use transform::signal_prepare::FtzMode;
    if ftz != FtzMode::ExponentMask
        || FTZ_MASK_BACKENDS.contains(&backend)
        || (backend == "interp" && real_type == RealType::Float32)
    {
        return Ok(());
    }
    Err(ExecutionOptionsError::FlushToZeroMaskUnsupportedBackend {
        backend: backend.to_owned(),
    })
}

/// Rejects a program that calls an `nffunction` for a backend other than C
/// and C++ (and the FIR dump, which emits nothing executable).
pub fn validate_backend_primitives(
    backend: &str,
    arena: &tlib::TreeArena,
    signals: &[signals::SigId],
) -> Result<(), ExecutionOptionsError> {
    if matches!(backend, "c" | "cpp" | "fir") {
        return Ok(());
    }
    let mut visited = std::collections::HashSet::new();
    let mut stack = signals.to_vec();
    while let Some(sig) = stack.pop() {
        if !visited.insert(sig) {
            continue;
        }
        if matches!(signals::match_sig(arena, sig), signals::SigMatch::NFFun(..)) {
            return Err(ExecutionOptionsError::NFFunctionUnsupportedBackend {
                backend: backend.to_owned(),
            });
        }
        if let Some(children) = arena.children(sig) {
            stack.extend(children.iter().copied());
        }
    }
    Ok(())
}

/// The C symbols of the foreign functions `signals` call, `ffunction` and
/// `nffunction`, for both precisions (the first two names of each
/// declaration: `name_f|name_d`), each once, in a stable order.
///
/// A host that binds foreign functions itself, such as `faustprobe
/// --foreign-lib` (phase J4 of
/// `porting/nffunction-jit-support-plan-2026-11-28-en.md`), looks these up
/// before creating a JIT factory; one run may compile the program in either
/// precision, hence both names. Read from the signals, before the precision
/// picks a name.
#[must_use]
pub fn foreign_function_names(arena: &tlib::TreeArena, signals: &[signals::SigId]) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    let mut visited = std::collections::HashSet::new();
    let mut stack = signals.to_vec();
    let keep = |names: &mut std::collections::BTreeSet<String>, list: &[tlib::TreeId]| {
        for &name in list.iter().take(2) {
            if let Some(text) = tlib::tree_to_str(arena, name)
                && !text.is_empty()
            {
                names.insert(text.to_owned());
            }
        }
    };
    while let Some(sig) = stack.pop() {
        if !visited.insert(sig) {
            continue;
        }
        match signals::match_sig(arena, sig) {
            signals::SigMatch::FFun(ff, _) => {
                // `FFUN(signature, incfile, libfile)`, the signature a list
                // whose second item lists the names.
                if let Some(node) = arena.node(ff)
                    && let tlib::NodeKind::Tag(tag) = node.kind
                    && arena.tag_name(tag) == Some("FFUN")
                    && let Some(signature) = node.children.as_slice().first()
                    && let Some(items) = tlib::list_to_vec(arena, *signature)
                    && let Some(list) = items.get(1).and_then(|l| tlib::list_to_vec(arena, *l))
                {
                    keep(&mut names, &list);
                }
            }
            signals::SigMatch::NFFun(_, ff, _) => {
                if let Some(descriptor) = signals::decode_nffunction(arena, ff) {
                    keep(&mut names, &descriptor.names);
                }
            }
            _ => {}
        }
        if let Some(children) = arena.children(sig) {
            stack.extend(children.iter().copied());
        }
    }
    names.into_iter().collect()
}

/// Whether the FIR `module` calls an `nffunction`: a prototype-only
/// `DeclareFun` of type `void (T*, U*)` among its globals, the declaration
/// the `nffunction` lowering emits for the C-family backends. For a path
/// that has only the FIR, such as `faust-rs -lang llvm`.
///
/// Its only caller is the command line (`cli`), which is not built for
/// `wasm32`; the same gate keeps the `wasm-ffi` build free of a dead-code
/// warning.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn fir_calls_nffunction(store: &fir::FirStore, module: fir::FirId) -> bool {
    use fir::{FirMatch, FirType, match_fir};
    let FirMatch::Module { globals, .. } = match_fir(store, module) else {
        return false;
    };
    let FirMatch::Block(declarations) = match_fir(store, globals) else {
        return false;
    };
    declarations.into_iter().any(|declaration| {
        matches!(
            match_fir(store, declaration),
            FirMatch::DeclareFun {
                body: None,
                typ: FirType::Fun { args, ret },
                ..
            } if *ret == FirType::Void
                && !args.is_empty()
                && args.iter().all(|arg| matches!(arg, FirType::Ptr(_)))
        )
    })
}

/// Validates one execution-option request against the capability table.
///
/// Checks, in order: backend capability for `-os`, backend capability for
/// `-ec`, the `-os`/vector exclusion, then the implementation gate for
/// accepted-but-pending combinations. Returns `Ok(())` when both options are
/// at their defaults, whatever the backend.
pub fn validate_execution_options(
    backend: &str,
    control_rate_mode: ControlRateMode,
    processing_api: ProcessingApi,
    compute_mode: ComputeMode,
) -> Result<(), ExecutionOptionsError> {
    let wants_ec = control_rate_mode.is_external();
    let wants_os = processing_api.is_one_sample();
    // Unknown backend identifiers fail closed as unsupported.
    let caps = backend_execution_caps(backend);
    // Checked before the `-ec`/`-os` early return below: a backend can reject
    // `-vec` on its own, without either of those flags being in play.
    if compute_mode.is_vector() && !caps.is_some_and(|caps| caps.vector.is_supported()) {
        return Err(ExecutionOptionsError::VectorModeUnsupportedBackend {
            backend: backend.to_owned(),
        });
    }
    if !wants_ec && !wants_os {
        return Ok(());
    }
    if wants_os && !caps.is_some_and(|caps| caps.one_sample.is_supported()) {
        return Err(ExecutionOptionsError::OneSampleUnsupportedBackend {
            backend: backend.to_owned(),
        });
    }
    if wants_ec && !caps.is_some_and(|caps| caps.external_control.is_supported()) {
        return Err(ExecutionOptionsError::ExternalControlUnsupportedBackend {
            backend: backend.to_owned(),
        });
    }
    if wants_os && compute_mode.is_vector() {
        return Err(ExecutionOptionsError::OneSampleWithVectorMode);
    }
    // Accepted by the table, but the lowering phases have not landed yet
    // for every backend: fail with a stable diagnostic instead of silently
    // emitting the classic block output. Entries are removed from this list
    // as phases 3-4 land per backend. The FIR text backend dumps the
    // verified module (complete since phase 2); the C and C++ emitters
    // landed in phase 3.
    //
    // Lowering status per backend: scalar landed in phases 2-4
    // (fir: module dump; c/cpp: phase 3; rust: phase 4); vector external
    // control landed in phase 5 with the promoted-control-event certificate
    // (`-os -vec` was already rejected above, so reaching here in vector
    // mode means `-ec -vec`).
    const LOWERING_LANDED: &[&str] = &["fir", "cpp", "c", "rust", "asc", "codebox", "cmajor"];
    if LOWERING_LANDED.contains(&backend) {
        return Ok(());
    }
    let options = match (wants_ec, wants_os) {
        (true, true) => "-ec -os",
        (true, false) => "-ec",
        (false, true) => "-os",
        (false, false) => unreachable!("early-returned above"),
    };
    Err(ExecutionOptionsError::NotYetImplemented {
        backend: backend.to_owned(),
        options,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_BACKENDS: [&str; 13] = [
        "c",
        "cpp",
        "rust",
        "fir",
        "interp",
        "cranelift",
        "wasm",
        "wast",
        "asc",
        "julia",
        "mojo",
        "codebox",
        "cmajor",
    ];

    #[test]
    fn every_active_backend_has_an_explicit_capability_row() {
        for backend in ALL_BACKENDS {
            assert!(
                backend_execution_caps(backend).is_some(),
                "missing capability row for backend '{backend}'"
            );
        }
        assert_eq!(BACKEND_CAPS.len(), ALL_BACKENDS.len());
    }

    #[test]
    fn defaults_pass_for_every_backend_including_unknown() {
        for backend in ALL_BACKENDS.iter().chain(std::iter::once(&"nonsense")) {
            assert_eq!(
                validate_execution_options(
                    backend,
                    ControlRateMode::InlinePerBlock,
                    ProcessingApi::Block,
                    ComputeMode::Scalar,
                ),
                Ok(())
            );
        }
    }

    #[test]
    fn unsupported_backends_reject_each_flag_with_stable_codes() {
        for backend in ["interp", "cranelift", "wasm", "wast", "julia", "mojo"] {
            let os = validate_execution_options(
                backend,
                ControlRateMode::InlinePerBlock,
                ProcessingApi::OneSample,
                ComputeMode::Scalar,
            )
            .unwrap_err();
            assert_eq!(os.code(), "FRS-EXEC-OS-BACKEND", "{backend}");
            let ec = validate_execution_options(
                backend,
                ControlRateMode::External,
                ProcessingApi::Block,
                ComputeMode::Scalar,
            )
            .unwrap_err();
            assert_eq!(ec.code(), "FRS-EXEC-EC-BACKEND", "{backend}");
        }
    }

    #[test]
    fn unknown_backend_fails_closed() {
        let err = validate_execution_options(
            "nonsense",
            ControlRateMode::External,
            ProcessingApi::Block,
            ComputeMode::Scalar,
        )
        .unwrap_err();
        assert_eq!(err.code(), "FRS-EXEC-EC-BACKEND");
    }

    #[test]
    fn one_sample_is_rejected_in_vector_mode_before_the_implementation_gate() {
        let err = validate_execution_options(
            "cpp",
            ControlRateMode::InlinePerBlock,
            ProcessingApi::OneSample,
            ComputeMode::Vector {
                vec_size: 32,
                loop_variant: 0,
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), "FRS-EXEC-OS-VECTOR");
        assert_eq!(
            err.to_string(),
            "'-os' option can only be used in scalar mode"
        );
    }

    /// Per-sample event backends have intrinsic execution options, so every shape — including
    /// the default one, where neither flag was typed — must be accepted. It is
    /// `lower_signals_to_codebox` that then forces both, which is what makes
    /// the four cases produce identical output.
    #[test]
    fn per_sample_backends_accept_every_execution_shape_as_intrinsic() {
        for backend in ["codebox", "cmajor"] {
            for (control, api) in [
                (ControlRateMode::InlinePerBlock, ProcessingApi::Block),
                (ControlRateMode::External, ProcessingApi::Block),
                (ControlRateMode::InlinePerBlock, ProcessingApi::OneSample),
                (ControlRateMode::External, ProcessingApi::OneSample),
            ] {
                assert_eq!(
                    validate_execution_options(backend, control, api, ComputeMode::Scalar),
                    Ok(()),
                    "{backend}: {control:?} / {api:?}"
                );
            }
        }
    }

    /// The whole point of the `vector` column: `-vec` must be refused by name,
    /// not silently downgraded to scalar output. Checked without `-ec`/`-os`
    /// too, since that path used to return early before any backend lookup.
    #[test]
    fn per_sample_backends_reject_vector_mode_by_name() {
        let vector = ComputeMode::Vector {
            vec_size: 32,
            loop_variant: 0,
        };
        for backend in ["codebox", "cmajor"] {
            for (control, api) in [
                (ControlRateMode::InlinePerBlock, ProcessingApi::Block),
                (ControlRateMode::External, ProcessingApi::Block),
            ] {
                let err = validate_execution_options(backend, control, api, vector).unwrap_err();
                assert_eq!(
                    err.code(),
                    "FRS-EXEC-VEC-BACKEND",
                    "{backend}: {control:?} / {api:?}"
                );
                assert!(err.to_string().contains(backend), "{err}");
            }
        }
    }

    /// Every other backend keeps accepting `-vec`: the new column must not have
    /// quietly tightened validation for the ten pre-existing rows.
    #[test]
    fn the_vector_column_leaves_every_other_backend_untouched() {
        let vector = ComputeMode::Vector {
            vec_size: 32,
            loop_variant: 0,
        };
        for backend in ALL_BACKENDS
            .iter()
            .filter(|b| !["codebox", "cmajor"].contains(b))
        {
            assert_eq!(
                validate_execution_options(
                    backend,
                    ControlRateMode::InlinePerBlock,
                    ProcessingApi::Block,
                    vector,
                ),
                Ok(()),
                "{backend}"
            );
        }
    }

    #[test]
    fn scalar_landed_backends_accept_all_execution_shapes() {
        for backend in ["fir", "cpp", "c", "asc"] {
            for (control, api) in [
                (ControlRateMode::External, ProcessingApi::Block),
                (ControlRateMode::InlinePerBlock, ProcessingApi::OneSample),
                (ControlRateMode::External, ProcessingApi::OneSample),
            ] {
                assert_eq!(
                    validate_execution_options(backend, control, api, ComputeMode::Scalar),
                    Ok(()),
                    "{backend}"
                );
            }
        }
    }

    #[test]
    fn fir_backend_accepts_all_execution_shapes() {
        for (control, api) in [
            (ControlRateMode::External, ProcessingApi::Block),
            (ControlRateMode::InlinePerBlock, ProcessingApi::OneSample),
            (ControlRateMode::External, ProcessingApi::OneSample),
        ] {
            assert_eq!(
                validate_execution_options("fir", control, api, ComputeMode::Scalar),
                Ok(())
            );
        }
    }

    #[test]
    fn scalar_accepting_backends_no_longer_hit_the_gate() {
        for backend in ["c", "cpp", "rust", "fir", "asc"] {
            assert_eq!(
                validate_execution_options(
                    backend,
                    ControlRateMode::External,
                    ProcessingApi::OneSample,
                    ComputeMode::Scalar,
                ),
                Ok(()),
                "{backend}"
            );
        }
    }

    #[test]
    #[allow(clippy::never_loop)]
    fn accepted_combinations_hit_the_implementation_gate_for_now() {
        // Empty since phase 4: every capability-accepting backend has its
        // scalar lowering landed. The loop shape is kept so the next backend
        // family (e.g. a future asc one-sample target) can re-enter the gate.
        for backend in [] as [&str; 0] {
            for (control, api, options) in [
                (ControlRateMode::External, ProcessingApi::Block, "-ec"),
                (
                    ControlRateMode::InlinePerBlock,
                    ProcessingApi::OneSample,
                    "-os",
                ),
                (
                    ControlRateMode::External,
                    ProcessingApi::OneSample,
                    "-ec -os",
                ),
            ] {
                let err = validate_execution_options(backend, control, api, ComputeMode::Scalar)
                    .unwrap_err();
                assert_eq!(err.code(), "FRS-EXEC-UNIMPLEMENTED", "{backend} {options}");
                assert!(err.to_string().contains(options), "{backend} {options}");
            }
        }
    }

    #[test]
    fn external_control_is_accepted_in_vector_mode_since_phase_5() {
        for backend in ["cpp", "c", "fir", "rust"] {
            assert_eq!(
                validate_execution_options(
                    backend,
                    ControlRateMode::External,
                    ProcessingApi::Block,
                    ComputeMode::Vector {
                        vec_size: 32,
                        loop_variant: 0,
                    },
                ),
                Ok(()),
                "{backend}"
            );
        }
    }

    #[test]
    fn diagnostic_messages_list_backends_from_the_table() {
        let err = validate_execution_options(
            "julia",
            ControlRateMode::InlinePerBlock,
            ProcessingApi::OneSample,
            ComputeMode::Scalar,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "'-os' option can only be used with 'c', 'cpp', 'rust', 'fir', 'asc', 'codebox', 'cmajor' \
             backends (got 'julia')"
        );
    }
}
