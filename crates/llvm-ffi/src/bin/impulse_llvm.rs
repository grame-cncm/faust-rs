//! LLVM impulse runner — the LLVM-backend counterpart of `impulse-cranelift`
//! for the `tests/impulse-tests` harness (`Make.llvm`, `Make.mem0`).
//!
//! It compiles one DSP through the libfaust LLVM C API (`llvm-dsp-c.h`, as a
//! C host would) and runs the scalar impulse pass (SR 44100, block 64,
//! impulse on frame 0, buttons pressed during the first block, the reference
//! soundfile installed), printing the reference `.ir` text format with the
//! same `normalize()` zero-clamp. With `-mem0` it binds an auditing memory
//! manager (`setCLLVMMemoryManager`) and checks, after the factory is
//! deleted, that every allocation matched a described zone and was given
//! back. With `--via bitcode|ir|machine` it renders the factory written in
//! that form and read back through the C API (phase L4) instead.
//!
//! Usage: `impulse-llvm <file.dsp> [-n <frames>] [-I <dir>]...
//! [--opt-level 0..3] [--json-output <file>] [--via <form>] [compile
//! options]`, the compile options being those of `faust-rs` (`-double`,
//! `-vec`, `-ss <n>`, `-mem0`).

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::iter;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;
use std::thread;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use ffi_common::soundfile::{TestSoundfile, soundfile_part_count};
use ffi_common::{FAUST_MEMORY_MANAGER_ABI_VERSION, FaustMemoryManager, FaustMemoryType, UIGlue};
use llvm_ffi::capi::factory::{
    createCDSPFactoryFromFile, deleteCDSPFactory, getCDSPFactoryJSON, setCLLVMMemoryManager,
};
use llvm_ffi::capi::instance::{
    buildUserInterfaceCDSPInstance, computeCDSPInstance, createCDSPInstance,
    getNumInputsCDSPInstance, getNumOutputsCDSPInstance, initCDSPInstance,
};
use llvm_ffi::capi::serial::{
    readCDSPFactoryFromBitcode, readCDSPFactoryFromIR, readCDSPFactoryFromMachine,
    writeCDSPFactoryToBitcode, writeCDSPFactoryToIR, writeCDSPFactoryToMachine,
};

const SAMPLE_RATE: i32 = 44100;
const BLOCK_SIZE: usize = 64;
const DEFAULT_FRAMES: usize = 15000;

#[derive(Debug, Parser)]
#[command(
    name = "impulse-llvm",
    version,
    about = "Compile a Faust DSP with the LLVM backend and emit its scalar impulse response",
    args_override_self = true
)]
struct CliArgs {
    /// Faust DSP source file.
    #[arg(value_name = "FILE")]
    dsp: String,

    /// Number of impulse-response frames to emit.
    #[arg(short = 'n', long = "frames", default_value_t = DEFAULT_FRAMES)]
    frames: usize,

    /// Add a Faust library import directory.
    #[arg(short = 'I', long = "import-dir", value_name = "DIR")]
    import_dirs: Vec<String>,

    /// The compile options, `faust-rs`'s own declaration: `-double`/`-single`,
    /// `-vec`/`-vs`/`-lv`, `-ss`, `-table-init`, `-mem0`, ...
    #[command(flatten)]
    compile: compiler::CompileOptionArgs,

    /// Write the factory JSON.
    #[arg(long = "json-output", value_name = "FILE")]
    json_output: Option<PathBuf>,

    /// LLVM optimization level (`0` = none, `3` = `default<O3>`).
    #[arg(long = "opt-level", default_value_t = 3, value_parser = clap::value_parser!(u32).range(0..=3))]
    opt_level: u32,

    /// Render a factory written through the C API in this form and read back
    /// (phase L4), instead of the compiled one.
    #[arg(long = "via", value_enum)]
    via: Option<Via>,
}

