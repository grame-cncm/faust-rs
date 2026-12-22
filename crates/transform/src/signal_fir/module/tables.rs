//! Waveform table, read-table, and write-table lowering.
//!
//! Handles the three table signal families:
//! - `SIGWAVEFORM` — constant ROM tables defined inline in the DSP source;
//! - `SIGRDTBL` — indexed read access into a table;
//! - `SIGWRTBL` — table definitions with an optional write port (`rwtable`);
//!   their `SIGGEN` content generator is folded at compile time
//!   (`siggen::interpret_generator`) or compiled into a filling sub-module
//!   (`subcontainer.rs`).
//!
//! Also owns table sizing (`table_size_from_sig`) and the `-ct` debug
//! assertion on table indexes (`debug_assert_index_checked`); index clamping
//! itself happens at signal level in `signal_prepare` (steps 2.10a/2.10b).
use crate::signal_fir::FirId;
use crate::signal_fir::FirType;
use crate::signal_fir::SigId;
use crate::signal_fir::SignalFirError;
use crate::signal_fir::SignalFirErrorCode;
use crate::signal_fir::TableInitMode;
use crate::signal_fir::module::AccessType;
use crate::signal_fir::module::FirBinOp;
use crate::signal_fir::module::FirBuilder;
use crate::signal_fir::module::SigMatch;
use crate::signal_fir::module::SignalToFirLower;
use crate::signal_fir::module::match_sig;
use crate::signal_fir::siggen::interpret_generator;
use sigtype::Variability;

impl<'a> SignalToFirLower<'a> {
    /// Lowers a `SIGWAVEFORM` node used as a direct signal output.
    ///
    /// Emits a cycling integer state slot `iWave{N}` (cleared to 0 in
    /// `instanceClear`) that advances by 1 mod `len` each sample, producing the
    /// correct sequential value from the waveform table.
    ///
    /// Contrast with `lower_rdtbl`: when a waveform is used as a read-table
    /// source (via `SIGWRTBL`/`SIGGEN`), the table is filled once in
    /// `ensure_wrtbl_table` and accessed with an arbitrary external index.
    pub(super) fn lower_waveform(
        &mut self,
        node: SigId,
        values: &[SigId],
    ) -> Result<FirId, SignalFirError> {
        let table_name = self.ensure_waveform_table(node, values)?;
        if values.is_empty() {
            return self.unsupported_node(node, "SIGWAVEFORM cannot be empty");
        }
        let n = i32::try_from(values.len()).unwrap_or(i32::MAX);
        let idx_name = format!("{table_name}_idx");
        if self.sections.named_struct_vars.insert(idx_name.clone()) {
            let mut b = FirBuilder::new(&mut self.store);
            let dec = b.declare_var(idx_name.clone(), FirType::Int32, AccessType::Struct, None);
            self.sections.struct_declarations.push(dec);
            let zero = self.lower_int32_const(0);
            self.register_clear_init(idx_name.clone(), zero);
            // Compute update: iWave = (iWave + 1) % N
            let iwave_load = {
                let mut b = FirBuilder::new(&mut self.store);
                b.load_var(idx_name.clone(), AccessType::Struct, FirType::Int32)
            };
            let one = self.lower_int32_const(1);
            let size = self.lower_int32_const(n);
            let next = {
                let mut b = FirBuilder::new(&mut self.store);
                let sum = b.binop(FirBinOp::Add, iwave_load, one, FirType::Int32);
                b.binop(FirBinOp::Rem, sum, size, FirType::Int32)
            };
            let update = {
                let mut b = FirBuilder::new(&mut self.store);
                b.store_var(idx_name.clone(), AccessType::Struct, next)
            };
            self.regions.current_phases_mut().post_output.push(update);
        }
        let index = {
            let mut b = FirBuilder::new(&mut self.store);
            b.load_var(idx_name, AccessType::Struct, FirType::Int32)
        };
        let real_ty = self.signal_fir_type(node)?;
        let mut b = FirBuilder::new(&mut self.store);
        Ok(b.load_table(table_name, AccessType::Static, index, real_ty))
    }

