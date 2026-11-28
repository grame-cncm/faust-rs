//! FIR expressions.
//!
//! Operators follow the Cranelift lowering (`lower_binop`) and C:
//! - a comparison yields 0 or 1 in its FIR result type; real comparisons are
//!   ordered except `!=`, which is true for NaN (`une`), as C's `!=`;
//! - integer `/` and `%` are signed, with the interpreter's results where C
//!   is undefined (a zero divisor gives 0, `MIN / -1` wraps), and a shift
//!   amount is taken modulo the width, as the interpreter's `wrapping_shl`;
//!   a real `%` is `frem` (C `fmod`);
//! - no fast-math flag is set: results are IEEE, bit-identical to the
//!   interpreter and Cranelift (plan §5.3, D3 open).

use codegen::backends::cranelift::check_pointer_call;
use fir::{FirBinOp, FirId, FirMatch, FirType, match_fir};
use llvm_sys::LLVMIntPredicate::{
    LLVMIntEQ, LLVMIntNE, LLVMIntSGE, LLVMIntSGT, LLVMIntSLE, LLVMIntSLT,
};
use llvm_sys::LLVMRealPredicate::{
    LLVMRealOEQ, LLVMRealOGE, LLVMRealOGT, LLVMRealOLE, LLVMRealOLT, LLVMRealUNE,
};
use llvm_sys::core::{
    LLVMBuildAShr, LLVMBuildAdd, LLVMBuildAnd, LLVMBuildBitCast, LLVMBuildFAdd, LLVMBuildFCmp,
    LLVMBuildFDiv, LLVMBuildFMul, LLVMBuildFNeg, LLVMBuildFRem, LLVMBuildFSub, LLVMBuildICmp,
    LLVMBuildLShr, LLVMBuildMul, LLVMBuildNeg, LLVMBuildOr, LLVMBuildSDiv, LLVMBuildSRem,
    LLVMBuildSelect, LLVMBuildShl, LLVMBuildSub, LLVMBuildXor, LLVMTypeOf,
};
use llvm_sys::prelude::{LLVMTypeRef, LLVMValueRef};

use super::function::FnLowering;

/// Field indices of the C++ `Soundfile` struct.
const SOUNDFILE_LENGTH: u32 = 1;
const SOUNDFILE_RATE: u32 = 2;
const SOUNDFILE_OFFSET: u32 = 3;
const SOUNDFILE_CHANNELS: u32 = 4;
use super::ir::Kind;
use crate::LlvmError;

/// How a host binds an `nffunction` function for the LLVM JIT, in the
/// message of an unbound name (`check_pointer_call`).
const LLVM_NFFUNCTION_BINDING: &str = "`LlvmCompileOptions::extern_functions` (the Rust API), \
     or `registerCForeignFunction` for a symbol of the process";

