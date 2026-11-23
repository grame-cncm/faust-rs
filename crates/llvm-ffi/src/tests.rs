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
