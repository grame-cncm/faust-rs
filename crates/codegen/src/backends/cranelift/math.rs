//! Which math function a FIR call names, and whether its shape is the one the
//! backend implements.
//!
//! The subset pre-check and the lowering both decide through
//! [`resolve_math_call`], over the one inventory
//! [`HOST_MATH`](super::host::HOST_MATH), so a call the pre-check accepts is
//! one the lowering can emit.
//!
//! A call reaches here under two kinds of names:
//! - FIR's own math names (`sin`, `pow`, `fabs`, ...: [`fir::FirMathOp`]),
//!   which are generic over precision: the result type picks the `f32` or
//!   `f64` variant;
//! - the C symbol of an `ffunction` declaration (`tanhf`, `isnan`,
//!   `copysignf`, ...), which names one variant.
//!
//! As in the C and C++ code the other backends generate, where the
//! declaration of `<math.h>` decides, the arguments convert to the parameter
//! types and the result to the declared one, the precision included:
//! `float tanhf(float)` compiled with `-double` calls `tanhf` on the argument
//! converted to `float`. A call is rejected when its argument count differs
//! (the generated C does not compile either) or when it declares an `int`
//! result for a real one or the reverse (the generated C++ keeps the
//! implementation's type there, against the Faust typing of the call).

use super::host::host_math;
use super::{
    ExternFunction, HostFunctionSignature, HostParam, HostPointerSignature, HostScalarType,
    HostSignature,
};
use crate::backends::host_function::{faust_declaration, signature_mismatch};
use fir::{FirMathOp, FirType};
use foreign_call::{NamedFunction, libm_function};
use std::collections::HashMap;

/// Maps a FIR unary math op to its `f32` host symbol.
fn unary_math_symbol_f32(math: FirMathOp) -> Option<&'static str> {
    Some(match math {
        FirMathOp::Sin => "sinf",
        FirMathOp::Cos => "cosf",
        FirMathOp::Acos => "acosf",
        FirMathOp::Asin => "asinf",
        FirMathOp::Atan => "atanf",
        FirMathOp::Tan => "tanf",
        FirMathOp::Exp => "expf",
        FirMathOp::Exp10 => "exp10f",
        FirMathOp::Log => "logf",
        FirMathOp::Log10 => "log10f",
        FirMathOp::Sqrt => "sqrtf",
        FirMathOp::Abs => "fabsf",
        FirMathOp::Floor => "floorf",
        FirMathOp::Ceil => "ceilf",
        FirMathOp::Rint => "rintf",
        FirMathOp::Round => "roundf",
        _ => return None,
    })
}

/// Maps a FIR unary math op to its `f64` host symbol.
fn unary_math_symbol_f64(math: FirMathOp) -> Option<&'static str> {
    Some(match math {
        FirMathOp::Sin => "sin",
        FirMathOp::Cos => "cos",
        FirMathOp::Acos => "acos",
        FirMathOp::Asin => "asin",
        FirMathOp::Atan => "atan",
        FirMathOp::Tan => "tan",
        FirMathOp::Exp => "exp",
        FirMathOp::Exp10 => "exp10",
        FirMathOp::Log => "log",
        FirMathOp::Log10 => "log10",
        FirMathOp::Sqrt => "sqrt",
        FirMathOp::Abs => "fabs",
        FirMathOp::Floor => "floor",
        FirMathOp::Ceil => "ceil",
        FirMathOp::Rint => "rint",
        FirMathOp::Round => "round",
        _ => return None,
    })
}

/// Maps a FIR binary math op to its `f32` host symbol.
fn binary_math_symbol_f32(math: FirMathOp) -> Option<&'static str> {
    Some(match math {
        FirMathOp::Pow => "powf",
        FirMathOp::Min => "fminf",
        FirMathOp::Max => "fmaxf",
        FirMathOp::Atan2 => "atan2f",
        FirMathOp::Fmod => "fmodf",
        FirMathOp::Remainder => "remainderf",
        _ => return None,
    })
}

