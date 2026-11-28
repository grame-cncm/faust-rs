//! `nffunction`, the external call with N inputs and M outputs
//! (`porting/nffunction-multiple-outputs-proposal-2026-10-08-en.md`).
//!
//! The header and the programs are local to the test. The generated C and
//! C++ are compiled against the repository's minimal architecture
//! (`tests/impulse-tests/archs`) and run, and their outputs compared with a
//! pure Faust program computing the same thing; without a C++ compiler only
//! the text is checked.

use std::path::{Path, PathBuf};
use std::process::Command;

use compiler::{Compiler, ComputeMode, SignalFirLane, VectorFallbackReason, VectorPipelineStatus};

/// Deterministic external functions, in both precisions. `nf_count` keeps a
/// call counter: an instrumentation for the tests, outside the pure contract.
const HEADER: &str = "#ifndef NF_H\n#define NF_H\n\
    static inline void nf_sumdiff(const float* in, float* out) \
    { out[0] = in[0] + in[1]; out[1] = in[0] - in[1]; out[2] = in[0] * in[1]; }\n\
    static inline void nf_sumdiffd(const double* in, double* out) \
    { out[0] = in[0] + in[1]; out[1] = in[0] - in[1]; out[2] = in[0] * in[1]; }\n\
    static inline void nf_iswap(const int* in, int* out) { out[0] = in[1]; out[1] = 2 * in[0]; }\n\
    static int nf_calls = 0;\n\
    static inline void nf_count(const float* in, float* out) \
    { out[0] = (float)(++nf_calls); out[1] = in[0]; }\n\
    static inline void nf_countd(const double* in, double* out) \
    { out[0] = (double)(++nf_calls); out[1] = in[0]; }\n\
    #endif\n";

const SUMDIFF: &str =
    "op = nffunction((float[3]) nf_sumdiff|nf_sumdiffd(float[2]), \"nf.h\", \"\");\n";

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_faust-rs"))
}

fn arch_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/impulse-tests/archs")
}

/// A fresh directory holding `nf.h`.
fn work_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("faust_rs_nf_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join("nf.h"), HEADER).expect("write header");
    dir
}

/// Runs faust-rs on `source` for `lang` with `extra` flags.
fn run_faust(
    dir: &Path,
    stem: &str,
    source: &str,
    lang: &str,
    extra: &[&str],
) -> (bool, String, PathBuf) {
    let dsp = dir.join(format!("{stem}.dsp"));
    std::fs::write(&dsp, source).expect("write dsp");
    let out = dir.join(format!("{stem}.{lang}"));
    let output = Command::new(bin_path())
        .arg(&dsp)
        .args(["-lang", lang])
        .args(extra)
        .arg("-o")
        .arg(&out)
        .output()
        .expect("run faust-rs");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        out,
    )
}

/// Generates `lang` code, which must succeed, and returns its path.
fn generate(dir: &Path, stem: &str, source: &str, lang: &str, extra: &[&str]) -> PathBuf {
    let (ok, stderr, out) = run_faust(dir, stem, source, lang, extra);
    assert!(ok, "{stem} -lang {lang}: {stderr}");
    out
}

fn cxx() -> Option<String> {
    let candidate = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
    Command::new(&candidate)
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|_| candidate)
}

