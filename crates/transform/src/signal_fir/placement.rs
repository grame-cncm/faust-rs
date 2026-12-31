//! Variability-driven statement placement — Phase 1 analysis.
//!
//! This module contains the *pre-lowering analysis* that drives Phase 1 of the
//! FIR emission pipeline: deciding **where** (in which lifecycle section) each
//! signal node's FIR statement will be placed.
//!
//! # Background
//!
//! Faust distinguishes three execution tiers based on how often a value can
//! change:
//!
//! | Tier | [`Variability`] | FIR section | C++ section |
//! |------|-----------------|-------------|-------------|
//! | Init-time constant | [`Variability::Konst`] | `constants_statements` | `instanceConstants` |
//! | Block-rate control | [`Variability::Block`] | `control_statements` | `compute` preamble |
//! | Per-sample | [`Variability::Samp`] | per-slice sample-loop statements (`sample_loops`) | `compute` inner loop |
//!
//! Phase 1 ensures that every FIR statement is emitted **exactly once, in the
//! correct section**, rather than being re-evaluated on every sample tick.
//!
//! # What this module provides
//!
//! [`analyze_signal_sharing`] performs a single DFS pre-pass over the signal
//! DAG before any lowering takes place.  It produces three maps that the lowering
//! engine (`module::SignalToFirLower`) stores and consults in
//! `place_by_variability` (`module/core_lowering.rs`), called from
//! `lower_signal`:
//!
//! - **`ref_counts`**: how many parent nodes reference each [`SigId`].  A node
//!   with `ref_count >= 2` is *shared* and benefits from being materialized into
//!   a named variable (`fConst*` / `fSlow*` / `fTemp*`) so the expression is
//!   computed only once.
//! - **`has_higher_parent`**: nodes that sit at a *variability boundary* — i.e.
//!   at least one parent has strictly higher variability.  Even a single-use
//!   node at a boundary must be materialized, otherwise it would be inlined into
//!   its parent's (faster) execution tier and re-evaluated too frequently.
//! - **`konst_escapes`**: `Konst` nodes that feed a faster-tier parent
//!   (`Block`/`Samp`), `Konst` payloads of a `Clocked` annotation (emitted
//!   at fire time inside a guarded block, so their parent counts as `Samp`),
//!   plus `Konst` descendants of `BlockReverseAD` carriers.
//!   These cannot remain stack-local to `instanceConstants()` because their
//!   value is consumed later from `compute()` or from generated BRA reverse
//!   sweep code.
//!
//! ## Why `BlockReverseAD` constants are treated conservatively
//!
//! `BlockReverseAD` lowering does more than lower the original signal DAG. It
//! first emits the primal forward loop, then synthesizes a second program: the
//! reverse adjoint sweep in `compute()`. That synthesized sweep introduces uses
//! of forward subexpressions (for example SR-derived biquad coefficients from
//! `fi.resonbp`) that are not represented as ordinary parent edges in the
//! signal DAG analyzed here.
//!
//! A plain parent-variability analysis can therefore conclude that a shared
//! `Konst` subtree is used only inside `instanceConstants()` and materialize it
//! as a stack-local `fConst*`. If the BRA reverse sweep later reuses the same
//! lowered value in `compute()`, the FIR contains `LoadVar(Stack, "fConst*")`
//! outside the declaring function, and FIR verification reports an undeclared
//! variable.
//!
//! The local rule is intentionally conservative: every `Konst` descendant of a
//! `BlockReverseAD` carrier is considered escaping and is materialized as a DSP
//! struct field. This is not the minimal lifetime analysis, but it is robust for
//! the current lowering model because any such constant may be referenced by the
//! generated forward tape stores or reverse sweep. A more exact future design
//! would make the FIR cache lifecycle-aware per section (`instanceConstants`,
//! compute preamble, forward loop, reverse loop), but that would be a broader
//! change than this targeted safety boundary.
//!
//! [`Bucket`] is the runtime tag that identifies which section a hoisted
//! variable belongs to.
//!
//! [`is_trivial_fir`] is a predicate consulted by the placement gate
//! (`place_by_variability`): literals, variable loads, and null values are free to duplicate,
//! so they are never materialized into temporary variables. The one exception
//! is an escaping `Konst` signal lowered to a load of an init-local constant
//! (`reads_init_local_constant`): that local does not exist outside
//! `instanceConstants`, so the value is re-stored in a struct field.
//!
//! # Placement gate (`place_by_variability`)
//!
//! The actual hoisting decision lives in `module/core_lowering.rs`
//! (`place_by_variability`, applied by `lower_signal` to every lowered value;
//! it needs mutable access to the lowering engine's internal statement lists
//! and counters).  The gate combines the three pieces provided here:
//!
//! ```text
//! if (!is_trivial_fir(lowered)
//!     || (konst_escapes.contains(sig) && reads_init_local_constant(lowered)))
//!    && !is_recursive_projection(sig)       // impl on SignalToFirLower
//!    && !matches!(sig, WrTbl(..))
//!    && (sig_shared || at_boundary)          // ref_counts / has_higher_parent
//! {
//!     match variability_of(sig) {            // impl on SignalToFirLower
//!         Konst => materialize_in_bucket(sig, lowered, Constants)
//!         Block => match lazy_block_slot(sig) {   // guard_exclusive, open bool guard
//!                      Some(slot) => materialize_lazy_block(sig, lowered, slot)
//!                      None => materialize_in_bucket(sig, lowered, Control)
//!                  }
//!         Samp  => materialize_scheduled_sample(lowered)  // selected schedule
//!     }
//! }
//! ```
//!
//! [`guard_exclusive_block_signals`] is a separate pre-pass, run for clocked
//! programs only: the `Block` signals that the payload of a single clocked
//! block reaches, and nothing else does.
//!
//! In clocked programs, `sig_shared` also holds for a foreign call that a
//! shared input moved into a guarded block reads (`module/guard_sink.rs`).
//!
//! See also: `porting/fir-cse-runtime-optimizations-plan-2026-04-03-en.md`,
//! section "Phase 1 — variability-driven statement placement".

