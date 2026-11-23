//! Instance functions of `llvm-dsp-c.h`.
//!
//! The lifecycle runs the compiled FIR bodies in the contract's order
//! (`porting/backend-lifecycle-contract-en.md`), as `LlvmDspInstance` does.
//! `buildUserInterface` and `metadata` replay the shared runtime descriptor
//! through the host's `UIGlue`/`MetaGlue`, each zone the address of its field
//! in this instance's state, as the Cranelift FFI does
//! (`cranelift-ffi/src/instance.rs`, `dispatch_ui_runtime`).

use std::ffi::{CString, c_char, c_int, c_void};

use codegen::backends::runtime_descriptor::RuntimeUiItem;
use ffi_common::{FfiFaustFloat, MetaGlue, UIGlue};

use super::{CFactory, CInstance, cache_register_instance, cache_remove_instance};

/// `[init, min, max, step]` narrowed to `FAUSTFLOAT`, as C++ passes them.
type SliderCallback = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *mut FfiFaustFloat,
    FfiFaustFloat,
    FfiFaustFloat,
    FfiFaustFloat,
    FfiFaustFloat,
);
type BargraphCallback = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    *mut FfiFaustFloat,
    FfiFaustFloat,
    FfiFaustFloat,
);

/// # Safety
///
/// `dsp` must be null or a live instance of this API.
unsafe fn with<T>(dsp: *mut CInstance, default: T, f: impl FnOnce(&mut CInstance) -> T) -> T {
    // SAFETY: the caller's contract.
    match unsafe { dsp.as_mut() } {
        Some(dsp) => f(dsp),
        None => default,
    }
}

/// A new instance of `factory`, deleted with it unless deleted before.
///
/// # Safety
///
/// `factory` must be null or a live factory of this API.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn createCDSPInstance(factory: *mut CFactory) -> *mut CInstance {
    // SAFETY: the caller's contract.
    let Some(c_factory) = (unsafe { factory.as_ref() }) else {
        return std::ptr::null_mut();
    };
    // A `-mem0` factory without a manager, or a failing manager: no
    // instance, as C++ `createDSPInstance` returns null.
    let Ok(dsp) = c_factory.factory.create_instance() else {
        return std::ptr::null_mut();
    };
    let instance = CInstance { factory, dsp };
    cache_register_instance(factory, instance)
}

/// Deletes an instance.
///
/// # Safety
///
/// `dsp` must be null or a live instance of this API.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn deleteCDSPInstance(dsp: *mut CInstance) {
    if !dsp.is_null() {
        cache_remove_instance(dsp);
    }
}

/// A new, uninitialized instance of the same factory (C++ `clone` is
/// `createDSPInstance`).
///
/// # Safety
///
/// As [`deleteCDSPInstance`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cloneCDSPInstance(dsp: *mut CInstance) -> *mut CInstance {
    // SAFETY: the caller's contract.
    unsafe {
        with(dsp, std::ptr::null_mut(), |dsp| {
            createCDSPInstance(dsp.factory.cast_mut())
        })
    }
}

/// # Safety
///
/// As [`deleteCDSPInstance`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getNumInputsCDSPInstance(dsp: *mut CInstance) -> c_int {
    // SAFETY: the caller's contract.
    unsafe { with(dsp, 0, |dsp| dsp.dsp.num_inputs() as c_int) }
}

/// # Safety
///
/// As [`deleteCDSPInstance`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getNumOutputsCDSPInstance(dsp: *mut CInstance) -> c_int {
    // SAFETY: the caller's contract.
    unsafe { with(dsp, 0, |dsp| dsp.dsp.num_outputs() as c_int) }
}

/// The sample rate `instanceConstants` stored.
///
/// # Safety
///
/// As [`deleteCDSPInstance`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getSampleRateCDSPInstance(dsp: *mut CInstance) -> c_int {
    // SAFETY: the caller's contract.
    unsafe { with(dsp, 0, |dsp| dsp.dsp.sample_rate()) }
}

