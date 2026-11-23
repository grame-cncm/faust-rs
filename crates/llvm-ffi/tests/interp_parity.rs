//! Phase L1 parity: the LLVM JIT against the interpreter, sample for sample.
//!
//! Both run the same FIR (fast lane) on the same inputs; with no fast-math
//! flag and the same host math functions, every output sample must have the
//! same bits. The programs are every self-contained corpus DSP (no library
//! import, so the test needs no Faust installation), but [`EXCLUDED`].

#![cfg(feature = "llvm")]

use std::io::BufReader;
use std::path::PathBuf;

use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use compiler::{Compiler, SignalFirLane};
use llvm_ffi::LlvmDspFactory;

const SAMPLE_RATE: i32 = 44_100;
const BLOCK: usize = 64;
const BLOCKS: usize = 8;

/// Self-contained corpus programs left out, and why.
const EXCLUDED: &[(&str, &str)] = &[
    (
        "rep_42_component_metadata.dsp",
        "its `component` path is relative to the file; compiled from a string, neither backend finds it",
    ),
    (
        "rep_74_soundfile_basic.dsp",
        "the interpreter rejects the soundfile part these inputs produce; soundfiles are phase L2",
    ),
    (
        "rep_77_foreign_variable.dsp",
        "its `fvariable` has no binding here (bound and unbound cases: tests/contract.rs)",
    ),
];

/// Fewer programs than this means the corpus walk broke.
const MIN_CASES: usize = 200;

/// The self-contained corpus programs not in [`EXCLUDED`], sorted.
fn parity_cases() -> Vec<String> {
    let dir = corpus("");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("corpus directory")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".dsp") && !name.starts_with("err_"))
        .filter(|name| !EXCLUDED.iter().any(|(excluded, _)| excluded == name))
        .filter(|name| {
            let source = std::fs::read_to_string(dir.join(name)).unwrap_or_default();
            !source.contains("import") && !source.contains("library(")
        })
        .collect();
    names.sort();
    names
}

/// Runs `f` on a thread with a large stack, as the compiler needs.
fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .expect("thread")
        .join()
        .expect("worker")
}

fn corpus(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name)
}

/// An impulse on the first sample plus a slow ramp, per channel.
fn inputs(channels: usize, len: usize) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|ch| {
            (0..len)
                .map(|i| {
                    let impulse = if i == 0 { 1.0 + ch as f32 } else { 0.0 };
                    impulse + (i as f32) / (len as f32) - 0.5
                })
                .collect()
        })
        .collect()
}