/// Maps a FIR binary math op to its `f64` host symbol.
fn binary_math_symbol_f64(math: FirMathOp) -> Option<&'static str> {
    Some(match math {
        FirMathOp::Pow => "pow",
        FirMathOp::Min => "fmin",
        FirMathOp::Max => "fmax",
        FirMathOp::Atan2 => "atan2",
        FirMathOp::Fmod => "fmod",
        FirMathOp::Remainder => "remainder",
        _ => return None,
    })
}

/// The host symbol of a FIR math op at one precision.
fn generic_math_symbol(math: FirMathOp, double: bool) -> Option<&'static str> {
    if double {
        unary_math_symbol_f64(math).or_else(|| binary_math_symbol_f64(math))
    } else {
        unary_math_symbol_f32(math).or_else(|| binary_math_symbol_f32(math))
    }
}

/// A call the JIT emits to a host function of known signature.
pub(crate) struct HostCall<'a> {
    pub(crate) symbol: &'a str,
    pub(crate) ret: HostScalarType,
    pub(crate) params: Vec<HostScalarType>,
}

/// The signature of a typed function.
fn signature_of(function: &NamedFunction) -> HostFunctionSignature {
    HostFunctionSignature::of_typed(function.function)
}

fn typed_call(function: &'static NamedFunction) -> HostCall<'static> {
    let signature = signature_of(function);
    HostCall {
        symbol: function.symbol,
        ret: signature.ret,
        params: signature.params,
    }
}

/// Resolves the FIR call `name(args) -> ret`, with `arity` arguments, to the
/// host function the JIT calls: a math function the backend implements, else
/// one the host registered (`externs`), else one of the system's C math
/// library ([`foreign_call::libm_functions`]), which a host may so replace.
///
/// `Ok(Some(call))`: a function of known signature, to which the arguments
/// and the result convert. `Ok(None)`: a host function registered without a
/// signature, called with the types of the declaration. `Err(reason)`: no
/// such function, or one of another shape. `double` resolves a `FaustFloat`
/// result; it only picks between two math variants of the same shape, so a
/// caller without the precision may pass either value to check a call.
pub(crate) fn resolve_call<'a>(
    name: &'a str,
    ret: &FirType,
    arity: usize,
    double: bool,
    externs: &'a HashMap<String, ExternFunction>,
) -> Result<Option<HostCall<'a>>, String> {
    if let Some(math) = resolve_math_call(name, ret, arity, double) {
        return Ok(Some(typed_call(math?)));
    }
    match externs.get(name) {
        // A `void` call is an `nffunction` call; `check_pointer_call` checks
        // its arrays against a pointer signature.
        Some(ExternFunction {
            signature: Some(HostSignature::Pointers(_)),
            ..
        }) if *ret == FirType::Void => Ok(None),
        Some(ExternFunction {
            signature: Some(HostSignature::Scalar(signature)),
            ..
        }) if *ret == FirType::Void => Err(format!(
            "`{name}` is registered with the signature `{}`, which cannot describe the call of \
             an `nffunction`, `void {name}(const T*, U*)`; register it with that prototype \
             (`registerCCraneliftForeignFunctionWithSignature`) or without a signature",
            signature.prototype(name)
        )),
        Some(ExternFunction {
            signature: Some(HostSignature::Pointers(signature)),
            ..
        }) => Err(format!(
            "`{name}` is registered with the signature `{}`, which has a pointer parameter or a \
             `void` result: only an `nffunction` can call it, not an `ffunction` of {arity} \
             scalar {}",
            signature.prototype(name),
            if arity == 1 { "argument" } else { "arguments" }
        )),
        Some(ExternFunction {
            signature: Some(HostSignature::Scalar(signature)),
            ..
        }) => {
            check_shape(
                name,
                signature,
                &format!(
                    "the host function registered under that name, `{}`",
                    signature.prototype(name)
                ),
                ret,
                arity,
                double,
            )?;
            Ok(Some(HostCall {
                symbol: name,
                ret: signature.ret,
                params: signature.params.clone(),
            }))
        }
        Some(_) => Ok(None),
        None => match libm_function(name) {
            Some(libm) => {
                let signature = signature_of(libm);
                check_shape(
                    name,
                    &signature,
                    &format!(
                        "the C math library function `{}`",
                        signature.prototype(name)
                    ),
                    ret,
                    arity,
                    double,
                )?;
                Ok(Some(typed_call(libm)))
            }
            // Not a math function the backend implements: a foreign
            // function, which the JIT can call only at an address the host
            // registered. The header an `ffunction` names is for the C and
            // C++ backends; the JIT never compiles it.
            None => Err(format!(
                "`{name}` has no Cranelift implementation: it is not a supported math \
                 function and no host function is registered under that name (the JIT does \
                 not compile the header an `ffunction` names, `-I` included); compile with \
                 `-lang cpp` or `-lang c`, or, when embedding, register it with \
                 `registerCCraneliftForeignFunction`"
            )),
        },
    }
}

