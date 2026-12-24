//! `fad` through a table written at run time (`rwtable`), and the primal of
//! nodes without a derivative rule inside a recursion.
//!
//! A cell holds the last value written in it, so a read has the derivative
//! that value had when it was written: each lane writes it in a table of its
//! own, at the same position. Until 2026-12-24 such a read had a zero
//! tangent, in silence.
//!
//! The same change repaired the primal: a table, `floor` or `rint` reading a
//! recursion kept the slot numbers from before the recursion was augmented
//! with its tangents, and `fad` changed the sound of the program.
//!
//! Expected values are closed forms, or the program without `fad`. The DSPs
//! are self-contained: no standard library import.

use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use compiler::{Compiler, SignalFirLane};

const FRAMES: usize = 24;

const PRELUDE: &str = r#"
n = (+(1) ~ _) - 1;
w = n % 8;
d = hslider("d", 0.5, 0, 1, 0.01);
e = hslider("e", 0.25, 0, 1, 0.01);
"#;

/// The outputs of `process`, one vector per output.
fn render(body: &str) -> Vec<Vec<f32>> {
    let source = format!("{PRELUDE}{body}");
    let fbc = Compiler::new()
        .compile_source_to_interp_with_lane(
            "fad_written_table",
            &source,
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|error| panic!("`{body}` must compile: {error}"));
    let mut factory = read_fbc::<f32>(&mut fbc.as_bytes()).expect("read the program");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    let outputs = usize::try_from(instance.get_num_outputs()).expect("outputs");
    let mut rendered = vec![vec![0.0_f32; FRAMES]; outputs];
    let mut slices: Vec<&mut [f32]> = rendered.iter_mut().map(Vec::as_mut_slice).collect();
    instance
        .try_compute(FRAMES as i32, &[], &mut slices)
        .expect("compute");
    rendered
}

fn assert_samples(actual: &[f32], expected: impl Fn(usize) -> f32, what: &str) {
    for (n, &value) in actual.iter().enumerate() {
        let wanted = expected(n);
        assert!(
            (value - wanted).abs() <= 1.0e-5 * wanted.abs().max(1.0),
            "{what}, sample {n}: {value} instead of {wanted}"
        );
    }
}

#[test]
fn a_read_has_the_derivative_of_the_value_written() {
    let out = render("process = fad(rwtable(8, 0.0, w, d * d * d, w), d);");
    assert_samples(&out[0], |_| 0.125, "primal");
    assert_samples(&out[1], |_| 0.75, "tangent");
}

#[test]
fn a_read_has_the_derivative_of_the_time_of_the_write() {
    // Read five cells ahead, so three samples late; the first three reads
    // are at cells not written yet.
    let out = render("process = fad(rwtable(8, 0.1, w, d * n, (w + 5) % 8), d);");
    let late = |n: usize| n.checked_sub(3).map(|n| n as f32);
    assert_samples(&out[0], |n| late(n).map_or(0.1, |n| 0.5 * n), "primal");
    assert_samples(&out[1], |n| late(n).unwrap_or(0.0), "tangent");
}

#[test]
fn each_seed_has_its_own_derivatives() {
    let out = render("process = fad(rwtable(8, 0.0, w, d * d * e, w), (d, e));");
    assert_eq!(out.len(), 3);
    assert_samples(&out[1], |_| 0.25, "d/dd");
    assert_samples(&out[2], |_| 0.25, "d/de");
}

#[test]
fn a_table_that_feeds_itself_accumulates_the_derivative() {
    // y = 1 + d * y, three samples late: y -> 1 / (1 - d), y' -> 1 / (1 - d)^2.
    let body = "loop = (\\(y).(rwtable(8, 0.0, w, y * d + 1, (w + 6) % 8))) ~ _;";
    let out = render(&format!("{body}process = fad(loop, d);"));
    let (mut y, mut t) = (vec![0.0_f32; FRAMES], vec![0.0_f32; FRAMES]);
    let (mut cells, mut slopes) = ([0.0_f32; 8], [0.0_f32; 8]);
    for n in 0..FRAMES {
        let (before, slope) = if n == 0 {
            (0.0, 0.0)
        } else {
            (y[n - 1], t[n - 1])
        };
        cells[n % 8] = before * 0.5 + 1.0;
        slopes[n % 8] = slope * 0.5 + before;
        y[n] = cells[(n + 6) % 8];
        t[n] = slopes[(n + 6) % 8];
    }
    assert!(t[FRAMES - 1] > 2.0, "the reference must accumulate");
    assert_samples(&out[0], |n| y[n], "primal");
    assert_samples(&out[1], |n| t[n], "tangent");
}

#[test]
fn a_table_of_integers_has_no_derivative() {
    // `rwtable(8, 0, ...)` converts what is written to an integer, as `int`.
    let out = render("process = fad(rwtable(8, 0, w, d * 7, w), d);");
    assert_samples(&out[0], |_| 3.0, "primal");
    assert_samples(&out[1], |_| 0.0, "tangent");
    // An integer that is computed, through a recursion.
    let out = render("process = fad(rwtable(8, (+(1) ~ _) % 4, w, d * 7, w), d);");
    assert_samples(&out[0], |_| 3.0, "primal");
    assert_samples(&out[1], |_| 0.0, "tangent");
}

#[test]
fn a_position_has_no_derivative() {
    let out = render("process = fad(rwtable(8, 0.0, w, n, int(d * 4)), d);");
    assert_samples(&out[1], |_| 0.0, "tangent");
}

#[test]
fn a_table_inside_a_clocked_block_is_differentiated() {
    let cell = "cell(g) = rwtable(8, 0.0, (+(1) ~ _) % 8, g * g, (+(1) ~ _) % 8);";
    for process in [
        "process = fad(d : \\(g).((1 - n % 2, g) : ondemand(cell)), d);",
        "process = (1 - n % 2, d) : ondemand(\\(g).(fad(cell(g), g)));",
    ] {
        let out = render(&format!("{cell}{process}"));
        assert_samples(&out[0], |_| 0.25, process);
        assert_samples(&out[1], |_| 1.0, process);
    }
}

#[test]
fn fad_keeps_the_sound_of_a_node_that_reads_the_second_signal_of_a_recursion() {
    for node in [
        "rwtable(8, 0.0, w, b * 0.25 + d, w)",
        "rwtable(8, 0, w, b * 1.5 + 1, w)",
        "floor(b * 1.5) + 1",
        "rint(b * 1.5) + 1",
    ] {
        let program = format!("p = (\\(a, b).(a * 0.5 + d, {node} + a)) ~ (_, _);");
        let plain = render(&format!("{program}process = p;"));
        let dual = render(&format!("{program}process = fad(p, d);"));
        assert_eq!(plain[0], dual[0], "{node}: first signal");
        assert_eq!(plain[1], dual[2], "{node}: second signal");
    }
}