    /// Lowers one table read by resolving the table producer and normalizing
    /// the runtime read index according to table length.
    pub(super) fn lower_rdtbl(
        &mut self,
        node: SigId,
        tbl: SigId,
        ridx: SigId,
    ) -> Result<FirId, SignalFirError> {
        // Keep C++ `compileSigRDTbl` evaluation order: evaluate table first so
        // pending `wrtbl` side-effects are emitted before read access.
        let _ = self.lower_signal(tbl)?;
        let (table_name, table_len, access) = self.resolve_table(tbl)?;
        if table_len == 0 {
            return self.unsupported_node(node, "SIGRDTBL cannot read an empty table");
        }
        self.debug_assert_index_checked(ridx, table_len);
        let index = self.lower_signal(ridx)?;
        let real_ty = self.signal_fir_type(node)?;
        let mut b = FirBuilder::new(&mut self.store);
        Ok(b.load_table(table_name, access, index, real_ty))
    }

    /// Lowers one table write producer (`SIGWRTBL`) and returns the table alias.
    ///
    /// Current scope supports deterministic constant-size tables with generator
    /// expansion handled by [`Self::expand_generator_values`].
    ///
    /// The write goes to `instanceConstants`, to the control statements or to
    /// the sample loop, after the variability of the table.
    pub(super) fn lower_wrtbl(
        &mut self,
        node: SigId,
        _size: SigId,
        generator: SigId,
        widx: SigId,
        wsig: SigId,
    ) -> Result<FirId, SignalFirError> {
        let (table_name, table_len, access) = self.resolve_table(node)?;
        if table_len == 0 {
            return self.unsupported_node(generator, "SIGWRTBL cannot write an empty table");
        }
        if self.arena.is_nil(widx) {
            if self.arena.is_nil(wsig) {
                return self.zero_value_for_signal(node);
            }
            return self.lower_signal(wsig);
        }
        if self.arena.is_nil(wsig) {
            return self.unsupported_node(node, "SIGWRTBL write requires wsig when widx is set");
        }
        let wsig_value = self.lower_signal(wsig)?;
        self.debug_assert_index_checked(widx, table_len);
        let index = self.lower_signal(widx)?;
        let store =
            FirBuilder::new(&mut self.store).store_table(table_name, access, index, wsig_value);
        // C++ `generateWRTbl`: the write runs at the table's own rate. A read
        // of a constant or block-rate table is hoisted, so a write left in the
        // sample loop would come after it.
        match self.variability_of(node) {
            Some(Variability::Konst) => self.sections.constants_statements.push(store),
            Some(Variability::Block) => self.sections.push_externalizable_control(store),
            _ => self.regions.current_phases_mut().immediate.push(store),
        }
        Ok(wsig_value)
    }

    /// Resolves a table-producing signal into `(table_name, table_len, access)`.
    ///
    /// Three cases are handled:
    /// - `SIGWAVEFORM`: static constant table (`AccessType::Static`).
    /// - `SIGWRTBL(size, gen, nil, nil)`: read-only generated table, expanded
    ///   at compile-time (`AccessType::Static`).
    /// - `SIGWRTBL(size, gen, widx, wsig)`: writable runtime table; written
    ///   per-sample and read with (`AccessType::Struct`).
    pub(super) fn resolve_table(
        &mut self,
        sig: SigId,
    ) -> Result<(String, usize, AccessType), SignalFirError> {
        if let Some(name) = self.ui.waveform_tables.get(&sig).cloned() {
            let len = self.ui.waveform_table_len.get(&sig).copied().unwrap_or(0);
            let access = self
                .ui
                .table_access_by_sig
                .get(&sig)
                .copied()
                .unwrap_or(AccessType::Static);
            return Ok((name, len, access));
        }
        match match_sig(self.arena, sig) {
            SigMatch::Waveform(values) => {
                let name = self.ensure_waveform_table(sig, values)?;
                Ok((name, values.len(), AccessType::Static))
            }
            SigMatch::WrTbl(size, generator, widx, wsig) => {
                if self.arena.is_nil(widx) && self.arena.is_nil(wsig) {
                    let (name, len) = self.ensure_readonly_table(sig, size, generator)?;
                    Ok((name, len, AccessType::Static))
                } else {
                    let (name, len) = self.ensure_wrtbl_table(sig, size, generator)?;
                    Ok((name, len, AccessType::Struct))
                }
            }
            _ => self.unsupported_node(
                sig,
                "table access currently supports SIGWAVEFORM and SIGWRTBL forms in Step 2H",
            ),
        }
    }

