//! Block Reverse AD (BRA) lowering — backward sweep, adjoint accumulation, tapes.
//!
//! Defines [`BraState`], the sub-state struct that groups all BRA-specific
//! fields previously scattered across `SignalToFirLower`.
//!
//! Implements the `impl SignalToFirLower` methods that lower `ReverseTimeRec`
//! recursion groups and their associated BRA tape stores, backward-sweep
//! loops, adjoint variables, and carry propagation.  The BRA pattern is the
//! Faust-specific realisation of reverse-mode automatic differentiation in a
//! block-processing DSP context.
//!
//! Note: since 2026-05-10 the symbolic RAD sweep in `propagate::reverse_ad`
//! handles feed-forward bodies only; temporal and recursive `rad(...)` bodies
//! reach this module as `SigBlockReverseAD` carriers, so this BRA lowering is
//! the production path for them. The `ReverseTimeRec` LTI fast path is the
//! dormant one.
use crate::signal_fir::FirId;
use crate::signal_fir::FirStore;
use crate::signal_fir::FirType;
use crate::signal_fir::SigId;
use crate::signal_fir::SignalFirError;
use crate::signal_fir::SignalFirErrorCode;
use crate::signal_fir::module::AccessType;
use crate::signal_fir::module::FirBinOp;
use crate::signal_fir::module::FirBuilder;
use crate::signal_fir::module::FirMathOp;
use crate::signal_fir::module::FirRadFormulaBuilder;
use crate::signal_fir::module::HashMap;
use crate::signal_fir::module::HashSet;
use crate::signal_fir::module::RadBinOpRule;
use crate::signal_fir::module::SigMatch;
use crate::signal_fir::module::SignalToFirLower;
use crate::signal_fir::module::TreeId;
use crate::signal_fir::module::collect_bra_postorder_closed;
use crate::signal_fir::module::collect_delay_amounts;
use crate::signal_fir::module::collect_select2_conditions;
use crate::signal_fir::module::collect_tape_needed_values;
use crate::signal_fir::module::delay_size_for_amount;
use crate::signal_fir::module::dump_sig_readable;
use crate::signal_fir::module::is_trivially_reverse_evaluable;
use crate::signal_fir::module::list_to_vec;
use crate::signal_fir::module::match_sig;
use crate::signal_fir::module::match_sym_rec;
use crate::signal_fir::module::match_sym_ref;
use crate::signal_fir::module::rad_binary_math_rule;
use crate::signal_fir::module::rad_binop_contributions;
use crate::signal_fir::module::rad_binop_rule;
use crate::signal_fir::module::rad_routes_by_branch;
use crate::signal_fir::module::rad_strong_zero;
use crate::signal_fir::module::rad_unary_math_rule;
use crate::signal_fir::module::tree_to_int;

/// Grouped state for Block Reverse AD lowering.
#[derive(Default)]
pub(super) struct BraState {
    /// Guards against re-emitting the backward sweep for a `SigBlockReverseAD`
    /// group that has already been scheduled.  Keyed by the group `SigId`.
    pub(super) scheduled: HashSet<SigId>,
    /// Per-seed gradient `FirId` cache for emitted `SigBlockReverseAD` sweeps.
    ///
    /// Key: `(group_sig, seed_index)` where `seed_index` is the position of
    /// the seed in the carrier's seed list.  Populated by
    /// `ensure_bra_backward_sweep` and consumed by `lower_block_reverse_ad_proj`.
    pub(super) grad_cache: HashMap<(SigId, usize), FirId>,
    /// Carry variable names for `Delay1` nodes encountered inside a
    /// `SigBlockReverseAD` backward sweep.  Keyed by `(group, Delay1 node)`:
    /// an adjoint belongs to its sweep, and two carriers can read one delay
    /// (hash-consing shares it), each under its own objective.
    ///
    /// Each carry variable persists in the DSP struct and is zeroed by
    /// `emit_bra_compute_resets` before every reverse sample loop so that
    /// no adjoint state leaks across host `compute()` calls.
    pub(super) delay1_carry_vars: HashMap<(SigId, SigId), String>,
    /// Carry array variable names and sizes for `Delay(c, x)` nodes (c > 1)
    /// encountered inside a `SigBlockReverseAD` backward sweep.
    ///
    /// Key: `(group, Delay node)`, as for `delay1_carry_vars`.  Value:
    /// `(name, c)` where `name` is the struct-field name of the
    /// `Array(real_ty, c)` circular carry buffer.
    ///
    /// The carry implements the anti-causal adjoint: at reverse step n,
    /// `carry[n % c]` holds `adj[y][n + c]` from the previous c-th reverse
    /// step, contributing `adj[x][n] += carry[n % c]`.  The buffer is zeroed
    /// by `emit_bra_compute_resets` before each reverse sample loop.
    pub(super) delay_array_carry_vars: HashMap<(SigId, SigId), (String, usize)>,
    /// Tape array variable names for signals recorded during the forward loop.
    ///
    /// Key: signal `SigId` whose forward value must be replayed in the reverse
    /// loop.  Value: the struct-field name of the `Array(real_ty,
    /// bra_tape_block_size)` used to store/load it.
    ///
    /// Populated by `ensure_bra_tape_stores` and consumed by
    /// `load_bra_fwd_value`.  Acts as a per-signal idempotency guard: a
    /// signal is never taped twice even when `ensure_bra_tape_stores` is
    /// called once per primal body slot.
    pub(super) tape_store_var: HashMap<SigId, (String, FirType)>,
    /// The tape of each lowered forward value, so that two signals lowering
    /// to the same FIR value (a recursion slot read inside its body through
    /// `SYMREF` and outside it through `SYMREC`) share one tape.
    pub(super) tape_by_value: HashMap<FirId, (String, FirType)>,
    /// Carriers whose primal bodies were lowered (and taped) by the forward
    /// slice on behalf of gradient-only public projections. Keyed by the
    /// group `SigId`; see `ensure_bra_forward_pass`.
    pub(super) forward_scheduled: HashSet<SigId>,
}

/// The decoded lists of a `SigBlockReverseAD` carrier:
/// `(primal_count, body_sigs, seed_sigs, cotangent_sigs)`.
pub(super) type BraCarrierLists = (usize, Vec<SigId>, Vec<SigId>, Vec<SigId>);

impl<'a> SignalToFirLower<'a> {
    /// Emits `compute()`-preamble resets for `ReverseTimeRec` (LTI adjoint)
    /// recursion carriers.
    ///
    /// Dormant under the 2026-05-10 RAD dispatcher change; kept compilable for
    /// a future LTI fast-path revival.
    ///
    /// `ReverseTimeRec` has block-local adjoint semantics: the state one frame
    /// past `count - 1` is terminal-zero for every `compute()` call. Ordinary
    /// SYMREC primal carriers are only cleared by `instanceClear()` (they are
    /// persistent DSP state); only the LTI adjoint carriers belonging to
    /// `ReverseTimeRec` groups must be zeroed per-block.
    ///
    /// The distinction is made via `recursion.reverse_time_rec_group_ids`,
    /// which is populated by `allocate_group_arrays` when it sees a
    /// `SigMatch::ReverseTimeRec` group.  SYMREC carriers for BRA primal
    /// bodies are NOT in that set and are therefore skipped here.
    pub(super) fn emit_reverse_time_rec_compute_resets(&mut self) {
        let reverse_ids = self.recursion.reverse_time_rec_group_ids.clone();
        let mut carriers: Vec<_> = self
            .recursion
            .rec_array_by_group_index
            .iter()
            .filter(|&(&(group_id, _, _), _)| reverse_ids.contains(&group_id))
            .map(|(_, info)| info.clone())
            .collect();
        carriers.sort_by(|a, b| a.name.cmp(&b.name));
        carriers.dedup_by(|a, b| a.name == b.name);

        for info in carriers {
            let init = match info.typ {
                FirType::Int32 => self.lower_int32_const(0),
                FirType::Float32 | FirType::Float64 | FirType::FaustFloat => self.float_const(0.0),
                _ => continue,
            };
            if info.size == 1 {
                let mut b = FirBuilder::new(&mut self.store);
                let store = b.store_var(info.name, AccessType::Struct, init);
                self.sections.push_compute_preamble(store);
            } else {
                let loop_var = self.fresh_loop_var("lRevRec");
                let upper = {
                    let mut b = FirBuilder::new(&mut self.store);
                    b.int32(i32::try_from(info.size).unwrap_or(i32::MAX))
                };
                let body = {
                    let index = {
                        let mut b = FirBuilder::new(&mut self.store);
                        b.load_var(loop_var.clone(), AccessType::Loop, FirType::Int32)
                    };
                    let store = {
                        let mut b = FirBuilder::new(&mut self.store);
                        b.store_table(info.name, AccessType::Struct, index, init)
                    };
                    let mut b = FirBuilder::new(&mut self.store);
                    b.block(&[store])
                };
                let mut b = FirBuilder::new(&mut self.store);
                let reset_loop = b.simple_for_loop(loop_var, upper, body, false);
                self.sections.push_compute_preamble(reset_loop);
            }
        }
    }

    // ── BlockReverseAD (Phase B3) ─────────────────────────────────────────

