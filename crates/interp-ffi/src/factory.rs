//! Factory-level `extern "C"` functions.
//!
//! Implements the C API from `interpreter-dsp-c.h` for factory lifecycle,
//! bitcode serialization, and the global factory cache.
//!
//! # Scope
//! - `readCInterpreterDSPFactoryFromBitcode[File]` — auto-detects `float`/`double`
//!   from the `.fbc` header and deserializes the matching variant.
//! - `writeCInterpreterDSPFactoryToBitcode[File]` — dispatches on the factory variant.
//! - `createCInterpreterDSPFactoryFromFile/String` — compiled through the
//!   top-level `compiler` crate; recognizes `-double` in `argv`.
//! - `createCInterpreterDSPFactoryFromSignals/Boxes` — lowered through `box-ffi`,
//!   as the Cranelift and LLVM constructors of the same name.
//! - Cache management functions — fully implemented.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use box_ffi::{BoxFfiFirModule, export_fir_from_box_handle, export_fir_from_signal_array_handle};
use codegen::backends::host_function::HostFunctionSignature;
use codegen::backends::interp::{
    FAUST_VERSION, clear_foreign_functions, generate_interp_module, read_fbc,
    register_foreign_function, register_foreign_function_with_signature,
    registered_signature_fingerprint, unregister_foreign_function,
};
use compiler::execution::{validate_execution_options, validate_ftz_mode};
use compiler::{
    AuxFileArtifact, CompileOptionArgs, Compiler as FaustCompiler, CompilerError, ExpandDspRequest,
    FaustwasmServiceError, GenerateAuxFilesRequest, RealType, SignalFirLane,
    compile_options_json_string, merge_import_search_paths,
};
use ffi_common::{
    CompleteError, FfiCompileArgs, alloc_ptr_array, decode_c_argv as decode_c_argv_shared,
    free_c_memory, null_c_string_array, optional_c_string_arg,
    parse_ffi_compile_args as parse_ffi_compile_args_shared, required_c_string_arg,
    write_error_4096,
};

use crate::cache::{
    cache_all_sha_keys, cache_clear, cache_insert, cache_lookup, cache_release, start_mt, stop_mt,
};
use crate::types::{FbcDspFactoryAny, InterpreterDspFactory, alloc_c_string, write_fbc_any};

/// Reports the precision stored in a compiled interpreter factory.
///
/// Rust-only: the C ABI has no such query. The caller must hold a live factory
/// reference for the duration of this call.
///
/// # Safety
/// `factory` must point to a live interpreter factory.
pub unsafe fn compiled_is_double(factory: *mut InterpreterDspFactory) -> bool {
    unsafe { (*factory).inner.is_double() }
}

// ── Version ───────────────────────────────────────────────────────────────────

/// Returns the Faust library version string.
///
/// The returned pointer is valid for the lifetime of the process (static data).
///
/// # Safety
/// The returned pointer must not be freed or mutated by the caller.
#[unsafe(no_mangle)]
pub extern "C" fn getCLibFaustVersion() -> *const c_char {
    use std::sync::OnceLock;
    static VERSION_C: OnceLock<CString> = OnceLock::new();
    VERSION_C
        .get_or_init(|| CString::new(FAUST_VERSION).unwrap())
        .as_ptr()
}

/// Register one host foreign function for interpreter `ffunction(...)` calls.
///
/// This is a Rust extension over the historical interpreter C API. A call
/// uses the types of the `ffunction` declaration, which the host must match;
/// [`registerCInterpreterForeignFunctionWithSignature`] checks them.
///
/// # Safety
/// - `name` must be a valid null-terminated C string.
/// - `fn_ptr` must be a valid callable function address for the symbol.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn registerCInterpreterForeignFunction(
    name: *const c_char,
    fn_ptr: *mut c_void,
) {
    if name.is_null() || fn_ptr.is_null() {
        return;
    }
    // SAFETY: caller provides a valid C string per the function contract.
    let Ok(name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return;
    };
    register_foreign_function(name, fn_ptr);
}

/// Register one host foreign function with its C signature, for interpreter
/// `ffunction(...)` calls.
///
/// `signature` is a C prototype, without or with the function's name:
/// `"float(int, float)"`, `"double w_d(double)"`, `"int(void)"`, with the
/// types `int`, `float` and `double`. A call then converts its arguments and
/// its result to these types, as a C prototype makes C do; a declaration of
/// another shape (argument count, or an `int` result for a real one or the
/// reverse) fails compilation, naming both. The interpreter calls up to
/// `foreign_call::MAX_ARGS` arguments. Bytecode compiled under another
/// signature of the function, read back or cached, fails at the call
/// (`foreign_function_signature_changed`) rather than calling it wrongly.
///
/// Returns `false`, registering nothing, when an argument is null or
/// `signature` is not such a prototype.
///
/// # Safety
/// - `name` and `signature` must be valid null-terminated C strings.
/// - `fn_ptr` must be a valid callable function address with that signature.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn registerCInterpreterForeignFunctionWithSignature(
    name: *const c_char,
    fn_ptr: *mut c_void,
    signature: *const c_char,
) -> bool {
    if name.is_null() || fn_ptr.is_null() || signature.is_null() {
        return false;
    }
    // SAFETY: caller provides valid C strings per the function contract.
    let (Ok(name), Ok(signature)) = (
        unsafe { CStr::from_ptr(name) }.to_str(),
        unsafe { CStr::from_ptr(signature) }.to_str(),
    ) else {
        return false;
    };
    let Ok(signature) = HostFunctionSignature::parse(signature, Some(name)) else {
        return false;
    };
    register_foreign_function_with_signature(name, fn_ptr, signature);
    true
}

/// Unregister one previously registered host foreign function.
///
/// # Safety
/// - `name` must be a valid null-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unregisterCInterpreterForeignFunction(name: *const c_char) {
    if name.is_null() {
        return;
    }
    // SAFETY: caller provides a valid C string per the function contract.
    let Ok(name) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return;
    };
    unregister_foreign_function(name);
}

/// Clear all previously registered host foreign functions.
#[unsafe(no_mangle)]
pub extern "C" fn clearCInterpreterForeignFunctions() {
    clear_foreign_functions();
}

// ── Bitcode serialization ─────────────────────────────────────────────────────

/// Create a DSP factory from a bitcode string in memory.
///
/// The precision (`float` or `double`) is auto-detected from the `.fbc` header.
///
/// # Safety
/// - `bitcode` must be a valid null-terminated C string.
/// - `error_msg` must point to a buffer of at least 4096 bytes (may be null).
///
/// Returns a factory pointer on success, or null on failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readCInterpreterDSPFactoryFromBitcode(
    bitcode: *const c_char,
    error_msg: *mut c_char,
) -> *mut InterpreterDspFactory {
    unsafe {
        if bitcode.is_null() {
            write_error(error_msg, "null bitcode pointer");
            return std::ptr::null_mut();
        }
        let s = match CStr::from_ptr(bitcode).to_str() {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &format!("invalid UTF-8 in bitcode: {e}"));
                return std::ptr::null_mut();
            }
        };
        create_interp_factory_from_bitcode_text(s, error_msg)
    }
}

/// Write a DSP factory to a bitcode string.
///
/// # Safety
/// `factory` must be a valid non-null factory pointer.
///
/// Returns a heap-allocated C string.  The caller must free it with `freeCMemory`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn writeCInterpreterDSPFactoryToBitcode(
    factory: *mut InterpreterDspFactory,
) -> *mut c_char {
    unsafe {
        if factory.is_null() {
            return std::ptr::null_mut();
        }
        let mut buf: Vec<u8> = Vec::new();
        match write_fbc_any(&(*factory).inner, &mut buf) {
            Ok(()) => {
                let s = String::from_utf8_lossy(&buf);
                alloc_c_string(&s)
            }
            Err(_) => std::ptr::null_mut(),
        }
    }
}

/// Create a DSP factory from a bitcode file on disk.
///
/// The precision (`float` or `double`) is auto-detected from the `.fbc` header.
///
/// # Safety
/// - `bit_code_path` must be a valid null-terminated C string.
/// - `error_msg` must point to a buffer of at least 4096 bytes (may be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readCInterpreterDSPFactoryFromBitcodeFile(
    bit_code_path: *const c_char,
    error_msg: *mut c_char,
) -> *mut InterpreterDspFactory {
    unsafe {
        let path = match required_c_string_arg(bit_code_path, "path") {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let content = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &format!("cannot open file '{path}': {e}"));
                return std::ptr::null_mut();
            }
        };
        create_interp_factory_from_bitcode_text(&content, error_msg)
    }
}

/// Write a DSP factory to a bitcode file on disk.
///
/// # Safety
/// - `factory` must be a valid non-null factory pointer.
/// - `bit_code_path` must be a valid null-terminated C string.
///
/// Returns `true` on success, `false` on failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn writeCInterpreterDSPFactoryToBitcodeFile(
    factory: *mut InterpreterDspFactory,
    bit_code_path: *const c_char,
) -> bool {
    unsafe {
        if factory.is_null() || bit_code_path.is_null() {
            return false;
        }
        let path = match required_c_string_arg(bit_code_path, "path") {
            Ok(s) => s,
            Err(_) => return false,
        };
        let file = match std::fs::File::create(&path) {
            Ok(f) => f,
            Err(_) => return false,
        };
        let mut writer = std::io::BufWriter::new(file);
        write_fbc_any(&(*factory).inner, &mut writer).is_ok()
    }
}

