//! Rust backend generation from FIR `Module` roots.
//!
//! # Source provenance (C++)
//! - `compiler/generator/rust/rust_code_container.cpp`
//! - `compiler/generator/rust/rust_instructions.hh`
//!
//! # Current slice and boundary
//! - Module-first emission from FIR `Module`.
//! - Faust-style Rust shell (`pub struct mydsp`, lifecycle methods, `compute`).
//! - The backend is intentionally downstream of `signal_fir`: it does not
//!   reconstruct Signal-IR typing/promotion. It consumes explicit FIR types and
//!   converts them to Rust spellings at statement/value emission time.
//!
//! # Rust runtime shape
//!
//! The generated source follows the public Rust contract of Faust C++
//! `-lang rust`: the surrounding architecture defines `F32`, `F64`,
//! `FaustFloat`, `Meta`, `UI`, `ParamIndex`, and `FaustDsp`. The generated
//! unit is therefore intended for insertion into a Faust Rust architecture,
//! just like the C++ reference output; it does not package a private runtime.
//! Validate contract-affecting emitter changes by building the output inside
//! `faust2jackrust -source` / `faust2portaudiorust -source` projects (AGENTS.md).
//!
//! # C-semantics preservation
//!
//! FIR is shared with C-family backends, so this emitter must preserve C
//! arithmetic semantics under Rust's stricter rules:
//! - Integer `+`, `-`, `*`, `/`, `%` lower to `wrapping_*` methods so overflow
//!   wraps like the two's-complement C behavior relied on by e.g. noise LCGs.
//! - Implicit C numeric conversions become explicit `as` casts: binary
//!   operands, function-call arguments, store values, and `Select2` branches
//!   are coerced to the FIR result/destination type when their own FIR type
//!   differs.
//! - Table indices are C-style zero-based `i32` values; every generated Rust
//!   indexing boundary appends `as usize`.
//!
//! # Buffer model
//!
//! The canonical FIR `compute(dsp, count, FAUSTFLOAT**, FAUSTFLOAT**)`
//! signature lowers to `&[&[FaustFloat]]` / `&mut [&mut [FaustFloat]]`. FIR
//! channel aliases (`output0 = outputs[0]`) are rewritten to disjoint mutable
//! borrows taken in channel order from `outputs.iter_mut()`, which is the
//! borrow-checker-friendly equivalent of the C pointer aliases.
//!
//! Unsupported FIR nodes fail with `FRS-CGEN-RUST-0003`.

use crate::backends::literals::{Digits, NegativeZero, RealSpelling, StringDialect, quoted_string};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

use crate::backends::codegen_error::{BackendError, CodegenErrorCode as BackendErrorCode};
use crate::backends::module_view::{
    FunctionDecl as DeclareFunView, SkeletonCodes, SubModuleView, block_declares_var,
    block_stores_var, collect_defined_functions, decode_module, is_empty_block,
    is_sub_module_method, section_items, sub_module_views, unsupported_node,
};
use fir::{AccessType, FirBinOp, FirId, FirMatch, FirStore, FirType, match_fir};

use crate::backends::faust_api;

pub const BACKEND_NAME: &str = "rust";

/// Rust backend options for module-first emission.
///
/// The backend mirrors the C/C++ convention of defaulting to `mydsp` for
/// deterministic generated type names. `None` also means `mydsp`, matching
/// the default of the Faust C and C++ backends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RustOptions {
    /// Optional Rust DSP struct name override for the FIR module name.
    pub class_name: Option<String>,
    /// Concrete scalar type behind the generated `FaustFloat` alias.
    pub faust_float_type: RustRealType,
    /// Compilation options string printed in the generated-file header.
    ///
    /// `None` falls back to a minimal `-lang rust` line derived from
    /// [`Self::faust_float_type`], for callers (mostly tests) that do not
    /// thread the real CLI flags through.
    pub compile_options: Option<String>,
    /// Source-level DSP name reported in the generated banner and metadata
    /// callback. This is independent from [`Self::class_name`].
    pub metadata_name: Option<String>,
    /// Source basename reported by the generated metadata callback.
    pub metadata_filename: Option<String>,
    /// Non-identity compilation metadata replayed by `metadata()`.
    pub metadata_entries: Vec<(String, String)>,
}

impl Default for RustOptions {
    fn default() -> Self {
        Self {
            class_name: Some("mydsp".to_owned()),
            faust_float_type: RustRealType::Float32,
            compile_options: None,
            metadata_name: None,
            metadata_filename: None,
            metadata_entries: Vec::new(),
        }
    }
}

/// Scalar precision selected for the generated `FaustFloat` alias.
pub type RustRealType = super::RealPrecision;

/// Stable machine-readable error codes for the Rust backend emitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodegenErrorCode {
    /// Root FIR node is not a module (`FirMatch::Module`).
    RootNotModule,
    /// One module section is not a FIR block or canonical API signatures are invalid.
    InvalidModuleSection,
    /// The Rust emitter slice does not yet support this FIR node.
    UnsupportedNode,
}

impl CodegenErrorCode {
    /// Returns the stable machine-readable error code string.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RootNotModule => "FRS-CGEN-RUST-0001",
            Self::InvalidModuleSection => "FRS-CGEN-RUST-0002",
            Self::UnsupportedNode => "FRS-CGEN-RUST-0003",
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

/// One scalar state initializer extracted from `dsp_struct` or `globals`.
///
/// The Rust backend initializes fields in `new()` and replays explicit reset
/// values in `instance_reset_user_interface` when the FIR module does not
/// provide a canonical reset body. Keeping this view separate preserves FIR
/// declaration order across both places.
#[derive(Debug, Clone)]
struct StructInit {
    name: String,
    typ: FirType,
    init: FirId,
}

/// One mutable state table initializer extracted from `dsp_struct` or `globals`.
///
/// State tables become fixed-size array fields (`[T; N]`) so generated compute
/// code can update elements in place.
#[derive(Clone, Debug)]
struct TableInit {
    name: String,
    elem_type: FirType,
    values: Vec<FirId>,
}

/// Context-dependent statement emission mode.
///
/// The same FIR UI/metadata statements can appear in different canonical API
/// callbacks. `AddMetaDeclare` therefore needs to know whether it is being
/// emitted for `metadata` (`m`) or `build_user_interface` (`ui_interface`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmitMode {
    Default,
    Metadata,
    Ui,
}

/// Per-function emission context threaded through statement emission.
///
/// Beyond the UI/metadata mode this carries the Rust-specific state needed for
/// C-parity emission:
/// - destination types for `StoreVar`/`StoreTable` coercion (Rust has no
///   implicit conversions),
/// - the `outputs.iter_mut()` cursor used to turn FIR output channel aliases
///   into disjoint mutable borrows.
struct EmitCtx {
    mode: EmitMode,
    /// Known scalar destination types (`self` fields and stack locals).
    var_types: HashMap<String, FirType>,
    /// Known table element types (`self` tables, statics, and channel aliases).
    table_elem_types: HashMap<String, FirType>,
    /// Whether `let mut outputs_iter = outputs.iter_mut();` was emitted.
    outputs_iter_started: bool,
    /// Number of output channels already consumed from `outputs_iter`.
    outputs_taken: usize,
    /// Deterministic Faust C++ UI parameter indices, keyed by state field.
    ui_params: HashMap<String, usize>,
    /// Local bindings written later in their enclosing FIR function.
    mutable_vars: HashSet<String>,
}

impl EmitCtx {
    fn new(mode: EmitMode, base: &StateTypes) -> Self {
        Self {
            mode,
            var_types: base.var_types.clone(),
            table_elem_types: base.table_elem_types.clone(),
            outputs_iter_started: false,
            outputs_taken: 0,
            ui_params: HashMap::new(),
            mutable_vars: HashSet::new(),
        }
    }
}

/// Module-level state typing collected once before emission.
///
/// Rust requires explicit coercion at store sites, so the emitter records the
/// declared type of every state field and table up front and clones this base
/// into each function's [`EmitCtx`].
#[derive(Default)]
struct StateTypes {
    var_types: HashMap<String, FirType>,
    table_elem_types: HashMap<String, FirType>,
}

#[must_use]
/// Returns the stable backend identifier.
pub fn backend_id() -> &'static str {
    BACKEND_NAME
}

/// Generates Rust code from a FIR module root.
///
/// The emitter expects a module produced by `transform`'s signal→FIR lowering
/// (`compile_signals_to_fir_fastlane`). It emits a single Rust source unit
/// containing:
/// - static tables,
/// - a `pub struct` DSP state container with a `new()` constructor,
/// - Faust lifecycle methods (`init`, `class_init`, `instance_init`, ...),
/// - `build_user_interface` and `compute`,
/// - helper functions.
///
/// The generated unit is structurally aligned with `faust -lang rust` but is
/// not intended to be byte-for-byte identical. Host `Meta`/`UI` traits are
/// expected from the surrounding architecture, mirroring the other module-first
/// backends.
///
/// # Errors
/// Returns [`CodegenError`] if the root is not a FIR module or if the module
/// contains unsupported FIR nodes for the current Rust emitter slice.
pub fn generate_rust_module(
    store: &FirStore,
    module: FirId,
    options: &RustOptions,
) -> Result<String, CodegenError> {
    fir::on_compile_stack(|| generate_rust_module_step(store, module, options))
}

fn generate_rust_module_step(
    store: &FirStore,
    module: FirId,
    options: &RustOptions,
) -> Result<String, CodegenError> {
    let module = decode_module(store, module)?;
    let class_name = options.class_name.as_deref().unwrap_or("mydsp").to_owned();
    let functions = collect_defined_functions(store, module.functions)?;
    let struct_inits = collect_struct_initializers(store, module.dsp_struct, module.globals)?;
    let table_inits = collect_table_initializers(store, module.dsp_struct, module.globals)?;
    let state_types = collect_state_types(
        store,
        &[module.dsp_struct, module.globals, module.static_decls],
    );
    let state_sections = [module.dsp_struct, module.globals];
    let ui_stats = functions
        .iter()
        .find(|function| function.name == "buildUserInterface")
        .and_then(|function| function.body)
        .map_or_else(UiStats::default, |body| collect_ui_stats(store, body));

    // Runtime-filled tables live behind a lock; every body that touches one
    // binds a guard first (see `locked_table_names`).
    let locked = locked_table_names(store, module.static_decls);

    let mut out = String::new();
    emit_rust_header(&mut out, options);
    emit_sub_modules(store, &mut out, options, &locked, module.sub_modules)?;
    emit_static_tables(store, &mut out, options, module.static_decls)?;
    emit_struct_definition(
        store,
        &mut out,
        &class_name,
        module.dsp_struct,
        module.globals,
    )?;
    let _ = writeln!(
        out,
        "pub const FAUST_INPUTS: usize = {};",
        module.num_inputs
    );
    let _ = writeln!(
        out,
        "pub const FAUST_OUTPUTS: usize = {};",
        module.num_outputs
    );
    let _ = writeln!(
        out,
        "pub const FAUST_ACTIVES: usize = {};",
        ui_stats.actives
    );
    let _ = writeln!(
        out,
        "pub const FAUST_PASSIVES: usize = {};",
        ui_stats.passives
    );
    let _ = writeln!(out);
    emit_rust_api(
        store,
        &mut out,
        RustApiEmitInput {
            options,
            locked: &locked,
            class_name: &class_name,
            declared_functions: &functions,
            struct_inits: &struct_inits,
            table_inits: &table_inits,
            state_types: &state_types,
            state_sections,
        },
    )?;
    Ok(out)
}

/// Emits the Rust prologue shared by every generated source unit.
///
/// The `FaustFloat` alias plays the role of the C `FAUSTFLOAT` macro. The
/// `remainder_*` and `rint_*` helpers mirror the C++ Rust backend's libm
/// bridge: native targets call the platform C library, while Wasm uses the
/// generated crate's `libm` dependency. Rust `std` has no C99 `remainder`
/// equivalent, and `rint` must preserve the C library's rounding-mode
/// semantics rather than using Rust's fixed ties-to-even operation.
fn emit_rust_header(out: &mut String, options: &RustOptions) {
    // Upstream's banner, as for c and cpp.
    let name = options
        .metadata_name
        .as_deref()
        .or(options.class_name.as_deref())
        .unwrap_or("mydsp");
    crate::backends::literals::faust_banner(
        out,
        Some(name),
        &options.metadata_entries,
        options
            .compile_options
            .as_deref()
            .unwrap_or(match options.faust_float_type {
                RustRealType::Float32 => "-lang rust -single",
                RustRealType::Float64 => "-lang rust -double",
            }),
    );
    let _ = writeln!(out);
    let _ = writeln!(out);

    match options.faust_float_type {
        RustRealType::Float32 => {
            let _ = writeln!(out, "#[cfg(not(target_arch = \"wasm32\"))]");
            let _ = writeln!(out, "mod ffi {{");
            let _ = writeln!(out, "    use core::ffi::c_float;");
            // powprim.hh's integer-power path uses double rint even in a
            // single-precision DSP. The surrounding F32/F64 API is unchanged.
            let _ = writeln!(out, "    use core::ffi::c_double;");
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "    #[cfg_attr(not(target_os = \"windows\"), link(name = \"m\"))]"
            );
            let _ = writeln!(out, "    unsafe extern \"C\" {{");
            let _ = writeln!(
                out,
                "        pub fn remainderf(from: c_float, to: c_float) -> c_float;"
            );
            let _ = writeln!(out, "        pub fn rintf(val: c_float) -> c_float;");
            let _ = writeln!(out, "        pub fn rint(val: c_double) -> c_double;");
            let _ = writeln!(out, "    }}");
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
            let _ = writeln!(out, "fn remainder_f32(from: f32, to: f32) -> f32 {{");
            let _ = writeln!(out, "    #[cfg(not(target_arch = \"wasm32\"))]");
            let _ = writeln!(out, "    unsafe {{ ffi::remainderf(from, to) }}");
            let _ = writeln!(
                out,
                "    #[cfg(target_arch = \"wasm32\")]\n    libm::remainderf(from, to)"
            );
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
            let _ = writeln!(out, "fn rint_f32(val: f32) -> f32 {{");
            let _ = writeln!(out, "    #[cfg(not(target_arch = \"wasm32\"))]");
            let _ = writeln!(out, "    unsafe {{ ffi::rintf(val) }}");
            let _ = writeln!(
                out,
                "    #[cfg(target_arch = \"wasm32\")]\n    libm::rintf(val)"
            );
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
            let _ = writeln!(out, "fn rint_f64(val: f64) -> f64 {{");
            let _ = writeln!(out, "    #[cfg(not(target_arch = \"wasm32\"))]");
            let _ = writeln!(out, "    unsafe {{ ffi::rint(val) }}");
            let _ = writeln!(
                out,
                "    #[cfg(target_arch = \"wasm32\")]\n    libm::rint(val)"
            );
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
        }
        RustRealType::Float64 => {
            let _ = writeln!(out, "#[cfg(not(target_arch = \"wasm32\"))]");
            let _ = writeln!(out, "mod ffi {{");
            let _ = writeln!(out, "    use core::ffi::c_double;");
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "    #[cfg_attr(not(target_os = \"windows\"), link(name = \"m\"))]"
            );
            let _ = writeln!(out, "    unsafe extern \"C\" {{");
            let _ = writeln!(
                out,
                "        pub fn remainder(from: c_double, to: c_double) -> c_double;"
            );
            let _ = writeln!(out, "        pub fn rint(val: c_double) -> c_double;");
            let _ = writeln!(out, "    }}");
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
            let _ = writeln!(out, "fn remainder_f64(from: f64, to: f64) -> f64 {{");
            let _ = writeln!(out, "    #[cfg(not(target_arch = \"wasm32\"))]");
            let _ = writeln!(out, "    unsafe {{ ffi::remainder(from, to) }}");
            let _ = writeln!(
                out,
                "    #[cfg(target_arch = \"wasm32\")]\n    libm::remainder(from, to)"
            );
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
            let _ = writeln!(out, "fn rint_f64(val: f64) -> f64 {{");
            let _ = writeln!(out, "    #[cfg(not(target_arch = \"wasm32\"))]");
            let _ = writeln!(out, "    unsafe {{ ffi::rint(val) }}");
            let _ = writeln!(
                out,
                "    #[cfg(target_arch = \"wasm32\")]\n    libm::rint(val)"
            );
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
        }
    }
}

