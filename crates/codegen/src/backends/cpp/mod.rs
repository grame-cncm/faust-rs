//! C++ backend generation from FIR `Module` roots.
//!
//! # Source provenance (C++)
//! - `compiler/generator/instructions.hh` (`ModuleInst`)
//! - `compiler/generator/cpp/cpp_instructions.hh` (`CPPInstVisitor::visit(ModuleInst*)`)
//! - `compiler/generator/cpp/cpp_code_container.cpp` (`memoryInfo`,
//!   `memoryCreate`, `memoryDestroy`, `create`, `destroy`, `classDestroy`)
//! - `compiler/generator/fir_to_fir.hh` (`ArrayToPointer`)
//! - `compiler/generator/text_instructions.hh`
//!
//! # Current slice
//! This backend follows a module-first contract:
//! input must be a FIR module node and code generation walks FIR through
//! `match_fir` only.
//!
//! # Output contract
//! - Emits `class <name> : public <super-class>`.
//! - Emits Faust `dsp` lifecycle/API methods (`init`, `instance*`,
//!   `buildUserInterface`, `compute`, `getNumInputs/Outputs`, `metadata`).
//! - Emits `compute(int count, FAUSTFLOAT** RESTRICT, FAUSTFLOAT** RESTRICT)`
//!   with a per-sample loop and channel writes.
//!
//! # Outlined methods (`CppOptions::outline`, Rust-only)
//! With `--outline`, `fir::outline` runs on the module first: the large
//! `then`/`else` blocks of the DSP methods (typically the `ondemand` blocks of
//! the sample loop) become methods `<method>Outline<k>` of the class, called
//! where the block was, so that the C++ compiler, whose optimization time
//! grows much faster than linearly with a function's size, sees many small
//! functions instead of one huge `compute`. A local the block stores into is
//! passed as `T* RESTRICT` (`&x` at the call, `x[0]` inside), or becomes a
//! member when the policy promotes it (a local its method only declares and
//! passes to outlined methods), a local it only reads by value, a channel pointer by value without `RESTRICT`, a spill
//! array (phase 2 of the pass) as an array; struct state is reached through
//! `this` as in every method. C++ Faust has no counterpart; the option is off
//! by default, and a program under the budget is emitted unchanged (plan
//! `porting/cpp-outlining-plan-2026-11-10-en.md`).
//!
//! # Limitations
//! Unsupported FIR nodes currently fail fast with `FRS-CGEN-CPP-0003`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::backends::codegen_error::{BackendError, CodegenErrorCode as BackendErrorCode};
use crate::backends::module_view::{
    SkeletonCodes, SubModuleView, block_declares_var, block_stores_var, collect_defined_functions,
    decode_module, find_function_body, invalid_section, is_empty_block,
    is_receiver_lifecycle_method, is_sub_module_method, section_items, sub_module_views,
    unsupported_node,
};
use fir::{FirId, FirMatch, FirMathOp, FirStore, FirType, NamedType, match_fir};

use crate::backends::c_family::{self, CFamilySyntax, EmitMode};
use crate::backends::faust_api;
use crate::backends::ui_macros::{UiMacroBlock, UiMacroWidget, emit_ui_macros};
use crate::memory_layout::{
    AllocationPhase, Mem0Analysis, Mem0AnalysisOptions, MemoryLayoutFlavor, MemoryManagerMode,
    MemoryRole, MemoryScope, MemoryZone, analyze_effective_mem0,
};

pub const BACKEND_NAME: &str = "cpp";

/// C++ spellings for the shared C-family emission core.
const SYNTAX: CFamilySyntax = CFamilySyntax {
    bool_type: "bool",
    ui_type: "UI*",
    meta_type: "Meta*",
    static_table_keywords: "const static",
    bool_true: "true",
    bool_false: "false",
    null_value: "nullptr",
    ui_glue_arg: "",
    ui_glue_solo: "",
    faustfloat_cast_open: "FAUSTFLOAT(",
    faustfloat_cast_close: ")",
    switch_default_break: false,
};

/// C++ backend options for module-first emission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CppOptions {
    /// Custom memory-manager layout selected for generated state.
    ///
    /// Source provenance: Faust C++ `global::gMemoryManager` and
    /// `CPPCodeContainer`. Passing it explicitly is an `adapted` replacement
    /// for the reference compiler's process-global option.
    pub memory_manager_mode: MemoryManagerMode,
    /// Effective `FAUSTFLOAT` width used by target-layout analysis.
    pub double_precision: bool,
    /// Optional namespace wrapping generated code.
    pub namespace: Option<String>,
    /// Optional class name override for the FIR module name.
    pub class_name: Option<String>,
    /// Optional superclass override for the generated DSP class.
    ///
    /// Mirrors Faust `-scn/--super-class-name` and defaults to `dsp`.
    pub super_class_name: Option<String>,
    /// C++ spelling used for FIR `Quad` values.
    ///
    /// C++ uses target-dependent `quad` spellings; Rust backend keeps this
    /// configurable to preserve parity when exact 1:1 naming is unavailable.
    pub quad_type_name: String,
    /// C++ spelling used for FIR `FixedPoint` values.
    ///
    /// C++ fixed-point support may be backend-specific; Rust backend keeps this
    /// configurable to document/adapt non-1:1 mappings explicitly.
    pub fixed_type_name: String,
    /// Compilation options string printed in the generated-file header.
    ///
    /// Mirrors C++ Faust's `Compilation options: ...` header line. `None`
    /// falls back to a minimal `-lang cpp` line for callers (mostly tests)
    /// that do not thread the real CLI flags through.
    pub compile_options: Option<String>,
    /// Source-level DSP name reported in the generated banner and metadata
    /// callback. This is independent from [`Self::class_name`].
    pub metadata_name: Option<String>,
    /// Source basename reported by the generated metadata callback.
    pub metadata_filename: Option<String>,
    /// Non-identity compilation metadata replayed by `metadata()`.
    pub metadata_entries: Vec<(String, String)>,
    /// Emit the `-uim` user-interface macros (the `#ifdef FAUST_UIMACROS`
    /// block) after the DSP code. Source provenance: C++
    /// `global::gUIMacroSwitch`.
    ///
    /// In C++ the class is then declared `struct` with no access
    /// specifiers, so architectures reach its fields, as C++ `-uim` does.
    pub ui_macros: bool,
    /// The widgets those macros list, in interface order. The compiler
    /// pipeline fills them from the interface the module shows; ignored
    /// unless [`Self::ui_macros`].
    pub ui_macro_widgets: Vec<UiMacroWidget>,
    /// Outline the large blocks of the DSP methods into methods of their own
    /// (`fir::outline`, `--outline`), see the module documentation. C++
    /// prints a pointer parameter, so the CLI sets
    /// [`fir::outline::OutlinePolicy::pointer_params`] (the `ondemand` blocks
    /// of `compute` read and write the channel pointers) and
    /// [`fir::outline::OutlinePolicy::promote_references`] (a local only
    /// passed by address to outlined methods becomes a member). `None`, the
    /// default, keeps every method whole, as C++ Faust does.
    pub outline: Option<fir::outline::OutlinePolicy>,
}

impl Default for CppOptions {
    /// Default backend options.
    ///
    /// Uses `class_name = Some("mydsp")` to match the current workspace
    /// convention for deterministic generated type names.
    fn default() -> Self {
        Self {
            memory_manager_mode: MemoryManagerMode::None,
            double_precision: false,
            namespace: None,
            class_name: Some("mydsp".to_owned()),
            super_class_name: Some("dsp".to_owned()),
            quad_type_name: "quad".to_owned(),
            fixed_type_name: "fixed".to_owned(),
            compile_options: None,
            metadata_name: None,
            metadata_filename: None,
            metadata_entries: Vec::new(),
            ui_macros: false,
            ui_macro_widgets: Vec::new(),
            outline: None,
        }
    }
}

/// Stable backend error codes for C++ code generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodegenErrorCode {
    /// Root FIR node is not a module (`FirMatch::Module`).
    RootNotModule,
    /// Module section is not a FIR block shape.
    InvalidModuleSection,
    /// One FIR node is not yet supported by the C++ emitter slice.
    UnsupportedNode,
    /// Canonical memory analysis rejected an unsafe/unrepresentable layout.
    MemoryLayout,
}

impl CodegenErrorCode {
    /// Stable textual code used in diagnostics and tests.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RootNotModule => "FRS-CGEN-CPP-0001",
            Self::InvalidModuleSection => "FRS-CGEN-CPP-0002",
            Self::UnsupportedNode => "FRS-CGEN-CPP-0003",
            Self::MemoryLayout => "FRS-CGEN-CPP-0004",
        }
    }
}

impl BackendErrorCode for CodegenErrorCode {
    fn as_str(&self) -> &'static str {
        Self::as_str(*self)
    }
}

impl SkeletonCodes for CodegenErrorCode {
    const ROOT_NOT_MODULE: Self = Self::RootNotModule;
    const INVALID_MODULE_SECTION: Self = Self::InvalidModuleSection;
    const UNSUPPORTED_NODE: Self = Self::UnsupportedNode;
}

/// One emission failure of this backend.
///
/// Alias of the shared [`crate::backends::codegen_error::BackendError`]
/// carrier; only the code enum above is specific to this backend.
pub type CodegenError = BackendError<CodegenErrorCode>;

/// Borrowed function declaration view used while stitching the C++ class body.
///
/// The emitter only needs structural information here: name, type, arguments,
/// optional body, and whether the FIR declaration requested inline emission.
/// This avoids repeated FIR decoding while preserving access to borrowed names
/// and signature components.
struct DeclareFunView<'a> {
    name: &'a str,
    typ: &'a FirType,
    named_args: &'a [NamedType],
    /// `None` when this is a prototype-only declaration (no body).
    body: Option<FirId>,
    is_inline: bool,
    /// For an outlined method, the parameters it receives by reference
    /// ([`OutlinedRefs`]); `None` otherwise.
    by_reference: Option<&'a HashSet<String>>,
}

/// Generates C++ code from a FIR module root.
///
/// # C++ parity mapping
/// This is the Rust module-first entrypoint corresponding to C++ `ModuleInst`
/// visitor-based emission.
///
/// # Options behavior
/// - `class_name`: overrides FIR module name.
/// - `super_class_name`: overrides the generated DSP superclass.
/// - `namespace`: wraps the generated class in `namespace <name>`.
/// - input/output arity is taken from FIR module metadata.
///
/// # Errors
/// Returns [`CodegenError`] with code `FRS-CGEN-CPP-0001` when `module`
/// does not decode to `FirMatch::Module`.
pub fn generate_cpp_module(
    store: &FirStore,
    module: FirId,
    options: &CppOptions,
) -> Result<String, CodegenError> {
    fir::on_compile_stack(|| {
        let outlined = outline_module(store, module, options)?;
        let none = OutlinedRefs::new();
        let (store, module, refs) = outlined
            .as_ref()
            .map_or((store, module, &none), |(s, m, r)| (s, *m, r));
        generate_cpp_module_step(store, module, options, refs)
    })
}

/// Runs `fir::outline` on `module` when [`CppOptions::outline`] asks for it.
/// `None` when the option is off, the root is not a module (the step reports
/// that), or no block was outlined.
fn outline_module(
    store: &FirStore,
    module: FirId,
    options: &CppOptions,
) -> Result<Option<(FirStore, FirId, OutlinedRefs)>, CodegenError> {
    let Some(policy) = options.outline else {
        return Ok(None);
    };
    if !matches!(match_fir(store, module), FirMatch::Module { .. }) {
        return Ok(None);
    }
    let (out_store, out_module, report) = fir::outline::outline_large_blocks(store, module, policy)
        .map_err(|err| {
            CodegenError::new(
                CodegenErrorCode::InvalidModuleSection,
                format!("outlining: {err}"),
            )
            .at_node(module)
        })?;
    let refs = report
        .outlined
        .into_iter()
        .map(|f| (f.name, f.by_reference.into_iter().collect()))
        .collect::<OutlinedRefs>();
    Ok((!refs.is_empty()).then_some((out_store, out_module, refs)))
}

/// A function `fir::outline` created: a defined method whose first argument
/// is the explicit receiver `dsp: Ptr(Obj)`, and which is neither a DSP
/// lifecycle method nor a generated-table sub-module method.
fn is_outlined_method(name: &str, typ: &FirType, named_args: &[NamedType]) -> bool {
    !is_receiver_lifecycle_method(name)
        && name != "staticInit"
        && !is_sub_module_method(name)
        && has_explicit_dsp_arg(typ, named_args)
}

/// The parameters each outlined method receives by reference (the address
/// of a caller's local, or such a parameter passed on), from
/// `OutlineReport::outlined`. The other `Ptr` parameters are pointers of the
/// caller passed by value (`OutlinePolicy::pointer_params`).
type OutlinedRefs = HashMap<String, HashSet<String>>;

/// The first argument is the receiver `dsp: Ptr(Obj)`.
fn has_explicit_dsp_arg(typ: &FirType, named_args: &[NamedType]) -> bool {
    matches!(named_args.first(), Some(named) if named.name == "dsp")
        && matches!(
            typ,
            FirType::Fun { args, .. }
                if matches!(args.first(), Some(FirType::Ptr(inner)) if matches!(inner.as_ref(), FirType::Obj))
        )
}

