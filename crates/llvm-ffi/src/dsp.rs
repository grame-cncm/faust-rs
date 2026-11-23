//! Compiled DSP programs and their instances (phase L1, Rust surface).
//!
//! An [`LlvmDspFactory`] is one FIR module compiled by an ORC `LLJIT`; an
//! [`LlvmDspInstance`] is one zeroed `dsp` struct driven through the
//! compiled lifecycle functions. The lifecycle is the C++ contract
//! (`porting/backend-lifecycle-contract-en.md`):
//!
//! - `init = classInit → instanceInit`;
//! - `instanceInit = instanceConstants → instanceResetUserInterface →
//!   instanceClear`, without `classInit`;
//! - every phase runs its compiled FIR body; nothing is cleared or
//!   initialized on the side (the struct is zeroed once, when allocated).
//!
//! `classInit` runs FIR `staticInit`, the function the backends render as
//! `classInit` (it fills the generated tables), when the module has one.
//!
//! The C and C++ API (`llvm_dsp_factory`, UI and metadata callbacks) is
//! phase L3; this is the Rust core it will wrap.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard};

use codegen::backends::cranelift::ExternFunction;
use compiler::{CompileOptionArgs, Compiler, SignalFirLane};
use ffi_common::FaustMemoryManager;
use fir::{FirId, FirStore, FirType};
use llvm_sys::core::{LLVMCreateBuilderInContext, LLVMDisposeBuilder};

use crate::LlvmError;
use crate::jit::{HostJit, Module};
use crate::lower::ir::Ir;
use crate::lower::{Field, LowerOptions, lower_module};
use crate::manifest::{MANIFEST_SYMBOL, Manifest};
use crate::memory::{Allocation, Binding, Mem0Plan, MemoryState, external_names};
use crate::sys::Owned;
use crate::ui::{Control, controls};
use codegen::backends::runtime_descriptor::{RuntimeDescriptor, build_runtime_descriptor};

type InitFn = unsafe extern "C" fn(*mut c_void, i32);
type ResetFn = unsafe extern "C" fn(*mut c_void);
type ComputeFn = unsafe extern "C" fn(*mut c_void, i32, *mut *mut c_void, *mut *mut c_void);

/// Options of an LLVM compilation.
#[derive(Clone, Debug)]
pub struct LlvmCompileOptions {
    /// `-double`: `FAUSTFLOAT` and the internal reals are `double`. Must
    /// match the precision the FIR was produced with.
    pub double: bool,
    /// LLVM optimization level, 0 to 3 (3: `default<O3>`).
    pub opt_level: u32,
    /// Keep the optimized LLVM IR text ([`LlvmDspFactory::ir`]).
    pub keep_ir: bool,
    /// Host functions bound to foreign function names.
    pub extern_functions: HashMap<String, ExternFunction>,
    /// Host addresses bound to `fvariable` names. An unbound one is looked
    /// up among the process's symbols, as the C++ LLVM backend does.
    pub extern_variables: HashMap<String, usize>,
    /// Foreign function names to call among the process's symbols, with the
    /// types of their `ffunction` declaration: C++ `registerForeignFunction`,
    /// which registers a name only.
    pub process_functions: Vec<String>,
    /// `-mem0`: the tables live in storage the host's memory manager
    /// allocates ([`LlvmDspFactory::set_memory_manager`]); instances cannot
    /// be created before one is bound.
    pub mem0: bool,
    /// Experimental: the C++ backend's fast-math flags (`reassoc nnan ninf
    /// nsz arcp contract`) on every floating-point instruction. Off by
    /// default (decision D3: the LLVM output stays bit-identical to the
    /// interpreter's); with it, results differ. `FAUST_RS_LLVM_FAST_MATH=1` turns it on for the C and
    /// C++ API.
    pub fast_math: bool,
}

impl Default for LlvmCompileOptions {
    fn default() -> Self {
        Self {
            double: false,
            opt_level: 3,
            keep_ir: false,
            extern_functions: HashMap::new(),
            extern_variables: HashMap::new(),
            process_functions: Vec::new(),
            mem0: false,
            fast_math: false,
        }
    }
}

