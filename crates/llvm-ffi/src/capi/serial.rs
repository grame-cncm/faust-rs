//! Serialization functions of `llvm-dsp-c.h` (phase L4).
//!
//! C++ provenance: `llvm_dsp_aux.cpp` (`readDSPFactoryFromMachineAux`,
//! `writeDSPFactoryToMachineAux`, the C wrappers) and
//! `llvm_dynamic_dsp_aux.cpp` (`readDSPFactoryFromBitcodeAux`,
//! `readDSPFactoryFromIRAux`, the bitcode and IR writers).
//!
//! As in C++: the bitcode and machine code strings are base64, the files hold
//! the raw bytes; the IR string and file hold the text. A factory read back
//! is keyed by the SHA-1 of what was read (after base64 decoding), and the
//! cache returns the existing factory, with one more reference, when the
//! same code is read twice. `target` must be empty or the host target
//! ([`super::host_target`]): this backend does not cross-compile, so a
//! writer refuses another target (C++ recompiles for it) and returns null
//! or `false`.

use std::ffi::{c_char, c_int};
use std::path::Path;

use ffi_common::{alloc_c_string, optional_c_string_arg, required_c_string_arg};

use super::{CFactory, cache_lookup, foreign_functions, host_target, opt_level, write_error};
use crate::LlvmError;
use crate::dsp::LlvmCompileOptions;
use crate::manifest::ApiManifest;
use crate::serial::{
    Serialized, from_base64, read, to_base64, write_bitcode_with, write_ir_with, write_object_with,
};

/// The C API fields a written factory carries.
fn api_of(factory: &CFactory) -> ApiManifest {
    ApiManifest {
        name: factory.name.clone(),
        dsp_code: factory.dsp_code.clone(),
        compile_options: factory.compile_options.clone(),
        json: factory.json.clone(),
        meta: factory.meta.clone(),
    }
}

/// Checks that `target` is empty or the host's.
fn check_target(target: &str) -> Result<(), String> {
    let host = host_target();
    if target.is_empty() || target == host {
        Ok(())
    } else {
        Err(format!(
            "target `{target}` is not the host target `{host}`: the LLVM backend does not cross-compile"
        ))
    }
}

/// Reads a serialized factory, or returns the cached one of the same code.
fn read_factory(
    serialized: Serialized<'_>,
    bytes_for_key: &[u8],
    target: &str,
    level: c_int,
) -> Result<*mut CFactory, String> {
    check_target(target)?;
    let sha_key = ffi_common::sha1::sha1_hex(bytes_for_key);
    let cached = cache_lookup(&sha_key);
    if !cached.is_null() {
        return Ok(cached);
    }
    let options = LlvmCompileOptions {
        opt_level: opt_level(level),
        process_functions: foreign_functions(),
        ..LlvmCompileOptions::default()
    };
    let (factory, api) = read(serialized, &options).map_err(|err| err.to_string())?;
    let api = api.unwrap_or_else(|| ApiManifest {
        name: factory.class_name().to_owned(),
        meta: factory.runtime().meta_entries.clone(),
        ..ApiManifest::default()
    });
    let pointer = super::cache_insert(CFactory {
        factory,
        name: api.name,
        sha_key,
        dsp_code: api.dsp_code,
        compile_options: api.compile_options,
        target: host_target(),
        json: api.json,
        meta: api.meta,
        warnings: Vec::new(),
    });
    if pointer.is_null() {
        return Err("the factory cache refused the factory".to_owned());
    }
    Ok(pointer)
}

/// Runs a reader and reports its error.
///
/// # Safety
///
/// `error_msg` must be null or point to 4096 writable bytes.
unsafe fn finish_read(
    result: Result<*mut CFactory, String>,
    error_msg: *mut c_char,
) -> *mut CFactory {
    result.unwrap_or_else(|message| {
        // SAFETY: the caller's contract.
        unsafe { write_error(error_msg, &message) };
        std::ptr::null_mut()
    })
}

/// Decodes an optional `target`.
///
/// # Safety
///
/// `target` must be null or a C string.
unsafe fn target_arg(target: *const c_char) -> Result<String, String> {
    // SAFETY: the caller's contract.
    unsafe { optional_c_string_arg(target, "target") }.map(Option::unwrap_or_default)
}