/// `classInit` then `instanceInit`.
///
/// # Safety
///
/// As [`deleteCDSPInstance`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn initCDSPInstance(dsp: *mut CInstance, sample_rate: c_int) {
    // SAFETY: the caller's contract.
    unsafe {
        with(dsp, (), |dsp| {
            class_init(dsp, sample_rate);
            instanceInitCDSPInstance(dsp, sample_rate);
        });
    }
}

/// The compiled `staticInit` (C++ `classInit`).
fn class_init(dsp: &mut CInstance, sample_rate: c_int) {
    dsp.dsp.class_init(sample_rate);
}

/// `instanceConstants`, `instanceResetUserInterface`, `instanceClear`.
///
/// # Safety
///
/// As [`deleteCDSPInstance`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn instanceInitCDSPInstance(dsp: *mut CInstance, sample_rate: c_int) {
    // SAFETY: the caller's contract.
    unsafe {
        instanceConstantsCDSPInstance(dsp, sample_rate);
        instanceResetUserInterfaceCDSPInstance(dsp);
        instanceClearCDSPInstance(dsp);
    }
}

/// The compiled `instanceConstants`.
///
/// # Safety
///
/// As [`deleteCDSPInstance`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn instanceConstantsCDSPInstance(dsp: *mut CInstance, sample_rate: c_int) {
    // SAFETY: the caller's contract.
    unsafe { with(dsp, (), |dsp| dsp.dsp.instance_constants(sample_rate)) }
}

/// The compiled `instanceResetUserInterface`.
///
/// # Safety
///
/// As [`deleteCDSPInstance`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn instanceResetUserInterfaceCDSPInstance(dsp: *mut CInstance) {
    // SAFETY: the caller's contract.
    unsafe { with(dsp, (), |dsp| dsp.dsp.instance_reset_user_interface()) }
}

/// The compiled `instanceClear`, and nothing else.
///
/// # Safety
///
/// As [`deleteCDSPInstance`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn instanceClearCDSPInstance(dsp: *mut CInstance) {
    // SAFETY: the caller's contract.
    unsafe { with(dsp, (), |dsp| dsp.dsp.instance_clear()) }
}

/// Runs `compute` on the host's channel arrays.
///
/// # Safety
///
/// `dsp` as in [`deleteCDSPInstance`]; `inputs` and `outputs` must hold the
/// program's channel counts of pointers to `count` samples of its precision.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn computeCDSPInstance(
    dsp: *mut CInstance,
    count: c_int,
    inputs: *mut *mut c_void,
    outputs: *mut *mut c_void,
) {
    // SAFETY: the caller's contract.
    unsafe { with(dsp, (), |dsp| dsp.dsp.compute_raw(count, inputs, outputs)) }
}