// ── Factory constructors (compiler pipeline) ──────────────────────────────────

/// Create a DSP factory from a Faust source file using the compiler fast-lane.
///
/// Accepts `-double` in `argv` to produce a double-precision factory.
///
/// # Safety
/// Pointer arguments must follow the C API contract (null-terminated strings).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn createCInterpreterDSPFactoryFromFile(
    filename: *const c_char,
    argc: i32,
    argv: *const *const c_char,
    error_msg: *mut c_char,
) -> *mut InterpreterDspFactory {
    unsafe {
        let filename = match required_c_string_arg(filename, "filename") {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let argv = match decode_c_argv(argc, argv) {
            Ok(args) => args,
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        // C++ `createInterpreterDSPFactoryFromFile` keys the file by the name
        // and content it forwards to the string constructor; compilation still
        // runs from the path, so relative imports resolve from its directory.
        // The key therefore covers the file's own text and the options, not the
        // text of what it imports — the same hole C++ has, one step wider here
        // because our imports may come from the file's directory.
        let path = Path::new(&filename);
        let source = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &format!("cannot read '{filename}': {e}"));
                return std::ptr::null_mut();
            }
        };
        let name_app = path.file_stem().map_or_else(
            || filename.clone(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        let sha = source_factory_sha_key(&name_app, &source, &argv);
        create_interp_factory_with_argv(&sha, &argv, error_msg, |argv| {
            compile_factory_from_file_fastlane(path, argv)
        })
    }
}

/// Create a DSP factory from a Faust source string using the compiler fast-lane.
///
/// Accepts `-double` in `argv` to produce a double-precision factory.
///
/// # Safety
/// Pointer arguments must follow the C API contract (null-terminated strings).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn createCInterpreterDSPFactoryFromString(
    name_app: *const c_char,
    dsp_content: *const c_char,
    argc: i32,
    argv: *const *const c_char,
    error_msg: *mut c_char,
) -> *mut InterpreterDspFactory {
    unsafe {
        if dsp_content.is_null() {
            write_error(error_msg, "null dsp_content pointer");
            return std::ptr::null_mut();
        }
        let source_name = match optional_c_string_arg(name_app, "name_app") {
            Ok(Some(s)) if !s.is_empty() => s,
            Ok(_) => "FaustDSP".to_owned(),
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let dsp_content = match required_c_string_arg(dsp_content, "dsp_content") {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let argv = match decode_c_argv(argc, argv) {
            Ok(args) => args,
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let sha = source_factory_sha_key(&source_name, &dsp_content, &argv);
        create_interp_factory_with_argv(&sha, &argv, error_msg, |argv| {
            compile_factory_from_string_fastlane(&source_name, &dsp_content, argv)
        })
    }
}

/// Create a DSP factory from a box expression of the shared tree context.
///
/// Of `argv`, the precision and the class name apply, as in the other
/// backends' constructors of this kind.
///
/// # Source provenance (C++)
/// - `createCInterpreterDSPFactoryFromBoxes`
///   (`interpreter_dynamic_dsp_aux.cpp`). C++ gives each call a factory of its
///   own; here equal programs share the cached one, as those compiled from a
///   source do.
///
/// # Safety
/// `name_app` must be null or a valid C string, `box_expr` null or a handle of
/// the shared context, `argv` an array of `argc` valid C strings, `error_msg`
/// null or a buffer of 4096 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn createCInterpreterDSPFactoryFromBoxes(
    name_app: *const c_char,
    box_expr: *mut c_void,
    argc: i32,
    argv: *const *const c_char,
    error_msg: *mut c_char,
) -> *mut InterpreterDspFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        create_interp_factory_from_trees(name_app, argc, argv, error_msg, |name, options| {
            if box_expr.is_null() {
                return Err("null box_expr pointer".to_owned());
            }
            export_fir_from_box_handle(name, box_expr, options)
        })
    }
}

/// Create a DSP factory from a null-terminated array of signals, one per
/// output. Otherwise as [`createCInterpreterDSPFactoryFromBoxes`].
///
/// # Safety
/// As [`createCInterpreterDSPFactoryFromBoxes`], with `signals` null or a
/// null-terminated array of handles of the shared context.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn createCInterpreterDSPFactoryFromSignals(
    name_app: *const c_char,
    signals: *mut *mut c_void,
    argc: i32,
    argv: *const *const c_char,
    error_msg: *mut c_char,
) -> *mut InterpreterDspFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        create_interp_factory_from_trees(name_app, argc, argv, error_msg, |name, options| {
            export_fir_from_signal_array_handle(name, signals.cast(), options)
        })
    }
}

/// The flow shared by the box and signal constructors: `lower` gives the FIR of
/// the program, whose text keys the cache in place of a source.
///
/// # Safety
/// The string pointers follow the contract of the constructors.
unsafe fn create_interp_factory_from_trees(
    name_app: *const c_char,
    argc: i32,
    argv: *const *const c_char,
    error_msg: *mut c_char,
    lower: impl FnOnce(&str, &CompileOptionArgs) -> Result<BoxFfiFirModule, String>,
) -> *mut InterpreterDspFactory {
    let request = || {
        // SAFETY: the caller's contract.
        let (name, argv) = unsafe {
            (
                optional_c_string_arg(name_app, "name_app")?,
                decode_c_argv(argc, argv)?,
            )
        };
        let name = name
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "FaustDSP".to_owned());
        let options = CompileOptionArgs::from_argv(&argv)?;
        let real_type = options.real_type();
        validate_execution_options(
            "interp",
            options.control_rate_mode(),
            options.processing_api(),
            options.compute_mode(),
        )
        .map_err(|e| e.to_string())?;
        validate_ftz_mode("interp", options.ftz_mode(), real_type).map_err(|e| e.to_string())?;
        let fir = lower(&name, &options)?;
        Ok::<_, String>((name, argv, real_type, fir))
    };
    match request() {
        Ok((name, argv, real_type, fir)) => {
            let sha = source_factory_sha_key(&name, &fir::dump_fir(&fir.store, fir.module), &argv);
            create_interp_factory_with_argv(&sha, &argv, error_msg, |argv| {
                compile_factory_from_fir(&name, &fir, real_type, argv)
            })
        }
        Err(error) => {
            // SAFETY: `error_msg` is null or a 4096-byte buffer, by contract.
            unsafe { write_error(error_msg, &error) };
            std::ptr::null_mut()
        }
    }
}

// ── Cache management ──────────────────────────────────────────────────────────

/// Look up a factory in the cache by SHA key.
///
/// # Safety
/// `sha_key` must be a valid null-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCInterpreterDSPFactoryFromSHAKey(
    sha_key: *const c_char,
) -> *mut InterpreterDspFactory {
    unsafe {
        let sha = match required_c_string_arg(sha_key, "sha_key") {
            Ok(s) => s,
            Err(_) => return std::ptr::null_mut(),
        };
        cache_lookup(&sha)
    }
}

/// Release one DSP factory reference.
///
/// Returns `true` only when this was the last reference. Final release also
/// deletes any DSP instances that were not deleted manually.
///
/// # Safety
/// `factory` must be a valid non-null factory pointer or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn deleteCInterpreterDSPFactory(factory: *mut InterpreterDspFactory) -> bool {
    if factory.is_null() {
        return false;
    }
    cache_release(factory)
}

/// Delete all factories and their remaining instances from the global cache.
///
/// Every outstanding factory and instance pointer is invalid after this call,
/// regardless of its acquired reference count.
#[unsafe(no_mangle)]
pub extern "C" fn deleteAllCInterpreterDSPFactories() {
    cache_clear();
}

/// Return all factory SHA keys as a null-terminated array of C strings.
///
/// # Safety
/// The caller owns the returned allocation and must free each string element,
/// then free the outer array pointer using `freeCMemory`.
#[unsafe(no_mangle)]
pub extern "C" fn getAllCInterpreterDSPFactories() -> *mut *mut c_char {
    let keys = cache_all_sha_keys();
    if keys.is_empty() {
        return std::ptr::null_mut();
    }
    alloc_ptr_array(keys.into_iter().map(|k| alloc_c_string(&k)).collect())
}

/// Return the JSON description of a factory's UI and metadata.
///
/// # Safety
/// `factory` must be a valid non-null factory pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCInterpreterDSPFactoryJSON(
    factory: *mut InterpreterDspFactory,
) -> *mut c_char {
    unsafe {
        if factory.is_null() {
            return std::ptr::null_mut();
        }
        let json = crate::json::factory_json(&(*factory).inner);
        alloc_c_string(&json)
    }
}

/// Return library dependencies of a factory (always empty for the interpreter).
///
/// # Safety
/// `factory` may be null; it is ignored by the current implementation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getCInterpreterDSPFactoryLibraryList(
    _factory: *mut InterpreterDspFactory,
) -> *const *const c_char {
    null_c_string_array()
}

// ── Multi-thread mode ─────────────────────────────────────────────────────────

/// Enable multi-thread safe access mode.
#[unsafe(no_mangle)]
pub extern "C" fn startMTDSPFactories() -> bool {
    start_mt()
}

/// Disable multi-thread safe access mode.
#[unsafe(no_mangle)]
pub extern "C" fn stopMTDSPFactories() {
    stop_mt();
}

// ── Memory management ─────────────────────────────────────────────────────────