fn generate_cpp_module_step(
    store: &FirStore,
    module: FirId,
    options: &CppOptions,
    outlined: &OutlinedRefs,
) -> Result<String, CodegenError> {
    let module_id = module;
    let module = decode_module(store, module_id)?;
    let module_name = module.name.clone();
    let effective_options = options.clone();
    let metadata_name = options.metadata_name.as_deref().unwrap_or(&module_name);
    // Definitions only: a prototype of a lifecycle function does not displace
    // the stub synthesized for it (c, rust and julia already did so).
    let declared_functions: Vec<String> = collect_defined_functions(store, module.functions)?
        .into_iter()
        .map(|f| f.name)
        .collect();
    let has_sample_rate_field = block_declares_var(store, module.dsp_struct, "fSampleRate")
        || block_declares_var(store, module.globals, "fSampleRate");
    let class_name = options
        .class_name
        .as_deref()
        .unwrap_or(module.name.as_str());
    let super_class_name = options.super_class_name.as_deref().unwrap_or("dsp");
    let mem0 = if options.memory_manager_mode.is_mem0() {
        Some(
            analyze_effective_mem0(
                store,
                module_id,
                &Mem0AnalysisOptions::native(MemoryLayoutFlavor::Cpp, options.double_precision),
            )
            .map_err(|error| {
                CodegenError::new(
                    CodegenErrorCode::MemoryLayout,
                    format!("cannot analyze -mem0 layout: {error}"),
                )
            })?,
        )
    } else {
        None
    };

    let mut out = String::new();
    emit_cpp_header(
        &mut out,
        class_name,
        metadata_name,
        &options.metadata_entries,
        options.compile_options.as_deref(),
        &crate::backends::c_family::ForeignDependencies::of(store, module_id),
    );
    // `-ftz 2` reads the exponent bits of real values (issue #1407): the
    // helpers follow the integer-wrap ones, as in C++ `produceClass`.
    if crate::backends::c_family::module_uses_bitcast(store, module_id) {
        crate::backends::c_family::emit_float_bits_helpers(&mut out, false);
    }
    // The real max and min (maximumNumber/minimumNumber), after the bit
    // helpers as in upstream `CPPCodeContainer::produceClass` (Faust 2.95).
    if crate::backends::c_minmax::module_uses_real_min_max(store, module_id) {
        crate::backends::c_minmax::emit_min_max_helpers(&mut out, true);
    }
    if let Some(namespace) = options.namespace.as_deref() {
        let _ = writeln!(out, "namespace {namespace} {{");
        let _ = writeln!(out);
    }

    if mem0.is_some() {
        emit_mem0_detail_namespace(&mut out);
    }

    // Emit compile-time constant waveform tables at file scope.
    emit_static_tables(store, &mut out, &effective_options, module.static_decls)?;
    let _ = writeln!(out);

    // Generated-table sub-containers come before the DSP class that fills
    // them, deepest-first so a nested generator's class precedes its user.
    emit_sub_modules(
        store,
        &mut out,
        &effective_options,
        &module_name,
        module.sub_modules,
    )?;

    // `-uim`: a `struct` without access specifiers, so the macros' field
    // names are reachable from the architecture (C++ `CPPCodeContainer`).
    let keyword = class_keyword(options);
    let access = |out: &mut String, specifier: &str| {
        if !options.ui_macros {
            let _ = writeln!(out, "{specifier}:");
        }
    };
    let _ = writeln!(out, "{keyword} {class_name} : public {super_class_name} {{");
    access(&mut out, "private");
    if mem0.is_some() {
        let _ = writeln!(out, "    dsp_memory_manager* fOwnerManager;");
    }
    if !has_sample_rate_field {
        let _ = writeln!(out, "    int fSampleRate;");
    }
    emit_section(
        store,
        &mut out,
        &effective_options,
        &module_name,
        "dsp_struct",
        module.dsp_struct,
        true,
    )?;
    emit_section(
        store,
        &mut out,
        &effective_options,
        &module_name,
        "globals",
        module.globals,
        true,
    )?;
    access(&mut out, "public");
    if mem0.is_some() {
        let _ = writeln!(out, "    static dsp_memory_manager* fManager;");
        access(&mut out, "private");
        let _ = writeln!(out, "    static dsp_memory_manager* fClassManager;");
        let _ = writeln!(out, "    static int fClassSampleRate;");
        let _ = writeln!(out, "    static size_t fLiveInstances;");
        access(&mut out, "public");
    }
    let struct_inits = c_family::collect_struct_initializers(
        store,
        module.dsp_struct,
        module.globals,
        |section| invalid_section("struct", section, store),
    )?;
    let table_inits = c_family::collect_table_initializers(
        store,
        module.dsp_struct,
        module.globals,
        |section| invalid_section("struct", section, store),
    )?;
    emit_dsp_contract_methods(
        store,
        &mut out,
        DspContractEmitInput {
            options: &effective_options,
            num_inputs: module.num_inputs,
            num_outputs: module.num_outputs,
            class_name,
            module_name: &module_name,
            declared_functions: &declared_functions,
            struct_inits: &struct_inits,
            table_inits: &table_inits,
            static_init_body: find_function_body(store, module.functions, "staticInit"),
            mem0: mem0.as_ref(),
            indent: 1,
        },
    )?;
    emit_section(
        store,
        &mut out,
        &effective_options,
        &module_name,
        "functions",
        module.functions,
        true,
    )?;
    emit_outlined_methods(
        store,
        &mut out,
        &effective_options,
        module_name.as_str(),
        module.functions,
        outlined,
    )?;
    let _ = writeln!(out, "}};");

    if mem0.is_some() {
        let _ = writeln!(out);
        let _ = writeln!(out, "dsp_memory_manager* {class_name}::fManager = nullptr;");
        let _ = writeln!(
            out,
            "dsp_memory_manager* {class_name}::fClassManager = nullptr;"
        );
        let _ = writeln!(out, "int {class_name}::fClassSampleRate = 0;");
        let _ = writeln!(out, "size_t {class_name}::fLiveInstances = 0;");
    }

    if options.ui_macros {
        emit_ui_macros(
            &mut out,
            &UiMacroBlock {
                file_name: options.metadata_filename.as_deref(),
                class_name,
                compile_options: options.compile_options.as_deref().unwrap_or("-lang cpp"),
                num_inputs: module.num_inputs,
                num_outputs: module.num_outputs,
                double_precision: options.double_precision,
                widgets: &options.ui_macro_widgets,
            },
        );
    }

    if let Some(namespace) = options.namespace.as_deref() {
        let _ = writeln!(out);
        let _ = writeln!(out, "}} // namespace {namespace}");
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "#endif");
    Ok(out)
}

/// `struct` under `-uim`, whose macros name the fields from outside the
/// class, `class` otherwise (C++ `CPPCodeContainer::produceClass` and
/// `produceInternal`).
fn class_keyword(options: &CppOptions) -> &'static str {
    if options.ui_macros { "struct" } else { "class" }
}

/// Inputs for [`emit_dsp_contract_methods`], grouped like the C backend's
/// `CApiEmitInput` to keep the emission signature flat.
struct DspContractEmitInput<'a> {
    options: &'a CppOptions,
    num_inputs: usize,
    num_outputs: usize,
    class_name: &'a str,
    module_name: &'a str,
    declared_functions: &'a [String],
    /// Scalar state initializers replayed by the synthesized
    /// `instanceResetUserInterface` fallback (DRIFT 6 closure, C-family plan
    /// §2.6 — `c` and `julia` already replayed these; `cpp` left the fallback
    /// body empty, so UI-bound state stayed zeroed instead of taking its
    /// declared init value).
    struct_inits: &'a [c_family::StructInit],
    /// Table initializers replayed by the same fallback.
    table_inits: &'a [c_family::TableInit],
    /// Body of the FIR `staticInit` function, when the module declares one.
    /// Rendered as the `classInit` body.
    static_init_body: Option<FirId>,
    /// Canonical snapshot retained by the emitter; every manager-facing method
    /// below is generated from these exact zones.
    mem0: Option<&'a Mem0Analysis>,
    indent: usize,
}

/// Emits the standard Faust `dsp` API surface expected from generated C++.
///
/// Methods are synthesized even when the FIR module omitted some sections so
/// that the generated class still satisfies the stable backend ABI. When a
/// section is absent, the emitted method falls back to the same neutral/default
/// behavior as the C++ backend.
fn emit_dsp_contract_methods(
    store: &FirStore,
    out: &mut String,
    spec: DspContractEmitInput<'_>,
) -> Result<(), CodegenError> {
    let DspContractEmitInput {
        options,
        num_inputs,
        num_outputs,
        class_name,
        module_name,
        declared_functions,
        struct_inits,
        table_inits,
        static_init_body,
        mem0,
        indent,
    } = spec;
    let tab = "    ".repeat(indent);
    let has_build_ui = declared_functions
        .iter()
        .any(|name| name == "buildUserInterface");
    let has_metadata = declared_functions.iter().any(|name| name == "metadata");
    let has_instance_constants = declared_functions
        .iter()
        .any(|name| name == "instanceConstants");
    let has_instance_reset_ui = declared_functions
        .iter()
        .any(|name| name == "instanceResetUserInterface");
    let has_instance_clear = declared_functions
        .iter()
        .any(|name| name == "instanceClear");
    let has_compute = declared_functions.iter().any(|name| name == "compute");

    if let Some(analysis) = mem0 {
        emit_mem0_constructors(out, class_name, analysis, indent);
    } else {
        let _ = writeln!(out, "{tab}{class_name}() {{");
        let _ = writeln!(out, "{tab}}}");
        let _ = writeln!(out);
        let _ = writeln!(out, "{tab}{class_name}(const {class_name}&) = default;");
        let _ = writeln!(out);
        let _ = writeln!(out, "{tab}virtual ~{class_name}() = default;");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "{tab}{class_name}& operator=(const {class_name}&) = default;"
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "{tab}virtual int getNumInputs() {{");
    let _ = writeln!(out, "{tab}    return {};", num_inputs);
    let _ = writeln!(out, "{tab}}}");
    let _ = writeln!(out, "{tab}virtual int getNumOutputs() {{");
    let _ = writeln!(out, "{tab}    return {};", num_outputs);
    let _ = writeln!(out, "{tab}}}");
    // `classInit` is the backend rendering of the FIR `staticInit` body: the
    // fills of file-scope generated tables, shared by every instance. Without
    // a `staticInit` there is nothing to initialize and the method stays empty.
    if let Some(mem0) = mem0 {
        let _ = writeln!(out, "{tab}static bool classInitChecked(int sample_rate) {{");
        let _ = writeln!(out, "{tab}    if (fManager == nullptr) return false;");
        let _ = writeln!(out, "{tab}    if (fClassManager != nullptr) {{");
        let _ = writeln!(
            out,
            "{tab}        return fClassManager == fManager && fClassSampleRate == sample_rate;"
        );
        let _ = writeln!(out, "{tab}    }}");
        let _ = writeln!(out, "{tab}    fClassManager = fManager;");
        emit_mem0_class_allocations(out, mem0, indent + 1);
        let _ = writeln!(out, "{tab}    try {{");
        if let Some(static_init_body) = static_init_body {
            emit_block(
                store,
                out,
                options,
                module_name,
                static_init_body,
                indent + 2,
            )?;
            for (var, sub) in c_family::allocated_sub_containers(store, static_init_body) {
                let _ = writeln!(out, "{tab}        delete{sub}({var});");
            }
        } else {
            let _ = writeln!(out, "{tab}        (void)sample_rate;");
        }
        let _ = writeln!(out, "{tab}    }} catch (...) {{");
        let _ = writeln!(out, "{tab}        classDestroyTables();");
        let _ = writeln!(out, "{tab}        fClassManager = nullptr;");
        let _ = writeln!(out, "{tab}        return false;");
        let _ = writeln!(out, "{tab}    }}");
        let _ = writeln!(out, "{tab}    fClassSampleRate = sample_rate;");
        let _ = writeln!(out, "{tab}    return true;");
        let _ = writeln!(out, "{tab}}}");
        let _ = writeln!(out, "{tab}static void classInit(int sample_rate) {{");
        let _ = writeln!(
            out,
            "{tab}    if (!classInitChecked(sample_rate)) std::terminate();"
        );
        let _ = writeln!(out, "{tab}}}");
        emit_mem0_class_table_destroy(out, mem0, indent);
    } else {
        let _ = writeln!(out, "{tab}static void classInit(int sample_rate) {{");
        if let Some(static_init_body) = static_init_body {
            emit_block(
                store,
                out,
                options,
                module_name,
                static_init_body,
                indent + 1,
            )?;
            for (var, sub) in c_family::allocated_sub_containers(store, static_init_body) {
                let _ = writeln!(out, "{tab}    delete{sub}({var});");
            }
        } else {
            let _ = writeln!(out, "{tab}    (void)sample_rate;");
        }
        let _ = writeln!(out, "{tab}}}");
    }
    let _ = writeln!(out, "{tab}virtual int getSampleRate() {{");
    let _ = writeln!(out, "{tab}    return fSampleRate;");
    let _ = writeln!(out, "{tab}}}");
    if !has_instance_constants {
        let _ = writeln!(
            out,
            "{tab}virtual void instanceConstants(int sample_rate) {{"
        );
        let _ = writeln!(out, "{tab}    fSampleRate = sample_rate;");
        let _ = writeln!(out, "{tab}}}");
    }
    if !has_instance_reset_ui {
        let _ = writeln!(out, "{tab}virtual void instanceResetUserInterface() {{");
        // DRIFT 6 closure (C-family plan §2.6): replay declared state
        // initializers so UI-bound fields regain their default values on
        // reset, matching the `c` backend's fallback shape (`dsp->` prefix
        // aside).
        for init in struct_inits {
            let value = emit_value(store, options, init.init)?;
            let _ = writeln!(
                out,
                "{tab}    {} = ({})({value});",
                init.name,
                emit_type(&init.typ, options)
            );
        }
        for init in table_inits {
            for (index, value_id) in init.values.iter().copied().enumerate() {
                let value = emit_value(store, options, value_id)?;
                let table_ref = emit_var_ref(&init.name, init.access);
                let _ = writeln!(
                    out,
                    "{tab}    {table_ref}[{index}] = ({})({value});",
                    emit_type(&init.elem_type, options)
                );
            }
        }
        let _ = writeln!(out, "{tab}}}");
    }
    if !has_instance_clear {
        let _ = writeln!(out, "{tab}virtual void instanceClear() {{");
        let _ = writeln!(out, "{tab}}}");
    }
    let _ = writeln!(out, "{tab}virtual void init(int sample_rate) {{");
    let _ = writeln!(out, "{tab}    classInit(sample_rate);");
    let _ = writeln!(out, "{tab}    instanceInit(sample_rate);");
    let _ = writeln!(out, "{tab}}}");
    let _ = writeln!(out, "{tab}virtual void instanceInit(int sample_rate) {{");
    let _ = writeln!(out, "{tab}    instanceConstants(sample_rate);");
    let _ = writeln!(out, "{tab}    instanceResetUserInterface();");
    let _ = writeln!(out, "{tab}    instanceClear();");
    let _ = writeln!(out, "{tab}}}");
    if let Some(analysis) = mem0 {
        emit_mem0_clone(out, class_name, analysis, indent);
    } else {
        let _ = writeln!(out, "{tab}virtual {class_name}* clone() {{");
        let _ = writeln!(out, "{tab}    return new {class_name}(*this);");
        let _ = writeln!(out, "{tab}}}");
    }
    if !has_metadata {
        let _ = writeln!(out, "{tab}virtual void metadata(Meta* m) {{");
        let _ = writeln!(out, "{tab}    (void)m;");
        emit_compilation_metadata(out, options, module_name, indent + 1);
        let _ = writeln!(out, "{tab}}}");
    }
    if !has_build_ui {
        let _ = writeln!(
            out,
            "{tab}virtual void buildUserInterface(UI* ui_interface) {{"
        );
        let _ = writeln!(
            out,
            "{tab}    ui_interface->openVerticalBox({});",
            cpp_string_literal(module_name)
        );
        let _ = writeln!(out, "{tab}    ui_interface->closeBox();");
        let _ = writeln!(out, "{tab}}}");
    }
    if !has_compute {
        let _ = writeln!(
            out,
            "{tab}virtual void compute(int count, FAUSTFLOAT** RESTRICT inputs, FAUSTFLOAT** RESTRICT outputs) {{"
        );
        let _ = writeln!(out, "{tab}    (void)count;");
        let _ = writeln!(out, "{tab}    (void)inputs;");
        let _ = writeln!(out, "{tab}    (void)outputs;");
        let _ = writeln!(out, "{tab}}}");
    }
    if let Some(analysis) = mem0 {
        emit_mem0_manager_methods(out, class_name, analysis, indent);
    }
    Ok(())
}

