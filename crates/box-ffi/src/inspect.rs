//! Inspection of Box and Signal trees beyond the structural matchers:
//! primitives, extended (math) functions, foreign-function descriptors, labels
//! and definition names.
//!
//! # Mapping status
//! The C++ API declares these functions in `libfaust-box.h` and
//! `libfaust-signal.h` only; the reference has no C form of them. The `C*`
//! exports below are additions of this port, which the C++ headers wrap.
//!
//! # Source provenance (C++)
//! - `compiler/box_signal_api.cpp` (`xtendedName`, `xtendedArity`),
//! - `compiler/signals/prim2.cpp` (`ffname`, `ffarity`),
//! - `compiler/utils/names.cpp` (`getDefNameProperty`),
//! - `compiler/generator/description.cpp` (`extractName`),
//! - `compiler/boxes/boxes.cpp` (`isBoxPrim0`..`isBoxPrim5`) and
//!   `compiler/boxes/ppbox.cpp` (`prim1name`..`prim5name`).

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

use boxes::{BoxBuilder, BoxId, BoxMatch, match_box};
use signals::{SigMatch, match_sig};
use tlib::{NodeKind, TreeArena, TreeId, list_to_vec, tree_to_str};
use tree_ffi::{FfiTreeContext, with_global_context as with_ctx, write_out_handle};
use ui::split_label_metadata;

/// One block-diagram primitive: in C++, a `boxPrimN(foo)` where `foo` is the
/// signal constructor of `N` arguments.
pub struct BoxPrimitive {
    /// The name `prim1name`..`prim5name` give.
    pub name: &'static CStr,
    /// Number of arguments of the signal constructor.
    pub arity: usize,
    /// Builds the unapplied box.
    pub build: fn(&mut BoxBuilder<'_>) -> BoxId,
}

macro_rules! primitives {
    ($($name:literal $arity:literal $build:ident,)*) => {
        &[$(BoxPrimitive {
            name: $name,
            arity: $arity,
            build: |b| b.$build(),
        },)*]
    };
}

/// Every primitive, with the names of `ppbox.cpp`.
///
/// The functions of C++ `xtended` (`boxPow()`, `boxSin()`, ...) are not among
/// them: they are not `boxPrimN` in C++ either, see [`extended`].
pub static BOX_PRIMITIVES: &[BoxPrimitive] = primitives![
    c"mem" 1 delay1,
    c"int" 1 int_cast,
    c"float" 1 float_cast,
    c"lowest" 1 lowest,
    c"highest" 1 highest,
    c"+" 2 add,
    c"-" 2 sub,
    c"*" 2 mul,
    c"/" 2 div,
    c"%" 2 rem,
    c"&" 2 and,
    c"|" 2 or,
    c"xor" 2 xor,
    c"<<" 2 lsh,
    c">>" 2 rsh,
    c">>>" 2 lrsh,
    c"<" 2 lt,
    c"<=" 2 le,
    c">" 2 gt,
    c">=" 2 ge,
    c"==" 2 eq,
    c"!=" 2 ne,
    c"@" 2 delay,
    c"prefix" 2 prefix,
    c"attach" 2 attach,
    c"enable" 2 enable,
    c"control" 2 control,
    c"rdtable" 3 read_only_table,
    c"select2" 3 select2,
    c"assertbounds" 3 assert_bounds,
    c"select3" 4 select3,
    c"rwtable" 5 write_read_table,
];

/// The primitive that `id` is, if it is an unapplied one.
pub fn box_primitive(arena: &mut TreeArena, id: TreeId) -> Option<&'static BoxPrimitive> {
    // Hash-consing makes the comparison with a freshly built box exact.
    BOX_PRIMITIVES
        .iter()
        .find(|primitive| (primitive.build)(&mut BoxBuilder::new(arena)) == id)
}