use std::collections::{HashMap, HashSet};

use fir::{FirId, FirMatch, FirStore, match_fir};
use signals::{SigId, SigMatch, match_sig};
use sigtype::{SigType, Variability};
use tlib::TreeArena;

struct PlacementAnalysis {
    ref_counts: HashMap<SigId, usize>,
    has_higher_parent: HashSet<SigId>,
    konst_escapes: HashSet<SigId>,
    visited: HashSet<SigId>,
}

// ─── Bucket ──────────────────────────────────────────────────────────────────

/// Execution-tier bucket for variability-driven statement placement.
///
/// Maps directly to the C++ Faust compiler's three execution tiers: init-time
/// constants (`instanceConstants`), block-rate control expressions (before
/// the sample loop in `compute`), and sample-rate expressions (inside the loop).
///
/// See [Phase 1 of the FIR runtime optimization plan](../../porting/fir-cse-runtime-optimizations-plan-2026-04-03-en.md#2-phase-1--variability-driven-statement-placement).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bucket {
    /// Init-time constants — written once in `instanceConstants`.
    Constants,
    /// Block-rate controls — written once per `compute()` call, before the loop.
    Control,
}

// ─── Trivial-node predicate ───────────────────────────────────────────────────

/// Returns `true` when a FIR value node is *trivial* — meaning it should
/// never be materialized into a named variable because it is already free
/// to duplicate (literals, variable loads, null values).
///
/// This prevents variability placement from hoisting bare constants or
/// variable references into unnecessary temporary variables.
pub(super) fn is_trivial_fir(store: &FirStore, node: FirId) -> bool {
    matches!(
        match_fir(store, node),
        FirMatch::Int32 { .. }
            | FirMatch::Int64 { .. }
            | FirMatch::Float32 { .. }
            | FirMatch::Float64 { .. }
            | FirMatch::Bool { .. }
            | FirMatch::LoadVar { .. }
            | FirMatch::LoadVarAddress { .. }
            | FirMatch::NullValue { .. }
    )
}

// ─── Signal-sharing analysis ──────────────────────────────────────────────────

