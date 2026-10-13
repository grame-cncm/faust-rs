//! Central `lower_signal` dispatcher and leaf signal lowering.
//!
//! The [`SignalToFirLower::lower_signal`] method defined here is the single
//! recursive entry point for the signal-to-FIR traversal.  It dispatches on
//! the signal-tree shape via `match_sig` and delegates each case to a
//! specialised helper: constants, inputs, delay chains, casts, BinOps, math
//! functions, FFI calls, and recursion projections.
//!
//! Results are memoized in [`SignalToFirLower::cache`] for DAG sharing.
use crate::signal_fir::FirId;
use crate::signal_fir::FirType;
use crate::signal_fir::SigId;
use crate::signal_fir::SignalFirError;
use crate::signal_fir::SignalFirErrorCode;
use crate::signal_fir::module::AccessType;
use crate::signal_fir::module::BargraphType;
use crate::signal_fir::module::ButtonType;
use crate::signal_fir::module::DelayLoweringCtx;
use crate::signal_fir::module::FirBinOp;
use crate::signal_fir::module::FirBuilder;
use crate::signal_fir::module::FirMathOp;
use crate::signal_fir::module::ForeignFunProto;
use crate::signal_fir::module::SigMatch;
use crate::signal_fir::module::SignalToFirLower;
use crate::signal_fir::module::SliderType;
use crate::signal_fir::module::Variability;
use crate::signal_fir::module::delay_size_for_amount;
use crate::signal_fir::module::dump_sig_readable;
use crate::signal_fir::module::emit_delay1_for_line;
use crate::signal_fir::module::emit_fixed_delay_for_line;
use crate::signal_fir::module::list_to_vec;
use crate::signal_fir::module::match_ffunction_node;
use crate::signal_fir::module::match_sig;
use crate::signal_fir::module::region;
use crate::signal_fir::module::tree_to_int;
use crate::signal_fir::module::tree_to_str;
use crate::signal_fir::placement::Bucket;
use crate::signal_fir::placement::is_trivial_fir;
use crate::signal_fir::recursion::RecursionStorageStrategy;

impl<'a> SignalToFirLower<'a> {
    /// Lowers every node owned by one hierarchical graph in the accepted
    /// dependencies-first order. Recursive calls remain responsible for
    /// expression construction, while the previsit fixes the order in which
    /// independent nodes first enter the region-local caches and statements.
    pub(super) fn lower_scheduled_graph(
        &mut self,
        key: crate::hgraph::GraphKey,
    ) -> Result<(), SignalFirError> {
        let schedule = self
            .scalar_schedule
            .as_ref()
            .and_then(|schedule| schedule.schedule(key))
            .unwrap_or(&[])
            .to_vec();
        for sig in schedule {
            if self.fixed_ad_internal_signals.contains(&sig)
                || matches!(
                    match_sig(self.arena, sig),
                    SigMatch::BlockReverseAD { .. } | SigMatch::ReverseTimeRec(_)
                )
            {
                continue;
            }
            if matches!(
                key,
                crate::hgraph::GraphKey::Control | crate::hgraph::GraphKey::Top
            ) && self.clocked_payload_signals.contains(&sig)
            {
                continue;
            }
            if matches!(key, crate::hgraph::GraphKey::Wrapper(_))
                && self.clocked_payload_signals.contains(&sig)
            {
                let payload = match match_sig(self.arena, sig) {
                    SigMatch::Clocked(_, payload) => payload,
                    _ => sig,
                };
                let _ = self.lower_clocked_payload(payload)?;
            } else {
                let _ = self.lower_signal(sig)?;
            }
        }
        Ok(())
    }

    /// Central dispatcher: lowers one signal node to a FIR value expression.
    ///
    /// Results are memoized in [`Self::cache`] for DAG sharing.  As a side
    /// effect, successful lowering may append declarations and assignments to
    /// lifecycle section accumulators (e.g. sample-loop phase statements,
    /// state declarations to
    /// [`Self::sections`]).
    ///
    /// Returns a typed `FRS-SFIR-*` error for unsupported signal families.
    /// The structured rejection for clocked machinery reached without an
    /// active clocked-lowering state (the guarded arms above require
    /// `self.clocked`), so no clocked program falls into the generic
    /// `FRS-SFIR-0004` bucket or panics.
    fn clocked_machinery_rejection(&self, sig: SigId) -> SignalFirError {
        let construct = match match_sig(self.arena, sig) {
            SigMatch::OnDemand(_) => "ondemand",
            SigMatch::Upsampling(_) => "upsampling",
            SigMatch::Downsampling(_) => "downsampling",
            SigMatch::Clocked(_, _) => "clocked wrapper",
            SigMatch::ClockEnvToken(_) => "clock-env token",
            SigMatch::Seq(_, _) => "clocked sequencing (Seq)",
            SigMatch::TempVar(_) => "clock-boundary input (TempVar)",
            SigMatch::PermVar(_) => "clock-boundary output (PermVar)",
            _ => "zero-padded upsampling input (ZeroPad)",
        };
        SignalFirError::new(
            SignalFirErrorCode::ClockedNotLowered,
            format!(
                "{construct} is not lowered to FIR yet: the clock-domain \
                         back half (inference, guarded blocks, per-domain local \
                 time — roadmap P1–P3) has not been ported"
            ),
        )
        .at_signal(sig)
    }