impl FnLowering<'_, '_> {
    pub(super) fn expr(&mut self, id: FirId) -> Result<LLVMValueRef, LlvmError> {
        let ir = self.ir;
        Ok(match match_fir(self.env.store, id) {
            FirMatch::Int32 { value, .. } => ir.const_i32(value),
            FirMatch::Int64 { value, .. } => ir.const_i64(value),
            FirMatch::Bool { value, .. } => ir.const_i8(u8::from(value)),
            FirMatch::Float32 { value, .. } => ir.const_f32(value),
            FirMatch::Float64 { value, .. } => ir.const_f64(value),
            FirMatch::NullValue { typ } => ir.null(ir.ty(&typ)?),
            FirMatch::LoadVar { name, access, typ } => {
                let (ptr, stored) = self.var_ptr(&name, access)?;
                let value = self.load(ir.ty(&stored)?, ptr);
                ir.coerce(value, &typ)?
            }
            FirMatch::LoadTable {
                name,
                access,
                index,
                typ,
            } => {
                let (ptr, elem) = self.element_ptr(&name, access, index)?;
                let value = self.load(ir.ty(&elem)?, ptr);
                ir.coerce(value, &typ)?
            }
            FirMatch::LoadVarAddress { name, access, .. } => self.var_address(&name, access)?,
            FirMatch::TeeVar {
                name,
                access,
                value,
                ..
            } => {
                let value = self.expr(value)?;
                let (ptr, typ) = self.var_ptr(&name, access)?;
                let value = ir.coerce(value, &typ)?;
                self.store(value, ptr);
                value
            }
            FirMatch::BinOp { op, lhs, rhs, typ } => self.binop(op, lhs, rhs, &typ)?,
            FirMatch::Neg { value, typ } => {
                let value = self.expr(value)?;
                let value = ir.coerce(value, &typ)?;
                // SAFETY: negation of a scalar of the right class.
                unsafe {
                    match ir.kind_of(value) {
                        Kind::Float | Kind::Double => {
                            LLVMBuildFNeg(ir.builder, value, c"".as_ptr())
                        }
                        Kind::Int(_) => LLVMBuildNeg(ir.builder, value, c"".as_ptr()),
                        other => return Err(self.err(format!("negation of {other:?}"))),
                    }
                }
            }
            FirMatch::Cast { typ, value } => {
                let value = self.expr(value)?;
                ir.coerce(value, &typ)?
            }
            // `-ftz 2`: the bits of a real as the integer of its width.
            FirMatch::Bitcast { typ, value } => {
                let value = self.expr(value)?;
                let ty = ir.ty(&typ)?;
                let same_width = matches!(
                    (ir.kind_of(value), ir.kind(ty)),
                    (Kind::Float, Kind::Int(32)) | (Kind::Double, Kind::Int(64))
                );
                if !same_width {
                    return Err(self.err(format!("bitcast to {typ:?}")));
                }
                // SAFETY: a bitcast between types of the same width.
                unsafe { LLVMBuildBitCast(ir.builder, value, ty, c"".as_ptr()) }
            }
            FirMatch::Select2 {
                cond,
                then_value,
                else_value,
                typ,
            } => {
                let cond = self.expr(cond)?;
                let cond = ir.truth(cond)?;
                let then_value = self.expr(then_value)?;
                let then_value = ir.coerce(then_value, &typ)?;
                let else_value = self.expr(else_value)?;
                let else_value = ir.coerce(else_value, &typ)?;
                // SAFETY: an `i1` condition and two values of one type.
                unsafe { LLVMBuildSelect(ir.builder, cond, then_value, else_value, c"".as_ptr()) }
            }
            FirMatch::FunCall { name, args, typ } => self.call(&name, &args, &typ)?,
            FirMatch::LoadSoundfileLength { var, part } => {
                self.soundfile_int(&var, SOUNDFILE_LENGTH, Some(part))?
            }
            FirMatch::LoadSoundfileRate { var, part } => {
                self.soundfile_int(&var, SOUNDFILE_RATE, Some(part))?
            }
            FirMatch::LoadSoundfileChannels { var } => {
                self.soundfile_int(&var, SOUNDFILE_CHANNELS, None)?
            }
            FirMatch::LoadSoundfileBuffer {
                var,
                chan,
                part,
                idx,
                typ,
            } => self.soundfile_sample(&var, chan, part, idx, &typ)?,
            other => return Err(self.err(format!("unsupported expression {other:?}"))),
        })
    }

