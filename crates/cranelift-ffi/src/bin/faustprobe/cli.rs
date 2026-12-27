//! The command line: `Args`, the enums of its flags, and what a mode refuses.

use clap::{ArgAction, ColorChoice, Parser, ValueEnum};

use cranelift_ffi::probe::poly;
use cranelift_ffi::probe::protocol;

/// The JIT that runs the program (`--engine`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub(crate) enum EngineArg {
    /// The Cranelift JIT (the default).
    #[default]
    Cranelift,
    /// The LLVM ORC JIT (`crates/llvm-ffi`); needs a build with
    /// `--features llvm`.
    Llvm,
}

impl EngineArg {
    /// The engine's name, as `--engine` spells it and the provenance of a
    /// JSON document says it.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Cranelift => "cranelift",
            Self::Llvm => "llvm",
        }
    }
}

impl From<EngineArg> for cranelift_ffi::probe::engine::Engine {
    fn from(engine: EngineArg) -> Self {
        match engine {
            EngineArg::Cranelift => Self::Cranelift,
            EngineArg::Llvm => Self::Llvm,
        }
    }
}

/// How rendered frames are printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Format {
    /// `frame,out0,out1`, each number the shortest text that parses back to
    /// the same float (see `--precision`) — the default, pipeable.
    Csv,
    /// The reference impulse-test `.ir` text, with its zero-clamp.
    Ir,
    /// One versioned JSON object; the only format that carries a sweep.
    Json,
}

/// What a render with a non-finite sample is (`--non-finite`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum NonFinite {
    /// An error that stops the command at that render.
    Fail,
    /// A result like any other, its row kept; the exit status says at the
    /// end whether there was one.
    Report,
}

/// What the descriptors of the mid are read on (`--describe-outputs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum DescribeOutputs {
    /// The mean of the outputs.
    Mid,
    /// Each output, by itself.
    Each,
}

/// Which rendering protocol to follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Protocol {
    /// Whatever the individual flags say.
    Free,
    /// Pin every knob to the reference impulse-test values.
    ImpulseTest,
}

/// Probe a Faust DSP: set controls, render offline, report samples and statistics.
#[derive(Debug, Parser)]
#[command(
    name = "faustprobe",
    version = concat!(
        env!("CARGO_PKG_VERSION"),
        "\nCopyright (C) 2002-2026, GRAME - Centre National de Creation Musicale. All rights reserved."
    ),
    about,
    long_about = None,
    disable_version_flag = true
)]
pub(crate) struct Args {
    /// Internal subprocess protocol for an independent determinism render.
    #[arg(long, hide = true)]
    pub(crate) determinism_worker: bool,

    /// Faust DSP source file.
    pub(crate) file: String,

    /// Evaluate EXPR in the scope of FILE and probe that instead of FILE's
    /// `process` (repeatable: the expressions' outputs side by side).
    ///
    /// FILE may be a `.lib`, which has no `process`: the expression sees its
    /// definitions unprefixed, as inside the library, and its imports. A
    /// question about a sub-expression costs a command, not a file:
    /// `--eval 'absorb_pole(1709, 2.0, 0.5)' -n 1 --in zero jot.lib`. The
    /// expressions head the CSV columns (`EXPR[j]` for one with several
    /// outputs) and everything else applies unchanged: `--set`, `--sweep`,
    /// `--list-params`, `--out`, `--train`. A compile error keeps the file's
    /// line numbers, and one in an expression is located in `<eval k>`.
    #[arg(long = "eval", value_name = "EXPR")]
    pub(crate) evals: Vec<String>,

    /// Print the version and the copyright notice (`-v`, as with faust-rs).
    #[arg(short = 'v', long = "version", action = ArgAction::Version)]
    pub(crate) version: (),

    /// Add a Faust library import directory (repeatable).
    #[arg(short = 'I', long = "import-dir", value_name = "DIR")]
    pub(crate) import_dirs: Vec<String>,

    /// The JIT that compiles and runs the program. `llvm` needs a faustprobe
    /// built with `--features llvm` (LLVM 21).
    #[arg(long, value_enum, default_value_t = EngineArg::Cranelift)]
    pub(crate) engine: EngineArg,