/// The compiled code and what the host needs to drive it.
pub(crate) struct Compiled {
    /// `-mem0` binding and class storage. Declared before the engine: its
    /// drop clears the JIT's pointer slots, which must still exist.
    memory: Mutex<MemoryState>,
    /// `-mem0` allocation plan.
    mem0: Option<Mem0Plan>,
    /// Owns the code; every entry point below points into it.
    _jit: HostJit,
    compute: ComputeFn,
    instance_constants: Option<InitFn>,
    instance_reset_user_interface: Option<ResetFn>,
    instance_clear: Option<ResetFn>,
    static_init: Option<InitFn>,
    fields: HashMap<String, Field>,
    runtime: RuntimeDescriptor,
    controls: Vec<Control>,
    layout: Layout,
    num_inputs: usize,
    num_outputs: usize,
    double: bool,
    ir: Option<String>,
    /// What the writers serialize; `None` under `-mem0`.
    code: Option<Code>,
    manifest: Manifest,
}

impl Compiled {
    fn memory_state(&self) -> Result<MutexGuard<'_, MemoryState>, LlvmError> {
        self.memory
            .lock()
            .map_err(|_| LlvmError::Usage("the factory's memory state is poisoned".to_owned()))
    }
}

// SAFETY: every LLJIT mutation happens before `Compiled` is built; afterwards
// it only holds immutable code addresses and metadata. Compiled code may run
// on any thread, each call on the state of one instance; the `Arc` keeps the
// engine alive while any instance or factory can still reach its code (the
// argument onda makes for its `NativeOrcProcess`, plan §2.7).
unsafe impl Send for Compiled {}
// SAFETY: as above; shared access never mutates the engine.
unsafe impl Sync for Compiled {}

/// A FIR module compiled to native code by LLVM.
#[derive(Clone)]
pub struct LlvmDspFactory {
    compiled: Arc<Compiled>,
}

impl std::fmt::Debug for LlvmDspFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlvmDspFactory")
            .field("num_inputs", &self.compiled.num_inputs)
            .field("num_outputs", &self.compiled.num_outputs)
            .field("double", &self.compiled.double)
            .finish_non_exhaustive()
    }
}

impl LlvmDspFactory {
    /// Compiles Faust source: the compiler's FIR (fast lane), then LLVM.
    ///
    /// `argv` holds Faust compile options (`-double`, `-ftz 2`, ...), which
    /// decide [`LlvmCompileOptions::double`].
    ///
    /// # Errors
    /// [`LlvmError::Frontend`] for an invalid option or program, otherwise as
    /// [`Self::from_fir`].
    pub fn from_source(
        name: &str,
        source: &str,
        argv: &[&str],
        opt_level: u32,
    ) -> Result<Self, LlvmError> {
        let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
        let (fir, options) = source_to_fir(name, source, &argv)?;
        Self::from_fir(
            &fir.store,
            fir.module,
            &LlvmCompileOptions {
                double: options.double,
                opt_level,
                mem0: options.memory_manager,
                ..LlvmCompileOptions::default()
            },
        )
    }

    /// Compiles a Faust file. `argv` holds Faust compile options and `-I`
    /// import directories, read as the Cranelift factory reads them (the
    /// file's directory and `FAUST_LIB_PATH` are searched too).
    ///
    /// # Errors
    /// As [`Self::from_source`].
    pub fn from_file(
        path: &std::path::Path,
        argv: &[&str],
        opt_level: u32,
    ) -> Result<Self, LlvmError> {
        let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
        let (fir, options) = file_to_fir(path, &argv)?;
        Self::from_fir(
            &fir.store,
            fir.module,
            &LlvmCompileOptions {
                double: options.double,
                opt_level,
                mem0: options.memory_manager,
                ..LlvmCompileOptions::default()
            },
        )
    }

    /// Compiles a FIR module.
    ///
    /// Generated-table sub-modules are first flattened into the module, their
    /// state merged into the `dsp` struct, as for the Cranelift backend.
    ///
    /// # Errors
    /// [`LlvmError::Unsupported`] for a FIR construct the backend does not
    /// lower yet (there is no silent fallback), or the failing LLVM step.
    pub fn from_fir(
        store: &FirStore,
        module: FirId,
        options: &LlvmCompileOptions,
    ) -> Result<Self, LlvmError> {
        let flattened = if fir::subcontainer::has_sub_modules(store, module) {
            Some(
                fir::subcontainer::flatten_sub_modules_owned(
                    store,
                    module,
                    fir::subcontainer::SubModuleStatePolicy::MergedStructFields,
                )
                .map_err(|err| {
                    LlvmError::Unsupported(format!("flattening generated tables: {err}"))
                })?,
            )
        } else {
            None
        };
        let (store, module) = flattened.as_ref().map_or((store, module), |(s, m)| (s, *m));
        let compiled = compile(store, module, options)?;
        Ok(Self {
            compiled: Arc::new(compiled),
        })
    }

    /// Number of audio inputs.
    #[must_use]
    pub fn num_inputs(&self) -> usize {
        self.compiled.num_inputs
    }

