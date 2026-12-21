//! How results are said: the lines that go with the numbers, their JSON
//! counterparts, the account of `--time`, and where all of it is written.
//!
//! Every mode says the same things of a render (a channel's statistics, a
//! clamp, a note, the cost): they are written once, here, so that two modes
//! cannot word one fact in two ways.

use cranelift_ffi::probe::engine::Probe;
use cranelift_ffi::probe::number::{NumberFormat, Precision};
use cranelift_ffi::probe::params::{ControlKind, ControlMap};
use cranelift_ffi::probe::render::{InputMode, RenderStats};
use cranelift_ffi::probe::timing::{Passes, Timing, WorstBlock, human_seconds};

use crate::cli::{Args, EngineArg};

/// Where the lines that go with a result are written.
///
/// One rule for every mode: when nothing else owns stdout the annotations are
/// the output, and can be redirected; when a dump or a sweep's rows own it,
/// they annotate it from stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sink {
    /// The annotations are the output.
    Stdout,
    /// Rows own stdout.
    Stderr,
}

impl Sink {
    /// The sink of annotations, given whether rows own stdout.
    pub(crate) const fn beside(rows_own_stdout: bool) -> Self {
        if rows_own_stdout {
            Self::Stderr
        } else {
            Self::Stdout
        }
    }

    /// Writes one line.
    pub(crate) fn say(self, line: impl AsRef<str>) {
        match self {
            Self::Stdout => println!("{}", line.as_ref()),
            Self::Stderr => eprintln!("{}", line.as_ref()),
        }
    }

    /// Writes several.
    pub(crate) fn say_all<L: AsRef<str>>(self, lines: impl IntoIterator<Item = L>) {
        for line in lines {
            self.say(line);
        }
    }
}

/// The table of `--list-params`. `title` heads the path column: a polyphonic
/// instrument lists the controls of one voice.
pub(crate) fn print_controls(title: &str, controls: &ControlMap, fmt: &NumberFormat) {
    println!(
        "{:<44} {:<9} {:>10} {:>10} {:>10} {:>10}",
        title, "kind", "init", "min", "max", "step"
    );
    for control in controls.iter() {
        // a control's numbers live at the program's width: printed through
        // an `f64`, a single-precision step of 0.001 reads
        // 0.0010000000474974513
        println!(
            "{:<44} {:<9} {:>10} {:>10} {:>10} {:>10}",
            control.path,
            control.kind,
            fmt.sample(control.init),
            fmt.sample(control.min),
            fmt.sample(control.max),
            fmt.sample(control.step)
        );
    }
}

/// The controls of [`print_controls`], for the JSON document of
/// `--list-params`: path, kind, and the four numbers at the program's width,
/// written as the table writes them with `--precision full`, whatever
/// `--precision` says.
pub(crate) fn controls_json(controls: &ControlMap, double: bool) -> serde_json::Value {
    let width = NumberFormat::new(Precision::RoundTrip, double);
    // the shortest text at the program's width, read back as a number
    let number = |value: f64| json_number(width.sample(value).parse().unwrap_or(value));
    serde_json::Value::Array(
        controls
            .iter()
            .map(|control| {
                serde_json::json!({
                    "path": control.path,
                    "kind": control.kind.to_string(),
                    "init": number(control.init),
                    "min": number(control.min),
                    "max": number(control.max),
                    "step": number(control.step),
                })
            })
            .collect(),
    )
}

/// The `# outN:` line of each channel.
pub(crate) fn channel_lines(stats: &RenderStats, fmt: &NumberFormat) -> Vec<String> {
    stats
        .channels
        .iter()
        .enumerate()
        .map(|(ch, channel)| {
            // `peak_at` comes last: a reader keyed on the older fields does
            // not see it. And `subnormal` only when there is one: it costs CPU
            // on a target that does not flush them, and is where a tail ends.
            let subnormal = channel.subnormal_at.map_or_else(String::new, |frame| {
                format!(" subnormal={} subnormal_at={frame}", channel.subnormal)
            });
            format!(
                "# out{ch}: peak={} rms={} dc={} finite={} peak_at={}{subnormal}",
                fmt.sample(channel.peak),
                fmt.computed(channel.rms),
                fmt.computed(channel.dc),
                if channel.finite { "yes" } else { "no" },
                channel
                    .peak_at
                    .map_or_else(|| "none".to_owned(), |frame| frame.to_string())
            )
        })
        .collect()
}