    /// Variability-driven placement (Phase 1).
    ///
    /// Non-trivial expressions whose variability is slower than sample
    /// rate are hoisted into the appropriate execution-tier bucket:
    ///   Konst → constants_statements (instanceConstants, once at init)
    ///   Block → control_statements   (compute preamble, once per call)
    ///   Samp  → shared nodes are materialized at their Hsched position
    ///
    /// To avoid creating unnecessary temporaries for intermediate
    /// sub-expressions, only nodes referenced ≥ 2 times in the signal
    /// DAG are materialized into named variables (`iConst*`/`fConst*`,
    /// `iSlow*`/`fSlow*`).
    /// Single-use nodes at the same variability tier stay inline inside
    /// their parent's expression.  This matches C++ Faust behavior
    /// where compound expressions like `fConst6 * cos(fConst7 * fSlow2)`
    /// are emitted as one variable instead of three.
    ///
    /// However, at a **variability boundary** (Block→Samp or
    /// Konst→Block/Samp), even single-use nodes must be materialized
    /// to ensure they execute in the correct bucket.  Without this,
    /// a single-use Block-rate sub-expression of a Samp parent would
    /// be inlined into the per-sample loop body, re-evaluated every
    /// sample.
    ///
    /// Guards:
    /// - Trivial nodes (literals, loads) are never hoisted — they are
    ///   free to duplicate and hoisting them wastes a variable name.
    ///   Exception: an escaping `Konst` signal lowered to a load of an
    ///   init-local constant, which does not exist outside
    ///   `instanceConstants` (see `reads_init_local_constant`).
    /// - Recursive projections must stay in the sample loop; the type
    ///   system ensures they are always Samp, but the guard is kept as
    ///   a defensive check.
    /// - SIGWRTBL nodes: the type system assigns Konst variability
    ///   (from `make_table_type`) reflecting the static table content,
    ///   but `lower_wrtbl` returns the write signal's value which may
    ///   reference Samp-rate state (e.g. `iWave*` cycling counters).
    ///   Hoisting would place `LoadVar("iWave*")` inside
    ///   `instanceConstants`, before `instanceClear` has initialized it.
    fn place_by_variability(&mut self, sig: SigId, lowered: FirId) -> FirId {
        let sig_shared = self
            .placement
            .sig_ref_counts
            .get(&sig)
            .copied()
            .unwrap_or(0)
            >= 2;
        let at_boundary = self.placement.sig_at_boundary.contains(&sig);
        // A trivial load of an init-local `fConst*` is not free to duplicate
        // outside `instanceConstants`: an escaping `Konst` signal lowered to
        // one (`pow(x, 1)` → `x`) still gets its struct field.
        let hoistable = !is_trivial_fir(&self.store, lowered)
            || (self.konst_escapes(sig) && self.reads_init_local_constant(lowered));
        if hoistable
            && !self.is_recursive_projection(sig)
            && !matches!(match_sig(self.arena, sig), SigMatch::WrTbl(..))
            && (sig_shared || at_boundary)
        {
            match self.variability_of(sig) {
                Some(Variability::Konst) => {
                    self.materialize_in_bucket(sig, lowered, Bucket::Constants)
                }
                Some(Variability::Block) => match self.lazy_block_slot(sig) {
                    Some(slot) => self.materialize_lazy_block(sig, lowered, slot),
                    None => self.materialize_in_bucket(sig, lowered, Bucket::Control),
                },
                Some(Variability::Samp) if self.scalar_schedule.is_some() => {
                    self.materialize_scheduled_sample(lowered)
                }
                _ => lowered,
            }
        } else {
            lowered
        }
    }

