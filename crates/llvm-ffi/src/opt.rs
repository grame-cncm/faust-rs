//! The LLVM middle end, run with the host target machine.
//!
//! `default<O{n}>` receives a target machine built from the host triple, CPU
//! name and features, so the vectorizers use the host's cost model (plan
//! §5.4; onda's `run_default_pass_pipeline`). The C++ reference builds its
//! `PassBuilder` without one (plan §3).

use std::ptr::null_mut;

use llvm_sys::target_machine::{
    LLVMCodeGenFileType, LLVMCodeGenOptLevel, LLVMCodeModel, LLVMCreateTargetMachine,
    LLVMDisposeTargetMachine, LLVMGetHostCPUFeatures, LLVMGetHostCPUName, LLVMGetTargetFromTriple,
    LLVMRelocMode, LLVMTargetMachineEmitToMemoryBuffer, LLVMTargetMachineRef,
};
use llvm_sys::transforms::pass_builder::{
    LLVMCreatePassBuilderOptions, LLVMDisposePassBuilderOptions, LLVMRunPasses,
};

use crate::LlvmError;
use crate::jit::Module;
use crate::sys::{Owned, llvm_error, take_message};

/// The LLVM code generation level of a Faust optimization level (clamped to
/// 0..=3).
fn codegen_level(level: u32) -> LLVMCodeGenOptLevel {
    match level.min(3) {
        0 => LLVMCodeGenOptLevel::LLVMCodeGenLevelNone,
        1 => LLVMCodeGenOptLevel::LLVMCodeGenLevelLess,
        2 => LLVMCodeGenOptLevel::LLVMCodeGenLevelDefault,
        _ => LLVMCodeGenOptLevel::LLVMCodeGenLevelAggressive,
    }
}

/// A target machine for `triple` with the host CPU and features.
fn host_machine(
    triple: &str,
    level: u32,
    code_model: LLVMCodeModel,
    reloc: LLVMRelocMode,
) -> Result<Owned<LLVMTargetMachineRef>, LlvmError> {
    let triple = std::ffi::CString::new(triple).map_err(|_| LlvmError::Llvm {
        context: "creating the host target machine",
        message: "triple contains a NUL byte".to_owned(),
    })?;
    // SAFETY: owned LLVM strings and machine, each disposed of once.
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
            codegen_level(level),
            reloc,
            code_model,
        );
        take_message(cpu);
        take_message(features);
        if machine.is_null() {
            return Err(LlvmError::Llvm {
                context: "creating the host target machine",
                message: "null target machine".to_owned(),
            });
        }
        Ok(Owned::new(machine, LLVMDisposeTargetMachine))
    }
}

/// Runs `default<O{level}>` (`level` clamped to 0..=3) on `module`, built
/// for `triple`, the host's.
pub(crate) fn optimize(module: &Module, triple: &str, level: u32) -> Result<(), LlvmError> {
    let level = level.min(3);
    let pipeline =
        std::ffi::CString::new(format!("default<O{level}>")).map_err(|_| LlvmError::Llvm {
            context: "optimizing",
            message: "invalid pipeline".to_owned(),
        })?;
    let machine = host_machine(
        triple,
        level,
        LLVMCodeModel::LLVMCodeModelJITDefault,
        LLVMRelocMode::LLVMRelocDefault,
    )?;
    // SAFETY: owned LLVM objects, each disposed of by its guard; the module
    // is live and built for `triple`.
    unsafe {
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

/// Compiles `module`, built for the host triple, to a host object file: the
/// machine code of `writeDSPFactoryToMachine` and
/// `writeDSPFactoryToObjectcodeFile` (phase L4).
///
/// Position-independent (`LLVMRelocPIC`). The default relocation model of an
/// x86-64 ELF object is static: 32-bit absolute relocations
/// (`R_X86_64_32S`), which a reader's JIT cannot apply, its memory lying
/// above 2 GiB ("relocation target ... is out of range of Pointer32Signed
/// fixup", CI run 46151568870 on Linux). Darwin arm64 objects are
/// position-independent anyway, which is why macOS never saw it; an object
/// linked into a PIE executable needs it too.
pub(crate) fn emit_object(module: &Module, level: u32) -> Result<Vec<u8>, LlvmError> {
    let machine = host_machine(
        &module.triple(),
        level,
        LLVMCodeModel::LLVMCodeModelDefault,
        LLVMRelocMode::LLVMRelocPIC,
    )?;
    // SAFETY: a live module and machine; the output buffer is ours and its
    // guard disposes of it after the copy.
    unsafe {
        let mut message = null_mut();
        let mut buffer = null_mut();
        if LLVMTargetMachineEmitToMemoryBuffer(
            machine.get(),
            module.raw(),
            LLVMCodeGenFileType::LLVMObjectFile,
            &mut message,
            &mut buffer,
        ) != 0
        {
            return Err(LlvmError::Llvm {
                context: "emitting machine code",
                message: take_message(message),
            });
        }
        let buffer = Owned::new(buffer, llvm_sys::core::LLVMDisposeMemoryBuffer);
        Ok(crate::jit::buffer_bytes(buffer.get()))
    }
}

/// The fast-math flags of the C++ LLVM backend: `reassoc nnan ninf nsz arcp
/// contract`, without `afn` (libfaust dropped it, so the host's math
/// functions are still called exactly).
const FAST_MATH_FLAGS: llvm_sys::LLVMFastMathFlags = llvm_sys::LLVMFastMathAllowReassoc
    | llvm_sys::LLVMFastMathNoNaNs
    | llvm_sys::LLVMFastMathNoInfs
    | llvm_sys::LLVMFastMathNoSignedZeros
    | llvm_sys::LLVMFastMathAllowReciprocal
    | llvm_sys::LLVMFastMathAllowContract;

/// Experimental (phase L5; decision D3 keeps it off by default): sets the C++ backend's
/// fast-math flags on every floating-point instruction of `module` that
/// takes them. Results then differ from the interpreter and Cranelift by
/// reassociation, and NaN or infinity tests may fold away.
pub(crate) fn apply_fast_math(module: &Module) {
    use llvm_sys::core::{
        LLVMCanValueUseFastMathFlags, LLVMGetFirstBasicBlock, LLVMGetFirstFunction,
        LLVMGetFirstInstruction, LLVMGetNextBasicBlock, LLVMGetNextFunction,
        LLVMGetNextInstruction, LLVMSetFastMathFlags,
    };
    // SAFETY: a walk over the live module's own functions, blocks and
    // instructions; only instruction flags change.
    unsafe {
        let mut function = LLVMGetFirstFunction(module.raw());
        while !function.is_null() {
            let mut block = LLVMGetFirstBasicBlock(function);
            while !block.is_null() {
                let mut instruction = LLVMGetFirstInstruction(block);
                while !instruction.is_null() {
                    if LLVMCanValueUseFastMathFlags(instruction) != 0 {
                        LLVMSetFastMathFlags(instruction, FAST_MATH_FLAGS);
                    }
                    instruction = LLVMGetNextInstruction(instruction);
                }
                block = LLVMGetNextBasicBlock(block);
            }
            function = LLVMGetNextFunction(function);
        }
    }
}

/// Whether `FAUST_RS_LLVM_FAST_MATH` asks for the experimental fast-math
/// flags: the C and C++ API have no option for it (C++ libfaust always uses
/// them), so the phase L5 measurements switch it from the environment.
pub(crate) fn fast_math_from_env() -> bool {
    std::env::var_os("FAUST_RS_LLVM_FAST_MATH").is_some_and(|value| value == "1")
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
