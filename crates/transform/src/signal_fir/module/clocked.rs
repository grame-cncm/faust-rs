//! Guarded-block lowering for clocked wrappers (`ondemand`/US/DS).
//!
//! # Source provenance (C++)
//! - `compiler/generator/compile_scal.cpp` (`sigTempVar`/`sigPermVar`/
//!   `sigSeq`/`sigOD`/`sigClocked` dispatch cases, 838-853; `generateTempVar`,
//!   `generatePermVar`, `generateOD`, `generateUS`, `generateDS`, 2182-2284;
//!   branch `master-dev-ocpp-od-fir-2-FIR19`, commit `8eebea429`)
//! - `compiler/parallelize/loop.cpp` (`CodeIFblock`)
//!
//! # Scope
//! Guard shapes (plan provenance: ondemand port §3.8, i.e.
//! `porting/ondemand-clock-domains-analysis-port-plan-2026-06-10-en.md`):
//! boolean `ondemand` → `if (clock != 0) { … }` (C++ `CodeIFblock`); integer
//! `ondemand` / `upsampling` → counted `SimpleForLoop`; `downsampling` →
//! `if (fDSCounter == 0)` + modulo post-code.
//! All reuse the generic FIR `If` / `SimpleForLoop` / `Block` statements per
//! the region-tree FIR-vocabulary decision (`region.rs`).
//!
//! **State inside a block advances in fire time.** Every stateful shape whose
//! state lives in the domain has its end-of-sample maintenance routed into the
//! guarded region: shift delays and scalar recursion
//! emit their updates inline; `CircularPow2` lines and delay-states use the
//! domain's per-domain `fIOTA_d<i>` cursor (advanced once per fire); inner
//! `IfWrapping` lines advance their per-line counter in the block; a
//! `Waveform`'s read-index counter (`iWave*`) advances inside the block (see
//! the redirection exception below). The remaining `FRS-SFIR-0007` rejections
//! are genuinely-unsupported shapes only (non-boolean real OD clocks,
//! non-integer US/DS clocks).
//!
//! # Emission model (adaptation note)
//! Like C++, scalar emission is driven by the selected per-region `Hsched`.
//! Recursive expression construction remains demand-driven inside each
//! scheduled node. The **region redirection** rule still controls placement:
//! a signal inferred in a strict ancestor domain is appended to that
//! ancestor's region before the descendant guard closes.
//!
//! **Redirection exception — held payloads.** The payload of
//! `PermVar(Clocked(env, value))` is lowered *in the guarded block that writes
//! the hold field*, never redirected to an ancestor just because clock-env
//! inference gives `value` or one of its stateful children an ancestor rate.
//! This matches C++ `generateOD`/`generatePermVar`: only `TempVar` boundary
//! reads re-enable redirection for true outer-domain sources. This general rule
//! covers the original `Waveform` regression, where redirecting the `iWave*`
//! read-index update to the top rate made the scale advance every sample
//! instead of once per fire.
//!
//! **Redirection exception — stateless inputs.** A pure sample-rate source that
//! only one guarded block reads is lowered in that block, not in the region of
//! its own domain, so that a shared input is not computed at every outer tick
//! (`guard_sink.rs`; C++ keeps it in the enclosing loop; registry DIFF-BEH-039).
//!
//! # Node generators (plan provenance: ondemand port §3.8)
//! - `Seq(od, y)` → `CS(od); return CS(y)`;
//! - `Clocked(env, y)` → passthrough (annotation only);
//! - `TempVar(x)` → passthrough: evaluated inside the guard, the expression
//!   reads the outer value exactly at the fire tick;
//! - `PermVar(Clocked(env, v))` → persistent struct field `fPerm<i>` cleared
//!   to 0, assigned inside the block, read as a plain field load;
//! - `OnDemand([Clocked(env, h), holds…])` → guarded `If` region.
//!
//! # Block-rate work in a boolean `ondemand` guard (adaptation)
//! A `Block` value (control rate: sliders, constants, and what is computed
//! from them) that only a boolean `ondemand` guard needs is not hoisted before
//! the sample loop, where C++ `generateOD` puts it like any `fSlow`: it would
//! run at every block whether or not the clock fires. It is computed at the
//! first fire of each block instead. A value also needed outside the guard's
//! payload keeps the hoisting (`PlacementInfo::guard_exclusive`), since the
//! guard would otherwise compute it a second time. One flag per guard
//! (`iSlowODDone<n>`) is declared, zeroed, before the sample loop, and the
//! guard body starts with one prologue:
//! `if (iSlowODDone<n> == 0) { v1 = …; v2 = …; fPerm<i> = v2; iSlowODDone<n> = 1; }`.
//! A hold store whose value is lazy (`fPerm<i> = v2`) moves into the prologue
//! when nothing else in the guard reads or writes its field: the field already
//! holds the value at the later fires of the block. A value the rest of the
//! guard still reads (`{f|i}SlowOD<n>`) is declared, zeroed, before the loop,
//! since a later fire of the block reads what the first one stored; any other
//! value is a local of the prologue, so it does not stay live across the loop.
//! On faust-coopiano's light body, its 5,010 values read only by their hold
//! store, live across the loop, put it at 26–28 % of a core in wasm (node,
//! pedal up) against 21–22 % with the stores in the prologue; the voice's
//! 33,414 intermediates, declared before the loop, made its wasm `compute`
//! 38,616 locals instead of 5,210 and its compilation 40 % slower.
//! A `Block` value is constant within a block, so the bits are those of the
//! hoisted form; the prologue's operands are `Konst`/`Block` values hoisted
//! before the loop or earlier entries of the same prologue, so its order (the
//! materialization order) is valid. Integer `ondemand` and `upsampling`
//! (counted loops) and `downsampling` have no prologue: a value of theirs goes
//! to the prologue of the nearest boolean guard around them, which may hold its
//! operands, and is hoisted when there is none. External control (`-ec`) keeps
//! the hoisting. Plan: `porting/ondemand-block-rate-in-domain-analysis-and-plan-2026-10-17-en.md`;
//! registry: DIFF-BEH-024.
use crate::signal_fir::FirId;
use crate::signal_fir::FirType;
use crate::signal_fir::SigId;
use crate::signal_fir::SignalFirError;
use crate::signal_fir::SignalFirErrorCode;
use crate::signal_fir::module::AccessType;
use crate::signal_fir::module::DelayFirCtx;
use crate::signal_fir::module::DelayLineInfo;
use crate::signal_fir::module::DomainCounters;
use crate::signal_fir::module::FirBinOp;
use crate::signal_fir::module::FirBuilder;
use crate::signal_fir::module::HashMap;
use crate::signal_fir::module::HashSet;
use crate::signal_fir::module::SigMatch;
use crate::signal_fir::module::SignalToFirLower;
use crate::signal_fir::module::match_sig;