/// Emits the manager-aware constructors required by `ArrayToPointer`-style
/// state. Every external pointer starts null so partial creation can unwind
/// safely; copy construction is disabled because a bytewise pointer copy would
/// violate clone independence.
fn emit_mem0_constructors(
    out: &mut String,
    class_name: &str,
    analysis: &Mem0Analysis,
    indent: usize,
) {
    let tab = "    ".repeat(indent);
    let buffers = mem0_instance_buffers(analysis);
    let _ = writeln!(out, "{tab}{class_name}() : fOwnerManager(nullptr) {{");
    for zone in &buffers {
        let _ = writeln!(out, "{tab}    {} = nullptr;", zone.name);
    }
    let _ = writeln!(out, "{tab}}}");
    let _ = writeln!(
        out,
        "{tab}explicit {class_name}(dsp_memory_manager* manager)"
    );
    let _ = writeln!(out, "{tab}    : fOwnerManager(manager) {{");
    for zone in &buffers {
        let _ = writeln!(out, "{tab}    {} = nullptr;", zone.name);
    }
    let _ = writeln!(out, "{tab}}}");
    let _ = writeln!(out, "{tab}{class_name}(const {class_name}&) = delete;");
    let _ = writeln!(
        out,
        "{tab}{class_name}& operator=(const {class_name}&) = delete;"
    );
    let _ = writeln!(out, "{tab}virtual ~{class_name}() = default;");
}

/// Emits class-table allocation before semantic `staticInit`. On failure each
/// zone's field already holds its own (possibly null/misaligned) allocation
/// result, and every later zone is still `nullptr` (class-scope pointers are
/// zero-initialized), so a single shared `classDestroyTables()` sweep — see
/// [`emit_mem0_class_table_destroy`] — is enough to release everything
/// allocated so far; a failed attempt never publishes `fClassManager`.
fn emit_mem0_class_allocations(out: &mut String, analysis: &Mem0Analysis, indent: usize) {
    let tab = "    ".repeat(indent);
    let zones = mem0_class_tables(analysis);
    for zone in &zones {
        let _ = writeln!(
            out,
            "{tab}{} = static_cast<decltype({})>(faust_mem0_detail::allocate(fClassManager, {}, {}, 0));",
            zone.name, zone.name, zone.size_bytes, zone.alignment
        );
        let _ = writeln!(
            out,
            "{tab}if ({0} == nullptr || (reinterpret_cast<uintptr_t>({0}) % {1}) != 0) {{",
            zone.name, zone.alignment
        );
        let _ = writeln!(out, "{tab}    classDestroyTables();");
        let _ = writeln!(out, "{tab}    fClassManager = nullptr;");
        let _ = writeln!(out, "{tab}    return false;");
        let _ = writeln!(out, "{tab}}}");
    }
}

/// Emits `classDestroyTables()`, the shared reverse-order class-table release
/// used by both the `classInitChecked` failure paths (allocation failure and
/// the `staticInit` exception handler) and by [`emit_mem0_class_allocations`].
fn emit_mem0_class_table_destroy(out: &mut String, analysis: &Mem0Analysis, indent: usize) {
    let tab = "    ".repeat(indent);
    let zones = mem0_class_tables(analysis);
    let _ = writeln!(out, "{tab}static void classDestroyTables() {{");
    for zone in zones.iter().rev() {
        let _ = writeln!(out, "{tab}    if ({} != nullptr) {{", zone.name);
        let _ = writeln!(
            out,
            "{tab}        faust_mem0_detail::destroy(fClassManager, {}, {}, {}, 0);",
            zone.name, zone.size_bytes, zone.alignment
        );
        let _ = writeln!(out, "{tab}        {} = nullptr;", zone.name);
        let _ = writeln!(out, "{tab}    }}");
    }
    let _ = writeln!(out, "{tab}}}");
}

/// Emits deep clone from the same captured allocator. Embedded scalar fields
/// are copied by name; every external buffer receives independent storage and
/// payload bytes. Class/static tables remain shared by design.
fn emit_mem0_clone(out: &mut String, class_name: &str, analysis: &Mem0Analysis, indent: usize) {
    let tab = "    ".repeat(indent);
    let _ = writeln!(out, "{tab}virtual {class_name}* clone() {{");
    let _ = writeln!(
        out,
        "{tab}    {class_name}* copy = createChecked(fOwnerManager);"
    );
    let _ = writeln!(out, "{tab}    if (copy == nullptr) return nullptr;");
    let _ = writeln!(out, "{tab}    copy->fSampleRate = fSampleRate;");
    for zone in analysis
        .memory_layout
        .zones
        .iter()
        .filter(|zone| zone.role == MemoryRole::EmbeddedScalar && zone.name != "fSampleRate")
    {
        let _ = writeln!(out, "{tab}    copy->{0} = {0};", zone.name);
    }
    for zone in mem0_instance_buffers(analysis) {
        let _ = writeln!(
            out,
            "{tab}    std::memcpy(copy->{0}, {0}, {1});",
            zone.name, zone.size_bytes
        );
    }
    let _ = writeln!(out, "{tab}    return copy;");
    let _ = writeln!(out, "{tab}}}");
}

/// Emits `faust_mem0_detail`, the compile-time dispatch shim every `-mem0`
/// allocation/destruction call site routes through instead of calling
/// `dsp_memory_manager::allocate`/`destroy` directly.
///
/// The legacy interface documented in the upstream `architecture/faust/dsp/dsp.h`
/// only declares `allocate(size_t)` and `destroy(void*)`. The faust-rs mem0
/// extension adds alignment-aware overloads — `allocate(size_t, size_t)` and
/// `destroy(void*, size_t, size_t)` — that a host may additionally implement to
/// receive the requested alignment up front and the original size/alignment
/// pair back on release, instead of only learning about a misalignment after
/// the fact. Generated code must keep compiling against an unmodified upstream
/// header that has never heard of the extension, so it cannot call the richer
/// overloads unconditionally; the two-argument `int`/`long` tag overloads below
/// are the classic SFINAE trick that picks whichever overload set the
/// `dsp_memory_manager` static type actually declares, at compile time, with
/// zero runtime cost. The one-argument fallback is the obsolete legacy path,
/// kept only for that source compatibility.
fn emit_mem0_detail_namespace(out: &mut String) {
    let _ = writeln!(out, "namespace faust_mem0_detail {{");
    let _ = writeln!(out);
    let _ = writeln!(out, "template <typename T>");
    let _ = writeln!(
        out,
        "inline auto allocate(T* manager, size_t size, size_t alignment, int)"
    );
    let _ = writeln!(out, "    -> decltype(manager->allocate(size, alignment))");
    let _ = writeln!(out, "{{");
    let _ = writeln!(out, "    return manager->allocate(size, alignment);");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out, "template <typename T>");
    let _ = writeln!(
        out,
        "inline void* allocate(T* manager, size_t size, size_t /*alignment*/, long)"
    );
    let _ = writeln!(out, "{{");
    let _ = writeln!(
        out,
        "    // Legacy dsp_memory_manager::allocate(size_t) -- obsolete, retained only"
    );
    let _ = writeln!(
        out,
        "    // for source compatibility with the unextended upstream"
    );
    let _ = writeln!(out, "    // architecture/faust/dsp/dsp.h.");
    let _ = writeln!(out, "    return manager->allocate(size);");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "template <typename T>");
    let _ = writeln!(
        out,
        "inline auto destroy(T* manager, void* address, size_t size, size_t alignment, int)"
    );
    let _ = writeln!(
        out,
        "    -> decltype(manager->destroy(address, size, alignment))"
    );
    let _ = writeln!(out, "{{");
    let _ = writeln!(out, "    manager->destroy(address, size, alignment);");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out, "template <typename T>");
    let _ = writeln!(
        out,
        "inline void destroy(T* manager, void* address, size_t /*size*/, size_t /*alignment*/, long)"
    );
    let _ = writeln!(out, "{{");
    let _ = writeln!(
        out,
        "    // Legacy dsp_memory_manager::destroy(void*) -- obsolete, retained only for"
    );
    let _ = writeln!(
        out,
        "    // source compatibility with the unextended upstream"
    );
    let _ = writeln!(out, "    // architecture/faust/dsp/dsp.h.");
    let _ = writeln!(out, "    manager->destroy(address);");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "}} // namespace faust_mem0_detail");
    let _ = writeln!(out);
}

/// Emits the source-compatible C++ manager surface plus additive checked
/// methods. The legacy void entry points terminate on contract violations;
/// hosts that need failure recovery use the `*Checked` variants.
fn emit_mem0_manager_methods(
    out: &mut String,
    class_name: &str,
    analysis: &Mem0Analysis,
    indent: usize,
) {
    let tab = "    ".repeat(indent);
    let buffers = mem0_instance_buffers(analysis);
    let runtime_zones: Vec<_> = analysis
        .memory_layout
        .zones
        .iter()
        .filter(|zone| zone.runtime_allocated)
        .collect();

    let _ = writeln!(
        out,
        "{tab}static bool memoryInfoChecked(dsp_memory_manager* manager) {{"
    );
    let _ = writeln!(out, "{tab}    if (manager == nullptr) return false;");
    let _ = writeln!(out, "{tab}    manager->begin({});", runtime_zones.len());
    for zone in &runtime_zones {
        let size_bytes = match zone.role {
            MemoryRole::DspObject => format!("sizeof({class_name})"),
            MemoryRole::Subcontainer => format!("sizeof({})", zone.name),
            _ => zone.size_bytes.to_string(),
        };
        let _ = writeln!(
            out,
            "{tab}    manager->info({}, dsp_memory_manager::{}, {}, {size_bytes}, {}, {});",
            cpp_string_literal(&zone.name),
            zone.memory_type.legacy_name(),
            zone.element_count,
            zone.reads,
            zone.writes
        );
    }
    let _ = writeln!(out, "{tab}    manager->end();");
    let _ = writeln!(out, "{tab}    return true;");
    let _ = writeln!(out, "{tab}}}");
    let _ = writeln!(out, "{tab}static void memoryInfo() {{");
    let _ = writeln!(
        out,
        "{tab}    if (!memoryInfoChecked(fManager)) std::terminate();"
    );
    let _ = writeln!(out, "{tab}}}");

    let _ = writeln!(out, "{tab}bool memoryCreate() {{");
    let _ = writeln!(out, "{tab}    if (fOwnerManager == nullptr) return false;");
    for zone in &buffers {
        let _ = writeln!(
            out,
            "{tab}    {0} = static_cast<decltype({0})>(faust_mem0_detail::allocate(fOwnerManager, {1}, {2}, 0));",
            zone.name, zone.size_bytes, zone.alignment
        );
        let _ = writeln!(
            out,
            "{tab}    if ({0} == nullptr || (reinterpret_cast<uintptr_t>({0}) % {1}) != 0) {{",
            zone.name, zone.alignment
        );
        // The field already holds this zone's own (possibly null/misaligned)
        // allocation, and every later field is still nullptr (set by the
        // constructors), so memoryDestroy()'s null-guarded reverse sweep
        // releases exactly what's been allocated so far.
        let _ = writeln!(out, "{tab}        memoryDestroy();");
        let _ = writeln!(out, "{tab}        return false;");
        let _ = writeln!(out, "{tab}    }}");
    }
    let _ = writeln!(out, "{tab}    return true;");
    let _ = writeln!(out, "{tab}}}");

    let _ = writeln!(out, "{tab}void memoryDestroy() {{");
    for zone in buffers.iter().rev() {
        let _ = writeln!(out, "{tab}    if ({} != nullptr) {{", zone.name);
        let _ = writeln!(
            out,
            "{tab}        faust_mem0_detail::destroy(fOwnerManager, {}, {}, {}, 0);",
            zone.name, zone.size_bytes, zone.alignment
        );
        let _ = writeln!(out, "{tab}        {} = nullptr;", zone.name);
        let _ = writeln!(out, "{tab}    }}");
    }
    let _ = writeln!(out, "{tab}}}");

    let _ = writeln!(
        out,
        "{tab}static {class_name}* createChecked(dsp_memory_manager* manager) {{"
    );
    let _ = writeln!(out, "{tab}    if (manager == nullptr) return nullptr;");
    let _ = writeln!(
        out,
        "{tab}    void* storage = faust_mem0_detail::allocate(manager, sizeof({class_name}), alignof({class_name}), 0);"
    );
    let _ = writeln!(
        out,
        "{tab}    if (storage == nullptr || (reinterpret_cast<uintptr_t>(storage) % alignof({class_name})) != 0) {{"
    );
    let _ = writeln!(
        out,
        "{tab}        if (storage != nullptr) faust_mem0_detail::destroy(manager, storage, sizeof({class_name}), alignof({class_name}), 0);"
    );
    let _ = writeln!(out, "{tab}        return nullptr;");
    let _ = writeln!(out, "{tab}    }}");
    let _ = writeln!(
        out,
        "{tab}    {class_name}* dsp = new (storage) {class_name}(manager);"
    );
    let _ = writeln!(out, "{tab}    if (!dsp->memoryCreate()) {{");
    let _ = writeln!(out, "{tab}        dsp->~{class_name}();");
    let _ = writeln!(
        out,
        "{tab}        faust_mem0_detail::destroy(manager, storage, sizeof({class_name}), alignof({class_name}), 0);"
    );
    let _ = writeln!(out, "{tab}        return nullptr;");
    let _ = writeln!(out, "{tab}    }}");
    let _ = writeln!(out, "{tab}    ++fLiveInstances;");
    let _ = writeln!(out, "{tab}    return dsp;");
    let _ = writeln!(out, "{tab}}}");
    let _ = writeln!(out, "{tab}static {class_name}* create() {{");
    let _ = writeln!(out, "{tab}    return createChecked(fManager);");
    let _ = writeln!(out, "{tab}}}");

    let _ = writeln!(out, "{tab}static void destroy(dsp* instance) {{");
    let _ = writeln!(out, "{tab}    if (instance == nullptr) return;");
    let _ = writeln!(
        out,
        "{tab}    {class_name}* typed = static_cast<{class_name}*>(instance);"
    );
    let _ = writeln!(
        out,
        "{tab}    dsp_memory_manager* owner = typed->fOwnerManager;"
    );
    let _ = writeln!(out, "{tab}    typed->memoryDestroy();");
    let _ = writeln!(out, "{tab}    typed->~{class_name}();");
    let _ = writeln!(
        out,
        "{tab}    faust_mem0_detail::destroy(owner, typed, sizeof({class_name}), alignof({class_name}), 0);"
    );
    let _ = writeln!(out, "{tab}    --fLiveInstances;");
    let _ = writeln!(out, "{tab}}}");

    let _ = writeln!(out, "{tab}static bool classDestroyChecked() {{");
    let _ = writeln!(out, "{tab}    if (fLiveInstances != 0) return false;");
    let _ = writeln!(out, "{tab}    if (fClassManager == nullptr) return true;");
    let _ = writeln!(out, "{tab}    classDestroyTables();");
    let _ = writeln!(out, "{tab}    fClassManager = nullptr;");
    let _ = writeln!(out, "{tab}    fClassSampleRate = 0;");
    let _ = writeln!(out, "{tab}    return true;");
    let _ = writeln!(out, "{tab}}}");
    let _ = writeln!(out, "{tab}static void classDestroy() {{");
    let _ = writeln!(
        out,
        "{tab}    if (!classDestroyChecked()) std::terminate();"
    );
    let _ = writeln!(out, "{tab}}}");
}

