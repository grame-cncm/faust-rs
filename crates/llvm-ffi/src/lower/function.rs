//! FIR functions and statements.
//!
//! Every FIR local (stack, loop, and the function's own arguments) lives in
//! an `alloca` of the entry block, which `mem2reg`/SROA promote to registers
//! during optimization, as in the C++ LLVM backend. Loops reload their
//! variable, so a body that assigns it behaves as the C `for`.
//!
//! Control flow follows the Cranelift lowering (`lower_simple_for`,
//! `lower_for_loop`, `lower_switch_stmt`, `lower_shift_array_var_struct`) so
//! the two JITs agree: a `SimpleForLoop` evaluates its bound once, a
//! `ForLoop` its end at every iteration, a `Switch` compares the cases in
//! order.

use std::collections::HashMap;

use fir::{AccessType, FirId, FirMatch, FirType, NamedType, match_fir};
use llvm_sys::LLVMIntPredicate::{LLVMIntEQ, LLVMIntSGE, LLVMIntSGT, LLVMIntSLT};
use llvm_sys::core::{
    LLVMAddAttributeAtIndex, LLVMAppendBasicBlockInContext, LLVMBuildAdd, LLVMBuildAlloca,
    LLVMBuildBr, LLVMBuildCondBr, LLVMBuildICmp, LLVMBuildLoad2, LLVMBuildMemMove, LLVMBuildMemSet,
    LLVMBuildRet, LLVMBuildRetVoid, LLVMBuildStore, LLVMBuildSub, LLVMCreateBuilderInContext,
    LLVMCreateEnumAttribute, LLVMDisposeBuilder, LLVMGetBasicBlockTerminator,
    LLVMGetEnumAttributeKindForName, LLVMGetInsertBlock, LLVMGetParam, LLVMPositionBuilderAtEnd,
    LLVMTypeOf,
};
use llvm_sys::prelude::{LLVMBasicBlockRef, LLVMBuilderRef, LLVMTypeRef, LLVMValueRef};
use llvm_sys::target::{LLVMABISizeOfType, LLVMGetModuleDataLayout};

use super::ModuleEnv;
use super::ir::{Ir, c_name, unsupported};
use crate::LlvmError;
use crate::sys::Owned;

/// A local variable: its `alloca` and its (canonical) FIR type.
#[derive(Clone)]
pub(super) struct Local {
    pub(super) ptr: LLVMValueRef,
    pub(super) typ: FirType,
}

/// The lowering of one function body.
pub(super) struct FnLowering<'m, 'a> {
    pub(super) env: &'m ModuleEnv<'a>,
    pub(super) ir: &'m Ir,
    function: LLVMValueRef,
    ret: FirType,
    allocas: Owned<LLVMBuilderRef>,
    pub(super) locals: HashMap<String, Local>,
    /// The FIR function name, for error messages.
    pub(super) name: String,
}

/// Lowers the body of the declared function `name`.
pub(super) fn lower_function(
    env: &ModuleEnv<'_>,
    name: &str,
    args: &[NamedType],
    body: FirId,
) -> Result<(), LlvmError> {
    fir::on_compile_stack(|| {
        let declared = &env.functions[name];
        let ir = &env.ir;
        // SAFETY: blocks of a function of this module; the builders are
        // owned and disposed of.
        unsafe {
            let entry = LLVMAppendBasicBlockInContext(ir.ctx, declared.value, c"entry".as_ptr());
            let start = LLVMAppendBasicBlockInContext(ir.ctx, declared.value, c"body".as_ptr());
            let allocas = Owned::new(LLVMCreateBuilderInContext(ir.ctx), LLVMDisposeBuilder);
            LLVMPositionBuilderAtEnd(allocas.get(), entry);
            let mut lowering = FnLowering {
                env,
                ir,
                function: declared.value,
                ret: declared.ret.clone(),
                allocas,
                locals: HashMap::new(),
                name: name.to_owned(),
            };
            for (index, (arg, typ)) in args.iter().zip(&declared.params).enumerate() {
                let ptr = lowering.alloca(&arg.name, typ)?;
                LLVMBuildStore(
                    lowering.allocas.get(),
                    LLVMGetParam(declared.value, index as u32),
                    ptr,
                );
            }
            LLVMPositionBuilderAtEnd(ir.builder, start);
            lowering.stmt(body)?;
            if !lowering.terminated() {
                lowering.default_return()?;
            }
            LLVMPositionBuilderAtEnd(lowering.allocas.get(), entry);
            LLVMBuildBr(lowering.allocas.get(), start);
        }
        Ok(())
    })
}

