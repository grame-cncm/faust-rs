//! `nffunction` on the Cranelift JIT, phase J1 of
//! `porting/nffunction-jit-support-plan-2026-11-28-en.md`.
//!
//! The FIR of an `nffunction` call passes the addresses of two struct arrays
//! (`LoadVarAddress`) to a `void name(const T* in, U* out)` call. Bound with
//! `registerCCraneliftForeignFunction`, the JIT calls the host function. The
//! programs are those of `crates/llvm-ffi/tests/nffunction.rs` (phase J0),
//! checked here through the Cranelift C API: the result of each call, the
//! number of calls (one per sample, one per frame inside `ondemand`, one per
//! `init` for constant arguments), both precisions, `instanceClear` and
//! `-mem0`. With the `llvm` feature, the two JITs are compared sample for
//! sample.
//!
//! The registry of host functions is process-global: each test registers its
//! own names, so the call counters of tests running in parallel do not mix.

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};

use cranelift_ffi::factory::{
    createCCraneliftDSPFactoryFromString, deleteCCraneliftDSPFactory,
    registerCCraneliftForeignFunction, registerCCraneliftForeignFunctionWithSignature,
    setCCraneliftMemoryManager,
};
use cranelift_ffi::instance::{
    computeCCraneliftDSPInstance, createCCraneliftDSPInstance, deleteCCraneliftDSPInstance,
    getNumInputsCCraneliftDSPInstance, getNumOutputsCCraneliftDSPInstance,
    initCCraneliftDSPInstance,
};
use cranelift_ffi::types::{CraneliftDspFactory, CraneliftDspInstance};
use ffi_common::{FAUST_MEMORY_MANAGER_ABI_VERSION, FaustMemoryManager, FaustMemoryType};

fn register(name: &str, f: unsafe extern "C" fn(*const f32, *mut f32)) {
    let name = CString::new(name).unwrap();
    // SAFETY: a C string and a function with the declared shape.
    unsafe { registerCCraneliftForeignFunction(name.as_ptr(), f as *mut c_void) };
}

fn register_f64(name: &str, f: unsafe extern "C" fn(*const f64, *mut f64)) {
    let name = CString::new(name).unwrap();
    // SAFETY: as `register`.
    unsafe { registerCCraneliftForeignFunction(name.as_ptr(), f as *mut c_void) };
}

/// Compiles `source` with the Faust options of `argv`; the error text on
/// failure.
fn create(source: &str, argv: &[&str]) -> Result<*mut CraneliftDspFactory, String> {
    let name = CString::new("nf").unwrap();
    let source = CString::new(source).unwrap();
    let args: Vec<CString> = argv.iter().map(|a| CString::new(*a).unwrap()).collect();
    let pointers: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
    let mut error = vec![0 as c_char; 4096];
    // SAFETY: valid C strings, an argv of `pointers.len()` entries, a 4096-byte
    // error buffer.
    let factory = unsafe {
        createCCraneliftDSPFactoryFromString(
            name.as_ptr(),
            source.as_ptr(),
            pointers.len() as i32,
            if pointers.is_empty() {
                std::ptr::null()
            } else {
                pointers.as_ptr()
            },
            error.as_mut_ptr(),
            0,
        )
    };
    if factory.is_null() {
        // SAFETY: the library NUL-terminates the buffer.
        return Err(unsafe { CStr::from_ptr(error.as_ptr()) }
            .to_string_lossy()
            .into_owned());
    }
    Ok(factory)
}

/// A live instance of a factory, deleted with it.
struct Dsp {
    factory: *mut CraneliftDspFactory,
    dsp: *mut CraneliftDspInstance,
}

impl Dsp {
    fn new(factory: *mut CraneliftDspFactory) -> Self {
        // SAFETY: a live factory.
        let dsp = unsafe { createCCraneliftDSPInstance(factory) };
        assert!(!dsp.is_null(), "instance");
        Self { factory, dsp }
    }

