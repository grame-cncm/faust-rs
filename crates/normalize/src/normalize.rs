//! Add-term and delay-term normalization.
//!
//! Ported from C++ `compiler/normalize/normalize.cpp`.
// Internal module, used by `simplify`.
#![allow(dead_code)]
//!
//! # Functions
//!
//! - [`normalize_add_term`]: factor-extract loop on an [`Aterm`].
//! - [`normalize_delay1_term`]: 1-sample delay normalization (delegates to
//!   [`normalize_delay_term`] with `d = 1`).
//! - [`normalize_delay_term`]: full delay normalization; dispatches to
//!   [`clock_normalize_delay_term`] with the operand's clock, or with no
//!   clock for a top-level (unclocked) operand.
//!
//! # API mapping status
//! - `normalizeAddTerm(t)` → [`normalize_add_term`]
//! - `normalizeDelay1Term(s)` → [`normalize_delay1_term`]
//! - `normalizeDelayTerm(s, d)` → [`normalize_delay_term`]
//! - `clockNormalizeDelayTerm(clk, s, d)` → [`clock_normalize_delay_term`]
//!   (`adapted`: `clock: Option<SigId>`, `None` standing for the C++ root
//!   clock that faust-rs leaves implicit)

use std::collections::HashMap;

use signals::{BinOp, SigBuilder, SigId, SigMatch, match_sig};
use sigtype::SigType;
use tlib::TreeArena;
#[cfg(debug_assertions)]
use tlib::{check_de_bruijn_coherence, is_de_bruijn_closed};

use crate::aterm::Aterm;
use crate::mterm::sig_order;

// ─── Add-term normalization ───────────────────────────────────────────────────

/// Compute the add-normal form of a signal expression `t`.
///
/// Algorithm:
/// 1. Decompose `t` into an [`Aterm`].
/// 2. Compute its `greatest_divisor` `D`.
/// 3. While `D.is_not_zero() && D.complexity() > 0`: factorize by `D`,
///    recompute `D`.
/// 4. Return `aterm.normalized_tree()`.
///
/// C++: `Tree normalizeAddTerm(Tree t)`.
pub(crate) fn normalize_add_term(
    arena: &mut TreeArena,
    types: &HashMap<SigId, SigType>,
    t: SigId,
) -> SigId {
    #[cfg(debug_assertions)]
    debug_check_coherent_input(arena, t);

    let mut a = Aterm::from_sig(arena, types, t);
    let mut d = a.greatest_divisor(arena, types);
    while d.is_not_zero(arena) && d.complexity(arena, types) > 0 {
        a = a.factorize(arena, types, &d);
        d = a.greatest_divisor(arena, types);
    }
    a.normalized_tree(arena, types)
}

/// The debug-build precondition of [`normalize_add_term`]: a closed de Bruijn
/// input is coherent.
#[cfg(debug_assertions)]
pub(crate) fn debug_check_coherent_input(arena: &TreeArena, t: SigId) {
    if is_de_bruijn_closed(arena, t)
        && let Err(e) = check_de_bruijn_coherence(arena, t)
    {
        panic!(
            "normalize_add_term received an incoherent De Bruijn tree: {e}\n\
             Closed De Bruijn trees must be coherent before normalization."
        );
    }
}

// ─── Delay-term normalization ─────────────────────────────────────────────────

/// Compute the normal form of a 1-sample delay `s'`.
///
/// Delegates to [`normalize_delay_term`] with `d = sigInt(1)`.
///
/// C++: `Tree normalizeDelay1Term(Tree s)`.
pub(crate) fn normalize_delay1_term(
    arena: &mut TreeArena,
    types: &HashMap<SigId, SigType>,
    s: SigId,
) -> SigId {
    let one = SigBuilder::new(arena).int(1);
    normalize_delay_term(arena, types, s, one)
}

