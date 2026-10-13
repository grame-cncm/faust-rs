//! Scalar FIR module emission for the signal->FIR lowering.
//!
//! The scalar lowerer (`SignalToFirLower`, entry point `build_module`) lowers
//! the prepared signal forest into a sectioned FIR module (`metadata`,
//! optional `staticInit`, `instanceConstants`, `instanceResetUserInterface`,
//! `instanceClear`, `buildUserInterface`, `compute`). Its submodules cover
//! inputs/outputs and constants, arithmetic and math intrinsics, casts and
//! selection (`arithmetic.rs`, `core_lowering.rs`), delays, prefixes and
//! symbolic recursion groups (`state.rs`, with `signal_fir/delay/` and
//! `signal_fir/recursion.rs`), waveform/read/write tables and table generators
//! (`tables.rs`, `subcontainer*.rs`), UI controls and soundfiles
//! (`ui_lowering.rs`), foreign functions/constants/variables, clocked wrappers
//! (`clocked.rs`), and block reverse AD (`bra.rs`).
//!
//! Section placement policy:
//! - `instanceConstants`: table initialization and compile-time constants
//!   (`iConst*` / `fConst*` variables — [`Variability::Konst`]).
//! - `instanceResetUserInterface`: UI zone reset values.
//! - `instanceClear`: runtime signal state reset values (delay/rec state).
//! - `compute` preamble (before sample loop): block-rate control expressions
//!   (`iSlow*` / `fSlow*` variables — [`Variability::Block`]).
//! - `compute` sample loop: sample-rate expressions (inline, no hoisting).
//!
//! Integer policy:
//! - `SIGINT`/`SIGINTCAST` and integer bitwise operations lower to FIR `Int32`
//!   nodes/types for C++ parity.
//!
//! Type duality policy (internal vs external):
//! - **Internal real type** (`real_ty`, default `FirType::Float32`): used for
//!   all internal DSP computation — state variables, arithmetic results, math
//!   call signatures, waveform table element types, and real constants.
//!   Configurable at module build time via [`super::RealType`].
//! - **Prepared reduced type map** (`signal_prepare::SimpleSigType`): used to
//!   keep integer delay/recursion/table carriers and integer arithmetic results
//!   in FIR when the prepared signal forest proves they stay integer after the
//!   reduced promotion pass.
//! - **External type** (`FirType::FaustFloat`): used exclusively for the
//!   `FAUSTFLOAT**` audio buffer parameters in `compute`, and for UI zone
//!   struct variables (sliders, bargraphs, buttons) that are read/written by
//!   the host application.
//! - Implicit casts are emitted at every boundary:
//!   - input sample load: `FaustFloat → real_ty`,
//!   - output sample store: `real_ty → FaustFloat`,
//!   - UI zone read (for computation): `FaustFloat → real_ty`,
//!   - bargraph zone write (from computation): `real_ty → FaustFloat`.
//!
//! Shapes the lowerer does not support return typed `FRS-SFIR-*` errors
//! (`SignalFirErrorCode`).
//!
//! # BlockReverseAD / BRA scheduling model
//!
//! `SigBlockReverseAD` arrives from `propagate::reverse_ad` as a semantic
//! carrier: it says that a `rad(...)` sub-expression must be evaluated with
//! block-local reverse-mode semantics.  It does not prescribe the final C++ loop
//! shape.  This module owns the concrete FIR schedule and storage:
//!
//! 1. **Primal projections** (`Proj(0..M-1, BlockReverseAD)`) lower by lowering
//!    the corresponding body signal in causal order.  While doing so,
//!    `ensure_bra_tape_stores` may schedule forward stores to `fBraTapeN[i0]`
//!    for values that cannot be reconstructed during the adjoint sweep.
//! 2. **Gradient projections** (`Proj(M+j, BlockReverseAD)`) call
//!    `ensure_bra_backward_sweep`, which emits the local transpose program and
//!    caches the requested seed adjoints.
//! 3. The caller’s context decides where those statements land.  If the
//!    gradient projection is a public output, `classify_reverse_time_outputs`
//!    marks it reverse-time and `build_module` creates a second loop that runs
//!    `i0 = count-1 .. 0`.  If the gradient projection is used inside another
//!    forward expression, such as an adaptive recursive update, the same sweep
//!    is emitted into the currently active forward sample phase.  In that
//!    generated program there is no separate backward loop; the forward and
//!    adjoint statements are interleaved in one causal loop.
//!
//! The inline schedule is intentional.  Classifying an outer `Proj(SYMREC)` as
//! reverse-time just because its body contains an internal RAD gradient would
//! suppress the causal recursion update and produce the wrong program shape.
//! Therefore `classify_reverse_time_outputs` stops at `SYMREC` boundaries: the
//! public recursive output remains forward-time, and any BRA work discovered
//! while lowering the body is scheduled locally.
//!
//! Do not confuse this inline schedule with the older LTI recursive transpose
//! fast path.  The LTI path is a propagation-time choice that rewrites an
//! eligible linear recursive frontier into a `ReverseTimeRec` carrier; it is
//! dormant since 2026-05-10 (public RAD always produces `BlockReverseAD`,
//! see `propagate::reverse_ad`).  The BRA
//! inline case is only a lowering-time placement choice for the general
//! block-tape fallback: the derivative is still represented by
//! `BlockReverseAD`, but the first gradient projection is requested while the
//! forward recursive update is being emitted.
//!
//! Storage follows the same boundary:
//!
//! - `fBraTapeN` arrays are scratch forward tapes, written for `0..count-1`
//!   before their matching slots are read. They are not `instanceClear` state.
//! - `fBraCarryN` / `fBraDelayCarryN` fields are adjoint carries and are reset
//!   at `compute()` entry, because each host call is one independent TBPTT
//!   block.
//! - `Konst` values below a `BlockReverseAD` carrier are forced to persistent
//!   struct storage by the placement analysis (`signal_fir/placement.rs`,
//!   recorded in `PlacementInfo::konst_escapes`), since the synthesized
//!   sweep can create compute-time uses that are not visible as parent edges in
//!   the original signal DAG.

