//! ORC `LLJIT` engine for the host, and the L0 self-test.
//!
//! One [`HostJit`] owns one `LLJIT`; dropping it frees every function it
//! compiled (plan §5.5). A [`Module`] is built for the engine's own triple and
//! data layout, verified, then moved into the engine, which takes ownership of
//! it together with its context.

use std::ffi::{CStr, CString};
use std::ptr::null_mut;

use llvm_sys::analysis::{LLVMVerifierFailureAction, LLVMVerifyModule};
use llvm_sys::core::{
    LLVMAddFunction, LLVMAppendBasicBlockInContext, LLVMBuildFAdd, LLVMBuildRet, LLVMContextCreate,
    LLVMContextDispose, LLVMCreateBuilderInContext, LLVMDisposeBuilder, LLVMDisposeModule,
    LLVMFloatTypeInContext, LLVMFunctionType, LLVMGetParam, LLVMModuleCreateWithNameInContext,
    LLVMPositionBuilderAtEnd, LLVMSetDataLayout, LLVMSetTarget,
};
use llvm_sys::orc2::lljit::{
    LLVMOrcCreateLLJIT, LLVMOrcCreateLLJITBuilder, LLVMOrcDisposeLLJIT,
    LLVMOrcLLJITAddLLVMIRModule, LLVMOrcLLJITAddObjectFile,
    LLVMOrcLLJITBuilderSetJITTargetMachineBuilder, LLVMOrcLLJITGetDataLayoutStr,
    LLVMOrcLLJITGetGlobalPrefix, LLVMOrcLLJITGetMainJITDylib, LLVMOrcLLJITGetTripleString,
    LLVMOrcLLJITLookup, LLVMOrcLLJITMangleAndIntern, LLVMOrcLLJITRef,
};
use llvm_sys::orc2::{
    LLVMJITEvaluatedSymbol, LLVMJITSymbolFlags, LLVMJITSymbolGenericFlags, LLVMOrcAbsoluteSymbols,
    LLVMOrcCSymbolMapPair, LLVMOrcCreateDynamicLibrarySearchGeneratorForProcess,
    LLVMOrcCreateNewThreadSafeContextFromLLVMContext, LLVMOrcCreateNewThreadSafeModule,
    LLVMOrcDisposeMaterializationUnit, LLVMOrcDisposeThreadSafeContext,
    LLVMOrcJITDylibAddGenerator, LLVMOrcJITDylibDefine, LLVMOrcJITTargetMachineBuilderDetectHost,
};
use llvm_sys::prelude::{LLVMContextRef, LLVMModuleRef};

use crate::LlvmError;
use crate::sys::{Owned, initialize_native_target, llvm_error, take_message};

/// Name of the self-test function in its module.
const SELF_TEST_SYMBOL: &str = "faust_llvm_self_test_add";

/// Keeps a session error for the engine's next failing lookup.
///
/// A failed materialization reaches the lookup as "Failed to materialize
/// symbols: { ... }"; its cause, such as "Symbols not found: [ memset ]",
/// comes only through the session's error reporter. LLVM's default reporter
/// prints it to stderr, which a library must not do, so it is kept here and
/// joined to the lookup's error ([`HostJit::lookup`]).
extern "C" fn keep_session_error(
    context: *mut std::ffi::c_void,
    err: llvm_sys::error::LLVMErrorRef,
) {
    // SAFETY: `context` is the engine's `SessionErrors`, which outlives the
    // engine's session (`HostJit` disposes of the engine first); `err` is an
    // unconsumed error, consumed by `llvm_error`.
    unsafe {
        let message = match llvm_error("session", err) {
            LlvmError::Llvm { message, .. } => message,
            other => other.to_string(),
        };
        if let Some(errors) = context.cast::<SessionErrors>().as_ref()
            && let Ok(mut errors) = errors.lock()
        {
            errors.push(message);
        }
    }
}

/// The session errors an engine reported since its last lookup.
type SessionErrors = std::sync::Mutex<Vec<String>>;

/// An ORC `LLJIT` instance targeting the host CPU.
pub(crate) struct HostJit {
    lljit: LLVMOrcLLJITRef,
    /// The reporter's context; boxed so that its address is stable, and
    /// dropped after the engine (see `Drop`).
    session_errors: Box<SessionErrors>,
}