    pub(super) fn lower_signal(&mut self, sig: SigId) -> Result<FirId, SignalFirError> {
        if let Some(id) = self.cache.get_at(self.regions.effective_depth(), sig) {
            return Ok(id);
        }

        // Clocked emission: a signal computed in a strict-ancestor clock
        // domain must have its statements placed in the ancestor's region,
        // even while a guarded block is open (see `clocked.rs`). The
        // recursive re-entry cannot loop: with the redirection installed,
        // the effective domain equals the signal's domain.
        if !self.suppress_clocked_redirect
            && let Some(depth) = self.clocked_redirect_target(sig)
        {
            let previous = self.regions.set_redirect(Some(depth));
            let result = self.lower_signal(sig);
            self.regions.set_redirect(previous);
            return result;
        }

        let lowered = match match_sig(self.arena, sig) {
            SigMatch::Int(value) => self.lower_int32_const(value),
            SigMatch::Int64(value) => FirBuilder::new(&mut self.store).int64(value),
            // Real constant: emitted at internal precision (Float32 or Float64).
            SigMatch::Real(value) => self.float_const(value),
            SigMatch::Input(index) => self.lower_input(index)?,
            SigMatch::Output(_, inner) => self.lower_signal(inner)?,
            SigMatch::Delay1(value) => {
                // Recursion delay chains that ultimately read from an active
                // recursion carrier are lowered through that carrier directly.
                // Standalone Delay1 nodes keep using the dedicated fast path
                // when the shift strategy is enabled.
                if self.resolve_recursion_delay_ref(value)?.is_none()
                    && self.delay.max_copy_delay() >= 1
                {
                    self.lower_shift_delay1(sig, value)?
                } else {
                    let init = self.zero_value_for_signal(sig)?;
                    self.lower_delay_state(sig, value, init)?
                }
            }
            SigMatch::Delay(value, amount) => self.lower_delay(sig, value, amount)?,
            SigMatch::Prefix(init_sig, value) => {
                let init = self.initial_state_from_signal(init_sig);
                self.lower_delay_state(sig, value, init)?
            }
            SigMatch::IntCast(value) => self.lower_cast(FirType::Int32, value)?,
            // BitCast reinterprets a real of the internal precision as the
            // integer of its width (`-ftz 2`); FloatCast converts to the
            // internal real type, not to FaustFloat.
            SigMatch::BitCast(value) => self.lower_bitcast(sig, value)?,
            SigMatch::FloatCast(value) => self.lower_cast(self.real_ty(), value)?,
            SigMatch::Select2(cond, else_value, then_value) => {
                self.lower_select2(sig, cond, then_value, else_value)?
            }
            SigMatch::Proj(index, group) => self.lower_proj(sig, index, group)?,
            SigMatch::BinOp(op, lhs, rhs) => self.lower_binop(sig, op, lhs, rhs)?,
            SigMatch::Pow(lhs, rhs) => self.lower_pow(sig, lhs, rhs)?,
            SigMatch::Min(lhs, rhs) => self.lower_minmax(sig, lhs, rhs, true)?,
            SigMatch::Max(lhs, rhs) => self.lower_minmax(sig, lhs, rhs, false)?,
            SigMatch::Sin(value) => self.lower_math1(FirMathOp::Sin, value)?,
            SigMatch::Cos(value) => self.lower_math1(FirMathOp::Cos, value)?,
            SigMatch::Acos(value) => self.lower_math1(FirMathOp::Acos, value)?,
            SigMatch::Asin(value) => self.lower_math1(FirMathOp::Asin, value)?,
            SigMatch::Atan(value) => self.lower_math1(FirMathOp::Atan, value)?,
            SigMatch::Atan2(lhs, rhs) => self.lower_math2(FirMathOp::Atan2, lhs, rhs)?,
            SigMatch::Tan(value) => self.lower_math1(FirMathOp::Tan, value)?,
            SigMatch::Exp(value) => self.lower_math1(FirMathOp::Exp, value)?,
            SigMatch::Exp10(value) => self.lower_math1(FirMathOp::Exp10, value)?,
            SigMatch::Log(value) => self.lower_math1(FirMathOp::Log, value)?,
            SigMatch::Log10(value) => self.lower_math1(FirMathOp::Log10, value)?,
            SigMatch::Sqrt(value) => self.lower_math1(FirMathOp::Sqrt, value)?,
            SigMatch::Abs(value) => self.lower_abs(sig, value)?,
            SigMatch::Fmod(lhs, rhs) => self.lower_math2(FirMathOp::Fmod, lhs, rhs)?,
            SigMatch::Remainder(lhs, rhs) => self.lower_math2(FirMathOp::Remainder, lhs, rhs)?,
            SigMatch::Floor(value) => self.lower_math1(FirMathOp::Floor, value)?,
            SigMatch::Ceil(value) => self.lower_math1(FirMathOp::Ceil, value)?,
            SigMatch::Rint(value) => self.lower_math1(FirMathOp::Rint, value)?,
            SigMatch::Round(value) => self.lower_math1(FirMathOp::Round, value)?,
            SigMatch::Lowest(value) => self.lower_signal(value)?,
            SigMatch::Highest(value) => self.lower_signal(value)?,
            SigMatch::FConst(kind, name, file) => self.lower_fconst(sig, kind, name, file)?,
            SigMatch::RdTbl(tbl, ridx) => self.lower_rdtbl(sig, tbl, ridx)?,
            SigMatch::WrTbl(size, generator, widx, wsig) => {
                self.lower_wrtbl(sig, size, generator, widx, wsig)?
            }
            SigMatch::Waveform(values) => self.lower_waveform(sig, values)?,
            SigMatch::Button(control) => self.lower_button(control, ButtonType::Button)?,
            SigMatch::Checkbox(control) => self.lower_button(control, ButtonType::Checkbox)?,
            SigMatch::VSlider(control) => self.lower_slider(control, SliderType::Vertical)?,
            SigMatch::HSlider(control) => self.lower_slider(control, SliderType::Horizontal)?,
            SigMatch::NumEntry(control) => self.lower_slider(control, SliderType::NumEntry)?,
            SigMatch::VBargraph(control, value) => {
                self.lower_bargraph(control, value, BargraphType::Vertical)?
            }
            SigMatch::HBargraph(control, value) => {
                self.lower_bargraph(control, value, BargraphType::Horizontal)?
            }
            SigMatch::Attach(lhs, rhs) => {
                let _ = self.lower_signal(rhs)?;
                self.lower_signal(lhs)?
            }
            SigMatch::Enable(lhs, rhs) => {
                let zero = self.zero_value_for_signal(sig)?;
                let lhs = self.lower_signal(lhs)?;
                let cond = self.lower_signal(rhs)?;
                let real_ty = self.signal_fir_type(sig)?;
                let mut b = FirBuilder::new(&mut self.store);
                b.select2(cond, lhs, zero, real_ty)
            }
            SigMatch::Control(lhs, rhs) => {
                let _ = self.lower_signal(rhs)?;
                self.lower_signal(lhs)?
            }
            SigMatch::FFun(ff, largs) => self.lower_ffun(sig, ff, largs)?,
            SigMatch::FVar(kind, name, file) => self.lower_fvar(sig, kind, name, file)?,
            SigMatch::Soundfile(control) => self.lower_soundfile(control)?,
            SigMatch::SoundfileLength(sf, part) => self.lower_soundfile_length(sf, part)?,
            SigMatch::SoundfileRate(sf, part) => self.lower_soundfile_rate(sf, part)?,
            SigMatch::SoundfileBuffer(sf, chan, part, ridx) => {
                self.lower_soundfile_buffer(sig, sf, chan, part, ridx)?
            }
            // Clocked machinery under an active clocked-lowering state
            // (see `clocked.rs`):
            // `Seq(od, y)` compiles the block then reads the hold;
            // `Clocked`/`TempVar` are annotations/snapshots (passthrough);
            // `PermVar` reads its registered hold field; `OnDemand` emits
            // the guarded block.
            SigMatch::Seq(x, y) if self.clocked.is_some() => {
                let _ = self.lower_signal(x)?;
                self.lower_signal(y)?
            }
            SigMatch::Clocked(_, inner) if self.clocked.is_some() => self.lower_signal(inner)?,
            SigMatch::TempVar(inner) if self.clocked.is_some() => {
                if self.suppress_clocked_redirect {
                    self.lower_clocked_temp_var(inner)?
                } else {
                    self.lower_signal(inner)?
                }
            }
            SigMatch::PermVar(_) if self.clocked.is_some() => self.lower_perm_var_read(sig)?,
            SigMatch::ZeroPad(value, _) if self.clocked.is_some() => {
                self.lower_zero_pad_clocked(sig, value)?
            }
            SigMatch::OnDemand(_) | SigMatch::Upsampling(_) | SigMatch::Downsampling(_)
                if self.clocked.is_some() =>
            {
                self.ensure_guarded_block(sig)?
            }
            SigMatch::OnDemand(_)
            | SigMatch::Upsampling(_)
            | SigMatch::Downsampling(_)
            | SigMatch::Clocked(_, _)
            | SigMatch::ClockEnvToken(_)
            | SigMatch::Seq(_, _)
            | SigMatch::TempVar(_)
            | SigMatch::PermVar(_)
            | SigMatch::ZeroPad(_, _) => return Err(self.clocked_machinery_rejection(sig)),
            SigMatch::SerializeOut(children) => {
                let children = children.to_vec();
                self.lower_serialize_out(sig, &children)?
            }
            SigMatch::NFFun(index, ff, largs) => self.lower_nffun_output(sig, index, ff, largs)?,
            other => {
                return Err(SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    format!(
                        "unsupported signal node in Step 2C: {other:?} (expr={})",
                        dump_sig_readable(self.arena, sig)
                    ),
                )
                .at_signal(sig));
            }
        };