use crate::signal_fir::{ControlRateMode, ProcessingApi};
use std::collections::{BTreeMap, HashMap, HashSet};

use fir::{
    AccessType, BargraphType, ButtonType, FirBinOp, FirBuilder, FirId, FirMathOp, FirStore,
    FirType, NamedType, SliderType,
};
use signals::{
    BinOp, SigId, SigMatch,
    ad_rules::{
        RadBinOpRule, RadBinaryMathRule, RadFormulaBuilder, RadUnaryMathRule,
        rad_binary_contributions, rad_binary_math_rule, rad_binop_contributions, rad_binop_rule,
        rad_routes_by_branch, rad_strong_zero, rad_unary_contribution, rad_unary_math_rule,
    },
    dump_sig_readable, match_sig,
};
use tlib::{
    NodeKind, TreeArena, TreeId, list_to_vec, match_sym_rec, match_sym_ref, tree_to_int,
    tree_to_str,
};
use ui::{ControlId, ControlKind, UiProgram};

use sigtype::{SigType, Variability};

use crate::signal_prepare::SimpleSigType;

use super::block_reverse_ad::{
    collect_bra_postorder_closed, collect_delay_amounts, collect_select2_conditions,
    collect_tape_needed_values, is_trivially_reverse_evaluable,
};
use super::delay::{
    DelayFirCtx, DelayLineInfo, DelayLoweringCtx, DelayManager, DelayOptions, DomainCounters,
    GlobalCircularCursor, cursor_current_index, cursor_delayed_index, delay_size_for_amount,
    emit_delay1_for_line, emit_fixed_delay_for_line, plan_delays,
};
use super::error::{SignalFirError, SignalFirErrorCode};
use super::recursion::RecursionState;

mod arithmetic;
mod bra;
mod build;
mod clocked;
mod core_lowering;
mod nffunction;
mod rad_formula_builder;
mod region;
mod serialize_out;
mod setup;
mod state;
mod subcontainer;
pub(crate) mod subcontainer_compile;
mod tables;
mod ui_lowering;
pub(super) use build::build_module;
pub(super) use clocked::ClockedPlan;
use rad_formula_builder::FirRadFormulaBuilder;

