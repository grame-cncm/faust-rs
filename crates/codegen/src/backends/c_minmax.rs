//! The real `max` and `min` of the `c` and `cpp` backends: the
//! `faustmax*`/`faustmin*` helpers of upstream Faust 2.95.
//!
//! # Source provenance (C++)
//! Upstream master-dev `f03d5f17e` ("max and min : maximumNumber and
//! minimumNumber of IEEE 754-2019 (C, cpp, ocpp)") and `bcd79b646` (arm64):
//! `xtendedCodegen::minMaxForm`, `minMaxHelper`, `zeroLiteral` and
//! `printMinMaxHelpers` (`compiler/extended/xtendedCodegen.{hh,cpp}`), called
//! from `maxprim.hh`/`minprim.hh`. The pinned reference (`8eebea429`, Faust
//! 2.84.3) still writes `std::fmax`/`std::fmin` (`fmax`/`fmin` in C).
//!
//! # Why
//! A real `max`/`min` was written `std::fmax(a, b)`, an overloaded name. A
//! 1024-deep nest of `std::fmin` (`magnetophon/LazyLimiter`) crashes Apple
//! clang 21 in overload resolution; the same nest of `faustminnf` compiles.
//! In C, `fmax` on `float` operands also went through `double`.
//!
//! # Value
//! Every helper computes maximumNumber (minimumNumber) of IEEE 754-2019: a
//! NaN operand gives the other one, and `-0 < +0`. Upstream picks among
//! three spellings of that value the cheapest one the operands' intervals
//! prove exact:
//! - `faustmaxk` (free): the first operand is not NaN and no tie between
//!   `+0` and `-0` is possible;
//! - `faustmax` (compare): a tie of zeros is possible, but the comparison
//!   `(a < b) ? b : a` gives its first operand, which is not NaN and is not
//!   the losing zero;
//! - `faustmaxn` (full): any operands.
//!
//! # Adaptation (`adapted`)
//! faust-rs intervals cannot prove an operand is not NaN (upstream
//! `interval::mayBeInvalid` has no counterpart), and the backend sees only
//! the FIR. The rule here is upstream's `minMaxForm` with what the FIR
//! proves: a real literal is not NaN (unless it is `NAN`) and holds its own
//! zero, which is `+0` because the C-family literals print a negative zero
//! as `0.0`; any other operand may be NaN and may be either zero. So
//! `max(x, 0.0)` is `faustmaxf(0.0f, x)` and `min(x, 1.0)` is
//! `faustminkf(1.0f, x)`, as upstream, while two non-literal operands get
//! the full form even where upstream's intervals prove a cheaper one. The
//! value is the same; on arm64 every form is the one `fminnm`/`fmaxnm`
//! instruction. Registry: `DIFF-BEH-033`.

use std::collections::HashSet;
use std::fmt::Write as _;

use fir::{FirId, FirMatch, FirStore, FirType, match_fir};

/// The spelling of a real `max`/`min` (upstream `MinMaxForm`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MinMaxForm {
    /// `faustmaxk`: first operand not NaN, no tie of zeros.
    Free,
    /// `faustmax`: the comparison, exact for its first operand.
    Compare,
    /// `faustmaxn`: any operands.
    Full,
}

/// What the FIR proves about one operand (upstream `zerosOf` and the
/// `mayBeInvalid` test of `minMaxForm`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OperandFacts {
    may_be_nan: bool,
    neg_zero: bool,
    pos_zero: bool,
}

impl OperandFacts {
    const UNKNOWN: Self = Self {
        may_be_nan: true,
        neg_zero: true,
        pos_zero: true,
    };

    /// A real literal: never NaN unless it is `NAN`, and the only zero it can
    /// be is `+0`, since `trim_float` prints `-0.0` as `0.0`.
    fn literal(value: f64) -> Self {
        if value.is_nan() {
            return Self::UNKNOWN;
        }
        Self {
            may_be_nan: false,
            neg_zero: false,
            pos_zero: value == 0.0,
        }
    }

    fn of(store: &FirStore, id: FirId) -> Self {
        match match_fir(store, id) {
            FirMatch::Float32 { value, .. } => Self::literal(f64::from(value)),
            FirMatch::Float64 { value, .. } | FirMatch::Quad { value, .. } => Self::literal(value),
            _ => Self::UNKNOWN,
        }
    }
}

