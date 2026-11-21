//! Stateless leaf emission shared by the two production lowerers.
//!
//! The scalar lowerer (`module/`) and the checked vector lowerer
//! (`vector/lower/`) recurse, cache, and place values differently, but once
//! the operands of a stateless node are lowered, the FIR they emit is
//! identical. This module is that shared grammar: binary operators with the
//! fast-lane typing contract, unary/binary math intrinsics, integer-vs-real
//! `min`/`max`/`abs` selection, and real constants at the internal
//! precision. Each function is context-free — it sees a [`FirStore`],
//! already-lowered operand ids, and the result type — so a fix to a leaf
//! rule can no longer land on one path only.
//!
//! # Scope
//! Only families whose emitted FIR is provably identical on both paths live
//! here. Anything touching state, placement, caching, regions, UI, tables,
//! delays, or recursion stays with its lowerer, and `select2` stays out
//! until its sharing is proven the same way. The soundfile buffer read is
//! here because its channel wrap is a leaf rule: each lowerer resolves the
//! soundfile zone itself, then both emit the same access.
//!
//! # Doctrine
//! This is **producer-side vocabulary**, exactly like [`FirBuilder`] itself:
//! the vector pipeline's independent checkers keep re-deriving their own
//! evidence and never call these emitters (producer/checker doctrine in
//! `vector/mod.rs`).

use fir::{
    FirBinOp, FirBuilder, FirId, FirMatch, FirMathOp, FirStore, FirType, NamedType, match_fir,
};
use signals::BinOp;

/// Where a lowerer records the math intrinsics and integer helper functions
/// its module ends up using, so exactly the needed prototypes are declared.
///
/// Each lowerer keeps its own containers; the emitters only *note* usage.
pub(in crate::signal_fir) trait LeafPrototypes {
    /// Records one used math intrinsic.
    fn note_math_op(&mut self, op: FirMathOp);
    /// Records one used integer helper (`abs`, `min_i`, `max_i`).
    fn note_int_helper(&mut self, name: &'static str);
    /// Requests the double pow/rint prototypes used by integer powers.
    fn note_integer_pow(&mut self);
}

/// Distinguishes the two precisions when integer power introduces double math
/// into a single-precision module. Other math symbols retain their FIR spelling.
pub(in crate::signal_fir) fn math_symbol(op: FirMathOp, typ: &FirType) -> &'static str {
    match (op, typ) {
        (FirMathOp::Pow, FirType::Float32) => "powf",
        (FirMathOp::Rint, FirType::Float32) => "rintf",
        _ => op.symbol(),
    }
}

/// Emits integer power as in C++ `powprim.hh::generateCode`, commit
/// eb21fcccff1ead7fe286f35614a464bea70a5fe2. Runtime exponents use double
/// pow followed by rint before the int32 cast; rounding at sample precision
/// would already have lost integers above 2^24. Small constant powers keep
/// wrapping integer multiplication, as the C++ manual-power path does.
pub(in crate::signal_fir) fn emit_pow(
    store: &mut FirStore,
    protos: &mut impl LeafPrototypes,
    lhs: FirId,
    rhs: FirId,
    result_ty: FirType,
) -> FirId {
    if result_ty != FirType::Int32 {
        if let Some(exponent) = small_integral_exponent(store, rhs) {
            return emit_real_power_product(store, lhs, exponent, result_ty);
        }
        return emit_math_call2(store, protos, FirMathOp::Pow, lhs, rhs, result_ty);
    }
    if let FirMatch::Int32 {
        value: exponent, ..
    } = match_fir(store, rhs)
        && (0..=8).contains(&exponent)
    {
        let mut b = FirBuilder::new(store);
        if exponent == 0 {
            return b.int32(1);
        }
        let mut value = lhs;
        for _ in 1..exponent {
            value = b.binop(FirBinOp::Mul, value, lhs, FirType::Int32);
        }
        return value;
    }
    protos.note_integer_pow();
    let mut b = FirBuilder::new(store);
    let lhs = b.cast(FirType::Float64, lhs);
    let rhs = b.cast(FirType::Float64, rhs);
    let power = b.math_call(FirMathOp::Pow, &[lhs, rhs], FirType::Float64);
    let rounded = b.math_call(FirMathOp::Rint, &[power], FirType::Float64);
    b.cast(FirType::Int32, rounded)
}

