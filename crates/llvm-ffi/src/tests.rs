//! Public-surface tests, in both feature configurations.

use super::*;

#[cfg(not(feature = "llvm"))]
#[test]
fn without_the_feature_the_crate_is_a_stub() {
    assert!(!is_available());
    assert_eq!(llvm_version(), None);
    assert_eq!(self_test(), Err(LlvmError::NotBuilt));
}

#[cfg(feature = "llvm")]
#[test]
fn with_the_feature_llvm_21_jits_on_this_host() {
    assert!(is_available());
    let (major, _, _) = llvm_version().expect("version");
    assert_eq!(major, 21, "build.rs pins LLVM 21");
    self_test().expect("self-test");
}

#[test]
fn errors_render_their_context() {
    let err = LlvmError::Llvm {
        context: "creating the LLJIT engine",
        message: "boom".to_owned(),
    };
    assert_eq!(
        err.to_string(),
        "LLVM error while creating the LLJIT engine: boom"
    );
    assert!(LlvmError::NotBuilt.to_string().contains("`llvm` feature"));
}

#[test]
fn the_memory_manager_header_is_the_cranelift_one() {
    // One ABI, two copies so each include directory stands alone: they must
    // not drift.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let ours = std::fs::read(dir.join("include/faust-memory-manager.h")).expect("ours");
    let theirs = std::fs::read(dir.join("../cranelift-ffi/include/faust-memory-manager.h"))
        .expect("cranelift's");
    assert_eq!(
        ours, theirs,
        "keep the two faust-memory-manager.h identical"
    );
}