    /// Number of audio outputs.
    #[must_use]
    pub fn num_outputs(&self) -> usize {
        self.compiled.num_outputs
    }

    /// Whether samples are `double` (`-double`).
    #[must_use]
    pub fn is_double(&self) -> bool {
        self.compiled.double
    }

    /// The optimized LLVM IR, when compiled with
    /// [`LlvmCompileOptions::keep_ir`].
    #[must_use]
    pub fn ir(&self) -> Option<&str> {
        self.compiled.ir.as_deref()
    }

    pub(crate) fn from_compiled(compiled: Compiled) -> Self {
        Self {
            compiled: Arc::new(compiled),
        }
    }

    /// What the writers serialize; `None` under `-mem0`.
    pub(crate) fn code(&self) -> Option<&Code> {
        self.compiled.code.as_ref()
    }

    /// Whether the experimental fast-math flags were applied.
    pub(crate) fn fast_math(&self) -> bool {
        self.compiled.manifest.fast_math
    }

    /// The class name of the compiled module (the suffix of its functions).
    pub(crate) fn class_name(&self) -> &str {
        &self.compiled.manifest.class
    }

    /// The FIR-derived descriptor the C API replays (UI, metadata).
    pub(crate) fn runtime(&self) -> &RuntimeDescriptor {
        &self.compiled.runtime
    }

    /// The widgets of the program, in declaration order.
    #[must_use]
    pub fn controls(&self) -> &[Control] {
        &self.compiled.controls
    }

    /// The byte offset of the `dsp` struct field `name`, from LLVM's data
    /// layout.
    #[must_use]
    pub fn field_offset(&self, name: &str) -> Option<u64> {
        self.compiled.fields.get(name).map(|field| field.offset)
    }

    /// The size of the `dsp` struct in bytes.
    #[must_use]
    pub fn state_size(&self) -> usize {
        self.compiled.layout.size()
    }

    /// A new instance, its state zeroed and not initialized.
    ///
    /// Under `-mem0` its object and tables come from the bound memory
    /// manager, and the class tables are allocated with the first instance.
    ///
    /// # Errors
    /// [`LlvmError::Usage`] for a `-mem0` factory with no memory manager, or
    /// when the manager fails or returns misaligned storage.
    pub fn create_instance(&self) -> Result<LlvmDspInstance, LlvmError> {
        let Some(plan) = self.compiled.mem0.as_ref() else {
            // SAFETY: the layout has a non-zero size (at least 1 byte).
            let state = unsafe { alloc_zeroed(self.compiled.layout) };
            if state.is_null() {
                std::alloc::handle_alloc_error(self.compiled.layout);
            }
            return Ok(LlvmDspInstance {
                compiled: Arc::clone(&self.compiled),
                state,
                storage: Storage::Rust,
            });
        };
        let mut memory = self.compiled.memory_state()?;
        let binding = memory.binding.ok_or_else(|| {
            LlvmError::Usage(
                "a -mem0 factory needs a memory manager before its first instance".to_owned(),
            )
        })?;
        if memory.class.is_none() {
            memory.class = Some(plan.allocate_class(binding)?);
        }
        let (object, buffers) = plan.allocate_instance(binding)?;
        memory.live_instances += 1;
        Ok(LlvmDspInstance {
            compiled: Arc::clone(&self.compiled),
            state: object.as_ptr(),
            storage: Storage::Managed {
                object: Some(object),
                buffers,
            },
        })
    }

    /// Whether the factory was compiled with `-mem0`.
    #[must_use]
    pub fn is_mem0(&self) -> bool {
        self.compiled.mem0.is_some()
    }

    /// Binds the host's memory manager to a `-mem0` factory, describing its
    /// zones to it (`begin`, `info`, `end`). The table is copied; its context
    /// and callbacks must outlive the factory and its instances.
    ///
    /// # Errors
    /// [`LlvmError::Usage`] for a factory without `-mem0`, an incompatible
    /// table, or a different manager once storage was allocated.
    pub fn set_memory_manager(&self, manager: &FaustMemoryManager) -> Result<(), LlvmError> {
        self.bind(Binding::from_v1(manager)?)
    }

