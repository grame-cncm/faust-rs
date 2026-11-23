//! The program's global `declare`s reach `metadata()` and the factory JSON
//! (they were missing before 2026-11-23: the fast-lane FIR `metadata` body is
//! empty, so the runtime descriptor had nothing to replay).

use std::ffi::{CStr, CString, c_char, c_void};

use super::{
    createCCraneliftDSPFactoryFromFile, createCCraneliftDSPFactoryFromString,
    deleteCCraneliftDSPFactory, freeCMemory, getCCraneliftDSPFactoryJSON,
    readCCraneliftDSPFactoryFromBitcode, writeCCraneliftDSPFactoryToBitcode,
};
use crate::instance::{
    createCCraneliftDSPInstance, deleteCCraneliftDSPInstance, metadataCCraneliftDSPInstance,
};
use crate::types::{CraneliftDspFactory, MetaGlue};

/// Declares in non-alphabetical source order, a repeated `author`, and no
/// `name`/`filename`, as the pinned C++ reference test DSP uses.
const DECLARES: &str = "declare zeta \"last\";\n\
    declare author \"x\";\n\
    declare author \"y\";\n\
    declare alpha \"first\";\n\
    declare version \"1.2\";\n\
    process = *(hslider(\"gain\", 0.5, 0, 1, 0.01));\n";

/// The keys and values the pinned C++ reference (`8eebea429`) lists in
/// `metadata(Meta*)` for [`DECLARES`], apart from its `compile_options` and
/// `filename` entries: alphabetical, the second `author` as `contributor`.
const CPP_DECLARE_ORDER: &[(&str, &str)] = &[
    ("alpha", "first"),
    ("author", "x"),
    ("contributor", "y"),
    ("version", "1.2"),
    ("zeta", "last"),
];

unsafe extern "C" fn capture_meta_entry(
    meta: *mut c_void,
    key: *const c_char,
    value: *const c_char,
) {
    unsafe {
        let entries = &mut *(meta.cast::<Vec<(String, String)>>());
        entries.push((
            CStr::from_ptr(key).to_string_lossy().into_owned(),
            CStr::from_ptr(value).to_string_lossy().into_owned(),
        ));
    }
}

/// What `metadata()` declares on a fresh instance of `factory`.
fn instance_metadata(factory: *mut CraneliftDspFactory) -> Vec<(String, String)> {
    let instance = unsafe { createCCraneliftDSPInstance(factory) };
    assert!(!instance.is_null());
    let mut entries = Vec::<(String, String)>::new();
    let mut meta = MetaGlue {
        meta_interface: (&raw mut entries).cast::<c_void>(),
        declare: Some(capture_meta_entry),
    };
    unsafe {
        metadataCCraneliftDSPInstance(instance, &raw mut meta);
        deleteCCraneliftDSPInstance(instance);
    }
    entries
}

fn factory_json(factory: *mut CraneliftDspFactory) -> String {
    unsafe {
        let ptr = getCCraneliftDSPFactoryJSON(factory);
        assert!(!ptr.is_null());
        let json = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        freeCMemory(ptr.cast());
        json
    }
}

fn string_factory(name: &str, source: &str) -> *mut CraneliftDspFactory {
    let name = CString::new(name).unwrap();
    let source = CString::new(source).unwrap();
    let mut err = [0 as c_char; 4096];
    let factory = unsafe {
        createCCraneliftDSPFactoryFromString(
            name.as_ptr(),
            source.as_ptr(),
            0,
            std::ptr::null(),
            err.as_mut_ptr(),
            1,
        )
    };
    assert!(
        !factory.is_null(),
        "{}",
        unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy()
    );
    factory
}