/// Pre-analysis of the signal DAG for Phase 1 placement decisions.
///
/// Performs a single depth-first traversal of the signal DAG rooted at
/// `roots` and returns three maps:
///
/// - **`ref_counts`**: how many times each [`SigId`] appears as a child across
///   the entire DAG.  Nodes with `ref_count >= 2` are *shared*: materializing
///   them as a named variable (`fConst*` / `fSlow*`) avoids redundant
///   re-evaluation.
/// - **`has_higher_parent`**: the set of [`SigId`]s that have at least one
///   parent whose variability is strictly higher (faster).  These nodes sit at
///   a *variability boundary* and must be materialized even if they are
///   single-use, to guarantee they execute in their own (slower) bucket.
/// - **`konst_escapes`**: the set of [`SigId`]s whose own variability is
///   [`Variability::Konst`] but that are consumed by a faster-tier parent, by
///   a guarded block (payload of a `Clocked` annotation) or by generated
///   `BlockReverseAD` reverse-sweep code. These hoists need persistent
///   storage instead of an init-local stack slot.
///
/// All roots are assumed to be consumed by the `compute` output store, which
/// runs at sample rate ([`Variability::Samp`]).
pub(super) fn analyze_signal_sharing(
    arena: &TreeArena,
    roots: &[SigId],
    sig_types: &HashMap<SigId, SigType>,
) -> (HashMap<SigId, usize>, HashSet<SigId>, HashSet<SigId>) {
    let mut analysis = PlacementAnalysis {
        ref_counts: HashMap::new(),
        has_higher_parent: HashSet::new(),
        konst_escapes: HashSet::new(),
        visited: HashSet::new(),
    };
    // Roots are consumed by the output store (Samp context).
    let root_var = Some(Variability::Samp);
    for &root in roots {
        analyze_sig_rec(arena, root, root_var, sig_types, &mut analysis, false);
    }
    (
        analysis.ref_counts,
        analysis.has_higher_parent,
        analysis.konst_escapes,
    )
}

/// `Block` signals that only the payload of one clocked block reaches.
///
/// A boolean `ondemand` block computes such a value at its first fire in each
/// audio block instead of before the sample loop (`module/clocked.rs`,
/// "Block-rate work in a boolean `ondemand` guard"). A value that is also
/// reached from outside that payload — the top level, or another block's
/// payload — stays hoisted before the loop: computing it in the guard as well
/// would compute it twice.
///
/// The owner of a signal is the `Clocked(clock, y)` annotation whose payload
/// `y` reaches it, identified by `clock`, the same for every held value of one
/// block. A signal reached from two owners, or from outside every payload (the
/// roots), has none.
///
/// The operands of what is computed before the sample loop have none either: a
/// block-rate table write, and a `Block` value without owner. This holds
/// through the `Clocked` annotations below it, which every input of a block
/// carries: a lazy operand would be read before its guard computes it.
///
/// Worklist: a signal's owner changes at most three times (unset, one owner,
/// none, hoisted), so each edge is walked at most three times.
pub(super) fn guard_exclusive_block_signals(
    arena: &TreeArena,
    roots: &[SigId],
    sig_types: &HashMap<SigId, SigType>,
) -> HashSet<SigId> {
    #[derive(Clone, Copy, PartialEq)]
    enum Owner {
        Payload(SigId),
        Shared,
        /// Read by a statement made before the sample loop: no `Clocked` below
        /// it gives the signal back to a payload.
        Hoisted,
    }
    let mut owners: HashMap<SigId, Owner> = HashMap::new();
    let mut pending: Vec<(SigId, Owner)> = roots.iter().map(|&r| (r, Owner::Shared)).collect();
    while let Some((sig, reached)) = pending.pop() {
        let owner = match owners.get(&sig) {
            None => reached,
            Some(&known) if known == reached || known == Owner::Hoisted => continue,
            Some(_) if reached == Owner::Hoisted => reached,
            Some(Owner::Shared) => continue,
            Some(_) => Owner::Shared,
        };
        owners.insert(sig, owner);
        let payload = match match_sig(arena, sig) {
            SigMatch::Clocked(clock, y) => Some((clock, y)),
            _ => None,
        };
        let is_block = sig_types.get(&sig).map(SigType::variability) == Some(Variability::Block);
        // `Clocked` computes nothing: without owner, it still opens its payload.
        let hoisted = owner == Owner::Hoisted
            || is_block
                && (matches!(match_sig(arena, sig), SigMatch::WrTbl(..))
                    || owner == Owner::Shared && payload.is_none());
        if let Some(node) = arena.node(sig) {
            for &child in node.children.as_slice() {
                let child_owner = match payload {
                    _ if hoisted => Owner::Hoisted,
                    Some((clock, y)) if child == y => Owner::Payload(clock),
                    _ => owner,
                };
                pending.push((child, child_owner));
            }
        }
    }
    owners
        .into_iter()
        .filter(|&(sig, owner)| {
            matches!(owner, Owner::Payload(_))
                && sig_types.get(&sig).map(SigType::variability) == Some(Variability::Block)
        })
        .map(|(sig, _)| sig)
        .collect()
}

