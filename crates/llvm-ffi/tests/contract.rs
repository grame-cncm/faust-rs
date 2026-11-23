//! Phase L1 contract tests: lifecycle, layout, IR policy, refusals.

#![cfg(feature = "llvm")]

use std::path::PathBuf;

use codegen::backends::cranelift::{CraneliftOptions, generate_cranelift_module};
use compiler::{Compiler, SignalFirLane};
use fir::{AccessType, FirBinOp, FirBuilder, FirId, FirStore, FirType, NamedType};
use llvm_ffi::{LlvmCompileOptions, LlvmDspFactory, LlvmError};

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .expect("thread")
        .join()
        .expect("worker")
}

/// `iState = iState * 10 + digit`.
fn append_digit(b: &mut FirBuilder<'_>, digit: i32) -> FirId {
    let state = b.load_var("iState", AccessType::Struct, FirType::Int32);
    let ten = b.int32(10);
    let shifted = b.binop(FirBinOp::Mul, state, ten, FirType::Int32);
    let digit = b.int32(digit);
    let sum = b.binop(FirBinOp::Add, shifted, digit, FirType::Int32);
    let store = b.store_var("iState", AccessType::Struct, sum);
    b.block(&[store])
}

/// A module whose lifecycle phases each append one digit to `iState`:
/// `staticInit` (C++ `classInit`) and `instanceConstants` 1,
/// `instanceResetUserInterface` 2, `instanceClear` 3.
fn lifecycle_fixture() -> (FirStore, FirId) {
    let mut store = FirStore::new();
    let mut b = FirBuilder::new(&mut store);
    let dsp = NamedType {
        name: "dsp".to_owned(),
        typ: FirType::Ptr(Box::new(FirType::Obj)),
    };
    let sample_rate = NamedType {
        name: "sample_rate".to_owned(),
        typ: FirType::Int32,
    };
    let init_type = FirType::Fun {
        args: vec![dsp.typ.clone(), FirType::Int32],
        ret: Box::new(FirType::Void),
    };
    let reset_type = FirType::Fun {
        args: vec![dsp.typ.clone()],
        ret: Box::new(FirType::Void),
    };
    let state = b.declare_var("iState", FirType::Int32, AccessType::Struct, None);
    let dsp_struct = b.block(&[state]);
    let mut functions = Vec::new();
    for (name, digit, with_rate) in [
        ("staticInit", 1, true),
        ("instanceConstants", 1, true),
        ("instanceResetUserInterface", 2, false),
        ("instanceClear", 3, false),
    ] {
        let body = append_digit(&mut b, digit);
        let (typ, args) = if with_rate {
            (init_type.clone(), vec![dsp.clone(), sample_rate.clone()])
        } else {
            (reset_type.clone(), vec![dsp.clone()])
        };
        functions.push(b.declare_fun(name, typ, &args, Some(body), false));
    }
    let buffers = FirType::Ptr(Box::new(FirType::Ptr(Box::new(FirType::FaustFloat))));
    let compute_type = FirType::Fun {
        args: vec![
            dsp.typ.clone(),
            FirType::Int32,
            buffers.clone(),
            buffers.clone(),
        ],
        ret: Box::new(FirType::Void),
    };
    let compute_args = [
        dsp.clone(),
        NamedType {
            name: "count".to_owned(),
            typ: FirType::Int32,
        },
        NamedType {
            name: "inputs".to_owned(),
            typ: buffers.clone(),
        },
        NamedType {
            name: "outputs".to_owned(),
            typ: buffers,
        },
    ];
    let empty = b.block(&[]);
    functions.push(b.declare_fun("compute", compute_type, &compute_args, Some(empty), false));
    let functions = b.block(&functions);
    let globals = b.block(&[]);
    let statics = b.block(&[]);
    let module = b.module(
        0,
        0,
        "lifecycle",
        dsp_struct,
        globals,
        functions,
        statics,
        &[],
    );
    (store, module)
}

#[test]
fn lifecycle_order_matches_the_cpp_backend_contract() {
    // porting/backend-lifecycle-contract-en.md: "init yields 1123 and direct
    // instanceInit yields 123".
    let (store, module) = lifecycle_fixture();
    let factory =
        LlvmDspFactory::from_fir(&store, module, &LlvmCompileOptions::default()).expect("compiles");

    let mut instance = factory.create_instance();
    instance.init(48_000);
    assert_eq!(
        instance.field("iState"),
        Some(1123.0),
        "init must run classInit, then instanceConstants, resetUI, clear"
    );

    let mut instance = factory.create_instance();
    instance.instance_init(48_000);
    assert_eq!(
        instance.field("iState"),
        Some(123.0),
        "instanceInit must not run classInit"
    );

    let mut instance = factory.create_instance();
    instance.instance_clear();
    assert_eq!(
        instance.field("iState"),
        Some(3.0),
        "instanceClear must run the compiled FIR body and nothing else"
    );
}

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus")
}

/// Self-contained corpus programs (no library import).
fn self_contained_corpus() -> Vec<(String, String)> {
    let dir = corpus_dir();
    let mut cases: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("corpus")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".dsp") && !name.starts_with("err_"))
        .filter_map(|name| {
            let source = std::fs::read_to_string(dir.join(&name)).ok()?;
            (!source.contains("import") && !source.contains("library(")).then_some((name, source))
        })
        .collect();
    cases.sort();
    cases
}