/// Marks a host math function as pure: no memory access, no unwinding.
pub(super) fn mark_pure(ir: &Ir, function: LLVMValueRef) {
    for (name, value) in [("memory", 0_u64), ("nounwind", 0), ("willreturn", 0)] {
        // SAFETY: function attributes from the context; `memory` with value
        // 0 is `memory(none)`.
        unsafe {
            let kind = LLVMGetEnumAttributeKindForName(name.as_ptr().cast(), name.len());
            let attribute = LLVMCreateEnumAttribute(ir.ctx, kind, value);
            LLVMAddAttributeAtIndex(function, u32::MAX, attribute);
        }
    }
}

/// Adds the enum attribute `name` to parameter `index` of `function`.
pub(super) fn add_param_attribute(ir: &Ir, function: LLVMValueRef, index: usize, name: &str) {
    // SAFETY: a parameter attribute from the context; LLVM numbers
    // parameters from 1 (0 is the return value).
    unsafe {
        let kind = LLVMGetEnumAttributeKindForName(name.as_ptr().cast(), name.len());
        let attribute = LLVMCreateEnumAttribute(ir.ctx, kind, 0);
        LLVMAddAttributeAtIndex(function, index as u32 + 1, attribute);
    }
}

impl FnLowering<'_, '_> {
    pub(super) fn err(&self, message: impl std::fmt::Display) -> LlvmError {
        unsupported(format!("in `{}`: {message}", self.name))
    }

    /// A new `alloca` of the entry block, bound to `name`.
    fn alloca(&mut self, name: &str, typ: &FirType) -> Result<LLVMValueRef, LlvmError> {
        let ty = self.ir.ty(typ)?;
        let c_name = c_name(name)?;
        // SAFETY: an alloca of a valid type in the entry block.
        let ptr = unsafe { LLVMBuildAlloca(self.allocas.get(), ty, c_name.as_ptr()) };
        self.locals.insert(
            name.to_owned(),
            Local {
                ptr,
                typ: self.ir.canon(typ),
            },
        );
        Ok(ptr)
    }

    pub(super) fn local(&self, name: &str) -> Result<Local, LlvmError> {
        self.locals
            .get(name)
            .cloned()
            .ok_or_else(|| self.err(format!("unknown variable `{name}`")))
    }

    pub(super) fn block(&self, name: &str) -> LLVMBasicBlockRef {
        let name = c_name(name).unwrap_or_default();
        // SAFETY: a block appended to this function.
        unsafe { LLVMAppendBasicBlockInContext(self.ir.ctx, self.function, name.as_ptr()) }
    }

    pub(super) fn position(&self, block: LLVMBasicBlockRef) {
        // SAFETY: a block of this function.
        unsafe { LLVMPositionBuilderAtEnd(self.ir.builder, block) }
    }

    pub(super) fn terminated(&self) -> bool {
        // SAFETY: the builder is positioned in a block.
        unsafe { !LLVMGetBasicBlockTerminator(LLVMGetInsertBlock(self.ir.builder)).is_null() }
    }

    /// Branches to `block` unless the current block already ended.
    pub(super) fn jump(&self, block: LLVMBasicBlockRef) {
        if !self.terminated() {
            // SAFETY: a branch to a block of this function.
            unsafe { LLVMBuildBr(self.ir.builder, block) };
        }
    }

    fn cond_br(&self, cond: LLVMValueRef, then: LLVMBasicBlockRef, other: LLVMBasicBlockRef) {
        // SAFETY: `cond` is an `i1`, the blocks belong to this function.
        unsafe { LLVMBuildCondBr(self.ir.builder, cond, then, other) };
    }

    pub(super) fn load(&self, ty: LLVMTypeRef, ptr: LLVMValueRef) -> LLVMValueRef {
        // SAFETY: a load of `ty` from a pointer to it.
        unsafe { LLVMBuildLoad2(self.ir.builder, ty, ptr, c"".as_ptr()) }
    }

    pub(super) fn store(&self, value: LLVMValueRef, ptr: LLVMValueRef) {
        // SAFETY: a store of a value to a pointer to its type.
        unsafe { LLVMBuildStore(self.ir.builder, value, ptr) };
    }

