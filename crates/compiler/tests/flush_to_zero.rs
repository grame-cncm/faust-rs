//! `-ftz 0|1|2`: flush-to-zero wrapping of the real recursive definitions
//! (C++ `FTZPromotionAlgebra`, `gGlobal->gFTZMode`), and the C++ issue
//! grame-cncm/faust#1407 checked on faust-rs: every backend that accepts
//! `-ftz 2` emits a bitcast that keeps the bits, valid on any operand.
//!
//! The probe program decays by halving with alternating sign, so it crosses
//! the subnormal range: rendered without `-ftz`, 23 of its first 1200
//! samples are subnormal in single precision (52 in double precision). With
//! `-ftz 1` or `-ftz 2` there must be none, and the normal samples must be
//! untouched (sample 1 is -0.5).

use std::io::Cursor;

use codegen::backends::asc::AscOptions;
use codegen::backends::c::COptions;
use codegen::backends::cpp::CppOptions;
use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use codegen::backends::julia::JuliaOptions;
use codegen::backends::rust::RustOptions;
use compiler::{CompileOptionArgs, Compiler, FtzMode};
use transform::signal_fir::RealType;

const DECAY: &str = "process = 1-1' : + ~ *(-0.5);";
const FRAMES: usize = 1200;

fn compiler(ftz: FtzMode, real: RealType) -> Compiler {
    Compiler::new().with_ftz(ftz).with_real_type(real)
}

/// The first [`FRAMES`] samples of [`DECAY`] through the interpreter.
fn render_interp_f32(ftz: FtzMode) -> Vec<f32> {
    let fbc = compiler(ftz, RealType::Float32)
        .compile_source_to_interp("decay.dsp", DECAY, &InterpOptions::default())
        .expect("compile to interp");
    let mut reader = Cursor::new(fbc.into_bytes());
    let mut factory = read_fbc::<f32>(&mut reader).expect("parse fbc");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    let mut out = vec![0.0_f32; FRAMES];
    {
        let mut outs: Vec<&mut [f32]> = vec![out.as_mut_slice()];
        instance
            .try_compute(FRAMES as i32, &[], &mut outs)
            .expect("compute");
    }
    out
}

fn subnormals(samples: &[f32]) -> usize {
    samples.iter().filter(|x| x.is_subnormal()).count()
}

#[test]
fn interp_renders_flush_subnormals_in_both_modes_and_keep_normal_samples() {
    let plain = render_interp_f32(FtzMode::Off);
    assert_eq!(
        subnormals(&plain),
        23,
        "the probe must cross the subnormal range"
    );
    for mode in [FtzMode::Magnitude, FtzMode::ExponentMask] {
        let flushed = render_interp_f32(mode);
        assert_eq!(subnormals(&flushed), 0, "{mode:?}");
        assert_eq!(flushed[1], -0.5, "{mode:?}");
        for (i, (&a, &b)) in plain.iter().zip(&flushed).enumerate() {
            // `-ftz 1` also flushes `±FLT_MIN` (see the next test).
            let flushed_min = mode == FtzMode::Magnitude && a.abs() == f32::MIN_POSITIVE;
            if a.is_normal() && !flushed_min {
                assert_eq!(a, b, "{mode:?}: normal sample {i} changed");
            } else {
                assert_eq!(b, 0.0, "{mode:?}: sample {i}");
            }
        }
    }
}

#[test]
fn modes_one_and_two_differ_only_on_the_smallest_normal_number() {
    // `-ftz 1` tests `abs(x) > FLT_MIN`, so it also flushes `±FLT_MIN`
    // itself, a normal number `-ftz 2` keeps: the C++ compiler behaves the
    // same way (2.95.1, checked on this program).
    let one = render_interp_f32(FtzMode::Magnitude);
    let two = render_interp_f32(FtzMode::ExponentMask);
    let differ: Vec<usize> = (0..FRAMES).filter(|&i| one[i] != two[i]).collect();
    assert_eq!(differ, vec![126]);
    assert_eq!(two[126].abs(), f32::MIN_POSITIVE);
    assert_eq!(one[126], 0.0);
}

#[test]
fn interp_refuses_ftz2_in_double_precision() {
    // Its integer stack is 32-bit: the double bitcast needs an int64.
    let err = compiler(FtzMode::ExponentMask, RealType::Float64)
        .compile_source_to_interp("decay.dsp", DECAY, &InterpOptions::default())
        .expect_err("interp -double -ftz 2 must be refused");
    let text = err.to_string();
    assert!(text.contains("-ftz 2"), "{text}");
    assert!(text.contains("interp"), "{text}");
    // `-ftz 1` needs no bitcast and works everywhere.
    compiler(FtzMode::Magnitude, RealType::Float64)
        .compile_source_to_interp("decay.dsp", DECAY, &InterpOptions::default())
        .expect("interp -double -ftz 1");
}

