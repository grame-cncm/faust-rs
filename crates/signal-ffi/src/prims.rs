//! Box primitives as the signal constructors they apply.
//!
//! In C++ a primitive box holds the address of a signal constructor:
//! `boxPrim2(sigAdd)` builds `+`, `isBoxPrim2(b, &p)` gives `sigAdd` back and
//! `prim2name(p)` names it (`compiler/boxes/boxes.cpp`,
//! `compiler/boxes/ppbox.cpp`). Here a box holds a tag, so these functions
//! translate between the two.
//!
//! An address received from a client is **applied, not compared**: to distinct
//! input signals, whose result tells which primitive it is. The client may so
//! pass a constructor of the C API (`CsigAdd`) or the inline wrapper of the C++
//! header (`sigAdd`), whose addresses differ.
//!
//! # Mapping status
//! Additions of this port: the reference declares these functions in its C++
//! headers only. They live here and not in `box-ffi` because they need the
//! signal constructors.

use std::ffi::{CStr, c_char, c_void};

use box_ffi::{BOX_PRIMITIVES, BoxPrimitive, box_primitive};
use tree_ffi::with_global_context as with_ctx;

use crate::*;

type Sig = *mut c_void;
/// Signal constructor without argument (C++ `prim0`).
pub type Prim0 = unsafe extern "C" fn() -> Sig;
/// Signal constructor of one argument (C++ `prim1`).
pub type Prim1 = unsafe extern "C" fn(Sig) -> Sig;
/// Signal constructor of two arguments (C++ `prim2`).
pub type Prim2 = unsafe extern "C" fn(Sig, Sig) -> Sig;
/// Signal constructor of three arguments (C++ `prim3`).
pub type Prim3 = unsafe extern "C" fn(Sig, Sig, Sig) -> Sig;
/// Signal constructor of four arguments (C++ `prim4`).
pub type Prim4 = unsafe extern "C" fn(Sig, Sig, Sig, Sig) -> Sig;
/// Signal constructor of five arguments (C++ `prim5`).
pub type Prim5 = unsafe extern "C" fn(Sig, Sig, Sig, Sig, Sig) -> Sig;

// The primitives without a constructor in the C API.
extern "C" fn sig_lowest(x: Sig) -> Sig {
    unary_signal(x, |b, x| b.lowest(x))
}
extern "C" fn sig_highest(x: Sig) -> Sig {
    unary_signal(x, |b, x| b.highest(x))
}
extern "C" fn sig_prefix(x: Sig, y: Sig) -> Sig {
    binary_signal(x, y, |b, x, y| b.prefix(x, y))
}
extern "C" fn sig_enable(x: Sig, y: Sig) -> Sig {
    binary_signal(x, y, |b, x, y| b.enable(x, y))
}
extern "C" fn sig_control(x: Sig, y: Sig) -> Sig {
    binary_signal(x, y, |b, x, y| b.control(x, y))
}
extern "C" fn sig_assert_bounds(x: Sig, y: Sig, z: Sig) -> Sig {
    ternary_signal(x, y, z, |b, x, y, z| b.assert_bounds(x, y, z))
}

/// Constructors by primitive name, those of [`BOX_PRIMITIVES`].
static PRIMS0: &[(&CStr, Prim0)] = &[];
static PRIMS1: &[(&CStr, Prim1)] = &[
    (c"mem", CsigDelay1),
    (c"int", CsigIntCast),
    (c"float", CsigFloatCast),
    (c"lowest", sig_lowest),
    (c"highest", sig_highest),
];
static PRIMS2: &[(&CStr, Prim2)] = &[
    (c"+", CsigAdd),
    (c"-", CsigSub),
    (c"*", CsigMul),
    (c"/", CsigDiv),
    (c"%", CsigRem),
    (c"&", CsigAND),
    (c"|", CsigOR),
    (c"xor", CsigXOR),
    (c"<<", CsigLeftShift),
    (c">>", CsigARightShift),
    (c">>>", CsigLRightShift),
    (c"<", CsigLT),
    (c"<=", CsigLE),
    (c">", CsigGT),
    (c">=", CsigGE),
    (c"==", CsigEQ),
    (c"!=", CsigNE),
    (c"@", CsigDelay),
    (c"prefix", sig_prefix),
    (c"attach", CsigAttach),
    (c"enable", sig_enable),
    (c"control", sig_control),
];
static PRIMS3: &[(&CStr, Prim3)] = &[
    (c"rdtable", CsigReadOnlyTable),
    (c"select2", CsigSelect2),
    (c"assertbounds", sig_assert_bounds),
];
static PRIMS4: &[(&CStr, Prim4)] = &[(c"select3", CsigSelect3)];
static PRIMS5: &[(&CStr, Prim5)] = &[(c"rwtable", CsigWriteReadTable)];

/// The primitive of a box handle.
fn primitive_of_box(b: Sig) -> Option<&'static BoxPrimitive> {
    with_ctx(|ctx| {
        let id = ctx.decode(b)?;
        box_primitive(&mut ctx.arena, id)
    })
}

