//! Factory functions of `llvm-dsp-c.h`.
//!
//! C++ provenance: `compiler/generator/llvm/llvm_dsp_aux.cpp` (the C
//! wrappers at the end of the file) and `llvm_dynamic_dsp_aux.cpp`
//! (`createCDSPFactoryFrom*`). Errors go to the caller's 4096-byte
//! `error_msg`, and a null factory is returned, as in C++.

use std::ffi::{c_char, c_int, c_void};
use std::path::Path;

use ffi_common::{
    alloc_c_string, alloc_ptr_array, decode_c_argv, null_c_string_array, optional_c_string_arg,
    required_c_string_arg,
};

use super::{
    CFactory, build_factory, cache_all_sha_keys, cache_clear, cache_insert, cache_lookup,
    cache_release, host_target, register_foreign_function, write_error,
};
use crate::LlvmError;
use crate::dsp::{file_to_fir, source_to_fir};

/// The arguments every `createCDSPFactoryFrom*` decodes.
struct Request {
    argv: Vec<String>,
    target: String,
}

/// Decodes `argc`/`argv` and `target`.
///
/// # Safety
///
/// `argv` must hold `argc` C strings (or be null when `argc == 0`); `target`
/// must be null or a C string.
unsafe fn request(
    argc: c_int,
    argv: *const *const c_char,
    target: *const c_char,
) -> Result<Request, String> {
    // SAFETY: the caller's contract.
    unsafe {
        Ok(Request {
            argv: decode_c_argv(argc, argv)?,
            target: optional_c_string_arg(target, "target")?.unwrap_or_default(),
        })
    }
}

/// Inserts a built factory into the cache, or reports the error.
///
/// # Safety
///
/// `error_msg` must be null or point to 4096 writable bytes.
unsafe fn publish(result: Result<CFactory, String>, error_msg: *mut c_char) -> *mut CFactory {
    match result {
        Ok(factory) => {
            let pointer = cache_insert(factory);
            if pointer.is_null() {
                // SAFETY: the caller's contract.
                unsafe { write_error(error_msg, "the factory cache refused the factory") };
            }
            pointer
        }
        Err(message) => {
            // SAFETY: the caller's contract.
            unsafe { write_error(error_msg, &message) };
            std::ptr::null_mut()
        }
    }
}

/// Runs a factory build on a large stack: the front end can recurse deeply.
fn on_compile_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn_scoped(scope, f)
            .expect("spawn the LLVM factory build")
            .join()
            .expect("the LLVM factory build panicked")
    })
}

fn frontend(error: LlvmError) -> String {
    error.to_string()
}

/// The host target, `<triple>:<cpu>`, to free with `freeCMemory`.
#[unsafe(no_mangle)]
pub extern "C" fn getCDSPMachineTarget() -> *mut c_char {
    alloc_c_string(&host_target())
}

/// The cached factory of `sha_key`, with one more reference, or null.
///
/// # Safety
///
/// `sha_key` must be null or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCDSPFactoryFromSHAKey(sha_key: *const c_char) -> *mut CFactory {
    // SAFETY: the caller's contract.
    match unsafe { optional_c_string_arg(sha_key, "sha_key") } {
        Ok(Some(sha)) => cache_lookup(&sha),
        _ => std::ptr::null_mut(),
    }
}

/// Compiles a Faust file.
///
/// # Safety
///
/// `filename` must be a C string; `argv` must hold `argc` C strings (or be
/// null when `argc == 0`); `target` must be null or a C string; `error_msg`
/// must be null or point to 4096 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn createCDSPFactoryFromFile(
    filename: *const c_char,
    argc: c_int,
    argv: *const *const c_char,
    target: *const c_char,
    error_msg: *mut c_char,
    opt_level: c_int,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result = required_c_string_arg(filename, "filename").and_then(|filename| {
            let request = request(argc, argv, target)?;
            on_compile_stack(move || {
                let path = Path::new(&filename);
                let (fir, options) = file_to_fir(path, &request.argv).map_err(frontend)?;
                let name = path.file_stem().map_or_else(
                    || "FaustDSP".to_owned(),
                    |stem| stem.to_string_lossy().into_owned(),
                );
                let code = std::fs::read_to_string(path).unwrap_or_default();
                build_factory(
                    &name,
                    &code,
                    &fir.store,
                    fir.module,
                    &options,
                    &request.argv,
                    &request.target,
                    opt_level,
                    &fir.top_level_meta,
                )
            })
        });
        publish(result, error_msg)
    }
}