    fn init(&mut self, sample_rate: i32) {
        // SAFETY: a live instance.
        unsafe { initCCraneliftDSPInstance(self.dsp, sample_rate) };
    }

    fn arity(&self) -> (i32, i32) {
        // SAFETY: a live instance.
        unsafe {
            (
                getNumInputsCCraneliftDSPInstance(self.dsp),
                getNumOutputsCCraneliftDSPInstance(self.dsp),
            )
        }
    }

    /// One `compute` over `inputs`, returning `outputs` buffers.
    fn render(&mut self, inputs: &[Vec<f32>], outputs: usize, frames: usize) -> Vec<Vec<f32>> {
        let mut ins: Vec<Vec<f32>> = inputs.to_vec();
        let mut outs = vec![vec![0.0_f32; frames]; outputs];
        let mut in_ptrs: Vec<*mut f32> = ins.iter_mut().map(|b| b.as_mut_ptr()).collect();
        let mut out_ptrs: Vec<*mut f32> = outs.iter_mut().map(|b| b.as_mut_ptr()).collect();
        // SAFETY: one buffer of `frames` samples per channel.
        unsafe {
            computeCCraneliftDSPInstance(
                self.dsp,
                frames as i32,
                in_ptrs.as_mut_ptr(),
                out_ptrs.as_mut_ptr(),
            );
        }
        outs
    }
}

impl Dsp {
    /// One `compute` of a `-double` program, whose `FAUSTFLOAT**` buffers are
    /// `double` (as in C++, where such a host defines `FAUSTFLOAT`).
    fn render_f64(&mut self, inputs: &[Vec<f64>], outputs: usize, frames: usize) -> Vec<Vec<f64>> {
        let mut ins: Vec<Vec<f64>> = inputs.to_vec();
        let mut outs = vec![vec![0.0_f64; frames]; outputs];
        let mut in_ptrs: Vec<*mut f32> = ins.iter_mut().map(|b| b.as_mut_ptr().cast()).collect();
        let mut out_ptrs: Vec<*mut f32> = outs.iter_mut().map(|b| b.as_mut_ptr().cast()).collect();
        // SAFETY: one `double` buffer of `frames` samples per channel, as a
        // `-double` program reads and writes them.
        unsafe {
            computeCCraneliftDSPInstance(
                self.dsp,
                frames as i32,
                in_ptrs.as_mut_ptr(),
                out_ptrs.as_mut_ptr(),
            );
        }
        outs
    }
}

impl Drop for Dsp {
    fn drop(&mut self) {
        // SAFETY: created by `new`, deleted once.
        unsafe {
            deleteCCraneliftDSPInstance(self.dsp);
            deleteCCraneliftDSPFactory(self.factory);
        }
    }
}

/// A deterministic input that is never zero, so a missing call shows.
fn signal(frames: usize, seed: usize) -> Vec<f32> {
    (0..frames)
        .map(|i| (((i * 7 + seed * 13) % 29) as f32 - 14.5) / 8.0)
        .collect()
}

fn bits(buffers: &[Vec<f32>]) -> Vec<Vec<u32>> {
    buffers
        .iter()
        .map(|b| b.iter().map(|x| x.to_bits()).collect())
        .collect()
}

// ── One call per sample ──────────────────────────────────────────────────────

static SUMDIFF_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn clif_nf_sumdiff(input: *const f32, output: *mut f32) {
    SUMDIFF_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the JIT passes its two-element input and three-element output
    // arrays.
    unsafe {
        let (a, b) = (*input, *input.add(1));
        *output = a + b;
        *output.add(1) = a - b;
        *output.add(2) = a * b;
    }
}

static SUMDIFF_D_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn clif_nf_sumdiffd(input: *const f64, output: *mut f64) {
    SUMDIFF_D_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: as `clif_nf_sumdiff`, in double precision.
    unsafe {
        let (a, b) = (*input, *input.add(1));
        *output = a + b;
        *output.add(1) = a - b;
        *output.add(2) = a * b;
    }
}

