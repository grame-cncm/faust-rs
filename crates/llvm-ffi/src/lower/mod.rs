//! FIR → LLVM IR.
//!
//! One FIR module becomes one LLVM module:
//! - the `dsp` struct is a named LLVM struct whose field offsets come from
//!   the module's data layout ([`Layout`]); the host reads them back for the
//!   instance state;
//! - static tables are module globals: a `DeclareTable` is a constant
//!   array, a `DeclareVar` of array type a zeroed writable array that
//!   `staticInit` fills, shared by every instance as a C++ static is;
//! - every FIR function with a body becomes an LLVM function named, as in
//!   the C++ LLVM backend, `<name><class>`; `buildUserInterface` and
//!   `metadata`, which talk to host objects, are not compiled (their content
//!   reaches the host another way, phase L3);
//! - math and foreign calls go to the host functions the Cranelift backend
//!   calls ([`codegen::backends::cranelift::resolve_native_host_call`]),
//!   declared under private names (`faust.host.<symbol>`) so LLVM does not
//!   recognize them as C library calls it may rewrite (`pow(2, x)` into
//!   `exp2(x)`, which can differ in the last bit).
//!
//! C++ provenance: `compiler/generator/llvm/llvm_instructions.hh`
//! (`LLVMInstVisitor`) and `llvm_code_container.cpp`. Mapping status:
//! `adapted` — the C++ backend calls LLVM intrinsics and libm by name, under
//! fast math; phase L1 favors bit-identical results with the other faust-rs
//! JITs (plan §5.3, decision D3 left open).

pub(crate) mod ir;

mod expr;
mod function;

use std::collections::{HashMap, HashSet};

use codegen::backends::cranelift::{ExternFunction, HostScalarType, resolve_native_host_call};
use fir::{AccessType, FirId, FirMatch, FirStore, FirType, NamedType, match_fir};
use llvm_sys::LLVMLinkage;
use llvm_sys::core::{
    LLVMAddFunction, LLVMAddGlobal, LLVMConstArray2, LLVMConstInt, LLVMConstReal, LLVMFunctionType,
    LLVMGetNamedFunction, LLVMGlobalGetValueType, LLVMSetGlobalConstant, LLVMSetInitializer,
    LLVMSetLinkage, LLVMStructCreateNamed, LLVMStructSetBody,
};
use llvm_sys::prelude::{LLVMTypeRef, LLVMValueRef};
use llvm_sys::target::{
    LLVMABIAlignmentOfType, LLVMABISizeOfType, LLVMGetModuleDataLayout, LLVMOffsetOfElement,
};

use self::ir::{Ir, Kind, c_name, unsupported};
use crate::LlvmError;

/// FIR functions that exchange data with host objects (`UI`, `Meta`) and
/// are not compiled.
const HOST_OBJECT_FUNCTIONS: [&str; 2] = ["buildUserInterface", "metadata"];

/// The entry points the host calls: their pointer parameters are the `dsp`
/// struct and, for `compute`, the input and output pointer arrays, which
/// never overlap one another. They are declared `noalias`, as the C++ LLVM
/// backend declares them (`LLVMInstVisitor` function generation): without
/// it, a store to an output buffer may alias the struct, and LLVM keeps every
/// state field in memory across the sample loop (phase L5, §7.7). The arrays
/// are only read, so a host passing one array as both is still valid; the
/// sample buffers they point to are not covered, so in-place processing is
/// unaffected. Internal FIR functions are left alone: they could receive two
/// pointers into the same struct.
const HOST_ENTRY_POINTS: [&str; 5] = [
    "compute",
    "instanceConstants",
    "instanceResetUserInterface",
    "instanceClear",
    "staticInit",
];

pub(crate) struct LowerOptions<'a> {
    /// Host functions registered for foreign calls.
    pub(crate) externs: &'a HashMap<String, ExternFunction>,
    /// Foreign function names resolved among the process's symbols.
    pub(crate) process_functions: &'a [String],
    /// `-mem0`: the `dsp` tables the host manager allocates, held by the
    /// struct as pointers (the analysis's instance-buffer zones).
    pub(crate) external_fields: &'a HashSet<String>,
    /// `-mem0`: the writable static tables the manager allocates, held by a
    /// global pointer slot the host fills (its class static-table zones).
    pub(crate) external_statics: &'a HashSet<String>,
}