/// Compiles a Faust source string.
///
/// # Safety
///
/// As [`createCDSPFactoryFromFile`]; `name_app` may be null and
/// `dsp_content` must be a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn createCDSPFactoryFromString(
    name_app: *const c_char,
    dsp_content: *const c_char,
    argc: c_int,
    argv: *const *const c_char,
    target: *const c_char,
    error_msg: *mut c_char,
    opt_level: c_int,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result = (|| {
            let name = optional_c_string_arg(name_app, "name_app")?
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "FaustDSP".to_owned());
            let source = required_c_string_arg(dsp_content, "dsp_content")?;
            let request = request(argc, argv, target)?;
            on_compile_stack(move || {
                let (fir, options) =
                    source_to_fir(&name, &source, &request.argv).map_err(frontend)?;
                build_factory(
                    &name,
                    &source,
                    &fir.store,
                    fir.module,
                    &options,
                    &request.argv,
                    &request.target,
                    opt_level,
                    &fir.top_level_meta,
                )
            })
        })();
        publish(result, error_msg)
    }
}

/// Compiles a null-terminated array of signals of the Signal API.
///
/// # Safety
///
/// `signals` must follow the `box-ffi` handle-array contract; the other
/// arguments as in [`createCDSPFactoryFromString`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn createCDSPFactoryFromSignals(
    name_app: *const c_char,
    signals: *mut c_void,
    argc: c_int,
    argv: *const *const c_char,
    target: *const c_char,
    error_msg: *mut c_char,
    opt_level: c_int,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result = (|| {
            if signals.is_null() {
                return Err("null signals pointer".to_owned());
            }
            let name = optional_c_string_arg(name_app, "name_app")?
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "FaustDSP".to_owned());
            let request = request(argc, argv, target)?;
            let options = options_of(&request.argv)?;
            let fir = box_ffi::export_fir_from_signal_array_handle(&name, signals, &options)?;
            let code = fir::dump_fir(&fir.store, fir.module);
            build_factory(
                &name,
                &code,
                &fir.store,
                fir.module,
                &options,
                &request.argv,
                &request.target,
                opt_level,
                &[],
            )
        })();
        publish(result, error_msg)
    }
}

/// Compiles a box of the Box API.
///
/// # Safety
///
/// `box_expr` must be a live `box-ffi` box handle; the other arguments as in
/// [`createCDSPFactoryFromString`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn createCDSPFactoryFromBoxes(
    name_app: *const c_char,
    box_expr: *mut c_void,
    argc: c_int,
    argv: *const *const c_char,
    target: *const c_char,
    error_msg: *mut c_char,
    opt_level: c_int,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result = (|| {
            if box_expr.is_null() {
                return Err("null box pointer".to_owned());
            }
            let name = optional_c_string_arg(name_app, "name_app")?
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "FaustDSP".to_owned());
            let request = request(argc, argv, target)?;
            let options = options_of(&request.argv)?;
            let fir = box_ffi::export_fir_from_box_handle(&name, box_expr, &options)?;
            let code = fir::dump_fir(&fir.store, fir.module);
            build_factory(
                &name,
                &code,
                &fir.store,
                fir.module,
                &options,
                &request.argv,
                &request.target,
                opt_level,
                &[],
            )
        })();
        publish(result, error_msg)
    }
}

/// The compile options of `argv`, checked.
fn options_of(argv: &[String]) -> Result<compiler::CompileOptionArgs, String> {
    compiler::CompileOptionArgs::from_argv(argv)
}

/// Releases one reference; returns whether the factory was deleted, with its
/// instances.
///
/// # Safety
///
/// `factory` must be null or a factory of this API.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn deleteCDSPFactory(factory: *mut CFactory) -> bool {
    cache_release(factory)
}

/// # Safety
///
/// `factory` must be a live factory of this API.
unsafe fn with_factory<T>(factory: *mut CFactory, default: T, f: impl FnOnce(&CFactory) -> T) -> T {
    // SAFETY: the caller's contract.
    match unsafe { factory.as_ref() } {
        Some(factory) => f(factory),
        None => default,
    }
}