const SUMDIFF: &str = "process = nffunction((float[3]) clif_nf_sumdiff|clif_nf_sumdiffd(float[2]), \"nf.h\", \"\");\n";

#[test]
fn a_bound_call_runs_once_per_sample_with_exact_results() {
    register("clif_nf_sumdiff", clif_nf_sumdiff);
    let mut dsp = Dsp::new(create(SUMDIFF, &[]).expect("compiles"));
    assert_eq!(dsp.arity(), (2, 3));
    dsp.init(44_100);
    let (a, b) = (signal(64, 1), signal(64, 2));
    let before = SUMDIFF_CALLS.load(Ordering::Relaxed);
    let out = dsp.render(&[a.clone(), b.clone()], 3, 64);
    assert_eq!(SUMDIFF_CALLS.load(Ordering::Relaxed) - before, 64);
    for i in 0..64 {
        assert_eq!(out[0][i].to_bits(), (a[i] + b[i]).to_bits(), "sum {i}");
        assert_eq!(out[1][i].to_bits(), (a[i] - b[i]).to_bits(), "diff {i}");
        assert_eq!(out[2][i].to_bits(), (a[i] * b[i]).to_bits(), "product {i}");
    }
}

#[test]
fn double_precision_binds_the_second_name() {
    // `-double` calls `clif_nf_sumdiffd` on `double` arrays; the
    // single-precision name is not involved.
    register_f64("clif_nf_sumdiffd", clif_nf_sumdiffd);
    let mut dsp = Dsp::new(create(SUMDIFF, &["-double"]).expect("compiles"));
    dsp.init(44_100);
    let a: Vec<f64> = signal(32, 3)
        .into_iter()
        .map(|x| f64::from(x) / 3.0)
        .collect();
    let b: Vec<f64> = signal(32, 4)
        .into_iter()
        .map(|x| f64::from(x) / 7.0)
        .collect();
    let before = SUMDIFF_D_CALLS.load(Ordering::Relaxed);
    let out = dsp.render_f64(&[a.clone(), b.clone()], 3, 32);
    assert_eq!(SUMDIFF_D_CALLS.load(Ordering::Relaxed) - before, 32);
    for i in 0..32 {
        assert_eq!(out[0][i].to_bits(), (a[i] + b[i]).to_bits(), "sum {i}");
        assert_eq!(out[1][i].to_bits(), (a[i] - b[i]).to_bits(), "diff {i}");
        assert_eq!(out[2][i].to_bits(), (a[i] * b[i]).to_bits(), "product {i}");
    }
}

#[test]
fn an_unbound_call_is_refused_and_named() {
    let source = "process = nffunction((float[2]) clif_nf_unbound|clif_nf_unboundd(float[2]), \"nf.h\", \"\");\n";
    let message = create(source, &[]).expect_err("refused");
    assert!(message.contains("[FRS-CGEN-CLIF-0002]"), "{message}");
    assert!(
        message.contains("`clif_nf_unbound` has no host function"),
        "{message}"
    );
    assert!(
        message.contains("void clif_nf_unbound(const float*, float*)"),
        "{message}"
    );
    assert!(
        message.contains("registerCCraneliftForeignFunction"),
        "{message}"
    );
    assert!(
        !message.contains("extern_functions"),
        "Cranelift's own entry points: {message}"
    );

    // The probe's typed channel: `FRS-CODEGEN-0001`, the backend's code as
    // `detail_code`, the same text.
    let probe =
        cranelift_ffi::probe::engine::Factory::compile_from_string("nf", source, &[], false, 0);
    let Err(text) = probe else {
        panic!("an unbound call was accepted");
    };
    let failure = cranelift_ffi::probe::engine::last_compile_failure().expect("recorded");
    assert_eq!(failure.text, text);
    let report: serde_json::Value =
        serde_json::from_str(failure.diagnostics_json.as_deref().expect("a report")).expect("JSON");
    assert_eq!(report["diagnostics"][0]["code"], "FRS-CODEGEN-0001");
    assert_eq!(
        report["diagnostics"][0]["detail_code"],
        "FRS-CGEN-CLIF-0002"
    );
}