    /// Optimisation level of the JIT. Default: 0 for Cranelift, -1 (the
    /// maximum, `default<O3>`) for LLVM.
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) opt_level: Option<i32>,

    /// Maximum compilation time in seconds; 0, the default, for no limit.
    ///
    /// A program whose evaluation grows without end would otherwise be
    /// compiled for ever. Beyond the limit the command fails as on any compile
    /// error (`FRS-COMP-0008`, as with `faust-rs`): exit status 1, a report
    /// under `--error-format json`. Each program compiled has the whole limit
    /// (FILE, the OTHER of `--compare`, an effect, the second compilation of a
    /// `--check`), whatever phase it is in, and the renders have none. With
    /// `--svg` it covers the evaluation and the drawing.
    #[arg(long, value_name = "SECONDS", default_value_t = 0)]
    pub(crate) timeout: u64,

    /// Sample rate in Hz.
    #[arg(long, default_value_t = 44_100)]
    pub(crate) sr: i32,

    /// Frames per compute call.
    #[arg(long, default_value_t = 64)]
    pub(crate) block: usize,

    /// Frames to render.
    #[arg(short = 'n', long, default_value_t = 15_000)]
    pub(crate) render: usize,

    /// Set a control before rendering, as `PATH=VALUE` (repeatable).
    ///
    /// PATH may be a full address or a trailing fragment of one; an ambiguous
    /// fragment is reported with its candidates rather than resolved
    /// arbitrarily. With `--train` / `--fd-check`, a trained control's value
    /// is the descent's starting point instead of its initial value, and any
    /// other control's is a fixed value, rewritten on every instance and
    /// after every `--reset-per-block`.
    #[arg(long = "set", value_name = "PATH=VALUE")]
    pub(crate) sets: Vec<String>,

    /// Accept a `--set`, `--sweep` or `--at` value outside its control's
    /// range by clamping it, and say so.
    ///
    /// Without this flag such a value is an error: a Faust host never writes
    /// outside a widget's range, so the request is nearly always a typo, and
    /// a render clamped in silence is labelled with a value it never used.
    /// With it, each clamp is reported (`# clamped PATH: 7 -> 1`, a `clamped`
    /// array per JSON run) and a sweep's rows carry the applied value.
    #[arg(long)]
    pub(crate) clamp: bool,

    /// Input excitation: zero, impulse, impulse:CH, dc, `white[:SEED]`, sine:HZ,
    /// `file:PATH[:CH]` (a .wav, .f64 or .f32 file; input i reads channel i, a
    /// mono file feeds every input, `:CH` picks one channel for all).
    ///
    /// `impulse:CH` must name an input the program has. Under `--nvoices`
    /// every playing voice receives the excitation, as in `poly-dsp.h`.
    #[arg(long = "in", value_name = "MODE", default_value = "impulse")]
    pub(crate) input: String,

    /// Exclude the first N frames from both the dump and the statistics.
    #[arg(long, default_value_t = 0)]
    pub(crate) skip: usize,

    /// Print one frame out of N.
    #[arg(long, default_value_t = 1)]
    pub(crate) every: usize,

    /// List the discovered controls and bargraphs, with their kind, and exit.
    #[arg(long)]
    pub(crate) list_params: bool,

    /// Add the bargraphs to the rendered rows: one column per bargraph in the
    /// per-frame CSV dump and in a sweep's rows.
    ///
    /// A bargraph is written by the program, once per sample, and read here
    /// after each compute block: a row carries the value at the end of the
    /// block its frame belongs to, so the time resolution is `--block`.
    /// Without this flag the bargraphs' values at the end of the render are
    /// still reported, with the statistics and in the JSON document.
    #[arg(long)]
    pub(crate) bargraphs: bool,

    /// Print statistics only, no per-frame dump.
    #[arg(long)]
    pub(crate) quiet: bool,

    /// Text of the numbers: `full`, the shortest text that parses back to the
    /// same float at the width the program was compiled in (the default), or
    /// a number of fixed decimals.
    ///
    /// `--precision 9` is the text this tool printed before it had the flag.
    /// Fixed decimals lose small values: `3.3e-8` prints `0.000000033`.
    #[arg(long, value_name = "N|full")]
    pub(crate) precision: Option<String>,

    /// Write the rendered window to FILE and print the statistics only:
    /// `.npy` (shape frames x outputs), `.wav` (IEEE float), or `.f64` /
    /// `.f32` (raw, one output), at the width the program was compiled in.
    ///
    /// For a long render read by a script: binary, exact, and what `--in
    /// file:` reads back. Every frame of the window is written; `--every`
    /// thins the text dump, which this replaces.
    #[arg(long = "out", value_name = "FILE")]
    pub(crate) out: Option<String>,

    /// Compare the render with that of OTHER, a second program compiled in the
    /// same process and rendered under the same excitation, schedule and
    /// window: per output, the largest difference and where, and **the first
    /// frame beyond the tolerance**. Exit status 1 beyond it.
    ///
    /// For "this change must not alter a sample", two routes to one result, a
    /// preset against the adjustable program set to its values. `--set` applies
    /// to both programs (a trailing fragment resolves in each) and must resolve
    /// in both; `--set-a` and `--set-b` address FILE or OTHER alone.
    ///
    /// With `--points`, `--sweep` or `--random`, both programs are compiled
    /// once and compared at every point. Each row then holds, per output, the
    /// largest difference (`max_abs_out0`), the same in dB of the reference's
    /// peak (`max_db_out0`), the RMS of the difference in dB of the
    /// reference's RMS (`rms_db_out0`) and the first frame beyond the
    /// tolerance (`first_beyond_out0`, empty within it), after the columns of
    /// `--reduce` and `--describe` if they are given. The largest of all goes
    /// to stderr, and the exit status is 1 when one point is beyond the
    /// tolerance.
    #[arg(long = "compare", value_name = "OTHER")]
    pub(crate) compare: Option<String>,

    /// Compare the render with the samples of FILE (`.npy`, `.wav`, `.f64`,
    /// `.f32`: what `--out` writes), which must hold the same window.
    #[arg(long = "ref", value_name = "FILE")]
    pub(crate) reference: Option<String>,

    /// `--set` for FILE only, under `--compare` (repeatable).
    #[arg(long = "set-a", value_name = "PATH=VALUE")]
    pub(crate) set_a: Vec<String>,

    /// `--set` for OTHER only, under `--compare` (repeatable).
    #[arg(long = "set-b", value_name = "PATH=VALUE")]
    pub(crate) set_b: Vec<String>,

    /// Largest accepted `|a - b|` in a comparison. Default 0, and with no
    /// `--rel-tolerance` either, agreement is bit equality.
    #[arg(long = "tolerance", value_name = "ABS")]
    pub(crate) tolerance: Option<f64>,

    /// Tolerance relative to the reference's peak on each output, added to
    /// `--tolerance`.
    #[arg(long = "rel-tolerance", value_name = "REL")]
    pub(crate) rel_tolerance: Option<f64>,

    /// `--rel-tolerance` in decibels: `-60` accepts a difference of 1e-3
    /// times the reference's peak on each output. Every comparison then
    /// reports its largest difference in dB of that peak, `max_db`, and the
    /// RMS of the difference in dB of the reference's RMS, `rms_db`, rounded
    /// to 0.01 dB. The tolerance is that of the largest difference.
    ///
    /// The "largest error in dB of the reference's peak" of a port compared
    /// with its original, written in each project's scripts until now.
    #[arg(
        long = "tolerance-db",
        value_name = "DB",
        allow_negative_numbers = true
    )]
    pub(crate) tolerance_db: Option<f64>,

    /// Outputs a comparison or a check looks at (default: all), e.g. `0` for
    /// the loss lane of a `rad` program, whose gradient lanes are defined per
    /// block and do move with the block size.
    #[arg(long = "compare-outputs", value_name = "N,...", value_delimiter = ',')]
    pub(crate) compare_outputs: Vec<usize>,

    /// Check an invariant of the render (repeatable): `block[=N1,N2,...]`, the
    /// same samples at other block sizes (default 1, 7 and 512); `reset`, the
    /// same samples again after a reset of the instance, which sweeps and
    /// `--reset-per-block` rely on; `reinit=SR0[,SR1,...]`, the same samples
    /// from an instance first initialized at SR0 and run the same frames,
    /// then initialized again at `--sr`, as a host does when the rate
    /// changes; `determinism`, the same samples from a second compilation;
    /// `width`, the distance between the single and the double precision
    /// render; `all`, every check but `reinit`, which needs its rates.
    ///
    /// All but `width` must hold to the tolerance (bit equality by default)
    /// and fail the command otherwise, naming the first differing frame.
    /// `width` is a report, and a gate only when a tolerance is given.
    #[arg(long = "check", value_name = "CHECK")]
    pub(crate) checks: Vec<String>,

    /// Fail when a sample of the window exceeds LEVEL in magnitude, and say
    /// at which frame and output first.
    ///
    /// A feedback loop that leaves its stable region runs away for thousands
    /// of frames before it turns non-finite; this catches it at the start, and
    /// makes "stays bounded under these control changes" an exit status.
    #[arg(long = "fail-above", value_name = "LEVEL")]
    pub(crate) fail_above: Option<f64>,

    /// Also measure the window in segments of SECONDS (the last one
    /// shorter): per segment and output, the statistics of the window
    /// (peak, RMS, DC, where the peak is, subnormals) and the first
    /// non-finite sample.
    ///
    /// Whether a long render grows, drifts or ends in subnormals, and when:
    /// a figure over the whole window does not say. `# segment K A..B outN:`
    /// lines with the statistics, a `segments` array per JSON run. With
    /// `--non-finite report` a render that turns non-finite keeps its
    /// segments, and says in which one it did. A plain render only: not with
    /// a sweep or `--points`, `--format ir`, `--nvoices`, `--freqresp` or
    /// `--train`.
    #[arg(long = "segment", value_name = "SECONDS")]
    pub(crate) segment: Option<f64>,

    /// What a render with a non-finite sample (NaN, +inf, -inf) is: `fail`,
    /// an error that stops the command at that render (the default), or
    /// `report`, a result like any other.
    ///
    /// With `report`, every render of a sweep or of `--points` keeps its row,
    /// and one that turned non-finite says where: its first non-finite frame
    /// and output, how many frames are affected, the controls written by
    /// then and the last scheduled write before it. They are `# non-finite:`
    /// lines with the statistics, the `non_finite_frame` and `non_finite_out`
    /// columns of a sweep's rows (empty for a finite render) with the lines on
    /// stderr, and a `non_finite` object per JSON run (`null` for a finite
    /// render). The exit status is 1 at the end when a render was non-finite.
    /// A runaway that `--fail-above` sees first still stops the command. A
    /// plain render, `--sweep` and `--points` only.
    #[arg(
        long = "non-finite",
        value_enum,
        value_name = "fail|report",
        default_value_t = NonFinite::Fail
    )]
    pub(crate) non_finite: NonFinite,

    /// Output format for rendered frames.
    #[arg(long, value_enum, default_value_t = Format::Csv)]
    pub(crate) format: Format,

    /// Sweep a control over several values, as `PATH=V1,V2,...` (repeatable).
    ///
    /// Repeating the flag takes the cartesian product, with the last axis
    /// varying fastest. Every point renders from a cleared instance, so one
    /// configuration cannot contaminate the next.
    #[arg(long = "sweep", value_name = "PATH=V1,V2,...")]
    pub(crate) sweeps: Vec<String>,

    /// Sweep the points of a CSV file rather than a cartesian product.
    ///
    /// The first line that is neither empty nor a `#` comment names the
    /// controls (paths or fragments, as `--set` takes them), each following
    /// line is one point: presets, random patches. One compilation for every
    /// point; each renders from a cleared instance, as with `--sweep`, and
    /// gives a row headed by the controls, in the file's order.
    #[arg(long = "points", value_name = "FILE", conflicts_with = "sweeps")]
    pub(crate) points: Option<String>,

    /// Sweep N points drawn at random from SEED (default 0): every control of
    /// the program that `--set`, `--set-a`, `--set-b` or `--at` does not
    /// write, each at a step of its range, a button or a checkbox at 0 or 1.
    ///
    /// The same seed gives the same points in every faustprobe, and the first
    /// ones whatever N is. The rows hold the values drawn, under names that
    /// `--set` takes: a point can be rendered again alone.
    #[arg(
        long = "random",
        value_name = "N[:SEED]",
        conflicts_with_all = ["sweeps", "points"]
    )]
    pub(crate) random: Option<String>,

    /// At FRAME, each render of `--points`, `--sweep` or `--random` goes to
    /// the values of the next point, the last one to those of the first.
    ///
    /// Whether two programs still agree when their settings change while they
    /// sound. A row is named by the values its render starts with.
    #[arg(long = "change-at", value_name = "FRAME")]
    pub(crate) change_at: Option<usize>,

    /// Reduce each render to one number per channel: rms, peak, energy, dc, f0,
    /// `sfdr` or `thd`.
    ///
    /// `sfdr` and `thd` need a fundamental. It is estimated from the strongest
    /// bin unless `--f0` says otherwise, and both want a stationary window:
    /// measuring while the spectrum decays smears every partial and reads as
    /// off-grid energy..
    #[arg(long = "reduce", value_name = "R")]
    pub(crate) reduce: Option<String>,

    /// Fundamental in Hz for `--reduce sfdr` / `--reduce thd`.
    ///
    /// Pins what the estimator would otherwise guess. Worth setting whenever
    /// the fundamental is known: a signal whose loudest partial is not the
    /// fundamental — a bright pluck, a filtered saw — is misread without it.
    #[arg(long = "f0", value_name = "HZ")]
    pub(crate) f0: Option<f64>,

    /// Describe each render: `loudness`, `attack`, `decay[:DB]`,
    /// `sustain:A..B`, `centroid[:A..B]`, `width[:A..B]`,
    /// `roughness[:A..B]`, `sharpness[:A..B]`, `pitch[:A..B]`,
    /// `clarity[:A..B]`, `band:HZ[:A..B]`, `bands[:A..B]`, `t60[:HZ][:A..B]`,
    /// `t60-bands[:A..B]`, `click[:A..B]`, `click-at[:A..B]`, `noise[:A..B]`,
    /// `noise-band:HZ[:A..B]`, `noise-bands[:A..B]`, `vibrato[:A..B]`,
    /// `vibrato-rate[:A..B]`, `tremolo[:A..B]`, `tremolo-rate[:A..B]`, `lufs`,
    /// `lufs-momentary`, `lufs-short`, `lra`, `sample-peak`, `true-peak`,
    /// separated by commas.
    ///
    /// Computed on the window (after `--skip`), times in seconds from its
    /// first frame, on the mid (the mean of the outputs), in envelope frames
    /// of `--describe-hop`: `loudness` is the loudest frame (dBFS), `attack`
    /// the start of the first frame at 90 % of its amplitude, `decay:DB` (default 30) the time from it down DB dB
    /// (`NaN` when not reached), `sustain:A..B` the level of the frames within
    /// `[A, B)` s against it (dB), `centroid` the spectral centroid (Hz, Hann
    /// window, hop of half a transform), `width` side against mid energy of two
    /// outputs (dB). A sweep's rows get one column per descriptor, named as
    /// written here (`decay` is `decay:30`); a single render a `# describe`
    /// line; JSON a `describe` object.
    ///
    /// `roughness` (asper) is how much the mid beats too fast to be followed,
    /// 20 to 250 Hz within a critical band: the model of Daniel & Weber
    /// (1997), 1 for a 1 kHz tone at 60 dB SPL fully modulated at 70 Hz.
    /// `sharpness` (acum) is how much of its loudness lies high: DIN 45692 on
    /// the loudness of ISO 532-1, 1 for a critical band of noise at 1 kHz and
    /// 60 dB SPL. Both are means over frames of 200 ms, and depend on the
    /// level the render is heard at, `--describe-spl`.
    ///
    /// `pitch` is how far the mid plays from the pitch `--describe-pitch` asks,
    /// in cents: the period at which it repeats best within 120 cents of the
    /// one asked, every 5 ms, and the median of those that are clear. An octave
    /// above reads +1200. `clarity` is how well it repeats there, 1 for a
    /// periodic sound and 0 for one without that pitch, the mean.
    ///
    /// `band:HZ` is the level (dB) in a third-octave band of IEC 61260, by its
    /// nominal frequency (`band:1000`, 20 to 20000), `t60` the time to fall by 60
    /// dB (s, the T30 of ISO 3382) of the mid, `t60:HZ` of a band of it; `NaN` when it
    /// still rings at the end. `bands` and `t60-bands` stand for the 21 bands from
    /// 100 Hz to 10 kHz. Wherever a band is, `LO-HI` is any other: `band:2000-5000`.
    ///
    /// `click` is the largest jump of an output against those from 2 to 50 ms
    /// around it (dB): about 0 for a sound that repeats, tens of dB for a cut or
    /// a step; `click-at` when it is (s), `NaN` under 6 dB.
    ///
    /// `noise` is what the mid holds beside the harmonics of the pitch it plays,
    /// near the one `--describe-pitch` asks, against the whole (dB): breath, hiss,
    /// aliasing; `noise-band:HZ` its level in a band, to compare with `band:HZ`,
    /// `noise-bands` in the 21 bands.
    ///
    /// `vibrato` is the depth (cents, half of what it moves from end to end) of the
    /// regular modulation of the pitch, from 0.5 to 20 Hz, `vibrato-rate` its rate
    /// (Hz); `tremolo` (dB) and `tremolo-rate` those of the level.
    ///
    /// `loudness` is not BS.1770 loudness. The ITU-R BS.1770 / EBU R 128
    /// measures read every output, K-weighted from the window's first frame,
    /// summed with `--lufs-weights`: `lufs` the integrated loudness (400 ms
    /// blocks every 100 ms, gates -70 LUFS and -10 LU), `lufs-momentary` and
    /// `lufs-short` the largest 400 ms and 3 s loudness at any frame (LUFS),
    /// `lra` the loudness range of EBU Tech 3342 (LU), `sample-peak` the
    /// largest sample of any output (dBFS), `true-peak` the same oversampled
    /// 4x below 96 kHz (dBTP).
    #[arg(long = "describe", value_name = "LIST")]
    pub(crate) describe: Option<String>,

    /// What `--describe` reads: the mid (the mean of the outputs), or each
    /// output by itself.
    ///
    /// The mid hides what differs from an output to another, and is silent when
    /// they cancel. With `each`, a descriptor of the mid gets a value per
    /// output: a `# describe out0:` line for each, a sweep's columns named
    /// `centroid_out0`, a JSON `describe_outputs` array of one object per
    /// output. `width`, `click`, `click-at`, `lufs`, `lufs-momentary`,
    /// `lufs-short`, `lra`, `sample-peak` and `true-peak` read every output
    /// already: they are given once, as without it.
    #[arg(
        long = "describe-outputs",
        value_enum,
        default_value_t = DescribeOutputs::Mid,
        requires = "describe"
    )]
    pub(crate) describe_outputs: DescribeOutputs,

    /// BS.1770 weight of each output for `lufs`, `lufs-momentary`,
    /// `lufs-short` and `lra`, one per output, separated by commas.
    ///
    /// Default 1 for each of 1 to 3 outputs (mono, stereo, L/R/C); a program
    /// of more outputs must give them (5.1 as L,R,C,LFE,Ls,Rs is
    /// `1,1,1,0,1.41,1.41`). Two equal outputs read 3.01 LU above one: `1,0`
    /// measures the first output alone, `2` a mono program played on two
    /// loudspeakers.
    #[arg(
        long = "lufs-weights",
        value_name = "G0,G1,...",
        value_delimiter = ',',
        allow_negative_numbers = true,
        requires = "describe"
    )]
    pub(crate) lufs_weights: Vec<f64>,

    /// Envelope frame of `--describe`, seconds.
    #[arg(
        long = "describe-hop",
        value_name = "SECONDS",
        default_value_t = 0.01,
        requires = "describe"
    )]
    pub(crate) describe_hop: f64,

    /// Transform length of `--describe centroid`, a power of two.
    #[arg(
        long = "describe-fft",
        value_name = "N",
        default_value_t = 2048,
        requires = "describe"
    )]
    pub(crate) describe_fft: usize,

    /// Sound pressure level at which `--describe roughness` and `sharpness`
    /// hear a signal of RMS 1 (0 dBFS as `loudness` counts it), dB; default
    /// 94, a sample read as a pressure in pascals.
    #[arg(
        long = "describe-spl",
        value_name = "DB",
        allow_negative_numbers = true,
        requires = "describe"
    )]
    pub(crate) describe_spl: Option<f64>,

    /// The pitch `--describe pitch`, `clarity`, `noise`, `noise-band`, `vibrato`
    /// and `vibrato-rate` compare the render with: a frequency in Hz, or the
    /// control that asks for it, followed through `--set`, a sweep and `--at`.
    ///
    /// A control named `key`, `note` or `midi` holds a MIDI key (69 is 440 Hz),
    /// any other a frequency in Hz; `midi:PATH` or `hz:PATH` says otherwise.
    /// With `--nvoices`, a frequency only.
    #[arg(long = "describe-pitch", value_name = "HZ|PATH", requires = "describe")]
    pub(crate) describe_pitch: Option<String>,

    /// Also follow `--describe` in time: its values on consecutive stretches
    /// of SECONDS of the window, and when each is the lowest and the highest.
    ///
    /// What a figure over a whole note hides: where a note loses its pitch, or
    /// when it is rough. Each value is the descriptor's on that stretch alone,
    /// or over the shortest it can be read on, centred there (200 ms for
    /// `roughness` and `sharpness`, one transform for `centroid`, `band` and
    /// `noise`, half a second for `vibrato` and `tremolo`, 400 ms and 3 s for
    /// `lufs-momentary` and `lufs-short`). `attack`, `decay`, `t60`, `sustain`, `lufs`,
    /// `lra` and `true-peak` are not followed. A single render prints an
    /// `# every` line per stretch, then one per descriptor with its `min` and
    /// `max`; a sweep's rows get `_min`, `_min_at`, `_max`, `_max_at` and
    /// `_missing` columns, times in seconds from the window's start, `_missing`
    /// the number of stretches without a value; JSON a `describe_every` object.
    #[arg(long = "describe-every", value_name = "SECONDS", requires = "describe")]
    pub(crate) describe_every: Option<f64>,

    /// How far the descriptors may be from those of the reference, with
    /// `--compare` or `--ref`: VALUE for all those in dB, `NAME=VALUE` for one
    /// (`centroid=20`, in its unit) or for those of a name (`band=0.2`),
    /// `NAME=VALUE%` relative to the reference's value, separated by commas.
    ///
    /// Without it `--compare` and `--ref` report the difference of each
    /// descriptor and judge the samples. With it the descriptors are judged,
    /// and the samples only reported, unless `--tolerance`, `--rel-tolerance` or
    /// `--tolerance-db` is given too: two programs that drift apart may sound
    /// the same. The most precise item wins; a descriptor without a tolerance
    /// is reported as such. One beyond its tolerance fails the command, as a
    /// sample does.
    #[arg(
        long = "describe-tolerance",
        value_name = "LIST",
        allow_hyphen_values = true,
        requires = "describe"
    )]
    pub(crate) describe_tolerance: Option<String>,

    /// How far under the loudest output of the reference (its RMS over the
    /// window) the levels of two renders are told apart, dB; default 60.
    ///
    /// What is under it counts as being there: a band that holds nearly nothing
    /// moves by decibels that nobody hears. For `band`, `noise-band`, `loudness`,
    /// `lufs`, `lufs-momentary`, `lufs-short`, `sample-peak` and `true-peak`;
    /// ratios and other units are compared as they are.
    #[arg(
        long = "describe-floor",
        value_name = "DB",
        allow_negative_numbers = true,
        requires = "describe"
    )]
    pub(crate) describe_floor: Option<f64>,

    /// Set a control at an exact frame: `--at FRAME PATH=VALUE` (repeatable).
    ///
    /// The render splits its block so the change lands on the requested frame
    /// rather than the next block boundary.
    #[arg(long = "at", value_names = ["FRAME", "PATH=VALUE"], num_args = 2)]
    pub(crate) ats: Vec<String>,

    /// Play a note: `PITCH[:VEL]@ON[..OFF]` (repeatable). Requires `--nvoices` > 0.
    ///
    /// Velocity defaults to 100. Omitting `..OFF` holds the note to the end of
    /// the render, which is how an attack is measured without a release in the
    /// way.
    #[arg(long = "note", value_name = "PITCH[:VEL]@ON[..OFF]")]
    pub(crate) notes: Vec<String>,

    /// Play several pitches at once: `P1,P2,...[:VEL]@ON[..OFF]` (repeatable).
    #[arg(long = "chord", value_name = "P1,P2,...[:VEL]@ON[..OFF]")]
    pub(crate) chords: Vec<String>,

    /// Rendering protocol.
    ///
    /// `impulse-test` reproduces the reference protocol exactly — sample rate
    /// 44100, block 64, impulse on every input, buttons held for the first
    /// block, `.ir` output — and rejects any flag that would perturb it, so a
    /// regression run cannot be silently mis-configured.
    #[arg(long, value_enum, default_value_t = Protocol::Free)]
    pub(crate) protocol: Protocol,

    /// Polyphonic voice count; 0 renders the DSP directly (default, and the
    /// only mode `--protocol impulse-test` accepts).
    ///
    /// N > 0 compiles N instances from one JIT and drives them through the
    /// polyphonic wrapper ported from `poly-dsp.h` (allocation, stealing,
    /// mixing, reclamation below `--voice-stop-level`). The design's `-n`
    /// short form is not used here: `-n` already names `--render` (frames),
    /// including in this tool's own regression check against
    /// `impulse-cranelift`, which this phase must not disturb.
    ///
    /// `--note` and `--chord` play it; without one every voice stays free and
    /// the render is silence. `--set` and `--at` broadcast: the control they
    /// name is written on every voice, and on the effect when it resolves
    /// there, each within its own range (an error outside it, or `--clamp`).
    /// What a note writes (its pitch's frequency, its gain, its gate) is
    /// written as computed, whatever the sliders declare, as in `poly-dsp.h`.
    #[arg(long = "nvoices", default_value_t = 0)]
    pub(crate) nvoices: usize,

    /// Separate effect DSP, run once on the voices' mixed output.
    ///
    /// Without this, a single-file instrument that declares both `process`
    /// and `effect` has its effect extracted automatically the way
    /// `FaustPolyDspGenerator` does — wrap the source in `environment{}` and
    /// take `dsp_code.effect` — and this flag is unnecessary; pass it to
    /// override that guess or to pair a process DSP with an effect declared
    /// in a different file. Requires `--nvoices` > 0.
    #[arg(long = "effect", value_name = "FILE")]
    pub(crate) effect: Option<String>,

    /// RMS level below which a releasing voice is reclaimed as free.
    ///
    /// Default `0.00003162` (-90 dB) is `poly-dsp.h`'s `VOICE_STOP_LEVEL` —
    /// the one number in the polyphonic wrapper with an audible consequence
    /// (design §3.2): too high truncates long releases, too low never
    /// reclaims a voice under sustained play. Requires `--nvoices` > 0.
    #[arg(long = "voice-stop-level", default_value_t = poly::DEFAULT_VOICE_STOP_LEVEL)]
    pub(crate) voice_stop_level: f64,

    /// Train these controls by gradient descent, the host loop of a `rad`
    /// program whose loss and gradients leave the graph: per block of
    /// `--block` frames, the loss lane and the gradient lanes are averaged,
    /// the optimizer steps the controls (kept in their range), and the next
    /// block runs on the same instance. Comma-separated exact paths or
    /// unique suffixes, in the order of their gradient lanes. Prints one
    /// CSV row per block (`--every` thins them): block, loss, the controls.
    #[arg(long = "train", value_name = "CONTROLS", value_delimiter = ',')]
    pub(crate) train: Vec<String>,

    /// Output lane of the per-sample loss.
    #[arg(long = "loss-lane", default_value_t = 0)]
    pub(crate) loss_lane: usize,

    /// Output lane of the first control's gradient; the others follow it.
    #[arg(long = "grad-lane", default_value_t = 1)]
    pub(crate) grad_lane: usize,

    /// Update rule of `--train`.
    #[arg(long, value_enum, default_value_t = OptimizerKind::Adam)]
    pub(crate) optimizer: OptimizerKind,

    /// Learning rate of `--train`.
    #[arg(long, default_value_t = 0.01)]
    pub(crate) lr: f64,

    /// Number of blocks, one step each, of `--train`.
    #[arg(long, default_value_t = 100)]
    pub(crate) blocks: usize,

    /// Start every `--train` block from a cleared state and from frame 0 of
    /// the excitation: one pass over the same response per block, an
    /// offline calibration with one epoch per block (with `--in file:` the
    /// response is the file). Without it the blocks are the successive
    /// stretches of one stream and the state carries over.
    #[arg(long = "reset-per-block")]
    pub(crate) reset_per_block: bool,

    /// Check the gradient lanes of the `--train` controls against central
    /// finite differences of the loss lane, on one block from a fresh
    /// instance per evaluation. Fails when a relative error exceeds
    /// `--fd-tolerance`. A control is never set outside its range: within
    /// `--fd-step` of a bound the differences are one-sided, away from it,
    /// and the line says so.
    ///
    /// `--fd-check` alone, or `--fd-check=start`, checks at the descent's
    /// starting point, before it (or instead of it, with `--blocks 0`);
    /// `--fd-check=end` at the trained values, after it, where a descent is
    /// finished only if the gradient is small *and* right; `--fd-check=both`
    /// does both.
    #[arg(
        long = "fd-check",
        value_enum,
        value_name = "WHERE",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "start"
    )]
    pub(crate) fd_check: Option<FdWhere>,

    /// Step of the finite differences.
    #[arg(long = "fd-step", default_value_t = 1e-3)]
    pub(crate) fd_step: f64,

    /// Largest accepted `|rad - fd| / max(|fd|, 1)`.
    #[arg(long = "fd-tolerance", default_value_t = 0.02)]
    pub(crate) fd_tolerance: f64,

    /// Add the block's mean gradient, one `grad_CONTROL` column per trained
    /// control, to each row of `--train`.
    ///
    /// A control that stops moving has a vanishing gradient (a flat loss, or
    /// a minimum) or a vanishing step (a learning rate too small for the
    /// gradient's scale); the controls alone do not say which.
    #[arg(long = "train-verbose")]
    pub(crate) train_verbose: bool,

    /// Report what the run cost: the compilation, the `compute` calls against
    /// real time, and the worst block against its own deadline.
    ///
    /// Behind a flag because these are the only numbers here that differ from
    /// one run to the next. What is timed is `compute` alone: not the
    /// excitation, not the statistics, not the printing of the rows.
    #[arg(long = "time")]
    pub(crate) time: bool,

    /// Under `--time`, render N times, each pass from the same cleared
    /// instance and the same writes, and report the fastest pass, with the
    /// least, the median and the largest `compute` time of the N and their
    /// spread, `(max - min) / min`.
    ///
    /// The samples, the statistics and the measures are those of the last
    /// pass, the same as without the flag; the first N - 1 are timed only.
    /// One render: not with a sweep or `--points`, `--nvoices`,
    /// `--freqresp` or `--train`.
    #[arg(long = "repeat", value_name = "N", requires = "time")]
    pub(crate) repeat: Option<usize>,

    /// The frequency response of a linear program, from its impulse
    /// response: `N` log-spaced frequencies from 20 Hz to half the sample
    /// rate, or `N:FMIN:FMAX`. Rows `hz,mag_db_out0,phase_out0,...`, the
    /// phase in radians.
    ///
    /// The transform of the `-n` frames of the response is evaluated at each
    /// frequency by direct summation, so no bin grid decides where the
    /// response is known. Three more renders first check that the program is
    /// linear and time-invariant (an impulse of -0.5, one delayed, a sum of
    /// two): one that is not is refused, with the first frame at which the
    /// property breaks, since its impulse response has no transfer function
    /// to give. The share of the energy in the last tenth of the window says
    /// whether the response was still ringing when it was cut. With `--sweep`,
    /// one response per point, the swept controls heading the rows, each point
    /// rendered and checked on its own.
    #[arg(long = "freqresp", value_name = "N[:FMIN:FMAX]")]
    pub(crate) freqresp: Option<String>,

    /// Frames of silence rendered before the impulse of `--freqresp`, which
    /// then lands on frame N: the time a smoothed control needs to reach its
    /// value.
    ///
    /// A program that smooths its sliders (`si.smoo`) is time-varying until
    /// they have settled, and the time-invariance check refuses it, rightly:
    /// a response taken during the ramp is that of no filter. The response
    /// and its `-n` frames are counted from the impulse.
    #[arg(long = "settle", value_name = "N", default_value_t = 0)]
    pub(crate) settle: usize,

    /// Largest accepted departure from linearity under `--freqresp`, relative
    /// to the expected response's peak (default 1e-9 in double precision,
    /// 1e-4 in single).
    #[arg(long = "linearity-tolerance", value_name = "REL")]
    pub(crate) linearity_tolerance: Option<f64>,

    /// How a compile failure is reported: `human`, the compiler's rendered
    /// diagnostics on stderr (the default), or `json`, the compiler's
    /// diagnostics-v2 report on stdout (code, ranges, facts,
    /// machine-applicable fixes) and the one-line summary on stderr.
    ///
    /// Any other failure (a value out of range, a non-finite render, a failed
    /// comparison) is reported as text either way.
    #[arg(long = "error-format", value_enum, default_value_t = ErrorFormat::Human)]
    pub(crate) error_format: ErrorFormat,

    /// When the human diagnostics of a compile failure use color: `auto`
    /// (the default) follows `NO_COLOR`, `CLICOLOR`, `CLICOLOR_FORCE` and
    /// whether stderr is a terminal, as `faust-rs` does. Measurements on
    /// stdout are never colored.
    #[arg(long = "color", value_enum, default_value_t = ColorChoice::Auto)]
    pub(crate) color: ColorChoice,

    /// Draw the block diagrams of the program into DIR, created if needed,
    /// and exit: nothing is compiled to code or rendered, so the flags of a
    /// render are refused. Prints the index of what was written, a `file,name`
    /// CSV row per diagram (a JSON document with `--format json`).
    ///
    /// The program is the one the other modes probe: FILE's `process`, or its
    /// `-pn` definition, or under `--eval` the expressions, drawn as one
    /// diagram titled with their text in `process.svg`. A folded sub-diagram
    /// is named by its definition, `feedbackNetwork.svg`, then
    /// `feedbackNetwork-2.svg` for a second distinct diagram of the same name,
    /// in drawing order: the same input gives the same files and contents on
    /// every run. Files already in DIR are overwritten, never removed: give
    /// each figure a directory of its own.
    #[arg(
        long = "svg",
        value_name = "DIR",
        help_heading = "Block diagrams",
        conflicts_with_all = [
            "render", "sr", "block", "opt_level", "engine", "sets", "set_a", "set_b", "clamp",
            "input", "skip", "every", "list_params", "bargraphs", "quiet", "precision",
            "out", "compare", "reference", "tolerance", "rel_tolerance",
            "compare_outputs", "checks", "fail_above", "sweeps", "points", "random",
            "change_at", "reduce", "f0",
            "describe", "describe_hop", "describe_fft", "describe_spl", "describe_pitch",
            "describe_every", "describe_outputs", "describe_tolerance", "describe_floor",
            "lufs_weights", "ats",
            "notes", "chords", "nvoices", "effect", "voice_stop_level", "train",
            "loss_lane", "grad_lane", "optimizer", "lr", "blocks", "reset_per_block",
            "fd_check", "fd_step", "fd_tolerance", "train_verbose", "time", "freqresp",
            "settle", "linearity_tolerance", "non_finite", "repeat", "segment",
            "tolerance_db",
        ]
    )]
    pub(crate) svg: Option<String>,

    /// Fold out into a file of its own every named sub-diagram of a diagram
    /// whose complexity exceeds N; 0 draws everything in one file (default
    /// 25, as `-f N`).
    #[arg(
        long = "fold",
        value_name = "N",
        requires = "svg",
        help_heading = "Block diagrams"
    )]
    pub(crate) fold: Option<usize>,

    /// Smallest complexity of a sub-diagram worth a file of its own (default
    /// 2, as `-fc N`).
    #[arg(
        long = "fold-complexity",
        value_name = "N",
        requires = "svg",
        help_heading = "Block diagrams"
    )]
    pub(crate) fold_complexity: Option<usize>,

    /// Longest label, longer ones keeping their first and last thirds around
    /// `...` (default 40, as `-mns N`).
    #[arg(
        long = "max-name-size",
        value_name = "N",
        requires = "svg",
        help_heading = "Block diagrams"
    )]
    pub(crate) max_name_size: Option<usize>,

    /// Draw every constant sub-diagram as its value (`-sd`): the diagram
    /// only, the program is not changed.
    #[arg(
        long = "simplify-diagrams",
        requires = "svg",
        help_heading = "Block diagrams"
    )]
    pub(crate) simplify_diagrams: bool,

    /// SVG sized by its viewBox alone, to scale with its container (`-sc`).
    #[arg(long = "scaled-svg", requires = "svg", help_heading = "Block diagrams")]
    pub(crate) scaled_svg: bool,

    /// A drop shadow under the boxes (`-blur`).
    #[arg(
        long = "shadow-blur",
        requires = "svg",
        help_heading = "Block diagrams"
    )]
    pub(crate) shadow_blur: bool,

    /// A frame around route boxes (`-drf`).
    #[arg(
        long = "draw-route-frame",
        requires = "svg",
        help_heading = "Block diagrams"
    )]
    pub(crate) draw_route_frame: bool,

    /// The options of `faust-rs` that choose the program or shape its code,
    /// `faust-rs`'s own declaration (`-double`, `-pn`, `-vec`, `-ss`, ...):
    /// the command line goes through `faust-rs`'s
    /// [`compiler::normalize_legacy_args`] first, so their single-dash
    /// spellings are accepted too. Forwarded to FILE, to the OTHER of
    /// `--compare` and to every recompilation. `-ec`, `-os` and `-mem0` are
    /// refused: a probe drives `compute` and supplies no memory manager.
    /// Last: their help heading applies to every flag declared after them.
    #[command(flatten, next_help_heading = "Compiler options (as faust-rs)")]
    pub(crate) compile: compiler::CompileOptionArgs,
}