/// Compute the normal form of a delay expression `s @ d`.
///
/// If `s` is a clocked signal (`SigMatch::Clocked(clk, inner)`), dispatch to
/// [`clock_normalize_delay_term`] with that clock. Otherwise `s` lives at the
/// top-level rate and the same rules apply with no clock to restore, limited
/// to their exact cases (see [`clock_normalize_delay_term`]).
///
/// C++: `Tree normalizeDelayTerm(Tree s, Tree d)`. On the pinned reference
/// every signal is clocked — top-level operands carry the root clock
/// (`Delay(clocked(H0, IN[0]), 3)` in `-norm` output) — so C++ always takes
/// the `clockNormalizeDelayTerm` branch. faust-rs does not emit the root-clock
/// annotation (`propagate::engine::clock_in_domain`), so an unclocked operand
/// is the top-level case, and returning `sigDelay(s, d)` unchanged for it
/// (as this function did until 2026-12-03) skipped every rule below outside
/// `ondemand`: `_ : _' : _' : _'` used three one-sample delay lines instead of
/// one four-sample line, and `LazyLimiter.dsp` (a 1024-stage `_'` chain per
/// channel) emitted 2049 `fVec[2]` and 9x the C++ code size.
///
/// Mapping status: `adapted` (top-level rules restricted to constant factors
/// and amounts; registry entry DIFF-BEH-032).
pub(crate) fn normalize_delay_term(
    arena: &mut TreeArena,
    types: &HashMap<SigId, SigType>,
    s: SigId,
    d: SigId,
) -> SigId {
    if let SigMatch::Clocked(clk, _inner) = match_sig(arena, s) {
        let stripped_s = unclock(arena, s);
        let stripped_d = unclock(arena, d);
        clock_normalize_delay_term(arena, types, Some(clk), stripped_s, stripped_d)
    } else {
        clock_normalize_delay_term(arena, types, None, s, d)
    }
}

// ─── Clock-scoped delay normalization ────────────────────────────────────────

/// Compute the normal form of a delay expression `(clk :: s) @ d`, or of
/// `s @ d` at the top-level rate when `clock` is `None`.
///
/// Applies the following rewrite rules inside the clock scope (`clk :: e`
/// stands for `e` itself when `clock` is `None`):
///
/// | Pattern | Rule |
/// |---------|------|
/// | `s @ 0` | `clk :: s` (or `sigDelay(clk :: s, 0)` for projections) |
/// | `0 @ d` | `clk :: 0` |
/// | `(k * s) @ d` where `k` has order < bound | `k * ((clk :: s) @ d)` |
/// | `(s / k) @ d` where `k` has order < bound | `((clk :: s) @ d) / k` |
/// | `(s @ n) @ m` where `n` (top level: and `m`) has order < bound | `(clk :: s) @ (n + m)` (fold) |
/// | otherwise | `sigDelay(clk :: s, d)` |
///
/// The bound is 2 inside a clock domain, as in C++, and 1 at the top-level
/// rate ([`rule_order_bound`]): there the three rules apply only to constant
/// factors and amounts, the cases where they are exact. With a block-rate
/// (slider) `k` or `n` they are a temporal approximation — `(k*x)@d` reads
/// `k` from `d` samples ago, `k*(x@d)` reads it now — which C++ accepts but
/// which moves a reverse-mode gradient to the wrong frame: with the C++ bound
/// `fad(rad(sin(s0*s0)' * cos(s0), s0), s0)` gave -0.21 where finite
/// differences give 1.70, and `(W0@slider)'` became `W0@(slider+1)`, a
/// non-literal delay on a recursion output that `BlockReverseAD` rejects
/// (`crates/compiler/tests/rad_runtime.rs`). Decision of 2026-12-03 (user):
/// exact rules only outside `ondemand`; the clocked bound is unchanged.
///
/// The top-level fold also requires the outer amount `m` to be constant.
/// `(x@n)@m` with a constant `n` is exact for any `m`, but folding
/// `(W0')@slider` into `W0@(slider+1)` still puts a non-literal delay
/// directly on a recursion output, which `BlockReverseAD` refuses
/// (`rad_slider_delay_amount_in_loop_total_grad_matches_fd`). Literal
/// chains — the `LazyLimiter.dsp` case — fold completely.
///
/// C++: `Tree clockNormalizeDelayTerm(Tree clock, Tree s, Tree d)`. Two
/// adaptations keep the fold parity-equivalent on faust-rs's typed trees:
/// the delay sum is constant-folded ([`add_delays`], C++
/// `simplify(sigAdd(d, y))`), and a literal amount has order 0 even when the
/// retype pass never saw that node ([`structural_order`], C++ `getSigOrder`
/// is structural). Without both, the sum built by one fold has no type, reads
/// as order 2, and blocks the next fold of a chain.
pub(crate) fn clock_normalize_delay_term(
    arena: &mut TreeArena,
    types: &HashMap<SigId, SigType>,
    clock: Option<SigId>,
    s: SigId,
    d: SigId,
) -> SigId {
    // Rule: s @ 0 → clock :: s
    if is_zero(arena, d) {
        if let SigMatch::Proj(_, _) = match_sig(arena, s) {
            let clocked_s = in_clock(arena, clock, s);
            return SigBuilder::new(arena).delay(clocked_s, d);
        }
        return in_clock(arena, clock, s);
    }

    // Rule: 0 @ d → clock :: 0
    if is_zero(arena, s) {
        return in_clock(arena, clock, s);
    }

    let bound = rule_order_bound(clock);

    // Rule: (k * s) @ d → k * ((clock :: s) @ d)  when order(k) < bound
    if let SigMatch::BinOp(BinOp::Mul, x, y) = match_sig(arena, s) {
        let xu = unclock(arena, x);
        let yu = unclock(arena, y);
        if structural_order(arena, types, xu) < bound {
            let inner = clock_normalize_delay_term(arena, types, clock, yu, d);
            return SigBuilder::new(arena).mul(xu, inner);
        } else if structural_order(arena, types, yu) < bound {
            let inner = clock_normalize_delay_term(arena, types, clock, xu, d);
            return SigBuilder::new(arena).mul(yu, inner);
        } else {
            let clocked_s = in_clock(arena, clock, s);
            return SigBuilder::new(arena).delay(clocked_s, d);
        }
    }

    // Rule: (s / k) @ d → ((clock :: s) @ d) / k  when order(k) < bound
    if let SigMatch::BinOp(BinOp::Div, x, y) = match_sig(arena, s) {
        let xu = unclock(arena, x);
        let yu = unclock(arena, y);
        if structural_order(arena, types, yu) < bound {
            let inner = clock_normalize_delay_term(arena, types, clock, xu, d);
            return SigBuilder::new(arena).div(inner, yu);
        } else {
            let clocked_s = in_clock(arena, clock, s);
            return SigBuilder::new(arena).delay(clocked_s, d);
        }
    }

    // Rule: (s @ n) @ m → (clock :: s) @ (n + m)  when order(n) < bound
    // (and, at the top-level rate, order(m) < bound too)
    if let SigMatch::Delay(x, y) = match_sig(arena, s) {
        let xu = unclock(arena, x);
        let yu = unclock(arena, y);
        let outer_ok = clock.is_some() || structural_order(arena, types, d) < bound;
        if outer_ok && structural_order(arena, types, yu) < bound {
            let sum = add_delays(arena, d, yu);
            return clock_normalize_delay_term(arena, types, clock, xu, sum);
        } else {
            let clocked_s = in_clock(arena, clock, s);
            return SigBuilder::new(arena).delay(clocked_s, d);
        }
    }

    // Fallthrough: emit sigDelay(clock :: s, d)
    let clocked_s = in_clock(arena, clock, s);
    SigBuilder::new(arena).delay(clocked_s, d)
}