/// Whether the box handle `b` is a primitive of `arity` arguments.
pub(crate) fn is_box_primitive(b: *mut c_void, arity: usize) -> bool {
    with_ctx(|ctx| {
        ctx.decode(b)
            .and_then(|id| box_primitive(&mut ctx.arena, id))
            .is_some_and(|primitive| primitive.arity == arity)
    })
}

/// An extended function (C++ `xtended`), as a box or applied as a signal.
struct Extended {
    name: &'static CStr,
    arity: c_uint,
}

/// The extended function of a tree: `boxPow()` or `sigPow(x, y)` for `pow`.
fn extended(arena: &TreeArena, id: TreeId) -> Option<&'static Extended> {
    macro_rules! entry {
        ($name:literal, $arity:literal) => {{
            static ENTRY: Extended = Extended {
                name: $name,
                arity: $arity,
            };
            Some(&ENTRY)
        }};
    }
    macro_rules! table {
        ($($unary:ident $unary_name:literal)* ; $($binary:ident $binary_name:literal)*) => {
            match (match_box(arena, id), match_sig(arena, id)) {
                $((BoxMatch::$unary, _) | (_, SigMatch::$unary(_)) => entry!($unary_name, 1),)*
                $((BoxMatch::$binary, _) | (_, SigMatch::$binary(..)) => entry!($binary_name, 2),)*
                _ => None,
            }
        };
    }
    table!(
        Abs c"abs" Acos c"acos" Asin c"asin" Atan c"atan" Ceil c"ceil" Cos c"cos"
        Exp c"exp" Exp10 c"exp10" Floor c"floor" Log c"log" Log10 c"log10"
        Rint c"rint" Round c"round" Sin c"sin" Sqrt c"sqrt" Tan c"tan" ;
        Atan2 c"atan2" Fmod c"fmod" Max c"max" Min c"min" Pow c"pow"
        Remainder c"remainder"
    )
}

/// The name of the extended function that a tree is, if any.
pub(crate) fn extended_name(arena: &TreeArena, id: TreeId) -> Option<&'static str> {
    extended(arena, id).and_then(|entry| entry.name.to_str().ok())
}

/// The single-precision name of an `FFUN` descriptor.
pub(crate) fn foreign_name(arena: &TreeArena, ff: TreeId) -> Option<&str> {
    let signature = foreign_signature(arena, ff)?;
    tree_to_str(arena, *list_to_vec(arena, signature[1])?.first()?)
}

/// The `(return type, names, argument types)` list of an `FFUN` descriptor.
fn foreign_signature(arena: &TreeArena, ff: TreeId) -> Option<Vec<TreeId>> {
    let node = arena.node(ff)?;
    let NodeKind::Tag(tag) = node.kind else {
        return None;
    };
    if arena.tag_name(tag) != Some("FFUN") {
        return None;
    }
    let signature = list_to_vec(arena, node.children.get(0)?)?;
    (signature.len() >= 2).then_some(signature)
}

/// The name a definition is known by: C++ `setDefNameProperty` cuts a name
/// longer than `-mns` (40 by default) to its first and last thirds.
pub(crate) fn definition_name_property(name: &str) -> String {
    const MAX_NAME_SIZE: usize = 40;
    let count = name.chars().count();
    if count <= MAX_NAME_SIZE {
        return name.to_owned();
    }
    let third = MAX_NAME_SIZE / 3;
    let head: String = name.chars().take(third).collect();
    let tail: String = name.chars().skip(count - third).collect();
    format!("{head}...{tail}")
}

/// Runs `read` on the tree of a handle; `None` for a null or unknown handle.
fn on_tree<R>(
    tree: *mut c_void,
    read: impl FnOnce(&mut FfiTreeContext, TreeId) -> Option<R>,
) -> Option<R> {
    with_ctx(|ctx| {
        let id = ctx.decode(tree)?;
        read(ctx, id)
    })
}

