//! LLVM types, constants and the C conversions FIR relies on.
//!
//! The conversions mirror the Cranelift backend's
//! (`codegen/src/backends/cranelift/lowering.rs`, `coerce_value_to_fir_type`),
//! so both JITs compute the same values:
//! - a `Bool` is an `i8` holding 0 or 1, widened with a zero extension;
//! - `i32` → `i64` sign-extends, a narrowing truncates;
//! - an integer converts to a real as signed, a `Bool` as unsigned;
//! - a real converts to an integer with the saturating `llvm.fptosi.sat`:
//!   NaN gives 0 and an out-of-range value the nearest bound, as Cranelift's
//!   `fcvt_to_sint_sat` and the interpreter do, rather than LLVM `fptosi`'s
//!   poison.

use std::ffi::CString;

use fir::FirType;
use llvm_sys::LLVMTypeKind;
use llvm_sys::core::{
    LLVMArrayType2, LLVMBuildFPExt, LLVMBuildFPTrunc, LLVMBuildSExt, LLVMBuildSIToFP,
    LLVMBuildTrunc, LLVMBuildUIToFP, LLVMBuildZExt, LLVMConstInt, LLVMConstNull, LLVMConstReal,
    LLVMDoubleTypeInContext, LLVMFloatTypeInContext, LLVMGetIntTypeWidth,
    LLVMGetIntrinsicDeclaration, LLVMGetTypeKind, LLVMInt8TypeInContext, LLVMInt32TypeInContext,
    LLVMInt64TypeInContext, LLVMIntrinsicGetType, LLVMLookupIntrinsicID, LLVMPointerTypeInContext,
    LLVMTypeOf, LLVMVoidTypeInContext,
};
use llvm_sys::prelude::{LLVMBuilderRef, LLVMContextRef, LLVMModuleRef, LLVMTypeRef, LLVMValueRef};

use crate::LlvmError;

/// The LLVM context, module and builder a lowering emits into, with the
/// types it uses.
pub(crate) struct Ir {
    pub(crate) ctx: LLVMContextRef,
    pub(crate) module: LLVMModuleRef,
    pub(crate) builder: LLVMBuilderRef,
    /// `-double`: `FaustFloat` is `double`.
    pub(crate) double: bool,
    pub(crate) i8: LLVMTypeRef,
    pub(crate) i32: LLVMTypeRef,
    pub(crate) i64: LLVMTypeRef,
    pub(crate) f32: LLVMTypeRef,
    pub(crate) f64: LLVMTypeRef,
    pub(crate) ptr: LLVMTypeRef,
    pub(crate) void: LLVMTypeRef,
}

/// The class of an LLVM scalar type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// An integer of this many bits (1 for a comparison result).
    Int(u32),
    Float,
    Double,
    Ptr,
    Other,
}

pub(crate) fn unsupported(message: impl Into<String>) -> LlvmError {
    LlvmError::Unsupported(message.into())
}

pub(crate) fn c_name(text: &str) -> Result<CString, LlvmError> {
    CString::new(text).map_err(|_| unsupported(format!("name `{text}` contains a NUL byte")))
}

impl Ir {
    /// # Safety
    ///
    /// `ctx`, `module` and `builder` must be live and belong together.
    pub(crate) unsafe fn new(
        ctx: LLVMContextRef,
        module: LLVMModuleRef,
        builder: LLVMBuilderRef,
        double: bool,
    ) -> Self {
        // SAFETY: type getters on a live context.
        unsafe {
            Self {
                ctx,
                module,
                builder,
                double,
                i8: LLVMInt8TypeInContext(ctx),
                i32: LLVMInt32TypeInContext(ctx),
                i64: LLVMInt64TypeInContext(ctx),
                f32: LLVMFloatTypeInContext(ctx),
                f64: LLVMDoubleTypeInContext(ctx),
                ptr: LLVMPointerTypeInContext(ctx, 0),
                void: LLVMVoidTypeInContext(ctx),
            }
        }
    }

