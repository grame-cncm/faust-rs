//! LLVM impulse runner — the LLVM-backend counterpart of `impulse-cranelift`
//! for the `tests/impulse-tests` harness (`Make.llvm`).
//!
//! It JIT-compiles one DSP with the LLVM backend and runs the scalar impulse
//! pass (SR 44100, block 64, impulse on frame 0, buttons pressed during the
//! first block, the reference soundfile installed), printing the reference
//! `.ir` text format with the same `normalize()` zero-clamp.
//!
//! Usage: `impulse-llvm <file.dsp> [-n <frames>] [-I <dir>]...
//! [--opt-level 0..3] [compile options]`, the compile options being those of
//! `faust-rs` (`-double`, `-vec`, `-ss <n>`, ...).

use std::iter;
use std::path::Path;
use std::process::ExitCode;
use std::thread;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use ffi_common::soundfile::{TestSoundfile, soundfile_part_count};
use llvm_ffi::{ControlKind, LlvmDspFactory};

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
    /// `-vec`/`-vs`/`-lv`, `-ss`, `-table-init`, ...
    #[command(flatten)]
    compile: compiler::CompileOptionArgs,

    /// LLVM optimization level (`0` = none, `3` = `default<O3>`).
    #[arg(long = "opt-level", default_value_t = 3, value_parser = clap::value_parser!(u32).range(0..=3))]
    opt_level: u32,
}

struct Options {
    dsp: String,
    frames: usize,
    double: bool,
    argv: Vec<String>,
    opt_level: u32,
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
        argv,
        opt_level: args.opt_level,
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

fn run(options: &Options) -> Result<String, String> {
    let argv: Vec<&str> = options.argv.iter().map(String::as_str).collect();
    let factory = LlvmDspFactory::from_file(Path::new(&options.dsp), &argv, options.opt_level)
        .map_err(|err| format!("LLVM factory creation failed: {err}"))?;
    let mut dsp = factory.create_instance();
    dsp.init(SAMPLE_RATE);

    let mut buttons = Vec::new();
    let mut soundfiles = Vec::new();
    for control in factory.controls() {
        match &control.kind {
            ControlKind::Button => buttons.push(control.field.clone()),
            ControlKind::Soundfile { url } => {
                let mut soundfile =
                    TestSoundfile::impulse_test_memory_reader(soundfile_part_count(url));
                // SAFETY: the soundfile is a C++-layout `Soundfile` kept in
                // `soundfiles` until the instance is dropped below.
                unsafe { dsp.set_pointer_field(&control.field, soundfile.as_mut_ptr()) };
                soundfiles.push(soundfile);
            }
            _ => {}
        }
    }

    let num_inputs = factory.num_inputs();
    let num_outputs = factory.num_outputs();
    let frames = options.frames;
    let mut out = String::new();
    out.push_str(&format!("number_of_inputs  : {num_inputs:3}\n"));
    out.push_str(&format!("number_of_outputs : {num_outputs:3}\n"));
    out.push_str(&format!("number_of_frames  : {frames:6}\n"));

    macro_rules! run_pass {
        ($elem:ty, $compute:ident) => {{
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
                let pressed = if cycle == 0 { 1.0 } else { 0.0 };
                for button in &buttons {
                    dsp.set_field(button, pressed);
                }
                let ins: Vec<&[$elem]> = inputs.iter().map(Vec::as_slice).collect();
                let mut outs: Vec<&mut [$elem]> =
                    outputs.iter_mut().map(Vec::as_mut_slice).collect();
                dsp.$compute(n, &ins, &mut outs)
                    .map_err(|err| err.to_string())?;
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
        run_pass!(f64, compute_f64);
    } else {
        run_pass!(f32, compute);
    }
    drop(dsp);
    drop(soundfiles);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::{CliArgs, parse_args_from};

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
    fn optimization_level_is_checked() {
        assert!(parse_args_from(["test.dsp", "--opt-level", "4"]).is_err());
        let options = parse_args_from(["test.dsp", "--opt-level", "0"]).expect("level 0");
        assert_eq!(options.opt_level, 0);
    }
}