#[test]
fn a_scalar_signature_is_refused_for_an_nffunction() {
    // A scalar signature cannot describe `void name(const float*, float*)`:
    // the call is refused rather than converted to the wrong types.
    let name = CString::new("clif_nf_signed").unwrap();
    let signature = CString::new("float(float, float)").unwrap();
    // SAFETY: C strings and a callable function.
    let registered = unsafe {
        registerCCraneliftForeignFunctionWithSignature(
            name.as_ptr(),
            clif_nf_sumdiff as *mut c_void,
            signature.as_ptr(),
        )
    };
    assert!(registered);
    let source = "process = nffunction((float[3]) clif_nf_signed|clif_nf_signedd(float[2]), \"nf.h\", \"\");\n";
    let message = create(source, &[]).expect_err("refused");
    assert!(
        message.contains("float clif_nf_signed(float, float)"),
        "{message}"
    );
    assert!(message.contains("cannot describe"), "{message}");
}

// ── One call per frame, inside `ondemand` ────────────────────────────────────

/// A frame of the last four samples every fourth sample, through `FX`; the
/// outputs hold between frames. `FX` is the `nffunction` or its pure Faust
/// twin, which computes the same products.
fn frame_program(name: &str, fx: &str) -> String {
    format!(
        "nf = nffunction((float[4]) {name}|{name}d(float[4]), \"nf.h\", \"\");\n\
         twin = \\(a, b, c, d).(d, 2.0 * c, 3.0 * b, 4.0 * a);\n\
         clk = (+(1) ~ _) % 4 == 0;\n\
         process = (clk, (_ <: _, @(1), @(2), @(3))) : ondemand({fx});\n"
    )
}

fn frame4(input: *const f32, output: *mut f32) {
    // SAFETY: four-element input and output arrays.
    unsafe {
        *output = *input.add(3);
        *output.add(1) = 2.0 * *input.add(2);
        *output.add(2) = 3.0 * *input.add(1);
        *output.add(3) = 4.0 * *input;
    }
}

static FRAME_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn clif_nf_frame4(input: *const f32, output: *mut f32) {
    FRAME_CALLS.fetch_add(1, Ordering::Relaxed);
    frame4(input, output);
}

#[test]
fn a_call_inside_ondemand_runs_once_per_frame_like_its_pure_faust_twin() {
    register("clif_nf_frame4", clif_nf_frame4);
    let input = vec![signal(256, 5)];
    let mut twin = Dsp::new(create(&frame_program("clif_nf_frame4", "twin"), &[]).expect("twin"));
    twin.init(44_100);
    let expected = twin.render(&input, 4, 256);

    let mut dsp = Dsp::new(create(&frame_program("clif_nf_frame4", "nf"), &[]).expect("compiles"));
    dsp.init(44_100);
    let before = FRAME_CALLS.load(Ordering::Relaxed);
    let first = dsp.render(&input, 4, 256);
    assert_eq!(
        FRAME_CALLS.load(Ordering::Relaxed) - before,
        256 / 4,
        "one call per frame"
    );
    assert_eq!(bits(&first), bits(&expected));
    assert!(
        first.iter().flatten().any(|&x| x != 0.0),
        "the frames are not silent"
    );

    // `init` runs `instanceClear`, which clears the result array and the
    // held outputs: the first frames repeat.
    dsp.init(44_100);
    let again = dsp.render(&input, 4, 256);
    assert_eq!(bits(&again), bits(&first), "a second init starts over");
}

// ── Constant arguments: one call per `init` ──────────────────────────────────

static CONST_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn clif_nf_const3(input: *const f32, output: *mut f32) {
    CONST_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: as `clif_nf_sumdiff`.
    unsafe {
        let (a, b) = (*input, *input.add(1));
        *output = a + b;
        *output.add(1) = a - b;
        *output.add(2) = a * b;
    }
}