/// Per-compilation clocked-lowering state (present only when the program
/// actually contains clocked wrappers).
pub(super) struct ClockedState<'a> {
    /// Propagation-owned clock-domain table.
    pub(super) domains: &'a propagate::ClockDomainTable,
    /// Clock-environment side map from `clk_env::annotate`.
    pub(super) envs: crate::clk_env::ClkEnvMap,
    /// Domains of the open guarded blocks, innermost last (parallel to
    /// `RegionTree::child_depth`).
    pub(super) open_domains: Vec<propagate::ClockDomainId>,
    /// Counted-loop context per open block (parallel to `open_domains`):
    /// `Some` for integer-OD/US blocks, `None` for If-shaped blocks.
    pub(super) open_loops: Vec<Option<LoopCtx>>,
    /// `PermVar` node → hold-field name (registered by the wrapper emission).
    pub(super) perm_fields: HashMap<SigId, String>,
    /// Wrapper nodes whose guarded block has been emitted.
    pub(super) emitted_blocks: HashSet<SigId>,
    /// Domains owning a per-domain circular cursor (`fIOTA_d<i>`): their
    /// guarded blocks advance it once per fire.
    pub(super) iota_domains: HashSet<propagate::ClockDomainId>,
    /// Per-domain inner `IfWrapping` delay-line counters `(name, size)`: their
    /// advance is emitted inside the guarded block, not at the top sample end.
    pub(super) domain_ifwrap: HashMap<propagate::ClockDomainId, Vec<(String, usize)>>,
    /// Monotonic counter for `fPerm<i>` hold-field names.
    pub(super) next_perm_id: usize,
    /// Lazy block-rate prologue of each open block (parallel to
    /// `open_domains`); only boolean `ondemand` blocks ever fill theirs.
    pub(super) lazy_prologues: Vec<LazyPrologue>,
}

/// Block-rate values computed at the first fire of a boolean `ondemand` block
/// in the current block (see the module documentation).
#[derive(Default)]
pub(super) struct LazyPrologue {
    /// The block's `iSlowODDone<n>` flag, declared with its first value.
    flag: Option<String>,
    /// The values, in materialization order (a valid evaluation order).
    values: Vec<LazyValue>,
}

/// One lazily computed block-rate value of a [`LazyPrologue`].
struct LazyValue {
    name: String,
    typ: FirType,
    zero: FirId,
    value: FirId,
}

/// Analysis products handed to `build_module` for clocked programs.
pub(crate) struct ClockedPlan<'a> {
    pub(crate) domains: &'a propagate::ClockDomainTable,
    pub(crate) envs: crate::clk_env::ClkEnvMap,
}

impl<'a> ClockedState<'a> {
    pub(super) fn new(plan: ClockedPlan<'a>) -> Self {
        Self {
            domains: plan.domains,
            envs: plan.envs,
            open_domains: Vec::new(),
            lazy_prologues: Vec::new(),
            open_loops: Vec::new(),
            perm_fields: HashMap::new(),
            emitted_blocks: HashSet::new(),
            iota_domains: HashSet::new(),
            domain_ifwrap: HashMap::new(),
            next_perm_id: 0,
        }
    }
}

/// Counted-loop context of one open guarded block (integer OD / US).
#[derive(Clone)]
pub(super) struct LoopCtx {
    /// Inner loop variable name (`lOd<i>`), readable by `ZeroPad` lowering.
    pub(super) var: String,
    /// Lowered loop bound (the integer clock value at this tick).
    pub(super) bound: FirId,
}

/// Guard statement shape selected from the wrapper kind and clock type
/// (boolean OD `if`, integer OD / US counted loop, DS modulo).
pub(super) enum GuardShape {
    /// `if (clock != 0) { body }`
    BoolIf,
    /// `for (l = 0; l < clock; l++) { body }`
    CountedLoop,
    /// `if (fDSCounter_d<i> == 0) { body }` + post `counter = (counter+1) % clock`
    DsModulo,
}

fn clocked_not_lowered(message: impl Into<String>) -> SignalFirError {
    SignalFirError::new(SignalFirErrorCode::ClockedNotLowered, message)
}

impl<'a> SignalToFirLower<'a> {
    /// Clock-domain instance owning state emitted at the current region depth.
    pub(super) fn current_clock_context(&self) -> Option<u32> {
        self.effective_domain()
            .map(propagate::ClockDomainId::as_u32)
    }

