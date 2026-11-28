//! Native Cranelift JIT backend.
//!
//! # Role
//! - Native-code backend lowering Faust FIR to machine code via Cranelift;
//!   the `cranelift-ffi` crate exports it as the `cranelift_dsp` C/C++ API.
//!
//! # C++ provenance note
//! - There is no direct C++ `cranelift` backend in upstream Faust.
//! - This backend is a Rust-native extension and follows parity requirements
//!   documented in `porting/cranelift-backend-plan-en.md` for exported runtime
//!   behavior (`llvm_dsp` / `interpreter_dsp`-style API strategy).
//!
//! # Current status
//! - Real Cranelift JIT integration:
//!   - a finalized `compute` symbol is emitted,
//!   - finalized code is kept alive by an owned `JITModule`,
//!   - a backend `dsp*` layout contract is derived from FIR `globals`.
//! - FIR `compute` body lowering is implemented incrementally through a
//!   supported subset (loops, arithmetic, selected control flow, part of math
//!   intrinsics, struct globals/tables, etc.).
//! - When the FIR body exceeds the current subset, the backend deliberately
//!   falls back to a valid no-op `compute` stub instead of failing the whole
//!   compilation unless [`CraneliftOptions::fail_on_subset_gap`] is enabled.
//! - [`MemoryManagerMode::Mem0`] replaces eligible inline array payloads with
//!   pointer slots backed by the host manager. The resulting
//!   [`JitDspModule::mem0_analysis`] is the canonical allocation and JSON-cost
//!   description consumed by `cranelift-ffi`.
//!
//! # Design notes
//! - `FAUSTFLOAT` maps to `f32` by default, or `f64` when
//!   `CraneliftOptions::double_precision` is set (`-double`).
//! - The exported FFI/runtime layer (`cranelift_dsp`) can consume diagnostic
//!   metadata such as whether `compute` was really lowered or stubbed.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, BlockArg, FuncRef, InstBuilder, MemFlagsData, StackSlotData, StackSlotKind, Type,
    Value, types,
};
use cranelift_codegen::settings;
use cranelift_codegen::settings::Configurable;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{DataDescription, DataId, Init, Linkage, Module, default_libcall_names};
use fir::{AccessType, FirBinOp, FirId, FirMatch, FirStore, FirType, match_fir};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;

use crate::memory_layout::{
    Mem0Analysis, Mem0AnalysisOptions, MemoryLayoutFlavor, MemoryManagerMode, MemoryRole,
    MemoryScope, MemoryZoneId, analyze_mem0,
};

mod api;
mod core;
mod host;
mod jit_data;
mod lowering;
mod math;
mod subset;

pub use crate::backends::host_function::{
    HostFunctionSignature, HostParam, HostPointerSignature, HostScalarType, HostSignature,
};
pub use api::{diagnose_cranelift_compute_subset_gap, generate_cranelift_module};
pub use core::{
    BACKEND_NAME, CraneliftBackendError, CraneliftBackendErrorCode, CraneliftOptLevel,
    CraneliftOptions, ExternFunction, JitDspModule, StaticMemorySlot, StructFieldKind,
    StructFieldLayout, StructLayoutPlan, backend_id,
};
pub use math::{NativeHostCall, check_pointer_call, native_host_symbols, resolve_native_host_call};

pub(crate) use core::*;
pub(crate) use host::*;
pub(crate) use jit_data::*;
pub(crate) use lowering::*;
pub(crate) use subset::*;

#[cfg(test)]
mod tests;