/// Emits the DSP state `pub struct` definition and derives nothing.
///
/// FIR state is split between `dsp_struct` and `globals`; both sections become
/// fields on the Rust struct because generated single-unit Rust has no direct
/// equivalent of C++ class statics. If the FIR module omits `fSampleRate`, the
/// backend adds it to preserve the canonical Faust lifecycle API.
fn emit_struct_definition(
    store: &FirStore,
    out: &mut String,
    class_name: &str,
    dsp_struct: FirId,
    globals: FirId,
) -> Result<(), CodegenError> {
    let has_sample_rate_field = block_declares_var(store, dsp_struct, "fSampleRate")
        || block_declares_var(store, globals, "fSampleRate");

    let _ = writeln!(out, "#[repr(C)]");
    let _ = writeln!(out, "pub struct {class_name} {{");
    emit_struct_fields(store, out, dsp_struct)?;
    emit_struct_fields(store, out, globals)?;
    if !has_sample_rate_field {
        let _ = writeln!(out, "    fSampleRate: i32,");
    }
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    Ok(())
}

/// Emits typed Rust fields for one FIR declaration block.
///
/// Scalar variables become `name: Type`; mutable tables become
/// `name: [Type; N]`. Other FIR declaration forms are ignored here because they
/// belong to function/static sections, not DSP state storage.
fn emit_struct_fields(
    store: &FirStore,
    out: &mut String,
    block_id: FirId,
) -> Result<(), CodegenError> {
    let items = section_items("struct", block_id, store)?;
    for item in items {
        match match_fir(store, item) {
            // A foreign variable (`fvariable`) is a host symbol, not state.
            FirMatch::DeclareVar {
                access: AccessType::Global,
                ..
            } => {}
            FirMatch::DeclareVar { name, typ, .. } => {
                let _ = writeln!(out, "    {name}: {},", emit_type(&typ));
            }
            FirMatch::DeclareTable {
                name,
                elem_type,
                values,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "    {name}: [{}; {}],",
                    emit_type(&elem_type),
                    values.len()
                );
            }
            _ => {}
        }
    }
    Ok(())
}

/// Aggregated inputs needed to synthesize the public Rust DSP API.
///
/// `generate_rust_module` collects these views once, then passes borrowed
/// slices into the API emitter. This keeps the rendering phase deterministic:
/// canonical FIR functions, scalar resets, and table resets are all replayed in
/// the order discovered from the FIR module rather than re-scanning sections in
/// several independent helpers.
struct RustApiEmitInput<'a> {
    options: &'a RustOptions,
    /// Effective Rust DSP struct name.
    class_name: &'a str,
    /// Body-bearing function declarations collected from the module.
    declared_functions: &'a [DeclareFunView],
    /// Scalar state initializers for `new()` and synthesized reset paths.
    struct_inits: &'a [StructInit],
    /// Mutable state table initializers for synthesized reset paths.
    table_inits: &'a [TableInit],
    /// Module-level state typing for store-site coercion.
    state_types: &'a StateTypes,
    /// Raw `dsp_struct`/`globals` section ids re-walked by the constructor.
    state_sections: [FirId; 2],
    /// Runtime-filled tables, which live behind a lock (see
    /// [`locked_table_names`]).
    locked: &'a BTreeSet<String>,
}

/// Emits the public Faust-style Rust API around the lowered FIR bodies.
///
/// Canonical body-bearing FIR functions are replayed when present. Missing
/// lifecycle callbacks are synthesized using the same ordering as C++ Faust:
/// `instance_constants`, `instance_reset_user_interface`, then
/// `instance_clear` inside `instance_init`, and `class_init` before
/// `instance_init` inside `init`.
///
/// This function is intentionally the only place that knows the Faust public
/// method names and their Rust signatures. Lower-level statement/value helpers
/// only emit generic FIR syntax and do not make lifecycle policy decisions.
fn emit_rust_api(
    store: &FirStore,
    out: &mut String,
    spec: RustApiEmitInput<'_>,
) -> Result<(), CodegenError> {
    let RustApiEmitInput {
        options,
        locked,
        class_name,
        declared_functions,
        struct_inits,
        table_inits,
        state_types,
        state_sections,
    } = spec;

    let _ = writeln!(out, "impl {class_name} {{");

    emit_constructor(store, out, options, class_name, state_sections)?;

    if let Some(f) = declared_functions.iter().find(|f| f.name == "metadata") {
        emit_named_method(store, out, options, locked, state_types, f)?;
    } else {
        let _ = writeln!(out, "    pub fn metadata(&self, m: &mut dyn Meta) {{");
        emit_compilation_metadata(out, options);
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "    pub fn get_sample_rate(&self) -> i32 {{");
    let _ = writeln!(out, "        self.fSampleRate");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);
    let _ = writeln!(out, "    pub fn get_num_inputs(&self) -> i32 {{");
    let _ = writeln!(out, "        FAUST_INPUTS as i32");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);
    let _ = writeln!(out, "    pub fn get_num_outputs(&self) -> i32 {{");
    let _ = writeln!(out, "        FAUST_OUTPUTS as i32");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(out, "    pub fn class_init(sample_rate: i32) {{");
    if let Some(f) = declared_functions.iter().find(|f| f.name == "staticInit")
        && let Some(body) = f.body
    {
        // Filling a table needs exclusive access; reading it later only needs
        // a shared one.
        let tables = locked_tables_used(store, body, locked);
        emit_table_guards(out, &tables, 2, true);
        emit_block(
            store,
            out,
            options,
            locked,
            body,
            2,
            &mut EmitCtx::new(EmitMode::Default, state_types),
        )?;
    }
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    if let Some(f) = declared_functions
        .iter()
        .find(|f| f.name == "instanceConstants")
    {
        emit_named_method(store, out, options, locked, state_types, f)?;
    } else {
        let _ = writeln!(
            out,
            "    pub fn instance_constants(&mut self, sample_rate: i32) {{"
        );
        let _ = writeln!(out, "        self.fSampleRate = sample_rate;");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
    }

    if let Some(f) = declared_functions
        .iter()
        .find(|f| f.name == "instanceResetUserInterface")
    {
        emit_named_method(store, out, options, locked, state_types, f)?;
    } else {
        let _ = writeln!(out, "    pub fn instance_reset_params(&mut self) {{");
        for init in struct_inits {
            let value = emit_value(store, options, locked, init.init)?;
            let value = coerce_rendered(store, &init.typ, init.init, &value);
            let _ = writeln!(out, "        self.{} = {value};", init.name);
        }
        for init in table_inits {
            for (index, value_id) in init.values.iter().copied().enumerate() {
                let value = emit_value(store, options, locked, value_id)?;
                let value = coerce_rendered(store, &init.elem_type, value_id, &value);
                let _ = writeln!(out, "        self.{}[{index}] = {value};", init.name);
            }
        }
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
    }

    if let Some(f) = declared_functions
        .iter()
        .find(|f| f.name == "instanceClear")
    {
        emit_named_method(store, out, options, locked, state_types, f)?;
    } else {
        let _ = writeln!(out, "    pub fn instance_clear(&mut self) {{");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
    }

    let _ = writeln!(
        out,
        "    pub fn instance_init(&mut self, sample_rate: i32) {{"
    );
    let _ = writeln!(out, "        self.instance_constants(sample_rate);");
    let _ = writeln!(out, "        self.instance_reset_params();");
    let _ = writeln!(out, "        self.instance_clear();");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    let _ = writeln!(out, "    pub fn init(&mut self, sample_rate: i32) {{");
    let _ = writeln!(out, "        Self::class_init(sample_rate);");
    let _ = writeln!(out, "        self.instance_init(sample_rate);");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);

    if let Some(f) = declared_functions
        .iter()
        .find(|f| f.name == "buildUserInterface")
    {
        let _ = writeln!(
            out,
            "    pub fn build_user_interface(&self, ui_interface: &mut dyn UI<FaustFloat>) {{"
        );
        let _ = writeln!(
            out,
            "        Self::build_user_interface_static(ui_interface);"
        );
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
        emit_named_method(store, out, options, locked, state_types, f)?;
    } else {
        let _ = writeln!(
            out,
            "    pub fn build_user_interface(&self, ui_interface: &mut dyn UI<FaustFloat>) {{"
        );
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "    pub fn build_user_interface_static(ui_interface: &mut dyn UI<FaustFloat>) {{"
        );
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
    }

    let ui_stats = declared_functions
        .iter()
        .find(|f| f.name == "buildUserInterface")
        .and_then(|f| f.body)
        .map_or_else(UiStats::default, |body| collect_ui_stats(store, body));
    emit_parameter_accessors(out, &ui_stats.params, &ui_stats.soundfile_vars);

    // Execution entry points precede the canonical compute (§2.3).
    if let Some(f) = declared_functions.iter().find(|f| f.name == "control") {
        emit_named_method(store, out, options, locked, state_types, f)?;
    }
    if let Some(f) = declared_functions.iter().find(|f| f.name == "frame") {
        emit_named_method(store, out, options, locked, state_types, f)?;
    }
    if let Some(f) = declared_functions.iter().find(|f| f.name == "compute") {
        emit_named_method(store, out, options, locked, state_types, f)?;
    } else {
        let _ = writeln!(
            out,
            "    pub fn compute(&mut self, count: usize, inputs: &[impl AsRef<[FaustFloat]>], outputs: &mut [impl AsMut<[FaustFloat]>]) {{"
        );
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "}}");

    let has_execution_entry_point = declared_functions
        .iter()
        .any(|f| matches!(f.name.as_str(), "control" | "frame"));
    emit_faust_dsp_trait_impl(out, class_name, has_execution_entry_point);

    for f in declared_functions {
        if crate::backends::is_lifecycle_function(&f.name) {
            continue;
        }
        let _ = writeln!(out);
        emit_helper_function(store, out, options, locked, state_types, f)?;
    }

    Ok(())
}

/// Emits the `new()` constructor with every field explicitly initialized.
///
/// Rust struct literals must name every field, so this constructor covers all
/// scalar/table declarations from both state sections plus the synthesized
/// `fSampleRate` when FIR does not declare it. Explicit FIR initializers are
/// honored; otherwise a typed neutral value is synthesized.
fn emit_constructor(
    store: &FirStore,
    out: &mut String,
    _options: &RustOptions,
    class_name: &str,
    state_sections: [FirId; 2],
) -> Result<(), CodegenError> {
    let _ = writeln!(out, "    pub fn new() -> {class_name} {{");
    let _ = writeln!(out, "        {class_name} {{");
    let mut has_sample_rate_field = false;
    // The constructor re-walks the raw state sections (rather than the
    // collected initializer views) so uninitialized fields still receive a
    // typed default in declaration order.
    for section in state_sections {
        let FirMatch::Block(items) = match_fir(store, section) else {
            continue;
        };
        for item in items {
            match match_fir(store, item) {
                FirMatch::DeclareVar {
                    access: AccessType::Global,
                    ..
                } => {}
                FirMatch::DeclareVar {
                    name, typ, init, ..
                } => {
                    if name == "fSampleRate" {
                        has_sample_rate_field = true;
                    }
                    // Faust C++ constructors zero fields; UI and lifecycle
                    // bodies apply declared initial values in instance_init.
                    let _ = init;
                    let value = zero_value(&typ);
                    let _ = writeln!(out, "            {name}: {value},");
                }
                FirMatch::DeclareTable {
                    name,
                    elem_type,
                    values,
                    ..
                } => {
                    let _ = writeln!(
                        out,
                        "            {name}: [{}; {}],",
                        zero_value(&elem_type),
                        values.len()
                    );
                }
                _ => {}
            }
        }
    }
    if !has_sample_rate_field {
        let _ = writeln!(out, "            fSampleRate: 0,");
    }
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);
    Ok(())
}

/// Emits the C++ Faust Rust backend's index-based UI parameter accessors.
fn emit_parameter_accessors(
    out: &mut String,
    params: &HashMap<String, usize>,
    soundfile_vars: &HashSet<String>,
) {
    let mut entries = params.iter().collect::<Vec<_>>();
    entries.sort_by_key(|(_, index)| **index);
    let _ = writeln!(
        out,
        "    pub fn get_param(&self, param: ParamIndex) -> Option<FaustFloat> {{"
    );
    let _ = writeln!(out, "        match param.0 {{");
    for (name, index) in &entries {
        if soundfile_vars.contains(*name) {
            continue;
        }
        let _ = writeln!(out, "            {index} => Some(self.{name}),");
    }
    let _ = writeln!(out, "            _ => None,");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "    pub fn set_param(&mut self, param: ParamIndex, value: FaustFloat) {{"
    );
    let _ = writeln!(out, "        match param.0 {{");
    for (name, index) in &entries {
        if soundfile_vars.contains(*name) {
            continue;
        }
        let _ = writeln!(out, "            {index} => {{ self.{name} = value }},");
    }
    let _ = writeln!(out, "            _ => {{}},");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);
}

