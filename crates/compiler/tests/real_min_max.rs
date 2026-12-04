//! The real `max` and `min` of the C and C++ backends: the `faustmax*` /
//! `faustmin*` helpers of upstream Faust 2.95 (master-dev `f03d5f17e`,
//! `bcd79b646`), which compute maximumNumber / minimumNumber of IEEE
//! 754-2019 (a NaN operand gives the other one, `-0 < +0`).
//!
//! Found on `magnetophon/LazyLimiter`: Apple clang 21 crashed on a 1024-deep
//! nest of the overloaded `std::fmin`, and compiles the same nest of
//! `faustminnf`. The pinned reference (2.84.3) writes `std::fmin`: this is
//! `DIFF-BEH-033` of the compatibility registry.

use std::path::{Path, PathBuf};
use std::process::Command;

use codegen::backends::c::COptions;
use codegen::backends::cpp::CppOptions;
use compiler::{Compiler, RealType};

/// Two unknown operands (full form), a literal `+0` that wins a `max`
/// (compare form, swapped first), a nonzero literal (free form, swapped
/// first), and a literal `+0` in a `min`, which `x = -0` must win (full).
const SOURCE: &str = "process(x, y) = max(x, y), min(x, y), max(x, 0.0), min(x, 1.0), min(x, 0.0);";

fn cpp(double: bool) -> String {
    Compiler::new()
        .with_real_type(if double {
            RealType::Float64
        } else {
            RealType::Float32
        })
        .compile_source_to_cpp("mydsp", SOURCE, &CppOptions::default())
        .expect("compiles to C++")
}

fn c() -> String {
    Compiler::new()
        .compile_source_to_c("mydsp", SOURCE, &COptions::default())
        .expect("compiles to C")
}

#[test]
fn cpp_writes_each_call_in_the_form_its_literals_prove() {
    let text = cpp(false);
    for call in [
        "faustmaxnf(fTemp0, fTemp1)",
        "faustminnf(fTemp0, fTemp1)",
        "faustmaxf(0.0f, fTemp0)",
        "faustminkf(1.0f, fTemp0)",
        // The FIR puts the literal first; upstream, whose intervals prove
        // the input is not NaN, writes `faustminf(fTemp0, 0.0f)`.
        "faustminnf(0.0f, fTemp0)",
    ] {
        assert!(text.contains(call), "missing {call}:\n{text}");
    }
    assert!(
        !text.contains("std::fmax") && !text.contains("std::fmin"),
        "{text}"
    );
    assert_eq!(text.matches("#ifndef FAUST_MINMAX").count(), 1, "{text}");
    // C++: the comparison forms return a reference under clang.
    assert!(
        text.contains(
            "static inline const float& faustmaxf(const float& a, const float& b) { return (a < b) ? b : a; }"
        ),
        "{text}"
    );
}

#[test]
fn double_precision_uses_the_unsuffixed_helpers() {
    let text = cpp(true);
    assert!(text.contains("faustmaxn(fTemp0, fTemp1)"), "{text}");
    assert!(text.contains("faustmax(0.0, fTemp0)"), "{text}");
    assert!(text.contains("faustmink(1.0, fTemp0)"), "{text}");
}

#[test]
fn c_writes_the_helpers_with_their_c_bodies() {
    let text = c();
    assert!(text.contains("faustmaxnf(fTemp0, fTemp1)"), "{text}");
    assert!(text.contains("faustminkf(1.0f, fTemp0)"), "{text}");
    assert!(
        !text.contains("fmax(fTemp0") && !text.contains("fmin(fTemp0"),
        "{text}"
    );
    // C: values, never references, and `fmax` for the free form under clang.
    assert!(!text.contains("const float&"), "{text}");
    assert!(
        text.contains("static inline float faustmaxkf(float a, float b) { return fmaxf(a, b); }"),
        "{text}"
    );
    // Before the bit helpers, as upstream `CCodeContainer::produceClass`.
    assert_eq!(text.matches("#ifndef FAUST_MINMAX").count(), 1, "{text}");
}

#[test]
fn a_program_without_a_real_max_has_no_helpers() {
    let text = Compiler::new()
        .compile_source_to_cpp("mydsp", "process = min(int(_), 3);", &CppOptions::default())
        .expect("compiles to C++");
    assert!(!text.contains("FAUST_MINMAX"), "{text}");
    assert!(text.contains("std::min<int>"), "{text}");
}