/// How a host binds an `nffunction` function for the Cranelift JIT, in the
/// message of an unbound name ([`check_pointer_call`]).
pub(crate) const CRANELIFT_NFFUNCTION_BINDING: &str = "`registerCCraneliftForeignFunction` (or \
     `registerCCraneliftForeignFunctionWithSignature` and that prototype)";

/// Checks the `void` call of an `nffunction`, `name(&in, &out)`, whose
/// arguments have the FIR types `args` (`Ptr(Int32 | Float32 | Float64)`),
/// against the host function registered under `name`.
///
/// A function registered without a signature passes (the JIT calls it with
/// the types of the declaration); one registered with a pointer signature
/// passes when it is `void name(const T*, U*)` for the element types of the
/// two arrays (the input may also be written `T*`); a scalar signature, a
/// pointer signature of another shape, or no registration at all is refused,
/// naming the `nffunction` call and the registered prototype. `binding`
/// names the binding entry points of the calling JIT, for the message of an
/// unbound name ([`CRANELIFT_NFFUNCTION_BINDING`] for Cranelift). Phases J2
/// and J3 of `porting/nffunction-jit-support-plan-2026-11-28-en.md`; the
/// Cranelift and LLVM JITs both call it.
///
/// # Errors
/// The reason, when the call cannot be made.
pub fn check_pointer_call(
    name: &str,
    args: &[FirType],
    externs: &HashMap<String, ExternFunction>,
    binding: &str,
) -> Result<(), String> {
    let elem = |ty: &FirType| match ty {
        FirType::Ptr(inner) => match inner.as_ref() {
            FirType::Int32 => Some(HostScalarType::Int),
            FirType::Float32 => Some(HostScalarType::Float),
            FirType::Float64 => Some(HostScalarType::Double),
            _ => None,
        },
        _ => None,
    };
    let last = args.len().saturating_sub(1);
    let call = HostPointerSignature {
        ret: None,
        params: args
            .iter()
            .enumerate()
            .map(|(i, ty)| {
                elem(ty)
                    .map(|elem| HostParam::Pointer {
                        elem,
                        constant: i < last,
                    })
                    .ok_or_else(|| {
                        format!("`{name}` is called with an argument of type {ty:?}, not an array")
                    })
            })
            .collect::<Result<_, _>>()?,
    };
    match externs.get(name) {
        None => Err(format!(
            "`{name}` has no host function: an `nffunction` needs one, as the JIT does not \
             compile the header it names; bind `{}` with {binding}, or compile with \
             `-lang cpp` or `-lang c`",
            call.prototype(name)
        )),
        Some(ExternFunction {
            signature: None, ..
        }) => Ok(()),
        Some(ExternFunction {
            signature: Some(HostSignature::Scalar(signature)),
            ..
        }) => Err(format!(
            "`{name}` is registered with the signature `{}`, which cannot describe the \
             `nffunction` call `{}`; register it with that prototype or without a signature",
            signature.prototype(name),
            call.prototype(name)
        )),
        Some(ExternFunction {
            signature: Some(HostSignature::Pointers(registered)),
            ..
        }) => {
            let fits =
                registered.ret.is_none()
                    && registered.params.len() == call.params.len()
                    && registered.params.iter().zip(&call.params).all(
                        |(registered, called)| match (registered, called) {
                            (
                                HostParam::Pointer { elem, constant },
                                HostParam::Pointer {
                                    elem: called,
                                    constant: may_be_const,
                                },
                            ) => elem == called && (!constant || *may_be_const),
                            _ => false,
                        },
                    );
            if fits {
                Ok(())
            } else {
                Err(format!(
                    "`{name}` does not have the signature of the host function registered under \
                     that name, `{}`: the `nffunction` call is `{}` (the element types follow \
                     the declaration's lists and the precision)",
                    registered.prototype(name),
                    call.prototype(name)
                ))
            }
        }
    }
}