#[test]
fn a_constant_call_runs_in_instance_constants_only() {
    register("clif_nf_const3", clif_nf_const3);
    let source = "process = nffunction((float[3]) clif_nf_const3|clif_nf_const3d(float[2]), \"nf.h\", \"\")(3.0, 4.0);\n";
    let mut dsp = Dsp::new(create(source, &[]).expect("compiles"));
    assert_eq!(dsp.arity(), (0, 3));
    let before = CONST_CALLS.load(Ordering::Relaxed);
    dsp.init(44_100);
    assert_eq!(
        CONST_CALLS.load(Ordering::Relaxed) - before,
        1,
        "init calls it"
    );
    let out = dsp.render(&[], 3, 16);
    assert_eq!(
        CONST_CALLS.load(Ordering::Relaxed) - before,
        1,
        "compute does not"
    );
    assert!(out[0].iter().all(|&x| x == 7.0), "{:?}", out[0]);
    assert!(out[1].iter().all(|&x| x == -1.0), "{:?}", out[1]);
    assert!(out[2].iter().all(|&x| x == 12.0), "{:?}", out[2]);
    dsp.init(48_000);
    assert_eq!(CONST_CALLS.load(Ordering::Relaxed) - before, 2);
    let out = dsp.render(&[], 3, 16);
    assert!(out[0].iter().all(|&x| x == 7.0), "{:?}", out[0]);
}

// ── -mem0 ────────────────────────────────────────────────────────────────────

static MEM0_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn clif_nf_frame4_mem0(input: *const f32, output: *mut f32) {
    MEM0_CALLS.fetch_add(1, Ordering::Relaxed);
    frame4(input, output);
}

unsafe extern "C" fn plain_begin(_context: *mut c_void, _count: usize) {}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn plain_info(
    _context: *mut c_void,
    _name: *const c_char,
    _memory_type: FaustMemoryType,
    _count: usize,
    _size: usize,
    _align: usize,
    _reads: u64,
    _writes: u64,
) {
}

unsafe extern "C" fn plain_end(_context: *mut c_void) {}

unsafe extern "C" fn plain_allocate(
    _context: *mut c_void,
    size: usize,
    align: usize,
) -> *mut c_void {
    let layout = std::alloc::Layout::from_size_align(size.max(1), align.max(1)).expect("layout");
    // SAFETY: a non-zero size; freed by `plain_destroy`.
    unsafe { std::alloc::alloc_zeroed(layout).cast() }
}

unsafe extern "C" fn plain_destroy(
    _context: *mut c_void,
    ptr: *mut c_void,
    size: usize,
    align: usize,
) {
    let layout = std::alloc::Layout::from_size_align(size.max(1), align.max(1)).expect("layout");
    // SAFETY: allocated by `plain_allocate` with the same layout.
    unsafe { std::alloc::dealloc(ptr.cast(), layout) };
}

#[test]
fn mem0_runs_the_call_on_manager_storage() {
    register("clif_nf_frame4m", clif_nf_frame4_mem0);
    let program = frame_program("clif_nf_frame4m", "nf");
    let mut plain = Dsp::new(create(&program, &[]).expect("plain"));
    let managed = create(&program, &["-mem0"]).expect("mem0");
    let table = FaustMemoryManager {
        abi_version: FAUST_MEMORY_MANAGER_ABI_VERSION,
        struct_size: std::mem::size_of::<FaustMemoryManager>(),
        context: std::ptr::null_mut(),
        begin: Some(plain_begin),
        info: Some(plain_info),
        end: Some(plain_end),
        allocate: Some(plain_allocate),
        destroy: Some(plain_destroy),
    };
    let mut error = vec![0 as c_char; 4096];
    // SAFETY: a live factory, a valid table and error buffer.
    assert!(unsafe { setCCraneliftMemoryManager(managed, &table, error.as_mut_ptr()) });
    let mut managed = Dsp::new(managed);
    plain.init(44_100);
    managed.init(44_100);
    let input = vec![signal(128, 6)];
    let before = MEM0_CALLS.load(Ordering::Relaxed);
    let want = plain.render(&input, 4, 128);
    let got = managed.render(&input, 4, 128);
    assert_eq!(MEM0_CALLS.load(Ordering::Relaxed) - before, 2 * 128 / 4);
    assert_eq!(bits(&got), bits(&want), "-mem0 must not change the output");
}