/// The exponent of a real power that C++ `powprim.hh::isIntPowArg` expands
/// by multiplication: a literal with an integral value from 0 to 8 (an integer
/// literal, or a real one without fractional part). C++ also accepts negative
/// integer literals, for which its expansion returns the base unchanged;
/// those keep the `pow` call here.
fn small_integral_exponent(store: &FirStore, rhs: FirId) -> Option<u32> {
    let value = match match_fir(store, rhs) {
        FirMatch::Int32 { value, .. } => f64::from(value),
        FirMatch::Float32 { value, .. } => f64::from(value),
        FirMatch::Float64 { value, .. } => value,
        _ => return None,
    };
    (value.fract() == 0.0 && (0.0..=8.0).contains(&value)).then_some(value as u32)
}

/// `x^n` for a small integral `n` as the left-associated product
/// `((x·x)·x)…`, the body of the C++ `<Klass>_faustpower<n>_f` helper, on
/// every backend.
///
/// C++ emits that helper only where `gNeedManualPow` holds (C, C++, Rust,
/// Julia, LLVM, …) and keeps `pow` on the others (Interp, WASM, JSFX,
/// Codebox, Cmajor, JAX), which cannot all call a local function. The product
/// is written inline instead, so no backend needs one: `x` is the same FIR
/// value in every factor, and FIR common-subexpression materialization binds
/// a non-trivial `x` to one temporary, evaluated once as the helper's
/// argument would be. An integer base is converted first, as it is for `pow`.
fn emit_real_power_product(
    store: &mut FirStore,
    lhs: FirId,
    exponent: u32,
    result_ty: FirType,
) -> FirId {
    if exponent == 0 {
        return emit_real_const(store, &result_ty, 1.0);
    }
    let converted = store.value_type(lhs).as_ref() != Some(&result_ty);
    let mut b = FirBuilder::new(store);
    let base = if converted {
        b.cast(result_ty.clone(), lhs)
    } else {
        lhs
    };
    let mut value = base;
    for _ in 1..exponent {
        value = b.binop(FirBinOp::Mul, value, base, result_ty.clone());
    }
    value
}

/// Double prototypes are separate from single powf/rintf declarations, so
/// mixed integer/real programs have no conflicting function signatures.
pub(in crate::signal_fir) fn integer_pow_prototypes(store: &mut FirStore) -> Vec<FirId> {
    [FirMathOp::Pow, FirMathOp::Rint]
        .into_iter()
        .map(|op| {
            let arity = if op == FirMathOp::Pow { 2 } else { 1 };
            let args = (0..arity)
                .map(|i| NamedType {
                    name: format!("arg{i}"),
                    typ: FirType::Float64,
                })
                .collect::<Vec<_>>();
            FirBuilder::new(store).declare_fun(
                op.symbol(),
                FirType::Fun {
                    args: vec![FirType::Float64; arity],
                    ret: Box::new(FirType::Float64),
                },
                &args,
                None,
                false,
            )
        })
        .collect()
}

/// Maps one signal binary operator to its FIR operator and result type:
/// arithmetic keeps the internal real (or integer) type, comparisons produce
/// the C++-parity "boolean int", bitwise operators are `Int32` throughout.
pub(in crate::signal_fir) fn map_binop(op: BinOp, real_ty: FirType) -> Option<(FirBinOp, FirType)> {
    match op {
        // Arithmetic operators: result is the internal real type.
        BinOp::Add => Some((FirBinOp::Add, real_ty)),
        BinOp::Sub => Some((FirBinOp::Sub, real_ty)),
        BinOp::Mul => Some((FirBinOp::Mul, real_ty)),
        BinOp::Div => Some((FirBinOp::Div, real_ty)),
        BinOp::Rem => Some((FirBinOp::Rem, real_ty)),
        // Comparison operators: result is Int32 ("boolean int") for parity
        // with the standard C++ signal typing path.
        BinOp::Gt => Some((FirBinOp::Gt, FirType::Int32)),
        BinOp::Lt => Some((FirBinOp::Lt, FirType::Int32)),
        BinOp::Ge => Some((FirBinOp::Ge, FirType::Int32)),
        BinOp::Le => Some((FirBinOp::Le, FirType::Int32)),
        BinOp::Eq => Some((FirBinOp::Eq, FirType::Int32)),
        BinOp::Ne => Some((FirBinOp::Ne, FirType::Int32)),
        // Bitwise operators: result is Int32 — independent of real_ty.
        BinOp::And => Some((FirBinOp::And, FirType::Int32)),
        BinOp::Or => Some((FirBinOp::Or, FirType::Int32)),
        BinOp::Xor => Some((FirBinOp::Xor, FirType::Int32)),
        BinOp::Lsh => Some((FirBinOp::Lsh, FirType::Int32)),
        BinOp::ARsh => Some((FirBinOp::ARsh, FirType::Int32)),
        BinOp::LRsh => Some((FirBinOp::LRsh, FirType::Int32)),
    }
}