/// A serialized form of `--via`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum Via {
    /// `writeCDSPFactoryToBitcode` then `readCDSPFactoryFromBitcode`.
    Bitcode,
    /// `writeCDSPFactoryToIR` then `readCDSPFactoryFromIR`.
    Ir,
    /// `writeCDSPFactoryToMachine` then `readCDSPFactoryFromMachine`.
    Machine,
}

struct Options {
    dsp: String,
    frames: usize,
    double: bool,
    mem0: bool,
    argv: Vec<String>,
    json_output: Option<PathBuf>,
    opt_level: u32,
    via: Option<Via>,
}

fn main() -> ExitCode {
    let options = match parse_args_from(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            let exit_code = error.exit_code();
            let _ = error.print();
            return ExitCode::from(exit_code as u8);
        }
    };
    // The front end can recurse deeply; run on a large stack, as the other
    // runners do.
    let result = thread::Builder::new()
        .name("impulse-llvm".to_owned())
        .stack_size(256 * 1024 * 1024)
        .spawn(move || run(&options))
        .expect("spawn worker thread")
        .join()
        .expect("join worker thread");
    match result {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("impulse-llvm: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Parses argv after mapping the C++ single-dash spellings to the long flags
/// of `faust-rs` ([`compiler::normalize_legacy_args`]).
fn parse_args_from<I, T>(args: I) -> Result<Options, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<String>,
{
    let normalized = iter::once("impulse-llvm".to_owned()).chain(compiler::normalize_legacy_args(
        args.into_iter().map(Into::into),
    ));
    let args = CliArgs::try_parse_from(normalized)?;
    args.compile
        .require_block_compute()
        .map_err(|message| CliArgs::command().error(ErrorKind::ArgumentConflict, message))?;
    let mut argv = args.compile.to_argv();
    for dir in &args.import_dirs {
        argv.push("-I".to_owned());
        argv.push(dir.clone());
    }
    Ok(Options {
        dsp: args.dsp,
        frames: args.frames,
        double: args.compile.double,
        mem0: args.compile.memory_manager,
        argv,
        json_output: args.json_output,
        opt_level: args.opt_level,
        via: args.via,
    })
}

/// Zero-clamps tiny magnitudes exactly like `controlTools.h::normalize`.
fn normalize(value: f64) -> f64 {
    if value.is_nan() || value.is_infinite() || value.abs() >= 0.000_001 {
        value
    } else {
        0.0
    }
}

/// Reads and frees a C string the API returned.
///
/// # Safety
///
/// `raw` must be a C string allocated for `freeCMemory`.
unsafe fn take(raw: *mut c_char) -> String {
    // SAFETY: the caller's contract.
    unsafe {
        let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
        ffi_common::free_c_memory(raw.cast());
        text
    }
}

fn run(options: &Options) -> Result<String, String> {
    let args: Vec<CString> = options
        .argv
        .iter()
        .map(|arg| CString::new(arg.as_str()).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let pointers: Vec<*const c_char> = args.iter().map(|arg| arg.as_ptr()).collect();
    let path = CString::new(options.dsp.as_str()).map_err(|e| e.to_string())?;
    let mut error = vec![0 as c_char; 4096];
    let opt_level = c_int::try_from(options.opt_level).map_err(|e| e.to_string())?;
    let argc = c_int::try_from(pointers.len()).map_err(|e| e.to_string())?;
    // SAFETY: valid C strings, an argv of `argc` entries and a 4096-byte
    // error buffer.
    let factory = unsafe {
        createCDSPFactoryFromFile(
            path.as_ptr(),
            argc,
            pointers.as_ptr(),
            std::ptr::null(),
            error.as_mut_ptr(),
            opt_level,
        )
    };
    if factory.is_null() {
        // SAFETY: the buffer is NUL-terminated.
        let message = unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy();
        return Err(format!("LLVM factory creation failed: {message}"));
    }
    let factory = match options.via {
        Some(via) => reload(factory, via, opt_level)?,
        None => factory,
    };

    let audit: &'static Mutex<Audit> = Box::leak(Box::default());
    let table = audit_manager(audit);
    // SAFETY: a live factory; the manager table and its context are 'static.
    if options.mem0 && !unsafe { setCLLVMMemoryManager(factory, &table, error.as_mut_ptr()) } {
        // SAFETY: as above.
        let message = unsafe { CStr::from_ptr(error.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: a live factory, deleted once.
        unsafe { deleteCDSPFactory(factory) };
        return Err(format!("binding the memory manager failed: {message}"));
    }
    if let Some(json_path) = &options.json_output {
        // SAFETY: a live factory; the JSON is freed by `take`.
        let json = unsafe { take(getCDSPFactoryJSON(factory)) };
        std::fs::write(json_path, json).map_err(|e| format!("cannot write the JSON: {e}"))?;
    }

    let result = render(factory, options);
    // SAFETY: a live factory, deleted once, with its instance.
    unsafe { deleteCDSPFactory(factory) };
    let text = result?;
    if options.mem0 {
        audit.lock().map_err(|e| e.to_string())?.verify()?;
    }
    Ok(text)
}

/// Writes `factory` in the form `via`, deletes it, and reads it back.
fn reload(
    factory: *mut llvm_ffi::capi::CFactory,
    via: Via,
    opt_level: c_int,
) -> Result<*mut llvm_ffi::capi::CFactory, String> {
    let mut error = vec![0 as c_char; 4096];
    // SAFETY: a live factory, deleted once after it was written; the written
    // string is freed by `take`; a 4096-byte error buffer.
    unsafe {
        let written = match via {
            Via::Bitcode => writeCDSPFactoryToBitcode(factory),
            Via::Ir => writeCDSPFactoryToIR(factory),
            Via::Machine => writeCDSPFactoryToMachine(factory, std::ptr::null()),
        };
        deleteCDSPFactory(factory);
        if written.is_null() {
            return Err(format!("writing the factory as {via:?} failed"));
        }
        let written = CString::new(take(written)).map_err(|e| e.to_string())?;
        let read = match via {
            Via::Bitcode => readCDSPFactoryFromBitcode(
                written.as_ptr(),
                std::ptr::null(),
                error.as_mut_ptr(),
                opt_level,
            ),
            Via::Ir => readCDSPFactoryFromIR(
                written.as_ptr(),
                std::ptr::null(),
                error.as_mut_ptr(),
                opt_level,
            ),
            Via::Machine => {
                readCDSPFactoryFromMachine(written.as_ptr(), error.as_mut_ptr(), std::ptr::null())
            }
        };
        if read.is_null() {
            let message = CStr::from_ptr(error.as_ptr()).to_string_lossy();
            return Err(format!(
                "reading the factory back from {via:?} failed: {message}"
            ));
        }
        Ok(read)
    }
}

/// The scalar impulse pass on one instance of `factory`.
fn render(factory: *mut llvm_ffi::capi::CFactory, options: &Options) -> Result<String, String> {
    // SAFETY: a live factory.
    let dsp = unsafe { createCDSPInstance(factory) };
    if dsp.is_null() {
        return Err("LLVM instance creation failed".to_owned());
    }
    let mut capture = UiCapture {
        double: options.double,
        ..UiCapture::default()
    };
    let mut ui = UIGlue {
        ui_interface: (&mut capture as *mut UiCapture).cast(),
        open_tab_box: None,
        open_horizontal_box: None,
        open_vertical_box: None,
        close_box: None,
        add_button: Some(capture_button),
        add_check_button: None,
        add_vertical_slider: None,
        add_horizontal_slider: None,
        add_num_entry: None,
        add_horizontal_bargraph: None,
        add_vertical_bargraph: None,
        add_soundfile: Some(capture_soundfile),
        declare: None,
    };
    // SAFETY: a live instance and a glue whose context outlives the calls.
    let (num_inputs, num_outputs) = unsafe {
        initCDSPInstance(dsp, SAMPLE_RATE);
        buildUserInterfaceCDSPInstance(dsp, &mut ui);
        (
            usize::try_from(getNumInputsCDSPInstance(dsp)).map_err(|e| e.to_string())?,
            usize::try_from(getNumOutputsCDSPInstance(dsp)).map_err(|e| e.to_string())?,
        )
    };
    let frames = options.frames;
    let mut out = String::new();
    out.push_str(&format!("number_of_inputs  : {num_inputs:3}\n"));
    out.push_str(&format!("number_of_outputs : {num_outputs:3}\n"));
    out.push_str(&format!("number_of_frames  : {frames:6}\n"));

    macro_rules! run_pass {
        ($elem:ty) => {{
            let mut inputs = vec![vec![<$elem>::default(); BLOCK_SIZE]; num_inputs];
            let mut outputs = vec![vec![<$elem>::default(); BLOCK_SIZE]; num_outputs];
            let mut written = 0usize;
            let mut cycle = 0usize;
            while written < frames {
                let n = BLOCK_SIZE.min(frames - written);
                for channel in &mut inputs {
                    channel.fill(<$elem>::default());
                    if written == 0 {
                        channel[0] = 1.0;
                    }
                }
                let pressed: $elem = if cycle == 0 { 1.0 } else { 0.0 };
                for zone in &capture.buttons {
                    // SAFETY: a button zone of this instance, at its width.
                    unsafe { zone.cast::<$elem>().write(pressed) };
                }
                let mut ins: Vec<*mut c_void> =
                    inputs.iter_mut().map(|c| c.as_mut_ptr().cast()).collect();
                let mut outs: Vec<*mut c_void> =
                    outputs.iter_mut().map(|c| c.as_mut_ptr().cast()).collect();
                // SAFETY: channel arrays of the program's arity, each of
                // `BLOCK_SIZE >= n` samples of its precision.
                unsafe {
                    computeCDSPInstance(dsp, n as c_int, ins.as_mut_ptr(), outs.as_mut_ptr());
                }
                for frame in 0..n {
                    out.push_str(&format!("{written:6} : "));
                    for channel in &outputs {
                        let value = normalize(f64::from(channel[frame]));
                        out.push_str(&format!(" {value:8.6}"));
                    }
                    out.push('\n');
                    written += 1;
                }
                cycle += 1;
            }
        }};
    }

    if options.double {
        run_pass!(f64);
    } else {
        run_pass!(f32);
    }
    drop(capture);
    Ok(out)
}

/// The zones the runner drives: buttons, and the soundfiles it installs.
#[derive(Default)]
struct UiCapture {
    buttons: Vec<*mut c_void>,
    soundfiles: Vec<TestSoundfile>,
    /// Whether the program reads double samples.
    double: bool,
}

unsafe extern "C" fn capture_button(ui: *mut c_void, _label: *const c_char, zone: *mut f32) {
    if !ui.is_null() && !zone.is_null() {
        // SAFETY: the runner's own capture.
        unsafe { (*ui.cast::<UiCapture>()).buttons.push(zone.cast()) };
    }
}

unsafe extern "C" fn capture_soundfile(
    ui: *mut c_void,
    _label: *const c_char,
    url: *const c_char,
    zone: *mut *mut c_void,
) {
    if ui.is_null() || zone.is_null() {
        return;
    }
    // SAFETY: the runner's own capture, a C string url, and the zone of a
    // `Soundfile*` field the instance reads through.
    unsafe {
        let capture = &mut *ui.cast::<UiCapture>();
        let url = if url.is_null() {
            ""
        } else {
            CStr::from_ptr(url).to_str().unwrap_or("")
        };
        let mut soundfile =
            TestSoundfile::impulse_test_memory_reader(soundfile_part_count(url), capture.double);
        *zone = soundfile.as_mut_ptr();
        capture.soundfiles.push(soundfile);
    }
}

/// What the auditing manager saw.
#[derive(Default)]
struct Audit {
    described: Vec<(usize, usize)>,
    live: HashMap<usize, (usize, usize)>,
    failures: Vec<String>,
}

impl Audit {
    fn verify(&self) -> Result<(), String> {
        if !self.failures.is_empty() {
            return Err(format!(
                "memory manager audit: {}",
                self.failures.join("; ")
            ));
        }
        if !self.live.is_empty() {
            return Err(format!(
                "memory manager audit: {} allocation(s) never given back",
                self.live.len()
            ));
        }
        Ok(())
    }
}

fn audit_of(context: *mut c_void) -> &'static Mutex<Audit> {
    // SAFETY: the runner's leaked `Mutex<Audit>`.
    unsafe { &*context.cast::<Mutex<Audit>>() }
}

unsafe extern "C" fn audit_begin(context: *mut c_void, _count: usize) {
    if let Ok(mut audit) = audit_of(context).lock() {
        audit.described.clear();
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn audit_info(
    context: *mut c_void,
    _name: *const c_char,
    _memory_type: FaustMemoryType,
    _count: usize,
    size: usize,
    align: usize,
    _reads: u64,
    _writes: u64,
) {
    if let Ok(mut audit) = audit_of(context).lock() {
        audit.described.push((size, align));
    }
}

unsafe extern "C" fn audit_end(_context: *mut c_void) {}

unsafe extern "C" fn audit_allocate(
    context: *mut c_void,
    size: usize,
    align: usize,
) -> *mut c_void {
    let Ok(layout) = std::alloc::Layout::from_size_align(size.max(1), align.max(1)) else {
        return std::ptr::null_mut();
    };
    // SAFETY: a valid non-zero layout; freed in `audit_destroy`.
    let ptr = unsafe { std::alloc::alloc(layout) };
    if let Ok(mut audit) = audit_of(context).lock() {
        if !audit.described.contains(&(size, align)) {
            audit.failures.push(format!(
                "allocate({size}, {align}) matches no described zone"
            ));
        }
        audit.live.insert(ptr as usize, (size, align));
    }
    ptr.cast()
}

unsafe extern "C" fn audit_destroy(
    context: *mut c_void,
    ptr: *mut c_void,
    size: usize,
    align: usize,
) {
    if let Ok(mut audit) = audit_of(context).lock()
        && audit.live.remove(&(ptr as usize)) != Some((size, align))
    {
        audit.failures.push(format!(
            "destroy({ptr:?}, {size}, {align}) of an unknown allocation"
        ));
    }
    if let Ok(layout) = std::alloc::Layout::from_size_align(size.max(1), align.max(1)) {
        // SAFETY: allocated by `audit_allocate` with this layout.
        unsafe { std::alloc::dealloc(ptr.cast(), layout) };
    }
}

fn audit_manager(audit: &'static Mutex<Audit>) -> FaustMemoryManager {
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

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::{CliArgs, Via, parse_args_from};

    #[test]
    fn clap_definition_is_consistent() {
        CliArgs::command().debug_assert();
    }

    #[test]
    fn legacy_flags_and_import_dirs_reach_the_factory_argv() {
        let options = parse_args_from(["-double", "-I", "lib", "test.dsp", "-vec", "-n", "8"])
            .expect("parse legacy options");
        assert!(options.double);
        assert_eq!(options.frames, 8);
        assert!(options.argv.iter().any(|arg| arg == "-vec"));
        assert!(options.argv.ends_with(&["-I".to_owned(), "lib".to_owned()]));
    }

    #[test]
    fn mem0_and_json_output_are_read() {
        let options = parse_args_from(["test.dsp", "-mem0", "--json-output", "out.json"])
            .expect("parse mem0");
        assert!(options.mem0);
        assert_eq!(
            options.json_output.as_deref(),
            Some(std::path::Path::new("out.json"))
        );
    }

    #[test]
    fn the_serialized_form_is_read() {
        let options = parse_args_from(["test.dsp", "--via", "machine"]).expect("parse via");
        assert_eq!(options.via, Some(Via::Machine));
        assert!(parse_args_from(["test.dsp", "--via", "wasm"]).is_err());
    }

    #[test]
    fn optimization_level_is_checked() {
        assert!(parse_args_from(["test.dsp", "--opt-level", "4"]).is_err());
        let options = parse_args_from(["test.dsp", "--opt-level", "0"]).expect("level 0");
        assert_eq!(options.opt_level, 0);
    }
}