    /// `FaustFloat` resolved to the program's real type.
    pub(crate) fn canon(&self, typ: &FirType) -> FirType {
        match typ {
            FirType::FaustFloat if self.double => FirType::Float64,
            FirType::FaustFloat => FirType::Float32,
            other => other.clone(),
        }
    }

    /// The LLVM type of a FIR type.
    pub(crate) fn ty(&self, typ: &FirType) -> Result<LLVMTypeRef, LlvmError> {
        Ok(match self.canon(typ) {
            FirType::Int32 => self.i32,
            FirType::Int64 => self.i64,
            FirType::Bool => self.i8,
            FirType::Float32 => self.f32,
            FirType::Float64 => self.f64,
            FirType::Void => self.void,
            FirType::Ptr(_)
            | FirType::Obj
            | FirType::Sound
            | FirType::UI
            | FirType::Meta
            | FirType::Fun { .. } => self.ptr,
            FirType::Array(elem, len) => {
                let elem = self.ty(&elem)?;
                // SAFETY: an array of a valid element type.
                unsafe { LLVMArrayType2(elem, len as u64) }
            }
            other => return Err(unsupported(format!("FIR type {other:?}"))),
        })
    }

    pub(crate) fn kind(&self, ty: LLVMTypeRef) -> Kind {
        // SAFETY: queries on a valid type.
        unsafe {
            match LLVMGetTypeKind(ty) {
                LLVMTypeKind::LLVMIntegerTypeKind => Kind::Int(LLVMGetIntTypeWidth(ty)),
                LLVMTypeKind::LLVMFloatTypeKind => Kind::Float,
                LLVMTypeKind::LLVMDoubleTypeKind => Kind::Double,
                LLVMTypeKind::LLVMPointerTypeKind => Kind::Ptr,
                _ => Kind::Other,
            }
        }
    }

    pub(crate) fn kind_of(&self, value: LLVMValueRef) -> Kind {
        // SAFETY: a valid value.
        self.kind(unsafe { LLVMTypeOf(value) })
    }

    pub(crate) fn const_i32(&self, value: i32) -> LLVMValueRef {
        // SAFETY: a constant of a valid type; the sign is extended.
        unsafe { LLVMConstInt(self.i32, value as i64 as u64, 1) }
    }

    pub(crate) fn const_i64(&self, value: i64) -> LLVMValueRef {
        // SAFETY: as above.
        unsafe { LLVMConstInt(self.i64, value as u64, 1) }
    }

    pub(crate) fn const_i8(&self, value: u8) -> LLVMValueRef {
        // SAFETY: as above.
        unsafe { LLVMConstInt(self.i8, u64::from(value), 0) }
    }

    pub(crate) fn const_f32(&self, value: f32) -> LLVMValueRef {
        // SAFETY: as above; an `f32` is exact as an `f64`.
        unsafe { LLVMConstReal(self.f32, f64::from(value)) }
    }

    pub(crate) fn const_f64(&self, value: f64) -> LLVMValueRef {
        // SAFETY: as above.
        unsafe { LLVMConstReal(self.f64, value) }
    }

    pub(crate) fn null(&self, ty: LLVMTypeRef) -> LLVMValueRef {
        // SAFETY: the zero of a valid type.
        unsafe { LLVMConstNull(ty) }
    }

    /// The declaration of an overloaded intrinsic.
    pub(crate) fn intrinsic(
        &self,
        name: &str,
        overloads: &[LLVMTypeRef],
    ) -> Result<(LLVMValueRef, LLVMTypeRef), LlvmError> {
        let mut overloads = overloads.to_vec();
        // SAFETY: the name is passed with its length; the overload types are
        // valid and outlive the calls.
        unsafe {
            let id = LLVMLookupIntrinsicID(name.as_ptr().cast(), name.len());
            if id == 0 {
                return Err(unsupported(format!("no LLVM intrinsic `{name}`")));
            }
            let function = LLVMGetIntrinsicDeclaration(
                self.module,
                id,
                overloads.as_mut_ptr(),
                overloads.len(),
            );
            let fn_ty = LLVMIntrinsicGetType(self.ctx, id, overloads.as_mut_ptr(), overloads.len());
            Ok((function, fn_ty))
        }
    }