/// Emits the `FaustDsp` adapter contract used by the C++ Faust Rust architectures.
fn emit_faust_dsp_trait_impl(out: &mut String, class_name: &str, has_execution_entry_point: bool) {
    if has_execution_entry_point {
        // Keep this explanation in execution-option output: readers commonly
        // inspect the adapter first and could otherwise mistake the
        // intentionally inherent entry points for missing trait methods.
        let _ = writeln!(
            out,
            "// `FaustDsp` keeps the legacy block-processing contract. With `-ec` and/or `-os`,"
        );
        let _ = writeln!(
            out,
            "// `control()` and `frame()` are public inherent methods on `{class_name}`, intentionally not trait methods."
        );
    }
    let _ = writeln!(out, "impl FaustDsp for {class_name} {{");
    let _ = writeln!(out, "    type T = FaustFloat;");
    // Every `FaustDsp` trait method has a fixed signature that just forwards
    // to the identically-named inherent method emitted by `emit_rust_api`.
    const TRAIT_METHOD_FORWARDS: &[&str] = &[
        "fn new() -> Self where Self: Sized { Self::new() }",
        "fn metadata(&self, m: &mut dyn Meta) { self.metadata(m) }",
        "fn get_sample_rate(&self) -> i32 { self.get_sample_rate() }",
        "fn get_num_inputs(&self) -> i32 { self.get_num_inputs() }",
        "fn get_num_outputs(&self) -> i32 { self.get_num_outputs() }",
        "fn class_init(sample_rate: i32) where Self: Sized { Self::class_init(sample_rate); }",
        "fn instance_reset_params(&mut self) { self.instance_reset_params() }",
        "fn instance_clear(&mut self) { self.instance_clear() }",
        "fn instance_constants(&mut self, sample_rate: i32) { self.instance_constants(sample_rate) }",
        "fn instance_init(&mut self, sample_rate: i32) { self.instance_init(sample_rate) }",
        "fn init(&mut self, sample_rate: i32) { self.init(sample_rate) }",
        "fn build_user_interface(&self, ui: &mut dyn UI<Self::T>) { self.build_user_interface(ui) }",
        "fn build_user_interface_static(ui: &mut dyn UI<Self::T>) where Self: Sized { Self::build_user_interface_static(ui); }",
        "fn get_param(&self, param: ParamIndex) -> Option<Self::T> { self.get_param(param) }",
        "fn set_param(&mut self, param: ParamIndex, value: Self::T) { self.set_param(param, value) }",
        "fn compute(&mut self, count: i32, inputs: &[&[Self::T]], outputs: &mut [&mut [Self::T]]) { self.compute(usize::try_from(count).expect(\"DSP block length must be non-negative\"), inputs, outputs) }",
    ];
    for method in TRAIT_METHOD_FORWARDS {
        let _ = writeln!(out, "    {method}");
    }
    let _ = writeln!(out, "}}");
}

/// Emits one canonical DSP API function from its FIR body.
///
/// The canonical Faust function signatures are validated before textual
/// emission. This catches corrupted or non-canonical module shapes at the
/// backend boundary rather than producing Rust with a mismatched lifecycle
/// method.
///
/// `instance_constants` has one extra policy hook: if the FIR body does not
/// store `fSampleRate`, the emitter writes `self.fSampleRate = sample_rate;`
/// before replaying the body. This mirrors the C/C++ lifecycle invariant used
/// by the other module-first backends.
fn emit_named_method(
    store: &FirStore,
    out: &mut String,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    state_types: &StateTypes,
    decl: &DeclareFunView,
) -> Result<(), CodegenError> {
    faust_api::validate_canonical_dsp_api_signature(&decl.name, &decl.typ, &decl.named_args)
        .map_err(|msg| CodegenError::new(CodegenErrorCode::InvalidModuleSection, msg))?;
    let signature = match decl.name.as_str() {
        "metadata" => "pub fn metadata(&self, m: &mut dyn Meta)".to_owned(),
        "instanceConstants" => {
            "pub fn instance_constants(&mut self, sample_rate: i32)".to_owned()
        }
        "instanceResetUserInterface" => {
            "pub fn instance_reset_params(&mut self)".to_owned()
        }
        "instanceClear" => "pub fn instance_clear(&mut self)".to_owned(),
        "buildUserInterface" => {
            "pub fn build_user_interface_static(ui_interface: &mut dyn UI<FaustFloat>)".to_owned()
        }
        "compute" => {
            "pub fn compute(&mut self, count: usize, inputs: &[impl AsRef<[FaustFloat]>], outputs: &mut [impl AsMut<[FaustFloat]>])"
                .to_owned()
        }
        // Execution-options port §5.2 / D3: public inherent methods; the
        // host-facing FaustDsp trait stays unchanged. `frame` takes flat
        // channel slices — the `adapted` counterpart of the reference's
        // `&[&FaustFloat]` shape, consistent with this backend's existing
        // AsRef/AsMut block-compute adaptation.
        "control" => "pub fn control(&mut self)".to_owned(),
        "frame" => {
            "pub fn frame(&mut self, inputs: &[FaustFloat], outputs: &mut [FaustFloat])".to_owned()
        }
        other => format!("pub fn {other}(&mut self)"),
    };
    let body = decl
        .body
        .expect("emit_named_method called with prototype-only DeclareFunView");
    let empty_compute = decl.name == "compute"
        && matches!(match_fir(store, body), FirMatch::Block(ref stmts) if stmts.is_empty());
    if empty_compute {
        // One-sample mode (§2.3): the canonical block compute is kept but
        // emitted empty and never delegates to `frame`. Underscore the
        // parameters so the generated source compiles warning-free.
        let _ = writeln!(
            out,
            "    pub fn compute(&mut self, _count: usize, _inputs: &[impl AsRef<[FaustFloat]>], _outputs: &mut [impl AsMut<[FaustFloat]>]) {{"
        );
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
        return Ok(());
    }
    if decl.name == "compute" {
        // Vector transport temporaries retain explicit neutral initializers so
        // every legal FIR control-flow path has a value. In common vector
        // loops the first assignment dominates every read, which Rust reports
        // as an unused initial assignment although it is intentional in the
        // generic emitted shape.
        let _ = writeln!(out, "    #[allow(unused_assignments)]");
    }
    let _ = writeln!(out, "    {signature} {{");
    if decl.name == "compute" {
        // The public Rust API uses `usize` for slice lengths, while canonical
        // FIR retains Faust's `i32` `count` argument. Shadow at the boundary so
        // vector loop variables and every FIR arithmetic expression keep their
        // C/C++ integer type instead of mixing `usize` with `i32`.
        let _ = writeln!(
            out,
            "        let count: i32 = i32::try_from(count).expect(\"DSP block length exceeds i32::MAX\");"
        );
    }
    if decl.name == "instanceConstants" && !block_stores_var(store, body, "fSampleRate") {
        let _ = writeln!(out, "        self.fSampleRate = sample_rate;");
    }
    if decl.name == "metadata" && is_empty_block(store, body) {
        // Absent and empty are the same request, as in c, cpp and julia.
        emit_compilation_metadata(out, options);
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out);
        return Ok(());
    }
    let mode = match decl.name.as_str() {
        "metadata" => EmitMode::Metadata,
        "buildUserInterface" => EmitMode::Ui,
        _ => EmitMode::Default,
    };
    let mut ctx = EmitCtx::new(mode, state_types);
    ctx.mutable_vars = collect_mutable_local_vars(store, body);
    if mode == EmitMode::Ui {
        ctx.ui_params = collect_ui_params(store, body);
    }
    // A body that reads a runtime-filled table needs a shared guard bound
    // before its statements; `emit_var_ref_with_locks` then indexes the guard.
    let tables = locked_tables_used(store, body, locked);
    emit_table_guards(out, &tables, 2, false);
    emit_block(store, out, options, locked, body, 2, &mut ctx)?;
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);
    Ok(())
}

/// Writes the compilation metadata (`filename`, `name`, the options'
/// entries) as `m.declare` lines, in the order c, cpp and julia replay it.
fn emit_compilation_metadata(out: &mut String, options: &RustOptions) {
    let class_name = options.class_name.as_deref().unwrap_or("mydsp");
    let filename = options
        .metadata_filename
        .clone()
        .unwrap_or_else(|| format!("{class_name}.dsp"));
    let name = options
        .metadata_name
        .clone()
        .unwrap_or_else(|| class_name.to_owned());
    for (key, value) in crate::backends::c_family::ordered_compilation_metadata(
        &options.metadata_entries,
        filename,
        name,
    ) {
        let _ = writeln!(
            out,
            "        m.declare({}, {});",
            rust_string_literal(&key),
            rust_string_literal(&value)
        );
    }
}

/// Emits a non-canonical helper function declared in the FIR functions block.
///
/// Helper functions keep their FIR argument names/types when available. They
/// are emitted after the DSP `impl` block, matching the current C/C++
/// fast-lane structure closely enough for structural parity tests.
fn emit_helper_function(
    store: &FirStore,
    out: &mut String,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    state_types: &StateTypes,
    decl: &DeclareFunView,
) -> Result<(), CodegenError> {
    let body = decl
        .body
        .expect("emit_helper_function called with prototype-only DeclareFunView");
    let (params, ret) = match &decl.typ {
        FirType::Fun { args, ret } => {
            let rendered = args
                .iter()
                .enumerate()
                .map(|(index, arg_type)| {
                    let name = decl
                        .named_args
                        .get(index)
                        .map_or_else(|| format!("arg{index}"), |named| named.name.clone());
                    format!("{name}: {}", emit_type(arg_type))
                })
                .collect::<Vec<_>>()
                .join(", ");
            (rendered, ret.as_ref().clone())
        }
        other => (String::new(), other.clone()),
    };
    let _ = writeln!(
        out,
        "#[allow(non_snake_case, dead_code, unused_variables, unused_mut, unused_parens, unused_assignments, clippy::all)]"
    );
    if matches!(ret, FirType::Void) {
        let _ = writeln!(out, "fn {}({params}) {{", decl.name);
    } else {
        let _ = writeln!(out, "fn {}({params}) -> {} {{", decl.name, emit_type(&ret));
    }
    let mut ctx = EmitCtx::new(EmitMode::Default, state_types);
    emit_block(store, out, options, locked, body, 1, &mut ctx)?;
    let _ = writeln!(out, "}}");
    Ok(())
}

/// UI facts derived from the FIR `buildUserInterface` instruction tree.
///
/// This intentionally keeps widget *occurrences* separate from parameter
/// indices.  In Faust C++, `FAUST_ACTIVES`/`FAUST_PASSIVES` count every UI
/// instruction, while `UserInterfaceParameterMapping` assigns one `ParamIndex`
/// per distinct zone (including a zone first encountered by `declare`).
#[derive(Default)]
struct UiStats {
    params: HashMap<String, usize>,
    soundfile_vars: HashSet<String>,
    actives: usize,
    passives: usize,
}

/// Collects UI constants and field indices in the same source-order convention
/// as Faust C++ `InstructionsCompiler::generateWidgetCode` and
/// `UserInterfaceParameterMapping`.
fn collect_ui_stats(store: &FirStore, root: FirId) -> UiStats {
    fn insert_param(params: &mut HashMap<String, usize>, var: String) {
        let next = params.len();
        params.entry(var).or_insert(next);
    }

    fn visit(store: &FirStore, node: FirId, stats: &mut UiStats) {
        match match_fir(store, node) {
            FirMatch::Block(items) => {
                for item in items {
                    visit(store, item, stats);
                }
            }
            FirMatch::AddMetaDeclare { var, .. } if var != "0" => {
                insert_param(&mut stats.params, var);
            }
            FirMatch::AddButton { var, .. } | FirMatch::AddSlider { var, .. } => {
                stats.actives += 1;
                insert_param(&mut stats.params, var);
            }
            FirMatch::AddBargraph { var, .. } => {
                stats.passives += 1;
                insert_param(&mut stats.params, var);
            }
            FirMatch::AddSoundfile { var, .. } => {
                // `InstructionsCompiler::generateWidgetCode` includes soundfiles
                // in the active-widget total.  The C++ Rust architecture itself
                // does not implement soundfile UI, but retaining the count keeps
                // this generated constant faithful for FIR that contains one.
                stats.actives += 1;
                stats.soundfile_vars.insert(var.clone());
                insert_param(&mut stats.params, var);
            }
            FirMatch::If {
                then_block,
                else_block,
                ..
            } => {
                visit(store, then_block, stats);
                if let Some(else_block) = else_block {
                    visit(store, else_block, stats);
                }
            }
            FirMatch::Control { stmt, .. } => visit(store, stmt, stats),
            FirMatch::Switch { cases, default, .. } => {
                for (_, block) in cases {
                    visit(store, block, stats);
                }
                if let Some(default) = default {
                    visit(store, default, stats);
                }
            }
            _ => {}
        }
    }

    let mut stats = UiStats::default();
    visit(store, root, &mut stats);
    stats
}

fn collect_ui_params(store: &FirStore, root: FirId) -> HashMap<String, usize> {
    collect_ui_stats(store, root).params
}

/// The parameter index of the UI zone `var`.
///
/// Every widget of the body is numbered before it is emitted, so a zone with
/// no index is an internal inconsistency. It used to fall back to index 0,
/// which silently bound the widget to the first parameter.
fn ui_param(ctx: &EmitCtx, var: &str, stmt: FirId) -> Result<usize, CodegenError> {
    ctx.ui_params.get(var).copied().ok_or_else(|| {
        CodegenError::new(
            CodegenErrorCode::InvalidModuleSection,
            format!("UI zone `{var}` is not a parameter of buildUserInterface"),
        )
        .at_node(stmt)
    })
}