    /// Emits `compute()`-preamble resets for `SigBlockReverseAD` adjoint carry
    /// variables.
    ///
    /// Each carry variable stores the anti-causal adjoint contribution for a
    /// `Delay1` node inside the BRA body across reverse-loop samples.  Like
    /// `ReverseTimeRec` adjoint carriers, these must be zeroed before each
    /// reverse sample loop so no adjoint state leaks across host `compute()`
    /// calls.
    pub(super) fn emit_bra_compute_resets(&mut self) {
        // Scalar Delay1 / Prefix carry resets.
        let mut names: Vec<String> = self.bra.delay1_carry_vars.values().cloned().collect();
        names.sort();
        for name in names {
            let zero = self.float_const(0.0);
            let mut b = FirBuilder::new(&mut self.store);
            let store = b.store_var(name, AccessType::Struct, zero);
            self.sections.push_compute_preamble(store);
        }
        // Array Delay(c) carry resets: zero c elements via a small for-loop.
        let mut array_entries: Vec<(String, usize)> =
            self.bra.delay_array_carry_vars.values().cloned().collect();
        array_entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, c) in array_entries {
            let zero = self.float_const(0.0);
            let loop_var = self.fresh_loop_var("lBraDlyRst");
            let upper = {
                let mut b = FirBuilder::new(&mut self.store);
                b.int32(i32::try_from(c).unwrap_or(i32::MAX))
            };
            let body = {
                let idx = {
                    let mut b = FirBuilder::new(&mut self.store);
                    b.load_var(loop_var.clone(), AccessType::Loop, FirType::Int32)
                };
                let store = {
                    let mut b = FirBuilder::new(&mut self.store);
                    b.store_table(name, AccessType::Struct, idx, zero)
                };
                let mut b = FirBuilder::new(&mut self.store);
                b.block(&[store])
            };
            let mut b = FirBuilder::new(&mut self.store);
            let reset_loop = b.simple_for_loop(loop_var, upper, body, false);
            self.sections.push_compute_preamble(reset_loop);
        }
    }

    /// Decodes the lists of a `SigBlockReverseAD` carrier.
    pub(super) fn decode_bra_carrier(
        &self,
        group: SigId,
    ) -> Result<BraCarrierLists, SignalFirError> {
        let SigMatch::BlockReverseAD {
            body,
            primal_count,
            seeds,
            cotangents,
            policy: _,
        } = match_sig(self.arena, group)
        else {
            return Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                "expected a BlockReverseAD carrier".to_string(),
            ));
        };
        let pc = usize::try_from(primal_count).map_err(|_| {
            SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                "negative primal_count in BlockReverseAD".to_string(),
            )
        })?;
        let list = |list: SigId, what: &str| {
            list_to_vec(self.arena, list).ok_or_else(|| {
                SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    format!("malformed {what} list in BlockReverseAD"),
                )
            })
        };
        Ok((
            pc,
            list(body, "body")?,
            list(seeds, "seed")?,
            list(cotangents, "cotangent")?,
        ))
    }

    /// Runs the primal of `group` forward over the block and plans its tapes,
    /// on behalf of a carrier whose public projections are all gradients.
    ///
    /// `rad(loss, p) : !, _` keeps the gradient and drops the primal, so no
    /// primal projection is ever lowered: without this pass the program had
    /// no forward loop at all (or a forward loop without the carrier's
    /// primal), and the reverse sweep read a recursion it cannot recompute
    /// backwards. Called from the forward slice, at the top level, so every
    /// body is lowered in its own recursion context. Idempotent per group;
    /// the per-signal guards of `lower_signal` and `ensure_bra_tape_stores`
    /// make it harmless for a carrier whose primal is also a public output.
    pub(super) fn ensure_bra_forward_pass(&mut self, group: SigId) -> Result<(), SignalFirError> {
        if !self.bra.forward_scheduled.insert(group) {
            return Ok(());
        }
        let (_pc, body_sigs, seed_sigs, cotangent_sigs) = self.decode_bra_carrier(group)?;
        for &body in &body_sigs {
            let _ = self.lower_signal(body)?;
            self.ensure_bra_tape_stores(group, &[body], &seed_sigs, &cotangent_sigs)?;
        }
        Ok(())
    }

    /// Lowers a `Proj(index, BlockReverseAD)` node.
    ///
    /// - Slots `0 .. primal_count - 1` are **primal** outputs: the body
    ///   expression at that index is lowered directly in the forward sample
    ///   loop.
    /// - Slots `primal_count .. primal_count + seeds.len() - 1` are
    ///   **gradient** outputs: `ensure_bra_backward_sweep` is called once to
    ///   emit the TBPTT(BS, BS) adjoint sweep in the **current** sample-loop
    ///   slice, and the per-seed adjoint `FirId` is returned from the cache.
    ///
    /// “Current” is deliberate.  For a public gradient output the current slice
    /// is the reverse loop built by `build_module`.  For an internal gradient
    /// used by a forward recursive update, the current slice is the forward
    /// loop body currently being lowered.  The sweep code itself is the same;
    /// only its placement differs.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn lower_block_reverse_ad_proj(
        &mut self,
        _node: SigId,
        group: SigId,
        index: usize,
        primal_count: usize,
        body_sigs: &[SigId],
        seed_sigs: &[SigId],
        cotangent_sigs: &[SigId],
    ) -> Result<FirId, SignalFirError> {
        if index < primal_count {
            // Primal projection: lower the body signal and schedule tape stores
            // for signals reachable from THIS body only (Phase B4).
            //
            // Each body is lowered in its own SYMREC recursion context, so
            // `lower_signal` for body[index] works correctly under that body's
            // recursion variable.  Passing only `body_sigs[index]` ensures that
            // `ensure_bra_tape_stores` never tries to lower signals from a
            // different SYMREC group whose recursion variable is not yet on the
            // stack.  A per-signal guard inside the function prevents duplicate
            // tape declarations when bodies share sub-expressions.
            let val = self.lower_signal(body_sigs[index])?;
            self.ensure_bra_tape_stores(group, &[body_sigs[index]], seed_sigs, cotangent_sigs)?;
            return Ok(val);
        }
        let seed_index = index - primal_count;
        self.ensure_bra_backward_sweep(group, body_sigs, seed_sigs, cotangent_sigs)?;
        self.bra
            .grad_cache
            .get(&(group, seed_index))
            .copied()
            .ok_or_else(|| {
                SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    format!(
                        "BRA backward sweep did not produce gradient for seed index {seed_index}"
                    ),
                )
            })
    }

    /// True while the sweep is emitted in the forward sample loop: the
    /// gradient is consumed by a forward-time expression (an in-graph
    /// adaptation loop), so the sweep runs at the sample that consumes it
    /// and its horizon is that single sample -- the past state of the body is
    /// held fixed. A carry would flow *forward* in time there (the adjoint
    /// recurrence would read at `n` what was stored at `n-1`), which is
    /// neither the block-local gradient nor a causal derivative. Only the
    /// reverse loop, iterating backwards over the block, can read "the
    /// previous step" as the adjoint of the next sample.
    fn bra_sweep_is_causal(&self) -> bool {
        !self.rad_reverse.lowering_reverse_loop
    }

    /// Ensures the TBPTT(BS, BS) backward adjoint sweep for `group` has been
    /// emitted into the current sample-loop phase.
    ///
    /// The phase may be the explicit reverse loop for public RAD gradient
    /// outputs, where `i0` runs backwards over the block and carries link the
    /// samples, or the forward loop when the gradient projection is an internal
    /// operand of a causal expression, where the horizon is the current sample
    /// and no carry is declared (`bra_sweep_is_causal`).
    ///
    /// The sweep is emitted **at most once** per group per loop slice; the
    /// `bra.scheduled` guard prevents re-emission when multiple gradient
    /// projection slots for the same carrier are lowered.
    ///
    /// # Algorithm
    ///
    /// 1. Build a unified postorder over all body roots (shared `visited` set
    ///    handles DAG-shared sub-expressions).
    /// 2. Lower each cotangent signal into a FIR value (constant `1.0` in the
    ///    all-ones B1 convention).
    ///    3a. Pre-seed recursive feedback carries (Phase B6).  For each
    ///    `Delay1(Proj(slot, SYMREF(var)))` node in the postorder, load the
    ///    corresponding carry struct field (written by the previous reverse step)
    ///    and accumulate it into `adj[body_sigs[slot]]`.  This ensures the total
    ///    TBPTT adjoint `cotangent[n] + carry_from_step_n+1` is available when
    ///    the `Proj(slot, SYMREC)` node is processed first in the reverse
    ///    postorder.
    ///    3b. Seed the adjoint map: `adj[body_sigs[k]] += cotangent_firs[k]`.
    /// 4. Walk the postorder in reverse, calling `propagate_bra_adj` for each
    ///    node to distribute its accumulated adjoint to its children.
    /// 5. Store per-seed gradient `FirId`s into `bra.grad_cache`.
    pub(super) fn ensure_bra_backward_sweep(
        &mut self,
        group: SigId,
        body_sigs: &[SigId],
        seed_sigs: &[SigId],
        cotangent_sigs: &[SigId],
    ) -> Result<(), SignalFirError> {
        if !self.bra.scheduled.insert(group) {
            return Ok(());
        }

        // 1. Collect unified postorder. Seeds are leaves: the walk records them
        //    (their adjoint is the gradient) and does not descend into them.
        //    The order is closed over the recursion slots read only through
        //    a feedback tap; `uncovered_bodies` names the body each such
        //    `(var, slot)` feeds.
        let stops: HashSet<SigId> = seed_sigs.iter().copied().collect();
        let (postorder, uncovered_bodies) =
            collect_bra_postorder_closed(self.arena, body_sigs, &stops);

        // 2. Lower cotangent signals.
        let mut cot_firs = Vec::with_capacity(cotangent_sigs.len());
        for &c in cotangent_sigs {
            cot_firs.push(self.lower_signal(c)?);
        }

        // 3. Seed the adjoint map.
        let mut adj: std::collections::HashMap<SigId, FirId> = std::collections::HashMap::new();

        // 3a. Pre-seed recursive feedback carries.
        //
        // In TBPTT the total adjoint of a recursive output `y[slot][n]` is:
        //
        //   adj[y[slot][n]] = cotangent[slot][n] + carry_from_step_n+1
        //
        // The carry from step n+1 encodes `adj[y[slot][n+1]] · ∂y[n+1]/∂y[n]`
        // and is stored in a struct field written during the previous reverse-loop
        // iteration.  We load it here — before the reverse-postorder walk — and
        // accumulate it into the matching `body_sig` so that when the Proj-SYMREC
        // node is processed first in the reverse postorder its `y_bar` already
        // includes the feedback contribution.
        //
        // `Delay1(Proj(slot, SYMREF(var)))` is the structural signal that
        // introduces the one-sample feedback delay; its carry variable represents
        // the anti-causal adjoint flowing from step n+1 back to step n.
        //
        // For circuits with multiple independent SYMREC groups (e.g., two
        // separate recursive poles), each group has its own SYMREF variable and
        // its own SYMREC variable.  We must match `SYMREF(var)` against the
        // corresponding `Proj(slot, SYMREC(var, ...))` in `body_sigs` by
        // comparing the symbolic recursion variable — NOT by using `slot` as a
        // flat index into `body_sigs` (which would be wrong when multiple groups
        // all have slot=0).
        //
        // Build: (SYMREC var TreeId, proj slot) → the `Proj(slot, SYMREC)` node
        // of the postorder. The recursive output is rarely a carrier root
        // itself: a loss is `(y - target)^2`, `select2(t, y*y, ...)`, and so
        // on, with `y` an interior node. The carry has to land on that node
        // wherever it sits, or the adjoint chain through time is cut and each
        // sample only keeps its direct term. Only real-valued projections
        // carry an adjoint: an integer recursion in the body (an LCG noise
        // source, a counter) has no temporal derivative, and a real carry
        // added to it would type-clash with its integer body.
        //
        // In the forward sample loop (`bra_sweep_is_causal`) there is no
        // carry at all: the horizon is the current sample.
        let real_ty = self.real_ty.clone();
        let causal = self.bra_sweep_is_causal();
        let mut var_slot_to_body_sig: HashMap<(TreeId, usize), SigId> = HashMap::new();
        for &sig in &postorder {
            if !causal
                && let SigMatch::Proj(bslot, bgroup) = match_sig(self.arena, sig)
                && let Some((bvar, _)) = match_sym_rec(self.arena, bgroup)
                && self.signal_fir_type(sig)? == real_ty
            {
                let bslot_usize = usize::try_from(bslot).unwrap_or(usize::MAX);
                var_slot_to_body_sig.insert((bvar, bslot_usize), sig);
            }
        }

        // A feedback tap is `Delay1(Proj(slot, SYMREF))` or, for `y@c` with
        // `c >= 1` (`fi.tf2`, `x@2`), `Delay(c, Proj(slot, SYMREF))`: the
        // scalar carry of the first, the `c`-slot circular carry of the
        // second, both written by the reverse step that consumed the tap.
        for &sig in &postorder {
            if causal {
                break;
            }
            let (tap, amount) = match match_sig(self.arena, sig) {
                SigMatch::Delay1(x) => (x, None),
                SigMatch::Delay(x, amount) => (x, Some(amount)),
                _ => continue,
            };
            let SigMatch::Proj(slot, inner_group) = match_sig(self.arena, tap) else {
                continue;
            };
            let Some(ref_var) = match_sym_ref(self.arena, inner_group) else {
                continue;
            };
            let slot_usize = usize::try_from(slot).unwrap_or(usize::MAX);
            // Look up the body_sig whose SYMREC var matches this SYMREF var:
            // the `Proj(slot, SYMREC)` node when the carrier reads the slot
            // outside the recursion, else the slot's body itself, which only
            // this tap reads (a coefficient routed through the `~` block as
            // a wire); it received no cotangent and forwards the carry as the
            // projection would.
            let target = match var_slot_to_body_sig.get(&(ref_var, slot_usize)) {
                Some(&proj_symrec) => proj_symrec,
                None => match uncovered_bodies.get(&(ref_var, slot_usize)) {
                    Some(&body) if self.signal_fir_type(body)? == real_ty => body,
                    _ => continue,
                },
            };
            let carry_load = match amount {
                None => {
                    let carry_name = self.ensure_bra_delay1_carry(sig, group)?;
                    let rt = self.real_ty();
                    let mut b = FirBuilder::new(&mut self.store);
                    b.load_var(carry_name, AccessType::Struct, rt)
                }
                Some(amount) => {
                    // The carry of a tap read directly on the recursion output
                    // is loaded here, before the walk; a scattered (variable)
                    // amount has no fixed slot to load from at this point.
                    let Some(c_raw) = tree_to_int(self.arena, amount) else {
                        return Err(SignalFirError::new(
                            SignalFirErrorCode::UnsupportedSignalNode,
                            format!(
                                "BlockReverseAD: a delay read directly on a recursion output \
                                 must have a literal amount; delay the recursion's input or \
                                 an expression of its output instead (expr={})",
                                dump_sig_readable(self.arena, sig)
                            ),
                        ));
                    };
                    let c = usize::try_from(c_raw).unwrap_or(0);
                    if c == 0 {
                        continue;
                    }
                    let carry_name = self.ensure_bra_delay_array_carry(sig, group, c)?;
                    self.load_bra_delay_array_carry(&carry_name, c)
                }
            };
            let carry_load = self.snapshot_bra_carry(carry_load);
            let real_ty = self.real_ty.clone();
            Self::add_to_adjoint(&mut self.store, &mut adj, target, carry_load, real_ty);
        }

        // 3b. Seed cotangent contributions.
        for (k, &body_sig) in body_sigs.iter().enumerate() {
            let cot = cot_firs[k];
            Self::add_to_adjoint(
                &mut self.store,
                &mut adj,
                body_sig,
                cot,
                self.real_ty.clone(),
            );
        }

        // 4. Backward propagation in reverse postorder. A seed's adjoint is
        //    the gradient itself; nothing flows below it.
        self.propagate_bra_postorder(&postorder, &stops, &mut adj, group)?;

        // 5. Cache gradient FirIds.
        for (j, &seed) in seed_sigs.iter().enumerate() {
            let grad = adj
                .get(&seed)
                .copied()
                .unwrap_or_else(|| self.float_const(0.0));
            self.bra.grad_cache.insert((group, j), grad);
        }

        Ok(())
    }

    /// Step 4 of [`Self::ensure_bra_backward_sweep`]: walks `postorder` in
    /// reverse and propagates each node's adjoint to its children, stopping
    /// at the seeds (`stops`), whose adjoint is the gradient.
    fn propagate_bra_postorder(
        &mut self,
        postorder: &[SigId],
        stops: &HashSet<SigId>,
        adj: &mut std::collections::HashMap<SigId, FirId>,
        group: SigId,
    ) -> Result<(), SignalFirError> {
        let real_ty = self.real_ty.clone();
        // Strong zero below branch choices, as in the symbolic sweep
        // (`reverse_ad.rs`): the operands of a `select2`, `min` or `max`,
        // and every node below a gated node, are gated, and the terms a
        // gated node contributes are `rad_strong_zero(y_bar, term)`, so
        // that the branch not taken at this sample, whose adjoint is 0,
        // contributes 0 even where its partials are non-finite. The
        // reverse postorder visits the parents of a node first, so its
        // gated status is final when it is visited.
        let mut gated: HashSet<SigId> = HashSet::new();
        for &sig in postorder.iter().rev() {
            if stops.contains(&sig) {
                continue;
            }
            let y_bar = match adj.get(&sig).copied() {
                Some(fir) => fir,
                None => continue,
            };
            let is_gated = gated.contains(&sig);
            if !is_gated && !rad_routes_by_branch(&match_sig(self.arena, sig)) {
                self.propagate_bra_adj(sig, y_bar, adj, group)?;
                continue;
            }
            let mut local: HashMap<SigId, FirId> = HashMap::new();
            self.propagate_bra_adj(sig, y_bar, &mut local, group)?;
            // Sorted, so that the emitted sums do not depend on hash order.
            let mut terms: Vec<(SigId, FirId)> = local.into_iter().collect();
            terms.sort_unstable_by_key(|&(target, _)| target);
            for (target, term) in terms {
                let term = if is_gated && term != y_bar {
                    let mut b = FirRadFormulaBuilder::new(self, real_ty.clone());
                    rad_strong_zero(&mut b, y_bar, term)
                } else {
                    term
                };
                gated.insert(target);
                Self::add_to_adjoint(&mut self.store, adj, target, term, real_ty.clone());
            }
        }
        Ok(())
    }

    /// Propagates the adjoint `y_bar` of `sig` to the signal's children,
    /// updating `adj` according to the chain rule for each supported node kind.
    ///
    /// **Delay1** is anti-causal: rather than contributing directly to `adj[x]`,
    /// it reads the carry variable (written by the *next* reverse-loop step)
    /// as `adj[x]` and schedules a carry write to `post_output` for the
    /// *previous* reverse-loop step.  This matches the TBPTT(BS, BS) reference
    /// executor in `crates/compiler/tests/block_reverse_ad.rs`.
    ///
    /// **Phase B4 tape**: for `Mul`, `Div`, and unary math nodes whose operand
    /// value must be replayed from the forward pass, this method uses
    /// [`Self::load_bra_fwd_value`] instead of `lower_signal`.  When a tape
    /// array was declared by `ensure_bra_tape_stores` for that signal, the
    /// tape load is emitted; otherwise `lower_signal` is called (safe for
    /// trivially reverse-evaluable signals).
    ///
    /// Unsupported node kinds return a `SignalFirError::UnsupportedSignalNode`.
    /// Adjoint of the unary foreign functions the symbolic sweep knows
    /// (`tanh`, `sinh`, `cosh`, `atanh`, `asinh`, `acosh`, in any precision
    /// variant), with its formulas: `tanh' = 1 - tanh^2` and
    /// `sinh' = sqrt(1 + sinh^2)` from the node's own forward value,
    /// `cosh' = (e^x - e^-x) / 2`, `atanh' = 1 / (1 - x^2)`,
    /// `asinh' = 1 / sqrt(1 + x^2)`, `acosh' = 1 / sqrt(x^2 - 1)` from the
    /// argument's. Any other foreign function is rejected, as by the
    /// symbolic sweep.
    fn propagate_bra_ffun_adj(
        &mut self,
        sig: SigId,
        ff: SigId,
        largs: SigId,
        y_bar: FirId,
        adj: &mut std::collections::HashMap<SigId, FirId>,
    ) -> Result<(), SignalFirError> {
        let proto = self.decode_foreign_fun_proto(ff)?;
        let args = list_to_vec(self.arena, largs).unwrap_or_default();
        let family = match proto.name.as_str() {
            "tanhf" | "tanh" | "tanhl" => Some("tanh"),
            "sinhf" | "sinh" | "sinhl" => Some("sinh"),
            "coshf" | "cosh" | "coshl" => Some("cosh"),
            "atanhf" | "atanh" | "atanhl" => Some("atanh"),
            "asinhf" | "asinh" | "asinhl" => Some("asinh"),
            "acoshf" | "acosh" | "acoshl" => Some("acosh"),
            _ => None,
        };
        let (Some(family), [arg]) = (family, args.as_slice()) else {
            return Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "foreign function `{}` not supported in BlockReverseAD backward pass (B6)",
                    proto.name
                ),
            ));
        };
        let arg = *arg;
        let real_ty = self.real_ty.clone();
        let one = self.float_const(1.0);
        let contrib = match family {
            "tanh" => {
                let y = self.load_bra_fwd_value(sig)?;
                let mut b = FirBuilder::new(&mut self.store);
                let sq = b.binop(FirBinOp::Mul, y, y, real_ty.clone());
                let sech_sq = b.binop(FirBinOp::Sub, one, sq, real_ty.clone());
                b.binop(FirBinOp::Mul, y_bar, sech_sq, real_ty.clone())
            }
            "sinh" => {
                let y = self.load_bra_fwd_value(sig)?;
                let mut b = FirBuilder::new(&mut self.store);
                let sq = b.binop(FirBinOp::Mul, y, y, real_ty.clone());
                let one_plus = b.binop(FirBinOp::Add, one, sq, real_ty.clone());
                let cosh_x = b.math_call(FirMathOp::Sqrt, &[one_plus], real_ty.clone());
                b.binop(FirBinOp::Mul, y_bar, cosh_x, real_ty.clone())
            }
            "cosh" => {
                let x = self.load_bra_fwd_value(arg)?;
                let zero = self.float_const(0.0);
                let half = self.float_const(0.5);
                let mut b = FirBuilder::new(&mut self.store);
                let exp_x = b.math_call(FirMathOp::Exp, &[x], real_ty.clone());
                let neg_x = b.binop(FirBinOp::Sub, zero, x, real_ty.clone());
                let exp_neg_x = b.math_call(FirMathOp::Exp, &[neg_x], real_ty.clone());
                let diff = b.binop(FirBinOp::Sub, exp_x, exp_neg_x, real_ty.clone());
                let sinh_x = b.binop(FirBinOp::Mul, half, diff, real_ty.clone());
                b.binop(FirBinOp::Mul, y_bar, sinh_x, real_ty.clone())
            }
            "atanh" => {
                let x = self.load_bra_fwd_value(arg)?;
                let mut b = FirBuilder::new(&mut self.store);
                let sq = b.binop(FirBinOp::Mul, x, x, real_ty.clone());
                let denom = b.binop(FirBinOp::Sub, one, sq, real_ty.clone());
                b.binop(FirBinOp::Div, y_bar, denom, real_ty.clone())
            }
            "asinh" => {
                let x = self.load_bra_fwd_value(arg)?;
                let mut b = FirBuilder::new(&mut self.store);
                let sq = b.binop(FirBinOp::Mul, x, x, real_ty.clone());
                let sum = b.binop(FirBinOp::Add, one, sq, real_ty.clone());
                let denom = b.math_call(FirMathOp::Sqrt, &[sum], real_ty.clone());
                b.binop(FirBinOp::Div, y_bar, denom, real_ty.clone())
            }
            _ => {
                // acosh
                let x = self.load_bra_fwd_value(arg)?;
                let mut b = FirBuilder::new(&mut self.store);
                let sq = b.binop(FirBinOp::Mul, x, x, real_ty.clone());
                let diff = b.binop(FirBinOp::Sub, sq, one, real_ty.clone());
                let denom = b.math_call(FirMathOp::Sqrt, &[diff], real_ty.clone());
                b.binop(FirBinOp::Div, y_bar, denom, real_ty.clone())
            }
        };
        Self::add_to_adjoint(&mut self.store, adj, arg, contrib, real_ty);
        Ok(())
    }

    /// `Delay1` adjoint: `adj[x][n-1] += adj[y][n]` through a struct carry
    /// (store now, load next reverse step); the recursive-feedback form's
    /// load was already accumulated by the backward-sweep pre-scan.
    fn propagate_bra_delay1_adj(
        &mut self,
        sig: SigId,
        x: SigId,
        y_bar: FirId,
        adj: &mut std::collections::HashMap<SigId, FirId>,
        group: SigId,
    ) -> Result<(), SignalFirError> {
        let real_ty = self.real_ty.clone();
        if self.bra_sweep_is_causal() {
            // One-sample horizon: `x[n-1]` belongs to the previous sample,
            // outside it. Nothing to propagate, no carry.
            let _ = (sig, x, y_bar, adj, group);
            return Ok(());
        }

        // y[n] = x[n-1].  Adjoint: adj[x][n-1] += adj[y][n].
        //
        // In the reverse sample loop at step n:
        //   carry_load  = struct field written at step n+1  → adj[x] contribution
        //   carry_store = y_bar → struct field for step n-1 to read
        //
        // Ordering: `immediate` runs before `post_output` within one
        // iteration, so the load always reads the value stored at n+1.
        //
        // Special case — `Delay1(Proj(slot, SYMREF(var)))`:
        //   This is the one-sample feedback in a recursive body.  The carry
        //   load was already emitted during the pre-scan in
        //   `ensure_bra_backward_sweep` (step 3a) and accumulated into
        //   `adj[body_sigs[slot]]` so that the total TBPTT adjoint
        //   `cotangent[n] + carry_from_n+1` is set before the Proj-SYMREC
        //   node is processed in the reverse postorder.  Here we only need
        //   to store the new carry for step n-1.
        let is_recursive_feedback =
            if let SigMatch::Proj(_slot, inner_group) = match_sig(self.arena, x) {
                match_sym_ref(self.arena, inner_group).is_some()
            } else {
                false
            };
        let carry_name = self.ensure_bra_delay1_carry(sig, group)?;
        let carry_store = {
            let mut b = FirBuilder::new(&mut self.store);
            b.store_var(carry_name.clone(), AccessType::Struct, y_bar)
        };
        self.regions
            .current_phases_mut()
            .post_output
            .push(carry_store);
        if !is_recursive_feedback {
            let carry_load = {
                let rt = self.real_ty();
                let mut b = FirBuilder::new(&mut self.store);
                b.load_var(carry_name, AccessType::Struct, rt)
            };
            let carry_load = self.snapshot_bra_carry(carry_load);
            Self::add_to_adjoint(&mut self.store, adj, x, carry_load, real_ty);
        }

        Ok(())
    }

    /// `Delay(c, x)` adjoint: `adj[x][n] += adj[y][n+c]` through a circular
    /// `c`-slot carry array indexed by `i0 % c`; zero delay is the identity.
    /// An amount that is not a literal goes through
    /// [`Self::propagate_bra_variable_delay_adj`].
    fn propagate_bra_delay_adj(
        &mut self,
        sig: SigId,
        sig_inner: SigId,
        amount: SigId,
        y_bar: FirId,
        adj: &mut std::collections::HashMap<SigId, FirId>,
        group: SigId,
    ) -> Result<(), SignalFirError> {
        let real_ty = self.real_ty.clone();

        // Forward: y[n] = x[n-c].  Backward: adj[x][n] += adj[y][n+c].
        //
        // At reverse step n:
        //   carry[n % c] holds adj[y][n+c] written c steps ago.
        //   We load it → adj[sig_inner] += carry[n%c].
        //   We store y_bar to carry[n%c] for step n-c to read.
        let Some(c_raw) = tree_to_int(self.arena, amount) else {
            return self
                .propagate_bra_variable_delay_adj(sig, sig_inner, amount, y_bar, adj, group);
        };
        let c = usize::try_from(c_raw).unwrap_or(0);
        if c == 0 {
            // Zero delay: y = x.
            Self::add_to_adjoint(&mut self.store, adj, sig_inner, y_bar, real_ty);
        } else if !self.bra_sweep_is_causal() {
            // (In the forward sample loop the horizon is the current sample:
            // `x[n-c]` is outside it, nothing to propagate, no carry.)
            //
            // A feedback tap, `Delay(c, Proj(slot, SYMREF))`, had its carry
            // loaded by the backward-sweep pre-scan into the recursion's
            // `Proj(SYMREC)` before the walk; here it is only stored.
            let is_recursive_feedback = matches!(
                match_sig(self.arena, sig_inner),
                SigMatch::Proj(_, inner_group) if match_sym_ref(self.arena, inner_group).is_some()
            );
            let carry_name = self.ensure_bra_delay_array_carry(sig, group, c)?;
            let slot = self.bra_delay_array_slot(c);
            let carry_store = {
                let mut b = FirBuilder::new(&mut self.store);
                b.store_table(carry_name.clone(), AccessType::Struct, slot, y_bar)
            };
            self.regions
                .current_phases_mut()
                .post_output
                .push(carry_store);
            if !is_recursive_feedback {
                let rt = self.real_ty();
                let carry_load = {
                    let mut b = FirBuilder::new(&mut self.store);
                    b.load_table(carry_name, AccessType::Struct, slot, rt)
                };
                let carry_load = self.snapshot_bra_carry(carry_load);
                Self::add_to_adjoint(&mut self.store, adj, sig_inner, carry_load, real_ty);
            }
        }

        Ok(())
    }

    /// `Delay(d, x)` adjoint for an amount that is not a literal: a
    /// slider-driven integer, constant over the block, or a signal that
    /// varies within it. `y[n] = x[n - d[n]]`, so `adj[x][n - d[n]] +=
    /// adj[y][n]`: a scatter, where the literal case is a fixed shift.
    ///
    /// At reverse step `n`, `y_bar = adj[y][n]` is accumulated into slot
    /// `(n - d[n]) % S` of an `S = D + 1` slot buffer, `D` the bound of the
    /// amount (its interval, the same bound that sizes the forward delay
    /// line); `adj[x][n]` reads slot `n % S`, which is then cleared. The
    /// targets still to be read at step `n` are the `D + 1` consecutive
    /// indices `n - D ..= n`, whose residues modulo `S` are distinct, so a
    /// slot never holds two targets. `d[n] == 0` is the identity at the same
    /// step and does not go through the buffer; a target before the block
    /// (`n - d[n] < 0`) is dropped, the block being the horizon; `d[n]` is
    /// replayed by [`Self::load_bra_fwd_value`], from its tape when it is not
    /// trivially re-evaluable. The buffer is zeroed before every reverse
    /// loop like the fixed-shift carries (`emit_bra_compute_resets`).
    fn propagate_bra_variable_delay_adj(
        &mut self,
        sig: SigId,
        sig_inner: SigId,
        amount: SigId,
        y_bar: FirId,
        adj: &mut std::collections::HashMap<SigId, FirId>,
        group: SigId,
    ) -> Result<(), SignalFirError> {
        let real_ty = self.real_ty.clone();
        let d = self.load_bra_fwd_value(amount)?;
        let zero_i = self.lower_int32_const(0);
        let zero_r = self.float_const(0.0);
        let is_now = {
            let mut b = FirBuilder::new(&mut self.store);
            b.binop(FirBinOp::Eq, d, zero_i, FirType::Int32)
        };
        // d[n] == 0: y[n] = x[n], the whole adjoint lands at this step.
        let direct = {
            let mut b = FirBuilder::new(&mut self.store);
            b.select2(is_now, y_bar, zero_r, real_ty.clone())
        };
        if self.bra_sweep_is_causal() {
            // In the forward sample loop the horizon is the current sample:
            // `x[n - d]` is outside it for `d > 0`, nothing to propagate.
            Self::add_to_adjoint(&mut self.store, adj, sig_inner, direct, real_ty);
            return Ok(());
        }
        let Some(bound) = delay_size_for_amount(self.arena, self.sig_types, amount)? else {
            return Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "BlockReverseAD: the amount of a delay must be a literal or a signal with \
                     a bounded non-negative interval (expr={})",
                    dump_sig_readable(self.arena, amount)
                ),
            ));
        };
        let slots = usize::try_from(bound).unwrap_or(0).saturating_add(1);
        let buffer = self.ensure_bra_delay_array_carry(sig, group, slots)?;
        let slots_i = self.lower_int32_const(i32::try_from(slots).unwrap_or(i32::MAX));

        // adj[x][n]: what the later reverse steps scattered to slot n % S,
        // plus the direct term.
        let slot_now = self.bra_delay_array_slot(slots);
        let gathered = {
            let rt = self.real_ty();
            let mut b = FirBuilder::new(&mut self.store);
            b.load_table(buffer.clone(), AccessType::Struct, slot_now, rt)
        };
        let gathered = self.snapshot_bra_carry(gathered);
        let total = {
            let mut b = FirBuilder::new(&mut self.store);
            b.binop(FirBinOp::Add, gathered, direct, real_ty.clone())
        };
        Self::add_to_adjoint(&mut self.store, adj, sig_inner, total, real_ty.clone());

        // After the reads of this step: free slot n % S, then scatter y_bar
        // to slot (n - d[n]) % S when the target is in the block and is not
        // this step (d[n] > 0, so the two slots differ).
        let clear = {
            let mut b = FirBuilder::new(&mut self.store);
            b.store_table(buffer.clone(), AccessType::Struct, slot_now, zero_r)
        };
        self.regions.current_phases_mut().post_output.push(clear);
        let i0 = {
            let mut b = FirBuilder::new(&mut self.store);
            b.load_var("i0", AccessType::Loop, FirType::Int32)
        };
        let (target_slot, valid) = {
            let mut b = FirBuilder::new(&mut self.store);
            let target = b.binop(FirBinOp::Sub, i0, d, FirType::Int32);
            let in_block = b.binop(FirBinOp::Ge, target, zero_i, FirType::Int32);
            let not_now = b.binop(FirBinOp::Ne, d, zero_i, FirType::Int32);
            let valid = b.binop(FirBinOp::And, in_block, not_now, FirType::Int32);
            let clamped = b.select2(in_block, target, zero_i, FirType::Int32);
            let slot = b.binop(FirBinOp::Rem, clamped, slots_i, FirType::Int32);
            (slot, valid)
        };
        let scatter = {
            let rt = self.real_ty();
            let mut b = FirBuilder::new(&mut self.store);
            let current = b.load_table(buffer.clone(), AccessType::Struct, target_slot, rt);
            let term = b.select2(valid, y_bar, zero_r, real_ty.clone());
            let sum = b.binop(FirBinOp::Add, current, term, real_ty);
            b.store_table(buffer, AccessType::Struct, target_slot, sum)
        };
        self.regions.current_phases_mut().post_output.push(scatter);
        Ok(())
    }

    /// `Prefix(init, x)` adjoint: `Delay1` semantics for `x` plus the
    /// frame-0 contribution `adj[init] += adj[y][0]`, emitted as a Select2
    /// on `i0 == 0`.
    fn propagate_bra_prefix_adj(
        &mut self,
        sig: SigId,
        init: SigId,
        sig_inner: SigId,
        y_bar: FirId,
        adj: &mut std::collections::HashMap<SigId, FirId>,
        group: SigId,
    ) -> Result<(), SignalFirError> {
        let real_ty = self.real_ty.clone();

        // Forward: y[0] = init, y[n] = x[n-1] for n ≥ 1.
        // Backward (same as Delay1 for x):
        //   adj[sig_inner][n] += adj[y][n+1]  (anti-causal carry)
        //   adj[init]         += adj[y][0]    (only at frame 0)
        //
        // The i0==0 condition for the init contribution is emitted as
        // a FIR Select2: contrib = y_bar * (i0 == 0 ? 1 : 0).
        if !self.bra_sweep_is_causal() {
            // (In the forward sample loop the horizon is the current sample:
            // `x[n-1]` is outside it, nothing to propagate, no carry.)
            let carry_name = self.ensure_bra_delay1_carry(sig, group)?;
            let rt = self.real_ty();
            let carry_load = {
                let mut b = FirBuilder::new(&mut self.store);
                b.load_var(carry_name.clone(), AccessType::Struct, rt)
            };
            let carry_load = self.snapshot_bra_carry(carry_load);
            let carry_store = {
                let mut b = FirBuilder::new(&mut self.store);
                b.store_var(carry_name, AccessType::Struct, y_bar)
            };
            self.regions
                .current_phases_mut()
                .post_output
                .push(carry_store);
            Self::add_to_adjoint(&mut self.store, adj, sig_inner, carry_load, real_ty.clone());
        }
        // Conditional init contribution: y_bar when i0 == 0, else 0.
        let i0 = {
            let mut b = FirBuilder::new(&mut self.store);
            b.load_var("i0", AccessType::Loop, FirType::Int32)
        };
        let zero_i = self.lower_int32_const(0);
        let is_frame0 = {
            let mut b = FirBuilder::new(&mut self.store);
            b.binop(FirBinOp::Eq, i0, zero_i, FirType::Int32)
        };
        let zero_r = self.float_const(0.0);
        let init_contrib = {
            let mut b = FirBuilder::new(&mut self.store);
            // Select2(cond, y_bar, 0.0): when is_frame0 != 0, use y_bar
            b.select2(is_frame0, y_bar, zero_r, real_ty.clone())
        };
        Self::add_to_adjoint(&mut self.store, adj, init, init_contrib, real_ty);

        Ok(())
    }

    /// `Proj` over a symbolic recursion carrier: the SYMREC top-level output
    /// forwards the full TBPTT adjoint to its body (identity Jacobian); a
    /// SYMREF back-reference was pre-loaded by the sweep pre-scan.
    fn propagate_bra_proj_adj(
        &mut self,
        slot: i32,
        group_sig: SigId,
        y_bar: FirId,
        adj: &mut std::collections::HashMap<SigId, FirId>,
    ) -> Result<(), SignalFirError> {
        let real_ty = self.real_ty.clone();

        if let Some((_var, body_list)) = match_sym_rec(self.arena, group_sig) {
            // SYMREC top-level output: propagate adjoint to body[slot].
            let slot_usize = usize::try_from(slot).map_err(|_| {
                SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    format!("negative Proj slot {slot} in BlockReverseAD backward pass (B6)"),
                )
            })?;
            let bodies = list_to_vec(self.arena, body_list).ok_or_else(|| {
                SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    "malformed SYMREC body list in BlockReverseAD backward pass (B6)".to_string(),
                )
            })?;
            let &body = bodies.get(slot_usize).ok_or_else(|| {
                SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    format!(
                        "Proj slot {slot_usize} out of range (SYMREC body count \
                                 {}) in BlockReverseAD backward pass (B6)",
                        bodies.len()
                    ),
                )
            })?;
            Self::add_to_adjoint(&mut self.store, adj, body, y_bar, real_ty);
        } else if match_sym_ref(self.arena, group_sig).is_some() {
            // SYMREF back-reference: carry pre-loaded in pre-scan; nothing to do.
        } else {
            return Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "Proj over non-SYMREC/SYMREF group ({:?}) not supported in \
                             BlockReverseAD backward pass (B6)",
                    match_sig(self.arena, group_sig)
                ),
            ));
        }

        Ok(())
    }

    pub(super) fn propagate_bra_adj(
        &mut self,
        sig: SigId,
        y_bar: FirId,
        adj: &mut std::collections::HashMap<SigId, FirId>,
        group: SigId,
    ) -> Result<(), SignalFirError> {
        let real_ty = self.real_ty.clone();
        let decoded = match_sig(self.arena, sig);
        if let Some((rule, x)) = rad_unary_math_rule(&decoded) {
            return self.propagate_bra_unary_math_adj(rule, sig, x, y_bar, adj);
        }
        if let Some((rule, lhs, rhs)) = rad_binary_math_rule(&decoded) {
            return self.propagate_bra_binary_math_adj(rule, lhs, rhs, sig, y_bar, adj);
        }
        match decoded {
            // ── Leaves ─────────────────────────────────────────────────────
            SigMatch::Real(_)
            | SigMatch::Int(_)
            | SigMatch::Input(_)
            | SigMatch::HSlider(_)
            | SigMatch::VSlider(_)
            | SigMatch::NumEntry(_)
            | SigMatch::Button(_)
            | SigMatch::Checkbox(_)
            // Foreign constants (e.g. `ma.SR`, `ma.PI` pulled in via stdfaust.lib)
            // and foreign variables are external scalars with no differentiable children.
            // Gradient contribution is zero; nothing to propagate.
            | SigMatch::FConst(..)
            | SigMatch::FVar(..) => {
                // Seeds, constants, or external scalars: no children to propagate into.
            }

            // ── Casts: identity rule for real casts, gradient stop for int→real ─
            SigMatch::FloatCast(x) => {
                // `signalPromotion` inserts `FloatCast` where an Int-valued
                // signal is used in a Real context.  Example:
                //
                //   i[n]  = 1103515245*i[n-1] + 12345     // Int LCG state
                //   x[n]  = float(i[n]) * 4.656612873e-10 // Real noise sample
                //
                // RAD differentiates the Real expression starting at `x[n]`;
                // it does not reinterpret the upstream Int recurrence as Real
                // arithmetic.  Propagating a Float32 adjoint into the Int32
                // LCG subtree would both change the DSP semantics and produce
                // invalid mixed-domain FIR (`BinOp(Float32, Int32)`) in the
                // reverse sweep.  Therefore FloatCast is an identity only for
                // float-to-float casts; for int→real casts it is a gradient
                // boundary.
                let x_is_int = matches!(
                    self.signal_fir_type(x),
                    Ok(FirType::Int32) | Ok(FirType::Int64)
                );
                if !x_is_int {
                    Self::add_to_adjoint(&mut self.store, adj, x, y_bar, real_ty);
                }
            }
            // `int(x)` truncates: its derivative is zero almost everywhere,
            // and the adjoint stops here (`docs/rad-note-en.md` §3.5), as in
            // the symbolic sweep and as FAD's zero tangent. Forwarding it
            // would hand `x` a straight-through gradient: `rad(int(10 * g)', g)`
            // read 10 where `fad` reads 0.
            SigMatch::IntCast(_) => {}
            SigMatch::BitCast(x) => {
                Self::add_to_adjoint(&mut self.store, adj, x, y_bar, real_ty);
            }

            // ── BinOp ───────────────────────────────────────────────────────
            SigMatch::BinOp(op, lhs, rhs) => {
                let rule = rad_binop_rule(op);
                if !matches!(rule, RadBinOpRule::Rem | RadBinOpRule::Zero) {
                    // `Mul` and `Div` need tape-aware forward operand values.
                    // `Add`/`Sub` do not use operands, so `y_bar` is a harmless
                    // placeholder that avoids needless tape traffic.
                    let lhs_val = if matches!(rule, RadBinOpRule::Mul | RadBinOpRule::Div) {
                        self.load_bra_fwd_value(lhs)?
                    } else {
                        y_bar
                    };
                    let rhs_val = if matches!(rule, RadBinOpRule::Mul | RadBinOpRule::Div) {
                        self.load_bra_fwd_value(rhs)?
                    } else {
                        y_bar
                    };
                    let mut b = FirRadFormulaBuilder::new(self, real_ty.clone());
                    if let Some((lhs_adj, rhs_adj)) =
                        rad_binop_contributions(&mut b, rule, lhs_val, rhs_val, y_bar)
                    {
                        Self::add_to_adjoint(
                            &mut self.store,
                            adj,
                            lhs,
                            lhs_adj,
                            real_ty.clone(),
                        );
                        Self::add_to_adjoint(&mut self.store, adj, rhs, rhs_adj, real_ty);
                    }
                }
            }

            // ── Delay1: anti-causal carry ───────────────────────────────────
            SigMatch::Delay1(x) => self.propagate_bra_delay1_adj(sig, x, y_bar, adj, group)?,

            // ── Unary foreign functions: the hyperbolic families ───────────
            SigMatch::FFun(ff, largs) => {
                self.propagate_bra_ffun_adj(sig, ff, largs, y_bar, adj)?;
            }

            // ── Floor / Ceil / Rint / Round: zero gradient ──────────────────
            SigMatch::Floor(x) | SigMatch::Ceil(x) | SigMatch::Rint(x) | SigMatch::Round(x) => {
                let _ = (x, y_bar); // Rounding ops: gradient is 0 almost everywhere.
            }

            // ── Attach(value, effect): transparent adjoint ─────────────────
            //
            // The forward lowering evaluates `effect` for its side effects and
            // returns `value`. The attached branch is therefore intentionally
            // absent from the adjoint graph: replaying or differentiating it
            // would both duplicate effects and create a spurious gradient.
            SigMatch::Attach(value, _effect) => {
                Self::add_to_adjoint(&mut self.store, adj, value, y_bar, real_ty);
            }

            // ── V/HBargraph(control, value): the identity on `value` ────────
            //
            // The forward lowering writes the meter zone and returns `value`;
            // as for `Attach`, the adjoint goes to `value` and the meter write
            // is not replayed.
            SigMatch::VBargraph(_, value) | SigMatch::HBargraph(_, value) => {
                Self::add_to_adjoint(&mut self.store, adj, value, y_bar, real_ty);
            }

            // ── Delay(c, x): anti-causal carry with circular buffer ──────────
            SigMatch::Delay(sig_inner, amount) => {
                self.propagate_bra_delay_adj(sig, sig_inner, amount, y_bar, adj, group)?;
            }

            // ── Prefix(init, sig): Delay1 semantics + init contribution ─────
            SigMatch::Prefix(init, sig_inner) => {
                self.propagate_bra_prefix_adj(sig, init, sig_inner, y_bar, adj, group)?;
            }

            // ── Proj(slot, SYMREC/SYMREF) — recursive carrier projection ────────
            //
            // Two symbolic Proj forms appear after `de_bruijn_to_sym`:
            //
            // • `Proj(slot, SYMREC(var, body_list))` — the top-level recursive
            //   output.  Its primal value equals `body_list[slot]`, so the adjoint
            //   flows identically to that body (identity Jacobian = 1).
            //   The pre-scan in `ensure_bra_backward_sweep` (step 3a) already
            //   accumulated the feedback carry into `adj[this_node]` before the
            //   reverse-postorder walk, so `y_bar` here is the full TBPTT adjoint
            //   `cotangent[n] + carry_from_step_n+1`.
            //
            // • `Proj(slot, SYMREF(var))` — a back-reference inside the recursive
            //   body.  This always appears as `Delay1(Proj(slot, SYMREF))`, and
            //   its adjoint carry was pre-loaded into `adj[body_sigs[slot]]` during
            //   the pre-scan.  The `Delay1` arm above stores the new carry to the
            //   struct field (for step n-1).  Nothing more to propagate here.
            SigMatch::Proj(slot, group_sig) => {
                self.propagate_bra_proj_adj(slot, group_sig, y_bar, adj)?;
            }

            // ── Select2(cond, else, then): adjoint to the selected branch ───
            //
            // Signal `select2(cond, a, b)` is `a` when `cond == 0` and `b`
            // otherwise. The adjoint flows to the branch that was taken at
            // this sample, so the condition is replayed from its tape; the
            // condition itself is a discrete choice and receives nothing.
            SigMatch::Select2(cond, else_value, then_value) => {
                let cond_val = self.load_bra_fwd_value(cond)?;
                let cond_is_real = self.signal_fir_type(cond)? == real_ty;
                let zero = self.float_const(0.0);
                let (then_bar, else_bar) = {
                    let mut b = FirBuilder::new(&mut self.store);
                    let test = if cond_is_real {
                        b.cast(FirType::Int32, cond_val)
                    } else {
                        cond_val
                    };
                    let then_bar = b.select2(test, y_bar, zero, real_ty.clone());
                    let else_bar = b.select2(test, zero, y_bar, real_ty.clone());
                    (then_bar, else_bar)
                };
                Self::add_to_adjoint(&mut self.store, adj, then_value, then_bar, real_ty.clone());
                Self::add_to_adjoint(&mut self.store, adj, else_value, else_bar, real_ty);
            }

            // ── RdTbl(table, index): read-only table read ───────────────────
            SigMatch::RdTbl(table, ridx) => self.check_bra_rdtbl(sig, table, ridx)?,

            other => {
                return Err(SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    format!("signal {other:?} not supported in BlockReverseAD backward pass (B6)"),
                ));
            }
        }
        Ok(())
    }

    /// `RdTbl(table, index)` in the backward sweep: the contents of a
    /// read-only table (`Waveform`, write-once `WrTbl(_, _, nil, nil)` such as
    /// `os.osc`'s sine table) are constant data and receive nothing
    /// (`docs/rad-note-en.md` §3.6). The read index is an integer once signal
    /// promotion has run (`rdtable(n, t, int(phase))`): a gradient boundary, as
    /// for an int→real `FloatCast`, since a real adjoint must not enter the
    /// integer index arithmetic. FAD gives the same zero there, the tangent of
    /// an integer index being zero. Nothing is propagated; a mutable table is
    /// refused, as by the symbolic sweep (`reverse_ad.rs`).
    fn check_bra_rdtbl(
        &mut self,
        sig: SigId,
        table: SigId,
        ridx: SigId,
    ) -> Result<(), SignalFirError> {
        if !is_readonly_table_source(self.arena, table) {
            return Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "a read of a writable table is not supported in BlockReverseAD \
                     backward pass (expr={})",
                    dump_sig_readable(self.arena, sig)
                ),
            )
            .at_signal(sig));
        }
        if !matches!(self.signal_fir_type(ridx)?, FirType::Int32 | FirType::Int64) {
            return Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "BlockReverseAD: a table read with a non-integer index (expr={})",
                    dump_sig_readable(self.arena, sig)
                ),
            ));
        }
        Ok(())
    }

    /// Declares and returns the name of the adjoint carry variable for a
    /// `Delay1` node encountered inside a `SigBlockReverseAD` backward sweep.
    ///
    /// The carry is stored as a real-typed DSP struct field named
    /// `fBraCarryN` where N comes from the monotonic loop-var counter.  It is
    /// zeroed by `emit_bra_compute_resets` before each reverse sample loop so
    /// no adjoint state leaks across host `compute()` calls.
    ///
    /// Idempotent: subsequent calls for the same `delay1_node` of the same
    /// carrier return the same name without emitting a second declaration.
    pub(super) fn ensure_bra_delay1_carry(
        &mut self,
        delay1_node: SigId,
        group: SigId,
    ) -> Result<String, SignalFirError> {
        if let Some(name) = self.bra.delay1_carry_vars.get(&(group, delay1_node)) {
            return Ok(name.clone());
        }
        let name = format!("fBraCarry{}", self.name_gen.next_loop_var_id);
        self.name_gen.next_loop_var_id += 1;
        let real_ty = self.real_ty.clone();
        // Declare the struct field without a reset-time init: BRA carry variables
        // are internal DSP state, not UI-controlled parameters, and must NOT appear
        // in `instanceResetUserInterface`.  Only `instanceClear` zeroes them (below).
        self.ensure_named_struct_var(&name, real_ty, None);
        // Register a clear-time zero init for `instanceClear`.
        let zero2 = self.float_const(0.0);
        self.register_clear_init(name.clone(), zero2);
        self.bra
            .delay1_carry_vars
            .insert((group, delay1_node), name.clone());
        Ok(name)
    }

    /// Declares and returns the name of the circular carry buffer for a
    /// `Delay(c, x)` node encountered inside a `SigBlockReverseAD` backward
    /// sweep, where `c > 1` is the constant delay amount.
    ///
    /// The buffer is a `Array(real_ty, c)` struct field named `fBraDelayCarryN`.
    /// At reverse step n, slot `n % c` holds the adjoint contribution from step
    /// `n + c` (written c iterations ago), implementing the anti-causal rule
    /// `adj_x[n] += adj_y[n + c]`.
    ///
    /// Idempotent: subsequent calls for the same `delay_node` return the same
    /// name without emitting a second declaration.
    /// Snapshots a carry load into a stack temporary of the current phase.
    ///
    /// A carry is a struct field the same reverse step overwrites in
    /// post-output. A load consumed by an immediate expression reads the
    /// value stored by step `n + 1`, as intended; a load consumed only by a
    /// later store -- the carry of a `Delay1(Delay1(y))` chain, where the
    /// adjoint of the inner delay *is* the outer delay's carry -- would read
    /// the field after the outer store overwrote it. Every carry load goes
    /// through here so that the reads happen before the stores.
    fn snapshot_bra_carry(&mut self, value: FirId) -> FirId {
        let real_ty = self.real_ty.clone();
        let name = format!("fBraLoad{}", self.name_gen.next_loop_var_id);
        self.name_gen.next_loop_var_id += 1;
        let declare = {
            let mut b = FirBuilder::new(&mut self.store);
            b.declare_var(
                name.clone(),
                real_ty.clone(),
                AccessType::Stack,
                Some(value),
            )
        };
        self.regions.current_phases_mut().immediate.push(declare);
        let mut b = FirBuilder::new(&mut self.store);
        b.load_var(name, AccessType::Stack, real_ty)
    }

    /// The slot of a `c`-slot circular carry at the current reverse step:
    /// `i0 % c`.
    fn bra_delay_array_slot(&mut self, c: usize) -> FirId {
        let mut b = FirBuilder::new(&mut self.store);
        let c_fir = b.int32(i32::try_from(c).unwrap_or(i32::MAX));
        let i0 = b.load_var("i0", AccessType::Loop, FirType::Int32);
        b.binop(FirBinOp::Rem, i0, c_fir, FirType::Int32)
    }

    /// Loads the value a `c`-slot circular carry holds for the current
    /// reverse step: the adjoint stored `c` steps ago, i.e. by step `n + c`.
    fn load_bra_delay_array_carry(&mut self, carry_name: &str, c: usize) -> FirId {
        let slot = self.bra_delay_array_slot(c);
        let rt = self.real_ty();
        let mut b = FirBuilder::new(&mut self.store);
        b.load_table(carry_name.to_string(), AccessType::Struct, slot, rt)
    }

    pub(super) fn ensure_bra_delay_array_carry(
        &mut self,
        delay_node: SigId,
        group: SigId,
        c: usize,
    ) -> Result<String, SignalFirError> {
        if let Some((name, _)) = self.bra.delay_array_carry_vars.get(&(group, delay_node)) {
            return Ok(name.clone());
        }
        let name = format!("fBraDelayCarry{}", self.name_gen.next_loop_var_id);
        self.name_gen.next_loop_var_id += 1;
        let real_ty = self.real_ty.clone();
        let arr_ty = FirType::Array(Box::new(real_ty), c);
        self.ensure_named_struct_var(&name, arr_ty, None);
        self.bra
            .delay_array_carry_vars
            .insert((group, delay_node), (name.clone(), c));
        Ok(name)
    }

    /// Schedules forward-tape stores for tape-needed signals reachable from
    /// the given `body_sigs` roots.
    ///
    /// Called from `lower_block_reverse_ad_proj` once per primal slot, with
    /// only the body for that slot.  This ensures that `lower_signal` is
    /// called exclusively within the SYMREC recursion context that is active
    /// for the current primal slot — signals from a different SYMREC group
    /// (with a different recursion variable on the stack) must **not** be
    /// lowered here.
    ///
    /// Idempotency is maintained per-signal via `bra.tape_store_var`: if a
    /// signal has already been taped (e.g. because it is shared across bodies),
    /// a second call for a different body silently skips it.
    ///
    /// # Steps
    ///
    /// 1. Build the postorder for the supplied `body_sigs` roots.
    /// 2. Call [`collect_tape_needed_values`] to determine which forward values
    ///    require a tape.
    /// 3. For each tape-needed signal `v` not yet in `bra.tape_store_var`:
    ///    a. Allocate a fresh struct-field name `fBraTapeN`.
    ///    b. Declare the field as `Array(real_ty, bra_tape_block_size)`.
    ///    c. Lower `v` via `lower_signal` (runs in the forward loop context).
    ///    d. Emit `store_table(fBraTapeN, Struct, i0, v_fir)` to the current
    ///    region's `immediate` phase so it captures the forward value
    ///    **before** `post_output` updates delay/state variables (placing
    ///    it in `sample_end` would read post-update state and produce the
    ///    wrong tape entry for signals like `Delay1`).
    ///    e. Record the mapping `v → fBraTapeN` in `bra.tape_store_var`.
    ///
    /// In the split public-output schedule these stores appear in the forward
    /// loop and the matching loads appear in a later reverse loop.  In the
    /// inline adaptive schedule both the stores and the adjoint statements can
    /// be emitted into the same forward loop body.  The phase ordering still
    /// matters: tape stores are pushed to `immediate`, before state updates and
    /// before any later BRA sweep statements for the same carrier can consume
    /// the recorded values.
    ///
    /// # Interaction with `signalPromotion`
    ///
    /// The input signal forest has already been promoted before FIR lowering.
    /// BRA therefore must not perform ad-hoc integer-to-real promotion by
    /// casting values at the tape store.  The tape is a backend object, not a
    /// Signal-IR node, so such a cast would bypass normalform's `signalPromotion`
    /// rules and could hide a missing promotion bug.
    ///
    /// `collect_tape_needed_values` is intentionally conservative and
    /// structural: it may see integer/discrete nodes that are present upstream
    /// of a promoted `FloatCast`.  Those upstream nodes keep their original
    /// integer semantics (for instance the LCG recurrence used to generate
    /// pseudo-noise) and no adjoint rule crosses the int→real cast.  They are
    /// skipped here.  The promoted real `FloatCast` result, or a real expression
    /// derived from it, is the value that may be taped and later loaded by the
    /// reverse sweep.
    pub(super) fn ensure_bra_tape_stores(
        &mut self,
        _group: SigId,
        body_sigs: &[SigId],
        seed_sigs: &[SigId],
        _cotangent_sigs: &[SigId],
    ) -> Result<(), SignalFirError> {
        // 1. Build postorder over the supplied body roots, stopping at the
        //    seeds as the backward sweep does.
        let stops: HashSet<SigId> = seed_sigs.iter().copied().collect();
        let (postorder, _uncovered_bodies) =
            collect_bra_postorder_closed(self.arena, body_sigs, &stops);

        // 2. Determine which values need to be taped.
        let tape_needed = collect_tape_needed_values(self.arena, &postorder);
        if tape_needed.is_empty() {
            return Ok(());
        }
        let select2_conditions = collect_select2_conditions(self.arena, &postorder);
        let delay_amounts = collect_delay_amounts(self.arena, &postorder);

        // 3. Emit tape stores in deterministic (postorder) order.
        let mut tape_sigs: Vec<SigId> = tape_needed.into_iter().collect();
        // Sort by SigId for deterministic emission.
        tape_sigs.sort();
        for v in tape_sigs {
            // Per-signal idempotency: skip signals already taped by a prior call
            // (e.g. a signal shared between two SYMREC bodies).
            if self.bra.tape_store_var.contains_key(&v) {
                continue;
            }
            let real_ty = self.real_ty.clone();
            let v_ty = self.signal_fir_type(v)?;
            if v_ty != real_ty && !select2_conditions.contains(&v) && !delay_amounts.contains(&v) {
                // `collect_tape_needed_values` is structural: it walks the full
                // body postorder and can see integer islands below a
                // `FloatCast`, notably LCG-style noise recursions.  Those
                // integer subgraphs are not differentiable and
                // `propagate_bra_adj` stops at the int->float cast, so no
                // reverse rule will ever load them from a BRA tape.  The
                // real-valued use site must already be represented by a
                // promoted `FloatCast` node; that node is the candidate to tape
                // when needed.  Skip non-real candidates here rather than
                // silently casting and hiding a missing Signal-level promotion.
                // The integers the sweep replays are the `select2`
                // conditions and the delay amounts, taped with their own type.
                continue;
            }
            // Lower the value in the current (forward) loop context. Real
            // tapes feed the adjoint arithmetic; an integer tape only ever
            // drives a `select2` in the reverse loop.
            let v_fir = self.lower_signal(v)?;
            if self.store.value_type(v_fir) != Some(v_ty.clone()) {
                let sig_text = dump_sig_readable(self.arena, v);
                let got = self.store.value_type(v_fir);
                return Err(SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    format!(
                        "BlockReverseAD tape-needed signal {sig_text} lowered to FIR type {got:?}, expected {v_ty:?}; integer/real promotion must be resolved before FIR lowering"
                    ),
                ));
            }
            // One tape per forward value: two signals that lower to the same
            // FIR value (a recursion slot read inside its body through
            // `SYMREF` and outside it through `SYMREC`) share it.
            if let Some(existing) = self.bra.tape_by_value.get(&v_fir).cloned() {
                self.bra.tape_store_var.insert(v, existing);
                continue;
            }
            let tape_name = format!("fBraTape{}", self.name_gen.next_loop_var_id);
            self.name_gen.next_loop_var_id += 1;
            // Declare as a fixed-size array struct field.
            let tape_ty = FirType::Array(Box::new(v_ty.clone()), self.bra_tape_block_size);
            self.ensure_named_struct_var(&tape_name, tape_ty, None);
            // Tape stores go in `immediate` so they capture the forward value
            // BEFORE `post_output` updates delay/state variables.  Placing them
            // in `sample_end` would re-read post-update state (e.g. the updated
            // Delay1 register) and produce the wrong tape entry.
            // Bounded tape index: a no-op for the supported block size, and a
            // safe wrap (never an out-of-bounds write) if the host exceeds it.
            let idx = self.bra_tape_index();
            let store_stmt = {
                let mut b = FirBuilder::new(&mut self.store);
                b.store_table(tape_name.clone(), AccessType::Struct, idx, v_fir)
            };
            self.regions.current_phases_mut().immediate.push(store_stmt);
            self.bra
                .tape_by_value
                .insert(v_fir, (tape_name.clone(), v_ty.clone()));
            self.bra.tape_store_var.insert(v, (tape_name, v_ty));
        }
        Ok(())
    }

    /// Returns the FIR value for `sig` in the **reverse** sample loop.
    ///
    /// - If `sig` has a tape array (recorded by `ensure_bra_tape_stores`),
    ///   emits `load_table(fBraTapeN, Struct, i0)` and returns that value.
    /// - Otherwise falls back to `lower_signal(sig)`, which is correct when
    ///   `sig` is trivially reverse-evaluable (stateless leaf or pure
    ///   combinator of leaves).
    ///
    /// The loop variable `i0` used for the tape load is the same reverse-loop
    /// counter driven by the outer `build_module` reverse iteration; loading
    /// `tape[i0]` during the backward sweep at step `n` retrieves the forward
    /// value stored at forward step `n`.
    ///
    /// A value that is neither taped nor trivially re-evaluable is refused:
    /// lowering it here would emit its forward computation inside the
    /// reverse sweep, and if it holds a recursion, that recursion's state
    /// update with it, so the forward state would advance once more per
    /// reverse step and the primal of the next block would be wrong. Such a
    /// value is a rule that reads an operand `collect_tape_needed_values`
    /// did not tape; the two must agree, and the error names the signal.
    pub(super) fn load_bra_fwd_value(&mut self, sig: SigId) -> Result<FirId, SignalFirError> {
        if let Some((tape_name, tape_ty)) = self.bra.tape_store_var.get(&sig).cloned() {
            let idx = self.bra_tape_index();
            let load = {
                let mut b = FirBuilder::new(&mut self.store);
                b.load_table(tape_name, AccessType::Struct, idx, tape_ty)
            };
            Ok(load)
        } else if self.bra_sweep_is_causal() || is_trivially_reverse_evaluable(self.arena, sig) {
            self.lower_signal(sig)
        } else {
            let sig_text = dump_sig_readable(self.arena, sig);
            Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "BlockReverseAD: the reverse sweep needs the forward value of {sig_text}, which is neither taped nor re-evaluable without state; the adjoint rule and the tape analysis disagree on this operand"
                ),
            ))
        }
    }

    /// Builds the bounded BRA tape index `i0 & (bra_tape_block_size - 1)`.
    ///
    /// `bra_tape_block_size` is a power of two, so the mask is a **no-op** for
    /// the supported block size (`count ≤ bra_tape_block_size`): there,
    /// `i0 < MAX` and `i0 & (MAX - 1) == i0`. For an over-long block it keeps the
    /// access in bounds — the forward store and the reverse load use the same
    /// wrapped slot — instead of reading/writing past the tape array. The
    /// out-of-range tail then carries aliased (approximate) gradients rather than
    /// triggering undefined behaviour; the exact fix is chunked TBPTT or a
    /// dynamically sized tape (plan provenance: analysis W5 /
    /// rewriting-calculus §8.5).
    fn bra_tape_index(&mut self) -> FirId {
        let i0 = {
            let mut b = FirBuilder::new(&mut self.store);
            b.load_var("i0", AccessType::Loop, FirType::Int32)
        };
        let mask = {
            let mut b = FirBuilder::new(&mut self.store);
            b.int32(i32::try_from(self.bra_tape_block_size - 1).unwrap_or(i32::MAX))
        };
        let mut b = FirBuilder::new(&mut self.store);
        b.binop(FirBinOp::And, i0, mask, FirType::Int32)
    }

    /// Accumulates `new_term` into the adjoint of `sig`, building an `Add`
    /// node when a prior term already exists.
    ///
    /// This is the FIR-level equivalent of `adj[sig] += new_term` in the
    /// scalar BPTT executor.
    pub(super) fn add_to_adjoint(
        store: &mut FirStore,
        adj: &mut std::collections::HashMap<SigId, FirId>,
        sig: SigId,
        new_term: FirId,
        real_ty: FirType,
    ) {
        let entry = adj.entry(sig);
        match entry {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                let old = *e.get();
                let sum = {
                    let mut b = FirBuilder::new(store);
                    b.binop(FirBinOp::Add, old, new_term, real_ty)
                };
                *e.get_mut() = sum;
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(new_term);
            }
        }
    }

    /// Emits one floating-point constant at the internal real precision.
    ///
    /// Uses `Float32` or `Float64` depending on `real_ty`.  Never emits
    /// `FaustFloat` — that type is reserved for external interface points.
    pub(super) fn float_const(&mut self, value: f64) -> FirId {
        crate::signal_fir::leaf_emit::emit_real_const(&mut self.store, &self.real_ty, value)
    }

    /// Derives an initial state value from a signal if constant, otherwise `0`.
    pub(super) fn initial_state_from_signal(&mut self, sig: SigId) -> FirId {
        match match_sig(self.arena, sig) {
            SigMatch::Int(v) => self.lower_int32_const(v),
            SigMatch::Real(v) => self.float_const(v),
            _ => self.float_const(0.0),
        }
    }
}

/// A table whose contents the backward sweep may treat as constant data: a
/// `Waveform`, or a write-once `WrTbl(_, _, nil, nil)` with no live writer
/// port. The classifier of the symbolic sweep and of FAD
/// (`propagate::reverse_ad::is_readonly_table_source`).
fn is_readonly_table_source(arena: &crate::signal_fir::module::TreeArena, sig: SigId) -> bool {
    match match_sig(arena, sig) {
        SigMatch::Waveform(_) => true,
        SigMatch::WrTbl(_, _, widx, wsig) => arena.is_nil(widx) && arena.is_nil(wsig),
        _ => false,
    }
}
