//! faustprobe's `--engine llvm` (plan
//! `porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md` §7.9):
//! the probe engine drives the LLVM JIT through the same types, and both
//! engines, exact and fed the same FIR, give the same samples.
//!
//! The engine is a process setting, and the tests of one binary run on
//! several threads: each test holds [`ENGINE`] while it switches engines.
//! The sources are inline (AGENTS.md section 3).

#![cfg(feature = "llvm")]

use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};

use cranelift_ffi::probe::engine::{
    Engine, Factory, PolyProbe, Probe, last_compile_failure, set_engine,
};

static ENGINE: Mutex<()> = Mutex::new(());

fn engine_lock() -> MutexGuard<'static, ()> {
    ENGINE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Delay lines, a recursive filter, a table, math calls, a slider and a
/// bargraph: what the two engines must agree on.
const PROGRAMS: [&str; 4] = [
    "process = _ <: @(37), (+ ~ *(0.95)) :> *(hslider(\"g\", 0.5, 0, 1, 0.01));",
    "ramp = +(1) ~ _ : -(1);\n\
     process = _ <: rdtable(64, float(ramp) * 0.1 : sin, int(abs(_ * 30.0)) % 64), (_ : exp) :> _;",
    "process = _ <: sqrt(abs(_)), floor(_ * 7.0), min(_, 0.25), pow(abs(_), 1.5) :> _ \
     : hbargraph(\"level\", -2, 2);",
    "process = _, _ <: (+ : (+ ~ (*(0.5) : @(3)))), (- : abs);",
];

fn input(inputs: usize, frames: usize) -> Vec<Vec<f64>> {
    (0..inputs)
        .map(|ch| {
            (0..frames)
                .map(|i| (((i * 13 + ch * 7) % 41) as f64 / 41.0) - 0.5)
                .collect()
        })
        .collect()
}

fn render(engine: Engine, source: &str, double: bool) -> (Vec<Vec<f64>>, Vec<(String, f64)>) {
    set_engine(engine).expect("engine");
    let factory = Rc::new(
        Factory::compile_from_string(
            "engine.dsp",
            source,
            &[],
            double,
            engine.default_opt_level(),
        )
        .unwrap_or_else(|err| panic!("{engine:?}: {err}")),
    );
    assert_eq!(factory.engine(), engine);
    let probe = Probe::instantiate(&factory, 44_100).expect("instance");
    let out = probe.compute_raw(&input(probe.inputs(), 2048), 2048);
    (out, probe.bargraphs())
}

#[test]
fn both_engines_render_the_same_samples() {
    let _guard = engine_lock();
    for source in PROGRAMS {
        for double in [false, true] {
            let cranelift = render(Engine::Cranelift, source, double);
            let llvm = render(Engine::Llvm, source, double);
            assert_eq!(llvm, cranelift, "double={double}: {source}");
        }
    }
    set_engine(Engine::Cranelift).expect("engine");
}

#[test]
fn the_polyphonic_path_runs_on_llvm() {
    // One factory, several instances: the reason the probe splits `Factory`
    // from `Probe`, and what the LLVM factory must allow too.
    const VOICE: &str = r#"
freq = hslider("freq", 440, 20, 20000, 0.01);
gain = hslider("gain", 0.8, 0, 1, 0.001);
gate = button("gate");
phase = (+(freq / 44100.0) : \(x).(x - floor(x))) ~ _;
process = sin(6.283185307179586 * phase) * gain * ((gate * 0.002) : (+ ~ *(0.998)));
"#;
    let _guard = engine_lock();
    let mut mixes = Vec::new();
    for engine in [Engine::Cranelift, Engine::Llvm] {
        set_engine(engine).expect("engine");
        let mut poly = PolyProbe::compile_from_string(
            "voice.dsp",
            VOICE,
            &[],
            44_100,
            false,
            engine.default_opt_level(),
            4,
            None,
            0.0001,
        )
        .unwrap_or_else(|err| panic!("{engine:?}: {err}"));
        poly.key_on(60, 100);
        poly.key_on(67, 90);
        let mix: Vec<Vec<f64>> = (0..8).flat_map(|_| poly.compute(64)).collect();
        assert!(
            mix.iter().flatten().any(|v| *v != 0.0),
            "{engine:?} is silent"
        );
        mixes.push(mix);
    }
    assert_eq!(mixes[0], mixes[1]);
    set_engine(Engine::Cranelift).expect("engine");
}

#[test]
fn a_compile_error_has_the_same_diagnostics_on_both_engines() {
    let _guard = engine_lock();
    let mut failures = Vec::new();
    for engine in [Engine::Cranelift, Engine::Llvm] {
        set_engine(engine).expect("engine");
        let err = Factory::compile_from_string("bad.dsp", "process = _ : *(0.5 ;", &[], false, 0)
            .err()
            .expect("a syntax error");
        assert!(err.contains("FRS-PARSE-0001"), "{engine:?}: {err}");
        let failure = last_compile_failure().expect("recorded");
        assert!(
            failure.diagnostics_json.is_some(),
            "{engine:?}: typed diagnostics"
        );
        failures.push(failure);
    }
    assert_eq!(failures[0], failures[1]);
    set_engine(Engine::Cranelift).expect("engine");
}

/// An `nffunction` no host binds fails on both JITs' code generation. The
/// LLVM engine recompiles a failed program through Cranelift for its
/// front-end diagnostics; Cranelift failing in its own code generation is
/// not a front-end failure, so the message is LLVM's (plan
/// `porting/nffunction-jit-support-plan-2026-11-28-en.md`, J3).
#[test]
fn the_llvm_engine_reports_its_own_message_for_an_unbound_nffunction() {
    let _guard = engine_lock();
    set_engine(Engine::Llvm).expect("engine");
    let source = "process = nffunction((float[3]) probe_nf_unbound|probe_nf_unboundd(float[2]), \"nf.h\", \"\");\n";
    let result = Factory::compile_from_string("nf.dsp", source, &[], false, -1);
    set_engine(Engine::Cranelift).expect("engine");
    let Err(text) = result else {
        panic!("an unbound call was accepted");
    };
    assert!(text.starts_with("LLVM:"), "{text}");
    assert!(
        text.contains("`probe_nf_unbound` has no host function")
            && text.contains("LlvmCompileOptions::extern_functions"),
        "{text}"
    );
    assert!(!text.contains("cranelift backend"), "{text}");
    assert_eq!(last_compile_failure().expect("recorded").text, text);
}