fn mem0_instance_buffers(analysis: &Mem0Analysis) -> Vec<&MemoryZone> {
    analysis
        .memory_layout
        .zones
        .iter()
        .filter(|zone| {
            zone.runtime_allocated
                && zone.scope == MemoryScope::Instance
                && zone.role == MemoryRole::InstanceBuffer
                && zone.allocation_phase == AllocationPhase::InstanceCreate
        })
        .collect()
}

fn mem0_class_tables(analysis: &Mem0Analysis) -> Vec<&MemoryZone> {
    analysis
        .memory_layout
        .zones
        .iter()
        .filter(|zone| {
            zone.runtime_allocated
                && zone.scope == MemoryScope::Class
                && zone.role == MemoryRole::StaticTable
        })
        .collect()
}

/// The headers the C++ prelude always includes.
const CPP_PRELUDE_HEADERS: &[&str] = &[
    "<algorithm>",
    "<cstddef>",
    "<cmath>",
    "<cstdint>",
    "<cstring>",
    "<exception>",
    "<new>",
];

/// Emits the generated-file prologue and platform macros.
fn emit_cpp_header(
    out: &mut String,
    class_name: &str,
    module_name: &str,
    metadata_entries: &[(String, String)],
    compile_options: Option<&str>,
    dependencies: &crate::backends::c_family::ForeignDependencies,
) {
    crate::backends::literals::faust_banner(
        out,
        Some(module_name),
        metadata_entries,
        compile_options.unwrap_or("-lang cpp"),
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifndef  __{class_name}_H__");
    let _ = writeln!(out, "#define  __{class_name}_H__");
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifndef FAUSTFLOAT");
    let _ = writeln!(out, "#define FAUSTFLOAT float");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
    let _ = writeln!(out, "#include <algorithm>");
    let _ = writeln!(out, "#include <cstddef>");
    let _ = writeln!(out, "#include <cmath>");
    let _ = writeln!(out, "#include <cstdint>");
    let _ = writeln!(out, "#include <cstring>");
    let _ = writeln!(out, "#include <exception>");
    let _ = writeln!(out, "#include <new>");
    // The foreign functions' headers, where C++ `produceClass` prints them:
    // before the class, so before every use, with or without `-a`.
    dependencies.emit(out, CPP_PRELUDE_HEADERS);
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifndef FAUSTCLASS");
    let _ = writeln!(out, "#define FAUSTCLASS {class_name}");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifdef __APPLE__");
    let _ = writeln!(out, "#define exp10f __exp10f");
    let _ = writeln!(out, "#define exp10 __exp10");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
    let _ = writeln!(out, "#if defined(_WIN32)");
    let _ = writeln!(out, "#define RESTRICT __restrict");
    let _ = writeln!(out, "#else");
    let _ = writeln!(out, "#define RESTRICT __restrict__");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
    // Two's-complement wrapping integer arithmetic: signed overflow is UB in
    // C++, so add/sub/mul run on `unsigned int` (defined modulo 2^32) and
    // convert back — the semantics Faust-generated code (the noise LCG in
    // particular) has always assumed.
    //
    // As C++ `CPPCodeContainer::produceClass` (`cpp_code_container.cpp`,
    // Faust master-dev `88b5c93ae`), token for token: the `FAUST_INT_WRAP`
    // guard keeps several DSP classes in one translation unit legal, the
    // same guard name lets a faust-rs DSP sit next to a C++ Faust one, and
    // the identical bodies keep these external-linkage `inline` functions
    // one definition (ODR) across translation units mixing the two.
    let _ = writeln!(out, "#ifndef FAUST_INT_WRAP");
    let _ = writeln!(out, "#define FAUST_INT_WRAP");
    for (name, op) in [("add", '+'), ("sub", '-'), ("mul", '*')] {
        let _ = writeln!(
            out,
            "inline int faust_wrap_{name}(int a, int b) {{ return int((unsigned int)a {op} (unsigned int)b); }}"
        );
    }
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
}

/// Emits one FIR module section (`dsp_struct`, `globals`, or `functions`).
fn emit_section(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    module_name: &str,
    section_name: &str,
    section_id: FirId,
    externalize_mem0_arrays: bool,
) -> Result<(), CodegenError> {
    let items = section_items(section_name, section_id, store)?;

    for item in items {
        // Prototypes, dependencies and foreign variables are not members: the
        // headers went to the prelude (`ForeignDependencies`), and they
        // declare the variables. A member of the same name would shadow the
        // header's global (C++ `generateFVar` declares nothing either).
        if section_name == "globals"
            && matches!(
                match_fir(store, item),
                FirMatch::DeclareFun { .. }
                    | FirMatch::DeclareDependency { .. }
                    | FirMatch::DeclareVar {
                        access: fir::AccessType::Global,
                        ..
                    }
            )
        {
            continue;
        }
        // `staticInit` is rendered as the body of `classInit`, not as a method
        // of its own.
        if section_name == "functions"
            && matches!(match_fir(store, item), FirMatch::DeclareFun { ref name, .. } if name == "staticInit")
        {
            continue;
        }
        // The outlined methods follow, from `emit_outlined_methods`.
        if section_name == "functions"
            && matches!(
                match_fir(store, item),
                FirMatch::DeclareFun { ref name, ref typ, ref args, .. }
                    if is_outlined_method(name, typ, args)
            )
        {
            continue;
        }
        if options.memory_manager_mode.is_mem0()
            && !externalize_mem0_arrays
            && matches!(
                match_fir(store, item),
                FirMatch::DeclareVar {
                    typ: FirType::Array(_, _) | FirType::Vector(_, _),
                    access: fir::AccessType::Struct,
                    ..
                } | FirMatch::DeclareTable {
                    access: fir::AccessType::Struct,
                    ..
                }
            )
        {
            // Faust mode zero externalizes the main DSP arrays, while
            // generated-table helper arrays remain embedded in the temporary
            // helper object covered by its single manager allocation.
            let mut embedded_options = options.clone();
            embedded_options.memory_manager_mode = MemoryManagerMode::None;
            emit_stmt(store, out, &embedded_options, module_name, item, 1)?;
        } else {
            emit_stmt(store, out, options, module_name, item, 1)?;
        }
    }
    Ok(())
}

/// Emits the methods `fir::outline` added to `functions` (left out by
/// [`emit_section`]), in their section order: after the lifecycle methods,
/// with the reference parameters of each from the pass's report.
fn emit_outlined_methods(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    module_name: &str,
    functions: FirId,
    outlined: &OutlinedRefs,
) -> Result<(), CodegenError> {
    for item in section_items("functions", functions, store)? {
        let FirMatch::DeclareFun {
            name,
            typ,
            args,
            body,
            is_inline,
        } = match_fir(store, item)
        else {
            continue;
        };
        if !is_outlined_method(&name, &typ, &args) {
            continue;
        }
        emit_declare_fun(
            store,
            out,
            options,
            module_name,
            DeclareFunView {
                name: &name,
                typ: &typ,
                named_args: &args,
                body,
                is_inline,
                by_reference: outlined.get(&name),
            },
            1,
        )?;
    }
    Ok(())
}

/// Emits one FIR statement in default rendering mode.
fn emit_stmt(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    module_name: &str,
    stmt: FirId,
    indent: usize,
) -> Result<(), CodegenError> {
    let mut mode = EmitMode::Default;
    emit_stmt_with_mode(store, out, options, module_name, stmt, indent, &mut mode)
}

/// Renders the increment of a non-reverse `ForLoop` in C++ style
/// (`i += step`; the `c` backend spells this `i = i + step`).
fn cpp_for_loop_step(var: &str, step: &str) -> String {
    format!("{var} += {step}")
}

/// Renders the increment of a non-reverse `SimpleForLoop` in C++ style
/// (`++i`; the `c` backend spells this `i = i + 1`).
fn cpp_simple_loop_increment(var: &str) -> String {
    format!("++{var}")
}

/// Emits one FIR statement into generated C++ text.
///
/// The arms shared with the `c` backend live in
/// [`c_family::emit_stmt_common`]; only the C++-specific arms remain here:
/// `DeclareFun` (methods nest inside the class body) and `AddMetaDeclare`
/// (C++'s `Meta`/`UI` interfaces take no glue handle and omit the zone
/// argument for module-level declares). `Label` is deliberately silent in
/// this backend. The former `DeclareStructType`/`DeclareBufferIterators`/
/// `ShiftArrayVar`/`IteratorForLoop` comment stubs were removed (plan §4
/// Phase 4 single-owner decision): both backends now fail loudly on these
/// unproduced FIR nodes, per the `backends` module contract, instead of C++
/// silently emitting placeholder comments (`IteratorForLoop` even unrolled
/// its body once — wrong code that compiled).
fn emit_stmt_with_mode(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    module_name: &str,
    stmt: FirId,
    indent: usize,
    mode: &mut EmitMode,
) -> Result<(), CodegenError> {
    if options.memory_manager_mode.is_mem0() {
        let tab = "    ".repeat(indent);
        match match_fir(store, stmt) {
            FirMatch::DeclareVar {
                name,
                typ: FirType::Array(elem, _),
                access: fir::AccessType::Struct,
                ..
            }
            | FirMatch::DeclareVar {
                name,
                typ: FirType::Vector(elem, _),
                access: fir::AccessType::Struct,
                ..
            } => {
                let _ = writeln!(out, "{tab}{}* {name};", emit_type(&elem, options));
                return Ok(());
            }
            FirMatch::DeclareTable {
                name,
                access: fir::AccessType::Struct,
                elem_type,
                ..
            } => {
                let _ = writeln!(out, "{tab}{}* {name};", emit_type(&elem_type, options));
                return Ok(());
            }
            _ => {}
        }
    }
    let ctx = c_family::CFamilyStmtCtx {
        syntax: &SYNTAX,
        var_ref: emit_var_ref,
        for_loop_step: cpp_for_loop_step,
        simple_loop_increment: cpp_simple_loop_increment,
        render_named_type: &|typ, name| emit_named_type(typ, name, options),
        render_void_call: &|name, args| {
            // An outlined method (`fir::outline`) is called on `this`: the
            // explicit receiver `dsp` is dropped, and a local passed by
            // reference is passed by address.
            if let Some((receiver, rest)) = args.split_first()
                && matches!(match_fir(store, *receiver), FirMatch::LoadVar { ref name, .. } if name == "dsp")
            {
                let rendered: Vec<String> = rest
                    .iter()
                    .map(|arg| match match_fir(store, *arg) {
                        FirMatch::LoadVarAddress { name, access, .. } => {
                            Ok(format!("&{}", emit_var_ref(&name, access)))
                        }
                        _ => emit_value(store, options, *arg),
                    })
                    .collect::<Result<_, _>>()
                    .ok()?;
                return Some(format!("{name}({})", rendered.join(", ")));
            }
            // A sub-container entry point is a method: the first argument is
            // the receiver, and C++ spells the call `sig0->fill…(rest)`.
            if !is_sub_module_method(name) {
                return None;
            }
            let (receiver, rest) = args.split_first()?;
            let receiver = emit_value(store, options, *receiver).ok()?;
            let rendered: Vec<String> = rest
                .iter()
                .map(|arg| emit_value(store, options, *arg))
                .collect::<Result<_, _>>()
                .ok()?;
            Some(format!("{receiver}->{name}({})", rendered.join(", ")))
        },
        render_type: &|typ| emit_type(typ, options),
        render_value: &|value| emit_value(store, options, value),
        emit_block: &|out, block, indent, mode| {
            emit_block_with_mode(store, out, options, module_name, block, indent, mode)
        },
        emit_stmt: &|out, stmt, indent, mode| {
            emit_stmt_with_mode(store, out, options, module_name, stmt, indent, mode)
        },
    };
    if let Some(result) = c_family::emit_stmt_common(store, out, &ctx, stmt, indent, mode) {
        return result;
    }
    let tab = "    ".repeat(indent);
    match match_fir(store, stmt) {
        FirMatch::DeclareFun {
            name,
            typ,
            args,
            body,
            is_inline,
        } => emit_declare_fun(
            store,
            out,
            options,
            module_name,
            DeclareFunView {
                name: &name,
                typ: &typ,
                named_args: &args,
                body,
                is_inline,
                by_reference: None,
            },
            indent,
        ),
        FirMatch::Label(label) => {
            let _ = label;
            Ok(())
        }
        FirMatch::AddMetaDeclare { var, key, value } => {
            match mode {
                EmitMode::Ui => {
                    let zone = if var == "0" {
                        "0".to_owned()
                    } else {
                        format!("&{var}")
                    };
                    let _ = writeln!(
                        out,
                        "{tab}ui_interface->declare({zone}, {}, {});",
                        cpp_string_literal(&key),
                        cpp_string_literal(&value)
                    );
                }
                // `Meta::declare(key, value)` has no zone: a zone is a UI
                // notion.
                EmitMode::Default | EmitMode::Metadata | EmitMode::Compute => {
                    let _ = writeln!(
                        out,
                        "{tab}m->declare({}, {});",
                        cpp_string_literal(&key),
                        cpp_string_literal(&value)
                    );
                }
            }
            Ok(())
        }
        _ => Err(unsupported_node("statement", stmt, store)),
    }
}

/// Emits a FIR block in default rendering mode.
fn emit_block(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    module_name: &str,
    block: FirId,
    indent: usize,
) -> Result<(), CodegenError> {
    let mut mode = EmitMode::Default;
    emit_block_with_mode(store, out, options, module_name, block, indent, &mut mode)
}

/// Emits every statement in a FIR block under the active rendering mode.
fn emit_block_with_mode(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    module_name: &str,
    block: FirId,
    indent: usize,
    mode: &mut EmitMode,
) -> Result<(), CodegenError> {
    let FirMatch::Block(items) = match_fir(store, block) else {
        return Err(unsupported_node("expected block", block, store));
    };
    for stmt in items {
        emit_stmt_with_mode(store, out, options, module_name, stmt, indent, mode)?;
    }
    Ok(())
}

/// Emits every generated-table sub-container as a nested class.
///
/// C++ parity: `generateSigGen` / `generateStaticSigGen` produce a
/// `CodeContainer` per `SIGGEN`, which `produceInternal` emits as a class with
/// its own state, `instanceInit<Sub>` and `fill<Sub>`, plus `new`/`delete`
/// helpers. Keeping the nested form — rather than inlining the generator into
/// `classInit` — is what lets `classInit` stay `static`: the sub-container is
/// a local of that function, so it needs no instance to live in.
///
/// Sub-modules are emitted deepest-first: a generator that reads another
/// generated table calls its class, which must already be declared.
fn emit_sub_modules(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    module_name: &str,
    sub_modules: FirId,
) -> Result<(), CodegenError> {
    for sub in sub_module_views(store, sub_modules)? {
        let SubModuleView {
            name,
            dsp_struct,
            static_decls,
            globals,
            functions,
            sub_modules: nested,
            ..
        } = sub;

        emit_sub_modules(store, out, options, module_name, nested)?;
        emit_static_tables(store, out, options, static_decls)?;

        let _ = writeln!(out, "{} {name} {{", class_keyword(options));
        let _ = writeln!(out);
        if !options.ui_macros {
            let _ = writeln!(out, "  private:");
            let _ = writeln!(out);
        }
        if options.memory_manager_mode.is_mem0() {
            let _ = writeln!(out, "    dsp_memory_manager* fClassManager;");
        }
        emit_section(
            store,
            out,
            options,
            module_name,
            "dsp_struct",
            dsp_struct,
            false,
        )?;
        emit_section(store, out, options, module_name, "globals", globals, false)?;
        let _ = writeln!(out);
        if !options.ui_macros {
            let _ = writeln!(out, "  public:");
            let _ = writeln!(out);
        }
        if options.memory_manager_mode.is_mem0() {
            let _ = writeln!(
                out,
                "    explicit {name}(dsp_memory_manager* manager) : fClassManager(manager) {{}}"
            );
            let _ = writeln!(
                out,
                "    dsp_memory_manager* ownerManager() const {{ return fClassManager; }}"
            );
        }
        // Arity getters exist for reference parity; a generator is always
        // 0-input / 1-output by construction, so they are derived rather than
        // read from FIR.
        let _ = writeln!(out, "    int getNumInputs{name}() {{");
        let _ = writeln!(out, "        return 0;");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "    int getNumOutputs{name}() {{");
        let _ = writeln!(out, "        return 1;");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
        emit_section(
            store,
            out,
            options,
            module_name,
            "functions",
            functions,
            false,
        )?;
        let _ = writeln!(out, "}};");
        let _ = writeln!(out);
        if options.memory_manager_mode.is_mem0() {
            let _ = writeln!(
                out,
                "static {name}* new{name}(dsp_memory_manager* manager) {{"
            );
            let _ = writeln!(
                out,
                "    void* storage = faust_mem0_detail::allocate(manager, sizeof({name}), alignof({name}), 0);"
            );
            let _ = writeln!(
                out,
                "    if (storage == nullptr || (reinterpret_cast<uintptr_t>(storage) % alignof({name})) != 0) {{"
            );
            let _ = writeln!(
                out,
                "        if (storage != nullptr) faust_mem0_detail::destroy(manager, storage, sizeof({name}), alignof({name}), 0);"
            );
            let _ = writeln!(out, "        throw std::bad_alloc();");
            let _ = writeln!(out, "    }}");
            let _ = writeln!(out, "    return new (storage) {name}(manager);");
            let _ = writeln!(out, "}}");
            let _ = writeln!(out, "static void delete{name}({name}* dsp) {{");
            let _ = writeln!(out, "    if (dsp == nullptr) return;");
            let _ = writeln!(out, "    dsp_memory_manager* owner = dsp->ownerManager();");
            let _ = writeln!(out, "    dsp->~{name}();");
            let _ = writeln!(
                out,
                "    faust_mem0_detail::destroy(owner, dsp, sizeof({name}), alignof({name}), 0);"
            );
            let _ = writeln!(out, "}}");
        } else {
            let _ = writeln!(
                out,
                "static {name}* new{name}() {{ return ({name}*)new {name}(); }}"
            );
            let _ = writeln!(
                out,
                "static void delete{name}({name}* dsp) {{ delete dsp; }}"
            );
        }
        let _ = writeln!(out);
    }
    Ok(())
}

