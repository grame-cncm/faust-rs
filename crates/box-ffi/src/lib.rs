//! `box-ffi` — C/C++ export layer for Faust box construction/manipulation.
//!
//! # Overview
//! This crate exports a Faust-compatible C API (`Cbox*`, `CisBox*`, conversion
//! helpers) and companion C++ wrapper headers.
//!
//! The implementation is backed by:
//! - [`boxes::BoxBuilder`] / [`boxes::match_box`] for box construction/matching,
//! - [`tlib::TreeArena`] for hash-consed node storage,
//! - selected compiler pipeline steps for conversion APIs
//!   (`CDSPToBoxes`, `CboxesToSignals*`, `CcreateSourceFromBoxes`).
//!
//! # Context model
//! A process-global context (`createLibContext` / `destroyLibContext`) owns one
//! mutable arena and maps opaque C handles (`Box`/`Signal`) to arena node ids.
//!
//! # Safety model
//! All exported functions follow C ABI contracts. Pointers are validated at
//! entry points; invalid pointers produce null/false/0 results and, when
//! applicable, write error text in the provided error buffer.
//!
//! # Mapping status
//! The exported symbol names intentionally mirror Faust C++ headers
//! (`libfaust-box-c.h` / `libfaust-box.h`). The matchers test the same node
//! kinds as their C++ originals; `CisBoxError` is always false, this port having
//! no error box. `CboxFFunN` and the functions of [`inspect`] are additions: the
//! reference has them in C++ only.

#![allow(unsafe_code)]
#![allow(non_snake_case)] // FFI parity requires preserving C API symbol names.

mod adopt;
mod controls;
mod inspect;
mod print;
mod source;

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void};

use boxes::{BoxBuilder, BoxMatch, match_box};
use compiler::{CompileOptionArgs, Compiler};
pub use controls::signal_only_root_ui;
use ffi_common::CompleteError;
pub use inspect::*;
pub use print::{CprintBox, CprintSignal};
use propagate::{ArityCache, PropagateUiOptions, box_arity_typed, try_build_flat_box};
pub use source::{
    BoxFfiFirModule, export_fir_from_box_handle, export_fir_from_signal_array_handle,
    export_source_from_signal_array_handle,
};
use tlib::{NodeKind, TreeArena, TreeId, de_bruijn_to_sym, tree_to_double, tree_to_int};
use tree_ffi::{
    FfiTreeContext as BoxContext, read_c_string as unsafe_read_label, read_c_string_array,
    read_stype_array, read_stype_slice, reset_global_context as reset_shared_context,
    with_global_context as with_ctx, write_out_handle as unsafe_write_out_box,
    write_out_int as unsafe_write_out_int, write_out_real as unsafe_write_out_real,
};
pub use tree_ffi::{SOperator, SType};

/// Builds `x : op` helper shape used by unary `...Aux` APIs.
fn unary_aux(ctx: &mut BoxContext, x: TreeId, op: TreeId) -> TreeId {
    let mut b = BoxBuilder::new(&mut ctx.arena);
    b.seq(x, op)
}

/// Builds `(left, right) : op` helper shape used by binary `...Aux` APIs.
fn binary_aux(ctx: &mut BoxContext, left: TreeId, right: TreeId, op: TreeId) -> TreeId {
    let mut b = BoxBuilder::new(&mut ctx.arena);
    let par = b.par(left, right);
    b.seq(par, op)
}

/// Builds `(a, b0, c) : op` helper shape used by ternary `...Aux` APIs.
fn ternary_aux(ctx: &mut BoxContext, a: TreeId, b0: TreeId, c: TreeId, op: TreeId) -> TreeId {
    let mut b = BoxBuilder::new(&mut ctx.arena);
    let par = b.par(a, b0);
    let par = b.par(par, c);
    b.seq(par, op)
}

/// Builds `(a, b0, c, d) : op` helper shape used by quaternary `...Aux` APIs.
fn quaternary_aux(
    ctx: &mut BoxContext,
    a: TreeId,
    b0: TreeId,
    c: TreeId,
    d: TreeId,
    op: TreeId,
) -> TreeId {
    let mut b = BoxBuilder::new(&mut ctx.arena);
    let par = b.par(a, b0);
    let par = b.par(par, c);
    let par = b.par(par, d);
    b.seq(par, op)
}

/// Interns one optional C label in the shared FFI context.
fn label_tree(ctx: &mut BoxContext, label: *const c_char) -> Option<TreeId> {
    unsafe { ctx.label_tree(label) }
}

/// Reads one optional C string and converts it to owned UTF-8.
fn read_label(label: *const c_char) -> Option<String> {
    unsafe { unsafe_read_label(label) }
}

/// Writes one box handle result to an optional out-pointer.
fn write_out_box(ctx: &mut BoxContext, out: *mut *mut c_void, value: TreeId) {
    unsafe { unsafe_write_out_box(ctx, out, value) }
}

/// Writes one integer result to an optional out-pointer.
fn write_out_int(out: *mut c_int, value: i32) {
    unsafe { unsafe_write_out_int(out, value) }
}

/// Writes one floating-point result to an optional out-pointer.
fn write_out_real(out: *mut f64, value: f64) {
    unsafe { unsafe_write_out_real(out, value) }
}

/// Maps [`SOperator`] values to primitive box constructor nodes.
fn op_primitive(builder: &mut BoxBuilder<'_>, op: SOperator) -> TreeId {
    match op {
        SOperator::kAdd => builder.add(),
        SOperator::kSub => builder.sub(),
        SOperator::kMul => builder.mul(),
        SOperator::kDiv => builder.div(),
        SOperator::kRem => builder.rem(),
        SOperator::kLsh => builder.lsh(),
        SOperator::kARsh => builder.rsh(),
        SOperator::kLRsh => builder.lrsh(),
        SOperator::kGT => builder.gt(),
        SOperator::kLT => builder.lt(),
        SOperator::kGE => builder.ge(),
        SOperator::kLE => builder.le(),
        SOperator::kEQ => builder.eq(),
        SOperator::kNE => builder.ne(),
        SOperator::kAND => builder.and(),
        SOperator::kOR => builder.or(),
        SOperator::kXOR => builder.xor(),
    }
}

/// Deep-imports one source tree from another arena into the local context arena.
///
/// This preserves structural sharing through `memo` while rebuilding nodes in
/// the destination arena.
fn import_tree_rec(
    src: &TreeArena,
    dst: &mut TreeArena,
    node: TreeId,
    memo: &mut HashMap<u32, TreeId>,
) -> Option<TreeId> {
    if let Some(mapped) = memo.get(&node.as_u32()).copied() {
        return Some(mapped);
    }
    let src_node = src.node(node)?;
    let mut mapped_children = Vec::with_capacity(src_node.children.len());
    for child in src_node.children.as_slice() {
        mapped_children.push(import_tree_rec(src, dst, *child, memo)?);
    }
    let kind = match &src_node.kind {
        // A tag number means something in its own arena only.
        NodeKind::Tag(tag) => NodeKind::Tag(dst.intern_tag(src.tag_name(*tag)?)),
        kind => kind.clone(),
    };
    let mapped = dst.intern(kind, &mapped_children);
    memo.insert(node.as_u32(), mapped);
    Some(mapped)
}

#[unsafe(no_mangle)]
/// Initializes/reinitializes the process-global box compilation context.
///
/// # Safety
/// This function does not dereference caller pointers.
pub extern "C" fn createLibContext() {
    reset_shared_context();
}

#[unsafe(no_mangle)]
/// Destroys the global context by resetting all arena/handle state.
///
/// # Safety
/// This function does not dereference caller pointers.
pub extern "C" fn destroyLibContext() {
    reset_shared_context();
}

#[cfg_attr(feature = "standalone-capi-globals", unsafe(no_mangle))]
/// Free a C string or a `Box*`/`Signal*` array returned by this library.
///
/// Same implementation as the `freeCMemory` that `libfaust-rs` exports
/// (`interp-ffi`'s): [`ffi_common::free_c_memory`].
///
/// # Safety
/// `ptr` must be null or a pointer previously returned by this library for a
/// string or array result, not yet freed.
pub unsafe extern "C" fn freeCMemory(ptr: *mut c_void) {
    unsafe { ffi_common::free_c_memory(ptr) }
}

#[unsafe(no_mangle)]
/// Predicate equivalent to Faust `isNil`.
///
/// # Safety
/// `b` may be null or a valid box handle.
pub extern "C" fn CisNil(b: *mut c_void) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return true;
        };
        ctx.arena.is_nil(id)
    })
}

#[unsafe(no_mangle)]
/// Converts a tree atom to integer (`0` when non-integer or out-of-range).
///
/// # Safety
/// `b` may be null or a valid tree handle.
pub extern "C" fn Ctree2int(b: *mut c_void) -> c_int {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return 0;
        };
        tree_to_int(&ctx.arena, id)
            .and_then(|v| c_int::try_from(v).ok())
            .unwrap_or_default()
    })
}

#[unsafe(no_mangle)]
/// Converts a tree atom to text (caller frees returned C string with `freeCMemory`).
///
/// # Safety
/// `b` may be null or a valid tree handle.
pub extern "C" fn Ctree2str(b: *mut c_void) -> *const c_char {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return std::ptr::null();
        };
        let Some(name) = ctx.text(id) else {
            eprintln!(
                "ERROR : the parameter must be a symbol known at compile time : {:?}",
                ctx.arena.kind(id)
            );
            return std::ptr::null();
        };
        ffi_common::alloc_c_string(name) as *const c_char
    })
}

#[unsafe(no_mangle)]
/// Creates one integer constant box.
///
/// # Safety
/// This function does not dereference caller pointers.
pub extern "C" fn CboxInt(n: c_int) -> *mut c_void {
    with_ctx(|ctx| {
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.int(n)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates one floating-point constant box.
///
/// # Safety
/// This function does not dereference caller pointers.
pub extern "C" fn CboxReal(n: f64) -> *mut c_void {
    with_ctx(|ctx| {
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.real(n)
        };
        ctx.encode(id)
    })
}

macro_rules! prim0 {
    ($name:ident, $method:ident) => {
        #[unsafe(no_mangle)]
        #[doc = concat!(
                                                            "Constructs primitive box node `",
                                                            stringify!($name),
                                                            "` (no operand form)."
                                                        )]
        ///
        /// # Safety
        /// This function does not dereference raw pointers.
        pub extern "C" fn $name() -> *mut c_void {
            with_ctx(|ctx| {
                let id = {
                    let mut b = BoxBuilder::new(&mut ctx.arena);
                    b.$method()
                };
                ctx.encode(id)
            })
        }
    };
}

macro_rules! prim2 {
    ($name:ident, $method:ident) => {
        #[unsafe(no_mangle)]
        #[doc = concat!(
                                                                    "Constructs composite node `",
                                                                    stringify!($name),
                                                                    "` from two input box handles."
                                                                )]
        ///
        /// # Safety
        /// `x` and `y` must be valid box handles created by this library.
        pub extern "C" fn $name(x: *mut c_void, y: *mut c_void) -> *mut c_void {
            with_ctx(|ctx| {
                let (Some(x), Some(y)) = (ctx.decode(x), ctx.decode(y)) else {
                    return std::ptr::null_mut();
                };
                let id = {
                    let mut b = BoxBuilder::new(&mut ctx.arena);
                    b.$method(x, y)
                };
                ctx.encode(id)
            })
        }
    };
}

