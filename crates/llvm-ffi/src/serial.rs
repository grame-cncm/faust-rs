//! Writing and reading factories: bitcode, LLVM IR, machine code (phase L4).
//!
//! The C++ backend writes the factory's LLVM module (`writeDSPFactoryToBitcode`,
//! `writeDSPFactoryToIR`) or the object file its JIT produced
//! (`writeDSPFactoryToMachine`), and reads them back without the Faust
//! compiler (`llvm_dsp_aux.cpp`, `llvm_dynamic_dsp_aux.cpp`). Here:
//!
//! - every compiled module embeds its [`Manifest`] (`crate::manifest`): the
//!   reader needs no FIR to drive the code;
//! - the factory keeps its optimized bitcode ([`Code::Bitcode`]); the writers
//!   parse it into a fresh context, add the C API's [`ApiManifest`] when
//!   given, and print it, re-encode it, or compile it to a host object;
//! - a reader builds a new engine, binds every host math function under
//!   `faust.host.<symbol>` ([`codegen::backends::cranelift::native_host_symbols`]),
//!   the host functions and variables of the options, the process's symbols,
//!   then links the module (re-optimized at the requested level, as C++ does)
//!   or the object, and looks up the manifests.
//!
//! Limits of the phase, recorded in the registry (DIFF-API-011): the target
//! is the host only (only the native target is initialized, so there is no
//! cross-compilation); a `-mem0` factory is not serialized; host functions
//! registered with addresses must be passed again to the reader.

use std::ffi::{CStr, c_char};

use crate::LlvmError;
use crate::dsp::{Code, LlvmCompileOptions, LlvmDspFactory, assemble};
use crate::jit::{HostJit, Module};
use crate::manifest::{API_SYMBOL, ApiManifest, MANIFEST_SYMBOL, Manifest};