/// A field of the `dsp` struct.
#[derive(Clone, Debug)]
pub(crate) struct Field {
    /// Its index in the LLVM struct.
    pub(crate) index: u32,
    /// Its FIR type: a scalar, or `Array(elem, len)` for a table.
    pub(crate) typ: FirType,
    /// Its byte offset, from the data layout.
    pub(crate) offset: u64,
    /// `-mem0`: the table is outside the struct, which holds its address.
    pub(crate) external: bool,
}

/// The `dsp` struct.
pub(crate) struct Layout {
    pub(crate) struct_ty: LLVMTypeRef,
    pub(crate) fields: HashMap<String, Field>,
    /// Field names in declaration order.
    pub(crate) order: Vec<String>,
    pub(crate) size: u64,
    pub(crate) align: u32,
}

/// A module-level variable: a static table or scalar.
struct Static {
    global: LLVMValueRef,
    /// `Array(elem, len)` or a scalar type.
    typ: FirType,
    /// `-mem0`: the global is a pointer slot to the manager's table.
    external: bool,
}

/// A function of the module.
struct Function {
    value: LLVMValueRef,
    fn_ty: LLVMTypeRef,
    params: Vec<FirType>,
    ret: FirType,
}

/// A host function declared in the module.
struct HostFunction {
    value: LLVMValueRef,
    fn_ty: LLVMTypeRef,
    params: Vec<LLVMTypeRef>,
}

/// What the lowering of one module needs to share between functions.
pub(crate) struct ModuleEnv<'a> {
    ir: Ir,
    store: &'a FirStore,
    layout: Layout,
    statics: HashMap<String, Static>,
    /// Host-bound globals (`fvariable`): external declarations.
    externals: HashMap<String, Static>,
    functions: HashMap<String, Function>,
    host: std::cell::RefCell<HashMap<String, HostFunction>>,
    /// `(LLVM name, address)` of every host function called.
    host_symbols: std::cell::RefCell<Vec<(String, usize)>>,
    options: &'a LowerOptions<'a>,
}

/// The result of lowering a module.
pub(crate) struct Lowered {
    /// The class name: the suffix of every function name.
    pub(crate) class: String,
    pub(crate) num_inputs: usize,
    pub(crate) num_outputs: usize,
    /// The FIR names of the compiled functions.
    pub(crate) functions: HashSet<String>,
    /// `(name, field)` in declaration order.
    pub(crate) fields: Vec<(String, Field)>,
    pub(crate) size: u64,
    pub(crate) align: u32,
    /// `(LLVM name, address)` of the host functions the JIT must resolve.
    pub(crate) host_symbols: Vec<(String, usize)>,
}

/// Lowers `module` into `ir`'s module, which must already carry its target
/// triple and data layout (the layout decides the struct offsets).
pub(crate) fn lower_module(
    ir: Ir,
    store: &FirStore,
    module: FirId,
    options: &LowerOptions<'_>,
) -> Result<Lowered, LlvmError> {
    let FirMatch::Module {
        num_inputs,
        num_outputs,
        name,
        dsp_struct,
        globals,
        functions,
        static_decls,
        ..
    } = match_fir(store, module)
    else {
        return Err(unsupported("the root is not a FIR module"));
    };
    let dsp_items = block_items(store, dsp_struct)?;
    let global_items = block_items(store, globals)?;
    let static_items = block_items(store, static_decls)?;
    let function_items = block_items(store, functions)?;

    let layout = build_layout(
        &ir,
        store,
        &name,
        &dsp_items,
        &global_items,
        options.external_fields,
    )?;
    let statics = build_statics(
        &ir,
        store,
        global_items.iter().chain(&static_items),
        options.external_statics,
    )?;
    let externals = declare_externals(&ir, store, &global_items)?;
    let declared = declare_functions(
        &ir,
        store,
        &name,
        function_items.iter().chain(&global_items),
    )?;

    let mut env = ModuleEnv {
        ir,
        store,
        layout,
        statics,
        externals,
        functions: HashMap::new(),
        host: std::cell::RefCell::new(HashMap::new()),
        host_symbols: std::cell::RefCell::new(Vec::new()),
        options,
    };
    let mut bodies = Vec::new();
    for (fir_name, function, args, body) in declared {
        bodies.push((fir_name.clone(), args, body));
        env.functions.insert(fir_name, function);
    }
    let mut compiled = HashSet::new();
    for (fir_name, args, body) in bodies {
        function::lower_function(&env, &fir_name, &args, body)?;
        compiled.insert(fir_name);
    }

    let mut fields: Vec<(String, Field)> = env
        .layout
        .order
        .iter()
        .map(|name| (name.clone(), env.layout.fields[name].clone()))
        .collect();
    fields.sort_by_key(|(_, field)| field.index);
    Ok(Lowered {
        class: name,
        num_inputs,
        num_outputs,
        functions: compiled,
        fields,
        size: env.layout.size,
        align: env.layout.align,
        host_symbols: env.host_symbols.into_inner(),
    })
}