/// Why [`emit_binop`] refused to emit. Each lowerer maps this back to its
/// own error type, preserving its exact current diagnostics.
pub(in crate::signal_fir) enum LeafBinopError {
    /// [`map_binop`] has no mapping for the operator.
    UnsupportedOperator,
    /// An operand carries no FIR value type.
    MissingOperandType {
        /// `true` when the left operand is the one missing a type.
        is_lhs: bool,
        /// Left operand type, when known.
        lhs: Option<FirType>,
        /// The mapped result type the contract would have checked against.
        expected: FirType,
    },
    /// Operand types violate the fast-lane typing contract.
    OperandContract {
        /// Left operand type.
        lhs: FirType,
        /// Right operand type.
        rhs: FirType,
        /// The mapped result type.
        expected: FirType,
    },
}

/// Emits one binary operation over already-lowered operands.
///
/// Relies on the promoter invariant: every `BinOp` operand already has the
/// correct domain type (mixed Int/Real pairs wrapped in `FloatCast`; bitwise
/// and shift operands in `IntCast`; `Div` operands always Real). Comparisons
/// keep same-typed numeric operands and produce `Int32` results for C++
/// parity. No implicit coercion is performed here; a violation is refused,
/// never repaired.
pub(in crate::signal_fir) fn emit_binop(
    store: &mut FirStore,
    op: BinOp,
    result_ty: FirType,
    lhs: FirId,
    rhs: FirId,
) -> Result<FirId, Box<LeafBinopError>> {
    let (fir_op, typ) =
        map_binop(op, result_ty).ok_or_else(|| Box::new(LeafBinopError::UnsupportedOperator))?;
    let lhs_ty = store.value_type(lhs).ok_or_else(|| {
        Box::new(LeafBinopError::MissingOperandType {
            is_lhs: true,
            lhs: None,
            expected: typ.clone(),
        })
    })?;
    let rhs_ty = store.value_type(rhs).ok_or_else(|| {
        Box::new(LeafBinopError::MissingOperandType {
            is_lhs: false,
            lhs: Some(lhs_ty.clone()),
            expected: typ.clone(),
        })
    })?;
    // A bitwise operator over two 64-bit integers stays 64-bit: the `-ftz 2`
    // test of double precision ANDs the `Int64` bitcast of a real with the
    // `Int64` exponent mask (C++ infers the FIR type from the operands).
    let typ = if matches!(fir_op, FirBinOp::And | FirBinOp::Or | FirBinOp::Xor)
        && lhs_ty == FirType::Int64
        && rhs_ty == FirType::Int64
    {
        FirType::Int64
    } else {
        typ
    };
    let operands_ok = match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => {
            lhs_ty == typ && rhs_ty == typ
        }
        BinOp::And | BinOp::Or | BinOp::Xor | BinOp::Lsh | BinOp::ARsh | BinOp::LRsh => {
            lhs_ty == typ && rhs_ty == typ
        }
        BinOp::Gt | BinOp::Lt | BinOp::Ge | BinOp::Le | BinOp::Eq | BinOp::Ne => {
            lhs_ty == rhs_ty
                && matches!(lhs_ty, FirType::Int32 | FirType::Float32 | FirType::Float64)
        }
    };
    if !operands_ok {
        return Err(Box::new(LeafBinopError::OperandContract {
            lhs: lhs_ty,
            rhs: rhs_ty,
            expected: typ,
        }));
    }
    Ok(FirBuilder::new(store).binop(fir_op, lhs, rhs, typ))
}

/// The integer type a real of the internal precision bitcasts to: `Int32`
/// for `Float32`, `Int64` for `Float64` (C++
/// `InstructionsCompiler::generateBitCast`). Only `-ftz 2` produces
/// `SIGBITCAST`, to test the exponent bits of a recursive definition; the
/// quad and fixed-point precisions have no integer of their width and are
/// never wrapped, so `None` there.
pub(in crate::signal_fir) fn bitcast_int_type(real_ty: &FirType) -> Option<FirType> {
    match real_ty {
        FirType::Float32 => Some(FirType::Int32),
        FirType::Float64 => Some(FirType::Int64),
        _ => None,
    }
}

/// Emits a real-to-integer bitcast of an already-lowered operand at the
/// internal precision (see [`bitcast_int_type`]); `None` when the precision
/// has no integer of its width.
pub(in crate::signal_fir) fn emit_bitcast(
    store: &mut FirStore,
    real_ty: &FirType,
    value: FirId,
) -> Option<FirId> {
    let typ = bitcast_int_type(real_ty)?;
    Some(FirBuilder::new(store).bitcast(typ, value))
}

