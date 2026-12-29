//! Forward-mode automatic differentiation helpers for the `propagate` phase.
//!
//! # Source provenance (C++)
//! - `compiler/propagate/propagate.cpp`
//! - `compiler/signals/sigtyperules.hh`
//! - `compiler/signals/signals.cpp`
//!
//! # Scope
//! - Differentiate a list of primal outputs with respect to a list of seed
//!   signals supplied by the caller.
//! - Expand each primal output into `primal + one tangent per seed`.
//! - Preserve shared signal DAG structure through memoized transformation.
//! - Keep reverse-mode (`rad`) explicitly out of scope for this phase.
//!
//! # Current architecture
//! [`ForwardADTransform`] carries one tangent lane per selected seed inside
//! one internal dual-number carrier, and [`generate_fad_signals_multi`]
//! drives one transformer for the whole seed set. This keeps the
//! differentiation rules, recursion bookkeeping, and seed lifting expressed
//! once in the transformer and lets recursive groups share one interleaved
//! `DEBRUIJNREC` instead of rebuilding one private primal shadow per seed.
//!
//! Internally, one differentiated signal is represented as:
//!
//! ```text
//! Dual {
//!   primal,
//!   tangents = [d/ds0, d/ds1, …, d/ds{N-1}]
//! }
//! ```
//!
//! where the seed order is exactly the order of the lowered seed outputs passed
//! by `fad(expr, seed_box)`.
//!
//! # Dual-number algebra
//! Forward-mode AD (FAD) propagates derivatives alongside values by carrying a
//! *tangent* component next to each signal. A **dual signal** is written
//! `u + ε·u'` where `ε² = 0`. A **seed** is any signal `s` chosen by the
//! caller; `ds/ds = 1` and every other independent input has seed `0`.
//!
//! A seed is not restricted to a UI control: it can be any `SigId` in the
//! signal DAG (a slider, a lambda-bound recursive input, an expression).
//! Seed recognition is pure `SigId` equality — the arena hash-conses every
//! node, so every external reference to the seed inside the primal body
//! shares the same `TreeId` as the seed argument and the equality check
//! fires at each occurrence. The transform short-circuits at that leaf and
//! never descends into the seed's own recursive body.
//!
//! Repeated seeds are preserved by lane index, not deduplicated semantically:
//! if the seed box lowers to `[s, s]`, the differentiated output bundle still
//! exposes two tangent lanes in that same order.
//!
//! When the seed expression carries free `DEBRUIJNREF` nodes, crossing a
//! `DEBRUIJNREC` scope shifts those references by one level. The transform
//! therefore lifts every active seed on entry into each REC body (and
//! restores the previous seed vector on exit) so `SigId` equality keeps
//! matching under the new scope.
//!
//! The transform maintains two internal seed views:
//!
//! - `diff_seeds: Vec<SigId>` preserves deterministic lane order,
//! - `diff_seed_index: AHashMap<SigId, SmallVec<[usize; 2]>>` provides the
//!   reverse lookup from one `SigId` to one or more tangent lanes.
//!
//! This keeps seed recognition explicit while avoiding a linear scan over the
//! seed list at every visited node.
//!
//! # Differentiation rules by node kind
//!
//! ## Constants and audio inputs
//!
//! | Node | Tangent |
//! |------|---------|
//! | `int(c)` | `0` |
//! | `real(c)` | `0.0` |
//! | `sigInput(_)` | `0.0` |
//!
//! Audio inputs are treated as independent of all UI controls.
//!
//! ## Seeds and UI controls
//!
//! Seed equality is checked *before* node-kind dispatch, so any node whose
//! `SigId` equals a selected seed returns `1.0` on the matching tangent lane
//! and `0.0` on every other lane.
//!
//! | Node | Tangent |
//! |------|---------|
//! | any signal `s` such that `s == seed_j` | lane `j` = `1.0`, every other lane = `0.0` |
//! | `hslider` / `vslider` / `numentry` (not a seed) | `0.0` |
//! | `button`, `checkbox` | `0.0` (discrete, not differentiable) |
//!
//! Under the explicit-seed model, `[autodiff:false]` metadata is ignored:
//! whether a signal is differentiated is decided by the caller's seed list,
//! not by per-control annotations. The metadata still parses without error
//! so legacy sources remain accepted.
//!
//! The zero-tangent treatment for controls is intentional and not just a
//! parser limitation:
//!
//! - `hslider` / `vslider` / `numentry` are ordinary continuous signals when
//!   they are selected as explicit seeds; otherwise they are treated as
//!   independent of the active differentiation variables;
//! - `button` / `checkbox` are discrete state/control sources, so the current
//!   FAD pass models them as piecewise-constant and returns zero tangents.
//!
//! Bargraphs are not controls in this sense: they are identities on their
//! signal and pass the tangent through (see below).
//!
//! ## Arithmetic binary operators (`BinOp`)
//!
//! | Operator | Tangent rule |
//! |----------|-------------|
//! | `x + y` | `x' + y'` |
//! | `x - y` | `x' - y'` |
//! | `x * y` | `x'·y + x·y'` (product rule) |
//! | `x / y` | `(x'·y − x·y') / y²` (quotient rule) |
//! | `x % y` | `x' − y'·⌊x/y⌋` |
//! | shifts, bitwise ops, comparisons | `0` (non-differentiable integer ops) |
//!
//! ## Unary transcendentals (chain rule: `d f(x)/dp = f'(x) · x'`)
//!
//! | Function | Derivative `f'(x)` | Tangent emitted |
//! |----------|--------------------|-----------------|
//! | `sin(x)` | `cos(x)` | `cos(x) * x'` |
//! | `cos(x)` | `−sin(x)` | `(0 - sin(x)) * x'` |
//! | `tan(x)` | `1 + tan²(x)` | `(1 + tan(x)²) * x'` — reuses the primal `tan(x)` node |
//! | `exp(x)` | `exp(x)` | `exp(x) * x'` |
//! | `log(x)` | `1 / x` | `(1 / x) * x'` |
//! | `log10(x)` | `1 / (x · ln 10)` | `(1 / (x * log(10))) * x'` |
//! | `sqrt(x)` | `1 / (2 · √x)` | `(1 / (2 * sqrt(x))) * x'` |
//! | `abs(x)` | `sign(x)`, 0 at 0 | `select2(x > 0, select2(x < 0, 0, -x'), x')` |
//! | `acos(x)` | `−1 / √(1 − x²)` | `(-1 / sqrt(1 - x²)) * x'` |
//! | `asin(x)` | `1 / √(1 − x²)` | `(1 / sqrt(1 - x²)) * x'` |
//! | `atan(x)` | `1 / (1 + x²)` | `(1 / (1 + x²)) * x'` |
//!
//! Note: `abs` is not differentiable at `x = 0`; the rule takes the
//! subgradient 0 there, the value of a central difference. The former
//! `(x / abs(x)) * x'` was `0 / 0`, NaN, at 0, for every seed: one `abs` of a
//! value that is 0 at run time (a silent delay line) made every tangent NaN.
//!
//! ## Binary math (`pow`, `min`, `max`)
//!
//! ### `pow(x, y)`
//! ```text
//! d/dp x^y = x^y · (y' · ln(x) + y · x' / x)
//! ```
//! Both `x` and `y` may depend on the active seeds. The primal term `x^y` and
//! the common scalar factors are hoisted once, then one tangent lane is emitted
//! per seed.
//!
//! ### `min(x, y)` / `max(x, y)`
//! ```text
//! d/dp min(x,y) = select2(x < y, x', y')
//! d/dp max(x,y) = select2(x > y, x', y')
//! ```
//! The selector comes from the primal comparison. The tangent is piecewise
//! constant and uses the chosen branch's tangent lane.
//!
//! ### `atan2(y, x)`
//! ```text
//! d/dp atan2(y, x) = (x·y' − y·x') / (x² + y²)
//! ```
//!
//! ### `fmod(x, y)`
//! ```text
//! d/dp fmod(x, y) = x' − y'·floor(x/y)
//! ```
//!
//! ### `remainder(x, y)`
//! ```text
//! d/dp remainder(x, y) = x' − y'·round(x/y)
//! ```
//!
//! ## Foreign functions (`FFun`)
//!
//! Foreign functions are matched by name against a known-differentiable set.
//! The FFUN descriptor carries one name per precision variant; all slots are
//! checked so the match is precision-agnostic (`tanhf` / `tanh` / `tanhl`
//! all identify the same mathematical operation).
//!
//! Recognized unary rules:
//!
//! | Function | Names (`f32` \| `f64` \| `ldbl`) | Tangent rule | Notes |
//! |----------|----------------------------------|--------------|-------|
//! | `tanh(x)` | `tanhf` / `tanh` / `tanhl` | `x' · (1 − tanh²(x))` | computed from primal |
//! | `sinh(x)` | `sinhf` / `sinh` / `sinhl` | `x' · cosh(x)` | `cosh(x)` rebuilt as `sqrt(1 + sinh²(x))` |
//! | `cosh(x)` | `coshf` / `cosh` / `coshl` | `x' · sinh(x)` | `sinh(x)` rebuilt from exponentials |
//! | `atanh(x)` | `atanhf` / `atanh` / `atanhl` | `x' / (1 − x²)` | |
//! | `asinh(x)` | `asinhf` / `asinh` / `asinhl` | `x' / sqrt(1 + x²)` | |
//! | `acosh(x)` | `acoshf` / `acosh` / `acoshl` | `x' / sqrt(x² − 1)` | |
//!
//! Unrecognized FFUN calls, non-unary FFUNs, table writes, soundfile
//! accessors, standalone waveforms, on-demand up/downsampling, `Gen`,
//! `PermVar`, `TempVar`, and every other unmatched signal variant fall
//! through to a zero tangent with the primal unchanged.
//!
//! ## Cast operators
//!
//! | Node | Tangent |
//! |------|---------|
//! | `float_cast(x)` | `float_cast(x')` |
//! | `int_cast(x)` | `0` (piecewise-constant step function) |
//! | `bit_cast(x)` | `0` (reinterpret-cast, semantically opaque) |
//!
//! These choices are deliberate approximation boundaries:
//!
//! - `float_cast` preserves the underlying numeric value and therefore forwards
//!   the tangent through the cast;
//! - `int_cast` introduces discontinuous truncation/rounding semantics, so the
//!   derivative is treated as zero rather than trying to model impulses at
//!   integer boundaries;
//! - `bit_cast` changes representation rather than mathematical value and is
//!   therefore outside the differentiable subset.
//!
//! ## Delay operators
//!
//! ### Unit delay `delay1(x)`
//! ```text
//! d/dp delay1(x) = delay1(x')
//! ```
//!
//! ### Variable delay `delay(x, d)`
//! ```text
//! d/dp x[n − d(n)] = x'[n − d(n)]
//!                  − d'(n) · ∇x[n − d(n)]
//! ```
//! where `∇x[n−d]` is approximated as `delay(x − delay1(x), d)`.
//!
//! ## Read-only table reads
//!
//! `SIGRDTBL(table, idx)` is differentiable when `table` is a read-only table
//! source:
//!
//! - `SIGWAVEFORM(...)`
//! - `SIGWRTBL(size, generator, nil, nil)` produced by read-only table forms
//!
//! The table payload is treated as constant data. FAD differentiates only
//! through the read address:
//!
//! ```text
//! y = rdtbl(T, i)
//! y' = dT/di(i) · i'
//! dT/di(i) ≈ (rdtbl(T, i + 1) - rdtbl(T, i - 1)) / 2
//! ```
//!
//! This is a deliberate Rust-side approximation model, not a claim of exact
//! source-level parity with the Faust C++ compiler.
//!
//! Important boundaries:
//!
//! - the read uses the existing runtime table semantics for bounds handling;
//!   FAD does not invent extra wrap/clamp rules around `i ± 1`
//! - the contents of a read-only table are not differentiated
//!
//! ## Tables written at run time
//!
//! A read of a table written while the program runs (`rwtable`) carries the
//! derivative of what is written: each lane has its own table of
//! derivatives, written and read at the positions of the original.
//!
//! ```text
//! y  = rdtbl(wrtbl(size, gen(c),  w, x),  r)
//! y' = rdtbl(wrtbl(size, gen(c'), w, x'), r)
//! ```
//!
//! The positions `w` and `r` are integers and pass no derivative. A table
//! whose initial content is an integer (`rwtable(n, 0, ...)`) converts what
//! is written in it to an integer, so its reads have a zero tangent, as
//! after `int`.
//!
//! ## Control-flow nodes
//!
//! | Node | Tangent |
//! |------|---------|
//! | `select2(cond, x, y)` | `select2(cond, x', y')` |
//! | `prefix(init, x)` | `prefix(init', x')` |
//!
//! ## Projection and recursive groups (de Bruijn form)
//!
//! `propagate` always emits recursive groups in de Bruijn form
//! (`DEBRUIJNREC` / `DEBRUIJNREF` tag nodes). The transform never sees
//! symbolic form (`SYMREC` / `SYMREF`); `de_bruijn_to_sym` runs once in
//! `signal_prepare` *after* FAD, over all process outputs together.
//!
//! ### Rewrite rules (N seed lanes)
//!
//! | Expression | Rewrite |
//! |------------|---------|
//! | `rec([e₀, …, eₖ₋₁])` | `rec([e₀, e₀'_{s₀}, …, e₀'_{sₙ₋₁}, e₁, e₁'_{s₀}, …, eₖ₋₁, eₖ₋₁'_{sₙ₋₁}])` — body interleaved as `[primal, tangent₀, …, tangentₙ₋₁]` per slot |
//! | `proj(i, rec_rebuilt)` | primal: `proj(i·(1+N), …)` ; tangent lane j: `proj(i·(1+N)+1+j, …)` |
//! | `proj(i, ref(k ≤ depth))` | same slot remapping as above (ref points into an already-rebuilt group on this path) |
//! | `proj(i, ref(k > depth))` | primal: `proj(i, …)` (pass-through) ; every tangent lane: `0` (outer group not rewritten on this path) |
//!
//! FAD's index bookkeeping rests on three distinct notions:
//!
//! - **Level** (payload on `DEBRUIJNREF`): a static integer `k` meaning
//!   "the `k`-th enclosing `DEBRUIJNREC`, innermost = 1".
//! - **`debruijn_depth`** (traversal counter on [`ForwardADTransform`]):
//!   incremented only when FAD enters a `DEBRUIJNREC` body that it rewrites.
//! - **Slot index** (integer on a `Proj` node): selects one element from
//!   a REC body.
//!
//! For a transformer carrying `N` seed lanes, every differentiated recursion
//! body is interleaved as:
//!
//! ```text
//! [p0, t0_s0, t0_s1, …, p1, t1_s0, t1_s1, …]
//! ```
//!
//! so the original slot `i` maps to:
//!
//! - primal slot `i * (1 + N)`
//! - tangent slot `i * (1 + N) + 1 + seed_index`
//!
//! The projection arm classifies the group into three semantic cases:
//!
//! | Group | Meaning | Primal projection | Tangent projection |
//! |-------|---------|-------------------|--------------------|
//! | `DEBRUIJNREC` directly | the current transform just rebuilt this recursion | `proj(i * (1 + N), …)` | `proj(i * (1 + N) + 1 + lane, …)` |
//! | `DEBRUIJNREF(level <= debruijn_depth)` | points into a recursion already rewritten on this path | same as above | same as above |
//! | `DEBRUIJNREF(level > debruijn_depth)` | points to an enclosing recursion that this transform never entered | `proj(i, …)` | `0` on every lane |
//! | Other | defensive fallback outside the expected de Bruijn-only flow | `proj(i, …)` | `proj(i, …)` lane-wise |
//!
//! The `level > debruijn_depth` case is the subtle one. It means the current
//! transform is differentiating inside an inner recursion, but the projection
//! points to an outer recursion group whose body has not been rewritten by this
//! transformer instance on the current descent path. In that situation the
//! outer group keeps its original slot numbering, so the primal projection is
//! forwarded unchanged and the tangent lanes are forced to zero.
//!
//! Conceptually:
//!
//! ```text
//! outer = rec([...])
//! inner = rec([ ..., proj(slot_i, ref(level = 2)), ... ])
//! ```
//!
//! While differentiating `inner`, `proj(slot_i, ref(level = 2))` still means
//! "read the already-existing primal slot `slot_i` from `outer`". No
//! differentiated `(1 + N)` expansion is available there unless the transform
//! has also entered and rebuilt `outer` on this path.
//!
//! A placeholder is inserted into the cache before descending into the REC body
//! so back-edges can resolve while the final interleaved node is still being
//! rebuilt. The placeholder is strictly internal to that recursive descent.
//! It is never an externally visible semantic result:
//!
//! - it breaks the cycle while recursive slots are being interned,
//! - it is replaced by the finished interleaved `DEBRUIJNREC` before the
//!   recursive descent returns,
//! - every public output projects from the rebuilt recursion, not the
//!   placeholder shape.
//!
//! The `de_bruijn_to_sym` conversion is deferred to `signal_prepare`, where it
//! runs once over all process outputs through one `Converter` instance. This
//! guarantees that the same `DEBRUIJNREC` physical node maps to the same
//! `SYMREC` name in every primal and tangent lane.
//!
//! ## Pass-through helper nodes (`attach`, `enable`, `control`, `Output`)
//!
//! These carry a left (signal) and right (side-effect/control) operand. Only
//! the left operand's tangent is forwarded; the right operand is structurally
//! preserved with its tangent dropped. `Output` is similarly transparent and
//! differentiates only the wrapped signal.
//!
//! ## Bargraph outputs (`vbargraph`, `hbargraph`)
//!
//! A bargraph is the identity on its signal (`x : hbargraph(...)` outputs
//! `x`; the meter is a side effect), so the tangent passes through, as for
//! `attach`. Until 2026-09-19 the rule gave a zero tangent, on the reading
//! that a bargraph is a metering output and not a signal path: a loss
//! displayed on a meter then had a zero gradient.
//!
//! ## `rad` block carriers
//!
//! The projections of a `SigBlockReverseAD` carrier (a `rad` over a delay or
//! a recursion) are differentiated by exchanging the two derivatives. For the
//! block objective `J` of the carrier, a seed `s` and a `fad` seed `z`:
//!
//! ```text
//! primal slot i:    b_i' (the tangent of the body)
//! gradient slot k:  d/dz (dJ/ds_k) = d/ds_k (dJ/dz)
//! ```
//!
//! and `dJ/dz` is a sum over the tangents of the body, so the gradient slot
//! is the gradient of a second carrier, one per lane, over those tangents.
//! Its block truncation is the original's: the state entering the block is a
//! constant for its sweep, and its tangent a value the tangent body reads.
//! The exchange reads `s` as an independent variable of `J`, which the
//! tangent of `s` must not spoil (`check_block_reverse_seeds`).
//!
//! # Zero-tangent fallback boundary
//! Several signal families are intentionally outside the current
//! differentiable subset and therefore preserve the primal while emitting zero
//! tangents on every lane.
//!
//! | Family | Current treatment | Rationale |
//! |--------|-------------------|-----------|
//! | integer comparisons / bitwise / shifts | zero tangent | discrete integer semantics |
//! | `button`, `checkbox` | zero tangent | event-like / piecewise-constant control |
//! | `int_cast`, `bit_cast` | zero tangent | discontinuous or representation-level operation |
//! | unknown `FFun` / non-unary `FFun` | zero tangent | no trusted derivative rule in this pass |
//! | tables of integers written at run time, and the positions of any written table | zero tangent | conversion to an integer |
//! | soundfiles, standalone waveforms, `Gen` | zero tangent | not modeled as differentiable primitives |
//! | unmatched / defensive fallback variants | zero tangent | preserve compilation robustness while keeping the primal |
//!
//! This is a support boundary, not a claim that the mathematical derivative is
//! literally zero in all cases. The invariant of the pass is narrower: when a
//! signal family has no explicit forward rule, compilation stays defined and
//! the primal is preserved instead of fabricating an unverified tangent.
//! Preserved does not mean untouched: under an augmented recursion the node
//! is rebuilt over its transformed children, which read the renumbered slots.
//!
//! # Integration contract
//! This module is intentionally internal to `propagate`:
//! - `box_arity_typed(...)` reports expanded output arity for `fad(expr, seeds…)`,
//! - output expansion happens only after the wrapped box has already lowered to
//!   signal IR,
//! - seeds are user-supplied through `fad(expr, seed)`; the seed
//!   sub-expression is lowered to signals like any other box and its outputs
//!   become the seed list. `[autodiff:false]` metadata is not consulted.
//!
//! # Ordering invariant
//! Tangent outputs are emitted deterministically:
//! 1. preserve primal output order,
//! 2. for each primal, emit one tangent per seed in the seed list's order.
//!
//! # Recursive code generation note
//! The unified multi-seed transform reuses the primal slot already present in
//! the differentiated recursive group. For recursive programs this removes the
//! previous "one AD-local primal shadow recursion per seed" pattern and makes
//! primal/tangent outputs project into the same interleaved `DEBRUIJNREC`.
//!
//! For example, the single-seed program
//!
//! ```text
//! process = fad((2 : + ~ *(p)), p);
//! ```
//!
//! now lowers conceptually to one recursive group:
//!
//! ```text
//! [ y[n] = p * y[n-1] + 2,
//!   dy/dp[n] = y[n-1] + p * dy/dp[n-1] ]
//! ```
//!
//! instead of:
//!
//! ```text
//! [ original primal recursion ] + [ duplicated AD-local primal recursion + tangent ]
//! ```
//!
//! The result is the same DSP semantics with less duplicated recursive state in
//! the emitted code.