/// Finds stack/local variables that are assigned after declaration.
///
/// Faust C++ emits mutable locals indiscriminately.  Rust only needs `mut`
/// when a later `StoreVar` or `StoreTable` targets the same non-struct binding;
/// keeping this prepass local to one FIR function removes `unused_mut`
/// diagnostics without changing evaluation order or storage semantics.
fn collect_mutable_local_vars(store: &FirStore, root: FirId) -> HashSet<String> {
    fn visit(store: &FirStore, node: FirId, vars: &mut HashSet<String>) {
        match match_fir(store, node) {
            FirMatch::Block(items) => {
                for item in items {
                    visit(store, item, vars);
                }
            }
            FirMatch::StoreVar { name, access, .. }
                if !matches!(access, AccessType::Struct | AccessType::Static) =>
            {
                vars.insert(name);
            }
            FirMatch::StoreTable { name, access, .. }
                if !matches!(access, AccessType::Struct | AccessType::Static) =>
            {
                vars.insert(name);
            }
            FirMatch::If {
                then_block,
                else_block,
                ..
            } => {
                visit(store, then_block, vars);
                if let Some(else_block) = else_block {
                    visit(store, else_block, vars);
                }
            }
            FirMatch::Control { stmt, .. } => visit(store, stmt, vars),
            FirMatch::Switch { cases, default, .. } => {
                for (_, block) in cases {
                    visit(store, block, vars);
                }
                if let Some(default) = default {
                    visit(store, default, vars);
                }
            }
            FirMatch::ForLoop { init, body, .. } => {
                visit(store, init, vars);
                visit(store, body, vars);
            }
            FirMatch::WhileLoop { body, .. } => visit(store, body, vars),
            FirMatch::SimpleForLoop { body, .. } => visit(store, body, vars),
            _ => {}
        }
    }

    let mut vars = HashSet::new();
    visit(store, root, &mut vars);
    vars
}

/// Emits every statement in a FIR block under the active emission context.
///
/// The context is threaded through nested control-flow blocks so UI/metadata
/// statements keep the correct receiver and the compute output-channel cursor
/// stays consistent even when aliases appear under nested blocks.
///
/// The function rejects non-block ids with a backend diagnostic rather than
/// treating them as single statements. FIR lowering is expected to wrap
/// function bodies and branch bodies in explicit `Block` nodes.
fn emit_block(
    store: &FirStore,
    out: &mut String,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    block: FirId,
    indent: usize,
    ctx: &mut EmitCtx,
) -> Result<(), CodegenError> {
    let FirMatch::Block(items) = match_fir(store, block) else {
        return Err(unsupported_node("expected block", block, store));
    };
    for stmt in items {
        emit_stmt(store, out, options, locked, stmt, indent, ctx)?;
    }
    Ok(())
}

/// Emits one FIR statement as Rust source.
///
/// Control flow is rendered with native Rust `if`, `while`, `for`, and `match`
/// syntax. General `ForLoop` nodes use a scoped `while` because FIR expresses
/// C-style init/end/step triples, including reverse loops, more directly than
/// Rust ranges. `SimpleForLoop` uses ranges and preserves the zero-based loop
/// variable used by the shared FIR contract.
///
/// FIR channel aliases (`DeclareVar` initialized from `inputs`/`outputs`
/// `FunArgs` tables) are the one Rust-specific rewrite: input aliases copy the
/// shared channel slice, output aliases take the next disjoint mutable borrow
/// from `outputs.iter_mut()`.
fn emit_stmt(
    store: &FirStore,
    out: &mut String,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    stmt: FirId,
    indent: usize,
    ctx: &mut EmitCtx,
) -> Result<(), CodegenError> {
    let tab = "    ".repeat(indent);
    match match_fir(store, stmt) {
        FirMatch::DeclareVar {
            name, typ, init, ..
        } => {
            if let Some(init_id) = init
                && let Some(channel) = decode_io_alias(store, init_id)
            {
                return emit_io_alias(store, out, &tab, &name, channel, ctx);
            }
            if matches!(typ, FirType::Ptr(_)) {
                // Non-channel pointer aliases keep Rust inference; annotating
                // FIR pointer spellings would force a borrow model choice that
                // the initializer already made.
                if let Some(init) = init {
                    // A sub-container is mutated by both of its methods, so its
                    // binding is always mutable regardless of what the FIR
                    // mutability analysis saw.
                    let is_sub_container =
                        matches!(match_fir(store, init), FirMatch::NewDsp { .. });
                    let init = emit_value(store, options, locked, init)?;
                    let mutable = if is_sub_container || ctx.mutable_vars.contains(&name) {
                        "mut "
                    } else {
                        ""
                    };
                    let _ = writeln!(out, "{tab}let {mutable}{name} = {init};");
                } else {
                    return Err(unsupported_node("pointer declaration", stmt, store));
                }
                return Ok(());
            }
            let value = if let Some(init) = init {
                let rendered = emit_value(store, options, locked, init)?;
                coerce_rendered(store, &typ, init, &rendered)
            } else {
                zero_value(&typ)
            };
            ctx.var_types.insert(name.clone(), typ.clone());
            let mutable = if ctx.mutable_vars.contains(&name) {
                "mut "
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "{tab}let {mutable}{name}: {} = {value};",
                emit_type(&typ)
            );
            Ok(())
        }
        FirMatch::DeclareTable {
            name,
            elem_type,
            values,
            ..
        } => {
            let mut rendered = Vec::with_capacity(values.len());
            for value in &values {
                let v = emit_value(store, options, locked, *value)?;
                rendered.push(coerce_rendered(store, &elem_type, *value, &v));
            }
            ctx.table_elem_types.insert(name.clone(), elem_type.clone());
            let _ = writeln!(
                out,
                "{tab}let mut {name}: [{}; {}] = [{}];",
                emit_type(&elem_type),
                values.len(),
                rendered.join(", ")
            );
            Ok(())
        }
        FirMatch::StoreVar {
            name,
            access,
            value,
        } => {
            let rendered = emit_value(store, options, locked, value)?;
            let rendered = if let Some(dest) = ctx.var_types.get(&name).cloned() {
                coerce_rendered(store, &dest, value, &rendered)
            } else {
                rendered
            };
            let target = emit_var_ref_with_locks(&name, access, locked);
            let _ = writeln!(out, "{tab}{target} = {rendered};");
            Ok(())
        }
        FirMatch::StoreTable {
            name,
            access,
            index,
            value,
        } => {
            let index = emit_index_expr(store, options, locked, index)?;
            let rendered = emit_value(store, options, locked, value)?;
            let rendered = if let Some(elem) = ctx.table_elem_types.get(&name).cloned() {
                coerce_rendered(store, &elem, value, &rendered)
            } else {
                rendered
            };
            let target = emit_var_ref_with_locks(&name, access, locked);
            let _ = writeln!(out, "{tab}{target}[{index}] = {rendered};");
            Ok(())
        }
        FirMatch::Drop(value) => {
            // A sub-container entry point is a method on the generator, and a
            // void call is a statement — `let _ = f(x);` would both mis-spell
            // the call and discard nothing.
            if let FirMatch::FunCall {
                ref name,
                ref args,
                typ: FirType::Void,
            } = match_fir(store, value)
                && is_sub_module_method(name)
                && let Some((receiver, rest)) = args.split_first()
            {
                let receiver = emit_value(store, options, locked, *receiver)?;
                let mut rendered = Vec::with_capacity(rest.len());
                for (index, arg) in rest.iter().enumerate() {
                    let text = emit_value(store, options, locked, *arg)?;
                    // The last argument of `fill` is the table itself, passed
                    // as a mutable slice out of its guard.
                    let is_table = name.starts_with("fill") && index + 1 == rest.len();
                    rendered.push(if is_table {
                        format!("{text}.as_mut()")
                    } else {
                        text
                    });
                }
                let method = if name.starts_with("instanceInit") {
                    name.replacen("instanceInit", "instance_init", 1)
                } else {
                    name.clone()
                };
                let _ = writeln!(out, "{tab}{receiver}.{method}({});", rendered.join(", "));
                return Ok(());
            }
            let value = emit_value(store, options, locked, value)?;
            let _ = writeln!(out, "{tab}let _ = {value};");
            Ok(())
        }
        FirMatch::Return(value) => {
            if let Some(value) = value {
                let value = emit_value(store, options, locked, value)?;
                let _ = writeln!(out, "{tab}return {value};");
            } else {
                let _ = writeln!(out, "{tab}return;");
            }
            Ok(())
        }
        FirMatch::Block(_) => emit_block(store, out, options, locked, stmt, indent, ctx),
        FirMatch::If {
            cond,
            then_block,
            else_block,
        } => {
            let cond = emit_cond(store, options, locked, cond)?;
            let _ = writeln!(out, "{tab}if {cond} {{");
            emit_block(store, out, options, locked, then_block, indent + 1, ctx)?;
            if let Some(else_block) = else_block {
                let _ = writeln!(out, "{tab}}} else {{");
                emit_block(store, out, options, locked, else_block, indent + 1, ctx)?;
            }
            let _ = writeln!(out, "{tab}}}");
            Ok(())
        }
        FirMatch::Control { cond, stmt } => {
            let cond = emit_cond(store, options, locked, cond)?;
            let _ = writeln!(out, "{tab}if {cond} {{");
            emit_stmt(store, out, options, locked, stmt, indent + 1, ctx)?;
            let _ = writeln!(out, "{tab}}}");
            Ok(())
        }
        FirMatch::Switch {
            cond,
            ref cases,
            default,
        } => {
            let cond = emit_value(store, options, locked, cond)?;
            let _ = writeln!(out, "{tab}match {cond} {{");
            for (value, block) in cases {
                let _ = writeln!(out, "{tab}    {value} => {{");
                emit_block(store, out, options, locked, *block, indent + 2, ctx)?;
                let _ = writeln!(out, "{tab}    }}");
            }
            let _ = writeln!(out, "{tab}    _ => {{");
            if let Some(default) = default {
                emit_block(store, out, options, locked, default, indent + 2, ctx)?;
            }
            let _ = writeln!(out, "{tab}    }}");
            let _ = writeln!(out, "{tab}}}");
            Ok(())
        }
        FirMatch::ForLoop {
            var,
            init,
            end,
            step,
            body,
            is_reverse,
        } => {
            // init is a DeclareVar(kLoop) per FIR contract; extract its value.
            let init_val =
                if let FirMatch::DeclareVar { init: Some(v), .. } = match_fir(store, init) {
                    emit_value(store, options, locked, v)?
                } else {
                    emit_value(store, options, locked, init)?
                };
            let end = emit_value(store, options, locked, end)?;
            let step = emit_value(store, options, locked, step)?;
            let cmp = if is_reverse { ">" } else { "<" };
            let _ = writeln!(out, "{tab}{{");
            let _ = writeln!(out, "{tab}    let mut {var}: i32 = {init_val};");
            let _ = writeln!(out, "{tab}    while {var} {cmp} {end} {{");
            emit_block(store, out, options, locked, body, indent + 2, ctx)?;
            let _ = writeln!(out, "{tab}        {var} = {var}.wrapping_add({step});");
            let _ = writeln!(out, "{tab}    }}");
            let _ = writeln!(out, "{tab}}}");
            Ok(())
        }
        FirMatch::SimpleForLoop {
            var,
            upper,
            body,
            is_reverse,
        } => {
            let upper = emit_value(store, options, locked, upper)?;
            if is_reverse {
                let _ = writeln!(out, "{tab}for {var} in (0..{upper}).rev() {{");
            } else {
                let _ = writeln!(out, "{tab}for {var} in 0..{upper} {{");
            }
            emit_block(store, out, options, locked, body, indent + 1, ctx)?;
            let _ = writeln!(out, "{tab}}}");
            Ok(())
        }
        FirMatch::WhileLoop { cond, body } => {
            let cond = emit_cond(store, options, locked, cond)?;
            let _ = writeln!(out, "{tab}while {cond} {{");
            emit_block(store, out, options, locked, body, indent + 1, ctx)?;
            let _ = writeln!(out, "{tab}}}");
            Ok(())
        }
        FirMatch::OpenBox { typ, label } => {
            let api = match typ {
                fir::UiBoxType::Vertical => "open_vertical_box",
                fir::UiBoxType::Horizontal => "open_horizontal_box",
                fir::UiBoxType::Tab => "open_tab_box",
            };
            let _ = writeln!(
                out,
                "{tab}ui_interface.{api}({});",
                rust_string_literal(&label)
            );
            Ok(())
        }
        FirMatch::CloseBox => {
            let _ = writeln!(out, "{tab}ui_interface.close_box();");
            Ok(())
        }
        FirMatch::AddButton { typ, label, var } => {
            let api = match typ {
                fir::ButtonType::Button => "add_button",
                fir::ButtonType::Checkbox => "add_check_button",
            };
            let param = ui_param(ctx, &var, stmt)?;
            let _ = writeln!(
                out,
                "{tab}ui_interface.{api}({}, ParamIndex({param}));",
                rust_string_literal(&label),
            );
            Ok(())
        }
        FirMatch::AddSlider {
            typ,
            label,
            var,
            init,
            lo,
            hi,
            step,
        } => {
            let api = match typ {
                fir::SliderType::Horizontal => "add_horizontal_slider",
                fir::SliderType::Vertical => "add_vertical_slider",
                fir::SliderType::NumEntry => "add_num_entry",
            };
            let param = ui_param(ctx, &var, stmt)?;
            let _ = writeln!(
                out,
                "{tab}ui_interface.{api}({}, ParamIndex({param}), {} as FaustFloat, {} as FaustFloat, {} as FaustFloat, {} as FaustFloat);",
                rust_string_literal(&label),
                trim_float(init),
                trim_float(lo),
                trim_float(hi),
                trim_float(step),
            );
            Ok(())
        }
        FirMatch::AddBargraph {
            typ,
            label,
            var,
            lo,
            hi,
        } => {
            let api = match typ {
                fir::BargraphType::Horizontal => "add_horizontal_bargraph",
                fir::BargraphType::Vertical => "add_vertical_bargraph",
            };
            let param = ui_param(ctx, &var, stmt)?;
            let _ = writeln!(
                out,
                "{tab}ui_interface.{api}({}, ParamIndex({param}), {} as FaustFloat, {} as FaustFloat);",
                rust_string_literal(&label),
                trim_float(lo),
                trim_float(hi)
            );
            Ok(())
        }
        FirMatch::AddMetaDeclare { var, key, value } => {
            match ctx.mode {
                EmitMode::Ui => {
                    let zone = if var == "0" {
                        "None".to_owned()
                    } else {
                        let param = ui_param(ctx, &var, stmt)?;
                        format!("Some(ParamIndex({param}))")
                    };
                    let _ = writeln!(
                        out,
                        "{tab}ui_interface.declare({zone}, {}, {});",
                        rust_string_literal(&key),
                        rust_string_literal(&value)
                    );
                }
                EmitMode::Default | EmitMode::Metadata => {
                    let _ = writeln!(
                        out,
                        "{tab}m.declare({}, {});",
                        rust_string_literal(&key),
                        rust_string_literal(&value)
                    );
                }
            }
            Ok(())
        }
        FirMatch::AddSoundfile { label, url, var } => {
            let param = ui_param(ctx, &var, stmt)?;
            let _ = writeln!(
                out,
                "{tab}ui_interface.add_soundfile({}, {}, ParamIndex({param}));",
                rust_string_literal(&label),
                rust_string_literal(&url)
            );
            Ok(())
        }
        FirMatch::NullStatement => {
            let _ = writeln!(out, "{tab}();");
            Ok(())
        }
        FirMatch::Label(label) => {
            let _ = writeln!(out, "{tab}// {label}");
            Ok(())
        }
        _ => Err(unsupported_node("statement", stmt, store)),
    }
}