/// Default number of samples a BRA forward tape array can store
/// (`SignalFirOptions::bra_tape_block_size`, `-bra-tape N`).
///
/// Tape arrays are declared as `fBraTapeN: Array(real_ty, bra_tape_block_size)`.
/// For correct gradients the host must call `compute()` with a frame count no
/// larger than that size when using a `SigBlockReverseAD` carrier: the reverse
/// sweep's horizon is the compute block, and a host that differentiates a
/// loss over a whole impulse response in one call sizes the tapes to it.
///
/// The tape index is masked (`i0 & (bra_tape_block_size - 1)`, see
/// the private `SignalToFirLower::bra_tape_index`), so an over-long block **wraps
/// safely within the array** (aliased/approximate gradients for the tail)
/// instead of writing out of bounds. The masking relies on the size being a
/// power of two, which the option validates.
///
/// 8 192 samples is the default upper bound chosen to stay within typical L1/L2
/// cache pressure while leaving room for the usual block sizes used in practice
/// (64, 128, 256, 512, 1024 samples).
pub const DEFAULT_BRA_TAPE_BLOCK_SIZE: usize = 8192;

// The tape-index mask `i0 & (DEFAULT_BRA_TAPE_BLOCK_SIZE - 1)` is only equivalent to
// a bounds check when the size is a power of two.
const _: () = assert!(DEFAULT_BRA_TAPE_BLOCK_SIZE.is_power_of_two());

/// Deterministic prototype emission order for math helper functions.
///
/// Keeping this order stable avoids noisy golden diffs in generated FIR/C/C++.
pub(super) const MATH_PROTO_ORDER: &[FirMathOp] = &[
    FirMathOp::Pow,
    FirMathOp::Min,
    FirMathOp::Max,
    FirMathOp::Sin,
    FirMathOp::Cos,
    FirMathOp::Acos,
    FirMathOp::Asin,
    FirMathOp::Atan,
    FirMathOp::Atan2,
    FirMathOp::Tan,
    FirMathOp::Exp,
    FirMathOp::Log,
    FirMathOp::Log10,
    FirMathOp::Sqrt,
    FirMathOp::Abs,
    FirMathOp::Fmod,
    FirMathOp::Remainder,
    FirMathOp::Floor,
    FirMathOp::Ceil,
    FirMathOp::Rint,
    FirMathOp::Round,
];

/// Deterministic prototype emission order for polymorphic integer helper calls.
pub(super) const INT_FUN_PROTO_ORDER: &[&str] = &["abs", "min_i", "max_i"];

