//! Phase L4: factories written as bitcode, IR and machine code, and read back
//! without the Faust compiler.

#![cfg(feature = "llvm")]

use llvm_ffi::{ControlKind, LlvmCompileOptions, LlvmDspFactory, LlvmError};

/// A slider, a delay line, a generated table filled by `classInit`, a math
/// call (`sin`), metadata, and a bargraph: what the manifest must carry.
const PROGRAM: &str = r#"
declare name "serial";
declare author "faust-rs";
ramp = +(1) ~ _ : -(1);
table = rdtable(64, float(ramp) * 0.1 : sin, int(abs(_ * 10.0)) % 64);
gain = hslider("gain [unit:dB]", 0.5, 0, 1, 0.01);
process = _ <: @(300) * gain, table :> _ : hbargraph("level", -1, 1);
"#;

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .expect("thread")
        .join()
        .expect("worker")
}

fn render(factory: &LlvmDspFactory) -> Vec<f32> {
    let mut dsp = factory.create_instance().expect("instance");
    dsp.init(48_000);
    let input: Vec<f32> = (0..2048)
        .map(|i| ((i * 13) % 37) as f32 / 37.0 - 0.5)
        .collect();
    let mut output = vec![0.0_f32; 2048];
    dsp.compute(2048, &[&input], &mut [&mut output])
        .expect("compute");
    output
}

fn compiled(argv: &'static [&'static str]) -> LlvmDspFactory {
    on_big_stack(move || LlvmDspFactory::from_source("serial.dsp", PROGRAM, argv, 3))
        .expect("compile")
}

fn same_interface(a: &LlvmDspFactory, b: &LlvmDspFactory) {
    assert_eq!(a.num_inputs(), b.num_inputs());
    assert_eq!(a.num_outputs(), b.num_outputs());
    assert_eq!(a.is_double(), b.is_double());
    assert_eq!(a.state_size(), b.state_size());
    assert_eq!(a.controls(), b.controls());
}

#[test]
fn bitcode_ir_and_machine_code_round_trip() {
    let original = compiled(&[]);
    let reference = render(&original);
    let options = LlvmCompileOptions::default();

    let bitcode = original.write_bitcode().expect("bitcode");
    // Raw bitcode, or the wrapper Darwin targets put around it.
    assert!(
        bitcode.starts_with(b"BC\xC0\xDE") || bitcode.starts_with(&[0xDE, 0xC0, 0x17, 0x0B]),
        "bitcode magic"
    );
    let from_bitcode = LlvmDspFactory::read_bitcode(&bitcode, &options).expect("read bitcode");

    let ir = original.write_ir().expect("ir");
    assert!(
        ir.contains("faust_rs_llvm_manifest_v1"),
        "the manifest is embedded"
    );
    let from_ir = LlvmDspFactory::read_ir(&ir, &options).expect("read ir");

    let object = original.write_object().expect("object");
    let from_object = LlvmDspFactory::read_object(&object, &options).expect("read object");

    for (format, factory) in [
        ("bitcode", &from_bitcode),
        ("IR", &from_ir),
        ("machine code", &from_object),
    ] {
        same_interface(&original, factory);
        assert_eq!(render(factory), reference, "{format} must compute the same");
    }
    assert!(
        original
            .controls()
            .iter()
            .any(|control| matches!(control.kind, ControlKind::Bargraph { .. })),
        "the bargraph survives"
    );

    // A factory read from bitcode writes again; one read from machine code
    // writes machine code only.
    let again = LlvmDspFactory::read_bitcode(
        &from_bitcode.write_bitcode().expect("rewrite"),
        &LlvmCompileOptions {
            opt_level: 0,
            ..LlvmCompileOptions::default()
        },
    )
    .expect("reread");
    assert_eq!(render(&again), reference);
    assert_eq!(from_object.write_object().expect("object again"), object);
    assert!(matches!(
        from_object.write_bitcode(),
        Err(LlvmError::Unsupported(_))
    ));
}

#[test]
fn double_precision_survives_a_round_trip() {
    let original = compiled(&["-double"]);
    let read = LlvmDspFactory::read_object(
        &original.write_object().expect("object"),
        &LlvmCompileOptions::default(),
    )
    .expect("read");
    assert!(read.is_double());
    same_interface(&original, &read);
}