/// Where `--fd-check` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum FdWhere {
    /// At the descent's starting point, before it.
    Start,
    /// At the trained values, after the descent.
    End,
    /// At both.
    Both,
}

/// How a compile failure is reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ErrorFormat {
    /// The compiler's rendered diagnostics, on stderr.
    Human,
    /// The compiler's diagnostics-v2 JSON report, on stdout.
    Json,
}

/// The update rule of `--train`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum OptimizerKind {
    /// Adam with the paper's betas (0.9, 0.999) and epsilon 1e-8.
    Adam,
    /// Plain gradient descent.
    Sgd,
}

/// Refuses the first flag of `conflicts` that was given, with the message
/// `message` makes of it: what a mode does not take is an error, never a flag
/// that is ignored.
pub(crate) fn refuse<T: Copy>(
    conflicts: &[(T, bool)],
    message: impl Fn(T) -> String,
) -> Result<(), String> {
    conflicts
        .iter()
        .find(|(_, given)| *given)
        .map_or(Ok(()), |(flag, _)| Err(message(*flag)))
}

/// Flags a caller must not combine with `--protocol impulse-test`.
///
/// Rejecting rather than overriding: a protocol run whose sample rate was
/// quietly ignored would produce a `.ir` that looks valid and compares wrong.
pub(crate) fn reject_protocol_conflicts(args: &Args) -> Result<(), String> {
    let offenders: Vec<&str> = [
        ("--sr", args.sr != protocol::SAMPLE_RATE),
        ("--block", args.block != protocol::BLOCK_SIZE),
        ("--in", args.input != "impulse"),
        ("--skip", args.skip != 0),
        ("--bargraphs", args.bargraphs),
        ("--every", args.every != 1),
        ("--set", !args.sets.is_empty()),
        ("--format", args.format != Format::Ir),
        ("--sweep", !args.sweeps.is_empty()),
        ("--points", args.points.is_some()),
        ("--random", args.random.is_some()),
        ("--change-at", args.change_at.is_some()),
        ("--reduce", args.reduce.is_some()),
        ("--describe", args.describe.is_some()),
        ("--at", !args.ats.is_empty()),
        (
            "--note/--chord",
            !args.notes.is_empty() || !args.chords.is_empty(),
        ),
        ("--nvoices", args.nvoices != 0),
        // `.ir` has its own number text and is the whole output: a flag that
        // would be ignored there is refused rather than ignored.
        ("--precision", args.precision.is_some()),
        ("--out", args.out.is_some()),
        ("--fail-above", args.fail_above.is_some()),
        ("--eval", !args.evals.is_empty()),
        ("--compare/--ref/--check", verification_requested(args)),
        ("--freqresp", args.freqresp.is_some()),
        ("--svg", args.svg.is_some()),
        ("--non-finite", args.non_finite != NonFinite::Fail),
        ("--repeat", args.repeat.is_some()),
        ("--segment", args.segment.is_some()),
    ]
    .into_iter()
    .filter_map(|(flag, given)| given.then_some(flag))
    .collect();
    if offenders.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "--protocol impulse-test fixes the rendering conditions; remove {}",
            offenders.join(", ")
        ))
    }
}