/// A driver around the generated class (C++) or functions (C): input `c` is
/// `0.25 * (i + 1) + c` at frame `i`, sixteen frames, every output printed.
fn driver(lang: &str) -> &'static str {
    if lang == "cpp" {
        "#include <cstdio>\n#include <vector>\n#include \"faust_minimal.h\"\n#include GENERATED\n\
         int main() {\n  mydsp d; d.init(48000);\n\
         int ni = d.getNumInputs(), no = d.getNumOutputs(); const int n = 16;\n\
         std::vector<std::vector<FAUSTFLOAT>> in(ni, std::vector<FAUSTFLOAT>(n, 0)), out(no, std::vector<FAUSTFLOAT>(n, 0));\n\
         for (int c = 0; c < ni; c++) for (int i = 0; i < n; i++) in[c][i] = FAUSTFLOAT(0.25 * (i + 1) + c);\n\
         std::vector<FAUSTFLOAT*> ip, op;\n\
         for (auto& c : in) ip.push_back(c.data());\n\
         for (auto& c : out) op.push_back(c.data());\n\
         d.compute(n, ip.data(), op.data());\n\
         for (int i = 0; i < n; i++) { for (int c = 0; c < no; c++) printf(\"%g \", (double)out[c][i]); printf(\"\\n\"); }\n}\n"
    } else {
        "#include <cstdio>\n#include <vector>\n#include \"faust_minimal_cglue.h\"\n#include GENERATED\n\
         int main() {\n  mydsp* d = newmydsp(); initmydsp(d, 48000);\n\
         int ni = getNumInputsmydsp(d), no = getNumOutputsmydsp(d); const int n = 16;\n\
         std::vector<std::vector<FAUSTFLOAT>> in(ni, std::vector<FAUSTFLOAT>(n, 0)), out(no, std::vector<FAUSTFLOAT>(n, 0));\n\
         for (int c = 0; c < ni; c++) for (int i = 0; i < n; i++) in[c][i] = FAUSTFLOAT(0.25 * (i + 1) + c);\n\
         std::vector<FAUSTFLOAT*> ip, op;\n\
         for (auto& c : in) ip.push_back(c.data());\n\
         for (auto& c : out) op.push_back(c.data());\n\
         computemydsp(d, n, ip.data(), op.data());\n\
         for (int i = 0; i < n; i++) { for (int c = 0; c < no; c++) printf(\"%g \", (double)out[c][i]); printf(\"\\n\"); }\n\
         deletemydsp(d);\n}\n"
    }
}

/// Builds the generated file with the driver and returns its output; `None`
/// without a C++ compiler.
fn build_and_run(dir: &Path, generated: &Path, lang: &str) -> Option<String> {
    let cxx = cxx()?;
    let stem = generated
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let main = dir.join(format!("{stem}_{lang}_main.cpp"));
    std::fs::write(&main, driver(lang)).expect("write driver");
    let exe = dir.join(format!("{stem}_{lang}.bin"));
    let build = Command::new(cxx)
        .args(["-std=c++14", "-I"])
        .arg(arch_dir())
        .arg("-I")
        .arg(dir)
        .arg(format!("-DGENERATED=\"{}\"", generated.display()))
        .arg(&main)
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("run c++");
    assert!(
        build.status.success(),
        "{} does not build:\n{}",
        generated.display(),
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&exe).output().expect("run the program");
    assert!(run.status.success());
    Some(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// The body of the generated C++ method `name`, up to its closing brace.
fn method_body<'a>(cpp: &'a str, name: &str) -> &'a str {
    let start = cpp
        .find(&format!("virtual void {name}("))
        .unwrap_or_else(|| panic!("no method {name}"));
    let end = cpp[start..]
        .find("\n    }\n")
        .map_or(cpp.len(), |end| start + end);
    &cpp[start..end]
}

/// One call shared by the three outputs; the same outputs as the pure Faust
/// program, in C++ and C, single and double precision.
#[test]
fn nffunction_matches_pure_faust_in_c_and_cpp() {
    let dir = work_dir("match");
    let program = format!("{SUMDIFF}process = op;\n");
    let reference = "process = _, _ <: +, -, *;\n";
    for (lang, extra) in [("cpp", &[][..]), ("c", &[][..]), ("cpp", &["-double"][..])] {
        let tag = format!("{lang}{}", extra.join(""));
        let generated = generate(&dir, &format!("nf_{tag}"), &program, lang, extra);
        let text = std::fs::read_to_string(&generated).expect("read generated");
        let symbol = if extra.is_empty() {
            "nf_sumdiff("
        } else {
            "nf_sumdiffd("
        };
        assert_eq!(text.matches(symbol).count(), 1, "{tag}: one call\n{text}");
        assert!(text.contains("#include \"nf.h\""), "{tag}: header");
        let expected = generate(&dir, &format!("ref_{tag}"), reference, lang, extra);
        let (Some(got), Some(want)) = (
            build_and_run(&dir, &generated, lang),
            build_and_run(&dir, &expected, lang),
        ) else {
            continue;
        };
        assert_eq!(got, want, "{tag}");
    }
}