    fn default_return(&self) -> Result<(), LlvmError> {
        // SAFETY: a return of the function's type.
        unsafe {
            if self.ret == FirType::Void {
                LLVMBuildRetVoid(self.ir.builder);
            } else {
                LLVMBuildRet(self.ir.builder, self.ir.null(self.ir.ty(&self.ret)?));
            }
        }
        Ok(())
    }

    /// After a `return`: later statements go to an unreachable block.
    fn continue_after_return(&self) {
        let dead = self.block("after.return");
        self.position(dead);
    }

    pub(super) fn stmt(&mut self, id: FirId) -> Result<(), LlvmError> {
        match match_fir(self.env.store, id) {
            FirMatch::Block(items) => {
                for item in items {
                    self.stmt(item)?;
                }
            }
            FirMatch::DeclareVar {
                name,
                typ,
                access: AccessType::Stack | AccessType::Loop,
                init,
            } => self.declare_local(&name, &typ, init)?,
            FirMatch::StoreVar {
                name,
                access,
                value,
            } => {
                let value = self.expr(value)?;
                self.store_var(&name, access, value)?;
            }
            FirMatch::StoreTable {
                name,
                access,
                index,
                value,
            } => {
                let (ptr, elem) = self.element_ptr(&name, access, index)?;
                let value = self.expr(value)?;
                let value = self.ir.coerce(value, &elem)?;
                self.store(value, ptr);
            }
            FirMatch::ShiftArrayVar {
                name,
                access: AccessType::Struct,
                delay,
            } => self.shift_array(&name, delay)?,
            FirMatch::If {
                cond,
                then_block,
                else_block,
            } => self.if_stmt(cond, then_block, else_block)?,
            FirMatch::Control { cond, stmt } => self.if_stmt(cond, stmt, None)?,
            FirMatch::Switch {
                cond,
                cases,
                default,
            } => self.switch(cond, &cases, default)?,
            FirMatch::SimpleForLoop {
                var,
                upper,
                body,
                is_reverse,
            } => self.simple_for(&var, upper, body, is_reverse)?,
            FirMatch::ForLoop {
                var,
                init,
                end,
                step,
                body,
                is_reverse,
            } => self.for_loop(&var, init, end, step, body, is_reverse)?,
            FirMatch::WhileLoop { cond, body } => self.while_loop(cond, body)?,
            FirMatch::Drop(value) => {
                self.expr(value)?;
            }
            FirMatch::Return(value) => {
                match value {
                    Some(value) => {
                        let value = self.expr(value)?;
                        let value = self.ir.coerce(value, &self.ret)?;
                        // SAFETY: a return of the function's type.
                        unsafe { LLVMBuildRet(self.ir.builder, value) };
                    }
                    None => self.default_return()?,
                }
                self.continue_after_return();
            }
            FirMatch::Label(_) | FirMatch::NullStatement => {}
            // UI declarations only occur in `buildUserInterface`, which is
            // not compiled.
            other => return Err(self.err(format!("unsupported statement {other:?}"))),
        }
        Ok(())
    }

    fn declare_local(
        &mut self,
        name: &str,
        typ: &FirType,
        init: Option<FirId>,
    ) -> Result<(), LlvmError> {
        let ptr = self.alloca(name, typ)?;
        if let FirType::Array(elem, len) = typ {
            let elem_ty = self.ir.ty(elem)?;
            match init.map(|init| match_fir(self.env.store, init)) {
                None => self.zero_fill(ptr, typ)?,
                Some(FirMatch::ValueArray { values, .. }) => {
                    for (index, value) in values.into_iter().enumerate() {
                        let value = self.expr(value)?;
                        let value = self.ir.coerce(value, elem)?;
                        let slot = self.array_slot(self.ir.ty(typ)?, ptr, index)?;
                        self.store(value, slot);
                    }
                }
                Some(other) => {
                    let values: Vec<LLVMValueRef> = match other {
                        FirMatch::Int32Array { values, .. } => {
                            values.into_iter().map(|v| self.ir.const_i32(v)).collect()
                        }
                        FirMatch::Float32Array { values, .. } => {
                            values.into_iter().map(|v| self.ir.const_f32(v)).collect()
                        }
                        FirMatch::Float64Array { values, .. } => {
                            values.into_iter().map(|v| self.ir.const_f64(v)).collect()
                        }
                        other => {
                            return Err(self.err(format!("array initializer {other:?}")));
                        }
                    };
                    if values.len() > *len {
                        return Err(self.err(format!("`{name}` has too many initializers")));
                    }
                    self.zero_fill(ptr, typ)?;
                    for (index, value) in values.into_iter().enumerate() {
                        let value = self.ir.coerce_to(value, elem_ty)?;
                        let slot = self.array_slot(self.ir.ty(typ)?, ptr, index)?;
                        self.store(value, slot);
                    }
                }
            }
            return Ok(());
        }
        let ty = self.ir.ty(typ)?;
        let value = match init {
            Some(init) => {
                let value = self.expr(init)?;
                self.ir.coerce_to(value, ty)?
            }
            // As Cranelift: an uninitialized local starts at zero.
            None => self.ir.null(ty),
        };
        self.store(value, ptr);
        Ok(())
    }

