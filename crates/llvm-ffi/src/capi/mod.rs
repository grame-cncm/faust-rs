//! The libfaust LLVM C API (`llvm-dsp-c.h`), under its canonical names.
//!
//! Decision D4 (user, 2026-11-23): the symbols are exactly those of the C++
//! libfaust LLVM API (`createCDSPFactoryFromString`, `createCDSPInstance`,
//! ...), so a host written for libfaust-LLVM builds unchanged. The process
//! therefore cannot load C++ libfaust and an LLVM-enabled libfaust-rs at the
//! same time. The globals every libfaust API shares (`getCLibFaustVersion`,
//! `startMTDSPFactories`, `stopMTDSPFactories`, `freeCMemory`) are exported by
//! `interp-ffi` in libfaust-rs, and here only with the
//! `standalone-capi-globals` feature, as for `cranelift-ffi`.
//!
//! Factories follow the reference cache contract shared by the interpreter
//! and Cranelift APIs (`ffi_common::FactoryCache`): a factory is keyed by its
//! SHA key, creating an identical one returns the cached factory with one
//! more reference, `deleteCDSPFactory` releases one, and deleting a factory
//! deletes its instances.
//!
//! Mapping status per family is in
//! `porting/llvm-dsp-ffi-parity-matrix-en.md`.

pub mod factory;
pub mod instance;
pub mod serial;

use std::collections::HashSet;
use std::ffi::{c_char, c_int};
use std::sync::{LazyLock, Mutex};

use codegen::json::{JsonBuildOptions, JsonMetaEntry, build_json_description_from_fir};
use compiler::CompileOptionArgs;
use ffi_common::{FactoryCache, FactoryHandle, FactoryRelease};
use fir::{FirId, FirMatch, FirStore, match_fir};

use crate::dsp::{LlvmCompileOptions, LlvmDspFactory, LlvmDspInstance};

/// `llvm_dsp_factory*`: a compiled factory and what the C API reports.
pub struct CFactory {
    pub(crate) factory: LlvmDspFactory,
    pub(crate) name: String,
    pub(crate) sha_key: String,
    pub(crate) dsp_code: String,
    pub(crate) compile_options: String,
    pub(crate) target: String,
    pub(crate) json: String,
    /// The global `declare`s `metadata()` replays, in JSON `meta` order.
    pub(crate) meta: Vec<(String, String)>,
    pub(crate) warnings: Vec<String>,
}

/// `llvm_dsp*`: one instance and its factory.
pub struct CInstance {
    /// Non-owning: the cache deletes instances with their factory.
    pub(crate) factory: *const CFactory,
    pub(crate) dsp: LlvmDspInstance,
}

// SAFETY: an instance owns its state; its factory pointer stays valid while
// the cache holds the instance (the cache deletes instances with their
// factory). The C API does not promise concurrent use of one instance.
unsafe impl Send for CInstance {}

static CACHE: LazyLock<FactoryCache<CFactory, CInstance>> = LazyLock::new(FactoryCache::new);

