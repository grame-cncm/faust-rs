//! One clocked block is one clock domain, whatever the depth of `~` it is read
//! at, and two blocks are two domains, whatever their de Bruijn indices look
//! like (2026-12-30, `propagate::engine::recursion_place`).
//!
//! The domain of a block is fixed during propagation, where a signal of an
//! enclosing recursion is written with an index relative to the depth. The
//! same block read by a loop and by the loop inside it has two spellings: it
//! was computed twice, with two copies of its state. The blocks of two sibling
//! loops can have one: they shared a domain, and with it the write position of
//! their long delay lines, which gave wrong samples.
//!
//! The expected samples come from programs in which the question does not
//! arise: the block computed once and wired to its two readers, or each loop
//! compiled alone. The DSPs are self-contained: no standard library import.
//!
//! `ma.SR` in the body of an `upsampling` or a `downsampling` is multiplied or
//! divided by the clock of the block, one more signal written outside the
//! recursions of the body (`propagate::engine::rate_clocks`). There the expected
//! samples come from the same program with the rate bound outside the blocks
//! and the factors written by hand.

use codegen::backends::cpp::CppOptions;
use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use compiler::{Compiler, SignalFirLane};

/// `n` counts the samples, `x` is an irregular input, and `clk` a clock that
/// is neither constant nor boolean: 0, 1, 2, 3, 4, 0...
const PRELUDE: &str = r#"
    n = (+(1) ~ _) - 1;
    x = ((n * 7) % 11) * 0.1;
    clk = n % 5;
    block(clock, x) = (clock, x) : WRAPPER(\(x).(sin(x) : + ~ *(0.5)));
"#;
const FRAMES: usize = 900;

fn source(wrapper: &str, program: &str) -> String {
    format!("{}{program}", PRELUDE.replace("WRAPPER", wrapper))
}

fn cpp(source: &str) -> String {
    Compiler::new()
        .compile_source_to_cpp_with_lane(
            "clocked_identity",
            source,
            &CppOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|error| panic!("C++ compilation failed: {error}\n{source}"))
}

/// Number of blocks of a program, each of which computes one sine.
fn blocks(source: &str) -> usize {
    cpp(source).matches("sin(").count()
}

fn domains(source: &str) -> usize {
    Compiler::new()
        .compile_source_to_signals("clocked_identity", source)
        .unwrap_or_else(|error| panic!("propagation failed: {error}\n{source}"))
        .clock_domains
        .len()
}

/// The outputs of a program without inputs.
fn render(source: &str) -> Vec<Vec<f32>> {
    let fbc = Compiler::new()
        .compile_source_to_interp_with_lane(
            "clocked_identity",
            source,
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|error| panic!("interp compilation failed: {error}\n{source}"));
    let mut factory = read_fbc::<f32>(&mut fbc.as_bytes()).expect("read the program");
    let width = usize::try_from(factory.num_outputs).expect("output count");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    let mut outputs = vec![vec![0.0_f32; FRAMES]; width];
    let mut lanes: Vec<&mut [f32]> = outputs.iter_mut().map(Vec::as_mut_slice).collect();
    instance
        .try_compute(FRAMES as i32, &[], &mut lanes)
        .expect("compute");
    for lane in &outputs {
        assert!(lane.iter().all(|sample| sample.is_finite()), "{source}");
        assert!(lane.iter().any(|&sample| sample != 0.0), "{source}");
    }
    outputs
}

#[test]
fn a_block_read_by_a_loop_and_by_the_loop_inside_it_is_computed_once() {
    for wrapper in ["ondemand", "upsampling", "downsampling"] {
        // A downsampling clock of 0 has no meaning.
        let nested = source(
            wrapper,
            r#"
            process = outer ~ _ with {
                outer(y) = b + (inner ~ _) with {
                    b = block(clk + 1, x + 0.1 * y);
                    inner(z) = 0.5 * z + b;
                };
            };"#,
        );
        let wired = source(
            wrapper,
            r#"
            process = outer ~ _ with {
                outer(y) = block(clk + 1, x + 0.1 * y) <: _, (inner ~ _) :> _;
                inner(z, b) = 0.5 * z + b;
            };"#,
        );
        assert_eq!(domains(&nested), 1, "{wrapper}");
        assert_eq!(blocks(&nested), 1, "{wrapper}:\n{}", cpp(&nested));
        assert_eq!(render(&nested), render(&wired), "{wrapper}");
    }
}