    /// Emits the allocate / init / fill sequence that populates one generated
    /// table at initialization time.
    ///
    /// C++ parity, `generateStaticTable`:
    ///
    /// ```cpp
    /// mydspSIG0* sig0 = newmydspSIG0();
    /// sig0->instanceInitmydspSIG0(sample_rate);
    /// sig0->fillmydspSIG0(65536, ftbl0mydspSIG0);
    /// deletemydspSIG0(sig0);            // emitted by the backend
    /// ```
    ///
    /// The object is a stack local of the enclosing lifecycle function, which
    /// is what lets a `static classInit` fill a file-scope table without any
    /// instance state. Deallocation is left to the backend: it is bound to how
    /// each target allocates (`delete`, `free`, or nothing at all for
    /// garbage-collected targets), and C++ itself skips it for Rust, Julia and
    /// AssemblyScript.
    ///
    /// Read-only tables are file-scope and shared, so their fill belongs to
    /// `staticInit` (rendered as `classInit`); writable tables are per-instance
    /// struct fields, so theirs belongs to `instanceConstants`. This is the
    /// `generateStaticTable` / `generateTable` split in C++.
    pub(super) fn emit_fill_call(
        &mut self,
        sub_module: &str,
        table_name: &str,
        size: usize,
        access: AccessType,
        elem_ty: &FirType,
    ) {
        let obj_name = format!("sig{}", self.name_gen.sub_module_counter.saturating_sub(1));
        let obj_ty = FirType::Ptr(Box::new(FirType::Obj));

        let alloc = {
            let mut b = FirBuilder::new(&mut self.store);
            let new_obj = b.new_dsp(sub_module.to_owned(), obj_ty.clone());
            b.declare_var(
                obj_name.clone(),
                obj_ty.clone(),
                AccessType::Stack,
                Some(new_obj),
            )
        };
        let init = {
            let mut b = FirBuilder::new(&mut self.store);
            let obj = b.load_var(obj_name.clone(), AccessType::Stack, obj_ty.clone());
            let sample_rate = b.load_var("sample_rate", AccessType::FunArgs, FirType::Int32);
            let call = b.fun_call(
                format!("instanceInit{sub_module}"),
                &[obj, sample_rate],
                FirType::Void,
            );
            b.drop_(call)
        };
        let fill = {
            let mut b = FirBuilder::new(&mut self.store);
            let obj = b.load_var(obj_name, AccessType::Stack, obj_ty);
            let count = b.int32(i32::try_from(size).unwrap_or(i32::MAX));
            let table = b.load_var(
                table_name.to_owned(),
                access,
                FirType::Array(Box::new(elem_ty.clone()), size),
            );
            let call = b.fun_call(
                format!("fill{sub_module}"),
                &[obj, count, table],
                FirType::Void,
            );
            b.drop_(call)
        };

        let target = match access {
            AccessType::Static => &mut self.sections.static_init_statements,
            _ => &mut self.sections.constants_statements,
        };
        target.extend([alloc, init, fill]);
    }