    fn binop(
        &mut self,
        op: FirBinOp,
        lhs: FirId,
        rhs: FirId,
        typ: &FirType,
    ) -> Result<LLVMValueRef, LlvmError> {
        let ir = self.ir;
        let l = self.expr(lhs)?;
        let r = self.expr(rhs)?;
        if op.is_comparison() {
            let (l, r, real) = self.common_operands(l, r)?;
            let b = ir.builder;
            // SAFETY: a comparison of two values of one type.
            let flag = unsafe {
                if real {
                    let predicate = match op {
                        FirBinOp::Eq => LLVMRealOEQ,
                        FirBinOp::Ne => LLVMRealUNE,
                        FirBinOp::Lt => LLVMRealOLT,
                        FirBinOp::Le => LLVMRealOLE,
                        FirBinOp::Gt => LLVMRealOGT,
                        _ => LLVMRealOGE,
                    };
                    LLVMBuildFCmp(b, predicate, l, r, c"".as_ptr())
                } else {
                    let predicate = match op {
                        FirBinOp::Eq => LLVMIntEQ,
                        FirBinOp::Ne => LLVMIntNE,
                        FirBinOp::Lt => LLVMIntSLT,
                        FirBinOp::Le => LLVMIntSLE,
                        FirBinOp::Gt => LLVMIntSGT,
                        _ => LLVMIntSGE,
                    };
                    LLVMBuildICmp(b, predicate, l, r, c"".as_ptr())
                }
            };
            return ir.coerce(flag, typ);
        }
        let l = ir.coerce(l, typ)?;
        let r = ir.coerce(r, typ)?;
        let b = ir.builder;
        let n = c"".as_ptr();
        // SAFETY: arithmetic on two values of the result type.
        unsafe {
            Ok(match ir.kind_of(l) {
                Kind::Int(width) => match op {
                    FirBinOp::Add => LLVMBuildAdd(b, l, r, n),
                    FirBinOp::Sub => LLVMBuildSub(b, l, r, n),
                    FirBinOp::Mul => LLVMBuildMul(b, l, r, n),
                    FirBinOp::Div | FirBinOp::Rem => self.safe_division(op, l, r),
                    FirBinOp::And => LLVMBuildAnd(b, l, r, n),
                    FirBinOp::Or => LLVMBuildOr(b, l, r, n),
                    FirBinOp::Xor => LLVMBuildXor(b, l, r, n),
                    FirBinOp::Lsh | FirBinOp::ARsh | FirBinOp::LRsh => {
                        // The interpreter's `wrapping_shl`/`wrapping_shr`: the
                        // amount modulo the width, where LLVM gives poison.
                        let mask = llvm_sys::core::LLVMConstInt(
                            LLVMTypeOf(r),
                            u64::from(width.max(1) - 1),
                            0,
                        );
                        let r = LLVMBuildAnd(b, r, mask, n);
                        match op {
                            FirBinOp::Lsh => LLVMBuildShl(b, l, r, n),
                            FirBinOp::ARsh => LLVMBuildAShr(b, l, r, n),
                            _ => LLVMBuildLShr(b, l, r, n),
                        }
                    }
                    _ => unreachable!("comparisons are handled above"),
                },
                Kind::Float | Kind::Double => match op {
                    FirBinOp::Add => LLVMBuildFAdd(b, l, r, n),
                    FirBinOp::Sub => LLVMBuildFSub(b, l, r, n),
                    FirBinOp::Mul => LLVMBuildFMul(b, l, r, n),
                    FirBinOp::Div => LLVMBuildFDiv(b, l, r, n),
                    FirBinOp::Rem => LLVMBuildFRem(b, l, r, n),
                    other => return Err(self.err(format!("real operator {other:?}"))),
                },
                other => return Err(self.err(format!("operator {op:?} on {other:?}"))),
            })
        }
    }

    /// The C++ `Soundfile` struct (`architecture/faust/gui/Soundfile.h`):
    /// `{ void* fBuffers; int* fLength; int* fSR; int* fOffset; int
    /// fChannels; int fParts; bool fIsDouble; }`.
    fn soundfile_type(&self) -> LLVMTypeRef {
        let ir = self.ir;
        let mut fields = [ir.ptr, ir.ptr, ir.ptr, ir.ptr, ir.i32, ir.i32, ir.i8];
        // SAFETY: a literal struct of valid field types.
        unsafe {
            llvm_sys::core::LLVMStructTypeInContext(
                ir.ctx,
                fields.as_mut_ptr(),
                fields.len() as u32,
                0,
            )
        }
    }