/// The declares replayed in C++ order, ahead of the backend's own keys, and
/// the same entries in the factory JSON `meta`.
fn assert_declares_replayed(factory: *mut CraneliftDspFactory) {
    let entries = instance_metadata(factory);
    let expected: Vec<(String, String)> = CPP_DECLARE_ORDER
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    assert_eq!(entries[..expected.len()], expected[..], "{entries:?}");
    assert_eq!(entries[expected.len()].0, "backend", "{entries:?}");
    let json: serde_json::Value = serde_json::from_str(&factory_json(factory)).unwrap();
    let meta: Vec<(String, String)> = json["meta"]
        .as_array()
        .expect("JSON meta array")
        .iter()
        .flat_map(|entry| entry.as_object().unwrap().iter())
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
        .collect();
    assert_eq!(meta, expected);
}

#[test]
fn string_factory_metadata_replays_global_declares() {
    let _guard = crate::test_serial_guard();
    let factory = string_factory("declares", DECLARES);
    assert_declares_replayed(factory);
    unsafe { assert!(deleteCCraneliftDSPFactory(factory)) };
}

#[test]
fn file_factory_metadata_replays_global_declares() {
    let _guard = crate::test_serial_guard();
    let path = std::env::temp_dir().join(format!(
        "faust-rs-cranelift-declares-{}.dsp",
        std::process::id()
    ));
    std::fs::write(&path, DECLARES).unwrap();
    let path_c = CString::new(path.as_os_str().to_string_lossy().as_bytes()).unwrap();
    let mut err = [0 as c_char; 4096];
    let factory = unsafe {
        createCCraneliftDSPFactoryFromFile(
            path_c.as_ptr(),
            0,
            std::ptr::null(),
            err.as_mut_ptr(),
            1,
        )
    };
    let _ = std::fs::remove_file(&path);
    assert!(
        !factory.is_null(),
        "{}",
        unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy()
    );
    assert_declares_replayed(factory);
    unsafe { assert!(deleteCCraneliftDSPFactory(factory)) };
}

#[test]
fn bitcode_restoration_keeps_global_declares() {
    let _guard = crate::test_serial_guard();
    let factory = string_factory("declares_bitcode", DECLARES);
    let payload = unsafe { writeCCraneliftDSPFactoryToBitcode(factory) };
    assert!(!payload.is_null());
    // Release the original first, or the cache hands it back unchanged.
    unsafe { assert!(deleteCCraneliftDSPFactory(factory)) };
    let mut err = [0 as c_char; 4096];
    let restored =
        unsafe { readCCraneliftDSPFactoryFromBitcode(payload.cast_const(), err.as_mut_ptr()) };
    unsafe { freeCMemory(payload.cast()) };
    assert!(
        !restored.is_null(),
        "{}",
        unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy()
    );
    assert_declares_replayed(restored);
    unsafe { assert!(deleteCCraneliftDSPFactory(restored)) };
}

/// Two programs that differ only by a `declare` lower to the same FIR; the
/// cache must still keep them apart, as the C++ cache (keyed on the expanded
/// source) does, or the second gets the first's `metadata()`.
#[test]
fn programs_differing_only_by_a_declare_get_distinct_factories() {
    let _guard = crate::test_serial_guard();
    let first = string_factory("declare_x", "declare author \"x\";\nprocess = _;\n");
    let second = string_factory("declare_x", "declare author \"y\";\nprocess = _;\n");
    assert_ne!(first, second);
    let author = |factory| {
        instance_metadata(factory)
            .into_iter()
            .find(|(key, _)| key == "author")
            .map(|(_, value)| value)
    };
    assert_eq!(author(first).as_deref(), Some("x"));
    assert_eq!(author(second).as_deref(), Some("y"));
    // A program without `declare`s keeps its key, and replays none.
    let plain = string_factory("declare_x", "process = _;\n");
    assert_ne!(plain, first);
    assert_eq!(instance_metadata(plain)[0].0, "backend");
    unsafe {
        assert!(deleteCCraneliftDSPFactory(first));
        assert!(deleteCCraneliftDSPFactory(second));
        assert!(deleteCCraneliftDSPFactory(plain));
    }
}