/// Constant arguments call once in `instanceConstants`, block-rate ones once
/// per block before the sample loop, sample-rate ones in the loop.
#[test]
fn the_call_is_placed_by_the_variability_of_its_arguments() {
    let dir = work_dir("placement");
    let program = format!(
        "{SUMDIFF}g = hslider(\"g\", 0.5, 0, 1, 0.01);\n\
         process = (1.0, 2.0 : op), (g, 2 * g : op), (_, _ : op) :> _, _, _;\n"
    );
    let generated = generate(&dir, "placement", &program, "cpp", &[]);
    let cpp = std::fs::read_to_string(&generated).expect("read generated");
    assert_eq!(cpp.matches("nf_sumdiff(").count(), 3, "{cpp}");
    let constants = method_body(&cpp, "instanceConstants");
    assert!(
        constants.contains("nf_sumdiff(fNfIn0, fNfOut0);"),
        "{constants}"
    );
    let compute = method_body(&cpp, "compute");
    let loop_start = compute.find("for (int i0").expect("sample loop");
    let (preamble, sample_loop) = compute.split_at(loop_start);
    assert!(
        preamble.contains("nf_sumdiff(fNfIn1, fNfOut1);"),
        "{compute}"
    );
    assert!(
        sample_loop.contains("nf_sumdiff(fNfIn2, fNfOut2);"),
        "{compute}"
    );
    // A constant call's results are not cleared after `instanceConstants`.
    let clear = method_body(&cpp, "instanceClear");
    assert!(!clear.contains("fNfOut0"), "{clear}");
    if let (Some(got), Some(want)) = (
        build_and_run(&dir, &generated, "cpp"),
        build_and_run(
            &dir,
            &generate(
                &dir,
                "placement_ref",
                "g = hslider(\"g\", 0.5, 0, 1, 0.01);\nf = _, _ <: +, -, *;\n\
                 process = (1.0, 2.0 : f), (g, 2 * g : f), (_, _ : f) :> _, _, _;\n",
                "cpp",
                &[],
            ),
            "cpp",
        ),
    ) {
        assert_eq!(got, want);
    }
}