/// Free a C string or a pointer array (`char**`, `Box*`, `Signal*`) returned by
/// any API of the library.
///
/// This is the `freeCMemory` that `libfaust-rs` exports; `box-ffi` and
/// `cranelift-ffi` export theirs only under `standalone-capi-globals`. All
/// three are [`free_c_memory`], so a `Signal*` array from the Signal API is
/// released here as the array it is.
///
/// # Safety
/// `ptr` must be null or a pointer previously returned by a library function
/// documented as freed with `freeCMemory`, not yet freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn freeCMemory(ptr: *mut c_void) {
    unsafe { free_c_memory(ptr) }
}

// ── Internal helpers ──────────────────────────────────────────────────────────

thread_local! {
    /// Complete text of the last error this thread reported; see
    /// [`ffi_common::complete_error`] for the contract.
    static COMPLETE_ERROR: CompleteError = const { CompleteError::new() };
}

/// Write an error message into the C error buffer (max 4095 chars + NUL), and
/// publish its complete text for [`getCCompleteInterpreterDSPFactoryError`].
///
/// # Safety
/// `buf` must point to at least 4096 bytes or be null.
unsafe fn write_error(buf: *mut c_char, msg: &str) {
    COMPLETE_ERROR.with(|record| record.report(msg));
    unsafe { write_error_4096(buf, msg) }
}

/// Flattens a compiler error to the one-line summary the error buffer
/// receives, keeping its rendered diagnostics for the report of that summary.
fn summary_of(error: &CompilerError) -> String {
    let summary = error.to_string();
    COMPLETE_ERROR.with(|record| {
        record.attach_with_diagnostics(
            &summary,
            &error.rendered_diagnostics(),
            &error.diagnostics_report_json(BACKEND),
        );
    });
    summary
}

/// [`summary_of`] for the helper-service errors (`expand`, auxiliary files).
fn service_summary_of(error: &FaustwasmServiceError) -> String {
    let summary = error.to_string();
    COMPLETE_ERROR.with(|record| match error.diagnostics_report_json(BACKEND) {
        Some(report) => {
            record.attach_with_diagnostics(&summary, &error.rendered_diagnostics(), &report);
        }
        None => record.attach(&summary, &error.rendered_diagnostics()),
    });
    summary
}

/// Returns the complete text of the last error reported on the calling thread
/// through an `error_msg` buffer: the message that buffer received, followed
/// by the compiler's rendered diagnostics (location, source snippet, notes,
/// fixes) when the failure had some. The buffer is 4096 bytes by contract and
/// its size cannot grow without breaking existing hosts; this text is not
/// truncated.
///
/// The pointer is owned by the library: do not free it. It is null while no
/// error was reported on this thread, and stays valid until the next error
/// reported on this thread. A call that succeeds does not reset it, so read it
/// after a call that failed.
#[unsafe(no_mangle)]
pub extern "C" fn getCCompleteInterpreterDSPFactoryError() -> *const c_char {
    COMPLETE_ERROR.with(CompleteError::as_ptr)
}

/// `request.backend` of this surface's diagnostics reports.
const BACKEND: &str = "interpreter";

/// Returns the typed form of the last error reported on the calling thread
/// through an `error_msg` buffer: the compiler's **diagnostics-v2 JSON
/// report** (for each diagnostic its code, its labels with byte ranges in each
/// source, its facts, notes and help, its fixes with their edits and
/// applicability), so that a host applies a machine-applicable fix without
/// reading the rendered text of [`getCCompleteInterpreterDSPFactoryError`].
///
/// Null when that error carried no typed diagnostics (an argument error),
/// **even if an earlier one did**: a report never outlives the failure it
/// describes. Otherwise the contract of the complete text: owned by the
/// library (do not free it), per thread, valid until the next error reported
/// on this thread, not reset by a success. The document carries its own
/// `schema_version` (2 today) and `request.backend` (`"interpreter"`); fields
/// may be added within a version.
#[unsafe(no_mangle)]
pub extern "C" fn getCInterpreterDSPFactoryErrorDiagnostics() -> *const c_char {
    COMPLETE_ERROR.with(CompleteError::diagnostics_ptr)
}

/// Auto-detect precision from the `.fbc` header and deserialize the factory.
///
/// The first line of a `.fbc` file is `interpreter_dsp_factory float` or
/// `interpreter_dsp_factory double`.  We peek at that line (without consuming
/// the rest of the reader) to select the correct `read_fbc` instantiation.
fn read_fbc_any(reader: &mut dyn BufRead) -> Result<FbcDspFactoryAny, String> {
    // Buffer the entire content first so we can re-read after peeking.
    let mut content = String::new();
    reader
        .read_to_string(&mut content)
        .map_err(|e| format!("I/O error reading .fbc content: {e}"))?;

    let first_line = content.lines().next().unwrap_or("");
    let is_double = first_line.trim_end().ends_with("double");

    if is_double {
        let mut cursor = std::io::Cursor::new(content.as_bytes());
        read_fbc::<f64>(&mut cursor)
            .map(FbcDspFactoryAny::Float64)
            .map_err(|e| e.to_string())
    } else {
        let mut cursor = std::io::Cursor::new(content.as_bytes());
        read_fbc::<f32>(&mut cursor)
            .map(FbcDspFactoryAny::Float32)
            .map_err(|e| e.to_string())
    }
}

/// Central post-`argv` FFI factory creation flow.
///
/// All file and string constructors funnel through here to share:
/// - the cache probe that makes a repeated request free,
/// - C error-buffer wiring,
/// - cache insertion under `sha_key`,
/// - final opaque pointer allocation.
///
/// # Source provenance (C++)
/// - `createInterpreterDSPFactoryFromString`
///   (`interpreter_dynamic_dsp_aux.cpp:52`): the factory table is consulted
///   under the source's key *before* compiling, and the key is stored on the
///   factory that a miss produces.
fn create_interp_factory_with_argv<F>(
    sha_key: &str,
    argv: &[String],
    error_msg: *mut c_char,
    compile: F,
) -> *mut InterpreterDspFactory
where
    F: FnOnce(&[String]) -> Result<FbcDspFactoryAny, String>,
{
    let cached = cache_lookup(sha_key);
    if !cached.is_null() {
        return cached;
    }
    match compile(argv) {
        Ok(mut factory) => {
            factory.set_sha_key(sha_key);
            cache_insert(sha_key, InterpreterDspFactory { inner: factory })
        }
        Err(e) => {
            unsafe { write_error(error_msg, &e) };
            std::ptr::null_mut()
        }
    }
}

/// Cache identity of a factory compiled from Faust source.
///
/// # Source provenance (C++)
/// - `sha1FromDSP` (`dsp_aux.cpp:216`): the digest covers the application name,
///   the unexpanded source, and the *normalized* compilation options, so the
///   same program with the same options reaches the same entry whatever order
///   the caller passed its arguments in. `reorganizeCompilationOptions` quotes
///   the normalized string before it is hashed, which this reproduces, so a key
///   computed here equals the one libfaust computes for the same request.
///
/// Unlike the Cranelift key, this one carries no address fingerprint, and
/// does not need one: the interpreter resolves a foreign call by name at
/// execution time (`executor.rs`, `lookup_foreign_function_for_call`), so a
/// re-registered address reaches a cached factory. A *missing* registration
/// fails compilation (`compiler/control.rs`, `UnknownMathFunction`) and a
/// failure is never cached. A signature a host registered changes the
/// bytecode (the arguments are converted to it), so the key holds the
/// registered signatures when there are any; without them it is the
/// libfaust key.
fn source_factory_sha_key(name_app: &str, dsp_content: &str, argv: &[String]) -> String {
    let options = compiler::expand::reorganize_compilation_options(argv);
    let signatures = registered_signature_fingerprint();
    let key = format!("{name_app}{dsp_content}\"{options}\"");
    if signatures.is_empty() {
        ffi_common::sha1_hex(key.as_bytes())
    } else {
        ffi_common::sha1_hex(format!("{key}{signatures}").as_bytes())
    }
}

/// Cache identity of a factory read back from bitcode.
///
/// # Source provenance (C++)
/// - `readInterpreterDSPFactoryFromBitcodeAux` (`interpreter_dsp_aux.cpp:141`):
///   `generateSHA1(bitcode)` over the whole `.fbc` text, not the key the header
///   happens to carry.
fn bitcode_factory_sha_key(bitcode: &str) -> String {
    ffi_common::sha1_hex(bitcode.as_bytes())
}

/// Deserialize one `.fbc` text and cache it under the digest of that text.
fn create_interp_factory_from_bitcode_text(
    bitcode: &str,
    error_msg: *mut c_char,
) -> *mut InterpreterDspFactory {
    let sha = bitcode_factory_sha_key(bitcode);
    let cached = cache_lookup(&sha);
    if !cached.is_null() {
        return cached;
    }
    let mut reader = BufReader::new(bitcode.as_bytes());
    match read_fbc_any(&mut reader) {
        Ok(mut factory) => {
            factory.set_sha_key(&sha);
            cache_insert(&sha, InterpreterDspFactory { inner: factory })
        }
        Err(e) => {
            unsafe { write_error(error_msg, &e.to_string()) };
            std::ptr::null_mut()
        }
    }
}

