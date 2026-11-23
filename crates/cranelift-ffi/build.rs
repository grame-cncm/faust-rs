//! Build script of `cranelift-ffi`: nothing to build, one loader path to set.
//!
//! With the `llvm` feature, faustprobe's `--engine llvm` links `llvm-ffi`,
//! which links a shared LLVM when the installation has one. A shared LLVM
//! outside the loader path (MacPorts, Homebrew, `/usr/lib/llvm-N`) needs an
//! rpath in each binary that loads it, and `llvm-ffi` can set one only for
//! its own targets. It hands its library directory over through its `links`
//! key (`DEP_FAUST_LLVM_LIBDIR`), which this script adds as an rpath to this
//! package's binaries and tests. Nothing is emitted for a static LLVM, or
//! without the feature.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_FEATURE_LLVM").is_none()
        || std::env::var("CARGO_CFG_TARGET_FAMILY").as_deref() != Ok("unix")
    {
        return;
    }
    if let Some(dir) = std::env::var_os("DEP_FAUST_LLVM_LIBDIR") {
        let dir = dir.to_string_lossy();
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,{dir}");
        println!("cargo:rustc-link-arg-tests=-Wl,-rpath,{dir}");
    }
}