impl HostJit {
    /// Creates an engine for the host triple, CPU and features.
    pub(crate) fn new() -> Result<Self, LlvmError> {
        initialize_native_target()?;
        // SAFETY: each handle is checked, and passed to exactly one consuming
        // call: the target machine builder to the LLJIT builder, the LLJIT
        // builder to `LLVMOrcCreateLLJIT`, which consumes it even on error.
        unsafe {
            let mut target = null_mut();
            let err = LLVMOrcJITTargetMachineBuilderDetectHost(&mut target);
            if !err.is_null() {
                return Err(llvm_error("detecting the host target", err));
            }
            let builder = LLVMOrcCreateLLJITBuilder();
            LLVMOrcLLJITBuilderSetJITTargetMachineBuilder(builder, target);
            let mut lljit = null_mut();
            let err = LLVMOrcCreateLLJIT(&mut lljit, builder);
            if !err.is_null() {
                return Err(llvm_error("creating the LLJIT engine", err));
            }
            if lljit.is_null() {
                return Err(LlvmError::Llvm {
                    context: "creating the LLJIT engine",
                    message: "null engine".to_owned(),
                });
            }
            // A session error (an unresolved symbol) is the cause of the
            // failing lookup it comes with: kept, then joined to that
            // lookup's error, rather than printed by LLVM's default reporter.
            let session_errors = Box::new(SessionErrors::default());
            llvm_sys::orc2::LLVMOrcExecutionSessionSetErrorReporter(
                llvm_sys::orc2::lljit::LLVMOrcLLJITGetExecutionSession(lljit),
                keep_session_error,
                std::ptr::from_ref::<SessionErrors>(&session_errors)
                    .cast_mut()
                    .cast(),
            );
            Ok(Self {
                lljit,
                session_errors,
            })
        }
    }

    /// The engine's target triple.
    pub(crate) fn triple(&self) -> String {
        // SAFETY: the engine owns the returned string; it is copied at once.
        unsafe { borrowed(LLVMOrcLLJITGetTripleString(self.lljit)) }
    }

    /// The engine's data layout string.
    pub(crate) fn data_layout(&self) -> String {
        // SAFETY: as for `triple`.
        unsafe { borrowed(LLVMOrcLLJITGetDataLayoutStr(self.lljit)) }
    }

    /// Moves `module` and its context into the engine's main `JITDylib`.
    pub(crate) fn add_module(&self, module: Module) -> Result<(), LlvmError> {
        let Module { module, context } = module;
        // SAFETY: the context belongs to no thread-safe context yet and
        // `LLVMOrcCreateNewThreadSafeContextFromLLVMContext` (new in LLVM 21,
        // bound since `llvm-sys` 211.1) takes it. The thread-safe module takes
        // the module and shares the context, so our context reference can be
        // dropped at once; `LLVMOrcLLJITAddLLVMIRModule` then takes the
        // thread-safe module whatever it returns.
        unsafe {
            let context = context.release();
            let shared = LLVMOrcCreateNewThreadSafeContextFromLLVMContext(context);
            if shared.is_null() {
                // The module dies with the context it was created in.
                LLVMDisposeModule(module.release());
                LLVMContextDispose(context);
                return Err(LlvmError::Llvm {
                    context: "wrapping the module's context",
                    message: "null thread-safe context".to_owned(),
                });
            }
            let shared = Owned::new(shared, LLVMOrcDisposeThreadSafeContext);
            let thread_safe = LLVMOrcCreateNewThreadSafeModule(module.release(), shared.get());
            drop(shared);
            let dylib = LLVMOrcLLJITGetMainJITDylib(self.lljit);
            let err = LLVMOrcLLJITAddLLVMIRModule(self.lljit, dylib, thread_safe);
            if !err.is_null() {
                return Err(llvm_error("adding a module to the JIT", err));
            }
        }
        Ok(())
    }

    /// Links an object file (machine code, phase L4) into the main
    /// `JITDylib`.
    pub(crate) fn add_object(&self, object: &[u8]) -> Result<(), LlvmError> {
        let buffer = memory_buffer(object, "faust_object")?;
        // SAFETY: `LLVMOrcLLJITAddObjectFile` takes the buffer whatever it
        // returns.
        unsafe {
            let dylib = LLVMOrcLLJITGetMainJITDylib(self.lljit);
            let err = LLVMOrcLLJITAddObjectFile(self.lljit, dylib, buffer);
            if !err.is_null() {
                return Err(llvm_error("adding an object file to the JIT", err));
            }
        }
        Ok(())
    }