/// Checks that a call of `arity` arguments and result `ret` has the shape of
/// `signature`, the one of `against`.
fn check_shape(
    name: &str,
    signature: &HostFunctionSignature,
    against: &str,
    ret: &FirType,
    arity: usize,
    double: bool,
) -> Result<(), String> {
    let call_ret = call_result(name, ret, double)?;
    if signature.params.len() == arity && signature.ret.is_real() == call_ret.is_real() {
        Ok(())
    } else {
        Err(signature_mismatch(
            name,
            against,
            signature.ret,
            &signature.params,
            call_ret,
            arity,
        ))
    }
}

/// The C type of a call's result: `FaustFloat` is `double` under `-double`.
fn call_result(name: &str, ret: &FirType, double: bool) -> Result<HostScalarType, String> {
    match ret {
        FirType::Int32 => Ok(HostScalarType::Int),
        FirType::Float32 => Ok(HostScalarType::Float),
        FirType::Float64 => Ok(HostScalarType::Double),
        FirType::FaustFloat if double => Ok(HostScalarType::Double),
        FirType::FaustFloat => Ok(HostScalarType::Float),
        _ => Err(format!("`{name}` is called with a {ret:?} result")),
    }
}

/// Resolves the FIR call `name(args) -> ret`, with `arity` arguments, to the
/// math function of [`HOST_MATH`](super::host::HOST_MATH) the JIT calls.
///
/// `None`: `name` is not one (a foreign function, bound or not by the host,
/// or a C math library function). `Some(Err(reason))`: it is one, but the
/// call does not have its shape.
pub(crate) fn resolve_math_call(
    name: &str,
    ret: &FirType,
    arity: usize,
    double: bool,
) -> Option<Result<&'static NamedFunction, String>> {
    let math = match FirMathOp::from_symbol(name) {
        // The new FIR aliases also name fixed-precision C symbols. Preserve
        // their host signature even when a foreign declaration widens its
        // result; only canonical unsuffixed FIR names pick by result type.
        Some(_) if matches!(name, "powf" | "rintf") => host_math(name)?,
        Some(op) => {
            let wide = match ret {
                FirType::Float64 => true,
                FirType::FaustFloat => double,
                _ => false,
            };
            let symbol = generic_math_symbol(op, wide)?;
            host_math(symbol).expect("every FIR math op variant is in HOST_MATH")
        }
        None => host_math(name)?,
    };
    let signature = signature_of(math);
    let faust = faust_declaration(name, signature.ret, &signature.params);
    Some(
        check_shape(
            name,
            &signature,
            &format!("the math function the Cranelift backend implements, `{faust}`"),
            ret,
            arity,
            double,
        )
        .map(|()| math),
    )
}

/// The host function a native JIT backend calls for one FIR call, with its
/// address in this process.
///
/// This exposes the Cranelift inventory ([`HOST_MATH`](super::host::HOST_MATH),
/// the registered host functions, then the C math library) to the other
/// native JIT, the LLVM backend (`crates/llvm-ffi`), so both resolve a call
/// to the same function and compute the same results.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeHostCall {
    /// The C symbol of the function (`sinf`, `pow`, a registered name, ...).
    pub symbol: String,
    /// The address the JIT calls.
    pub address: usize,
    /// The parameter and result types the arguments and the result convert
    /// to, as a C prototype makes C do; `None` for a host function registered
    /// without a signature, called with the types of its FIR declaration.
    pub signature: Option<(Vec<HostScalarType>, HostScalarType)>,
}