/// The driver: each pair of inputs through the five outputs, compared bit
/// for bit with a model of maximumNumber / minimumNumber (NaN only where
/// both operands are NaN).
const DRIVER: &str = r#"
#include <cmath>
#include <cstdio>
#include <cstring>
static float maxNumber(float a, float b) {
    if (a != a) return b;
    if (b != b) return a;
    if (a == b) return std::signbit(a) ? b : a;
    return (a < b) ? b : a;
}
static float minNumber(float a, float b) {
    if (a != a) return b;
    if (b != b) return a;
    if (a == b) return std::signbit(a) ? a : b;
    return (b < a) ? b : a;
}
static bool same(float a, float b) {
    if (a != a || b != b) return (a != a) && (b != b);
    return std::memcmp(&a, &b, sizeof(a)) == 0;
}
int main() {
    const float nan = NAN;
    const float xs[] = {nan, 1.0f, -0.0f, 0.0f, -0.0f, nan, 2.0f, -3.0f, 0.0f};
    const float ys[] = {1.0f, nan, 0.0f, -0.0f, -0.0f, nan, 2.0f, 5.0f, nan};
    const int n = sizeof(xs) / sizeof(xs[0]);
    int failures = 0;
    for (int k = 0; k < n; k++) {
        float x[1] = {xs[k]}, y[1] = {ys[k]}, o[5][1];
        float* in[2] = {x, y};
        float* out[5] = {o[0], o[1], o[2], o[3], o[4]};
        RUN(in, out);
        const float want[5] = {maxNumber(xs[k], ys[k]), minNumber(xs[k], ys[k]),
                               maxNumber(xs[k], 0.0f), minNumber(xs[k], 1.0f),
                               minNumber(xs[k], 0.0f)};
        for (int j = 0; j < 5; j++) {
            if (!same(o[j][0], want[j])) {
                std::printf("case %d output %d: got %g want %g\n", k, j, o[j][0], want[j]);
                failures++;
            }
        }
    }
    return failures == 0 ? 0 : 1;
}
"#;

fn cxx() -> Option<String> {
    let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
    Command::new(&cxx)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
        .then_some(cxx)
}

fn build_and_run(dir: &Path, cxx: &str, opt: &str) {
    let architecture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/impulse-tests/archs");
    let exe = dir.join(format!("main{opt}{}", std::env::consts::EXE_SUFFIX));
    let build = Command::new(cxx)
        .args(["-std=c++14", opt, "-I"])
        .arg(&architecture)
        .arg("-I")
        .arg(dir)
        .arg(dir.join("main.cpp"))
        .arg("-o")
        .arg(&exe)
        .output()
        .expect("run the C++ compiler");
    assert!(
        build.status.success(),
        "the driver does not build ({opt}):\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&exe).output().expect("run the driver");
    assert!(
        run.status.success(),
        "maximumNumber / minimumNumber differ ({opt}):\n{}",
        String::from_utf8_lossy(&run.stdout)
    );
}

#[test]
fn cpp_helpers_compute_maximum_and_minimum_number() {
    let Some(cxx) = cxx() else {
        eprintln!("skipping: no C++ compiler");
        return;
    };
    let dir = std::env::temp_dir().join(format!("faust-rs-minmax-cpp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    std::fs::write(dir.join("dsp.h"), cpp(false)).expect("write dsp");
    let main = format!(
        "#include \"faust_minimal.h\"\n#include \"dsp.h\"\n\
         #define RUN(in, out) do {{ mydsp d; d.init(48000); d.compute(1, in, out); }} while (0)\n{DRIVER}"
    );
    std::fs::write(dir.join("main.cpp"), main).expect("write main");
    for opt in ["-O0", "-O2"] {
        build_and_run(&dir, &cxx, opt);
    }
    std::fs::remove_dir_all(dir).expect("remove temp dir");
}

#[test]
fn c_helpers_compute_maximum_and_minimum_number() {
    let Some(cxx) = cxx() else {
        eprintln!("skipping: no C++ compiler");
        return;
    };
    let dir = std::env::temp_dir().join(format!("faust-rs-minmax-c-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    std::fs::write(dir.join("dsp.h"), c()).expect("write dsp");
    // The impulse drivers' C glue is C++ (`faust_minimal_cglue.h`).
    let main = format!(
        "#include \"faust_minimal_cglue.h\"\n#include \"dsp.h\"\n\
         #define RUN(in, out) do {{ mydsp* d = newmydsp(); initmydsp(d, 48000); \
         computemydsp(d, 1, in, out); deletemydsp(d); }} while (0)\n{DRIVER}"
    );
    std::fs::write(dir.join("main.cpp"), main).expect("write main");
    for opt in ["-O0", "-O2"] {
        build_and_run(&dir, &cxx, opt);
    }
    std::fs::remove_dir_all(dir).expect("remove temp dir");
}
