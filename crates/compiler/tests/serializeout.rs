//! `serializeout(N)`, the overlap-add primitive behind `interleave.lib`'s
//! `serialize_out` (`porting/serializein-serializeout-spec-2026-10-13-en.md`).
//!
//! Every test is self-contained: the library definition the primitive
//! replaces, `par(j, N, (_ * (H != 0)) : @(j)) :> _`, is written inline and
//! rendered beside the primitive on the same lanes. The equivalence criterion
//! is the note's D2: bit equality while at most two frames overlap an output
//! sample and for integer lanes, the summation-error bound
//! `2·γ_{K−1}·Σ|c_k|` beyond.

use std::io::Cursor;

use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use compiler::{Compiler, ComputeMode, SignalFirLane, VectorFallbackReason, VectorPipelineStatus};

/// Lanes, clocks and the reference sum shared by the comparison programs.
/// `r(s)` is a deterministic pseudo-random stream in `[-1, 1)` per seed `s`.
const PRELUDE: &str = r#"
r(s) = ((+(12345 + s * 7919) : *(1103515245)) ~ _) / 2147483648.0;
hop(h) = ((+(1) : %(h)) ~ _) == 0;
bus(N) = par(i, N, _);
lib_out(N, H) = par(j, N, (_ * (H != 0)) : @(j)) :> _;
abs_out(N, H) = par(j, N, (abs(_) * (H != 0)) : @(j)) :> _;
count_out(N, H) = par(j, N, (H != 0) : @(j)) :> _;
compare(N, H, lanes) = lanes <: ((H, bus(N)) : serializeout(N)), lib_out(N, H),
                                abs_out(N, H), (par(j, N, !) : count_out(N, H));
"#;

/// Compiles `source` for the interpreter in `mode` and renders `frames`
/// samples of a program without inputs.
fn render(stem: &str, source: &str, mode: ComputeMode, frames: usize) -> Vec<Vec<f32>> {
    let fbc = compile_interp(stem, source, mode);
    let mut reader = Cursor::new(fbc);
    let mut factory = read_fbc::<f32>(&mut reader).expect("fbc parse");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    compute(&mut instance, frames)
}