/// Resolves the FIR call `name(args) -> ret` with `arity` arguments to the
/// host function a native JIT calls, by the rules of the Cranelift backend
/// (see `resolve_call`): a math function the backend implements, else a host
/// function in `externs`, else a function of the system's C math library.
///
/// # Errors
/// The reason, when no such function exists or the call does not have its
/// shape.
pub fn resolve_native_host_call(
    name: &str,
    ret: &FirType,
    arity: usize,
    double: bool,
    externs: &HashMap<String, ExternFunction>,
) -> Result<NativeHostCall, String> {
    match resolve_call(name, ret, arity, double, externs)? {
        Some(call) => {
            let address = host_math(call.symbol)
                .map(|math| math.function.address())
                .or_else(|| externs.get(call.symbol).map(|f| f.address as usize))
                .or_else(|| libm_function(call.symbol).map(|f| f.function.address()))
                .ok_or_else(|| format!("`{}` resolved to no address", call.symbol))?;
            Ok(NativeHostCall {
                symbol: call.symbol.to_owned(),
                address,
                signature: Some((call.params, call.ret)),
            })
        }
        None => {
            let function = externs
                .get(name)
                .ok_or_else(|| format!("`{name}` resolved to no registered host function"))?;
            Ok(NativeHostCall {
                symbol: name.to_owned(),
                address: function.address as usize,
                signature: None,
            })
        }
    }
}