    /// Defines `(name, address)` symbols in the main `JITDylib`: the host
    /// functions compiled code calls.
    pub(crate) fn define_absolute(&self, symbols: &[(String, usize)]) -> Result<(), LlvmError> {
        if symbols.is_empty() {
            return Ok(());
        }
        let names = symbols
            .iter()
            .map(|(name, _)| c_string(name))
            .collect::<Result<Vec<_>, _>>()?;
        let flags = || LLVMJITSymbolFlags {
            GenericFlags: LLVMJITSymbolGenericFlags::LLVMJITSymbolGenericFlagsExported as u8
                | LLVMJITSymbolGenericFlags::LLVMJITSymbolGenericFlagsCallable as u8,
            TargetFlags: 0,
        };
        // SAFETY: each interned name is retained once and handed to
        // `LLVMOrcAbsoluteSymbols`, which takes it; the materialization unit
        // goes to the dylib on success and is disposed of on failure.
        unsafe {
            let mut pairs: Vec<LLVMOrcCSymbolMapPair> = names
                .iter()
                .zip(symbols)
                .map(|(name, (_, address))| LLVMOrcCSymbolMapPair {
                    Name: LLVMOrcLLJITMangleAndIntern(self.lljit, name.as_ptr()),
                    Sym: LLVMJITEvaluatedSymbol {
                        Address: *address as u64,
                        Flags: flags(),
                    },
                })
                .collect();
            let unit = LLVMOrcAbsoluteSymbols(pairs.as_mut_ptr(), pairs.len());
            let err = LLVMOrcJITDylibDefine(LLVMOrcLLJITGetMainJITDylib(self.lljit), unit);
            if !err.is_null() {
                LLVMOrcDisposeMaterializationUnit(unit);
                return Err(llvm_error("defining host symbols", err));
            }
        }
        Ok(())
    }

    /// Resolves the remaining undefined symbols among the process's: the C
    /// runtime functions LLVM itself emits (`memset`, `memcpy`, `fmodf` for
    /// a real `%`), as the C++ backend's MCJIT does.
    pub(crate) fn add_process_symbols(&self) -> Result<(), LlvmError> {
        // SAFETY: the generator is created for this engine's mangling and
        // handed to the dylib, which takes it.
        unsafe {
            let mut generator = null_mut();
            let err = LLVMOrcCreateDynamicLibrarySearchGeneratorForProcess(
                &mut generator,
                LLVMOrcLLJITGetGlobalPrefix(self.lljit),
                None,
                null_mut(),
            );
            if !err.is_null() {
                return Err(llvm_error("searching the process's symbols", err));
            }
            LLVMOrcJITDylibAddGenerator(LLVMOrcLLJITGetMainJITDylib(self.lljit), generator);
        }
        Ok(())
    }

    /// Compiles if needed, and returns the address of the symbol `name`.
    pub(crate) fn lookup(&self, name: &str) -> Result<u64, LlvmError> {
        let c_name = c_string(name)?;
        let mut address = 0;
        // SAFETY: `c_name` outlives the call, which does not keep it.
        let err = unsafe { LLVMOrcLLJITLookup(self.lljit, &mut address, c_name.as_ptr()) };
        if !err.is_null() {
            // SAFETY: `err` was just returned and is consumed here.
            let error = unsafe { llvm_error("looking up a JIT symbol", err) };
            let causes: Vec<String> = self
                .session_errors
                .lock()
                .map(|mut errors| std::mem::take(&mut *errors))
                .unwrap_or_default();
            return Err(match error {
                LlvmError::Llvm { context, message } if !causes.is_empty() => LlvmError::Llvm {
                    context,
                    message: format!("{message}; {}", causes.join("; ")),
                },
                other => other,
            });
        }
        if address == 0 {
            return Err(LlvmError::Llvm {
                context: "looking up a JIT symbol",
                message: format!("`{name}` resolved to a null address"),
            });
        }
        Ok(address)
    }
}

impl Drop for HostJit {
    fn drop(&mut self) {
        // SAFETY: the engine is owned; its code is freed with it, and no
        // address looked up from it outlives `self` (callers keep the engine
        // alive while they call into it).
        unsafe {
            let err = LLVMOrcDisposeLLJIT(self.lljit);
            if !err.is_null() {
                // Nothing to report from a destructor; consume the error.
                let _ = llvm_error("disposing of the LLJIT engine", err);
            }
        }
    }
}

