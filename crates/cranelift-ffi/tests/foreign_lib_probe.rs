//! `faustprobe --foreign-lib`, phase J4 of
//! `porting/nffunction-jit-support-plan-2026-11-28-en.md` (decision D2(a)).
//!
//! A tiny adapter (an `nffunction` in both precisions and an `ffunction`) is
//! built as a shared library with the system C compiler, when there is one
//! (`CC`, else `cc`), as `crates/compiler/tests/nffunction.rs` builds its
//! generated code; without one the tests say so and return. The probe loads
//! the library and binds the program's foreign functions it exports, and the
//! outputs are the adapter's own arithmetic, bit for bit.

use std::path::{Path, PathBuf};
use std::process::Command;

const ADAPTER: &str = "\
void flib_sumdiff(const float* in, float* out) { out[0] = in[0] + in[1]; out[1] = in[0] - in[1]; out[2] = in[0] * in[1]; }\n\
void flib_sumdiffd(const double* in, double* out) { out[0] = in[0] + in[1]; out[1] = in[0] - in[1]; out[2] = in[0] * in[1]; }\n\
float flib_add_one(float x) { return x + 1.0f; }\n\
double flib_add_oned(double x) { return x + 1.0; }\n";

/// An `nffunction` and an `ffunction` from the same library: three inputs,
/// four outputs.
const PROGRAM: &str = "nf = nffunction((float[3]) flib_sumdiff|flib_sumdiffd(float[2]), \"nf.h\", \"\");\n\
    one = ffunction(float flib_add_one|flib_add_oned(float), \"nf.h\", \"\");\n\
    process = nf, (_ : one);\n";

fn work_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "faustprobe-foreign-lib-{name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("work dir");
    dir
}

/// Builds the adapter as a shared library in `dir`; `None` without a C
/// compiler.
fn build_adapter(dir: &Path) -> Option<PathBuf> {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let available = Command::new(&cc)
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !available {
        eprintln!("no C compiler (`{cc}`): the --foreign-lib tests are skipped");
        return None;
    }
    let source = dir.join("flib.c");
    std::fs::write(&source, ADAPTER).expect("write adapter");
    let library = dir.join(format!(
        "{}flib{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let status = Command::new(&cc)
        .args(["-shared", "-fPIC", "-O2"])
        .arg(&source)
        .arg("-o")
        .arg(&library)
        .status()
        .expect("run the C compiler");
    assert!(status.success(), "the adapter builds");
    Some(library)
}

fn faustprobe(args: &[&str], library: Option<&Path>, dsp: &Path) -> (bool, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_faustprobe"));
    if let Some(library) = library {
        command.arg("--foreign-lib").arg(library);
    }
    let output = command
        .args(args)
        .arg(dsp)
        .output()
        .expect("run faustprobe");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The CSV rows of a render: one `Vec` of output values per frame.
fn rows(stdout: &str) -> Vec<Vec<f64>> {
    stdout
        .lines()
        .filter(|line| line.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|line| {
            line.split(',')
                .skip(1)
                .map(|value| value.parse().expect("a number"))
                .collect()
        })
        .collect()
}

fn check_engine(engine: &str) {
    let dir = work_dir(engine);
    let Some(library) = build_adapter(&dir) else {
        return;
    };
    let dsp = dir.join("p.dsp");
    std::fs::write(&dsp, PROGRAM).expect("write dsp");
    for precision in ["--single", "--double"] {
        // DC: a = b = x = 1.
        let (ok, stdout, stderr) = faustprobe(
            &["--engine", engine, precision, "--in", "dc", "-n", "3"],
            Some(&library),
            &dsp,
        );
        assert!(ok, "{engine} {precision}: {stderr}");
        assert_eq!(
            rows(&stdout),
            vec![vec![2.0, 0.0, 1.0, 2.0]; 3],
            "{engine} {precision}: {stdout}"
        );
        // An impulse on input 0 only: nf(1, 0) then nf(0, 0); one(0) = 1.
        let (ok, stdout, stderr) = faustprobe(
            &[
                "--engine",
                engine,
                precision,
                "--in",
                "impulse:0",
                "-n",
                "2",
            ],
            Some(&library),
            &dsp,
        );
        assert!(ok, "{engine} {precision}: {stderr}");
        assert_eq!(
            rows(&stdout),
            vec![vec![1.0, 1.0, 0.0, 1.0], vec![0.0, 0.0, 0.0, 1.0]],
            "{engine} {precision}: {stdout}"
        );
    }

    // Without the library: the JIT's own refusal.
    let (ok, _, stderr) = faustprobe(&["--engine", engine, "-n", "1"], None, &dsp);
    assert!(!ok);
    assert!(
        stderr.contains("`flib_sumdiff` has no host function"),
        "{stderr}"
    );

    // A name the library does not export: reported with the libraries
    // searched, then the JIT's refusal.
    let missing = dir.join("m.dsp");
    std::fs::write(
        &missing,
        "process = nffunction((float[3]) flib_missing|flib_missingd(float[2]), \"nf.h\", \"\");\n",
    )
    .expect("write dsp");
    let (ok, _, stderr) = faustprobe(&["--engine", engine, "-n", "1"], Some(&library), &missing);
    assert!(!ok);
    assert!(
        stderr.contains("`flib_missing` is in none of the --foreign-lib libraries")
            && stderr.contains(&library.display().to_string()),
        "{stderr}"
    );
    assert!(
        stderr.contains("`flib_missing` has no host function"),
        "{stderr}"
    );

    // A library that does not load.
    let (ok, _, stderr) = faustprobe(
        &["--engine", engine, "-n", "1"],
        Some(&dir.join("no_such_library.so")),
        &dsp,
    );
    assert!(!ok);
    assert!(stderr.contains("--foreign-lib"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cranelift_runs_the_foreign_functions_of_a_library() {
    check_engine("cranelift");
}

#[cfg(feature = "llvm")]
#[test]
fn llvm_runs_the_foreign_functions_of_a_library() {
    check_engine("llvm");
}

/// The names a host binds are both precisions', read from the signals.
#[test]
fn the_foreign_names_of_a_program_are_both_precisions() {
    let output = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| {
            compiler::Compiler::new()
                .compile_source_to_signals("p.dsp", PROGRAM)
                .expect("front end")
        })
        .expect("thread")
        .join()
        .expect("worker");
    assert_eq!(
        compiler::execution::foreign_function_names(&output.parse.state.arena, &output.signals),
        [
            "flib_add_one",
            "flib_add_oned",
            "flib_sumdiff",
            "flib_sumdiffd"
        ]
    );
}
