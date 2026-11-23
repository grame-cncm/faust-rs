//! The LLVM middle end, run with the host target machine.
//!
//! `default<O{n}>` receives a target machine built from the host triple, CPU
//! name and features, so the vectorizers use the host's cost model (plan
//! §5.4; onda's `run_default_pass_pipeline`). The C++ reference builds its
//! `PassBuilder` without one (plan §3).

use std::ptr::null_mut;

use llvm_sys::target_machine::{
    LLVMCodeGenOptLevel, LLVMCodeModel, LLVMCreateTargetMachine, LLVMDisposeTargetMachine,
    LLVMGetHostCPUFeatures, LLVMGetHostCPUName, LLVMGetTargetFromTriple, LLVMRelocMode,
};
use llvm_sys::transforms::pass_builder::{
    LLVMCreatePassBuilderOptions, LLVMDisposePassBuilderOptions, LLVMRunPasses,
};

use crate::LlvmError;
use crate::jit::Module;
use crate::sys::{Owned, llvm_error, take_message};

/// Runs `default<O{level}>` (`level` clamped to 0..=3) on `module`, built
/// for `triple`, the host's.
pub(crate) fn optimize(module: &Module, triple: &str, level: u32) -> Result<(), LlvmError> {
    let level = level.min(3);
    let codegen_level = match level {
        0 => LLVMCodeGenOptLevel::LLVMCodeGenLevelNone,
        1 => LLVMCodeGenOptLevel::LLVMCodeGenLevelLess,
        2 => LLVMCodeGenOptLevel::LLVMCodeGenLevelDefault,
        _ => LLVMCodeGenOptLevel::LLVMCodeGenLevelAggressive,
    };
    let triple = std::ffi::CString::new(triple).map_err(|_| LlvmError::Llvm {
        context: "optimizing",
        message: "triple contains a NUL byte".to_owned(),
    })?;
    let pipeline =
        std::ffi::CString::new(format!("default<O{level}>")).map_err(|_| LlvmError::Llvm {
            context: "optimizing",
            message: "invalid pipeline".to_owned(),
        })?;
    // SAFETY: owned LLVM objects, each disposed of by its guard; the module
    // is live and built for `triple`.
    unsafe {
        let mut target = null_mut();
        let mut message = null_mut();
        if LLVMGetTargetFromTriple(triple.as_ptr(), &mut target, &mut message) != 0 {
            return Err(LlvmError::Llvm {
                context: "looking up the host target",
                message: take_message(message),
            });
        }
        let cpu = LLVMGetHostCPUName();
        let features = LLVMGetHostCPUFeatures();
        let machine = LLVMCreateTargetMachine(
            target,
            triple.as_ptr(),
            cpu,
            features,
            codegen_level,
            LLVMRelocMode::LLVMRelocDefault,
            LLVMCodeModel::LLVMCodeModelJITDefault,
        );
        take_message(cpu);
        take_message(features);
        if machine.is_null() {
            return Err(LlvmError::Llvm {
                context: "creating the host target machine",
                message: "null target machine".to_owned(),
            });
        }
        let machine = Owned::new(machine, LLVMDisposeTargetMachine);
        let options = Owned::new(
            LLVMCreatePassBuilderOptions(),
            LLVMDisposePassBuilderOptions,
        );
        let err = LLVMRunPasses(
            module.raw(),
            pipeline.as_ptr(),
            machine.get(),
            options.get(),
        );
        if !err.is_null() {
            return Err(llvm_error("running the optimization pipeline", err));
        }
    }
    Ok(())
}

/// The host target as C++ `getDSPMachineTarget` gives it: `<triple>:<cpu>`.
pub(crate) fn host_target() -> String {
    // SAFETY: both strings are LLVM's and disposed of by `take_message`.
    unsafe {
        let triple = take_message(llvm_sys::target_machine::LLVMGetDefaultTargetTriple());
        let cpu = take_message(LLVMGetHostCPUName());
        format!("{triple}:{cpu}")
    }
}