/// Decodes a `DeclareVar` initializer that aliases one I/O channel.
///
/// Returns the `(is_output, channel)` pair when `init` is a
/// `LoadTable("inputs"|"outputs", FunArgs, <const chan>)` node, which is the
/// canonical FIR shape for C `input0 = inputs[0];` channel aliases.
fn decode_io_alias(store: &FirStore, init: FirId) -> Option<(bool, usize)> {
    if let FirMatch::LoadTable {
        name,
        access: AccessType::FunArgs,
        index,
        ..
    } = match_fir(store, init)
        && matches!(name.as_str(), "inputs" | "outputs")
        && let FirMatch::Int32 { value, .. } = match_fir(store, index)
        && let Ok(channel) = usize::try_from(value)
    {
        return Some((name == "outputs", channel));
    }
    None
}

/// Emits one I/O channel alias with the Rust borrow model.
///
/// Input aliases copy the shared `&[FaustFloat]` slice. Output aliases must be
/// disjoint mutable borrows, so the first one starts an `outputs.iter_mut()`
/// cursor and each alias consumes the next channel (skipping any FIR channel
/// gaps with `nth`). FIR emits aliases in ascending channel order, matching
/// the C++ reference containers.
fn emit_io_alias(
    store: &FirStore,
    out: &mut String,
    tab: &str,
    name: &str,
    channel: (bool, usize),
    ctx: &mut EmitCtx,
) -> Result<(), CodegenError> {
    let _ = store;
    let (is_output, chan) = channel;
    if is_output {
        if chan < ctx.outputs_taken {
            return Err(CodegenError::new(
                CodegenErrorCode::UnsupportedNode,
                format!("output channel alias {name} repeats channel {chan}"),
            ));
        }
        if !ctx.outputs_iter_started {
            let _ = writeln!(out, "{tab}let mut outputs_iter = outputs.iter_mut();");
            ctx.outputs_iter_started = true;
        }
        let skip = chan - ctx.outputs_taken;
        let _ = writeln!(
            out,
            "{tab}let {name} = outputs_iter.nth({skip}).expect(\"missing output channel\").as_mut();"
        );
        ctx.outputs_taken = chan + 1;
    } else {
        let _ = writeln!(out, "{tab}let {name} = inputs[{chan}].as_ref();");
    }
    ctx.table_elem_types
        .insert(name.to_owned(), FirType::FaustFloat);
    Ok(())
}

/// Emits one FIR value expression as a Rust expression.
///
/// FIR math calls are already normalized to backend-agnostic names. This
/// helper applies Rust spelling fixes (associated functions on the concrete
/// float type) and coerces arguments/operands whose FIR type differs from the
/// FIR result type, because Rust has no implicit numeric conversions.
fn emit_value(
    store: &FirStore,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    value: FirId,
) -> Result<String, CodegenError> {
    match match_fir(store, value) {
        FirMatch::Int32 { value, .. } => Ok(format!("{value}i32")),
        FirMatch::Int64 { value, .. } => Ok(format!("{value}i64")),
        FirMatch::Float32 { value, .. } => Ok(real_literal(f64::from(value), "f32")),
        FirMatch::Float64 { value, .. }
        | FirMatch::Quad { value, .. }
        | FirMatch::FixedPoint { value, .. } => Ok(real_literal(value, "f64")),
        FirMatch::Bool { value, .. } => Ok(if value { "true" } else { "false" }.to_owned()),
        FirMatch::NewDsp { name, .. } => Ok(format!("new{name}()")),
        FirMatch::LoadVar { name, access, .. } => {
            Ok(emit_var_ref_with_locks(&name, access, locked))
        }
        FirMatch::LoadVarAddress { name, access, .. } => Ok(format!(
            "&mut {}",
            emit_var_ref_with_locks(&name, access, locked)
        )),
        FirMatch::LoadTable {
            name,
            access,
            index,
            ..
        } => {
            if matches!(access, AccessType::FunArgs) && name == "outputs" {
                return Err(unsupported_node(
                    "direct outputs load outside a channel alias",
                    value,
                    store,
                ));
            }
            let index = emit_index_expr(store, options, locked, index)?;
            if matches!(access, AccessType::FunArgs) && name == "inputs" {
                return Ok(format!("inputs[{index}]"));
            }
            Ok(format!(
                "{}[{index}]",
                emit_var_ref_with_locks(&name, access, locked)
            ))
        }
        FirMatch::TeeVar {
            name,
            access,
            value: inner,
            ..
        } => {
            let inner = emit_value(store, options, locked, inner)?;
            let target = emit_var_ref_with_locks(&name, access, locked);
            Ok(format!("{{ {target} = {inner}; {target} }}"))
        }
        FirMatch::BinOp { op, lhs, rhs, typ } => {
            emit_binop_expr(store, options, locked, op, lhs, rhs, &typ)
        }
        FirMatch::Neg { value: inner, typ } => {
            let rendered = emit_value(store, options, locked, inner)?;
            let rendered = coerce_rendered(store, &typ, inner, &rendered);
            // An integer negation wraps like the other integer operations:
            // `-i32::MIN` panics in a debug build.
            if matches!(typ, FirType::Int32 | FirType::Int64) {
                Ok(format!("({rendered}).wrapping_neg()"))
            } else {
                Ok(format!("(-{rendered})"))
            }
        }
        FirMatch::Cast { typ, value: inner } => {
            let rendered = emit_value(store, options, locked, inner)?;
            Ok(cast_rendered(
                &typ,
                value_type(store, inner).as_ref(),
                &rendered,
            ))
        }
        FirMatch::Bitcast { typ, value: inner } => {
            let rendered = emit_value(store, options, locked, inner)?;
            emit_bitcast(store, &typ, inner, &rendered)
        }
        FirMatch::Select2 {
            cond,
            then_value,
            else_value,
            typ,
        } => {
            let cond = emit_cond(store, options, locked, cond)?;
            let then_rendered = emit_value(store, options, locked, then_value)?;
            let then_rendered = coerce_rendered(store, &typ, then_value, &then_rendered);
            let else_rendered = emit_value(store, options, locked, else_value)?;
            let else_rendered = coerce_rendered(store, &typ, else_value, &else_rendered);
            Ok(format!(
                "(if {cond} {{ {then_rendered} }} else {{ {else_rendered} }})"
            ))
        }
        FirMatch::FunCall { name, args, typ } => {
            emit_fun_call(store, options, locked, &name, &args, &typ)
        }
        FirMatch::NullValue { .. } => Ok("Default::default()".to_owned()),
        FirMatch::LoadSoundfileLength { var, part } => {
            let part = emit_index_expr(store, options, locked, part)?;
            Ok(format!("self.{var}.fLength[{part}]"))
        }
        FirMatch::LoadSoundfileRate { var, part } => {
            let part = emit_index_expr(store, options, locked, part)?;
            Ok(format!("self.{var}.fSR[{part}]"))
        }
        FirMatch::LoadSoundfileChannels { var } => Ok(format!("self.{var}.fChannels")),
        FirMatch::LoadSoundfileBuffer {
            var,
            chan,
            part,
            idx,
            ..
        } => {
            let chan = emit_index_expr(store, options, locked, chan)?;
            let part = emit_index_expr(store, options, locked, part)?;
            let idx = emit_index_expr(store, options, locked, idx)?;
            Ok(format!(
                "self.{var}.fBuffers[{chan}][(self.{var}.fOffset[{part}] as usize) + {idx}]"
            ))
        }
        _ => Err(unsupported_node("value", value, store)),
    }
}

/// Emits a FIR value as a Rust `bool` condition.
///
/// FIR conditions are C-style: comparison nodes may be typed `Int32` (their C
/// result type), and plain integer values are also valid truth values. Direct
/// comparison nodes are rendered as native Rust booleans; everything else gets
/// an explicit `!= 0` because Rust has no integer truthiness.
fn emit_cond(
    store: &FirStore,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    cond: FirId,
) -> Result<String, CodegenError> {
    if let FirMatch::BinOp { op, lhs, rhs, .. } = match_fir(store, cond)
        && op.is_comparison()
    {
        return emit_comparison(store, options, locked, op, lhs, rhs);
    }
    let rendered = emit_value(store, options, locked, cond)?;
    match value_type(store, cond) {
        Some(FirType::Bool) => Ok(rendered),
        Some(FirType::Float32 | FirType::Float64 | FirType::FaustFloat | FirType::Quad) => {
            Ok(format!("(({rendered}) != 0.0)"))
        }
        _ => Ok(format!("(({rendered}) != 0)")),
    }
}

/// Emits one FIR comparison as a native Rust boolean expression.
fn emit_comparison(
    store: &FirStore,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    op: FirBinOp,
    lhs: FirId,
    rhs: FirId,
) -> Result<String, CodegenError> {
    let lhs_rendered = emit_value(store, options, locked, lhs)?;
    let rhs_rendered = emit_value(store, options, locked, rhs)?;
    let (l, r) = coerce_comparison_operands(store, (lhs, &lhs_rendered), (rhs, &rhs_rendered));
    let token = comparison_token(op);
    Ok(format!("({l} {token} {r})"))
}

/// Emits a FIR table index converted to a Rust `usize`.
///
/// The FIR value itself remains a zero-based C-style `i32`. Only the final
/// indexing expression receives `as usize`, keeping arithmetic and loop bounds
/// shared with other backends.
fn emit_index_expr(
    store: &FirStore,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    value: FirId,
) -> Result<String, CodegenError> {
    let rendered = emit_value(store, options, locked, value)?;
    Ok(format!("({rendered}) as usize"))
}

/// Emits a complete Rust binary-operation expression with C semantics.
///
/// Integer arithmetic lowers to `wrapping_*` methods to preserve C
/// two's-complement wrapping; logical right shift reinterprets through the
/// unsigned type of the same width. Operands whose FIR type differs from the
/// FIR result type are coerced first; comparisons promote both operands to
/// their common C arithmetic type.
fn emit_binop_expr(
    store: &FirStore,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    op: FirBinOp,
    lhs: FirId,
    rhs: FirId,
    typ: &FirType,
) -> Result<String, CodegenError> {
    let lhs_rendered = emit_value(store, options, locked, lhs)?;
    let rhs_rendered = emit_value(store, options, locked, rhs)?;

    if op.is_comparison() {
        // FIR comparisons carry their C result type (`Int32` from the fast
        // lane, `Bool` in hand-written fixtures). The rendered Rust expression
        // must match that type so arithmetic/coercion callers stay sound.
        let rendered = emit_comparison(store, options, locked, op, lhs, rhs)?;
        return Ok(match typ {
            FirType::Bool => rendered,
            _ => format!("(({rendered}) as {})", emit_type(typ)),
        });
    }

    let l = coerce_rendered(store, typ, lhs, &lhs_rendered);
    let is_int = matches!(typ, FirType::Int32 | FirType::Int64);
    match op {
        FirBinOp::Add | FirBinOp::Sub | FirBinOp::Mul | FirBinOp::Div | FirBinOp::Rem if is_int => {
            let r = coerce_rendered(store, typ, rhs, &rhs_rendered);
            let method = match op {
                FirBinOp::Add => "wrapping_add",
                FirBinOp::Sub => "wrapping_sub",
                FirBinOp::Mul => "wrapping_mul",
                FirBinOp::Div => "wrapping_div",
                _ => "wrapping_rem",
            };
            Ok(format!("({l}).{method}({r})"))
        }
        FirBinOp::Add | FirBinOp::Sub | FirBinOp::Mul | FirBinOp::Div | FirBinOp::Rem => {
            let r = coerce_rendered(store, typ, rhs, &rhs_rendered);
            let token = match op {
                FirBinOp::Add => "+",
                FirBinOp::Sub => "-",
                FirBinOp::Mul => "*",
                FirBinOp::Div => "/",
                _ => "%",
            };
            Ok(format!("({l} {token} {r})"))
        }
        FirBinOp::And | FirBinOp::Or | FirBinOp::Xor => {
            let r = if matches!(typ, FirType::Bool) {
                rhs_rendered
            } else {
                coerce_rendered(store, typ, rhs, &rhs_rendered)
            };
            let token = match op {
                FirBinOp::And => "&",
                FirBinOp::Or => "|",
                _ => "^",
            };
            Ok(format!("({l} {token} {r})"))
        }
        FirBinOp::Lsh => Ok(format!("({l}).wrapping_shl(({rhs_rendered}) as u32)")),
        FirBinOp::ARsh => Ok(format!("({l}).wrapping_shr(({rhs_rendered}) as u32)")),
        FirBinOp::LRsh => {
            let (unsigned, signed) = if matches!(typ, FirType::Int64) {
                ("u64", "i64")
            } else {
                ("u32", "i32")
            };
            Ok(format!(
                "(((({l}) as {unsigned}).wrapping_shr(({rhs_rendered}) as u32)) as {signed})"
            ))
        }
        FirBinOp::Eq | FirBinOp::Ne | FirBinOp::Lt | FirBinOp::Le | FirBinOp::Gt | FirBinOp::Ge => {
            unreachable!("comparisons handled above")
        }
    }
}

/// Returns the Rust token for one FIR comparison operator.
fn comparison_token(op: FirBinOp) -> &'static str {
    match op {
        FirBinOp::Eq => "==",
        FirBinOp::Ne => "!=",
        FirBinOp::Lt => "<",
        FirBinOp::Le => "<=",
        FirBinOp::Gt => ">",
        FirBinOp::Ge => ">=",
        _ => unreachable!("not a comparison operator"),
    }
}