/// Emits one FIR function declaration or method definition into the generated class.
fn emit_declare_fun(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    module_name: &str,
    decl: DeclareFunView<'_>,
    indent: usize,
) -> Result<(), CodegenError> {
    faust_api::validate_canonical_dsp_api_signature(decl.name, decl.typ, decl.named_args)
        .map_err(|msg| CodegenError::new(CodegenErrorCode::InvalidModuleSection, msg))?;
    let tab = "    ".repeat(indent);
    let mut params_override: Option<String> = None;
    let outlined = is_outlined_method(decl.name, decl.typ, decl.named_args);
    let strip_explicit_dsp_arg =
        (is_receiver_lifecycle_method(decl.name) || is_sub_module_method(decl.name) || outlined)
            && has_explicit_dsp_arg(decl.typ, decl.named_args);
    let (ret, mut params) = match decl.typ {
        FirType::Fun {
            args: typed_args,
            ret,
        } => {
            let ret = emit_type(ret, options);
            let skip = usize::from(strip_explicit_dsp_arg);
            let render_args = &typed_args[skip..];
            let mut rendered = Vec::with_capacity(render_args.len());
            for (index, arg_type) in render_args.iter().enumerate() {
                let named_index = index + skip;
                let name = decl
                    .named_args
                    .get(named_index)
                    .map_or_else(|| format!("arg{named_index}"), |named| named.name.clone());
                // A local of the caller passed by address: distinct locals,
                // so these pointers alias neither each other nor the struct
                // state. A pointer passed by value (`input0`) gets no
                // `RESTRICT`: a host may process in place.
                if outlined
                    && let FirType::Ptr(inner) = arg_type
                    && decl.by_reference.is_some_and(|refs| refs.contains(&name))
                {
                    rendered.push(format!("{}* RESTRICT {name}", emit_type(inner, options)));
                    continue;
                }
                rendered.push(emit_named_type(arg_type, &name, options));
            }
            (ret, rendered.join(", "))
        }
        other => (emit_type(other, options), String::new()),
    };
    if decl.name == "buildUserInterface" && params.is_empty() {
        params_override = Some("UI* ui_interface".to_owned());
    } else if decl.name == "metadata" && params.is_empty() {
        params_override = Some("Meta* m".to_owned());
    } else if decl.name == "compute"
        && (params.is_empty() || faust_api::is_canonical_compute_signature(decl.typ))
    {
        params_override = Some(
            "int count, FAUSTFLOAT** RESTRICT inputs, FAUSTFLOAT** RESTRICT outputs".to_owned(),
        );
    } else if decl.name == "frame" {
        params_override =
            Some("FAUSTFLOAT* RESTRICT inputs, FAUSTFLOAT* RESTRICT outputs".to_owned());
    }
    if let Some(override_params) = params_override {
        params = override_params;
    }
    let is_dsp_api = is_receiver_lifecycle_method(decl.name);
    // The pinned reference emits `void control()` as a plain method but
    // `frame`/`compute` as virtual (cpp_code_container.cpp at 8eebea429).
    let method_prefix = if is_dsp_api && decl.name != "control" {
        "virtual "
    } else {
        ""
    };
    let inline = if decl.is_inline { "inline " } else { "" };
    // Prototype-only (no body): emit a forward declaration, except for a
    // lifecycle method, whose stub is synthesized and would be declared twice.
    let Some(body) = decl.body else {
        if is_dsp_api {
            return Ok(());
        }
        let _ = writeln!(
            out,
            "{tab}{inline}{method_prefix}{ret} {}({params});",
            decl.name
        );
        return Ok(());
    };
    let _ = writeln!(
        out,
        "{tab}{inline}{method_prefix}{ret} {}({params}) {{",
        decl.name
    );
    if decl.name == "instanceConstants" {
        if !block_stores_var(store, body, "fSampleRate") {
            let _ = writeln!(out, "{tab}    fSampleRate = sample_rate;");
        }
        emit_block(store, out, options, module_name, body, indent + 1)?;
        for (var, sub) in c_family::allocated_sub_containers(store, body) {
            let _ = writeln!(out, "{tab}    delete{sub}({var});");
        }
    } else if decl.name == "compute" {
        emit_compute_body(store, out, options, body, indent + 1)?;
    } else if decl.name == "metadata" && is_empty_block(store, body) {
        let _ = writeln!(out, "{tab}    (void)m;");
        emit_compilation_metadata(out, options, module_name, indent + 1);
    } else if decl.name == "buildUserInterface" && is_empty_block(store, body) {
        let _ = writeln!(
            out,
            "{tab}    ui_interface->openVerticalBox({});",
            cpp_string_literal(module_name)
        );
        let _ = writeln!(out, "{tab}    ui_interface->closeBox();");
    } else {
        let mut mode = match decl.name {
            "metadata" => EmitMode::Metadata,
            "buildUserInterface" => EmitMode::Ui,
            _ => EmitMode::Default,
        };
        emit_block_with_mode(
            store,
            out,
            options,
            module_name,
            body,
            indent + 1,
            &mut mode,
        )?;
    }
    let _ = writeln!(out, "{tab}}}");
    Ok(())
}

fn emit_compilation_metadata(
    out: &mut String,
    options: &CppOptions,
    module_name: &str,
    indent: usize,
) {
    let filename = options
        .metadata_filename
        .clone()
        .unwrap_or_else(|| format!("{module_name}.dsp"));
    let name = options
        .metadata_name
        .clone()
        .unwrap_or_else(|| module_name.to_owned());
    let tab = "    ".repeat(indent);
    for (key, value) in
        c_family::ordered_compilation_metadata(&options.metadata_entries, filename, name)
    {
        let _ = writeln!(
            out,
            "{tab}m->declare({}, {});",
            cpp_string_literal(&key),
            cpp_string_literal(&value)
        );
    }
}

/// Emits the FIR `compute` body as-is.
///
/// The fast-lane now emits an explicit FIR sample loop (`SimpleForLoop/ForLoop`)
/// inside `compute`, so the C++ backend must not synthesize an extra `i0` loop.
fn emit_compute_body(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    body: FirId,
    indent: usize,
) -> Result<(), CodegenError> {
    let mut mode = EmitMode::Compute;
    emit_block_with_mode(store, out, options, "", body, indent, &mut mode)
}

/// Emits one FIR value expression into a C++ expression string.
/// Renders a variable reference in C++ method context: bare `name`, because
/// struct state is reachable through the implicit `this`.
fn emit_var_ref(name: &str, _access: fir::AccessType) -> String {
    name.to_owned()
}

/// Emits one FIR value expression into a C++ expression string.
///
/// The arms shared with the `c` backend live in
/// [`c_family::emit_value_common`] — including `Bitcast` (`-ftz 2`), which
/// renders as a `faust_float_bits(v)` / `faust_double_bits(v)` call, as
/// upstream does since 2.95.1 (issue #1407). Only the C++-specific arms
/// (`Quad`/`FixedPoint`/array literals, `NewDsp`) remain here.
fn emit_value(
    store: &FirStore,
    options: &CppOptions,
    value: FirId,
) -> Result<String, CodegenError> {
    let ctx = c_family::CFamilyValueCtx {
        syntax: &SYNTAX,
        var_ref: emit_var_ref,
        fun_name: emit_cpp_fun_name,
        render_type: &|typ| emit_type(typ, options),
        recurse: &|nested| emit_value(store, options, nested),
    };
    if let Some(result) = c_family::emit_value_common(store, &ctx, value) {
        return result;
    }
    match match_fir(store, value) {
        FirMatch::Quad { value, .. } => Ok(trim_float(value)),
        FirMatch::FixedPoint { value, .. } => Ok(trim_float(value)),
        FirMatch::ValueArray { values, .. } => {
            let mut out = String::from("{");
            for (index, item) in values.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&emit_value(store, options, *item)?);
            }
            out.push('}');
            Ok(out)
        }
        FirMatch::Int32Array { values, .. } => {
            Ok(format_array(values.iter().map(ToString::to_string)))
        }
        FirMatch::Float32Array { values, .. } => Ok(format_array(
            values.iter().map(|v| format_float32(f64::from(*v))),
        )),
        FirMatch::Float64Array { values, .. }
        | FirMatch::QuadArray { values, .. }
        | FirMatch::FixedPointArray { values, .. } => {
            Ok(format_array(values.iter().map(|v| trim_float(*v))))
        }
        FirMatch::NewDsp { name, .. } => {
            if options.memory_manager_mode.is_mem0() {
                Ok(format!("new{name}(fClassManager)"))
            } else {
                Ok(format!("new{name}()"))
            }
        }
        _ => Err(unsupported_node("value", value, store)),
    }
}

/// Renders a declarator through the shared [`c_family::emit_named_type`].
fn emit_named_type(typ: &FirType, name: &str, options: &CppOptions) -> String {
    c_family::emit_named_type(
        typ,
        name,
        &SYNTAX,
        &options.quad_type_name,
        &options.fixed_type_name,
    )
}