#[test]
fn c_and_cpp_read_the_bits_through_the_memcpy_helpers() {
    for (real, call, mask) in [
        (RealType::Float32, "faust_float_bits(", "2139095040"),
        (
            RealType::Float64,
            "faust_double_bits(",
            "9218868437227405312",
        ),
    ] {
        let cpp = compiler(FtzMode::ExponentMask, real)
            .compile_source_to_cpp("decay.dsp", DECAY, &CppOptions::default())
            .expect("cpp");
        let c = compiler(FtzMode::ExponentMask, real)
            .compile_source_to_c("decay.dsp", DECAY, &COptions::default())
            .expect("c");
        for (lang, code) in [("cpp", &cpp), ("c", &c)] {
            assert_eq!(
                code.matches("#ifndef FAUST_FLOAT_BITS").count(),
                1,
                "{lang}"
            );
            assert!(code.contains(call), "{lang}: {code}");
            assert!(code.contains(mask), "{lang}");
            assert!(!code.contains("reinterpret_cast"), "{lang}: pointer pun");
            assert!(!code.contains("*)&"), "{lang}: pointer pun");
        }
        assert!(cpp.contains("std::memcpy(&r, &x, sizeof(r))"));
        assert!(c.contains("static inline int faust_float_bits(float x)"));
        // Without -ftz 2 the helpers are not emitted.
        let plain = compiler(FtzMode::Magnitude, real)
            .compile_source_to_cpp("decay.dsp", DECAY, &CppOptions::default())
            .expect("cpp");
        assert!(!plain.contains("FAUST_FLOAT_BITS"));
        assert!(plain.contains("std::fabs("));
    }
}

#[test]
fn rust_and_asc_bitcasts_keep_the_bits() {
    let rust = compiler(FtzMode::ExponentMask, RealType::Float64)
        .compile_source_to_rust("decay.dsp", DECAY, &RustOptions::default())
        .expect("rust");
    // A function call: `-x.to_bits()` would negate the bits (issue #1407).
    assert!(rust.contains("(f64::to_bits("), "{rust}");
    let asc = compiler(FtzMode::ExponentMask, RealType::Float32)
        .compile_source_to_asc("decay.dsp", DECAY, &AscOptions::default())
        .expect("asc");
    // `<i32>(x)` would be a value conversion: 0.5 -> 0.
    assert!(asc.contains("reinterpret<i32>("), "{asc}");
    assert!(
        !asc.replace("reinterpret<i32>(", "").contains("<i32>(fTemp"),
        "{asc}"
    );
}

#[test]
fn backends_without_the_bitcast_refuse_ftz2() {
    let err = compiler(FtzMode::ExponentMask, RealType::Float64)
        .compile_source_to_julia("decay.dsp", DECAY, &JuliaOptions::default())
        .expect_err("julia -ftz 2 must be refused");
    assert!(err.to_string().contains("-ftz 2"), "{err}");
    compiler(FtzMode::Magnitude, RealType::Float64)
        .compile_source_to_julia("decay.dsp", DECAY, &JuliaOptions::default())
        .expect("julia -ftz 1");
    for backend in ["julia", "mojo", "codebox", "cmajor"] {
        assert!(
            compiler::execution::validate_ftz_mode(
                backend,
                FtzMode::ExponentMask,
                RealType::Float32
            )
            .is_err(),
            "{backend}"
        );
    }
    for backend in compiler::execution::FTZ_MASK_BACKENDS {
        for real in [RealType::Float32, RealType::Float64] {
            assert!(
                compiler::execution::validate_ftz_mode(backend, FtzMode::ExponentMask, real)
                    .is_ok(),
                "{backend}"
            );
        }
    }
    assert!(
        compiler::execution::validate_ftz_mode("interp", FtzMode::ExponentMask, RealType::Float32)
            .is_ok()
    );
}

#[test]
fn integer_recursions_are_not_wrapped() {
    let cpp = compiler(FtzMode::ExponentMask, RealType::Float32)
        .compile_source_to_cpp("count.dsp", "process = 1 : + ~ _;", &CppOptions::default())
        .expect("cpp");
    assert!(!cpp.contains("faust_float_bits("), "{cpp}");
    assert!(!cpp.contains("FAUST_FLOAT_BITS"), "{cpp}");
}

#[test]
fn the_option_parses_in_every_spelling_and_refuses_three() {
    let argv = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    for spelling in [
        &["-ftz", "2"][..],
        &["--ftz", "2"],
        &["--flush-to-zero", "2"],
    ] {
        let parsed = CompileOptionArgs::from_argv(&argv(spelling)).expect("parses");
        assert_eq!(parsed.ftz_mode(), FtzMode::ExponentMask, "{spelling:?}");
        assert_eq!(parsed.to_argv(), argv(&["-ftz", "2"]));
    }
    assert_eq!(
        CompileOptionArgs::from_argv(&[])
            .expect("default")
            .ftz_mode(),
        FtzMode::Off
    );
    assert!(CompileOptionArgs::from_argv(&argv(&["-ftz", "3"])).is_err());
}