pub(crate) fn block_items(store: &FirStore, block: FirId) -> Result<Vec<FirId>, LlvmError> {
    match match_fir(store, block) {
        FirMatch::Block(items) => Ok(items),
        other => Err(unsupported(format!("expected a FIR block, got {other:?}"))),
    }
}

/// The `dsp` struct: the `Struct` variables and tables of `dsp_struct` and
/// `globals`, in that order (the Cranelift layout's order).
fn build_layout(
    ir: &Ir,
    store: &FirStore,
    class: &str,
    dsp_items: &[FirId],
    global_items: &[FirId],
    external_fields: &HashSet<String>,
) -> Result<Layout, LlvmError> {
    let mut order = Vec::new();
    let mut types = Vec::new();
    let mut fir_types = Vec::new();
    for &item in dsp_items.iter().chain(global_items) {
        let (name, typ) = match match_fir(store, item) {
            FirMatch::DeclareVar {
                name,
                typ,
                access: AccessType::Struct,
                ..
            } => (name, typ),
            FirMatch::DeclareTable {
                name,
                access: AccessType::Struct,
                elem_type,
                values,
            } => (name, FirType::Array(Box::new(elem_type), values.len())),
            _ => continue,
        };
        let external = external_fields.contains(&name);
        types.push(if external { ir.ptr } else { ir.ty(&typ)? });
        fir_types.push((typ, external));
        order.push(name);
    }
    let struct_name = c_name(&format!("struct.dsp{class}"))?;
    // SAFETY: a named struct of valid field types; the data layout belongs
    // to the module, which outlives these queries.
    unsafe {
        let struct_ty = LLVMStructCreateNamed(ir.ctx, struct_name.as_ptr());
        LLVMStructSetBody(struct_ty, types.as_mut_ptr(), types.len() as u32, 0);
        let data_layout = LLVMGetModuleDataLayout(ir.module);
        let mut fields = HashMap::new();
        for (index, (name, (typ, external))) in order.iter().zip(fir_types).enumerate() {
            let index = index as u32;
            let offset = LLVMOffsetOfElement(data_layout, struct_ty, index);
            fields.insert(
                name.clone(),
                Field {
                    index,
                    typ,
                    offset,
                    external,
                },
            );
        }
        Ok(Layout {
            struct_ty,
            fields,
            order,
            size: LLVMABISizeOfType(data_layout, struct_ty),
            align: LLVMABIAlignmentOfType(data_layout, struct_ty),
        })
    }
}