    fn zero_fill(&self, ptr: LLVMValueRef, typ: &FirType) -> Result<(), LlvmError> {
        let ty = self.ir.ty(typ)?;
        // SAFETY: a memset over the whole object `ptr` points to.
        unsafe {
            let size = LLVMABISizeOfType(LLVMGetModuleDataLayout(self.ir.module), ty);
            LLVMBuildMemSet(
                self.ir.builder,
                ptr,
                self.ir.const_i8(0),
                self.ir.const_i64(size as i64),
                1,
            );
        }
        Ok(())
    }

    fn array_slot(
        &self,
        array_ty: LLVMTypeRef,
        base: LLVMValueRef,
        index: usize,
    ) -> Result<LLVMValueRef, LlvmError> {
        let index = i64::try_from(index).map_err(|_| self.err("array index overflow"))?;
        Ok(self.gep(
            array_ty,
            base,
            &[self.ir.const_i32(0), self.ir.const_i64(index)],
        ))
    }

    fn store_var(
        &mut self,
        name: &str,
        access: AccessType,
        value: LLVMValueRef,
    ) -> Result<(), LlvmError> {
        let (ptr, typ) = self.var_ptr(name, access)?;
        let value = self.ir.coerce(value, &typ)?;
        self.store(value, ptr);
        Ok(())
    }

    /// `name[i] = name[i - 1]` from `min(delay, len - 1)` down to 1, as one
    /// `memmove` of the first `min(delay, len - 1)` elements one slot up
    /// (Cranelift: `lower_shift_array_var_struct`).
    fn shift_array(&mut self, name: &str, delay: i32) -> Result<(), LlvmError> {
        let field = self
            .env
            .layout
            .fields
            .get(name)
            .cloned()
            .ok_or_else(|| self.err(format!("unknown field `{name}`")))?;
        let FirType::Array(elem, len) = &field.typ else {
            return Err(self.err(format!("`ShiftArrayVar` on scalar field `{name}`")));
        };
        let shift = (delay.max(0) as usize).min(len.saturating_sub(1));
        if shift == 0 {
            return Ok(());
        }
        let elem_ty = self.ir.ty(elem)?;
        let (first, second) = if field.external {
            // `-mem0`: the struct holds the table's address.
            let slot = self.field_ptr(&field)?;
            let base = self.load(self.ir.ptr, slot);
            (
                self.gep(elem_ty, base, &[self.ir.const_i64(0)]),
                self.gep(elem_ty, base, &[self.ir.const_i64(1)]),
            )
        } else {
            let array_ty = self.ir.ty(&field.typ)?;
            let base = self.field_ptr(&field)?;
            (
                self.array_slot(array_ty, base, 0)?,
                self.array_slot(array_ty, base, 1)?,
            )
        };
        // SAFETY: both ranges lie inside the field; memmove allows overlap.
        unsafe {
            let size = LLVMABISizeOfType(LLVMGetModuleDataLayout(self.ir.module), elem_ty);
            LLVMBuildMemMove(
                self.ir.builder,
                second,
                1,
                first,
                1,
                self.ir.const_i64((size as usize * shift) as i64),
            );
        }
        Ok(())
    }

