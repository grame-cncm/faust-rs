//! Reductions of real-world programs that C++ Faust 2.84.3 (`8eebea429`)
//! compiles and faust-rs refused, found by `scripts/powered_by_faust_diff.py`
//! over the "Powered by Faust" projects on 2026-12-04 (journal of that day).
//!
//! The foreign constants of the guitarix tube models are checked by building
//! and running the generated code in `foreign_dependencies.rs`, and the
//! `library` lookup of the `seam.*.lib` files in `import_search_order.rs`.

use codegen::backends::cpp::CppOptions;
use compiler::Compiler;

fn cpp(name: &str, source: &str) -> String {
    Compiler::new()
        .compile_source_to_cpp(name, source, &CppOptions::default())
        .unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// `shashankkhare/faust_min` `thunder.dsp` splits one signal into every
/// argument of `re.zita_rev1_stereo`, so `fsmax` is a signal and a delay
/// amount is `int(2^max(1, ceil(log(floor(0.5 + fsmax * k)) / log(2))))`.
/// With `f` in `[-1, 1]` the argument of `log` is in `[-1, 0]`; C++ gives
/// `[-inf, -inf]` (closed domain `[0, +inf]`), `max(1, ...)` makes it 1, and
/// the delay is valid. faust-rs had an open domain, an empty interval, and
/// "delay interval is empty".
#[test]
fn a_logarithm_at_zero_keeps_a_delay_amount_valid() {
    let code = cpp(
        "log_delay.dsp",
        "process(x, f) = x @ int(max(1.0, log(floor(f * 0.02))));\n",
    );
    assert!(code.contains("compute("), "{code}");
}

/// `bgaster/aa_examples` `nuke.dsp`: each voice of
/// `par(n, 2, vgroup("aavoice%n", voice))` has `hslider("/Filter", ...)`.
/// The absolute label drops the voice's group, both occurrences are the same
/// C++ signal, and the interface has one `Filter` slider read by both voices.
/// faust-rs refused the program ("UI path '/nuke/Filter' is claimed by 2
/// controls").
#[test]
fn an_absolute_widget_shared_by_two_voices_is_one_slider() {
    let code = cpp(
        "voices.dsp",
        "process = par(n, 2, vgroup(\"v%n\", hslider(\"/F\", 0.5, 0, 1, 0.01)));\n",
    );
    assert_eq!(
        code.matches("addHorizontalSlider(\"F\"").count(),
        1,
        "{code}"
    );
    assert!(!code.contains("fHslider1"), "{code}");
}

/// The same path claimed by two different widgets stays an error, as in C++
/// ("path '/x/F' is already used").
#[test]
fn two_different_widgets_on_one_absolute_path_stay_an_error() {
    let error = Compiler::new()
        .compile_source_to_cpp(
            "clash.dsp",
            "process = vgroup(\"a\", hslider(\"/F\", 0.5, 0, 1, 0.01)), \
             vgroup(\"b\", hslider(\"/F\", 0.4, 0, 1, 0.01));\n",
            &CppOptions::default(),
        )
        .expect_err("two widgets on one path");
    assert!(
        error.to_string().contains("duplicated control path"),
        "{error}"
    );
}