    /// Allocates the next generated-table name, `{i|f}tbl{k}`.
    ///
    /// One counter serves both element types, matching C++ `getTypedNames`:
    /// the `i`/`f` letter is a prefix, not part of the counter key. The
    /// allocation order therefore has to be deterministic, which is what the
    /// emission-determinism gate covers.
    ///
    /// Read-only tables filled by a sub-module additionally carry that
    /// sub-module's name as a suffix (`ftbl0mydspSIG0`, C++
    /// `generateStaticTable`'s `vname += tablename`); writable tables never do
    /// (`generateTable`). The suffix is appended by the caller that knows the
    /// filling sub-module, so a folded table under `--table-init const` — which
    /// no sub-module fills — correctly keeps the bare form.
    pub(super) fn next_table_name(&mut self, elem_ty: &FirType) -> String {
        let prefix = if *elem_ty == FirType::Int32 { "i" } else { "f" };
        let k = self.name_gen.tbl_counter;
        self.name_gen.tbl_counter += 1;
        format!("{prefix}tbl{k}")
    }

    /// Allocates the next literal waveform table name,
    /// `{i|f}{module}Wave{j}` (C++ `declareWaveform`).
    pub(super) fn next_waveform_name(&mut self, elem_ty: &FirType) -> String {
        let prefix = if *elem_ty == FirType::Int32 { "i" } else { "f" };
        let j = self.name_gen.wave_counter;
        self.name_gen.wave_counter += 1;
        format!("{prefix}{}Wave{j}", self.module_name)
    }

    /// Ensures one waveform table declaration is emitted exactly once.
    pub(super) fn ensure_waveform_table(
        &mut self,
        sig: SigId,
        values: &[SigId],
    ) -> Result<String, SignalFirError> {
        if let Some(name) = self.ui.waveform_tables.get(&sig).cloned() {
            return Ok(name);
        }
        let mut lowered_values = Vec::with_capacity(values.len());
        for value in values {
            lowered_values.push(self.lower_signal(*value)?);
        }
        let elem_ty = self.signal_fir_type(sig)?;
        let name = self.next_waveform_name(&elem_ty);
        let mut b = FirBuilder::new(&mut self.store);
        let decl = b.declare_table(name.clone(), AccessType::Static, elem_ty, &lowered_values);
        self.sections.static_declarations.push(decl);
        self.ui.waveform_tables.insert(sig, name.clone());
        self.ui.waveform_table_len.insert(sig, values.len());
        self.ui.table_access_by_sig.insert(sig, AccessType::Static);
        Ok(name)
    }

    /// Ensures one read-only `rdtable`-style declaration is emitted exactly
    /// once per content.
    ///
    /// Under `--table-init runtime` the generator is compiled into a filling
    /// sub-module; under `const` it is expanded at compile time via
    /// `expand_generator_values`. Either way the array is declared `Static` —
    /// no per-instance write is needed. A node whose content an earlier node
    /// already declared reads that declaration
    /// ([`crate::signal_fir::table_content`]).
    pub(super) fn ensure_readonly_table(
        &mut self,
        sig: SigId,
        size_sig: SigId,
        generator_sig: SigId,
    ) -> Result<(String, usize), SignalFirError> {
        let size = self.table_size_from_sig(size_sig)?;
        let elem_ty = self.signal_fir_type(sig)?;
        // One table per content: a table node that differs from an earlier
        // one only by the clock annotations of its generator (the same
        // `rdtable` read from several clock domains) reads that table, whose
        // sub-module, literal and fill are emitted once (`DIFF-BEH-029`).
        let owner = self
            .ui
            .table_contents
            .owner(self.arena, sig, size, &elem_ty, generator_sig);
        if owner != sig
            && let Some(name) = self.ui.waveform_tables.get(&owner).cloned()
        {
            self.ui.waveform_tables.insert(sig, name.clone());
            self.ui.waveform_table_len.insert(sig, size);
            self.ui.table_access_by_sig.insert(sig, AccessType::Static);
            return Ok((name, size));
        }
        let name = match self.table_init_mode {
            TableInitMode::Runtime => {
                // The table lives at file scope, uninitialized, and is filled
                // once per `classInit` by its generator sub-module. C++
                // parity: `generateStaticTable` + `generateStaticSigGen`.
                let filler = self.build_generator_sub_module(generator_sig, &elem_ty)?;
                let name = format!("{}{}", self.next_table_name(&elem_ty), filler.name);
                let decl = {
                    let mut b = FirBuilder::new(&mut self.store);
                    b.declare_var(
                        name.clone(),
                        FirType::Array(Box::new(elem_ty.clone()), size),
                        AccessType::Static,
                        None,
                    )
                };
                self.sections.static_declarations.push(decl);
                self.emit_fill_call(&filler.name, &name, size, AccessType::Static, &elem_ty);
                self.sub_modules.push(filler.node);
                name
            }
            TableInitMode::Const => {
                let generated = self.expand_generator_values(generator_sig, size, &elem_ty)?;
                let name = self.next_table_name(&elem_ty);
                let mut b = FirBuilder::new(&mut self.store);
                let decl = b.declare_table(name.clone(), AccessType::Static, elem_ty, &generated);
                self.sections.static_declarations.push(decl);
                name
            }
        };
        self.ui.waveform_tables.insert(sig, name.clone());
        self.ui.waveform_table_len.insert(sig, size);
        self.ui.table_access_by_sig.insert(sig, AccessType::Static);
        Ok((name, size))
    }