/// Flags, per output signal, whether it must be computed in the reverse sample loop.
///
/// Returns a mask parallel to `signals`: an entry is `true` when the output is a
/// gradient projection of a `ReverseTimeRec` or a public `BlockReverseAD` group
/// (index ≥ `primal_count`), which run in reverse time. Outputs whose backward
/// work is internal to a causal `loop ~ _` recursion stay forward-time.
fn classify_reverse_time_outputs(arena: &TreeArena, signals: &[SigId]) -> Vec<bool> {
    /// Recursively tests whether `sig`'s subtree contains a reverse-time gradient
    /// projection, stopping at SYMREC boundaries.
    ///
    /// The verdict depends on the node only, so `memo` keeps it for every
    /// output: the outputs of one `ondemand` block share its clocked group,
    /// which holds all its inputs, and a search per output from an empty set
    /// made `ondemand(par(i, N, _))` cost N² (0.9 s at N = 2048, 3.5 s at
    /// 4096, 14 s at 8192, in `fir-lowering`). Hash-consed trees cannot
    /// contain themselves, so a node is never met again while its own
    /// verdict is computed; the provisional `false` only guards that.
    fn contains_reverse_time_projection(
        arena: &TreeArena,
        sig: SigId,
        memo: &mut HashMap<SigId, bool>,
    ) -> bool {
        if let Some(&verdict) = memo.get(&sig) {
            return verdict;
        }
        memo.insert(sig, false);
        let verdict = reverse_time_projection_below(arena, sig, memo);
        memo.insert(sig, verdict);
        verdict
    }

    fn reverse_time_projection_below(
        arena: &TreeArena,
        sig: SigId,
        memo: &mut HashMap<SigId, bool>,
    ) -> bool {
        #[cfg(test)]
        reverse_time_classifier_tests::VISITS.set(reverse_time_classifier_tests::VISITS.get() + 1);
        // ReverseTimeRec gradient projections run in the reverse sample loop.
        if matches!(
            match_sig(arena, sig),
            SigMatch::Proj(_, group)
                if matches!(match_sig(arena, group), SigMatch::ReverseTimeRec(_))
        ) {
            return true;
        }
        // BlockReverseAD gradient projections (index ≥ primal_count) also run
        // in a reverse sample loop when they are visible as public outputs.
        // If the same projection is internal to a forward-time expression, this
        // classifier never sees it as a root; it will be lowered inline by the
        // forward slice instead.
        if let SigMatch::Proj(index, group) = match_sig(arena, sig)
            && let SigMatch::BlockReverseAD { primal_count, .. } = match_sig(arena, group)
        {
            let pc = usize::try_from(primal_count).unwrap_or(0);
            let idx = usize::try_from(index).unwrap_or(0);
            if idx >= pc {
                return true;
            }
        }
        // Stop recursion at SYMREC boundaries.
        //
        // A `Proj(slot, SYMREC)` node is the top-level output of a `loop ~ _`
        // recursive group.  Its primal value is always computed in the FORWARD
        // sample loop (the recursion advances state in causal order).  Recursing
        // into the SYMREC body would discover BRA gradient projections that are
        // used *inside* the body (e.g. `p_next = clamp(p_prev - lr * grad_p)` in
        // `rad_filter1.dsp`) and incorrectly classify the outer output as
        // reverse-time, suppressing the forward loop entirely.  This is the
        // main reason some RAD/BRA DSPs intentionally generate no standalone
        // backward loop: their backward work is internal to the causal recursive
        // update and is emitted while lowering that forward body.
        if let SigMatch::Proj(_, group) = match_sig(arena, sig)
            && match_sym_rec(arena, group).is_some()
        {
            return false;
        }
        arena.node(sig).is_some_and(|node| {
            node.children
                .as_slice()
                .iter()
                .copied()
                .any(|child| contains_reverse_time_projection(arena, child, memo))
        })
    }

    let mut memo = HashMap::new();
    signals
        .iter()
        .map(|&sig| contains_reverse_time_projection(arena, sig, &mut memo))
        .collect()
}

/// Collects signals that can only be lowered while an explicit reverse-AD
/// carrier owns the current epoch context. The carrier's projection remains a
/// normal scheduled node and expands this set as one fixed unit.
fn fixed_ad_internal_signals(arena: &TreeArena, signals: &[SigId]) -> HashSet<SigId> {
    let mut stack = signals.to_vec();
    let mut visited = HashSet::new();
    let mut internal = HashSet::new();
    while let Some(sig) = stack.pop() {
        if !visited.insert(sig) {
            continue;
        }
        if matches!(
            match_sig(arena, sig),
            SigMatch::BlockReverseAD { .. } | SigMatch::ReverseTimeRec(_)
        ) {
            collect_descendants(arena, arena.children(sig).unwrap_or(&[]), &mut internal);
        }
        if let Some(children) = arena.children(sig) {
            stack.extend(children.iter().copied());
        }
    }
    internal
}

fn collect_descendants(arena: &TreeArena, roots: &[SigId], output: &mut HashSet<SigId>) {
    let mut stack = roots.to_vec();
    while let Some(sig) = stack.pop() {
        if !output.insert(sig) {
            continue;
        }
        if let Some(children) = arena.children(sig) {
            stack.extend(children.iter().copied());
        }
    }
}

