//! Shared Faust tree-handle support for C ABI crates.
//!
//! This crate owns the representation-level FFI mechanics that are common to
//! Box and Signal APIs: a `TreeArena`, stable opaque handles, context-owned C
//! strings, null-terminated handle arrays, and null-safe out-pointer helpers.
//! It intentionally does not export libfaust symbols; API crates remain
//! responsible for their public `Cbox*`, `Csig*`, and backend entry points.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::{Mutex, OnceLock};

use tlib::{NodeKind, TreeArena, TreeId, vec_to_list};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(non_camel_case_types)]
/// Scalar type tags shared by libfaust Box and Signal foreign APIs.
pub enum SType {
    kSInt = 0,
    kSReal = 1,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(non_camel_case_types)]
/// Binary operator tags shared by libfaust Box and Signal APIs.
pub enum SOperator {
    kAdd = 0,
    kSub = 1,
    kMul = 2,
    kDiv = 3,
    kRem = 4,
    kLsh = 5,
    kARsh = 6,
    kLRsh = 7,
    kGT = 8,
    kLT = 9,
    kGE = 10,
    kLE = 11,
    kEQ = 12,
    kNE = 13,
    kAND = 14,
    kOR = 15,
    kXOR = 16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
/// UI/control families registered by Signal FFI constructors.
pub enum FfiSignalControlKind {
    Button,
    Checkbox,
    VSlider,
    HSlider,
    NumEntry,
    VBargraph,
    HBargraph,
    Soundfile,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// Context-owned metadata for one Signal FFI UI/control constructor.
pub struct FfiSignalControl {
    /// Stable control id embedded in Signal UI leaves.
    pub id: u32,
    /// Control family.
    pub kind: FfiSignalControlKind,
    /// Original C label stored as an arena symbol tree.
    pub label: TreeId,
    /// The groups around the control, the outermost first: a list of
    /// `(kind, label)` pairs, empty for a control of the Signal API. It is the
    /// path that C++ keeps with the label of a UI signal made from a box.
    pub groups: TreeId,
    /// Optional initial value expression for sliders/numentries.
    pub init: Option<TreeId>,
    /// Optional minimum expression for sliders, numentries, and bargraphs.
    pub min: Option<TreeId>,
    /// Optional maximum expression for sliders, numentries, and bargraphs.
    pub max: Option<TreeId>,
    /// Optional step expression for sliders/numentries.
    pub step: Option<TreeId>,
    /// The signal a bargraph displays. It tells two bargraphs of one label
    /// apart, as in C++, where the signal is part of the same node.
    pub displayed: Option<TreeId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// The wrapper that made a clock domain.
pub enum FfiClockKind {
    OnDemand,
    Upsampling,
    Downsampling,
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// One clock domain of the signals made from a box: what C++ keeps in the clock
/// environment of a clocked signal (`compiler/propagate/propagate.cpp`,
/// `makeClockEnv`), where signals hold the number of a domain here.
pub struct FfiClockDomain {
    /// The enclosing domain, or none at the rate of the program.
    pub parent: Option<u32>,
    /// The wrapper.
    pub kind: FfiClockKind,
    /// The clock signal.
    pub clock: TreeId,
    /// The wrapper box.
    pub wrapper: TreeId,
    /// The other inputs of the wrapper.
    pub inputs: Vec<TreeId>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// What the Signal API knows of one signal's type: the scalar nature and the
/// interval that C++ keeps in the signal's type property.
///
/// Source provenance (C++): `getSigInterval`, `setSigInterval` and
/// `getSigNature` of `compiler/box_signal_api.cpp`.
pub struct FfiSignalType {
    /// Integer or real.
    pub nature: SType,
    /// Minimal value.
    pub lo: f64,
    /// Maximal value.
    pub hi: f64,
    /// Least significant bit, in bits.
    pub lsb: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FfiSignalControlKey {
    kind: FfiSignalControlKind,
    label: u32,
    groups: u32,
    init: Option<u32>,
    min: Option<u32>,
    max: Option<u32>,
    step: Option<u32>,
    displayed: Option<u32>,
}

impl FfiSignalControlKey {
    fn new(control: &FfiSignalControl) -> Self {
        Self {
            kind: control.kind,
            label: control.label.as_u32(),
            groups: control.groups.as_u32(),
            init: control.init.map(TreeId::as_u32),
            min: control.min.map(TreeId::as_u32),
            max: control.max.map(TreeId::as_u32),
            step: control.step.map(TreeId::as_u32),
            displayed: control.displayed.map(TreeId::as_u32),
        }
    }
}

/// Process-global arena and ownership state used behind opaque C tree handles.
pub struct FfiTreeContext {
    /// Hash-consed Box/Signal tree arena.
    pub arena: TreeArena,
    by_handle: HashMap<usize, TreeId>,
    by_tree: HashMap<u32, usize>,
    string_pool: Vec<CString>,
    signal_controls: Vec<FfiSignalControl>,
    signal_control_by_key: HashMap<FfiSignalControlKey, u32>,
    clock_domains: Vec<FfiClockDomain>,
    clock_domains_by_box: HashMap<TreeId, u32>,
    signal_types: HashMap<TreeId, FfiSignalType>,
    definition_names: HashMap<TreeId, TreeId>,
    next_handle: usize,
}

static GLOBAL_TREE_CONTEXT: OnceLock<Mutex<FfiTreeContext>> = OnceLock::new();

/// Returns the lazily initialized global FFI tree context.
///
/// This process-global context is shared by Box and Signal C ABI crates so
/// opaque handles produced by one API surface can be decoded by shared helpers
/// such as `CprintSignal` and `freeCMemory`.
pub fn global_context() -> &'static Mutex<FfiTreeContext> {
    GLOBAL_TREE_CONTEXT.get_or_init(|| Mutex::new(FfiTreeContext::new()))
}

/// Executes one closure while holding the shared global FFI tree context mutex.
pub fn with_global_context<R>(f: impl FnOnce(&mut FfiTreeContext) -> R) -> R {
    let mut guard = global_context().lock().expect("FFI tree context poisoned");
    f(&mut guard)
}

/// Resets the shared global FFI tree context.
pub fn reset_global_context() {
    with_global_context(|ctx| {
        *ctx = FfiTreeContext::new();
    });
}

impl FfiTreeContext {
    /// Creates a fresh context with the canonical `nil` handle reserved.
    pub fn new() -> Self {
        let mut ctx = Self {
            arena: TreeArena::new(),
            by_handle: HashMap::new(),
            by_tree: HashMap::new(),
            string_pool: Vec::new(),
            signal_controls: Vec::new(),
            signal_control_by_key: HashMap::new(),
            clock_domains: Vec::new(),
            clock_domains_by_box: HashMap::new(),
            signal_types: HashMap::new(),
            definition_names: HashMap::new(),
            next_handle: 1,
        };
        let nil = ctx.arena.nil();
        let _ = ctx.encode(nil);
        ctx
    }

