//! `faust-rs -lang llvm`, the `faust-rs` of this crate (decision D1, plan
//! §7.10): IR text on stdout, bitcode in an `-o` file, as C++ `faust -lang
//! llvm`, both loadable by the phase L4 readers.

#![cfg(feature = "llvm")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use llvm_ffi::{LlvmCompileOptions, LlvmDspFactory};

const PROGRAM: &str = r#"
declare name "clillvm";
ramp = +(1) ~ _ : -(1);
process = _ <: @(100) * hslider("g", 0.5, 0, 1, 0.01),
               rdtable(32, float(ramp) * 0.2 : sin, int(abs(_ * 10.0)) % 32) :> _;
"#;

fn faust_rs(args: &[&str], dsp: &Path) -> Output {
    Command::new(PathBuf::from(env!("CARGO_BIN_EXE_faust-rs")))
        .args(args)
        .arg(dsp)
        .output()
        .expect("run faust-rs")
}

fn render(factory: &LlvmDspFactory) -> Vec<f32> {
    let mut dsp = factory.create_instance().expect("instance");
    dsp.init(48_000);
    let input: Vec<f32> = (0..1024).map(|i| ((i % 19) as f32 / 19.0) - 0.5).collect();
    let mut output = vec![0.0_f32; 1024];
    dsp.compute(1024, &[&input], &mut [&mut output])
        .expect("compute");
    output
}

#[test]
fn lang_llvm_writes_ir_to_stdout_and_bitcode_to_a_file() {
    let dir = std::env::temp_dir().join(format!("faust-rs-llvm-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let dsp = dir.join("clillvm.dsp");
    std::fs::write(&dsp, PROGRAM).expect("write");
    let reference = {
        let source = PROGRAM.to_owned();
        let factory = std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || LlvmDspFactory::from_source("clillvm.dsp", &source, &[], 3))
            .expect("thread")
            .join()
            .expect("worker")
            .expect("compile");
        render(&factory)
    };
    let options = LlvmCompileOptions::default();

    let text = faust_rs(&["-lang", "llvm"], &dsp);
    assert!(
        text.status.success(),
        "{}",
        String::from_utf8_lossy(&text.stderr)
    );
    let ir = String::from_utf8(text.stdout).expect("IR text");
    assert!(ir.contains("define void @computeclillvm("), "{ir}");
    assert_eq!(
        render(&LlvmDspFactory::read_ir(&ir, &options).expect("read IR")),
        reference
    );

    let bc = dir.join("clillvm.bc");
    let binary = faust_rs(&["-lang", "llvm", "-o", bc.to_str().unwrap()], &dsp);
    assert!(
        binary.status.success(),
        "{}",
        String::from_utf8_lossy(&binary.stderr)
    );
    assert!(binary.stdout.is_empty());
    let bitcode = std::fs::read(&bc).expect("bitcode file");
    assert_eq!(
        render(&LlvmDspFactory::read_bitcode(&bitcode, &options).expect("read bitcode")),
        reference
    );

    // C++ writes bitcode to any `-o` file, whatever its extension.
    let ll = dir.join("clillvm.ll");
    assert!(
        faust_rs(&["-lang", "llvm", "-o", ll.to_str().unwrap()], &dsp)
            .status
            .success()
    );
    assert_eq!(std::fs::read(&ll).expect("file"), bitcode);

    // The rest of the command line is faust-rs's own.
    let cpp = faust_rs(&["-lang", "cpp"], &dsp);
    assert!(String::from_utf8_lossy(&cpp.stdout).contains("class mydsp"));

    // -mem0 factories are not written (phase L4).
    let mem0 = faust_rs(&["-lang", "llvm", "-mem0"], &dsp);
    assert!(!mem0.status.success());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The command line has no host to bind an `nffunction` function (decision
/// D5 of `porting/nffunction-jit-support-plan-2026-11-28-en.md`): refused by
/// name, as `-lang cranelift` refuses it, rather than failing inside the
/// backend.
#[test]
fn lang_llvm_refuses_nffunction_by_name() {
    let dir = std::env::temp_dir().join(format!("faust-rs-llvm-cli-nf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let dsp = dir.join("nf.dsp");
    std::fs::write(
        &dsp,
        "process = nffunction((float[3]) nf_cli|nf_clid(float[2]), \"nf.h\", \"\");\n",
    )
    .expect("write");
    let human = faust_rs(&["-lang", "llvm"], &dsp);
    assert!(!human.status.success());
    let stderr = String::from_utf8_lossy(&human.stderr);
    assert!(
        stderr.contains("'nffunction'")
            && stderr.contains("(got 'llvm')")
            && stderr.contains("the llvm JIT runs it only when embedded"),
        "{stderr}"
    );
    assert!(human.stdout.is_empty(), "no IR is written");
    let json = faust_rs(&["-lang", "llvm", "--error-format", "json"], &dsp);
    assert!(!json.status.success());
    // The JSON report goes to standard output.
    let report: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("one JSON document");
    assert_eq!(
        report["diagnostics"][0]["detail_code"], "FRS-EXEC-NFFUNCTION-BACKEND",
        "{report}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