use ahash::{AHashMap, AHashSet};
use signals::ad_rules::{DerivativeZeroFolder, is_literal_zero};
use signals::{BinOp, BlockRevPolicy, SigBuilder, SigId, SigMatch, match_sig};
use smallvec::SmallVec;
use tlib::{
    NodeKind, TreeArena, TreeId, check_de_bruijn_coherence_with_memo, de_bruijn_aperture_with_memo,
    de_bruijn_rec, de_bruijn_to_sym, lift_de_bruijn, list_to_vec, match_de_bruijn_rec,
    match_de_bruijn_ref, tree_to_str, vec_to_list,
};

use crate::PropagateError;
use crate::clock_domain::{ClockDomain, ClockDomainId, ClockDomainTable};

/// Internal dual-number carrier used while differentiating one signal graph.
///
/// Carries the primal signal together with one tangent `SigId` per active seed
/// lane. Tangent order matches the enclosing transformer's `diff_seeds` vector.
/// The `SmallVec` inline capacity of 2 covers the common one- or two-seed
/// `fad` calls without spilling to the heap.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Dual {
    /// Original (undifferentiated) signal expression.
    primal: SigId,
    /// `tangents[j]` = derivative of `primal` with respect to `diff_seeds[j]`.
    tangents: SmallVec<[SigId; 2]>,
}

/// Memoized forward-mode transformer for one selected differentiation seed set.
///
/// A single instance is created per `fad(expr, seeds)` call and reused for
/// every primal output in `expr`. The cache prevents exponential blow-up on
/// reused subgraphs (DAG sharing) and breaks recursion cycles while rebuilding
/// interleaved `DEBRUIJNREC` groups (see module docs on the placeholder
/// insertion pattern).
///
/// Seed state is split into two complementary views:
///
/// - `diff_seeds` preserves caller-provided lane order (the order in which
///   tangents appear in the output bundle),
/// - `diff_seed_index` is the `SigId -> lane` reverse lookup used on every
///   visited node to short-circuit when the visited signal *is* a seed.
///
/// `debruijn_depth` counts only the `DEBRUIJNREC` scopes this transformer has
/// itself entered and rewritten on the current descent path. It drives the
/// `Proj` arm's classification of an enclosing group as already-rewritten
/// (interleaved `1+N` layout) versus unreachable-from-here (zero tangents).
struct ForwardADTransform<'a> {
    arena: &'a mut TreeArena,
    diff_seeds: Vec<SigId>,
    diff_seed_index: AHashMap<SigId, SmallVec<[usize; 2]>>,
    /// The seeds as given, before any lifting; `seed_sets[k]` is that set
    /// lifted `k` times, built on demand by `depends_on_seed`.
    original_seeds: Vec<SigId>,
    seed_sets: Vec<AHashSet<SigId>>,
    /// Memo of `depends_on_seed`, keyed by `(sig, transformer depth, walked
    /// depth)`: a reference's meaning depends on how many binders the walk
    /// itself entered, the seeds' spelling on the total depth.
    dependency_memo: AHashMap<(SigId, usize, usize), bool>,
    /// Memo of `transform`, one map per binder frame. `frames[0]` lives for
    /// the whole sweep; `frames[f]`, `f >= 1`, for the body of the `f`-th
    /// `DEBRUIJNREC` entered on the current descent path, pushed on entering
    /// it and popped on leaving it. An entry goes to the frame of the
    /// innermost binder its term references (`frame_of`), keyed by the term
    /// and the depth it was met at (`CLOSED_DEPTH` for a closed term, which
    /// means the same thing at every depth): it stays valid exactly as long
    /// as the binders it reads are those it was computed under.
    ///
    /// Scoping every entry to the innermost body instead (one map per body,
    /// emptied on entry, restored on exit) re-differentiated the shared input
    /// of two sibling recursions under each of them, which doubled the work
    /// at every stage of a cascade: `fi.filterbank` since faustlibraries
    /// `37ac4eec` puts two recursive sections behind every crossover, and an
    /// `fad` through it went from seconds to beyond the 120 s limit
    /// (porting/MEMOIZATION.md, `forward_ad` binder-frame memo).
    frames: Vec<AHashMap<(SigId, i64), Dual>>,
    /// Memo of `min_free_level`, keyed by `(term, threshold)`.
    min_free_memo: AHashMap<(TreeId, i64), i64>,
    /// Number of `transform_uncached` calls: the work of the sweep, read by
    /// the tests that pin its linearity.
    uncached_visits: usize,
    debruijn_depth: i64,
    /// First clock-boundary violation encountered during the sweep, if any.
    ///
    /// `transform` is infallible by design (it returns `Dual`s and relies on
    /// the cache for cycle-breaking), so boundary violations are recorded here
    /// and surfaced by [`generate_fad_signals_multi`] once the sweep finishes.
    /// Roadmap P0.4: a boundary must be a loud error, never a silent zero
    /// tangent.
    boundary_error: Option<PropagateError>,
    /// FAD Phase B (roadmap P5) "augment once" memo: original clocked-wrapper
    /// node (`OnDemand`/`Upsampling`/`Downsampling`) → its augmented twin whose
    /// payload carries the interleaved primal + tangent held-output lanes. Every
    /// `Seq(OD, y)` consumer routes through the *same* augmented block so a
    /// stateful body executes once per fire (cohabitation §6.1 "one block, not
    /// two").
    od_aug_cache: AHashMap<SigId, SigId>,
    /// The clock-domain table of the propagation run: an augmented block is
    /// a block of its own and gets a domain of its own, allocated here as a
    /// twin of the original's (same parent, same kind). Sharing the domain
    /// with the original, as the augmentation did until 2026-09-19, shares
    /// the domain's state (local-time delays, holds) between the two blocks
    /// when both are consumed in one program.
    clock_domains: &'a mut ClockDomainTable,
    /// Clock-env token of an original block → token of its augmented twin,
    /// applied by the `Clocked` arm while the twin's lanes are transformed.
    env_rename: AHashMap<SigId, SigId>,
    /// The same map by domain id, for the parent of a nested twin.
    domain_rename: AHashMap<u32, ClockDomainId>,
    /// The clock-env tokens a subtree contains, memoized: a subtree no seed
    /// reaches is still rebuilt when it carries the token of a block being
    /// augmented, so that the twin does not share the original's inputs and
    /// state.
    env_tokens_memo: AHashMap<SigId, SmallVec<[SigId; 2]>>,
    /// Folds the literal zeros of each tangent the rules build. Its memo is
    /// structural, valid at every de Bruijn depth, so it is not scoped with
    /// the cache by the recursion arm.
    zero_folder: DerivativeZeroFolder,
    /// Memo of `table_holds_integers`, keyed by the table's initial content,
    /// a closed term.
    integer_contents: AHashMap<SigId, bool>,
}

impl<'a> ForwardADTransform<'a> {
    fn new(
        arena: &'a mut TreeArena,
        clock_domains: &'a mut ClockDomainTable,
        diff_seeds: &[SigId],
    ) -> Self {
        Self {
            arena,
            clock_domains,
            env_rename: AHashMap::new(),
            domain_rename: AHashMap::new(),
            env_tokens_memo: AHashMap::new(),
            zero_folder: DerivativeZeroFolder::new(),
            integer_contents: AHashMap::new(),
            diff_seed_index: Self::build_seed_index(diff_seeds),
            diff_seeds: diff_seeds.to_vec(),
            original_seeds: diff_seeds.to_vec(),
            seed_sets: Vec::new(),
            dependency_memo: AHashMap::new(),
            frames: vec![AHashMap::new()],
            min_free_memo: AHashMap::new(),
            uncached_visits: 0,
            debruijn_depth: 0,
            boundary_error: None,
            od_aug_cache: AHashMap::new(),
        }
    }

    /// Builds the reverse `SigId -> lane_indices` map used by seed recognition.
    ///
    /// A single `SigId` can appear on several lanes when the seed box lowers to
    /// a list containing repeated references (e.g. `fad(expr, (a, a))`); those
    /// lanes are intentionally preserved independently rather than being
    /// collapsed.
    fn build_seed_index(seeds: &[SigId]) -> AHashMap<SigId, SmallVec<[usize; 2]>> {
        let mut index = AHashMap::new();
        for (slot, &seed) in seeds.iter().enumerate() {
            index.entry(seed).or_insert_with(SmallVec::new).push(slot);
        }
        index
    }

    /// Number of active tangent lanes (one per seed).
    fn seed_count(&self) -> usize {
        self.diff_seeds.len()
    }

    /// Interleaved lane count per original recursion slot: `1` primal +
    /// `seed_count` tangents. Used as the multiplier for slot-index arithmetic
    /// in the `Proj` arm (`i * (1 + N) + 1 + lane`).
    fn bundle_lane_count(&self) -> i32 {
        1 + self.seed_count() as i32
    }

    fn repeat_lane_value(value: SigId, count: usize) -> SmallVec<[SigId; 2]> {
        let mut tangents = SmallVec::with_capacity(count);
        tangents.resize(count, value);
        tangents
    }

    fn repeated_lane_sig(&self, sig: SigId) -> SmallVec<[SigId; 2]> {
        Self::repeat_lane_value(sig, self.seed_count())
    }

    fn zero_tangent_lanes_real(&mut self) -> SmallVec<[SigId; 2]> {
        let zero = SigBuilder::new(self.arena).real(0.0);
        Self::repeat_lane_value(zero, self.seed_count())
    }

    fn zero_tangent_lanes_int(&mut self) -> SmallVec<[SigId; 2]> {
        let zero = SigBuilder::new(self.arena).int(0);
        Self::repeat_lane_value(zero, self.seed_count())
    }

    /// The seed set lifted `depth` times: what the seeds are spelled like
    /// under `depth` `DEBRUIJNREC` binders.
    fn seed_set_at_depth(&mut self, depth: usize) -> &AHashSet<SigId> {
        while self.seed_sets.len() <= depth {
            let next: AHashSet<SigId> = if let Some(previous) = self.seed_sets.last() {
                let previous: Vec<SigId> = previous.iter().copied().collect();
                previous
                    .into_iter()
                    .map(|seed| lift_de_bruijn(self.arena, seed))
                    .collect()
            } else {
                self.original_seeds.iter().copied().collect()
            };
            self.seed_sets.push(next);
        }
        &self.seed_sets[depth]
    }