/// Coerces both comparison operands to their common C arithmetic type.
///
/// FIR comparisons are typed `Bool`, so the promotion target must be derived
/// from the operands themselves using C usual-arithmetic-conversion ranking.
fn coerce_comparison_operands<'a>(
    store: &FirStore,
    (lhs, lhs_rendered): (FirId, &'a str),
    (rhs, rhs_rendered): (FirId, &'a str),
) -> (String, String) {
    let lhs_type = value_type(store, lhs);
    let rhs_type = value_type(store, rhs);
    let (Some(lt), Some(rt)) = (lhs_type, rhs_type) else {
        return (lhs_rendered.to_owned(), rhs_rendered.to_owned());
    };
    if lt == rt {
        return (lhs_rendered.to_owned(), rhs_rendered.to_owned());
    }
    let target = if numeric_rank(&lt) >= numeric_rank(&rt) {
        lt.clone()
    } else {
        rt.clone()
    };
    (
        cast_rendered(&target, Some(&lt), lhs_rendered),
        cast_rendered(&target, Some(&rt), rhs_rendered),
    )
}

/// Emits one FIR function call with Rust math spellings.
///
/// Names arrive normalized by FIR lowering (`sin`, `fmin`, `fabs`,
/// `remainder`, ...). Calls to unknown names are emitted verbatim so FIR
/// helper functions keep working.
fn emit_fun_call(
    store: &FirStore,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    name: &str,
    args: &[FirId],
    typ: &FirType,
) -> Result<String, CodegenError> {
    let base = name.strip_prefix("std::").unwrap_or(name);
    // C float math families spell single-precision variants with an `f`
    // suffix (`sinf`, `acoshf`, `fmodf`, ...). The FIR result type already
    // carries the precision, so the suffix is dropped for known names.
    const KNOWN_FLOAT_FNS: &[&str] = &[
        "pow",
        "fmin",
        "fmax",
        "fabs",
        "sin",
        "cos",
        "tan",
        "asin",
        "acos",
        "atan",
        "atan2",
        "sinh",
        "cosh",
        "tanh",
        "asinh",
        "acosh",
        "atanh",
        "exp",
        "exp2",
        "log",
        "log2",
        "log10",
        "sqrt",
        "floor",
        "ceil",
        "round",
        "rint",
        "copysign",
        "fmod",
        "remainder",
        "exp10",
    ];
    let base = match base.strip_suffix('f') {
        Some(stem) if KNOWN_FLOAT_FNS.contains(&stem) => stem,
        _ => base,
    };

    // An `nffunction` call passes the addresses of its argument and result
    // arrays: only the C and C++ backends have that ABI.
    if *typ == FirType::Void
        && args
            .iter()
            .any(|&arg| matches!(match_fir(store, arg), FirMatch::LoadVarAddress { .. }))
    {
        return Err(CodegenError::new(
            CodegenErrorCode::UnsupportedNode,
            format!("'nffunction' `{name}` can only be compiled with the 'c' and 'cpp' backends"),
        ));
    }

    if matches!(base, "min_i" | "max_i") {
        let rendered = render_args(store, options, locked, args, None)?;
        let method = if base == "min_i" { "min" } else { "max" };
        return Ok(format!("i32::{method}({})", rendered.join(", ")));
    }

    // C integer math intrinsics keep their C semantics on Rust integer types.
    if matches!(typ, FirType::Int32 | FirType::Int64) {
        let int_type = if matches!(typ, FirType::Int64) {
            "i64"
        } else {
            "i32"
        };
        match base {
            "abs" | "labs" => {
                let rendered = render_args(store, options, locked, args, Some(typ))?;
                return Ok(format!("(({})).wrapping_abs()", rendered[0]));
            }
            "min" | "fmin" => {
                let rendered = render_args(store, options, locked, args, Some(typ))?;
                return Ok(format!("{int_type}::min({})", rendered.join(", ")));
            }
            "max" | "fmax" => {
                let rendered = render_args(store, options, locked, args, Some(typ))?;
                return Ok(format!("{int_type}::max({})", rendered.join(", ")));
            }
            _ => {}
        }
    }

    let float_type = float_fn_type(typ);
    let method = match base {
        "pow" | "powf" => Some("powf"),
        "fmin" | "min" => Some("min"),
        "fmax" | "max" => Some("max"),
        "fabs" | "abs" => Some("abs"),
        "sin" => Some("sin"),
        "cos" => Some("cos"),
        "tan" => Some("tan"),
        "asin" => Some("asin"),
        "acos" => Some("acos"),
        "atan" => Some("atan"),
        "atan2" => Some("atan2"),
        "sinh" => Some("sinh"),
        "cosh" => Some("cosh"),
        "tanh" => Some("tanh"),
        "asinh" => Some("asinh"),
        "acosh" => Some("acosh"),
        "atanh" => Some("atanh"),
        "exp" => Some("exp"),
        "exp2" => Some("exp2"),
        "log" => Some("ln"),
        "log2" => Some("log2"),
        "log10" => Some("log10"),
        "sqrt" => Some("sqrt"),
        "floor" => Some("floor"),
        "ceil" => Some("ceil"),
        "round" => Some("round"),
        "copysign" | "copysignf" => Some("copysign"),
        _ => None,
    };
    if let Some(method) = method {
        let rendered = render_args(store, options, locked, args, Some(typ))?;
        return Ok(format!("{float_type}::{method}({})", rendered.join(", ")));
    }
    match base {
        // C classification macros return int; the FIR result type is Int32.
        "isnan" | "isnanf" | "isnanl" => {
            let rendered = render_args(store, options, locked, args, None)?;
            return Ok(format!("((({}).is_nan()) as i32)", rendered[0]));
        }
        "isinf" | "isinff" | "isinfl" => {
            let rendered = render_args(store, options, locked, args, None)?;
            return Ok(format!("((({}).is_infinite()) as i32)", rendered[0]));
        }
        _ => {}
    }
    match base {
        "fmod" => {
            let rendered = render_args(store, options, locked, args, Some(typ))?;
            Ok(format!("(({}) % ({}))", rendered[0], rendered[1]))
        }
        "remainder" | "rint" => {
            let rendered = render_args(store, options, locked, args, Some(typ))?;
            let function = match (base, resolve_float(typ, options)) {
                ("remainder", RustRealType::Float32) => "remainder_f32",
                ("remainder", RustRealType::Float64) => "remainder_f64",
                ("rint", RustRealType::Float32) => "rint_f32",
                ("rint", RustRealType::Float64) => "rint_f64",
                _ => unreachable!("base is constrained to remainder or rint"),
            };
            Ok(format!("{function}({})", rendered.join(", ")))
        }
        "exp10" => {
            let rendered = render_args(store, options, locked, args, Some(typ))?;
            Ok(format!(
                "{float_type}::powf(10.0 as {float_type}, {})",
                rendered[0]
            ))
        }
        _ => {
            let rendered = render_args(store, options, locked, args, None)?;
            Ok(format!("{base}({})", rendered.join(", ")))
        }
    }
}

/// Renders call arguments, optionally coercing each to a target type.
fn render_args(
    store: &FirStore,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    args: &[FirId],
    coerce_to: Option<&FirType>,
) -> Result<Vec<String>, CodegenError> {
    let mut rendered = Vec::with_capacity(args.len());
    for arg in args {
        let value = emit_value(store, options, locked, *arg)?;
        let value = if let Some(target) = coerce_to {
            coerce_rendered(store, target, *arg, &value)
        } else {
            value
        };
        rendered.push(value);
    }
    Ok(rendered)
}

/// Emits a FIR bit-level reinterpretation via `to_bits`/`from_bits`.
fn emit_bitcast(
    store: &FirStore,
    target: &FirType,
    value: FirId,
    rendered: &str,
) -> Result<String, CodegenError> {
    let source = value_type(store, value);
    match (source.as_ref(), target) {
        (Some(FirType::Float32 | FirType::FaustFloat), FirType::Int32) => {
            Ok(format!("(f32::to_bits({rendered}) as i32)"))
        }
        (Some(FirType::Int32), FirType::Float32 | FirType::FaustFloat) => {
            Ok(format!("f32::from_bits(({rendered}) as u32)"))
        }
        (Some(FirType::Float64), FirType::Int64) => {
            Ok(format!("(f64::to_bits({rendered}) as i64)"))
        }
        (Some(FirType::Int64), FirType::Float64) => {
            Ok(format!("f64::from_bits(({rendered}) as u64)"))
        }
        _ => Err(unsupported_node("bitcast", value, store)),
    }
}

/// Coerces one rendered value to `target` when its FIR type is known to differ.
///
/// This is the workhorse behind C implicit-conversion parity: stores, binary
/// operands, call arguments, and `Select2` branches all funnel through it.
/// Values with unknown or non-numeric FIR types are passed through unchanged.
fn coerce_rendered(store: &FirStore, target: &FirType, value: FirId, rendered: &str) -> String {
    let source = value_type(store, value);
    if source.as_ref() == Some(target) {
        return rendered.to_owned();
    }
    cast_rendered(target, source.as_ref(), rendered)
}

/// Renders a Rust `as` conversion for one already-rendered expression.
///
/// Non-scalar targets (pointers, handles, structs) pass through: FIR pointer
/// values lower to Rust borrows and casting them would break channel aliases.
/// `bool` conversions have no `as` path in Rust, so they lower through `!= 0`
/// / intermediate `i32` casts instead.
fn cast_rendered(target: &FirType, source: Option<&FirType>, rendered: &str) -> String {
    match target {
        FirType::Ptr(_)
        | FirType::Void
        | FirType::Obj
        | FirType::UI
        | FirType::Meta
        | FirType::Sound
        | FirType::Struct(..)
        | FirType::Fun { .. }
        | FirType::Array(..)
        | FirType::Vector(..) => rendered.to_owned(),
        FirType::Bool => match source {
            Some(FirType::Bool) => rendered.to_owned(),
            Some(FirType::Float32 | FirType::Float64 | FirType::FaustFloat | FirType::Quad) => {
                format!("(({rendered}) != 0.0)")
            }
            _ => format!("(({rendered}) != 0)"),
        },
        _ => {
            let target_name = emit_type(target);
            match source {
                Some(FirType::Bool)
                    if matches!(
                        target,
                        FirType::Float32
                            | FirType::Float64
                            | FirType::FaustFloat
                            | FirType::Quad
                            | FirType::FixedPoint
                    ) =>
                {
                    format!("((({rendered}) as i32) as {target_name})")
                }
                _ => format!("(({rendered}) as {target_name})"),
            }
        }
    }
}

/// Returns the FIR result type of one value node, when it carries one.
fn value_type(store: &FirStore, value: FirId) -> Option<FirType> {
    match match_fir(store, value) {
        FirMatch::Int32 { typ, .. }
        | FirMatch::Int64 { typ, .. }
        | FirMatch::Float32 { typ, .. }
        | FirMatch::Float64 { typ, .. }
        | FirMatch::Bool { typ, .. }
        | FirMatch::Quad { typ, .. }
        | FirMatch::FixedPoint { typ, .. }
        | FirMatch::LoadVar { typ, .. }
        | FirMatch::LoadTable { typ, .. }
        | FirMatch::LoadVarAddress { typ, .. }
        | FirMatch::TeeVar { typ, .. }
        | FirMatch::BinOp { typ, .. }
        | FirMatch::Neg { typ, .. }
        | FirMatch::Cast { typ, .. }
        | FirMatch::Bitcast { typ, .. }
        | FirMatch::Select2 { typ, .. }
        | FirMatch::FunCall { typ, .. }
        | FirMatch::NullValue { typ }
        | FirMatch::LoadSoundfileBuffer { typ, .. } => Some(typ),
        FirMatch::LoadSoundfileLength { .. }
        | FirMatch::LoadSoundfileRate { .. }
        | FirMatch::LoadSoundfileChannels { .. } => Some(FirType::Int32),
        _ => None,
    }
}

/// C usual-arithmetic-conversion rank used for comparison promotion.
fn numeric_rank(typ: &FirType) -> u8 {
    match typ {
        FirType::Bool => 0,
        FirType::Int32 => 1,
        FirType::Int64 => 2,
        FirType::Float32 => 3,
        FirType::FaustFloat => 4,
        FirType::Float64 | FirType::Quad | FirType::FixedPoint => 5,
        _ => 0,
    }
}

/// Returns the concrete Rust float type used for math associated functions.
fn float_fn_type(typ: &FirType) -> &'static str {
    match typ {
        FirType::Float32 => "f32",
        FirType::FaustFloat => "FaustFloat",
        _ => "f64",
    }
}

/// Resolves a FIR float type to the concrete scalar behind it.
fn resolve_float(typ: &FirType, options: &RustOptions) -> RustRealType {
    match typ {
        FirType::Float32 => RustRealType::Float32,
        FirType::FaustFloat => options.faust_float_type,
        _ => RustRealType::Float64,
    }
}

/// Emits every generated-table sub-container as a struct with its two methods.
///
/// C++ parity: the `CodeContainer` a `SIGGEN` produces. Rust has no destructor
/// call to emit — the sub-container is a local of `class_init` and drops on
/// its own — so only the constructor is generated, matching upstream, which
/// likewise skips `delete` for this backend.
fn emit_sub_modules(
    store: &FirStore,
    out: &mut String,
    options: &RustOptions,
    locked: &BTreeSet<String>,
    sub_modules: FirId,
) -> Result<(), CodegenError> {
    for sub in sub_module_views(store, sub_modules)? {
        let SubModuleView {
            name,
            dsp_struct,
            static_decls,
            functions,
            sub_modules: nested,
            ..
        } = sub;

        emit_sub_modules(store, out, options, locked, nested)?;
        emit_static_tables(store, out, options, static_decls)?;

        let fields = match match_fir(store, dsp_struct) {
            FirMatch::Block(items) => items,
            _ => Vec::new(),
        };
        let _ = writeln!(out, "#[allow(non_camel_case_types, dead_code)]");
        let _ = writeln!(out, "pub struct {name} {{");
        for field in &fields {
            if let FirMatch::DeclareVar { name, typ, .. } = match_fir(store, *field) {
                let _ = writeln!(out, "    {name}: {},", emit_type(&typ));
            }
        }
        let _ = writeln!(out, "}}");

        let _ = writeln!(out, "#[allow(non_snake_case, dead_code)]");
        let _ = writeln!(out, "impl {name} {{");
        let _ = writeln!(out, "    fn get_num_inputs{name}(&self) -> i32 {{");
        let _ = writeln!(out, "        return 0;");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "    fn get_num_outputs{name}(&self) -> i32 {{");
        let _ = writeln!(out, "        return 1;");
        let _ = writeln!(out, "    }}");
        if let FirMatch::Block(fns) = match_fir(store, functions) {
            for f in fns {
                let FirMatch::DeclareFun {
                    name: fun_name,
                    args,
                    body: Some(body),
                    ..
                } = match_fir(store, f)
                else {
                    continue;
                };
                // The receiver is implicit; remaining arguments keep their FIR
                // names and types, with `table` taken as a mutable slice.
                let params: Vec<String> = args
                    .iter()
                    .skip(1)
                    .map(|arg| match &arg.typ {
                        FirType::Ptr(elem) => {
                            format!("{}: &mut[{}]", arg.name, emit_type(elem))
                        }
                        other => format!("{}: {}", arg.name, emit_type(other)),
                    })
                    .collect();
                let rust_name = if fun_name.starts_with("instanceInit") {
                    fun_name.replacen("instanceInit", "instance_init", 1)
                } else {
                    fun_name.clone()
                };
                let _ = writeln!(
                    out,
                    "    pub fn {rust_name}(&mut self, {}) {{",
                    params.join(", ")
                );
                let state_types = collect_state_types(store, &[dsp_struct]);
                let mut ctx = EmitCtx::new(EmitMode::Default, &state_types);
                emit_block(store, out, options, locked, body, 2, &mut ctx)?;
                let _ = writeln!(out, "    }}");
            }
        }
        let _ = writeln!(out, "}}");

        let _ = writeln!(out, "#[allow(non_snake_case, dead_code)]");
        let _ = writeln!(out, "pub fn new{name}() -> {name} {{");
        let _ = writeln!(out, "    {name} {{");
        for field in &fields {
            if let FirMatch::DeclareVar { name, typ, .. } = match_fir(store, *field) {
                let zero = match &typ {
                    FirType::Array(elem, size) => {
                        let z = if matches!(**elem, FirType::Int32 | FirType::Int64) {
                            "0"
                        } else {
                            "0.0"
                        };
                        format!("[{z};{size}]")
                    }
                    FirType::Int32 | FirType::Int64 => "0".to_owned(),
                    _ => "0.0".to_owned(),
                };
                let _ = writeln!(out, "        {name}: {zero},");
            }
        }
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}");
        let _ = writeln!(out);
    }
    Ok(())
}