/// The deepest reader comes first: the recorded signals are then moved out of
/// binders, not into them.
#[test]
fn the_order_in_which_the_readers_are_met_does_not_matter() {
    let deepest_first = source(
        "ondemand",
        r#"
        process = outer ~ _ with {
            outer(y) = (inner ~ _) + b with {
                b = block(clk, x + 0.1 * y);
                inner(z) = (innermost ~ _) + 0.25 * z + b;
                innermost(w) = 0.5 * w + b;
            };
        };"#,
    );
    let wired = source(
        "ondemand",
        r#"
        process = outer ~ _ with {
            outer(y) = block(clk, x + 0.1 * y) <: (inner ~ _), _ :> _;
            inner(z, b) = (b : (innermost ~ _)) + 0.25 * z + b;
            innermost(w, b) = 0.5 * w + b;
        };"#,
    );
    assert_eq!(domains(&deepest_first), 1);
    assert_eq!(blocks(&deepest_first), 1);
    assert_eq!(render(&deepest_first), render(&wired));
}

/// The same inside the body of a block, itself read at two depths: 2 x 2
/// copies of the innermost block before.
#[test]
fn a_nested_block_is_shared_inside_the_domain_of_its_parent() {
    let nested = source(
        "ondemand",
        r#"
        parent(clock, u) = (clock, u) : ondemand(\(u).(o ~ _ with {
            o(y) = b + (i ~ _) with {
                b = block(((+(1) ~ _) % 3) == 0, u + 0.1 * y);
                i(z) = 0.4 * z + b;
            };
        }));
        process = outer ~ _ with {
            outer(y) = p + (inner ~ _) with {
                p = parent(clk == 0, x + 0.1 * y);
                inner(z) = 0.5 * z + p;
            };
        };"#,
    );
    let wired = source(
        "ondemand",
        r#"
        parent(clock, u) = (clock, u) : ondemand(\(u).(o ~ _ with {
            o(y) = block(((+(1) ~ _) % 3) == 0, u + 0.1 * y) <: _, (i ~ _) :> _;
            i(z, b) = 0.4 * z + b;
        }));
        process = outer ~ _ with {
            outer(y) = parent(clk == 0, x + 0.1 * y) <: _, (inner ~ _) :> _;
            inner(z, p) = 0.5 * z + p;
        };"#,
    );
    assert_eq!(domains(&nested), 2);
    assert_eq!(blocks(&nested), 1);
    assert_eq!(render(&nested), render(&wired));
}

/// Forward AD gives a block it augments a twin domain: the two spellings of
/// one block have one twin.
#[test]
fn the_twin_of_a_shared_block_is_shared() {
    let program = |outer: &str| {
        source(
            "ondemand",
            &format!(
                "p = hslider(\"p\", 0.7, 0, 1, 0.01); process = fad(outer ~ _, p) with {{ {outer} }};"
            ),
        )
    };
    let nested = program(
        "outer(y) = b + (inner ~ _) with {
             b = block(clk, p * x + 0.1 * y);
             inner(z) = 0.5 * z + p * b;
         };",
    );
    let wired = program(
        "outer(y) = block(clk, p * x + 0.1 * y) <: _, (inner ~ _) :> _;
         inner(z, b) = 0.5 * z + p * b;",
    );
    assert_eq!(blocks(&nested), 1, "{}", cpp(&nested));
    assert_eq!(cpp(&nested).matches("cos(").count(), 1);
    assert_eq!(render(&nested), render(&wired));
}

