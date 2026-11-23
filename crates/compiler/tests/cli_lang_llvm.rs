//! `-lang llvm` in the `faust-rs` of this crate, which has no LLVM backend
//! (decision D1: the backend lives in `llvm-ffi`, whose own `faust-rs`
//! registers it). The value is accepted by the parser and refused with the
//! build that has it, not with clap's "invalid value".

use std::path::PathBuf;
use std::process::Command;

#[test]
fn the_default_faust_rs_names_the_build_that_has_llvm() {
    let dir = std::env::temp_dir().join(format!("faust-rs-lang-llvm-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let dsp = dir.join("id.dsp");
    std::fs::write(&dsp, "process = _;\n").expect("write");
    let output = Command::new(PathBuf::from(env!("CARGO_BIN_EXE_faust-rs")))
        .args(["-lang", "llvm"])
        .arg(&dsp)
        .output()
        .expect("run faust-rs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("--features llvm --bin faust-rs"),
        "{stderr}"
    );
    assert!(!stderr.contains("invalid value"), "{stderr}");
    assert!(output.stdout.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