/// The unapplied box of a primitive name, or null.
fn box_of(name: Option<&CStr>) -> Sig {
    let found = name.and_then(|name| BOX_PRIMITIVES.iter().find(|p| p.name == name));
    found.map_or(std::ptr::null_mut(), |primitive| {
        with_ctx(|ctx| {
            let id = (primitive.build)(&mut boxes::BoxBuilder::new(&mut ctx.arena));
            ctx.encode(id)
        })
    })
}

macro_rules! prim_exports {
    ($arity:literal $ty:ident $table:ident $identify:ident ($($arg:literal)*)
     $unknown:literal $name_fn:ident $box_fn:ident $match_fn:ident) => {
        /// The name of the primitive that `foo` builds, `None` if it is none.
        ///
        /// # Safety
        /// `foo` must be a signal constructor of this number of arguments.
        #[allow(unused_unsafe)] // the prim0 table is empty
        unsafe fn $identify(foo: Option<$ty>) -> Option<&'static CStr> {
            // SAFETY: the caller's contract; the arguments are live signals, and
            // no context lock is held while the constructor runs.
            let apply = |constructor: $ty| unsafe { constructor($(CsigInput($arg)),*) };
            let built = apply(foo?);
            if built.is_null() {
                return None;
            }
            // Hash-consing gives equal signals the same handle.
            $table
                .iter()
                .find(|(_, constructor)| apply(*constructor) == built)
                .map(|(name, _)| *name)
        }

        #[unsafe(no_mangle)]
        /// Returns the name of the primitive that a signal constructor builds
        /// (C++ `primNname`): `"+"` for `CsigAdd`, `"primN???"` for a function
        /// that is no primitive. The string is static: do not free it.
        ///
        /// # Safety
        /// `foo` must be null or a signal constructor of this number of
        /// arguments.
        pub unsafe extern "C" fn $name_fn(foo: Option<$ty>) -> *const c_char {
            // SAFETY: the caller's contract.
            unsafe { $identify(foo) }.unwrap_or($unknown).as_ptr()
        }

        #[unsafe(no_mangle)]
        /// Builds the box of the primitive that a signal constructor builds
        /// (C++ `boxPrimN`), or null for a function that is no primitive.
        ///
        /// # Safety
        /// As the function above.
        pub unsafe extern "C" fn $box_fn(foo: Option<$ty>) -> *mut c_void {
            // SAFETY: the caller's contract.
            box_of(unsafe { $identify(foo) })
        }

        #[unsafe(no_mangle)]
        /// Matches a primitive box of this number of arguments and gives its
        /// signal constructor (C++ `isBoxPrimN(b, &p)`).
        ///
        /// # Safety
        /// `b` may be null or a valid box handle; `p` must be null or writable.
        pub unsafe extern "C" fn $match_fn(b: *mut c_void, p: *mut Option<$ty>) -> bool {
            let Some(primitive) = primitive_of_box(b) else {
                return false;
            };
            let Some((_, constructor)) = $table
                .iter()
                .find(|(name, _)| primitive.arity == $arity && *name == primitive.name)
            else {
                return false;
            };
            if !p.is_null() {
                // SAFETY: `p` is writable, by the caller's contract.
                unsafe { p.write(Some(*constructor)) };
            }
            true
        }
    };
}

prim_exports!(0 Prim0 PRIMS0 identify0 () c"prim0???" Cprim0name CboxPrim0 CisBoxPrim0Fun);
prim_exports!(1 Prim1 PRIMS1 identify1 (0) c"prim1???" Cprim1name CboxPrim1 CisBoxPrim1Fun);
prim_exports!(2 Prim2 PRIMS2 identify2 (0 1) c"prim2???" Cprim2name CboxPrim2 CisBoxPrim2Fun);
prim_exports!(3 Prim3 PRIMS3 identify3 (0 1 2) c"prim3???" Cprim3name CboxPrim3 CisBoxPrim3Fun);
prim_exports!(4 Prim4 PRIMS4 identify4 (0 1 2 3) c"prim4???" Cprim4name CboxPrim4 CisBoxPrim4Fun);
prim_exports!(5 Prim5 PRIMS5 identify5 (0 1 2 3 4) c"prim5???" Cprim5name CboxPrim5 CisBoxPrim5Fun);

/// The names and arities of the constructor tables, for the test that they
/// cover [`BOX_PRIMITIVES`].
#[cfg(test)]
pub(crate) fn constructor_names() -> Vec<(&'static CStr, usize)> {
    let mut names = Vec::new();
    names.extend(PRIMS0.iter().map(|(name, _)| (*name, 0)));
    names.extend(PRIMS1.iter().map(|(name, _)| (*name, 1)));
    names.extend(PRIMS2.iter().map(|(name, _)| (*name, 2)));
    names.extend(PRIMS3.iter().map(|(name, _)| (*name, 3)));
    names.extend(PRIMS4.iter().map(|(name, _)| (*name, 4)));
    names.extend(PRIMS5.iter().map(|(name, _)| (*name, 5)));
    names
}
