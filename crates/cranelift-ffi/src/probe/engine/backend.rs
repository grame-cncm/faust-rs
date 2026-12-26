//! The JIT engine behind a probe: Cranelift, or LLVM with the `llvm` feature.
//!
//! faustprobe drives a compiled program through a narrow set of C API calls:
//! create a factory, create instances from it, `init`, the arities,
//! `buildUserInterface`, `instanceInit`, `compute`, and delete. Both JIT
//! backends export that set: Cranelift as `*CCraneliftDSP*`, and LLVM under
//! the libfaust names of `llvm-dsp-c.h` (`crates/llvm-ffi`, plan
//! `porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md` §7.9).
//! The two handle types here dispatch each call to the engine that made the
//! handle, so [`Factory`](super::Factory) and [`Probe`](super::Probe) stay
//! engine-neutral.
//!
//! The engine is a process setting ([`set_engine`]), read where every factory
//! is created: faustprobe sets it once from `--engine`, before compiling.

#[cfg(feature = "llvm")]
use std::ffi::c_void;
use std::ffi::{CStr, c_char, c_int};
use std::sync::atomic::{AtomicU8, Ordering};

use crate::factory::{deleteCCraneliftDSPFactory, getCCraneliftDSPFactorySHAKey};
use crate::instance::{
    buildUserInterfaceCCraneliftDSPInstance, computeCCraneliftDSPInstance,
    createCCraneliftDSPInstance, deleteCCraneliftDSPInstance, getNumInputsCCraneliftDSPInstance,
    getNumOutputsCCraneliftDSPInstance, initCCraneliftDSPInstance,
    instanceInitCCraneliftDSPInstance,
};
use crate::types::{CraneliftDspFactory, CraneliftDspInstance, FaustFloat};
use ffi_common::UIGlue;

/// The JIT that compiles and runs a probe's program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Engine {
    /// The Cranelift JIT of this crate (the default).
    #[default]
    Cranelift,
    /// The LLVM ORC JIT of `llvm-ffi`, through its libfaust C API. Needs this
    /// crate's `llvm` feature.
    Llvm,
}

impl Engine {
    /// Whether this build can run the engine.
    #[must_use]
    pub const fn is_available(self) -> bool {
        match self {
            Self::Cranelift => true,
            Self::Llvm => cfg!(feature = "llvm"),
        }
    }

    /// The optimization level a factory gets when none is asked for:
    /// Cranelift's 0, as faustprobe always used, and LLVM's -1 (`default<O3>`,
    /// libfaust's default), since unoptimized LLVM code is never
    /// representative (L5 report, §3.4).
    #[must_use]
    pub const fn default_opt_level(self) -> i32 {
        match self {
            Self::Cranelift => 0,
            Self::Llvm => -1,
        }
    }

    /// The name `--engine` takes.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cranelift => "cranelift",
            Self::Llvm => "llvm",
        }
    }
}

static ENGINE: AtomicU8 = AtomicU8::new(0);

/// Selects the engine of every factory created from now on.
///
/// # Errors
/// When this build lacks the engine: LLVM needs the `llvm` feature.
pub fn set_engine(engine: Engine) -> Result<(), String> {
    if !engine.is_available() {
        return Err(format!(
            "the `{}` engine is not in this build; rebuild with \
             `LLVM_SYS_211_PREFIX=/path/to/llvm-21 cargo build -p cranelift-ffi --features llvm`",
            engine.name()
        ));
    }
    ENGINE.store(engine as u8, Ordering::Relaxed);
    Ok(())
}

/// The engine factories are created with.
#[must_use]
pub fn engine() -> Engine {
    match ENGINE.load(Ordering::Relaxed) {
        1 => Engine::Llvm,
        _ => Engine::Cranelift,
    }
}

/// A factory of either engine.
pub(super) enum FactoryHandle {
    Cranelift(*mut CraneliftDspFactory),
    #[cfg(feature = "llvm")]
    Llvm(*mut llvm_ffi::capi::CFactory),
}

/// An instance of either engine.
pub(super) enum InstanceHandle {
    Cranelift(*mut CraneliftDspInstance),
    #[cfg(feature = "llvm")]
    Llvm(*mut llvm_ffi::capi::CInstance),
}

/// Takes and frees a C string of either API (`freeCMemory`'s allocator).
///
/// # Safety
///
/// `raw` must be null or a string allocated for `freeCMemory`.
unsafe fn take_c_string(raw: *mut c_char) -> String {
    if raw.is_null() {
        return String::new();
    }
    // SAFETY: the caller's contract.
    unsafe {
        let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
        ffi_common::free_c_memory(raw.cast());
        text
    }
}

impl FactoryHandle {
    /// A new instance, or `None` when the engine refuses one.
    ///
    /// # Safety
    ///
    /// `self` must be a live factory.
    pub(super) unsafe fn create_instance(&self) -> Option<InstanceHandle> {
        // SAFETY: the caller's contract.
        unsafe {
            match *self {
                Self::Cranelift(factory) => {
                    let dsp = createCCraneliftDSPInstance(factory);
                    (!dsp.is_null()).then_some(InstanceHandle::Cranelift(dsp))
                }
                #[cfg(feature = "llvm")]
                Self::Llvm(factory) => {
                    let dsp = llvm_ffi::capi::instance::createCDSPInstance(factory);
                    (!dsp.is_null()).then_some(InstanceHandle::Llvm(dsp))
                }
            }
        }
    }