/// [`channel_lines`] for the JSON documents.
pub(crate) fn channels_json(stats: &RenderStats) -> serde_json::Value {
    serde_json::Value::Array(
        stats
            .channels
            .iter()
            .map(|c| {
                serde_json::json!({
                    "peak": json_number(c.peak),
                    "rms": json_number(c.rms),
                    "dc": json_number(c.dc),
                    "peak_at": c.peak_at,
                    "subnormal": c.subnormal,
                    "subnormal_at": c.subnormal_at,
                })
            })
            .collect(),
    )
}

/// The statistics of `--segment`: per segment and output, the line of
/// [`channel_lines`] after the segment's number and frames, with the first
/// non-finite sample when there is one.
pub(crate) fn segment_lines(segments: &[RenderStats], fmt: &NumberFormat) -> Vec<String> {
    let mut lines = Vec::new();
    for (k, segment) in segments.iter().enumerate() {
        let (start, end) = (
            segment.window_start,
            segment.window_start + segment.window_len,
        );
        for (ch, line) in channel_lines(segment, fmt).into_iter().enumerate() {
            let non_finite = segment.channels[ch]
                .first_non_finite
                .map_or_else(String::new, |at| format!(" non_finite_at={}", at.frame));
            let line = line.strip_prefix("# ").unwrap_or(&line);
            lines.push(format!("# segment {k} {start}..{end} {line}{non_finite}"));
        }
    }
    lines
}

/// [`segment_lines`] for the JSON documents.
pub(crate) fn segments_json(segments: &[RenderStats]) -> serde_json::Value {
    serde_json::Value::Array(
        segments
            .iter()
            .map(|segment| {
                let mut channels = channels_json(segment);
                if let Some(array) = channels.as_array_mut() {
                    for (json, channel) in array.iter_mut().zip(&segment.channels) {
                        json["first_non_finite"] =
                            serde_json::json!(channel.first_non_finite.map(|at| at.frame));
                    }
                }
                serde_json::json!({
                    "start": segment.window_start,
                    "frames": segment.window_len,
                    "non_finite_frames": segment.non_finite_frames,
                    "channels": channels,
                })
            })
            .collect(),
    )
}

/// The window the statistics are over, for the JSON documents.
pub(crate) fn window_json(stats: &RenderStats) -> serde_json::Value {
    serde_json::json!({ "start": stats.window_start, "frames": stats.window_len })
}

/// What every JSON document starts with.
pub(crate) fn document(args: &Args) -> serde_json::Map<String, serde_json::Value> {
    let mut document = serde_json::Map::new();
    document.insert("schema_version".to_owned(), serde_json::json!(1));
    document.insert("provenance".to_owned(), provenance(args.engine));
    document.insert("dsp".to_owned(), serde_json::json!(args.file));
    document.insert("sr".to_owned(), serde_json::json!(args.sr));
    document
}

/// Which tool made a JSON document: the implementation (`rust`, `c++` or
/// `typescript`, the three faustprobes), its version, the Git commit of its
/// repository it was built from and whether its sources differed from it
/// (`null` both when it was not built from a checkout), the engine that ran
/// the program, and the libfaust it ran on (`null` here: faust-rs is its own
/// compiler).
///
/// The commit is `crates/compiler/build.rs`'s and the modified state
/// `crates/cranelift-ffi/build.rs`'s, both read when this binary was built.
pub(crate) fn provenance(engine: EngineArg) -> serde_json::Value {
    let commit = compiler::Compiler::commit();
    let modified = commit.and(option_env!("FAUSTPROBE_MODIFIED").map(|m| m == "true"));
    serde_json::json!({
        "implementation": "rust",
        "version": env!("CARGO_PKG_VERSION"),
        "commit": commit,
        "modified": modified,
        "engine": engine.name(),
        "libfaust": null,
    })
}