    /// Binds a manager (the versioned ABI or the C++ `MemoryManagerGlue`).
    pub(crate) fn bind(&self, binding: Binding) -> Result<(), LlvmError> {
        let plan = self.compiled.mem0.as_ref().ok_or_else(|| {
            LlvmError::Usage("the factory was not compiled with -mem0".to_owned())
        })?;
        let mut memory = self.compiled.memory_state()?;
        if let Some(current) = memory.binding {
            if current.same_identity(binding) {
                return Ok(());
            }
            if memory.class.is_some() || memory.live_instances != 0 {
                return Err(LlvmError::Usage(
                    "cannot replace a memory manager once storage was allocated with it".to_owned(),
                ));
            }
        }
        binding.describe(&plan.analysis)?;
        memory.binding = Some(binding);
        Ok(())
    }

    /// The `-mem0` analysis (zones and compute cost), for the factory JSON.
    pub(crate) fn mem0_analysis(&self) -> Option<&codegen::memory_layout::Mem0Analysis> {
        self.compiled.mem0.as_ref().map(|plan| &plan.analysis)
    }
}

/// Faust source to FIR (fast lane) with the options of `argv` (`-I` adds
/// import directories).
pub(crate) fn source_to_fir(
    name: &str,
    source: &str,
    argv: &[String],
) -> Result<(compiler::FirCompileOutput, CompileOptionArgs), LlvmError> {
    let options = CompileOptionArgs::from_argv(argv).map_err(LlvmError::Frontend)?;
    let search_paths = ffi_common::args::parse_ffi_compile_args(argv)
        .map_err(LlvmError::Frontend)?
        .search_paths;
    let fir = options
        .apply(Compiler::new())
        .compile_source_to_fir_with_lane_and_search_paths(
            name,
            source,
            &search_paths,
            SignalFirLane::TransformFastLane,
        )
        .map_err(|err| LlvmError::Frontend(err.to_string()))?;
    Ok((fir, options))
}

/// A Faust file to FIR, with the search-path rules of the Cranelift factory.
pub(crate) fn file_to_fir(
    path: &std::path::Path,
    argv: &[String],
) -> Result<(compiler::FirCompileOutput, CompileOptionArgs), LlvmError> {
    let options = CompileOptionArgs::from_argv(argv).map_err(LlvmError::Frontend)?;
    let extra = ffi_common::args::parse_ffi_compile_args(argv)
        .map_err(LlvmError::Frontend)?
        .search_paths;
    let search_paths = compiler::merge_import_search_paths(path, &extra);
    let fir = options
        .apply(Compiler::new())
        .compile_file_to_fir_with_lane(path, &search_paths, SignalFirLane::TransformFastLane)
        .map_err(|err| LlvmError::Frontend(err.to_string()))?;
    Ok((fir, options))
}

fn compile(
    store: &FirStore,
    module: FirId,
    options: &LlvmCompileOptions,
) -> Result<Compiled, LlvmError> {
    let analysis = if options.mem0 {
        Some(
            codegen::memory_layout::analyze_mem0(
                store,
                module,
                &codegen::memory_layout::Mem0AnalysisOptions::native(
                    // The native-JIT object model, which the LLVM struct
                    // follows: no object prefix, flattened sub-modules,
                    // class zones allocated at instance creation.
                    codegen::memory_layout::MemoryLayoutFlavor::Cranelift,
                    options.double,
                ),
            )
            .map_err(|err| LlvmError::Unsupported(format!("-mem0: {err}")))?,
        )
    } else {
        None
    };
    let (external_fields, external_statics) =
        analysis.as_ref().map(external_names).unwrap_or_default();
    let external_fields: std::collections::HashSet<String> = external_fields.into_iter().collect();
    let external_statics: std::collections::HashSet<String> =
        external_statics.into_iter().collect();
    let jit = HostJit::new()?;
    let triple = jit.triple();
    let target = Module::new("faust_dsp", &triple, &jit.data_layout())?;
    // SAFETY: the builder belongs to the module's context and is disposed of
    // before the module moves into the engine.
    let lowered = unsafe {
        let builder = Owned::new(
            LLVMCreateBuilderInContext(target.context()),
            LLVMDisposeBuilder,
        );
        let ir = Ir::new(
            target.context(),
            target.raw(),
            builder.get(),
            options.double,
        );
        lower_module(
            ir,
            store,
            module,
            &LowerOptions {
                externs: &options.extern_functions,
                process_functions: &options.process_functions,
                external_fields: &external_fields,
                external_statics: &external_statics,
            },
        )?
    };
    let runtime = build_runtime_descriptor(store, module).map_err(LlvmError::Unsupported)?;
    let functions: Vec<String> = lowered.functions.iter().cloned().collect();
    let mut manifest = Manifest::build(
        &lowered.class,
        lowered.num_inputs,
        lowered.num_outputs,
        options.double,
        crate::opt::host_target(),
        lowered.size,
        lowered.align,
        &lowered.fields,
        &functions,
        &lowered.host_symbols,
        &runtime,
    )?;
    manifest.fast_math = options.fast_math;
    // Under -mem0 the struct holds pointers into the host's storage, which
    // a reloaded factory could not rebind yet (phase L4 refuses it).
    if analysis.is_none() {
        target.set_string_constant(MANIFEST_SYMBOL, &manifest.to_json()?)?;
    }
    if options.fast_math {
        crate::opt::apply_fast_math(&target);
    }
    target.verify()?;
    crate::opt::optimize(&target, &triple, options.opt_level)?;
    target.verify()?;
    let ir = options.keep_ir.then(|| target.print());
    let code = analysis.is_none().then(|| Code::Bitcode(target.bitcode()));
    let mut symbols = lowered.host_symbols;
    symbols.extend(
        options
            .extern_variables
            .iter()
            .map(|(name, address)| (name.clone(), *address)),
    );
    jit.define_absolute(&symbols)?;
    jit.add_process_symbols()?;
    jit.add_module(target)?;
    assemble(jit, manifest, runtime, analysis, ir, code)
}