/// Names registered with `registerCForeignFunction`, resolved among the
/// process's symbols.
static FOREIGN_FUNCTIONS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub(crate) fn foreign_functions() -> Vec<String> {
    let mut names: Vec<String> = FOREIGN_FUNCTIONS
        .lock()
        .map(|set| set.iter().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

pub(crate) fn register_foreign_function(name: String) {
    if let Ok(mut set) = FOREIGN_FUNCTIONS.lock() {
        set.insert(name);
    }
}

pub(crate) fn cache_insert(factory: CFactory) -> *mut CFactory {
    let sha = factory.sha_key.clone();
    CACHE
        .insert_or_acquire(&sha, factory)
        .map_or(std::ptr::null_mut(), FactoryHandle::as_ptr)
}

pub(crate) fn cache_lookup(sha: &str) -> *mut CFactory {
    CACHE
        .lookup_acquire(sha)
        .map_or(std::ptr::null_mut(), FactoryHandle::as_ptr)
}

pub(crate) fn cache_release(factory: *mut CFactory) -> bool {
    FactoryHandle::from_raw(factory)
        .is_some_and(|handle| CACHE.release(handle) == FactoryRelease::Removed)
}

pub(crate) fn cache_register_instance(
    factory: *mut CFactory,
    instance: CInstance,
) -> *mut CInstance {
    FactoryHandle::from_raw(factory).map_or(std::ptr::null_mut(), |handle| {
        CACHE.register_instance(handle, instance)
    })
}

pub(crate) fn cache_remove_instance(instance: *mut CInstance) -> bool {
    CACHE.remove_instance(instance)
}

pub(crate) fn cache_clear() {
    CACHE.clear();
}

pub(crate) fn cache_all_sha_keys() -> Vec<String> {
    CACHE.all_sha_keys()
}

#[cfg_attr(not(feature = "standalone-capi-globals"), allow(dead_code))]
pub(crate) fn cache_start_mt() -> bool {
    CACHE.start_mt()
}

#[cfg_attr(not(feature = "standalone-capi-globals"), allow(dead_code))]
pub(crate) fn cache_stop_mt() {
    CACHE.stop_mt();
}

/// C++ `opt_level`: `-1` is the maximum.
fn opt_level(level: c_int) -> u32 {
    if level < 0 { 3 } else { (level as u32).min(3) }
}

/// The host target, `<triple>:<cpu>`, as C++ `getDSPMachineTarget` gives it.
pub(crate) fn host_target() -> String {
    crate::opt::host_target()
}

/// Builds the C factory of a FIR module.
#[allow(clippy::too_many_arguments)]
///
/// `target` must be empty or the host target: the JIT runs here (C++ does
/// the same check when it creates a factory for execution).
pub(crate) fn build_factory(
    name: &str,
    dsp_code: &str,
    store: &FirStore,
    module: FirId,
    options: &CompileOptionArgs,
    argv: &[String],
    target: &str,
    level: c_int,
    top_level_meta: &[JsonMetaEntry],
) -> Result<CFactory, String> {
    let host = host_target();
    if !target.is_empty() && target != host {
        return Err(format!(
            "target `{target}` is not the host target `{host}`: the LLVM JIT only compiles for the host"
        ));
    }
    let process_functions = foreign_functions();
    let factory = LlvmDspFactory::from_fir(
        store,
        module,
        &LlvmCompileOptions {
            double: options.double,
            opt_level: opt_level(level),
            process_functions: process_functions.clone(),
            mem0: options.memory_manager,
            fast_math: crate::opt::fast_math_from_env(),
            ..LlvmCompileOptions::default()
        },
    )
    .map_err(|err| err.to_string())?;
    let compile_options = format!("-lang llvm {}", argv.join(" "))
        .trim_end()
        .to_owned();
    // The global `declare`s are not in the FIR: two programs differing only
    // by one would otherwise share a factory (C++ keys on the source; the
    // Cranelift API does the same, `with_top_level_meta_identity`).
    let declares: Vec<String> = top_level_meta
        .iter()
        .map(|entry| format!("{}={}", entry.key, entry.value))
        .collect();
    let fingerprint = format!(
        "{}\u{1f}{}",
        fir::canonical_fir_fingerprint(store, module),
        declares.join("\u{1e}")
    );
    let sha_key = ffi_common::sha1::sha1_hex(
        format!(
            "llvm\u{1f}{}{}\u{1f}{}\u{1f}{}\u{1f}{fingerprint}",
            opt_level(level),
            if factory.fast_math() { "f" } else { "" },
            argv.join("\u{1f}"),
            process_functions.join(",")
        )
        .as_bytes(),
    );
    let FirMatch::Module {
        functions,
        num_inputs,
        num_outputs,
        ..
    } = match_fir(store, module)
    else {
        return Err("the root is not a FIR module".to_owned());
    };
    let function_items = match match_fir(store, functions) {
        FirMatch::Block(items) => items,
        other => return Err(format!("expected the FIR function block, got {other:?}")),
    };
    let json = build_json_description_from_fir(
        store,
        &function_items,
        JsonBuildOptions {
            name: name.to_owned(),
            backend: Some("llvm".to_owned()),
            jit_compiled: Some(true),
            compute_body_lowered: Some(true),
            filename: None,
            version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            compile_options: Some(compile_options.clone()),
            library_list: Vec::new(),
            include_pathnames: Vec::new(),
            top_level_meta: top_level_meta.to_vec(),
            size: u32::try_from(factory.state_size()).ok(),
            inputs: num_inputs,
            outputs: num_outputs,
            sr_index: None,
            memory: factory.mem0_analysis().cloned().map(|analysis| {
                codegen::json::JsonMemoryDescription {
                    backend: "llvm".to_owned(),
                    manager_abi: "faust_memory_manager_v1".to_owned(),
                    analysis,
                }
            }),
        },
        |_var| None,
    )
    .map_err(|error| format!("cannot build the factory JSON: {error}"))?
    .render();
    Ok(CFactory {
        factory,
        name: name.to_owned(),
        sha_key,
        dsp_code: dsp_code.to_owned(),
        compile_options,
        target: host,
        json,
        meta: top_level_meta
            .iter()
            .map(|entry| (entry.key.clone(), entry.value.clone()))
            .collect(),
        warnings: Vec::new(),
    })
}

/// Writes `message` to a C++ 4096-byte error buffer (null is allowed).
///
/// # Safety
///
/// `error_msg` must be null or point to 4096 writable bytes.
pub(crate) unsafe fn write_error(error_msg: *mut c_char, message: &str) {
    // SAFETY: the caller's contract.
    unsafe { ffi_common::write_error_4096(error_msg, message) };
}