    /// Ensures one writable `rwtable` declaration and per-instance
    /// initialization are emitted exactly once.
    ///
    /// The table lives in the DSP struct (`AccessType::Struct`) so it can be
    /// written at runtime.  The generator is expanded at compile-time and
    /// registered in `instanceConstants` to seed initial values; per-sample
    /// writes are emitted by `lower_wrtbl` into the sample loop immediate phase.
    pub(super) fn ensure_wrtbl_table(
        &mut self,
        sig: SigId,
        size_sig: SigId,
        generator_sig: SigId,
    ) -> Result<(String, usize), SignalFirError> {
        let size = self.table_size_from_sig(size_sig)?;
        let elem_ty = self.signal_fir_type(sig)?;
        // Writable tables never take the sub-module suffix: C++ `generateTable`
        // omits the `vname += tablename` that `generateStaticTable` performs.
        let name = self.next_table_name(&elem_ty);
        match self.table_init_mode {
            TableInitMode::Runtime => {
                let filler = self.build_generator_sub_module(generator_sig, &elem_ty)?;
                let decl = {
                    let mut b = FirBuilder::new(&mut self.store);
                    b.declare_var(
                        name.clone(),
                        FirType::Array(Box::new(elem_ty.clone()), size),
                        AccessType::Struct,
                        None,
                    )
                };
                self.sections.struct_declarations.push(decl);
                self.emit_fill_call(&filler.name, &name, size, AccessType::Struct, &elem_ty);
                self.sub_modules.push(filler.node);
            }
            TableInitMode::Const => {
                let generated = self.expand_generator_values(generator_sig, size, &elem_ty)?;
                let mut b = FirBuilder::new(&mut self.store);
                let decl = b.declare_table(
                    name.clone(),
                    AccessType::Struct,
                    elem_ty.clone(),
                    &generated,
                );
                self.sections.struct_declarations.push(decl);
                self.register_constant_table_init(
                    name.clone(),
                    AccessType::Struct,
                    elem_ty,
                    &generated,
                );
            }
        }
        self.ui.waveform_tables.insert(sig, name.clone());
        self.ui.waveform_table_len.insert(sig, size);
        self.ui.table_access_by_sig.insert(sig, AccessType::Struct);
        Ok((name, size))
    }

