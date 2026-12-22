//! A stateless sample-rate input of a guarded block that only the block reads
//! is computed in the block, also when several inputs share it
//! (`crates/transform/src/signal_fir/module/guard_sink.rs`; registry
//! DIFF-BEH-039). State, and whatever is also read outside the block, stays in
//! the enclosing loop.
//!
//! `exp` marks the shared expression in the generated C++; the sample tests
//! compare with the same program where `attach` keeps it read outside.
//! The DSPs are self-contained: no standard library import.

use codegen::backends::cpp::CppOptions;
use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use codegen::backends::wasm::WasmOptions;
use compiler::{Compiler, SchedulingStrategy, SignalFirLane};

const PRELUDE: &str = r#"
    count = (+(1) ~ _) - 1;
    tick = (count % 16) == 0;
    osc = (+(0.01) ~ _) : sin;
    e = exp(-3 / (osc + 20));
    // One fire out of three of the enclosing block.
    third = ((+(1) ~ _) % 3) == 0;
"#;

const TWO_INPUTS: &str = "(tick, e, e * 2) : ondemand((_, _))";
/// Both inputs feed the nested block only.
const NESTED_INNER: &str = "(tick, e, e * 2) : ondemand(nest) \
     with { nest(a, b) = (third, b, a) : ondemand((_, _)); }";
/// The outer block reads one input, the nested block both.
const NESTED_BOTH: &str = "(tick, e, e * 2) : ondemand(nest) \
     with { nest(a, b) = a, ((third, b, a) : ondemand(+)); }";

fn source(process: &str) -> String {
    format!("{PRELUDE}\nprocess = {process};")
}

fn cpp_with(compiler: &Compiler, process: &str) -> String {
    compiler
        .compile_source_to_cpp_with_lane(
            "ondemand_shared_inputs",
            &source(process),
            &CppOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|error| panic!("`{process}` must compile: {error}"))
}

/// For each call of `function` in the sample loop, in text order, the number
/// of blocks open around it: 0 in the loop body, 1 in a guard, 2 in a guard
/// nested in a guard.
fn call_depths(cpp: &str, function: &str) -> Vec<usize> {
    let compute = &cpp[cpp.find("virtual void compute(").expect("compute")..];
    let body = &compute[compute.find("for (int i0").expect("sample loop")..];
    let mut depths = Vec::new();
    let mut open = 0usize;
    for (at, c) in body.char_indices() {
        match c {
            '{' => open += 1,
            '}' if open == 1 => break,
            '}' => open -= 1,
            _ if body[at..].starts_with(function) => depths.push(open - 1),
            _ => {}
        }
    }
    depths
}

fn exp_depths(process: &str) -> Vec<usize> {
    call_depths(&cpp_with(&Compiler::new(), process), "std::exp(")
}

/// Renders the outputs of a program without inputs in the interpreter.
fn render(process: &str, outputs: usize, frames: usize) -> Vec<Vec<f32>> {
    let fbc = Compiler::new()
        .compile_source_to_interp(
            "ondemand_shared_inputs",
            &source(process),
            &InterpOptions::default(),
        )
        .unwrap_or_else(|error| panic!("`{process}` must compile: {error}"));
    let mut factory = read_fbc::<f32>(&mut std::io::Cursor::new(fbc)).expect("bytecode");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    let mut out = vec![vec![0.0_f32; frames]; outputs];
    let mut slices: Vec<&mut [f32]> = out.iter_mut().map(Vec::as_mut_slice).collect();
    instance
        .try_compute(frames as i32, &[], &mut slices)
        .expect("compute");
    out
}

#[test]
fn an_input_shared_by_two_inputs_is_computed_in_the_guard() {
    assert_eq!(exp_depths("(tick, e) : ondemand(_)"), [1], "single use");
    assert_eq!(exp_depths(TWO_INPUTS), [1]);
    assert_eq!(exp_depths("(4, e, e * 2) : downsampling((_, _))"), [1]);
}

#[test]
fn every_scheduling_strategy_leaves_the_input_to_the_guard() {
    for strategy in [
        SchedulingStrategy::DepthFirst,
        SchedulingStrategy::BreadthFirst,
        SchedulingStrategy::Special,
        SchedulingStrategy::ReverseBreadthFirst,
    ] {
        let compiler = Compiler::new().with_scheduling_strategy(strategy);
        for (process, depth) in [(TWO_INPUTS, 1), (NESTED_INNER, 2), (NESTED_BOTH, 1)] {
            let out = cpp_with(&compiler, process);
            assert_eq!(
                call_depths(&out, "std::exp("),
                [depth],
                "{strategy:?}:\n{out}"
            );
        }
    }
}

