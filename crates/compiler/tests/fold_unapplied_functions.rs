//! A number is read at compile time from a box that holds an unapplied function.
//!
//! An iteration count, an argument matched against a rule on a number, a widget
//! parameter or a route size is folded to a number by propagating its box. C++
//! propagates `a2sb(box)` (`isBoxNumeric`, `eval2int`, `eval2double`), where a
//! function left unapplied in a composition, `2 : \(x).(x + 1)`, is a symbolic
//! box. The fold propagated the box as evaluated, where it is still a closure,
//! and read no number from a box that held one anywhere, even in a part the
//! number does not depend on: `dk.circuit` reads the kinds and the nodes of its
//! netlist from the list that also holds the values, and a value smoothed by
//! `si.smoo`, a lambda, made every count "not an integer constant"
//! (`FRS-EVAL-0004`). On a rule the miss was silent: the rule on a number was
//! passed over for the rule on a variable.
//!
//! The expected values are those of C++ Faust 2.98.0 on the same programs,
//! except for the three programs that pass a function written by rules as an
//! argument (`a_function_is_no_number`): C++ refuses them, DIFF-BEH-038.

use std::io::Cursor;

use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use compiler::Compiler;

/// A list of two elements: a number, and a value that goes through a lambda.
const NET: &str = "net = 3, (2.2 : \\(x).(x + 1));\nn = net : _, !;\n";

/// Renders one frame of a program with `inputs` inputs, all at 1, and one output
/// per entry of `expected`, and compares it with `expected`.
fn assert_first_frame(name: &str, source: &str, inputs: usize, expected: &[f32]) {
    let fbc = Compiler::new()
        .compile_source_to_interp(name, source, &InterpOptions::default())
        .unwrap_or_else(|e| panic!("{name}: {e:?}\n{source}"));
    let mut reader = Cursor::new(fbc);
    let mut factory = read_fbc::<f32>(&mut reader).expect("parse fbc");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    assert_eq!(instance.get_num_inputs() as usize, inputs, "{name}");
    assert_eq!(
        instance.get_num_outputs() as usize,
        expected.len(),
        "{name}"
    );
    let ones = vec![vec![1.0_f32; 1]; inputs];
    let ins: Vec<&[f32]> = ones.iter().map(Vec::as_slice).collect();
    let mut buffers = vec![vec![0.0_f32; 1]; expected.len()];
    let mut outs: Vec<&mut [f32]> = buffers.iter_mut().map(|b| b.as_mut_slice()).collect();
    instance.try_compute(1, &ins, &mut outs).expect("compute");
    let got: Vec<f32> = buffers.iter().map(|b| b[0]).collect();
    assert_eq!(got, expected, "{name}:\n{source}");
}

/// The code of the first diagnostic of a program that must not compile.
fn error_code(name: &str, source: &str) -> &'static str {
    let err = Compiler::new()
        .compile_source_to_signals(name, source)
        .expect_err(name);
    err.diagnostic_bundle().as_slice()[0].code.0
}

#[test]
fn a_count_is_read_next_to_an_unapplied_function() {
    for (name, source, inputs, expected) in [
        // the count itself goes through the lambda: 2 + 1
        (
            "count-through-lambda",
            "process = par(i, 2 : \\(x).(x + 1), _);".to_owned(),
            3,
            vec![1.0, 1.0, 1.0],
        ),
        (
            "count-par",
            format!("{NET}process = par(i, n, _);"),
            3,
            vec![1.0, 1.0, 1.0],
        ),
        (
            "count-seq",
            format!("{NET}process = seq(i, n, +(1));"),
            1,
            vec![4.0],
        ),
        (
            "count-sum",
            format!("{NET}process = sum(i, n, i);"),
            0,
            vec![3.0],
        ),
        (
            "count-prod",
            format!("{NET}process = prod(i, n, i + 1);"),
            0,
            vec![6.0],
        ),
        // a function of one definition, used as a box
        (
            "count-named-function",
            "g(x) = x + 1;\nnet = 3, (2.2 : g);\nn = net : _, !;\nprocess = sum(i, n, i);"
                .to_owned(),
            0,
            vec![3.0],
        ),
        // rules that accept a slot have a symbolic box
        (
            "count-rules",
            "g(0) = 1;\ng(x) = x + 1;\nnet = 3, (2.2 : g);\nn = net : _, !;\nprocess = sum(i, n, i);"
                .to_owned(),
            0,
            vec![3.0],
        ),
        // the smoother of `si.smooth`: a lambda around a recursion
        (
            "count-smoother",
            "smooth(s) = \\(x).(fb ~ _ with { fb(y) = s * (y - x) + x; });\n\
             net = 3, (2.2 : smooth(0.5));\nn = net : _, !;\nprocess = sum(i, n, i);"
                .to_owned(),
            0,
            vec![3.0],
        ),
        // a recursion on a lambda
        (
            "count-recursive-lambda",
            "net = 3, (\\(y).(0.5 * y + 1.0) ~ _);\nn = net : _, !;\nprocess = sum(i, n, i);"
                .to_owned(),
            0,
            vec![3.0],
        ),
    ] {
        assert_first_frame(name, &source, inputs, &expected);
    }
}