/// The serializable form a factory keeps (phase L4): the optimized bitcode,
/// or the object file it was read from.
#[derive(Clone)]
pub(crate) enum Code {
    Bitcode(Vec<u8>),
    Object(Vec<u8>),
}

/// Builds the factory around an engine holding its compiled module, from
/// what the manifest says of it: a fresh compilation and a reload share
/// this.
pub(crate) fn assemble(
    jit: HostJit,
    manifest: Manifest,
    runtime: RuntimeDescriptor,
    analysis: Option<codegen::memory_layout::Mem0Analysis>,
    ir: Option<String>,
    code: Option<Code>,
) -> Result<Compiled, LlvmError> {
    let entry = |name: &str| -> Result<Option<usize>, LlvmError> {
        if !manifest.functions.iter().any(|f| f == name) {
            return Ok(None);
        }
        jit.lookup(&format!("{name}{}", manifest.class))
            .map(|address| Some(address as usize))
    };
    let controls = controls(&runtime);
    // SAFETY: each address is the compiled FIR function of that name, whose
    // LLVM signature (`lower::declare_functions`, from the FIR declaration)
    // is the one transmuted to: `(dsp*, int)`, `(dsp*)` or the `compute`
    // signature, all with the C calling convention. A reloaded module is one
    // this crate wrote, with the manifest it embedded.
    unsafe {
        let compute = entry("compute")?
            .ok_or_else(|| LlvmError::Unsupported("the module has no `compute`".to_owned()))?;
        let compute = std::mem::transmute::<usize, ComputeFn>(compute);
        let init_fn = |address: Option<usize>| {
            address.map(|address| std::mem::transmute::<usize, InitFn>(address))
        };
        let reset_fn = |address: Option<usize>| {
            address.map(|address| std::mem::transmute::<usize, ResetFn>(address))
        };
        let instance_constants = init_fn(entry("instanceConstants")?);
        let static_init = init_fn(entry("staticInit")?);
        let instance_reset_user_interface = reset_fn(entry("instanceResetUserInterface")?);
        let instance_clear = reset_fn(entry("instanceClear")?);
        let size = usize::try_from(manifest.size)
            .map_err(|_| LlvmError::Unsupported("the dsp struct does not fit in memory".into()))?;
        let align = (manifest.align as usize).max(16);
        let layout = Layout::from_size_align(size.max(1), align)
            .map_err(|err| LlvmError::Unsupported(format!("dsp struct layout: {err}")))?;
        let fields = manifest.fields()?;
        let mem0 = match analysis {
            Some(analysis) => Some(mem0_plan(
                analysis,
                &fields,
                (size, manifest.align as usize),
                &jit,
            )?),
            None => None,
        };
        Ok(Compiled {
            memory: Mutex::new(MemoryState::default()),
            mem0,
            _jit: jit,
            compute,
            instance_constants,
            instance_reset_user_interface,
            instance_clear,
            static_init,
            fields,
            runtime,
            controls,
            layout,
            num_inputs: manifest.num_inputs,
            num_outputs: manifest.num_outputs,
            double: manifest.double,
            ir,
            code,
            manifest,
        })
    }
}

