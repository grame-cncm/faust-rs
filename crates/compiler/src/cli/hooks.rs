//! Backends a `faust-rs` binary registers beyond those of this crate.
//!
//! `compiler` is a core crate and may not depend on an adapter crate, so a
//! backend that lives in one cannot be called from here directly. The LLVM
//! backend (`crates/llvm-ffi`) is such a backend: its `faust-rs` binary
//! registers an emitter before calling [`super::launch`], and `-lang llvm`
//! calls it (plan `porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md`
//! §7.10, decision D1). The `faust-rs` built from this crate registers
//! nothing, and `-lang llvm` there names the build that has it.

use std::sync::OnceLock;

use fir::{FirId, FirStore};

/// What `-lang llvm` asks of the LLVM emitter.
#[derive(Debug, Clone, Copy)]
pub struct LlvmRequest<'a> {
    /// The FIR the front end produced.
    pub store: &'a FirStore,
    /// Its root module.
    pub module: FirId,
    /// `-double`: the precision the FIR was produced with.
    pub double: bool,
    /// The module as IR text (stdout), else as bitcode (`-o FILE`), as C++
    /// `faust -lang llvm` writes it.
    pub textual: bool,
}

/// Turns a FIR module into LLVM IR text or bitcode.
pub type LlvmEmitter = fn(&LlvmRequest<'_>) -> Result<Vec<u8>, String>;

static LLVM_EMITTER: OnceLock<LlvmEmitter> = OnceLock::new();

/// Registers the emitter `-lang llvm` calls. The first registration wins;
/// `false` when one was already registered.
pub fn register_llvm_emitter(emitter: LlvmEmitter) -> bool {
    LLVM_EMITTER.set(emitter).is_ok()
}

/// The registered LLVM emitter, if this binary has one.
pub fn llvm_emitter() -> Option<LlvmEmitter> {
    LLVM_EMITTER.get().copied()
}

/// What `-lang llvm` says in a `faust-rs` without the LLVM backend.
pub const LLVM_NOT_BUILT: &str = "-lang llvm needs the faust-rs binary built with LLVM: \
     LLVM_SYS_211_PREFIX=/path/to/llvm-21 cargo build --release -p llvm-ffi --features llvm --bin faust-rs";