    /// Records the closure that must be materialized inside guarded hold
    /// payloads. This enforces the C++ `generatePermVar` exception before the
    /// top-level scalar schedule starts lowering ancestor-domain nodes.
    pub(super) fn prepare_clocked_payload_schedule(&mut self, roots: &[SigId]) {
        let mut reachable = roots.to_vec();
        let mut visited = HashSet::new();
        while let Some(sig) = reachable.pop() {
            if !visited.insert(sig) {
                continue;
            }
            match match_sig(self.arena, sig) {
                SigMatch::OnDemand(children)
                | SigMatch::Upsampling(children)
                | SigMatch::Downsampling(children) => {
                    for &hold in children.iter().skip(1) {
                        if let SigMatch::PermVar(inner) = match_sig(self.arena, hold) {
                            self.clocked_payload_signals.insert(inner);
                            let payload = match match_sig(self.arena, inner) {
                                SigMatch::Clocked(_, payload) => payload,
                                _ => inner,
                            };
                            self.collect_guarded_payload(payload);
                        }
                    }
                    reachable.extend(children.iter().copied());
                }
                _ => {
                    if let Some(children) = self.arena.children(sig) {
                        reachable.extend(children.iter().copied());
                    }
                }
            }
        }
    }

    fn collect_guarded_payload(&mut self, root: SigId) {
        let mut stack = vec![root];
        while let Some(sig) = stack.pop() {
            if !self.clocked_payload_signals.insert(sig) {
                continue;
            }
            if matches!(match_sig(self.arena, sig), SigMatch::TempVar(_)) {
                continue;
            }
            if let Some(children) = self.arena.children(sig) {
                stack.extend(children.iter().copied());
            }
        }
    }

    /// Computes the append-redirection depth for `sig`, when its inferred
    /// domain is a strict ancestor of the effective (append-target) domain.
    ///
    /// Returns `None` when no redirection is needed: not a clocked program,
    /// same domain, unknown node, or a *deeper* domain (deeper values are
    /// only reachable through their wrapper / hold fields, which have their
    /// own arms).
    pub(super) fn clocked_redirect_target(&self, sig: SigId) -> Option<usize> {
        let clocked = self.clocked.as_ref()?;

        // A stateless input moved into the block that reads it belongs to
        // that block's region, not to its own domain's (`guard_sink.rs`).
        if let Some(depth) = self.sunk_guard_depth(sig) {
            return (depth != self.regions.effective_depth()).then_some(depth);
        }

        let sig_env = self.clocked_env_of(sig)?;

        let effective_env = self.effective_domain();
        if sig_env == effective_env {
            return None;
        }
        if !crate::clk_env::is_ancestor_clk_env(clocked.domains, sig_env, effective_env) {
            return None;
        }
        match sig_env {
            None => Some(0),
            Some(id) => clocked
                .open_domains
                .iter()
                .position(|&d| d == id)
                .map(|index| index + 1),
        }
    }

    /// Lowers the payload of a held `PermVar(Clocked(env, value))` in the
    /// current guarded region.
    ///
    /// Clock inference may give `value` or some of its children an ancestor
    /// domain when they do not read a clocked input. That does not make the
    /// payload external: C++ `generateOD`/`generatePermVar` emits the whole
    /// held value inside the guarded block and only the resulting `PermVar` is
    /// read outside.
    pub(super) fn lower_clocked_payload(&mut self, inner: SigId) -> Result<FirId, SignalFirError> {
        let previous = self.suppress_clocked_redirect;
        self.suppress_clocked_redirect = true;
        let result = self.lower_signal(inner);
        self.suppress_clocked_redirect = previous;
        result
    }

    /// Lowers a `TempVar` source referenced from a clocked payload.
    ///
    /// `TempVar` is the boundary read: the use is inside the guarded block,
    /// but the source expression belongs to its inferred clock environment.
    /// Re-enable redirection while lowering the source so full-rate delay
    /// chains such as `serialize_in` stay outside the block.
    pub(super) fn lower_clocked_temp_var(&mut self, inner: SigId) -> Result<FirId, SignalFirError> {
        let previous = self.suppress_clocked_redirect;
        self.suppress_clocked_redirect = false;
        let result = self.lower_signal(inner);
        self.suppress_clocked_redirect = previous;
        result
    }

    pub(super) fn delay_line_info_for_current_region(
        &mut self,
        carried: SigId,
    ) -> Result<DelayLineInfo, SignalFirError> {
        let mut line = self.delay_line_info(carried)?;
        let clock_context = self.current_clock_context();
        let Some(domain) = self.effective_domain() else {
            return Ok(line);
        };
        if !self.suppress_clocked_redirect {
            return Ok(line);
        }

        let was_inner = self.delay.is_line_inner(carried, clock_context);
        self.delay.mark_line_inner(carried, clock_context);
        match line.strategy.clone() {
            super::super::delay::DelayKind::Shift => {}
            super::super::delay::DelayKind::CircularPow2 => {
                let cursor = self.active_circular_cursor_name();
                self.delay
                    .set_line_cursor(carried, clock_context, cursor.clone());
                line.cursor = Some(cursor);
            }
            super::super::delay::DelayKind::IfWrapping { counter_name } => {
                if !was_inner {
                    self.clocked
                        .as_mut()
                        .expect("effective_domain returned Some only for clocked programs")
                        .domain_ifwrap
                        .entry(domain)
                        .or_default()
                        .push((counter_name, line.size));
                }
            }
        }
        Ok(line)
    }

    /// Clock environment of the current append-target region: `None` at the
    /// top rate (or when the program is not clocked), otherwise the domain of
    /// the effective open guarded block (honoring an active redirection).
    pub(super) fn effective_domain(&self) -> crate::clk_env::ClkEnv {
        let clocked = self.clocked.as_ref()?;
        let effective_depth = self
            .regions
            .redirect_depth()
            .unwrap_or_else(|| self.regions.child_depth());
        if effective_depth == 0 {
            None
        } else {
            Some(clocked.open_domains[effective_depth - 1])
        }
    }

    /// Depth of the open region that holds `domain`'s guarded block: the
    /// open block of its parent domain, `0` (the sample loop) for a top-level
    /// domain. Falls back to the innermost open block when the parent is not
    /// open (the block is then reached from within its parent's payload).
    fn parent_block_depth(&self, domain: propagate::ClockDomainId) -> usize {
        let Some(clocked) = self.clocked.as_ref() else {
            return self.regions.child_depth();
        };
        match clocked.domains.get(domain).and_then(|d| d.parent) {
            None => 0,
            Some(parent) => clocked
                .open_domains
                .iter()
                .rposition(|&open| open == parent)
                .map_or_else(|| self.regions.child_depth(), |index| index + 1),
        }
    }

