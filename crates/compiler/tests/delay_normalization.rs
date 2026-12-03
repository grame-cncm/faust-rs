//! Delay normalization outside `ondemand`, as in the reference compiler.
//!
//! The pinned C++ reference clocks every top-level signal with the root clock
//! (`faust -norm` prints `Delay(clocked(H0, IN[0]), 3)` for
//! `_ : _' : _' : _'`), so `normalizeDelayTerm` always reaches
//! `clockNormalizeDelayTerm` (`compiler/normalize/normalize.cpp`) and folds
//! `(x@n)@m` into `x@(n+m)` everywhere. faust-rs leaves the root clock
//! implicit; until 2026-12-03 it skipped those rules for unclocked operands,
//! so each `'` of a chain got its own one-sample delay line.
//! `LazyLimiter.dsp` (magnetophon/LazyLimiter, a 1024-stage `_'` chain per
//! channel) then emitted 2049 `fVec[2]` lines and 9x the C++ code, enough to
//! crash clang.
//!
//! Expected shapes taken from faust 2.84.3 (the pinned reference) on
//! 2026-12-03, which declares exactly these line sizes (`fVec0SE[4]`,
//! `fVec0SE[5]`, `fVec0SE[3]`): a line read up to `@n` holds `n + 1` samples.

use compiler::Compiler;

fn cpp(name: &str, source: &str) -> String {
    Compiler::new()
        .compile_source_to_cpp(name, source, &codegen::backends::cpp::CppOptions::default())
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The sizes of the `fVec` delay lines declared as class fields.
fn delay_line_sizes(cpp: &str) -> Vec<usize> {
    cpp.lines()
        .filter_map(|line| {
            let decl = line.trim().strip_prefix("float ")?;
            if !decl.starts_with("fVec") {
                return None;
            }
            let open = decl.find('[')?;
            let close = decl[open..].find(']')? + open;
            decl[open + 1..close].parse().ok()
        })
        .collect()
}

#[test]
fn chained_one_sample_delays_share_one_delay_line() {
    let out = cpp("chain.dsp", "process = _ : _' : _' : _';");
    assert_eq!(delay_line_sizes(&out), vec![4], "{out}");
}

#[test]
fn delays_in_a_seq_chain_share_one_delay_line() {
    // The shape of LazyLimiter's `attackGRYann`, four stages instead of 1024:
    // each stage delays the previous stage's delayed copy by one sample.
    let out = cpp(
        "seq.dsp",
        "process = (0,_) : seq(i, 4, ((_, ((_') <: (_*(i+1), _))) : min, _)) : (_, !);",
    );
    assert_eq!(delay_line_sizes(&out), vec![5], "{out}");
}

#[test]
fn a_constant_factor_moves_out_of_the_delay() {
    // `(0.5*x)'` and `x''` read the same delay line once `(k*x)@d` becomes
    // `k*(x@d)`, as C++ prints `*(0.5f, Delay(clocked(H0, IN[0]), 1))`.
    let out = cpp("factor.dsp", "process = _ <: (0.5*_)', _'';");
    assert_eq!(delay_line_sizes(&out), vec![3], "{out}");
}