    /// Whether the subtree of `sig`, read at the transformer's current de
    /// Bruijn depth, can depend on a seed: it contains a seed (spelled as it
    /// is at the depth where it appears), or a `DEBRUIJNREF` to a recursion
    /// outside the subtree -- the transformer only enters recursions that
    /// depend on a seed, so such a reference may carry a tangent. A closed
    /// subtree without a seed has zero tangents and is not rewritten. Before
    /// this check every recursion met was augmented: a loop upstream of a
    /// Newton solver's inner `fad` was copied whole into that `fad`, with
    /// tangent slots exactly zero in theory and `inf * 0` in single
    /// precision.
    fn depends_on_seed(&mut self, sig: SigId) -> bool {
        let base = usize::try_from(self.debruijn_depth).unwrap_or(0);
        self.depends_on_seed_at(sig, base, 0)
    }

    fn depends_on_seed_at(&mut self, sig: SigId, base: usize, walked: usize) -> bool {
        let key = (sig, base, walked);
        if let Some(&known) = self.dependency_memo.get(&key) {
            return known;
        }
        let result = if self.seed_set_at_depth(base + walked).contains(&sig) {
            true
        } else if let Some(level) = match_de_bruijn_ref(self.arena, sig) {
            usize::try_from(level).unwrap_or(usize::MAX) > walked
        } else if let Some(body) = match_de_bruijn_rec(self.arena, sig) {
            self.depends_on_seed_at(body, base, walked + 1)
        } else {
            let children: Vec<TreeId> = self
                .arena
                .children(sig)
                .map(|children| children.to_vec())
                .unwrap_or_default();
            children
                .into_iter()
                .any(|child| self.depends_on_seed_at(child, base, walked))
        };
        self.dependency_memo.insert(key, result);
        result
    }

    /// The clock-env tokens the `Clocked` wrappers of a subtree carry.
    fn env_tokens_in(&mut self, sig: SigId) -> SmallVec<[SigId; 2]> {
        if let Some(known) = self.env_tokens_memo.get(&sig) {
            return known.clone();
        }
        let mut found: SmallVec<[SigId; 2]> = SmallVec::new();
        if let SigMatch::Clocked(token, _) = match_sig(self.arena, sig) {
            found.push(token);
        }
        let children: Vec<TreeId> = self
            .arena
            .children(sig)
            .map(|children| children.to_vec())
            .unwrap_or_default();
        for child in children {
            for token in self.env_tokens_in(child) {
                if !found.contains(&token) {
                    found.push(token);
                }
            }
        }
        self.env_tokens_memo.insert(sig, found.clone());
        found
    }

    /// Whether a subtree belongs to a block whose twin is being built: it
    /// carries a token of the block's domain, or of a domain nested in it,
    /// and must then be rebuilt as the twin's even when no seed reaches it.
    /// A nested block is owned by the twin too: its own twin is allocated
    /// when the rebuild reaches its `Seq`, with the parent mapped.
    fn needs_rebuild(&mut self, sig: SigId) -> bool {
        if self.domain_rename.is_empty() {
            return false;
        }
        let tokens = self.env_tokens_in(sig);
        tokens
            .iter()
            .any(|&token| self.token_is_being_twinned(token))
    }

    /// Whether a clock-env token names a domain being twinned, or a domain
    /// nested in one (the parent chain of the side table).
    fn token_is_being_twinned(&self, token: SigId) -> bool {
        if self.env_rename.contains_key(&token) {
            return true;
        }
        let SigMatch::ClockEnvToken(id) = match_sig(self.arena, token) else {
            return false;
        };
        let mut domain = Some(ClockDomainId::from_u32(id));
        while let Some(id) = domain {
            if self.domain_rename.contains_key(&id.as_u32()) {
                return true;
            }
            domain = self.clock_domains.get(id).and_then(|d| d.parent);
        }
        false
    }

    /// Differentiates one signal, using the shared DAG cache.
    ///
    /// Every visited `SigId` is cached so that multi-referenced subtrees are
    /// rewritten once. The cache doubles as a recursion-cycle breaker: the
    /// `DEBRUIJNREC` arm stores a self-referential placeholder before
    /// descending into the body, so back-edges resolve to a valid `Dual` while
    /// the final interleaved node is still being built (see module docs).
    fn transform(&mut self, sig: SigId) -> Dual {
        let (frame, key) = self.memo_slot(sig);
        if let Some(dual) = self.frames[frame].get(&key).cloned() {
            debug_assert_eq!(
                dual.tangents.len(),
                self.seed_count(),
                "cached Dual has wrong tangent lane count"
            );
            return dual;
        }
        let depth_on_entry = self.debruijn_depth;
        let mut dual = self.transform_uncached(sig);
        // The rules build each tangent over the operands' tangents without
        // looking at them: fold its literal zeros here, so that a zero stays
        // a literal through the clock-domain wrappers and `augment_block`
        // does not hold it (porting/fad-zero-tangent-folding-plan-2026-10-18-en.md).
        // The primal is kept opaque, so only the nodes the rule built are
        // walked.
        self.zero_folder.keep(dual.primal);
        for tangent in &mut dual.tangents {
            *tangent = self.zero_folder.fold(self.arena, *tangent);
        }
        debug_assert_eq!(
            self.debruijn_depth, depth_on_entry,
            "debruijn_depth not balanced across transform_uncached"
        );
        debug_assert_eq!(
            dual.tangents.len(),
            self.seed_count(),
            "transform_uncached produced wrong tangent lane count"
        );
        self.frames[frame].insert(key, dual.clone());
        dual
    }

    /// Drops the `transform` memo entries a new twin makes stale: a subtree
    /// that carries a token of a domain now being twinned is rebuilt as the
    /// twin's (`needs_rebuild`), where it was kept as it is, or rebuilt under
    /// the original token, before the rename existed. The renames are not
    /// part of the memo key, so these entries are removed when a rename is
    /// added; every other entry is unaffected by it.
    fn invalidate_twinned_entries(&mut self) {
        for f in 0..self.frames.len() {
            let keys: Vec<(SigId, i64)> = self.frames[f].keys().copied().collect();
            for key in keys {
                if self.needs_rebuild(key.0) {
                    self.frames[f].remove(&key);
                }
            }
        }
    }

    /// The frame and key of `sig`'s entry in the `transform` memo, read at
    /// the current depth `D`. A closed term goes to frame 0 under
    /// `CLOSED_DEPTH`. An open term whose innermost free reference has level
    /// `m` reads the binder of frame `D - m + 1`; when that binder is outside
    /// the `fad` (`D - m + 1 <= 0`) it never changes during the sweep, and
    /// the entry goes to frame 0 under `D`.
    fn memo_slot(&mut self, sig: SigId) -> (usize, (SigId, i64)) {
        let depth = self.debruijn_depth;
        let m = min_free_level(self.arena, sig, 0, &mut self.min_free_memo);
        if m == i64::MAX {
            return (0, (sig, CLOSED_DEPTH));
        }
        let frame = usize::try_from(depth - m + 1).unwrap_or(0);
        (frame, (sig, depth))
    }

    /// Differentiates each element of a signal cons-list and returns them as a
    /// `Vec<Dual>` preserving list order. Used to rebuild recursion-body
    /// element lists before re-interning them as a new cons-list.
    fn transform_list(&mut self, list: TreeId) -> Vec<Dual> {
        list_to_vec(self.arena, list)
            .unwrap_or_default()
            .into_iter()
            .map(|sig| self.transform(sig))
            .collect()
    }

