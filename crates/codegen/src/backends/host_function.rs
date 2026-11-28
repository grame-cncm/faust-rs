//! The C signature of a host function, shared by the backends that call
//! host functions by address (Cranelift, the interpreter), and how a call of
//! another shape is explained.
//!
//! A host registers a foreign function under a name, with or without its
//! signature. With one, a call follows the rule C applies through a
//! prototype: the arguments and the result convert to the registered types,
//! and a call is refused when its argument count differs or when it declares
//! an `int` result for a real one or the reverse.

/// The C type of a host function's parameter or result.
///
/// API mapping status: `extension`; the C++ backends'
/// `registerForeignFunction` takes a name only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostScalarType {
    /// `int` (32 bits).
    Int,
    /// `float`.
    Float,
    /// `double`.
    Double,
}

impl HostScalarType {
    /// The C spelling.
    #[must_use]
    pub fn c_name(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::Float => "float",
            Self::Double => "double",
        }
    }

    /// Whether this is a real type (`float` or `double`) rather than `int`.
    pub(crate) fn is_real(self) -> bool {
        !matches!(self, Self::Int)
    }

    /// The host type of a typed function's parameter or result, which is
    /// `int`, `float` or `double`.
    pub(crate) fn of_abi(ty: foreign_call::ScalarType) -> Self {
        match ty {
            foreign_call::ScalarType::Int32 => Self::Int,
            foreign_call::ScalarType::Float32 => Self::Float,
            foreign_call::ScalarType::Float64 => Self::Double,
            foreign_call::ScalarType::Bool | foreign_call::ScalarType::Void => {
                unreachable!("a typed function takes and returns int, float or double")
            }
        }
    }

    /// The foreign-call ABI type of this host type.
    pub(crate) fn abi(self) -> foreign_call::ScalarType {
        match self {
            Self::Int => foreign_call::ScalarType::Int32,
            Self::Float => foreign_call::ScalarType::Float32,
            Self::Double => foreign_call::ScalarType::Float64,
        }
    }
}

/// The C signature of a host function, as a host registers it:
/// `float(int, float, float)`.
///
/// API mapping status: `extension` (see [`HostScalarType`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostFunctionSignature {
    /// The result type.
    pub ret: HostScalarType,
    /// The parameter types, in order.
    pub params: Vec<HostScalarType>,
}

impl HostFunctionSignature {
    /// The signature of a typed function (`foreign_call`'s C math library
    /// entries and the backends' own math).
    pub(crate) fn of_typed(function: foreign_call::TypedFunction) -> Self {
        Self {
            ret: HostScalarType::of_abi(function.ret()),
            params: function
                .params()
                .iter()
                .map(|ty| HostScalarType::of_abi(*ty))
                .collect(),
        }
    }

    /// Parses a C prototype without or with its function name:
    /// `float(int, float)`, `double w_d(double)`, `int()`, `int(void)`.
    /// The types are `int`, `float` and `double`; `name`, when given, must be
    /// the one written.
    ///
    /// # Errors
    /// The reason, when `text` is not such a prototype.
    pub fn parse(text: &str, name: Option<&str>) -> Result<Self, String> {
        let scalar = |word: &str| match word {
            "int" => Ok(HostScalarType::Int),
            "float" => Ok(HostScalarType::Float),
            "double" => Ok(HostScalarType::Double),
            other => Err(format!(
                "`{other}` is not a host function type (`int`, `float` or `double`)"
            )),
        };
        let malformed = || format!("`{text}` is not a C prototype such as `float(int, float)`");
        let (head, rest) = text.split_once('(').ok_or_else(malformed)?;
        let params = rest
            .trim_end()
            .strip_suffix(')')
            .ok_or_else(malformed)?
            .trim();
        let mut head = head.split_whitespace();
        let ret = scalar(head.next().ok_or_else(malformed)?)?;
        if let Some(written) = head.next()
            && let Some(name) = name.filter(|name| *name != written)
        {
            return Err(format!(
                "the prototype `{text}` names `{written}`, not `{name}`"
            ));
        }
        if head.next().is_some() {
            return Err(malformed());
        }
        let params = if params.is_empty() || params == "void" {
            Vec::new()
        } else {
            params
                .split(',')
                .map(|param| scalar(param.trim()))
                .collect::<Result<_, _>>()?
        };
        Ok(Self { ret, params })
    }

