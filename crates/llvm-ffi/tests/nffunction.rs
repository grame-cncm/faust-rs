//! `nffunction` on the LLVM JIT, phase J0 of
//! `porting/nffunction-jit-support-plan-2026-11-28-en.md`.
//!
//! The FIR of an `nffunction` call (two struct arrays, `void name(&in, &out)`,
//! loads of the results) needs no C compiler: bound to a host function by
//! address ([`LlvmCompileOptions::extern_functions`]), the JIT calls it. These
//! tests fix that behaviour: the result of each call, the number of calls
//! (one per sample, one per frame inside `ondemand`, one per `init` for
//! constant arguments), both precisions, `instanceClear` and `-mem0`.
//!
//! Each test binds its own host functions, so the call counters of tests
//! running in parallel do not mix.

#![cfg(feature = "llvm")]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use codegen::backends::cranelift::{ExternFunction, HostSignature};
use compiler::{CompileOptionArgs, Compiler, SignalFirLane};
use ffi_common::{FAUST_MEMORY_MANAGER_ABI_VERSION, FaustMemoryManager, FaustMemoryType};
use llvm_ffi::{LlvmCompileOptions, LlvmDspFactory, LlvmDspInstance};

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .expect("thread")
        .join()
        .expect("worker")
}

/// Compiles `source` with the Faust options of `argv`, the named host
/// functions bound by address.
fn compile(source: &str, argv: &[&str], bindings: &[(&str, *const c_void)]) -> LlvmDspFactory {
    let bindings: Vec<(&str, *const c_void, Option<&str>)> = bindings
        .iter()
        .map(|(name, address)| (*name, *address, None))
        .collect();
    try_compile(source, argv, &bindings).expect("compiles")
}

/// As [`compile`], each binding with an optional C prototype
/// (`HostSignature`); the factory error on failure.
fn try_compile(
    source: &str,
    argv: &[&str],
    bindings: &[(&str, *const c_void, Option<&str>)],
) -> Result<LlvmDspFactory, llvm_ffi::LlvmError> {
    let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
    let source = source.to_owned();
    let options = CompileOptionArgs::from_argv(&argv).expect("options");
    let fir = on_big_stack(move || {
        options
            .apply(Compiler::new())
            .compile_source_to_fir_with_lane("nf.dsp", &source, SignalFirLane::TransformFastLane)
            .expect("front end")
    });
    let mut extern_functions = HashMap::new();
    for (name, address, signature) in bindings {
        extern_functions.insert(
            (*name).to_owned(),
            ExternFunction {
                address: *address,
                signature: signature.map(|text| HostSignature::parse(text, None).expect(text)),
            },
        );
    }
    let llvm = LlvmCompileOptions {
        double: argv.iter().any(|arg| arg == "-double"),
        mem0: argv.iter().any(|arg| arg == "-mem0"),
        extern_functions,
        ..LlvmCompileOptions::default()
    };
    LlvmDspFactory::from_fir(&fir.store, fir.module, &llvm)
}

fn address(f: unsafe extern "C" fn(*const f32, *mut f32)) -> *const c_void {
    f as *const c_void
}

fn address_f64(f: unsafe extern "C" fn(*const f64, *mut f64)) -> *const c_void {
    f as *const c_void
}

/// Runs `instance` on `inputs` (one buffer per input), returning one buffer
/// per output.
fn render(instance: &mut LlvmDspInstance, inputs: &[Vec<f32>], outputs: usize) -> Vec<Vec<f32>> {
    let frames = inputs.first().map_or(16, Vec::len);
    let ins: Vec<&[f32]> = inputs.iter().map(Vec::as_slice).collect();
    let mut outs = vec![vec![0.0_f32; frames]; outputs];
    let mut out_refs: Vec<&mut [f32]> = outs.iter_mut().map(Vec::as_mut_slice).collect();
    instance
        .compute(frames, &ins, &mut out_refs)
        .expect("compute");
    outs
}

/// A deterministic input that is never zero, so a missing call shows.
fn signal(frames: usize, seed: usize) -> Vec<f32> {
    (0..frames)
        .map(|i| (((i * 7 + seed * 13) % 29) as f32 - 14.5) / 8.0)
        .collect()
}