#[test]
fn nested_guards_compute_the_input_in_the_innermost_block_that_encloses_its_uses() {
    assert_eq!(exp_depths(NESTED_INNER), [2]);
    assert_eq!(exp_depths(NESTED_BOTH), [1]);
}

#[test]
fn an_input_also_read_outside_the_block_stays_outside() {
    for process in [
        "((tick, e, e * 2) : ondemand((_, _))), e",
        // The clock is computed before the guard.
        "(e > 0.86, e, e * 2) : ondemand((_, _))",
        // Two blocks: no guard encloses every use.
        "((tick, e, e * 2) : ondemand(+)), ((count % 5 == 0, e, e * 3) : ondemand(+))",
    ] {
        assert_eq!(exp_depths(process), [0], "{process}");
    }
}

#[test]
fn a_counted_block_does_not_repeat_the_computation() {
    for process in [
        "(2 * tick, e, e * 2) : ondemand((_, _))",
        "(3, e, e * 2) : upsampling((_, _))",
    ] {
        assert_eq!(exp_depths(process), [0], "{process}");
    }
}

#[test]
fn state_keeps_running_at_every_sample() {
    // What a delay line or a recursion stores is computed at every sample;
    // the pure part that reads it (`cos`) is not.
    for state in ["(e : mem)", "(e : @(3))", "(e : + ~ *(0.5))"] {
        let process =
            format!("(tick, f, f * 2) : ondemand((_, _)) with {{ f = cos(3 * {state}); }}");
        let out = cpp_with(&Compiler::new(), &process);
        assert_eq!(call_depths(&out, "std::exp("), [0], "{state}:\n{out}");
        assert_eq!(call_depths(&out, "std::cos("), [1], "{state}:\n{out}");
    }
}

#[test]
fn a_shared_foreign_call_is_made_at_every_sample() {
    // Its purity is unknown: it is called as often as before the move of the
    // expression that reads it.
    let process = r#"(tick, f, f * 2) : ondemand((_, _))
        with { f = 1 + ff(osc); ff = ffunction(float probe_call(float), "probe.h", ""); }"#;
    let out = cpp_with(&Compiler::new(), process);
    assert_eq!(call_depths(&out, "probe_call("), [0], "{out}");
}

#[test]
fn the_samples_are_those_of_the_input_computed_outside() {
    // `attach` is a use at the top level: the reference really is the other
    // placement.
    assert_eq!(
        exp_depths(&format!("({TWO_INPUTS}) : (attach(_, e), _)")),
        [0]
    );
    let programs = [
        (TWO_INPUTS, "e", 2),
        (NESTED_INNER, "e", 2),
        (NESTED_BOTH, "e", 2),
        ("(4, e, e * 2) : downsampling((_, _))", "e", 2),
        // The state read by the input moves on after the guard.
        (
            "(tick, f, f * 2, f * f) : ondemand((_, _, _)) with { f = cos(3 * (e : + ~ *(0.5))); }",
            "cos(3 * (e : + ~ *(0.5)))",
            3,
        ),
        // The block's output feeds its input back.
        (
            "loop ~ _ with { loop(y) = (tick, f, f * 2) : ondemand(+) with { f = e / (1 + abs(y)); }; }",
            "e",
            1,
        ),
    ];
    for (process, shared, outputs) in programs {
        let pinned = format!(
            "({process}) : (attach(_, {shared}){})",
            ", _".repeat(outputs - 1)
        );
        let inside = render(process, outputs, 512);
        assert!(
            inside[0].iter().any(|&sample| sample != inside[0][0]),
            "`{process}` must move"
        );
        assert_eq!(inside, render(&pinned, outputs, 512), "{process}");
    }
}

#[test]
fn the_wasm_backend_accepts_the_temporaries_of_a_guard() {
    for process in [TWO_INPUTS, NESTED_INNER, NESTED_BOTH] {
        Compiler::new()
            .compile_source_to_wasm("shared", &source(process), &WasmOptions::default())
            .unwrap_or_else(|error| panic!("`{process}` must compile to wasm: {error}"));
    }
}