    /// Converts `value` to `target` with the C conversions of the module
    /// header.
    pub(crate) fn coerce(
        &self,
        value: LLVMValueRef,
        target: &FirType,
    ) -> Result<LLVMValueRef, LlvmError> {
        let dst = self.ty(target)?;
        self.coerce_to(value, dst)
    }

    /// As [`Self::coerce`], to an LLVM type.
    pub(crate) fn coerce_to(
        &self,
        value: LLVMValueRef,
        dst: LLVMTypeRef,
    ) -> Result<LLVMValueRef, LlvmError> {
        // SAFETY: conversions between valid scalar types, emitted at the
        // builder's position.
        unsafe {
            let src = LLVMTypeOf(value);
            if src == dst {
                return Ok(value);
            }
            let b = self.builder;
            let name = c"cv".as_ptr();
            Ok(match (self.kind(src), self.kind(dst)) {
                (Kind::Int(from), Kind::Int(to)) if from < to => {
                    if from <= 8 {
                        LLVMBuildZExt(b, value, dst, name)
                    } else {
                        LLVMBuildSExt(b, value, dst, name)
                    }
                }
                (Kind::Int(_), Kind::Int(_)) => LLVMBuildTrunc(b, value, dst, name),
                (Kind::Float, Kind::Double) => LLVMBuildFPExt(b, value, dst, name),
                (Kind::Double, Kind::Float) => LLVMBuildFPTrunc(b, value, dst, name),
                (Kind::Int(from), Kind::Float | Kind::Double) => {
                    if from <= 8 {
                        LLVMBuildUIToFP(b, value, dst, name)
                    } else {
                        LLVMBuildSIToFP(b, value, dst, name)
                    }
                }
                (Kind::Float | Kind::Double, Kind::Int(_)) => {
                    let (function, fn_ty) = self.intrinsic("llvm.fptosi.sat", &[dst, src])?;
                    self.call(fn_ty, function, &[value])
                }
                (Kind::Ptr, Kind::Ptr) => value,
                (from, to) => {
                    return Err(unsupported(format!("conversion from {from:?} to {to:?}")));
                }
            })
        }
    }

    /// Converts a FIR condition to an `i1`.
    pub(crate) fn truth(&self, value: LLVMValueRef) -> Result<LLVMValueRef, LlvmError> {
        use llvm_sys::LLVMIntPredicate::LLVMIntNE;
        use llvm_sys::LLVMRealPredicate::LLVMRealUNE;
        use llvm_sys::core::{LLVMBuildFCmp, LLVMBuildICmp};
        // SAFETY: comparisons of a valid scalar with the zero of its type.
        unsafe {
            let ty = LLVMTypeOf(value);
            Ok(match self.kind(ty) {
                Kind::Int(1) => value,
                Kind::Int(_) => LLVMBuildICmp(
                    self.builder,
                    LLVMIntNE,
                    value,
                    self.null(ty),
                    c"tobool".as_ptr(),
                ),
                Kind::Float | Kind::Double => LLVMBuildFCmp(
                    self.builder,
                    LLVMRealUNE,
                    value,
                    self.null(ty),
                    c"tobool".as_ptr(),
                ),
                other => return Err(unsupported(format!("condition of kind {other:?}"))),
            })
        }
    }

    pub(crate) fn call(
        &self,
        fn_ty: LLVMTypeRef,
        function: LLVMValueRef,
        args: &[LLVMValueRef],
    ) -> LLVMValueRef {
        let mut args = args.to_vec();
        // SAFETY: the caller passes arguments of the function's types.
        unsafe {
            llvm_sys::core::LLVMBuildCall2(
                self.builder,
                fn_ty,
                function,
                args.as_mut_ptr(),
                args.len() as u32,
                c"".as_ptr(),
            )
        }
    }
}