/// Under `ondemand`, one call per activation, the outputs held in between.
#[test]
fn ondemand_calls_once_per_activation() {
    let dir = work_dir("ondemand");
    let program = "op = nffunction((float[2]) nf_count|nf_countd(float), \"nf.h\", \"\");\n\
         t = (+(1) ~ _) - 1;\n\
         process = ((t % 4) == 3, _) : ondemand(op);\n";
    let generated = generate(&dir, "ondemand", program, "cpp", &[]);
    let Some(out) = build_and_run(&dir, &generated, "cpp") else {
        return;
    };
    let rows = out
        .lines()
        .map(|line| {
            line.split_whitespace()
                .map(|v| v.parse::<f64>().expect("number"))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 16);
    for (i, row) in rows.iter().enumerate() {
        // fires at t = 3, 7, 11, 15: the count of calls so far, held.
        let calls = ((i + 1) / 4) as f64;
        assert_eq!(row[0], calls, "t={i}: {out}");
        let held = if i < 3 {
            0.0
        } else {
            0.25 * ((i - (i + 1) % 4) + 1) as f64
        };
        assert_eq!(row[1], held, "t={i}: {out}");
    }
}

/// Integer lists use `int` arrays; the arguments are cast to the port type.
#[test]
fn integer_lists_use_int_arrays() {
    let dir = work_dir("int");
    let program = "op = nffunction((int[2]) nf_iswap|nf_iswap(int[2]), \"nf.h\", \"\");\n\
         process = (int(_ * 4), int(_ * 4)) : op;\n";
    let generated = generate(&dir, "ints", program, "cpp", &[]);
    let cpp = std::fs::read_to_string(&generated).expect("read generated");
    assert!(cpp.contains("int iNfIn0[2];"), "{cpp}");
    assert!(cpp.contains("int iNfOut0[2];"), "{cpp}");
    let reference = generate(
        &dir,
        "ints_ref",
        "process = (int(_ * 4), int(_ * 4)) : (_, _ <: !, _, (_, ! : *(2)));\n",
        "cpp",
        &[],
    );
    if let (Some(got), Some(want)) = (
        build_and_run(&dir, &generated, "cpp"),
        build_and_run(&dir, &reference, "cpp"),
    ) {
        assert_eq!(got, want);
    }
}

/// A group of size 0, a mixed list and a size that is not constant are
/// rejected at evaluation.
#[test]
fn invalid_signatures_are_rejected() {
    let dir = work_dir("errors");
    for (stem, program, code) in [
        (
            "zero",
            "process = nffunction((float[0]) f|f(float), \"nf.h\", \"\");\n",
            "FRS-EVAL-0015",
        ),
        (
            "mixed",
            "process = nffunction((int, float) f|f(float), \"nf.h\", \"\");\n",
            "FRS-EVAL-0015",
        ),
        (
            "dynamic",
            "process = nffunction((float) f|f(float[hslider(\"n\", 1, 1, 4, 1)]), \"nf.h\", \"\");\n",
            "FRS-EVAL-0004",
        ),
    ] {
        let (ok, stderr, _) = run_faust(&dir, stem, program, "cpp", &[]);
        assert!(!ok, "{stem} must fail");
        assert!(stderr.contains(code), "{stem}: {stderr}");
    }
    // A constant expression is accepted, and sizes add up.
    let (ok, stderr, out) = run_faust(
        &dir,
        "expr",
        "N = 3;\nprocess = nffunction((float[N - 1], float) f|f(float[2 * N]), \"nf.h\", \"\");\n",
        "cpp",
        &[],
    );
    assert!(ok, "{stderr}");
    let cpp = std::fs::read_to_string(out).expect("read generated");
    assert!(cpp.contains("float fNfIn0[6];"), "{cpp}");
    assert!(cpp.contains("float fNfOut0[3];"), "{cpp}");
}

/// Every backend other than C and C++ rejects the program by name.
#[test]
fn other_backends_reject_nffunction() {
    let dir = work_dir("backends");
    let program = format!("{SUMDIFF}process = op;\n");
    for lang in [
        "interp",
        "wasm",
        "rust",
        "cmajor",
        "julia",
        "codebox",
        "cranelift",
        "mojo",
        "asc",
    ] {
        let (ok, stderr, _) = run_faust(&dir, &format!("b_{lang}"), &program, lang, &[]);
        assert!(!ok, "{lang} must fail");
        assert!(
            stderr.contains("'nffunction'") && stderr.contains("'c' and 'cpp' backends"),
            "{lang}: {stderr}"
        );
    }
}

/// `-lang cranelift` has no host to bind the function (decision D5 of
/// `porting/nffunction-jit-support-plan-2026-11-28-en.md`): refused by name,
/// the message saying where the JIT does run it, and the JSON report naming
/// the refusal.
#[test]
fn lang_cranelift_refuses_nffunction_and_says_where_the_jit_runs_it() {
    let dir = work_dir("cranelift_cli");
    let program = format!("{SUMDIFF}process = op;\n");
    let (ok, stderr, _) = run_faust(&dir, "human", &program, "cranelift", &[]);
    assert!(!ok);
    assert!(
        stderr.contains("(got 'cranelift')")
            && stderr.contains("the cranelift JIT runs it only when embedded"),
        "{stderr}"
    );
    // The JSON report goes to standard output.
    let dsp = dir.join("json.dsp");
    std::fs::write(&dsp, &program).expect("write dsp");
    let output = Command::new(bin_path())
        .arg(&dsp)
        .args(["-lang", "cranelift", "--error-format", "json"])
        .output()
        .expect("run faust-rs");
    assert!(!output.status.success());
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("one JSON document");
    let diagnostic = &report["diagnostics"][0];
    assert_eq!(diagnostic["code"], "FRS-CODEGEN-0001", "{report}");
    assert_eq!(
        diagnostic["detail_code"], "FRS-EXEC-NFFUNCTION-BACKEND",
        "{report}"
    );
}

/// `fad` and `rad` refuse to differentiate through the call.
#[test]
fn differentiation_through_nffunction_is_an_explicit_diagnostic() {
    let dir = work_dir("ad");
    for (stem, process) in [
        ("fad", "process = fad((w, w : op), w);"),
        ("rad", "process = rad((w, w : op), w);"),
    ] {
        let program = format!("{SUMDIFF}w = hslider(\"w\", 0.5, 0, 1, 0.01);\n{process}\n");
        let (ok, stderr, _) = run_faust(&dir, stem, &program, "cpp", &[]);
        assert!(!ok, "{stem} must fail");
        assert!(stderr.contains("nffunction"), "{stem}: {stderr}");
    }
}

/// Vector mode falls back to the scalar path with its reason.
#[test]
fn nffunction_falls_back_to_scalar_in_vector_mode() {
    let dir = work_dir("vec");
    let path = dir.join("vec.dsp");
    std::fs::write(&path, format!("{SUMDIFF}process = op;\n")).expect("write dsp");
    let output = Compiler::new()
        .with_compute_mode(ComputeMode::Vector {
            vec_size: 32,
            loop_variant: 0,
        })
        .compile_file_default_to_fir_with_lane(&path, SignalFirLane::TransformFastLane)
        .expect("vector FIR");
    assert_eq!(
        output.vector_pipeline_status,
        VectorPipelineStatus::Fallback(VectorFallbackReason::NFFunction)
    );
}

/// `-e` prints the evaluated signature, which parses again to itself.
#[test]
fn export_prints_the_evaluated_signature() {
    let dir = work_dir("export");
    let program =
        "N = 3;\nprocess = nffunction((float[N]) f|fd(float[2 * N], float), <nf.h>, \"\");\n";
    let export = |source: &str, stem: &str| {
        let dsp = dir.join(format!("{stem}.dsp"));
        std::fs::write(&dsp, source).expect("write dsp");
        let output = Command::new(bin_path())
            .arg("-e")
            .arg(&dsp)
            .output()
            .expect("run faust-rs");
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let first = export(program, "export");
    assert!(
        first.contains("nffunction((float[3]) f(float[6],float),<nf.h>,\"\")"),
        "{first}"
    );
    let second = export(&first, "export_again");
    assert_eq!(
        first
            .lines()
            .filter(|l| l.contains("nffunction"))
            .collect::<Vec<_>>(),
        second
            .lines()
            .filter(|l| l.contains("nffunction"))
            .collect::<Vec<_>>()
    );
}

/// The `nffunction_*` FFT examples of `tests/corpus` at N = 256 (their
/// `1024` replaced: the debug build evaluates N = 1024 in about 35 s per
/// program), generated with the repository's `interleave.lib`, built against
/// `tests/corpus/nffunction/nffft.h` (portable C FFT, and vDSP on macOS) and
/// run on 8192 samples of a sine. Returns the outputs per channel; `None`
/// without a C++ compiler.
fn run_corpus_example(dir: &Path, stem: &str, omega: f64, vdsp: bool) -> Option<Vec<Vec<f64>>> {
    let cxx = cxx()?;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source = std::fs::read_to_string(root.join(format!("tests/corpus/{stem}.dsp")))
        .expect("read corpus example");
    let dsp = dir.join(format!("{stem}.dsp"));
    std::fs::write(&dsp, source.replace("1024", "256")).expect("write dsp");
    let generated = dir.join(format!("{stem}.cpp"));
    let output = Command::new(bin_path())
        .arg(&dsp)
        .arg("-I")
        .arg(root.join("libraries"))
        .args(["-lang", "cpp", "-o"])
        .arg(&generated)
        .output()
        .expect("run faust-rs");
    assert!(
        output.status.success(),
        "{stem}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let main = dir.join(format!("{stem}_main.cpp"));
    std::fs::write(
        &main,
        "#include <cmath>\n#include <cstdio>\n#include <vector>\n#include \"faust_minimal.h\"\n#include GENERATED\n\
         int main() {\n  mydsp d; d.init(48000);\n\
         int ni = d.getNumInputs(), no = d.getNumOutputs(); const int n = 256, total = 8192;\n\
         std::vector<std::vector<FAUSTFLOAT>> in(ni, std::vector<FAUSTFLOAT>(n)), out(no, std::vector<FAUSTFLOAT>(n));\n\
         std::vector<FAUSTFLOAT*> ip, op;\n\
         for (auto& c : in) ip.push_back(c.data());\n\
         for (auto& c : out) op.push_back(c.data());\n\
         for (int done = 0; done < total; done += n) {\n\
           for (auto& c : in) for (int i = 0; i < n; i++) c[i] = FAUSTFLOAT(0.5 * std::sin(OMEGA * (done + i)));\n\
           d.compute(n, ip.data(), op.data());\n\
           for (int i = 0; i < n; i++) { for (int c = 0; c < no; c++) printf(\"%.9g \", (double)out[c][i]); printf(\"\\n\"); }\n\
         }\n}\n",
    )
    .expect("write driver");
    let exe = dir.join(format!("{stem}{}.bin", if vdsp { "_vdsp" } else { "" }));
    let mut build = Command::new(cxx);
    build
        .args(["-std=c++14", "-O2", "-I"])
        .arg(arch_dir())
        .arg("-I")
        .arg(root.join("tests/corpus/nffunction"))
        .arg(format!("-DGENERATED=\"{}\"", generated.display()))
        .arg(format!("-DOMEGA={omega:e}"))
        .arg(&main)
        .arg("-o")
        .arg(&exe);
    if vdsp {
        build.args(["-DNFFFT_USE_VDSP", "-framework", "Accelerate"]);
    }
    let build = build.output().expect("run c++");
    assert!(
        build.status.success(),
        "{stem} does not build:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&exe).output().expect("run the program");
    assert!(run.status.success());
    let rows = String::from_utf8_lossy(&run.stdout)
        .lines()
        .map(|line| {
            line.split_whitespace()
                .map(|v| v.parse::<f64>().expect("number"))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let channels = rows.first().map_or(0, Vec::len);
    Some(
        (0..channels)
            .map(|c| rows.iter().map(|row| row[c]).collect())
            .collect(),
    )
}

fn rms(values: &[f64]) -> f64 {
    (values.iter().map(|v| v * v).sum::<f64>() / values.len() as f64).sqrt()
}

/// The corpus FFT examples behave as their pure Faust counterparts are
/// specified to: identity round trip delayed by N - 1, COLA identity, a
/// low-pass that passes a low sine, a finite robot voice; the vDSP build
/// agrees with the portable one.
#[test]
fn corpus_fft_examples_build_and_run() {
    const N: usize = 256;
    let dir = work_dir("corpus");
    let examples = [
        "nffunction_fft_roundtrip_id_1024",
        "nffunction_fft_lowpass_1024",
        "nffunction_stft_cola_1024",
        "nffunction_stft_robot_ola_1024",
        "nffunction_stft_freqshift_1024",
    ];
    for stem in examples {
        // A sine of 0.01 rad/sample, or on bin 16 of 256 for the shift (near
        // DC, the shift would meet the DC bin, whose imaginary part the
        // inverse drops).
        let omega = if stem == "nffunction_stft_freqshift_1024" {
            2.0 * std::f64::consts::PI * 16.0 / N as f64
        } else {
            0.01
        };
        let Some(out) = run_corpus_example(&dir, stem, omega, false) else {
            return;
        };
        assert!(
            out.iter().flatten().all(|v| v.is_finite()),
            "{stem}: non-finite output"
        );
        match stem {
            "nffunction_fft_roundtrip_id_1024" => {
                let (dry, wet) = (&out[0], &out[1]);
                for i in N - 1..wet.len() {
                    assert!(
                        (wet[i] - dry[i + 1 - N]).abs() <= 1.0e-5,
                        "{stem} t={i}: {} != {}",
                        wet[i],
                        dry[i + 1 - N]
                    );
                }
            }
            "nffunction_fft_lowpass_1024" => {
                let ratio = rms(&out[0][2 * N..]) / 0.5_f64.sqrt() / 0.5;
                assert!((0.9..1.1).contains(&ratio), "{stem}: gain {ratio}");
            }
            "nffunction_stft_cola_1024" => {
                for (i, &v) in out[1].iter().enumerate().skip(2 * N) {
                    assert!((v - 1.0).abs() <= 1.0e-5, "{stem} t={i}: {v}");
                }
            }
            "nffunction_stft_freqshift_1024" => {
                // 4096 samples: the sine on window bin 256, the shift of an
                // eighth of a bin (1/2048 cycle per sample) 2 window bins up.
                let window = &out[0][4096..8192];
                let power: Vec<f64> = (0..=2048)
                    .map(|k| {
                        let (mut re, mut im) = (0.0, 0.0);
                        for (t, &v) in window.iter().enumerate() {
                            let w = 2.0 * std::f64::consts::PI * ((k * t) % 4096) as f64 / 4096.0;
                            re += v * w.cos();
                            im -= v * w.sin();
                        }
                        re * re + im * im
                    })
                    .collect();
                let total: f64 = power.iter().sum();
                let near = |b: usize| power[b - 1..=b + 1].iter().sum::<f64>() / total;
                assert!(
                    near(258) > 0.95,
                    "{stem}: {:.4} of the power at f + s",
                    near(258)
                );
                assert!(
                    near(254) < 0.01,
                    "{stem}: {:.4} of the power at f - s",
                    near(254)
                );
            }
            _ => assert!(rms(&out[0][2 * N..]) > 0.01, "{stem}: silent"),
        }
        if cfg!(target_os = "macos") {
            let vdsp = run_corpus_example(&dir, stem, omega, true).expect("c++ found above");
            for (c, (a, b)) in out.iter().zip(&vdsp).enumerate() {
                let diff = a
                    .iter()
                    .zip(b)
                    .map(|(x, y)| (x - y).abs())
                    .fold(0.0, f64::max);
                assert!(diff <= 1.0e-4, "{stem} channel {c}: vDSP differs by {diff}");
            }
        }
    }
}