    /// Encodes one arena tree id as a stable opaque FFI handle.
    pub fn encode(&mut self, id: TreeId) -> *mut c_void {
        if let Some(handle) = self.by_tree.get(&id.as_u32()).copied() {
            return handle as *mut c_void;
        }
        let handle = self.next_handle;
        self.next_handle = self.next_handle.saturating_add(1);
        self.by_handle.insert(handle, id);
        self.by_tree.insert(id.as_u32(), handle);
        handle as *mut c_void
    }

    /// Decodes one opaque FFI handle back into the corresponding arena tree id.
    pub fn decode(&self, ptr: *mut c_void) -> Option<TreeId> {
        if ptr.is_null() {
            return None;
        }
        let handle = ptr as usize;
        self.by_handle.get(&handle).copied()
    }

    /// Interns a C string as an arena symbol node.
    ///
    /// # Safety
    /// `label` must be null or point to a valid NUL-terminated C string.
    pub unsafe fn label_tree(&mut self, label: *const c_char) -> Option<TreeId> {
        if label.is_null() {
            return None;
        }
        let txt = unsafe { CStr::from_ptr(label) }.to_str().ok()?;
        Some(self.arena.symbol(txt))
    }

    /// Interns a Rust string in the context-owned C string pool.
    pub fn intern_c_str_ptr(&mut self, s: &str) -> *const c_char {
        let safe = s.replace('\0', "\\0");
        match CString::new(safe) {
            Ok(cstr) => {
                self.string_pool.push(cstr);
                self.string_pool
                    .last()
                    .map_or(std::ptr::null(), |v| v.as_ptr())
            }
            Err(_) => std::ptr::null(),
        }
    }