/// `clk :: s` when a clock is given, `s` itself at the top-level rate.
fn in_clock(arena: &mut TreeArena, clock: Option<SigId>, s: SigId) -> SigId {
    match clock {
        Some(clk) => SigBuilder::new(arena).clocked(clk, s),
        None => s,
    }
}

/// Strict upper bound on the order of a factor or delay amount the rules may
/// move: 2 (constant or block rate) inside a clock domain, as C++; 1
/// (constant only) at the top-level rate, where only the exact cases apply.
fn rule_order_bound(clock: Option<SigId>) -> u8 {
    if clock.is_some() { 2 } else { 1 }
}

/// Order of a factor or delay amount: 0 for an integer or real literal, the
/// typed order otherwise. C++ `getSigOrder` is computed from the tree, so a
/// literal built by an earlier fold (absent from `types`) is still a constant
/// there.
fn structural_order(arena: &TreeArena, types: &HashMap<SigId, SigType>, y: SigId) -> u8 {
    match match_sig(arena, y) {
        SigMatch::Int(_) | SigMatch::Real(_) => 0,
        _ => sig_order(types, y),
    }
}

/// `d + y` for two delay amounts, folded when both are integer literals.
///
/// C++ writes `simplify(sigAdd(d, y))`; amounts that reach the fold are
/// almost always integer literals, which this folds identically. Any other
/// sum stays a plain addition for the enclosing simplification to handle.
fn add_delays(arena: &mut TreeArena, d: SigId, y: SigId) -> SigId {
    if let (SigMatch::Int(a), SigMatch::Int(b)) = (match_sig(arena, d), match_sig(arena, y))
        && let Some(sum) = a.checked_add(b)
    {
        return SigBuilder::new(arena).int(sum);
    }
    SigBuilder::new(arena).add(d, y)
}