macro_rules! unop {
    ($prim:ident, $aux:ident, $method:ident) => {
        prim0!($prim, $method);
        #[unsafe(no_mangle)]
        #[doc = concat!(
                                                                    "Builds auxiliary unary form `",
                                                                    stringify!($aux),
                                                                    "` as `(x) : ",
                                                                    stringify!($prim),
                                                                    "`."
                                                                )]
        ///
        /// # Safety
        /// `x` must be a valid box handle created by this library.
        pub extern "C" fn $aux(x: *mut c_void) -> *mut c_void {
            with_ctx(|ctx| {
                let Some(x) = ctx.decode(x) else {
                    return std::ptr::null_mut();
                };
                let op = {
                    let mut b = BoxBuilder::new(&mut ctx.arena);
                    b.$method()
                };
                let id = unary_aux(ctx, x, op);
                ctx.encode(id)
            })
        }
    };
}

macro_rules! binop {
    ($prim:ident, $aux:ident, $method:ident) => {
        prim0!($prim, $method);
        #[unsafe(no_mangle)]
        #[doc = concat!(
                                                            "Builds auxiliary binary form `",
                                                            stringify!($aux),
                                                            "` as `(x, y) : ",
                                                            stringify!($prim),
                                                            "`."
                                                        )]
        ///
        /// # Safety
        /// `x` and `y` must be valid box handles created by this library.
        pub extern "C" fn $aux(x: *mut c_void, y: *mut c_void) -> *mut c_void {
            with_ctx(|ctx| {
                let (Some(x), Some(y)) = (ctx.decode(x), ctx.decode(y)) else {
                    return std::ptr::null_mut();
                };
                let op = {
                    let mut b = BoxBuilder::new(&mut ctx.arena);
                    b.$method()
                };
                let id = binary_aux(ctx, x, y, op);
                ctx.encode(id)
            })
        }
    };
}

prim0!(CboxWire, wire);
prim0!(CboxCut, cut);
prim2!(CboxSeq, seq);
prim2!(CboxPar, par);
prim2!(CboxSplit, split);
prim2!(CboxMerge, merge);
prim2!(CboxRec, rec);
prim2!(CboxFad, forward_ad);
prim2!(CboxRad, reverse_ad);

#[unsafe(no_mangle)]
/// Creates a 3-way parallel composition.
///
/// # Safety
/// `x`, `y`, and `z` must be valid box handles created by this library.
pub extern "C" fn CboxPar3(x: *mut c_void, y: *mut c_void, z: *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(x), Some(y), Some(z)) = (ctx.decode(x), ctx.decode(y), ctx.decode(z)) else {
            return std::ptr::null_mut();
        };
        // Right-nested, as C++ `boxPar3`: `x, (y, z)`.
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            let p = b.par(y, z);
            b.par(x, p)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a 4-way parallel composition.
///
/// # Safety
/// All arguments must be valid box handles created by this library.
pub extern "C" fn CboxPar4(
    a: *mut c_void,
    b0: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(a), Some(b0), Some(c), Some(d)) =
            (ctx.decode(a), ctx.decode(b0), ctx.decode(c), ctx.decode(d))
        else {
            return std::ptr::null_mut();
        };
        // Right-nested, as C++ `boxPar4`: `a, (b, (c, d))`.
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            let p = b.par(c, d);
            let p = b.par(b0, p);
            b.par(a, p)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a 5-way parallel composition.
///
/// # Safety
/// All arguments must be valid box handles created by this library.
pub extern "C" fn CboxPar5(
    a: *mut c_void,
    b0: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
    e: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(a), Some(b0), Some(c), Some(d), Some(e)) = (
            ctx.decode(a),
            ctx.decode(b0),
            ctx.decode(c),
            ctx.decode(d),
            ctx.decode(e),
        ) else {
            return std::ptr::null_mut();
        };
        // Right-nested, as C++ `boxPar5`: `a, (b, (c, (d, e)))`.
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            let p = b.par(d, e);
            let p = b.par(c, p);
            let p = b.par(b0, p);
            b.par(a, p)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a route box from `n`, `m`, and route specification.
///
/// # Safety
/// All arguments must be valid box handles created by this library.
pub extern "C" fn CboxRoute(n: *mut c_void, m: *mut c_void, r: *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(n), Some(m), Some(r)) = (ctx.decode(n), ctx.decode(m), ctx.decode(r)) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.route(n, m, r)
        };
        ctx.encode(id)
    })
}

prim0!(CboxDelay, delay);
unop!(CboxIntCast, CboxIntCastAux, int_cast);
unop!(CboxFloatCast, CboxFloatCastAux, float_cast);
unop!(CboxAbs, CboxAbsAux, abs);
unop!(CboxAcos, CboxAcosAux, acos);
unop!(CboxTan, CboxTanAux, tan);
unop!(CboxSqrt, CboxSqrtAux, sqrt);
unop!(CboxSin, CboxSinAux, sin);
unop!(CboxRint, CboxRintAux, rint);
unop!(CboxRound, CboxRoundAux, round);
unop!(CboxLog, CboxLogAux, log);
unop!(CboxLog10, CboxLog10Aux, log10);
unop!(CboxFloor, CboxFloorAux, floor);
unop!(CboxExp, CboxExpAux, exp);
unop!(CboxExp10, CboxExp10Aux, exp10);
unop!(CboxCos, CboxCosAux, cos);
unop!(CboxCeil, CboxCeilAux, ceil);
unop!(CboxAtan, CboxAtanAux, atan);
unop!(CboxAsin, CboxAsinAux, asin);

binop!(CboxAdd, CboxAddAux, add);
binop!(CboxSub, CboxSubAux, sub);
binop!(CboxMul, CboxMulAux, mul);
binop!(CboxDiv, CboxDivAux, div);
binop!(CboxRem, CboxRemAux, rem);
binop!(CboxLeftShift, CboxLeftShiftAux, lsh);
binop!(CboxLRightShift, CboxLRightShiftAux, lrsh);
binop!(CboxARightShift, CboxARightShiftAux, rsh);
binop!(CboxGT, CboxGTAux, gt);
binop!(CboxLT, CboxLTAux, lt);
binop!(CboxGE, CboxGEAux, ge);
binop!(CboxLE, CboxLEAux, le);
binop!(CboxEQ, CboxEQAux, eq);
binop!(CboxNE, CboxNEAux, ne);
binop!(CboxAND, CboxANDAux, and);
binop!(CboxOR, CboxORAux, or);
binop!(CboxXOR, CboxXORAux, xor);
binop!(CboxRemainder, CboxRemainderAux, remainder);
binop!(CboxPow, CboxPowAux, pow);
binop!(CboxMin, CboxMinAux, min);
binop!(CboxMax, CboxMaxAux, max);
binop!(CboxFmod, CboxFmodAux, fmod);
binop!(CboxAtan2, CboxAtan2Aux, atan2);

prim0!(CboxReadOnlyTable, read_only_table);
prim0!(CboxWriteReadTable, write_read_table);
prim0!(CboxSelect2, select2);
prim0!(CboxSelect3, select3);
prim0!(CboxAttach, attach);

#[unsafe(no_mangle)]
/// Builds read-only table auxiliary form `(n, init, ridx) : readOnlyTable`.
///
/// # Safety
/// All arguments must be valid box handles created by this library.
pub extern "C" fn CboxReadOnlyTableAux(
    n: *mut c_void,
    init: *mut c_void,
    ridx: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(n), Some(init), Some(ridx)) = (ctx.decode(n), ctx.decode(init), ctx.decode(ridx))
        else {
            return std::ptr::null_mut();
        };
        let op = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.read_only_table()
        };
        let id = ternary_aux(ctx, n, init, ridx, op);
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Builds write-read table auxiliary form
/// `(n, init, widx, wsig, ridx) : writeReadTable`.
///
/// # Safety
/// All arguments must be valid box handles created by this library.
pub extern "C" fn CboxWriteReadTableAux(
    n: *mut c_void,
    init: *mut c_void,
    widx: *mut c_void,
    wsig: *mut c_void,
    ridx: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(n), Some(init), Some(widx), Some(wsig), Some(ridx)) = (
            ctx.decode(n),
            ctx.decode(init),
            ctx.decode(widx),
            ctx.decode(wsig),
            ctx.decode(ridx),
        ) else {
            return std::ptr::null_mut();
        };
        let op = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.write_read_table()
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            let par = b.par(n, init);
            let par = b.par(par, widx);
            let par = b.par(par, wsig);
            let par = b.par(par, ridx);
            b.seq(par, op)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Builds soundfile auxiliary form `((part, ridx) : soundfile(label, chan))`.
///
/// The name is that of the reference, `CoxSoundfileAux` and not `CboxSoundfileAux`
/// (`compiler/box_signal_api.cpp`, `libfaust-box-c.h`): its clients link to it.
///
/// # Safety
/// `label` must be a valid C string, and the other arguments valid box handles
/// created by this library.
pub extern "C" fn CoxSoundfileAux(
    label: *const c_char,
    chan: *mut c_void,
    part: *mut c_void,
    ridx: *mut c_void,
) -> *mut c_void {
    CboxSeq(CboxPar(part, ridx), CboxSoundfile(label, chan))
}