    /// Allocates a null-terminated array of opaque handles for a C return
    /// value.
    ///
    /// The array is registered with `ffi_common`, not with this context, so the
    /// exported `freeCMemory` of any adapter releases it, and it stays valid to
    /// free after the context is reset (`destroyLibContext`).
    pub fn alloc_handle_ptr_array(&mut self, values: Vec<*mut c_void>) -> *mut *mut c_void {
        ffi_common::alloc_ptr_array(values)
    }

    /// Frees a pointer previously returned by [`Self::alloc_handle_ptr_array`];
    /// returns `false` for any other pointer.
    pub fn free_if_handle_ptr_array(&mut self, ptr: *mut c_void) -> bool {
        ffi_common::free_if_owned_ptr_array(ptr)
    }

    /// Registers or reuses one Signal FFI UI/control descriptor.
    pub fn register_signal_control(
        &mut self,
        kind: FfiSignalControlKind,
        label: TreeId,
        init: Option<TreeId>,
        min: Option<TreeId>,
        max: Option<TreeId>,
        step: Option<TreeId>,
    ) -> u32 {
        let groups = self.arena.nil();
        self.intern_signal_control(FfiSignalControl {
            id: 0,
            kind,
            label,
            groups,
            init,
            min,
            max,
            step,
            displayed: None,
        })
    }

    /// The text of a name or a label. A symbol as C++ `tree2str`, and the string
    /// literal that the labels of a parsed program are here.
    #[must_use]
    pub fn text(&self, id: TreeId) -> Option<&str> {
        match self.arena.kind(id)? {
            NodeKind::Symbol(text) | NodeKind::StringLiteral(text) => Some(text),
            _ => None,
        }
    }

    /// Returns the number of a control, registering it when no equal one
    /// exists. The `id` of the argument is not read.
    pub fn intern_signal_control(&mut self, control: FfiSignalControl) -> u32 {
        let key = FfiSignalControlKey::new(&control);
        if let Some(id) = self.signal_control_by_key.get(&key).copied() {
            return id;
        }
        let id = u32::try_from(self.signal_controls.len()).unwrap_or(u32::MAX);
        self.signal_controls
            .push(FfiSignalControl { id, ..control });
        self.signal_control_by_key.insert(key, id);
        id
    }

    /// Returns one Signal FFI UI/control descriptor by id.
    pub fn signal_control(&self, id: u32) -> Option<&FfiSignalControl> {
        self.signal_controls.get(usize::try_from(id).ok()?)
    }

    /// Returns all Signal FFI UI/control descriptors in id order.
    pub fn signal_controls(&self) -> &[FfiSignalControl] {
        &self.signal_controls
    }

    /// The number that the first clock domain of a box has in the context, or
    /// will have: the same each time the box is made into signals, which are
    /// then the same signals.
    #[must_use]
    pub fn first_clock_domain(&self, box_id: TreeId) -> u32 {
        self.clock_domains_by_box
            .get(&box_id)
            .copied()
            .unwrap_or_else(|| u32::try_from(self.clock_domains.len()).unwrap_or(u32::MAX))
    }

    /// Registers the clock domains of a box, numbered from
    /// [`Self::first_clock_domain`]. Does nothing for a box that has them.
    pub fn add_clock_domains(&mut self, box_id: TreeId, domains: Vec<FfiClockDomain>) {
        let first = self.first_clock_domain(box_id);
        if !domains.is_empty() && self.clock_domains_by_box.insert(box_id, first).is_none() {
            self.clock_domains.extend(domains);
        }
    }

    /// Returns one clock domain by number.
    #[must_use]
    pub fn clock_domain(&self, id: u32) -> Option<&FfiClockDomain> {
        self.clock_domains.get(usize::try_from(id).ok()?)
    }

    /// Builds the scalar type code of a foreign signature (`0` = int, `1` = real).
    pub fn stype_tree(&mut self, ty: SType) -> TreeId {
        self.arena.int(ty as i64)
    }

