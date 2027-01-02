//! From Box and Signal handles to FIR, and from FIR to the text of a target
//! language: `createSourceFromBoxes`, `createSourceFromSignals`, and what the
//! factory constructors of the JIT crates share with them.
//!
//! # Source provenance (C++)
//! - `compiler/libcode.cpp` (`createFactoryAux`, `compileCodebox`, `compileCmajor`),
//! - `compiler/box_signal_api.cpp` (`createSourceFromBoxes`, `createSourceFromSignals`).

use std::collections::HashSet;
use std::ffi::c_void;

use codegen::backends::asc::{AscOptions, generate_asc_module};
use codegen::backends::c::{COptions, generate_c_module};
use codegen::backends::cmajor::{CmajorOptions, CmajorRealType, generate_cmajor_module};
use codegen::backends::codebox::{CodeboxOptions, generate_codebox_module};
use codegen::backends::cpp::{CppOptions, generate_cpp_module};
use codegen::backends::interp::{InterpOptions, generate_interp_module, write_fbc};
use codegen::backends::julia::{JuliaOptions, JuliaRealType, generate_julia_module};
use codegen::backends::mojo::{MojoOptions, MojoRealType, generate_mojo_module};
use codegen::backends::rust::{RustOptions, RustRealType, generate_rust_module};
use codegen::backends::wasm::{WasmOptions, generate_wasm_module};
use compiler::CompileOptionArgs;
use compiler::execution::{validate_execution_options, validate_ftz_mode};
use fir::{FirId, FirStore};
use propagate::{
    ArityCache, ClockDomainTable, PropagateOutput, PropagateUiOptions, box_arity_typed,
    make_sig_input_list, propagate_typed_with_ui, try_build_flat_box,
};
use signals::{SigMatch, match_sig};
use tlib::{TreeArena, TreeId};
use transform::signal_fir::{RealType, SignalFirRequest, compile_signals_to_fir_fastlane};
use tree_ffi::{FfiTreeContext as BoxContext, with_global_context as with_ctx};
use ui::UiProgram;

use crate::adopt::program_clocks;
use crate::signal_only_root_ui;

/// FIR package exported from box/signal handles for backend FFI constructors.
///
/// This is a crate-level bridge type used by backend FFI layers (for example
/// `cranelift-ffi`) so they can reuse the exact same tree decoding and
/// signal->FIR lowering path as `box-ffi` APIs.
#[derive(Debug)]
pub struct BoxFfiFirModule {
    /// Lowered FIR arena.
    pub store: FirStore,
    /// FIR module root id in [`Self::store`].
    pub module: FirId,
    /// Number of audio inputs inferred from the source graph.
    pub num_inputs: usize,
    /// Number of audio outputs represented by the lowered signal list.
    pub num_outputs: usize,
}

/// Infers the number of DSP inputs referenced by a propagated signal list.
fn infer_num_inputs_from_signals(arena: &TreeArena, outputs: &[TreeId]) -> usize {
    let mut count = 0;
    let mut stack = outputs.to_vec();
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let SigMatch::Input(channel) = match_sig(arena, id)
            && let Ok(channel) = usize::try_from(channel)
        {
            count = count.max(channel + 1);
        }
        stack.extend(arena.children(id).unwrap_or_default());
    }
    count
}

/// Propagates a box handle; returns the box and the number of its inputs too.
pub(crate) fn propagate_box(
    ctx: &mut BoxContext,
    box_ptr: *mut c_void,
    ui: &PropagateUiOptions,
) -> Result<(TreeId, usize, PropagateOutput), String> {
    let box_id = ctx
        .decode(box_ptr)
        .ok_or_else(|| "null or unknown box pointer".to_owned())?;
    let flat = try_build_flat_box(&ctx.arena, box_id).map_err(|e| e.to_string())?;
    let mut cache = ArityCache::new();
    let arity = box_arity_typed(&ctx.arena, flat, &mut cache).map_err(|e| e.to_string())?;
    let inputs = make_sig_input_list(&mut ctx.arena, arity.inputs);
    let propagated = propagate_typed_with_ui(&mut ctx.arena, flat, &inputs, &mut cache, ui)
        .map_err(|e| e.to_string())?;
    Ok((box_id, arity.inputs, propagated))
}