/// Compile a Faust source file to an interpreter factory via the compiler
/// facade using the transform fast-lane.
///
/// Respects `-double` in `argv`.
fn compile_factory_from_file_fastlane(
    path: &Path,
    argv: &[String],
) -> Result<FbcDspFactoryAny, String> {
    let parsed = parse_ffi_compile_args(argv)?;
    let (compiler, real_type) = compiler_from_argv(argv)?;
    let interp_options = codegen::backends::interp::InterpOptions {
        module_name: parsed.module_name.clone(),
        compile_options: Some(compile_options_json_string(
            Some("interp"),
            real_type == RealType::Float64,
        )),
        ..codegen::backends::interp::InterpOptions::default()
    };

    // `-I` dirs first, then the defaults: a `-I DIR` overrides an installed
    // library of the same name, as with the C++ compiler and the CLI.
    let search_paths = merge_import_search_paths(path, &parsed.search_paths);

    let fbc = compiler
        .compile_file_to_interp_with_lane(
            path,
            &search_paths,
            &interp_options,
            SignalFirLane::TransformFastLane,
        )
        .map_err(|e| summary_of(&e))?;
    compile_factory_from_fbc_text(&fbc)
}

/// Compile a Faust source string to an interpreter factory via the compiler
/// facade using the transform fast-lane.
///
/// Respects `-double` in `argv`.
fn compile_factory_from_string_fastlane(
    source_name: &str,
    source: &str,
    argv: &[String],
) -> Result<FbcDspFactoryAny, String> {
    let parsed = parse_ffi_compile_args(argv)?;
    let (compiler, real_type) = compiler_from_argv(argv)?;
    let interp_options = codegen::backends::interp::InterpOptions {
        module_name: parsed
            .module_name
            .clone()
            .or_else(|| Some(source_name.to_owned())),
        compile_options: Some(compile_options_json_string(
            Some("interp"),
            real_type == RealType::Float64,
        )),
        ..codegen::backends::interp::InterpOptions::default()
    };

    // Forward `-I` as import search paths, as the Cranelift string factory
    // does. `parsed.search_paths` already holds them; without passing them on,
    // only the built-in defaults are searched, so `import("stdfaust.lib")`
    // resolves while a project-local `library("mine.lib")` does not — and the
    // failure is deferred until the library is used, because an unused
    // `library(...)` binding is never loaded.
    let fbc = compiler
        .compile_source_to_interp_with_lane_and_search_paths(
            source_name,
            source,
            &interp_options,
            &parsed.search_paths,
            SignalFirLane::TransformFastLane,
        )
        .map_err(|e| summary_of(&e))?;
    compile_factory_from_fbc_text(&fbc)
}

/// Generate the bytecode of a program already lowered to FIR at `real_type`.
fn compile_factory_from_fir(
    name: &str,
    fir: &BoxFfiFirModule,
    real_type: RealType,
    argv: &[String],
) -> Result<FbcDspFactoryAny, String> {
    let double = real_type == RealType::Float64;
    let options = codegen::backends::interp::InterpOptions {
        module_name: parse_ffi_compile_args(argv)?
            .module_name
            .or_else(|| Some(name.to_owned())),
        compile_options: Some(compile_options_json_string(Some("interp"), double)),
        ..codegen::backends::interp::InterpOptions::default()
    };
    if double {
        generate_interp_module::<f64>(&fir.store, fir.module, &options)
            .map(FbcDspFactoryAny::Float64)
    } else {
        generate_interp_module::<f32>(&fir.store, fir.module, &options)
            .map(FbcDspFactoryAny::Float32)
    }
    .map_err(|e| e.to_string())
}

/// Parse in-memory `.fbc` text back into an owned factory of the appropriate
/// precision (auto-detected from the header).
fn compile_factory_from_fbc_text(fbc: &str) -> Result<FbcDspFactoryAny, String> {
    let mut cursor = std::io::Cursor::new(fbc.as_bytes());
    let mut factory = read_fbc_any(&mut cursor)?;
    // The compiler leaves `sha_key` empty ("not computed at this layer"), and
    // the factory cache coalesces entries by that key: with an empty key every
    // interpreter factory of the process would be the first one compiled. The
    // key is the digest of the bytecode text, which carries the program, its
    // name, its precision and its compile options.
    if factory.sha_key().is_empty() {
        let key = format!("interp:{}", ffi_common::sha1_hex(fbc.as_bytes()));
        match &mut factory {
            FbcDspFactoryAny::Float32(f) => f.sha_key = key,
            FbcDspFactoryAny::Float64(f) => f.sha_key = key,
        }
    }
    Ok(factory)
}

/// Decode the `argc`/`argv` pair from the C API into owned UTF-8 Rust strings.
///
/// # Safety
/// Each entry must be a valid null-terminated C string.
unsafe fn decode_c_argv(argc: i32, argv: *const *const c_char) -> Result<Vec<String>, String> {
    if argc <= 0 {
        return Ok(Vec::new());
    }
    unsafe { decode_c_argv_shared(argc, argv) }
}

/// Parse the FFI-supported subset of Faust CLI options.
fn parse_ffi_compile_args(argv: &[String]) -> Result<FfiCompileArgs, String> {
    parse_ffi_compile_args_shared(argv)
}

/// The compiler `argv` asks for, every option of [`CompileOptionArgs`]
/// applied, and its precision.
fn compiler_from_argv(argv: &[String]) -> Result<(FaustCompiler, RealType), String> {
    let options = CompileOptionArgs::from_argv(argv)?;
    Ok((options.apply(FaustCompiler::new()), options.real_type()))
}

// ── expand / generateAuxFiles ─────────────────────────────────────────────

/// Validate and expand a Faust DSP source file.
///
/// On success returns a heap-allocated C string (caller frees with
/// [`freeCMemory`]).  `sha_key` (if non-null, at least 64 bytes) receives a
/// hex digest of the source.
///
/// # Safety
/// - `filename` must be a valid null-terminated C string.
/// - `argv` must point to `argc` valid C strings (or null if `argc == 0`).
/// - `sha_key` may be null; if non-null it must reference at least 64 bytes.
/// - `error_msg` may be null; otherwise it must reference at least 4096 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn expandCInterpreterDSPFromFile(
    filename: *const c_char,
    argc: c_int,
    argv: *const *const c_char,
    sha_key: *mut c_char,
    error_msg: *mut c_char,
) -> *mut c_char {
    unsafe {
        let filename = match required_c_string_arg(filename, "filename") {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let args = match decode_c_argv(argc, argv) {
            Ok(a) => a,
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let source = match std::fs::read_to_string(&filename) {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &format!("cannot read '{filename}': {e}"));
                return std::ptr::null_mut();
            }
        };
        let compiler = FaustCompiler::new();
        let request = ExpandDspRequest {
            source_name: filename.to_owned(),
            source,
            args: args.join(" "),
        };
        match compiler.expand_dsp(&request) {
            Ok(expanded) => {
                write_sha_key(sha_key, &expanded);
                alloc_c_string(&expanded)
            }
            Err(e) => {
                write_error(error_msg, &service_summary_of(&e));
                std::ptr::null_mut()
            }
        }
    }
}

/// Validate and expand a Faust DSP source string.
///
/// On success returns a heap-allocated C string (caller frees with
/// [`freeCMemory`]).  `sha_key` (if non-null, at least 64 bytes) receives a
/// hex digest of the source.
///
/// # Safety
/// - `name_app` may be null; if non-null it must be a valid C string.
/// - `dsp_content` must be a valid null-terminated C string.
/// - `argv` must point to `argc` valid C strings (or null if `argc == 0`).
/// - `sha_key` may be null; if non-null it must reference at least 64 bytes.
/// - `error_msg` may be null; otherwise it must reference at least 4096 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn expandCInterpreterDSPFromString(
    name_app: *const c_char,
    dsp_content: *const c_char,
    argc: c_int,
    argv: *const *const c_char,
    sha_key: *mut c_char,
    error_msg: *mut c_char,
) -> *mut c_char {
    unsafe {
        let name_app = match optional_c_string_arg(name_app, "name_app") {
            Ok(Some(s)) if !s.is_empty() => s,
            Ok(_) => "FaustDSP".to_owned(),
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let source = match required_c_string_arg(dsp_content, "dsp_content") {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let args = match decode_c_argv(argc, argv) {
            Ok(a) => a,
            Err(e) => {
                write_error(error_msg, &e);
                return std::ptr::null_mut();
            }
        };
        let compiler = FaustCompiler::new();
        let request = ExpandDspRequest {
            source_name: name_app.to_owned(),
            source: source.to_owned(),
            args: args.join(" "),
        };
        match compiler.expand_dsp(&request) {
            Ok(expanded) => {
                write_sha_key(sha_key, &expanded);
                alloc_c_string(&expanded)
            }
            Err(e) => {
                write_error(error_msg, &service_summary_of(&e));
                std::ptr::null_mut()
            }
        }
    }
}

/// Generate auxiliary output files from a Faust DSP source file.
///
/// Output formats are selected by argv flags: -cpp, -c, -wasm, -json, -svg.
/// Output directory is taken from `-O <path>` (defaults to `.`).
/// Returns `true` on success.
///
/// # Safety
/// - `filename` must be a valid null-terminated C string.
/// - `argv` must point to `argc` valid C strings (or null if `argc == 0`).
/// - `error_msg` may be null; otherwise it must reference at least 4096 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn generateCInterpreterAuxFilesFromFile(
    filename: *const c_char,
    argc: c_int,
    argv: *const *const c_char,
    error_msg: *mut c_char,
) -> bool {
    unsafe {
        let filename = match required_c_string_arg(filename, "filename") {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &e);
                return false;
            }
        };
        let args = match decode_c_argv(argc, argv) {
            Ok(a) => a,
            Err(e) => {
                write_error(error_msg, &e);
                return false;
            }
        };
        let source = match std::fs::read_to_string(&filename) {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &format!("cannot read '{filename}': {e}"));
                return false;
            }
        };
        let compiler = FaustCompiler::new();
        let request = GenerateAuxFilesRequest {
            source_name: filename.to_owned(),
            source,
            args: args.join(" "),
            ..Default::default()
        };
        match compiler.generate_aux_files(&request) {
            Ok(artifacts) => write_aux_artifacts_to_disk(&artifacts, &args, error_msg),
            Err(e) => {
                write_error(error_msg, &service_summary_of(&e));
                false
            }
        }
    }
}

