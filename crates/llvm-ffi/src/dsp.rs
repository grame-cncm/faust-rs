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
use std::sync::Arc;

use codegen::backends::cranelift::ExternFunction;
use compiler::{CompileOptionArgs, Compiler, SignalFirLane};
use fir::{FirId, FirStore, FirType};
use llvm_sys::core::{LLVMCreateBuilderInContext, LLVMDisposeBuilder};

use crate::LlvmError;
use crate::jit::{HostJit, Module};
use crate::lower::ir::Ir;
use crate::lower::{Field, LowerOptions, lower_module};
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
        }
    }
}

/// The compiled code and what the host needs to drive it.
struct Compiled {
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
    #[must_use]
    pub fn create_instance(&self) -> LlvmDspInstance {
        // SAFETY: the layout has a non-zero size (at least 1 byte).
        let state = unsafe { alloc_zeroed(self.compiled.layout) };
        if state.is_null() {
            std::alloc::handle_alloc_error(self.compiled.layout);
        }
        LlvmDspInstance {
            compiled: Arc::clone(&self.compiled),
            state,
        }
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
    refuse_unsupported_options(&options)?;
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
    refuse_unsupported_options(&options)?;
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

/// Refuses the compile options the backend does not implement, rather than
/// compiling something else than what was asked.
pub(crate) fn refuse_unsupported_options(options: &CompileOptionArgs) -> Result<(), LlvmError> {
    if options.memory_manager {
        return Err(LlvmError::Unsupported(
            "-mem0: the custom memory manager is not implemented by the LLVM backend yet"
                .to_owned(),
        ));
    }
    Ok(())
}

fn compile(
    store: &FirStore,
    module: FirId,
    options: &LlvmCompileOptions,
) -> Result<Compiled, LlvmError> {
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
            },
        )?
    };
    let runtime = build_runtime_descriptor(store, module).map_err(LlvmError::Unsupported)?;
    let controls = controls(&runtime);
    target.verify()?;
    crate::opt::optimize(&target, &triple, options.opt_level)?;
    target.verify()?;
    let ir = options.keep_ir.then(|| target.print());
    let mut symbols = lowered.host_symbols.clone();
    symbols.extend(
        options
            .extern_variables
            .iter()
            .map(|(name, address)| (name.clone(), *address)),
    );
    jit.define_absolute(&symbols)?;
    jit.add_process_symbols()?;
    jit.add_module(target)?;

    let entry = |name: &str| -> Result<Option<usize>, LlvmError> {
        if !lowered.functions.contains(name) {
            return Ok(None);
        }
        jit.lookup(&format!("{name}{}", lowered.class))
            .map(|address| Some(address as usize))
    };
    // SAFETY: each address is the compiled FIR function of that name, whose
    // LLVM signature (`lower::declare_functions`, from the FIR declaration)
    // is the one transmuted to: `(dsp*, int)`, `(dsp*)` or the `compute`
    // signature, all with the C calling convention.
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
        let align = (lowered.align as usize).max(16);
        let layout = Layout::from_size_align((lowered.size as usize).max(1), align)
            .map_err(|err| LlvmError::Unsupported(format!("dsp struct layout: {err}")))?;
        Ok(Compiled {
            _jit: jit,
            compute,
            instance_constants,
            instance_reset_user_interface,
            instance_clear,
            static_init,
            fields: lowered.fields.into_iter().collect(),
            runtime,
            controls,
            layout,
            num_inputs: lowered.num_inputs,
            num_outputs: lowered.num_outputs,
            double: options.double,
            ir,
        })
    }
}

/// One instance of an [`LlvmDspFactory`]: its `dsp` struct.
pub struct LlvmDspInstance {
    compiled: Arc<Compiled>,
    state: *mut u8,
}

// SAFETY: the instance owns its state exclusively; the compiled code it
// shares is `Sync` (see `Compiled`). `&mut self` serializes every call.
unsafe impl Send for LlvmDspInstance {}

impl Drop for LlvmDspInstance {
    fn drop(&mut self) {
        // SAFETY: allocated with this layout in `create_instance`.
        unsafe { dealloc(self.state, self.compiled.layout) };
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
    pub fn class_init(&mut self, sample_rate: i32) {
        if let Some(static_init) = self.compiled.static_init {
            // SAFETY: the compiled function on this instance's state.
            unsafe { static_init(self.dsp(), sample_rate) };
        }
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