/// An LLVM module and the context it was created in.
///
/// Field order matters: the module is disposed of before its context.
pub(crate) struct Module {
    module: Owned<LLVMModuleRef>,
    context: Owned<LLVMContextRef>,
}

impl Module {
    /// Creates an empty module for `triple` and `data_layout`, in a context
    /// of its own (one context per compilation, plan §5.6).
    pub(crate) fn new(name: &str, triple: &str, data_layout: &str) -> Result<Self, LlvmError> {
        let name = c_string(name)?;
        let triple = c_string(triple)?;
        let data_layout = c_string(data_layout)?;
        // SAFETY: fresh handles, each owned by one guard.
        unsafe {
            let context = Owned::new(LLVMContextCreate(), LLVMContextDispose);
            let module = Owned::new(
                LLVMModuleCreateWithNameInContext(name.as_ptr(), context.get()),
                LLVMDisposeModule,
            );
            LLVMSetTarget(module.get(), triple.as_ptr());
            LLVMSetDataLayout(module.get(), data_layout.as_ptr());
            Ok(Self { module, context })
        }
    }

    pub(crate) fn raw(&self) -> LLVMModuleRef {
        self.module.get()
    }

    pub(crate) fn context(&self) -> LLVMContextRef {
        self.context.get()
    }

    /// The module as LLVM IR text.
    pub(crate) fn print(&self) -> String {
        // SAFETY: the module is live; the string is ours to dispose of.
        unsafe { take_message(llvm_sys::core::LLVMPrintModuleToString(self.raw())) }
    }

    /// Parses a module from bitcode, in a context of its own.
    pub(crate) fn parse_bitcode(bitcode: &[u8]) -> Result<Self, LlvmError> {
        let buffer = memory_buffer(bitcode, "faust_dsp")?;
        // SAFETY: a fresh context owned by its guard; the reader does not take
        // the buffer, whose guard disposes of it. The variant returning a
        // message is used on purpose: `LLVMParseBitcodeInContext2` reports
        // through the context's default diagnostic handler, which exits the
        // process on invalid input.
        unsafe {
            let buffer = Owned::new(buffer, llvm_sys::core::LLVMDisposeMemoryBuffer);
            let context = Owned::new(LLVMContextCreate(), LLVMContextDispose);
            let mut module = null_mut();
            let mut message = null_mut();
            #[allow(deprecated)] // See the SAFETY note: the replacement exits.
            let failed = llvm_sys::bit_reader::LLVMParseBitcodeInContext(
                context.get(),
                buffer.get(),
                &mut module,
                &mut message,
            ) != 0;
            let message = take_message(message);
            if failed || module.is_null() {
                return Err(LlvmError::Llvm {
                    context: "reading bitcode",
                    message,
                });
            }
            Ok(Self {
                module: Owned::new(module, LLVMDisposeModule),
                context,
            })
        }
    }

    /// Parses a module from LLVM IR text, in a context of its own.
    pub(crate) fn parse_ir(text: &str) -> Result<Self, LlvmError> {
        let buffer = memory_buffer(text.as_bytes(), "faust_ir")?;
        // SAFETY: as for `parse_bitcode`, except that the IR reader takes the
        // buffer.
        unsafe {
            let context = Owned::new(LLVMContextCreate(), LLVMContextDispose);
            let mut module = null_mut();
            let mut message = null_mut();
            let failed = llvm_sys::ir_reader::LLVMParseIRInContext(
                context.get(),
                buffer,
                &mut module,
                &mut message,
            ) != 0;
            let message = take_message(message);
            if failed || module.is_null() {
                return Err(LlvmError::Llvm {
                    context: "reading LLVM IR",
                    message,
                });
            }
            Ok(Self {
                module: Owned::new(module, LLVMDisposeModule),
                context,
            })
        }
    }

    /// The module as bitcode.
    pub(crate) fn bitcode(&self) -> Vec<u8> {
        // SAFETY: the module is live; the buffer is ours and copied before
        // its guard disposes of it.
        unsafe {
            let buffer = Owned::new(
                llvm_sys::bit_writer::LLVMWriteBitcodeToMemoryBuffer(self.raw()),
                llvm_sys::core::LLVMDisposeMemoryBuffer,
            );
            buffer_bytes(buffer.get())
        }
    }