/// A serialized factory to read.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Serialized<'a> {
    Bitcode(&'a [u8]),
    Ir(&'a str),
    Object(&'a [u8]),
}

impl LlvmDspFactory {
    /// The factory's optimized module as LLVM bitcode.
    ///
    /// # Errors
    /// [`LlvmError::Unsupported`] for a `-mem0` factory or one read from
    /// machine code (which has no module).
    pub fn write_bitcode(&self) -> Result<Vec<u8>, LlvmError> {
        Ok(module_with_api(self, None)?.bitcode())
    }

    /// The factory's optimized module as LLVM IR text.
    ///
    /// # Errors
    /// As [`Self::write_bitcode`].
    pub fn write_ir(&self) -> Result<String, LlvmError> {
        Ok(module_with_api(self, None)?.print())
    }

    /// The factory as a host object file (machine code).
    ///
    /// # Errors
    /// [`LlvmError::Unsupported`] for a `-mem0` factory, or the failing LLVM
    /// step.
    pub fn write_object(&self) -> Result<Vec<u8>, LlvmError> {
        write_object_with(self, None)
    }

    /// Reads a factory from LLVM bitcode written by [`Self::write_bitcode`],
    /// re-optimized at `options.opt_level`. The precision and `-mem0` come
    /// from the module; `options` gives the optimization level, `keep_ir`, and
    /// the host functions and variables to bind.
    ///
    /// # Errors
    /// [`LlvmError::Usage`] for a module of another target or without a
    /// manifest, otherwise the failing LLVM step.
    pub fn read_bitcode(bitcode: &[u8], options: &LlvmCompileOptions) -> Result<Self, LlvmError> {
        read(Serialized::Bitcode(bitcode), options).map(|(factory, _)| factory)
    }

    /// Reads a factory from LLVM IR text written by [`Self::write_ir`].
    ///
    /// # Errors
    /// As [`Self::read_bitcode`].
    pub fn read_ir(text: &str, options: &LlvmCompileOptions) -> Result<Self, LlvmError> {
        read(Serialized::Ir(text), options).map(|(factory, _)| factory)
    }

    /// Reads a factory from a host object file written by
    /// [`Self::write_object`]. `options.opt_level` is ignored: the code is
    /// already compiled.
    ///
    /// # Errors
    /// [`LlvmError::Usage`] for an object of another target, otherwise the
    /// failing LLVM step.
    pub fn read_object(object: &[u8], options: &LlvmCompileOptions) -> Result<Self, LlvmError> {
        read(Serialized::Object(object), options).map(|(factory, _)| factory)
    }
}

/// The factory's module in a context of its own, with `api` embedded.
fn module_with_api(
    factory: &LlvmDspFactory,
    api: Option<&ApiManifest>,
) -> Result<Module, LlvmError> {
    match factory.code() {
        None => Err(LlvmError::Unsupported(
            "a -mem0 factory cannot be serialized yet".to_owned(),
        )),
        Some(Code::Object(_)) => Err(LlvmError::Unsupported(
            "a factory read from machine code has no bitcode or IR to write".to_owned(),
        )),
        Some(Code::Bitcode(bitcode)) => {
            let module = Module::parse_bitcode(bitcode)?;
            if let Some(api) = api {
                module.set_string_constant(API_SYMBOL, &api.to_json()?)?;
            }
            Ok(module)
        }
    }
}

pub(crate) fn write_bitcode_with(
    factory: &LlvmDspFactory,
    api: Option<&ApiManifest>,
) -> Result<Vec<u8>, LlvmError> {
    Ok(module_with_api(factory, api)?.bitcode())
}

pub(crate) fn write_ir_with(
    factory: &LlvmDspFactory,
    api: Option<&ApiManifest>,
) -> Result<String, LlvmError> {
    Ok(module_with_api(factory, api)?.print())
}

/// A factory read from machine code is written back as it was read (its
/// API manifest included).
pub(crate) fn write_object_with(
    factory: &LlvmDspFactory,
    api: Option<&ApiManifest>,
) -> Result<Vec<u8>, LlvmError> {
    if let Some(Code::Object(object)) = factory.code() {
        return Ok(object.clone());
    }
    crate::opt::emit_object(&module_with_api(factory, api)?, 3)
}

/// Reads a serialized factory, and the C API manifest when it has one.
pub(crate) fn read(
    serialized: Serialized<'_>,
    options: &LlvmCompileOptions,
) -> Result<(LlvmDspFactory, Option<ApiManifest>), LlvmError> {
    let jit = HostJit::new()?;
    let triple = jit.triple();
    let mut symbols: Vec<(String, usize)> = codegen::backends::cranelift::native_host_symbols()
        .into_iter()
        .filter(|(symbol, _)| !options.extern_functions.contains_key(*symbol))
        .map(|(symbol, address)| (format!("faust.host.{symbol}"), address))
        .collect();
    symbols.extend(
        options
            .extern_functions
            .iter()
            .map(|(name, function)| (format!("faust.host.{name}"), function.address as usize)),
    );
    symbols.extend(
        options
            .extern_variables
            .iter()
            .map(|(name, address)| (name.clone(), *address)),
    );
    jit.define_absolute(&symbols)?;
    jit.add_process_symbols()?;
    let (code, ir) = match serialized {
        Serialized::Object(object) => {
            jit.add_object(object)?;
            (Code::Object(object.to_vec()), None)
        }
        Serialized::Bitcode(_) | Serialized::Ir(_) => {
            let module = match serialized {
                Serialized::Bitcode(bitcode) => Module::parse_bitcode(bitcode)?,
                Serialized::Ir(text) => Module::parse_ir(text)?,
                Serialized::Object(_) => unreachable!("handled above"),
            };
            let module_triple = module.triple();
            if module_triple != triple || module.data_layout() != jit.data_layout() {
                return Err(LlvmError::Usage(format!(
                    "the module was compiled for `{module_triple}`, this host is `{triple}`"
                )));
            }
            module.verify()?;
            crate::opt::optimize(&module, &triple, options.opt_level)?;
            let ir = options.keep_ir.then(|| module.print());
            let code = Code::Bitcode(module.bitcode());
            jit.add_module(module)?;
            (code, ir)
        }
    };
    let manifest = Manifest::from_json(&global_string(&jit, MANIFEST_SYMBOL).map_err(|err| {
        LlvmError::Usage(format!(
            "not a factory written by faust-rs (no manifest): {err}"
        ))
    })?)?;
    let host = crate::opt::host_target();
    if matches!(serialized, Serialized::Object(_)) && manifest.target != host {
        return Err(LlvmError::Usage(format!(
            "the machine code was compiled for `{}`, this host is `{host}`",
            manifest.target
        )));
    }
    let api = global_string(&jit, API_SYMBOL)
        .ok()
        .map(|text| ApiManifest::from_json(&text))
        .transpose()?;
    let runtime = manifest.runtime();
    let compiled = assemble(jit, manifest, runtime, None, ir, Some(code))?;
    Ok((LlvmDspFactory::from_compiled(compiled), api))
}

/// The value of an exported constant C string of the engine.
fn global_string(jit: &HostJit, symbol: &str) -> Result<String, LlvmError> {
    let address = jit.lookup(symbol)?;
    // SAFETY: the symbol is a NUL-terminated constant string this crate
    // embedded (`Module::set_string_constant`); linking the module or object
    // runs its code's relocations anyway, so reading a module is trusting it,
    // as in C++.
    let text = unsafe { CStr::from_ptr(address as usize as *const c_char) };
    text.to_str()
        .map(str::to_owned)
        .map_err(|_| LlvmError::Llvm {
            context: "reading a factory manifest",
            message: format!("`{symbol}` is not UTF-8"),
        })
}

/// Encodes a serialized factory as the C API's strings do (base64).
pub(crate) fn to_base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decodes a C API base64 string.
pub(crate) fn from_base64(text: &str) -> Result<Vec<u8>, LlvmError> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .map_err(|err| LlvmError::Usage(format!("invalid base64: {err}")))
}

/// The emitter of `faust-rs -lang llvm` (`compiler::cli::hooks`), registered
/// by this crate's `faust-rs` binary (plan §7.10, decision D1).
///
/// As C++ `faust -lang llvm` (`compileLLVM`): the module is not optimized
/// (`opt_level` 0) and is written as IR text for stdout or as bitcode for an
/// `-o` file. It carries the faust-rs manifest, so the L4 readers
/// (`read_bitcode`, `readCDSPFactoryFromIR`, ...) load it, optimizing it at
/// their own level.
///
/// # Errors
/// The backend's error: an unsupported construct, or a failing LLVM step.
pub fn emit_for_cli(request: &compiler::cli::hooks::LlvmRequest<'_>) -> Result<Vec<u8>, String> {
    let factory = LlvmDspFactory::from_fir(
        request.store,
        request.module,
        &LlvmCompileOptions {
            double: request.double,
            opt_level: 0,
            ..LlvmCompileOptions::default()
        },
    )
    .map_err(|err| err.to_string())?;
    if request.textual {
        factory.write_ir().map(String::into_bytes)
    } else {
        factory.write_bitcode()
    }
    .map_err(|err| err.to_string())
}
