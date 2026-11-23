//! Ownership and error helpers over the raw LLVM C API.
//!
//! Every LLVM handle the crate creates is held by an [`Owned`] guard until
//! its ownership moves to LLVM (a module into a thread-safe module, a
//! thread-safe module into the JIT), mirroring onda's `OwnedLlvm`
//! (`orc_backend/mir_native.rs`).

use std::ffi::{CStr, c_char, c_int};
use std::mem::ManuallyDrop;
use std::sync::OnceLock;

use llvm_sys::core::{LLVMDisposeMessage, LLVMGetVersion};
use llvm_sys::error::{LLVMDisposeErrorMessage, LLVMErrorRef, LLVMGetErrorMessage};

use crate::LlvmError;

unsafe extern "C" {
    /// `native/shim.cpp`: 0 on success, else the failing step.
    fn faust_llvm_initialize_native_target() -> c_int;
}

/// Initializes the host target once per process.
///
/// LLVM's target registry is not synchronized, so every path that needs a
/// target goes through this one guard.
pub(crate) fn initialize_native_target() -> Result<(), LlvmError> {
    static INIT: OnceLock<c_int> = OnceLock::new();
    // SAFETY: the shim only calls LLVM's native target initializers, and the
    // `OnceLock` runs it once, before any other use of the registry.
    let status = *INIT.get_or_init(|| unsafe { faust_llvm_initialize_native_target() });
    if status == 0 {
        Ok(())
    } else {
        Err(LlvmError::TargetInit(status))
    }
}

/// The running LLVM library's version.
pub(crate) fn version() -> (u32, u32, u32) {
    let (mut major, mut minor, mut patch) = (0, 0, 0);
    // SAFETY: plain out-parameters.
    unsafe { LLVMGetVersion(&mut major, &mut minor, &mut patch) };
    (major, minor, patch)
}

/// An LLVM handle and the function that disposes of it.
pub(crate) struct Owned<T: Copy> {
    value: T,
    dispose: unsafe extern "C" fn(T),
}

impl<T: Copy> Owned<T> {
    /// Takes ownership of `value`.
    ///
    /// # Safety
    ///
    /// `value` must be a live handle that `dispose` releases, owned by no one
    /// else.
    pub(crate) unsafe fn new(value: T, dispose: unsafe extern "C" fn(T)) -> Self {
        Self { value, dispose }
    }

    pub(crate) fn get(&self) -> T {
        self.value
    }

    /// Gives up ownership, typically to an LLVM call that consumes the handle.
    pub(crate) fn release(self) -> T {
        ManuallyDrop::new(self).value
    }
}

impl<T: Copy> Drop for Owned<T> {
    fn drop(&mut self) {
        // SAFETY: `new`'s contract; ownership was not released.
        unsafe { (self.dispose)(self.value) }
    }
}

/// Converts and consumes an `LLVMErrorRef`.
///
/// # Safety
///
/// `err` must be null or an error not yet consumed.
pub(crate) unsafe fn llvm_error(context: &'static str, err: LLVMErrorRef) -> LlvmError {
    let message = if err.is_null() {
        "unknown error".to_owned()
    } else {
        // SAFETY: `LLVMGetErrorMessage` consumes `err` and returns a message
        // owned by the caller.
        unsafe {
            let raw = LLVMGetErrorMessage(err);
            let message = CStr::from_ptr(raw).to_string_lossy().into_owned();
            LLVMDisposeErrorMessage(raw);
            message
        }
    };
    LlvmError::Llvm { context, message }
}

/// Copies and disposes of a message LLVM allocated (`LLVMDisposeMessage`).
///
/// # Safety
///
/// `raw` must be null or a message owned by the caller.
pub(crate) unsafe fn take_message(raw: *mut c_char) -> String {
    if raw.is_null() {
        return String::new();
    }
    // SAFETY: the caller owns `raw`, a NUL-terminated LLVM message.
    unsafe {
        let message = CStr::from_ptr(raw).to_string_lossy().into_owned();
        LLVMDisposeMessage(raw);
        message
    }
}