/// Two sibling loops whose blocks are one box, and whose clocks and inputs are
/// written with the same indices. The clocks fire at different samples, and a
/// delay of 300 fires is long enough for a circular line, whose write position
/// belongs to the domain.
#[test]
fn blocks_of_sibling_loops_keep_their_own_domain_and_delay_position() {
    let program = |outputs: &str| {
        source(
            "ondemand",
            &format!(
                "line = ondemand(sin <: _, @(300) :> + ~ *(0.5));
                 r1(y) = ((y > 0.5, x + 0.1 * y) : line) * 0.2 + 1;
                 r2(y) = ((y > 0.5, x + 0.1 * y) : line) * 0.2 + (n % 3) * 0.4;
                 process = {outputs};"
            ),
        )
    };
    let both = program("(r1 ~ _), (r2 ~ _)");
    assert_eq!(domains(&both), 2);
    assert_eq!(blocks(&both), 2);
    let alone = [render(&program("r1 ~ _")), render(&program("r2 ~ _"))].concat();
    assert_eq!(render(&both), alone);
}

/// At two depths, the same index names two loops and the same loop has two
/// indices: a block of the inner loop that reads the inner loop is not the
/// block of the outer loop that reads the outer one.
#[test]
fn a_block_that_reads_the_inner_loop_is_not_the_one_that_reads_the_outer_loop() {
    let program = |inner_clock: &str, inner_input: &str| {
        source(
            "ondemand",
            &format!(
                "process = outer ~ _ with {{
                     outer(y) = od(clk, 0.3 * y) + (inner ~ _) with {{
                         inner(z) = 0.5 * od({inner_clock}, {inner_input}) + x;
                     }};
                 }};
                 od(clock, u) = (clock, u) : ondemand(sin : + ~ *(0.5));"
            ),
        )
    };
    let same_loop = program("clk", "0.3 * y");
    assert_eq!((domains(&same_loop), blocks(&same_loop)), (1, 1));
    for (clock, input, difference) in [
        ("clk", "0.3 * z", "the loop read"),
        ("clk", "0.4 * y", "the input"),
        ("clk + 1", "0.3 * y", "the clock"),
    ] {
        let two = program(clock, input);
        assert_eq!((domains(&two), blocks(&two)), (2, 2), "{difference}");
    }
}

/// The same block, on the same signals, in the bodies of two blocks: it runs
/// at the fires of each.
#[test]
fn a_block_nested_in_two_domains_is_two_blocks() {
    let program = |outputs: &str| {
        source(
            "ondemand",
            &format!(
                "body = (((+(1) ~ _) % 2) == 0, (+(1) ~ _) * 0.1) : ondemand(sin : + ~ *(0.5));
                 a(y) = ((clk == 0) : ondemand(body)) + 0.1 * y;
                 b(y) = ((clk > 1) : ondemand(body)) + 0.1 * y;
                 process = {outputs};"
            ),
        )
    };
    let both = program("(a ~ _), (b ~ _)");
    assert_eq!(domains(&both), 4);
    assert_eq!(blocks(&both), 2);
    let alone = [render(&program("a ~ _")), render(&program("b ~ _"))].concat();
    assert_eq!(render(&both), alone);
}