/// Static tables and scalars, as module globals.
fn build_statics<'i>(
    ir: &Ir,
    store: &FirStore,
    items: impl Iterator<Item = &'i FirId>,
    external_statics: &HashSet<String>,
) -> Result<HashMap<String, Static>, LlvmError> {
    let mut statics = HashMap::new();
    for &item in items {
        let (name, typ, init, constant) = match match_fir(store, item) {
            FirMatch::DeclareVar {
                name,
                typ,
                access: AccessType::Static,
                init,
            } => {
                let ty = ir.ty(&typ)?;
                let init = match init {
                    Some(init) if !matches!(typ, FirType::Array(..)) => {
                        literal(ir, store, init, ty)?
                    }
                    _ => ir.null(ty),
                };
                (name, typ, init, false)
            }
            FirMatch::DeclareTable {
                name,
                access: AccessType::Static | AccessType::Global,
                elem_type,
                values,
            } => {
                let elem = ir.ty(&elem_type)?;
                let mut constants = values
                    .iter()
                    .map(|&value| literal(ir, store, value, elem))
                    .collect::<Result<Vec<_>, _>>()?;
                // SAFETY: an array of constants of the element type.
                let init = unsafe {
                    LLVMConstArray2(elem, constants.as_mut_ptr(), constants.len() as u64)
                };
                let typ = FirType::Array(Box::new(elem_type), values.len());
                (name, typ, init, true)
            }
            _ => continue,
        };
        let c_name = c_name(&name)?;
        let external = !constant && external_statics.contains(&name);
        // SAFETY: a global of the initializer's type in the module.
        let global = unsafe {
            if external {
                // A pointer slot, null until the host's class storage fills
                // it; exported so the factory can find its address.
                let global = LLVMAddGlobal(ir.module, ir.ptr, c_name.as_ptr());
                LLVMSetInitializer(global, ir.null(ir.ptr));
                global
            } else {
                let ty = ir.ty(&typ)?;
                let global = LLVMAddGlobal(ir.module, ty, c_name.as_ptr());
                LLVMSetInitializer(global, init);
                LLVMSetGlobalConstant(global, i32::from(constant));
                LLVMSetLinkage(global, LLVMLinkage::LLVMInternalLinkage);
                global
            }
        };
        statics.insert(
            name,
            Static {
                global,
                typ,
                external,
            },
        );
    }
    Ok(statics)
}

/// `fvariable` globals: external declarations under their C name, which the
/// JIT resolves to a host binding or a process symbol, as the C++ backend's
/// MCJIT does.
fn declare_externals(
    ir: &Ir,
    store: &FirStore,
    global_items: &[FirId],
) -> Result<HashMap<String, Static>, LlvmError> {
    let mut externals = HashMap::new();
    for &item in global_items {
        let FirMatch::DeclareVar {
            name,
            typ,
            access: AccessType::Global,
            ..
        } = match_fir(store, item)
        else {
            continue;
        };
        let c_name = c_name(&name)?;
        // SAFETY: a declaration (no initializer) of a valid type.
        let global = unsafe { LLVMAddGlobal(ir.module, ir.ty(&typ)?, c_name.as_ptr()) };
        externals.insert(
            name,
            Static {
                global,
                typ,
                external: false,
            },
        );
    }
    Ok(externals)
}

/// The constant `id`, a FIR literal, as a value of type `ty`.
fn literal(
    ir: &Ir,
    store: &FirStore,
    id: FirId,
    ty: LLVMTypeRef,
) -> Result<LLVMValueRef, LlvmError> {
    let number = match match_fir(store, id) {
        FirMatch::Int32 { value, .. } => f64::from(value),
        FirMatch::Int64 { value, .. } => value as f64,
        FirMatch::Float32 { value, .. } => f64::from(value),
        FirMatch::Float64 { value, .. } => value,
        FirMatch::Bool { value, .. } => f64::from(u8::from(value)),
        other => return Err(unsupported(format!("table value {other:?}"))),
    };
    let integer = match match_fir(store, id) {
        FirMatch::Int64 { value, .. } => value,
        _ => number as i64,
    };
    // SAFETY: constants of a valid scalar type.
    unsafe {
        Ok(match ir.kind(ty) {
            Kind::Int(_) => LLVMConstInt(ty, integer as u64, 1),
            Kind::Float => LLVMConstReal(ty, f64::from(number as f32)),
            Kind::Double => LLVMConstReal(ty, number),
            other => return Err(unsupported(format!("table element of kind {other:?}"))),
        })
    }
}

type Declared = (String, Function, Vec<NamedType>, FirId);

