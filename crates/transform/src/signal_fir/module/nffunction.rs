//! Scalar lowering of `nffunction`, the external call with N inputs and M
//! outputs (`porting/nffunction-multiple-outputs-proposal-2026-10-08-en.md`).
//!
//! The M output nodes of one call share its descriptor and argument list.
//! The first one lowered in a clock context emits, once:
//!
//! ```text
//! in[0] = arg_0; ...; in[N-1] = arg_{N-1};
//! name(in, out);                    // void name(const T* in, U* out)
//! ```
//!
//! with `in` and `out` per-instance arrays, placed by the variability of the
//! call as `ffunction` is: in `instanceConstants` for constant arguments,
//! before the sample loop for block-rate ones, in the sample loop (or the
//! guarded block of its clock domain) otherwise. Output `k` reads `out[k]`.
use fir::FirDependencyKind;
use sigtype::Variability;

use crate::signal_fir::FirId;
use crate::signal_fir::FirType;
use crate::signal_fir::SigId;
use crate::signal_fir::SignalFirError;
use crate::signal_fir::module::AccessType;
use crate::signal_fir::module::FirBuilder;
use crate::signal_fir::module::ForeignFunProto;
use crate::signal_fir::module::SignalToFirLower;

/// Storage of one emitted call: input and output arrays, output type.
#[derive(Clone, Debug)]
pub(super) struct NfCallStorage {
    output: String,
    output_ty: FirType,
}

impl SignalToFirLower<'_> {
    /// Lowers output `index` of the `nffunction` call `(ff, largs)`.
    pub(super) fn lower_nffun_output(
        &mut self,
        node: SigId,
        index: i32,
        ff: SigId,
        largs: SigId,
    ) -> Result<FirId, SignalFirError> {
        let storage = self.ensure_nffun_call(node, ff, largs)?;
        let mut b = FirBuilder::new(&mut self.store);
        let slot = b.int32(index);
        Ok(b.load_table(storage.output, AccessType::Struct, slot, storage.output_ty))
    }

    /// Emits the call of `(ff, largs)` in the current clock context unless
    /// it already is, and returns its storage.
    fn ensure_nffun_call(
        &mut self,
        node: SigId,
        ff: SigId,
        largs: SigId,
    ) -> Result<NfCallStorage, SignalFirError> {
        let key = (ff, largs, self.current_clock_context());
        if let Some(storage) = self.nffun_calls.get(&key) {
            return Ok(storage.clone());
        }
        let Some(descriptor) = signals::decode_nffunction(self.arena, ff) else {
            return self.unsupported_node(node, "malformed nffunction descriptor");
        };
        let Some(args) = tlib::list_to_vec(self.arena, largs) else {
            return self.unsupported_node(node, "malformed nffunction argument list");
        };
        if args.len() != descriptor.input_count() {
            return self.unsupported_node(node, "nffunction argument count mismatch");
        }
        let name_slot = match self.real_ty() {
            FirType::Float32 => 0,
            FirType::Float64 => 1,
            _ => {
                return self.unsupported_node(node, "nffunction supports -single and -double only");
            }
        };
        let Some(name) = descriptor
            .names
            .get(name_slot)
            .and_then(|&name| tlib::tree_to_str(self.arena, name))
            .map(str::to_owned)
        else {
            return self.unsupported_node(node, "nffunction name slot missing");
        };
        let port_ty = |code: Option<i64>, real: &FirType| match code {
            Some(0) => FirType::Int32,
            _ => real.clone(),
        };
        let real = self.real_ty();
        let input_ty = port_ty(descriptor.input_type(0), &real);
        let output_ty = port_ty(descriptor.output_type(0), &real);
        let include = tlib::tree_to_str(self.arena, descriptor.include)
            .unwrap_or_default()
            .to_owned();
        let library = tlib::tree_to_str(self.arena, descriptor.library)
            .unwrap_or_default()
            .to_owned();

        // Operands at this point of the current region, before the call.
        let lowered = args
            .iter()
            .map(|&arg| self.lower_signal(arg))
            .collect::<Result<Vec<_>, _>>()?;

        let k = self.name_gen.nf_counter;
        self.name_gen.nf_counter += 1;
        let prefix = |ty: &FirType| if *ty == FirType::Int32 { "i" } else { "f" };
        let input = format!("{}NfIn{k}", prefix(&input_ty));
        let output = format!("{}NfOut{k}", prefix(&output_ty));
        let outputs = descriptor.output_count();
        let (declarations, statements) = {
            let mut b = FirBuilder::new(&mut self.store);
            let declarations = [
                b.declare_var(
                    input.clone(),
                    FirType::Array(Box::new(input_ty.clone()), lowered.len()),
                    AccessType::Struct,
                    None,
                ),
                b.declare_var(
                    output.clone(),
                    FirType::Array(Box::new(output_ty.clone()), outputs),
                    AccessType::Struct,
                    None,
                ),
            ];
            let mut statements = Vec::with_capacity(lowered.len() + 1);
            for (j, &value) in lowered.iter().enumerate() {
                let slot = b.int32(i32::try_from(j).unwrap_or(i32::MAX));
                statements.push(b.store_table(input.clone(), AccessType::Struct, slot, value));
            }
            let input_ptr = b.load_var_address(
                input.clone(),
                AccessType::Struct,
                FirType::Ptr(Box::new(input_ty.clone())),
            );
            let output_ptr = b.load_var_address(
                output.clone(),
                AccessType::Struct,
                FirType::Ptr(Box::new(output_ty.clone())),
            );
            let call = b.fun_call(name.clone(), &[input_ptr, output_ptr], FirType::Void);
            statements.push(b.drop_(call));
            (declarations, statements)
        };
        self.sections.struct_declarations.extend(declarations);
        match self.variability_of(node) {
            Some(Variability::Konst) => self.sections.constants_statements.extend(statements),
            Some(Variability::Block) => {
                for statement in statements {
                    self.sections.push_externalizable_control(statement);
                }
            }
            _ => self
                .regions
                .current_phases_mut()
                .immediate
                .extend(statements),
        }
        // A constant call runs in `instanceConstants`, before `instanceClear`:
        // only the other placements have their outputs cleared.
        if self.variability_of(node) != Some(Variability::Konst) {
            let zero = if output_ty == FirType::Int32 {
                self.lower_int32_const(0)
            } else {
                self.float_const(0.0)
            };
            self.register_clear_recursion_array(output.clone(), zero, outputs);
        }

        self.used_protos
            .note_dependency(FirDependencyKind::Include, &include);
        self.used_protos
            .note_dependency(FirDependencyKind::Library, &library);
        self.used_protos
            .foreign_fun_protos
            .entry(name.clone())
            .or_insert_with(|| ForeignFunProto {
                name,
                ret: FirType::Void,
                args: vec![
                    FirType::Ptr(Box::new(input_ty)),
                    FirType::Ptr(Box::new(output_ty.clone())),
                ],
                include,
                library,
            });
        let storage = NfCallStorage { output, output_ty };
        self.nffun_calls.insert(key, storage.clone());
        Ok(storage)
    }
}