#[test]
fn a_netlist_is_read_next_to_a_smoothed_value() {
    // the shape of `dk.circuit`: five numbers per component, its kind first and
    // its value last; the kinds are counted from the whole list
    let source = "sel(i, n) = route(n, 1, (i + 1, 1));\n\
        smooth(s) = \\(x).(fb ~ _ with { fb(y) = s * (y - x) + x; });\n\
        net = 3, 1, 0, 0, 0,   0, 1, 2, 0, (2200.0 : smooth(0.999)),   1, 2, 0, 0, 10e-9;\n\
        nc = outputs(net) / 5;\n\
        typ(m) = net : sel(5 * m, outputs(net));\n\
        count(t) = par(m, nc, typ(m) == t) :> _;\n\
        process = par(i, count(3) + count(0) + count(1), _);";
    assert_first_frame("netlist", source, 3, &[1.0, 1.0, 1.0]);
}

#[test]
fn a_rule_on_a_number_reads_it_next_to_an_unapplied_function() {
    for (name, source) in [
        (
            "rule-top-level",
            format!("{NET}f(3) = 10;\nf(k) = 20;\nprocess = f(n);"),
        ),
        // the number is one element of the argument
        (
            "rule-in-a-list",
            format!("{NET}f((3, y)) = 10;\nf((k, y)) = 20;\nprocess = f((n, 7));"),
        ),
        // the lambda is in the pattern
        (
            "rule-pattern",
            "f(2 : \\(x).(x + 1)) = 10;\nf(k) = 20;\nprocess = f(3);".to_owned(),
        ),
    ] {
        assert_first_frame(name, &source, 0, &[10.0]);
    }
}

#[test]
fn widget_and_route_parameters_are_read_next_to_an_unapplied_function() {
    assert_first_frame(
        "slider-init",
        &format!("{NET}process = hslider(\"v\", n, 0, 10, 1);"),
        0,
        &[3.0],
    );
    assert_first_frame(
        "route-sizes",
        &format!("{NET}process = (5, 6, 7) : route(n, n, (1, 3), (2, 2), (3, 1));"),
        0,
        &[7.0, 6.0, 5.0],
    );
}

#[test]
fn a_function_is_no_number() {
    // a function that waits for its argument, alone or in a list, is no count
    for (name, source) in [
        ("lambda-as-count", "process = par(i, \\(x).(x + 1), _);"),
        (
            "list-with-lambda-as-count",
            "process = par(i, (3, \\(x).(x + 1)), _);",
        ),
        // recursive rules do not end on the slot they would be lowered with
        (
            "recursive-rules-under-a-count",
            "fact(0) = 1;\nfact(n) = n * fact(n - 1);\nprocess = par(i, (3 : fact), _);",
        ),
    ] {
        assert_eq!(error_code(name, source), "FRS-EVAL-0004", "{name}");
    }
    // given to rules on numbers, it goes to the rule on a variable, and is
    // applied there. C++ Faust 2.98.0 refuses these three programs: it lowers
    // the rules to know whether they are a number ("pattern matching failed",
    // "stack overflow in eval"), DIFF-BEH-038
    assert_first_frame(
        "rules-given-to-rules",
        "D(0) = 1;\nD(1) = 2;\nh(0) = 100;\nh(F) = F(1);\nprocess = h(D);",
        0,
        &[2.0],
    );
    assert_first_frame(
        "recursive-rules-given",
        "fact(0) = 1;\nfact(n) = n * fact(n - 1);\napply(f, x) = f(x);\nprocess = apply(fact, 4);",
        0,
        &[24.0],
    );
    assert_first_frame(
        "list-of-rules-given",
        "D(0) = 1;\nD(1) = 2;\nE(0) = 3;\nE(1) = 4;\nfirst((a, b)) = a;\nsecond((a, b)) = b;\n\
         f(L) = first(L)(0) + second(L)(1);\nprocess = f((D, E));",
        0,
        &[5.0],
    );
}

#[test]
fn rules_left_unapplied_in_the_diagram_are_refused() {
    // rules on numbers have no symbolic box
    assert_eq!(
        error_code("rules-unapplied", "D(0) = 1;\nD(1) = 2;\nprocess = D;"),
        "FRS-EVAL-0099"
    );
    // recursive rules do not end on a slot: the recursion is named
    assert_eq!(
        error_code(
            "recursive-rules-unapplied",
            "fact(0) = 1;\nfact(n) = n * fact(n - 1);\nprocess = 3 : fact;"
        ),
        "FRS-EVAL-0012"
    );
}