    /// The `Soundfile*` held by the struct field `var`.
    fn soundfile(&self, var: &str) -> Result<LLVMValueRef, LlvmError> {
        let (ptr, _) = self.var_ptr(var, fir::AccessType::Struct)?;
        Ok(self.load(self.ir.ptr, ptr))
    }

    /// `fLength[part]`, `fSR[part]`, or `fChannels` (no part).
    fn soundfile_int(
        &mut self,
        var: &str,
        field: u32,
        part: Option<FirId>,
    ) -> Result<LLVMValueRef, LlvmError> {
        let ir = self.ir;
        let sound = self.soundfile(var)?;
        let ty = self.soundfile_type();
        let slot = self.gep(ty, sound, &[ir.const_i32(0), ir.const_i32(field as i32)]);
        Ok(match part {
            None => self.load(ir.i32, slot),
            Some(part) => {
                let array = self.load(ir.ptr, slot);
                let part = self.expr(part)?;
                let part = ir.coerce_to(part, ir.i64)?;
                let element = self.gep(ir.i32, array, &[part]);
                self.load(ir.i32, element)
            }
        })
    }

    /// `((FAUSTFLOAT**)fBuffers)[chan][fOffset[part] + idx]`, as the C++
    /// backends read it (Cranelift: `lower_load_soundfile_buffer`).
    fn soundfile_sample(
        &mut self,
        var: &str,
        chan: FirId,
        part: FirId,
        idx: FirId,
        typ: &FirType,
    ) -> Result<LLVMValueRef, LlvmError> {
        let ir = self.ir;
        let offset = self.soundfile_int(var, SOUNDFILE_OFFSET, Some(part))?;
        let sound = self.soundfile(var)?;
        let ty = self.soundfile_type();
        let buffers_slot = self.gep(ty, sound, &[ir.const_i32(0), ir.const_i32(0)]);
        let buffers = self.load(ir.ptr, buffers_slot);
        let chan = self.expr(chan)?;
        let chan = ir.coerce_to(chan, ir.i64)?;
        let channel_slot = self.gep(ir.ptr, buffers, &[chan]);
        let channel = self.load(ir.ptr, channel_slot);
        let idx = self.expr(idx)?;
        let idx = ir.coerce_to(idx, ir.i32)?;
        // SAFETY: an `i32` addition.
        let index = unsafe { LLVMBuildAdd(ir.builder, offset, idx, c"".as_ptr()) };
        let index = ir.coerce_to(index, ir.i64)?;
        let elem = ir.ty(typ)?;
        let sample = self.gep(elem, channel, &[index]);
        Ok(self.load(elem, sample))
    }

    /// Integer `/` and `%` with the interpreter's definition of the cases C
    /// leaves undefined (`executor.rs`, `DivInt`/`RemInt`): a zero divisor
    /// gives 0, and `MIN / -1` wraps to `MIN` (`MIN % -1` is 0). LLVM's
    /// `sdiv`/`srem` are undefined there, and x86 `idiv` traps.
    fn safe_division(&self, op: FirBinOp, l: LLVMValueRef, r: LLVMValueRef) -> LLVMValueRef {
        let b = self.ir.builder;
        let n = c"".as_ptr();
        // SAFETY: integer operations on two values of one integer type; the
        // divisor reaching `sdiv`/`srem` is never 0 nor -1.
        unsafe {
            let ty = LLVMTypeOf(r);
            let zero = llvm_sys::core::LLVMConstInt(ty, 0, 0);
            let one = llvm_sys::core::LLVMConstInt(ty, 1, 0);
            let minus_one = llvm_sys::core::LLVMConstAllOnes(ty);
            let is_zero = LLVMBuildICmp(b, LLVMIntEQ, r, zero, n);
            let is_minus_one = LLVMBuildICmp(b, LLVMIntEQ, r, minus_one, n);
            let special = LLVMBuildOr(b, is_zero, is_minus_one, n);
            let divisor = LLVMBuildSelect(b, special, one, r, n);
            if op == FirBinOp::Div {
                let quotient = LLVMBuildSDiv(b, l, divisor, n);
                let negated = LLVMBuildSub(b, zero, l, n);
                let by_minus_one = LLVMBuildSelect(b, is_minus_one, negated, quotient, n);
                LLVMBuildSelect(b, is_zero, zero, by_minus_one, n)
            } else {
                let remainder = LLVMBuildSRem(b, l, divisor, n);
                LLVMBuildSelect(b, special, zero, remainder, n)
            }
        }
    }