/// The `-mem0` allocation plan: the analysis's zones, placed in this JIT.
fn mem0_plan(
    analysis: codegen::memory_layout::Mem0Analysis,
    fields: &HashMap<String, Field>,
    (struct_size, struct_align): (usize, usize),
    jit: &HostJit,
) -> Result<Mem0Plan, LlvmError> {
    use codegen::memory_layout::{MemoryRole, MemoryScope};
    let bad = |message: String| LlvmError::Unsupported(format!("-mem0: {message}"));
    let to_usize = |value: u64, what: &str| {
        usize::try_from(value).map_err(|_| bad(format!("{what} does not fit in memory")))
    };
    let zones = &analysis.memory_layout.zones;
    let object = zones
        .iter()
        .find(|zone| zone.role == MemoryRole::DspObject)
        .ok_or_else(|| bad("the layout has no DSP object zone".to_owned()))?;
    let object_size = to_usize(object.size_bytes, "the DSP object")?;
    let object_align = to_usize(object.alignment, "the DSP object alignment")?;
    if object_size < struct_size || object_align < struct_align {
        return Err(bad(format!(
            "the analysis's DSP object ({object_size} bytes, aligned {object_align}) \
             does not hold the LLVM struct ({struct_size} bytes, aligned {struct_align})"
        )));
    }
    let mut instance_zones = Vec::new();
    for zone in zones.iter().filter(|zone| {
        zone.runtime_allocated
            && zone.scope == MemoryScope::Instance
            && zone.role == MemoryRole::InstanceBuffer
    }) {
        let field = fields
            .get(&zone.name)
            .filter(|field| field.external)
            .ok_or_else(|| {
                bad(format!(
                    "instance zone `{}` has no pointer field",
                    zone.name
                ))
            })?;
        instance_zones.push((
            zone.name.clone(),
            field.offset as usize,
            to_usize(zone.size_bytes, &zone.name)?,
            to_usize(zone.alignment, &zone.name)?,
        ));
    }
    let mut class_zones = Vec::new();
    for zone in zones.iter().filter(|zone| {
        zone.runtime_allocated
            && zone.scope == MemoryScope::Class
            && zone.role == MemoryRole::StaticTable
    }) {
        let slot = jit.lookup(&zone.name)? as usize;
        class_zones.push((
            zone.name.clone(),
            slot,
            to_usize(zone.size_bytes, &zone.name)?,
            to_usize(zone.alignment, &zone.name)?,
        ));
    }
    Ok(Mem0Plan {
        analysis,
        object: (object_size, object_align),
        instance_zones,
        class_zones,
    })
}

/// One instance of an [`LlvmDspFactory`]: its `dsp` struct.
pub struct LlvmDspInstance {
    compiled: Arc<Compiled>,
    /// The `dsp` struct: Rust-allocated, or the manager's object.
    state: *mut u8,
    storage: Storage,
}

/// Who owns an instance's storage.
enum Storage {
    /// `state` is a Rust allocation of the factory's layout.
    Rust,
    /// `-mem0`: the manager's object and instance buffers.
    Managed {
        object: Option<Allocation>,
        buffers: Vec<Allocation>,
    },
}

// SAFETY: the instance owns its state exclusively; the compiled code it
// shares is `Sync` (see `Compiled`). `&mut self` serializes every call.
unsafe impl Send for LlvmDspInstance {}

impl Drop for LlvmDspInstance {
    fn drop(&mut self) {
        match &mut self.storage {
            // SAFETY: allocated with this layout in `create_instance`.
            Storage::Rust => unsafe { dealloc(self.state, self.compiled.layout) },
            Storage::Managed { object, buffers } => {
                // The buffers in reverse allocation order, then the object.
                while buffers.pop().is_some() {}
                object.take();
                if let Ok(mut memory) = self.compiled.memory.lock() {
                    memory.live_instances = memory.live_instances.saturating_sub(1);
                }
            }
        }
    }
}

impl std::fmt::Debug for LlvmDspInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlvmDspInstance").finish_non_exhaustive()
    }
}

impl LlvmDspInstance {
    fn dsp(&mut self) -> *mut c_void {
        self.state.cast()
    }

    /// `classInit` then `instanceInit`.
    pub fn init(&mut self, sample_rate: i32) {
        self.class_init(sample_rate);
        self.instance_init(sample_rate);
    }

    /// The compiled `staticInit`, which fills the generated tables.
    ///
    /// Under `-mem0` the class tables are the factory's: they are filled once
    /// per sample rate, whichever instance asks first.
    pub fn class_init(&mut self, sample_rate: i32) {
        let Some(static_init) = self.compiled.static_init else {
            return;
        };
        if self.compiled.mem0.is_some() {
            let compiled = Arc::clone(&self.compiled);
            let Ok(mut memory) = compiled.memory.lock() else {
                return;
            };
            if memory.class_sample_rate == Some(sample_rate) {
                return;
            }
            // SAFETY: the compiled function on this instance's state; the
            // class tables it fills were allocated with this instance.
            unsafe { static_init(self.dsp(), sample_rate) };
            memory.class_sample_rate = Some(sample_rate);
            return;
        }
        // SAFETY: the compiled function on this instance's state.
        unsafe { static_init(self.dsp(), sample_rate) };
    }