/// Declares every FIR function with a body, but those of
/// [`HOST_OBJECT_FUNCTIONS`] and any taking a `UI` or `Meta` object.
fn declare_functions<'i>(
    ir: &Ir,
    store: &FirStore,
    class: &str,
    items: impl Iterator<Item = &'i FirId>,
) -> Result<Vec<Declared>, LlvmError> {
    let mut declared = Vec::new();
    for &item in items {
        let FirMatch::DeclareFun {
            name,
            typ,
            args,
            body: Some(body),
            ..
        } = match_fir(store, item)
        else {
            continue;
        };
        let talks_to_host = args
            .iter()
            .any(|arg| matches!(arg.typ, FirType::UI | FirType::Meta));
        if HOST_OBJECT_FUNCTIONS.contains(&name.as_str()) || talks_to_host {
            continue;
        }
        let ret = match &typ {
            FirType::Fun { ret, .. } => ir.canon(ret),
            _ => FirType::Void,
        };
        let params: Vec<FirType> = args.iter().map(|arg| ir.canon(&arg.typ)).collect();
        let mut param_types = params
            .iter()
            .map(|param| ir.ty(param))
            .collect::<Result<Vec<_>, _>>()?;
        let symbol = c_name(&format!("{name}{class}"))?;
        // SAFETY: a function of valid types added to the module.
        let (value, fn_ty) = unsafe {
            let fn_ty = LLVMFunctionType(
                ir.ty(&ret)?,
                param_types.as_mut_ptr(),
                param_types.len() as u32,
                0,
            );
            (LLVMAddFunction(ir.module, symbol.as_ptr(), fn_ty), fn_ty)
        };
        if HOST_ENTRY_POINTS.contains(&name.as_str()) {
            for (index, param) in params.iter().enumerate() {
                if matches!(param, FirType::Ptr(_) | FirType::Obj) {
                    function::add_param_attribute(ir, value, index, "noalias");
                }
            }
        }
        declared.push((
            name,
            Function {
                value,
                fn_ty,
                params,
                ret,
            },
            args,
            body,
        ));
    }
    Ok(declared)
}

/// The LLVM intrinsic that computes exactly what the host math function
/// `symbol` computes, so LLVM can inline, vectorize and fold it (phase L5,
/// §7.7). Each host function is the Rust method that LLVM itself lowers
/// through this intrinsic (`f32::sqrt` → `llvm.sqrt`, `f32::min` →
/// `llvm.minnum`, `f32::round_ties_even` → `llvm.roundeven`, `i32::min` →
/// `llvm.smin`, ...), so the result is the same bit for bit. The other host
/// functions (trigonometry, `pow`, `fmod`, ...) stay calls: their results
/// depend on the implementation. `abs` on `i32` is left out, since
/// `llvm.abs` takes an extra operand.
fn exact_intrinsic(symbol: &str) -> Option<&'static str> {
    Some(match symbol {
        "sqrtf" | "sqrt" => "llvm.sqrt",
        "fabsf" | "fabs" => "llvm.fabs",
        "floorf" | "floor" => "llvm.floor",
        "ceilf" | "ceil" => "llvm.ceil",
        "roundf" | "round" => "llvm.round",
        "rintf" | "rint" => "llvm.roundeven",
        "fminf" | "fmin" => "llvm.minnum",
        "fmaxf" | "fmax" => "llvm.maxnum",
        "copysignf" | "copysign" => "llvm.copysign",
        "min_i" => "llvm.smin",
        "max_i" => "llvm.smax",
        _ => return None,
    })
}