    /// Evaluates table-size signal to a positive `usize`.
    pub(super) fn table_size_from_sig(&self, size_sig: SigId) -> Result<usize, SignalFirError> {
        match match_sig(self.arena, size_sig) {
            SigMatch::Int(v) if v > 0 => usize::try_from(v).map_err(|_| {
                SignalFirError::new(
                    SignalFirErrorCode::UnsupportedSignalNode,
                    format!("SIGWRTBL size conversion overflow: {v}"),
                )
            }),
            SigMatch::Int(v) => Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!("SIGWRTBL size must be > 0, got {v}"),
            )),
            _ => Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                "SIGWRTBL currently requires constant integer size in Step 2H",
            )),
        }
    }

    /// Expands a table generator signal into concrete initializer values.
    ///
    /// Only generator shapes that can be fully resolved at compile time are
    /// accepted here.
    pub(super) fn expand_generator_values(
        &mut self,
        generator_sig: SigId,
        size: usize,
        elem_ty: &FirType,
    ) -> Result<Vec<FirId>, SignalFirError> {
        let init_sig = if let SigMatch::Gen(inner) = match_sig(self.arena, generator_sig) {
            inner
        } else {
            generator_sig
        };
        match match_sig(self.arena, init_sig) {
            SigMatch::Waveform(values) => {
                if values.is_empty() {
                    return Err(SignalFirError::new(
                        SignalFirErrorCode::UnsupportedSignalNode,
                        "SIGGEN waveform cannot be empty in Step 2H",
                    ));
                }
                let mut out = Vec::with_capacity(size);
                for index in 0..size {
                    let item = values[index % values.len()];
                    out.push(self.lower_signal(item)?);
                }
                Ok(out)
            }
            SigMatch::Int(_) | SigMatch::Real(_) => {
                let v = self.lower_signal(init_sig)?;
                Ok(vec![v; size])
            }
            _ => {
                // Computed generator: interpret at compile time.
                // This is the compile-time equivalent of C++'s signal2Container
                // approach — since SIGGEN generators are always 0-input
                // deterministic DSP, we can evaluate them directly.
                let values =
                    interpret_generator(self.arena, init_sig, size, self.table_init_sample_rate)?;
                let mut out = Vec::with_capacity(size);
                for v in values {
                    out.push(self.fir_const_for_table_value(v, elem_ty)?);
                }
                Ok(out)
            }
        }
    }

    /// Converts one compile-time generator sample into the declared FIR table
    /// element type, preserving integer tables as `Int32` and real tables at
    /// the current internal precision.
    pub(super) fn fir_const_for_table_value(
        &mut self,
        value: f64,
        elem_ty: &FirType,
    ) -> Result<FirId, SignalFirError> {
        let mut b = FirBuilder::new(&mut self.store);
        match elem_ty {
            FirType::Int32 => Ok(b.int32(value as i32)),
            FirType::Float32 => Ok(b.float32(value as f32)),
            FirType::Float64 => Ok(b.float64(value)),
            other => Err(SignalFirError::new(
                SignalFirErrorCode::UnsupportedSignalNode,
                format!("unsupported table element type for generator expansion: {other:?}"),
            )),
        }
    }

    /// Debug-only staging check for the check-table contract (`-ct`).
    ///
    /// With `check_table` on, the signal-level promotion pass (steps
    /// 2.10a/2.10b of `signal_prepare`) has already clamped every table index
    /// the interval analysis could not prove in-bounds, so by the time an
    /// index reaches lowering its interval must be contained in
    /// `[0, table_len - 1]`. An unclamped index here is a staging-order bug —
    /// surface it instead of silently absorbing it with a second clamp.
    /// With `check_table` off, raw out-of-range accesses are the documented
    /// C++ `-ct 0` contract and nothing is asserted.
    pub(super) fn debug_assert_index_checked(&self, index_sig: SigId, table_len: usize) {
        debug_assert!(
            !self.check_table || {
                self.sig_types
                    .get(&index_sig)
                    .map(sigtype::SigType::interval)
                    .is_some_and(|iv| {
                        iv.lo().is_finite()
                            && iv.hi().is_finite()
                            && iv.lo() >= 0.0
                            && iv.hi() < table_len as f64
                    })
            },
            "table index reached FIR lowering unclamped under -ct 1 \
             (signal_prepare step 2.10b must run before lowering)"
        );
        // Release builds: the parameters are otherwise unused.
        let _ = (index_sig, table_len);
    }
}