// ─── Internal helpers ─────────────────────────────────────────────────────────

/// Return `true` if `sig` is the integer or real constant zero.
fn is_zero(arena: &TreeArena, sig: SigId) -> bool {
    crate::mterm::is_zero(arena, sig)
}

/// Strip all `Clocked` wrappers from a signal, returning the innermost node.
///
/// C++: `static Tree unclock(Tree s)`.
fn unclock(arena: &mut TreeArena, s: SigId) -> SigId {
    // We need to iteratively peel Clocked wrappers.
    // Each call to match_sig borrows arena immutably; after we have the inner
    // SigId we can recurse.
    let inner = match match_sig(arena, s) {
        SigMatch::Clocked(_clk, inner) => Some(inner),
        _ => None,
    };
    if let Some(i) = inner {
        unclock(arena, i)
    } else {
        s
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use signals::SigMatch;

    use super::*;

    fn arena() -> TreeArena {
        TreeArena::new()
    }

    fn types() -> HashMap<SigId, SigType> {
        HashMap::new()
    }

    // ── normalize_add_term ────────────────────────────────────────────────────

    #[test]
    fn normalize_add_term_constant_fold() {
        // 3 + 4 → 7
        let mut a = arena();
        let t = types();
        let i3 = SigBuilder::new(&mut a).int(3);
        let i4 = SigBuilder::new(&mut a).int(4);
        let add = SigBuilder::new(&mut a).add(i3, i4);
        let r = normalize_add_term(&mut a, &t, add);
        assert_eq!(match_sig(&a, r), SigMatch::Int(7));
    }

    #[test]
    fn normalize_add_term_passthrough_non_add() {
        // A single input signal x — not an add expression.
        let mut a = arena();
        let t = types();
        let x = SigBuilder::new(&mut a).input(0);
        let r = normalize_add_term(&mut a, &t, x);
        // Should return x unchanged (no factors to extract, one mterm).
        assert_eq!(match_sig(&a, r), SigMatch::Input(0));
    }

    #[test]
    fn normalize_add_term_factorize() {
        // 2*x + 4*x*y — gcd contains x → factorized to x*(2 + 4*y)
        let mut a = arena();
        let t = types();
        let x = SigBuilder::new(&mut a).input(0);
        let y = SigBuilder::new(&mut a).input(1);
        let two = SigBuilder::new(&mut a).int(2);
        let s1 = SigBuilder::new(&mut a).mul(two, x);
        let four = SigBuilder::new(&mut a).int(4);
        let xy = SigBuilder::new(&mut a).mul(x, y);
        let s2 = SigBuilder::new(&mut a).mul(four, xy);
        let add = SigBuilder::new(&mut a).add(s1, s2);
        let r = normalize_add_term(&mut a, &t, add);
        // Result should be a Mul node (factorized form).
        match match_sig(&a, r) {
            SigMatch::BinOp(BinOp::Mul, _, _) => {}
            other => panic!("expected Mul (factorized), got {other:?}"),
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "normalize_add_term received an incoherent De Bruijn tree")]
    fn normalize_add_term_debug_rejects_incoherent_de_bruijn_input() {
        let mut a = arena();
        let t = types();
        let zero_level = tlib::de_bruijn_ref(&mut a, 0);
        let root = tlib::de_bruijn_rec(&mut a, zero_level);

        let _ = normalize_add_term(&mut a, &t, root);
    }

    // ── normalize_delay_term ──────────────────────────────────────────────────

    #[test]
    fn normalize_delay_non_clocked_returns_delay_node() {
        // x @ 5 for a non-clocked signal → sigDelay(x, 5)
        let mut a = arena();
        let t = types();
        let x = SigBuilder::new(&mut a).input(0);
        let five = SigBuilder::new(&mut a).int(5);
        let r = normalize_delay_term(&mut a, &t, x, five);
        match match_sig(&a, r) {
            SigMatch::Delay(s, d) => {
                assert_eq!(s, x);
                assert_eq!(match_sig(&a, d), SigMatch::Int(5));
            }
            other => panic!("expected Delay, got {other:?}"),
        }
    }

    #[test]
    fn normalize_delay1_term_produces_delay_of_one() {
        // normalize_delay1_term(x) → sigDelay(x, 1) for non-clocked x
        let mut a = arena();
        let t = types();
        let x = SigBuilder::new(&mut a).input(0);
        let r = normalize_delay1_term(&mut a, &t, x);
        match match_sig(&a, r) {
            SigMatch::Delay(s, d) => {
                assert_eq!(s, x);
                assert_eq!(match_sig(&a, d), SigMatch::Int(1));
            }
            other => panic!("expected Delay(x, 1), got {other:?}"),
        }
    }

    // ── top-level (unclocked) delay normalization ─────────────────────────────
    //
    // C++ clocks every top-level signal with the root clock, so these rules
    // apply outside `ondemand` there too; faust-rs leaves that clock implicit.

    #[test]
    fn top_level_nested_delays_fold_into_one() {
        // ((x')')' → x @ 3, the shape of `_ : _' : _' : _'`. The inner sum
        // has no entry in `types`, so this also checks that a fold's result
        // can be folded again (literal amounts are order 0).
        let mut a = arena();
        let t = types();
        let x = SigBuilder::new(&mut a).input(0);
        let d1 = normalize_delay1_term(&mut a, &t, x);
        let d2 = normalize_delay1_term(&mut a, &t, d1);
        let d3 = normalize_delay1_term(&mut a, &t, d2);
        match match_sig(&a, d3) {
            SigMatch::Delay(s, d) => {
                assert_eq!(s, x);
                assert_eq!(match_sig(&a, d), SigMatch::Int(3));
            }
            other => panic!("expected Delay(x, 3), got {other:?}"),
        }
    }

    #[test]
    fn top_level_delay_by_zero_is_the_signal() {
        let mut a = arena();
        let t = types();
        let x = SigBuilder::new(&mut a).input(0);
        let zero = SigBuilder::new(&mut a).int(0);
        assert_eq!(normalize_delay_term(&mut a, &t, x, zero), x);
    }

    #[test]
    fn top_level_delayed_zero_is_zero() {
        let mut a = arena();
        let t = types();
        let zero = SigBuilder::new(&mut a).int(0);
        let d = SigBuilder::new(&mut a).int(4);
        let r = normalize_delay_term(&mut a, &t, zero, d);
        assert_eq!(match_sig(&a, r), SigMatch::Int(0));
    }

    #[test]
    fn top_level_projection_delayed_by_zero_keeps_the_delay() {
        // A projection keeps its `@0` wrapper, as in C++.
        let mut a = arena();
        let t = types();
        let body = SigBuilder::new(&mut a).input(0);
        let proj = SigBuilder::new(&mut a).proj(0, body);
        let zero = SigBuilder::new(&mut a).int(0);
        let r = normalize_delay_term(&mut a, &t, proj, zero);
        assert!(matches!(match_sig(&a, r), SigMatch::Delay(s, _) if s == proj));
    }

    #[test]
    fn top_level_constant_factor_moves_out_of_the_delay() {
        // (k * x) @ 2 → k * (x @ 2) when k is constant.
        let mut a = arena();
        let mut t = types();
        let k = SigBuilder::new(&mut a).real(0.5);
        t.insert(
            k,
            sigtype::make_simple(
                sigtype::Nature::Real,
                sigtype::Variability::Konst,
                sigtype::Computability::Init,
                sigtype::Vectorability::Vect,
                sigtype::Boolean::Num,
                interval::Interval::new_default(),
            ),
        );
        let x = SigBuilder::new(&mut a).input(0);
        let kx = SigBuilder::new(&mut a).mul(k, x);
        let two = SigBuilder::new(&mut a).int(2);
        let r = normalize_delay_term(&mut a, &t, kx, two);
        match match_sig(&a, r) {
            SigMatch::BinOp(BinOp::Mul, f, delayed) => {
                assert_eq!(f, k);
                assert!(matches!(match_sig(&a, delayed), SigMatch::Delay(s, _) if s == x));
            }
            other => panic!("expected k * (x @ 2), got {other:?}"),
        }
    }

    #[test]
    fn top_level_fold_needs_constant_amounts() {
        // (x @ 1) @ s with a block-rate s stays nested at the top-level rate:
        // `BlockReverseAD` refuses a non-literal delay on a recursion output.
        let mut a = arena();
        let mut t = types();
        let s = SigBuilder::new(&mut a).input(5);
        t.insert(
            s,
            sigtype::make_simple(
                sigtype::Nature::Int,
                sigtype::Variability::Block,
                sigtype::Computability::Exec,
                sigtype::Vectorability::Vect,
                sigtype::Boolean::Num,
                interval::Interval::new_default(),
            ),
        );
        let x = SigBuilder::new(&mut a).input(0);
        let x1 = normalize_delay1_term(&mut a, &t, x);
        let r = normalize_delay_term(&mut a, &t, x1, s);
        match match_sig(&a, r) {
            SigMatch::Delay(inner, d) => {
                assert_eq!(inner, x1);
                assert_eq!(d, s);
            }
            other => panic!("expected (x @ 1) @ s, got {other:?}"),
        }
    }

    #[test]
    fn top_level_block_rate_factor_stays_in_the_delay() {
        // (k * x) @ 2 with a block-rate k is left alone at the top-level rate:
        // moving k out reads it now instead of 2 samples ago.
        let mut a = arena();
        let mut t = types();
        let k = SigBuilder::new(&mut a).input(7);
        t.insert(
            k,
            sigtype::make_simple(
                sigtype::Nature::Real,
                sigtype::Variability::Block,
                sigtype::Computability::Exec,
                sigtype::Vectorability::Vect,
                sigtype::Boolean::Num,
                interval::Interval::new_default(),
            ),
        );
        let x = SigBuilder::new(&mut a).input(0);
        let kx = SigBuilder::new(&mut a).mul(k, x);
        let two = SigBuilder::new(&mut a).int(2);
        let r = normalize_delay_term(&mut a, &t, kx, two);
        assert!(matches!(match_sig(&a, r), SigMatch::Delay(s, _) if s == kx));
    }

    #[test]
    fn clocked_nested_delays_fold_with_a_literal_sum() {
        // (clk :: ((clk :: x) @ 1)) @ 1 → (clk :: x) @ 2, the sum folded.
        let mut a = arena();
        let t = types();
        let clk = SigBuilder::new(&mut a).input(9);
        let x = SigBuilder::new(&mut a).input(0);
        let cx = SigBuilder::new(&mut a).clocked(clk, x);
        let inner = normalize_delay1_term(&mut a, &t, cx);
        let c_inner = SigBuilder::new(&mut a).clocked(clk, inner);
        let r = normalize_delay1_term(&mut a, &t, c_inner);
        match match_sig(&a, r) {
            SigMatch::Delay(s, d) => {
                assert_eq!(s, cx);
                assert_eq!(match_sig(&a, d), SigMatch::Int(2));
            }
            other => panic!("expected Delay(clk :: x, 2), got {other:?}"),
        }
    }

    // ── clock_normalize_delay_term ────────────────────────────────────────────

    #[test]
    fn clock_delay_zero_returns_clocked_signal() {
        // (clk :: s) @ 0 → clk :: s
        let mut a = arena();
        let t = types();
        let clk = SigBuilder::new(&mut a).input(0);
        let s = SigBuilder::new(&mut a).input(1);
        let zero = SigBuilder::new(&mut a).int(0);
        let r = clock_normalize_delay_term(&mut a, &t, Some(clk), s, zero);
        match match_sig(&a, r) {
            SigMatch::Clocked(c, inner) => {
                assert_eq!(c, clk);
                assert_eq!(inner, s);
            }
            other => panic!("expected Clocked, got {other:?}"),
        }
    }

    #[test]
    fn clock_delay_zero_signal_returns_clocked_zero() {
        // (clk :: 0) @ d → clk :: 0
        let mut a = arena();
        let t = types();
        let clk = SigBuilder::new(&mut a).input(0);
        let zero_sig = SigBuilder::new(&mut a).int(0);
        let d = SigBuilder::new(&mut a).int(5);
        let r = clock_normalize_delay_term(&mut a, &t, Some(clk), zero_sig, d);
        match match_sig(&a, r) {
            SigMatch::Clocked(c, inner) => {
                assert_eq!(c, clk);
                assert_eq!(match_sig(&a, inner), SigMatch::Int(0));
            }
            other => panic!("expected Clocked(clk, 0), got {other:?}"),
        }
    }

    #[test]
    fn unclock_strips_single_wrapper() {
        let mut a = arena();
        let clk = SigBuilder::new(&mut a).input(0);
        let inner = SigBuilder::new(&mut a).input(1);
        let clocked = SigBuilder::new(&mut a).clocked(clk, inner);
        assert_eq!(unclock(&mut a, clocked), inner);
    }

    #[test]
    fn unclock_passthrough_plain_signal() {
        let mut a = arena();
        let x = SigBuilder::new(&mut a).input(0);
        assert_eq!(unclock(&mut a, x), x);
    }
}