    /// The prototype under `name`: `float name(int, float)`.
    #[must_use]
    pub fn prototype(&self, name: &str) -> String {
        let params: Vec<&str> = self.params.iter().map(|ty| ty.c_name()).collect();
        format!("{} {name}({})", self.ret.c_name(), params.join(", "))
    }
}

impl std::fmt::Display for HostFunctionSignature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let params: Vec<&str> = self.params.iter().map(|ty| ty.c_name()).collect();
        write!(f, "{}({})", self.ret.c_name(), params.join(", "))
    }
}

/// A parameter of a host function with pointer parameters.
///
/// API mapping status: `extension` (see [`HostScalarType`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostParam {
    /// A value: `int`, `float` or `double`.
    Scalar(HostScalarType),
    /// A pointer to `elem`, `const` or not: `const float*`, `double*`.
    Pointer {
        /// The pointed-to type.
        elem: HostScalarType,
        /// Whether the pointer is to `const` data.
        constant: bool,
    },
}

impl HostParam {
    /// The C spelling: `int`, `const float*`, `double*`.
    #[must_use]
    pub fn c_name(self) -> String {
        match self {
            Self::Scalar(ty) => ty.c_name().to_owned(),
            Self::Pointer { elem, constant } => {
                format!("{}{}*", if constant { "const " } else { "" }, elem.c_name())
            }
        }
    }
}

/// A host function prototype with a pointer parameter or a `void` result,
/// which [`HostFunctionSignature`] cannot describe:
/// `void(const float*, float*)`, the C shape of an `nffunction` adapter.
///
/// Only the native JITs (Cranelift, LLVM) accept it, for `nffunction` calls
/// (`porting/nffunction-jit-support-plan-2026-11-28-en.md`, phase J2); the
/// interpreter's registration keeps [`HostFunctionSignature`].
///
/// API mapping status: `extension` (see [`HostScalarType`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostPointerSignature {
    /// The result type; `None` for `void`.
    pub ret: Option<HostScalarType>,
    /// The parameter types, in order.
    pub params: Vec<HostParam>,
}

impl HostPointerSignature {
    /// The prototype under `name`: `void name(const float*, float*)`.
    #[must_use]
    pub fn prototype(&self, name: &str) -> String {
        format!("{} {name}({})", self.ret_name(), self.params_text())
    }

    fn ret_name(&self) -> &'static str {
        self.ret.map_or("void", HostScalarType::c_name)
    }

    fn params_text(&self) -> String {
        let params: Vec<String> = self.params.iter().map(|param| param.c_name()).collect();
        params.join(", ")
    }
}

impl std::fmt::Display for HostPointerSignature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}({})", self.ret_name(), self.params_text())
    }
}

/// The signature a host registers a native-JIT host function with: a scalar
/// one (`float(int, float)`), or one with pointer parameters or a `void`
/// result (`void(const float*, float*)`).
///
/// API mapping status: `extension` (see [`HostScalarType`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HostSignature {
    /// `int`, `float` and `double` only.
    Scalar(HostFunctionSignature),
    /// With a pointer parameter or a `void` result.
    Pointers(HostPointerSignature),
}