/// Refuses `--non-finite report`, `--repeat` and `--segment` where they do
/// not apply, and a `--repeat` of no pass.
pub(crate) fn reject_report_and_repeat_conflicts(args: &Args) -> Result<(), String> {
    let other_modes = [
        ("--nvoices", args.nvoices > 0),
        ("--freqresp", args.freqresp.is_some()),
        ("--train", !args.train.is_empty()),
        ("--fd-check", args.fd_check.is_some()),
    ];
    if args.non_finite == NonFinite::Report {
        let conflicts: Vec<(&str, bool)> = other_modes
            .into_iter()
            .chain([
                ("--compare", args.compare.is_some()),
                ("--ref", args.reference.is_some()),
                ("--check", !args.checks.is_empty()),
                ("--format ir", args.format == Format::Ir),
            ])
            .collect();
        refuse(&conflicts, |other| {
            format!(
                "--non-finite report cannot be combined with {other}: it reports a plain \
                 render, a sweep or --points"
            )
        })?;
    }
    if let Some(passes) = args.repeat {
        if passes == 0 {
            return Err("--repeat takes a number of passes, at least 1".to_owned());
        }
        let conflicts: Vec<(&str, bool)> = [
            ("--sweep", !args.sweeps.is_empty()),
            ("--points", args.points.is_some()),
            ("--random", args.random.is_some()),
        ]
        .into_iter()
        .chain(other_modes)
        .collect();
        refuse(&conflicts, |other| {
            format!("--repeat cannot be combined with {other}: it times the passes of one render")
        })?;
    }
    if args.segment.is_some() {
        let conflicts: Vec<(&str, bool)> = [
            ("--sweep", !args.sweeps.is_empty()),
            ("--points", args.points.is_some()),
            ("--random", args.random.is_some()),
            ("--format ir", args.format == Format::Ir),
        ]
        .into_iter()
        .chain(other_modes)
        .collect();
        refuse(&conflicts, |other| {
            format!("--segment cannot be combined with {other}: it measures one render")
        })?;
    }
    Ok(())
}