/// Stateful lowering engine that converts a propagated signal forest into FIR.
///
/// Stateful rather than purely recursive because the FIR output has multiple
/// side channels: value expressions, per-lifecycle-section statement lists,
/// persistent state and UI declarations, waveform tables, and deferred
/// compute-time updates.  All are accumulated in the fields below and
/// assembled into a [`SignalFirOutput`](super::SignalFirOutput) by [`build_module`].
///
/// The forest must satisfy the **promotion invariant** documented on
/// [`build_module`]: all type coercions are represented as explicit
/// `IntCast`/`FloatCast` signal-tree nodes inserted by the `signal_prepare`
/// promotion pass.  The lowering methods therefore never insert implicit
/// casts themselves.
///
/// # Sub-struct organisation
///
/// To keep the top-level field list manageable, cohesive groups of fields have
/// been extracted into typed sub-state structs defined in the owning concern's
/// module:
///
/// | Field | Type | Defined in |
/// |---|---|---|
/// | `sections` | [`state::ModuleSections`] | `state.rs` |
/// | `ui` | [`ui_lowering::UiLoweringState`] | `ui_lowering.rs` |
/// | `used_protos` | [`arithmetic::UsedPrototypes`] | `arithmetic.rs` |
/// | `name_gen` | [`setup::NameGen`] | `setup.rs` |
/// | `placement` | [`setup::PlacementInfo`] | `setup.rs` |
/// | `rad_reverse` | [`build::RadReverseState`] | `build.rs` |
/// | `bra` | [`bra::BraState`] | `bra.rs` |
/// | `regions` | [`region::RegionTree`] | `region.rs` |
/// | `clocked` | `Option<`[`clocked::ClockedState`]`>` | `clocked.rs` |
/// | `recursion` | [`RecursionState`] | `signal_fir/recursion.rs` |
/// | `delay` | [`DelayManager`] | `signal_fir/delay/` |
struct SignalToFirLower<'a> {
    /// Read-only signal tree arena shared with the caller.
    arena: &'a TreeArena,
    /// UI descriptor tree used to resolve control ids and emit `buildUserInterface`.
    ui_program: &'a UiProgram,
    /// Reduced per-signal type map from `signal_prepare` (integer vs real vs sound).
    types: &'a HashMap<SigId, SimpleSigType>,
    /// Full type-annotator map used for interval-based variable delay sizing.
    sig_types: &'a HashMap<SigId, SigType>,
    /// Box derivations for the prepared Signal arena.
    signal_origins: &'a propagate::SignalOrigins,
    /// Number of audio input channels for the module being compiled.
    num_inputs: usize,
    /// Internal DSP computation type (`Float32` or `Float64`).
    ///
    /// Used for arithmetic results, state variables, math call signatures,
    /// waveform table elements, and real constants.  External interface points
    /// (audio buffers, UI zones) always use [`FirType::FaustFloat`] instead.
    real_ty: FirType,
    /// FIR node store being built; owned by this lowerer and returned in the output.
    store: FirStore,
    /// Region-scoped memoization cache for legal DAG sharing.
    cache: region::RegionCache,
    /// FIR statement buckets for each Faust lifecycle section.
    sections: state::ModuleSections,
    /// Compute-region tree: per-loop regions carrying the phased statement
    /// lists of `compute` (see `region.rs` for the design note).
    regions: region::RegionTree,
    /// Clocked-lowering state, present only for programs with clocked
    /// wrappers (see `clocked.rs`).
    clocked: Option<clocked::ClockedState<'a>>,
    /// Temporarily disables ancestor-domain redirection while lowering the
    /// payload of a `Clocked(env, value)` annotation. C++ emits that payload
    /// in the guarded block that consumes it.
    suppress_clocked_redirect: bool,
    /// Per-clock-domain `IOTA`/`DSCounter` field registry.
    domain_counters: DomainCounters,
    /// Control-rate evaluation scheduling (`-ec`). With `External`, the
    /// foreign runtime variable `count` is rejected (no block count exists
    /// in the `control` entry point).
    control_rate_mode: ControlRateMode,
    /// Public processing-API shape (`-os`). With `OneSample`, the foreign
    /// runtime variable `count` is rejected (no block count exists in the
    /// `frame` entry point).
    processing_api: ProcessingApi,
    /// Maps each signal occurrence to its generated state-variable name.
    state_name_by_node: HashMap<(SigId, Option<u32>), String>,
    /// `serializeout` ring and cursor names per `(node, clock_context)`.
    serialize_out_state: HashMap<(SigId, Option<u32>), (String, String)>,
    /// `nffunction` calls already emitted, per `(descriptor, arguments,
    /// clock_context)`, with their output storage.
    nffun_calls: HashMap<(SigId, SigId, Option<u32>), nffunction::NfCallStorage>,
    /// Owned recursion-group state: canonical carriers plus active-group stack.
    ///
    /// Kept separate from `state_name_by_node` so a delay-node `SigId` and a
    /// `(group, index)` pair can coexist safely even when they refer to the
    /// same signal (tf22 pattern).
    recursion: RecursionState,
    /// Guards against duplicate state-update stores within one clock occurrence.
    scheduled_state_updates: HashSet<(SigId, Option<u32>)>,
    /// Delay-line exclusive state: allocated ring buffers, recursion-merge
    /// table, and write-scheduling dedup guard.  See [`DelayManager`].
    delay: DelayManager,
    /// `true` once the shared global circular cursor (`fIOTA`) has been
    /// declared; prevents duplicate declarations across delay and recursion
    /// lowering paths.
    uses_iota: bool,
    /// UI control zones, table registries, and `buildUserInterface` body.
    ui: ui_lowering::UiLoweringState,
    /// Maps input channel index to its generated stack pointer-alias name.
    input_ptr_aliases: HashMap<usize, String>,
    /// Prototype registration state (math helpers and extern symbols used).
    used_protos: arithmetic::UsedPrototypes,
    /// Monotonic counters for all generated variable names.
    name_gen: setup::NameGen,
    /// DSP class name, used as the container prefix of literal waveform table
    /// names (`{i|f}{module_name}Wave{j}`, C++ `declareWaveform`).
    module_name: String,
    /// When set, this lowerer is building a table-generator sub-module: its
    /// single output is stored into the `table` function argument at this
    /// element type instead of into an audio output buffer.
    table_fill_sink: Option<FirType>,
    /// How generated-table content is produced (`--table-init`).
    table_init_mode: crate::signal_fir::TableInitMode,
    /// Signal-level table protection contract (`-ct`). Lowering never
    /// re-clamps; this flag only gates the staging debug assertion in
    /// `tables.rs` (`debug_assert_index_checked`).
    check_table: bool,
    table_init_sample_rate: Option<i32>,
    /// Scheduling policy, carried so a table generator can be scheduled the
    /// same way as the program that owns it.
    scheduling_strategy: crate::schedule::SchedulingStrategy,
    /// Sub-modules produced for this program's generated tables, in allocation
    /// order; becomes the module's `sub_modules` block.
    sub_modules: Vec<FirId>,
    /// Read-only placement analysis results (ref counts, boundary set, konst escapes).
    placement: setup::PlacementInfo,
    /// RAD reverse-time scheduling state.
    rad_reverse: build::RadReverseState,
    /// Grouped BRA (Block Reverse AD) lowering state.
    bra: bra::BraState,
    /// First-lowering order, recorded at the sole cache-insertion site and
    /// exported as the schedule-conformance trace.
    emission_order: Vec<SigId>,
    /// Direct Signal producers recorded during lowering and later propagated
    /// across the assembled FIR graph.
    fir_origins: super::FirOrigins,
    /// Deduplicates the first-lowering trace across sibling regions and loop
    /// slices without widening the lexical memoization scopes.
    emission_seen: HashSet<SigId>,
    /// Selected scalar schedule. Present only on the authoritative scalar
    /// forward path; vector planning schedules its completed loop graph
    /// instead, and reverse AD keeps its fixed epoch driver.
    scalar_schedule: Option<crate::hgraph::Hsched>,
    /// Signals whose first materialization must occur inside a guarded hold
    /// payload even when clock inference assigns them an ancestor domain.
    /// `TempVar` sources are excluded because they are explicit outer reads.
    clocked_payload_signals: HashSet<SigId>,
    /// Signals expanded only inside their owning reverse-AD carrier context.
    fixed_ad_internal_signals: HashSet<SigId>,
    /// Whether the hierarchical-schedule previsit lowers this program's
    /// forward graph. Programs with reverse-time outputs have no previsit and
    /// are lowered on demand only; see `schedule_unreachable_recursion_group`.
    scheduled_previsit: bool,
    /// Samples one BRA forward tape can hold, the reverse sweep's block
    /// horizon (`SignalFirOptions::bra_tape_block_size`, a power of two).
    bra_tape_block_size: usize,
}