/// The factory behind a C pointer.
///
/// # Safety
///
/// `factory` must be null or a live factory of this API.
unsafe fn factory_ref<'a>(factory: *mut CFactory) -> Option<&'a CFactory> {
    // SAFETY: the caller's contract.
    unsafe { factory.as_ref() }
}

fn write_file(path: &str, bytes: &[u8]) -> bool {
    std::fs::write(Path::new(path), bytes).is_ok()
}

fn llvm(error: LlvmError) -> String {
    error.to_string()
}

/// Reads a factory from base64-encoded bitcode.
///
/// # Safety
///
/// `bit_code` must be a C string, `target` null or a C string, `error_msg`
/// null or 4096 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readCDSPFactoryFromBitcode(
    bit_code: *const c_char,
    target: *const c_char,
    error_msg: *mut c_char,
    opt_level: c_int,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result = required_c_string_arg(bit_code, "bit_code").and_then(|text| {
            let target = target_arg(target)?;
            let bytes = from_base64(&text).map_err(llvm)?;
            read_factory(Serialized::Bitcode(&bytes), &bytes, &target, opt_level)
        });
        finish_read(result, error_msg)
    }
}

/// The factory as base64-encoded bitcode, to free with `freeCMemory`; null
/// on failure (a `-mem0` factory, or one read from machine code).
///
/// # Safety
///
/// `factory` must be null or a live factory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn writeCDSPFactoryToBitcode(factory: *mut CFactory) -> *mut c_char {
    // SAFETY: the caller's contract.
    let Some(factory) = (unsafe { factory_ref(factory) }) else {
        return std::ptr::null_mut();
    };
    write_bitcode_with(&factory.factory, Some(&api_of(factory)))
        .map_or(std::ptr::null_mut(), |bytes| {
            alloc_c_string(&to_base64(&bytes))
        })
}

/// Reads a factory from a bitcode file.
///
/// # Safety
///
/// As [`readCDSPFactoryFromBitcode`], with `bit_code_path` a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readCDSPFactoryFromBitcodeFile(
    bit_code_path: *const c_char,
    target: *const c_char,
    error_msg: *mut c_char,
    opt_level: c_int,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result = required_c_string_arg(bit_code_path, "bit_code_path").and_then(|path| {
            let target = target_arg(target)?;
            let bytes =
                std::fs::read(&path).map_err(|err| format!("cannot read `{path}`: {err}"))?;
            read_factory(Serialized::Bitcode(&bytes), &bytes, &target, opt_level)
        });
        finish_read(result, error_msg)
    }
}

/// Writes the factory's bitcode to a file.
///
/// # Safety
///
/// `factory` must be null or a live factory, `bit_code_path` null or a C
/// string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn writeCDSPFactoryToBitcodeFile(
    factory: *mut CFactory,
    bit_code_path: *const c_char,
) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let (Some(factory), Ok(path)) = (
            factory_ref(factory),
            required_c_string_arg(bit_code_path, "bit_code_path"),
        ) else {
            return false;
        };
        write_bitcode_with(&factory.factory, Some(&api_of(factory)))
            .is_ok_and(|bytes| write_file(&path, &bytes))
    }
}

/// Reads a factory from LLVM IR text.
///
/// # Safety
///
/// As [`readCDSPFactoryFromBitcode`], with `ir_code` a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readCDSPFactoryFromIR(
    ir_code: *const c_char,
    target: *const c_char,
    error_msg: *mut c_char,
    opt_level: c_int,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result = required_c_string_arg(ir_code, "ir_code").and_then(|text| {
            let target = target_arg(target)?;
            read_factory(Serialized::Ir(&text), text.as_bytes(), &target, opt_level)
        });
        finish_read(result, error_msg)
    }
}

/// The factory as LLVM IR text, to free with `freeCMemory`; null on failure.
///
/// # Safety
///
/// `factory` must be null or a live factory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn writeCDSPFactoryToIR(factory: *mut CFactory) -> *mut c_char {
    // SAFETY: the caller's contract.
    let Some(factory) = (unsafe { factory_ref(factory) }) else {
        return std::ptr::null_mut();
    };
    write_ir_with(&factory.factory, Some(&api_of(factory)))
        .map_or(std::ptr::null_mut(), |text| alloc_c_string(&text))
}