/// The engine of a `-v --format json` command line, or `None` when it asks
/// for something else.
///
/// `-v` prints the version and exits whatever else the command line holds,
/// before anything else is checked (Clap's version flag): with `--format json`
/// it prints the provenance document instead, and only `--engine`, which that
/// document names, is read besides. An `--engine` that is not one leaves the
/// command line to Clap, which says so.
pub(crate) fn json_version_request(argv: &[String]) -> Option<EngineArg> {
    let (mut version, mut json, mut engine) = (false, false, EngineArg::Cranelift);
    let mut words = argv.iter().skip(1);
    while let Some(word) = words.next() {
        let (flag, inline) = match word.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (word.as_str(), None),
        };
        match flag {
            "--" => break,
            "-v" | "--version" => version = true,
            "--format" | "--engine" => {
                let Some(value) = inline.or_else(|| words.next().map(String::as_str)) else {
                    break;
                };
                if flag == "--format" {
                    json = value == "json";
                } else {
                    engine = EngineArg::from_str(value, false).ok()?;
                }
            }
            _ => {}
        }
    }
    (version && json).then_some(engine)
}

/// Whether `--compare`, `--ref` or `--check` was given.
pub(crate) fn verification_requested(args: &Args) -> bool {
    args.compare.is_some() || args.reference.is_some() || !args.checks.is_empty()
}