/// Renders `program` with `SR` for each `RATE[factors]`, then with the rate
/// bound at the top level, where nothing adapts it, and the factors written
/// out. Returns the first, once equal to the second.
///
/// The clocks take several values and come from the loop around the block.
fn assert_rate_is_adapted(program: &str) -> String {
    let prelude = r#"
        SR = fconstant(int fSamplingFreq, <math.h>);
        factor(v) = int(abs(v) * 7) % 3 + 2;
        scaled(r) = r / 480000;
        // `x` and enough distinct constants for the result memo to be past its
        // warm-up when the block that reads them is propagated.
        warm = x + 0.0001 * (par(i, 32, par(j, 40, 0.001 * (40 * i + j))) :> _);
    "#;
    let mut adapted = String::new();
    let mut by_hand = String::new();
    let mut rest = program;
    while let Some(start) = rest.find("RATE[") {
        let end = start + rest[start..].find(']').expect("closed RATE");
        for text in [&mut adapted, &mut by_hand] {
            text.push_str(&rest[..start]);
        }
        adapted.push_str("scaled(SR)");
        by_hand.push_str(&format!("scaled(sr0 {})", &rest[start + 5..end]));
        rest = &rest[end + 1..];
    }
    let [adapted, by_hand] = [adapted, by_hand].map(|text| {
        source(
            "ondemand",
            &format!("{prelude}{text}{rest}\nprocess = SR : \\(sr0).(outer(sr0) ~ _);"),
        )
    });
    assert_eq!(render(&adapted), render(&by_hand), "{adapted}");
    adapted
}

#[test]
fn the_sampling_rate_of_a_multirate_block_is_the_same_in_the_loops_of_its_body() {
    for (wrapper, op) in [("upsampling", "*"), ("downsampling", "/")] {
        for x in ["x", "warm"] {
            assert_rate_is_adapted(&format!(
                r#"outer(sr0, y) = (factor(y), 0.1 * y + {x})
                       : {wrapper}(\(u).((0.5 * _ + u + RATE[{op} factor(y)]) ~ _))
                       : *(0.3) : +(0.3);"#
            ));
            // Three depths, the shallowest read first, then the deepest.
            for body in [
                "R + ((0.5 * _ + u + R + ((0.25 * _ + R) ~ _)) ~ _)",
                "((0.5 * _ + u + ((0.25 * _ + R) ~ _) + R) ~ _) + R",
            ] {
                let body = body.replace('R', &format!("RATE[{op} factor(y)]"));
                assert_rate_is_adapted(&format!(
                    r#"outer(sr0, y) = (factor(y), 0.1 * y + {x})
                           : {wrapper}(\(u).({body})) : *(0.2) : +(0.3);"#
                ));
            }
        }
    }
}

/// Each clock is written at the depth of its own wrapper: here `y` is two
/// loops away from the rate, and `z` one.
#[test]
fn the_factors_of_nested_blocks_come_from_their_own_loops() {
    let ops = [("upsampling", "*"), ("downsampling", "/")];
    for (outer, outer_op) in ops {
        for (inner, inner_op) in ops {
            assert_rate_is_adapted(&format!(
                r#"outer(sr0, y) = (factor(y), 0.1 * y + x) : {outer}(body) : *(0.2) : +(0.3) with {{
                       body(u) = middle ~ _ with {{
                           middle(z) = (factor(z), u + 0.1 * z)
                               : {inner}(\(v).((0.25 * _ + v
                                   + RATE[{inner_op} factor(z) {outer_op} factor(y)]) ~ _))
                               : *(0.3) : +(0.2);
                       }};
                   }};"#
            ));
        }
    }
}

/// A block that only reads the rate has no input to tell the depths apart. It
/// is one block all the same, read at three depths of the body around it.
#[test]
fn a_block_that_reads_the_rate_at_several_depths_is_one_block() {
    for (wrapper, op) in [("upsampling", "*"), ("downsampling", "/")] {
        for body in [
            "held + ((0.5 * _ + u + held + ((0.25 * _ + held) ~ _)) ~ _)",
            "((0.5 * _ + u + ((0.25 * _ + held) ~ _) + held) ~ _) + held",
        ] {
            let program = assert_rate_is_adapted(&format!(
                r#"outer(sr0, y) = (factor(y), 0.1 * y + x)
                       : {wrapper}(\(u).({body})) : *(0.2) : +(0.3) with {{
                       held = (n % 3 == 0) : ondemand(sin(RATE[{op} factor(y)]) : + ~ *(0.5));
                   }};"#
            ));
            assert_eq!(domains(&program), 2, "{program}");
            assert_eq!(blocks(&program), 1, "{program}");
        }
    }
}
