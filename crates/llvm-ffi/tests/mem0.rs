//! Phase L3b: `-mem0`, the host-allocated storage, on both binding paths.

#![cfg(feature = "llvm")]

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Mutex;

use ffi_common::{FAUST_MEMORY_MANAGER_ABI_VERSION, FaustMemoryManager, FaustMemoryType};
use llvm_ffi::capi::factory::{
    MemoryManagerGlue, createCDSPFactoryFromString, deleteCDSPFactory, getCDSPFactoryJSON,
    setCLLVMMemoryManager, setCMemoryManager,
};
use llvm_ffi::capi::instance::{computeCDSPInstance, createCDSPInstance, initCDSPInstance};
use llvm_ffi::{LlvmDspFactory, LlvmError};

/// A delay line (an instance buffer) and a generated table filled by
/// `staticInit` (a class table), both allocated by the manager under -mem0.
const PROGRAM: &str = r#"
ramp = +(1) ~ _ : -(1);
table = rdtable(64, float(ramp) * 0.1 : sin, int(abs(_ * 10.0)) % 64);
process = _ <: @(300), table :> _;
"#;

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .expect("thread")
        .join()
        .expect("worker")
}

/// What an auditing manager saw.
#[derive(Default)]
struct Audit {
    described: Vec<(String, usize, usize)>,
    live: HashMap<usize, (usize, usize)>,
    allocations: usize,
    order: Vec<usize>,
    failures: Vec<String>,
}