/// Replays the program's widgets through `glue`, each zone the address of its
/// field in this instance.
///
/// # Safety
///
/// `dsp` as in [`deleteCDSPInstance`]; `glue` must be null or a valid
/// `UIGlue` whose callbacks accept its `ui_interface`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn buildUserInterfaceCDSPInstance(dsp: *mut CInstance, glue: *mut UIGlue) {
    // SAFETY: the caller's contract.
    let (Some(dsp), Some(glue)) = (unsafe { dsp.as_mut() }, unsafe { glue.as_ref() }) else {
        return;
    };
    // SAFETY: the factory outlives its registered instances.
    let Some(factory) = (unsafe { dsp.factory.as_ref() }) else {
        return;
    };
    let host = glue.ui_interface;
    let mut zone = |name: &str| -> Option<*mut FfiFaustFloat> {
        dsp.dsp.field_ptr(name).map(|ptr| ptr.cast())
    };
    for item in &factory.factory.runtime().ui_items {
        // SAFETY: host callbacks with the host's own context, labels that
        // live through the call, and zones inside this instance's state.
        unsafe {
            match item {
                RuntimeUiItem::OpenTabBox { label } => open_box(host, glue.open_tab_box, label),
                RuntimeUiItem::OpenHorizontalBox { label } => {
                    open_box(host, glue.open_horizontal_box, label);
                }
                RuntimeUiItem::OpenVerticalBox { label } => {
                    open_box(host, glue.open_vertical_box, label);
                }
                RuntimeUiItem::CloseBox => {
                    if let Some(f) = glue.close_box {
                        f(host);
                    }
                }
                RuntimeUiItem::Button { label, zone: field } => {
                    if let (Some(f), Ok(label), Some(z)) =
                        (glue.add_button, CString::new(label.as_str()), zone(field))
                    {
                        f(host, label.as_ptr(), z);
                    }
                }
                RuntimeUiItem::CheckButton { label, zone: field } => {
                    if let (Some(f), Ok(label), Some(z)) = (
                        glue.add_check_button,
                        CString::new(label.as_str()),
                        zone(field),
                    ) {
                        f(host, label.as_ptr(), z);
                    }
                }
                RuntimeUiItem::VerticalSlider {
                    label,
                    zone: field,
                    init,
                    lo,
                    hi,
                    step,
                } => slider(
                    host,
                    glue.add_vertical_slider,
                    label,
                    zone(field),
                    [*init, *lo, *hi, *step],
                ),
                RuntimeUiItem::HorizontalSlider {
                    label,
                    zone: field,
                    init,
                    lo,
                    hi,
                    step,
                } => slider(
                    host,
                    glue.add_horizontal_slider,
                    label,
                    zone(field),
                    [*init, *lo, *hi, *step],
                ),
                RuntimeUiItem::NumEntry {
                    label,
                    zone: field,
                    init,
                    lo,
                    hi,
                    step,
                } => slider(
                    host,
                    glue.add_num_entry,
                    label,
                    zone(field),
                    [*init, *lo, *hi, *step],
                ),
                RuntimeUiItem::HorizontalBargraph {
                    label,
                    zone: field,
                    lo,
                    hi,
                } => bargraph(
                    host,
                    glue.add_horizontal_bargraph,
                    label,
                    zone(field),
                    [*lo, *hi],
                ),
                RuntimeUiItem::VerticalBargraph {
                    label,
                    zone: field,
                    lo,
                    hi,
                } => bargraph(
                    host,
                    glue.add_vertical_bargraph,
                    label,
                    zone(field),
                    [*lo, *hi],
                ),
                RuntimeUiItem::Soundfile {
                    label,
                    url,
                    zone: field,
                } => {
                    // The zone of a soundfile is the address of its
                    // `Soundfile*` field, which `SoundUI::addSoundfile` fills.
                    if let (Some(f), Ok(label), Ok(url)) = (
                        glue.add_soundfile,
                        CString::new(label.as_str()),
                        CString::new(url.as_str()),
                    ) {
                        let z = zone(field).map_or(std::ptr::null_mut(), |z| z.cast());
                        f(host, label.as_ptr(), url.as_ptr(), z);
                    }
                }
                RuntimeUiItem::Declare {
                    zone: field,
                    key,
                    value,
                } => {
                    if let (Some(f), Ok(key), Ok(value)) = (
                        glue.declare,
                        CString::new(key.as_str()),
                        CString::new(value.as_str()),
                    ) {
                        let z = field
                            .as_deref()
                            .and_then(&mut zone)
                            .unwrap_or(std::ptr::null_mut());
                        f(host, z, key.as_ptr(), value.as_ptr());
                    }
                }
            }
        }
    }
}

/// Replays the program's `declare`d metadata through `meta`.
///
/// # Safety
///
/// `dsp` as in [`deleteCDSPInstance`]; `meta` must be null or a valid
/// `MetaGlue`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn metadataCDSPInstance(dsp: *mut CInstance, meta: *mut MetaGlue) {
    // SAFETY: the caller's contract.
    let (Some(dsp), Some(meta)) = (unsafe { dsp.as_ref() }, unsafe { meta.as_ref() }) else {
        return;
    };
    // SAFETY: the factory outlives its registered instances.
    let Some(factory) = (unsafe { dsp.factory.as_ref() }) else {
        return;
    };
    let Some(declare) = meta.declare else {
        return;
    };
    // The global `declare`s first, as C++ `metadata()` lists them, then the
    // FIR `metadata` body's entries (the Cranelift API's order).
    let runtime = factory.factory.runtime();
    for (key, value) in factory.meta.iter().chain(&runtime.meta_entries) {
        if let (Ok(key), Ok(value)) = (CString::new(key.as_str()), CString::new(value.as_str())) {
            // SAFETY: the host's callback with its own context.
            unsafe { declare(meta.meta_interface, key.as_ptr(), value.as_ptr()) };
        }
    }
}