    /// Builds the `FFUN(signature, incfile, libfile)` descriptor shared by the
    /// foreign-function constructors of the Box and Signal APIs.
    ///
    /// `names` are those for single, double, quad and fixed-point precision, as
    /// the headers document; a missing one repeats the previous one, as in the
    /// parser. The signature holds the argument types **last first**, the order
    /// the parser builds and the lowering reads. `None` without a name.
    ///
    /// Source provenance (C++): `boxFFun`/`sigFFun` of
    /// `compiler/box_signal_api.cpp`, which store the types last first too, but
    /// also reverse the four names, so that the reference calls the
    /// fixed-point name in single precision (not reproduced).
    pub fn foreign_function(
        &mut self,
        rtype: SType,
        names: &[String],
        atypes: &[SType],
        incfile: &str,
        libfile: &str,
    ) -> Option<TreeId> {
        let last = names.last()?;
        let slots: Vec<TreeId> = (0..names.len().max(4))
            .map(|slot| self.arena.symbol(names.get(slot).unwrap_or(last)))
            .collect();
        let names = vec_to_list(&mut self.arena, &slots);
        let mut signature = vec![self.stype_tree(rtype), names];
        for ty in atypes.iter().rev() {
            signature.push(self.stype_tree(*ty));
        }
        let signature = vec_to_list(&mut self.arena, &signature);
        let incfile = self.arena.symbol(incfile);
        let libfile = self.arena.symbol(libfile);
        let tag = self.arena.intern_tag("FFUN");
        Some(
            self.arena
                .intern(NodeKind::Tag(tag), &[signature, incfile, libfile]),
        )
    }

    /// Records the type of one signal, replacing the previous one (C++
    /// `setSigType`).
    pub fn set_signal_type(&mut self, signal: TreeId, ty: FfiSignalType) {
        self.signal_types.insert(signal, ty);
    }

    /// Returns the recorded type of one signal, if any (C++ `getSigType`).
    pub fn signal_type(&self, signal: TreeId) -> Option<FfiSignalType> {
        self.signal_types.get(&signal).copied()
    }

    /// Records the definition name of one box, a symbol tree (C++
    /// `setDefNameProperty`).
    pub fn set_definition_name(&mut self, tree: TreeId, name: TreeId) {
        self.definition_names.insert(tree, name);
    }