    /// Name of the circular cursor to use for a circular structure lowered in
    /// the current append-target region: the shared
    /// `fIOTA` at the top rate, or the effective domain's `fIOTA_d<i>` inside
    /// a guarded block. Declares the per-domain field and marks its domain so
    /// the block advances the cursor once per fire.
    pub(super) fn active_circular_cursor_name(&mut self) -> String {
        match self.effective_domain() {
            None => "fIOTA".to_owned(),
            Some(domain) => {
                let cursor = {
                    let mut ctx = DelayFirCtx {
                        store: &mut self.store,
                        real_ty: self.real_ty.clone(),
                        types: self.types,
                        struct_declarations: &mut self.sections.struct_declarations,
                        clear_statements: &mut self.sections.clear_statements,
                        clear_init_seen: &mut self.sections.clear_init_seen,
                        next_loop_var_id: &mut self.name_gen.next_loop_var_id,
                        uses_iota: &mut self.uses_iota,
                    };
                    self.domain_counters.declare_retrieve_iota(domain, &mut ctx)
                };
                self.clocked
                    .as_mut()
                    .expect("effective_domain returned Some only for clocked programs")
                    .iota_domains
                    .insert(domain);
                cursor
            }
        }
    }

    /// Inferred clock environment of one prepared node, when known.
    fn clocked_env_of(&self, sig: SigId) -> Option<crate::clk_env::ClkEnv> {
        self.clocked.as_ref()?.envs.env(sig)
    }

    /// Routes the end-of-sample maintenance of every delay line whose carrier
    /// lives inside a clock domain into that domain's guarded block, so it
    /// happens in **fire time**. Called once after delay
    /// planning:
    ///
    /// - `CircularPow2` lines switch from the shared `fIOTA` to the domain's
    ///   per-domain `fIOTA_d<i>` cursor (C++ `declareRetrieveIotaName`),
    ///   advanced once per fire by [`Self::ensure_guarded_block`];
    /// - `IfWrapping` lines are marked inner (so `emit_sample_end_updates`
    ///   skips them at the top level) and their per-line counter advance is
    ///   recorded per domain for the block to emit;
    /// - `Shift` lines are already correct — their shift is emitted inside the
    ///   guarded region during body lowering.
    pub(super) fn assign_clocked_delay_cursors(&mut self) -> Result<(), SignalFirError> {
        use super::super::delay::DelayKind;

        if self.clocked.is_none() {
            return Ok(());
        }
        let mut inner_lines: Vec<(SigId, propagate::ClockDomainId, DelayKind, usize)> = Vec::new();
        for (&(carried, clock_context), info) in self.delay.lines() {
            if let Some(domain) = clock_context {
                inner_lines.push((
                    carried,
                    propagate::ClockDomainId::from_u32(domain),
                    info.strategy.clone(),
                    info.size,
                ));
            }
        }
        for (carried, domain, strategy, size) in inner_lines {
            let clock_context = Some(domain.as_u32());
            self.delay.mark_line_inner(carried, clock_context);
            match strategy {
                DelayKind::Shift => {}
                DelayKind::CircularPow2 => {
                    let cursor = {
                        let mut ctx = DelayFirCtx {
                            store: &mut self.store,
                            real_ty: self.real_ty.clone(),
                            types: self.types,
                            struct_declarations: &mut self.sections.struct_declarations,
                            clear_statements: &mut self.sections.clear_statements,
                            clear_init_seen: &mut self.sections.clear_init_seen,
                            next_loop_var_id: &mut self.name_gen.next_loop_var_id,
                            uses_iota: &mut self.uses_iota,
                        };
                        self.domain_counters.declare_retrieve_iota(domain, &mut ctx)
                    };
                    self.delay.set_line_cursor(carried, clock_context, cursor);
                    self.clocked
                        .as_mut()
                        .expect("clocked state present")
                        .iota_domains
                        .insert(domain);
                }
                DelayKind::IfWrapping { counter_name } => {
                    self.clocked
                        .as_mut()
                        .expect("clocked state present")
                        .domain_ifwrap
                        .entry(domain)
                        .or_default()
                        .push((counter_name, size));
                }
            }
        }
        Ok(())
    }

    /// Lowers `ZeroPad(x, h)` inside a counted upsampling block:
    /// `((loop_idx == bound - 1) ? x : 0)` — the input value is exposed on
    /// the **last** inner iteration only (C++ `generateZeroPad`).
    pub(super) fn lower_zero_pad_clocked(
        &mut self,
        sig: SigId,
        value: SigId,
    ) -> Result<FirId, SignalFirError> {
        let effective_depth = self
            .regions
            .redirect_depth()
            .unwrap_or_else(|| self.regions.child_depth());
        let loop_ctx = self
            .clocked
            .as_ref()
            .and_then(|c| {
                effective_depth
                    .checked_sub(1)
                    .and_then(|index| c.open_loops.get(index))
            })
            .and_then(Clone::clone);
        let Some(loop_ctx) = loop_ctx else {
            return Err(clocked_not_lowered(
                "ZeroPad outside a counted upsampling block (zero-stuffed inputs \
                 are only legal inside integer-clock blocks)",
            ));
        };
        let value_fir = self.lower_signal(value)?;
        let ty = self.signal_fir_type(sig)?;
        let zero = if matches!(ty, FirType::Int32) {
            self.lower_int32_const(0)
        } else {
            self.float_const(0.0)
        };
        let one = self.lower_int32_const(1);
        let mut b = FirBuilder::new(&mut self.store);
        // C++ `generateZeroPad` reads the counted block iterator itself; in
        // FIR that iterator is introduced by `SimpleForLoop`, whose canonical
        // access class is `Loop` rather than an ordinary stack local.
        let idx = b.load_var(loop_ctx.var.clone(), AccessType::Loop, FirType::Int32);
        let last = b.binop(FirBinOp::Sub, loop_ctx.bound, one, FirType::Int32);
        let is_last = b.binop(FirBinOp::Eq, idx, last, FirType::Int32);
        Ok(b.select2(is_last, value_fir, zero, ty))
    }

