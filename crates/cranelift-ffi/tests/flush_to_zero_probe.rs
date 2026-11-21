//! `-ftz 1|2` through the Cranelift JIT: the decaying probe of
//! `crates/compiler/tests/flush_to_zero.rs` crosses the subnormal range (23
//! subnormal samples out of 1200 in single precision, 52 in double precision)
//! unless its recursion is flushed, and the flush leaves sample 1 at -0.5.
//! `-ftz 2` bitcasts `f32 -> i32` / `f64 -> i64` (C++ issue #1407).

mod common;
use common::probe_source;

const DECAY: &str = "process = 1-1' : + ~ *(-0.5);";

/// `(subnormal count, frame 1)` of a 1200-frame render under `args`.
fn render(name: &str, args: &[&str]) -> (usize, String) {
    let mut all = vec!["-n", "1200"];
    all.extend_from_slice(args);
    let (ok, stdout, stderr) = probe_source(name, DECAY, &all);
    assert!(ok, "{args:?}:\n{stderr}");
    // The statistics go to stderr, the frames to stdout.
    let stats = stderr
        .lines()
        .find(|line| line.starts_with("# out0:"))
        .unwrap_or_else(|| panic!("no statistics in:\n{stderr}"));
    let subnormal = stats
        .split_whitespace()
        .find_map(|field| field.strip_prefix("subnormal="))
        .map_or(0, |n| n.parse().expect("a count"));
    let frame1 = stdout
        .lines()
        .find_map(|line| line.strip_prefix("1,"))
        .unwrap_or_else(|| panic!("no frame 1 in:\n{stdout}"))
        .to_owned();
    (subnormal, frame1)
}

#[test]
fn ftz_flushes_the_subnormal_tail_in_both_precisions() {
    for (precision, expected) in [("--single", 23), ("--double", 52)] {
        let (plain, frame1) = render("ftz0", &[precision]);
        assert_eq!(
            plain, expected,
            "{precision}: the probe must cross the range"
        );
        assert_eq!(frame1, "-0.5");
        for mode in ["1", "2"] {
            let (flushed, frame1) = render("ftz", &[precision, "-ftz", mode]);
            assert_eq!(flushed, 0, "{precision} -ftz {mode}");
            assert_eq!(frame1, "-0.5", "{precision} -ftz {mode}");
        }
    }
}