#[unsafe(no_mangle)]
/// Builds select2 auxiliary form `(selector, b1, b2) : select2`.
///
/// # Safety
/// All arguments must be valid box handles created by this library.
pub extern "C" fn CboxSelect2Aux(
    selector: *mut c_void,
    b1: *mut c_void,
    b2: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(selector), Some(b1), Some(b2)) =
            (ctx.decode(selector), ctx.decode(b1), ctx.decode(b2))
        else {
            return std::ptr::null_mut();
        };
        let op = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.select2()
        };
        let id = ternary_aux(ctx, selector, b1, b2, op);
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Builds select3 auxiliary form `(selector, b1, b2, b3) : select3`.
///
/// # Safety
/// All arguments must be valid box handles created by this library.
pub extern "C" fn CboxSelect3Aux(
    selector: *mut c_void,
    b1: *mut c_void,
    b2: *mut c_void,
    b3: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(selector), Some(b1), Some(b2), Some(b3)) = (
            ctx.decode(selector),
            ctx.decode(b1),
            ctx.decode(b2),
            ctx.decode(b3),
        ) else {
            return std::ptr::null_mut();
        };
        let op = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.select3()
        };
        let id = quaternary_aux(ctx, selector, b1, b2, b3, op);
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Builds attach auxiliary form `(b1, b2) : attach`.
///
/// # Safety
/// `b1` and `b2` must be valid box handles created by this library.
pub extern "C" fn CboxAttachAux(b1: *mut c_void, b2: *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(b1), Some(b2)) = (ctx.decode(b1), ctx.decode(b2)) else {
            return std::ptr::null_mut();
        };
        let op = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.attach()
        };
        let id = binary_aux(ctx, b1, b2, op);
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Build a waveform box from a null-terminated array of box handles.
///
/// # Safety
/// `wf` must point to a null-terminated array of valid box handles.
pub unsafe extern "C" fn CboxWaveform(wf: *const *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        if wf.is_null() {
            return std::ptr::null_mut();
        }
        let mut values = Vec::new();
        let mut idx = 0usize;
        loop {
            let ptr = unsafe { *wf.add(idx) };
            if ptr.is_null() {
                break;
            }
            let Some(id) = ctx.decode(ptr) else {
                return std::ptr::null_mut();
            };
            values.push(id);
            idx += 1;
        }
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.waveform(&values)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a soundfile box from label + channel-count expression.
///
/// # Safety
/// `label` must be a valid C string and `chan` a valid box handle.
pub extern "C" fn CboxSoundfile(label: *const c_char, chan: *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        let Some(chan) = ctx.decode(chan) else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.soundfile(lbl, chan)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a button UI box.
///
/// # Safety
/// `label` must be a valid C string.
pub extern "C" fn CboxButton(label: *const c_char) -> *mut c_void {
    with_ctx(|ctx| {
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.button(lbl)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a checkbox UI box.
///
/// # Safety
/// `label` must be a valid C string.
pub extern "C" fn CboxCheckbox(label: *const c_char) -> *mut c_void {
    with_ctx(|ctx| {
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.checkbox(lbl)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a vertical slider UI box.
///
/// # Safety
/// `label` must be a valid C string; numeric arguments must be valid box handles.
pub extern "C" fn CboxVSlider(
    label: *const c_char,
    init: *mut c_void,
    min: *mut c_void,
    max: *mut c_void,
    step: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(init), Some(min), Some(max), Some(step)) = (
            ctx.decode(init),
            ctx.decode(min),
            ctx.decode(max),
            ctx.decode(step),
        ) else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.vslider(lbl, init, min, max, step)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a horizontal slider UI box.
///
/// # Safety
/// `label` must be a valid C string; numeric arguments must be valid box handles.
pub extern "C" fn CboxHSlider(
    label: *const c_char,
    init: *mut c_void,
    min: *mut c_void,
    max: *mut c_void,
    step: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(init), Some(min), Some(max), Some(step)) = (
            ctx.decode(init),
            ctx.decode(min),
            ctx.decode(max),
            ctx.decode(step),
        ) else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.hslider(lbl, init, min, max, step)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a numeric entry UI box.
///
/// # Safety
/// `label` must be a valid C string; numeric arguments must be valid box handles.
pub extern "C" fn CboxNumEntry(
    label: *const c_char,
    init: *mut c_void,
    min: *mut c_void,
    max: *mut c_void,
    step: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(init), Some(min), Some(max), Some(step)) = (
            ctx.decode(init),
            ctx.decode(min),
            ctx.decode(max),
            ctx.decode(step),
        ) else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.num_entry(lbl, init, min, max, step)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a vertical bargraph UI box.
///
/// # Safety
/// `label` must be a valid C string; range arguments must be valid box handles.
pub extern "C" fn CboxVBargraph(
    label: *const c_char,
    min: *mut c_void,
    max: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(min), Some(max)) = (ctx.decode(min), ctx.decode(max)) else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.vbargraph(lbl, min, max)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Builds vertical bargraph auxiliary form `(x) : vbargraph`.
///
/// # Safety
/// `label` must be a valid C string; box arguments must be valid handles.
pub extern "C" fn CboxVBargraphAux(
    label: *const c_char,
    min: *mut c_void,
    max: *mut c_void,
    x: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(min), Some(max), Some(x)) = (ctx.decode(min), ctx.decode(max), ctx.decode(x))
        else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let bar = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.vbargraph(lbl, min, max)
        };
        let id = unary_aux(ctx, x, bar);
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a horizontal bargraph UI box.
///
/// # Safety
/// `label` must be a valid C string; range arguments must be valid box handles.
pub extern "C" fn CboxHBargraph(
    label: *const c_char,
    min: *mut c_void,
    max: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(min), Some(max)) = (ctx.decode(min), ctx.decode(max)) else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.hbargraph(lbl, min, max)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Builds horizontal bargraph auxiliary form `(x) : hbargraph`.
///
/// # Safety
/// `label` must be a valid C string; box arguments must be valid handles.
pub extern "C" fn CboxHBargraphAux(
    label: *const c_char,
    min: *mut c_void,
    max: *mut c_void,
    x: *mut c_void,
) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(min), Some(max), Some(x)) = (ctx.decode(min), ctx.decode(max), ctx.decode(x))
        else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let bar = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.hbargraph(lbl, min, max)
        };
        let id = unary_aux(ctx, x, bar);
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a vertical group UI box.
///
/// # Safety
/// `label` must be a valid C string and `group` a valid box handle.
pub extern "C" fn CboxVGroup(label: *const c_char, group: *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        let Some(group) = ctx.decode(group) else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.vgroup(lbl, group)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a horizontal group UI box.
///
/// # Safety
/// `label` must be a valid C string and `group` a valid box handle.
pub extern "C" fn CboxHGroup(label: *const c_char, group: *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        let Some(group) = ctx.decode(group) else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.hgroup(lbl, group)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a tab group UI box.
///
/// # Safety
/// `label` must be a valid C string and `group` a valid box handle.
pub extern "C" fn CboxTGroup(label: *const c_char, group: *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        let Some(group) = ctx.decode(group) else {
            return std::ptr::null_mut();
        };
        let Some(lbl) = label_tree(ctx, label) else {
            return std::ptr::null_mut();
        };
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.tgroup(lbl, group)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates one primitive binary-op box node.
///
/// # Safety
/// `op` must be one of the valid [`SOperator`] enum values.
pub extern "C" fn CboxBinOp(op: SOperator) -> *mut c_void {
    with_ctx(|ctx| {
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            op_primitive(&mut b, op)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Builds binary-op auxiliary form `(b1, b2) : op`.
///
/// # Safety
/// `op` must be valid and both box arguments must be valid handles.
pub extern "C" fn CboxBinOpAux(op: SOperator, b1: *mut c_void, b2: *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(b1), Some(b2)) = (ctx.decode(b1), ctx.decode(b2)) else {
            return std::ptr::null_mut();
        };
        let op = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            op_primitive(&mut b, op)
        };
        let id = binary_aux(ctx, b1, b2, op);
        ctx.encode(id)
    })
}

/// Builds the box of a foreign function whose argument types are `atypes`.
///
/// # Safety
/// `names` must be null or a null-terminated array of valid C strings;
/// `incfile` and `libfile` must be null or valid C strings.
unsafe fn foreign_function_box(
    rtype: SType,
    names: *const *const c_char,
    atypes: Option<Vec<SType>>,
    incfile: *const c_char,
    libfile: *const c_char,
) -> *mut c_void {
    with_ctx(|ctx| {
        // SAFETY: the caller's contract on `names`.
        let (Some(names), Some(atypes), Some(inc), Some(lib)) = (
            unsafe { read_c_string_array(names) },
            atypes,
            read_label(incfile),
            read_label(libfile),
        ) else {
            return std::ptr::null_mut();
        };
        let Some(ff) = ctx.foreign_function(rtype, &names, &atypes, &inc, &lib) else {
            return std::ptr::null_mut();
        };
        let id = BoxBuilder::new(&mut ctx.arena).ffun(ff);
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a foreign-function box.
///
/// `names` are the functions for single, double, quad and fixed-point precision
/// (null-terminated, a missing one repeating the previous one). `atypes` ends at
/// the first `kSInt`, as in C++, so it cannot hold an integer argument:
/// [`CboxFFunN`] can.
///
/// # Safety
/// `names` must be a null-terminated array of valid C strings, `atypes` an
/// array that holds a `kSInt`, `incfile` and `libfile` valid C strings.
pub unsafe extern "C" fn CboxFFun(
    rtype: SType,
    names: *const *const c_char,
    atypes: *const SType,
    incfile: *const c_char,
    libfile: *const c_char,
) -> *mut c_void {
    // SAFETY: the caller's contract, for every pointer.
    unsafe { foreign_function_box(rtype, names, read_stype_array(atypes), incfile, libfile) }
}

#[unsafe(no_mangle)]
/// Creates a foreign-function box from `arity` argument types, integers
/// included.
///
/// An addition of this port: what the C++ `boxFFun` takes as a vector.
///
/// # Safety
/// As [`CboxFFun`], with `arity` values in `atypes`.
pub unsafe extern "C" fn CboxFFunN(
    rtype: SType,
    names: *const *const c_char,
    atypes: *const SType,
    arity: c_int,
    incfile: *const c_char,
    libfile: *const c_char,
) -> *mut c_void {
    // SAFETY: the caller's contract, for every pointer.
    unsafe {
        let atypes = read_stype_slice(atypes, arity);
        foreign_function_box(rtype, names, atypes, incfile, libfile)
    }
}

#[unsafe(no_mangle)]
/// Creates a foreign constant box.
///
/// # Safety
/// `name` and `incfile` must be valid C strings.
pub extern "C" fn CboxFConst(
    ty: SType,
    name: *const c_char,
    incfile: *const c_char,
) -> *mut c_void {
    with_ctx(|ctx| {
        let Some(name) = read_label(name) else {
            return std::ptr::null_mut();
        };
        let Some(inc) = read_label(incfile) else {
            return std::ptr::null_mut();
        };
        let ty = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            match ty {
                SType::kSInt => b.int(0),
                SType::kSReal => b.int(1),
            }
        };
        let name_box = ctx.arena.symbol(name);
        let file_box = ctx.arena.symbol(inc);
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.fconst(ty, name_box, file_box)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Creates a foreign variable box.
///
/// # Safety
/// `name` and `incfile` must be valid C strings.
pub extern "C" fn CboxFVar(ty: SType, name: *const c_char, incfile: *const c_char) -> *mut c_void {
    with_ctx(|ctx| {
        let Some(name) = read_label(name) else {
            return std::ptr::null_mut();
        };
        let Some(inc) = read_label(incfile) else {
            return std::ptr::null_mut();
        };
        let ty = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            match ty {
                SType::kSInt => b.int(0),
                SType::kSReal => b.int(1),
            }
        };
        let name_box = ctx.arena.symbol(name);
        let file_box = ctx.arena.symbol(inc);
        let id = {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            b.fvar(ty, name_box, file_box)
        };
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Builds delay auxiliary form `(b, del) : delay`.
///
/// # Safety
/// Both arguments must be valid box handles.
pub extern "C" fn CboxDelayAux(b: *mut c_void, del: *mut c_void) -> *mut c_void {
    with_ctx(|ctx| {
        let (Some(b), Some(del)) = (ctx.decode(b), ctx.decode(del)) else {
            return std::ptr::null_mut();
        };
        let op = {
            let mut builder = BoxBuilder::new(&mut ctx.arena);
            builder.delay()
        };
        let id = binary_aux(ctx, b, del, op);
        ctx.encode(id)
    })
}

#[unsafe(no_mangle)]
/// Matches `abstr(slot, body)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxAbstr(t: *mut c_void, x: *mut *mut c_void, y: *mut *mut c_void) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(t) else {
            return false;
        };
        if let BoxMatch::Abstr(a, b) = match_box(&ctx.arena, id) {
            write_out_box(ctx, x, a);
            write_out_box(ctx, y, b);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches `access(expr, ident)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxAccess(
    t: *mut c_void,
    exp: *mut *mut c_void,
    id_out: *mut *mut c_void,
) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(t) else {
            return false;
        };
        if let BoxMatch::Access(exp_id, ident) = match_box(&ctx.arena, id) {
            write_out_box(ctx, exp, exp_id);
            write_out_box(ctx, id_out, ident);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches `appl(fun, args)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxAppl(t: *mut c_void, x: *mut *mut c_void, y: *mut *mut c_void) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(t) else {
            return false;
        };
        if let BoxMatch::Appl(a, b) = match_box(&ctx.arena, id) {
            write_out_box(ctx, x, a);
            write_out_box(ctx, y, b);
            true
        } else {
            false
        }
    })
}

macro_rules! match_unary_out {
    ($fn_name:ident, $variant:path) => {
        #[unsafe(no_mangle)]
        #[doc = concat!("Matches box variant `", stringify!($fn_name), "` and returns one child.")]
        ///
        /// # Safety
        /// All pointers must be null or valid writable pointers/handles.
        pub extern "C" fn $fn_name(b: *mut c_void, out: *mut *mut c_void) -> bool {
            with_ctx(|ctx| {
                let Some(id) = ctx.decode(b) else {
                    return false;
                };
                if let $variant(v) = match_box(&ctx.arena, id) {
                    write_out_box(ctx, out, v);
                    true
                } else {
                    false
                }
            })
        }
    };
}

macro_rules! match_binary_out {
    ($fn_name:ident, $variant:path) => {
        #[unsafe(no_mangle)]
        #[doc = concat!("Matches box variant `", stringify!($fn_name), "` and returns two children.")]
        ///
        /// # Safety
        /// All pointers must be null or valid writable pointers/handles.
        pub extern "C" fn $fn_name(
            b: *mut c_void,
            o1: *mut *mut c_void,
            o2: *mut *mut c_void,
        ) -> bool {
            with_ctx(|ctx| {
                let Some(id) = ctx.decode(b) else {
                    return false;
                };
                if let $variant(v1, v2) = match_box(&ctx.arena, id) {
                    write_out_box(ctx, o1, v1);
                    write_out_box(ctx, o2, v2);
                    true
                } else {
                    false
                }
            })
        }
    };
}

macro_rules! match_ternary_out {
    ($fn_name:ident, $variant:path) => {
        #[unsafe(no_mangle)]
        #[doc = concat!(
                                                                    "Matches box variant `",
                                                                    stringify!($fn_name),
                                                                    "` and returns three children."
                                                                )]
        ///
        /// # Safety
        /// All pointers must be null or valid writable pointers/handles.
        pub extern "C" fn $fn_name(
            b: *mut c_void,
            o1: *mut *mut c_void,
            o2: *mut *mut c_void,
            o3: *mut *mut c_void,
        ) -> bool {
            with_ctx(|ctx| {
                let Some(id) = ctx.decode(b) else {
                    return false;
                };
                if let $variant(v1, v2, v3) = match_box(&ctx.arena, id) {
                    write_out_box(ctx, o1, v1);
                    write_out_box(ctx, o2, v2);
                    write_out_box(ctx, o3, v3);
                    true
                } else {
                    false
                }
            })
        }
    };
}

match_unary_out!(CisBoxButton, BoxMatch::Button);
match_unary_out!(CisBoxCase, BoxMatch::Case);
match_unary_out!(CisBoxCheckbox, BoxMatch::Checkbox);
match_unary_out!(CisBoxComponent, BoxMatch::Component);
match_unary_out!(CisBoxFFun, BoxMatch::FFun);
match_unary_out!(CisBoxInputs, BoxMatch::Inputs);
match_unary_out!(CisBoxLibrary, BoxMatch::Library);
match_unary_out!(CisBoxOutputs, BoxMatch::Outputs);
match_unary_out!(CisBoxPatternVar, BoxMatch::PatternVar);

match_binary_out!(CisBoxHGroup, BoxMatch::HGroup);
match_binary_out!(CisBoxMerge, BoxMatch::Merge);
match_binary_out!(CisBoxMetadata, BoxMatch::Metadata);
match_binary_out!(CisBoxPar, BoxMatch::Par);
match_binary_out!(CisBoxRec, BoxMatch::Rec);
match_binary_out!(CisBoxSeq, BoxMatch::Seq);
match_binary_out!(CisBoxSplit, BoxMatch::Split);
match_binary_out!(CisBoxSymbolic, BoxMatch::Symbolic);
match_binary_out!(CisBoxTGroup, BoxMatch::TGroup);
match_binary_out!(CisBoxVGroup, BoxMatch::VGroup);
match_binary_out!(CisBoxWithLocalDef, BoxMatch::WithLocalDef);

match_ternary_out!(CisBoxIPar, BoxMatch::IPar);
match_ternary_out!(CisBoxIProd, BoxMatch::IProd);
match_ternary_out!(CisBoxISeq, BoxMatch::ISeq);
match_ternary_out!(CisBoxISum, BoxMatch::ISum);
match_ternary_out!(CisBoxRoute, BoxMatch::Route);

#[unsafe(no_mangle)]
/// Matches `fconst(type, name, file)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxFConst(
    b: *mut c_void,
    ty: *mut *mut c_void,
    name: *mut *mut c_void,
    file: *mut *mut c_void,
) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        if let BoxMatch::FConst(t, n, f) = match_box(&ctx.arena, id) {
            write_out_box(ctx, ty, t);
            write_out_box(ctx, name, n);
            write_out_box(ctx, file, f);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches `fvar(type, name, file)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxFVar(
    b: *mut c_void,
    ty: *mut *mut c_void,
    name: *mut *mut c_void,
    file: *mut *mut c_void,
) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        if let BoxMatch::FVar(t, n, f) = match_box(&ctx.arena, id) {
            write_out_box(ctx, ty, t);
            write_out_box(ctx, name, n);
            write_out_box(ctx, file, f);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches `soundfile(label, chan)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxSoundfile(
    b: *mut c_void,
    label: *mut *mut c_void,
    chan: *mut *mut c_void,
) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        if let BoxMatch::Soundfile(l, c) = match_box(&ctx.arena, id) {
            write_out_box(ctx, label, l);
            write_out_box(ctx, chan, c);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Predicate for `cut` boxes.
///
/// # Safety
/// `t` must be a valid handle or null.
pub extern "C" fn CisBoxCut(t: *mut c_void) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(t) else {
            return false;
        };
        matches!(match_box(&ctx.arena, id), BoxMatch::Cut)
    })
}

#[unsafe(no_mangle)]
/// Predicate for `environment` boxes.
///
/// # Safety
/// `b` must be a valid handle or null.
pub extern "C" fn CisBoxEnvironment(b: *mut c_void) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        matches!(match_box(&ctx.arena, id), BoxMatch::Environment)
    })
}

#[unsafe(no_mangle)]
/// Predicate for error boxes: always false, this port has none.
///
/// # Safety
/// `t` may be null or a valid handle.
pub extern "C" fn CisBoxError(_t: *mut c_void) -> bool {
    false
}

#[unsafe(no_mangle)]
/// Matches `hbargraph(label, min, max)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxHBargraph(
    b: *mut c_void,
    lbl: *mut *mut c_void,
    min: *mut *mut c_void,
    max: *mut *mut c_void,
) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        if let BoxMatch::HBargraph(l, mn, mx) = match_box(&ctx.arena, id) {
            write_out_box(ctx, lbl, l);
            write_out_box(ctx, min, mn);
            write_out_box(ctx, max, mx);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches `hslider(label, cur, min, max, step)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxHSlider(
    b: *mut c_void,
    lbl: *mut *mut c_void,
    cur: *mut *mut c_void,
    min: *mut *mut c_void,
    max: *mut *mut c_void,
    step: *mut *mut c_void,
) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        if let BoxMatch::HSlider(l, c, mn, mx, st) = match_box(&ctx.arena, id) {
            write_out_box(ctx, lbl, l);
            write_out_box(ctx, cur, c);
            write_out_box(ctx, min, mn);
            write_out_box(ctx, max, mx);
            write_out_box(ctx, step, st);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Match identifier boxes and return their symbol string.
///
/// # Safety
/// `str_out` must be null or a valid writable pointer.
pub unsafe extern "C" fn CisBoxIdent(t: *mut c_void, str_out: *mut *const c_char) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(t) else {
            return false;
        };
        if let BoxMatch::Ident(name) = match_box(&ctx.arena, id) {
            let owned = name.to_owned();
            if !str_out.is_null() {
                unsafe {
                    *str_out = ctx.intern_c_str_ptr(&owned);
                }
            }
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches integer literal boxes.
///
/// # Safety
/// `i` must be null or a valid writable pointer.
pub extern "C" fn CisBoxInt(t: *mut c_void, i: *mut c_int) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(t) else {
            return false;
        };
        if let BoxMatch::Int(v) = match_box(&ctx.arena, id) {
            write_out_int(i, v);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches `num_entry(label, cur, min, max, step)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxNumEntry(
    b: *mut c_void,
    lbl: *mut *mut c_void,
    cur: *mut *mut c_void,
    min: *mut *mut c_void,
    max: *mut *mut c_void,
    step: *mut *mut c_void,
) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        if let BoxMatch::NumEntry(l, c, mn, mx, st) = match_box(&ctx.arena, id) {
            write_out_box(ctx, lbl, l);
            write_out_box(ctx, cur, c);
            write_out_box(ctx, min, mn);
            write_out_box(ctx, max, mx);
            write_out_box(ctx, step, st);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Predicate for pattern-matcher root boxes.
///
/// # Safety
/// `b` must be a valid handle or null.
pub extern "C" fn CisBoxPatternMatcher(b: *mut c_void) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        matches!(match_box(&ctx.arena, id), BoxMatch::PatternMatcher(_))
    })
}

macro_rules! is_primitive {
    ($($name:ident $arity:literal)*) => {$(
        #[unsafe(no_mangle)]
        /// Whether a box is an unapplied primitive of this number of arguments,
        /// `boxAdd()` for two. See [`BOX_PRIMITIVES`].
        ///
        /// # Safety
        /// `b` must be a valid handle or null.
        pub extern "C" fn $name(b: *mut c_void) -> bool {
            inspect::is_box_primitive(b, $arity)
        }
    )*};
}

// No primitive has 0 argument, as in C++ (`prim0name` names none).
is_primitive!(CisBoxPrim0 0 CisBoxPrim1 1 CisBoxPrim2 2 CisBoxPrim3 3 CisBoxPrim4 4 CisBoxPrim5 5);

#[unsafe(no_mangle)]
/// Matches floating-point literal boxes.
///
/// # Safety
/// `r` must be null or a valid writable pointer.
pub extern "C" fn CisBoxReal(t: *mut c_void, r: *mut f64) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(t) else {
            return false;
        };
        if let Some(v) = tree_to_double(&ctx.arena, id) {
            write_out_real(r, v);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches the slot of a symbolic box and gives its number.
///
/// # Safety
/// `id_out` must be null or a valid writable pointer.
pub extern "C" fn CisBoxSlot(t: *mut c_void, id_out: *mut c_int) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(t) else {
            return false;
        };
        if let BoxMatch::Slot(v) = match_box(&ctx.arena, id) {
            write_out_int(id_out, v);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches `vbargraph(label, min, max)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxVBargraph(
    b: *mut c_void,
    lbl: *mut *mut c_void,
    min: *mut *mut c_void,
    max: *mut *mut c_void,
) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        if let BoxMatch::VBargraph(l, mn, mx) = match_box(&ctx.arena, id) {
            write_out_box(ctx, lbl, l);
            write_out_box(ctx, min, mn);
            write_out_box(ctx, max, mx);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Matches `vslider(label, cur, min, max, step)` boxes.
///
/// # Safety
/// All pointers must be null or valid writable pointers/handles.
pub extern "C" fn CisBoxVSlider(
    b: *mut c_void,
    lbl: *mut *mut c_void,
    cur: *mut *mut c_void,
    min: *mut *mut c_void,
    max: *mut *mut c_void,
    step: *mut *mut c_void,
) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        if let BoxMatch::VSlider(l, c, mn, mx, st) = match_box(&ctx.arena, id) {
            write_out_box(ctx, lbl, l);
            write_out_box(ctx, cur, c);
            write_out_box(ctx, min, mn);
            write_out_box(ctx, max, mx);
            write_out_box(ctx, step, st);
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
/// Predicate for waveform boxes.
///
/// # Safety
/// `b` must be a valid handle or null.
pub extern "C" fn CisBoxWaveform(b: *mut c_void) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(b) else {
            return false;
        };
        matches!(match_box(&ctx.arena, id), BoxMatch::Waveform(_))
    })
}

#[unsafe(no_mangle)]
/// Predicate for wire boxes.
///
/// # Safety
/// `t` must be a valid handle or null.
pub extern "C" fn CisBoxWire(t: *mut c_void) -> bool {
    with_ctx(|ctx| {
        let Some(id) = ctx.decode(t) else {
            return false;
        };
        matches!(match_box(&ctx.arena, id), BoxMatch::Wire)
    })
}

thread_local! {
    /// Complete text of the last error this thread reported; see
    /// [`ffi_common::complete_error`] for the contract.
    static COMPLETE_ERROR: CompleteError = const { CompleteError::new() };
}

/// Writes one message into the caller's 4096-byte error buffer, and publishes
/// its complete text for [`getCCompleteBoxError`].
///
/// # Safety
/// `error_msg` must be null or point to a writable buffer of at least 4096 bytes.
unsafe fn write_error(error_msg: *mut c_char, message: &str) {
    COMPLETE_ERROR.with(|record| record.report(message));
    unsafe { ffi_common::write_error_4096(error_msg, message) };
}

#[unsafe(no_mangle)]
/// Returns the complete text of the last error reported on the calling thread
/// through an `error_msg` buffer of the Box API: the message that buffer
/// received, not cut at 4096 bytes,
/// followed, for a `CDSPToBoxes` failure, by the compiler's rendered diagnostics
/// (location, source snippet, notes, fixes).
///
/// An addition of this port: the reference libfaust has no equivalent. Same
/// contract as `getCCompleteDSPError` and the backends' entry points. The
/// pointer is owned by the library: do not free it, `freeCMemory` included. It
/// is null while no error was reported on this thread, and stays valid until
/// the next error reported on this thread. A call that succeeds does not reset
/// it, so read it after a call that failed.
pub extern "C" fn getCCompleteBoxError() -> *const c_char {
    COMPLETE_ERROR.with(CompleteError::as_ptr)
}

#[unsafe(no_mangle)]
/// Returns the typed form of the last error reported on the calling thread
/// through an `error_msg` buffer of the Box API: the compiler's
/// **diagnostics-v2 JSON report** (for each diagnostic its code, its labels
/// with byte ranges in each source, its facts, notes and help, its fixes with
/// their edits and applicability). `CDSPToBoxes` is the entry point of this
/// API that compiles a source, and the one whose failures have a report.
///
/// An addition of this port: the reference libfaust has no equivalent. Null
/// when that error carried no typed diagnostics (every argument error), **even
/// if an earlier one did**: a report never outlives the failure it describes.
/// Otherwise the contract of `getCCompleteBoxError`: owned by the library (do
/// not free it, `freeCMemory` included), per thread, valid until the next
/// error reported on this thread, not reset by a success. The document
/// carries its own `schema_version` (2 today) and `request.backend`
/// (`"box"`); fields may be added within a version.
pub extern "C" fn getCBoxErrorDiagnostics() -> *const c_char {
    COMPLETE_ERROR.with(CompleteError::diagnostics_ptr)
}

#[unsafe(no_mangle)]
/// Compile Faust source into one flattened box.
///
/// `argv` holds compiler options: the import directories (`-I`) and those of
/// [`CompileOptionArgs`] are applied.
///
/// # Safety
/// `argv` must be null or point to `argc` valid C strings. `error_msg` must be
/// null or point to a writable buffer of at least 4096 bytes.
pub unsafe extern "C" fn CDSPToBoxes(
    name_app: *const c_char,
    dsp_content: *const c_char,
    argc: c_int,
    argv: *const *const c_char,
    inputs: *mut c_int,
    outputs: *mut c_int,
    error_msg: *mut c_char,
) -> *mut c_void {
    let source_name = match unsafe { ffi_common::optional_c_string_arg(name_app, "name_app") } {
        Ok(Some(s)) if !s.is_empty() => s.to_owned(),
        Ok(_) => "FaustDSP".to_owned(),
        Err(e) => {
            unsafe { write_error(error_msg, &e) };
            return std::ptr::null_mut();
        }
    };
    let content = match unsafe { ffi_common::required_c_string_arg(dsp_content, "dsp_content") } {
        Ok(s) => s,
        Err(e) => {
            unsafe { write_error(error_msg, &e) };
            return std::ptr::null_mut();
        }
    };
    // SAFETY: the caller's contract on `argv`.
    let options = unsafe { ffi_common::decode_c_argv(argc, argv) }.and_then(|argv| {
        let search_paths = ffi_common::parse_ffi_compile_args(&argv)?.search_paths;
        Ok((CompileOptionArgs::from_argv(&argv)?, search_paths))
    });
    let (options, search_paths) = match options {
        Ok(options) => options,
        Err(e) => {
            unsafe { write_error(error_msg, &e) };
            return std::ptr::null_mut();
        }
    };
    let compiled = match options
        .apply(Compiler::new())
        .compile_source_to_signals_with_search_paths(&source_name, &content, &search_paths)
    {
        Ok(v) => v,
        Err(e) => {
            // The one failure of this API that comes from the compiler with
            // diagnostics: keep them for the report of their summary.
            let summary = e.to_string();
            COMPLETE_ERROR.with(|record| {
                record.attach_with_diagnostics(
                    &summary,
                    &e.rendered_diagnostics(),
                    &e.diagnostics_report_json("box"),
                );
            });
            unsafe { write_error(error_msg, &summary) };
            return std::ptr::null_mut();
        }
    };

    write_out_int(
        inputs,
        c_int::try_from(compiled.process_arity.inputs).unwrap_or_default(),
    );
    write_out_int(
        outputs,
        c_int::try_from(compiled.process_arity.outputs).unwrap_or_default(),
    );

    with_ctx(|ctx| {
        let mut memo = HashMap::new();
        match import_tree_rec(
            &compiled.parse.state.arena,
            &mut ctx.arena,
            compiled.process_box,
            &mut memo,
        ) {
            Some(id) => {
                for (named, name) in &compiled.def_names {
                    if let Some(imported) = memo.get(&named.as_u32()) {
                        let name = ctx.arena.symbol(inspect::definition_name_property(name));
                        ctx.set_definition_name(*imported, name);
                    }
                }
                ctx.encode(id)
            }
            None => {
                unsafe { write_error(error_msg, "failed to import process box tree") };
                std::ptr::null_mut()
            }
        }
    })
}

#[unsafe(no_mangle)]
/// Computes box input/output arity.
///
/// # Safety
/// `inputs`/`outputs` must be null or writable pointers.
pub extern "C" fn CgetBoxType(
    box_ptr: *mut c_void,
    inputs: *mut c_int,
    outputs: *mut c_int,
) -> bool {
    with_ctx(|ctx| {
        let Some(box_id) = ctx.decode(box_ptr) else {
            write_out_int(inputs, 0);
            write_out_int(outputs, 0);
            return false;
        };
        let flat = match try_build_flat_box(&ctx.arena, box_id) {
            Ok(flat) => flat,
            Err(_) => {
                write_out_int(inputs, 0);
                write_out_int(outputs, 0);
                return false;
            }
        };
        let mut cache = ArityCache::new();
        match box_arity_typed(&ctx.arena, flat, &mut cache) {
            Ok(arity) => {
                write_out_int(inputs, c_int::try_from(arity.inputs).unwrap_or_default());
                write_out_int(outputs, c_int::try_from(arity.outputs).unwrap_or_default());
                true
            }
            Err(_) => {
                write_out_int(inputs, 0);
                write_out_int(outputs, 0);
                false
            }
        }
    })
}

/// The output signals of a box handle, whose controls are those of the context:
/// they can be combined with others and compiled.
fn signals_of_box(ctx: &mut BoxContext, box_ptr: *mut c_void) -> Result<Vec<TreeId>, String> {
    let (box_id, _, propagated) =
        source::propagate_box(ctx, box_ptr, &PropagateUiOptions::default())?;
    Ok(adopt::adopt_signals(ctx, box_id, propagated))
}

/// The null-terminated handle array of `signals`, or null and its message.
fn signal_array(
    error_msg: *mut c_char,
    signals: impl FnOnce(&mut BoxContext) -> Result<Vec<TreeId>, String>,
) -> *mut *mut c_void {
    with_ctx(|ctx| match signals(ctx) {
        Ok(signals) => {
            let handles = signals.into_iter().map(|s| ctx.encode(s)).collect();
            ctx.alloc_handle_ptr_array(handles)
        }
        Err(e) => {
            // SAFETY: null or a 4096-byte buffer, by the contract of the callers.
            unsafe { write_error(error_msg, &e) };
            std::ptr::null_mut()
        }
    })
}

#[unsafe(no_mangle)]
/// Convert a box expression to a null-terminated signal array in normal form.
///
/// # Safety
/// `error_msg` must be null or point to a writable buffer of at least 4096 bytes.
pub unsafe extern "C" fn CboxesToSignals(
    box_ptr: *mut c_void,
    error_msg: *mut c_char,
) -> *mut *mut c_void {
    signal_array(error_msg, |ctx| signals_of_box(ctx, box_ptr))
}

#[unsafe(no_mangle)]
/// Convert a box expression to a null-terminated symbolic signal array.
///
/// # Safety
/// `error_msg` must be null or point to a writable buffer of at least 4096 bytes.
pub unsafe extern "C" fn CboxesToSignals2(
    box_ptr: *mut c_void,
    error_msg: *mut c_char,
) -> *mut *mut c_void {
    signal_array(error_msg, |ctx| {
        signals_of_box(ctx, box_ptr)?
            .into_iter()
            .map(|signal| de_bruijn_to_sym(&mut ctx.arena, signal).map_err(|e| e.to_string()))
            .collect()
    })
}

#[unsafe(no_mangle)]
/// Compile one box expression to target source code.
///
/// # Safety
/// `error_msg` must be null or point to a writable buffer of at least 4096 bytes.
pub unsafe extern "C" fn CcreateSourceFromBoxes(
    name_app: *const c_char,
    box_ptr: *mut c_void,
    lang: *const c_char,
    argc: c_int,
    argv: *const *const c_char,
    error_msg: *mut c_char,
) -> *mut c_char {
    let name_app = match unsafe { ffi_common::optional_c_string_arg(name_app, "name_app") } {
        Ok(Some(s)) if !s.is_empty() => s.to_owned(),
        Ok(_) => "FaustDSP".to_owned(),
        Err(e) => {
            unsafe { write_error(error_msg, &e) };
            return std::ptr::null_mut();
        }
    };
    let lang = match unsafe { ffi_common::required_c_string_arg(lang, "lang") } {
        Ok(s) => s.to_ascii_lowercase(),
        Err(e) => {
            unsafe { write_error(error_msg, &e) };
            return std::ptr::null_mut();
        }
    };
    let argv = match unsafe { ffi_common::decode_c_argv(argc, argv) } {
        Ok(v) => v,
        Err(e) => {
            unsafe { write_error(error_msg, &e) };
            return std::ptr::null_mut();
        }
    };
    // SAFETY: `box_ptr` is null or a box handle, by the caller's contract.
    match unsafe { source::export_source_from_box_handle(&name_app, box_ptr, &lang, &argv) } {
        Ok(text) => ffi_common::alloc_c_string(&text),
        Err(e) => {
            unsafe { write_error(error_msg, &e) };
            std::ptr::null_mut()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::sync::{Mutex, MutexGuard};

    static TEST_CONTEXT_LOCK: Mutex<()> = Mutex::new(());

    fn fresh_test_context() -> MutexGuard<'static, ()> {
        // A test that failed says so itself: the others still run.
        let guard = TEST_CONTEXT_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        createLibContext();
        guard
    }

    /// `CboxPar3`..`CboxPar5` nest to the right, as C++ `boxPar3`..`boxPar5`
    /// (`box_signal_api.cpp`): the same parallel diagram, and the same tree,
    /// so the same printed box and factory SHA key as the reference builds.
    #[test]
    fn par3_to_par5_nest_to_the_right_as_the_reference() {
        let _guard = fresh_test_context();
        let (a, b, c, d) = (CboxInt(1), CboxInt(2), CboxInt(3), CboxInt(4));
        let e = CboxInt(5);
        assert_eq!(CboxPar3(a, b, c), CboxPar(a, CboxPar(b, c)));
        assert_eq!(CboxPar4(a, b, c, d), CboxPar(a, CboxPar3(b, c, d)));
        assert_eq!(CboxPar5(a, b, c, d, e), CboxPar(a, CboxPar4(b, c, d, e)));
        assert_ne!(CboxPar3(a, b, c), CboxPar(CboxPar(a, b), c));
    }

    /// The matchers that answered for a neighbouring node kind: a slot is not
    /// an integer, a symbolic box not an abstraction, a primitive has the arity
    /// of its signal constructor.
    #[test]
    fn matchers_test_the_node_kind_of_their_name() {
        let _guard = fresh_test_context();
        let (slot, symbolic, metadata) = with_ctx(|ctx| {
            let mut b = BoxBuilder::new(&mut ctx.arena);
            let (slot, body) = (b.slot(7), b.wire());
            let symbolic = b.symbolic(slot, body);
            let metadata = b.metadata(body, slot);
            (ctx.encode(slot), ctx.encode(symbolic), ctx.encode(metadata))
        });
        let mut number = 0;
        assert!(CisBoxSlot(slot, &mut number));
        assert_eq!(number, 7);
        assert!(!CisBoxSlot(CboxInt(7), &mut number));

        let (mut first, mut second) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert!(CisBoxSymbolic(symbolic, &mut first, &mut second));
        assert_eq!((first, second), (slot, CboxWire()));
        assert!(!CisBoxAbstr(symbolic, &mut first, &mut second));
        assert!(CisBoxMetadata(metadata, &mut first, &mut second));
        assert_eq!((first, second), (CboxWire(), slot));

        let arities = |b| {
            [
                CisBoxPrim0(b),
                CisBoxPrim1(b),
                CisBoxPrim2(b),
                CisBoxPrim3(b),
                CisBoxPrim4(b),
                CisBoxPrim5(b),
            ]
            .iter()
            .position(|found| *found)
        };
        assert_eq!(arities(CboxIntCast()), Some(1));
        assert_eq!(arities(CboxAdd()), Some(2));
        assert_eq!(arities(CboxSelect2()), Some(3));
        assert_eq!(arities(CboxSelect3()), Some(4));
        assert_eq!(arities(CboxWriteReadTable()), Some(5));
        for other in [CboxWire(), CboxPow(), CboxPar(CboxWire(), CboxWire())] {
            assert_eq!(arities(other), None);
        }
    }

    #[test]
    fn dsp_to_boxes_reads_its_options_and_names_its_definitions() {
        let _guard = fresh_test_context();
        let dir = std::env::temp_dir().join(format!("box-ffi-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("gain.lib"), "gain = *(0.5);").unwrap();
        let dir_arg = CString::new(dir.to_str().unwrap()).unwrap();
        let source = c"g = library(\"gain.lib\"); stage = g.gain; process = stage : _;";
        let compile = |argv: &[*const c_char]| unsafe {
            CDSPToBoxes(
                c"probe".as_ptr(),
                source.as_ptr(),
                argv.len() as c_int,
                argv.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert!(compile(&[]).is_null(), "the library is nowhere by default");
        let process = compile(&[c"-I".as_ptr(), dir_arg.as_ptr()]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!process.is_null(), "{:?}", complete_error());

        let (mut stage, mut wire) = (std::ptr::null_mut(), std::ptr::null_mut());
        assert!(
            CisBoxSeq(process, &mut stage, &mut wire),
            "{}",
            with_ctx(|ctx| boxes::dump_box(&ctx.arena, ctx.decode(process).unwrap()))
        );
        let name_of = |b| {
            let mut id = std::ptr::null_mut();
            unsafe { CgetDefNameProperty(b, &mut id) }.then(|| {
                let text = CextractName(id);
                let name = unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned();
                unsafe { freeCMemory(text.cast()) };
                name
            })
        };
        assert_eq!(name_of(process).as_deref(), Some("process"));
        assert!(name_of(stage).is_some());
        assert_eq!(name_of(CboxInt(12)), None);
    }

    /// The boxes of a source are boxes of the context like any other: the same
    /// handles as the constructors give, accepted by the conversions. Tag
    /// numbers differ between arenas, so the order in which the context met its
    /// own tags must not matter.
    #[test]
    fn dsp_to_boxes_gives_boxes_the_rest_of_the_api_reads() {
        let _guard = fresh_test_context();
        let expected = CboxPar(CboxAddAux(CboxWire(), CboxInt(1)), CboxCut());
        let process = unsafe {
            CDSPToBoxes(
                c"probe".as_ptr(),
                c"process = +(1), !;".as_ptr(),
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(process, expected);
        let (mut inputs, mut outputs) = (0, 0);
        assert!(CgetBoxType(process, &mut inputs, &mut outputs));
        assert_eq!((inputs, outputs), (2, 1));
        let signals = unsafe { CboxesToSignals2(process, std::ptr::null_mut()) };
        assert!(!signals.is_null());
        unsafe { freeCMemory(signals.cast()) };
    }

    #[test]
    fn labels_names_and_foreign_functions_are_read_as_in_cpp() {
        let _guard = fresh_test_context();
        let parsed = unsafe {
            CDSPToBoxes(
                c"label".as_ptr(),
                c"process = button(\"vol [unit:dB]\");".as_ptr(),
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        for button in [CboxButton(c"vol [unit:dB]".as_ptr()), parsed] {
            let mut label = std::ptr::null_mut();
            assert!(CisBoxButton(button, &mut label));
            let (full, name) = (Ctree2str(label).cast_mut(), CextractName(label));
            unsafe {
                assert_eq!(CStr::from_ptr(full), c"vol [unit:dB]");
                assert_eq!(CStr::from_ptr(name), c"vol");
                freeCMemory(full.cast());
                freeCMemory(name.cast());
            }
        }
        assert!(CextractName(CboxInt(1)).is_null());

        let names = [c"mixf".as_ptr(), std::ptr::null()];
        let types = [SType::kSInt, SType::kSReal, SType::kSInt];
        let call = unsafe {
            CboxFFunN(
                SType::kSReal,
                names.as_ptr(),
                types.as_ptr(),
                3,
                c"<m.h>".as_ptr(),
                c"".as_ptr(),
            )
        };
        let mut ff = std::ptr::null_mut();
        assert!(CisBoxFFun(call, &mut ff));
        assert_eq!(Cffarity(ff), 3);
        assert_eq!(unsafe { CStr::from_ptr(Cffname(ff)) }, c"mixf");
        assert!(Cffname(call).is_null());
        let (mut inputs, mut outputs) = (0, 0);
        assert!(CgetBoxType(call, &mut inputs, &mut outputs));
        assert_eq!((inputs, outputs), (3, 1));

        assert!(!CgetUserData(CboxPow()).is_null());
        assert_eq!(CxtendedArity(CboxPow()), 2);
        assert!(CgetUserData(CboxAdd()).is_null());

        let long = "abcdefghijklmnopqrstuvwxyz0123456789_abcdefghijklm";
        assert_eq!(
            inspect::definition_name_property(long),
            "abcdefghijklm...abcdefghijklm"
        );
    }

    /// An unclosed parenthesis on line 2, column 21.
    const UNCLOSED: &str = "// a comment line\nprocess = _ : *(0.5 ;\n";

    /// `CDSPToBoxes` on `source`: whether it succeeded, and what `error_msg` got.
    fn dsp_to_boxes(source: &str) -> (bool, String) {
        let name = CString::new("probe").unwrap();
        let content = CString::new(source).unwrap();
        let (mut inputs, mut outputs) = (0, 0);
        let mut buffer = [0 as c_char; 4096];
        let tree = unsafe {
            CDSPToBoxes(
                name.as_ptr(),
                content.as_ptr(),
                0,
                std::ptr::null(),
                &mut inputs,
                &mut outputs,
                buffer.as_mut_ptr(),
            )
        };
        let message = unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        (!tree.is_null(), message)
    }

    fn complete_error() -> Option<String> {
        let text = getCCompleteBoxError();
        (!text.is_null()).then(|| {
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        })
    }

    #[test]
    fn complete_error_is_null_before_any_error_and_untouched_by_a_success() {
        let _guard = fresh_test_context();
        assert_eq!(complete_error(), None);
        assert!(dsp_to_boxes("process = _;").0);
        assert_eq!(complete_error(), None);
    }

    #[test]
    fn complete_error_locates_a_syntax_error() {
        let _guard = fresh_test_context();
        let (ok, summary) = dsp_to_boxes(UNCLOSED);
        assert!(!ok);
        // The buffer still gets what it always got: a count, no location.
        assert!(summary.starts_with("parse failed for"), "{summary}");
        assert!(!summary.contains("FRS-PARSE"), "{summary}");

        let complete = complete_error().expect("a failure publishes its complete text");
        assert!(complete.starts_with(&summary), "{complete}");
        assert!(
            complete.contains(":2:21: error [FRS-PARSE-0001]"),
            "{complete}"
        );
        assert!(
            complete.contains("  2 | process = _ : *(0.5 ;"),
            "{complete}"
        );
        assert!(complete.contains("insert `)`"), "{complete}");
    }

    #[test]
    fn complete_error_keeps_a_text_longer_than_the_buffer_whole() {
        let _guard = fresh_test_context();
        let symbol = "missing_symbol_".repeat(400);
        let source = format!("process = _ : {symbol};\n");

        let (ok, summary) = dsp_to_boxes(&source);
        assert!(!ok);
        assert!(summary.len() < 4096);
        let complete = complete_error().unwrap();
        assert!(complete.len() > 4096, "only {} bytes", complete.len());
        assert!(complete.contains(&format!("undefined symbol `{symbol}`")));
    }

    #[test]
    fn complete_error_of_a_plain_failure_is_its_message_and_inherits_nothing() {
        let _guard = fresh_test_context();
        assert!(!dsp_to_boxes(UNCLOSED).0);
        assert!(complete_error().unwrap().contains("FRS-PARSE"));

        let mut buffer = [0 as c_char; 4096];
        let signals = unsafe { CboxesToSignals(std::ptr::null_mut(), buffer.as_mut_ptr()) };
        assert!(signals.is_null());
        let message = unsafe { CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        assert_eq!(message, "null or unknown box pointer");
        assert_eq!(complete_error().as_deref(), Some(message.as_str()));
    }

    /// The typed form of the last error: `getCBoxErrorDiagnostics`, parsed.
    fn error_diagnostics() -> Option<serde_json::Value> {
        let text = getCBoxErrorDiagnostics();
        (!text.is_null()).then(|| {
            let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
            serde_json::from_str(&text).expect("the report is one JSON document")
        })
    }

    #[test]
    fn error_diagnostics_hold_the_code_the_range_and_the_fix_of_a_syntax_error() {
        let _guard = fresh_test_context();
        assert!(!dsp_to_boxes(UNCLOSED).0);
        let report = error_diagnostics().expect("a typed failure has a report");
        assert_eq!(report["schema_version"], 2);
        assert_eq!(report["request"]["backend"], "box");
        let diagnostic = &report["diagnostics"][0];
        assert_eq!(diagnostic["code"], "FRS-PARSE-0001");
        let edit = &diagnostic["fixes"][0]["edits"][0];
        assert_eq!(
            diagnostic["fixes"][0]["applicability"],
            "machine_applicable"
        );
        let start = usize::try_from(edit["range"]["start"].as_u64().unwrap()).unwrap();
        assert_eq!(edit["replacement"], ")");
        // line 2, column 21 of the source: applying the edit is all it takes
        assert_eq!(start, UNCLOSED.find(" ;").unwrap() + 1);
        let mut fixed = UNCLOSED.to_owned();
        fixed.insert(start, ')');
        assert!(dsp_to_boxes(&fixed).0, "the fixed source compiles");
    }

    #[test]
    fn error_diagnostics_are_null_for_a_plain_failure_and_inherit_nothing() {
        let _guard = fresh_test_context();
        assert!(!dsp_to_boxes(UNCLOSED).0);
        assert!(error_diagnostics().is_some());
        // an argument error: its message, and no report, not the previous one's
        let mut buffer = [0 as c_char; 4096];
        let signals = unsafe { CboxesToSignals(std::ptr::null_mut(), buffer.as_mut_ptr()) };
        assert!(signals.is_null());
        assert!(error_diagnostics().is_none());
        assert!(complete_error().is_some());
    }

    #[test]
    fn error_diagnostics_survive_a_success_and_are_per_thread() {
        let _guard = fresh_test_context();
        assert!(!dsp_to_boxes(UNCLOSED).0);
        let before = error_diagnostics().expect("a report");
        assert!(dsp_to_boxes("process = _;").0);
        assert_eq!(error_diagnostics().as_ref(), Some(&before));
        assert!(
            std::thread::spawn(|| error_diagnostics().is_none())
                .join()
                .unwrap()
        );
    }

    #[test]
    fn complete_error_survives_a_success_and_is_per_thread() {
        let _guard = fresh_test_context();
        assert!(!dsp_to_boxes(UNCLOSED).0);
        let before = complete_error().unwrap();
        assert!(dsp_to_boxes("process = _;").0);
        assert_eq!(complete_error().as_deref(), Some(before.as_str()));

        let elsewhere = std::thread::spawn(complete_error).join().unwrap();
        assert_eq!(elsewhere, None);
    }

    fn assert_box_matches(ptr: *mut c_void, expected: BoxMatch) {
        with_ctx(|ctx| {
            let id = ctx.decode(ptr).expect("test box handle must be known");
            assert_eq!(match_box(&ctx.arena, id), expected);
        });
    }

    unsafe fn printed_signal(ptr: *mut c_void) -> String {
        let raw = CprintSignal(ptr, false, 4096);
        assert!(!raw.is_null());
        let text = unsafe { CStr::from_ptr(raw) }
            .to_str()
            .expect("signal dump must be UTF-8")
            .to_owned();
        unsafe { freeCMemory(raw.cast()) };
        text
    }

    unsafe fn assert_signal_array_contract(
        convert: unsafe extern "C" fn(*mut c_void, *mut c_char) -> *mut *mut c_void,
    ) {
        let root = CboxWire();
        let mut err = vec![0 as c_char; 4096];
        let signals = unsafe { convert(root, err.as_mut_ptr()) };
        assert!(
            !signals.is_null(),
            "signal conversion failed: {}",
            unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy()
        );

        let first = unsafe { *signals };
        assert!(!first.is_null());
        assert!(unsafe { (*signals.add(1)).is_null() });
        let before_free = unsafe { printed_signal(first) };

        unsafe { freeCMemory(signals.cast()) };

        let after_free = unsafe { printed_signal(first) };
        assert_eq!(before_free, after_free);
    }

    unsafe fn create_source(root: *mut c_void, lang: &str) -> Result<String, String> {
        let name = CString::new("SourceSmoke").unwrap();
        let lang = CString::new(lang).unwrap();
        let mut err = vec![0 as c_char; 4096];
        let source = unsafe {
            CcreateSourceFromBoxes(
                name.as_ptr(),
                root,
                lang.as_ptr(),
                0,
                std::ptr::null(),
                err.as_mut_ptr(),
            )
        };
        if source.is_null() {
            return Err(unsafe { CStr::from_ptr(err.as_ptr()) }
                .to_string_lossy()
                .into_owned());
        }
        let text = unsafe { CStr::from_ptr(source) }
            .to_str()
            .expect("source must be UTF-8")
            .to_owned();
        unsafe { freeCMemory(source.cast()) };
        Ok(text)
    }

    #[test]
    fn logical_and_arithmetic_right_shift_use_distinct_box_tags() {
        let _guard = fresh_test_context();

        let arsh = CboxARightShift();
        let lrsh = CboxLRightShift();

        assert_box_matches(arsh, BoxMatch::Rsh);
        assert_box_matches(lrsh, BoxMatch::LRsh);
        assert_ne!(arsh, lrsh);

        destroyLibContext();
    }

    #[test]
    fn exp10_uses_dedicated_box_tag() {
        let _guard = fresh_test_context();

        let exp = CboxExp();
        let exp10 = CboxExp10();

        assert_box_matches(exp, BoxMatch::Exp);
        assert_box_matches(exp10, BoxMatch::Exp10);
        assert_ne!(exp, exp10);

        destroyLibContext();
    }

    #[test]
    fn exp10_source_generation_keeps_exp10_math_call() {
        let _guard = fresh_test_context();

        let root = CboxExp10Aux(CboxWire());
        let name = CString::new("Exp10Smoke").unwrap();
        let lang = CString::new("fir").unwrap();
        let mut err = vec![0 as c_char; 4096];
        let source = unsafe {
            CcreateSourceFromBoxes(
                name.as_ptr(),
                root,
                lang.as_ptr(),
                0,
                std::ptr::null(),
                err.as_mut_ptr(),
            )
        };
        assert!(
            !source.is_null(),
            "source generation failed: {}",
            unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy()
        );
        let text = unsafe { CStr::from_ptr(source) }
            .to_str()
            .expect("FIR dump must be UTF-8")
            .to_owned();
        unsafe { freeCMemory(source.cast()) };

        assert!(text.contains("exp10"), "{text}");

        destroyLibContext();
    }

    #[test]
    fn boxes_to_signals_returns_null_terminated_context_owned_array() {
        let _guard = fresh_test_context();

        unsafe { assert_signal_array_contract(CboxesToSignals) };

        destroyLibContext();
    }

    #[test]
    fn boxes_to_signals2_returns_null_terminated_context_owned_array() {
        let _guard = fresh_test_context();

        unsafe { assert_signal_array_contract(CboxesToSignals2) };

        destroyLibContext();
    }

    #[test]
    fn create_source_from_boxes_supports_expected_backend_languages() {
        let _guard = fresh_test_context();

        let pole = CboxRec(CboxAdd(), CboxMulAux(CboxWire(), CboxReal(0.7)));
        for (lang, mark) in [
            ("asc", "class SourceSmoke"),
            ("c", "computeSourceSmoke("),
            ("cmajor", "processor SourceSmoke"),
            ("codebox", "compute("),
            ("cpp", "class SourceSmoke"),
            ("fir", "Module"),
            ("interp", "interpreter_dsp_factory float"),
            ("julia", "SourceSmoke{T}"),
            ("mojo", "struct SourceSmoke"),
            ("rust", "pub struct SourceSmoke"),
            ("wast", "(module"),
        ] {
            let source = unsafe { create_source(pole, lang) }
                .unwrap_or_else(|err| panic!("{lang} source generation failed: {err}"));
            assert!(source.contains(mark), "{lang}: {source}");
        }

        destroyLibContext();
    }

    /// `-double` reaches the types of the generated code, where it was read and
    /// dropped.
    #[test]
    fn create_source_from_boxes_follows_the_requested_precision() {
        let _guard = fresh_test_context();
        let pole = CboxRec(CboxAdd(), CboxMulAux(CboxWire(), CboxReal(0.7)));
        let source = |lang: &CStr, argv: &[*const c_char]| unsafe {
            let text = CcreateSourceFromBoxes(
                c"pole".as_ptr(),
                pole,
                lang.as_ptr(),
                argv.len() as c_int,
                argv.as_ptr(),
                std::ptr::null_mut(),
            );
            assert!(!text.is_null(), "{:?}", complete_error());
            let source = CStr::from_ptr(text).to_str().unwrap().to_owned();
            freeCMemory(text.cast());
            source
        };
        let double = [c"-double".as_ptr()];
        for lang in [c"c", c"cpp"] {
            assert!(source(lang, &[]).contains("float fRec0"), "{lang:?}");
            assert!(source(lang, &double).contains("double fRec0"), "{lang:?}");
        }
        // So do the other options, which shape the loops of `compute`.
        let vector = [c"-vec".as_ptr(), c"-vs".as_ptr(), c"64".as_ptr()];
        assert!(!source(c"cpp", &[]).contains("64"));
        assert!(source(c"cpp", &vector).contains("64"));
        assert!(source(c"interp", &[]).starts_with("interpreter_dsp_factory float"));
        assert!(source(c"interp", &double).starts_with("interpreter_dsp_factory double"));
    }

    /// `-vec` has no meaning for a language without a block `compute`.
    #[test]
    fn create_source_from_boxes_refuses_an_option_the_language_has_not() {
        let _guard = fresh_test_context();
        let (argv, mut error) = ([c"-vec".as_ptr()], [0 as c_char; 4096]);
        let text = unsafe {
            CcreateSourceFromBoxes(
                c"wire".as_ptr(),
                CboxWire(),
                c"codebox".as_ptr(),
                1,
                argv.as_ptr(),
                error.as_mut_ptr(),
            )
        };
        assert!(text.is_null());
        let error = unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy();
        assert!(error.contains("codebox"), "{error}");
    }

    fn printed(tree: *mut c_void, shared: bool, max_size: c_int) -> String {
        let text = CprintBox(tree, shared, max_size);
        assert!(!text.is_null());
        let printed = unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned();
        unsafe { freeCMemory(text.cast()) };
        printed
    }

    /// `printBox` writes Faust source, which compiles to the box it came from;
    /// it wrote the tree of the implementation, whatever its parameters.
    #[test]
    fn boxes_print_as_faust_source() {
        let _guard = fresh_test_context();
        let half = CboxMulAux(CboxWire(), CboxReal(0.5));
        let diagram = CboxPar(half, CboxPar(half, CboxSin()));
        assert_eq!(printed(CboxWire(), false, 256), "_\n");
        assert_eq!(
            printed(diagram, false, 256),
            "(_,0.5f : *),(_,0.5f : *),sin\n"
        );
        assert_eq!(printed(diagram, false, 9), "(_,0.5f : ...\n");

        // Shared, `half` has one definition; and the text is a program.
        let shared = printed(diagram, true, 0);
        assert_eq!(shared.matches("0.5f").count(), 1, "{shared}");
        assert!(shared.contains("process = "), "{shared}");
        for source in [
            shared,
            format!("process = {};", printed(diagram, false, 256)),
        ] {
            let source = CString::new(source).unwrap();
            let parsed = unsafe {
                CDSPToBoxes(
                    c"printed".as_ptr(),
                    source.as_ptr(),
                    0,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(parsed, diagram, "{source:?}");
        }

        assert!(CprintBox(std::ptr::null_mut(), false, 256).is_null());
        // A signal is not a box.
        let signal = with_ctx(|ctx| {
            let input = signals::SigBuilder::new(&mut ctx.arena).input(0);
            ctx.encode(input)
        });
        assert!(printed(signal, false, 256).starts_with("ERROR : "));
    }

    /// Signals made from a box are compiled with the interface of the box:
    /// controls in their groups, whatever else the context holds.
    #[test]
    fn signals_of_a_box_keep_its_interface() {
        let _guard = fresh_test_context();
        let boxes = |source: &CStr| unsafe {
            let process = CDSPToBoxes(
                c"ui".as_ptr(),
                source.as_ptr(),
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            assert!(!process.is_null(), "{:?}", complete_error());
            process
        };
        // Its controls take the first numbers of the context.
        let other = boxes(c"process = hslider(\"other\", 0, 0, 1, 0.1);");
        assert!(!unsafe { CboxesToSignals(other, std::ptr::null_mut()) }.is_null());

        let process = boxes(
            c"gain = hslider(\"[2]gain [unit:dB]\", 0.5, 0, 2, 0.1);
              voice(i) = vgroup(\"voice %i\", *(gain) * checkbox(\"[1]on\")) : vbargraph(\"level\", 0, 1);
              process = hgroup(\"mixer\", voice(0) + voice(1) + button(\"h:extra/go\")) + (_ ~ *(nentry(\"n\", 1, 0, 3, 1)));",
        );
        let interface = |source: &str| {
            let start = source
                .find("void buildUserInterface")
                .expect("an interface");
            let end = source[start..]
                .find("virtual void compute")
                .unwrap_or(source.len() - start);
            // The names of the fields follow the numbers of the controls.
            source[start..start + end]
                .lines()
                .map(|line| line.split('&').next().unwrap().trim().to_owned())
                .collect::<Vec<_>>()
        };
        let from_box = unsafe { create_source(process, "cpp") }.unwrap();
        let expected = interface(&from_box);
        for label in ["mixer", "voice 0", "voice 1", "extra", "gain", "level"] {
            assert!(
                expected.iter().any(|l| l.contains(label)),
                "{label}: {expected:#?}"
            );
        }

        for convert in [CboxesToSignals, CboxesToSignals2] {
            let signals = unsafe { convert(process, std::ptr::null_mut()) };
            assert!(!signals.is_null(), "{:?}", complete_error());
            let source = unsafe {
                export_source_from_signal_array_handle("SourceSmoke", signals.cast(), "cpp", &[])
            };
            unsafe { freeCMemory(signals.cast()) };
            let interface = interface(&source.unwrap());
            assert_eq!(interface, expected);
        }
    }

    /// Signals of clocked blocks are compiled as their box, whatever other boxes
    /// the context has, and combined with one another.
    #[test]
    fn signals_of_a_box_keep_its_clock_domains() {
        let _guard = fresh_test_context();
        let boxes = |source: &str| unsafe {
            let source = CString::new(source).unwrap();
            let process = CDSPToBoxes(
                c"clocks".as_ptr(),
                source.as_ptr(),
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            assert!(!process.is_null(), "{:?}", complete_error());
            process
        };
        let signals = |process| unsafe {
            let array = CboxesToSignals(process, std::ptr::null_mut());
            assert!(!array.is_null(), "{:?}", complete_error());
            let count = (0..).take_while(|i| !(*array.add(*i)).is_null()).count();
            let signals = std::slice::from_raw_parts(array, count).to_vec();
            freeCMemory(array.cast());
            signals
        };
        let compile = |mut signals: Vec<*mut c_void>, args: &[&str]| {
            signals.push(std::ptr::null_mut());
            let args: Vec<String> = args.iter().map(ToString::to_string).collect();
            let signals = signals.as_mut_ptr().cast();
            unsafe { export_source_from_signal_array_handle("SourceSmoke", signals, "cpp", &args) }
                .unwrap_or_else(|error| panic!("{error}"))
        };

        let blocks = [
            "process = button(\"g\"), _ : ondemand(+ ~ *(0.5));",
            "process = 2, _ : upsampling(+ ~ *(0.5));",
            "process = 3, _ : downsampling(+ ~ *(0.5));",
            "process(x) = (x > 0), x : ondemand(\\(y).((y > 1), y : ondemand(+ ~ _)));",
        ]
        .map(boxes);
        for process in blocks {
            let expected = unsafe { create_source(process, "cpp") }.unwrap();
            let outputs = signals(process);
            assert_eq!(compile(outputs.clone(), &[]), expected);
            compile(outputs.clone(), &["-vec"]);
            assert_eq!(signals(process), outputs, "the same box, the same signals");
        }

        // Two blocks of two boxes in one program, as one box would have them.
        let both = [blocks[1], blocks[2]].map(signals).concat();
        let together = unsafe { create_source(CboxPar(blocks[1], blocks[2]), "cpp") }.unwrap();
        let separate = compile(both.clone(), &[]);
        assert_eq!(
            separate.matches("fRec").count(),
            together.matches("fRec").count(),
            "{separate}"
        );
        compile(both, &["-vec"]);
    }

    /// The table of a compilation has the numbers of its signals everywhere, in
    /// the clock and the inputs of a nested domain too.
    #[test]
    fn a_nested_clock_domain_is_renumbered_with_its_clock() {
        let _guard = fresh_test_context();
        let boxes = |source: &str| unsafe {
            let source = CString::new(source).unwrap();
            let process = CDSPToBoxes(
                c"clocks".as_ptr(),
                source.as_ptr(),
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            assert!(!process.is_null(), "{:?}", complete_error());
            process
        };
        // Its domains take the first numbers of the context.
        let first = boxes("process = par(i, 3, (i + 2, _ : upsampling(+ ~ *(0.5))));");
        let nested =
            boxes("process(x) = (x > 0), x : ondemand(\\(y).((y > 1), y : ondemand(+ ~ _)));");
        for (process, domains) in [(first, 3), (nested, 2)] {
            // Asserted outside: a panic would poison the context of the others.
            let (count, mut used) = with_ctx(|ctx| {
                let signals = signals_of_box(ctx, process).unwrap();
                let (mut stack, table) = adopt::program_clocks(ctx, signals);
                for (_, domain) in table.iter() {
                    stack.push(domain.clock);
                    stack.extend(&domain.inputs);
                }
                let (mut used, mut seen) = (Vec::new(), std::collections::HashSet::new());
                while let Some(id) = stack.pop() {
                    if !seen.insert(id) {
                        continue;
                    }
                    if let signals::SigMatch::ClockEnvToken(domain) =
                        signals::match_sig(&ctx.arena, id)
                    {
                        used.push(domain);
                    }
                    stack.extend(ctx.arena.children(id).unwrap_or_default());
                }
                (table.iter().count(), used)
            });
            used.sort_unstable();
            assert_eq!(count, domains);
            assert_eq!(used, (0..domains as u32).collect::<Vec<_>>());
        }
    }

    #[test]
    fn create_source_from_boxes_reports_unsupported_language() {
        let _guard = fresh_test_context();

        let err = unsafe { create_source(CboxWire(), "dlang") }.expect_err("no such generator");
        assert!(
            err.contains("unsupported lang 'dlang' (expected asc, c, cmajor,"),
            "{err}"
        );

        destroyLibContext();
    }
}