    fn transform_uncached(&mut self, sig: SigId) -> Dual {
        self.uncached_visits += 1;
        if let Some(seed_slots) = self.diff_seed_index.get(&sig).cloned() {
            let one = SigBuilder::new(self.arena).real(1.0);
            let mut tangents = self.zero_tangent_lanes_real();
            for slot in seed_slots {
                tangents[slot] = one;
            }
            return Dual {
                primal: sig,
                tangents,
            };
        }

        if match_de_bruijn_ref(self.arena, sig).is_some() {
            return Dual {
                primal: sig,
                tangents: self.repeated_lane_sig(sig),
            };
        }

        // A subtree no seed reaches has zero tangents and is kept as it is:
        // in particular a recursion the seeds do not reach is not augmented.
        // Unless it belongs to a block being augmented: the twin gets its own
        // copy, under its own clock-env token (`needs_rebuild`).
        if !self.depends_on_seed(sig) && !self.needs_rebuild(sig) {
            return self.zero_tangent(sig);
        }

        if let Some(body) = match_de_bruijn_rec(self.arena, sig) {
            // Scope the cache to this body. A de Bruijn term is relative to
            // its binders, so one `SigId` means different things on the two
            // sides of a `DEBRUIJNREC` boundary: `delay1(proj(0, ref(1)))` is
            // the FAD seed `prev_gain` at the outer scope of
            // `fad(loss, prev_gain)` *and* the back-edge of any single-slot
            // feedback body, such as the noise generator the loss reads. The
            // cache must therefore not carry entries across the boundary in
            // either direction:
            //
            // - inward: an outer entry served inside the body would hand the
            //   seed's tangent `1.0` to the body's own back-edge, and the
            //   inner recursion would come out depending on the seed;
            // - outward: a body entry is computed under the lifted-seed
            //   context and is wrong one level up (it would shadow the seed
            //   check and yield `delay1(proj(1, ref))` instead of `1.0`).
            //
            // The memo is split by binder frame (`frames`): an entry is kept
            // exactly as long as the binders its term reads. Entering the
            // body pushes its frame, leaving it pops the frame, which
            // discards the entries that read this binder and keeps every
            // other one, closed terms and terms that only read outer binders
            // (the shared input of sibling recursions) included.
            self.frames.push(AHashMap::new());

            // Pre-seed the cache with a self-referential placeholder so any
            // `DEBRUIJNREF(1)` back-edge discovered while differentiating the
            // body resolves to something shaped like a `Dual` instead of
            // triggering infinite recursion. This placeholder's tangents
            // point back at the original (un-rewritten) group; they are never
            // observed externally because the entry below is overwritten once
            // the rebuilt interleaved group is available.
            let placeholder = Dual {
                primal: sig,
                tangents: self.repeated_lane_sig(sig),
            };
            self.debruijn_depth += 1;
            let body_frame = self.frames.len() - 1;
            self.frames[body_frame].insert((sig, self.debruijn_depth), placeholder);

            // Crossing a new `DEBRUIJNREC` binder shifts every free
            // `DEBRUIJNREF` in the seed expressions by one level so that
            // `SigId` equality keeps firing when the same seed appears inside
            // the lifted body. The old seed state is stashed and restored on
            // exit so sibling subtrees (and nested RECs deeper still) start
            // from the correct snapshot.
            let old_seeds = std::mem::take(&mut self.diff_seeds);
            let old_seed_index = std::mem::replace(&mut self.diff_seed_index, AHashMap::new());
            self.diff_seeds = old_seeds
                .iter()
                .map(|&seed| lift_de_bruijn(self.arena, seed))
                .collect();
            self.diff_seed_index = Self::build_seed_index(&self.diff_seeds);

            let duals = self.transform_list(body);
            let original_arity = duals.len();

            self.diff_seeds = old_seeds;
            self.diff_seed_index = old_seed_index;
            self.debruijn_depth -= 1;

            // Back to the outer frames: the entries that read this binder used
            // the lifted-seed index and are invalid at this scope. `sig` itself (the current
            // `DEBRUIJNREC` node) gets its final dual from `transform` once
            // the expanded group is built.
            self.frames.pop();

            // Interleave `[primal, tangent_s0, …, tangent_s{N-1}]` for every
            // original slot in source order. Downstream `Proj` nodes rely on
            // this exact `i * (1 + N) + (0 or 1 + lane)` layout.
            let lane_count = self.bundle_lane_count() as usize;
            let mut expanded_body = Vec::with_capacity(original_arity * lane_count);
            for dual in duals {
                debug_assert_eq!(
                    dual.tangents.len(),
                    self.seed_count(),
                    "REC body element has wrong tangent lane count"
                );
                expanded_body.push(dual.primal);
                expanded_body.extend(dual.tangents);
            }
            debug_assert_eq!(
                expanded_body.len(),
                original_arity * lane_count,
                "interleaved REC body length must equal k * (1 + N)"
            );
            let list_node = vec_to_list(self.arena, &expanded_body);
            let fad_rec = de_bruijn_rec(self.arena, list_node);
            // The whole rebuilt group IS both the primal and every tangent
            // "lane" at the group level; tangent selection only makes sense
            // once a `Proj` picks a specific slot out of the interleaved body.
            return Dual {
                primal: fad_rec,
                tangents: self.repeated_lane_sig(fad_rec),
            };
        }

        match match_sig(self.arena, sig) {
            SigMatch::Int(_) => Dual {
                primal: sig,
                tangents: self.zero_tangent_lanes_int(),
            },
            SigMatch::Real(_) => self.zero_tangent(sig),
            SigMatch::Input(_) => self.zero_tangent(sig),
            SigMatch::HSlider(_) | SigMatch::VSlider(_) | SigMatch::NumEntry(_) => {
                self.zero_tangent(sig)
            }
            SigMatch::Button(_) | SigMatch::Checkbox(_) => self.zero_tangent(sig),
            SigMatch::BinOp(op, x, y) => self.transform_binop(op, x, y),
            SigMatch::Sin(x) => self.unary_chain(
                x,
                |b, primal_x| b.sin(primal_x),
                |b, primal_x, tangent_x| {
                    let cos_x = b.cos(primal_x);
                    b.mul(cos_x, tangent_x)
                },
            ),
            SigMatch::Cos(x) => self.unary_chain(
                x,
                |b, primal_x| b.cos(primal_x),
                |b, primal_x, tangent_x| {
                    let sin_x = b.sin(primal_x);
                    let zero = b.real(0.0);
                    let neg_sin_x = b.sub(zero, sin_x);
                    b.mul(neg_sin_x, tangent_x)
                },
            ),
            SigMatch::Tan(x) => {
                // tan' = 1 + tan², written on the primal output node itself
                // (not a rebuilt `tan`), so the derivative is one
                // multiply-add over a value the primal already computes;
                // `1 / cos²` would add a `cos`, a square and a division.
                let dual_x = self.transform(x);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.tan(dual_x.primal);
                let tangents = dual_x
                    .tangents
                    .into_iter()
                    .map(|tx| {
                        let tan_sq = b.mul(primal, primal);
                        let one = b.real(1.0);
                        let sec_sq = b.add(one, tan_sq);
                        b.mul(sec_sq, tx)
                    })
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::Exp(x) => self.unary_chain(
                x,
                |b, primal_x| b.exp(primal_x),
                |b, primal_x, tangent_x| {
                    let exp_x = b.exp(primal_x);
                    b.mul(exp_x, tangent_x)
                },
            ),
            SigMatch::Exp10(x) => self.unary_chain(
                x,
                |b, primal_x| b.exp10(primal_x),
                |b, primal_x, tangent_x| {
                    let exp10_x = b.exp10(primal_x);
                    let ten = b.real(10.0);
                    let log_ten = b.log(ten);
                    let scale = b.mul(exp10_x, log_ten);
                    b.mul(scale, tangent_x)
                },
            ),
            SigMatch::Log(x) => self.unary_chain(
                x,
                |b, primal_x| b.log(primal_x),
                |b, primal_x, tangent_x| {
                    let one = b.real(1.0);
                    let inv = b.div(one, primal_x);
                    b.mul(inv, tangent_x)
                },
            ),
            SigMatch::Log10(x) => self.unary_chain(
                x,
                |b, primal_x| b.log10(primal_x),
                |b, primal_x, tangent_x| {
                    let ten = b.real(10.0);
                    let log_ten = b.log(ten);
                    let denom = b.mul(primal_x, log_ten);
                    let one = b.real(1.0);
                    let inv = b.div(one, denom);
                    b.mul(inv, tangent_x)
                },
            ),
            SigMatch::Sqrt(x) => self.unary_chain(
                x,
                |b, primal_x| b.sqrt(primal_x),
                |b, primal_x, tangent_x| {
                    let two = b.real(2.0);
                    let root = b.sqrt(primal_x);
                    let denom = b.mul(two, root);
                    let one = b.real(1.0);
                    let inv = b.div(one, denom);
                    b.mul(inv, tangent_x)
                },
            ),
            SigMatch::Abs(x) => self.unary_chain(
                x,
                |b, primal_x| b.abs(primal_x),
                |b, primal_x, tangent_x| {
                    // sign(x) * x' with sign(0) = 0 (see the module table)
                    let zero = b.real(0.0);
                    let positive = b.gt(primal_x, zero);
                    let negative = b.lt(primal_x, zero);
                    let minus = b.sub(zero, tangent_x);
                    let below = b.select2(negative, zero, minus);
                    b.select2(positive, below, tangent_x)
                },
            ),
            SigMatch::Acos(x) => self.unary_chain(
                x,
                |b, primal_x| b.acos(primal_x),
                |b, primal_x, tangent_x| {
                    let one = b.real(1.0);
                    let x_sq = b.mul(primal_x, primal_x);
                    let inside = b.sub(one, x_sq);
                    let root = b.sqrt(inside);
                    let minus_one = b.real(-1.0);
                    let inv = b.div(minus_one, root);
                    b.mul(inv, tangent_x)
                },
            ),
            SigMatch::Asin(x) => self.unary_chain(
                x,
                |b, primal_x| b.asin(primal_x),
                |b, primal_x, tangent_x| {
                    let one = b.real(1.0);
                    let x_sq = b.mul(primal_x, primal_x);
                    let inside = b.sub(one, x_sq);
                    let root = b.sqrt(inside);
                    let inv = b.div(one, root);
                    b.mul(inv, tangent_x)
                },
            ),
            SigMatch::Atan(x) => self.unary_chain(
                x,
                |b, primal_x| b.atan(primal_x),
                |b, primal_x, tangent_x| {
                    let one = b.real(1.0);
                    let x_sq = b.mul(primal_x, primal_x);
                    let denom = b.add(one, x_sq);
                    let inv = b.div(one, denom);
                    b.mul(inv, tangent_x)
                },
            ),
            SigMatch::Pow(x, y) => {
                let dual_x = self.transform(x);
                let dual_y = self.transform(y);
                // d(x^y) = y x^(y-1) x' + x^y ln(x) y'. The base term never
                // divides by x, so the tangent of x^2 at x = 0 is 0 and not
                // 0/0; the exponent term is built only for lanes whose
                // exponent carries a tangent, since `0 * ln(x)` is a NaN for
                // x <= 0 that no simplification is guaranteed to remove (an
                // energy-decay loss squares log-energy differences that cross
                // zero and pass through it).
                let exponent_lanes: SmallVec<[bool; 2]> = dual_y
                    .tangents
                    .iter()
                    .map(|&ty| !is_literal_zero(self.arena, ty))
                    .collect();
                let mut b = SigBuilder::new(self.arena);
                let primal = b.pow(dual_x.primal, dual_y.primal);
                let one = b.real(1.0);
                let exponent_minus_one = b.sub(dual_y.primal, one);
                let base_slope = {
                    let decremented = b.pow(dual_x.primal, exponent_minus_one);
                    b.mul(dual_y.primal, decremented)
                };
                let log_term = exponent_lanes.iter().any(|&lane| lane).then(|| {
                    let log_x = b.log(dual_x.primal);
                    b.mul(primal, log_x)
                });
                let tangents = dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_y.tangents.iter().copied())
                    .zip(exponent_lanes.iter().copied())
                    .map(|((tx, ty), exponent_active)| {
                        let base = b.mul(base_slope, tx);
                        match log_term {
                            Some(log_term) if exponent_active => {
                                let exponent = b.mul(log_term, ty);
                                b.add(base, exponent)
                            }
                            _ => base,
                        }
                    })
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::Min(x, y) => {
                let dual_x = self.transform(x);
                let dual_y = self.transform(y);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.min(dual_x.primal, dual_y.primal);
                let cond = b.lt(dual_x.primal, dual_y.primal);
                let tangents = dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_y.tangents.iter().copied())
                    .map(|(tx, ty)| b.select2(cond, ty, tx))
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::Max(x, y) => {
                let dual_x = self.transform(x);
                let dual_y = self.transform(y);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.max(dual_x.primal, dual_y.primal);
                let cond = b.gt(dual_x.primal, dual_y.primal);
                let tangents = dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_y.tangents.iter().copied())
                    .map(|(tx, ty)| b.select2(cond, ty, tx))
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::Atan2(y, x) => {
                let dual_y = self.transform(y);
                let dual_x = self.transform(x);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.atan2(dual_y.primal, dual_x.primal);
                let x2 = b.mul(dual_x.primal, dual_x.primal);
                let y2 = b.mul(dual_y.primal, dual_y.primal);
                let denom = b.add(x2, y2);
                let tangents = dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_y.tangents.iter().copied())
                    .map(|(tx, ty)| {
                        let x_dy = b.mul(dual_x.primal, ty);
                        let y_dx = b.mul(dual_y.primal, tx);
                        let num = b.sub(x_dy, y_dx);
                        b.div(num, denom)
                    })
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::Fmod(x, y) => {
                let dual_x = self.transform(x);
                let dual_y = self.transform(y);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.fmod(dual_x.primal, dual_y.primal);
                let raw_q = b.div(dual_x.primal, dual_y.primal);
                let quotient = b.floor(raw_q);
                let tangents = dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_y.tangents.iter().copied())
                    .map(|(tx, ty)| {
                        let scaled = b.mul(ty, quotient);
                        b.sub(tx, scaled)
                    })
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::Remainder(x, y) => {
                let dual_x = self.transform(x);
                let dual_y = self.transform(y);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.remainder(dual_x.primal, dual_y.primal);
                let raw_q = b.div(dual_x.primal, dual_y.primal);
                let quotient = b.round(raw_q);
                let tangents = dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_y.tangents.iter().copied())
                    .map(|(tx, ty)| {
                        let scaled = b.mul(ty, quotient);
                        b.sub(tx, scaled)
                    })
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::Delay1(x) => {
                let dual_x = self.transform(x);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.delay1(dual_x.primal);
                let tangents = dual_x
                    .tangents
                    .into_iter()
                    .map(|tx| b.delay1(tx))
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::Delay(x, d) => {
                let dual_x = self.transform(x);
                let dual_d = self.transform(d);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.delay(dual_x.primal, dual_d.primal);
                let delayed_primal = b.delay1(dual_x.primal);
                let time_gradient = b.sub(dual_x.primal, delayed_primal);
                let delayed_time_gradient = b.delay(time_gradient, dual_d.primal);
                let tangents = dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_d.tangents.iter().copied())
                    .map(|(tx, td)| {
                        let term1 = b.delay(tx, dual_d.primal);
                        let scaled_delay = b.mul(td, delayed_time_gradient);
                        b.sub(term1, scaled_delay)
                    })
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::RdTbl(table, ridx) => self.transform_rdtbl(table, ridx),
            SigMatch::Select2(cond, x, y) => {
                let dual_cond = self.transform(cond);
                let dual_x = self.transform(x);
                let dual_y = self.transform(y);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.select2(dual_cond.primal, dual_x.primal, dual_y.primal);
                let tangents = dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_y.tangents.iter().copied())
                    .map(|(tx, ty)| b.select2(dual_cond.primal, tx, ty))
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::Prefix(x, y) => {
                let dual_x = self.transform(x);
                let dual_y = self.transform(y);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.prefix(dual_x.primal, dual_y.primal);
                let tangents = dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_y.tangents.iter().copied())
                    .map(|(tx, ty)| b.prefix(tx, ty))
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::FloatCast(x) => {
                let dual_x = self.transform(x);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.float_cast(dual_x.primal);
                let tangents = dual_x
                    .tangents
                    .into_iter()
                    .map(|tx| b.float_cast(tx))
                    .collect::<SmallVec<[SigId; 2]>>();
                Dual { primal, tangents }
            }
            SigMatch::IntCast(x) => {
                let dual_x = self.transform(x);
                let mut b = SigBuilder::new(self.arena);
                let primal = b.int_cast(dual_x.primal);
                let tangents = Self::repeat_lane_value(b.int(0), self.seed_count());
                Dual { primal, tangents }
            }
            SigMatch::Proj(index, group) => {
                if let SigMatch::BlockReverseAD {
                    body,
                    seeds,
                    cotangents,
                    policy,
                    ..
                } = match_sig(self.arena, group)
                {
                    return self
                        .transform_block_reverse_proj(index, body, seeds, cotangents, policy);
                }
                let dual_group = self.transform(group);
                // Classify the group this projection targets:
                // - `BoundRec`: the enclosing recursion has been rewritten by
                //   this transformer (either directly, or reached through a
                //   `DEBRUIJNREF` whose level stays within the stack of RECs
                //   we have already entered). Slot arithmetic uses the
                //   interleaved `1 + N` layout.
                // - `UnboundRef`: a `DEBRUIJNREF` pointing at an outer RE
                //   this transformer never entered on the current path, so
                //   its body keeps the original slot numbering. Primal
                //   forwards unchanged; tangents are forced to zero.
                // - `Other`: defensive fallback for non-de-Bruijn shapes;
                //   propagate the projection lane-wise.
                enum GroupKind {
                    BoundRec,
                    UnboundRef,
                    Other,
                }
                let kind = if match_de_bruijn_rec(self.arena, group).is_some() {
                    GroupKind::BoundRec
                } else if let Some(level) = match_de_bruijn_ref(self.arena, group) {
                    if level <= self.debruijn_depth {
                        GroupKind::BoundRec
                    } else {
                        GroupKind::UnboundRef
                    }
                } else {
                    GroupKind::Other
                };

                let lane_count = self.bundle_lane_count();
                let mut b = SigBuilder::new(self.arena);
                match kind {
                    GroupKind::BoundRec => {
                        let primal = b.proj(index * lane_count, dual_group.primal);
                        let tangents = dual_group
                            .tangents
                            .iter()
                            .enumerate()
                            .map(|(slot, &group_lane)| {
                                b.proj(index * lane_count + 1 + slot as i32, group_lane)
                            })
                            .collect::<SmallVec<[SigId; 2]>>();
                        Dual { primal, tangents }
                    }
                    GroupKind::UnboundRef => {
                        let primal = b.proj(index, dual_group.primal);
                        let tangents = Self::repeat_lane_value(b.real(0.0), self.seed_count());
                        Dual { primal, tangents }
                    }
                    GroupKind::Other => {
                        let primal = b.proj(index, dual_group.primal);
                        let tangents = dual_group
                            .tangents
                            .into_iter()
                            .map(|group_lane| b.proj(index, group_lane))
                            .collect::<SmallVec<[SigId; 2]>>();
                        Dual { primal, tangents }
                    }
                }
            }
            SigMatch::Output(_, inner) => self.transform(inner),
            SigMatch::Attach(x, y) => self.pass_through_binary(x, y, |b, px, py| b.attach(px, py)),
            SigMatch::Enable(x, y) => self.pass_through_binary(x, y, |b, px, py| b.enable(px, py)),
            SigMatch::Control(x, y) => {
                self.pass_through_binary(x, y, |b, px, py| b.control(px, py))
            }
            SigMatch::VBargraph(control, inner) => {
                let dual = self.transform(inner);
                let primal = SigBuilder::new(self.arena).vbargraph(control, dual.primal);
                Dual {
                    primal,
                    tangents: dual.tangents,
                }
            }
            SigMatch::HBargraph(control, inner) => {
                let dual = self.transform(inner);
                let primal = SigBuilder::new(self.arena).hbargraph(control, dual.primal);
                Dual {
                    primal,
                    tangents: dual.tangents,
                }
            }
            SigMatch::FFun(ff, largs) => self.transform_ffun(sig, ff, largs),
            // ── FAD Phase B (roadmap P5), boundary wrappers ──
            // Differentiation commutes with every boundary operator as long as
            // the clock does not depend on the seed (cohabitation §5): the
            // clock/clock-env child is opaque and never traversed, the value
            // child carries the tangent. These pass-through rules are the
            // wrapper half of the §6 dual-rule table; the block-augmentation
            // half (`Seq`/`OnDemand`/`Upsampling`/`Downsampling` → `OD_aug`)
            // is still staged below.
            SigMatch::TempVar(u) => {
                self.unary_chain(u, |b, p| b.temp_var(p), |b, _p, tx| b.temp_var(tx))
            }
            SigMatch::PermVar(u) => {
                self.unary_chain(u, |b, p| b.perm_var(p), |b, _p, tx| b.perm_var(tx))
            }
            SigMatch::Clocked(c, u) => {
                // inside an augmented block, the twin's token (see `augment_block`)
                let c = self.env_rename.get(&c).copied().unwrap_or(c);
                self.unary_chain(
                    u,
                    move |b, p| b.clocked(c, p),
                    move |b, _p, tx| b.clocked(c, tx),
                )
            }
            SigMatch::ZeroPad(u, h) => {
                // The factor is opaque to the derivative, as a clock is, but
                // it is a signal of the transformed program: read from an
                // input of a block being twinned, it carries that block's
                // token and must be the twin's (the review of 2026-09-19).
                let h = self.transform(h).primal;
                self.unary_chain(
                    u,
                    move |b, p| b.zero_pad(p, h),
                    move |b, _p, tx| b.zero_pad(tx, h),
                )
            }
            // ── Block augmentation (the P5 core) ──
            // `Seq(OD, y)` → `{ Seq(OD_aug, y), Seq(OD_aug, y') }` where
            // `OD_aug` interleaves the primal + tangent held-output lanes in the
            // block payload, built once per source block (§6). The wrapper glue
            // inside `y` (`PermVar`/`Clocked`/`TempVar`) is handled by the rules
            // above; this arm augments the block itself and routes the value.
            SigMatch::Seq(od, y) => self.transform_seq(od, y),
            // A bare wrapper node reached *outside* a `Seq` is not a shape the
            // clock-domain lowering emits; keep it a loud error rather than a
            // silent zero tangent (roadmap P0.4, cohabitation §4).
            SigMatch::ClockEnvToken(_)
            | SigMatch::OnDemand(_)
            | SigMatch::Upsampling(_)
            | SigMatch::Downsampling(_) => {
                let kind = match match_sig(self.arena, sig) {
                    SigMatch::ClockEnvToken(_) => "clock-env token",
                    SigMatch::OnDemand(_) => "ondemand",
                    SigMatch::Upsampling(_) => "upsampling",
                    _ => "downsampling",
                };
                if self.boundary_error.is_none() {
                    self.boundary_error =
                        Some(PropagateError::FadUnsupportedNode { node: sig, kind });
                }
                // Keep the sweep total: the placeholder Dual is never
                // observable because the entry point fails afterwards.
                self.zero_tangent(sig)
            }
            _ => self.zero_tangent(sig),
        }
    }

    /// Returns `true` when the `FFUN` descriptor's function name (in any of
    /// its precision variants `f32` / `f64` / `long double`) matches one of
    /// the provided targets. This is how `tanhf` / `tanh` / `tanhl` are
    /// recognized as the same mathematical operation.
    fn ffun_is(arena: &TreeArena, ff: SigId, targets: &[&str]) -> bool {
        let Some(node) = arena.node(ff) else {
            return false;
        };
        let NodeKind::Tag(tag_id) = node.kind else {
            return false;
        };
        if arena.tag_name(tag_id) != Some("FFUN") {
            return false;
        }
        let [signature, _, _] = node.children.as_slice() else {
            return false;
        };
        let Some(sig_items) = list_to_vec(arena, *signature) else {
            return false;
        };
        let Some(names_node) = sig_items.get(1) else {
            return false;
        };
        let Some(name_ids) = list_to_vec(arena, *names_node) else {
            return false;
        };
        name_ids
            .iter()
            .any(|id| tree_to_str(arena, *id).is_some_and(|n| targets.contains(&n)))
    }

    /// Differentiates a `Proj(slot, BlockReverseAD)`: forward over block
    /// reverse (see the module docstring).
    ///
    /// A primal slot takes the tangent of its body. A gradient slot takes the
    /// same gradient over the tangent of the body: a carrier per lane, whose
    /// body is the tangents and whose seeds are the original's. Every
    /// projection builds them again, which the arena's hash-consing folds
    /// into one carrier; each child is already in `self.cache`.
    fn transform_block_reverse_proj(
        &mut self,
        slot: i32,
        body: SigId,
        seeds: SigId,
        cotangents: SigId,
        policy: BlockRevPolicy,
    ) -> Dual {
        let body = self.transform_list(body);
        let seed_sigs = list_to_vec(self.arena, seeds).unwrap_or_default();
        let seeds = self.transform_list(seeds);
        let cotangents = self.transform_list(cotangents);
        self.check_block_reverse_seeds(&seed_sigs, &seeds);

        let primals = |duals: &[Dual]| duals.iter().map(|d| d.primal).collect::<Vec<_>>();
        let (primal_body, primal_seeds, primal_cotangents) =
            (primals(&body), primals(&seeds), primals(&cotangents));
        let mut b = SigBuilder::new(self.arena);
        let carrier = b.block_reverse_ad(&primal_body, &primal_seeds, &primal_cotangents, policy);
        let primal = b.proj(slot, carrier);

        let primal_count = body.len();
        let index = usize::try_from(slot).unwrap_or(usize::MAX);
        if index < primal_count {
            return Dual {
                primal,
                tangents: body[index].tangents.clone(),
            };
        }
        let gradient = index - primal_count;
        let tangents = (0..self.seed_count())
            .map(|lane| {
                // d/dz (dJ/ds) = d/ds (dJ/dz), with J the sum of `c * b`:
                // the tangent `b'` under the cotangent `c`, and `b` under
                // `c'`. A term whose factor is a literal zero is left out.
                let mut tangent_body = Vec::with_capacity(primal_count);
                let mut tangent_cotangents = Vec::with_capacity(primal_count);
                for (dual, cotangent) in body.iter().zip(&cotangents) {
                    if !is_literal_zero(self.arena, dual.tangents[lane]) {
                        tangent_body.push(dual.tangents[lane]);
                        tangent_cotangents.push(cotangent.primal);
                    }
                    if !is_literal_zero(self.arena, cotangent.tangents[lane]) {
                        tangent_body.push(dual.primal);
                        tangent_cotangents.push(cotangent.tangents[lane]);
                    }
                }
                let mut b = SigBuilder::new(self.arena);
                if tangent_body.is_empty() {
                    return b.real(0.0);
                }
                let carrier =
                    b.block_reverse_ad(&tangent_body, &primal_seeds, &tangent_cotangents, policy);
                let slot = tangent_body.len() + gradient;
                b.proj(i32::try_from(slot).expect("carrier slot fits i32"), carrier)
            })
            .collect();
        Dual { primal, tangents }
    }

    /// Refuses a `BlockReverseAD` seed the rule above cannot read as an
    /// independent variable. The reverse sweep over the tangent body stops at
    /// the seed and differentiates every other occurrence of it, and the
    /// tangent of the seed must stay out of that: it has to be a literal,
    /// which holds for a seed of this `fad` (one-hot) and for a seed no lane
    /// reaches (zero). Any other tangent is an expression the sweep would
    /// walk: `exp(z)` for a seed `s = exp(z)` is the seed itself, and the
    /// tangent slot of a recursion reads the seed's previous sample.
    fn check_block_reverse_seeds(&mut self, seed_sigs: &[SigId], seeds: &[Dual]) {
        for (lane, (seed, dual)) in seed_sigs.iter().zip(seeds).enumerate() {
            let independent = self.diff_seed_index.contains_key(seed)
                || dual
                    .tangents
                    .iter()
                    .all(|&tangent| is_literal_zero(self.arena, tangent));
            if !independent && self.boundary_error.is_none() {
                self.boundary_error = Some(PropagateError::FadOfRadWithDependentSeed {
                    node: None,
                    seed: lane + 1,
                });
            }
        }
    }

    /// Zero-tangent fallback: preserve the primal and emit a zero (real)
    /// tangent on every lane. See the module docstring's "Zero-tangent
    /// fallback boundary" table for the signal families that currently land
    /// here.
    fn zero_tangent(&mut self, sig: SigId) -> Dual {
        let primal = if self.needs_rebuild(sig) || self.depends_on_seed(sig) {
            self.rebuild_primal(sig)
        } else {
            sig
        };
        Dual {
            primal,
            tangents: self.zero_tangent_lanes_real(),
        }
    }

    /// The primal of a node without a derivative rule (`floor`, a table, a
    /// foreign function, any node the fallback arm meets): the same node
    /// over its transformed children. Two reasons to rebuild it:
    ///
    /// - it reads a recursion being augmented, whose slot `i` is now slot
    ///   `i * (1 + N)`: kept as it was, `floor(proj(1, ref(1)))` would read
    ///   the first tangent of slot 0 instead of slot 1;
    /// - it carries the token of a block whose twin is being built: every
    ///   `Clocked` wrapper below it gets the twin's token and every nested
    ///   block its own twin. A `Clocked` node is renamed here rather than
    ///   transformed, its token child being no signal.
    fn rebuild_primal(&mut self, sig: SigId) -> SigId {
        if let SigMatch::Clocked(token, inner) = match_sig(self.arena, sig) {
            let token = self.env_rename.get(&token).copied().unwrap_or(token);
            let inner = self.transform(inner).primal;
            return SigBuilder::new(self.arena).clocked(token, inner);
        }
        let Some(node) = self.arena.node(sig).cloned() else {
            return sig;
        };
        let children: Vec<TreeId> = node
            .children
            .as_slice()
            .iter()
            .map(|&child| self.transform(child).primal)
            .collect();
        self.arena.intern(node.kind, &children)
    }

    /// Classifies a table source as read-only (differentiable through the
    /// read index) when it is either:
    /// - `SIGWAVEFORM(...)`, or
    /// - `SIGWRTBL(size, generator, nil, nil)` — a write-once table used as a
    ///   read-only backing store (nil write index and nil write signal).
    ///
    /// A table written at run time (non-nil write ports) has its own rule,
    /// [`Self::transform_written_table_read`].
    fn is_readonly_table_source(&self, sig: SigId) -> bool {
        match match_sig(self.arena, sig) {
            SigMatch::Waveform(_) => true,
            SigMatch::WrTbl(_, _, widx, wsig) => self.arena.is_nil(widx) && self.arena.is_nil(wsig),
            _ => false,
        }
    }

    /// Differentiates `rdtbl(T, i)` for a read-only table `T`:
    ///
    /// ```text
    /// y  = rdtbl(T, i)
    /// y' = slope(i) · i'
    /// slope(i) ≈ (rdtbl(T, i + 1) - rdtbl(T, i - 1)) / 2
    /// ```
    ///
    /// The slope is a symmetric finite difference around `i`. Bounds
    /// behaviour for `i ± 1` is inherited from the existing runtime table
    /// read semantics — FAD deliberately does not invent extra wrap / clamp
    /// rules here.
    ///
    /// The contents of a read-only table are constants. A table written at
    /// run time is differentiated through what is written in it
    /// ([`Self::transform_written_table_read`]).
    fn transform_rdtbl(&mut self, table: SigId, ridx: SigId) -> Dual {
        if let SigMatch::WrTbl(size, generator, widx, wsig) = match_sig(self.arena, table)
            && !self.is_readonly_table_source(table)
        {
            return self.transform_written_table_read(size, generator, widx, wsig, ridx);
        }
        let dual_index = self.transform(ridx);
        // The table is a signal child like any other: its write port and its
        // generator carry the clock-domain annotations of the block they were
        // written in, and the twin of that block must write its own table.
        let table = self.transform(table).primal;
        let readonly = self.is_readonly_table_source(table);
        let mut b = SigBuilder::new(self.arena);
        let primal = b.rdtbl(table, dual_index.primal);
        if !readonly {
            return Dual {
                primal,
                tangents: self.zero_tangent_lanes_real(),
            };
        }

        let one = b.int(1);
        let two = b.real(2.0);
        let idx_plus = b.add(dual_index.primal, one);
        let idx_minus = b.sub(dual_index.primal, one);
        let plus = b.rdtbl(table, idx_plus);
        let minus = b.rdtbl(table, idx_minus);
        let diff = b.sub(plus, minus);
        let slope = b.div(diff, two);
        let tangents = dual_index
            .tangents
            .into_iter()
            .map(|tidx| b.mul(slope, tidx))
            .collect::<SmallVec<[SigId; 2]>>();
        Dual { primal, tangents }
    }

    /// Differentiates a read of a table written at run time (`rwtable`).
    ///
    /// A cell holds the last value written in it, so its derivative is the
    /// derivative that value had when it was written. Each lane keeps these
    /// in a table of its own, of the same size, written at the same
    /// positions and read at the same position:
    ///
    /// ```text
    /// y  = rdtbl(wrtbl(size, gen(c),  w, x),  r)
    /// y' = rdtbl(wrtbl(size, gen(c'), w, x'), r)
    /// ```
    ///
    /// `c'` is `0` unless a seed is a constant of the initial content
    /// (`ma.SR`). A lane whose `x'` and `c'` are both literal zeros gets no
    /// table.
    ///
    /// The two positions are integers, a gradient boundary like `int`: `w'`
    /// and `r'` contribute nothing, including when the program leaves the
    /// conversion to the compiler. The slope between neighbouring cells that
    /// a read-only table uses means nothing here, since those cells were
    /// written at unrelated times.
    ///
    /// A table whose initial content is an integer converts what is written
    /// in it to an integer: same boundary, zero tangents.
    fn transform_written_table_read(
        &mut self,
        size: SigId,
        generator: SigId,
        widx: SigId,
        wsig: SigId,
        ridx: SigId,
    ) -> Dual {
        let size = self.transform(size).primal;
        let widx = self.transform(widx).primal;
        let ridx = self.transform(ridx).primal;
        let written = self.transform(wsig);
        let content = match match_sig(self.arena, generator) {
            SigMatch::Gen(content) => self.transform(content),
            _ => self.zero_tangent(generator),
        };
        let generator = self.transform(generator).primal;
        let mut b = SigBuilder::new(self.arena);
        let table = b.wrtbl(size, generator, widx, written.primal);
        let primal = b.rdtbl(table, ridx);

        let carries = |arena: &TreeArena, lane: usize| {
            !is_literal_zero(arena, written.tangents[lane])
                || !is_literal_zero(arena, content.tangents[lane])
        };
        let lanes = 0..self.seed_count();
        if !lanes.clone().any(|lane| carries(self.arena, lane))
            || self.table_holds_integers(content.primal)
        {
            return Dual {
                primal,
                tangents: self.zero_tangent_lanes_real(),
            };
        }
        let tangents = lanes
            .map(|lane| {
                let carried = carries(self.arena, lane);
                let mut b = SigBuilder::new(self.arena);
                if !carried {
                    return b.real(0.0);
                }
                // The initial content decides the type of the cells: it must
                // be real, whatever the derivative rules made of it.
                let initial = b.float_cast(content.tangents[lane]);
                let generator = b.generate(initial);
                let table = b.wrtbl(size, generator, widx, written.tangents[lane]);
                b.rdtbl(table, ridx)
            })
            .collect();
        Dual { primal, tangents }
    }

    /// Whether a table with this initial content holds integers, by the type
    /// rules the compiler applies after propagation. A content those rules
    /// refuse is reported there; it counts as real here.
    fn table_holds_integers(&mut self, content: SigId) -> bool {
        if let Some(&known) = self.integer_contents.get(&content) {
            return known;
        }
        let integer = de_bruijn_to_sym(self.arena, content).is_ok_and(|content| {
            sigtype::rules::TypeAnnotator::new(self.arena, &ui::UiProgram::empty())
                .annotate(&[content])
                .is_ok_and(|types| {
                    types
                        .get(&content)
                        .is_some_and(|ty| ty.nature() == sigtype::Nature::Int)
                })
        });
        self.integer_contents.insert(content, integer);
        integer
    }

    /// Chain-rule helper for unary foreign functions.
    ///
    /// Builds `primal = ffun(arg.primal)` and then, for every tangent lane,
    /// calls `tangent_fn(builder, primal, arg.primal, arg.tangent_lane)` so
    /// the rule can reuse the primal output where it is cheaper (e.g. `tanh'
    /// = 1 − tanh²`, expressed directly from the primal).
    fn ffun_unary_chain<FTangent>(
        &mut self,
        ff: SigId,
        arg: SigId,
        mut tangent_fn: FTangent,
    ) -> Dual
    where
        FTangent: FnMut(&mut SigBuilder<'_>, SigId, SigId, SigId) -> SigId,
    {
        let dual_x = self.transform(arg);
        let largs = vec_to_list(self.arena, &[dual_x.primal]);
        let mut b = SigBuilder::new(self.arena);
        let primal = b.ffun(ff, largs);
        let tangents = dual_x
            .tangents
            .into_iter()
            .map(|tx| tangent_fn(&mut b, primal, dual_x.primal, tx))
            .collect::<SmallVec<[SigId; 2]>>();
        Dual { primal, tangents }
    }

    /// Dispatches differentiation of a foreign function (`FFUN`) call by
    /// matching the descriptor's name against the set of hand-rolled unary
    /// rules (hyperbolic and inverse-hyperbolic trig). Non-unary calls and
    /// unrecognized names fall back to a zero tangent with the primal
    /// unchanged, matching the module-level zero-tangent boundary.
    fn transform_ffun(&mut self, sig: SigId, ff: SigId, largs: SigId) -> Dual {
        let args = list_to_vec(self.arena, largs).unwrap_or_default();
        if args.len() != 1 {
            return self.zero_tangent(sig);
        }
        let arg = args[0];
        if Self::ffun_is(self.arena, ff, &["tanhf", "tanh", "tanhl"]) {
            self.ffun_unary_chain(ff, arg, |b, primal, _x, tx| {
                let tanh_sq = b.mul(primal, primal);
                let one = b.real(1.0);
                let sech_sq = b.sub(one, tanh_sq);
                b.mul(sech_sq, tx)
            })
        } else if Self::ffun_is(self.arena, ff, &["sinhf", "sinh", "sinhl"]) {
            self.ffun_unary_chain(ff, arg, |b, primal, _x, tx| {
                let sinh_sq = b.mul(primal, primal);
                let one = b.real(1.0);
                let one_plus_sq = b.add(one, sinh_sq);
                let cosh_x = b.sqrt(one_plus_sq);
                b.mul(cosh_x, tx)
            })
        } else if Self::ffun_is(self.arena, ff, &["coshf", "cosh", "coshl"]) {
            self.ffun_unary_chain(ff, arg, |b, _primal, x, tx| {
                let exp_x = b.exp(x);
                let minus_one = b.real(-1.0);
                let neg_x = b.mul(minus_one, x);
                let exp_neg_x = b.exp(neg_x);
                let diff = b.sub(exp_x, exp_neg_x);
                let half = b.real(0.5);
                let sinh_x = b.mul(half, diff);
                b.mul(sinh_x, tx)
            })
        } else if Self::ffun_is(self.arena, ff, &["atanhf", "atanh", "atanhl"]) {
            self.ffun_unary_chain(ff, arg, |b, _primal, x, tx| {
                let x_sq = b.mul(x, x);
                let one = b.real(1.0);
                let denom = b.sub(one, x_sq);
                b.div(tx, denom)
            })
        } else if Self::ffun_is(self.arena, ff, &["asinhf", "asinh", "asinhl"]) {
            self.ffun_unary_chain(ff, arg, |b, _primal, x, tx| {
                let x_sq = b.mul(x, x);
                let one = b.real(1.0);
                let sum = b.add(one, x_sq);
                let denom = b.sqrt(sum);
                b.div(tx, denom)
            })
        } else if Self::ffun_is(self.arena, ff, &["acoshf", "acosh", "acoshl"]) {
            self.ffun_unary_chain(ff, arg, |b, _primal, x, tx| {
                let x_sq = b.mul(x, x);
                let one = b.real(1.0);
                let diff = b.sub(x_sq, one);
                let denom = b.sqrt(diff);
                b.div(tx, denom)
            })
        } else {
            self.zero_tangent(sig)
        }
    }

    /// Chain-rule helper for native unary operators (`sin`, `log`, `sqrt`, …).
    ///
    /// `primal_fn(builder, primal_x) -> primal` rebuilds the outer operation.
    /// `tangent_fn(builder, primal_x, tangent_x_lane) -> tangent_lane` produces
    /// one tangent lane given the primal sub-expression and the tangent lane
    /// of the input; it is invoked once per active seed lane.
    fn unary_chain<FPrimal, FTangent>(
        &mut self,
        x: SigId,
        primal_fn: FPrimal,
        mut tangent_fn: FTangent,
    ) -> Dual
    where
        FPrimal: FnOnce(&mut SigBuilder<'_>, SigId) -> SigId,
        FTangent: FnMut(&mut SigBuilder<'_>, SigId, SigId) -> SigId,
    {
        let dual_x = self.transform(x);
        let mut b = SigBuilder::new(self.arena);
        let primal = primal_fn(&mut b, dual_x.primal);
        let tangents = dual_x
            .tangents
            .into_iter()
            .map(|tx| tangent_fn(&mut b, dual_x.primal, tx))
            .collect::<SmallVec<[SigId; 2]>>();
        Dual { primal, tangents }
    }

    /// Transparent helper for `attach` / `enable` / `control`: the left
    /// operand carries the signal lane, the right operand is a
    /// side-effect/control reference that is structurally preserved but whose
    /// tangent is dropped. Both operands are still visited so seed
    /// recognition and caching stay consistent across the DAG.
    fn pass_through_binary<F>(&mut self, x: SigId, y: SigId, primal_fn: F) -> Dual
    where
        F: FnOnce(&mut SigBuilder<'_>, SigId, SigId) -> SigId,
    {
        let dual_x = self.transform(x);
        let dual_y = self.transform(y);
        let mut b = SigBuilder::new(self.arena);
        Dual {
            primal: primal_fn(&mut b, dual_x.primal, dual_y.primal),
            tangents: dual_x.tangents,
        }
    }

    /// FAD Phase B (roadmap P5): differentiates `Seq(OD, y)`, the clock-domain
    /// wrapper's per-output node. The block `OD` is augmented **once** so its
    /// payload also carries the tangent held-outputs, and both the primal value
    /// `y` and each tangent lane `y'` are re-sequenced through the *same*
    /// augmented block (cohabitation §6, "one block, not two").
    fn transform_seq(&mut self, od: SigId, y: SigId) -> Dual {
        let Some(od_aug) = self.augment_block(od) else {
            if self.boundary_error.is_none() {
                self.boundary_error = Some(PropagateError::FadUnsupportedNode {
                    node: od,
                    kind: "clocked sequencing (Seq) around a non-wrapper block",
                });
            }
            // Placeholder primal; the entry point fails on `boundary_error`
            // before any dual is observable.
            let seq = SigBuilder::new(self.arena).seq(od, y);
            return self.zero_tangent(seq);
        };
        let y_dual = self.transform(y);
        // A held lane no seed reaches has a literal zero for a tangent, which
        // `augment_block` leaves out of the payload: the block holds nothing
        // for it, so its tangent is the literal itself, not `Seq(block, 0)`.
        // Sequencing a literal through the block would put an audio-rate value
        // under a block environment, which the clock-environment inference
        // rejects (`FRS-SFIR-0008`) when the node survives simplification,
        // for instance inside a recursion group.
        let literal: SmallVec<[bool; 2]> = y_dual
            .tangents
            .iter()
            .map(|&t| {
                matches!(
                    match_sig(self.arena, t),
                    SigMatch::Real(_) | SigMatch::Int(_)
                )
            })
            .collect();
        let mut b = SigBuilder::new(self.arena);
        let primal = b.seq(od_aug, y_dual.primal);
        let tangents = y_dual
            .tangents
            .into_iter()
            .zip(literal)
            .map(|(t, is_literal)| if is_literal { t } else { b.seq(od_aug, t) })
            .collect::<SmallVec<[SigId; 2]>>();
        Dual { primal, tangents }
    }

    /// Augments a clocked-wrapper block (`OnDemand`/`Upsampling`/`Downsampling`)
    /// so its payload carries the interleaved `[primal, tangent₀, …]` held-output
    /// lanes. Memoized per source node so every `Seq` consumer shares one block.
    ///
    /// The clock-env token of a block, read from its first held lane
    /// (`PermVar(Clocked(token, y))`), with the domain id the token carries.
    fn block_env_token(&self, held: &[SigId]) -> Option<(SigId, u32)> {
        for &lane in held {
            let inner = match match_sig(self.arena, lane) {
                SigMatch::PermVar(u) => u,
                _ => lane,
            };
            if let SigMatch::Clocked(token, _) = match_sig(self.arena, inner)
                && let SigMatch::ClockEnvToken(id) = match_sig(self.arena, token)
            {
                return Some((token, id));
            }
        }
        None
    }

    /// Payload layout: `[clock, lane₀, lane₀', …, lane₁, lane₁', …]` — the first
    /// child is the (opaque, never differentiated) clock; each subsequent held
    /// lane is expanded to its primal followed by one tangent per seed. A held
    /// lane no seed reaches has a literal zero for a tangent, not a hold; such
    /// a tangent is left out of the payload (the block holds nothing for it,
    /// and its `Seq` consumers read the literal), since the lowering takes
    /// every payload lane after the clock for a `PermVar` hold. Returns
    /// `None` if `od` is not a clocked wrapper.
    fn augment_block(&mut self, od: SigId) -> Option<SigId> {
        if let Some(&aug) = self.od_aug_cache.get(&od) {
            return Some(aug);
        }
        // `.to_vec()` releases the arena borrow before the mutable `transform`.
        let (kind, payload): (&str, Vec<SigId>) = match match_sig(self.arena, od) {
            SigMatch::OnDemand(lanes) => ("od", lanes.to_vec()),
            SigMatch::Upsampling(lanes) => ("us", lanes.to_vec()),
            SigMatch::Downsampling(lanes) => ("ds", lanes.to_vec()),
            _ => return None,
        };
        let (&clock, held) = payload.split_first()?;
        // The twin is a block of its own: a fresh domain, twin of the
        // original's (its parent mapped through the twins already made, for a
        // nested block), and a fresh token that replaces the original's in
        // every `Clocked` wrapper of the transformed clock and lanes, the
        // block's own inputs included (`needs_rebuild` makes the transform
        // visit them even when no seed reaches them). Sharing the domain
        // with the original, as the augmentation did until 2026-09-19,
        // shared its state between the two blocks when both were consumed
        // in one program. One domain has one twin per transform: a second
        // node with the same domain is the same block read at another depth
        // of `~` (`engine::recursion_place`), so its augmentation is the
        // first one read at that depth, under the same twin.
        if let Some((token, id)) = self.block_env_token(held)
            && !self.domain_rename.contains_key(&id)
            && let Some(domain) = self.clock_domains.get(ClockDomainId::from_u32(id)).cloned()
        {
            let parent = domain
                .parent
                .map(|p| self.domain_rename.get(&p.as_u32()).copied().unwrap_or(p));
            let twin = self.clock_domains.alloc(ClockDomain { parent, ..domain });
            let twin_token = SigBuilder::new(self.arena).clock_env_token(twin.as_u32());
            self.env_rename.insert(token, twin_token);
            self.domain_rename.insert(id, twin);
            self.invalidate_twinned_entries();
        }
        // The clock is opaque to the derivative (an iteration count, a
        // comparison), but it is a signal of the transformed program: a
        // clock that reads a held lane of this block or of a nested one
        // through a feedback (the library form of `repeat`: continue while
        // the flag the body produced was non-zero) must read the rebuilt
        // recursion, whose slots are the augmented block's lanes. Pushed
        // untransformed, it read the flag of the pre-transform twin, and an
        // augmented loop ran one iteration per sample (2026-09-19).
        let clock = self.transform(clock).primal;
        let mut new_payload =
            Vec::with_capacity(1 + held.len() * self.bundle_lane_count() as usize);
        new_payload.push(clock);
        for &lane in held {
            let d = self.transform(lane);
            new_payload.push(d.primal);
            for tangent in d.tangents {
                match match_sig(self.arena, tangent) {
                    SigMatch::PermVar(_) => new_payload.push(tangent),
                    SigMatch::Real(_) | SigMatch::Int(_) => {}
                    _ => new_payload.push(tangent),
                }
            }
        }
        let aug = {
            let mut b = SigBuilder::new(self.arena);
            match kind {
                "od" => b.on_demand(&new_payload),
                "us" => b.upsampling(&new_payload),
                _ => b.downsampling(&new_payload),
            }
        };
        // The invariant the twin owes: nothing it holds is still annotated
        // with the original's domain or one nested in it. Every rule above
        // rebuilds its node over transformed children, so a violation is a
        // rule that kept a subtree raw; it is reported as the compiler's
        // defect rather than left to the clock-environment inference.
        for &lane in &new_payload {
            for token in self.env_tokens_in(lane) {
                if let SigMatch::ClockEnvToken(id) = match_sig(self.arena, token)
                    && self.token_is_being_twinned(token)
                    && self.boundary_error.is_none()
                {
                    self.boundary_error = Some(PropagateError::FadTwinKeepsOriginalDomain {
                        node: od,
                        domain: id,
                    });
                }
            }
        }
        self.od_aug_cache.insert(od, aug);
        Some(aug)
    }

    /// Differentiates a binary operator.
    ///
    /// The primal is always rebuilt from the operands' primals. The tangent
    /// follows the rule table in the module docstring: arithmetic ops use the
    /// standard sum / difference / product / quotient / `rem` rules; shifts,
    /// bitwise ops, and comparisons contribute zero (integer / discrete).
    fn transform_binop(&mut self, op: BinOp, x: SigId, y: SigId) -> Dual {
        let dual_x = self.transform(x);
        let dual_y = self.transform(y);
        let mut b = SigBuilder::new(self.arena);
        let primal = match op {
            BinOp::Add => b.add(dual_x.primal, dual_y.primal),
            BinOp::Sub => b.sub(dual_x.primal, dual_y.primal),
            BinOp::Mul => b.mul(dual_x.primal, dual_y.primal),
            BinOp::Div => b.div(dual_x.primal, dual_y.primal),
            BinOp::Rem => b.rem(dual_x.primal, dual_y.primal),
            BinOp::Lsh => b.lsh(dual_x.primal, dual_y.primal),
            BinOp::ARsh => b.arsh(dual_x.primal, dual_y.primal),
            BinOp::LRsh => b.lrsh(dual_x.primal, dual_y.primal),
            BinOp::Gt => b.gt(dual_x.primal, dual_y.primal),
            BinOp::Lt => b.lt(dual_x.primal, dual_y.primal),
            BinOp::Ge => b.ge(dual_x.primal, dual_y.primal),
            BinOp::Le => b.le(dual_x.primal, dual_y.primal),
            BinOp::Eq => b.eq(dual_x.primal, dual_y.primal),
            BinOp::Ne => b.ne(dual_x.primal, dual_y.primal),
            BinOp::And => b.and(dual_x.primal, dual_y.primal),
            BinOp::Or => b.or(dual_x.primal, dual_y.primal),
            BinOp::Xor => b.xor(dual_x.primal, dual_y.primal),
        };

        let tangents = match op {
            BinOp::Add => dual_x
                .tangents
                .iter()
                .copied()
                .zip(dual_y.tangents.iter().copied())
                .map(|(tx, ty)| b.add(tx, ty))
                .collect::<SmallVec<[SigId; 2]>>(),
            BinOp::Sub => dual_x
                .tangents
                .iter()
                .copied()
                .zip(dual_y.tangents.iter().copied())
                .map(|(tx, ty)| b.sub(tx, ty))
                .collect::<SmallVec<[SigId; 2]>>(),
            BinOp::Mul => dual_x
                .tangents
                .iter()
                .copied()
                .zip(dual_y.tangents.iter().copied())
                .map(|(tx, ty)| {
                    let t1 = b.mul(tx, dual_y.primal);
                    let t2 = b.mul(dual_x.primal, ty);
                    b.add(t1, t2)
                })
                .collect::<SmallVec<[SigId; 2]>>(),
            BinOp::Div => dual_x
                .tangents
                .iter()
                .copied()
                .zip(dual_y.tangents.iter().copied())
                .map(|(tx, ty)| {
                    let t1 = b.mul(tx, dual_y.primal);
                    let t2 = b.mul(dual_x.primal, ty);
                    let num = b.sub(t1, t2);
                    let den = b.mul(dual_y.primal, dual_y.primal);
                    b.div(num, den)
                })
                .collect::<SmallVec<[SigId; 2]>>(),
            BinOp::Rem => {
                let x_div_y = b.div(dual_x.primal, dual_y.primal);
                let floor = b.floor(x_div_y);
                dual_x
                    .tangents
                    .iter()
                    .copied()
                    .zip(dual_y.tangents.iter().copied())
                    .map(|(tx, ty)| {
                        let term2 = b.mul(ty, floor);
                        b.sub(tx, term2)
                    })
                    .collect::<SmallVec<[SigId; 2]>>()
            }
            BinOp::Lsh
            | BinOp::ARsh
            | BinOp::LRsh
            | BinOp::Gt
            | BinOp::Lt
            | BinOp::Ge
            | BinOp::Le
            | BinOp::Eq
            | BinOp::Ne
            | BinOp::And
            | BinOp::Or
            | BinOp::Xor => Self::repeat_lane_value(b.int(0), self.seed_count()),
        };
        Dual { primal, tangents }
    }
}

/// Expands propagated primal outputs into the forward-mode AD output bundle.
///
/// Called by the `FlatNodeKind::ForwardAD` arm of `propagate` once the
/// wrapped primal and the seed sub-expression have both been lowered to
/// signals. One [`ForwardADTransform`] instance is allocated per call and
/// reused for every primal output so shared DAG subtrees are differentiated
/// at most once.
///
/// Output layout (per primal `p_i`, for `N = seeds.len()`):
///
/// ```text
/// [p_1, ∂p_1/∂s_0, …, ∂p_1/∂s_{N-1},
///  p_2, ∂p_2/∂s_0, …, ∂p_2/∂s_{N-1}, …]
/// ```
///
/// When `seeds` is empty the transform is a no-op and the primal outputs
/// pass through unchanged (keeps `fad(expr, ())` a legal identity).
pub(super) fn generate_fad_signals_multi(
    arena: &mut TreeArena,
    clock_domains: &mut ClockDomainTable,
    outputs: &[SigId],
    seeds: &[SigId],
) -> Result<Vec<SigId>, PropagateError> {
    if seeds.is_empty() {
        return Ok(outputs.to_vec());
    }

    let mut fad = ForwardADTransform::new(arena, clock_domains, seeds);
    let duals = outputs
        .iter()
        .map(|&sig| fad.transform(sig))
        .collect::<Vec<_>>();
    // Roadmap P0.4: surface the first clock-boundary violation recorded by
    // the sweep. This must happen before any dual is returned so no caller
    // can observe the silently-zero placeholder tangents.
    if let Some(err) = fad.boundary_error.take() {
        return Err(err);
    }

    let mut result = Vec::with_capacity(outputs.len() * (1 + seeds.len()));
    for dual in duals {
        result.push(dual.primal);
        result.extend(dual.tangents);
    }
    check_ad_outputs_coherent(arena, &result, "FAD")?;
    Ok(result)
}

/// Checks the de Bruijn coherence of every closed output of an AD transform.
///
/// The outputs of `fad` and `rad` share most of their DAG: every tangent of
/// a recursion reads the primal's state, and the tangents of one primal read
/// each other's subterms. One aperture memo and one coherence memo serve the
/// whole output list, so a shared node is walked once rather than once per
/// output; with a fresh memo per output, the check of `fad` over an order-N
/// IIR (2N + 2 outputs over an O(N²) DAG) was cubic. The coherence memo
/// records successes only (see [`check_de_bruijn_coherence_with_memo`]), so
/// the first error and the output it is reported for are unchanged.
pub(crate) fn check_ad_outputs_coherent(
    arena: &TreeArena,
    outputs: &[SigId],
    pass: &'static str,
) -> Result<(), PropagateError> {
    let mut apertures = AHashMap::new();
    let mut coherent = AHashSet::new();
    for &sig in outputs {
        if de_bruijn_aperture_with_memo(arena, sig, &mut apertures) <= 0 {
            check_de_bruijn_coherence_with_memo(arena, sig, &mut coherent).map_err(|e| {
                PropagateError::DeBruijnCoherence {
                    pass,
                    detail: e.to_string(),
                }
            })?;
        }
    }
    Ok(())
}

/// Key depth of a closed term in the `transform` memo: it means the same
/// thing at every depth.
const CLOSED_DEPTH: i64 = -1;

/// The smallest level above `threshold` among the free `DEBRUIJNREF`s of
/// `root`, relative to `root` (`DEBRUIJNREF(n)` reads the `n`-th binder
/// around it), or `i64::MAX` when there is none. Under a `DEBRUIJNREC` the
/// threshold rises by one, since `DEBRUIJNREF(1)` in its body is bound.
pub(crate) fn min_free_level(
    arena: &TreeArena,
    root: TreeId,
    threshold: i64,
    memo: &mut AHashMap<(TreeId, i64), i64>,
) -> i64 {
    if let Some(&known) = memo.get(&(root, threshold)) {
        return known;
    }
    let result = if let Some(level) = match_de_bruijn_ref(arena, root) {
        if level > threshold { level } else { i64::MAX }
    } else if let Some(body) = match_de_bruijn_rec(arena, root) {
        let inner = min_free_level(arena, body, threshold + 1, memo);
        if inner == i64::MAX { inner } else { inner - 1 }
    } else {
        let mut best = i64::MAX;
        if let Some(children) = arena.children(root) {
            for &child in children {
                best = best.min(min_free_level(arena, child, threshold, memo));
            }
        }
        best
    };
    memo.insert((root, threshold), result);
    result
}

#[cfg(test)]
mod tests {
    //! Randomized structural invariants on the FAD rewriter.
    //!
    //! These tests build small random signal expressions — including nested
    //! `DEBRUIJNREC` groups with valid `DEBRUIJNREF` levels — and run
    //! [`ForwardADTransform`] over them. They do not check numeric
    //! correctness (that is handled by
    //! `crates/compiler/tests/fad_recursive_runtime.rs` through the
    //! interpreter); they validate the de Bruijn index bookkeeping. The
    //! `debug_assert!`s inside `transform` and the `(Rec)` arm fire on any
    //! layout violation, so a passing run on a wide variety of randomly
    //! generated expressions is a strong invariant check.
    //!
    //! No external proptest dependency: a small seeded LCG drives the
    //! generator deterministically.
    use super::*;
    use signals::SigBuilder;
    use tlib::{TreeArena, de_bruijn_rec, de_bruijn_ref, lift_de_bruijn, vec_to_list};

    /// One stage of a cascade whose two branches are recursions reading the
    /// same input `x`: `select2(1, rec(x + g·y'), rec(x + (g/2)·y'))`, the
    /// shape `fi.filterbank` has had since faustlibraries `37ac4eec` (a TPT
    /// and a direct-form section behind every crossover). `x` and `g` are
    /// spelled at the stage's own depth; inside each body they are lifted.
    fn twin_rec_stage(arena: &mut TreeArena, x: SigId, g: SigId) -> SigId {
        let half = SigBuilder::new(arena).real(0.5);
        let g_half = SigBuilder::new(arena).mul(g, half);
        let mut outs = Vec::new();
        for coef in [g, g_half] {
            let x_in = lift_de_bruijn(arena, x);
            let c_in = lift_de_bruijn(arena, coef);
            let back = de_bruijn_ref(arena, 1);
            let back = SigBuilder::new(arena).proj(0, back);
            let back = SigBuilder::new(arena).delay1(back);
            let fb = SigBuilder::new(arena).mul(c_in, back);
            let elem = SigBuilder::new(arena).add(x_in, fb);
            let body = vec_to_list(arena, &[elem]);
            let rec = de_bruijn_rec(arena, body);
            outs.push(SigBuilder::new(arena).proj(0, rec));
        }
        let one = SigBuilder::new(arena).int(1);
        SigBuilder::new(arena).select2(one, outs[0], outs[1])
    }

    /// The `transform_uncached` calls of `fad(cascade of n stages, g)`; with
    /// `inside_rec`, the cascade is the body of an outer recursion and the
    /// seed is that recursion's own state, `delay1(proj(0, ref(1)))`, as in
    /// `op.descend_N_fad_clocked`, so every term of the cascade is open.
    fn cascade_visits(n: usize, inside_rec: bool) -> usize {
        let mut arena = TreeArena::new();
        let g = if inside_rec {
            let r = de_bruijn_ref(&mut arena, 1);
            let p = SigBuilder::new(&mut arena).proj(0, r);
            SigBuilder::new(&mut arena).delay1(p)
        } else {
            SigBuilder::new(&mut arena).input(1)
        };
        let mut x = SigBuilder::new(&mut arena).input(0);
        for _ in 0..n {
            x = twin_rec_stage(&mut arena, x, g);
        }
        let mut domains = ClockDomainTable::new();
        let mut fad = ForwardADTransform::new(&mut arena, &mut domains, &[g]);
        let _ = fad.transform(x);
        assert!(fad.boundary_error.is_none());
        fad.uncached_visits
    }

    /// Regression (2026-11-08): the sweep is linear in a cascade whose
    /// stages read a shared input through two recursions. With the memo
    /// scoped to each recursion body, the input was re-differentiated under
    /// both, and the work doubled per stage: `fdn_online` of faust-diff-fdn
    /// went past the 120 s compilation limit once `fi.filterbank` took this
    /// shape. Doubling the stages must double the work, not square it, for
    /// a closed seed and for a seed that is the state of an enclosing loop.
    #[test]
    fn fad_sweep_is_linear_in_a_cascade_of_twin_recursions() {
        for inside_rec in [false, true] {
            let small = cascade_visits(10, inside_rec);
            let large = cascade_visits(20, inside_rec);
            assert!(
                large <= 2 * small + 16,
                "inside_rec = {inside_rec}: 10 stages {small} visits, 20 stages {large}"
            );
        }
    }

    /// A lane whose tangent is a literal zero adds no table to the program:
    /// `fad(rwtable(8, 0.0, i, a, i), (a, b))` has two tables, the original
    /// and the derivatives with respect to `a`.
    #[test]
    fn a_lane_that_does_not_reach_a_written_table_adds_none() {
        let mut arena = TreeArena::new();
        let mut b = SigBuilder::new(&mut arena);
        let (index, a, other) = (b.input(0), b.input(1), b.input(2));
        let (size, zero) = (b.int(8), b.real(0.0));
        let read = b.write_read_table(size, zero, index, a, index);
        let mut domains = ClockDomainTable::new();
        let mut fad = ForwardADTransform::new(&mut arena, &mut domains, &[a, other]);
        let dual = fad.transform(read);
        assert_eq!(dual.primal, read, "nothing to rebuild");
        let one = SigBuilder::new(&mut arena).real(1.0);
        let SigMatch::RdTbl(table, position) = match_sig(&arena, dual.tangents[0]) else {
            panic!("the lane of the written signal must read a table");
        };
        let SigMatch::WrTbl(cells, _, written_at, slope) = match_sig(&arena, table) else {
            panic!("a table written at run time");
        };
        assert_eq!(
            (position, cells, written_at, slope),
            (index, size, index, one)
        );
        assert!(is_literal_zero(&arena, dual.tangents[1]));
    }

    /// Tiny linear-congruential PRNG for deterministic generation.
    struct Lcg(u64);

    impl Lcg {
        fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1))
        }
        fn next_u32(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 32) as u32
        }
        fn gen_range(&mut self, lo: u32, hi_exclusive: u32) -> u32 {
            lo + (self.next_u32() % (hi_exclusive - lo))
        }
    }

    /// Builds a random closed signal expression of bounded depth.
    ///
    /// `depth_budget` caps recursion in the generator (not in the resulting
    /// tree). `rec_stack_arities[k]` is the arity of the `k+1`-th enclosing
    /// `DEBRUIJNREC` (innermost = index 0); used to emit *valid*
    /// `DEBRUIJNREF` levels and ensure every Proj on a free reference has a
    /// slot index within that group's body.
    fn gen_expr(
        rng: &mut Lcg,
        arena: &mut TreeArena,
        constants: &[SigId],
        depth_budget: u32,
        rec_stack_arities: &[usize],
    ) -> SigId {
        // Leaf weight rises as the budget shrinks.
        let force_leaf = depth_budget == 0 || rng.gen_range(0, 4) == 0;
        if force_leaf {
            // 50/50 between a constant and (when available) a Proj on an
            // enclosing recursion — that's how the (Proj-Bound /
            // Proj-Unbound) classification is exercised.
            if !rec_stack_arities.is_empty() && rng.gen_range(0, 2) == 0 {
                let level_idx = rng.gen_range(0, rec_stack_arities.len() as u32) as usize;
                let arity = rec_stack_arities[level_idx];
                let slot = rng.gen_range(0, arity as u32) as i32;
                let level = (level_idx + 1) as i64;
                let group = de_bruijn_ref(arena, level);
                let mut b = SigBuilder::new(arena);
                return b.proj(slot, group);
            }
            return constants[rng.gen_range(0, constants.len() as u32) as usize];
        }

        match rng.gen_range(0, 5) {
            // Binary +
            0 => {
                let x = gen_expr(rng, arena, constants, depth_budget - 1, rec_stack_arities);
                let y = gen_expr(rng, arena, constants, depth_budget - 1, rec_stack_arities);
                let mut b = SigBuilder::new(arena);
                b.add(x, y)
            }
            // Binary *
            1 => {
                let x = gen_expr(rng, arena, constants, depth_budget - 1, rec_stack_arities);
                let y = gen_expr(rng, arena, constants, depth_budget - 1, rec_stack_arities);
                let mut b = SigBuilder::new(arena);
                b.mul(x, y)
            }
            // sin
            2 => {
                let x = gen_expr(rng, arena, constants, depth_budget - 1, rec_stack_arities);
                let mut b = SigBuilder::new(arena);
                b.sin(x)
            }
            // delay1
            3 => {
                let x = gen_expr(rng, arena, constants, depth_budget - 1, rec_stack_arities);
                let mut b = SigBuilder::new(arena);
                b.delay1(x)
            }
            // DEBRUIJNREC of arity 1..=3, then Proj(0, …) on it
            _ => {
                let arity = rng.gen_range(1, 4) as usize;
                let mut new_stack = Vec::with_capacity(rec_stack_arities.len() + 1);
                new_stack.push(arity);
                new_stack.extend_from_slice(rec_stack_arities);
                let mut elements = Vec::with_capacity(arity);
                for _ in 0..arity {
                    elements.push(gen_expr(
                        rng,
                        arena,
                        constants,
                        depth_budget - 1,
                        &new_stack,
                    ));
                }
                let body = vec_to_list(arena, &elements);
                let rec = de_bruijn_rec(arena, body);
                let slot = rng.gen_range(0, arity as u32) as i32;
                let mut b = SigBuilder::new(arena);
                b.proj(slot, rec)
            }
        }
    }

    /// Smoke test: random expressions of varying depth and seed counts.
    /// The invariants checked here are the `debug_assert!`s embedded in
    /// `transform` and the `(Rec)` arm; this driver merely ensures they
    /// hold across a broad range of shapes.
    #[test]
    fn fad_invariants_hold_on_random_expressions() {
        const ITERS: u32 = 64;
        for run in 0..ITERS {
            let mut rng = Lcg::new(0xC0DE_FACE_u64 ^ u64::from(run));
            let mut arena = TreeArena::new();

            let c0 = SigBuilder::new(&mut arena).real(2.0);
            let c1 = SigBuilder::new(&mut arena).real(0.5);
            let s0 = SigBuilder::new(&mut arena).real(7.0);
            let s1 = SigBuilder::new(&mut arena).real(11.0);
            let constants = [c0, c1, s0, s1];

            let depth = rng.gen_range(2, 6);
            let expr = gen_expr(&mut rng, &mut arena, &constants, depth, &[]);

            // Vary seed configuration: 1 or 2 seeds, possibly with repeats.
            let seeds: Vec<SigId> = match rng.gen_range(0, 3) {
                0 => vec![s0],
                1 => vec![s0, s1],
                _ => vec![s0, s0],
            };
            let n = seeds.len();

            let result = generate_fad_signals_multi(
                &mut arena,
                &mut ClockDomainTable::new(),
                &[expr],
                &seeds,
            )
            .expect("FAD must succeed on closed random expressions");
            assert_eq!(
                result.len(),
                1 + n,
                "run {run}: output bundle must be [primal, t_s0, …, t_s{{N-1}}]"
            );
        }
    }

    /// Direct check: applying FAD to a seed itself yields primal == seed
    /// and a one-hot tangent on the matching lane.
    #[test]
    fn fad_of_seed_is_one_hot() {
        let mut arena = TreeArena::new();
        let s0 = SigBuilder::new(&mut arena).real(7.0);
        let s1 = SigBuilder::new(&mut arena).real(11.0);

        let result = generate_fad_signals_multi(
            &mut arena,
            &mut ClockDomainTable::new(),
            &[s0, s1],
            &[s0, s1],
        )
        .expect("FAD on seed list must succeed");
        // Layout: [s0, ds0/ds0, ds0/ds1, s1, ds1/ds0, ds1/ds1]
        assert_eq!(result.len(), 6);
        assert_eq!(result[0], s0);
        assert_eq!(result[3], s1);

        let one = SigBuilder::new(&mut arena).real(1.0);
        let zero = SigBuilder::new(&mut arena).real(0.0);
        assert_eq!(result[1], one, "ds0/ds0 must be 1.0");
        assert_eq!(result[2], zero, "ds0/ds1 must be 0.0");
        assert_eq!(result[4], zero, "ds1/ds0 must be 0.0");
        assert_eq!(result[5], one, "ds1/ds1 must be 1.0");
    }

    /// Returns whether `needle` occurs in the DAG rooted at `root`.
    fn sig_contains(arena: &TreeArena, root: SigId, needle: &dyn Fn(SigId) -> bool) -> bool {
        needle(root)
            || arena.node(root).is_some_and(|node| {
                node.children
                    .as_slice()
                    .iter()
                    .any(|&child| sig_contains(arena, child, needle))
            })
    }

    /// `tan' = 1 + tan²` is written on the primal output node: the tangent
    /// lane references the very `SigId` of the primal `tan(x)` and contains
    /// no `cos` (the former `1 / cos²` rule added one `cos` per tan seed).
    #[test]
    fn fad_tan_tangent_reuses_primal_node_without_cos() {
        let mut arena = TreeArena::new();
        let s = SigBuilder::new(&mut arena).real(0.3);
        let x = SigBuilder::new(&mut arena).input(0);
        let sx = SigBuilder::new(&mut arena).mul(s, x);
        let tan_sx = SigBuilder::new(&mut arena).tan(sx);

        let out =
            generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[tan_sx], &[s])
                .expect("FAD of tan must succeed");
        assert_eq!(out.len(), 2, "bundle is [primal, tangent]");
        let primal = out[0];
        assert!(matches!(match_sig(&arena, primal), SigMatch::Tan(_)));
        assert!(
            sig_contains(&arena, out[1], &|n| n == primal),
            "the tangent must reuse the primal tan node"
        );
        assert!(
            !sig_contains(&arena, out[1], &|n| matches!(
                match_sig(&arena, n),
                SigMatch::Cos(_)
            )),
            "the tan tangent must not call cos"
        );
        let tan_count_ok = !sig_contains(&arena, out[1], &|n| {
            n != primal && matches!(match_sig(&arena, n), SigMatch::Tan(_))
        });
        assert!(tan_count_ok, "the tangent must not build a second tan node");
    }

    /// FAD Phase B (roadmap P5): the boundary *wrapper* rules commute with
    /// d/ds — `wrapper(s·x)' = wrapper(x)` — and must succeed (no
    /// FRS-PROP-0004). Only the value child is differentiated; the
    /// clock/clock-env child is opaque. The block-augmentation rules
    /// (`Seq`/`OnDemand`/…) are still staged and keep erroring.
    #[test]
    fn fad_phase_b_wrapper_boundaries_pass_through() {
        let mut arena = TreeArena::new();
        let s = SigBuilder::new(&mut arena).real(3.0);
        let x = SigBuilder::new(&mut arena).input(0);
        // A seed-dependent value so the tangent is non-trivial.
        let sx = SigBuilder::new(&mut arena).mul(s, x);

        // TempVar(u)' = TempVar(u')
        let tv = SigBuilder::new(&mut arena).temp_var(sx);
        let out = generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[tv], &[s])
            .expect("FAD across a TempVar boundary must succeed");
        assert_eq!(out.len(), 2, "bundle is [primal, tangent]");
        assert!(matches!(match_sig(&arena, out[0]), SigMatch::TempVar(_)));
        assert!(
            matches!(match_sig(&arena, out[1]), SigMatch::TempVar(_)),
            "TempVar tangent must stay wrapped, not collapse to zero"
        );

        // PermVar(u)' = PermVar(u')
        let pv = SigBuilder::new(&mut arena).perm_var(sx);
        let out = generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[pv], &[s])
            .expect("FAD across a PermVar boundary must succeed");
        assert!(matches!(match_sig(&arena, out[1]), SigMatch::PermVar(_)));