    /// `instanceConstants`, `instanceResetUserInterface`, `instanceClear`.
    pub fn instance_init(&mut self, sample_rate: i32) {
        self.instance_constants(sample_rate);
        self.instance_reset_user_interface();
        self.instance_clear();
    }

    /// The compiled `instanceConstants`.
    pub fn instance_constants(&mut self, sample_rate: i32) {
        if let Some(function) = self.compiled.instance_constants {
            // SAFETY: as in `class_init`.
            unsafe { function(self.dsp(), sample_rate) };
        }
    }

    /// The compiled `instanceResetUserInterface`.
    pub fn instance_reset_user_interface(&mut self) {
        if let Some(function) = self.compiled.instance_reset_user_interface {
            // SAFETY: as in `class_init`.
            unsafe { function(self.dsp()) };
        }
    }

    /// The compiled `instanceClear`.
    pub fn instance_clear(&mut self) {
        if let Some(function) = self.compiled.instance_clear {
            // SAFETY: as in `class_init`.
            unsafe { function(self.dsp()) };
        }
    }

    /// Number of audio inputs.
    #[must_use]
    pub fn num_inputs(&self) -> usize {
        self.compiled.num_inputs
    }

    /// Number of audio outputs.
    #[must_use]
    pub fn num_outputs(&self) -> usize {
        self.compiled.num_outputs
    }

    /// Runs `compute` on `count` single-precision frames.
    ///
    /// # Errors
    /// [`LlvmError::Usage`] when the program is `-double`, a channel count
    /// differs from the program's, or a buffer is shorter than `count`.
    pub fn compute(
        &mut self,
        count: usize,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
    ) -> Result<(), LlvmError> {
        if self.compiled.double {
            return Err(LlvmError::Usage(
                "`compute` on a -double program: use `compute_f64`".to_owned(),
            ));
        }
        let mut ins: Vec<*mut c_void> = inputs.iter().map(|b| b.as_ptr() as *mut c_void).collect();
        let mut outs: Vec<*mut c_void> =
            outputs.iter_mut().map(|b| b.as_mut_ptr().cast()).collect();
        let lengths = inputs
            .iter()
            .map(|b| b.len())
            .chain(outputs.iter().map(|b| b.len()));
        self.run(count, lengths, &mut ins, &mut outs)
    }

    /// Runs `compute` on `count` double-precision frames (`-double`).
    ///
    /// # Errors
    /// As [`Self::compute`], the precision reversed.
    pub fn compute_f64(
        &mut self,
        count: usize,
        inputs: &[&[f64]],
        outputs: &mut [&mut [f64]],
    ) -> Result<(), LlvmError> {
        if !self.compiled.double {
            return Err(LlvmError::Usage(
                "`compute_f64` on a single-precision program: use `compute`".to_owned(),
            ));
        }
        let mut ins: Vec<*mut c_void> = inputs.iter().map(|b| b.as_ptr() as *mut c_void).collect();
        let mut outs: Vec<*mut c_void> =
            outputs.iter_mut().map(|b| b.as_mut_ptr().cast()).collect();
        let lengths = inputs
            .iter()
            .map(|b| b.len())
            .chain(outputs.iter().map(|b| b.len()));
        self.run(count, lengths, &mut ins, &mut outs)
    }

    fn run(
        &mut self,
        count: usize,
        mut lengths: impl Iterator<Item = usize>,
        ins: &mut [*mut c_void],
        outs: &mut [*mut c_void],
    ) -> Result<(), LlvmError> {
        if ins.len() != self.compiled.num_inputs || outs.len() != self.compiled.num_outputs {
            return Err(LlvmError::Usage(format!(
                "{} inputs and {} outputs given, the program has {} and {}",
                ins.len(),
                outs.len(),
                self.compiled.num_inputs,
                self.compiled.num_outputs
            )));
        }
        if lengths.any(|len| len < count) {
            return Err(LlvmError::Usage(format!(
                "a buffer is shorter than {count} frames"
            )));
        }
        let count = i32::try_from(count)
            .map_err(|_| LlvmError::Usage(format!("{count} frames exceed `int`")))?;
        // SAFETY: the compiled `compute` on this instance's state, with
        // channel arrays of the program's arity whose buffers hold `count`
        // samples of its precision.
        unsafe {
            (self.compiled.compute)(self.dsp(), count, ins.as_mut_ptr(), outs.as_mut_ptr());
        }
        Ok(())
    }