// ── Cranelift against LLVM ───────────────────────────────────────────────────

#[cfg(feature = "llvm")]
static LLVM_FRAME_CALLS: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "llvm")]
unsafe extern "C" fn clif_nf_frame4_both(input: *const f32, output: *mut f32) {
    LLVM_FRAME_CALLS.fetch_add(1, Ordering::Relaxed);
    frame4(input, output);
}

#[cfg(feature = "llvm")]
#[test]
fn both_jits_render_the_same_samples() {
    use codegen::backends::cranelift::ExternFunction;
    use compiler::{Compiler, SignalFirLane};
    use llvm_ffi::{LlvmCompileOptions, LlvmDspFactory};

    register("clif_nf_frame4b", clif_nf_frame4_both);
    let program = frame_program("clif_nf_frame4b", "nf");
    let input = vec![signal(256, 9)];
    let mut clif = Dsp::new(create(&program, &[]).expect("cranelift"));
    clif.init(44_100);
    let from_cranelift = clif.render(&input, 4, 256);

    let source = program.clone();
    let fir = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            Compiler::new()
                .compile_source_to_fir_with_lane(
                    "nf.dsp",
                    &source,
                    SignalFirLane::TransformFastLane,
                )
                .expect("front end")
        })
        .expect("thread")
        .join()
        .expect("worker");
    let mut options = LlvmCompileOptions::default();
    options.extern_functions.insert(
        "clif_nf_frame4b".to_owned(),
        ExternFunction {
            address: clif_nf_frame4_both as *const c_void,
            signature: None,
        },
    );
    let llvm = LlvmDspFactory::from_fir(&fir.store, fir.module, &options).expect("llvm");
    let mut instance = llvm.create_instance().expect("instance");
    instance.init(44_100);
    let mut outs = vec![vec![0.0_f32; 256]; 4];
    let mut refs: Vec<&mut [f32]> = outs.iter_mut().map(Vec::as_mut_slice).collect();
    instance
        .compute(256, &[&input[0]], &mut refs)
        .expect("compute");
    assert_eq!(bits(&from_cranelift), bits(&outs));
    assert_eq!(LLVM_FRAME_CALLS.load(Ordering::Relaxed), 2 * 256 / 4);
}

// ── Pointer signatures (phase J2) ────────────────────────────────────────────

fn register_signed(name: &str, f: *mut c_void, signature: &str) {
    let name = CString::new(name).unwrap();
    let signature = CString::new(signature).unwrap();
    // SAFETY: C strings and a callable function.
    let registered = unsafe {
        registerCCraneliftForeignFunctionWithSignature(name.as_ptr(), f, signature.as_ptr())
    };
    assert!(registered, "the prototype parses");
}

static SIGNED_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn clif_nf_signed_ok(input: *const f32, output: *mut f32) {
    SIGNED_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: as `clif_nf_sumdiff`.
    unsafe {
        let (a, b) = (*input, *input.add(1));
        *output = a + b;
        *output.add(1) = a - b;
        *output.add(2) = a * b;
    }
}

static SIGNED_D_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn clif_nf_signed_okd(input: *const f64, output: *mut f64) {
    SIGNED_D_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: as `clif_nf_sumdiffd`.
    unsafe {
        let (a, b) = (*input, *input.add(1));
        *output = a + b;
        *output.add(1) = a - b;
        *output.add(2) = a * b;
    }
}

