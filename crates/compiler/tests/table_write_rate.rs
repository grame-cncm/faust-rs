//! A write in an `rwtable` is made at the rate of the table: in
//! `instanceConstants` when index and value are constant, before the sample
//! loop when they are block-rate, in the loop otherwise (C++ `generateWRTbl`).
//!
//! The write always was in the sample loop, while the read of a constant or
//! block-rate table is hoisted: the read came first and returned the initial
//! content, or the value of the previous audio block.
//! The expected samples are those of the C++ reference.
//! The DSPs are self-contained: no standard library import.

use codegen::backends::cpp::CppOptions;
use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use codegen::backends::wasm::WasmOptions;
use compiler::{Compiler, ComputeMode, ControlRateMode, SignalFirLane};

const PRELUDE: &str = r#"
    count = (+(1) ~ _) - 1;
    tick = (count % 3) == 0;
    s = hslider("s", 0.25, 0, 1, 0.01);
"#;

const CONSTANT: &str = "rwtable(8, 1.0, 0, 0.5, 0)";
const BLOCK: &str = "rwtable(8, 1.0, 0, s, 0)";

fn source(process: &str) -> String {
    format!("{PRELUDE}\nprocess = {process};")
}

/// The first 8 samples of `process` for the input 1, 2, 3..., in two blocks.
fn render(process: &str) -> Vec<f32> {
    let fbc = Compiler::new()
        .compile_source_to_interp_with_lane(
            "table_write_rate",
            &source(process),
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|error| panic!("`{process}` must compile: {error}"));
    let mut factory = read_fbc::<f32>(&mut fbc.as_bytes()).expect("read the program");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    let mut samples = Vec::new();
    for block in 0..2 {
        let input: Vec<f32> = (0..4).map(|n| (4 * block + n) as f32 + 1.0).collect();
        let mut output = vec![0.0_f32; 4];
        instance
            .try_compute(4, &[&input], &mut [&mut output])
            .expect("compute");
        samples.extend(output);
    }
    samples
}

fn cpp(compiler: &Compiler, process: &str) -> String {
    compiler
        .compile_source_to_cpp_with_lane(
            "table_write_rate",
            &source(process),
            &CppOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|error| panic!("`{process}` must compile: {error}"))
}

/// Function that holds the first write in `ftbl0`, and whether it is before
/// the sample loop.
fn position<'a>(cpp: &'a str, functions: &[&'a str]) -> (&'a str, bool) {
    let write = cpp.find("ftbl0[0] = ").expect("a write in the table");
    let (at, function) = functions
        .iter()
        .filter_map(|name| {
            cpp[..write]
                .rfind(&format!("void {name}("))
                .map(|at| (at, *name))
        })
        .max()
        .expect("the function of the write");
    (function, !cpp[at..write].contains("for (int i0"))
}

#[test]
fn a_constant_write_precedes_the_read() {
    assert_eq!(render(CONSTANT), [0.5; 8]);
    assert_eq!(render("rwtable(8, 1, 0, 0, 0)"), [0.0; 8]);
    // Another cell keeps the initial content.
    assert_eq!(render("rwtable(8, 1.0, 1, 0.5, 0)"), [1.0; 8]);
    // The table is written with a read of another one.
    assert_eq!(
        render(&format!("rwtable(8, 1.0, 3, {CONSTANT} * 3, 3)")),
        [1.5; 8]
    );
}

#[test]
fn a_block_rate_write_precedes_the_read_of_its_block() {
    assert_eq!(render(BLOCK), [0.25; 8]);
    assert_eq!(render("rwtable(8, 1.0, int(s * 4), s * 2, 1)"), [0.5; 8]);
    assert_eq!(
        render("rwtable(8, 1.0, 1, s, int(count % 2))"),
        [1.0, 0.25, 1.0, 0.25, 1.0, 0.25, 1.0, 0.25]
    );
}

#[test]
fn a_write_in_a_guarded_block_precedes_its_reads() {
    let held = |gain: f32| [1.0, 1.0, 1.0, 4.0, 4.0, 4.0, 7.0, 7.0].map(|x| gain * x);
    for (table, gain) in [
        (CONSTANT, 0.5),
        (BLOCK, 0.25),
        // The operand is shared: a guard computes such a value lazily, the
        // write needs it before the loop.
        (
            "rwtable(8, 1.0, 0, max(s, 0.125), 0) * max(s, 0.125)",
            0.0625,
        ),
    ] {
        assert_eq!(
            render(&format!("(tick, _) : ondemand(\\(a).(a * {table}))")),
            held(gain),
            "{table}"
        );
    }
}

#[test]
fn a_write_is_in_the_section_of_its_rate() {
    let functions = ["instanceConstants", "control", "compute"];
    let internal = Compiler::new();
    let external = Compiler::new().with_control_rate_mode(ControlRateMode::External);
    let vector = Compiler::new().with_compute_mode(ComputeMode::Vector {
        vec_size: 32,
        loop_variant: 0,
    });
    for (process, compiler, expected) in [
        (CONSTANT, &internal, ("instanceConstants", true)),
        (CONSTANT, &external, ("instanceConstants", true)),
        (CONSTANT, &vector, ("instanceConstants", true)),
        (BLOCK, &internal, ("compute", true)),
        (BLOCK, &external, ("control", true)),
        (BLOCK, &vector, ("compute", true)),
        ("rwtable(8, 1.0, 0, _, 0)", &internal, ("compute", false)),
    ] {
        let out = cpp(compiler, process);
        assert_eq!(position(&out, &functions), expected, "{process}:\n{out}");
    }
}

#[test]
fn the_wasm_backend_accepts_the_hoisted_writes() {
    for process in [CONSTANT, BLOCK] {
        Compiler::new()
            .compile_source_to_wasm("table", &source(process), &WasmOptions::default())
            .unwrap_or_else(|error| panic!("`{process}` must compile: {error}"));
    }
}