#[unsafe(no_mangle)]
/// Returns the user data of a tree: an opaque non-null pointer for an extended
/// function (`boxPow()`, `sigPow(x, y)`, ...), null for any other tree.
///
/// As in C++, where the user data is the `xtended` object, a client tests it to
/// know whether `xtendedName` and `xtendedArity` apply.
///
/// # Safety
/// `b` may be null or a valid tree handle.
pub extern "C" fn CgetUserData(b: *mut c_void) -> *mut c_void {
    on_tree(b, |ctx, id| extended(&ctx.arena, id)).map_or(std::ptr::null_mut(), |entry| {
        std::ptr::from_ref(entry).cast_mut().cast()
    })
}

#[unsafe(no_mangle)]
/// Returns the name of an extended function (C++ `xtendedName`), or null for
/// any other tree, where C++ asserts. The string is static: do not free it.
///
/// # Safety
/// `tree` may be null or a valid tree handle.
pub extern "C" fn CxtendedName(tree: *mut c_void) -> *const c_char {
    on_tree(tree, |ctx, id| extended(&ctx.arena, id))
        .map_or(std::ptr::null(), |entry| entry.name.as_ptr())
}

#[unsafe(no_mangle)]
/// Returns the arity of an extended function (C++ `xtendedArity`), or 0 for
/// any other tree, where C++ asserts.
///
/// # Safety
/// `tree` may be null or a valid tree handle.
pub extern "C" fn CxtendedArity(tree: *mut c_void) -> c_uint {
    on_tree(tree, |ctx, id| extended(&ctx.arena, id)).map_or(0, |entry| entry.arity)
}

#[unsafe(no_mangle)]
/// Returns the single-precision name of a foreign function (C++ `ffname`).
///
/// `ff` is the descriptor that `CisBoxFFun` and `CisSigFFun` give; null for any
/// other tree. The string is owned by the context: do not free it.
///
/// # Safety
/// `ff` may be null or a valid tree handle.
pub extern "C" fn Cffname(ff: *mut c_void) -> *const c_char {
    on_tree(ff, |ctx, id| {
        let name = foreign_name(&ctx.arena, id)?.to_owned();
        Some(ctx.intern_c_str_ptr(&name))
    })
    .unwrap_or(std::ptr::null())
}

#[unsafe(no_mangle)]
/// Returns the number of arguments of a foreign function (C++ `ffarity`), given
/// the descriptor that `CisBoxFFun` and `CisSigFFun` give; 0 for any other tree.
///
/// # Safety
/// `ff` may be null or a valid tree handle.
pub extern "C" fn Cffarity(ff: *mut c_void) -> c_int {
    on_tree(ff, |ctx, id| {
        c_int::try_from(foreign_signature(&ctx.arena, id)?.len() - 2).ok()
    })
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
/// Gives the name of the definition a box comes from, as a symbol tree (C++
/// `getDefNameProperty`). The boxes that `CDSPToBoxes` returns have one.
///
/// # Safety
/// `b` may be null or a valid box handle; `id` must be null or writable.
pub unsafe extern "C" fn CgetDefNameProperty(b: *mut c_void, id: *mut *mut c_void) -> bool {
    on_tree(b, |ctx, tree| {
        let name = ctx.definition_name(tree)?;
        // SAFETY: `id` is null or writable, by the caller's contract.
        unsafe { write_out_handle(ctx, id, name) };
        Some(())
    })
    .is_some()
}

#[unsafe(no_mangle)]
/// Returns a label without its metadata, `"vol"` for `"vol [unit:dB]"` (C++
/// `extractName`). The caller frees the string with `freeCMemory`; null when
/// `full_label` is not a symbol.
///
/// # Safety
/// `full_label` may be null or a valid tree handle.
pub extern "C" fn CextractName(full_label: *mut c_void) -> *mut c_char {
    on_tree(full_label, |ctx, id| {
        let (name, _metadata) = split_label_metadata(ctx.text(id)?);
        Some(ffi_common::alloc_c_string(&name))
    })
    .unwrap_or(std::ptr::null_mut())
}