/// Every host function a native JIT may call by C symbol, with its address in
/// this process: the math functions of [`HOST_MATH`](super::host::HOST_MATH),
/// then the C math library functions not already among them (the order
/// [`resolve_native_host_call`] resolves in). Each symbol appears once.
///
/// A serialized LLVM module (`crates/llvm-ffi`, phase L4) names its host calls
/// by symbol only; reloading it binds them all again with this, without the
/// FIR that resolved them. Registered host functions are not included.
#[must_use]
pub fn native_host_symbols() -> Vec<(&'static str, usize)> {
    let mut seen = std::collections::HashSet::new();
    super::host::HOST_MATH
        .iter()
        .chain(foreign_call::libm_functions())
        .filter(|math| seen.insert(math.symbol))
        .map(|math| (math.symbol, math.function.address()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::cranelift::host::HOST_MATH;

    #[test]
    fn native_host_calls_resolve_to_the_cranelift_inventory() {
        let externs = HashMap::new();
        let sin = resolve_native_host_call("sin", &FirType::Float32, 1, false, &externs)
            .expect("sin resolves");
        assert_eq!(sin.symbol, "sinf");
        assert_eq!(
            Some(sin.address),
            host_math("sinf").map(|math| math.function.address())
        );
        let pow = resolve_native_host_call("pow", &FirType::FaustFloat, 2, true, &externs)
            .expect("pow resolves");
        assert_eq!(pow.symbol, "pow");
        assert_eq!(
            pow.signature,
            Some((
                vec![HostScalarType::Double, HostScalarType::Double],
                HostScalarType::Double
            ))
        );
        assert!(
            resolve_native_host_call("no_such_function", &FirType::Float32, 1, false, &externs)
                .is_err()
        );
    }
    use foreign_call::ScalarType;

    const ALL_MATH_OPS: &[FirMathOp] = &[
        FirMathOp::Pow,
        FirMathOp::Min,
        FirMathOp::Max,
        FirMathOp::Sin,
        FirMathOp::Cos,
        FirMathOp::Acos,
        FirMathOp::Asin,
        FirMathOp::Atan,
        FirMathOp::Atan2,
        FirMathOp::Tan,
        FirMathOp::Exp,
        FirMathOp::Exp10,
        FirMathOp::Log,
        FirMathOp::Log10,
        FirMathOp::Sqrt,
        FirMathOp::Abs,
        FirMathOp::Fmod,
        FirMathOp::Remainder,
        FirMathOp::Floor,
        FirMathOp::Ceil,
        FirMathOp::Rint,
        FirMathOp::Round,
    ];

    enum Kind {
        Unary,
        Binary,
    }

    /// Expected `(kind, f32 symbol, f64 symbol)` for every `FirMathOp`.
    ///
    /// This match has no `_` arm on purpose: adding a new `FirMathOp`
    /// variant breaks this function at compile time, forcing the new op to
    /// be classified here instead of silently falling through the
    /// `_ => None` arms in the `*_math_symbol_*` tables.
    fn expected(op: FirMathOp) -> (Kind, &'static str, &'static str) {
        match op {
            FirMathOp::Sin => (Kind::Unary, "sinf", "sin"),
            FirMathOp::Cos => (Kind::Unary, "cosf", "cos"),
            FirMathOp::Acos => (Kind::Unary, "acosf", "acos"),
            FirMathOp::Asin => (Kind::Unary, "asinf", "asin"),
            FirMathOp::Atan => (Kind::Unary, "atanf", "atan"),
            FirMathOp::Tan => (Kind::Unary, "tanf", "tan"),
            FirMathOp::Exp => (Kind::Unary, "expf", "exp"),
            FirMathOp::Exp10 => (Kind::Unary, "exp10f", "exp10"),
            FirMathOp::Log => (Kind::Unary, "logf", "log"),
            FirMathOp::Log10 => (Kind::Unary, "log10f", "log10"),
            FirMathOp::Sqrt => (Kind::Unary, "sqrtf", "sqrt"),
            FirMathOp::Abs => (Kind::Unary, "fabsf", "fabs"),
            FirMathOp::Floor => (Kind::Unary, "floorf", "floor"),
            FirMathOp::Ceil => (Kind::Unary, "ceilf", "ceil"),
            FirMathOp::Rint => (Kind::Unary, "rintf", "rint"),
            FirMathOp::Round => (Kind::Unary, "roundf", "round"),
            FirMathOp::Pow => (Kind::Binary, "powf", "pow"),
            FirMathOp::Min => (Kind::Binary, "fminf", "fmin"),
            FirMathOp::Max => (Kind::Binary, "fmaxf", "fmax"),
            FirMathOp::Atan2 => (Kind::Binary, "atan2f", "atan2"),
            FirMathOp::Fmod => (Kind::Binary, "fmodf", "fmod"),
            FirMathOp::Remainder => (Kind::Binary, "remainderf", "remainder"),
        }
    }

    #[test]
    fn math_symbol_tables_match_every_fir_math_op() {
        for op in ALL_MATH_OPS {
            let (kind, f32_sym, f64_sym) = expected(*op);
            match kind {
                Kind::Unary => {
                    assert_eq!(
                        unary_math_symbol_f32(*op),
                        Some(f32_sym),
                        "{op:?}: wrong/missing f32 unary symbol"
                    );
                    assert_eq!(
                        unary_math_symbol_f64(*op),
                        Some(f64_sym),
                        "{op:?}: wrong/missing f64 unary symbol"
                    );
                    assert_eq!(
                        binary_math_symbol_f32(*op),
                        None,
                        "{op:?}: unary op unexpectedly has an f32 binary symbol"
                    );
                    assert_eq!(
                        binary_math_symbol_f64(*op),
                        None,
                        "{op:?}: unary op unexpectedly has an f64 binary symbol"
                    );
                }
                Kind::Binary => {
                    assert_eq!(
                        binary_math_symbol_f32(*op),
                        Some(f32_sym),
                        "{op:?}: wrong/missing f32 binary symbol"
                    );
                    assert_eq!(
                        binary_math_symbol_f64(*op),
                        Some(f64_sym),
                        "{op:?}: wrong/missing f64 binary symbol"
                    );
                    assert_eq!(
                        unary_math_symbol_f32(*op),
                        None,
                        "{op:?}: binary op unexpectedly has an f32 unary symbol"
                    );
                    assert_eq!(
                        unary_math_symbol_f64(*op),
                        None,
                        "{op:?}: binary op unexpectedly has an f64 unary symbol"
                    );
                }
            }
        }
    }

    /// Each FIR math op has an `f32` and an `f64` variant of the same shape,
    /// each of its own precision: the pre-check may check a call without the
    /// precision.
    #[test]
    fn each_fir_math_op_has_two_variants_of_one_shape() {
        for &op in ALL_MATH_OPS {
            let f = host_math(generic_math_symbol(op, false).unwrap()).unwrap();
            let d = host_math(generic_math_symbol(op, true).unwrap()).unwrap();
            assert_eq!(
                f.function.params().len(),
                d.function.params().len(),
                "{op:?}"
            );
            assert_eq!(f.function.ret(), ScalarType::Float32, "{op:?}");
            assert_eq!(d.function.ret(), ScalarType::Float64, "{op:?}");
            assert!(
                f.function
                    .params()
                    .iter()
                    .all(|t| *t == ScalarType::Float32)
            );
            assert!(
                d.function
                    .params()
                    .iter()
                    .all(|t| *t == ScalarType::Float64)
            );
        }
    }

    /// No symbol is both a backend math function and a C math library one.
    #[test]
    fn host_math_symbols_are_unique() {
        let mut symbols: Vec<&str> = HOST_MATH
            .iter()
            .chain(foreign_call::libm_functions())
            .map(|m| m.symbol)
            .collect();
        symbols.sort_unstable();
        let len = symbols.len();
        symbols.dedup();
        assert_eq!(symbols.len(), len);
    }

    #[test]
    fn a_call_resolves_by_name_arity_and_result_kind() {
        let ok = |name, ret: FirType, arity, double| {
            resolve_math_call(name, &ret, arity, double)
                .unwrap()
                .unwrap()
                .symbol
        };
        // FIR's names: the result picks the variant.
        assert_eq!(ok("sin", FirType::Float32, 1, true), "sinf");
        assert_eq!(ok("sin", FirType::FaustFloat, 1, true), "sin");
        assert_eq!(ok("std::pow", FirType::Float64, 2, false), "pow");
        // C symbols name one variant; the precision converts.
        assert_eq!(ok("tanhf", FirType::Float64, 1, true), "tanhf");
        assert_eq!(ok("powf", FirType::Float64, 2, true), "powf");
        assert_eq!(ok("rintf", FirType::Float64, 1, true), "rintf");
        assert_eq!(ok("sinf", FirType::FaustFloat, 1, false), "sinf");
        assert_eq!(ok("isnan", FirType::Int32, 1, false), "isnan");
        assert_eq!(ok("abs", FirType::Int32, 1, false), "abs");
        // Not a math function.
        assert!(resolve_math_call("w4_three_f", &FirType::Float32, 3, false).is_none());
        assert!(resolve_math_call("cbrtf", &FirType::Float32, 1, false).is_none());
        // A math function with another shape.
        for (name, ret, arity) in [
            ("tanhf", FirType::Int32, 1),
            ("tanhf", FirType::Float32, 2),
            ("isnanf", FirType::Float32, 1),
            ("sin", FirType::Int32, 1),
            ("pow", FirType::Float64, 1),
        ] {
            let reason = resolve_math_call(name, &ret, arity, false)
                .unwrap()
                .expect_err("a signature mismatch");
            assert!(
                reason.contains(&format!("`{name}` does not have")),
                "{reason}"
            );
        }
        let reason = resolve_math_call("tanhf", &FirType::Int32, 2, false)
            .unwrap()
            .expect_err("a signature mismatch");
        assert!(
            reason.contains(
                "implements, `float tanhf(float)`: the call has 2 arguments and an `int` result"
            ),
            "{reason}"
        );
    }

    /// A C math library function resolves after the host registrations,
    /// which may replace it, with the shape check of the others.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_c_math_library_function_resolves_after_the_registrations() {
        let none = HashMap::new();
        let call = resolve_call("jn", &FirType::Float32, 2, false, &none)
            .expect("resolves")
            .expect("typed");
        assert_eq!(call.symbol, "jn");
        assert_eq!(call.ret, HostScalarType::Double);
        assert_eq!(call.params, [HostScalarType::Int, HostScalarType::Double]);
        let reason = resolve_call("cbrtf", &FirType::Int32, 1, false, &none)
            .err()
            .expect("a signature mismatch");
        assert!(
            reason.contains(
                "`cbrtf` does not have the signature of the C math library function \
                 `float cbrtf(float)`: the call has 1 argument and an `int` result"
            ),
            "{reason}"
        );
        let registered: HashMap<String, ExternFunction> = [(
            "cbrtf".to_owned(),
            ExternFunction {
                address: std::ptr::null(),
                signature: None,
            },
        )]
        .into_iter()
        .collect();
        assert!(
            resolve_call("cbrtf", &FirType::Int32, 1, false, &registered)
                .expect("the registration, trusted")
                .is_none()
        );
    }
}