    /// The value of the scalar `dsp` field `name` (a control's zone, a state
    /// variable), or `None` if there is no such scalar field.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<f64> {
        let field = self.compiled.fields.get(name)?;
        let ptr = self.state.wrapping_add(field.offset as usize);
        // SAFETY: the field lies inside the state, at an offset aligned for
        // its type by the data layout.
        unsafe {
            Some(match self.canon(&field.typ)? {
                FirType::Int32 => f64::from(ptr.cast::<i32>().read()),
                FirType::Int64 => ptr.cast::<i64>().read() as f64,
                FirType::Bool => f64::from(ptr.read()),
                FirType::Float32 => f64::from(ptr.cast::<f32>().read()),
                FirType::Float64 => ptr.cast::<f64>().read(),
                _ => return None,
            })
        }
    }

    /// Writes `value`, converted to the field's type, to the scalar `dsp`
    /// field `name`. Returns whether there is such a field.
    pub fn set_field(&mut self, name: &str, value: f64) -> bool {
        let Some(field) = self.compiled.fields.get(name) else {
            return false;
        };
        let Some(typ) = self.canon(&field.typ) else {
            return false;
        };
        let ptr = self.state.wrapping_add(field.offset as usize);
        // SAFETY: as in `field`.
        unsafe {
            match typ {
                FirType::Int32 => ptr.cast::<i32>().write(value as i32),
                FirType::Int64 => ptr.cast::<i64>().write(value as i64),
                FirType::Bool => ptr.write(u8::from(value != 0.0)),
                FirType::Float32 => ptr.cast::<f32>().write(value as f32),
                FirType::Float64 => ptr.cast::<f64>().write(value),
                _ => return false,
            }
        }
        true
    }

    /// The address of the `dsp` field `name` in this instance's state: a
    /// widget zone for the C API's `UIGlue` replay.
    pub(crate) fn field_ptr(&mut self, name: &str) -> Option<*mut u8> {
        let field = self.compiled.fields.get(name)?;
        Some(self.state.wrapping_add(field.offset as usize))
    }

    /// The sample rate the compiled `instanceConstants` stored, read from
    /// the descriptor's sample-rate field (C++ `getSampleRate`), or 0.
    pub(crate) fn sample_rate(&self) -> i32 {
        self.compiled
            .runtime
            .sample_rate_fields
            .iter()
            .find_map(|name| self.field(name))
            .map_or(0, |rate| rate as i32)
    }

    /// Runs `compute` on raw channel arrays, as the C API receives them.
    ///
    /// # Safety
    ///
    /// `inputs` and `outputs` must point to the program's number of channel
    /// pointers, each to at least `count` samples of its precision.
    pub(crate) unsafe fn compute_raw(
        &mut self,
        count: i32,
        inputs: *mut *mut c_void,
        outputs: *mut *mut c_void,
    ) {
        // SAFETY: the caller's contract; the state is this instance's.
        unsafe { (self.compiled.compute)(self.dsp(), count, inputs, outputs) };
    }

    /// Writes `pointer` to the pointer field `name`: a soundfile zone, which
    /// holds a `Soundfile*`. Returns whether there is such a field.
    ///
    /// # Safety
    ///
    /// `pointer` must stay valid, and point to what the compiled code reads
    /// through that field (a C++-layout `Soundfile` for a soundfile zone),
    /// for as long as this instance computes.
    pub unsafe fn set_pointer_field(&mut self, name: &str, pointer: *mut c_void) -> bool {
        let Some(field) = self.compiled.fields.get(name) else {
            return false;
        };
        if !matches!(field.typ, FirType::Sound | FirType::Ptr(_)) {
            return false;
        }
        let ptr = self.state.wrapping_add(field.offset as usize);
        // SAFETY: a pointer-sized, pointer-aligned field inside the state.
        unsafe { ptr.cast::<*mut c_void>().write(pointer) };
        true
    }

    /// A scalar field type with `FaustFloat` resolved; `None` for a table.
    fn canon(&self, typ: &FirType) -> Option<FirType> {
        match typ {
            FirType::FaustFloat if self.compiled.double => Some(FirType::Float64),
            FirType::FaustFloat => Some(FirType::Float32),
            FirType::Array(..) | FirType::Ptr(_) | FirType::Sound => None,
            other => Some(other.clone()),
        }
    }
}