impl HostSignature {
    /// Parses a C prototype without or with its function name. Besides the
    /// prototypes of [`HostFunctionSignature::parse`], it accepts pointer
    /// parameters, `const` or not, with a `void` or scalar result:
    /// `void(const float*, float*)`, `void nf_rfft(const double *, double *)`.
    /// A `void` result needs a pointer parameter (`void(float)` is refused,
    /// as no Faust call can use it).
    ///
    /// # Errors
    /// The reason, when `text` is not such a prototype.
    pub fn parse(text: &str, name: Option<&str>) -> Result<Self, String> {
        let malformed = || {
            format!(
                "`{text}` is not a C prototype such as `float(int, float)` or `void(const float*, float*)`"
            )
        };
        let (head, rest) = text.split_once('(').ok_or_else(malformed)?;
        let params = rest
            .trim_end()
            .strip_suffix(')')
            .ok_or_else(malformed)?
            .trim();
        let mut words = head.split_whitespace();
        let ret_word = words.next().ok_or_else(malformed)?;
        if !params.contains('*') && ret_word != "void" {
            return HostFunctionSignature::parse(text, name).map(Self::Scalar);
        }
        let scalar = |word: &str| match word {
            "int" => Ok(HostScalarType::Int),
            "float" => Ok(HostScalarType::Float),
            "double" => Ok(HostScalarType::Double),
            other => Err(format!(
                "`{other}` is not a host function type (`int`, `float` or `double`, a pointer to \
                 one, or a `void` result)"
            )),
        };
        let ret = if ret_word == "void" {
            None
        } else {
            Some(scalar(ret_word)?)
        };
        if let Some(written) = words.next()
            && let Some(name) = name.filter(|name| *name != written)
        {
            return Err(format!(
                "the prototype `{text}` names `{written}`, not `{name}`"
            ));
        }
        if words.next().is_some() {
            return Err(malformed());
        }
        let params = if params.is_empty() || params == "void" {
            Vec::new()
        } else {
            params
                .split(',')
                .map(|param| {
                    let param = param.trim();
                    let (constant, param) = match param.strip_prefix("const ") {
                        Some(rest) => (true, rest.trim()),
                        None => (false, param),
                    };
                    match param.strip_suffix('*') {
                        Some(elem) => Ok(HostParam::Pointer {
                            elem: scalar(elem.trim())?,
                            constant,
                        }),
                        None if constant => Err(malformed()),
                        None => Ok(HostParam::Scalar(scalar(param)?)),
                    }
                })
                .collect::<Result<_, _>>()?
        };
        if !params
            .iter()
            .any(|param| matches!(param, HostParam::Pointer { .. }))
        {
            // No call can use it: an `ffunction` returns a value and an
            // `nffunction` passes arrays.
            return Err(format!(
                "`{text}` has a `void` result but no pointer parameter: a `void` host function \
                 is an `nffunction` adapter, `void(const float*, float*)`"
            ));
        }
        Ok(Self::Pointers(HostPointerSignature { ret, params }))
    }

    /// The prototype under `name`.
    #[must_use]
    pub fn prototype(&self, name: &str) -> String {
        match self {
            Self::Scalar(signature) => signature.prototype(name),
            Self::Pointers(signature) => signature.prototype(name),
        }
    }
}

impl std::fmt::Display for HostSignature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Scalar(signature) => signature.fmt(f),
            Self::Pointers(signature) => signature.fmt(f),
        }
    }
}

/// A declaration in the `ffunction` syntax, where `float` is the real type
/// of either precision.
pub(crate) fn faust_declaration(
    name: &str,
    ret: HostScalarType,
    params: &[HostScalarType],
) -> String {
    let faust = |ty: HostScalarType| if ty.is_real() { "float" } else { "int" };
    let params: Vec<&str> = params.iter().map(|ty| faust(*ty)).collect();
    format!("{} {name}({})", faust(ret), params.join(", "))
}

/// Explains a call whose shape is not the one of the function it calls,
/// `against`, and how to declare it.
pub(crate) fn signature_mismatch(
    name: &str,
    against: &str,
    ret: HostScalarType,
    params: &[HostScalarType],
    call_ret: HostScalarType,
    arity: usize,
) -> String {
    let declaration = faust_declaration(name, ret, params);
    let arguments = if arity == 1 { "argument" } else { "arguments" };
    format!(
        "`{name}` does not have the signature of {against}: the call has {arity} {arguments} \
         and {} result; declare it `{declaration}` in the `ffunction` (the arguments and the \
         precision convert as in C)",
        if call_ret.is_real() {
            "a `float`"
        } else {
            "an `int`"
        }
    )
}