    /// The module's target triple.
    pub(crate) fn triple(&self) -> String {
        // SAFETY: the module owns the string; it is copied at once.
        unsafe { borrowed(llvm_sys::core::LLVMGetTarget(self.raw())) }
    }

    /// The module's data layout string.
    pub(crate) fn data_layout(&self) -> String {
        // SAFETY: as for `triple`.
        unsafe { borrowed(llvm_sys::core::LLVMGetDataLayoutStr(self.raw())) }
    }

    /// Defines (or redefines) the exported constant C string `symbol`.
    pub(crate) fn set_string_constant(&self, symbol: &str, text: &str) -> Result<(), LlvmError> {
        if text.contains('\0') {
            return Err(LlvmError::Llvm {
                context: "embedding a string in a module",
                message: format!("the value of `{symbol}` contains a NUL byte"),
            });
        }
        let name = c_string(symbol)?;
        // SAFETY: values of the module's own context; a previous global of
        // that name has no user but the JIT's lookup, so it can be deleted.
        unsafe {
            let existing = llvm_sys::core::LLVMGetNamedGlobal(self.raw(), name.as_ptr());
            if !existing.is_null() {
                llvm_sys::core::LLVMDeleteGlobal(existing);
            }
            let value = llvm_sys::core::LLVMConstStringInContext2(
                self.context(),
                text.as_ptr().cast(),
                text.len(),
                0,
            );
            let global = llvm_sys::core::LLVMAddGlobal(
                self.raw(),
                llvm_sys::core::LLVMTypeOf(value),
                name.as_ptr(),
            );
            llvm_sys::core::LLVMSetInitializer(global, value);
            llvm_sys::core::LLVMSetGlobalConstant(global, 1);
            llvm_sys::core::LLVMSetLinkage(global, llvm_sys::LLVMLinkage::LLVMExternalLinkage);
        }
        Ok(())
    }

    /// Runs the LLVM verifier.
    pub(crate) fn verify(&self) -> Result<(), LlvmError> {
        let mut message = null_mut();
        // SAFETY: the module is live; the message is owned by us afterwards.
        let failed = unsafe {
            LLVMVerifyModule(
                self.raw(),
                LLVMVerifierFailureAction::LLVMReturnStatusAction,
                &mut message,
            )
        };
        // SAFETY: `message` is null or ours.
        let message = unsafe { take_message(message) };
        if failed == 0 {
            Ok(())
        } else {
            Err(LlvmError::Llvm {
                context: "verifying a module",
                message,
            })
        }
    }
}

/// Builds `float name(float a, float b) { return a + b; }` in `module`.
pub(crate) fn build_add_f32(module: &Module, name: &str) -> Result<(), LlvmError> {
    let name = c_string(name)?;
    // SAFETY: every handle comes from `module`'s context; the builder is
    // disposed of before returning.
    unsafe {
        let context = module.context();
        let float = LLVMFloatTypeInContext(context);
        let mut params = [float, float];
        let signature = LLVMFunctionType(float, params.as_mut_ptr(), 2, 0);
        let function = LLVMAddFunction(module.raw(), name.as_ptr(), signature);
        let entry = LLVMAppendBasicBlockInContext(context, function, c"entry".as_ptr());
        let builder = Owned::new(LLVMCreateBuilderInContext(context), LLVMDisposeBuilder);
        LLVMPositionBuilderAtEnd(builder.get(), entry);
        let sum = LLVMBuildFAdd(
            builder.get(),
            LLVMGetParam(function, 0),
            LLVMGetParam(function, 1),
            c"sum".as_ptr(),
        );
        LLVMBuildRet(builder.get(), sum);
    }
    Ok(())
}

/// See [`crate::self_test`].
pub(crate) fn self_test() -> Result<(), LlvmError> {
    let jit = HostJit::new()?;
    let module = Module::new("faust_llvm_self_test", &jit.triple(), &jit.data_layout())?;
    build_add_f32(&module, SELF_TEST_SYMBOL)?;
    module.verify()?;
    jit.add_module(module)?;
    let address = jit.lookup(SELF_TEST_SYMBOL)?;
    // SAFETY: the symbol is the function built above, with this signature
    // and the C calling convention; `jit` keeps its code alive past the call.
    let actual = unsafe {
        let add =
            std::mem::transmute::<usize, unsafe extern "C" fn(f32, f32) -> f32>(address as usize);
        add(1.5, 2.25)
    };
    let expected = 3.75;
    if actual == expected {
        Ok(())
    } else {
        Err(LlvmError::SelfTestMismatch { expected, actual })
    }
}

