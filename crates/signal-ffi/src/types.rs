//! Types and structure of Signals: interval, nature, sub-signals.
//!
//! # Source provenance (C++)
//! `getSigInterval`, `setSigInterval`, `getSigNature` and `sigBranches` of
//! `compiler/box_signal_api.cpp`.
//!
//! # Mapping status
//! Additions of this port: the reference declares these functions in
//! `libfaust-signal.h` only. C++ reads the type property of a signal, which
//! only `simplifyToNormalForm` sets, and asserts without it. Here the
//! simplification records its types in the shared context in the same way, and a
//! signal that has none is typed on demand.

use std::collections::HashMap;
use std::ffi::{c_double, c_int, c_void};

use normalize::normalform::{NormalFormOpts, prepare_signals};
use sigtype::{Nature, SigType};
use tlib::TreeId;
use tree_ffi::{
    FfiSignalType, FfiTreeContext, SType, with_global_context as with_ctx, write_out_int,
    write_out_real,
};

/// Records the types of a normal form.
pub(crate) fn record_types(ctx: &mut FfiTreeContext, types: &HashMap<TreeId, SigType>) {
    for (signal, ty) in types {
        ctx.set_signal_type(*signal, ffi_type(ty));
    }
}

fn ffi_type(ty: &SigType) -> FfiSignalType {
    let interval = ty.interval();
    FfiSignalType {
        nature: match ty.nature() {
            Nature::Int => SType::kSInt,
            Nature::Real | Nature::Any => SType::kSReal,
        },
        lo: interval.lo(),
        hi: interval.hi(),
        lsb: interval.lsb(),
    }
}

/// The recorded type of a signal, or the inferred one, then recorded. `None`
/// for a signal that cannot be typed alone, such as the body of a recursion
/// outside its group.
fn type_of(ctx: &mut FfiTreeContext, signal: TreeId) -> Option<FfiSignalType> {
    if let Some(ty) = ctx.signal_type(signal) {
        return Some(ty);
    }
    let ui = box_ffi::signal_only_root_ui(ctx, "FaustDSP");
    let opts = NormalFormOpts {
        skip_promotion: true,
    };
    let (typed, types) = prepare_signals(&mut ctx.arena, &ui, signal, &opts).ok()?;
    let ty = ffi_type(types.get(&typed)?);
    ctx.set_signal_type(signal, ty);
    Some(ty)
}

#[unsafe(no_mangle)]
/// Gives the interval of a Signal (C++ `getSigInterval`); false, writing
/// nothing, when it cannot be typed.
///
/// # Safety
/// `s` may be null or a valid Signal handle; the other pointers must be null or
/// writable.
pub unsafe extern "C" fn CgetSigInterval(
    s: *mut c_void,
    lo: *mut c_double,
    hi: *mut c_double,
    lsb: *mut c_int,
) -> bool {
    with_ctx(|ctx| {
        let Some(ty) = ctx.decode(s).and_then(|signal| type_of(ctx, signal)) else {
            return false;
        };
        // SAFETY: the pointers are null or writable, by the caller's contract.
        unsafe {
            write_out_real(lo, ty.lo);
            write_out_real(hi, ty.hi);
            write_out_int(lsb, ty.lsb);
        }
        true
    })
}

#[unsafe(no_mangle)]
/// Sets the interval of a Signal (C++ `setSigInterval`); false when it cannot
/// be typed.
///
/// As in C++, the lowest double as `lo` and the highest one as `hi` keep the
/// present bound. `CgetSigInterval` gives the new interval until the signal is
/// simplified again. The source generation of this port infers its own
/// intervals and does not read it.
///
/// # Safety
/// `s` may be null or a valid Signal handle.
pub unsafe extern "C" fn CsetSigInterval(
    s: *mut c_void,
    lo: c_double,
    hi: c_double,
    lsb: c_int,
) -> bool {
    with_ctx(|ctx| {
        let Some(signal) = ctx.decode(s) else {
            return false;
        };
        let Some(mut ty) = type_of(ctx, signal) else {
            return false;
        };
        if lo != f64::MIN {
            ty.lo = lo;
        }
        if hi != f64::MAX {
            ty.hi = hi;
        }
        ty.lsb = lsb;
        ctx.set_signal_type(signal, ty);
        true
    })
}

#[unsafe(no_mangle)]
/// Returns the nature of a Signal, integer or real (C++ `getSigNature`);
/// `kSReal` when it cannot be typed.
///
/// # Safety
/// `s` may be null or a valid Signal handle.
pub extern "C" fn CgetSigNature(s: *mut c_void) -> SType {
    with_ctx(|ctx| {
        ctx.decode(s)
            .and_then(|signal| type_of(ctx, signal))
            .map_or(SType::kSReal, |ty| ty.nature)
    })
}

#[unsafe(no_mangle)]
/// Returns the null-terminated array of the branches of a Signal tree (C++
/// `sigBranches`), to release with `freeCMemory`; null for a null or unknown
/// handle.
///
/// They are the branches of this port's trees. They are those of C++ for the
/// operators, but a slider holds the number of its control where C++ holds its
/// label and range: read those with `CisSigHSlider` and the like.
///
/// # Safety
/// `s` may be null or a valid Signal handle.
pub extern "C" fn CsigBranches(s: *mut c_void) -> *mut *mut c_void {
    with_ctx(|ctx| {
        let branches = ctx
            .decode(s)
            .and_then(|signal| ctx.arena.node(signal))
            .map(|node| node.children.as_slice().to_vec());
        let Some(branches) = branches else {
            return std::ptr::null_mut();
        };
        let handles = branches.into_iter().map(|b| ctx.encode(b)).collect();
        ctx.alloc_handle_ptr_array(handles)
    })
}