/// Upstream `xtendedCodegen::minMaxForm`, token for token on the facts the
/// FIR gives. Returns the form and whether the operands are swapped (the
/// operand proven not NaN first).
fn min_max_form(is_max: bool, a: OperandFacts, b: OperandFacts) -> (MinMaxForm, bool) {
    let (na, nb) = (a.may_be_nan, b.may_be_nan);
    let swap = na && !nb;
    if na && nb {
        return (MinMaxForm::Full, swap);
    }
    // No tie between zeros of different signs: every form has the value.
    if !(a.neg_zero && b.pos_zero) && !(a.pos_zero && b.neg_zero) {
        return (MinMaxForm::Free, swap);
    }
    // The comparison gives its first operand p on a tie and against a NaN:
    // exact when p is not NaN and is not the losing zero of a tie (-0 of a
    // max against a +0, +0 of a min against a -0).
    let exact_first = |p: OperandFacts, q: OperandFacts| {
        if is_max {
            !(p.neg_zero && q.pos_zero)
        } else {
            !(p.pos_zero && q.neg_zero)
        }
    };
    if !na && exact_first(a, b) {
        return (MinMaxForm::Compare, false);
    }
    if !nb && exact_first(b, a) {
        return (MinMaxForm::Compare, true);
    }
    (MinMaxForm::Full, swap)
}

/// The libm suffix of a real FIR type (upstream `minMaxHelper`: `f` for
/// float, none for double, `l` for quad). `None` for every other type:
/// fixed point keeps `fmax`/`fmin`, as upstream.
fn real_suffix(typ: &FirType) -> Option<&'static str> {
    match typ {
        FirType::Float32 => Some("f"),
        FirType::Float64 => Some(""),
        FirType::Quad => Some("l"),
        _ => None,
    }
}

/// `Some(true)` for a real `max`, `Some(false)` for a real `min`: the
/// canonical FIR names of `FirMathOp::{Max, Min}`, with or without `std::`.
fn min_max_kind(name: &str) -> Option<bool> {
    match name.strip_prefix("std::").unwrap_or(name) {
        "fmax" => Some(true),
        "fmin" => Some(false),
        _ => None,
    }
}

/// The helper call a real `max`/`min` `FunCall` renders as: the helper name
/// and the two operands in the order to print them. `None` for any other
/// call, which keeps its own spelling.
pub(crate) fn real_min_max_call(
    store: &FirStore,
    name: &str,
    args: &[FirId],
    typ: &FirType,
) -> Option<(String, [FirId; 2])> {
    let is_max = min_max_kind(name)?;
    let suffix = real_suffix(typ)?;
    let &[a, b] = args else {
        return None;
    };
    let (form, swap) = min_max_form(
        is_max,
        OperandFacts::of(store, a),
        OperandFacts::of(store, b),
    );
    let base = if is_max { "faustmax" } else { "faustmin" };
    let form = match form {
        MinMaxForm::Free => "k",
        MinMaxForm::Compare => "",
        MinMaxForm::Full => "n",
    };
    let ordered = if swap { [b, a] } else { [a, b] };
    Some((format!("{base}{form}{suffix}"), ordered))
}

/// Whether `module` contains a real `max`/`min`, so its header must declare
/// the helpers (upstream `fNeedMinMaxHelpers`, read from the code itself).
pub(crate) fn module_uses_real_min_max(store: &FirStore, module: FirId) -> bool {
    let mut seen = HashSet::new();
    let mut stack = vec![module];
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let FirMatch::FunCall {
            ref name,
            ref args,
            ref typ,
        } = match_fir(store, id)
            && real_min_max_call(store, name, args, typ).is_some()
        {
            return true;
        }
        stack.extend(fir::fir_match_children(store, id));
    }
    false
}

