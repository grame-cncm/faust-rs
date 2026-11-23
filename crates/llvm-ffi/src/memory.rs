//! `-mem0`: storage allocated by the host's memory manager.
//!
//! The model is the Cranelift FFI's (`cranelift-ffi/src/types.rs`,
//! `MemoryManagerBinding`, `DspStateBuffer::new_managed`,
//! `ManagedClassStorage`), on the shared analysis
//! (`codegen::memory_layout::analyze_mem0`, flavor `Cranelift`: the native
//! JIT object model, which the LLVM struct follows too):
//! - binding a manager describes the runtime-allocated zones to it once
//!   (`begin`, one `info` per zone, `end`);
//! - the class zones (writable static tables) are allocated when the first
//!   instance is created, and their addresses written to the JIT's pointer
//!   slots;
//! - each instance allocates its object and its instance buffers through the
//!   manager, zeroed, and releases them in reverse order;
//! - a manager cannot be replaced once something was allocated with it.
//!
//! Two entry points bind a manager (user decision, 2026-11-23): the
//! versioned `faust_memory_manager` ABI of `ffi-common`, and the C++
//! `MemoryManagerGlue`, which has only `allocate(size)` and `destroy(ptr)`:
//! its zones are not described and its alignment is checked on return.

use std::ffi::{CString, c_void};
use std::ptr::NonNull;

use codegen::memory_layout::{Mem0Analysis, MemoryRole, MemoryScope, MemoryType, MemoryZone};
use ffi_common::{FaustMemoryManager, FaustMemoryType};

use crate::LlvmError;

/// The C++ `MemoryManagerGlue` callbacks (`faust/gui/CInterface.h`).
pub type LegacyAllocateFn = unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void;
/// See [`LegacyAllocateFn`].
pub type LegacyDestroyFn = unsafe extern "C" fn(*mut c_void, *mut c_void);

/// A bound memory manager, copied from the host's table.
#[derive(Clone, Copy)]
pub(crate) enum Binding {
    V1 {
        context: *mut c_void,
        table: FaustMemoryManagerCopy,
    },
    Legacy {
        context: *mut c_void,
        allocate: LegacyAllocateFn,
        destroy: LegacyDestroyFn,
    },
}

/// The callbacks of a validated `faust_memory_manager` table.
#[derive(Clone, Copy)]
pub(crate) struct FaustMemoryManagerCopy {
    begin: ffi_common::FaustMemoryManagerBeginFn,
    info: ffi_common::FaustMemoryManagerInfoFn,
    end: ffi_common::FaustMemoryManagerEndFn,
    allocate: ffi_common::FaustMemoryManagerAllocateFn,
    destroy: ffi_common::FaustMemoryManagerDestroyFn,
}

// SAFETY: the host promises its manager may be called from the threads that
// create and destroy instances (the contract of the C API); calls are
// serialized by the factory's memory state.
unsafe impl Send for Binding {}
// SAFETY: as above.
unsafe impl Sync for Binding {}

impl Binding {
    /// Copies a versioned table, checking its ABI version and callbacks.
    pub(crate) fn from_v1(table: &FaustMemoryManager) -> Result<Self, LlvmError> {
        if !table.is_compatible_v1() {
            return Err(LlvmError::Usage(
                "incompatible faust_memory_manager ABI v1 table".to_owned(),
            ));
        }
        let missing = || LlvmError::Usage("a faust_memory_manager callback is null".to_owned());
        Ok(Self::V1 {
            context: table.context,
            table: FaustMemoryManagerCopy {
                begin: table.begin.ok_or_else(missing)?,
                info: table.info.ok_or_else(missing)?,
                end: table.end.ok_or_else(missing)?,
                allocate: table.allocate.ok_or_else(missing)?,
                destroy: table.destroy.ok_or_else(missing)?,
            },
        })
    }

    /// Whether `other` is the same manager (rebinding it is a no-op).
    pub(crate) fn same_identity(self, other: Self) -> bool {
        match (self, other) {
            (
                Self::V1 {
                    context: a,
                    table: x,
                },
                Self::V1 {
                    context: b,
                    table: y,
                },
            ) => {
                a == b
                    && x.begin as usize == y.begin as usize
                    && x.info as usize == y.info as usize
                    && x.end as usize == y.end as usize
                    && x.allocate as usize == y.allocate as usize
                    && x.destroy as usize == y.destroy as usize
            }
            (
                Self::Legacy {
                    context: a,
                    allocate: x,
                    destroy: d,
                },
                Self::Legacy {
                    context: b,
                    allocate: y,
                    destroy: e,
                },
            ) => a == b && x as usize == y as usize && d as usize == e as usize,
            _ => false,
        }
    }

