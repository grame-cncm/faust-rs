//! A stateless input shared by the inputs of nested `ondemand` blocks is
//! computed in the block that reads it: the JIT renders the samples of the
//! same program where the input is also read outside, which keeps it there.
//! The generated structure is tested in
//! `crates/compiler/tests/ondemand_shared_inputs.rs`.

mod common;

use common::{Fixtures, probe};

const PRELUDE: &str = r#"
count = (+(1) ~ _) - 1;
tick = (count % 16) == 0;
third = ((+(1) ~ _) % 3) == 0;
e(x) = exp(-3 / ((x : + ~ *(0.5)) + 20));
nest(a, b) = a, ((third, b, a) : ondemand(+));
blocks(x) = (tick, e(x), e(x) * 2) : ondemand(nest);
"#;

#[test]
fn the_jit_renders_the_samples_of_the_input_computed_outside() {
    let fixtures = Fixtures::new("ondemand_shared_inputs");
    let inside = fixtures.write("inside.dsp", &format!("{PRELUDE}process = blocks;"));
    let outside = fixtures.write(
        "outside.dsp",
        &format!("{PRELUDE}process(x) = blocks(x) : (attach(_, e(x)), _);"),
    );
    for precision in ["--single", "--double"] {
        let (ok, stdout, stderr) = probe(&[
            &inside,
            "--in",
            "white",
            "-n",
            "2048",
            precision,
            "--quiet",
            "--compare",
            &outside,
            "--tolerance",
            "0",
            "--check",
            "block",
            "--check",
            "reset",
        ]);
        assert!(ok, "{precision}: {stdout}{stderr}");
    }
}