/// # Safety
///
/// `callback`, when present, must accept `host`.
unsafe fn open_box(
    host: *mut c_void,
    callback: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
    label: &str,
) {
    if let (Some(f), Ok(label)) = (callback, CString::new(label)) {
        // SAFETY: the caller's contract.
        unsafe { f(host, label.as_ptr()) };
    }
}

/// # Safety
///
/// As [`open_box`]; `zone` points into a live instance state.
unsafe fn slider(
    host: *mut c_void,
    callback: Option<SliderCallback>,
    label: &str,
    zone: Option<*mut FfiFaustFloat>,
    [init, lo, hi, step]: [f64; 4],
) {
    if let (Some(f), Ok(label), Some(zone)) = (callback, CString::new(label), zone) {
        // SAFETY: the caller's contract.
        unsafe {
            f(
                host,
                label.as_ptr(),
                zone,
                init as FfiFaustFloat,
                lo as FfiFaustFloat,
                hi as FfiFaustFloat,
                step as FfiFaustFloat,
            );
        }
    }
}

/// # Safety
///
/// As [`slider`].
unsafe fn bargraph(
    host: *mut c_void,
    callback: Option<BargraphCallback>,
    label: &str,
    zone: Option<*mut FfiFaustFloat>,
    [lo, hi]: [f64; 2],
) {
    if let (Some(f), Ok(label), Some(zone)) = (callback, CString::new(label), zone) {
        // SAFETY: the caller's contract.
        unsafe {
            f(
                host,
                label.as_ptr(),
                zone,
                lo as FfiFaustFloat,
                hi as FfiFaustFloat,
            )
        };
    }
}

/// The zone and range of every slider, entry and bargraph, in declaration
/// order, for the `faust` crate (the Cranelift FFI's `control_ranges`).
///
/// # Safety
///
/// `dsp` must be null or a live instance of this API.
pub unsafe fn control_ranges(dsp: *mut CInstance) -> Vec<ffi_common::ControlRange> {
    // SAFETY: the caller's contract; the factory outlives its instances.
    let Some(dsp) = (unsafe { dsp.as_mut() }) else {
        return Vec::new();
    };
    let Some(factory) = (unsafe { dsp.factory.as_ref() }) else {
        return Vec::new();
    };
    let mut ranges = Vec::new();
    for item in &factory.factory.runtime().ui_items {
        let (field, bargraph, init, min, max, step) = match item {
            RuntimeUiItem::VerticalSlider {
                zone,
                init,
                lo,
                hi,
                step,
                ..
            }
            | RuntimeUiItem::HorizontalSlider {
                zone,
                init,
                lo,
                hi,
                step,
                ..
            }
            | RuntimeUiItem::NumEntry {
                zone,
                init,
                lo,
                hi,
                step,
                ..
            } => (zone, false, *init, *lo, *hi, *step),
            RuntimeUiItem::HorizontalBargraph { zone, lo, hi, .. }
            | RuntimeUiItem::VerticalBargraph { zone, lo, hi, .. } => {
                (zone, true, 0.0, *lo, *hi, 0.0)
            }
            _ => continue,
        };
        // At the compiled precision, as the zones hold them (Cranelift:
        // `control_ranges`): a single-precision program's ranges are floats.
        let at = |value: f64| {
            if factory.factory.is_double() {
                value
            } else {
                f64::from(value as f32)
            }
        };
        if let Some(zone) = dsp.dsp.field_ptr(field) {
            ranges.push(ffi_common::ControlRange {
                zone: zone.cast(),
                bargraph,
                init: at(init),
                min: at(min),
                max: at(max),
                step: at(step),
            });
        }
    }
    ranges
}