/// Generate auxiliary output files from a Faust DSP source string.
///
/// Output formats are selected by argv flags: -cpp, -c, -wasm, -json, -svg.
/// Output directory is taken from `-O <path>` (defaults to `.`).
/// Returns `true` on success.
///
/// # Safety
/// - `name_app` may be null; if non-null it must be a valid C string.
/// - `dsp_content` must be a valid null-terminated C string.
/// - `argv` must point to `argc` valid C strings (or null if `argc == 0`).
/// - `error_msg` may be null; otherwise it must reference at least 4096 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn generateCInterpreterAuxFilesFromString(
    name_app: *const c_char,
    dsp_content: *const c_char,
    argc: c_int,
    argv: *const *const c_char,
    error_msg: *mut c_char,
) -> bool {
    unsafe {
        let name_app = match optional_c_string_arg(name_app, "name_app") {
            Ok(Some(s)) if !s.is_empty() => s,
            Ok(_) => "FaustDSP".to_owned(),
            Err(e) => {
                write_error(error_msg, &e);
                return false;
            }
        };
        let source = match required_c_string_arg(dsp_content, "dsp_content") {
            Ok(s) => s,
            Err(e) => {
                write_error(error_msg, &e);
                return false;
            }
        };
        let args = match decode_c_argv(argc, argv) {
            Ok(a) => a,
            Err(e) => {
                write_error(error_msg, &e);
                return false;
            }
        };
        let compiler = FaustCompiler::new();
        let request = GenerateAuxFilesRequest {
            source_name: name_app.to_owned(),
            source: source.to_owned(),
            args: args.join(" "),
            ..Default::default()
        };
        match compiler.generate_aux_files(&request) {
            Ok(artifacts) => write_aux_artifacts_to_disk(&artifacts, &args, error_msg),
            Err(e) => {
                write_error(error_msg, &service_summary_of(&e));
                false
            }
        }
    }
}

/// Writes the SHA-1 key of `text` into `buf` (40 characters plus NUL).
///
/// Mirrors C++ `generateSHA1`, whose result the caller receives in the
/// 64-character buffer the libfaust C API documents. The buffer is larger than
/// the digest; the extra room is not filled, exactly as in C++.
unsafe fn write_sha_key(buf: *mut c_char, text: &str) {
    if buf.is_null() {
        return;
    }
    let hash = ffi_common::sha1_hex(text.as_bytes());
    let bytes = hash.as_bytes();
    let len = bytes.len().min(63);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, buf, len);
        *buf.add(len) = 0;
    }
}

/// Writes `artifacts` to the directory extracted from `-O <path>` in `argv`.
unsafe fn write_aux_artifacts_to_disk(
    artifacts: &[AuxFileArtifact],
    argv: &[String],
    error_msg: *mut c_char,
) -> bool {
    let out_dir = extract_output_dir(argv);
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        unsafe { write_error(error_msg, &format!("cannot create output dir: {e}")) };
        return false;
    }
    for artifact in artifacts {
        let dest = out_dir.join(&artifact.path);
        if let Err(e) = std::fs::write(&dest, &artifact.content) {
            unsafe { write_error(error_msg, &format!("cannot write {}: {e}", dest.display())) };
            return false;
        }
    }
    true
}

