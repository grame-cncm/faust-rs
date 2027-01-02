//! Factories created from boxes and from signals render what the factory
//! created from the source renders, in both precisions.

use std::ffi::{CStr, CString, c_char, c_void};

use faust_interp::factory::{
    compiled_is_double, createCInterpreterDSPFactoryFromBoxes,
    createCInterpreterDSPFactoryFromSignals, createCInterpreterDSPFactoryFromString,
    deleteCInterpreterDSPFactory, getCCompleteInterpreterDSPFactoryError,
};
use faust_interp::instance::{
    compute_f64, createCInterpreterDSPInstance, deleteCInterpreterDSPInstance,
    initCInterpreterDSPInstance,
};
use faust_interp::types::InterpreterDspFactory;

const NAME: &CStr = c"trees";
/// Recursion, delay, control, a math function and two outputs of one input.
const SOURCE: &CStr =
    c"process = _ <: (+ ~ *(0.7)), (@(3) : sin : *(hslider(\"g\", 0.3, 0, 1, 0.1)));";

/// The argument arrays of the C API.
fn with_argv<R>(args: &[&str], f: impl FnOnce(i32, *const *const c_char) -> R) -> R {
    let owned: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap()).collect();
    let argv: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
    f(argv.len() as i32, argv.as_ptr())
}

/// The process box of `SOURCE`.
fn source_box() -> *mut c_void {
    let mut error = [0 as c_char; 4096];
    let process = unsafe {
        box_ffi::CDSPToBoxes(
            NAME.as_ptr(),
            SOURCE.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            error.as_mut_ptr(),
        )
    };
    assert!(!process.is_null());
    process
}

/// 64 frames of both outputs for a decaying input, and the release of the
/// factory.
fn render(factory: *mut InterpreterDspFactory) -> Vec<Vec<f64>> {
    let message = getCCompleteInterpreterDSPFactoryError();
    assert!(!factory.is_null(), "{:?}", unsafe {
        message.as_ref().map(|m| CStr::from_ptr(m))
    });
    let input: Vec<f64> = (0..64).map(|i| 0.9_f64.powi(i)).collect();
    let mut outputs = vec![vec![0.0; 64]; 2];
    unsafe {
        let dsp = createCInterpreterDSPInstance(factory);
        initCInterpreterDSPInstance(dsp, 48_000);
        let outs: Vec<*mut f64> = outputs.iter_mut().map(|c| c.as_mut_ptr()).collect();
        compute_f64(dsp, 64, [input.as_ptr()].as_ptr(), outs.as_ptr());
        deleteCInterpreterDSPInstance(dsp);
        deleteCInterpreterDSPFactory(factory);
    }
    outputs
}

/// One test: the tree context is process-global, and `createLibContext`
/// invalidates the handles of another thread.
#[test]
fn boxes_and_signals_render_as_their_source() {
    box_ffi::createLibContext();
    let process = source_box();
    for args in [&[][..], &["-double"]] {
        let error = std::ptr::null_mut();
        let from_source = with_argv(args, |argc, argv| unsafe {
            createCInterpreterDSPFactoryFromString(
                NAME.as_ptr(),
                SOURCE.as_ptr(),
                argc,
                argv,
                error,
            )
        });
        let expected = render(from_source);
        assert!(expected[1].iter().any(|x| *x != 0.0));

        let from_boxes = with_argv(args, |argc, argv| unsafe {
            createCInterpreterDSPFactoryFromBoxes(NAME.as_ptr(), process, argc, argv, error)
        });
        assert_eq!(unsafe { compiled_is_double(from_boxes) }, !args.is_empty());
        // An equal program is the cached one.
        let again = with_argv(args, |argc, argv| unsafe {
            createCInterpreterDSPFactoryFromBoxes(NAME.as_ptr(), process, argc, argv, error)
        });
        assert_eq!(again, from_boxes);
        assert!(!unsafe { deleteCInterpreterDSPFactory(again) });
        assert_eq!(render(from_boxes), expected, "boxes {args:?}");

        let signals = unsafe { box_ffi::CboxesToSignals(process, error) };
        let from_signals = with_argv(args, |argc, argv| unsafe {
            createCInterpreterDSPFactoryFromSignals(NAME.as_ptr(), signals, argc, argv, error)
        });
        unsafe { box_ffi::freeCMemory(signals.cast()) };
        assert_eq!(render(from_signals), expected, "signals {args:?}");
    }

    // Failures: a null pointer and their message, never a panic.
    let refused = |create: &dyn Fn(*mut c_char) -> *mut InterpreterDspFactory| {
        let mut error = [0 as c_char; 4096];
        assert!(create(error.as_mut_ptr()).is_null());
        unsafe { CStr::from_ptr(error.as_ptr()) }
            .to_str()
            .unwrap()
            .to_owned()
    };
    let (none, no_args) = (std::ptr::null_mut(), std::ptr::null());
    let message = refused(&|error| unsafe {
        createCInterpreterDSPFactoryFromBoxes(NAME.as_ptr(), none, 0, no_args, error)
    });
    assert!(message.contains("null box_expr"), "{message}");
    let message = refused(&|error| unsafe {
        createCInterpreterDSPFactoryFromSignals(
            NAME.as_ptr(),
            std::ptr::null_mut(),
            0,
            no_args,
            error,
        )
    });
    assert!(message.contains("null signals"), "{message}");
    box_ffi::destroyLibContext();
}