/// Lowers signals to a standalone FIR module, as the compiler does for those of
/// a source file.
fn lower_signals(
    arena: &TreeArena,
    signals: &[TreeId],
    num_inputs: usize,
    ui: &UiProgram,
    clock_domains: &ClockDomainTable,
    module_name: &str,
    options: &CompileOptionArgs,
) -> Result<BoxFfiFirModule, String> {
    let options = options.signal_fir_options(module_name);
    let request = SignalFirRequest::new(arena, signals, num_inputs, signals.len(), ui, &options)
        .with_clock_domains(clock_domains);
    let lowered = compile_signals_to_fir_fastlane(&request).map_err(|e| e.to_string())?;
    let (store, module) =
        fir::inliner::sweep_scaffolding_drop_roots(&lowered.store, lowered.module);
    Ok(BoxFfiFirModule {
        store,
        module,
        num_inputs,
        num_outputs: signals.len(),
    })
}

/// Decodes a raw C array of signal handles into Rust `TreeId`s.
///
/// # Safety
/// `signals` must be null or a null-terminated array.
unsafe fn decode_signal_handle_array(
    ctx: &BoxContext,
    signals: *mut c_void,
) -> Result<Vec<TreeId>, String> {
    if signals.is_null() {
        return Err("null signals pointer".to_owned());
    }
    let mut out = Vec::new();
    let mut cur = signals.cast::<*mut c_void>();
    loop {
        // SAFETY: the array is null-terminated, and no null was read before `cur`.
        let handle = unsafe { *cur };
        if handle.is_null() {
            break;
        }
        out.push(
            ctx.decode(handle)
                .ok_or_else(|| "unknown signal handle in array".to_owned())?,
        );
        // SAFETY: `cur` is not the terminator.
        cur = unsafe { cur.add(1) };
    }
    if out.is_empty() {
        return Err("signal list is empty".to_owned());
    }
    Ok(out)
}

/// Lowers one box handle to FIR, with the options of a compilation.
///
/// This function is intended for Rust backend FFI crates and mirrors the exact
/// lowering used by `CcreateSourceFromBoxes`.
///
/// # Safety
/// `box_ptr` must be null or a handle created by this `box-ffi` context API.
pub unsafe fn export_fir_from_box_handle(
    module_name: &str,
    box_ptr: *mut c_void,
    options: &CompileOptionArgs,
) -> Result<BoxFfiFirModule, String> {
    with_ctx(|ctx| {
        let (_, num_inputs, propagated) =
            propagate_box(ctx, box_ptr, &PropagateUiOptions::new(module_name))?;
        lower_signals(
            &ctx.arena,
            &propagated.signals,
            num_inputs,
            &propagated.ui,
            &propagated.clock_domains,
            module_name,
            options,
        )
    })
}

/// Lowers one null-terminated signal handle array to FIR, with the options of a
/// compilation.
///
/// # Safety
/// - `signals` must be null or a null-terminated `*mut c_void` array.
/// - Each non-null entry must be a signal handle created by this `box-ffi`
///   context API.
pub unsafe fn export_fir_from_signal_array_handle(
    module_name: &str,
    signals: *mut c_void,
    options: &CompileOptionArgs,
) -> Result<BoxFfiFirModule, String> {
    with_ctx(|ctx| {
        // SAFETY: the caller's contract.
        let roots = unsafe { decode_signal_handle_array(ctx, signals)? };
        let (roots, clock_domains) = program_clocks(ctx, roots);
        lower_signals(
            &ctx.arena,
            &roots,
            infer_num_inputs_from_signals(&ctx.arena, &roots),
            &signal_only_root_ui(ctx, module_name),
            &clock_domains,
            module_name,
            options,
        )
    })
}

/// The languages of [`render_source`], in the order of its message.
const LANGUAGES: &[&str] = &[
    "asc", "c", "cmajor", "codebox", "cpp", "fir", "interp", "julia", "mojo", "rust", "wast",
];

/// Generates the text of `lang` for the module that `lower` gives.
fn generate_source(
    name_app: &str,
    lang: &str,
    argv: &[String],
    lower: impl FnOnce(&str, &CompileOptionArgs) -> Result<BoxFfiFirModule, String>,
) -> Result<String, String> {
    if !LANGUAGES.contains(&lang) {
        return Err(format!(
            "unsupported lang '{lang}' (expected {})",
            LANGUAGES.join(", ")
        ));
    }
    let module_name = ffi_common::parse_ffi_compile_args(argv)?
        .module_name
        .unwrap_or_else(|| name_app.to_owned());
    let mut options = CompileOptionArgs::from_argv(argv)?;
    if matches!(lang, "cmajor" | "codebox") {
        // As C++ `compileCmajor` and `compileCodebox`: these languages have no
        // block `compute`.
        options.external_control = true;
        options.one_sample = true;
    }
    validate_execution_options(
        lang,
        options.control_rate_mode(),
        options.processing_api(),
        options.compute_mode(),
    )
    .map_err(|e| e.to_string())?;
    validate_ftz_mode(lang, options.ftz_mode(), options.real_type()).map_err(|e| e.to_string())?;
    let fir = lower(&module_name, &options)?;
    render_source(&fir, lang, &module_name, options.real_type())
}