/// The document of `-v --format json`: the provenance alone.
pub(crate) fn version_json(engine: EngineArg) -> Result<(), String> {
    let mut document = serde_json::Map::new();
    document.insert("schema_version".to_owned(), serde_json::json!(1));
    document.insert("provenance".to_owned(), provenance(engine));
    print_json(document)
}

/// What a document that holds several renders says of `--eval` and of
/// `--time`: what each output computes, and the compilation's cost (each
/// render carries that of its own `compute` calls).
pub(crate) fn describe_program(
    document: &mut serde_json::Map<String, serde_json::Value>,
    args: &Args,
    eval_labels: Option<&[String]>,
    compile_seconds: f64,
) {
    if let Some(labels) = eval_labels {
        document.insert("eval".to_owned(), serde_json::json!(labels));
    }
    if args.time {
        document.insert(
            "timing".to_owned(),
            serde_json::json!({ "compile_s": json_number(compile_seconds) }),
        );
    }
}

/// Prints a JSON document, which is then the whole of stdout.
pub(crate) fn print_json(
    document: serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::Value::Object(document))
            .map_err(|e| e.to_string())?
    );
    Ok(())
}

/// [`time_lines`] for a render, whose worst block is named by its frame.
pub(crate) fn render_time_lines(compile_seconds: f64, timing: &Timing) -> Vec<String> {
    time_lines(compile_seconds, timing, |worst| {
        format!("frame {}", worst.frame)
    })
}

/// The cost of several renders of one program, for the outputs that have no
/// statistics block per render to carry it: a sweep's rows, an `.ir` text, a
/// family of frequency responses.
#[derive(Debug, Default)]
pub(crate) struct TotalTiming(Option<Timing>, Option<Passes>);

impl TotalTiming {
    /// Adds a render, when it was timed.
    pub(crate) fn add(&mut self, timing: Option<&Timing>) {
        let Some(timing) = timing else { return };
        match self.0.as_mut() {
            Some(total) => total.absorb(timing),
            None => self.0 = Some(timing.clone()),
        }
    }

    /// The passes of `--repeat`, which times one render.
    pub(crate) fn add_passes(&mut self, passes: Option<Passes>) {
        if passes.is_some() {
            self.1 = passes;
        }
    }

    /// The closing `# time` lines: how many renders when there are several,
    /// then the account of all of them. None when nothing was timed.
    pub(crate) fn lines(&self, compile_seconds: f64, renders: usize) -> Vec<String> {
        let Some(timing) = &self.0 else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        if renders > 1 {
            lines.push(format!("# time: {renders} renders"));
        }
        lines.extend(render_time_lines(compile_seconds, timing));
        lines.extend(self.1.as_ref().map(passes_line));
        lines
    }
}

/// Facts that explain a render whose every output is exactly zero.
///
/// Facts, not guesses: what the tool knows and the statistics do not show.
pub(crate) fn silence_notes(probe: &Probe, input: &InputMode) -> Vec<String> {
    let mut notes = vec!["every output is exactly zero over the window".to_owned()];
    let released: Vec<&str> = probe
        .control_values()
        .into_iter()
        .filter(|(control, value)| {
            matches!(control.kind, ControlKind::Button | ControlKind::CheckButton) && *value == 0.0
        })
        .map(|(control, _)| control.path.as_str())
        .collect();
    if !released.is_empty() {
        notes.push(format!(
            "buttons and checkboxes at 0: {}",
            released.join(" ")
        ));
    }
    if *input == InputMode::Zero && probe.inputs() > 0 {
        notes.push(format!(
            "input is `zero` and the program has {} input(s)",
            probe.inputs()
        ));
    }
    notes
}