/// Reads a factory from an LLVM IR file.
///
/// # Safety
///
/// As [`readCDSPFactoryFromBitcode`], with `ir_code_path` a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readCDSPFactoryFromIRFile(
    ir_code_path: *const c_char,
    target: *const c_char,
    error_msg: *mut c_char,
    opt_level: c_int,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result = required_c_string_arg(ir_code_path, "ir_code_path").and_then(|path| {
            let target = target_arg(target)?;
            let text = std::fs::read_to_string(&path)
                .map_err(|err| format!("cannot read `{path}`: {err}"))?;
            read_factory(Serialized::Ir(&text), text.as_bytes(), &target, opt_level)
        });
        finish_read(result, error_msg)
    }
}

/// Writes the factory's LLVM IR to a file.
///
/// # Safety
///
/// `factory` must be null or a live factory, `ir_code_path` null or a C
/// string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn writeCDSPFactoryToIRFile(
    factory: *mut CFactory,
    ir_code_path: *const c_char,
) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let (Some(factory), Ok(path)) = (
            factory_ref(factory),
            required_c_string_arg(ir_code_path, "ir_code_path"),
        ) else {
            return false;
        };
        write_ir_with(&factory.factory, Some(&api_of(factory)))
            .is_ok_and(|text| write_file(&path, text.as_bytes()))
    }
}

/// Reads a factory from base64-encoded machine code (a host object file).
/// Note the C++ argument order: `error_msg` before `target`.
///
/// # Safety
///
/// `machine_code` must be a C string, `error_msg` null or 4096 writable
/// bytes, `target` null or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readCDSPFactoryFromMachine(
    machine_code: *const c_char,
    error_msg: *mut c_char,
    target: *const c_char,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result = required_c_string_arg(machine_code, "machine_code").and_then(|text| {
            let target = target_arg(target)?;
            let bytes = from_base64(&text).map_err(llvm)?;
            read_factory(Serialized::Object(&bytes), &bytes, &target, -1)
        });
        finish_read(result, error_msg)
    }
}

/// The factory as base64-encoded machine code for `target` (empty or the
/// host's), to free with `freeCMemory`; null on failure.
///
/// # Safety
///
/// `factory` must be null or a live factory, `target` null or a C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn writeCDSPFactoryToMachine(
    factory: *mut CFactory,
    target: *const c_char,
) -> *mut c_char {
    // SAFETY: the caller's contract.
    unsafe {
        let (Some(factory), Ok(target)) = (factory_ref(factory), target_arg(target)) else {
            return std::ptr::null_mut();
        };
        if check_target(&target).is_err() {
            return std::ptr::null_mut();
        }
        write_object_with(&factory.factory, Some(&api_of(factory)))
            .map_or(std::ptr::null_mut(), |bytes| {
                alloc_c_string(&to_base64(&bytes))
            })
    }
}

/// Reads a factory from a machine code (object) file.
///
/// # Safety
///
/// `machine_code_path` must be a C string, `target` null or a C string,
/// `error_msg` null or 4096 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn readCDSPFactoryFromMachineFile(
    machine_code_path: *const c_char,
    target: *const c_char,
    error_msg: *mut c_char,
) -> *mut CFactory {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let result =
            required_c_string_arg(machine_code_path, "machine_code_path").and_then(|path| {
                let target = target_arg(target)?;
                let bytes =
                    std::fs::read(&path).map_err(|err| format!("cannot read `{path}`: {err}"))?;
                read_factory(Serialized::Object(&bytes), &bytes, &target, -1)
            });
        finish_read(result, error_msg)
    }
}

/// Writes the factory's machine code for `target` (empty or the host's) to a
/// file: a host object file, which is also what C++
/// `writeDSPFactoryToObjectcodeFile` writes (`llvm-dsp.h` maps it here).
///
/// # Safety
///
/// `factory` must be null or a live factory, `machine_code_path` and
/// `target` null or C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn writeCDSPFactoryToMachineFile(
    factory: *mut CFactory,
    machine_code_path: *const c_char,
    target: *const c_char,
) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let (Some(factory), Ok(path), Ok(target)) = (
            factory_ref(factory),
            required_c_string_arg(machine_code_path, "machine_code_path"),
            target_arg(target),
        ) else {
            return false;
        };
        check_target(&target).is_ok()
            && write_object_with(&factory.factory, Some(&api_of(factory)))
                .is_ok_and(|bytes| write_file(&path, &bytes))
    }
}