#[test]
fn invalid_inputs_are_refused() {
    let options = LlvmCompileOptions::default();
    assert!(LlvmDspFactory::read_bitcode(b"not bitcode", &options).is_err());
    assert!(LlvmDspFactory::read_ir("this is not IR", &options).is_err());
    assert!(LlvmDspFactory::read_object(b"not an object", &options).is_err());

    // A valid module of another target.
    let original = compiled(&[]);
    let ir = original.write_ir().expect("ir");
    let triple_line = ir
        .lines()
        .find(|line| line.starts_with("target triple"))
        .expect("triple line");
    let foreign = ir.replace(triple_line, "target triple = \"wasm32-unknown-unknown\"");
    let err = LlvmDspFactory::read_ir(&foreign, &options).expect_err("other target");
    assert!(matches!(err, LlvmError::Usage(_)), "{err}");

    // A valid module that this crate did not write: no manifest.
    let plain = ir
        .lines()
        .filter(|line| !line.contains("faust_rs_llvm_manifest_v1"))
        .collect::<Vec<_>>()
        .join("\n");
    let err = LlvmDspFactory::read_ir(&plain, &options).expect_err("no manifest");
    assert!(err.to_string().contains("manifest"), "{err}");
}

#[test]
fn mem0_factories_are_not_serialized() {
    let factory = compiled(&["-mem0"]);
    for result in [
        factory.write_bitcode().map(|_| ()),
        factory.write_ir().map(|_| ()),
        factory.write_object().map(|_| ()),
    ] {
        assert!(matches!(result, Err(LlvmError::Unsupported(_))));
    }
}

mod c_api {
    use std::ffi::{CStr, CString, c_char, c_void};

    use ffi_common::free_c_memory;
    use llvm_ffi::capi::CFactory;
    use llvm_ffi::capi::factory::{
        createCDSPFactoryFromString, deleteCDSPFactory, getCDSPCode, getCDSPFactoryJSON, getCName,
        getCSHAKey,
    };
    use llvm_ffi::capi::instance::{computeCDSPInstance, createCDSPInstance, initCDSPInstance};
    use llvm_ffi::capi::serial::{
        readCDSPFactoryFromBitcode, readCDSPFactoryFromBitcodeFile, readCDSPFactoryFromIR,
        readCDSPFactoryFromIRFile, readCDSPFactoryFromMachine, readCDSPFactoryFromMachineFile,
        writeCDSPFactoryToBitcode, writeCDSPFactoryToBitcodeFile, writeCDSPFactoryToIR,
        writeCDSPFactoryToIRFile, writeCDSPFactoryToMachine, writeCDSPFactoryToMachineFile,
    };

    use super::{PROGRAM, on_big_stack};

    fn take(raw: *mut c_char) -> String {
        assert!(!raw.is_null(), "a string was expected");
        // SAFETY: a C string this API allocated for `freeCMemory`.
        unsafe {
            let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
            free_c_memory(raw.cast());
            text
        }
    }

    fn create(argv: &[&str]) -> usize {
        let name = CString::new("cserial").unwrap();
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
        assert!(!factory.is_null());
        factory as usize
    }

    fn render(factory: *mut CFactory) -> Vec<f32> {
        // SAFETY: a live factory and buffers of its arity.
        unsafe {
            let dsp = createCDSPInstance(factory);
            assert!(!dsp.is_null());
            initCDSPInstance(dsp, 48_000);
            let mut input: Vec<f32> = (0..512).map(|i| (i % 23) as f32 / 23.0 - 0.5).collect();
            let mut output = vec![0.0_f32; 512];
            let mut ins = [input.as_mut_ptr().cast::<c_void>()];
            let mut outs = [output.as_mut_ptr().cast::<c_void>()];
            computeCDSPInstance(dsp, 512, ins.as_mut_ptr(), outs.as_mut_ptr());
            output
        }
    }

    /// Checks a factory read back, then releases it.
    ///
    /// # Safety
    ///
    /// Both must be live factories.
    unsafe fn same_factory(original: *mut CFactory, read: *mut CFactory, sha_of: &[u8]) {
        assert!(!read.is_null());
        // SAFETY: the caller's contract.
        unsafe {
            assert_eq!(render(read), render(original));
            assert_eq!(take(getCName(read)), take(getCName(original)));
            assert_eq!(take(getCDSPCode(read)), take(getCDSPCode(original)));
            assert_eq!(
                take(getCDSPFactoryJSON(read)),
                take(getCDSPFactoryJSON(original))
            );
            assert_eq!(
                take(getCSHAKey(read)),
                ffi_common::sha1::sha1_hex(sha_of),
                "keyed by the SHA-1 of what was read"
            );
        }
    }

