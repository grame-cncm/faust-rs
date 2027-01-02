//! Phase L3: the libfaust LLVM C API, called as a C host calls it.

#![cfg(feature = "llvm")]

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Mutex, MutexGuard};

use ffi_common::{FfiFaustFloat, MetaGlue, UIGlue, free_c_memory};
use llvm_ffi::capi::CFactory;
use llvm_ffi::capi::factory::{
    createCDSPFactoryFromBoxes, createCDSPFactoryFromSignals, createCDSPFactoryFromString,
    deleteAllCDSPFactories, deleteCDSPFactory, getAllCDSPFactories, getCDSPCode,
    getCDSPFactoryFromSHAKey, getCDSPFactoryJSON, getCDSPMachineTarget, getCName, getCSHAKey,
    getCTarget, registerCForeignFunction,
};
use llvm_ffi::capi::instance::{
    buildUserInterfaceCDSPInstance, computeCDSPInstance, createCDSPInstance, deleteCDSPInstance,
    getNumInputsCDSPInstance, getNumOutputsCDSPInstance, getSampleRateCDSPInstance,
    initCDSPInstance, instanceInitCDSPInstance, metadataCDSPInstance,
};

/// The cache is process-global; `deleteAllCDSPFactories` must not run while
/// another test holds a factory.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A copied, freed C string.
fn take(raw: *mut c_char) -> String {
    assert!(!raw.is_null());
    // SAFETY: a C string this API allocated for `freeCMemory`.
    unsafe {
        let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
        free_c_memory(raw.cast());
        text
    }
}