/// The factory's name, to free with `freeCMemory`.
///
/// # Safety
///
/// `factory` must be null or a live factory of this API.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCName(factory: *mut CFactory) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { with_factory(factory, std::ptr::null_mut(), |f| alloc_c_string(&f.name)) }
}

/// The factory's SHA key, to free with `freeCMemory`.
///
/// # Safety
///
/// As [`getCName`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCSHAKey(factory: *mut CFactory) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe {
        with_factory(factory, std::ptr::null_mut(), |f| {
            alloc_c_string(&f.sha_key)
        })
    }
}

/// The DSP source (the FIR dump for a factory built from signals or boxes),
/// to free with `freeCMemory`.
///
/// # Safety
///
/// As [`getCName`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCDSPCode(factory: *mut CFactory) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe {
        with_factory(factory, std::ptr::null_mut(), |f| {
            alloc_c_string(&f.dsp_code)
        })
    }
}

/// The JSON description, to free with `freeCMemory`.
///
/// # Safety
///
/// As [`getCName`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCDSPFactoryJSON(factory: *mut CFactory) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { with_factory(factory, std::ptr::null_mut(), |f| alloc_c_string(&f.json)) }
}

/// The compile options, to free with `freeCMemory`.
///
/// # Safety
///
/// As [`getCName`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCDSPFactoryCompileOptions(factory: *mut CFactory) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe {
        with_factory(factory, std::ptr::null_mut(), |f| {
            alloc_c_string(&f.compile_options)
        })
    }
}

/// The target the factory was compiled for, to free with `freeCMemory`.
///
/// # Safety
///
/// As [`getCName`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCTarget(factory: *mut CFactory) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe { with_factory(factory, std::ptr::null_mut(), |f| alloc_c_string(&f.target)) }
}

/// The libraries the program used; empty, as for the Cranelift API.
///
/// # Safety
///
/// As [`getCName`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCDSPFactoryLibraryList(
    _factory: *mut CFactory,
) -> *const *const c_char {
    null_c_string_array()
}

/// The include pathnames; empty, as for the Cranelift API.
///
/// # Safety
///
/// As [`getCName`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCDSPFactoryIncludePathnames(
    _factory: *mut CFactory,
) -> *const *const c_char {
    null_c_string_array()
}

/// The compilation warnings, as an array to free with `freeCMemory`.
///
/// # Safety
///
/// As [`getCName`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCWarningMessages(factory: *mut CFactory) -> *const *const c_char {
    // SAFETY: the caller's contract.
    unsafe {
        with_factory(factory, null_c_string_array(), |f| {
            alloc_ptr_array(f.warnings.iter().map(|w| alloc_c_string(w)).collect())
                .cast_const()
                .cast()
        })
    }
}

/// Deletes every factory and instance.
#[unsafe(no_mangle)]
pub extern "C" fn deleteAllCDSPFactories() {
    cache_clear();
}

/// The SHA keys of every factory, as an array to free with `freeCMemory`.
#[unsafe(no_mangle)]
pub extern "C" fn getAllCDSPFactories() -> *const *const c_char {
    alloc_ptr_array(
        cache_all_sha_keys()
            .iter()
            .map(|k| alloc_c_string(k))
            .collect(),
    )
    .cast_const()
    .cast()
}

/// Runs `classInit` (the generated tables), as C++ `classCInit` does before
/// any instance exists.
///
/// # Safety
///
/// As [`getCName`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn classCInit(factory: *mut CFactory, sample_rate: c_int) {
    // SAFETY: the caller's contract.
    unsafe {
        with_factory(factory, (), |f| {
            // The tables are module globals shared by every instance; a
            // scratch instance supplies the `dsp*` argument `staticInit` takes.
            // Under `-mem0` without a manager there is no class storage yet:
            // nothing to fill, as for an instance that cannot be created.
            if let Ok(mut scratch) = f.factory.create_instance() {
                scratch.class_init(sample_rate);
            }
        });
    }
}

/// Registers a foreign function name, resolved among the process's symbols
/// with the types of its `ffunction` declaration.
///
/// # Safety
///
/// `function_name` must be null or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn registerCForeignFunction(function_name: *const c_char) {
    // SAFETY: the caller's contract.
    if let Ok(Some(name)) = unsafe { optional_c_string_arg(function_name, "function_name") } {
        register_foreign_function(name);
    }
}