    #[test]
    fn the_c_api_writes_and_reads_every_format() {
        let original = on_big_stack(|| create(&[])) as *mut CFactory;
        let dir = std::env::temp_dir().join(format!("faust-rs-llvm-serial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = |name: &str| CString::new(dir.join(name).to_str().unwrap()).unwrap();
        let empty = CString::new("").unwrap();
        let mut error = vec![0 as c_char; 4096];
        // SAFETY: live factories, valid strings and a 4096-byte error buffer.
        unsafe {
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD;

            let bitcode = CString::new(take(writeCDSPFactoryToBitcode(original))).unwrap();
            let read = readCDSPFactoryFromBitcode(
                bitcode.as_ptr(),
                empty.as_ptr(),
                error.as_mut_ptr(),
                -1,
            );
            let bytes = b64.decode(bitcode.to_bytes()).unwrap();
            same_factory(original, read, &bytes);
            // Reading the same code again: the cached factory.
            let again = readCDSPFactoryFromBitcode(
                bitcode.as_ptr(),
                std::ptr::null(),
                error.as_mut_ptr(),
                -1,
            );
            assert_eq!(again, read);
            deleteCDSPFactory(again);
            deleteCDSPFactory(read);

            let ir = CString::new(take(writeCDSPFactoryToIR(original))).unwrap();
            let read = readCDSPFactoryFromIR(ir.as_ptr(), empty.as_ptr(), error.as_mut_ptr(), 0);
            same_factory(original, read, ir.to_bytes());
            deleteCDSPFactory(read);

            let machine =
                CString::new(take(writeCDSPFactoryToMachine(original, empty.as_ptr()))).unwrap();
            let read =
                readCDSPFactoryFromMachine(machine.as_ptr(), error.as_mut_ptr(), empty.as_ptr());
            let bytes = b64.decode(machine.to_bytes()).unwrap();
            same_factory(original, read, &bytes);
            deleteCDSPFactory(read);

            // Files hold the raw bytes.
            let (bc, ll, o) = (path("f.bc"), path("f.ll"), path("f.o"));
            assert!(writeCDSPFactoryToBitcodeFile(original, bc.as_ptr()));
            assert!(writeCDSPFactoryToIRFile(original, ll.as_ptr()));
            assert!(writeCDSPFactoryToMachineFile(
                original,
                o.as_ptr(),
                empty.as_ptr()
            ));
            for (file, read) in [
                (
                    &bc,
                    readCDSPFactoryFromBitcodeFile(
                        bc.as_ptr(),
                        empty.as_ptr(),
                        error.as_mut_ptr(),
                        -1,
                    ),
                ),
                (
                    &ll,
                    readCDSPFactoryFromIRFile(ll.as_ptr(), empty.as_ptr(), error.as_mut_ptr(), -1),
                ),
                (
                    &o,
                    readCDSPFactoryFromMachineFile(o.as_ptr(), empty.as_ptr(), error.as_mut_ptr()),
                ),
            ] {
                let bytes = std::fs::read(file.to_str().unwrap()).unwrap();
                same_factory(original, read, &bytes);
                deleteCDSPFactory(read);
            }

            // Another target: refused, with a message on read.
            let foreign = CString::new("wasm32-unknown-unknown:generic").unwrap();
            assert!(writeCDSPFactoryToMachine(original, foreign.as_ptr()).is_null());
            assert!(!writeCDSPFactoryToMachineFile(
                original,
                o.as_ptr(),
                foreign.as_ptr()
            ));
            let read = readCDSPFactoryFromBitcode(
                bitcode.as_ptr(),
                foreign.as_ptr(),
                error.as_mut_ptr(),
                -1,
            );
            assert!(read.is_null());
            assert!(
                CStr::from_ptr(error.as_ptr())
                    .to_string_lossy()
                    .contains("cross-compile")
            );
            let garbage = CString::new("@@not base64@@").unwrap();
            assert!(
                readCDSPFactoryFromMachine(garbage.as_ptr(), error.as_mut_ptr(), empty.as_ptr())
                    .is_null()
            );

            // -mem0: nothing is written.
            let mem0 = on_big_stack(|| create(&["-mem0"])) as *mut CFactory;
            assert!(writeCDSPFactoryToBitcode(mem0).is_null());
            assert!(writeCDSPFactoryToMachine(mem0, empty.as_ptr()).is_null());
            assert!(!writeCDSPFactoryToIRFile(mem0, ll.as_ptr()));
            deleteCDSPFactory(mem0);
            deleteCDSPFactory(original);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