fn run_interp(name: &str, source: &str) -> Result<Vec<Vec<f32>>, String> {
    let fbc = Compiler::new()
        .compile_source_to_interp_with_lane(
            name,
            source,
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .map_err(|e| e.to_string())?;
    let mut factory =
        read_fbc::<f32>(&mut BufReader::new(fbc.as_bytes())).map_err(|e| e.to_string())?;
    let num_inputs = factory.num_inputs as usize;
    let num_outputs = factory.num_outputs as usize;
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(SAMPLE_RATE);
    let input = inputs(num_inputs, BLOCK * BLOCKS);
    let mut output = vec![vec![0.0_f32; BLOCK * BLOCKS]; num_outputs];
    for block in 0..BLOCKS {
        let range = block * BLOCK..(block + 1) * BLOCK;
        let ins: Vec<&[f32]> = input.iter().map(|ch| &ch[range.clone()]).collect();
        let mut outs: Vec<&mut [f32]> =
            output.iter_mut().map(|ch| &mut ch[range.clone()]).collect();
        instance
            .try_compute(BLOCK as i32, &ins, &mut outs)
            .map_err(|e| e.to_string())?;
    }
    Ok(output)
}

fn run_llvm(name: &str, source: &str, opt_level: u32) -> Result<Vec<Vec<f32>>, String> {
    let factory =
        LlvmDspFactory::from_source(name, source, &[], opt_level).map_err(|e| e.to_string())?;
    let mut instance = factory.create_instance().expect("instance");
    instance.init(SAMPLE_RATE);
    let input = inputs(factory.num_inputs(), BLOCK * BLOCKS);
    let mut output = vec![vec![0.0_f32; BLOCK * BLOCKS]; factory.num_outputs()];
    for block in 0..BLOCKS {
        let range = block * BLOCK..(block + 1) * BLOCK;
        let ins: Vec<&[f32]> = input.iter().map(|ch| &ch[range.clone()]).collect();
        let mut outs: Vec<&mut [f32]> =
            output.iter_mut().map(|ch| &mut ch[range.clone()]).collect();
        instance
            .compute(BLOCK, &ins, &mut outs)
            .map_err(|e| e.to_string())?;
    }
    Ok(output)
}

/// The first differing sample, if any; NaNs compare equal to NaNs.
fn first_difference(a: &[Vec<f32>], b: &[Vec<f32>]) -> Option<String> {
    if a.len() != b.len() {
        return Some(format!("{} channels against {}", a.len(), b.len()));
    }
    for (ch, (x, y)) in a.iter().zip(b).enumerate() {
        for (i, (p, q)) in x.iter().zip(y).enumerate() {
            let same = p.to_bits() == q.to_bits() || (p.is_nan() && q.is_nan());
            if !same {
                return Some(format!("channel {ch} sample {i}: {p:e} against {q:e}"));
            }
        }
    }
    None
}

fn check(name: &str, opt_level: u32) -> Result<(), String> {
    let source = std::fs::read_to_string(corpus(name)).map_err(|e| e.to_string())?;
    let expected = run_interp(name, &source).map_err(|e| format!("interp: {e}"))?;
    let actual = run_llvm(name, &source, opt_level).map_err(|e| format!("llvm: {e}"))?;
    match first_difference(&expected, &actual) {
        None => Ok(()),
        Some(difference) => Err(difference),
    }
}

#[test]
fn corpus_programs_match_the_interpreter_bit_for_bit() {
    let (checked, failures) = on_big_stack(|| {
        let cases = parity_cases();
        let failures: Vec<String> = cases
            .iter()
            .filter_map(|name| check(name, 3).err().map(|e| format!("{name}: {e}")))
            .collect();
        (cases.len(), failures)
    });
    assert!(checked >= MIN_CASES, "only {checked} corpus programs found");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn unoptimized_and_optimized_code_agree() {
    // AGENTS §5: opt_level=0 against opt_level=max on a representative
    // subset: every eighth program of the corpus walk.
    let failures = on_big_stack(|| {
        parity_cases()
            .iter()
            .step_by(8)
            .filter_map(|name| {
                let source = std::fs::read_to_string(corpus(name)).ok()?;
                let o0 = run_llvm(name, &source, 0);
                let o3 = run_llvm(name, &source, 3);
                match (o0, o3) {
                    (Ok(o0), Ok(o3)) => first_difference(&o0, &o3).map(|d| format!("{name}: {d}")),
                    (o0, o3) => Some(format!("{name}: {:?} / {:?}", o0.err(), o3.err())),
                }
            })
            .collect::<Vec<_>>()
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn run_interp_f64(name: &str, source: &str) -> Result<Vec<Vec<f64>>, String> {
    let options = compiler::CompileOptionArgs::from_argv(&["-double".to_owned()])?;
    let fbc = options
        .apply(Compiler::new())
        .compile_source_to_interp_with_lane(
            name,
            source,
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .map_err(|e| e.to_string())?;
    let mut factory =
        read_fbc::<f64>(&mut BufReader::new(fbc.as_bytes())).map_err(|e| e.to_string())?;
    let num_inputs = factory.num_inputs as usize;
    let num_outputs = factory.num_outputs as usize;
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(SAMPLE_RATE);
    let input = inputs_f64(num_inputs, BLOCK * BLOCKS);
    let mut output = vec![vec![0.0_f64; BLOCK * BLOCKS]; num_outputs];
    for block in 0..BLOCKS {
        let range = block * BLOCK..(block + 1) * BLOCK;
        let ins: Vec<&[f64]> = input.iter().map(|ch| &ch[range.clone()]).collect();
        let mut outs: Vec<&mut [f64]> =
            output.iter_mut().map(|ch| &mut ch[range.clone()]).collect();
        instance
            .try_compute(BLOCK as i32, &ins, &mut outs)
            .map_err(|e| e.to_string())?;
    }
    Ok(output)
}

fn run_llvm_f64(name: &str, source: &str) -> Result<Vec<Vec<f64>>, String> {
    let factory =
        LlvmDspFactory::from_source(name, source, &["-double"], 3).map_err(|e| e.to_string())?;
    let mut instance = factory.create_instance().expect("instance");
    instance.init(SAMPLE_RATE);
    let input = inputs_f64(factory.num_inputs(), BLOCK * BLOCKS);
    let mut output = vec![vec![0.0_f64; BLOCK * BLOCKS]; factory.num_outputs()];
    for block in 0..BLOCKS {
        let range = block * BLOCK..(block + 1) * BLOCK;
        let ins: Vec<&[f64]> = input.iter().map(|ch| &ch[range.clone()]).collect();
        let mut outs: Vec<&mut [f64]> =
            output.iter_mut().map(|ch| &mut ch[range.clone()]).collect();
        instance
            .compute_f64(BLOCK, &ins, &mut outs)
            .map_err(|e| e.to_string())?;
    }
    Ok(output)
}

fn inputs_f64(channels: usize, len: usize) -> Vec<Vec<f64>> {
    inputs(channels, len)
        .into_iter()
        .map(|channel| channel.into_iter().map(f64::from).collect())
        .collect()
}

/// `-double` programs whose interpreter result is not the reference.
const DOUBLE_EXCLUDED: &[(&str, &str)] = &[(
    "rep_78_foreign_function.dsp",
    "`float sinf(float)` under -double: the JITs narrow to `float` as C does \
     (DIFF-BACK-001), the interpreter computes in double; checked by \
     `a_float_foreign_function_narrows_under_double`",
)];

#[test]
fn double_precision_matches_the_interpreter_bit_for_bit() {
    // `-double` on every fourth program of the corpus walk.
    let failures = on_big_stack(|| {
        parity_cases()
            .iter()
            .filter(|name| !DOUBLE_EXCLUDED.iter().any(|(excluded, _)| excluded == name))
            .step_by(4)
            .filter_map(|name| {
                let source = std::fs::read_to_string(corpus(name)).ok()?;
                let expected = run_interp_f64(name, &source);
                let actual = run_llvm_f64(name, &source);
                match (expected, actual) {
                    (Ok(expected), Ok(actual)) => {
                        let same = expected.len() == actual.len()
                            && expected.iter().zip(&actual).all(|(x, y)| {
                                x.iter().zip(y).all(|(p, q)| {
                                    p.to_bits() == q.to_bits() || (p.is_nan() && q.is_nan())
                                })
                            });
                        (!same).then(|| format!("{name}: outputs differ"))
                    }
                    (e, a) => Some(format!("{name}: {:?} / {:?}", e.err(), a.err())),
                }
            })
            .collect::<Vec<_>>()
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_float_foreign_function_narrows_under_double() {
    let source = "process = ffunction(float sinf(float), <math.h>, \"\");";
    let output = on_big_stack(move || run_llvm_f64("narrow.dsp", source)).expect("compiles");
    let input = inputs_f64(1, BLOCK * BLOCKS);
    for (x, y) in input[0].iter().zip(&output[0]) {
        assert_eq!(
            y.to_bits(),
            f64::from((*x as f32).sin()).to_bits(),
            "sinf({x})"
        );
    }
}
