//! A read of an `rwtable` has the nature of the table's content, whatever is
//! written in it: the written signal is cast to it.
//!
//! The read was typed by the written signal. When that signal is an integer
//! and the content real, the casts around the read were decided for an integer
//! read that then returned a real: the program was refused (`FRS-SFIR-0004`,
//! "operands do not match result domain") or `int(...)` was dropped.
//! The expected samples are those of the C++ reference.
//! The DSPs are self-contained: no standard library import.

use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use compiler::{Compiler, SignalFirLane};

const FRAMES: usize = 12;

/// Output of `process` for the input 1, 2, 3...; `count` is the sample index.
fn render(process: &str) -> Vec<f32> {
    let source = format!("count = (+(1) ~ _) - 1;\nprocess = {process};");
    let fbc = Compiler::new()
        .compile_source_to_interp_with_lane(
            "table_read_nature",
            &source,
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|error| panic!("`{process}` must compile: {error}"));
    let mut factory = read_fbc::<f32>(&mut fbc.as_bytes()).expect("read the program");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    let input: Vec<f32> = (0..FRAMES).map(|n| n as f32 + 1.0).collect();
    let mut output = vec![0.0_f32; FRAMES];
    instance
        .try_compute(FRAMES as i32, &[&input], &mut [&mut output])
        .expect("compute");
    output
}

fn samples(value: impl Fn(usize) -> f32) -> Vec<f32> {
    (0..FRAMES).map(value).collect()
}

#[test]
fn a_real_table_written_with_a_signal_that_simplifies_to_zero_compiles() {
    // `x - x` becomes the integer 0 after the first promotion. The read is at
    // a cell written one sample earlier, except at sample 0.
    let table = r"rwtable(8, 0.5, int(count % 8), x - x, int((count + 7) % 8))";
    let expected = |sign: f32| samples(move |n| if n == 0 { sign * 0.5 } else { 0.0 });
    assert_eq!(render(&format!(r"\(x).(0 - {table})")), expected(-1.0));
    assert_eq!(render(&format!(r"\(x).({table} * 1)")), expected(1.0));
}

#[test]
fn a_real_table_written_with_integers_is_read_as_real() {
    // Cell 3 is never written: it holds the initial 0.75.
    let unwritten = "rwtable(8, 0.75, 0, int(count), 3)";
    assert_eq!(render(unwritten), samples(|_| 0.75));
    assert_eq!(render(&format!("int({unwritten})")), samples(|_| 0.0));
    assert_eq!(render(&format!("{unwritten} * 3")), samples(|_| 2.25));
    assert_eq!(render(&format!("{unwritten} == 0")), samples(|_| 0.0));
}

#[test]
fn an_integer_table_written_with_reals_is_read_as_integer() {
    let written = "rwtable(8, 1, 0, count + 0.9, 0)";
    assert_eq!(render(written), samples(|n| n as f32));
    assert_eq!(
        render(&format!("{written} / 2")),
        samples(|n| n as f32 / 2.0)
    );
    assert_eq!(
        render(&format!("{written} % 3")),
        samples(|n| (n % 3) as f32)
    );
    assert_eq!(
        render(&format!("{written} & 1")),
        samples(|n| (n & 1) as f32)
    );
}