fn compile_interp(stem: &str, source: &str, mode: ComputeMode) -> String {
    let path = std::env::temp_dir().join(format!(
        "faust-rs-serializeout-{stem}-{}-{:?}.dsp",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&path, source).expect("write temporary DSP");
    let fbc = Compiler::new()
        .with_compute_mode(mode)
        .compile_file_default_to_interp_with_lane(
            &path,
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|e| panic!("{stem}: interp compilation failed: {e}"));
    let _ = std::fs::remove_file(&path);
    fbc
}

fn compute(instance: &mut FbcDspInstance<'_, f32>, frames: usize) -> Vec<Vec<f32>> {
    let outputs = usize::try_from(instance.get_num_outputs()).expect("outputs");
    let mut out = vec![vec![0.0_f32; frames]; outputs];
    let mut slices: Vec<&mut [f32]> = out.iter_mut().map(Vec::as_mut_slice).collect();
    instance
        .try_compute(i32::try_from(frames).expect("frames"), &[], &mut slices)
        .expect("compute");
    out
}

/// `γ_n = n·u / (1 − n·u)` in single precision, the interpreter's sample type.
fn gamma(n: f64) -> f64 {
    let u = f64::from(f32::EPSILON) / 2.0;
    n * u / (1.0 - n * u)
}

/// Checks the primitive (channel 0) against the library (channel 1) with the
/// D2 criterion; channel 2 is `Σ|c_k|`, channel 3 is `K`.
fn assert_d2(name: &str, out: &[Vec<f32>]) {
    let samples = out[0].iter().zip(&out[1]).zip(out[2].iter().zip(&out[3]));
    for (t, ((&prim, &lib), (&abs_sum, &k))) in samples.enumerate() {
        let (abs_sum, k) = (f64::from(abs_sum), f64::from(k).round());
        if k <= 2.0 {
            assert!(
                prim == lib,
                "{name} t={t}: K={k}, primitive {prim} != library {lib} (bit equality expected)"
            );
        } else {
            // Σ|c_k| is itself rounded: a 1 % margin covers it.
            let bound = 2.0 * gamma(k - 1.0) * abs_sum * 1.01;
            let diff = (f64::from(prim) - f64::from(lib)).abs();
            assert!(
                diff <= bound,
                "{name} t={t}: K={k}, |{prim} - {lib}| = {diff:e} exceeds the D2 bound {bound:e}"
            );
        }
    }
}

fn comparison_source(n: usize, clock: &str) -> String {
    format!("{PRELUDE}\nprocess = compare({n}, {clock}, par(j, {n}, r(j)));")
}

#[test]
fn serializeout_matches_the_library_sum_for_every_hop() {
    for n in [1_usize, 2, 5, 8] {
        let mut clocks = vec![
            "1".to_owned(),
            "hop(1)".to_owned(),
            "hop(2)".to_owned(),
            format!("hop({})", n + 3),
            "(r(99) > 0.3)".to_owned(),
        ];
        for h in [n / 4, n / 2 - usize::from(n >= 2), n / 2, n - 1, n] {
            if h >= 1 {
                clocks.push(format!("hop({h})"));
            }
        }
        for clock in clocks {
            let name = format!("N={n} clock={clock}");
            let out = render(
                "hops",
                &comparison_source(n, &clock),
                ComputeMode::Scalar,
                4 * n + 64,
            );
            assert_d2(&name, &out);
        }
    }
}

#[test]
fn serializeout_integer_lanes_are_bit_exact() {
    let source = format!(
        "{PRELUDE}\nilane(j) = (+(j + 1) ~ _) * (j + 3);\n\
         process = par(j, 6, ilane(j)) <: ((hop(2), bus(6)) : serializeout(6)), lib_out(6, hop(2));"
    );
    let out = render("int_lanes", &source, ComputeMode::Scalar, 100);
    for (t, (prim, lib)) in out[0].iter().zip(&out[1]).enumerate() {
        assert_eq!(prim, lib, "t={t}: integer lanes must match exactly");
    }
}

/// `interleave(N, id) = @(N−1)` through the primitive (the S1 anchor). N stays
/// at 64: `par(i, 1024, ...)` reaches the evaluator's default depth budget
/// (fft-scalability note, Phase B), whatever the output stage.
#[test]
fn interleave_identity_through_serializeout_is_a_delay_of_n_minus_1() {
    for n in [1_usize, 2, 3, 4, 8, 16, 64] {
        let source = format!(
            "frame_clock(N) = ((+(1) : %(N)) ~ _) == 0;\n\
             interleave(N) = (_ <: par(i, N, @(N-1-i))) : od : serialize_out\n\
             with {{\n\
                 od = (frame_clock(N), par(i, N, _)) : ondemand(par(i, N, _));\n\
                 serialize_out = (frame_clock(N), par(j, N, _)) : serializeout(N);\n\
             }};\n\
             ramp = (+(1) ~ _) - 1;\n\
             process = ramp : interleave({n});"
        );
        let frames = 4 * n + 64;
        let out = render("anchor", &source, ComputeMode::Scalar, frames);
        for (t, &value) in out[0].iter().enumerate() {
            let expected = t.checked_sub(n - 1).map_or(0.0, |k| k as f32);
            assert_eq!(
                value, expected,
                "N={n} t={t}: interleave(id) must be @(N-1)"
            );
        }
    }
}

/// `instanceClear` restarts the ring and the cursor.
#[test]
fn serializeout_restarts_after_instance_clear() {
    let fbc = compile_interp(
        "clear",
        &comparison_source(5, "hop(2)"),
        ComputeMode::Scalar,
    );
    let mut reader = Cursor::new(fbc);
    let mut factory = read_fbc::<f32>(&mut reader).expect("fbc parse");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    let first = compute(&mut instance, 37);
    instance.instance_clear();
    let second = compute(&mut instance, 37);
    assert_eq!(
        first[0], second[0],
        "the run after instanceClear must repeat the first"
    );
}

/// D7: an infinite held lane gives NaN on the library path (`∞ · 0` on every
/// non-fire tick) but not through the primitive, which reads lanes at fires.
#[test]
fn serializeout_does_not_turn_an_infinite_held_lane_into_nan() {
    let source = format!(
        "{PRELUDE}\nlane0 = select2(hop(4), pow(10.0, 40.0 + abs(r(5))), 2.0);\n\
         process = (lane0, r(1), r(2)) <: ((hop(4), bus(3)) : serializeout(3)), lib_out(3, hop(4));"
    );
    let out = render("inf", &source, ComputeMode::Scalar, 40);
    assert!(
        out[0].iter().all(|v| v.is_finite()),
        "primitive: {:?}",
        out[0]
    );
    assert!(out[1].iter().any(|v| v.is_nan()), "library: {:?}", out[1]);
}

/// D3, version 1: vector mode falls back to the scalar path with its reason,
/// and the result is the scalar one.
#[test]
fn serializeout_falls_back_to_scalar_in_vector_mode() {
    let source = comparison_source(8, "hop(3)");
    let path = std::env::temp_dir().join(format!(
        "faust-rs-serializeout-vec-{}-{:?}.dsp",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&path, &source).expect("write temporary DSP");
    let output = Compiler::new()
        .with_compute_mode(ComputeMode::Vector {
            vec_size: 32,
            loop_variant: 0,
        })
        .compile_file_default_to_fir_with_lane(&path, SignalFirLane::TransformFastLane)
        .expect("vector FIR");
    let _ = std::fs::remove_file(&path);
    assert_eq!(
        output.vector_pipeline_status,
        VectorPipelineStatus::Fallback(VectorFallbackReason::SerializeOut)
    );
    let frames = 4 * 8 + 64;
    let scalar = render("vec_scalar", &source, ComputeMode::Scalar, frames);
    let vector = render(
        "vec_vector",
        &source,
        ComputeMode::Vector {
            vec_size: 32,
            loop_variant: 0,
        },
        frames,
    );
    assert_eq!(scalar, vector);
}

/// FAD: the tangent is the node applied to the lane tangents.
#[test]
fn fad_of_serializeout_is_serializeout_of_the_lane_tangents() {
    let source = format!(
        "{PRELUDE}\nw = hslider(\"w\", 0.5, 0, 1, 0.01);\n\
         lanes(g) = par(j, 6, r(j) * g);\n\
         so(g) = (hop(2), lanes(g)) : serializeout(6);\n\
         process = fad(so(w), w), so(1);"
    );
    let out = render("fad", &source, ComputeMode::Scalar, 100);
    // outputs: primal, tangent, reference
    for (t, (&tangent, &expected)) in out[1].iter().zip(&out[2]).enumerate() {
        assert!(
            (tangent - expected).abs() <= 1.0e-6 * expected.abs().max(1.0),
            "t={t}: tangent {tangent} != serializeout of the lane derivatives {expected}"
        );
    }
}

/// RAD: an explicit diagnostic naming the primitive (decision D4).
#[test]
fn rad_through_serializeout_is_an_explicit_diagnostic() {
    let source = format!(
        "{PRELUDE}\nw = hslider(\"w\", 0.5, 0, 1, 0.01);\n\
         process = rad((hop(2), par(j, 4, r(j) * w)) : serializeout(4), w);"
    );
    let path = std::env::temp_dir().join(format!(
        "faust-rs-serializeout-rad-{}-{:?}.dsp",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&path, &source).expect("write temporary DSP");
    let result = Compiler::new()
        .compile_file_default_to_fir_with_lane(&path, SignalFirLane::TransformFastLane);
    let _ = std::fs::remove_file(&path);
    let error = result
        .expect_err("rad through serializeout must fail")
        .to_string();
    assert!(error.contains("serializeout"), "{error}");
}

/// `N` must be a constant integer of at least 1.
#[test]
fn serializeout_rejects_zero_lanes() {
    let path = std::env::temp_dir().join(format!(
        "faust-rs-serializeout-zero-{}-{:?}.dsp",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&path, "process = serializeout(0);").expect("write temporary DSP");
    let result = Compiler::new()
        .compile_file_default_to_fir_with_lane(&path, SignalFirLane::TransformFastLane);
    let _ = std::fs::remove_file(&path);
    let error = result.expect_err("serializeout(0) must fail").to_string();
    assert!(error.contains("serializeout"), "{error}");
}