fn create(source: &str, argv: &[&str], target: &str) -> (*mut CFactory, String) {
    let name = CString::new("capi").unwrap();
    let source = CString::new(source).unwrap();
    let args: Vec<CString> = argv.iter().map(|a| CString::new(*a).unwrap()).collect();
    let pointers: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
    let target = CString::new(target).unwrap();
    let mut error = vec![0 as c_char; 4096];
    // SAFETY: valid C strings, an argv of `pointers.len()` entries and a
    // 4096-byte error buffer.
    let factory = unsafe {
        createCDSPFactoryFromString(
            name.as_ptr(),
            source.as_ptr(),
            pointers.len() as i32,
            if pointers.is_empty() {
                std::ptr::null()
            } else {
                pointers.as_ptr()
            },
            target.as_ptr(),
            error.as_mut_ptr(),
            -1,
        )
    };
    // SAFETY: the buffer is NUL-terminated by `write_error_4096` or zeroed.
    let message = unsafe { CStr::from_ptr(error.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    (factory, message)
}

const GAIN: &str = r#"
declare name "capigain";
declare version "1";
declare author "faust-rs";
process = *(hslider("gain", 0.5, 0, 1, 0.01));
"#;

#[test]
fn factories_are_cached_by_sha_key_and_reference_counted() {
    let _guard = serial();
    let (first, error) = create(GAIN, &[], "");
    assert!(!first.is_null(), "{error}");
    let (second, _) = create(GAIN, &[], "");
    assert_eq!(first, second, "an identical factory comes from the cache");

    // SAFETY: live factories of this API.
    unsafe {
        let sha = take(getCSHAKey(first));
        assert_eq!(sha.len(), 40, "a SHA-1 hex key");
        let sha_c = CString::new(sha).unwrap();
        let third = getCDSPFactoryFromSHAKey(sha_c.as_ptr());
        assert_eq!(third, first);
        assert_eq!(take(getCName(first)), "capi");
        assert!(take(getCDSPCode(first)).contains("hslider"));
        let json = take(getCDSPFactoryJSON(first));
        assert!(json.contains("\"gain\""), "{json}");
        assert_eq!(take(getCTarget(first)), take(getCDSPMachineTarget()));

        // Three references: the last release deletes it.
        assert!(!deleteCDSPFactory(first));
        assert!(!deleteCDSPFactory(first));
        assert!(deleteCDSPFactory(first));
        assert!(getCDSPFactoryFromSHAKey(sha_c.as_ptr()).is_null());
    }
}

#[test]
fn programs_differing_only_by_a_declare_are_distinct_factories() {
    let _guard = serial();
    let (one, error) = create("declare author \"a\"; process = _ * 7;", &[], "");
    assert!(!one.is_null(), "{error}");
    let (two, error) = create("declare author \"b\"; process = _ * 7;", &[], "");
    assert!(!two.is_null(), "{error}");
    assert_ne!(one, two, "the same FIR, but not the same program");
    // SAFETY: live factories of this API.
    unsafe {
        assert!(take(getCDSPFactoryJSON(two)).contains("\"b\""));
        assert!(deleteCDSPFactory(one));
        assert!(deleteCDSPFactory(two));
    }
}

#[test]
fn errors_are_reported_and_no_factory_returned() {
    let _guard = serial();
    let (factory, error) = create("process = undefined_symbol;", &[], "");
    assert!(factory.is_null());
    assert!(error.contains("undefined_symbol"), "{error}");

    let (factory, error) = create(GAIN, &[], "sparc-sun-solaris:v9");
    assert!(factory.is_null());
    assert!(error.contains("host target"), "{error}");

    // A -mem0 factory compiles, but makes no instance before a manager is
    // bound (tests/mem0.rs binds one).
    let (factory, error) = create(GAIN, &["-mem0"], "");
    assert!(!factory.is_null(), "{error}");
    // SAFETY: a live factory of this API.
    unsafe {
        assert!(createCDSPInstance(factory).is_null());
        assert!(deleteCDSPFactory(factory));
    }
}

#[derive(Default)]
struct Captured {
    labels: Vec<String>,
    slider: Option<*mut FfiFaustFloat>,
    range: Vec<f32>,
    meta: Vec<(String, String)>,
}

unsafe extern "C" fn open_vertical(ui: *mut c_void, label: *const c_char) {
    // SAFETY: the test's own context and a C string from the API.
    unsafe {
        let captured = &mut *ui.cast::<Captured>();
        captured
            .labels
            .push(CStr::from_ptr(label).to_string_lossy().into_owned());
    }
}

unsafe extern "C" fn close_box(_ui: *mut c_void) {}

unsafe extern "C" fn add_slider(
    ui: *mut c_void,
    label: *const c_char,
    zone: *mut FfiFaustFloat,
    init: FfiFaustFloat,
    min: FfiFaustFloat,
    max: FfiFaustFloat,
    step: FfiFaustFloat,
) {
    // SAFETY: as above.
    unsafe {
        let captured = &mut *ui.cast::<Captured>();
        captured
            .labels
            .push(CStr::from_ptr(label).to_string_lossy().into_owned());
        captured.slider = Some(zone);
        captured.range = vec![init, min, max, step];
    }
}

unsafe extern "C" fn meta_declare(meta: *mut c_void, key: *const c_char, value: *const c_char) {
    // SAFETY: as above.
    unsafe {
        let captured = &mut *meta.cast::<Captured>();
        captured.meta.push((
            CStr::from_ptr(key).to_string_lossy().into_owned(),
            CStr::from_ptr(value).to_string_lossy().into_owned(),
        ));
    }
}

#[test]
fn instances_run_and_replay_their_interface_and_metadata() {
    let _guard = serial();
    let source = GAIN.replace("declare version \"1\";", "declare version \"2\";");
    let (factory, error) = create(&source, &[], "");
    assert!(!factory.is_null(), "{error}");
    let mut captured = Captured::default();
    // SAFETY: a live factory, its instance, and callback tables whose
    // context outlives the calls.
    unsafe {
        let dsp = createCDSPInstance(factory);
        assert!(!dsp.is_null());
        assert_eq!(getNumInputsCDSPInstance(dsp), 1);
        assert_eq!(getNumOutputsCDSPInstance(dsp), 1);
        initCDSPInstance(dsp, 48_000);
        assert_eq!(getSampleRateCDSPInstance(dsp), 48_000);

        let mut ui = UIGlue {
            ui_interface: (&mut captured as *mut Captured).cast(),
            open_tab_box: None,
            open_horizontal_box: None,
            open_vertical_box: Some(open_vertical),
            close_box: Some(close_box),
            add_button: None,
            add_check_button: None,
            add_vertical_slider: None,
            add_horizontal_slider: Some(add_slider),
            add_num_entry: None,
            add_horizontal_bargraph: None,
            add_vertical_bargraph: None,
            add_soundfile: None,
            declare: None,
        };
        buildUserInterfaceCDSPInstance(dsp, &mut ui);
        let mut meta = MetaGlue {
            meta_interface: (&mut captured as *mut Captured).cast(),
            declare: Some(meta_declare),
        };
        metadataCDSPInstance(dsp, &mut meta);

        assert_eq!(captured.labels, ["capigain", "gain"]);
        assert_eq!(captured.range, [0.5, 0.0, 1.0, 0.01]);
        assert!(
            captured
                .meta
                .contains(&("author".to_owned(), "faust-rs".to_owned()))
        );

        // The zone is the field `compute` reads: 0.25 * 2 = 0.5.
        let zone = captured.slider.expect("slider zone");
        assert_eq!(*zone, 0.5, "instanceResetUserInterface default");
        *zone = 0.25;
        let mut input = [2.0_f32; 8];
        let mut output = [0.0_f32; 8];
        let mut ins = [input.as_mut_ptr().cast::<c_void>()];
        let mut outs = [output.as_mut_ptr().cast::<c_void>()];
        computeCDSPInstance(dsp, 8, ins.as_mut_ptr(), outs.as_mut_ptr());
        assert!(output.iter().all(|&x| x == 0.5), "{output:?}");

        // instanceInit restores the default.
        instanceInitCDSPInstance(dsp, 48_000);
        assert_eq!(*zone, 0.5);
        deleteCDSPInstance(dsp);
        assert!(deleteCDSPFactory(factory));
    }
}

#[test]
fn a_registered_foreign_function_is_found_among_the_process_symbols() {
    let _guard = serial();
    // `fdimf` is in the C library but neither a math function the backends
    // implement nor in the `maths.lib` inventory: only a registration lets
    // the JIT call it.
    let source = "process = ffunction(float fdimf(float, float), <math.h>, \"\");";
    let (factory, error) = create(source, &[], "");
    assert!(factory.is_null(), "unregistered: refused");
    assert!(error.contains("fdimf"), "{error}");

    let name = CString::new("fdimf").unwrap();
    // SAFETY: a C string.
    unsafe { registerCForeignFunction(name.as_ptr()) };
    let (factory, error) = create(source, &[], "");
    assert!(!factory.is_null(), "{error}");
    // SAFETY: a live factory and its instance.
    unsafe {
        let dsp = createCDSPInstance(factory);
        initCDSPInstance(dsp, 44_100);
        let mut a = [5.0_f32, 1.0];
        let mut b = [2.0_f32, 3.0];
        let mut out = [0.0_f32; 2];
        let mut ins = [
            a.as_mut_ptr().cast::<c_void>(),
            b.as_mut_ptr().cast::<c_void>(),
        ];
        let mut outs = [out.as_mut_ptr().cast::<c_void>()];
        computeCDSPInstance(dsp, 2, ins.as_mut_ptr(), outs.as_mut_ptr());
        assert_eq!(out, [3.0, 0.0]);
        assert!(deleteCDSPFactory(factory));
    }
}

#[test]
fn delete_all_clears_the_cache() {
    let _guard = serial();
    let (factory, error) = create("process = _ * 3;", &[], "");
    assert!(!factory.is_null(), "{error}");
    // SAFETY: a live factory; the array is freed with `freeCMemory`.
    unsafe {
        let _instance = createCDSPInstance(factory);
        let all = getAllCDSPFactories();
        assert!(!all.is_null() && !(*all).is_null());
        free_c_memory(all.cast_mut().cast());
        deleteAllCDSPFactories();
        let all = getAllCDSPFactories();
        assert!((*all).is_null(), "empty after deleteAllCDSPFactories");
        free_c_memory(all.cast_mut().cast());
    }
}

/// Factories created from boxes and from signals render what the factory
/// created from the source renders, with the same compile options.
#[test]
fn boxes_and_signals_render_as_their_source() {
    const FRAMES: usize = 64;
    const SOURCE: &str =
        "process = _ <: (+ ~ *(0.7)), (@(3) : sin : *(hslider(\"g\", 0.3, 0, 1, 0.1)));";

    /// Renders both outputs for a decaying input, in the samples of the
    /// factory, then releases it.
    fn render_as<Sample: Copy + Default + Into<f64>>(
        factory: *mut CFactory,
        sample: impl Fn(f64) -> Sample,
    ) -> Vec<Vec<f64>> {
        let mut input: Vec<Sample> = (0..FRAMES as i32)
            .map(|i| sample(0.9_f64.powi(i)))
            .collect();
        let mut outputs = vec![vec![Sample::default(); FRAMES]; 2];
        let mut ins = [input.as_mut_ptr()];
        let mut outs: Vec<*mut Sample> = outputs.iter_mut().map(|c| c.as_mut_ptr()).collect();
        // SAFETY: a live factory; the buffers hold `FRAMES` samples of its
        // precision, `double` with `-double` behind the same C signature.
        unsafe {
            let dsp = createCDSPInstance(factory);
            assert!(!dsp.is_null());
            initCDSPInstance(dsp, 48_000);
            computeCDSPInstance(
                dsp,
                FRAMES as i32,
                ins.as_mut_ptr().cast(),
                outs.as_mut_ptr().cast(),
            );
            deleteCDSPInstance(dsp);
            deleteCDSPFactory(factory);
        }
        outputs
            .into_iter()
            .map(|channel| channel.into_iter().map(Into::into).collect())
            .collect()
    }

    let _guard = serial();
    box_ffi::createLibContext();
    let (name, source) = (c"capi", CString::new(SOURCE).unwrap());
    let (null, error) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: valid C strings and no options.
    let process = unsafe {
        box_ffi::CDSPToBoxes(
            name.as_ptr(),
            source.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            error,
        )
    };
    assert_ne!(process, null);
    for double in [false, true] {
        let args: &[&str] = if double { &["-double"] } else { &[] };
        let argv: Vec<*const c_char> = args.iter().map(|_| c"-double".as_ptr()).collect();
        let render = |factory: *mut CFactory| {
            assert!(!factory.is_null(), "{args:?}");
            if double {
                render_as::<f64>(factory, |x| x)
            } else {
                render_as::<f32>(factory, |x| x as f32)
            }
        };
        let (from_source, message) = create(SOURCE, args, "");
        assert!(!from_source.is_null(), "{message}");
        let expected = render(from_source);
        assert!(expected[1].iter().any(|x| *x != 0.0));

        // SAFETY: live handles of the box context, `argv.len()` options.
        unsafe {
            let (argc, argv, host) = (argv.len() as i32, argv.as_ptr(), c"".as_ptr());
            let from_boxes =
                createCDSPFactoryFromBoxes(name.as_ptr(), process, argc, argv, host, error, -1);
            assert_eq!(render(from_boxes), expected, "boxes {args:?}");
            let signals: *mut c_void = box_ffi::CboxesToSignals(process, error).cast();
            let from_signals =
                createCDSPFactoryFromSignals(name.as_ptr(), signals, argc, argv, host, error, -1);
            box_ffi::freeCMemory(signals);
            assert_eq!(render(from_signals), expected, "signals {args:?}");
        }
    }
    box_ffi::destroyLibContext();
}
