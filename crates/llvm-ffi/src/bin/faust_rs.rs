//! `faust-rs` with the LLVM backend: `faust-rs -lang llvm`.
//!
//! The whole `faust-rs` command line (`compiler::cli`), plus the LLVM
//! emitter, which `compiler` cannot call itself: it is a core crate, and the
//! backend lives in this adapter crate (plan
//! `porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md` §7.10,
//! decision D1, option b). Every other option behaves as in `compiler`'s
//! `faust-rs`. `-lang llvm` writes the module's IR text on stdout, or its
//! bitcode to the `-o` file, as C++ `faust -lang llvm` does.

// The allocator `compiler`'s `faust-rs` chooses, for the same reason: the
// front end's cost is mostly allocation (see `crates/compiler/src/main.rs`).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    compiler::cli::hooks::register_llvm_emitter(llvm_ffi::emit_for_cli);
    compiler::cli::launch();
}