/// Maps bare FIR math names to the appropriate C++ symbol spelling.
fn emit_cpp_fun_name(name: &str) -> String {
    if name.contains("::") {
        return name.to_owned();
    }
    match name {
        // Explicit C float symbols keep their precision even when a foreign
        // declaration supplies double operands. The FIR aliases must not
        // turn these into the overloaded double std::pow/std::rint calls.
        "powf" | "rintf" => return name.to_owned(),
        "abs" => return "std::abs".to_owned(),
        "min_i" => return "std::min<int>".to_owned(),
        "max_i" => return "std::max<int>".to_owned(),
        _ => {}
    }
    match FirMathOp::from_symbol(name) {
        Some(FirMathOp::Exp10) => "exp10".to_owned(),
        Some(op) => format!("std::{}", op.symbol()),
        None => name.to_owned(),
    }
}

/// Renders a FIR type into the current C++ backend spelling.
///
/// Shared with the `c` backend via [`c_family::emit_type`]: the C++-specific
/// leaves (`bool`/`UI*`/`Meta*`) come from [`SYNTAX`], the configurable
/// `Quad`/`FixedPoint` spellings from `options`.
fn emit_type(typ: &FirType, options: &CppOptions) -> String {
    c_family::emit_type(
        typ,
        &SYNTAX,
        &options.quad_type_name,
        &options.fixed_type_name,
    )
}

/// Formats a floating-point literal with stable C++ syntax.
///
/// Shared with the `c` backend via [`c_family::trim_float`]. Phase 2 of the
/// C-family plan fixed the `cpp` drift here: `-0.0` now normalizes to `0.0`,
/// matching `c`, `julia`, and the upstream C++ compiler.
fn trim_float(value: f64) -> String {
    c_family::trim_float(value)
}

/// Formats one single-precision literal (`{value}f`), shared via
/// [`c_family::format_float32`].
fn format_float32(value: f64) -> String {
    c_family::format_float32(value)
}

/// Renders an initializer-list literal from already-rendered elements.
fn format_array(values: impl Iterator<Item = String>) -> String {
    format!("{{{}}}", values.collect::<Vec<_>>().join(", "))
}

/// Escapes a Rust string into a C++ string literal.
///
/// Shared with the `c` backend via [`c_family::string_literal`]. Phase 2 of
/// the C-family plan fixed the `cpp` drift here: `\r`/`\t` are now escaped
/// instead of emitted as raw bytes, matching `c` and `julia`.
fn cpp_string_literal(value: &str) -> String {
    c_family::string_literal(value)
}

/// Emits `DeclareTable(AccessType::Static)` nodes as `const static` arrays
/// with inline initializers, placed before the class definition.
///
/// Shared with the `c` backend via [`c_family::emit_static_tables`]; the
/// C++-specific `const static` keyword order comes from [`SYNTAX`], element
/// values render through this backend's [`emit_value`].
fn emit_static_tables(
    store: &FirStore,
    out: &mut String,
    options: &CppOptions,
    block: FirId,
) -> Result<(), CodegenError> {
    if options.memory_manager_mode.is_mem0() {
        return c_family::emit_static_tables_mem0(
            store,
            out,
            &SYNTAX,
            block,
            |typ| emit_type(typ, options),
            |value| emit_value(store, options, value),
            |node, message| {
                CodegenError::new(CodegenErrorCode::InvalidModuleSection, message).at_node(node)
            },
        );
    }
    c_family::emit_static_tables(
        store,
        out,
        &SYNTAX,
        &options.quad_type_name,
        &options.fixed_type_name,
        block,
        |value| emit_value(store, options, value),
    )
}

#[must_use]
/// Returns the stable backend identifier (`"cpp"`).
pub fn backend_id() -> &'static str {
    BACKEND_NAME
}

#[cfg(test)]
mod tests {
    use super::*;
    use fir::{FirBinOp, FirBuilder};