/// Recursive DFS helper for [`analyze_signal_sharing`].
///
/// Increments `ref_counts[sig]` on every visit (including revisits), but
/// only descends into children on the *first* visit (`visited` gate).  This
/// correctly counts how many parent edges reach each node while avoiding
/// exponential blowup on dense DAGs.
///
/// `parent_var` is the variability of the calling node (`None` at the root;
/// [`Variability::Samp`] below a `Clocked` annotation, whose payload is
/// emitted inside a guarded block of `compute()`).
/// If `parent_var > my_var` the node is added to `has_higher_parent`,
/// flagging it as sitting at a variability boundary.  When `my_var` is
/// [`Variability::Konst`], the same condition means the node escapes the
/// constants bucket and therefore needs persistent storage if hoisted.
fn analyze_sig_rec(
    arena: &TreeArena,
    sig: SigId,
    parent_var: Option<Variability>,
    sig_types: &HashMap<SigId, SigType>,
    analysis: &mut PlacementAnalysis,
    inside_block_reverse_ad: bool,
) {
    *analysis.ref_counts.entry(sig).or_insert(0) += 1;

    // Check variability boundary: parent variability > this node's variability.
    let my_var = sig_types.get(&sig).map(|t| t.variability());
    // `BlockReverseAD` generates additional compute-time code that is not
    // present as parent edges in the original signal DAG.  Any init-time
    // constant below it may be needed by forward tape stores or by the
    // synthesized reverse sweep, so keep it in struct storage rather than an
    // `instanceConstants()` stack temporary.
    if inside_block_reverse_ad && my_var == Some(Variability::Konst) {
        analysis.konst_escapes.insert(sig);
    }
    if let (Some(pv), Some(mv)) = (parent_var, my_var)
        && pv > mv
    {
        analysis.has_higher_parent.insert(sig);
        if mv == Variability::Konst {
            analysis.konst_escapes.insert(sig);
        }
    }

    if !analysis.visited.insert(sig) {
        return; // already descended into children
    }
    let child_inside_block_reverse_ad =
        inside_block_reverse_ad || matches!(match_sig(arena, sig), SigMatch::BlockReverseAD { .. });
    // A `Clocked(env, y)` annotation marks `y` as code of a guarded block: the
    // lowering emits it at fire time, inside `compute()`, whatever its own
    // variability (C++ `generateOD` / `generatePermVar` emit the whole held
    // value inside the block). A `Konst` payload such as `1.0 / SR` is
    // therefore consumed from `compute()` even though every parent edge in
    // the signal DAG is `Konst`: it must be hoisted into persistent storage
    // and its own constant operands must not stay stack-local to
    // `instanceConstants()`. Seen as the parent's variability, a guarded
    // block runs at sample rate.
    let child_parent_var = if matches!(match_sig(arena, sig), SigMatch::Clocked(..)) {
        Some(Variability::Samp)
    } else {
        my_var
    };
    if let Some(node) = arena.node(sig) {
        for &child_tid in node.children.as_slice() {
            analyze_sig_rec(
                arena,
                child_tid,
                child_parent_var,
                sig_types,
                analysis,
                child_inside_block_reverse_ad,
            );
        }
    }
}