/// Three significant digits of a ratio: `27.6`, `1523`, `0.84`.
pub(crate) fn three_digits(value: f64) -> String {
    let magnitude = value.abs();
    if !value.is_finite() || magnitude >= 100.0 {
        format!("{value:.0}")
    } else if magnitude >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

/// The `# time` lines of `--time`: the compilation, the `compute` calls
/// against real time, the worst block against its deadline. `worst_name` says
/// which block that is, a render counting frames and a descent blocks.
pub(crate) fn time_lines(
    compile_seconds: f64,
    timing: &Timing,
    worst_name: impl Fn(&WorstBlock) -> String,
) -> Vec<String> {
    let mut lines = vec![format!(
        "# time: compile {}",
        human_seconds(compile_seconds)
    )];
    if timing.blocks == 0 {
        return lines;
    }
    lines.push(format!(
        "# time: compute {} for {} of audio ({} frames in {} block{}): {}x real time",
        human_seconds(timing.compute_seconds),
        human_seconds(timing.audio_seconds()),
        timing.frames,
        timing.blocks,
        if timing.blocks == 1 { "" } else { "s" },
        three_digits(timing.realtime_factor())
    ));
    if let (Some(worst), Some(fraction)) = (timing.worst, timing.worst_budget_fraction()) {
        lines.push(format!(
            "# time: worst block: {}, {} frames in {}, {}% of its {} budget",
            worst_name(&worst),
            worst.frames,
            human_seconds(worst.seconds),
            three_digits(100.0 * fraction),
            human_seconds(timing.budget_seconds(worst.frames))
        ));
    }
    lines
}

/// The `# time:` line of `--repeat`: the N passes' `compute` times.
pub(crate) fn passes_line(passes: &Passes) -> String {
    format!(
        "# time: {} passes: compute min {}, median {}, max {}, spread {}%",
        passes.count,
        human_seconds(passes.min),
        human_seconds(passes.median),
        human_seconds(passes.max),
        three_digits(100.0 * passes.spread())
    )
}

/// [`passes_line`] for the JSON documents: the `passes` of a `timing`.
pub(crate) fn passes_json(passes: &Passes) -> serde_json::Value {
    serde_json::json!({
        "count": passes.count,
        "min_s": json_number(passes.min),
        "median_s": json_number(passes.median),
        "max_s": json_number(passes.max),
        "spread": json_number(passes.spread()),
    })
}

/// [`time_lines`] for the JSON documents. Seconds throughout.
pub(crate) fn timing_json(timing: &Timing) -> serde_json::Value {
    serde_json::json!({
        "compute_s": json_number(timing.compute_seconds),
        "audio_s": json_number(timing.audio_seconds()),
        "frames": timing.frames,
        "blocks": timing.blocks,
        "realtime_factor": json_number(timing.realtime_factor()),
        "worst_block": timing.worst.map(|worst| serde_json::json!({
            "frame": worst.frame,
            "frames": worst.frames,
            "seconds": json_number(worst.seconds),
            "budget_s": json_number(timing.budget_seconds(worst.frames)),
            "budget_fraction": json_number(
                timing.worst_budget_fraction().unwrap_or(f64::NAN)
            ),
        })),
    })
}

/// Names a non-finite sample the way it prints.
pub(crate) fn non_finite_name(value: f64) -> &'static str {
    if value.is_nan() {
        "NaN"
    } else if value > 0.0 {
        "+inf"
    } else {
        "-inf"
    }
}

/// JSON number, mapping a non-finite value to `null`.
///
/// `serde_json` cannot represent NaN or infinity, and silently dropping such a
/// point would hide exactly the runs worth looking at.
pub(crate) fn json_number(value: f64) -> serde_json::Value {
    serde_json::Number::from_f64(value).map_or(serde_json::Value::Null, serde_json::Value::Number)
}