unsafe extern "C" fn audit_begin(context: *mut c_void, _count: usize) {
    // SAFETY: the test's `Mutex<Audit>`.
    let audit = unsafe { &*context.cast::<Mutex<Audit>>() };
    audit.lock().unwrap().described.clear();
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn audit_info(
    context: *mut c_void,
    name: *const c_char,
    _memory_type: FaustMemoryType,
    _count: usize,
    size: usize,
    align: usize,
    _reads: u64,
    _writes: u64,
) {
    // SAFETY: as above; `name` is a C string from the library.
    unsafe {
        let audit = &*context.cast::<Mutex<Audit>>();
        let name = CStr::from_ptr(name).to_string_lossy().into_owned();
        audit.lock().unwrap().described.push((name, size, align));
    }
}

unsafe extern "C" fn audit_end(_context: *mut c_void) {}

unsafe extern "C" fn audit_allocate(
    context: *mut c_void,
    size: usize,
    align: usize,
) -> *mut c_void {
    // SAFETY: as above; a fresh aligned allocation the test frees in destroy.
    unsafe {
        let audit = &*context.cast::<Mutex<Audit>>();
        let layout = std::alloc::Layout::from_size_align(size.max(1), align.max(1)).unwrap();
        let ptr = std::alloc::alloc(layout);
        let mut audit = audit.lock().unwrap();
        audit.allocations += 1;
        audit.live.insert(ptr as usize, (size, align));
        ptr.cast()
    }
}

unsafe extern "C" fn audit_destroy(
    context: *mut c_void,
    ptr: *mut c_void,
    size: usize,
    align: usize,
) {
    // SAFETY: as above.
    unsafe {
        let audit = &*context.cast::<Mutex<Audit>>();
        let mut audit = audit.lock().unwrap();
        match audit.live.remove(&(ptr as usize)) {
            Some(recorded) if recorded == (size, align) => {}
            other => audit
                .failures
                .push(format!("destroy({ptr:?}, {size}, {align}) of {other:?}")),
        }
        audit.order.push(ptr as usize);
        let layout = std::alloc::Layout::from_size_align(size.max(1), align.max(1)).unwrap();
        std::alloc::dealloc(ptr.cast(), layout);
    }
}

fn manager(audit: &Mutex<Audit>) -> FaustMemoryManager {
    FaustMemoryManager {
        abi_version: FAUST_MEMORY_MANAGER_ABI_VERSION,
        struct_size: std::mem::size_of::<FaustMemoryManager>(),
        context: (audit as *const Mutex<Audit>).cast_mut().cast(),
        begin: Some(audit_begin),
        info: Some(audit_info),
        end: Some(audit_end),
        allocate: Some(audit_allocate),
        destroy: Some(audit_destroy),
    }
}

fn render(factory: &LlvmDspFactory) -> Vec<f32> {
    let mut dsp = factory.create_instance().expect("instance");
    dsp.init(44_100);
    let input: Vec<f32> = (0..1024)
        .map(|i| ((i * 7) % 31) as f32 / 31.0 - 0.5)
        .collect();
    let mut output = vec![0.0_f32; 1024];
    dsp.compute(1024, &[&input], &mut [&mut output])
        .expect("compute");
    output
}

#[test]
fn mem0_instances_live_in_manager_storage_and_compute_the_same() {
    let audit: &'static Mutex<Audit> = Box::leak(Box::default());
    let (plain, managed) = on_big_stack(|| {
        (
            LlvmDspFactory::from_source("mem0.dsp", PROGRAM, &[], 3).expect("plain"),
            LlvmDspFactory::from_source("mem0.dsp", PROGRAM, &["-mem0"], 3).expect("mem0"),
        )
    });
    assert!(managed.is_mem0() && !plain.is_mem0());

    // No manager yet: no instance.
    assert!(matches!(
        managed.create_instance(),
        Err(LlvmError::Usage(_))
    ));

    managed.set_memory_manager(&manager(audit)).expect("bind");
    let described = audit.lock().unwrap().described.clone();
    let names: Vec<&str> = described.iter().map(|(name, _, _)| name.as_str()).collect();
    assert!(
        names.len() >= 3,
        "dsp object, delay line and class table: {names:?}"
    );

    assert_eq!(
        render(&managed),
        render(&plain),
        "-mem0 must not change the output"
    );
    {
        let audit = audit.lock().unwrap();
        // The instance's object and buffers were given back; the class
        // table stays with the factory.
        assert!(
            !audit.live.is_empty(),
            "the class table outlives the instance"
        );
        assert!(audit.failures.is_empty(), "{:?}", audit.failures);
        for (ptr, (_, align)) in &audit.live {
            assert_eq!(ptr % align, 0, "aligned storage");
        }
    }

    // A different manager once storage exists: refused.
    let other: &'static Mutex<Audit> = Box::leak(Box::default());
    assert!(managed.set_memory_manager(&manager(other)).is_err());

    drop(managed);
    let audit = audit.lock().unwrap();
    assert!(
        audit.live.is_empty(),
        "everything given back: {:?}",
        audit.live
    );
    assert!(audit.failures.is_empty(), "{:?}", audit.failures);
    assert!(audit.allocations >= 3);
}

fn c_factory(argv: &[&str]) -> *mut llvm_ffi::capi::CFactory {
    let name = CString::new("mem0c").unwrap();
    let source = CString::new(PROGRAM).unwrap();
    let args: Vec<CString> = argv.iter().map(|a| CString::new(*a).unwrap()).collect();
    let pointers: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
    let mut error = vec![0 as c_char; 4096];
    // SAFETY: valid strings, argv and error buffer.
    let factory = unsafe {
        createCDSPFactoryFromString(
            name.as_ptr(),
            source.as_ptr(),
            pointers.len() as i32,
            pointers.as_ptr(),
            std::ptr::null(),
            error.as_mut_ptr(),
            -1,
        )
    };
    assert!(
        !factory.is_null(),
        "{}",
        // SAFETY: NUL-terminated error buffer.
        unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy()
    );
    factory
}

fn c_render(factory: *mut llvm_ffi::capi::CFactory) -> Vec<f32> {
    // SAFETY: a live factory with a bound manager, and buffers of the
    // program's arity.
    unsafe {
        let dsp = createCDSPInstance(factory);
        assert!(!dsp.is_null(), "instance");
        initCDSPInstance(dsp, 44_100);
        let mut input: Vec<f32> = (0..256).map(|i| (i % 17) as f32 / 17.0).collect();
        let mut output = vec![0.0_f32; 256];
        let mut ins = [input.as_mut_ptr().cast::<c_void>()];
        let mut outs = [output.as_mut_ptr().cast::<c_void>()];
        computeCDSPInstance(dsp, 256, ins.as_mut_ptr(), outs.as_mut_ptr());
        output
    }
}

#[test]
fn both_c_entry_points_bind_a_manager() {
    let audit: &'static Mutex<Audit> = Box::leak(Box::default());
    // Distinct argv so the two factories are distinct cache entries.
    let (v1, legacy, plain) = on_big_stack(|| {
        (
            c_factory(&["-mem0"]) as usize,
            c_factory(&["-mem0", "-single"]) as usize,
            c_factory(&[]) as usize,
        )
    });
    let (v1, legacy, plain) = (
        v1 as *mut llvm_ffi::capi::CFactory,
        legacy as *mut llvm_ffi::capi::CFactory,
        plain as *mut llvm_ffi::capi::CFactory,
    );
    // SAFETY: live factories; the manager tables outlive them.
    unsafe {
        // Unbound -mem0 factory: no instance.
        assert!(createCDSPInstance(v1).is_null());

        let table = manager(audit);
        let mut error = vec![0 as c_char; 4096];
        assert!(setCLLVMMemoryManager(v1, &table, error.as_mut_ptr()));
        assert!(!setCLLVMMemoryManager(plain, &table, error.as_mut_ptr()));
        assert!(
            CStr::from_ptr(error.as_ptr())
                .to_string_lossy()
                .contains("-mem0")
        );

        // The legacy glue: allocate(size) and destroy(ptr) only.
        unsafe extern "C" fn legacy_allocate(_m: *mut c_void, size: usize) -> *mut c_void {
            // SAFETY: a 16-aligned allocation the test frees in destroy; the
            // size is prefixed so destroy can rebuild the layout.
            unsafe {
                let layout = std::alloc::Layout::from_size_align(size + 16, 16).unwrap();
                let base = std::alloc::alloc(layout);
                base.cast::<usize>().write(size);
                base.add(16).cast()
            }
        }
        unsafe extern "C" fn legacy_destroy(_m: *mut c_void, ptr: *mut c_void) {
            // SAFETY: a pointer from `legacy_allocate`.
            unsafe {
                let base = ptr.cast::<u8>().sub(16);
                let size = base.cast::<usize>().read();
                let layout = std::alloc::Layout::from_size_align(size + 16, 16).unwrap();
                std::alloc::dealloc(base, layout);
            }
        }
        let mut glue = MemoryManagerGlue {
            manager_interface: std::ptr::null_mut(),
            allocate: Some(legacy_allocate),
            destroy: Some(legacy_destroy),
        };
        setCMemoryManager(legacy, &mut glue);

        let reference = c_render(plain);
        assert_eq!(c_render(v1), reference, "versioned ABI");
        assert_eq!(c_render(legacy), reference, "legacy glue");

        let json = CStr::from_ptr(getCDSPFactoryJSON(v1))
            .to_string_lossy()
            .into_owned();
        assert!(json.contains("memory_layout"), "{json}");
        assert!(json.contains("\"llvm\""), "{json}");

        for factory in [v1, legacy, plain] {
            deleteCDSPFactory(factory);
        }
        let audit = audit.lock().unwrap();
        assert!(audit.live.is_empty(), "{:?}", audit.live);
        assert!(audit.failures.is_empty(), "{:?}", audit.failures);
    }
}