        // Clocked(c, u)' = Clocked(c, u') — the clock-env child is opaque.
        let env = SigBuilder::new(&mut arena).clock_env_token(0);
        let ck = SigBuilder::new(&mut arena).clocked(env, sx);
        let out = generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[ck], &[s])
            .expect("FAD across a Clocked boundary must succeed");
        let SigMatch::Clocked(t_env, _) = match_sig(&arena, out[1]) else {
            panic!("Clocked tangent must stay a Clocked wrapper");
        };
        assert_eq!(t_env, env, "the clock-env child must be preserved verbatim");

        // ZeroPad(u, H)' = ZeroPad(u', H)
        let h = SigBuilder::new(&mut arena).real(1.0);
        let zp = SigBuilder::new(&mut arena).zero_pad(sx, h);
        let out = generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[zp], &[s])
            .expect("FAD across a ZeroPad boundary must succeed");
        let SigMatch::ZeroPad(_, t_h) = match_sig(&arena, out[1]) else {
            panic!("ZeroPad tangent must stay a ZeroPad wrapper");
        };
        assert_eq!(t_h, h, "the clock/H child must be preserved verbatim");
    }

    /// Block augmentation is driven from `Seq(OD, y)` (the shape the clock-domain
    /// lowering emits). A **bare** `OnDemand` reached *outside* a `Seq` is not a
    /// shape lowering produces, so it stays a loud error (never a silent zero
    /// tangent) — the defensive guard.
    #[test]
    fn fad_phase_b_bare_wrapper_outside_seq_still_errors() {
        let mut arena = TreeArena::new();
        let s = SigBuilder::new(&mut arena).real(3.0);
        let x = SigBuilder::new(&mut arena).input(0);
        let sx = SigBuilder::new(&mut arena).mul(s, x);
        let env = SigBuilder::new(&mut arena).clock_env_token(0);
        let clock = SigBuilder::new(&mut arena).clocked(env, s);
        let od = SigBuilder::new(&mut arena).on_demand(&[clock, sx]);
        let err = generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[od], &[s])
            .expect_err("bare OnDemand outside a Seq must error (defensive)");
        assert!(
            matches!(err, PropagateError::FadUnsupportedNode { .. }),
            "expected FadUnsupportedNode, got {err:?}"
        );
    }

    /// `Proj(slot, BlockReverseAD)`: a primal slot takes the tangent of its
    /// body, a gradient slot the same gradient of a carrier over that
    /// tangent, the original's seeds kept.
    #[test]
    fn fad_of_a_block_reverse_carrier_builds_a_tangent_carrier() {
        let mut arena = TreeArena::new();
        let mut b = SigBuilder::new(&mut arena);
        let s = b.input(0);
        let sin_s = b.sin(s);
        let body = b.delay1(sin_s);
        let one = b.real(1.0);
        let carrier = b.block_reverse_ad(&[body], &[s], &[one], BlockRevPolicy::TapeFull);
        let primal = b.proj(0, carrier);
        let gradient = b.proj(1, carrier);
        let out = generate_fad_signals_multi(
            &mut arena,
            &mut ClockDomainTable::new(),
            &[primal, gradient],
            &[s],
        )
        .expect("fad over a carrier");
        assert_eq!(out[0], primal, "the carrier is kept");
        assert_eq!(out[2], gradient, "the carrier is kept");
        assert!(
            matches!(match_sig(&arena, out[1]), SigMatch::Delay1(_)),
            "the tangent of a primal slot is the tangent of the body"
        );
        let SigMatch::Proj(1, group) = match_sig(&arena, out[3]) else {
            panic!("the tangent of a gradient slot projects a gradient");
        };
        assert_ne!(group, carrier);
        let SigMatch::BlockReverseAD { body, seeds, .. } = match_sig(&arena, group) else {
            panic!("the tangent of a gradient slot projects a carrier");
        };
        assert_eq!(list_to_vec(&arena, seeds), Some(vec![s]));
        assert_eq!(
            list_to_vec(&arena, body),
            Some(vec![out[1]]),
            "its body is the tangent of the original's"
        );
    }

    /// The tangent of a `rad` seed computed from the `fad` seed would be
    /// walked by the second sweep, and `exp` makes it the seed itself.
    #[test]
    fn fad_of_a_block_reverse_carrier_refuses_a_dependent_seed() {
        let mut arena = TreeArena::new();
        let mut b = SigBuilder::new(&mut arena);
        let z = b.input(0);
        let s = b.exp(z);
        let body = b.delay1(s);
        let one = b.real(1.0);
        let carrier = b.block_reverse_ad(&[body], &[s], &[one], BlockRevPolicy::TapeFull);
        let gradient = b.proj(1, carrier);
        let err =
            generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[gradient], &[z])
                .expect_err("a dependent rad seed must be refused");
        assert!(
            matches!(
                err,
                PropagateError::FadOfRadWithDependentSeed {
                    node: None,
                    seed: 1
                }
            ),
            "got {err:?}"
        );
    }

    /// `Proj(0, REC([s, c]))` with seed `s` must rewrite to:
    ///   primal  = Proj(0 * (1+N), REC([…interleaved…]))
    ///   tangent = Proj(0 * (1+N) + 1, …)
    /// and the rebuilt REC body must have arity 2 * (1+N).
    #[test]
    fn fad_rec_proj_uses_interleaved_layout() {
        let mut arena = TreeArena::new();
        let s = SigBuilder::new(&mut arena).real(7.0);
        let c = SigBuilder::new(&mut arena).real(2.0);
        let body = vec_to_list(&mut arena, &[s, c]);
        let rec = de_bruijn_rec(&mut arena, body);
        let proj0 = SigBuilder::new(&mut arena).proj(0, rec);

        let result =
            generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[proj0], &[s])
                .expect("FAD on Proj(REC) must succeed");
        assert_eq!(result.len(), 2);

        let primal = result[0];
        let tangent = result[1];

        let SigMatch::Proj(p_idx, p_group) = match_sig(&arena, primal) else {
            panic!("primal must be a Proj");
        };
        let SigMatch::Proj(t_idx, t_group) = match_sig(&arena, tangent) else {
            panic!("tangent must be a Proj");
        };

        // N = 1, so L = 2. Slot 0 -> primal index 0, tangent index 1.
        assert_eq!(p_idx, 0, "primal Proj index must be slot * L = 0");
        assert_eq!(t_idx, 1, "tangent Proj index must be slot * L + 1 = 1");
        assert_eq!(p_group, t_group, "both Projs must target the same REC");

        // Rebuilt REC body must have arity k * L = 2 * 2 = 4.
        let rebuilt_body =
            match_de_bruijn_rec(&arena, p_group).expect("primal Proj target must be a DEBRUIJNREC");
        let elems = list_to_vec(&arena, rebuilt_body).expect("REC body must be a list");
        assert_eq!(
            elems.len(),
            4,
            "interleaved body length must be k * (1 + N)"
        );
    }

    /// Regression: when the FAD seed signal structurally equals a back-edge
    /// reference inside a nested `DEBRUIJNREC` body, the transform must still
    /// yield tangent `1.0` for the seed at the outer scope.
    ///
    /// Setup:
    ///   `inner_rec = DEBRUIJNREC([k * delay1(proj(0, ref(1)))])`
    ///   `seed      = delay1(proj(0, DEBRUIJNREF(1)))`
    ///
    /// Because `inner_rec` has arity 1, its back-edge
    /// `delay1(proj(0, DEBRUIJNREF(1)))` hash-conses to the SAME `SigId` as
    /// `seed`.  Without cache scoping, the body-traversal entry for that
    /// SigId would shadow the outer-scope seed check, and `tangent(seed)`
    /// would return `delay1(proj(1,ref(1)))` instead of `real(1.0)`.
    ///
    /// We test with `expr = inner_out + seed` so the tangent is
    /// `tangent(inner_out) + tangent(seed)`.  Since `inner_rec` does not
    /// depend on `seed` at the outer scope, `tangent(inner_out)` is the
    /// tangent projection of the expanded rec and `tangent(seed)` must be
    /// `real(1.0)`.  An `Add(_, real(1.0))` tangent proves the seed check
    /// fired; anything else proves the bug is present.
    ///
    /// This corresponds to the `fad_gain1.dsp` bug where `prev_gain` (the FAD
    /// seed) is the delay-feedback of the outer loop, and the same expression
    /// appears as a back-edge in an inner noise `DEBRUIJNREC` body.
    /// The converse of `fad_seed_not_poisoned_by_inner_rec_back_edge`: the
    /// seed is visited (and cached, with tangent `1.0`) *before* the inner
    /// recursion whose back-edge has the same `SigId`. The cached outer-scope
    /// dual must not be served inside the body, or the inner recursion comes
    /// out depending on the seed.
    ///
    /// Setup:
    ///   `inner_rec = DEBRUIJNREC([k * delay1(proj(0, ref(1)))])`
    ///   `seed      = delay1(proj(0, DEBRUIJNREF(1)))`   (same SigId as the back-edge)
    ///   `expr      = seed + inner_out`                   (seed first)
    ///
    /// The inner recursion does not depend on the seed (its back-edge only
    /// looks like it from outside), so it is not rebuilt at all: the tangent
    /// of `inner_out` is the zero constant. Before the dependency check the
    /// group was rebuilt as `[k * back, 0 * back + k * delay1(proj(1, ref(1)))]`,
    /// its tangent slot fed by its own back-edge and not by `1.0`.
    #[test]
    fn outer_seed_does_not_leak_into_an_inner_rec_body() {
        let mut arena = TreeArena::new();
        let k = SigBuilder::new(&mut arena).real(2.0);

        let ref1 = de_bruijn_ref(&mut arena, 1);
        let back_proj = SigBuilder::new(&mut arena).proj(0, ref1);
        let back_delay = SigBuilder::new(&mut arena).delay1(back_proj);
        let inner_body_elem = SigBuilder::new(&mut arena).mul(k, back_delay);
        let inner_body_list = vec_to_list(&mut arena, &[inner_body_elem]);
        let inner_rec = de_bruijn_rec(&mut arena, inner_body_list);
        let inner_out = SigBuilder::new(&mut arena).proj(0, inner_rec);

        let seed = back_delay;
        let expr = SigBuilder::new(&mut arena).add(seed, inner_out);

        let result =
            generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[expr], &[seed])
                .expect("FAD must succeed on expr = seed + inner_out");
        assert_eq!(result.len(), 2, "one primal + one tangent lane");

        // tangent = 1.0 + 0.0, folded to 1.0: tangent(seed) is 1.0 and
        // tangent(inner_out) the zero constant (the inner recursion does not
        // depend on the seed and is not rebuilt). A leak of the seed into the
        // inner body would leave a projection of a rebuilt recursion here.
        let one = SigBuilder::new(&mut arena).real(1.0);
        assert_eq!(
            result[1],
            one,
            "tangent of (seed + inner_out) must fold to 1.0, got {:?}",
            tree_to_str(&arena, result[1])
        );
        assert_eq!(
            result[0], expr,
            "the primal is the expression itself: the inner recursion is kept as it is"
        );
    }

    #[test]
    fn fad_seed_not_poisoned_by_inner_rec_back_edge() {
        let mut arena = TreeArena::new();
        let k = SigBuilder::new(&mut arena).real(2.0);

        // inner_rec = DEBRUIJNREC([k * delay1(proj(0, DEBRUIJNREF(1)))])
        let ref1 = de_bruijn_ref(&mut arena, 1);
        let back_proj = SigBuilder::new(&mut arena).proj(0, ref1);
        let back_delay = SigBuilder::new(&mut arena).delay1(back_proj);
        let inner_body_elem = SigBuilder::new(&mut arena).mul(k, back_delay);
        let inner_body_list = vec_to_list(&mut arena, &[inner_body_elem]);
        let inner_rec = de_bruijn_rec(&mut arena, inner_body_list);
        let inner_out = SigBuilder::new(&mut arena).proj(0, inner_rec);

        // seed = delay1(proj(0, DEBRUIJNREF(1))) — same SigId as `back_delay`
        let seed = back_delay;

        // expr = inner_out + seed
        // d(expr)/d(seed) = tangent(inner_out) + tangent(seed)
        //   tangent(inner_out) = 0.0                          [not rebuilt]
        //   tangent(seed)      = 1.0                          [seed check]
        let expr = SigBuilder::new(&mut arena).add(inner_out, seed);

        let result =
            generate_fad_signals_multi(&mut arena, &mut ClockDomainTable::new(), &[expr], &[seed])
                .expect("FAD must succeed on expr = inner_out + seed");
        assert_eq!(result.len(), 2, "one primal + one tangent lane");

        let tangent = result[1];

        // tangent(inner_out) is the zero constant (the inner recursion does
        // not depend on the seed), so the tangent folds to tangent(seed),
        // which must be real(1.0), not the body-scope tangent
        // delay1(proj(1, ref(1))) a poisoned seed check would give.
        let one = SigBuilder::new(&mut arena).real(1.0);
        assert_eq!(
            tangent,
            one,
            "tangent of (inner_out + seed) must fold to real(1.0), got {:?}",
            tree_to_str(&arena, tangent)
        );
    }
}