/// Names of the module's runtime-filled tables — the ones held behind a lock.
///
/// A table declared with a size and no initializer is populated by `class_init`
/// and is therefore mutable. Rust has no safe mutable static, so each of these
/// lives in a `RwLock` and every function that touches one has to bind a guard
/// first. Folded tables (`DeclareTable`, immutable) are not in this set and are
/// read directly.
fn locked_table_names(store: &FirStore, static_decls: FirId) -> BTreeSet<String> {
    let FirMatch::Block(stmts) = match_fir(store, static_decls) else {
        return BTreeSet::new();
    };
    stmts
        .into_iter()
        .filter_map(|stmt| match match_fir(store, stmt) {
            FirMatch::DeclareVar {
                name,
                typ: FirType::Array(..),
                init: None,
                ..
            } => Some(name),
            _ => None,
        })
        .collect()
}

/// Returns the locked tables one body touches, in declaration order.
///
/// Emitting a guard for a table the body never touches would be a dead binding
/// and, for a write guard, a needless exclusive lock.
fn locked_tables_used(store: &FirStore, body: FirId, locked: &BTreeSet<String>) -> Vec<String> {
    let mut used = BTreeSet::new();
    let mut stack = vec![body];
    while let Some(id) = stack.pop() {
        match match_fir(store, id) {
            FirMatch::LoadTable { ref name, .. } | FirMatch::StoreTable { ref name, .. }
                if locked.contains(name) =>
            {
                used.insert(name.clone());
            }
            FirMatch::LoadVar { ref name, .. } if locked.contains(name) => {
                used.insert(name.clone());
            }
            _ => {}
        }
        stack.extend(fir::fir_match_children(store, id));
    }
    used.into_iter().collect()
}

/// Emits the guard bindings a body needs before its statements.
fn emit_table_guards(out: &mut String, tables: &[String], indent: usize, write: bool) {
    if tables.is_empty() {
        return;
    }
    let tab = "    ".repeat(indent);
    let method = if write { "write" } else { "read" };
    let mutability = if write { "mut " } else { "" };
    let _ = writeln!(
        out,
        "{tab}// Obtaining locks on {} static table(s)",
        tables.len()
    );
    for table in tables {
        let _ = writeln!(
            out,
            "{tab}let {mutability}{table}_guard = {table}.{method}().unwrap();"
        );
    }
}

/// Renders a variable reference at its storage class.
///
/// `locked` names the runtime-filled tables: inside a body that has bound
/// guards for them, the guard is what is indexed, never the static itself.
fn emit_var_ref_with_locks(name: &str, access: AccessType, locked: &BTreeSet<String>) -> String {
    if locked.contains(name) {
        return format!("{name}_guard");
    }
    match access {
        AccessType::Struct => format!("self.{name}"),
        _ => name.to_owned(),
    }
}

/// Maps FIR types to Rust type spellings.
///
/// The mapping is a backend representation choice, not a type inference pass:
/// all numeric promotion has already happened before FIR reaches codegen.
///
/// `Quad` and `FixedPoint` currently lower to `f64` because the first Rust
/// backend slice has no dedicated runtime aliases for these extended Faust
/// scalar families.
fn emit_type(typ: &FirType) -> String {
    match typ {
        FirType::Int32 => "i32".to_owned(),
        FirType::Int64 => "i64".to_owned(),
        FirType::Float32 => "f32".to_owned(),
        FirType::Float64 => "f64".to_owned(),
        FirType::FaustFloat => "FaustFloat".to_owned(),
        FirType::Quad => "f64".to_owned(),
        FirType::FixedPoint => "f64".to_owned(),
        FirType::Bool => "bool".to_owned(),
        FirType::Void => "()".to_owned(),
        FirType::Obj => "()".to_owned(),
        FirType::Sound => "Soundfile".to_owned(),
        FirType::UI => "dyn UI<FaustFloat>".to_owned(),
        FirType::Meta => "dyn Meta".to_owned(),
        FirType::Ptr(inner) => match inner.as_ref() {
            FirType::FaustFloat | FirType::Float32 | FirType::Float64 => {
                format!("&mut [{}]", emit_type(inner))
            }
            _ => format!("&mut {}", emit_type(inner)),
        },
        FirType::Array(inner, size) => format!("[{}; {size}]", emit_type(inner)),
        FirType::Vector(inner, lanes) => format!("[{}; {lanes}]", emit_type(inner)),
        FirType::Struct(name, _fields) => name.clone(),
        FirType::Fun { ret, .. } => emit_type(ret),
    }
}

/// Returns a neutral value used for uninitialized fields and locals.
fn zero_value(typ: &FirType) -> String {
    match typ {
        FirType::Bool => "false".to_owned(),
        FirType::Int32 => "0".to_owned(),
        FirType::Int64 => "0i64".to_owned(),
        FirType::Float32 => "0.0f32".to_owned(),
        FirType::Float64 | FirType::Quad | FirType::FixedPoint => "0.0f64".to_owned(),
        FirType::FaustFloat => "0.0 as FaustFloat".to_owned(),
        FirType::Array(inner, size) | FirType::Vector(inner, size) => {
            format!("[{}; {size}]", zero_value(inner))
        }
        _ => "Default::default()".to_owned(),
    }
}

/// Emits immutable static FIR tables before the DSP struct.
///
/// Static tables become `static` arrays. Mutable state tables are handled
/// separately by [`emit_struct_fields`] and [`emit_constructor`].
///
/// An absent or malformed static table section is treated as empty. The module
/// root validation already ensures the section ids are present; this helper is
/// permissive because older/minimal FIR fixtures may not populate static
/// declarations yet.
fn emit_static_tables(
    store: &FirStore,
    out: &mut String,
    options: &RustOptions,
    block: FirId,
) -> Result<(), CodegenError> {
    let FirMatch::Block(stmts) = match_fir(store, block) else {
        return Ok(());
    };
    let mut emitted = false;
    for stmt in &stmts {
        // A table filled at initialization time is mutable, and Rust has no
        // safe mutable static: upstream wraps it in a lock and takes a guard at
        // each access. `DeclareVar(Array, init: None)` is the runtime-filled
        // shape; `DeclareTable` below stays an immutable folded array.
        if let FirMatch::DeclareVar {
            name,
            typ: FirType::Array(elem, size),
            init: None,
            ..
        } = match_fir(store, *stmt)
        {
            let elem_ty = emit_type(&elem);
            let zero = if matches!(*elem, FirType::Int32 | FirType::Int64) {
                "0".to_owned()
            } else {
                "0.0".to_owned()
            };
            let _ = writeln!(out, "#[allow(non_upper_case_globals, dead_code)]");
            let _ = writeln!(
                out,
                "static {name}: std::sync::RwLock<[{elem_ty}; {size}]> = \
                 std::sync::RwLock::new([{zero}; {size}]);"
            );
            emitted = true;
            continue;
        }
        if let FirMatch::DeclareTable {
            name,
            elem_type,
            values,
            ..
        } = match_fir(store, *stmt)
        {
            // A folded table's elements are literals, and a folded table is
            // never itself locked, so no guard can appear in its initializer.
            let no_locks = BTreeSet::new();
            let mut rendered = Vec::with_capacity(values.len());
            for value in values {
                let v = emit_value(store, options, &no_locks, value)?;
                rendered.push(coerce_rendered(store, &elem_type, value, &v));
            }
            let _ = writeln!(out, "#[allow(non_upper_case_globals, dead_code)]");
            let _ = writeln!(
                out,
                "static {name}: [{}; {}] = [{}];",
                emit_type(&elem_type),
                rendered.len(),
                rendered.join(", ")
            );
            emitted = true;
        }
    }
    if emitted {
        let _ = writeln!(out);
    }
    Ok(())
}

/// Collects explicit scalar initializers from DSP state sections.
///
/// These initializers are replayed in synthesized reset paths when the FIR
/// module does not provide its own canonical `instanceResetUserInterface`
/// body.
fn collect_struct_initializers(
    store: &FirStore,
    dsp_struct: FirId,
    globals: FirId,
) -> Result<Vec<StructInit>, CodegenError> {
    let mut out = Vec::new();
    for section in [dsp_struct, globals] {
        let items = section_items("struct", section, store)?;
        for item in items {
            if let FirMatch::DeclareVar {
                name,
                typ,
                init: Some(init),
                ..
            } = match_fir(store, item)
            {
                out.push(StructInit { name, typ, init });
            }
        }
    }
    Ok(out)
}

/// Collects mutable table initializers from DSP state sections.
fn collect_table_initializers(
    store: &FirStore,
    dsp_struct: FirId,
    globals: FirId,
) -> Result<Vec<TableInit>, CodegenError> {
    let mut out = Vec::new();
    for section in [dsp_struct, globals] {
        let items = section_items("struct", section, store)?;
        for item in items {
            if let FirMatch::DeclareTable {
                name,
                elem_type,
                values,
                ..
            } = match_fir(store, item)
            {
                out.push(TableInit {
                    name,
                    elem_type,
                    values,
                });
            }
        }
    }
    Ok(out)
}

/// Collects declared state/table types used for store-site coercion.
fn collect_state_types(store: &FirStore, sections: &[FirId]) -> StateTypes {
    let mut out = StateTypes::default();
    for section in sections {
        let FirMatch::Block(items) = match_fir(store, *section) else {
            continue;
        };
        for item in items {
            match match_fir(store, item) {
                FirMatch::DeclareVar { name, typ, .. } => {
                    out.var_types.insert(name, typ);
                }
                FirMatch::DeclareTable {
                    name, elem_type, ..
                } => {
                    out.table_elem_types.insert(name, elem_type);
                }
                _ => {}
            }
        }
    }
    out
}

/// Formats a typed floating literal: `0.5f32`, or `f32::INFINITY` for a
/// special value.
///
/// The suffix of a special value is its type path, not a trailing suffix:
/// appending `f32` to [`trim_float`]'s `f64::INFINITY` gave
/// `f64::INFINITYf32`, which is not Rust.
fn real_literal(value: f64, ty: &str) -> String {
    if value.is_nan() {
        format!("{ty}::NAN")
    } else if value.is_infinite() {
        if value.is_sign_negative() {
            format!("{ty}::NEG_INFINITY")
        } else {
            format!("{ty}::INFINITY")
        }
    } else {
        format!("{}{ty}", trim_float(value))
    }
}

/// Formats a floating literal without a Rust type suffix.
///
/// Rust's `Debug` formatting emits the shortest round-trippable decimal for
/// finite `f64` values and preserves `.0` for integral-looking floats. That is
/// important for small constants such as Faust's noise LCG scale, where fixed
/// decimal truncation is enough to move impulse samples.
fn trim_float(value: f64) -> String {
    RUST_REAL.format(value)
}

/// Rust spelling of an unsuffixed real literal: `Debug` digits.
pub(crate) const RUST_REAL: RealSpelling = RealSpelling {
    nan: "f64::NAN",
    pos_inf: "f64::INFINITY",
    neg_inf: "f64::NEG_INFINITY",
    digits: Digits::Debug,
    negative_zero: NegativeZero::Normalize,
};

/// Escapes a string into a Rust double-quoted string literal.
///
/// The escape set intentionally mirrors the C/C++ text backends: quotes,
/// backslashes, and common control characters are normalized while all other
/// characters are passed through unchanged.
fn rust_string_literal(input: &str) -> String {
    quoted_string(input, StringDialect::C)
}

#[cfg(test)]
mod tests {
    use super::{
        CodegenErrorCode, EmitCtx, EmitMode, RustOptions, RustRealType, StateTypes,
        collect_mutable_local_vars, emit_block, emit_fun_call, emit_rust_header, emit_value,
        generate_rust_module,
    };
    use crate::fixtures::{
        build_gain_bias_ui_meta_test_module, build_passthrough_test_module,
        build_sine_phasor_test_module, build_table_state_delay_test_module,
    };
    use fir::{AccessType, FirBuilder, FirStore, FirType};

    /// A UI zone with no parameter index is an error: it used to fall back to
    /// `ParamIndex(0)`, binding the widget to the first parameter. The
    /// numbering pass does not look inside loops, so a widget in one is the
    /// way to reach it.
    #[test]
    fn an_unknown_ui_zone_is_refused_not_bound_to_parameter_zero() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let button = b.add_button(fir::ButtonType::Button, "go", "fGhost");
        let loop_body = b.block(&[button]);
        let one = b.int32(1);
        let looped = b.simple_for_loop("i0", one, loop_body, false);
        let ui_body = b.block(&[looped]);
        let build_ui = b.declare_fun(
            "buildUserInterface",
            crate::fixtures::build_ui_fun_type(),
            &crate::fixtures::build_ui_fun_args(),
            Some(ui_body),
            false,
        );
        let compute_body = b.block(&[]);
        let compute = b.declare_fun(
            "compute",
            crate::fixtures::compute_fun_type(),
            &crate::fixtures::compute_fun_args(),
            Some(compute_body),
            false,
        );
        let dsp_struct = b.block(&[]);
        let globals = b.block(&[]);
        let functions = b.block(&[build_ui, compute]);
        let static_decls = b.block(&[]);
        let module = b.module(
            0,
            1,
            "ghost",
            dsp_struct,
            globals,
            functions,
            static_decls,
            &[],
        );

