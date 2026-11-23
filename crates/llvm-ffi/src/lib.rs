//! `llvm-ffi` — LLVM ORC JIT backend adapter.
//!
//! # Purpose
//! - Host the faust-rs LLVM backend: FIR → LLVM IR, the ORC `LLJIT` engine,
//!   and eventually the libfaust LLVM C/C++ API (`createCDSPFactoryFromString`,
//!   `llvm_dsp_factory`, ...). The design and its phases L0–L6 are in
//!   `porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md`.
//! - It is an adapter crate because every LLVM C API call is `unsafe`, which
//!   the core crates forbid.
//!
//! # Current status: phase L0 (build skeleton)
//! - The `llvm` cargo feature, off by default, links LLVM 21 (`build.rs`) and
//!   compiles the C++ target-initialization shim (`native/shim.cpp`). Without
//!   it the crate is a stub: [`is_available`] is `false` and [`self_test`]
//!   returns [`LlvmError::NotBuilt`].
//! - [`self_test`] builds `float add(float, float)` with the IR builder,
//!   JIT-compiles it with an ORC `LLJIT` for the host, calls it, and checks
//!   the result: the whole chain later phases rely on (target init, module
//!   for the JIT's triple and data layout, verification, thread-safe module,
//!   symbol lookup, code lifetime tied to the engine).
//! - No FIR lowering and no C API yet; DIFF-GAP-010 is unchanged.
//!
//! # C++ provenance
//! - Counterpart of `compiler/generator/llvm/` (`llvm_dynamic_dsp_aux.cpp`,
//!   `llvm_instructions.hh`) in the pinned C++ reference. The C++ backend uses
//!   MCJIT; this crate uses ORC `LLJIT`, as onda does (plan §2.6, §3).
//!   API mapping status: `deferred` (phase L3).

#![allow(unsafe_code)] // LLVM C API calls are unsafe foreign calls.

use std::fmt;

#[cfg(feature = "llvm")]
mod jit;
#[cfg(feature = "llvm")]
mod sys;

/// Failure of an LLVM backend operation.
#[derive(Debug, Clone, PartialEq)]
pub enum LlvmError {
    /// The crate was built without the `llvm` feature.
    NotBuilt,
    /// The native target could not be initialized; the code says which
    /// step of `native/shim.cpp` failed (1 target, 2 printer, 3 parser).
    TargetInit(i32),
    /// An LLVM call reported an error.
    Llvm {
        /// What was being done.
        context: &'static str,
        /// LLVM's message.
        message: String,
    },
    /// The JIT-compiled self-test function returned a wrong value.
    SelfTestMismatch {
        /// The value `add(1.5, 2.25)` must return.
        expected: f32,
        /// The value it returned.
        actual: f32,
    },
}

impl fmt::Display for LlvmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotBuilt => f.write_str("faust-rs was built without the `llvm` feature"),
            Self::TargetInit(step) => {
                write!(f, "LLVM native target initialization failed (step {step})")
            }
            Self::Llvm { context, message } => write!(f, "LLVM error while {context}: {message}"),
            Self::SelfTestMismatch { expected, actual } => write!(
                f,
                "LLVM JIT self-test returned {actual}, expected {expected}"
            ),
        }
    }
}

impl std::error::Error for LlvmError {}

/// Whether this build links LLVM (the `llvm` feature).
#[must_use]
pub fn is_available() -> bool {
    cfg!(feature = "llvm")
}

/// The version `(major, minor, patch)` of the LLVM library this build runs
/// against, or `None` without the `llvm` feature.
#[must_use]
pub fn llvm_version() -> Option<(u32, u32, u32)> {
    #[cfg(feature = "llvm")]
    {
        Some(sys::version())
    }
    #[cfg(not(feature = "llvm"))]
    {
        None
    }
}

/// Checks that the linked LLVM can JIT-compile and run code on this host.
///
/// Builds `float add(float, float)`, compiles it with a fresh ORC `LLJIT`,
/// and checks that `add(1.5, 2.25) == 3.75`. Safe to call from several
/// threads at once.
///
/// # Errors
///
/// [`LlvmError::NotBuilt`] without the `llvm` feature; otherwise the first
/// failing step (target initialization, engine creation, verification,
/// compilation, lookup) or [`LlvmError::SelfTestMismatch`].
pub fn self_test() -> Result<(), LlvmError> {
    #[cfg(feature = "llvm")]
    {
        jit::self_test()
    }
    #[cfg(not(feature = "llvm"))]
    {
        Err(LlvmError::NotBuilt)
    }
}

#[cfg(test)]
mod tests;