    /// The factory's SHA key.
    ///
    /// # Safety
    ///
    /// `self` must be a live factory.
    pub(super) unsafe fn sha_key(&self) -> String {
        // SAFETY: the caller's contract; both getters return a string to free
        // with `freeCMemory`.
        unsafe {
            match *self {
                Self::Cranelift(factory) => take_c_string(getCCraneliftDSPFactorySHAKey(factory)),
                #[cfg(feature = "llvm")]
                Self::Llvm(factory) => take_c_string(llvm_ffi::capi::factory::getCSHAKey(factory)),
            }
        }
    }

    /// Releases the factory.
    ///
    /// # Safety
    ///
    /// `self` must be a live factory, released once, after its instances.
    pub(super) unsafe fn delete(&self) {
        // SAFETY: the caller's contract.
        unsafe {
            match *self {
                Self::Cranelift(factory) => {
                    let _ = deleteCCraneliftDSPFactory(factory);
                }
                #[cfg(feature = "llvm")]
                Self::Llvm(factory) => {
                    let _ = llvm_ffi::capi::factory::deleteCDSPFactory(factory);
                }
            }
        }
    }
}

impl InstanceHandle {
    /// `init(sample_rate)`.
    ///
    /// # Safety
    ///
    /// `self` must be a live instance.
    pub(super) unsafe fn init(&self, sample_rate: i32) {
        // SAFETY: the caller's contract.
        unsafe {
            match *self {
                Self::Cranelift(dsp) => initCCraneliftDSPInstance(dsp, sample_rate),
                #[cfg(feature = "llvm")]
                Self::Llvm(dsp) => llvm_ffi::capi::instance::initCDSPInstance(dsp, sample_rate),
            }
        }
    }

    /// The number of audio inputs and outputs.
    ///
    /// # Safety
    ///
    /// `self` must be a live instance.
    pub(super) unsafe fn arities(&self) -> (c_int, c_int) {
        // SAFETY: the caller's contract.
        unsafe {
            match *self {
                Self::Cranelift(dsp) => (
                    getNumInputsCCraneliftDSPInstance(dsp),
                    getNumOutputsCCraneliftDSPInstance(dsp),
                ),
                #[cfg(feature = "llvm")]
                Self::Llvm(dsp) => (
                    llvm_ffi::capi::instance::getNumInputsCDSPInstance(dsp),
                    llvm_ffi::capi::instance::getNumOutputsCDSPInstance(dsp),
                ),
            }
        }
    }

    /// `buildUserInterface` through `glue`.
    ///
    /// # Safety
    ///
    /// `self` must be a live instance and `glue` a valid table.
    pub(super) unsafe fn build_user_interface(&self, glue: &mut UIGlue) {
        // SAFETY: the caller's contract.
        unsafe {
            match *self {
                Self::Cranelift(dsp) => buildUserInterfaceCCraneliftDSPInstance(dsp, glue),
                #[cfg(feature = "llvm")]
                Self::Llvm(dsp) => {
                    llvm_ffi::capi::instance::buildUserInterfaceCDSPInstance(dsp, glue)
                }
            }
        }
    }

    /// `instanceInit(sample_rate)`: `instanceConstants`,
    /// `instanceResetUserInterface`, `instanceClear`.
    ///
    /// `instanceClear` alone leaves the `rwtable`s as the last render wrote
    /// them: a Faust program fills them in `instanceConstants`. The tables
    /// `classInit` fills are read only, and are not filled again.
    ///
    /// # Safety
    ///
    /// `self` must be a live instance.
    pub(super) unsafe fn reset(&self, sample_rate: i32) {
        // SAFETY: the caller's contract.
        unsafe {
            match *self {
                Self::Cranelift(dsp) => instanceInitCCraneliftDSPInstance(dsp, sample_rate),
                #[cfg(feature = "llvm")]
                Self::Llvm(dsp) => {
                    llvm_ffi::capi::instance::instanceInitCDSPInstance(dsp, sample_rate);
                }
            }
        }
    }

    /// `compute(count, inputs, outputs)`, the buffers at the compiled width.
    ///
    /// # Safety
    ///
    /// `self` must be a live instance; `inputs` and `outputs` must hold the
    /// instance's arities of pointers to `count` samples of the compiled
    /// width.
    pub(super) unsafe fn compute(
        &self,
        count: i32,
        inputs: *mut *mut FaustFloat,
        outputs: *mut *mut FaustFloat,
    ) {
        // SAFETY: the caller's contract; both APIs only forward the buffer
        // pointers to the compiled code, whatever their declared type.
        unsafe {
            match *self {
                Self::Cranelift(dsp) => computeCCraneliftDSPInstance(dsp, count, inputs, outputs),
                #[cfg(feature = "llvm")]
                Self::Llvm(dsp) => llvm_ffi::capi::instance::computeCDSPInstance(
                    dsp,
                    count,
                    inputs.cast::<*mut c_void>(),
                    outputs.cast::<*mut c_void>(),
                ),
            }
        }
    }

    /// Releases the instance.
    ///
    /// # Safety
    ///
    /// `self` must be a live instance, released once, before its factory.
    pub(super) unsafe fn delete(&self) {
        // SAFETY: the caller's contract.
        unsafe {
            match *self {
                Self::Cranelift(dsp) => deleteCCraneliftDSPInstance(dsp),
                #[cfg(feature = "llvm")]
                Self::Llvm(dsp) => llvm_ffi::capi::instance::deleteCDSPInstance(dsp),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Engine;

    #[test]
    fn the_engines_name_themselves_and_their_default_level() {
        assert_eq!(Engine::default(), Engine::Cranelift);
        assert_eq!(Engine::Cranelift.default_opt_level(), 0);
        assert_eq!(Engine::Llvm.default_opt_level(), -1);
        assert!(Engine::Cranelift.is_available());
        assert_eq!(Engine::Llvm.is_available(), cfg!(feature = "llvm"));
    }
}