/// A memory buffer holding a copy of `bytes` (NUL-terminated, as the IR
/// reader needs), owned by the caller.
fn memory_buffer(
    bytes: &[u8],
    name: &str,
) -> Result<llvm_sys::prelude::LLVMMemoryBufferRef, LlvmError> {
    let name = c_string(name)?;
    // SAFETY: LLVM copies `bytes` and `name`.
    let buffer = unsafe {
        llvm_sys::core::LLVMCreateMemoryBufferWithMemoryRangeCopy(
            bytes.as_ptr().cast(),
            bytes.len(),
            name.as_ptr(),
        )
    };
    if buffer.is_null() {
        return Err(LlvmError::Llvm {
            context: "creating a memory buffer",
            message: "null buffer".to_owned(),
        });
    }
    Ok(buffer)
}

/// Copies the contents of a live memory buffer.
///
/// # Safety
///
/// `buffer` must be a live memory buffer.
pub(crate) unsafe fn buffer_bytes(buffer: llvm_sys::prelude::LLVMMemoryBufferRef) -> Vec<u8> {
    // SAFETY: the caller's contract.
    unsafe {
        let start = llvm_sys::core::LLVMGetBufferStart(buffer);
        let size = llvm_sys::core::LLVMGetBufferSize(buffer);
        if start.is_null() || size == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(start.cast::<u8>(), size).to_vec()
        }
    }
}

fn c_string(text: &str) -> Result<CString, LlvmError> {
    CString::new(text).map_err(|_| LlvmError::Llvm {
        context: "passing a name to LLVM",
        message: format!("`{text}` contains a NUL byte"),
    })
}

/// Copies a string the caller does not own.
///
/// # Safety
///
/// `raw` must be null or a live NUL-terminated string.
unsafe fn borrowed(raw: *const std::ffi::c_char) -> String {
    if raw.is_null() {
        String::new()
    } else {
        // SAFETY: the caller's contract.
        unsafe { CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_test_runs_add_through_the_jit() {
        self_test().expect("self-test");
    }

    #[test]
    fn modules_take_the_engine_triple_and_data_layout() {
        let jit = HostJit::new().expect("engine");
        assert!(!jit.triple().is_empty());
        assert!(!jit.data_layout().is_empty());
    }

    #[test]
    fn engines_compile_concurrently() {
        let threads: Vec<_> = (0..4).map(|_| std::thread::spawn(self_test)).collect();
        for thread in threads {
            thread.join().expect("thread").expect("self-test");
        }
    }

    #[test]
    fn the_verifier_rejects_a_block_without_terminator() {
        let jit = HostJit::new().expect("engine");
        let module = Module::new("broken", &jit.triple(), &jit.data_layout()).expect("module");
        // SAFETY: handles from the module's own context.
        unsafe {
            let context = module.context();
            let void = llvm_sys::core::LLVMVoidTypeInContext(context);
            let signature = LLVMFunctionType(void, null_mut(), 0, 0);
            let function = LLVMAddFunction(module.raw(), c"f".as_ptr(), signature);
            LLVMAppendBasicBlockInContext(context, function, c"entry".as_ptr());
        }
        let err = module.verify().expect_err("must be rejected");
        assert!(
            matches!(&err, LlvmError::Llvm { context, .. } if *context == "verifying a module"),
            "{err}"
        );
    }

    #[test]
    fn looking_up_an_absent_symbol_fails() {
        let jit = HostJit::new().expect("engine");
        let module = Module::new("m", &jit.triple(), &jit.data_layout()).expect("module");
        build_add_f32(&module, "present").expect("build");
        jit.add_module(module).expect("add");
        assert!(jit.lookup("present").is_ok());
        assert!(jit.lookup("absent").is_err());
    }

    #[test]
    fn code_is_freed_with_its_engine() {
        // Creating and dropping engines repeatedly must neither leak a
        // failure nor reuse a disposed engine.
        for _ in 0..8 {
            self_test().expect("self-test");
        }
    }
}