    #[test]
    fn float_math_symbols_keep_host_precision_with_double_operands() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let base = b.float64(25.0);
        let exponent = b.float64(6.0);
        let single = b.fun_call("powf", &[base, exponent], FirType::Float64);
        let double = b.math_call(FirMathOp::Pow, &[base, exponent], FirType::Float64);
        let rounded = b.fun_call("rintf", &[base], FirType::Float64);
        let options = CppOptions::default();
        assert!(
            emit_value(&store, &options, single)
                .unwrap()
                .starts_with("powf(")
        );
        assert!(
            emit_value(&store, &options, double)
                .unwrap()
                .starts_with("std::pow(")
        );
        assert!(
            emit_value(&store, &options, rounded)
                .unwrap()
                .starts_with("rintf(")
        );
    }

    #[test]
    /// DRIFT 3 regression (C-family plan §2.3): a constant folded to `-0.0`
    /// must emit `0.0`, matching the `c`/`julia` backends and the upstream
    /// C++ compiler (which emits `0.0f` for `process = -0.0;`).
    fn trim_float_normalizes_negative_zero_like_c_and_upstream() {
        assert_eq!(trim_float(-0.0), "0.0");
        assert_eq!(format_float32(-0.0), "0.0f");
    }

    #[test]
    /// DRIFT 4 regression (C-family plan §2.4): tabs/carriage returns in
    /// user-authored strings (UI labels, metadata) must be escaped in the
    /// emitted C++ literal, matching the `c`/`julia` backends, instead of
    /// being copied through as raw bytes.
    fn string_literal_escapes_tab_and_carriage_return() {
        assert_eq!(cpp_string_literal("a\tb"), "\"a\\tb\"");
        assert_eq!(cpp_string_literal("a\rb"), "\"a\\rb\"");
    }

    #[test]
    /// DRIFT 1 regression (C-family plan §2.1): a function-local
    /// (`AccessType::Stack`) `DeclareTable` carrying literal values must emit
    /// its initializer list — this backend previously sized the array from
    /// `values.len()` but silently dropped the values themselves, producing
    /// C++ that compiled but read zero-filled storage. Struct-access
    /// declarations (class fields) stay bare, as before.
    fn local_declare_table_emits_initializer_values() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let v0 = b.int32(3);
        let v1 = b.int32(7);
        let local = b.declare_table("tbl", fir::AccessType::Stack, FirType::Int32, &[v0, v1]);
        let field = b.declare_table(
            "fVec0",
            fir::AccessType::Struct,
            FirType::Float32,
            &[v0, v1],
        );

        let options = CppOptions::default();
        let mut out = String::new();
        let mut mode = EmitMode::Default;
        emit_stmt_with_mode(&store, &mut out, &options, "mydsp", local, 1, &mut mode)
            .expect("local table emits");
        assert_eq!(out, "    int tbl[2] = {3, 7};\n");

        let mut out = String::new();
        emit_stmt_with_mode(&store, &mut out, &options, "mydsp", field, 1, &mut mode)
            .expect("struct field emits");
        assert_eq!(out, "    float fVec0[2];\n");
    }

    #[test]
    /// Plan §4 Phase 4 single-owner decision: FIR nodes with no producer
    /// (`IteratorForLoop`, `DeclareStructType`, …) fail loudly in both
    /// C-family backends instead of C++ emitting placeholder comments
    /// (`IteratorForLoop` even unrolled its body once — wrong code that
    /// compiled).
    fn unproduced_statement_nodes_fail_loudly() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let body = b.block(&[]);
        let loop_stmt = b.iterator_for_loop(&["it0"], false, body);

        let options = CppOptions::default();
        let mut out = String::new();
        let mut mode = EmitMode::Default;
        let err = emit_stmt_with_mode(&store, &mut out, &options, "mydsp", loop_stmt, 1, &mut mode)
            .expect_err("IteratorForLoop must be rejected");
        assert_eq!(err.code(), CodegenErrorCode::UnsupportedNode);
    }

    #[test]
    /// DRIFT 6 regression (C-family plan §2.6): when the FIR module supplies
    /// no explicit `instanceResetUserInterface`, the synthesized fallback
    /// must replay declared state initializers — matching the `c` backend,
    /// which emits `dsp->fFreq = (FAUSTFLOAT)(440.0);` for the same fixture —
    /// instead of leaving the body empty (UI-bound state stuck at zero).
    fn synthesized_reset_ui_replays_declared_state_initializers() {
        let (store, module) = crate::fixtures::build_sine_phasor_test_module();
        let out =
            generate_cpp_module(&store, module, &CppOptions::default()).expect("fixture generates");
        let reset_body = out
            .split("virtual void instanceResetUserInterface() {")
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .expect("synthesized reset method present");
        assert!(reset_body.contains("fFreq = (FAUSTFLOAT)(440.0);"));
        assert!(reset_body.contains("fGain = (FAUSTFLOAT)(0.2);"));
        assert!(reset_body.contains("fPhase = (double)(0.0);"));
    }

    #[test]
    /// `-ftz 2` bitcast (issue #1407): the upstream 2.95.1 helper call, valid
    /// on an expression operand where `*reinterpret_cast<int*>(&x)` — the
    /// former spelling — did not compile.
    fn bitcast_renders_a_bits_helper_call_on_any_operand() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let f = b.load_var("fTemp0", fir::AccessType::Stack, FirType::Float32);
        let neg = b.neg(f, FirType::Float32);
        let bits32 = b.bitcast(FirType::Int32, neg);
        let d = b.load_var("fTemp1", fir::AccessType::Stack, FirType::Float64);
        let bits64 = b.bitcast(FirType::Int64, d);

        let options = CppOptions::default();
        let rendered = emit_value(&store, &options, bits32).expect("Bitcast renders");
        assert_eq!(rendered, "faust_float_bits((-fTemp0))");
        let rendered = emit_value(&store, &options, bits64).expect("Bitcast renders");
        assert_eq!(rendered, "faust_double_bits(fTemp1)");
    }

    #[test]
    /// Verifies the backend rejects non-module FIR roots with the stable error code.
    fn rejects_non_module_root() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let not_module = b.int32(7);
        let err = generate_cpp_module(&store, not_module, &CppOptions::default())
            .expect_err("non-module root must fail");
        assert_eq!(err.code(), CodegenErrorCode::RootNotModule);
        assert!(err.to_string().contains("FRS-CGEN-CPP-0001"));
    }

    #[test]
    /// Verifies a minimal FIR module emits the expected C++ shell.
    fn accepts_module_root() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let dsp_struct = b.block(&[]);
        let globals = b.block(&[]);
        let functions = b.block(&[]);
        let static_decls = b.block(&[]);
        let module = b.module(
            0,
            0,
            "mydsp",
            dsp_struct,
            globals,
            functions,
            static_decls,
            &[],
        );

        let out = generate_cpp_module(&store, module, &CppOptions::default())
            .expect("module root should generate");
        assert!(out.contains("#define FAUSTCLASS mydsp"));
        assert!(out.contains("class mydsp : public dsp"));
        assert!(out.contains("virtual int getNumInputs()"));
        assert!(out.contains("virtual int getNumOutputs()"));
        assert!(out.contains("virtual void buildUserInterface(UI* ui_interface)"));
        assert!(out.contains(
            "virtual void compute(int count, FAUSTFLOAT** RESTRICT inputs, FAUSTFLOAT** RESTRICT outputs)"
        ));
        assert!(out.contains("#ifndef  __mydsp_H__"));
        assert!(out.contains("#include <cmath>"));
        assert!(out.contains(&format!(
            "Code generated with Faust {} (https://faust.grame.fr)",
            crate::VERSION
        )));
        assert!(out.contains("Compilation options: -lang cpp"));
        assert!(out.contains("\n#endif\n"));
    }

    #[test]
    fn custom_super_class_name_overrides_public_base() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let dsp_struct = b.block(&[]);
        let globals = b.block(&[]);
        let functions = b.block(&[]);
        let static_decls = b.block(&[]);
        let module = b.module(
            0,
            0,
            "mydsp",
            dsp_struct,
            globals,
            functions,
            static_decls,
            &[],
        );
        let options = CppOptions {
            super_class_name: Some("faust_dsp".to_owned()),
            ..CppOptions::default()
        };

        let out =
            generate_cpp_module(&store, module, &options).expect("module root should generate");
        assert!(out.contains("class mydsp : public faust_dsp"));
        assert!(!out.contains("class mydsp : public dsp"));
    }

    #[test]
    /// Verifies malformed module sections are rejected before emission.
    fn rejects_non_block_module_section() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let dsp_struct = b.int32(1);
        let globals = b.block(&[]);
        let functions = b.block(&[]);
        let static_decls = b.block(&[]);
        let module = b.module(
            0,
            0,
            "mydsp",
            dsp_struct,
            globals,
            functions,
            static_decls,
            &[],
        );
        let err = generate_cpp_module(&store, module, &CppOptions::default())
            .expect_err("non-block section must fail");
        assert_eq!(err.code(), CodegenErrorCode::InvalidModuleSection);
        assert!(err.to_string().contains("FRS-CGEN-CPP-0002"));
    }

    #[test]
    /// Verifies the current statement/value slice emits the expected control constructs.
    fn emits_core_statement_and_value_slice() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);

        let one = b.int32(1);
        let two = b.int32(2);
        let sum = b.binop(FirBinOp::Add, one, two, FirType::Int32);
        let dec = b.declare_var("acc", FirType::Int32, fir::AccessType::Stack, Some(sum));
        let acc = b.load_var("acc", fir::AccessType::Stack, FirType::Int32);
        let sixteen = b.int32(16);
        let cond = b.binop(FirBinOp::Lt, acc, sixteen, FirType::Bool);
        let neg_acc = b.neg(acc, FirType::Int32);
        let then_store = b.store_var("acc", fir::AccessType::Stack, neg_acc);
        let then_block = b.block(&[then_store]);
        let branch = b.if_(cond, then_block, None);
        let loop_drop = b.drop_(acc);
        let loop_body = b.block(&[loop_drop]);
        let four = b.int32(4);
        let loop_ = b.simple_for_loop("i", four, loop_body, false);
        let while_drop = b.drop_(acc);
        let while_body = b.block(&[while_drop]);
        let while_ = b.while_loop(cond, while_body);
        let switch_drop = b.drop_(acc);
        let switch_case = b.block(&[switch_drop]);
        let switch_default = b.block(&[]);
        let switch_ = b.switch(acc, &[(0, switch_case)], Some(switch_default));
        let ret = b.ret(Some(acc));

        let body = b.block(&[dec, branch, loop_, while_, switch_, ret]);
        let fun_ty = FirType::Fun {
            args: vec![FirType::Int32],
            ret: Box::new(FirType::Int32),
        };
        let args = vec![NamedType {
            name: "x".to_owned(),
            typ: FirType::Int32,
        }];
        let fun = b.declare_fun("helper", fun_ty, &args, Some(body), false);

        let dsp_struct = b.block(&[]);
        let globals = b.block(&[]);
        let functions = b.block(&[fun]);
        let static_decls = b.block(&[]);
        let module = b.module(
            0,
            0,
            "mydsp",
            dsp_struct,
            globals,
            functions,
            static_decls,
            &[],
        );
        let out = generate_cpp_module(&store, module, &CppOptions::default())
            .expect("core statement/value slice should generate");

        assert!(out.contains("int helper(int x)"));
        assert!(out.contains("if (acc < 16)"));
        assert!(out.contains("for (int i = 0; i < 4; ++i)"));
        assert!(out.contains("while (acc < 16)"));
        assert!(out.contains("switch (acc)"));
        assert!(out.contains("return acc;"));
    }

    #[test]
    /// Verifies canonical `buildUserInterface` signature checking stays enforced.
    fn rejects_invalid_canonical_build_ui_signature() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let body = b.block(&[]);
        let bad_ty = FirType::Fun {
            args: vec![FirType::Int32],
            ret: Box::new(FirType::Void),
        };
        let bad_args = vec![NamedType {
            name: "x".to_owned(),
            typ: FirType::Int32,
        }];
        let build_ui = b.declare_fun("buildUserInterface", bad_ty, &bad_args, Some(body), false);
        let dsp_struct = b.block(&[]);
        let globals = b.block(&[]);
        let functions = b.block(&[build_ui]);
        let static_decls = b.block(&[]);
        let module = b.module(
            0,
            0,
            "mydsp",
            dsp_struct,
            globals,
            functions,
            static_decls,
            &[],
        );

        let err = generate_cpp_module(&store, module, &CppOptions::default())
            .expect_err("invalid canonical buildUserInterface signature must fail");
        assert_eq!(err.code(), CodegenErrorCode::InvalidModuleSection);
        assert!(
            err.to_string()
                .contains("invalid FIR signature for buildUserInterface")
        );
    }

    #[test]
    /// Verifies UI and metadata FIR nodes lower to the correct C++ callback
    /// families for `buildUserInterface` and `metadata`.
    fn emits_ui_and_metadata_nodes() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let group_meta = b.add_meta_declare("0", "tooltip", "hello");
        let open = b.open_box(fir::UiBoxType::Vertical, "group");
        let button = b.add_button(fir::ButtonType::Button, "gate", "fGate");
        let slider_meta = b.add_meta_declare("fGain", "unit", "dB");
        let slider = b.add_slider(
            fir::SliderType::Horizontal,
            "gain",
            "fGain",
            fir::SliderRange {
                init: 0.5,
                lo: 0.0,
                hi: 1.0,
                step: 0.01,
            },
        );
        let bargraph = b.add_bargraph(fir::BargraphType::Horizontal, "level", "fLevel", -60.0, 6.0);
        let soundfile = b.add_soundfile_with_url("sample", "samples/piano.wav", "fSample");
        let close = b.close_box();
        let body = b.block(&[
            group_meta,
            open,
            button,
            slider_meta,
            slider,
            bargraph,
            soundfile,
            close,
        ]);
        let build_ui_ty = FirType::Fun {
            args: vec![FirType::Ptr(Box::new(FirType::Obj)), FirType::UI],
            ret: Box::new(FirType::Void),
        };
        let build_ui_args = [
            NamedType {
                name: "dsp".to_owned(),
                typ: FirType::Ptr(Box::new(FirType::Obj)),
            },
            NamedType {
                name: "ui_interface".to_owned(),
                typ: FirType::UI,
            },
        ];
        let ui = b.declare_fun(
            "buildUserInterface",
            build_ui_ty,
            &build_ui_args,
            Some(body),
            false,
        );
        let module_meta = b.add_meta_declare("0", "author", "faust-rs");
        let meta_body = b.block(&[module_meta]);
        let metadata_ty = FirType::Fun {
            args: vec![FirType::Ptr(Box::new(FirType::Obj)), FirType::Meta],
            ret: Box::new(FirType::Void),
        };
        let metadata_args = [
            NamedType {
                name: "dsp".to_owned(),
                typ: FirType::Ptr(Box::new(FirType::Obj)),
            },
            NamedType {
                name: "m".to_owned(),
                typ: FirType::Meta,
            },
        ];
        let metadata = b.declare_fun(
            "metadata",
            metadata_ty,
            &metadata_args,
            Some(meta_body),
            false,
        );
        let dsp_struct = b.block(&[]);
        let globals = b.block(&[]);
        let functions = b.block(&[ui, metadata]);
        let static_decls = b.block(&[]);
        let module = b.module(
            0,
            0,
            "mydsp",
            dsp_struct,
            globals,
            functions,
            static_decls,
            &[],
        );

        let out =
            generate_cpp_module(&store, module, &CppOptions::default()).expect("UI nodes emit");
        assert!(out.contains("virtual void buildUserInterface(UI* ui_interface)"));
        assert!(out.contains("ui_interface->declare(0, \"tooltip\", \"hello\");"));
        assert!(out.contains("ui_interface->openVerticalBox(\"group\");"));
        assert!(out.contains("ui_interface->addButton(\"gate\", &fGate);"));
        assert!(out.contains("ui_interface->declare(&fGain, \"unit\", \"dB\");"));
        // DRIFT 5 closure (C-family plan §2.5): slider/bargraph numeric
        // arguments are wrapped in FAUSTFLOAT(...), matching the upstream C++
        // compiler's `cast2FAUSTFLOAT` (cpp_instructions.hh:44).
        assert!(out.contains(
            "ui_interface->addHorizontalSlider(\"gain\", &fGain, FAUSTFLOAT(0.5), FAUSTFLOAT(0.0), FAUSTFLOAT(1.0), FAUSTFLOAT(0.01));"
        ));
        assert!(out.contains(
            "ui_interface->addHorizontalBargraph(\"level\", &fLevel, FAUSTFLOAT(-60.0), FAUSTFLOAT(6.0));"
        ));
        assert!(
            out.contains(
                "ui_interface->addSoundfile(\"sample\", \"samples/piano.wav\", &fSample);"
            )
        );
        assert!(out.contains("ui_interface->closeBox();"));
        assert!(out.contains("virtual void metadata(Meta* m)"));
        assert!(out.contains("m->declare(\"author\", \"faust-rs\");"));
    }

    #[test]
    /// Verifies type rendering covers the currently supported compound forms.
    fn type_mapping_covers_pointer_array_vector_and_function_forms() {
        let options = CppOptions::default();
        assert_eq!(
            emit_type(&FirType::Ptr(Box::new(FirType::Int32)), &options),
            "int*"
        );
        assert_eq!(
            emit_type(&FirType::Array(Box::new(FirType::Float32), 8), &options),
            "float[8]"
        );
        assert_eq!(emit_type(&FirType::FaustFloat, &options), "FAUSTFLOAT");
        assert_eq!(
            emit_type(&FirType::Vector(Box::new(FirType::Float64), 4), &options),
            "Vec<double,4>"
        );
        assert_eq!(
            emit_type(
                &FirType::Fun {
                    args: vec![FirType::Int32, FirType::Ptr(Box::new(FirType::Float32))],
                    ret: Box::new(FirType::Float64),
                },
                &options,
            ),
            "double(int, float*)"
        );
    }

    #[test]
    /// Verifies target spelling overrides are used for `Quad` and `FixedPoint`.
    fn type_mapping_supports_quad_and_fixed_spelling_overrides() {
        let options = CppOptions {
            quad_type_name: "long double".to_owned(),
            fixed_type_name: "faustfixed".to_owned(),
            ..CppOptions::default()
        };
        assert_eq!(emit_type(&FirType::Quad, &options), "long double");
        assert_eq!(emit_type(&FirType::FixedPoint, &options), "faustfixed");
    }

    #[test]
    /// S4a: `cpp` emits the nested sub-container class, its `new`/`delete`
    /// helpers, and a `classInit` that allocates, initializes, fills and
    /// releases it — the reference shape frozen in plan §5.9.1.
    fn sub_module_is_emitted_as_a_nested_class_with_a_filling_class_init() {
        let mut store = FirStore::new();
        let module = {
            let mut b = FirBuilder::new(&mut store);
            let obj_ty = FirType::Ptr(Box::new(FirType::Obj));
            let sub = {
                let init_body = b.block(&[]);
                let init = b.declare_fun(
                    "instanceInitmydspSIG0",
                    FirType::Fun {
                        args: vec![obj_ty.clone(), FirType::Int32],
                        ret: Box::new(FirType::Void),
                    },
                    &[
                        NamedType {
                            name: "dsp".into(),
                            typ: obj_ty.clone(),
                        },
                        NamedType {
                            name: "sample_rate".into(),
                            typ: FirType::Int32,
                        },
                    ],
                    Some(init_body),
                    false,
                );
                let fill_body = b.block(&[]);
                let table_ty = FirType::Ptr(Box::new(FirType::Float32));
                let fill = b.declare_fun(
                    "fillmydspSIG0",
                    FirType::Fun {
                        args: vec![obj_ty.clone(), FirType::Int32, table_ty.clone()],
                        ret: Box::new(FirType::Void),
                    },
                    &[
                        NamedType {
                            name: "dsp".into(),
                            typ: obj_ty.clone(),
                        },
                        NamedType {
                            name: "count".into(),
                            typ: FirType::Int32,
                        },
                        NamedType {
                            name: "table".into(),
                            typ: table_ty,
                        },
                    ],
                    Some(fill_body),
                    false,
                );
                let functions = b.block(&[init, fill]);
                let helper_array = b.declare_var(
                    "iVec0",
                    FirType::Array(Box::new(FirType::Int32), 2),
                    fir::AccessType::Struct,
                    None,
                );
                let helper_state = b.block(&[helper_array]);
                let empty = b.block(&[]);
                b.sub_module(
                    "mydspSIG0",
                    FirType::Float32,
                    helper_state,
                    empty,
                    empty,
                    functions,
                    &[],
                )
            };
            let table = b.declare_var(
                "ftbl0mydspSIG0",
                FirType::Array(Box::new(FirType::Float32), 8),
                fir::AccessType::Static,
                None,
            );
            let static_decls = b.block(&[table]);
            let static_init_body = {
                let new_obj = b.new_dsp("mydspSIG0", obj_ty.clone());
                let alloc = b.declare_var(
                    "sig0",
                    obj_ty.clone(),
                    fir::AccessType::Stack,
                    Some(new_obj),
                );
                let obj = b.load_var("sig0", fir::AccessType::Stack, obj_ty.clone());
                let sr = b.load_var("sample_rate", fir::AccessType::FunArgs, FirType::Int32);
                let init_call = b.fun_call("instanceInitmydspSIG0", &[obj, sr], FirType::Void);
                let init_stmt = b.drop_(init_call);
                let obj2 = b.load_var("sig0", fir::AccessType::Stack, obj_ty.clone());
                let count = b.int32(8);
                let tbl = b.load_var(
                    "ftbl0mydspSIG0",
                    fir::AccessType::Static,
                    FirType::Array(Box::new(FirType::Float32), 8),
                );
                let fill_call = b.fun_call("fillmydspSIG0", &[obj2, count, tbl], FirType::Void);
                let fill_stmt = b.drop_(fill_call);
                b.block(&[alloc, init_stmt, fill_stmt])
            };
            let static_init = b.declare_fun(
                "staticInit",
                FirType::Fun {
                    args: vec![obj_ty.clone(), FirType::Int32],
                    ret: Box::new(FirType::Void),
                },
                &[
                    NamedType {
                        name: "dsp".into(),
                        typ: obj_ty.clone(),
                    },
                    NamedType {
                        name: "sample_rate".into(),
                        typ: FirType::Int32,
                    },
                ],
                Some(static_init_body),
                false,
            );
            let instance_constants = b.declare_fun(
                "instanceConstants",
                FirType::Fun {
                    args: vec![obj_ty.clone(), FirType::Int32],
                    ret: Box::new(FirType::Void),
                },
                &[
                    NamedType {
                        name: "dsp".into(),
                        typ: obj_ty.clone(),
                    },
                    NamedType {
                        name: "sample_rate".into(),
                        typ: FirType::Int32,
                    },
                ],
                Some(static_init_body),
                false,
            );
            let compute_body = b.block(&[]);
            let buffers = FirType::Ptr(Box::new(FirType::Ptr(Box::new(FirType::FaustFloat))));
            let compute = b.declare_fun(
                "compute",
                FirType::Fun {
                    args: vec![
                        obj_ty.clone(),
                        FirType::Int32,
                        buffers.clone(),
                        buffers.clone(),
                    ],
                    ret: Box::new(FirType::Void),
                },
                &[
                    NamedType {
                        name: "dsp".into(),
                        typ: obj_ty,
                    },
                    NamedType {
                        name: "count".into(),
                        typ: FirType::Int32,
                    },
                    NamedType {
                        name: "inputs".into(),
                        typ: buffers.clone(),
                    },
                    NamedType {
                        name: "outputs".into(),
                        typ: buffers,
                    },
                ],
                Some(compute_body),
                false,
            );
            let functions = b.block(&[static_init, instance_constants, compute]);
            let empty = b.block(&[]);
            b.module(0, 1, "mydsp", empty, empty, functions, static_decls, &[sub])
        };

        let text = generate_cpp_module(&store, module, &CppOptions::default())
            .expect("sub-module emission must succeed");

        assert!(text.contains("class mydspSIG0 {"), "{text}");
        assert!(
            text.contains("static mydspSIG0* newmydspSIG0()"),
            "allocation helper missing: {text}"
        );
        assert!(
            text.contains("static void deletemydspSIG0(mydspSIG0* dsp)"),
            "release helper missing: {text}"
        );
        // The table is declared with its size, mutable and uninitialized: its
        // content is computed by classInit, not by the compiler.
        assert!(
            text.contains("static float ftbl0mydspSIG0[8];"),
            "uninitialized table declaration missing: {text}"
        );
        assert!(
            !text.contains("const static float ftbl0mydspSIG0"),
            "a runtime-filled table must not be const: {text}"
        );
        for expected in [
            "mydspSIG0* sig0 = newmydspSIG0();",
            "sig0->instanceInitmydspSIG0(sample_rate);",
            "sig0->fillmydspSIG0(8, ftbl0mydspSIG0);",
            "deletemydspSIG0(sig0);",
        ] {
            assert!(
                text.contains(expected),
                "classInit missing `{expected}`: {text}"
            );
        }
        // `staticInit` is the classInit body, never a method of its own.
        assert!(
            !text.contains("void staticInit("),
            "staticInit leaked as a method: {text}"
        );

        let mem_text = generate_cpp_module(
            &store,
            module,
            &CppOptions {
                memory_manager_mode: MemoryManagerMode::Mem0,
                ..CppOptions::default()
            },
        )
        .expect("mem0 sub-module emission must succeed");
        assert!(
            mem_text.contains("static float* ftbl0mydspSIG0 = nullptr;"),
            "{mem_text}"
        );
        assert!(
            mem_text.contains("newmydspSIG0(fClassManager)"),
            "{mem_text}"
        );
        assert!(mem_text.contains("int iVec0[2];"), "{mem_text}");
        assert!(!mem_text.contains("int* iVec0;"), "{mem_text}");
        assert!(
            mem_text.contains("faust_mem0_detail::allocate(fClassManager, 32, 4, 0)"),
            "{mem_text}"
        );
        assert!(
            mem_text.contains(
                "faust_mem0_detail::destroy(owner, dsp, sizeof(mydspSIG0), alignof(mydspSIG0), 0);"
            ),
            "{mem_text}"
        );
        assert!(
            mem_text.matches("deletemydspSIG0(sig0);").count() >= 2,
            "class and instance table helpers must both be released: {mem_text}"
        );
    }

    #[test]
    fn mem0_externalizes_buffers_and_emits_checked_lifecycle() {
        let (store, module) = crate::fixtures::build_table_state_delay_test_module();
        let options = CppOptions {
            memory_manager_mode: MemoryManagerMode::Mem0,
            ..CppOptions::default()
        };
        let text = generate_cpp_module(&store, module, &options).unwrap();

        assert!(text.contains("FAUSTFLOAT* fDelay;"), "{text}");
        assert!(!text.contains("FAUSTFLOAT fDelay[4];"), "{text}");
        assert!(text.contains("static bool memoryInfoChecked"), "{text}");
        assert!(text.contains("manager->info(\"fDelay\""), "{text}");
        assert!(text.contains("static mydsp* createChecked"), "{text}");
        assert!(text.contains("dsp_memory_manager* owner = typed->fOwnerManager"));
        assert!(text.contains("typed->memoryDestroy();"));
        assert!(text.contains("copy->fWriteIdx = fWriteIdx;"));
        assert!(text.contains("std::memcpy(copy->fDelay, fDelay, 16);"));
        assert!(text.contains("if (fLiveInstances != 0) return false;"));

        let init = text
            .split("virtual void init(int sample_rate) {")
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap();
        assert!(
            init.find("classInit(sample_rate)") < init.find("instanceInit(sample_rate)"),
            "{init}"
        );
    }

    #[test]
    fn mem0_cpp_uses_the_effective_single_or_double_sample_width() {
        let (store, module) = crate::fixtures::build_table_state_delay_test_module();
        let text = generate_cpp_module(
            &store,
            module,
            &CppOptions {
                memory_manager_mode: MemoryManagerMode::Mem0,
                double_precision: true,
                ..CppOptions::default()
            },
        )
        .unwrap();
        assert!(text.contains("#define FAUSTFLOAT float"));
        assert!(
            text.contains("faust_mem0_detail::allocate(fOwnerManager, 32, 8, 0)"),
            "{text}"
        );
        assert!(text.contains("std::memcpy(copy->fDelay, fDelay, 32)"));
    }

    #[test]
    fn ordinary_cpp_output_has_no_memory_manager_surface() {
        let (store, module) = crate::fixtures::build_table_state_delay_test_module();
        let text = generate_cpp_module(&store, module, &CppOptions::default()).unwrap();
        assert!(text.contains("FAUSTFLOAT fDelay[4];"));
        for forbidden in [
            "fOwnerManager",
            "memoryInfoChecked",
            "createChecked",
            "classDestroyChecked",
        ] {
            assert!(!text.contains(forbidden), "unexpected {forbidden}: {text}");
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn mem0_generated_cpp_compiles_and_clone_is_independent() {
        use std::process::Command;

        let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
        if Command::new(&cxx).arg("--version").output().is_err() {
            eprintln!("skipping mem0 C++ smoke test: `{cxx}` is unavailable");
            return;
        }

        let (store, module) = crate::fixtures::build_table_state_delay_test_module();
        let generated = generate_cpp_module(
            &store,
            module,
            &CppOptions {
                memory_manager_mode: MemoryManagerMode::Mem0,
                ..CppOptions::default()
            },
        )
        .unwrap();
        let prelude = r#"
#include <cassert>
#include <cstddef>
#include <cstdint>
#include <limits>
#include <new>
#include <unordered_set>
struct UI { void openVerticalBox(const char*) {} void closeBox() {} };
struct Meta { void declare(const char*, const char*) {} };
struct Soundfile {};
struct dsp { virtual ~dsp() = default; };
struct dsp_memory_manager {
    enum MemType { kInt32, kInt32_ptr, kFloat, kFloat_ptr, kDouble,
        kDouble_ptr, kQuad, kQuad_ptr, kFixedPoint, kFixedPoint_ptr,
        kObj, kObj_ptr, kSound, kSound_ptr, kInt64, kInt64_ptr,
        kBool, kBool_ptr };
    virtual ~dsp_memory_manager() = default;
    virtual void begin(size_t) {}
    virtual void info(const char*, MemType, size_t, size_t, size_t, size_t) {}
    virtual void end() {}
    // Legacy overloads from the upstream architecture/faust/dsp/dsp.h.
    virtual void* allocate(size_t size) = 0;
    virtual void destroy(void* ptr) = 0;
    // Alignment-aware faust-rs mem0 extension. Default implementations
    // forward to the legacy overloads above, so a subclass that only
    // overrides those (like `manager` below) keeps working unchanged.
    virtual void* allocate(size_t size, size_t) { return allocate(size); }
    virtual void destroy(void* ptr, size_t, size_t) { destroy(ptr); }
};
// Only overrides the legacy overloads, exactly like a host built against the
// unextended upstream header. Generated code must reach these through the
// base class's default-forwarding alignment-aware overloads.
struct manager final : dsp_memory_manager {
    std::unordered_set<void*> live;
    size_t described = 0;
    size_t calls = 0;
    size_t fail_at = std::numeric_limits<size_t>::max();
    void begin(size_t count) override { described = count; }
    void* allocate(size_t size) override {
        if (calls++ == fail_at) return nullptr;
        void* ptr = ::operator new(size, std::nothrow);
        if (ptr) live.insert(ptr);
        return ptr;
    }
    void destroy(void* ptr) override {
        assert(live.erase(ptr) == 1);
        ::operator delete(ptr);
    }
};
// Overrides the alignment-aware overloads directly and aborts if the legacy
// ones are ever called, proving generated code prefers the richer overload
// set when the linked dsp_memory_manager provides it.
struct aligned_manager final : dsp_memory_manager {
    std::unordered_set<void*> live;
    size_t described = 0;
    void* allocate(size_t) override { assert(false && "legacy allocate must not be reached"); return nullptr; }
    void destroy(void*) override { assert(false && "legacy destroy must not be reached"); }
    void begin(size_t count) override { described = count; }
    void* allocate(size_t size, size_t alignment) override {
        void* ptr = ::operator new(size, std::align_val_t(alignment), std::nothrow);
        if (ptr) {
            assert(reinterpret_cast<uintptr_t>(ptr) % alignment == 0);
            live.insert(ptr);
        }
        return ptr;
    }
    void destroy(void* ptr, size_t, size_t alignment) override {
        assert(live.erase(ptr) == 1);
        ::operator delete(ptr, std::align_val_t(alignment));
    }
};
"#;
        let main = r#"
int main() {
    manager mem;
    mydsp::fManager = &mem;
    assert(mydsp::memoryInfoChecked(&mem));
    assert(mem.described == 2);
    for (size_t fail_at = 0; fail_at < 2; ++fail_at) {
        mem.calls = 0;
        mem.fail_at = fail_at;
        assert(mydsp::create() == nullptr);
        assert(mem.live.empty());
    }
    mem.calls = 0;
    mem.fail_at = std::numeric_limits<size_t>::max();
    mydsp* original = mydsp::create();
    assert(original != nullptr);
    original->init(48000);
    float first_in[4] = {1, 2, 3, 4};
    float first_out[4] = {};
    float* in[] = {first_in};
    float* out[] = {first_out};
    original->compute(4, in, out);
    mydsp* copy = original->clone();
    assert(copy != nullptr);
    float copy_in[4] = {9, 10, 11, 12};
    float copy_out[4] = {};
    float* copy_inputs[] = {copy_in};
    float* copy_outputs[] = {copy_out};
    copy->compute(4, copy_inputs, copy_outputs);
    float zero_in[4] = {};
    float original_out[4] = {};
    float* zero_inputs[] = {zero_in};
    float* original_outputs[] = {original_out};
    original->compute(4, zero_inputs, original_outputs);
    for (int i = 0; i < 4; ++i) assert(original_out[i] == float(i + 1));
    mydsp::destroy(copy);
    mydsp::destroy(original);
    assert(mydsp::classDestroyChecked());
    assert(mem.live.empty());

    // Same lifecycle again, this time against a manager that overrides the
    // alignment-aware overloads directly (and aborts if the legacy ones are
    // reached), proving generated code prefers them when available.
    aligned_manager aligned_mem;
    mydsp::fManager = &aligned_mem;
    assert(mydsp::memoryInfoChecked(&aligned_mem));
    assert(aligned_mem.described == 2);
    mydsp* aligned_dsp = mydsp::create();
    assert(aligned_dsp != nullptr);
    aligned_dsp->init(48000);
    float aligned_in[4] = {5, 6, 7, 8};
    float aligned_out[4] = {};
    float* aligned_inputs[] = {aligned_in};
    float* aligned_outputs[] = {aligned_out};
    aligned_dsp->compute(4, aligned_inputs, aligned_outputs);
    mydsp::destroy(aligned_dsp);
    assert(mydsp::classDestroyChecked());
    assert(aligned_mem.live.empty());
}
"#;

        let stem = format!("faust-rs-mem0-cpp-{}", std::process::id());
        let source = std::env::temp_dir().join(format!("{stem}.cpp"));
        let binary = std::env::temp_dir().join(if cfg!(windows) {
            format!("{stem}.exe")
        } else {
            stem
        });
        std::fs::write(&source, format!("{prelude}\n{generated}\n{main}"))
            .expect("write C++ smoke source");
        let compile = Command::new(&cxx)
            .args(["-std=c++17", "-Wall", "-Wextra", "-Werror"])
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .expect("run C++ compiler");
        assert!(
            compile.status.success(),
            "C++ compile failed:\n{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = Command::new(&binary)
            .output()
            .expect("run C++ smoke binary");
        assert!(
            run.status.success(),
            "C++ runtime failed:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_file(binary);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn mem0_generated_cpp_compiles_against_the_unextended_legacy_manager_header() {
        use std::process::Command;

        let cxx = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
        if Command::new(&cxx).arg("--version").output().is_err() {
            eprintln!("skipping mem0 legacy-header C++ smoke test: `{cxx}` is unavailable");
            return;
        }

        let (store, module) = crate::fixtures::build_table_state_delay_test_module();
        let generated = generate_cpp_module(
            &store,
            module,
            &CppOptions {
                memory_manager_mode: MemoryManagerMode::Mem0,
                ..CppOptions::default()
            },
        )
        .unwrap();

        // `dsp_memory_manager` exactly as documented in the upstream
        // architecture/faust/dsp/dsp.h, with no knowledge of the faust-rs
        // mem0 alignment-aware extension: only the legacy single-argument
        // `allocate`/`destroy` are declared. Generated code must still
        // compile and run correctly against this header, via the
        // `faust_mem0_detail` SFINAE fallback rather than any additive
        // overload the base class does not provide.
        let prelude = r#"
#include <cassert>
#include <cstddef>
#include <new>
#include <unordered_set>
struct UI { void openVerticalBox(const char*) {} void closeBox() {} };
struct Meta { void declare(const char*, const char*) {} };
struct Soundfile {};
struct dsp { virtual ~dsp() = default; };
struct dsp_memory_manager {
    enum MemType { kInt32, kInt32_ptr, kFloat, kFloat_ptr, kDouble,
        kDouble_ptr, kQuad, kQuad_ptr, kFixedPoint, kFixedPoint_ptr,
        kObj, kObj_ptr, kSound, kSound_ptr, kInt64, kInt64_ptr,
        kBool, kBool_ptr };
    virtual ~dsp_memory_manager() = default;
    virtual void begin(size_t) {}
    virtual void info(const char*, MemType, size_t, size_t, size_t, size_t) {}
    virtual void end() {}
    virtual void* allocate(size_t size) = 0;
    virtual void destroy(void* ptr) = 0;
};
struct manager final : dsp_memory_manager {
    std::unordered_set<void*> live;
    size_t described = 0;
    void begin(size_t count) override { described = count; }
    void* allocate(size_t size) override {
        void* ptr = ::operator new(size, std::nothrow);
        if (ptr) live.insert(ptr);
        return ptr;
    }
    void destroy(void* ptr) override {
        assert(live.erase(ptr) == 1);
        ::operator delete(ptr);
    }
};
"#;
        let main = r#"
int main() {
    manager mem;
    mydsp::fManager = &mem;
    assert(mydsp::memoryInfoChecked(&mem));
    mydsp* dsp = mydsp::create();
    assert(dsp != nullptr);
    dsp->init(48000);
    float in_buf[4] = {1, 2, 3, 4};
    float out_buf[4] = {};
    float* in[] = {in_buf};
    float* out[] = {out_buf};
    dsp->compute(4, in, out);
    mydsp::destroy(dsp);
    assert(mydsp::classDestroyChecked());
    assert(mem.live.empty());
}
"#;

        let stem = format!("faust-rs-mem0-cpp-legacy-{}", std::process::id());
        let source = std::env::temp_dir().join(format!("{stem}.cpp"));
        let binary = std::env::temp_dir().join(if cfg!(windows) {
            format!("{stem}.exe")
        } else {
            stem
        });
        std::fs::write(&source, format!("{prelude}\n{generated}\n{main}"))
            .expect("write C++ legacy-header smoke source");
        let compile = Command::new(&cxx)
            .args(["-std=c++17", "-Wall", "-Wextra", "-Werror"])
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .output()
            .expect("run C++ compiler");
        assert!(
            compile.status.success(),
            "C++ compile failed against the legacy-only header:\n{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = Command::new(&binary)
            .output()
            .expect("run C++ legacy-header smoke binary");
        assert!(
            run.status.success(),
            "C++ runtime failed against the legacy-only header:\n{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let _ = std::fs::remove_file(source);
        let _ = std::fs::remove_file(binary);
    }
}