/// `getCLibFaustVersion`, exported here only for a standalone LLVM library.
#[cfg(feature = "standalone-capi-globals")]
#[unsafe(no_mangle)]
pub extern "C" fn getCLibFaustVersion() -> *const c_char {
    static VERSION: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            std::ffi::CString::new(codegen::backends::interp::FAUST_VERSION).unwrap_or_default()
        })
        .as_ptr()
}

/// `startMTDSPFactories`, exported here only for a standalone LLVM library.
#[cfg(feature = "standalone-capi-globals")]
#[unsafe(no_mangle)]
pub extern "C" fn startMTDSPFactories() -> bool {
    super::cache_start_mt()
}

/// `stopMTDSPFactories`, exported here only for a standalone LLVM library.
#[cfg(feature = "standalone-capi-globals")]
#[unsafe(no_mangle)]
pub extern "C" fn stopMTDSPFactories() {
    super::cache_stop_mt();
}

/// `freeCMemory`, exported here only for a standalone LLVM library.
///
/// # Safety
///
/// `ptr` must be null or a pointer this API returned for `freeCMemory`.
#[cfg(feature = "standalone-capi-globals")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn freeCMemory(ptr: *mut c_void) {
    // SAFETY: the caller's contract.
    unsafe { ffi_common::free_c_memory(ptr) };
}

/// Whether the factory's samples are `double`, for the `faust` crate.
///
/// # Safety
///
/// `factory` must be null or a live factory of this API.
pub unsafe fn compiled_is_double(factory: *mut CFactory) -> Option<bool> {
    // SAFETY: the caller's contract.
    unsafe { factory.as_ref() }.map(|factory| factory.factory.is_double())
}

/// The C++ `MemoryManagerGlue` (`faust/gui/CInterface.h`).
#[repr(C)]
pub struct MemoryManagerGlue {
    /// The host's `dsp_memory_manager`.
    pub manager_interface: *mut c_void,
    /// `allocate(manager, size)`.
    pub allocate: Option<crate::memory::LegacyAllocateFn>,
    /// `destroy(manager, ptr)`.
    pub destroy: Option<crate::memory::LegacyDestroyFn>,
}

/// Binds the versioned `faust_memory_manager` ABI to a `-mem0` factory (a
/// faust-rs extension, as `setCCraneliftMemoryManager`): the zones are
/// described to it at once. The table is copied; its context and callbacks
/// must outlive the factory and its instances.
///
/// # Safety
///
/// `factory` must be null or a live factory of this API; `manager` null or a
/// valid table; `error_msg` null or 4096 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setCLLVMMemoryManager(
    factory: *mut CFactory,
    manager: *const ffi_common::FaustMemoryManager,
    error_msg: *mut c_char,
) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let result = match (factory.as_ref(), manager.as_ref()) {
            (None, _) => Err("null factory".to_owned()),
            (_, None) => Err("null faust_memory_manager table".to_owned()),
            (Some(factory), Some(manager)) => factory
                .factory
                .set_memory_manager(manager)
                .map_err(|err| err.to_string()),
        };
        match result {
            Ok(()) => true,
            Err(message) => {
                write_error(error_msg, &message);
                false
            }
        }
    }
}

/// Binds the C++ `MemoryManagerGlue` to a `-mem0` factory, as C++
/// `setCMemoryManager` does. The glue has only `allocate(size)` and
/// `destroy(ptr)`: the zones are not described to it, and each allocation's
/// alignment is checked. A factory without `-mem0`, a null glue, or a
/// replacement after allocation is ignored (the C++ function returns
/// nothing).
///
/// # Safety
///
/// `factory` must be null or a live factory of this API; `manager` null or a
/// valid glue whose callbacks outlive the factory and its instances.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn setCMemoryManager(
    factory: *mut CFactory,
    manager: *mut MemoryManagerGlue,
) {
    // SAFETY: the caller's contract.
    unsafe {
        let (Some(factory), Some(glue)) = (factory.as_ref(), manager.as_ref()) else {
            return;
        };
        let (Some(allocate), Some(destroy)) = (glue.allocate, glue.destroy) else {
            return;
        };
        let _ = factory.factory.bind(crate::memory::Binding::Legacy {
            context: glue.manager_interface,
            allocate,
            destroy,
        });
    }
}