    /// Brings two comparison operands to one type: the wider real if either
    /// is real, else the wider integer. Returns whether it is real.
    fn common_operands(
        &self,
        l: LLVMValueRef,
        r: LLVMValueRef,
    ) -> Result<(LLVMValueRef, LLVMValueRef, bool), LlvmError> {
        let ir = self.ir;
        let target: LLVMTypeRef = match (ir.kind_of(l), ir.kind_of(r)) {
            (Kind::Double, _) | (_, Kind::Double) => ir.f64,
            (Kind::Float, _) | (_, Kind::Float) => ir.f32,
            (Kind::Int(a), Kind::Int(b)) => {
                // SAFETY: valid values.
                unsafe { if a >= b { LLVMTypeOf(l) } else { LLVMTypeOf(r) } }
            }
            (a, b) => return Err(self.err(format!("comparison of {a:?} with {b:?}"))),
        };
        let real = matches!(ir.kind(target), Kind::Float | Kind::Double);
        Ok((ir.coerce_to(l, target)?, ir.coerce_to(r, target)?, real))
    }

    /// A call to a function of the module, else to a host function.
    fn call(
        &mut self,
        name: &str,
        args: &[FirId],
        typ: &FirType,
    ) -> Result<LLVMValueRef, LlvmError> {
        let ir = self.ir;
        let mut values = Vec::with_capacity(args.len());
        for &arg in args {
            values.push(self.expr(arg)?);
        }
        if let Some(function) = self.env.functions.get(name) {
            if function.params.len() != values.len() {
                return Err(self.err(format!("`{name}` called with {} arguments", values.len())));
            }
            let mut converted = Vec::with_capacity(values.len());
            for (value, param) in values.into_iter().zip(&function.params) {
                converted.push(ir.coerce(value, param)?);
            }
            let result = ir.call(function.fn_ty, function.value, &converted);
            return if function.ret == FirType::Void {
                Ok(result)
            } else {
                ir.coerce(result, typ)
            };
        }
        // An `nffunction` call (`void name(&in, &out)`): checked against
        // the signature of its `extern_functions` binding, if any, as on
        // Cranelift, and refused with LLVM's binding entry points when it is
        // bound neither there nor among the process's symbols (which carry
        // no signature).
        if *typ == FirType::Void && !self.env.options.process_functions.iter().any(|f| f == name) {
            let arg_types: Vec<FirType> = args
                .iter()
                .map(|&arg| match match_fir(self.env.store, arg) {
                    FirMatch::LoadVarAddress { typ, .. } => typ,
                    _ => FirType::Void,
                })
                .collect();
            check_pointer_call(
                name,
                &arg_types,
                self.env.options.externs,
                LLVM_NFFUNCTION_BINDING,
            )
            .map_err(LlvmError::Unsupported)?;
        }
        let (function, fn_ty, params) = self.env.host_function(name, typ, &values)?;
        let mut converted = Vec::with_capacity(values.len());
        for (value, param) in values.into_iter().zip(params) {
            converted.push(ir.coerce_to(value, param)?);
        }
        let result = ir.call(fn_ty, function, &converted);
        ir.coerce(result, typ)
    }
}
