//! `metadataCInterpreterDSPInstance` replays the program's global `declare`s,
//! as the C++ interpreter's `meta_block` does (they were missing before
//! 2026-11-23: the block was built from the fast-lane FIR `metadata` body,
//! which is empty), and a bitcode round trip keeps them.

use std::ffi::{CStr, CString, c_char, c_void};

use faust_interp::factory::{
    createCInterpreterDSPFactoryFromString, deleteCInterpreterDSPFactory, freeCMemory,
    getCInterpreterDSPFactoryJSON, readCInterpreterDSPFactoryFromBitcode,
    writeCInterpreterDSPFactoryToBitcode,
};
use faust_interp::instance::{
    createCInterpreterDSPInstance, deleteCInterpreterDSPInstance, metadataCInterpreterDSPInstance,
};
use faust_interp::types::{InterpreterDspFactory, MetaGlue};

const DECLARES: &str = "declare version \"1.2\";\n\
    declare author \"x\";\n\
    declare author \"y\";\n\
    process = _;\n";

/// The C++ interpreter's `meta_block` for [`DECLARES`] (libfaust 2.95.3),
/// apart from its `filename` and `name` entries (registry `DIFF-API-011`).
const CPP_ORDER: &[(&str, &str)] = &[("author", "x"), ("contributor", "y"), ("version", "1.2")];

unsafe extern "C" fn capture(meta: *mut c_void, key: *const c_char, value: *const c_char) {
    unsafe {
        let entries = &mut *(meta.cast::<Vec<(String, String)>>());
        entries.push((
            CStr::from_ptr(key).to_string_lossy().into_owned(),
            CStr::from_ptr(value).to_string_lossy().into_owned(),
        ));
    }
}

fn metadata(factory: *mut InterpreterDspFactory) -> Vec<(String, String)> {
    let mut entries = Vec::<(String, String)>::new();
    let mut meta = MetaGlue {
        meta_interface: (&raw mut entries).cast::<c_void>(),
        declare: Some(capture),
    };
    unsafe {
        let dsp = createCInterpreterDSPInstance(factory);
        assert!(!dsp.is_null());
        metadataCInterpreterDSPInstance(dsp, &raw mut meta);
        deleteCInterpreterDSPInstance(dsp);
    }
    entries
}

fn expected() -> Vec<(String, String)> {
    CPP_ORDER
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn metadata_and_json_replay_the_global_declares() {
    let name = CString::new("declares").unwrap();
    let code = CString::new(DECLARES).unwrap();
    let mut error = [0 as c_char; 4096];
    unsafe {
        let factory = createCInterpreterDSPFactoryFromString(
            name.as_ptr(),
            code.as_ptr(),
            0,
            std::ptr::null(),
            error.as_mut_ptr(),
        );
        assert!(
            !factory.is_null(),
            "{}",
            CStr::from_ptr(error.as_ptr()).to_string_lossy()
        );
        assert_eq!(metadata(factory), expected());

        let json = getCInterpreterDSPFactoryJSON(factory);
        let text = CStr::from_ptr(json).to_string_lossy().into_owned();
        freeCMemory(json.cast());
        assert!(
            text.contains(
                r#""meta": [ { "author": "x" },{ "contributor": "y" },{ "version": "1.2" }]"#
            ),
            "{text}"
        );

        let bitcode = writeCInterpreterDSPFactoryToBitcode(factory);
        assert!(!bitcode.is_null());
        deleteCInterpreterDSPFactory(factory);
        let restored = readCInterpreterDSPFactoryFromBitcode(bitcode, error.as_mut_ptr());
        freeCMemory(bitcode.cast());
        assert!(
            !restored.is_null(),
            "{}",
            CStr::from_ptr(error.as_ptr()).to_string_lossy()
        );
        assert_eq!(metadata(restored), expected());
        deleteCInterpreterDSPFactory(restored);
    }
}