        let lowered = self.place_by_variability(sig, lowered);

        if !self.is_recursive_projection(sig) {
            // First materialization of `sig`: the sole cache-insertion site
            // and therefore the exact schedule-conformance trace compared with the
            // selected Hsched (`crate::signal_fir::shadow`).
            self.cache
                .insert_at(self.regions.effective_depth(), sig, lowered);
            self.fir_origins
                .record_signal(lowered, sig, self.signal_origins);
            if self.emission_seen.insert(sig) {
                self.emission_order.push(sig);
            }
        }
        Ok(lowered)
    }

    /// Lowers one top-level signal into the currently active sample-loop
    /// accumulator.
    ///
    /// The caller controls which sample loop is active by clearing
    /// the current compute region between forward and reverse scheduling slices.
    /// Output signals are cast at the external FaustFloat boundary and stored
    /// into `outputN[i0]`; non-output surplus signals are evaluated and dropped.
    pub(super) fn lower_output_signal(
        &mut self,
        signal_index: usize,
        sig: SigId,
        num_outputs: usize,
    ) -> Result<(), SignalFirError> {
        let mut value = self.lower_signal(sig)?;
        // Table-fill lowering (`build_fill_module`): the single output goes to
        // `table[i0]`, the `fill` function's own argument, at the sub-module's
        // element type. No `FaustFloat` cast — a generated table holds internal
        // values, not interface samples. C++ parity: `compileSingleSignal`
        // pushes `genStoreArrayFunArgsVar(getTableName(), loopIndex, CS(sig))`.
        if let Some(elem_ty) = self.table_fill_sink.clone() {
            let needs_cast = self.store.value_type(value) != Some(elem_ty.clone());
            let mut b = FirBuilder::new(&mut self.store);
            if needs_cast {
                value = b.cast(elem_ty, value);
            }
            let i0 = b.load_var("i0", AccessType::Loop, FirType::Int32);
            let store = b.store_table("table", AccessType::FunArgs, i0, value);
            self.regions.current_phases_mut().immediate.push(store);
            return Ok(());
        }
        if signal_index < num_outputs {
            let needs_output_cast = self.store.value_type(value) != Some(FirType::FaustFloat);
            let mut b = FirBuilder::new(&mut self.store);
            if needs_output_cast {
                value = b.cast(FirType::FaustFloat, value);
            }
            if self.processing_api.is_one_sample() {
                let chan =
                    b.int32(i32::try_from(signal_index).expect("validated output index fits i32"));
                let store = b.store_table("outputs", AccessType::FunArgs, chan, value);
                self.regions.current_phases_mut().immediate.push(store);
            } else {
                let i0 = b.load_var("i0", AccessType::Loop, FirType::Int32);
                let store = b.store_table(
                    format!("output{signal_index}"),
                    AccessType::Stack,
                    i0,
                    value,
                );
                self.regions.current_phases_mut().immediate.push(store);
            }
        } else {
            let mut b = FirBuilder::new(&mut self.store);
            self.regions
                .current_phases_mut()
                .immediate
                .push(b.drop_(value));
        }
        Ok(())
    }

    /// Clears per-loop scheduling state before building another sample loop.
    pub(super) fn reset_sample_loop_state(&mut self, next_kind: region::RegionKind) {
        self.regions.begin_sibling(next_kind);
        self.scheduled_state_updates.clear();
        self.recursion.scheduled_groups.clear();
    }

    /// Lowers one foreign constant.
    ///
    /// Mirrors C++ `InstructionsCompiler::generateFConst`: `fSamplingFreq`
    /// loads the persistent `fSampleRate` struct field; any other name is an
    /// extern global declared by its header (see the end of this function).
    ///
    /// The field is an `Int32`. When the prepared type of the `FConst` node is
    /// `Real` (as in `exp(-2π/ma.SR)`), the load is cast here to that FIR type;
    /// otherwise it is returned as it is.
    pub(super) fn lower_fconst(
        &mut self,
        sig: SigId,
        kind: SigId,
        name: SigId,
        file: SigId,
    ) -> Result<FirId, SignalFirError> {
        let name = self.label_text(name);
        if name == "fSamplingFreq" || name == "fSamplingRate" {
            // The Faust runtime stores the sample rate as a 32-bit integer
            // (`fSampleRate` struct field, type `int`).  However, when the
            // Faust signal tree uses this constant in floating-point arithmetic
            // (e.g. `si.smoo` → `tau2pole` → `exp(-2π/ma.SR)`), the prepared
            // type of the FConst node is `Real`.  Emitting a bare `Int32` load
            // there causes a FIR type-mismatch error at verify time.
            //
            // Fix: load as `Int32` and then cast to the expected FIR type when
            // the signal's prepared type is `Real`.
            let int_val = {
                let mut b = FirBuilder::new(&mut self.store);
                b.load_var("fSampleRate", AccessType::Struct, FirType::Int32)
            };
            let expected_ty = self.signal_fir_type(sig)?;
            if expected_ty == FirType::Int32 {
                return Ok(int_val);
            }
            let mut b = FirBuilder::new(&mut self.store);
            return Ok(b.cast(expected_ty, int_val));
        }
        // Any other foreign constant: C++ `generateFConst` records the header
        // (`addIncludeFile`), declares an extern global
        // (`pushExtGlobalDeclare(genDecGlobalVar)`) and loads it
        // (`genLoadGlobalVar`), the same shape as a foreign variable. Its
        // variability is `kKonst` in the signal type, so the usual constant
        // hoisting applies. Backends that cannot read an extern global (wasm,
        // interp, cmajor, codebox) reject the load, as C++ rejects the
        // constant with `gAllowForeignConstant = false`.
        let file = tree_to_str(self.arena, file).unwrap_or_default().to_owned();
        self.used_protos
            .note_dependency(fir::FirDependencyKind::Include, &file);
        let typ = self.foreign_sig_type(kind);
        let mut b = FirBuilder::new(&mut self.store);
        if !self.used_protos.foreign_vars.contains_key(&name) {
            let decl = b.declare_var(name.to_owned(), typ.clone(), AccessType::Global, None);
            self.sections.global_declarations.push(decl);
            self.used_protos
                .foreign_vars
                .insert(name.to_owned(), typ.clone());
        }
        let value = b.load_var(name, AccessType::Global, typ.clone());
        let expected_ty = self.signal_fir_type(sig)?;
        if expected_ty == typ {
            return Ok(value);
        }
        let mut b = FirBuilder::new(&mut self.store);
        Ok(b.cast(expected_ty, value))
    }

    /// Lowers one foreign variable load.
    ///
    /// Active parity slice mirrors `InstructionsCompiler::generateFVar`:
    /// - `count` is a special Faust runtime symbol (`fFullCount` in the C++
    ///   generator), not a normal extern. In scalar `compute(int count, ...)`
    ///   codegen it denotes the current block size, so we must lower it to the
    ///   existing FIR function argument rather than emitting a separate global.
    /// - any other foreign variable is treated as an extern global and loaded
    ///   through `AccessType::Global`, with one declaration emitted per symbol.
    ///
    /// Source provenance (C++):
    /// - `compiler/generator/instructions_compiler.cpp` (`generateFVar`)
    pub(super) fn lower_fvar(
        &mut self,
        _sig: SigId,
        kind: SigId,
        name: SigId,
        file: SigId,
    ) -> Result<FirId, SignalFirError> {
        // C++ `generateFVar` records the header before the `count` case.
        let file = tree_to_str(self.arena, file).unwrap_or_default().to_owned();
        self.used_protos
            .note_dependency(fir::FirDependencyKind::Include, &file);
        let name = self.label_text(name);
        let typ = self.foreign_sig_type(kind);
        let mut b = FirBuilder::new(&mut self.store);

        if name == "count" {
            if self.control_rate_mode.is_external() || self.processing_api.is_one_sample() {
                return Err(SignalFirError::new(
                    SignalFirErrorCode::ForeignCountInExecutionMode,
                    "accessing foreign variable 'count' is not allowed in this compilation mode",
                ));
            }
            return Ok(b.load_var(name, AccessType::FunArgs, typ));
        }

        if !self.used_protos.foreign_vars.contains_key(&name) {
            let decl = b.declare_var(name.to_owned(), typ.clone(), AccessType::Global, None);
            self.sections.global_declarations.push(decl);
            self.used_protos
                .foreign_vars
                .insert(name.to_owned(), typ.clone());
        }

        Ok(b.load_var(name, AccessType::Global, typ))
    }

    /// Lowers one foreign function call to a FIR `FunCall` plus extern prototype.
    ///
    /// Source provenance (C++):
    /// - `compiler/signals/prim2.cpp` (`ffname`, `ffrestype`, `ffargtype`)
    /// - `compiler/generator/instructions_compiler.cpp` (`generateFFun`)
    pub(super) fn lower_ffun(
        &mut self,
        sig: SigId,
        ff: SigId,
        largs: SigId,
    ) -> Result<FirId, SignalFirError> {
        let proto = self.decode_foreign_fun_proto(ff)?;
        let args = list_to_vec(self.arena, largs).ok_or_else(|| {
            SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "malformed SIGFFUN argument list in Step 2C (expr={})",
                    dump_sig_readable(self.arena, sig)
                ),
            )
        })?;
        if args.len() != proto.args.len() {
            return Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "foreign function `{}` arity mismatch in Step 2C: expected {}, got {}",
                    proto.name,
                    proto.args.len(),
                    args.len()
                ),
            ));
        }

        let mut lowered_args = Vec::with_capacity(args.len());
        for arg in args {
            lowered_args.push(self.lower_signal(arg)?);
        }
        // C++ `generateFFun`: `addIncludeFile`, `addLibrary`, at every call,
        // so two descriptors of one symbol keep both their headers.
        self.used_protos
            .note_dependency(fir::FirDependencyKind::Include, &proto.include);
        self.used_protos
            .note_dependency(fir::FirDependencyKind::Library, &proto.library);
        self.used_protos
            .foreign_fun_protos
            .entry(proto.name.clone())
            .or_insert_with(|| proto.clone());

        let mut b = FirBuilder::new(&mut self.store);
        Ok(b.fun_call(proto.name, &lowered_args, proto.ret))
    }

    /// Decodes one Faust `FFUN(signature, incfile, libfile)` descriptor.
    /// Extracts a [`ForeignFunProto`] from a Faust `FFUN(signature, _, _)` descriptor.
    ///
    /// The `signature` list has the layout `[ret_type, [name_f32, name_f64], argN_type, …, arg0_type]`:
    /// index 0 is the return type code, index 1 is the name list (0=float32 name,
    /// 1=float64 name), and indices 2+ are argument type codes, last argument first.  Type codes follow
    /// `foreign_sig_type`: `0` → `Int32`, any other value → `real_ty`.
    pub(super) fn decode_foreign_fun_proto(
        &self,
        ff: SigId,
    ) -> Result<ForeignFunProto, SignalFirError> {
        let Some((signature, incfile, libfile)) = match_ffunction_node(self.arena, ff) else {
            return self.unsupported_node(ff, "SIGFFUN descriptor is not an FFUNCTION node");
        };
        let items = list_to_vec(self.arena, signature).ok_or_else(|| {
            SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                "malformed foreign function signature list in Step 2C",
            )
        })?;
        if items.len() < 2 {
            return Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                "foreign function signature list must contain return type and names",
            ));
        }
        let names = list_to_vec(self.arena, items[1]).ok_or_else(|| {
            SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                "malformed foreign function name list in Step 2C",
            )
        })?;
        let name_index = match self.real_ty() {
            FirType::Float32 => 0,
            FirType::Float64 => 1,
            _ => 0,
        };
        let name = names
            .get(name_index)
            .and_then(|id| tree_to_str(self.arena, *id))
            .ok_or_else(|| {
                SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    "foreign function name slot missing in Step 2C",
                )
            })?
            .to_owned();
        let ret = self.foreign_sig_type(items[0]);
        // The parser stores the argument types last first: C++ reads argument
        // `i` as `ffargtype(ff, len - i)` (`generateFFun`).
        let args = items[2..]
            .iter()
            .rev()
            .copied()
            .map(|ty| self.foreign_sig_type(ty))
            .collect();
        Ok(ForeignFunProto {
            name,
            ret,
            args,
            include: tree_to_str(self.arena, incfile)
                .unwrap_or_default()
                .to_owned(),
            library: tree_to_str(self.arena, libfile)
                .unwrap_or_default()
                .to_owned(),
        })
    }

    /// Decodes one Faust foreign signature type code (`0=int`, otherwise real).
    pub(super) fn foreign_sig_type(&self, ty: SigId) -> FirType {
        match tree_to_int(self.arena, ty) {
            Some(0) => FirType::Int32,
            Some(_) | None => self.real_ty(),
        }
    }

    /// Lowers one input signal by materializing channel-pointer aliases once
    /// and generating a per-sample table load (`inputN[i0]`).
    pub(super) fn lower_input(&mut self, index: i32) -> Result<FirId, SignalFirError> {
        let index = usize::try_from(index).map_err(|_| {
            SignalFirError::new(
                SignalFirErrorCode::InputIndexOutOfRange,
                "input index conversion overflow",
            )
        })?;
        if index >= self.num_inputs {
            return Err(SignalFirError::new(
                SignalFirErrorCode::InputIndexOutOfRange,
                format!(
                    "input index {index} is out of range for num_inputs={}",
                    self.num_inputs
                ),
            ));
        }

        // One-sample mode: `frame` receives flat channel arrays, so
        // the sample read is a direct `inputs[channel]` load — no block
        // pointer alias, no sample index.
        if self.processing_api.is_one_sample() {
            let real_ty = self.real_ty();
            let mut b = FirBuilder::new(&mut self.store);
            let chan = b.int32(i32::try_from(index).expect("validated input index fits i32"));
            let raw = b.load_table("inputs", AccessType::FunArgs, chan, FirType::FaustFloat);
            return Ok(b.cast(real_ty, raw));
        }

        let alias = if let Some(alias) = self.input_ptr_aliases.get(&index) {
            alias.clone()
        } else {
            let alias = format!("input{index}");
            let mut b = FirBuilder::new(&mut self.store);
            let chan = b.int32(i32::try_from(index).expect("validated input index fits i32"));
            let ptr_ty = FirType::Ptr(Box::new(FirType::FaustFloat));
            let load_chan_ptr = b.load_table("inputs", AccessType::FunArgs, chan, ptr_ty.clone());
            let decl = b.declare_var(
                alias.clone(),
                ptr_ty,
                AccessType::Stack,
                Some(load_chan_ptr),
            );
            self.sections.push_compute_preamble(decl);
            self.input_ptr_aliases.insert(index, alias.clone());
            alias
        };

        // Load the sample from the external FAUSTFLOAT buffer, then cast to the
        // internal real type so all downstream computation uses real_ty.
        let real_ty = self.real_ty();
        let mut b = FirBuilder::new(&mut self.store);
        let i0 = b.load_var("i0", AccessType::Loop, FirType::Int32);
        let raw = b.load_table(alias, AccessType::Stack, i0, FirType::FaustFloat);
        Ok(b.cast(real_ty, raw))
    }

    /// Lowers general `SIGDELAY` through a fixed-size delay line.
    ///
    /// Source provenance (C++):
    /// - `signalFIRCompiler.cpp::compileSigDelay(...)`
    /// - `signalFIRCompiler.hh::writeReadDelay(...)`
    ///
    /// A zero amount lowers the value directly. Otherwise the line is sized
    /// by `delay_size_for_amount`: a constant integer amount, or, for
    /// variable-rate amounts (e.g., UI sliders), the interval upper bound from
    /// `sig_types`, with the runtime index expression being the lowered amount
    /// evaluated each sample. The storage strategy is chosen and emitted by
    /// `signal_fir/delay/` (see [`Self::lower_fixed_delay`]). An amount with
    /// neither bound is rejected.
    pub(super) fn lower_delay(
        &mut self,
        node: SigId,
        value: SigId,
        amount: SigId,
    ) -> Result<FirId, SignalFirError> {
        match delay_size_for_amount(self.arena, self.sig_types, amount)? {
            Some(0) => self.lower_signal(value),
            Some(delay) => self.lower_fixed_delay(node, value, amount, delay),
            None => Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "SIGDELAY requires a constant integer amount or a signal with a \
                     bounded non-negative interval (expr={})",
                    dump_sig_readable(self.arena, amount)
                ),
            )),
        }
    }

    /// Lowers a fixed-size `SIGDELAY(value, amount)` using the canonical delay
    /// line pre-allocated by [`Self::prepare_delay_lines`].
    ///
    /// Strategy-specific FIR emission is delegated to `delay/` through
    /// `emit_fixed_delay_for_line`, while this method keeps:
    ///
    /// - recursion-carrier reuse for merged `Delay1^k(Proj(...))` chains
    /// - evaluation of the runtime `amount` expression
    /// - per-carrier write scheduling
    pub(super) fn lower_fixed_delay(
        &mut self,
        node: SigId,
        value: SigId,
        amount: SigId,
        delay: i32,
    ) -> Result<FirId, SignalFirError> {
        // ── Merged recursion delay ──
        //
        // When `value` is a `Delay1^k(Proj(i, active_group))` chain, the scan pass has
        // already sized the recursion array to hold the full delay chain.
        // Read directly from the recursion array at offset `amount + k`,
        // eliminating the separate fVec buffer and per-sample copy.
        if let Some(rec_delay_ref) = self.resolve_recursion_delay_ref(value)? {
            // A read that can land on delay 0 reads the slot the body pass
            // writes this sample, so the pass must come first. The schedule
            // orders the projection before this delay (immediate edge,
            // `delay_dependencies`), but a delay line whose writer is lowered
            // on demand at an earlier delayed reader brings this read there,
            // ahead of the projection's own position. C++ `generateDelayAccess`
            // never lowers its source and writes every delay line at the
            // source's schedule position; lowering the projection here, as
            // the plain path below lowers `value`, gives the same order.
            if rec_delay_ref.implicit_delay == 0
                && self
                    .sig_types
                    .get(&amount)
                    .is_none_or(|amount_type| amount_type.interval().lo() < 1.0)
            {
                let _ = self.lower_signal(value)?;
            }
            let total_delay =
                usize::try_from(delay).unwrap_or(usize::MAX) + rec_delay_ref.implicit_delay;
            match rec_delay_ref.carrier.strategy {
                RecursionStorageStrategy::Circular => {
                    // The recursion array was upsized — the merge is active.
                    // Use the runtime amount expression (which may be variable,
                    // e.g. slider-driven), not the constant sizing bound.
                    // Total offset = explicit amount + the carried implicit delay chain.
                    let amount_value = self.lower_signal(amount)?;
                    let carried_delay = self.lower_int32_const(
                        i32::try_from(rec_delay_ref.implicit_delay).unwrap_or(i32::MAX),
                    );
                    let total_offset = {
                        let mut b = FirBuilder::new(&mut self.store);
                        b.binop(FirBinOp::Add, amount_value, carried_delay, FirType::Int32)
                    };
                    let read_index = self.global_circular_delayed_index(
                        total_offset,
                        rec_delay_ref.carrier.info.size,
                    );
                    let read_ty = self.signal_fir_type(node)?;
                    let mut b = FirBuilder::new(&mut self.store);
                    return Ok(b.load_table(
                        rec_delay_ref.carrier.info.name,
                        AccessType::Struct,
                        read_index,
                        read_ty,
                    ));
                }
                RecursionStorageStrategy::SingleScalar if total_delay == 1 => {
                    let read_ty = self.signal_fir_type(node)?;
                    let mut b = FirBuilder::new(&mut self.store);
                    return Ok(b.load_var(
                        rec_delay_ref.carrier.info.name,
                        AccessType::Struct,
                        read_ty,
                    ));
                }
                RecursionStorageStrategy::ExactShift => {
                    let read_ty = self.signal_fir_type(node)?;
                    // The array holds the last `total_delay` outputs, shifted
                    // every sample: a literal amount reads a fixed slot, a
                    // runtime amount (slider-driven, time-varying) its own slot
                    // plus the carried implicit delay. `delay` is only the
                    // sizing bound: reading `total_delay` for a runtime amount
                    // read the oldest slot whatever the amount's value.
                    let prev_index = if tree_to_int(self.arena, amount).is_some() {
                        self.lower_int32_const(i32::try_from(total_delay).unwrap_or(i32::MAX))
                    } else {
                        let amount_value = self.lower_signal(amount)?;
                        let carried_delay = self.lower_int32_const(
                            i32::try_from(rec_delay_ref.implicit_delay).unwrap_or(i32::MAX),
                        );
                        let mut b = FirBuilder::new(&mut self.store);
                        b.binop(FirBinOp::Add, amount_value, carried_delay, FirType::Int32)
                    };
                    let mut b = FirBuilder::new(&mut self.store);
                    return Ok(b.load_table(
                        rec_delay_ref.carrier.info.name,
                        AccessType::Struct,
                        prev_index,
                        read_ty,
                    ));
                }
                RecursionStorageStrategy::SingleScalar => {}
            }
        }

        let line = self.delay_line_info_for_current_region(value)?;
        let current = self.lower_signal(value)?;
        let read_ty = self.signal_fir_type(node)?;
        let amount_value = self.lower_signal(amount)?;
        let schedule_write = self
            .delay
            .schedule_delay_write_in_context(value, self.current_clock_context());
        let phases = self.regions.current_phases_mut();
        let mut delay_ctx = DelayLoweringCtx {
            store: &mut self.store,
            immediate_statements: &mut phases.immediate,
            post_output_statements: &mut phases.post_output,
            next_loop_var_id: &mut self.name_gen.next_loop_var_id,
        };
        Ok(emit_fixed_delay_for_line(
            &mut delay_ctx,
            &line,
            current,
            amount_value,
            read_ty,
            schedule_write,
        ))
    }

    /// Lowers one single-sample state edge (`delay1`/`prefix`).
    ///
    /// **Recursion feedback optimization**: if the carried `value` is
    /// `Proj(i, SYMREC/SYMREF)` pointing into the currently active recursion
    /// context (detected by `resolve_recursion_delay_ref`), the group's existing
    /// recursion carrier is reused directly — no separate state variable is
    /// allocated and no extra write is emitted.  The previous-sample value is
    /// read from the carrier according to its `RecursionStorageStrategy`: the
    /// scalar field (`SingleScalar`), the slot one past the implicit delay
    /// (`ExactShift`), or a circular index (`Circular`).
    ///
    /// For all other `value` signals the normal path applies:
    ///
    /// - Write: `state[fIOTA & 1] = next` (immediate, in sample body)
    /// - Read:  `state[(fIOTA - 1) & 1]`   (returns previous sample)
    pub(super) fn lower_delay_state(
        &mut self,
        node: SigId,
        value: SigId,
        init: FirId,
    ) -> Result<FirId, SignalFirError> {
        if self.rad_reverse.lowering_reverse_loop
            && let Some(replayed) =
                self.lower_forward_output_delay1_for_reverse_loop(node, value)?
        {
            return Ok(replayed);
        }
        if let Some(rec_delay_ref) = self.resolve_recursion_delay_ref(value)? {
            let out_ty = self.signal_fir_type(node)?;
            debug_assert_eq!(
                rec_delay_ref.carrier.info.typ, out_ty,
                "prepared recursion feedback type should match delay1 output type"
            );
            let total_offset = rec_delay_ref.implicit_delay.saturating_add(1);
            match rec_delay_ref.carrier.strategy {
                RecursionStorageStrategy::SingleScalar => {
                    debug_assert_eq!(
                        total_offset, 1,
                        "scalar recursion carriers must not serve delays beyond one sample"
                    );
                    let mut b = FirBuilder::new(&mut self.store);
                    return Ok(b.load_var(
                        rec_delay_ref.carrier.info.name,
                        AccessType::Struct,
                        rec_delay_ref.carrier.info.typ.clone(),
                    ));
                }
                RecursionStorageStrategy::ExactShift => {
                    let prev_index =
                        self.lower_int32_const(i32::try_from(total_offset).unwrap_or(i32::MAX));
                    let mut b = FirBuilder::new(&mut self.store);
                    return Ok(b.load_table(
                        rec_delay_ref.carrier.info.name,
                        AccessType::Struct,
                        prev_index,
                        rec_delay_ref.carrier.info.typ.clone(),
                    ));
                }
                RecursionStorageStrategy::Circular => {
                    let total_offset =
                        self.lower_int32_const(i32::try_from(total_offset).unwrap_or(i32::MAX));
                    let prev_index = self.global_circular_delayed_index(
                        total_offset,
                        rec_delay_ref.carrier.info.size,
                    );
                    let mut b = FirBuilder::new(&mut self.store);
                    return Ok(b.load_table(
                        rec_delay_ref.carrier.info.name,
                        AccessType::Struct,
                        prev_index,
                        rec_delay_ref.carrier.info.typ.clone(),
                    ));
                }
            }
        }
        let state_ty = self.signal_fir_type(value)?;
        let name = self.ensure_state_slot(node, state_ty.clone(), init);
        // Read previous value: state[(fIOTA - 1) & 1]
        let one = self.lower_int32_const(1);
        let read_index = self.global_circular_delayed_index(one, 2);
        let out = {
            let mut b = FirBuilder::new(&mut self.store);
            b.load_table(name.clone(), AccessType::Struct, read_index, state_ty)
        };
        // Write current value: state[fIOTA & 1] = next (immediate)
        if self
            .scheduled_state_updates
            .insert((node, self.current_clock_context()))
        {
            let next = self.lower_signal(value)?;
            let write_index = self.global_circular_current_index(2);
            let mut b = FirBuilder::new(&mut self.store);
            self.regions
                .current_phases_mut()
                .immediate
                .push(b.store_table(name, AccessType::Struct, write_index, next));
        }
        Ok(out)
    }

    /// Structural fallback of `forward_output_by_sig`: the lane of a forward
    /// output whose shared-structure dump equals `value`'s, for equivalent
    /// but non-identical `SigId`s. The keys are built on the first miss.
    fn forward_output_by_structure(&mut self, value: SigId) -> Option<usize> {
        if self.rad_reverse.forward_outputs.is_empty() {
            return None;
        }
        let arena = self.arena;
        let keys = self.rad_reverse.forward_output_keys.get_or_insert_with(|| {
            self.rad_reverse
                .forward_outputs
                .iter()
                .map(|&(sig, index)| (signals::dump_sig_dag(arena, &[sig], None), index))
                .collect()
        });
        keys.get(&signals::dump_sig_dag(arena, &[value], None))
            .copied()
    }

    /// Replays `Delay1(primal_output)` while lowering a reverse-time RAD loop.
    ///
    /// In split RAD bundles, forward primals are emitted before reverse
    /// gradients. A feedback-coefficient contribution such as
    /// `adjoint[n] * y[n-1]` must read the primal state at the matching forward
    /// frame, not advance a recursion carrier while iterating backward. For
    /// primals present in the public output bundle, the forward output buffer is
    /// the block-local tape: frame `0` returns the delay initializer `0`, and
    /// later frames read `output_primal[i0 - 1]`.
    pub(super) fn lower_forward_output_delay1_for_reverse_loop(
        &mut self,
        node: SigId,
        value: SigId,
    ) -> Result<Option<FirId>, SignalFirError> {
        let output_index = self
            .rad_reverse
            .forward_output_by_sig
            .get(&value)
            .copied()
            .or_else(|| self.forward_output_by_structure(value));
        let Some(output_index) = output_index else {
            return Ok(None);
        };
        let out_ty = self.signal_fir_type(node)?;
        if !matches!(out_ty, FirType::Int32 | FirType::Float32 | FirType::Float64) {
            return Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!(
                    "unsupported reverse RAD primal replay type for {}: {out_ty:?}",
                    dump_sig_readable(self.arena, node)
                ),
            ));
        }
        let mut b = FirBuilder::new(&mut self.store);
        let i0 = b.load_var("i0", AccessType::Loop, FirType::Int32);
        let zero_index = b.int32(0);
        let has_previous = b.binop(FirBinOp::Gt, i0, zero_index, FirType::Int32);
        let one = b.int32(1);
        let raw_previous_index = b.binop(FirBinOp::Sub, i0, one, FirType::Int32);
        let previous_index = b.binop(
            FirBinOp::Mul,
            has_previous,
            raw_previous_index,
            FirType::Int32,
        );
        let previous = b.load_table(
            format!("output{output_index}"),
            AccessType::Stack,
            previous_index,
            FirType::FaustFloat,
        );
        let previous = b.cast(out_ty.clone(), previous);
        let mask = b.cast(out_ty.clone(), has_previous);
        let masked_previous = b.binop(FirBinOp::Mul, previous, mask, out_ty);
        Ok(Some(masked_previous))
    }

    /// Lowers a standalone `Delay1(value)` node using the canonical
    /// preplanned strategy for its carried signal.
    ///
    /// When the carried signal owns a `Shift` delay line, this matches the
    /// reference C++ Faust pattern:
    /// ```text
    /// buf[0] = value;       // immediate write
    /// output = buf[1];      // read previous sample
    /// buf[1] = buf[0];      // deferred shift (after output stores)
    /// ```
    ///
    /// The same `Delay1(value)` may also reuse a preplanned `CircularPow2` or
    /// `IfWrapping` line when the carried signal shares storage with a larger
    /// `SIGDELAY(value, N)`. In all cases the concrete write/read sequence is
    /// delegated to `emit_delay1_for_line`.
    ///
    /// Only called when `max_copy_delay >= 1` and `value` is not a recursion
    /// feedback projection.
    pub(super) fn lower_shift_delay1(
        &mut self,
        node: SigId,
        value: SigId,
    ) -> Result<FirId, SignalFirError> {
        let line = self.delay_line_info_for_current_region(value)?;
        let read_ty = self.signal_fir_type(node)?;
        let current = self.lower_signal(value)?;
        let schedule_write = self
            .delay
            .schedule_delay_write_in_context(value, self.current_clock_context());
        let phases = self.regions.current_phases_mut();
        let mut delay_ctx = DelayLoweringCtx {
            store: &mut self.store,
            immediate_statements: &mut phases.immediate,
            post_output_statements: &mut phases.post_output,
            next_loop_var_id: &mut self.name_gen.next_loop_var_id,
        };
        Ok(emit_delay1_for_line(
            &mut delay_ctx,
            &line,
            current,
            read_ty,
            schedule_write,
        ))
    }
}