#[test]
fn struct_offsets_match_the_cranelift_layout() {
    // Both JITs lay the `dsp` struct out as C does; LLVM's data layout and
    // Cranelift's `StructLayoutPlan` must agree field by field.
    let checked = on_big_stack(|| {
        let mut checked = 0;
        for (name, source) in self_contained_corpus() {
            let Ok(fir) = Compiler::new().compile_source_to_fir_with_lane(
                &name,
                &source,
                SignalFirLane::TransformFastLane,
            ) else {
                continue;
            };
            let Ok(cranelift) =
                generate_cranelift_module(&fir.store, fir.module, &CraneliftOptions::default())
            else {
                continue;
            };
            let Ok(llvm) =
                LlvmDspFactory::from_fir(&fir.store, fir.module, &LlvmCompileOptions::default())
            else {
                continue;
            };
            let plan = cranelift.struct_layout();
            for field in plan.fields() {
                assert_eq!(
                    llvm.field_offset(&field.name),
                    Some(field.offset_bytes),
                    "{name}: field `{}`",
                    field.name
                );
            }
            assert!(
                llvm.state_size() as u64 >= plan.size_bytes(),
                "{name}: state smaller than the Cranelift struct"
            );
            checked += 1;
        }
        checked
    });
    assert!(checked >= 200, "only {checked} programs compared");
}

const ONE_POLE: &str = r#"
g = hslider("gain", 0.5, 0, 1, 0.01);
process = _ : + ~ (*(0.9)) : *(g) : sin : pow(_, 2.0);
"#;

fn compile_with_ir(source: &str) -> LlvmDspFactory {
    let source = source.to_owned();
    on_big_stack(move || {
        let fir = Compiler::new()
            .compile_source_to_fir_with_lane("ir.dsp", &source, SignalFirLane::TransformFastLane)
            .expect("front end");
        LlvmDspFactory::from_fir(
            &fir.store,
            fir.module,
            &LlvmCompileOptions {
                keep_ir: true,
                ..LlvmCompileOptions::default()
            },
        )
        .expect("compiles")
    })
}

#[test]
fn the_ir_carries_no_fast_math_and_calls_host_math_privately() {
    let factory = compile_with_ir(ONE_POLE);
    let ir = factory.ir().expect("kept");
    for flag in [
        " fast ",
        " reassoc ",
        " nnan ",
        " ninf ",
        " nsz ",
        " arcp ",
        " contract ",
        " afn ",
    ] {
        assert!(!ir.contains(flag), "fast-math flag `{flag}` in:\n{ir}");
    }
    // Math goes to the Cranelift host functions under private names, which
    // LLVM cannot rewrite as C library calls.
    assert!(ir.contains("@faust.host.sinf("), "{ir}");
    assert!(!ir.contains("@sinf("), "{ir}");
    // Functions are named `<name><class>`, as in the C++ LLVM backend.
    assert!(ir.contains("@computeir("), "{ir}");
}

#[test]
fn controls_are_struct_fields_the_host_can_set() {
    let factory = compile_with_ir(ONE_POLE);
    let mut instance = factory.create_instance();
    instance.init(44_100);
    assert_eq!(instance.field("fHslider0"), Some(0.5), "resetUI default");
    assert!(instance.set_field("fHslider0", 0.0));
    let input = vec![1.0_f32; 16];
    let mut output = vec![1.0_f32; 16];
    instance
        .compute(16, &[&input], &mut [&mut output])
        .expect("compute");
    assert!(output.iter().all(|&x| x == 0.0), "gain 0 must silence");
}

#[test]
fn an_unsupported_construct_is_refused_not_stubbed() {
    let source = "process = fvariable(float extvar, <stdio.h>);";
    let result = on_big_stack(move || {
        LlvmDspFactory::from_source("fvariable.dsp", source, &[], 3).map(|_| ())
    });
    assert!(
        matches!(&result, Err(LlvmError::Unsupported(message)) if message.contains("extvar")),
        "{result:?}"
    );
}

#[test]
fn instances_reject_buffers_that_do_not_fit_the_program() {
    let factory = compile_with_ir(ONE_POLE);
    let mut instance = factory.create_instance();
    instance.init(44_100);
    let short = vec![0.0_f32; 4];
    let mut output = vec![0.0_f32; 16];
    assert!(matches!(
        instance.compute(16, &[&short], &mut [&mut output]),
        Err(LlvmError::Usage(_))
    ));
    assert!(matches!(
        instance.compute(16, &[], &mut [&mut output]),
        Err(LlvmError::Usage(_))
    ));
    assert!(matches!(
        instance.compute_f64(4, &[&[0.0; 4]], &mut [&mut [0.0; 4]]),
        Err(LlvmError::Usage(_))
    ));
}

#[test]
fn instances_run_on_other_threads() {
    let factory = compile_with_ir(ONE_POLE);
    let reference = {
        let mut instance = factory.create_instance();
        instance.init(44_100);
        let input: Vec<f32> = (0..64).map(|i| i as f32 / 64.0).collect();
        let mut output = vec![0.0_f32; 64];
        instance
            .compute(64, &[&input], &mut [&mut output])
            .expect("compute");
        output
    };
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let factory = factory.clone();
            std::thread::spawn(move || {
                let mut instance = factory.create_instance();
                instance.init(44_100);
                let input: Vec<f32> = (0..64).map(|i| i as f32 / 64.0).collect();
                let mut output = vec![0.0_f32; 64];
                instance
                    .compute(64, &[&input], &mut [&mut output])
                    .expect("compute");
                output
            })
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().expect("thread"), reference);
    }
}