        let err = generate_rust_module(&store, module, &RustOptions::default())
            .expect_err("a zone with no parameter must be refused");
        assert_eq!(err.code(), CodegenErrorCode::InvalidModuleSection);
        assert!(err.message().contains("fGhost"));
    }

    /// Integer negation wraps like the other integer operations; a plain
    /// `-x` panics on `i32::MIN` in a debug build.
    #[test]
    fn integer_negation_wraps_and_real_negation_does_not() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let i = b.load_var("iState", AccessType::Struct, FirType::Int32);
        let neg_int = b.neg(i, FirType::Int32);
        let f = b.load_var("fState", AccessType::Struct, FirType::Float32);
        let neg_real = b.neg(f, FirType::Float32);
        let options = RustOptions::default();
        let locked = std::collections::BTreeSet::new();
        let int_text = emit_value(&store, &options, &locked, neg_int).expect("int neg");
        let real_text = emit_value(&store, &options, &locked, neg_real).expect("real neg");
        assert!(int_text.ends_with(".wrapping_neg()"), "{int_text}");
        assert!(real_text.starts_with("(-"), "{real_text}");
    }

    /// `-ftz 2` bitcast of an expression operand (C++ issue #1407): the C++
    /// Rust backend wrote `x.to_bits()`, so `-fTemp0.to_bits()` negated the
    /// bits. Here the operand is a function argument, whatever its form.
    #[test]
    fn bitcast_of_a_negated_operand_reads_the_bits_of_the_negation() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let f = b.load_var("fTemp0", AccessType::Stack, FirType::Float32);
        let neg = b.neg(f, FirType::Float32);
        let bits32 = b.bitcast(FirType::Int32, neg);
        let d = b.load_var("fTemp1", AccessType::Stack, FirType::Float64);
        let negd = b.neg(d, FirType::Float64);
        let bits64 = b.bitcast(FirType::Int64, negd);
        let options = RustOptions::default();
        let locked = std::collections::BTreeSet::new();
        let text = emit_value(&store, &options, &locked, bits32).expect("bitcast");
        assert_eq!(text, "(f32::to_bits((-fTemp0)) as i32)");
        let text = emit_value(&store, &options, &locked, bits64).expect("bitcast");
        assert_eq!(text, "(f64::to_bits((-fTemp1)) as i64)");
    }

    #[test]
    fn special_real_literals_are_typed_paths_not_suffixed() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let cases = [
            (b.float32(f32::INFINITY), "f32::INFINITY"),
            (b.float32(f32::NEG_INFINITY), "f32::NEG_INFINITY"),
            (b.float32(f32::NAN), "f32::NAN"),
            (b.float64(f64::INFINITY), "f64::INFINITY"),
            (b.float64(f64::NAN), "f64::NAN"),
            (b.float32(0.5), "0.5f32"),
            (b.float64(-0.0), "0.0f64"),
        ];
        let options = RustOptions::default();
        let locked = std::collections::BTreeSet::new();
        for (value, expected) in cases {
            let rendered = emit_value(&store, &options, &locked, value).expect("literal");
            assert_eq!(rendered, expected);
        }
    }

    #[test]
    fn mutable_local_analysis_marks_stack_arrays_written_by_store_table() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let zero = b.float64(0.0);
        let array = b.declare_var(
            "vstate_tmp",
            FirType::Array(Box::new(FirType::Float64), 4),
            AccessType::Stack,
            None,
        );
        let index = b.int32(0);
        let write = b.store_table("vstate_tmp", AccessType::Stack, index, zero);
        let body = b.block(&[array, write]);

        assert!(collect_mutable_local_vars(&store, body).contains("vstate_tmp"));
    }

    #[test]
    fn emits_single_precision_c_math_bridge_matching_cpp_rust_backend() {
        let mut out = String::new();
        emit_rust_header(&mut out, &RustOptions::default());

        assert!(out.contains("use core::ffi::c_float;"));
        assert!(out.contains("pub fn remainderf(from: c_float, to: c_float) -> c_float;"));
        assert!(out.contains("pub fn rintf(val: c_float) -> c_float;"));
        assert!(out.contains("fn remainder_f32(from: f32, to: f32) -> f32 {"));
        assert!(out.contains("unsafe { ffi::remainderf(from, to) }"));
        assert!(out.contains("libm::remainderf(from, to)"));
        assert!(out.contains("fn rint_f32(val: f32) -> f32 {"));
        assert!(out.contains("unsafe { ffi::rintf(val) }"));
        assert!(out.contains("libm::rintf(val)"));
        assert!(out.contains("fn rint_f64(val: f64) -> f64 {"));
        assert!(out.contains("pub fn rint(val: c_double) -> c_double;"));
    }

    #[test]
    fn emits_double_precision_c_math_bridge_matching_cpp_rust_backend() {
        let mut out = String::new();
        let options = RustOptions {
            faust_float_type: RustRealType::Float64,
            ..RustOptions::default()
        };
        emit_rust_header(&mut out, &options);

        assert!(out.contains("use core::ffi::c_double;"));
        assert!(out.contains("pub fn remainder(from: c_double, to: c_double) -> c_double;"));
        assert!(out.contains("pub fn rint(val: c_double) -> c_double;"));
        assert!(out.contains("fn remainder_f64(from: f64, to: f64) -> f64 {"));
        assert!(out.contains("unsafe { ffi::remainder(from, to) }"));
        assert!(out.contains("libm::remainder(from, to)"));
        assert!(out.contains("fn rint_f64(val: f64) -> f64 {"));
        assert!(out.contains("unsafe { ffi::rint(val) }"));
        assert!(out.contains("libm::rint(val)"));
        assert!(!out.contains("c_float"));
    }

    #[test]
    fn maps_remainder_and_rint_to_precision_specific_bridges() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let single = b.float32(1.0);
        let double = b.float64(1.0);

        let single_options = RustOptions::default();
        assert_eq!(
            emit_fun_call(
                &store,
                &single_options,
                &std::collections::BTreeSet::new(),
                "remainderf",
                &[single, single],
                &FirType::Float32,
            )
            .expect("single remainder should render"),
            "remainder_f32(1.0f32, 1.0f32)"
        );
        assert_eq!(
            emit_fun_call(
                &store,
                &single_options,
                &std::collections::BTreeSet::new(),
                "rintf",
                &[single],
                &FirType::Float32,
            )
            .expect("single rint should render"),
            "rint_f32(1.0f32)"
        );

        let double_options = RustOptions {
            faust_float_type: RustRealType::Float64,
            ..RustOptions::default()
        };
        assert_eq!(
            emit_fun_call(
                &store,
                &double_options,
                &std::collections::BTreeSet::new(),
                "remainder",
                &[double, double],
                &FirType::Float64,
            )
            .expect("double remainder should render"),
            "remainder_f64(1.0f64, 1.0f64)"
        );
        assert_eq!(
            emit_fun_call(
                &store,
                &double_options,
                &std::collections::BTreeSet::new(),
                "rint",
                &[double],
                &FirType::Float64,
            )
            .expect("double rint should render"),
            "rint_f64(1.0f64)"
        );
    }

    #[test]
    fn emits_rust_module_with_dsp_struct_ui_and_compute_loop() {
        let (store, module) = build_sine_phasor_test_module();
        let out = generate_rust_module(&store, module, &RustOptions::default())
            .expect("rust module generation should succeed");

        assert!(!out.contains("pub type FaustFloat ="));
        assert!(out.contains("pub struct mydsp {"));
        assert!(out.contains("fFreq: FaustFloat,"));
        assert!(out.contains("fPhase: f64,"));
        assert!(out.contains("pub fn new() -> mydsp {"));
        assert!(
            out.contains(
                "pub fn build_user_interface(&self, ui_interface: &mut dyn UI<FaustFloat>)"
            )
        );
        assert!(out.contains("ui_interface.add_horizontal_slider(\"freq\", ParamIndex(0)"));
        assert!(out.contains(
            "pub fn compute(&mut self, count: usize, inputs: &[impl AsRef<[FaustFloat]>], outputs: &mut [impl AsMut<[FaustFloat]>])"
        ));
        assert!(out.contains("#[allow(unused_assignments)]\n    pub fn compute"));
        assert!(out.contains(
            "let count: i32 = i32::try_from(count).expect(\"DSP block length exceeds i32::MAX\");"
        ));
        assert!(out.contains(
            "self.compute(usize::try_from(count).expect(\"DSP block length must be non-negative\"), inputs, outputs)"
        ));
        assert!(out.contains("let mut outputs_iter = outputs.iter_mut();"));
        assert!(out.contains(
            "let output0 = outputs_iter.nth(0).expect(\"missing output channel\").as_mut();"
        ));
        assert!(out.contains("for i0 in 0..count {"));
        assert!(out.contains("output0[(i0) as usize] = "));
        assert!(out.contains("f64::sin("));
    }

    #[test]
    fn defaults_to_mydsp_when_no_class_name_is_supplied() {
        let (store, module) = build_passthrough_test_module();
        let options = RustOptions {
            class_name: None,
            ..RustOptions::default()
        };
        let out = generate_rust_module(&store, module, &options)
            .expect("rust module generation should succeed");

        assert!(out.contains("pub struct mydsp {"));
        assert!(out.contains("impl FaustDsp for mydsp {"));
    }

    #[test]
    fn lifecycle_conformance_matches_cpp_reference_order() {
        // Required by porting/backend-lifecycle-contract-en.md for every
        // source-emitting backend before it can join impulse/golden gates.
        let (store, module) = build_sine_phasor_test_module();
        let out = generate_rust_module(&store, module, &RustOptions::default())
            .expect("rust module generation should succeed");

        // init must call class_init before instance_init.
        let init_i = out
            .find("pub fn init(&mut self, sample_rate: i32) {")
            .expect("init should be emitted");
        let class_init_call_i = out
            .find("Self::class_init(sample_rate);")
            .expect("class_init call should be emitted");
        let instance_init_call_i = out
            .find("self.instance_init(sample_rate);")
            .expect("instance_init call should be emitted");
        assert!(
            init_i < class_init_call_i && class_init_call_i < instance_init_call_i,
            "init should call class_init before instance_init"
        );

        // instance_init must call constants -> resetUI -> clear in order.
        let instance_init_i = out
            .find("pub fn instance_init(&mut self, sample_rate: i32) {")
            .expect("instance_init should be emitted");
        let constants_i = out
            .find("self.instance_constants(sample_rate);")
            .expect("instance_constants call should be emitted");
        let reset_i = out
            .find("self.instance_reset_params();")
            .expect("instance_reset_params call should be emitted");
        let clear_i = out
            .find("self.instance_clear();")
            .expect("instance_clear call should be emitted");
        assert!(
            instance_init_i < constants_i && constants_i < reset_i && reset_i < clear_i,
            "instance_init should call constants -> reset params -> clear in order"
        );

        // instance_init must not call class_init.
        let instance_init_body_end = out[instance_init_i..]
            .find("\n    }")
            .map(|end| instance_init_i + end)
            .expect("instance_init body should close");
        let instance_init_body = &out[instance_init_i..instance_init_body_end];
        assert!(
            !instance_init_body.contains("class_init"),
            "instance_init must not call class_init"
        );
    }

    #[test]
    fn passthrough_aliases_io_channels_with_disjoint_borrows() {
        let (store, module) = build_passthrough_test_module();
        let out = generate_rust_module(&store, module, &RustOptions::default())
            .expect("rust module generation should succeed");

        assert!(out.contains("let input0 = inputs[0].as_ref();"));
        assert!(out.contains("let mut outputs_iter = outputs.iter_mut();"));
        assert!(out.contains(
            "let output0 = outputs_iter.nth(0).expect(\"missing output channel\").as_mut();"
        ));
        assert!(out.contains("output0[(i0) as usize] = input0[(i0) as usize];"));
    }

    #[test]
    fn integer_state_arithmetic_uses_wrapping_semantics() {
        let (store, module) = build_table_state_delay_test_module();
        let out = generate_rust_module(&store, module, &RustOptions::default())
            .expect("rust module generation should succeed");

        assert!(
            out.contains(".wrapping_add("),
            "integer additions must preserve C two's-complement wrapping"
        );
        assert!(out.contains("fDelay: [FaustFloat; 4],"));
        assert!(out.contains("self.fDelay[(self.fWriteIdx) as usize]"));
    }

    #[test]
    fn emits_ui_and_metadata_nodes_in_distinct_callbacks() {
        let (store, module) = build_gain_bias_ui_meta_test_module();
        let out = generate_rust_module(&store, module, &RustOptions::default())
            .expect("rust module generation should succeed");

        assert!(out.contains("pub fn metadata(&self, m: &mut dyn Meta) {"));
        assert!(out.contains("m.declare(\"name\", \"gain-bias-ui-meta\");"));
        assert!(out.contains("ui_interface.add_check_button(\"gate\", ParamIndex(0));"));
        assert!(out.contains("ui_interface.add_horizontal_bargraph(\"level\", ParamIndex(3)"));
        assert!(out.contains("pub fn instance_reset_params(&mut self) {"));
        assert!(out.contains("pub const FAUST_ACTIVES: usize = 3;"));
        assert!(out.contains("pub const FAUST_PASSIVES: usize = 1;"));
    }

    #[test]
    fn leaves_faustfloat_precision_to_the_host_architecture() {
        let (store, module) = build_sine_phasor_test_module();
        let out = generate_rust_module(&store, module, &RustOptions::default())
            .expect("rust module generation should succeed");

        assert!(!out.contains("pub type FaustFloat ="));
    }

    #[test]
    fn emits_soundfile_ui_as_a_param_index_extension() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let soundfile = b.add_soundfile_with_url("sample", "sample.wav", "fSound0");
        let body = b.block(&[soundfile]);
        let mut out = String::new();
        let mut ctx = EmitCtx::new(EmitMode::Ui, &StateTypes::default());
        ctx.ui_params.insert("fSound0".to_owned(), 0);

        emit_block(
            &store,
            &mut out,
            &RustOptions::default(),
            &std::collections::BTreeSet::new(),
            body,
            1,
            &mut ctx,
        )
        .expect("soundfile UI should be emitted for the faust-rs extension");

        assert!(
            out.contains("ui_interface.add_soundfile(\"sample\", \"sample.wav\", ParamIndex(0));")
        );
    }

    #[test]
    fn rejects_non_module_root() {
        let mut store = FirStore::new();
        let mut b = FirBuilder::new(&mut store);
        let root = b.int32(1);

        let err = generate_rust_module(&store, root, &RustOptions::default())
            .expect_err("non-module roots must fail");
        assert_eq!(err.code(), CodegenErrorCode::RootNotModule);
        assert!(err.to_string().contains("expected FIR module root"));
    }
}
