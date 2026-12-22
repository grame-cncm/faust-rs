//! A delay line of the body of a guarded block, read by a block nested in it,
//! belongs to the outer block: it advances at each fire of that block, and
//! neither at each sample nor only when the inner block fires.
//!
//! The delay planner placed it one domain too high, and the lowering then
//! refused the program with `FRS-SFIR-0004` ("missing pre-allocated delay
//! line"), or found a line too short when the outer block delayed the same
//! signal. The expected samples are computed by hand from the definition of
//! `ondemand` and are those of the C++ reference.
//! The DSPs are self-contained: no standard library import.

use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use compiler::{Compiler, SignalFirLane};

/// The outer block fires at samples 0, 4, 8..., and the nested one at the
/// outer fires 0, 3, 6...
const PRELUDE: &str = r#"
    count = (+(1) ~ _) - 1;
    tick = (count % 4) == 0;
    third = (count % 3) == 0;
    outer(body, x) = (tick, x) : ondemand(body);
"#;
const FRAMES: usize = 96;

/// Output of `process` for the input 1, 2, 3...
fn render(process: &str) -> Vec<f64> {
    let source = format!("{PRELUDE}\nprocess = {process};");
    let fbc = Compiler::new()
        .compile_source_to_interp_with_lane(
            "ondemand_nested_delay",
            &source,
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|error| panic!("`{process}` must compile: {error}"));
    let mut factory = read_fbc::<f32>(&mut fbc.as_bytes()).expect("read the program");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    let input: Vec<f32> = (0..FRAMES).map(input_at).collect();
    let mut output = vec![0.0_f32; FRAMES];
    instance
        .try_compute(FRAMES as i32, &[&input], &mut [&mut output])
        .expect("compute");
    output.into_iter().map(f64::from).collect()
}

fn input_at(sample: usize) -> f32 {
    sample as f32 + 1.0
}

/// Samples held by the nested block when it reads `value(fire)`, `fire` being
/// the index of the outer block's fire.
fn held_by_nested(value: impl Fn(usize) -> f64) -> Vec<f64> {
    (0..FRAMES).map(|n| value(n / 4 / 3 * 3)).collect()
}

/// Input read by the outer block `delay` fires before `fire`.
fn fired_input(fire: usize, delay: usize) -> f64 {
    fire.checked_sub(delay)
        .map_or(0.0, |fire| f64::from(input_at(4 * fire)))
}

#[test]
fn the_nested_block_reads_a_line_that_advances_at_each_outer_fire() {
    type Expected = fn(usize) -> f64;
    let cases: [(&str, Expected); 5] = [
        ("(third, a @ 3) : ondemand(_)", |f| fired_input(f, 3)),
        ("(third, (a * 2) @ 3) : ondemand(_)", |f| {
            2.0 * fired_input(f, 3)
        }),
        ("(third, (a @ 3) @ 2) : ondemand(_)", |f| fired_input(f, 5)),
        // Two inputs, one line with two taps.
        ("(third, a @ 1, a @ 2) : ondemand(-)", |f| {
            fired_input(f, 1) - fired_input(f, 2)
        }),
        // The nested block delays its own fires, three outer fires apart.
        ("(third, a @ 1) : ondemand(@(1))", |f| {
            f.checked_sub(3).map_or(0.0, |f| fired_input(f, 1))
        }),
    ];
    for (nested, expected) in cases {
        assert_eq!(
            render(&format!("outer(\\(a).({nested}))")),
            held_by_nested(expected),
            "{nested}"
        );
    }
}

/// The outer block's own tap is the shorter one: the line was sized for it
/// alone, and the nested block read past its end, without an error.
#[test]
fn a_line_read_by_both_blocks_is_sized_for_the_longest_tap() {
    let expected: Vec<f64> = (0..FRAMES)
        .map(|n| fired_input(n / 4, 1) + fired_input(n / 12 * 3, 3))
        .collect();
    assert_eq!(
        render("outer(\\(a).(a @ 1 + ((third, a @ 3) : ondemand(_))))"),
        expected
    );
}

#[test]
fn a_line_two_levels_up_belongs_to_the_block_that_writes_it() {
    // The innermost block fires at each fire of the middle one.
    let process = "outer(\\(a).((third, a @ 3) : ondemand(\\(b).((b > -1, b @ 1) : ondemand(_)))))";
    let expected = held_by_nested(|f| f.checked_sub(3).map_or(0.0, |f| fired_input(f, 3)));
    assert_eq!(render(process), expected);
}

#[test]
fn a_nested_downsampling_reads_the_line_too() {
    assert_eq!(
        render("outer(\\(a).((3, a @ 3) : downsampling(_)))"),
        held_by_nested(|f| fired_input(f, 3))
    );
}