/// Writes a module in one of [`LANGUAGES`].
fn render_source(
    fir: &BoxFfiFirModule,
    lang: &str,
    module_name: &str,
    real_type: RealType,
) -> Result<String, String> {
    let (store, module) = (&fir.store, fir.module);
    let double_precision = real_type == RealType::Float64;
    let class_name = Some(module_name.to_owned());
    macro_rules! text {
        ($result:expr) => {
            $result.map_err(|e| e.to_string())
        };
    }
    match lang {
        "asc" => text!(generate_asc_module(
            store,
            module,
            &AscOptions {
                class_name,
                double_precision,
                ..AscOptions::default()
            },
        )),
        "c" => text!(generate_c_module(
            store,
            module,
            &COptions {
                class_name,
                double_precision,
                ..COptions::default()
            },
        )),
        "cmajor" => text!(generate_cmajor_module(
            store,
            module,
            &CmajorOptions {
                class_name: module_name.to_owned(),
                real_type: if double_precision {
                    CmajorRealType::Float64
                } else {
                    CmajorRealType::Float32
                },
                ..CmajorOptions::default()
            },
        )),
        "codebox" => text!(generate_codebox_module(
            store,
            module,
            &CodeboxOptions {
                double_precision,
                ..CodeboxOptions::default()
            },
        )),
        "cpp" => text!(generate_cpp_module(
            store,
            module,
            &CppOptions {
                class_name,
                double_precision,
                ..CppOptions::default()
            },
        )),
        "fir" => Ok(fir::dump_fir(store, module)),
        "interp" => {
            let options = InterpOptions {
                module_name: class_name,
                ..InterpOptions::default()
            };
            let mut text = Vec::new();
            if double_precision {
                let factory = text!(generate_interp_module::<f64>(store, module, &options))?;
                text!(write_fbc(&factory, &mut text, false))?;
            } else {
                let factory = text!(generate_interp_module::<f32>(store, module, &options))?;
                text!(write_fbc(&factory, &mut text, false))?;
            }
            text!(String::from_utf8(text))
        }
        "julia" => text!(generate_julia_module(
            store,
            module,
            &JuliaOptions {
                class_name,
                real_type: if double_precision {
                    JuliaRealType::Float64
                } else {
                    JuliaRealType::Float32
                },
                ..JuliaOptions::default()
            },
        )),
        "mojo" => text!(generate_mojo_module(
            store,
            module,
            &MojoOptions {
                class_name,
                real_type: if double_precision {
                    MojoRealType::Float64
                } else {
                    MojoRealType::Float32
                },
                ..MojoOptions::default()
            },
        )),
        "rust" => text!(generate_rust_module(
            store,
            module,
            &RustOptions {
                class_name,
                faust_float_type: if double_precision {
                    RustRealType::Float64
                } else {
                    RustRealType::Float32
                },
                ..RustOptions::default()
            },
        )),
        "wast" => {
            let wasm = text!(generate_wasm_module(
                store,
                module,
                &WasmOptions {
                    double_precision,
                    ..WasmOptions::default()
                },
            ))?;
            text!(wasmprinter::print_bytes(&wasm.wasm_binary))
        }
        _ => Err(format!("unsupported lang '{lang}'")),
    }
}

/// Generates the source of one box handle: `CcreateSourceFromBoxes`.
///
/// # Safety
/// As [`export_fir_from_box_handle`].
pub(crate) unsafe fn export_source_from_box_handle(
    name_app: &str,
    box_ptr: *mut c_void,
    lang: &str,
    argv: &[String],
) -> Result<String, String> {
    generate_source(name_app, lang, argv, |module_name, options| {
        // SAFETY: the caller's contract.
        unsafe { export_fir_from_box_handle(module_name, box_ptr, options) }
    })
}

/// Generates the source of one null-terminated signal handle array.
///
/// This is the Rust-side bridge used by `signal-ffi`'s
/// `CcreateSourceFromSignals` and mirrors `CcreateSourceFromBoxes` after Box
/// propagation.
///
/// # Safety
/// As [`export_fir_from_signal_array_handle`].
pub unsafe fn export_source_from_signal_array_handle(
    name_app: &str,
    signals: *mut c_void,
    lang: &str,
    argv: &[String],
) -> Result<String, String> {
    generate_source(name_app, lang, argv, |module_name, options| {
        // SAFETY: the caller's contract.
        unsafe { export_fir_from_signal_array_handle(module_name, signals, options) }
    })
}