impl Args {
    /// The optimisation level: `--opt-level`, else the engine's default.
    pub(crate) fn opt_level(&self) -> i32 {
        self.opt_level.unwrap_or_else(|| {
            cranelift_ffi::probe::engine::Engine::from(self.engine).default_opt_level()
        })
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Args, EngineArg, json_version_request};

    #[test]
    fn the_engine_and_its_default_optimization_level_are_read() {
        let args = Args::try_parse_from(["faustprobe", "x.dsp"]).expect("parse");
        assert_eq!(args.engine, EngineArg::Cranelift);
        assert_eq!(args.opt_level(), 0);

        let args =
            Args::try_parse_from(["faustprobe", "--engine", "llvm", "x.dsp"]).expect("parse");
        assert_eq!(args.engine, EngineArg::Llvm);
        assert_eq!(args.opt_level(), -1, "LLVM defaults to its maximum");

        let args =
            Args::try_parse_from(["faustprobe", "--engine=llvm", "--opt-level", "1", "x.dsp"])
                .expect("parse");
        assert_eq!(args.opt_level(), 1);
        assert!(Args::try_parse_from(["faustprobe", "--engine", "wasm", "x.dsp"]).is_err());
    }

    #[test]
    fn a_json_version_request_is_read_before_clap() {
        let argv = |words: &[&str]| -> Vec<String> {
            std::iter::once("faustprobe")
                .chain(words.iter().copied())
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(
            json_version_request(&argv(&["-v", "--format", "json"])),
            Some(EngineArg::Cranelift)
        );
        assert_eq!(
            json_version_request(&argv(&["--format=json", "--engine=llvm", "--version"])),
            Some(EngineArg::Llvm)
        );
        assert_eq!(json_version_request(&argv(&["-v"])), None);
        assert_eq!(
            json_version_request(&argv(&["-v", "--format", "csv"])),
            None
        );
        assert_eq!(
            json_version_request(&argv(&["--format", "json", "x.dsp"])),
            None
        );
        assert_eq!(
            json_version_request(&argv(&["-v", "--format", "json", "--engine", "wasm"])),
            None,
            "an unknown engine is left to Clap"
        );
        assert_eq!(
            json_version_request(&argv(&["--", "-v", "--format", "json"])),
            None
        );
    }
}