/// Emits one unary math intrinsic call at the internal real precision and
/// notes the used prototype.
pub(in crate::signal_fir) fn emit_math_call1(
    store: &mut FirStore,
    protos: &mut impl LeafPrototypes,
    op: FirMathOp,
    value: FirId,
    real_ty: FirType,
) -> FirId {
    protos.note_math_op(op);
    FirBuilder::new(store).fun_call(math_symbol(op, &real_ty), &[value], real_ty)
}

/// Emits one binary math intrinsic call at the internal real precision and
/// notes the used prototype.
pub(in crate::signal_fir) fn emit_math_call2(
    store: &mut FirStore,
    protos: &mut impl LeafPrototypes,
    op: FirMathOp,
    lhs: FirId,
    rhs: FirId,
    real_ty: FirType,
) -> FirId {
    protos.note_math_op(op);
    FirBuilder::new(store).fun_call(math_symbol(op, &real_ty), &[lhs, rhs], real_ty)
}

/// Emits `min`/`max` over already-lowered operands: an explicit `min_i` /
/// `max_i` call when the result stays integer (so backends keep the C++
/// target-local renaming policy instead of a hardwired branch synthesis),
/// the math intrinsic otherwise.
pub(in crate::signal_fir) fn emit_minmax(
    store: &mut FirStore,
    protos: &mut impl LeafPrototypes,
    is_min: bool,
    result_ty: &FirType,
    real_ty: FirType,
    lhs: FirId,
    rhs: FirId,
) -> FirId {
    if *result_ty == FirType::Int32 {
        let name = if is_min { "min_i" } else { "max_i" };
        protos.note_int_helper(name);
        return FirBuilder::new(store).fun_call(name, &[lhs, rhs], FirType::Int32);
    }
    emit_math_call2(
        store,
        protos,
        if is_min {
            FirMathOp::Min
        } else {
            FirMathOp::Max
        },
        lhs,
        rhs,
        real_ty,
    )
}

/// Emits `abs` over an already-lowered operand: an explicit `abs` call when
/// the result stays integer (preserving the target-local parity spelling and
/// overflow contract), the math intrinsic otherwise.
pub(in crate::signal_fir) fn emit_abs(
    store: &mut FirStore,
    protos: &mut impl LeafPrototypes,
    result_ty: &FirType,
    real_ty: FirType,
    value: FirId,
) -> FirId {
    if *result_ty == FirType::Int32 {
        protos.note_int_helper("abs");
        return FirBuilder::new(store).fun_call("abs", &[value], FirType::Int32);
    }
    emit_math_call1(store, protos, FirMathOp::Abs, value, real_ty)
}

/// Emits one floating-point constant at the internal real precision
/// (`Float32` or `Float64`, never `FaustFloat` — that type is reserved for
/// external interface points).
pub(in crate::signal_fir) fn emit_real_const(
    store: &mut FirStore,
    real_ty: &FirType,
    value: f64,
) -> FirId {
    let mut b = FirBuilder::new(store);
    match real_ty {
        FirType::Float64 => b.float64(value),
        _ => b.float32(value as f32),
    }
}

/// Emits the read of sample `idx` of part `part` of soundfile channel `chan`.
///
/// # Source provenance (C++)
/// - `InstructionsCompiler::generateSoundfileBuffer`
///   (`compiler/generator/instructions_compiler.cpp`); the channel wrap
///   (`wrapChannel`) follows the C++ `rework-soundfile` branch (`49c6d9367`),
///   ahead of the pinned reference, which indexes `fBuffers[chan]` directly
///   (registry entry DIFF-BEH-016).
///
/// A soundfile can be read with more outputs than its resource has channels
/// (a stereo file read by `soundfile(label, 4)`): channel `chan` then reads
/// real channel `chan % fChannels`. The wrap is generated code, not a runtime
/// duty, so the runtime contract is only `fChannels >= 1` and `fBuffers`
/// holding `fChannels` pointers. Channel 0 always exists and is left
/// unwrapped, as in that C++ branch. There is no guard against
/// `fChannels == 0`: that is a runtime obligation, as in C++.
pub(in crate::signal_fir) fn emit_soundfile_buffer(
    store: &mut FirStore,
    var: String,
    chan: FirId,
    part: FirId,
    idx: FirId,
    typ: FirType,
) -> FirId {
    let constant_zero = matches!(
        fir::match_fir(store, chan),
        fir::FirMatch::Int32 { value: 0, .. }
    );
    let mut b = FirBuilder::new(store);
    let chan = if constant_zero {
        chan
    } else {
        let channels = b.load_soundfile_channels(var.clone());
        b.binop(FirBinOp::Rem, chan, channels, FirType::Int32)
    };
    b.load_soundfile_buffer(var, chan, part, idx, typ)
}
