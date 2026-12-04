//! Reductions of real-world programs whose impulse responses differed from
//! C++ Faust 2.84.3 (`8eebea429`), found by
//! `scripts/powered_by_faust_diff.py --impulse` over the "Powered by Faust"
//! projects on 2026-12-04 (journal of that day).

use std::io::Cursor;

use codegen::backends::cpp::CppOptions;
use codegen::backends::interp::{FbcDspInstance, InterpOptions, MAX_OPT_LEVEL, read_fbc};
use compiler::Compiler;
use transform::signal_fir::RealType;

/// Renders `frames` samples of output 0 in the interpreter, with a unit
/// impulse on every input.
fn impulse_response(name: &str, source: &str, opt_level: i32, frames: usize) -> Vec<f64> {
    let fbc = Compiler::new()
        .with_real_type(RealType::Float64)
        .compile_source_to_interp(
            name,
            source,
            &InterpOptions {
                opt_level,
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    let mut factory = read_fbc::<f64>(&mut Cursor::new(fbc)).expect("read FBC");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(44100);
    let mut impulse = vec![0.0; frames];
    impulse[0] = 1.0;
    let inputs = vec![impulse.as_slice(); usize::try_from(instance.get_num_inputs()).unwrap()];
    let mut out = vec![f64::NAN; frames];
    instance
        .try_compute(
            i32::try_from(frames).unwrap(),
            &inputs,
            &mut [out.as_mut_slice()],
        )
        .expect("compute");
    out
}

/// `LibreAudio/Suite` `reverb.dsp`: a pre-delay that starts at 0 (`si.smoo`
/// of a slider) feeds the early-reflection taps. Reduced, `l` and `r` are
/// recursions read through a variable delay `d` whose interval contains 0,
/// and `(l + r)` is itself delayed. The delay line of `l + r` was written
/// where its first reader, the `@221`, sits in the schedule, ahead of the
/// recursion `l`; the zero-capable read of `l`'s state then took last
/// sample's slot, and every echo was half as loud as in C++. The read must
/// see the value the body pass writes this sample, as `@0` does.
#[test]
fn a_zero_capable_delay_of_a_recursion_reads_the_current_sample() {
    let program = |delay: &str| {
        format!(
            "lp = tick ~ _ : !, _\n\
             with {{\n  tick(s0, x) = v0 + 0.3 * u, v0\n  \
             with {{ u = (x - s0) * 0.7; v0 = s0 + 0.3 * u; }};\n}};\n\
             d = {delay};\n\
             f(l, r) = r - (((l + r) * 0.5)@221) * 0.2;\n\
             process = par(i, 2, (+ ~ *(0.5)) : @(d)) : f : lp;\n"
        )
    };
    let variable = program("int(hslider(\"d\", 0, 0, 1000, 1))");
    let literal = program("0");
    for opt_level in [0, i32::from(MAX_OPT_LEVEL)] {
        let got = impulse_response("zero_delay_rec", &variable, opt_level, 512);
        let want = impulse_response("zero_delay_rec_ref", &literal, opt_level, 512);
        assert!(want[221].abs() > 1e-3, "the echo is audible: {}", want[221]);
        for (i, (g, w)) in got.iter().zip(&want).enumerate() {
            assert_eq!(
                g.to_bits(),
                w.to_bits(),
                "opt={opt_level} sample {i}: {g} != {w}"
            );
        }
    }
}

fn cpp(name: &str, source: &str) -> String {
    Compiler::new()
        .with_real_type(RealType::Float64)
        .compile_source_to_cpp(name, source, &CppOptions::default())
        .unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// The line of `cpp` that assigns `target`.
fn assignment<'a>(cpp: &'a str, target: &str) -> &'a str {
    cpp.lines()
        .find(|line| line.trim_start().starts_with(target))
        .unwrap_or_else(|| panic!("no `{target}` in\n{cpp}"))
}

/// `shakfu/cyfaust` `quantizedChords.dsp` and `elaforge/karya` `sine_ui.dsp`
/// (registry DIFF-BEH-035). The pinned reference wraps the argument of a
/// function with named parameters in a root-clock annotation that its
/// normal form cannot see through: `f(x) = floor(x/200)` applied to
/// `x*4/3` keeps `0.005 * (1.3333333333333333 * x)`, and `f(x) = x - x'`
/// applied to `440*s` keeps `440*s - 440*s'`. faust-rs, like Faust 2.95.5,
/// normalizes across the argument: one constant `0.006666666666666666`, one
/// factor `440 * (s - s')`. The rounding differs by an ulp, which flips
/// `floor(log2(x/200))` at an exact octave (quantizedChords) and is audible
/// on an 8.6e11 Hz oscillator under FMA contraction (sine_ui).
#[test]
fn products_normalize_across_the_argument_of_a_named_function() {
    let merged = cpp(
        "named_arg_constants",
        "f(x) = floor(x/200);\nprocess = _*4/3 : f;\n",
    );
    let line = assignment(&merged, "output0[i0] =");
    assert!(line.contains("0.006666666666666666 *"), "{line}");
    assert!(!line.contains("0.005"), "{line}");

    let factored = cpp(
        "named_arg_factor",
        "f(x) = x - x';\nprocess = hslider(\"p\", 1, 0, 10, 0.1) * 440 : f;\n",
    );
    let line = assignment(&factored, "output0[i0] =");
    assert!(line.contains("(440.0 * (fSlow0 - "), "{line}");
}

/// `shashankkhare/faust_min` `conga.dsp` (registry DIFF-BEH-019): with
/// `freq` declared in [80, 300], `max(1200, freq*4)` has the interval
/// [1200, 1200]. The pinned reference (`newConstantPropagation`) and Faust
/// 2.95.5 replace it by 1200; faust-rs computes it. The samples agree while
/// `freq` stays in its range, and differ when a host drives it above 300,
/// as the polyphonic `keyOn` of the impulse test does (370 Hz).
#[test]
fn a_max_proved_constant_by_a_slider_range_is_still_computed() {
    let code = cpp(
        "slider_range_max",
        "process = max(1200.0, hslider(\"freq\", 130, 80, 300, 0.1) * 4.0);\n",
    );
    let line = assignment(&code, "double fSlow0 =");
    assert!(
        line.contains("1200.0") && line.contains("fHslider0"),
        "{line}"
    );
}