/// Writes the `FAUST_MINMAX` block of upstream `printMinMaxHelpers`, text
/// for text, so a faust-rs DSP and a C++ Faust one can share a translation
/// unit (same guard, same bodies). `by_ref` is the C++ spelling: under
/// clang, the comparison forms return a reference, as `std::max` did.
pub(crate) fn emit_min_max_helpers(out: &mut String, by_ref: bool) {
    let _ = writeln!(out, "#ifndef FAUST_MINMAX");
    let _ = writeln!(out, "#define FAUST_MINMAX");
    let _ = writeln!(out, "#include <math.h>");
    out.push_str(
        "/* The real max and min of Faust : maximumNumber and minimumNumber of IEEE 754-2019 (a NaN\n\
         \x20  operand gives the other one, -0 < +0). The compiler writes the cheapest of these forms\n\
         \x20  that has this value, from what the interval of the program proves :\n\
         \x20  faustmax, the comparison, where a tie of zeros gives its first operand ; faustmaxk, the\n\
         \x20  first operand not NaN and no tie of zeros, in the form each compiler compiles best ;\n\
         \x20  faustmaxn, any operands. On arm64, fmax and fmin are fmaxnm and fminnm, this value\n\
         \x20  for any operands in one instruction : every form is written with them. */\n",
    );
    for (t, x) in [("float", "f"), ("double", ""), ("long double", "l")] {
        let sig = format!("({t} a, {t} b)");
        let rsig = format!("(const {t}& a, const {t}& b)");
        let _ = writeln!(out, "#if defined(__aarch64__)");
        for k in ["", "k", "n"] {
            let _ = writeln!(
                out,
                "static inline {t} faustmax{k}{x}{sig} {{ return fmax{x}(a, b); }}"
            );
            let _ = writeln!(
                out,
                "static inline {t} faustmin{k}{x}{sig} {{ return fmin{x}(a, b); }}"
            );
        }
        let _ = writeln!(out, "#elif defined(__clang__)");
        if by_ref {
            for k in ["", "k"] {
                let _ = writeln!(
                    out,
                    "static inline const {t}& faustmax{k}{x}{rsig} {{ return (a < b) ? b : a; }}"
                );
                let _ = writeln!(
                    out,
                    "static inline const {t}& faustmin{k}{x}{rsig} {{ return (b < a) ? b : a; }}"
                );
            }
        } else {
            let _ = writeln!(
                out,
                "static inline {t} faustmax{x}{sig} {{ return (a < b) ? b : a; }}"
            );
            let _ = writeln!(
                out,
                "static inline {t} faustmin{x}{sig} {{ return (b < a) ? b : a; }}"
            );
            let _ = writeln!(
                out,
                "static inline {t} faustmaxk{x}{sig} {{ return fmax{x}(a, b); }}"
            );
            let _ = writeln!(
                out,
                "static inline {t} faustmink{x}{sig} {{ return fmin{x}(a, b); }}"
            );
        }
        let _ = writeln!(out, "#else");
        for k in ["", "k"] {
            let _ = writeln!(
                out,
                "static inline {t} faustmax{k}{x}{sig} {{ return (a < b) ? b : a; }}"
            );
            let _ = writeln!(
                out,
                "static inline {t} faustmin{k}{x}{sig} {{ return (b < a) ? b : a; }}"
            );
        }
        let _ = writeln!(out, "#endif");
        let _ = writeln!(out, "#if !defined(__aarch64__)");
        let _ = writeln!(
            out,
            "static inline {t} faustmaxn{x}{sig} {{ return (a < b || a != a) ? b : (b < a) ? a : ((a == b && signbit(a)) ? b : a); }}"
        );
        let _ = writeln!(
            out,
            "static inline {t} faustminn{x}{sig} {{ return (b < a || a != a) ? b : (a < b) ? a : ((a == b && !signbit(a)) ? b : a); }}"
        );
        let _ = writeln!(out, "#endif");
    }
    let _ = writeln!(out, "#endif");
}

#[cfg(test)]
mod tests {
    use super::*;

    const X: OperandFacts = OperandFacts::UNKNOWN;

    fn lit(v: f64) -> OperandFacts {
        OperandFacts::literal(v)
    }

    #[test]
    fn two_unknown_operands_take_the_full_form() {
        assert_eq!(min_max_form(true, X, X), (MinMaxForm::Full, false));
        assert_eq!(min_max_form(false, X, X), (MinMaxForm::Full, false));
    }

    #[test]
    fn a_nonzero_literal_goes_first_in_the_free_form() {
        assert_eq!(min_max_form(true, X, lit(1.0)), (MinMaxForm::Free, true));
        assert_eq!(min_max_form(false, lit(-3.5), X), (MinMaxForm::Free, false));
    }

    #[test]
    fn a_literal_zero_wins_a_max_compare_but_not_a_min() {
        // max(x, +0): +0 first is exact (a tie gives +0, a NaN x gives +0).
        assert_eq!(min_max_form(true, X, lit(0.0)), (MinMaxForm::Compare, true));
        // min(x, +0): x may be -0, which must win the tie: no cheap form.
        // The literal still goes first, as upstream (`swap` is kept).
        assert_eq!(min_max_form(false, X, lit(0.0)), (MinMaxForm::Full, true));
    }

    #[test]
    fn a_nan_literal_proves_nothing() {
        assert_eq!(
            min_max_form(true, X, lit(f64::NAN)),
            (MinMaxForm::Full, false)
        );
    }

    /// The text of upstream `printMinMaxHelpers` (Faust 2.95.5), checked on
    /// its lines that differ between the C++ and the C spellings.
    #[test]
    fn helper_block_matches_upstream_text() {
        let mut cpp = String::new();
        emit_min_max_helpers(&mut cpp, true);
        assert!(cpp.starts_with("#ifndef FAUST_MINMAX\n#define FAUST_MINMAX\n#include <math.h>\n"));
        assert!(cpp.contains(
            "static inline const float& faustmaxkf(const float& a, const float& b) { return (a < b) ? b : a; }\n"
        ));
        assert!(cpp.contains("static inline long double faustminnl(long double a, long double b) { return (b < a || a != a) ? b : (a < b) ? a : ((a == b && !signbit(a)) ? b : a); }\n"));
        assert!(cpp.ends_with("#endif\n#endif\n"));
        let mut c = String::new();
        emit_min_max_helpers(&mut c, false);
        assert!(c.contains(
            "static inline double faustmink(double a, double b) { return fmin(a, b); }\n"
        ));
        assert!(!c.contains("const double&"));
        assert_eq!(cpp.matches("#if defined(__aarch64__)").count(), 3);
    }
}