/// One extern prototype recovered from a Faust `FFUN(...)` descriptor.
///
/// Source provenance (C++):
/// - `compiler/signals/prim2.cpp` (`ffname`, `ffrestype`, `ffargtype`)
#[derive(Clone, Debug, PartialEq)]
struct ForeignFunProto {
    name: String,
    ret: FirType,
    args: Vec<FirType>,
    /// The header operand, with its delimiters (`"file.h"`, `<file.h>`).
    include: String,
    /// The library operand, as written (`""` when there is none).
    library: String,
}

/// Matches one raw Faust `FFUN(signature, incfile, libfile)` descriptor node.
fn match_ffunction_node(arena: &TreeArena, id: SigId) -> Option<(SigId, SigId, SigId)> {
    let node = arena.node(id)?;
    let NodeKind::Tag(tag_id) = node.kind else {
        return None;
    };
    if arena.tag_name(tag_id)? != "FFUN" {
        return None;
    }
    let [signature, incfile, libfile] = node.children.as_slice() else {
        return None;
    };
    Some((*signature, *incfile, *libfile))
}

// ── Small shared helpers kept at the module root ───────────────────────────

impl<'a> SignalToFirLower<'a> {
    /// Emits one `Int32` FIR constant.
    fn lower_int32_const(&mut self, value: i32) -> FirId {
        let mut b = FirBuilder::new(&mut self.store);
        b.int32(value)
    }