    fn if_stmt(
        &mut self,
        cond: FirId,
        then_block: FirId,
        else_block: Option<FirId>,
    ) -> Result<(), LlvmError> {
        let cond = self.expr(cond)?;
        let cond = self.ir.truth(cond)?;
        let then_b = self.block("then");
        let else_b = self.block("else");
        let cont = self.block("endif");
        self.cond_br(cond, then_b, else_b);
        self.position(then_b);
        self.stmt(then_block)?;
        self.jump(cont);
        self.position(else_b);
        if let Some(else_block) = else_block {
            self.stmt(else_block)?;
        }
        self.jump(cont);
        self.position(cont);
        Ok(())
    }

    fn switch(
        &mut self,
        cond: FirId,
        cases: &[(i64, FirId)],
        default: Option<FirId>,
    ) -> Result<(), LlvmError> {
        let value = self.expr(cond)?;
        // SAFETY: a valid value.
        let ty = unsafe { LLVMTypeOf(value) };
        if !matches!(self.ir.kind(ty), super::ir::Kind::Int(_)) {
            return Err(self.err("`Switch` on a non-integer"));
        }
        let cont = self.block("endswitch");
        for (case, body) in cases {
            let then_b = self.block("case");
            let next = self.block("next");
            // SAFETY: a comparison with a constant of the same type.
            let matched = unsafe {
                let constant = llvm_sys::core::LLVMConstInt(ty, *case as u64, 1);
                LLVMBuildICmp(self.ir.builder, LLVMIntEQ, value, constant, c"".as_ptr())
            };
            self.cond_br(matched, then_b, next);
            self.position(then_b);
            self.stmt(*body)?;
            self.jump(cont);
            self.position(next);
        }
        if let Some(default) = default {
            self.stmt(default)?;
        }
        self.jump(cont);
        self.position(cont);
        Ok(())
    }

    fn simple_for(
        &mut self,
        var: &str,
        upper: FirId,
        body: FirId,
        reverse: bool,
    ) -> Result<(), LlvmError> {
        let upper = self.expr(upper)?;
        let upper = self.ir.coerce(upper, &FirType::Int32)?;
        let saved = self.locals.get(var).cloned();
        let ptr = self.alloca(var, &FirType::Int32)?;
        let one = self.ir.const_i32(1);
        let zero = self.ir.const_i32(0);
        // SAFETY: integer arithmetic on `i32` values.
        let init = unsafe {
            if reverse {
                LLVMBuildSub(self.ir.builder, upper, one, c"".as_ptr())
            } else {
                zero
            }
        };
        self.store(init, ptr);
        let header = self.block("for.header");
        let body_b = self.block("for.body");
        let exit = self.block("for.exit");
        self.jump(header);
        self.position(header);
        let i = self.load(self.ir.i32, ptr);
        // SAFETY: comparisons of `i32` values.
        let cond = unsafe {
            if reverse {
                LLVMBuildICmp(self.ir.builder, LLVMIntSGE, i, zero, c"".as_ptr())
            } else {
                LLVMBuildICmp(self.ir.builder, LLVMIntSLT, i, upper, c"".as_ptr())
            }
        };
        self.cond_br(cond, body_b, exit);
        self.position(body_b);
        self.stmt(body)?;
        if !self.terminated() {
            let i = self.load(self.ir.i32, ptr);
            // SAFETY: as above.
            let next = unsafe {
                if reverse {
                    LLVMBuildSub(self.ir.builder, i, one, c"".as_ptr())
                } else {
                    LLVMBuildAdd(self.ir.builder, i, one, c"".as_ptr())
                }
            };
            self.store(next, ptr);
            self.jump(header);
        }
        self.restore(var, saved);
        self.position(exit);
        Ok(())
    }