#[test]
fn a_pointer_signature_of_the_right_shape_runs_like_an_unsigned_one() {
    register_signed(
        "clif_nf_signed_ok",
        clif_nf_signed_ok as *mut c_void,
        "void(const float*, float*)",
    );
    register_signed(
        "clif_nf_signed_okd",
        clif_nf_signed_okd as *mut c_void,
        "void clif_nf_signed_okd(const double*, double*)",
    );
    let source = "process = nffunction((float[3]) clif_nf_signed_ok|clif_nf_signed_okd(float[2]), \"nf.h\", \"\");\n";

    let mut dsp = Dsp::new(create(source, &[]).expect("single"));
    dsp.init(44_100);
    let (a, b) = (signal(32, 1), signal(32, 2));
    let before = SIGNED_CALLS.load(Ordering::Relaxed);
    let out = dsp.render(&[a.clone(), b.clone()], 3, 32);
    assert_eq!(SIGNED_CALLS.load(Ordering::Relaxed) - before, 32);
    for i in 0..32 {
        assert_eq!(out[0][i].to_bits(), (a[i] + b[i]).to_bits(), "sum {i}");
        assert_eq!(out[2][i].to_bits(), (a[i] * b[i]).to_bits(), "product {i}");
    }

    let mut dsp = Dsp::new(create(source, &["-double"]).expect("double"));
    dsp.init(44_100);
    let a: Vec<f64> = signal(32, 3)
        .into_iter()
        .map(|x| f64::from(x) / 3.0)
        .collect();
    let b: Vec<f64> = signal(32, 4)
        .into_iter()
        .map(|x| f64::from(x) / 7.0)
        .collect();
    let before = SIGNED_D_CALLS.load(Ordering::Relaxed);
    let out = dsp.render_f64(&[a.clone(), b.clone()], 3, 32);
    assert_eq!(SIGNED_D_CALLS.load(Ordering::Relaxed) - before, 32);
    for i in 0..32 {
        assert_eq!(out[1][i].to_bits(), (a[i] - b[i]).to_bits(), "diff {i}");
    }
}

#[test]
fn a_pointer_signature_of_another_shape_fails_factory_creation() {
    // Each case registers its own name; the program declares float lists
    // unless the case says otherwise.
    let program = |name: &str, lists: &str| {
        format!("process = nffunction(({lists}[3]) {name}|{name}d({lists}[2]), \"nf.h\", \"\");\n")
    };
    for (name, signature, lists, argv, registered, call) in [
        // `float*` against an `int` list.
        (
            "clif_nf_bad_int",
            "void(const float*, float*)",
            "int",
            &[][..],
            "void clif_nf_bad_int(const float*, float*)",
            "void clif_nf_bad_int(const int*, int*)",
        ),
        // `double*` under `-single`.
        (
            "clif_nf_bad_double",
            "void(const double*, double*)",
            "float",
            &[][..],
            "void clif_nf_bad_double(const double*, double*)",
            "void clif_nf_bad_double(const float*, float*)",
        ),
        // One parameter instead of two.
        (
            "clif_nf_bad_arity",
            "void(const float*)",
            "float",
            &[][..],
            "void clif_nf_bad_arity(const float*)",
            "void clif_nf_bad_arity(const float*, float*)",
        ),
        // A `float` result.
        (
            "clif_nf_bad_ret",
            "float(const float*, float*)",
            "float",
            &[][..],
            "float clif_nf_bad_ret(const float*, float*)",
            "void clif_nf_bad_ret(const float*, float*)",
        ),
    ] {
        register_signed(name, clif_nf_signed_ok as *mut c_void, signature);
        let message = create(&program(name, lists), argv).expect_err(name);
        assert!(
            message.contains("[FRS-CGEN-CLIF-0002]"),
            "{name}: {message}"
        );
        assert!(message.contains(registered), "{name}: {message}");
        assert!(message.contains(call), "{name}: {message}");
    }
}