    /// Helper to produce a typed unsupported-node error with readable dumped IR.
    fn unsupported_node<T>(&self, sig: SigId, detail: &str) -> Result<T, SignalFirError> {
        Err(SignalFirError::new(
            SignalFirErrorCode::UnsupportedSignalNode,
            format!("{detail} (expr={})", dump_sig_readable(self.arena, sig)),
        ))
    }
}

#[cfg(test)]
mod reverse_time_classifier_tests {
    use super::classify_reverse_time_outputs;
    use signals::SigBuilder;
    use std::cell::Cell;
    use tlib::TreeArena;

    thread_local! {
        /// Nodes whose verdict `classify_reverse_time_outputs` computed.
        pub(super) static VISITS: Cell<usize> = const { Cell::new(0) };
    }

    /// The outputs of one `ondemand` block share its clocked group, which
    /// holds all its inputs: each node is classified once for all of them,
    /// not once per output (the search per output made
    /// `ondemand(par(i, N, _))` cost N², W7 of the 2026-10-08 plan).
    #[test]
    fn outputs_sharing_a_wide_group_classify_each_node_once() {
        const N: usize = 2_000;
        let mut arena = TreeArena::new();
        let mut b = SigBuilder::new(&mut arena);
        let inputs: Vec<_> = (0..N as i32).map(|i| b.input(i)).collect();
        let group = b.on_demand(&inputs);
        let outputs: Vec<_> = inputs.iter().map(|&x| b.add(group, x)).collect();
        VISITS.set(0);
        let verdicts = classify_reverse_time_outputs(&arena, &outputs);
        assert_eq!(verdicts, vec![false; N]);
        // N outputs, the group, its N inputs and their N indexes: 3N + 1
        // nodes, against some 2N² for a search per output.
        let visits = VISITS.get();
        assert_eq!(visits, 3 * N + 1, "nodes classified");
    }
}