impl ModuleEnv<'_> {
    /// The host function a FIR call resolves to, declared once under
    /// `faust.host.<symbol>`.
    fn host_function(
        &self,
        name: &str,
        ret: &FirType,
        args: &[LLVMValueRef],
    ) -> Result<(LLVMValueRef, LLVMTypeRef, Vec<LLVMTypeRef>), LlvmError> {
        let ir = &self.ir;
        let call = match resolve_native_host_call(
            name,
            ret,
            args.len(),
            ir.double,
            self.options.externs,
        ) {
            Ok(call) => call,
            // C++ `registerForeignFunction`: a name only, called with the
            // types of its declaration and resolved among the process's
            // symbols by the JIT.
            Err(_) if self.options.process_functions.iter().any(|f| f == name) => {
                return self.process_function(name, ret, args);
            }
            Err(reason) => return Err(LlvmError::Unsupported(reason)),
        };
        let (params, ret_ty): (Vec<LLVMTypeRef>, LLVMTypeRef) = match &call.signature {
            Some((params, ret)) => (
                params.iter().map(|p| self.host_type(*p)).collect(),
                self.host_type(*ret),
            ),
            // Registered without a signature: the FIR declaration decides,
            // as in the C++ backend.
            None => (
                // SAFETY: valid values.
                args.iter()
                    .map(|arg| unsafe { llvm_sys::core::LLVMTypeOf(*arg) })
                    .collect(),
                ir.ty(ret)?,
            ),
        };
        if call.signature.is_some()
            && !self.options.externs.contains_key(call.symbol.as_str())
            && let Some(intrinsic) = exact_intrinsic(&call.symbol)
        {
            let (value, fn_ty) = ir.intrinsic(intrinsic, &[ret_ty])?;
            return Ok((value, fn_ty, params));
        }
        let llvm_name = format!("faust.host.{}", call.symbol);
        if let Some(existing) = self.host.borrow().get(&llvm_name) {
            if existing.params != params {
                return Err(unsupported(format!(
                    "`{name}` is called with two different signatures"
                )));
            }
            return Ok((existing.value, existing.fn_ty, existing.params.clone()));
        }
        let symbol = c_name(&llvm_name)?;
        let mut param_types = params.clone();
        // SAFETY: a declaration of valid types in the module.
        let (value, fn_ty) = unsafe {
            let fn_ty = LLVMFunctionType(
                ret_ty,
                param_types.as_mut_ptr(),
                param_types.len() as u32,
                0,
            );
            let existing = LLVMGetNamedFunction(ir.module, symbol.as_ptr());
            let value = if existing.is_null() {
                LLVMAddFunction(ir.module, symbol.as_ptr(), fn_ty)
            } else {
                existing
            };
            if LLVMGlobalGetValueType(value) != fn_ty {
                return Err(unsupported(format!(
                    "`{llvm_name}` is declared with another type"
                )));
            }
            (value, fn_ty)
        };
        // A math function is pure; a host-registered one may have effects.
        if !self.options.externs.contains_key(call.symbol.as_str()) {
            function::mark_pure(ir, value);
        }
        self.host.borrow_mut().insert(
            llvm_name.clone(),
            HostFunction {
                value,
                fn_ty,
                params: params.clone(),
            },
        );
        self.host_symbols
            .borrow_mut()
            .push((llvm_name, call.address));
        Ok((value, fn_ty, params))
    }

    /// A foreign function declared under its own C name, which the JIT
    /// resolves among the process's symbols.
    fn process_function(
        &self,
        name: &str,
        ret: &FirType,
        args: &[LLVMValueRef],
    ) -> Result<(LLVMValueRef, LLVMTypeRef, Vec<LLVMTypeRef>), LlvmError> {
        let ir = &self.ir;
        // SAFETY: valid values.
        let mut params: Vec<LLVMTypeRef> = args
            .iter()
            .map(|arg| unsafe { llvm_sys::core::LLVMTypeOf(*arg) })
            .collect();
        let symbol = c_name(name)?;
        // SAFETY: a declaration of valid types in the module.
        unsafe {
            let fn_ty = LLVMFunctionType(ir.ty(ret)?, params.as_mut_ptr(), params.len() as u32, 0);
            let existing = LLVMGetNamedFunction(ir.module, symbol.as_ptr());
            let value = if existing.is_null() {
                LLVMAddFunction(ir.module, symbol.as_ptr(), fn_ty)
            } else {
                existing
            };
            if LLVMGlobalGetValueType(value) != fn_ty {
                return Err(unsupported(format!(
                    "`{name}` is called with two different signatures"
                )));
            }
            Ok((value, fn_ty, params))
        }
    }

    fn host_type(&self, typ: HostScalarType) -> LLVMTypeRef {
        match typ {
            HostScalarType::Int => self.ir.i32,
            HostScalarType::Float => self.ir.f32,
            HostScalarType::Double => self.ir.f64,
        }
    }
}