    /// Returns the definition name of one box, if any (C++
    /// `getDefNameProperty`).
    pub fn definition_name(&self, tree: TreeId) -> Option<TreeId> {
        self.definition_names.get(&tree).copied()
    }
}

impl Default for FfiTreeContext {
    fn default() -> Self {
        Self::new()
    }
}

/// Reads one optional C string and converts it to owned UTF-8.
///
/// # Safety
/// `label` must be null or point to a valid NUL-terminated C string.
pub unsafe fn read_c_string(label: *const c_char) -> Option<String> {
    if label.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(label) }
        .to_str()
        .ok()
        .map(ToOwned::to_owned)
}

/// Reads a null-terminated array of C strings; `None` for a null array or a
/// string that is not UTF-8.
///
/// # Safety
/// `strings` must be null or point to a null-terminated array of valid
/// NUL-terminated C strings.
pub unsafe fn read_c_string_array(strings: *const *const c_char) -> Option<Vec<String>> {
    if strings.is_null() {
        return None;
    }
    let mut out = Vec::new();
    // SAFETY: the caller's array is valid up to and including its null entry.
    while let Some(text) = unsafe { strings.add(out.len()).read().as_ref() } {
        // SAFETY: each non-null entry is a valid NUL-terminated C string.
        out.push(unsafe { read_c_string(text) }?);
    }
    Some(out)
}

/// Reads an [`SType`] array ended by `kSInt`, the form of the `atypes` of the C
/// API. `kSInt` being also the integer type, that form cannot say that an
/// argument is an integer: [`read_stype_slice`] can.
///
/// # Safety
/// `types` must be null or point to an array that holds a `kSInt`.
pub unsafe fn read_stype_array(types: *const SType) -> Option<Vec<SType>> {
    if types.is_null() {
        return None;
    }
    let mut out = Vec::new();
    loop {
        // SAFETY: the caller's array is valid up to and including its `kSInt`.
        match unsafe { types.add(out.len()).read() } {
            SType::kSInt => return Some(out),
            SType::kSReal => out.push(SType::kSReal),
        }
    }
}

/// Reads `count` argument types.
///
/// # Safety
/// `types` must point to `count` valid [`SType`] values, or be null when
/// `count` is 0.
pub unsafe fn read_stype_slice(types: *const SType, count: c_int) -> Option<Vec<SType>> {
    match usize::try_from(count) {
        Ok(0) => Some(Vec::new()),
        // SAFETY: the caller's array holds `count` values.
        Ok(count) if !types.is_null() => {
            Some(unsafe { std::slice::from_raw_parts(types, count) }.to_vec())
        }
        _ => None,
    }
}

/// Writes one tree handle result to an optional out-pointer.
///
/// # Safety
/// `out` must be null or point to writable memory for one handle.
pub unsafe fn write_out_handle(ctx: &mut FfiTreeContext, out: *mut *mut c_void, value: TreeId) {
    if !out.is_null() {
        unsafe {
            *out = ctx.encode(value);
        }
    }
}

/// Writes one integer result to an optional out-pointer.
///
/// # Safety
/// `out` must be null or point to writable memory for one integer.
pub unsafe fn write_out_int(out: *mut c_int, value: i32) {
    if !out.is_null() {
        unsafe {
            *out = value;
        }
    }
}

/// Writes one floating-point result to an optional out-pointer.
///
/// # Safety
/// `out` must be null or point to writable memory for one `f64`.
pub unsafe fn write_out_real(out: *mut f64, value: f64) {
    if !out.is_null() {
        unsafe {
            *out = value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_tree_handles_stably() {
        let mut ctx = FfiTreeContext::new();
        let a = ctx.arena.int(1);
        let first = ctx.encode(a);
        let second = ctx.encode(a);

        assert_eq!(first, second);
        assert_eq!(ctx.decode(first), Some(a));
    }

    #[test]
    fn tracks_null_terminated_handle_arrays() {
        let mut ctx = FfiTreeContext::new();
        let raw = ctx.alloc_handle_ptr_array(vec![std::ptr::dangling_mut::<c_void>()]);

        assert!(!raw.is_null());
        assert!(unsafe { (*raw.add(1)).is_null() });
        assert!(ctx.free_if_handle_ptr_array(raw.cast()));
        assert!(!ctx.free_if_handle_ptr_array(raw.cast()));
    }

    /// A host may destroy the library context before releasing the arrays it
    /// received, as C++ `free` allows; the array must outlive the context.
    #[test]
    fn handle_arrays_outlive_a_context_reset() {
        let mut ctx = FfiTreeContext::new();
        let raw = ctx.alloc_handle_ptr_array(vec![std::ptr::dangling_mut::<c_void>()]);
        drop(ctx);

        let mut fresh = FfiTreeContext::new();
        assert!(fresh.free_if_handle_ptr_array(raw.cast()));
    }

    /// The signature layout of the parser: the four names in order, then the
    /// argument types last first.
    #[test]
    fn foreign_signature_keeps_the_names_in_order_and_the_types_last_first() {
        let mut ctx = FfiTreeContext::new();
        let names = ["mixf".to_owned(), "mix".to_owned()];
        let types = [SType::kSInt, SType::kSReal];
        let ff = ctx
            .foreign_function(SType::kSReal, &names, &types, "<m.h>", "")
            .unwrap();
        let signature = ctx.arena.node(ff).unwrap().children.get(0).unwrap();
        let items = tlib::list_to_vec(&ctx.arena, signature).unwrap();
        let names = tlib::list_to_vec(&ctx.arena, items[1]).unwrap();
        let texts: Vec<_> = names
            .iter()
            .map(|id| tlib::tree_to_str(&ctx.arena, *id).unwrap())
            .collect();
        assert_eq!(texts, ["mixf", "mix", "mix", "mix"]);
        let codes: Vec<_> = items[2..]
            .iter()
            .map(|id| tlib::tree_to_int(&ctx.arena, *id).unwrap())
            .collect();
        assert_eq!(codes, [1, 0]);
        assert!(
            ctx.foreign_function(SType::kSInt, &[], &[], "", "")
                .is_none()
        );
    }

    #[test]
    fn stype_arrays_end_at_ksint_unless_counted() {
        let types = [SType::kSReal, SType::kSInt, SType::kSReal];
        let (ended, counted) = unsafe {
            (
                read_stype_array(types.as_ptr()),
                read_stype_slice(types.as_ptr(), 3),
            )
        };
        assert_eq!(ended.unwrap(), types[..1]);
        assert_eq!(counted.unwrap(), types);
        assert!(unsafe { read_stype_slice(std::ptr::null(), 1) }.is_none());
    }

    #[test]
    fn reuses_signal_control_ids_for_identical_metadata() {
        let mut ctx = FfiTreeContext::new();
        let label = ctx.arena.symbol("gain");
        let init = ctx.arena.float(0.5);

        let first = ctx.register_signal_control(
            FfiSignalControlKind::HSlider,
            label,
            Some(init),
            None,
            None,
            None,
        );
        let second = ctx.register_signal_control(
            FfiSignalControlKind::HSlider,
            label,
            Some(init),
            None,
            None,
            None,
        );

        assert_eq!(first, second);
        assert_eq!(ctx.signal_controls().len(), 1);
    }
}
