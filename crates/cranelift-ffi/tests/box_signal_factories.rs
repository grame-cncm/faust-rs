//! Factories created from boxes and from signals render what the factory
//! created from the source renders, with the same compile options.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use cranelift_ffi::factory::{
    createCCraneliftDSPFactoryFromBoxes, createCCraneliftDSPFactoryFromSignals,
    createCCraneliftDSPFactoryFromString, deleteCCraneliftDSPFactory,
    getCCompleteCraneliftDSPFactoryError,
};
use cranelift_ffi::instance::{
    computeCCraneliftDSPInstance, createCCraneliftDSPInstance, deleteCCraneliftDSPInstance,
    initCCraneliftDSPInstance,
};
use cranelift_ffi::types::CraneliftDspFactory;

const NAME: &CStr = c"trees";
const FRAMES: usize = 64;
/// Recursion, delay, control, a math function and two outputs of one input.
const SOURCE: &CStr =
    c"process = _ <: (+ ~ *(0.7)), (@(3) : sin : *(hslider(\"g\", 0.3, 0, 1, 0.1)));";

/// Renders both outputs for a decaying input, in the samples of the factory,
/// then releases it.
fn render_as<Sample: Copy + Default + Into<f64>>(
    factory: *mut CraneliftDspFactory,
    sample: impl Fn(f64) -> Sample,
) -> Vec<Vec<f64>> {
    let mut input: Vec<Sample> = (0..FRAMES as i32)
        .map(|i| sample(0.9_f64.powi(i)))
        .collect();
    let mut outputs = vec![vec![Sample::default(); FRAMES]; 2];
    unsafe {
        let dsp = createCCraneliftDSPInstance(factory);
        initCCraneliftDSPInstance(dsp, 48_000);
        let mut ins = [input.as_mut_ptr()];
        let mut outs: Vec<*mut Sample> = outputs.iter_mut().map(|c| c.as_mut_ptr()).collect();
        // The buffers hold the samples of the compiled code: `double` with
        // `-double`, behind the same C signature.
        computeCCraneliftDSPInstance(
            dsp,
            FRAMES as c_int,
            ins.as_mut_ptr().cast(),
            outs.as_mut_ptr().cast(),
        );
        deleteCCraneliftDSPInstance(dsp);
        deleteCCraneliftDSPFactory(factory);
    }
    outputs
        .into_iter()
        .map(|channel| channel.into_iter().map(Into::into).collect())
        .collect()
}

/// One test: the tree context is process-global, and `createLibContext`
/// invalidates the handles of another thread.
#[test]
fn boxes_and_signals_render_as_their_source() {
    box_ffi::createLibContext();
    let error = std::ptr::null_mut();
    let process = unsafe {
        box_ffi::CDSPToBoxes(
            NAME.as_ptr(),
            SOURCE.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            error,
        )
    };
    assert!(!process.is_null());
    for args in [&[][..], &["-double"], &["-double", "-vec", "-vs", "16"]] {
        let owned: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap()).collect();
        let argv: Vec<*const c_char> = owned.iter().map(|a| a.as_ptr()).collect();
        let (argc, argv) = (argv.len() as c_int, argv.as_ptr());
        let render = |factory: *mut CraneliftDspFactory| {
            let message = getCCompleteCraneliftDSPFactoryError();
            assert!(!factory.is_null(), "{args:?}: {:?}", unsafe {
                message.as_ref().map(|m| CStr::from_ptr(m))
            });
            if args.contains(&"-double") {
                render_as::<f64>(factory, |x| x)
            } else {
                render_as::<f32>(factory, |x| x as f32)
            }
        };
        let (name, source) = (NAME.as_ptr(), SOURCE.as_ptr());
        let expected = render(unsafe {
            createCCraneliftDSPFactoryFromString(name, source, argc, argv, error, 0)
        });
        assert!(expected[1].iter().any(|x| *x != 0.0));

        let from_boxes = render(unsafe {
            createCCraneliftDSPFactoryFromBoxes(name, process, argc, argv, error, 0)
        });
        assert_eq!(from_boxes, expected, "boxes {args:?}");

        let signals: *mut c_void = unsafe { box_ffi::CboxesToSignals(process, error) }.cast();
        let from_signals = render(unsafe {
            createCCraneliftDSPFactoryFromSignals(name, signals, argc, argv, error, 0)
        });
        unsafe { box_ffi::freeCMemory(signals) };
        assert_eq!(from_signals, expected, "signals {args:?}");
    }
    box_ffi::destroyLibContext();
}