    /// Reads one registered hold field (`PermVar` outside its block).
    pub(super) fn lower_perm_var_read(&mut self, sig: SigId) -> Result<FirId, SignalFirError> {
        let Some(name) = self
            .clocked
            .as_ref()
            .and_then(|c| c.perm_fields.get(&sig).cloned())
        else {
            return Err(clocked_not_lowered(
                "PermVar hold read before its clocked wrapper block was emitted \
                 (expected Seq(wrapper, hold) shape from propagation)",
            ));
        };
        let ty = self.signal_fir_type(sig)?;
        let mut b = FirBuilder::new(&mut self.store);
        Ok(b.load_var(name, AccessType::Struct, ty))
    }

    /// Emits the guarded block of one `ondemand` wrapper, idempotent.
    ///
    /// Returns a dummy value: the wrapper "returns no expression" (C++);
    /// consumers read the hold fields through `Seq`.
    /// Decodes one OD/US/DS wrapper: its domain kind, the hold outputs, the
    /// clock signal, and the wrapper's clock-domain identity.
    pub(super) fn decode_clocked_wrapper(
        &self,
        wrapper: SigId,
    ) -> Result<
        (
            Vec<SigId>,
            SigId,
            propagate::ClockDomainId,
            propagate::ClockDomainKind,
        ),
        SignalFirError,
    > {
        // ── Decode the wrapper payload ───────────────────────────────────
        let (children, kind): (Vec<SigId>, propagate::ClockDomainKind) =
            match match_sig(self.arena, wrapper) {
                SigMatch::OnDemand(children) => {
                    (children.to_vec(), propagate::ClockDomainKind::OnDemand)
                }
                SigMatch::Upsampling(children) => {
                    (children.to_vec(), propagate::ClockDomainKind::Upsampling)
                }
                SigMatch::Downsampling(children) => {
                    (children.to_vec(), propagate::ClockDomainKind::Downsampling)
                }
                _ => {
                    return Err(clocked_not_lowered(
                        "ensure_guarded_block called on a non-wrapper signal",
                    ));
                }
            };
        let Some((&first, holds)) = children.split_first() else {
            return Err(clocked_not_lowered("clocked wrapper without children"));
        };
        let SigMatch::Clocked(env_tok, clock) = match_sig(self.arena, first) else {
            return Err(clocked_not_lowered(
                "clocked wrapper first child must be Clocked(env, clock)",
            ));
        };
        let SigMatch::ClockEnvToken(domain_id) = match_sig(self.arena, env_tok) else {
            return Err(clocked_not_lowered(
                "clocked wrapper carries a malformed clock-env token",
            ));
        };
        let domain = propagate::ClockDomainId::from_u32(domain_id);

        Ok((holds.to_vec(), clock, domain, kind))
    }

    /// Selects the guard shape from the domain kind and the clock's type:
    /// boolean OD `if`, integer OD / US counted loop, DS modulo.
    pub(super) fn select_guard_shape(
        &self,
        kind: propagate::ClockDomainKind,
        clock: SigId,
        clock_is_int: bool,
    ) -> Result<GuardShape, SignalFirError> {
        // ── Guard shape selection ────────────────────────────────────────
        Ok(match kind {
            propagate::ClockDomainKind::OnDemand => {
                let clock_interval = self
                    .sig_types
                    .get(&clock)
                    .map(sigtype::SigType::interval)
                    .ok_or_else(|| clocked_not_lowered("clock signal has no type annotation"))?;
                let boolean = clock_interval.is_valid()
                    && clock_interval.lo() >= 0.0
                    && clock_interval.hi() <= 1.0;
                if boolean {
                    GuardShape::BoolIf
                } else if clock_is_int {
                    GuardShape::CountedLoop
                } else {
                    return Err(clocked_not_lowered(
                        "ondemand with a real-valued non-boolean clock is not supported \
                         (use a boolean gate or an integer repetition count)",
                    ));
                }
            }
            propagate::ClockDomainKind::Upsampling => {
                if !clock_is_int {
                    return Err(clocked_not_lowered(
                        "upsampling requires an integer clock (inner iteration count)",
                    ));
                }
                GuardShape::CountedLoop
            }
            propagate::ClockDomainKind::Downsampling => {
                if !clock_is_int {
                    return Err(clocked_not_lowered(
                        "downsampling requires an integer clock (decimation factor)",
                    ));
                }
                GuardShape::DsModulo
            }
        })
    }