/// Extracts the value of `-O <path>` from `argv`, defaulting to `.`.
fn extract_output_dir(argv: &[String]) -> PathBuf {
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "-O"
            && let Some(p) = argv.get(i + 1)
        {
            return PathBuf::from(p);
        }
        i += 1;
    }
    PathBuf::from(".")
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, CString, c_char};

    use super::{
        clearCInterpreterForeignFunctions, compile_factory_from_string_fastlane,
        createCInterpreterDSPFactoryFromString, deleteAllCInterpreterDSPFactories,
        deleteCInterpreterDSPFactory, freeCMemory, getCInterpreterDSPFactoryFromSHAKey,
        parse_ffi_compile_args, readCInterpreterDSPFactoryFromBitcode,
        registerCInterpreterForeignFunction, registerCInterpreterForeignFunctionWithSignature,
        unregisterCInterpreterForeignFunction, writeCInterpreterDSPFactoryToBitcode,
    };
    use crate::instance::createCInterpreterDSPInstance;
    use crate::types::{FbcDspFactoryAny, InterpreterDspFactory};

    /// Caches one directly built factory under its own bytecode identity.
    ///
    /// Tests must not insert under a constant key: the cache coalesces equal
    /// keys, which is exactly what `two_different_sources_get_two_cache_entries`
    /// pins for the production paths.
    fn cache_test_factory(mut factory: FbcDspFactoryAny) -> *mut InterpreterDspFactory {
        let mut bitcode: Vec<u8> = Vec::new();
        crate::types::write_fbc_any(&factory, &mut bitcode).expect("serialize test factory");
        let sha = super::bitcode_factory_sha_key(&String::from_utf8_lossy(&bitcode));
        factory.set_sha_key(&sha);
        crate::cache::cache_insert(&sha, InterpreterDspFactory { inner: factory })
    }

    extern "C" fn ffi_interp_test_gain(x: f32) -> f32 {
        x * 2.0
    }

    /// The shape of `jn(int, float)`.
    extern "C" fn ffi_interp_test_jn(n: i32, x: f32) -> f32 {
        n as f32 * 100.0 + x
    }

    extern "C" fn ffi_interp_typed_twice_d(x: f64) -> f64 {
        2.0 * x + 0.25
    }

    extern "C" fn ffi_interp_typed_mix_d(n: i32, a: f64) -> f64 {
        f64::from(n) + 10.0 * a
    }

    fn register_typed(name: &std::ffi::CStr, f: *const (), signature: &std::ffi::CStr) -> bool {
        unsafe {
            registerCInterpreterForeignFunctionWithSignature(
                name.as_ptr(),
                f.cast_mut().cast(),
                signature.as_ptr(),
            )
        }
    }

    /// The first output over 4 frames of a single-precision program with one
    /// input held at 0.5.
    fn render_first_output(name: &str, source: &str) -> Vec<f32> {
        use crate::instance::{
            computeCInterpreterDSPInstance, createCInterpreterDSPInstance,
            deleteCInterpreterDSPInstance, initCInterpreterDSPInstance,
        };
        let factory = compile_factory_from_string_fastlane(name, source, &[])
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        let factory_ptr = cache_test_factory(factory);
        let dsp = unsafe { createCInterpreterDSPInstance(factory_ptr) };
        assert!(!dsp.is_null(), "instance creation must succeed");
        unsafe { initCInterpreterDSPInstance(dsp, 44100) };
        let input = [0.5_f32; 4];
        let mut output = vec![0.0_f32; 4];
        let mut inputs = [input.as_ptr().cast_mut()];
        let mut outputs = [output.as_mut_ptr()];
        unsafe {
            computeCInterpreterDSPInstance(dsp, 4, inputs.as_mut_ptr(), outputs.as_mut_ptr());
            deleteCInterpreterDSPInstance(dsp);
        }
        assert!(unsafe { deleteCInterpreterDSPFactory(factory_ptr) });
        output
    }

    /// A host function registered with its signature gets its arguments and
    /// result converted: a `double` function declared `float`, an `int`
    /// parameter given a real.
    #[test]
    fn a_typed_host_function_is_called_with_its_signature() {
        let _guard = crate::test_serial_guard();
        clearCInterpreterForeignFunctions();
        assert!(register_typed(
            c"ffi_interp_typed_twice_d",
            ffi_interp_typed_twice_d as *const (),
            c"double(double)"
        ));
        assert!(register_typed(
            c"ffi_interp_typed_mix_d",
            ffi_interp_typed_mix_d as *const (),
            c"double ffi_interp_typed_mix_d(int, double)"
        ));
        assert_eq!(
            render_first_output(
                "Typed",
                "f = ffunction(float ffi_interp_typed_twice_d(float), \"t.h\", \"\");\nprocess = f;\n"
            ),
            [1.25; 4]
        );
        assert_eq!(
            render_first_output(
                "TypedMix",
                "f = ffunction(float ffi_interp_typed_mix_d(float, float), \"t.h\", \"\");\n\
                 process = f(2.7);\n"
            ),
            [7.0; 4]
        );
        clearCInterpreterForeignFunctions();
    }

    #[test]
    fn a_typed_host_function_declared_with_another_shape_is_refused() {
        let _guard = crate::test_serial_guard();
        clearCInterpreterForeignFunctions();
        assert!(register_typed(
            c"ffi_interp_typed_twice_d",
            ffi_interp_typed_twice_d as *const (),
            c"double(double)"
        ));
        for (declaration, call) in [
            (
                "float ffi_interp_typed_twice_d(float, float)",
                "2 arguments and a `float` result",
            ),
            (
                "int ffi_interp_typed_twice_d(float)",
                "1 argument and an `int` result",
            ),
        ] {
            let source = format!("f = ffunction({declaration}, \"t.h\", \"\");\nprocess = f;\n");
            let Err(error) = compile_factory_from_string_fastlane("TypedShape", &source, &[])
            else {
                panic!("{declaration} compiled");
            };
            assert!(
                error.contains(&format!(
                    "`ffi_interp_typed_twice_d` does not have the signature of the host function \
                     registered under that name, `double ffi_interp_typed_twice_d(double)`: the \
                     call has {call}; declare it `float ffi_interp_typed_twice_d(float)`"
                )),
                "{error}"
            );
        }
        for signature in [c"float(long)", c"float(float", c"double other(double)"] {
            assert!(!register_typed(
                c"ffi_interp_typed_bad",
                ffi_interp_typed_twice_d as *const (),
                signature
            ));
        }
        clearCInterpreterForeignFunctions();
    }

    /// A registered signature changes the bytecode, so it is in the cache
    /// key; without one, the key is the libfaust one.
    #[test]
    fn a_registered_signature_is_in_the_source_key() {
        let _guard = crate::test_serial_guard();
        clearCInterpreterForeignFunctions();
        let key = || super::source_factory_sha_key("interp_key_parity", "process = _;", &[]);
        let libfaust = "A3EC7200AD53D7395A75B098F9B2C542393EA3CC";
        unsafe {
            registerCInterpreterForeignFunction(
                c"ffi_interp_typed_twice_d".as_ptr(),
                (ffi_interp_typed_twice_d as *const ()).cast_mut().cast(),
            );
        }
        assert_eq!(key(), libfaust);
        assert!(register_typed(
            c"ffi_interp_typed_twice_d",
            ffi_interp_typed_twice_d as *const (),
            c"double(double)"
        ));
        let typed = key();
        assert_ne!(typed, libfaust);
        assert!(register_typed(
            c"ffi_interp_typed_twice_d",
            ffi_interp_typed_twice_d as *const (),
            c"float(float)"
        ));
        assert_ne!(key(), typed);
        clearCInterpreterForeignFunctions();
        assert_eq!(key(), libfaust);
    }

    /// `name(args)` computed by the system's C math library.
    fn libm(name: &str, args: &[foreign_call::Value]) -> f32 {
        let function = foreign_call::libm_function(name).expect(name).function;
        match foreign_call::invoke(function.address(), function.ret(), args) {
            Some(foreign_call::Value::Float32(x)) => x,
            Some(foreign_call::Value::Float64(x)) => x as f32,
            other => panic!("{name}: {other:?}"),
        }
    }

    extern "C" fn ffi_interp_host_cbrtf(_: f32) -> f32 {
        42.0
    }

    /// The `maths.lib` declarations the interpreter has no opcode for call
    /// the system's C math library, with the checks and conversions of a
    /// typed registration; a host registration replaces one.
    #[test]
    fn a_c_math_library_function_is_called_by_the_interpreter() {
        use foreign_call::Value::{Float32 as F, Float64 as D, Int32 as I};
        let _guard = crate::test_serial_guard();
        clearCInterpreterForeignFunctions();
        let program = |declaration: &str, process: &str| {
            format!("f = ffunction({declaration}, <math.h>, \"\");\nprocess = {process};\n")
        };
        for (declaration, process, expected) in [
            (
                "float cbrtf|cbrt|cbrtl (float)",
                "f(8.5)",
                libm("cbrtf", &[F(8.5)]),
            ),
            (
                "float hypotf|hypot|hypotl (float, float)",
                "f(2.5, 4.5)",
                libm("hypotf", &[F(2.5), F(4.5)]),
            ),
            ("float ldexpf|ldexp|ldexpl (float, int)", "f(1.5, 3)", 12.0),
            ("int ilogbf|ilogb|ilogbl (float)", "f(10)", 3.0),
            ("float j0(float)", "f(1.5)", libm("j0", &[D(1.5)])),
            (
                "float jn(int, float)",
                "f(2, 1.5)",
                libm("jn", &[I(2), D(1.5)]),
            ),
        ] {
            assert_eq!(
                render_first_output("Libm", &program(declaration, process)),
                [expected; 4],
                "{declaration}"
            );
        }
        let Err(error) = compile_factory_from_string_fastlane(
            "LibmShape",
            &program("int cbrtf(float)", "f(8)"),
            &[],
        ) else {
            panic!("`int cbrtf(float)` compiled");
        };
        assert!(
            error.contains(
                "`cbrtf` does not have the signature of the C math library function \
                 `float cbrtf(float)`: the call has 1 argument and an `int` result"
            ),
            "{error}"
        );
        unsafe {
            registerCInterpreterForeignFunction(
                c"cbrtf".as_ptr(),
                (ffi_interp_host_cbrtf as *const ()).cast_mut().cast(),
            );
        }
        assert_eq!(
            render_first_output("LibmHost", &program("float cbrtf(float)", "f(8)")),
            [42.0; 4]
        );
        clearCInterpreterForeignFunctions();
    }

    /// Three mixed arguments, as `jn` and `ldexp` together.
    extern "C" fn ffi_interp_test_mix(x: f32, e: i32, y: f32) -> f32 {
        x * e as f32 + y
    }

    #[test]
    fn parse_ffi_compile_args_accepts_i_cn_and_double() {
        let argv = vec![
            "-I".to_owned(),
            "lib1".to_owned(),
            "-I".to_owned(),
            "lib2".to_owned(),
            "-cn".to_owned(),
            "MyDSP".to_owned(),
            "-double".to_owned(),
        ];
        let parsed = parse_ffi_compile_args(&argv).expect("ffi args should parse");
        // search order: the last -I first, as in C++
        assert_eq!(
            parsed.search_paths,
            [
                std::path::PathBuf::from("lib2"),
                std::path::PathBuf::from("lib1")
            ]
        );
        assert_eq!(parsed.module_name.as_deref(), Some("MyDSP"));
        // `-double` is a compile option, read from the same argv
        let (_, real_type) =
            super::compiler_from_argv(&argv).expect("compile options should parse");
        assert_eq!(real_type, compiler::RealType::Float64);
    }

    #[test]
    fn the_compile_options_of_the_argv_reach_the_interp_compiler() {
        let compile = |argv: &[&str]| {
            let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
            compile_factory_from_string_fastlane("Options", "process = 1; other = 2, 3;", &argv)
                .expect("the program compiles")
        };
        // `-pn` picks the entry point, `-double` the precision; each used to
        // be dropped on the way to the interp compiler
        assert_eq!(compile(&[]).num_outputs(), 1);
        assert_eq!(compile(&["-pn", "other"]).num_outputs(), 2);
        assert!(compile(&["-double"]).is_double());
        let refused = compile_factory_from_string_fastlane(
            "Options",
            "process = 1;",
            &["-ss".to_owned(), "abc".to_owned()],
        );
        assert!(refused.is_err(), "a malformed -ss was accepted");
    }

    #[test]
    fn create_factory_from_string_float_wires_interp_fastlane() {
        let factory = compile_factory_from_string_fastlane(
            "UnitTestDSP",
            "process = _;",
            &["-cn".to_owned(), "UnitTestDSP".to_owned()],
        )
        .expect("fast-lane interp float compilation should succeed");
        assert_eq!(factory.num_inputs(), 1);
        assert_eq!(factory.num_outputs(), 1);
        assert_eq!(factory.name(), "UnitTestDSP");
        assert!(!factory.is_double());
    }

    #[test]
    fn create_factory_from_string_double_produces_double_factory() {
        let factory = compile_factory_from_string_fastlane(
            "UnitTestDSPDouble",
            "process = _;",
            &[
                "-cn".to_owned(),
                "UnitTestDSPDouble".to_owned(),
                "-double".to_owned(),
            ],
        )
        .expect("fast-lane interp double compilation should succeed");
        assert_eq!(factory.num_inputs(), 1);
        assert_eq!(factory.num_outputs(), 1);
        assert_eq!(factory.name(), "UnitTestDSPDouble");
        assert!(factory.is_double(), "expected double factory");
    }

    /// Verify that an f32 factory can actually execute and produce non-zero
    /// audio output.  Uses `process = _;` (passthrough) and feeds a non-zero
    /// f32 buffer; all output samples must be non-zero.
    #[test]
    fn float_factory_execute_produces_nonzero_output() {
        let _guard = crate::test_serial_guard();
        use crate::instance::{
            computeCInterpreterDSPInstance, createCInterpreterDSPInstance,
            deleteCInterpreterDSPInstance, initCInterpreterDSPInstance,
        };
        let factory_any = compile_factory_from_string_fastlane(
            "ExecFloat",
            "process = _;",
            &["-cn".to_owned(), "ExecFloat".to_owned()],
        )
        .expect("float passthrough compilation should succeed");

        assert!(!factory_any.is_double(), "must be an f32 factory");

        let factory_ptr = cache_test_factory(factory_any);
        let dsp = unsafe { createCInterpreterDSPInstance(factory_ptr) };
        assert!(!dsp.is_null(), "instance creation must succeed");

        unsafe { initCInterpreterDSPInstance(dsp, 44100) };

        // Prepare input buffer with non-zero samples and zeroed output buffer.
        const FRAMES: usize = 64;
        let input_data: Vec<f32> = (0..FRAMES).map(|i| (i as f32) * 0.01 + 0.1).collect();
        let mut output_data = vec![0.0_f32; FRAMES];

        let mut input_ptr: *mut f32 = input_data.as_ptr() as *mut f32;
        let mut output_ptr: *mut f32 = output_data.as_mut_ptr();

        unsafe {
            computeCInterpreterDSPInstance(
                dsp,
                FRAMES as i32,
                &mut input_ptr as *mut *mut f32,
                &mut output_ptr as *mut *mut f32,
            );
        }

        // For a passthrough DSP the output must exactly equal the input.
        // All values should be non-zero (input starts at 0.1).
        let all_nonzero = output_data.iter().all(|&s| s.abs() > 1e-6);
        assert!(
            all_nonzero,
            "float passthrough produced silence: first samples = {:?}",
            &output_data[..8]
        );

        // Cleanup.
        unsafe { deleteCInterpreterDSPInstance(dsp) };
        assert!(unsafe { deleteCInterpreterDSPFactory(factory_ptr) });
    }

    /// Verify that a f64 factory can actually execute and produce non-zero
    /// audio output.  Uses `process = _;` (passthrough) and feeds a constant
    /// non-zero f32 buffer; the output must round-trip correctly through the
    /// f32→f64→f32 conversion path.
    #[test]
    fn double_factory_execute_produces_nonzero_output() {
        let _guard = crate::test_serial_guard();
        use crate::instance::{
            computeCInterpreterDSPInstance, createCInterpreterDSPInstance,
            deleteCInterpreterDSPInstance, initCInterpreterDSPInstance,
        };
        let factory_any = compile_factory_from_string_fastlane(
            "ExecDouble",
            "process = _;",
            &[
                "-cn".to_owned(),
                "ExecDouble".to_owned(),
                "-double".to_owned(),
            ],
        )
        .expect("double passthrough compilation should succeed");

        assert!(factory_any.is_double(), "must be a double factory");

        let factory_ptr = cache_test_factory(factory_any);
        let dsp = unsafe { createCInterpreterDSPInstance(factory_ptr) };
        assert!(!dsp.is_null(), "instance creation must succeed");

        unsafe { initCInterpreterDSPInstance(dsp, 44100) };

        // Prepare input buffer with non-zero samples and zeroed output buffer.
        const FRAMES: usize = 64;
        let input_data: Vec<f32> = (0..FRAMES).map(|i| (i as f32) * 0.01 + 0.1).collect();
        let mut output_data = vec![0.0_f32; FRAMES];

        let mut input_ptr: *mut f32 = input_data.as_ptr() as *mut f32;
        let mut output_ptr: *mut f32 = output_data.as_mut_ptr();

        unsafe {
            computeCInterpreterDSPInstance(
                dsp,
                FRAMES as i32,
                &mut input_ptr as *mut *mut f32,
                &mut output_ptr as *mut *mut f32,
            );
        }

        // For a passthrough DSP the output must match the input after f32→f64→f32.
        // All values should be non-zero (input starts at 0.1).
        let all_nonzero = output_data.iter().all(|&s| s.abs() > 1e-6);
        assert!(
            all_nonzero,
            "double passthrough produced silence: first samples = {:?}",
            &output_data[..8]
        );

        // Cleanup.
        unsafe { deleteCInterpreterDSPInstance(dsp) };
        assert!(unsafe { deleteCInterpreterDSPFactory(factory_ptr) });
    }

    #[test]
    fn registered_foreign_function_executes_in_interp_ffi() {
        let _guard = crate::test_serial_guard();
        use crate::instance::{
            computeCInterpreterDSPInstance, createCInterpreterDSPInstance,
            deleteCInterpreterDSPInstance, initCInterpreterDSPInstance,
        };
        clearCInterpreterForeignFunctions();
        unsafe {
            registerCInterpreterForeignFunction(
                c"ffi_interp_test_gain".as_ptr(),
                (ffi_interp_test_gain as *const ()).cast_mut().cast(),
            );
        }

        let factory_any = compile_factory_from_string_fastlane(
            "ExecForeign",
            "process = ffunction(float ffi_interp_test_gain(float), <math.h>, \"\");",
            &["-cn".to_owned(), "ExecForeign".to_owned()],
        )
        .expect("interp ffunction compilation should succeed once registered");

        let factory_ptr = cache_test_factory(factory_any);
        let dsp = unsafe { createCInterpreterDSPInstance(factory_ptr) };
        assert!(!dsp.is_null(), "instance creation must succeed");

        unsafe { initCInterpreterDSPInstance(dsp, 44100) };

        const FRAMES: usize = 16;
        let input_data = [0.5_f32; FRAMES];
        let mut output_data = vec![0.0_f32; FRAMES];

        let mut input_ptr: *mut f32 = input_data.as_ptr() as *mut f32;
        let mut output_ptr: *mut f32 = output_data.as_mut_ptr();

        unsafe {
            computeCInterpreterDSPInstance(
                dsp,
                FRAMES as i32,
                &mut input_ptr as *mut *mut f32,
                &mut output_ptr as *mut *mut f32,
            );
        }

        assert!(
            output_data
                .iter()
                .all(|&sample| (sample - 1.0).abs() < 1e-6)
        );

        unsafe {
            unregisterCInterpreterForeignFunction(c"ffi_interp_test_gain".as_ptr());
        }
        clearCInterpreterForeignFunctions();
        unsafe { deleteCInterpreterDSPInstance(dsp) };
        assert!(unsafe { deleteCInterpreterDSPFactory(factory_ptr) });
    }

    /// A host function of mixed argument types is called: `foreign_call`
    /// enumerated the homogeneous signatures of up to two arguments only, so
    /// `jn(int, float)`, `ldexp(float, int)` and their kind failed to compile
    /// ("outside the interpreter foreign-call ABI").
    #[test]
    fn a_mixed_signature_foreign_function_executes_in_interp_ffi() {
        let _guard = crate::test_serial_guard();
        use crate::instance::{
            computeCInterpreterDSPInstance, createCInterpreterDSPInstance,
            deleteCInterpreterDSPInstance, initCInterpreterDSPInstance,
        };
        clearCInterpreterForeignFunctions();
        unsafe {
            registerCInterpreterForeignFunction(
                c"ffi_interp_test_jn".as_ptr(),
                (ffi_interp_test_jn as *const ()).cast_mut().cast(),
            );
            registerCInterpreterForeignFunction(
                c"ffi_interp_test_mix".as_ptr(),
                (ffi_interp_test_mix as *const ()).cast_mut().cast(),
            );
        }
        let factory_any = compile_factory_from_string_fastlane(
            "ExecMixed",
            "jn = ffunction(float ffi_interp_test_jn(int, float), \"t.h\", \"\");\n\
             mix = ffunction(float ffi_interp_test_mix(float, int, float), \"t.h\", \"\");\n\
             process = _ <: jn(2), mix(_, 3, 0.25);\n",
            &["-cn".to_owned(), "ExecMixed".to_owned()],
        )
        .expect("a mixed signature compiles");
        let factory_ptr = cache_test_factory(factory_any);
        let dsp = unsafe { createCInterpreterDSPInstance(factory_ptr) };
        assert!(!dsp.is_null(), "instance creation must succeed");
        unsafe { initCInterpreterDSPInstance(dsp, 44100) };

        const FRAMES: usize = 4;
        let input_data = [0.5_f32; FRAMES];
        let mut jn_out = vec![0.0_f32; FRAMES];
        let mut mix_out = vec![0.0_f32; FRAMES];
        let mut inputs = [input_data.as_ptr().cast_mut()];
        let mut outputs = [jn_out.as_mut_ptr(), mix_out.as_mut_ptr()];
        unsafe {
            computeCInterpreterDSPInstance(
                dsp,
                FRAMES as i32,
                inputs.as_mut_ptr(),
                outputs.as_mut_ptr(),
            );
        }
        assert_eq!(jn_out, [200.5; FRAMES]);
        assert_eq!(mix_out, [1.75; FRAMES]);

        clearCInterpreterForeignFunctions();
        unsafe { deleteCInterpreterDSPInstance(dsp) };
        assert!(unsafe { deleteCInterpreterDSPFactory(factory_ptr) });
    }

    /// Two different programs alive at once are two factories. Their cache
    /// key used to be the empty `sha_key` the compiler leaves, so the second
    /// `create` coalesced onto the first program's entry and returned it.
    #[test]
    fn different_programs_get_different_factories() {
        let _guard = crate::test_serial_guard();
        let mut error = [0 as c_char; 4096];
        let mut create = |name: &std::ffi::CStr, source: &std::ffi::CStr| unsafe {
            createCInterpreterDSPFactoryFromString(
                name.as_ptr(),
                source.as_ptr(),
                0,
                std::ptr::null(),
                error.as_mut_ptr(),
            )
        };
        let mono = create(c"interp_distinct_mono", c"process = _;");
        let stereo = create(c"interp_distinct_stereo", c"process = _, _;");
        assert!(!mono.is_null() && !stereo.is_null());
        assert_ne!(mono, stereo, "two programs must not share one cache entry");
        unsafe {
            assert_eq!((*mono).inner.num_outputs(), 1);
            assert_eq!((*stereo).inner.num_outputs(), 2);
            assert_ne!((*mono).inner.sha_key(), (*stereo).inner.sha_key());
            assert!(!(*mono).inner.sha_key().is_empty());
        }
        // the same program again is the same entry, as the C++ API promises
        let mono_again = create(c"interp_distinct_mono", c"process = _;");
        assert_eq!(mono_again, mono);
        unsafe {
            assert!(!deleteCInterpreterDSPFactory(mono_again)); // still referenced once
            assert!(deleteCInterpreterDSPFactory(mono));
            assert!(deleteCInterpreterDSPFactory(stereo));
        }
    }

    #[test]
    fn factory_cache_lifecycle_matches_reference_counted_cpp_contract() {
        let _guard = crate::test_serial_guard();
        let name = c"interp_factory_lifecycle";
        let source = c"process = _;";
        let mut error = [0 as c_char; 4096];

        let mut create = || unsafe {
            createCInterpreterDSPFactoryFromString(
                name.as_ptr(),
                source.as_ptr(),
                0,
                std::ptr::null(),
                error.as_mut_ptr(),
            )
        };
        let first = create();
        let repeated = create();
        assert!(!first.is_null());
        assert_eq!(repeated, first);

        let sha = unsafe { (*first).inner.sha_key().to_owned() };
        let sha = CString::new(sha).unwrap();
        let looked_up = unsafe { getCInterpreterDSPFactoryFromSHAKey(sha.as_ptr()) };
        assert_eq!(looked_up, first);

        let instance = unsafe { createCInterpreterDSPInstance(first) };
        assert!(!instance.is_null());

        unsafe {
            assert!(!deleteCInterpreterDSPFactory(repeated));
            assert!(!deleteCInterpreterDSPFactory(looked_up));
            assert!(deleteCInterpreterDSPFactory(first));
            assert!(getCInterpreterDSPFactoryFromSHAKey(sha.as_ptr()).is_null());
        }
        // `instance` was owned by the cache and became invalid on final release.
    }

    #[test]
    fn two_different_sources_get_two_cache_entries() {
        let _guard = crate::test_serial_guard();
        let mut error = [0 as c_char; 4096];
        let mut create = |name: &CStr, source: &CStr| unsafe {
            createCInterpreterDSPFactoryFromString(
                name.as_ptr(),
                source.as_ptr(),
                0,
                std::ptr::null(),
                error.as_mut_ptr(),
            )
        };

        let mono = create(c"interp_two_sources_mono", c"process = _;");
        let stereo = create(c"interp_two_sources_stereo", c"process = _, _;");
        assert!(!mono.is_null() && !stereo.is_null());
        assert_ne!(mono, stereo, "distinct programs must not share one entry");
        assert_eq!(unsafe { (*mono).inner.num_outputs() }, 1);
        assert_eq!(unsafe { (*stereo).inner.num_outputs() }, 2);

        let mono_sha = unsafe { (*mono).inner.sha_key().to_owned() };
        let stereo_sha = unsafe { (*stereo).inner.sha_key().to_owned() };
        assert!(!mono_sha.is_empty(), "a cached factory carries its key");
        assert_ne!(mono_sha, stereo_sha);

        let mono_key = CString::new(mono_sha).unwrap();
        let stereo_key = CString::new(stereo_sha).unwrap();
        assert_eq!(
            unsafe { getCInterpreterDSPFactoryFromSHAKey(mono_key.as_ptr()) },
            mono
        );
        assert_eq!(
            unsafe { getCInterpreterDSPFactoryFromSHAKey(stereo_key.as_ptr()) },
            stereo
        );

        deleteAllCInterpreterDSPFactories();
    }

    #[test]
    fn precision_and_option_order_decide_cache_identity() {
        let _guard = crate::test_serial_guard();
        let mut error = [0 as c_char; 4096];
        let name = c"interp_key_options";
        let source = c"process = _ * hslider(\"g\", 0.5, 0, 1, 0.01);";
        let create = |args: &[&CStr], error: &mut [c_char; 4096]| {
            let argv: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
            unsafe {
                createCInterpreterDSPFactoryFromString(
                    name.as_ptr(),
                    source.as_ptr(),
                    argv.len() as i32,
                    if argv.is_empty() {
                        std::ptr::null()
                    } else {
                        argv.as_ptr()
                    },
                    error.as_mut_ptr(),
                )
            }
        };

        let single = create(&[], &mut error);
        let double = create(&[c"-double"], &mut error);
        assert!(!single.is_null() && !double.is_null());
        assert_ne!(single, double, "precision belongs to the cache identity");
        assert!(!unsafe { (*single).inner.is_double() });
        assert!(unsafe { (*double).inner.is_double() });

        // Normalized options: the same request written in another order is the
        // same entry, as in C++ `reorganizeCompilationOptions`.
        let ordered = create(&[c"-double", c"-mcd", c"16"], &mut error);
        let shuffled = create(&[c"-mcd", c"16", c"-double"], &mut error);
        assert_eq!(ordered, shuffled);

        let sha = unsafe { (*single).inner.sha_key().to_owned() };
        assert_eq!(sha.len(), 40, "SHA-1 hex digest");
        assert!(
            sha.chars()
                .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase()),
            "libfaust writes its keys in uppercase hex: {sha}"
        );

        deleteAllCInterpreterDSPFactories();
    }

    #[test]
    fn a_source_key_is_the_digest_libfaust_computes() {
        let _guard = crate::test_serial_guard();
        // C++ `sha1FromDSP` (`dsp_aux.cpp:216`) hashes
        // `name_app + dsp_content + quote(reorganizeCompilationOptions(argv))`.
        // The two digests below were produced outside this code base from that
        // formula, so a change of key shape is caught here rather than by a
        // host that can no longer find its factory.
        assert_eq!(
            super::source_factory_sha_key("interp_key_parity", "process = _;", &[]),
            "A3EC7200AD53D7395A75B098F9B2C542393EA3CC"
        );
        assert_eq!(
            super::source_factory_sha_key(
                "interp_key_parity",
                "process = _;",
                &["-double".to_owned()]
            ),
            "D4912D5E1F4E80FADD19D4DACA522ACAA1E28686"
        );
    }

    #[test]
    fn a_bitcode_factory_is_keyed_by_the_digest_of_its_bitcode() {
        let _guard = crate::test_serial_guard();
        let mut error = [0 as c_char; 4096];
        let source = unsafe {
            createCInterpreterDSPFactoryFromString(
                c"interp_bitcode_key".as_ptr(),
                c"process = _ + 1.0;".as_ptr(),
                0,
                std::ptr::null(),
                error.as_mut_ptr(),
            )
        };
        assert!(!source.is_null());

        let bitcode = unsafe { writeCInterpreterDSPFactoryToBitcode(source) };
        assert!(!bitcode.is_null());
        let text = unsafe { CStr::from_ptr(bitcode) }
            .to_str()
            .unwrap()
            .to_owned();

        let first = unsafe { readCInterpreterDSPFactoryFromBitcode(bitcode, error.as_mut_ptr()) };
        let second = unsafe { readCInterpreterDSPFactoryFromBitcode(bitcode, error.as_mut_ptr()) };
        assert!(!first.is_null());
        assert_eq!(first, second, "one entry per bitcode text");
        assert_eq!(
            unsafe { (*first).inner.sha_key() },
            super::bitcode_factory_sha_key(&text)
        );

        let key = CString::new(unsafe { (*first).inner.sha_key() }).unwrap();
        assert_eq!(
            unsafe { getCInterpreterDSPFactoryFromSHAKey(key.as_ptr()) },
            first
        );

        unsafe { freeCMemory(bitcode.cast()) };
        deleteAllCInterpreterDSPFactories();
    }

    #[test]
    fn delete_all_factories_invalidates_references_and_instances() {
        let _guard = crate::test_serial_guard();
        let name = c"interp_factory_clear";
        let source = c"process = _;";
        let mut error = [0 as c_char; 4096];
        let factory = unsafe {
            createCInterpreterDSPFactoryFromString(
                name.as_ptr(),
                source.as_ptr(),
                0,
                std::ptr::null(),
                error.as_mut_ptr(),
            )
        };
        assert!(!factory.is_null());
        let sha = unsafe { CString::new((*factory).inner.sha_key()).unwrap() };
        let looked_up = unsafe { getCInterpreterDSPFactoryFromSHAKey(sha.as_ptr()) };
        assert_eq!(looked_up, factory);
        let instance = unsafe { createCInterpreterDSPInstance(factory) };
        assert!(!instance.is_null());

        deleteAllCInterpreterDSPFactories();
        assert!(unsafe { getCInterpreterDSPFactoryFromSHAKey(sha.as_ptr()) }.is_null());
        // `factory`, `looked_up`, and `instance` were all invalidated by clear.
    }

    #[test]
    fn cpp_header_exposes_interpreter_foreign_function_api() {
        let header = std::fs::read_to_string(format!(
            "{}/include/interpreter-dsp.h",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("interpreter C++ header should be readable");

        assert!(
            header.contains(
                "void registerCInterpreterForeignFunction(const char* name, void* fn_ptr);"
            )
        );
        assert!(header.contains("void unregisterCInterpreterForeignFunction(const char* name);"));
        assert!(header.contains("inline bool registerInterpreterForeignFunction("));
        assert!(header.contains("bool registerCInterpreterForeignFunctionWithSignature("));
        assert!(
            include_str!("../include/interpreter-dsp-c.h")
                .contains("bool registerCInterpreterForeignFunctionWithSignature(")
        );
        assert!(header.contains("void clearCInterpreterForeignFunctions(void);"));
        assert!(header.contains("inline void registerInterpreterForeignFunction("));
        assert!(
            header.contains(
                "inline void unregisterInterpreterForeignFunction(const std::string& name)"
            )
        );
        assert!(header.contains("inline void clearInterpreterForeignFunctions()"));
    }
}