    /// Describes the runtime-allocated zones (the legacy glue cannot).
    pub(crate) fn describe(self, analysis: &Mem0Analysis) -> Result<(), LlvmError> {
        let Self::V1 { context, table } = self else {
            return Ok(());
        };
        let zones: Vec<&MemoryZone> = analysis
            .memory_layout
            .zones
            .iter()
            .filter(|zone| zone.runtime_allocated)
            .collect();
        let too_large = |what: &str, zone: &MemoryZone| {
            LlvmError::Usage(format!("mem0 {what} too large for `{}`", zone.name))
        };
        // SAFETY: the host's validated callbacks with its own context.
        unsafe { (table.begin)(context, zones.len()) };
        for zone in zones {
            let name = CString::new(zone.name.as_str()).map_err(|_| {
                LlvmError::Usage(format!("mem0 zone name contains NUL: `{}`", zone.name))
            })?;
            let count =
                usize::try_from(zone.element_count).map_err(|_| too_large("count", zone))?;
            let size = usize::try_from(zone.size_bytes).map_err(|_| too_large("size", zone))?;
            let align =
                usize::try_from(zone.alignment).map_err(|_| too_large("alignment", zone))?;
            // SAFETY: as above; `name` outlives the call.
            unsafe {
                (table.info)(
                    context,
                    name.as_ptr(),
                    ffi_memory_type(zone.memory_type),
                    count,
                    size,
                    align,
                    zone.reads,
                    zone.writes,
                );
            }
        }
        // SAFETY: as above.
        unsafe { (table.end)(context) };
        Ok(())
    }

    /// Allocates one zeroed zone.
    pub(crate) fn allocate(
        self,
        name: &str,
        size: usize,
        align: usize,
    ) -> Result<Allocation, LlvmError> {
        // SAFETY: the host's callbacks; a result is checked before use.
        let raw = unsafe {
            match self {
                Self::V1 { context, table } => (table.allocate)(context, size, align),
                Self::Legacy {
                    context, allocate, ..
                } => allocate(context, size),
            }
        }
        .cast::<u8>();
        let ptr = NonNull::new(raw).ok_or_else(|| {
            LlvmError::Usage(format!("the memory manager failed to allocate `{name}`"))
        })?;
        let allocation = Allocation {
            ptr,
            size,
            align,
            binding: self,
        };
        if !(raw as usize).is_multiple_of(align.max(1)) {
            // Dropping `allocation` gives the storage back.
            return Err(LlvmError::Usage(format!(
                "the memory manager returned misaligned storage for `{name}`"
            )));
        }
        // SAFETY: `size` writable bytes the manager just returned.
        unsafe { raw.write_bytes(0, size) };
        Ok(allocation)
    }
}

/// One allocation, given back to its manager when dropped.
pub(crate) struct Allocation {
    ptr: NonNull<u8>,
    size: usize,
    align: usize,
    binding: Binding,
}

// SAFETY: ownership is unique; see `Binding`.
unsafe impl Send for Allocation {}

impl Allocation {
    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: storage this manager allocated, given back once.
        unsafe {
            match self.binding {
                Binding::V1 { context, table } => {
                    (table.destroy)(context, self.ptr.as_ptr().cast(), self.size, self.align);
                }
                Binding::Legacy {
                    context, destroy, ..
                } => destroy(context, self.ptr.as_ptr().cast()),
            }
        }
    }
}

/// The instance zones a `-mem0` instance allocates: `(name, struct offset,
/// size, alignment)`.
pub(crate) struct Mem0Plan {
    pub(crate) analysis: Mem0Analysis,
    pub(crate) object: (usize, usize),
    pub(crate) instance_zones: Vec<(String, usize, usize, usize)>,
    /// `(name, slot address, size, alignment)` of each class zone.
    pub(crate) class_zones: Vec<(String, usize, usize, usize)>,
}