    /// Emits the guard precondition in the outer region: the lowered clock,
    /// the boolean/modulo condition when one exists, and the counted-loop
    /// context when the shape is a loop.
    fn emit_guard_precondition(
        &mut self,
        shape: &GuardShape,
        clock: SigId,
        clock_is_int: bool,
        domain: propagate::ClockDomainId,
    ) -> Result<(FirId, Option<FirId>, Option<LoopCtx>), SignalFirError> {
        // ── Clock and guard precondition (outer region) ──────────────────
        let clock_fir = self.lower_signal(clock)?;
        let guard_cond = match shape {
            GuardShape::BoolIf => {
                let zero = if clock_is_int {
                    self.lower_int32_const(0)
                } else {
                    self.float_const(0.0)
                };
                let mut b = FirBuilder::new(&mut self.store);
                Some(b.binop(FirBinOp::Ne, clock_fir, zero, FirType::Int32))
            }
            GuardShape::CountedLoop => None,
            GuardShape::DsModulo => {
                // C++ declareRetrieveDSName: per-domain modulo counter,
                // fires when the counter is 0.
                let counter = {
                    let mut ctx = DelayFirCtx {
                        store: &mut self.store,
                        real_ty: self.real_ty.clone(),
                        types: self.types,
                        struct_declarations: &mut self.sections.struct_declarations,
                        clear_statements: &mut self.sections.clear_statements,
                        clear_init_seen: &mut self.sections.clear_init_seen,
                        next_loop_var_id: &mut self.name_gen.next_loop_var_id,
                        uses_iota: &mut self.uses_iota,
                    };
                    self.domain_counters
                        .declare_retrieve_ds_counter(domain, &mut ctx)
                };
                let zero = self.lower_int32_const(0);
                let mut b = FirBuilder::new(&mut self.store);
                let counter_value = b.load_var(counter, AccessType::Struct, FirType::Int32);
                Some(b.binop(FirBinOp::Eq, counter_value, zero, FirType::Int32))
            }
        };
        let loop_ctx = match shape {
            GuardShape::CountedLoop => Some(LoopCtx {
                var: self.fresh_loop_var("lOd"),
                bound: clock_fir,
            }),
            GuardShape::BoolIf | GuardShape::DsModulo => None,
        };

        Ok((clock_fir, guard_cond, loop_ctx))
    }

    /// Declares one persistent zero-cleared `fPerm<i>` hold field per wrapper
    /// output and returns `(held value, field name)` pairs.
    fn declare_hold_fields(
        &mut self,
        holds: &[SigId],
    ) -> Result<Vec<(SigId, String)>, SignalFirError> {
        // ── Hold fields: persistent struct fields cleared to 0 ───────────
        let mut hold_stores: Vec<(SigId, String)> = Vec::with_capacity(holds.len());
        for &hold in holds {
            let SigMatch::PermVar(inner) = match_sig(self.arena, hold) else {
                return Err(clocked_not_lowered(
                    "clocked wrapper output is not a PermVar hold",
                ));
            };
            let ty = self.signal_fir_type(hold)?;
            let clocked_state = self
                .clocked
                .as_mut()
                .expect("guarded blocks only emitted for clocked programs");
            let name = format!("fPerm{}", clocked_state.next_perm_id);
            clocked_state.next_perm_id += 1;
            clocked_state.perm_fields.insert(hold, name.clone());
            let is_int = matches!(ty, FirType::Int32);
            let decl = {
                let mut b = FirBuilder::new(&mut self.store);
                b.declare_var(name.clone(), ty, AccessType::Struct, None)
            };
            self.sections.struct_declarations.push(decl);
            if self.sections.clear_init_seen.insert(name.clone()) {
                let zero = if is_int {
                    self.lower_int32_const(0)
                } else {
                    self.float_const(0.0)
                };
                let mut b = FirBuilder::new(&mut self.store);
                let clear = b.store_var(name.clone(), AccessType::Struct, zero);
                self.sections.clear_statements.push(clear);
            }
            hold_stores.push((inner, name));
        }

        Ok(hold_stores)
    }

    /// Lowers the wrapper's scheduled subgraph and hold stores inside a
    /// child region (fire time), then appends the per-domain cursor and
    /// inner `IfWrapping` counter advances to the block's sample-end phase.
    fn lower_guarded_body(
        &mut self,
        wrapper: SigId,
        domain: propagate::ClockDomainId,
        parent_depth: usize,
        loop_ctx: Option<LoopCtx>,
        hold_stores: &[(SigId, String)],
    ) -> Result<super::region::RegionPhases, SignalFirError> {
        // ── Body: lower the held values inside the child region ──────────
        // Its cache scope hangs under the region of its parent domain, which
        // is not the innermost open block when this block is reached from an
        // unrelated domain's payload (see `RegionCache`).
        self.regions.open_child();
        self.cache.open_child_under(parent_depth);
        {
            let clocked_state = self.clocked.as_mut().expect("clocked state present");
            clocked_state.open_domains.push(domain);
            clocked_state.open_loops.push(loop_ctx.clone());
            clocked_state.lazy_prologues.push(LazyPrologue::default());
        }
        let prev_redirect = self.regions.set_redirect(None);

        let mut body_result: Result<(), SignalFirError> = Ok(());
        if let Err(error) = self.lower_scheduled_graph(crate::hgraph::GraphKey::Wrapper(wrapper)) {
            body_result = Err(error);
        }
        for (value, field) in hold_stores.iter() {
            if body_result.is_err() {
                break;
            }
            // Propagation wraps every held value as Clocked(env, v); the
            // payload must be emitted in this guarded block, even when the
            // payload itself is inferred at an ancestor clock environment.
            let lowered = match match_sig(self.arena, *value) {
                SigMatch::Clocked(_, payload) => self.lower_clocked_payload(payload),
                _ => self.lower_signal(*value),
            };
            let lowered = match lowered {
                Ok(id) => id,
                Err(err) => {
                    body_result = Err(err);
                    break;
                }
            };
            let store_stmt = {
                let mut b = FirBuilder::new(&mut self.store);
                b.store_var(field.clone(), AccessType::Struct, lowered)
            };
            self.regions.current_phases_mut().immediate.push(store_stmt);
        }

        {
            let clocked_state = self.clocked.as_mut().expect("clocked state present");
            clocked_state.open_domains.pop();
            clocked_state.open_loops.pop();
        }
        let lazy = self
            .clocked
            .as_mut()
            .expect("clocked state present")
            .lazy_prologues
            .pop()
            .expect("lazy prologue pushed with its block");
        let mut body_phases = self.regions.close_child();
        if let Some(prologue) = self.emit_lazy_prologue(lazy, &mut body_phases) {
            body_phases.immediate.insert(0, prologue);
        }
        self.cache.close_child();
        self.regions.set_redirect(prev_redirect);
        body_result?;

        // Per-domain circular cursor: advance once per fire, after all
        // reads/writes of this tick (block sample-end phase).
        if self
            .clocked
            .as_ref()
            .is_some_and(|c| c.iota_domains.contains(&domain))
        {
            let cursor = self
                .domain_counters
                .iota_name(domain)
                .expect("per-domain cursor declared during delay-cursor assignment")
                .to_owned();
            let bump = DomainCounters::emit_increment(&mut self.store, &cursor);
            body_phases.sample_end.push(bump);
        }

        // Inner `IfWrapping` delay-line counters: advance once per fire, in
        // the block sample-end phase (they were skipped at the top level).
        let ifwrap = self
            .clocked
            .as_ref()
            .and_then(|c| c.domain_ifwrap.get(&domain))
            .cloned()
            .unwrap_or_default();
        for (counter_name, size) in ifwrap {
            let advance =
                super::super::delay::emit_if_wrapping_advance(&mut self.store, &counter_name, size);
            body_phases.sample_end.push(advance);
        }

        Ok(body_phases)
    }