    fn for_loop(
        &mut self,
        var: &str,
        init: FirId,
        end: FirId,
        step: FirId,
        body: FirId,
        reverse: bool,
    ) -> Result<(), LlvmError> {
        let saved = self.locals.get(var).cloned();
        // `init` is a `DeclareVar` of the loop variable (FIR contract).
        match match_fir(self.env.store, init) {
            FirMatch::DeclareVar { .. } => self.stmt(init)?,
            _ => {
                let value = self.expr(init)?;
                let ptr = self.alloca(var, &FirType::Int32)?;
                let value = self.ir.coerce(value, &FirType::Int32)?;
                self.store(value, ptr);
            }
        }
        let local = self.local(var)?;
        let ty = self.ir.ty(&local.typ)?;
        let header = self.block("loop.header");
        let body_b = self.block("loop.body");
        let exit = self.block("loop.exit");
        self.jump(header);
        self.position(header);
        let i = self.load(ty, local.ptr);
        let end = self.expr(end)?;
        let end = self.ir.coerce_to(end, ty)?;
        let predicate = if reverse { LLVMIntSGT } else { LLVMIntSLT };
        // SAFETY: a comparison of two values of the loop variable's type.
        let cond = unsafe { LLVMBuildICmp(self.ir.builder, predicate, i, end, c"".as_ptr()) };
        self.cond_br(cond, body_b, exit);
        self.position(body_b);
        self.stmt(body)?;
        if !self.terminated() {
            let step = self.expr(step)?;
            let step = self.ir.coerce_to(step, ty)?;
            let i = self.load(ty, local.ptr);
            // SAFETY: an addition of two values of the same integer type.
            let next = unsafe { LLVMBuildAdd(self.ir.builder, i, step, c"".as_ptr()) };
            self.store(next, local.ptr);
            self.jump(header);
        }
        self.restore(var, saved);
        self.position(exit);
        Ok(())
    }

    fn while_loop(&mut self, cond: FirId, body: FirId) -> Result<(), LlvmError> {
        let header = self.block("while.header");
        let body_b = self.block("while.body");
        let exit = self.block("while.exit");
        self.jump(header);
        self.position(header);
        let cond = self.expr(cond)?;
        let cond = self.ir.truth(cond)?;
        self.cond_br(cond, body_b, exit);
        self.position(body_b);
        self.stmt(body)?;
        self.jump(header);
        self.position(exit);
        Ok(())
    }

    fn restore(&mut self, var: &str, saved: Option<Local>) {
        match saved {
            Some(local) => {
                self.locals.insert(var.to_owned(), local);
            }
            None => {
                self.locals.remove(var);
            }
        }
    }

    pub(super) fn gep(
        &self,
        ty: LLVMTypeRef,
        base: LLVMValueRef,
        indices: &[LLVMValueRef],
    ) -> LLVMValueRef {
        let mut indices = indices.to_vec();
        // SAFETY: indices valid for `ty`; the caller computes them from the
        // FIR, whose indices the program keeps in bounds, as in C.
        unsafe {
            llvm_sys::core::LLVMBuildGEP2(
                self.ir.builder,
                ty,
                base,
                indices.as_mut_ptr(),
                indices.len() as u32,
                c"".as_ptr(),
            )
        }
    }

    /// The `dsp` pointer, the function's `dsp` argument.
    pub(super) fn dsp(&self) -> Result<LLVMValueRef, LlvmError> {
        let local = self.local("dsp")?;
        Ok(self.load(self.ir.ptr, local.ptr))
    }

    pub(super) fn field_ptr(&self, field: &super::Field) -> Result<LLVMValueRef, LlvmError> {
        let dsp = self.dsp()?;
        Ok(self.gep(
            self.env.layout.struct_ty,
            dsp,
            &[self.ir.const_i32(0), self.ir.const_i32(field.index as i32)],
        ))
    }

    /// The address and FIR type of the scalar variable `name`.
    pub(super) fn var_ptr(
        &self,
        name: &str,
        access: AccessType,
    ) -> Result<(LLVMValueRef, FirType), LlvmError> {
        match access {
            AccessType::Struct => {
                let field = self
                    .env
                    .layout
                    .fields
                    .get(name)
                    .ok_or_else(|| self.err(format!("unknown field `{name}`")))?;
                Ok((self.field_ptr(field)?, self.ir.canon(&field.typ)))
            }
            AccessType::Static => {
                let var = self
                    .env
                    .statics
                    .get(name)
                    .ok_or_else(|| self.err(format!("unknown static `{name}`")))?;
                Ok((var.global, self.ir.canon(&var.typ)))
            }
            AccessType::Stack | AccessType::Loop | AccessType::FunArgs => {
                let local = self.local(name)?;
                Ok((local.ptr, local.typ))
            }
            AccessType::Global => {
                let var =
                    self.env.externals.get(name).ok_or_else(|| {
                        self.err(format!("undeclared external variable `{name}`"))
                    })?;
                Ok((var.global, self.ir.canon(&var.typ)))
            }
        }
    }