/// The factory side of `-mem0`, behind the factory's mutex.
#[derive(Default)]
pub(crate) struct MemoryState {
    pub(crate) binding: Option<Binding>,
    /// The class zones, once allocated; their slots point into them.
    pub(crate) class: Option<Vec<(usize, Allocation)>>,
    /// The sample rate `staticInit` last filled the class tables for.
    pub(crate) class_sample_rate: Option<i32>,
    pub(crate) live_instances: usize,
}

impl Drop for MemoryState {
    fn drop(&mut self) {
        if let Some(class) = self.class.as_mut() {
            // Clear the JIT's slots, then give the storage back in reverse
            // allocation order.
            for (slot, _) in class.iter().rev() {
                // SAFETY: a pointer slot in the JIT data, alive as long as
                // the engine, which outlives this state.
                unsafe { (*slot as *mut *mut u8).write(std::ptr::null_mut()) };
            }
            while class.pop().is_some() {}
        }
    }
}

impl Mem0Plan {
    /// Allocates the class zones and fills the JIT's pointer slots.
    pub(crate) fn allocate_class(
        &self,
        binding: Binding,
    ) -> Result<Vec<(usize, Allocation)>, LlvmError> {
        let mut class = Vec::new();
        for (name, slot, size, align) in &self.class_zones {
            let allocation = binding.allocate(name, *size, *align)?;
            // SAFETY: the pointer slot global of this zone in the JIT data.
            unsafe { (*slot as *mut *mut u8).write(allocation.as_ptr()) };
            class.push((*slot, allocation));
        }
        Ok(class)
    }

    /// Allocates an instance: the object, then each instance buffer, whose
    /// address goes to its field.
    pub(crate) fn allocate_instance(
        &self,
        binding: Binding,
    ) -> Result<(Allocation, Vec<Allocation>), LlvmError> {
        let (size, align) = self.object;
        let object = binding.allocate("dsp", size, align)?;
        let mut buffers = Vec::new();
        for (name, offset, size, align) in &self.instance_zones {
            let buffer = binding.allocate(name, *size, *align)?;
            // SAFETY: a pointer-sized field inside the object, at an offset
            // the data layout aligned for a pointer.
            unsafe {
                object
                    .as_ptr()
                    .add(*offset)
                    .cast::<*mut u8>()
                    .write(buffer.as_ptr());
            }
            buffers.push(buffer);
        }
        Ok((object, buffers))
    }
}

/// The names of the zones the struct and the statics hold by pointer.
pub(crate) fn external_names(analysis: &Mem0Analysis) -> (Vec<String>, Vec<String>) {
    let zones = &analysis.memory_layout.zones;
    let fields = zones
        .iter()
        .filter(|z| z.scope == MemoryScope::Instance && z.role == MemoryRole::InstanceBuffer)
        .map(|z| z.name.clone())
        .collect();
    let statics = zones
        .iter()
        .filter(|z| z.scope == MemoryScope::Class && z.role == MemoryRole::StaticTable)
        .map(|z| z.name.clone())
        .collect();
    (fields, statics)
}

fn ffi_memory_type(memory_type: MemoryType) -> FaustMemoryType {
    match memory_type {
        MemoryType::Int32 => FaustMemoryType::Int32,
        MemoryType::Int32Ptr => FaustMemoryType::Int32Ptr,
        MemoryType::Float32 => FaustMemoryType::Float32,
        MemoryType::Float32Ptr => FaustMemoryType::Float32Ptr,
        MemoryType::Float64 => FaustMemoryType::Float64,
        MemoryType::Float64Ptr => FaustMemoryType::Float64Ptr,
        MemoryType::Quad => FaustMemoryType::Quad,
        MemoryType::QuadPtr => FaustMemoryType::QuadPtr,
        MemoryType::FixedPoint => FaustMemoryType::FixedPoint,
        MemoryType::FixedPointPtr => FaustMemoryType::FixedPointPtr,
        MemoryType::Object => FaustMemoryType::Object,
        MemoryType::ObjectPtr => FaustMemoryType::ObjectPtr,
        MemoryType::Sound => FaustMemoryType::Sound,
        MemoryType::SoundPtr => FaustMemoryType::SoundPtr,
        MemoryType::Int64 => FaustMemoryType::Int64,
        MemoryType::Int64Ptr => FaustMemoryType::Int64Ptr,
        MemoryType::Bool => FaustMemoryType::Bool,
        MemoryType::BoolPtr => FaustMemoryType::BoolPtr,
    }
}