    /// Index (into `open_domains`) of the block whose lazy prologue receives
    /// the `Block` value `sig` lowered now: the effective block, or the
    /// nearest block around it, that is a boolean `ondemand` guard, when
    /// control is internal and only one block's payload reaches `sig`
    /// (`PlacementInfo::guard_exclusive`). `None` keeps the hoisting.
    ///
    /// The search goes outwards because the operands of `sig` may already be
    /// lazy in that outer guard: hoisted before the loop from a counted or
    /// decimated block nested in it, `sig` would read them before they exist.
    /// It follows the scopes `sig`'s operands are visible from
    /// ([`super::region::RegionCache::parent_of`]), not the opening order.
    pub(super) fn lazy_block_slot(&self, sig: SigId) -> Option<usize> {
        if self.control_rate_mode.is_external() || !self.placement.guard_exclusive.contains(&sig) {
            return None;
        }
        let clocked = self.clocked.as_ref()?;
        let mut depth = self.regions.effective_depth();
        while let Some(slot) = depth.checked_sub(1) {
            let domain = *clocked.open_domains.get(slot)?;
            let bool_guard = clocked.open_loops.get(slot)?.is_none()
                && clocked
                    .domains
                    .get(domain)
                    .is_some_and(|d| matches!(d.kind, propagate::ClockDomainKind::OnDemand));
            if bool_guard {
                return Some(slot);
            }
            depth = self.cache.parent_of(depth)?;
        }
        None
    }

    /// Queues `sig`'s value in the lazy prologue of block `slot` and returns
    /// its read; [`Self::emit_lazy_prologue`] decides where it is declared.
    pub(super) fn materialize_lazy_block(
        &mut self,
        sig: SigId,
        value: FirId,
        slot: usize,
    ) -> FirId {
        let typ = self
            .store
            .value_type(value)
            .unwrap_or_else(|| self.real_ty());
        let zero = self
            .zero_value_for_signal(sig)
            .unwrap_or_else(|_| self.float_const(0.0));
        let n = self.name_gen.slow_od_counter;
        self.name_gen.slow_od_counter += 1;
        let is_int = matches!(typ, FirType::Int32 | FirType::Int64 | FirType::Bool);
        let name = format!("{}SlowOD{n}", if is_int { "i" } else { "f" });
        let needs_flag = self
            .clocked
            .as_ref()
            .is_some_and(|c| c.lazy_prologues[slot].flag.is_none());
        let mut b = FirBuilder::new(&mut self.store);
        let read = b.load_var(&name, AccessType::Stack, typ.clone());
        let flag_decl = needs_flag.then(|| {
            let flag = format!("iSlowODDone{n}");
            let zero = b.int32(0);
            (
                b.declare_var(&flag, FirType::Int32, AccessType::Stack, Some(zero)),
                flag,
            )
        });
        let prologue = &mut self
            .clocked
            .as_mut()
            .expect("lazy_block_slot found a clocked block")
            .lazy_prologues[slot];
        if let Some((flag_decl, flag)) = flag_decl {
            prologue.flag = Some(flag);
            self.sections.push_externalizable_control(flag_decl);
        }
        prologue.values.push(LazyValue {
            name,
            typ,
            zero,
            value,
        });
        read
    }

    /// `if (flag == 0) { values…; holds…; flag = 1; }`, or `None` for an
    /// empty prologue.
    ///
    /// A hold store of the guard (`fPerm<i> = {f|i}SlowOD<k>;`, at the top of
    /// its `immediate` phase) moves into the prologue when nothing else in the
    /// guard reads or writes the field: the value is constant within the block,
    /// so the field already holds it at the later fires of that block. A value
    /// the rest of the guard (`body`) still reads is then declared, zeroed,
    /// before the loop and stored here; any other value is a local of the
    /// prologue, which keeps it from being live across the sample loop.
    fn emit_lazy_prologue(
        &mut self,
        lazy: LazyPrologue,
        body: &mut super::region::RegionPhases,
    ) -> Option<FirId> {
        let flag = lazy.flag?;
        let lazy_names: HashSet<&str> = lazy.values.iter().map(|v| v.name.as_str()).collect();
        // Hold stores of a lazy value: (position in `immediate`, field, value).
        let holds: Vec<(usize, String, String)> = body
            .immediate
            .iter()
            .enumerate()
            .filter_map(|(at, &id)| {
                let fir::FirMatch::StoreVar {
                    name: field,
                    access: AccessType::Struct,
                    value,
                } = fir::match_fir(&self.store, id)
                else {
                    return None;
                };
                match fir::match_fir(&self.store, value) {
                    fir::FirMatch::LoadVar {
                        name,
                        access: AccessType::Stack,
                        ..
                    } if lazy_names.contains(name.as_str()) => Some((at, field, name)),
                    _ => None,
                }
            })
            .collect();
        // Names read and written by the rest of the guard. The FIR store
        // shares nodes: walk each one once.
        let hold_at: HashSet<usize> = holds.iter().map(|(at, ..)| *at).collect();
        let mut read = HashSet::new();
        let mut written = HashSet::new();
        let mut seen = HashSet::new();
        let mut pending: Vec<FirId> = body
            .immediate
            .iter()
            .enumerate()
            .filter(|(at, _)| !hold_at.contains(at))
            .map(|(_, &id)| id)
            .chain(body.post_output.iter().copied())
            .chain(body.sample_end.iter().copied())
            .collect();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            match fir::match_fir(&self.store, id) {
                fir::FirMatch::LoadVar { name, .. }
                | fir::FirMatch::LoadVarAddress { name, .. } => {
                    read.insert(name);
                }
                fir::FirMatch::StoreVar { name, .. } => {
                    written.insert(name);
                }
                _ => {}
            }
            pending.extend(fir::fir_match_children(&self.store, id));
        }
        let mut held_fields: HashMap<&str, usize> = HashMap::new();
        for (_, field, _) in &holds {
            *held_fields.entry(field.as_str()).or_default() += 1;
        }
        let (moved, kept): (Vec<_>, Vec<_>) = holds.iter().partition(|(_, field, _)| {
            !read.contains(field) && !written.contains(field) && held_fields[field.as_str()] == 1
        });
        // A hold store that stays reads its value after the prologue.
        let mut read_after: HashSet<String> = read;
        read_after.extend(kept.iter().map(|(_, _, value)| value.clone()));
        let moved_at: HashSet<usize> = moved.iter().map(|(at, ..)| *at).collect();
        let moved_stores: Vec<FirId> = moved.iter().map(|(at, ..)| body.immediate[*at]).collect();
        let mut at = 0;
        body.immediate.retain(|_| {
            at += 1;
            !moved_at.contains(&(at - 1))
        });