    /// The address a `LoadVarAddress` takes: the storage of `name` itself.
    ///
    /// Under `-mem0` a table moved to the manager's storage leaves only its
    /// address in the struct field (or the static global), as
    /// [`Self::element_ptr`] reads it; the address of that slot would be the
    /// address of a pointer, and a callee writing the table through it
    /// overwrites the fields around it. `nffunction` is the only producer of
    /// `LoadVarAddress` (its argument and result arrays).
    pub(super) fn var_address(
        &self,
        name: &str,
        access: AccessType,
    ) -> Result<LLVMValueRef, LlvmError> {
        match access {
            AccessType::Struct => {
                let field = self
                    .env
                    .layout
                    .fields
                    .get(name)
                    .ok_or_else(|| self.err(format!("unknown field `{name}`")))?;
                let slot = self.field_ptr(field)?;
                if field.external {
                    return Ok(self.load(self.ir.ptr, slot));
                }
                Ok(slot)
            }
            AccessType::Static => {
                let var = self
                    .env
                    .statics
                    .get(name)
                    .ok_or_else(|| self.err(format!("unknown static `{name}`")))?;
                if var.external {
                    return Ok(self.load(self.ir.ptr, var.global));
                }
                Ok(var.global)
            }
            _ => Ok(self.var_ptr(name, access)?.0),
        }
    }

    /// The address and element type of `name[index]`.
    pub(super) fn element_ptr(
        &mut self,
        name: &str,
        access: AccessType,
        index: FirId,
    ) -> Result<(LLVMValueRef, FirType), LlvmError> {
        let index = self.expr(index)?;
        let index = self.ir.coerce_to(index, self.ir.i64)?;
        match access {
            AccessType::Struct => {
                let field = self
                    .env
                    .layout
                    .fields
                    .get(name)
                    .cloned()
                    .ok_or_else(|| self.err(format!("unknown field `{name}`")))?;
                let FirType::Array(elem, _) = &field.typ else {
                    return Err(self.err(format!("table access to scalar field `{name}`")));
                };
                let elem = self.ir.canon(elem);
                if field.external {
                    // `-mem0`: the struct holds the table's address.
                    let slot = self.field_ptr(&field)?;
                    let base = self.load(self.ir.ptr, slot);
                    let ptr = self.gep(self.ir.ty(&elem)?, base, &[index]);
                    return Ok((ptr, elem));
                }
                let dsp = self.dsp()?;
                let ptr = self.gep(
                    self.env.layout.struct_ty,
                    dsp,
                    &[
                        self.ir.const_i32(0),
                        self.ir.const_i32(field.index as i32),
                        index,
                    ],
                );
                Ok((ptr, elem))
            }
            AccessType::Static => {
                let var = self
                    .env
                    .statics
                    .get(name)
                    .ok_or_else(|| self.err(format!("unknown static `{name}`")))?;
                let FirType::Array(elem, _) = &var.typ else {
                    return Err(self.err(format!("table access to static scalar `{name}`")));
                };
                if var.external {
                    // `-mem0`: the global holds the table's address.
                    let elem = self.ir.canon(elem);
                    let base = self.load(self.ir.ptr, var.global);
                    let ptr = self.gep(self.ir.ty(&elem)?, base, &[index]);
                    return Ok((ptr, elem));
                }
                let ptr = self.gep(
                    self.ir.ty(&var.typ)?,
                    var.global,
                    &[self.ir.const_i32(0), index],
                );
                Ok((ptr, self.ir.canon(elem)))
            }
            AccessType::Stack | AccessType::Loop | AccessType::FunArgs => {
                let local = self.local(name)?;
                match &local.typ {
                    FirType::Array(elem, _) => {
                        let ptr = self.gep(
                            self.ir.ty(&local.typ)?,
                            local.ptr,
                            &[self.ir.const_i32(0), index],
                        );
                        Ok((ptr, self.ir.canon(elem)))
                    }
                    FirType::Ptr(elem) => {
                        let base = self.load(self.ir.ptr, local.ptr);
                        let elem = self.ir.canon(elem);
                        let ptr = self.gep(self.ir.ty(&elem)?, base, &[index]);
                        Ok((ptr, elem))
                    }
                    other => Err(self.err(format!("table access to `{name}` of type {other:?}"))),
                }
            }
            AccessType::Global => Err(self.err(format!("external table `{name}`"))),
        }
    }
}
