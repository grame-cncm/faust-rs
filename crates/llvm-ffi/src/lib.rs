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
//! # Current status: phases L0 to L3b
//! - The `llvm` cargo feature, off by default, links LLVM 21 (`build.rs`) and
//!   compiles the C++ target-initialization shim (`native/shim.cpp`). Without
//!   it the crate is a stub: [`is_available`] is `false` and [`self_test`]
//!   returns [`LlvmError::NotBuilt`].
//! - `LlvmDspFactory` compiles a FIR module, Faust source or a Faust file to
//!   native code (`lower`, `opt`, `jit`); `LlvmDspInstance` drives its
//!   compiled lifecycle and `compute`; `controls()` lists its widgets (`ui`).
//!   The output is bit-identical to the interpreter's on the self-contained
//!   corpus and passes the 133 impulse tests (`impulse-llvm`, plan
//!   §7.2–7.3).
//! - `capi` is the libfaust LLVM C API under its canonical names
//!   (`include/llvm-dsp-c.h`, `include/llvm-dsp.h`), plan §7.4.
//! - `-mem0` (`memory`): tables in storage the host's memory manager
//!   allocates, bound through either entry point (plan §7.5).
//!   Serialization is phase L4.
//!
//! # C++ provenance
//! - Counterpart of `compiler/generator/llvm/` (`llvm_dynamic_dsp_aux.cpp`,
//!   `llvm_instructions.hh`) in the pinned C++ reference. The C++ backend uses
//!   MCJIT; this crate uses ORC `LLJIT`, as onda does (plan §2.6, §3).
//!   API mapping status: per function in
//!   `porting/llvm-dsp-ffi-parity-matrix-en.md`.

#![allow(unsafe_code)] // LLVM C API calls are unsafe foreign calls.
#![allow(non_snake_case)] // The C API keeps the libfaust symbol names.

use std::fmt;

#[cfg(feature = "llvm")]
pub mod capi;
#[cfg(feature = "llvm")]
mod dsp;
#[cfg(feature = "llvm")]
mod jit;
#[cfg(feature = "llvm")]
mod lower;
#[cfg(feature = "llvm")]
mod manifest;
#[cfg(feature = "llvm")]
mod memory;
#[cfg(feature = "llvm")]
mod opt;
#[cfg(feature = "llvm")]
mod serial;
#[cfg(feature = "llvm")]
mod sys;
#[cfg(feature = "llvm")]
mod ui;

#[cfg(feature = "llvm")]
pub use dsp::{LlvmCompileOptions, LlvmDspFactory, LlvmDspInstance};
#[cfg(feature = "llvm")]
pub use serial::emit_for_cli;
#[cfg(feature = "llvm")]
pub use ui::{Control, ControlKind};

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
    /// A FIR construct the backend does not lower (yet). There is no
    /// silent fallback: the factory is refused.
    Unsupported(String),
    /// The Faust compiler rejected the program or its options.
    Frontend(String),
    /// An instance was used against its program (precision, channel count,
    /// buffer length).
    Usage(String),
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
            Self::Unsupported(message) => write!(f, "unsupported by the LLVM backend: {message}"),
            Self::Frontend(message) => f.write_str(message),
            Self::Usage(message) => write!(f, "invalid use of an LLVM DSP instance: {message}"),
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