        let mut stmts = Vec::with_capacity(lazy.values.len() + moved_stores.len() + 1);
        for LazyValue {
            name,
            typ,
            zero,
            value,
        } in lazy.values
        {
            let mut b = FirBuilder::new(&mut self.store);
            if read_after.contains(&name) {
                let decl = b.declare_var(&name, typ, AccessType::Stack, Some(zero));
                stmts.push(b.store_var(&name, AccessType::Stack, value));
                self.sections.push_externalizable_control(decl);
            } else {
                stmts.push(b.declare_var(&name, typ, AccessType::Stack, Some(value)));
            }
        }
        stmts.extend(moved_stores);
        let mut b = FirBuilder::new(&mut self.store);
        let now = b.load_var(&flag, AccessType::Stack, FirType::Int32);
        let zero = b.int32(0);
        let cond = b.binop(FirBinOp::Eq, now, zero, FirType::Int32);
        let one = b.int32(1);
        stmts.push(b.store_var(&flag, AccessType::Stack, one));
        let then_block = b.block(&stmts);
        Some(b.if_(cond, then_block, None))
    }

    pub(super) fn ensure_guarded_block(&mut self, wrapper: SigId) -> Result<FirId, SignalFirError> {
        let dummy = self.lower_int32_const(0);
        if self
            .clocked
            .as_ref()
            .is_some_and(|c| c.emitted_blocks.contains(&wrapper))
        {
            return Ok(dummy);
        }

        let (holds, clock, domain, kind) = self.decode_clocked_wrapper(wrapper)?;
        // The block belongs to its parent domain's region, which is not the
        // innermost open block when the block is reached from an unrelated
        // domain's payload: its clock is computed there, its body sees only
        // that region's values, and its guard is emitted there.
        let parent_depth = self.parent_block_depth(domain);
        let previous_redirect = self.regions.set_redirect(Some(parent_depth));
        let built = self.build_guarded_block(wrapper, holds, clock, domain, kind, parent_depth);
        self.regions.set_redirect(previous_redirect);
        built?;

        self.clocked
            .as_mut()
            .expect("clocked state present")
            .emitted_blocks
            .insert(wrapper);
        Ok(dummy)
    }

    /// Precondition, hold fields, body and guard of one wrapper's block, with
    /// the append surface set to its parent region by `ensure_guarded_block`.
    fn build_guarded_block(
        &mut self,
        wrapper: SigId,
        holds: Vec<SigId>,
        clock: SigId,
        domain: propagate::ClockDomainId,
        kind: propagate::ClockDomainKind,
        parent_depth: usize,
    ) -> Result<(), SignalFirError> {
        let clock_is_int = self.is_int_signal(clock);
        let shape = self.select_guard_shape(kind, clock, clock_is_int)?;
        let (clock_fir, guard_cond, loop_ctx) =
            self.emit_guard_precondition(&shape, clock, clock_is_int, domain)?;
        let hold_stores = self.declare_hold_fields(&holds)?;
        let body_phases = self.lower_guarded_body(
            wrapper,
            domain,
            parent_depth,
            loop_ctx.clone(),
            &hold_stores,
        )?;

        // ── Wrap the body in the guard and append to the outer region ────
        let body_stmts = body_phases.flattened();
        let guard = {
            let mut b = FirBuilder::new(&mut self.store);
            let block = b.block(&body_stmts);
            match (&shape, guard_cond, &loop_ctx) {
                (GuardShape::BoolIf | GuardShape::DsModulo, Some(cond), _) => {
                    b.if_(cond, block, None)
                }
                (GuardShape::CountedLoop, _, Some(ctx)) => {
                    b.simple_for_loop(ctx.var.clone(), ctx.bound, block, false)
                }
                _ => unreachable!("guard shape and condition are built together"),
            }
        };
        self.regions.current_phases_mut().immediate.push(guard);
        if matches!(shape, GuardShape::DsModulo) {
            // Post-code, every outer tick: counter = (counter + 1) % clock.
            let counter = self
                .domain_counters
                .ds_counter_name(domain)
                .expect("DS counter declared above")
                .to_owned();
            let bump =
                DomainCounters::emit_wrapping_increment(&mut self.store, &counter, clock_fir);
            self.regions.current_phases_mut().immediate.push(bump);
        }
        Ok(())
    }
}