// ── One call per sample ──────────────────────────────────────────────────────

const SUMDIFF: &str =
    "process = nffunction((float[3]) nf_sumdiff|nf_sumdiffd(float[2]), \"nf.h\", \"\");\n";

static SUMDIFF_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn nf_sumdiff(input: *const f32, output: *mut f32) {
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

unsafe extern "C" fn nf_sumdiffd(input: *const f64, output: *mut f64) {
    SUMDIFF_D_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: as `nf_sumdiff`, in double precision.
    unsafe {
        let (a, b) = (*input, *input.add(1));
        *output = a + b;
        *output.add(1) = a - b;
        *output.add(2) = a * b;
    }
}

#[test]
fn a_bound_call_runs_once_per_sample_with_exact_results() {
    let factory = compile(SUMDIFF, &[], &[("nf_sumdiff", address(nf_sumdiff))]);
    assert_eq!((factory.num_inputs(), factory.num_outputs()), (2, 3));
    let mut instance = factory.create_instance().expect("instance");
    instance.init(44_100);
    let (a, b) = (signal(64, 1), signal(64, 2));
    let before = SUMDIFF_CALLS.load(Ordering::Relaxed);
    let out = render(&mut instance, &[a.clone(), b.clone()], 3);
    assert_eq!(SUMDIFF_CALLS.load(Ordering::Relaxed) - before, 64);
    for i in 0..64 {
        assert_eq!(out[0][i].to_bits(), (a[i] + b[i]).to_bits(), "sum {i}");
        assert_eq!(out[1][i].to_bits(), (a[i] - b[i]).to_bits(), "diff {i}");
        assert_eq!(out[2][i].to_bits(), (a[i] * b[i]).to_bits(), "product {i}");
    }
}

#[test]
fn double_precision_binds_the_second_name() {
    // `-double` calls `nf_sumdiffd` on `double` arrays; `nf_sumdiff` is not
    // bound at all, so a wrong choice fails to compile.
    let factory = compile(
        SUMDIFF,
        &["-double"],
        &[("nf_sumdiffd", address_f64(nf_sumdiffd))],
    );
    let mut instance = factory.create_instance().expect("instance");
    instance.init(44_100);
    let a: Vec<f64> = signal(32, 3)
        .into_iter()
        .map(|x| f64::from(x) / 3.0)
        .collect();
    let b: Vec<f64> = signal(32, 4)
        .into_iter()
        .map(|x| f64::from(x) / 7.0)
        .collect();
    let mut out = vec![vec![0.0_f64; 32]; 3];
    let mut refs: Vec<&mut [f64]> = out.iter_mut().map(Vec::as_mut_slice).collect();
    let before = SUMDIFF_D_CALLS.load(Ordering::Relaxed);
    instance
        .compute_f64(32, &[&a, &b], &mut refs)
        .expect("compute");
    assert_eq!(SUMDIFF_D_CALLS.load(Ordering::Relaxed) - before, 32);
    for i in 0..32 {
        assert_eq!(out[0][i].to_bits(), (a[i] + b[i]).to_bits(), "sum {i}");
        assert_eq!(out[1][i].to_bits(), (a[i] - b[i]).to_bits(), "diff {i}");
        assert_eq!(out[2][i].to_bits(), (a[i] * b[i]).to_bits(), "product {i}");
    }
}

// ── One call per frame, inside `ondemand` ────────────────────────────────────

/// A frame of the last four samples every fourth sample, through `FX`; the
/// outputs hold between frames. `FX` is the `nffunction` or its pure Faust
/// twin, which computes the same products.
fn frame_program(fx: &str) -> String {
    format!(
        "nf = nffunction((float[4]) nf_frame4|nf_frame4d(float[4]), \"nf.h\", \"\");\n\
         twin = \\(a, b, c, d).(d, 2.0 * c, 3.0 * b, 4.0 * a);\n\
         clk = (+(1) ~ _) % 4 == 0;\n\
         process = (clk, (_ <: _, @(1), @(2), @(3))) : ondemand({fx});\n"
    )
}

static FRAME_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn nf_frame4(input: *const f32, output: *mut f32) {
    FRAME_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: four-element input and output arrays.
    unsafe {
        *output = *input.add(3);
        *output.add(1) = 2.0 * *input.add(2);
        *output.add(2) = 3.0 * *input.add(1);
        *output.add(3) = 4.0 * *input;
    }
}

#[test]
fn a_call_inside_ondemand_runs_once_per_frame_like_its_pure_faust_twin() {
    let native = compile(
        &frame_program("nf"),
        &[],
        &[("nf_frame4", address(nf_frame4))],
    );
    let twin = compile(&frame_program("twin"), &[], &[]);
    let input = vec![signal(256, 5)];

    let mut reference = twin.create_instance().expect("twin");
    reference.init(44_100);
    let expected = render(&mut reference, &input, 4);

    let mut instance = native.create_instance().expect("instance");
    instance.init(44_100);
    let before = FRAME_CALLS.load(Ordering::Relaxed);
    let first = render(&mut instance, &input, 4);
    assert_eq!(
        FRAME_CALLS.load(Ordering::Relaxed) - before,
        256 / 4,
        "one call per frame"
    );
    for (k, (got, want)) in first.iter().zip(&expected).enumerate() {
        let got: Vec<u32> = got.iter().map(|x| x.to_bits()).collect();
        let want: Vec<u32> = want.iter().map(|x| x.to_bits()).collect();
        assert_eq!(got, want, "output {k}");
    }
    assert!(
        first.iter().flatten().any(|&x| x != 0.0),
        "the frames are not silent"
    );

    // `init` runs `instanceClear`, which clears the result array and the
    // held outputs: the first frames repeat.
    instance.init(44_100);
    let again = render(&mut instance, &input, 4);
    assert_eq!(again, first, "a second init starts over");
}

// ── Constant arguments: one call per `init` ──────────────────────────────────

const CONSTANT: &str =
    "process = nffunction((float[3]) nf_const3|nf_const3d(float[2]), \"nf.h\", \"\")(3.0, 4.0);\n";

static CONST_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn nf_const3(input: *const f32, output: *mut f32) {
    CONST_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: as `nf_sumdiff`.
    unsafe {
        let (a, b) = (*input, *input.add(1));
        *output = a + b;
        *output.add(1) = a - b;
        *output.add(2) = a * b;
    }
}

#[test]
fn a_constant_call_runs_in_instance_constants_only() {
    let factory = compile(CONSTANT, &[], &[("nf_const3", address(nf_const3))]);
    assert_eq!((factory.num_inputs(), factory.num_outputs()), (0, 3));
    let mut instance = factory.create_instance().expect("instance");
    let before = CONST_CALLS.load(Ordering::Relaxed);
    instance.init(44_100);
    assert_eq!(
        CONST_CALLS.load(Ordering::Relaxed) - before,
        1,
        "init calls it"
    );
    let out = render(&mut instance, &[], 3);
    assert_eq!(
        CONST_CALLS.load(Ordering::Relaxed) - before,
        1,
        "compute does not"
    );
    assert!(out[0].iter().all(|&x| x == 7.0), "{:?}", out[0]);
    assert!(out[1].iter().all(|&x| x == -1.0), "{:?}", out[1]);
    assert!(out[2].iter().all(|&x| x == 12.0), "{:?}", out[2]);
    // A second `init` runs `instanceConstants` again; `instanceClear`, which
    // follows it, must not clear the constant results.
    instance.init(48_000);
    assert_eq!(CONST_CALLS.load(Ordering::Relaxed) - before, 2);
    let out = render(&mut instance, &[], 3);
    assert!(out[0].iter().all(|&x| x == 7.0), "{:?}", out[0]);
}

// ── -mem0 ────────────────────────────────────────────────────────────────────

static MEM0_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn nf_frame4_mem0(input: *const f32, output: *mut f32) {
    MEM0_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: as `nf_frame4`.
    unsafe {
        *output = *input.add(3);
        *output.add(1) = 2.0 * *input.add(2);
        *output.add(2) = 3.0 * *input.add(1);
        *output.add(3) = 4.0 * *input;
    }
}

unsafe extern "C" fn plain_begin(_context: *mut c_void, _count: usize) {}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn plain_info(
    _context: *mut c_void,
    _name: *const std::ffi::c_char,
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
    // SAFETY: a non-zero size; the test frees it in `plain_destroy`.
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
    let program = frame_program("nf");
    let plain = compile(&program, &[], &[("nf_frame4", address(nf_frame4_mem0))]);
    let managed = compile(
        &program,
        &["-mem0"],
        &[("nf_frame4", address(nf_frame4_mem0))],
    );
    assert!(managed.is_mem0());
    managed
        .set_memory_manager(&FaustMemoryManager {
            abi_version: FAUST_MEMORY_MANAGER_ABI_VERSION,
            struct_size: std::mem::size_of::<FaustMemoryManager>(),
            context: std::ptr::null_mut(),
            begin: Some(plain_begin),
            info: Some(plain_info),
            end: Some(plain_end),
            allocate: Some(plain_allocate),
            destroy: Some(plain_destroy),
        })
        .expect("bind");
    let input = vec![signal(128, 6)];
    let mut a = plain.create_instance().expect("plain");
    a.init(44_100);
    let mut b = managed.create_instance().expect("managed");
    b.init(44_100);
    let before = MEM0_CALLS.load(Ordering::Relaxed);
    let want = render(&mut a, &input, 4);
    let got = render(&mut b, &input, 4);
    assert_eq!(MEM0_CALLS.load(Ordering::Relaxed) - before, 2 * 128 / 4);
    assert_eq!(got, want, "-mem0 must not change the output");
}

// ── A process symbol (C++ `registerForeignFunction`) ─────────────────────────

/// Found by name among the process's symbols, as `registerCForeignFunction`
/// binds it.
///
/// macOS only: there a test executable's exported symbols are visible to
/// the JIT's process lookup. On Linux an executable's symbols are not in its
/// dynamic symbol table unless it is linked with `-rdynamic`, so the same
/// test cannot find them; the process lookup itself is covered on every
/// system by `capi.rs` (`fdimf`, a C library symbol).
///
/// # Safety
/// `input` must point to two values and `output` to three.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn faust_rs_test_nf_sumdiff(input: *const f32, output: *mut f32) {
    // SAFETY: as `nf_sumdiff`.
    unsafe {
        let (a, b) = (*input, *input.add(1));
        *output = a + b;
        *output.add(1) = a - b;
        *output.add(2) = a * b;
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_process_symbol_is_found_by_name() {
    // Referenced, or the linker strips the unused function from the test
    // executable and the JIT has nothing to find.
    std::hint::black_box(faust_rs_test_nf_sumdiff as *const () as usize);
    let source = "process = nffunction((float[3]) faust_rs_test_nf_sumdiff|faust_rs_test_nf_sumdiffd(float[2]), \"nf.h\", \"\");\n".to_owned();
    let fir = on_big_stack(move || {
        Compiler::new()
            .compile_source_to_fir_with_lane("nf.dsp", &source, SignalFirLane::TransformFastLane)
            .expect("front end")
    });
    let unbound = LlvmDspFactory::from_fir(&fir.store, fir.module, &LlvmCompileOptions::default());
    assert!(unbound.is_err(), "not registered: refused");
    let options = LlvmCompileOptions {
        process_functions: vec!["faust_rs_test_nf_sumdiff".to_owned()],
        ..LlvmCompileOptions::default()
    };
    let factory = LlvmDspFactory::from_fir(&fir.store, fir.module, &options).expect("compiles");
    let mut instance = factory.create_instance().expect("instance");
    instance.init(44_100);
    let (a, b) = (signal(16, 7), signal(16, 8));
    let out = render(&mut instance, &[a.clone(), b.clone()], 3);
    for i in 0..16 {
        assert_eq!(out[0][i].to_bits(), (a[i] + b[i]).to_bits(), "sum {i}");
        assert_eq!(out[2][i].to_bits(), (a[i] * b[i]).to_bits(), "product {i}");
    }
}

// ── Pointer signatures (phase J2) ────────────────────────────────────────────

static SIGNED_CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn nf_signed(input: *const f32, output: *mut f32) {
    SIGNED_CALLS.fetch_add(1, Ordering::Relaxed);
    // SAFETY: as `nf_sumdiff`.
    unsafe {
        let (a, b) = (*input, *input.add(1));
        *output = a + b;
        *output.add(1) = a - b;
        *output.add(2) = a * b;
    }
}

#[test]
fn a_pointer_signature_of_the_right_shape_runs_like_an_unsigned_one() {
    let source =
        "process = nffunction((float[3]) nf_signed|nf_signedd(float[2]), \"nf.h\", \"\");\n";
    let factory = try_compile(
        source,
        &[],
        &[(
            "nf_signed",
            address(nf_signed),
            Some("void(const float*, float*)"),
        )],
    )
    .expect("compiles");
    let mut instance = factory.create_instance().expect("instance");
    instance.init(44_100);
    let (a, b) = (signal(32, 1), signal(32, 2));
    let before = SIGNED_CALLS.load(Ordering::Relaxed);
    let out = render(&mut instance, &[a.clone(), b.clone()], 3);
    assert_eq!(SIGNED_CALLS.load(Ordering::Relaxed) - before, 32);
    for i in 0..32 {
        assert_eq!(out[0][i].to_bits(), (a[i] + b[i]).to_bits(), "sum {i}");
        assert_eq!(out[2][i].to_bits(), (a[i] * b[i]).to_bits(), "product {i}");
    }
}

#[test]
fn a_pointer_signature_of_another_shape_fails_factory_creation() {
    for (name, signature, lists, registered, call) in [
        (
            "nf_bad_int",
            "void(const float*, float*)",
            "int",
            "void nf_bad_int(const float*, float*)",
            "void nf_bad_int(const int*, int*)",
        ),
        (
            "nf_bad_double",
            "void(const double*, double*)",
            "float",
            "void nf_bad_double(const double*, double*)",
            "void nf_bad_double(const float*, float*)",
        ),
        (
            "nf_bad_arity",
            "void(const float*)",
            "float",
            "void nf_bad_arity(const float*)",
            "void nf_bad_arity(const float*, float*)",
        ),
        (
            "nf_bad_ret",
            "float(const float*, float*)",
            "float",
            "float nf_bad_ret(const float*, float*)",
            "void nf_bad_ret(const float*, float*)",
        ),
        (
            "nf_bad_scalar",
            "float(float, float)",
            "float",
            "float nf_bad_scalar(float, float)",
            "void nf_bad_scalar(const float*, float*)",
        ),
    ] {
        let source = format!(
            "process = nffunction(({lists}[3]) {name}|{name}d({lists}[2]), \"nf.h\", \"\");\n"
        );
        let error = try_compile(&source, &[], &[(name, address(nf_signed), Some(signature))])
            .err()
            .unwrap_or_else(|| panic!("{name}: accepted"))
            .to_string();
        assert!(error.contains(registered), "{name}: {error}");
        assert!(error.contains(call), "{name}: {error}");
    }
}

// ── An unbound name (phase J3) ───────────────────────────────────────────────

#[test]
fn an_unbound_call_names_the_llvm_binding_entry_points() {
    let source =
        "process = nffunction((float[3]) nf_unbound|nf_unboundd(float[2]), \"nf.h\", \"\");\n";
    let Err(error) = try_compile(source, &[], &[]) else {
        panic!("an unbound call was accepted");
    };
    let error = error.to_string();
    assert!(
        error.contains("`nf_unbound` has no host function"),
        "{error}"
    );
    assert!(
        error.contains("void nf_unbound(const float*, float*)"),
        "{error}"
    );
    assert!(
        error.contains("LlvmCompileOptions::extern_functions")
            && error.contains("registerCForeignFunction"),
        "{error}"
    );
    assert!(
        !error.contains("registerCCranelift"),
        "LLVM's own entry points: {error}"
    );
}
