//! The plain render and the sweep: one program, its controls set, rendered
//! once or once per point.
//!
//! Three phases, in [`run_render`]:
//!
//! 1. [`Plan::prepare`]: everything the command line asks is validated before
//!    any render, in one place and one order, so that which of two errors is
//!    reported does not depend on where a check happened to be written;
//! 2. [`Run::render_point`]: one render from a cleared instance, its rows
//!    streamed as they come, then its failure if it has one;
//! 3. what is said of it, which depends on the output only: a JSON run
//!    ([`Run::json_run`]), a sweep's row ([`Run::sweep_row`]), or the
//!    statistics block ([`Run::statistics`]). An `.ir` text says nothing more.

use std::borrow::Cow;

use cranelift_ffi::probe::audio_out::SampleWriter;
use cranelift_ffi::probe::compare::{Comparison, Samples};
use cranelift_ffi::probe::engine::{Probe, RenderSpec};
use cranelift_ffi::probe::eval::csv_field;
use cranelift_ffi::probe::number::NumberFormat;
use cranelift_ffi::probe::protocol;
use cranelift_ffi::probe::render::{RenderStats, Segmenter};
use cranelift_ffi::probe::schedule::{Event, Schedule};
use cranelift_ffi::probe::sweep::{Axis, Point};
use cranelift_ffi::probe::timing::{Passes, Timing};

use crate::cli::{Args, Format, NonFinite, refuse};
use crate::failure::{NonFiniteRender, failure_context, render_failure, written_by};
use crate::measure::{Likeness, Measured, Measures, Writes};
use crate::report::{
    Sink, TotalTiming, channel_lines, channels_json, controls_json, describe_program, document,
    json_number, passes_json, passes_line, print_controls, print_json, render_time_lines,
    segment_lines, segments_json, silence_notes, timing_json, window_json,
};
use crate::setup::{
    Compiled, assignments, build_schedule, compile_timed, drawn_points, number_format,
    output_labels, parse_input_at, sweep_flag, sweep_points,
};
use crate::verify::{Disagrees, Subject, Verdict, Verification};
use crate::writes::{Clamped, Clamps, applied, check_value, prime, written};

/// A plain render, or one per point of a sweep. `impulse_test` is the
/// reference protocol, which drives the buttons.
pub(crate) fn run_render(args: &Args, impulse_test: bool) -> Result<(), String> {
    let compiled = compile_timed(args)?;
    let probe = Probe::instantiate(&compiled.factory, args.sr)?;
    let fmt = number_format(args)?;
    if args.list_params {
        if args.format == Format::Json {
            let mut document = document(args);
            document.insert("inputs".to_owned(), serde_json::json!(probe.inputs()));
            document.insert("outputs".to_owned(), serde_json::json!(probe.outputs()));
            document.insert(
                "controls".to_owned(),
                controls_json(probe.controls(), args.compile.double),
            );
            return print_json(document);
        }
        print_controls("path", probe.controls(), &fmt);
        return Ok(());
    }
    let plan = Plan::prepare(args, &compiled, &probe, impulse_test)?;
    Run {
        args,
        compiled: &compiled,
        probe: &probe,
        fmt,
        plan,
    }
    .run()
}

/// What a run will do, validated before any render.
struct Plan<'a> {
    axes: Vec<Axis>,
    /// `--reduce` and `--describe`.
    measures: Measures,
    /// `--set` and, under `--compare`, the values of FILE alone.
    fixed: Vec<(&'a str, f64)>,
    clamps: Clamps,
    /// The bargraphs' paths, for the headers; their values are read after
    /// each block (`Probe::bargraphs`, in the same order).
    bargraph_paths: Vec<String>,
    /// What each output is: `outN`, or under `--eval` the expression it
    /// computes.
    labels: Vec<String>,
    /// The `# eval outN = EXPR` lines, under `--eval`.
    legend: Vec<String>,
    verification: Verification<'a>,
    spec: RenderSpec,
    points: Vec<Point>,
    /// A sweep printed as CSV: one row per point. That row *is* the output,
    /// the swept values and what each render reduced to, so the per-frame
    /// dump is suppressed.
    sweep_csv: bool,
    /// `--segment`, in frames.
    segment: Option<usize>,
    /// `--change-at`.
    change_at: Option<usize>,
}

impl<'a> Plan<'a> {
    fn prepare(
        args: &'a Args,
        compiled: &Compiled,
        probe: &Probe,
        impulse_test: bool,
    ) -> Result<Self, String> {
        let (axes, points) = match &args.random {
            Some(spec) => drawn_points(args, spec, probe.controls(), &build_schedule(args)?)?,
            None => sweep_points(args)?,
        };
        let mut measures = Measures::prepare(
            args,
            probe.outputs(),
            args.render.saturating_sub(args.skip),
            probe.sample_rate(),
        )?;
        let schedule = build_schedule(args)?;
        if schedule.needs_poly() {
            return Err("--note/--chord require --nvoices > 0".to_owned());
        }
        // A schedule replays identically at every sweep point, which is exactly
        // what measuring a triggered instrument needs: strike the note once per
        // point while the swept parameter changes. The one genuine conflict is a
        // schedule that writes a control the sweep is also driving, where the
        // scheduled write would silently override the swept value.
        if !axes.is_empty() {
            for path in schedule.param_paths() {
                if let Some(axis) = axes.iter().find(|a| a.path == path) {
                    return Err(format!(
                        "--at writes `{}`, which {} is also driving; \
                         the scheduled write would override the swept value",
                        axis.path,
                        sweep_flag(args)
                    ));
                }
            }
        }
        let fixed = assignments(args.sets.iter().chain(&args.set_a))?;
        // Everything a render will write is checked before any render: a
        // bargraph resolves like a control but is an output the program
        // overwrites, and the scheduled writes of `--at` ignore their errors
        // inside the render loop, so an unknown or unwritable path would
        // otherwise pass in silence. A value outside its control's range is
        // checked here too (see `crate::writes`).
        let mut clamps = Clamps::default();
        for (path, value) in &fixed {
            check_value(
                probe.controls(),
                path,
                *value,
                args.clamp,
                &mut clamps.fixed,
            )?;
        }
        for (_, path, value) in schedule.param_writes() {
            check_value(probe.controls(), path, value, args.clamp, &mut clamps.fixed)?;
        }
        clamps.check_axes(probe.controls(), &axes, args.clamp)?;
        check_change_at(args, points.len())?;
        measures.ask(
            args.describe_pitch.as_deref(),
            Some(&Writes {
                controls: probe.controls(),
                fixed: &fixed,
                points: &points,
                schedule: &schedule,
            }),
        )?;
        if args.bargraphs && args.format == Format::Ir {
            return Err("--bargraphs cannot be combined with --format ir".to_owned());
        }
        let bargraph_paths: Vec<String> = probe.bargraphs().into_iter().map(|(p, _)| p).collect();
        let labels = output_labels(args, compiled.eval.as_ref(), probe.outputs())?;
        let legend: Vec<String> = if compiled.eval.is_some() {
            labels
                .iter()
                .enumerate()
                .map(|(ch, label)| format!("# eval out{ch} = {label}"))
                .collect()
        } else {
            Vec::new()
        };

        // `--compare`, `--ref`, `--check`: validated like everything else
        // before any render.
        let sweeping = !axes.is_empty();
        let verification = Verification::prepare(args, probe, &schedule, &axes, &mut clamps)?;

        let spec = RenderSpec {
            frames: args.render,
            block: args.block,
            input: parse_input_at(&args.input, args.sr, probe.inputs())?,
            skip: args.skip,
            schedule,
            drive_buttons: impulse_test,
            limit: args.fail_above,
            time: args.time,
        };

        if args.out.is_some() {
            refuse(
                &[
                    (sweep_flag(args), sweeping),
                    ("--format ir", args.format == Format::Ir),
                    ("--every", args.every != 1),
                ],
                |flag| {
                    format!(
                        "{flag} cannot be combined with --out, which writes every frame of one render"
                    )
                },
            )?;
        }
        // `.ir` describes exactly one render and cannot hold a sweep at all.
        if sweeping && args.format == Format::Ir {
            return Err(format!(
                "{} cannot be combined with --format ir",
                sweep_flag(args)
            ));
        }
        if args.describe.is_some() && args.format == Format::Ir {
            return Err("--describe cannot be combined with --format ir".to_owned());
        }
        let segment = match args.segment {
            None => None,
            Some(seconds) if !(seconds > 0.0 && seconds.is_finite()) => {
                return Err("--segment takes a positive number of seconds".to_owned());
            }
            Some(seconds) => {
                let frames = (seconds * f64::from(args.sr)).round();
                if frames < 1.0 {
                    return Err(format!(
                        "--segment {seconds}: shorter than a frame at {} Hz",
                        args.sr
                    ));
                }
                Some(frames as usize)
            }
        };
        Ok(Self {
            sweep_csv: sweeping && args.format == Format::Csv,
            axes,
            measures,
            fixed,
            clamps,
            bargraph_paths,
            labels,
            legend,
            verification,
            spec,
            points,
            segment,
            change_at: args.change_at,
        })
    }

    /// The point `row` goes to at `--change-at`, with that frame: the next
    /// one, the first after the last.
    fn change(&self, row: usize) -> Option<(usize, &Point)> {
        self.change_at
            .map(|frame| (frame, &self.points[(row + 1) % self.points.len()]))
    }

    /// What the render of the point `row` runs under: its schedule holds the
    /// writes of `--change-at`.
    fn spec_of(&self, row: usize) -> Cow<'_, RenderSpec> {
        let Some((frame, next)) = self.change(row) else {
            return Cow::Borrowed(&self.spec);
        };
        let mut spec = self.spec.clone();
        for (path, value) in &next.assignments {
            let (path, value) = (path.clone(), *value);
            spec.schedule.push(frame, Event::SetParam { path, value });
        }
        Cow::Owned(spec)
    }
}

/// Refuses a `--change-at` that would change nothing, or what a render that
/// changes cannot be measured by.
fn check_change_at(args: &Args, points: usize) -> Result<(), String> {
    let Some(frame) = args.change_at else {
        return Ok(());
    };
    if points < 2 {
        return Err(
            "--change-at goes from a point to the next: it needs two points or more, of --points, \
             --sweep or --random"
                .to_owned(),
        );
    }
    if frame == 0 || frame >= args.render {
        return Err(format!(
            "--change-at {frame}: it takes a frame of the render after the first, 1 to {}",
            args.render.saturating_sub(1)
        ));
    }
    if args
        .describe_pitch
        .as_ref()
        .is_some_and(|pitch| pitch.parse::<f64>().is_err())
    {
        return Err(
            "--change-at cannot be combined with a control as --describe-pitch: give a frequency"
                .to_owned(),
        );
    }
    Ok(())
}

/// One render, once it succeeded: what the outputs are made of.
struct Rendered<'r> {
    stats: RenderStats,
    /// The window's samples, per output, when something needs them.
    collected: Vec<Vec<f64>>,
    /// Facts that explain an exactly silent render.
    notes: Vec<String>,
    /// The clamps this render ran under.
    clamps: Vec<&'r Clamped>,
    /// What the program's bargraphs show at the end of this render.
    bargraphs: Vec<(String, f64)>,
    /// Its `--reduce` and `--describe` values.
    measured: Measured,
    /// Whether the frames were dumped on stdout.
    dumping: bool,
    /// Where the render turned non-finite, under `--non-finite report`.
    non_finite: Option<NonFiniteRender>,
    /// The `compute` times of the passes of `--repeat`; `stats.timing` is
    /// then the fastest pass's.
    passes: Option<Passes>,
    /// The statistics of each segment of `--segment`.
    segments: Vec<RenderStats>,
}

/// A validated run, and what it renders with.
struct Run<'a> {
    args: &'a Args,
    compiled: &'a Compiled,
    probe: &'a Probe,
    fmt: NumberFormat,
    plan: Plan<'a>,
}

impl Run<'_> {
    fn run(&self) -> Result<(), String> {
        let (args, plan) = (self.args, &self.plan);
        let report = args.non_finite == NonFinite::Report;
        let rows_alone = plan.sweep_csv || args.format == Format::Ir;
        if plan.sweep_csv && !args.quiet {
            println!("{}", self.sweep_header().join(","));
        }
        // Where the annotations of a render go: under `--quiet` they are the
        // output (stdout, redirectable); otherwise they annotate a dump or a
        // sweep's rows, which own stdout, and belong on stderr.
        let annotate = Sink::beside(!args.quiet || rows_alone);
        // A sweep's rows and an `.ir` text have no statistics block to carry
        // the clamps: say them once, before the rows.
        if rows_alone {
            annotate.say_all(plan.clamps.all().map(Clamped::line));
        }
        // A sweep's columns keep their `REDUCTION_outN` names, which scripts
        // key on; what each `outN` is goes before the rows.
        if plan.sweep_csv {
            annotate.say_all(&plan.legend);
            annotate.say_all(plan.verification.sweep_heading());
            if plan.verification.compares() {
                annotate.say_all(plan.measures.likeness_heading(None, &self.fmt));
            }
        }

        let mut runs: Vec<serde_json::Value> = Vec::new();
        let mut silent_points = 0usize;
        // every point's values, for the notes after a sweep's rows
        let mut measured: Vec<Measured> = Vec::new();
        // `--time` over the renders that have no statistics block of their
        // own to carry it: a sweep's rows, an `.ir` text
        let mut total_timing = TotalTiming::default();
        // a comparison or a check that failed: reported after the output,
        // which carries its details
        let mut verification_failure: Option<(usize, Disagrees)> = None;
        let mut disagreeing = 0usize;
        let mut comparisons: Vec<Comparison> = Vec::new();
        let mut likenesses: Vec<Likeness> = Vec::new();
        // the renders that turned non-finite, under `--non-finite report`
        let mut non_finite_renders = 0usize;

        for (row, point) in plan.points.iter().enumerate() {
            let rendered = self.render_point(row, point)?;
            if rendered.non_finite.is_some() {
                non_finite_renders += 1;
            }
            if !rendered.notes.is_empty() {
                silent_points += 1;
            }
            // After the bargraphs were read: `--check reset` renders again on
            // this instance.
            let mut verdict = self.verify(row, point, &rendered)?;
            if let Some(failure) = &verdict.failure {
                disagreeing += 1;
                verification_failure.get_or_insert_with(|| (row + 1, failure.clone()));
            }
            total_timing.add(rendered.stats.timing.as_ref());
            total_timing.add_passes(rendered.passes);
            match args.format {
                Format::Json => {
                    let compared = std::mem::take(&mut verdict.json);
                    runs.push(self.json_run(row, point, &rendered, compared));
                }
                // The .ir text is compared byte for byte; emit nothing else.
                Format::Ir => {}
                Format::Csv if plan.sweep_csv => {
                    let mut fields = self.sweep_row(point, &rendered);
                    fields.extend(Verification::row(&verdict, &self.fmt));
                    fields.extend(verdict.likeness.iter().flat_map(|l| l.row(&self.fmt)));
                    println!("{}", fields.join(","));
                    if let Some(non_finite) = &rendered.non_finite {
                        annotate.say_all(non_finite.lines(&format!("row {}: ", row + 1)));
                    }
                }
                Format::Csv => self.statistics(&rendered, &verdict),
            }
            measured.push(rendered.measured);
            comparisons.extend(verdict.comparison);
            likenesses.extend(verdict.likeness);
        }

        // A sweep's rows and an `.ir` text: one account for all the renders.
        if rows_alone {
            annotate.say_all(total_timing.lines(self.compiled.seconds, plan.points.len()));
        }
        // A sweep's rows show their zeros; what they do not show is why. One
        // render's notes stand for all when every point was silent.
        if plan.sweep_csv && silent_points == plan.points.len() {
            for note in silence_notes(self.probe, &plan.spec.input) {
                annotate.say(format!("# note: {note} (at every sweep point)"));
            }
        }
        if plan.sweep_csv {
            annotate.say_all(plan.measures.sweep_notes(&measured));
            annotate.say_all(Verification::summary(&comparisons, &self.fmt));
            annotate.say_all(plan.measures.likeness_summary(&likenesses, &self.fmt));
        }
        if args.format == Format::Json {
            let mut document = document(args);
            document.insert("frames".to_owned(), serde_json::json!(args.render));
            document.insert(
                "reduce".to_owned(),
                serde_json::json!(plan.measures.reduction.map(|r| r.to_string())),
            );
            document.insert("runs".to_owned(), serde_json::Value::Array(runs));
            let labels = self
                .compiled
                .eval
                .is_some()
                .then_some(plan.labels.as_slice());
            describe_program(&mut document, args, labels, self.compiled.seconds);
            print_json(document)?;
        }
        // Every render has its row, those that turned non-finite included:
        // the exit status says there were some.
        if report && non_finite_renders > 0 {
            return Err(if plan.points.len() == 1 {
                "render produced non-finite samples".to_owned()
            } else {
                format!(
                    "{non_finite_renders} of {} renders produced non-finite samples",
                    plan.points.len()
                )
            });
        }
        // The output above carries the details of a comparison or a check
        // that failed; the verdict is the exit status.
        match verification_failure {
            None => Ok(()),
            Some((_, failure)) if plan.axes.is_empty() => Err(failure.text()),
            Some((row, failure)) => {
                let of = plan.points.len();
                Err(failure.at_row(row, disagreeing, of))
            }
        }
    }

    /// Whether a sweep's rows hold measures: a comparison takes the place of
    /// the three statistics, not of a reduction or of descriptors.
    fn measures_in_rows(&self) -> bool {
        !self.plan.verification.requested
            || self.args.reduce.is_some()
            || self.args.describe.is_some()
    }

    /// The header of a sweep's rows: the swept controls, then per output the
    /// reduction or the three statistics, then the descriptors, the bargraphs
    /// and the comparison.
    fn sweep_header(&self) -> Vec<String> {
        let plan = &self.plan;
        let mut header: Vec<String> = plan.axes.iter().map(|a| a.path.clone()).collect();
        if self.measures_in_rows() {
            header.extend(plan.measures.header(self.probe.outputs()));
        }
        if self.args.bargraphs {
            header.extend(plan.bargraph_paths.iter().cloned());
        }
        if self.args.non_finite == NonFinite::Report {
            header.extend(["non_finite_frame".to_owned(), "non_finite_out".to_owned()]);
        }
        header.extend(plan.verification.header(self.probe.outputs()));
        if plan.verification.compares() {
            header.extend(plan.measures.likeness_header(plan.verification.outputs()));
        }
        header
    }

    /// The header of the per-frame dump.
    fn print_frames_header(&self) {
        let (args, probe) = (self.args, self.probe);
        match args.format {
            Format::Csv => {
                print!("frame");
                for label in &self.plan.labels {
                    print!(",{}", csv_field(label));
                }
                if args.bargraphs {
                    for path in &self.plan.bargraph_paths {
                        print!(",{path}");
                    }
                }
                println!();
            }
            Format::Ir => print!(
                "{}",
                protocol::header(probe.inputs(), probe.outputs(), args.render)
            ),
            Format::Json => {}
        }
    }

    /// One frame of the per-frame dump.
    fn print_frame(&self, frame: usize, samples: &[f64]) {
        match self.args.format {
            Format::Csv => {
                let mut line = frame.to_string();
                for value in samples {
                    line.push(',');
                    line.push_str(&self.fmt.sample(*value));
                }
                if self.args.bargraphs {
                    // read after the block this frame belongs to was
                    // computed: the value at that block's last sample
                    for (_, value) in self.probe.bargraphs() {
                        line.push(',');
                        line.push_str(&self.fmt.sample(value));
                    }
                }
                println!("{line}");
            }
            Format::Ir => print!("{}", protocol::frame_line(frame, samples)),
            Format::Json => {}
        }
    }

    /// Renders one point, the `row`th, from a cleared instance, streaming its
    /// rows, and fails if the render does.
    fn render_point<'r>(&'r self, row: usize, point: &Point) -> Result<Rendered<'r>, String> {
        let (args, plan, probe) = (self.args, &self.plan, self.probe);
        let spec = plan.spec_of(row);
        // `--repeat N`: N - 1 passes timed only, before the render that is
        // reported, each from the same state
        let mut timings: Vec<Timing> = Vec::new();
        for _ in 1..args.repeat.unwrap_or(1) {
            prime(probe, &plan.fixed, point)?;
            timings.extend(probe.render(&spec, |_, _| {}).timing);
        }
        prime(probe, &plan.fixed, point)?;

        let mut writer = match &args.out {
            Some(path) => Some(SampleWriter::create(
                std::path::Path::new(path),
                probe.outputs(),
                args.render.saturating_sub(args.skip),
                args.compile.double,
                args.sr,
            )?),
            None => None,
        };
        let dumping = !args.quiet && writer.is_none();
        let streaming = dumping && args.format != Format::Json && !plan.sweep_csv;
        if streaming {
            self.print_frames_header();
        }

        // a spectral reduction and the descriptors need the samples: collect
        // them only when one is asked for
        let want_samples = plan.verification.requested || plan.measures.needs_samples();
        let mut collected: Vec<Vec<f64>> = if want_samples {
            vec![Vec::new(); probe.outputs()]
        } else {
            Vec::new()
        };
        let every = args.every.max(1);
        let mut segmenter = plan
            .segment
            .map(|len| Segmenter::new(len, probe.outputs(), args.compile.double));
        let mut stats = probe.render(&spec, |frame, samples| {
            if let Some(segmenter) = segmenter.as_mut() {
                segmenter.push(frame, samples);
            }
            if want_samples {
                for (ch, value) in samples.iter().enumerate() {
                    collected[ch].push(*value);
                }
            }
            if let Some(writer) = writer.as_mut() {
                writer.push(samples);
            }
            if streaming && (frame - plan.spec.skip).is_multiple_of(every) {
                self.print_frame(frame, samples);
            }
        });
        if let Some(writer) = writer {
            writer.finish()?;
        }

        // A non-finite sample invalidates a measurement, so the free path
        // fails on it. The `.ir` path must not: the reference corpus contains
        // DSPs whose expected output has NaN in it (`sound.dsp`, frames 41 and
        // 845), and the artifact is what `filesCompare` judges: the exit code
        // says whether the render was produced, not whether the DSP diverged.
        // `impulse-cranelift` exits 0 there, and the probe must match it to be
        // a drop-in replacement.
        let non_finite = (args.format != Format::Ir)
            .then(|| stats.first_non_finite())
            .flatten();
        // Under `--non-finite report` a non-finite render is a result, unless
        // a runaway that `--fail-above` sees comes first.
        let runaway_first = stats.first_above().is_some_and(|(_, above)| {
            non_finite.is_none_or(|(_, first)| above.frame <= first.frame)
        });
        let reported = match non_finite {
            Some((channel, first)) if args.non_finite == NonFinite::Report && !runaway_first => {
                Some(NonFiniteRender {
                    channel,
                    first,
                    frames: stats.non_finite_frames,
                    of: args.render,
                    by: written_by(
                        first.frame,
                        &written(probe.controls(), &plan.fixed, point),
                        &spec.schedule,
                        probe.controls(),
                    ),
                })
            }
            _ => None,
        };
        if reported.is_none()
            && let Some(failure) = render_failure(
                &stats,
                non_finite,
                args.fail_above,
                args.render,
                &self.fmt,
                |frame| self.context(point, &spec.schedule, frame),
            )
        {
            return Err(failure);
        }
        // the cost reported is the fastest pass's
        let passes = if timings.is_empty() {
            None
        } else {
            timings.extend(stats.timing.take());
            Passes::fastest(&timings).map(|(passes, fastest)| {
                stats.timing = Some(fastest.clone());
                passes
            })
        };
        // Exact silence is nearly always a gate never pressed or an input
        // never fed: the facts the tool has go with the numbers.
        let notes = if stats.is_silent() {
            silence_notes(probe, &plan.spec.input)
        } else {
            Vec::new()
        };
        let measured = plan.measures.measure(&stats, &collected, row);
        Ok(Rendered {
            stats,
            collected,
            notes,
            clamps: plan.clamps.of_point(point),
            bargraphs: probe.bargraphs(),
            measured,
            dumping,
            non_finite: reported,
            passes,
            segments: segmenter.map(Segmenter::finish).unwrap_or_default(),
        })
    }

    /// What a failure at `frame` of this point's render is explained with.
    fn context(&self, point: &Point, schedule: &Schedule, frame: usize) -> String {
        failure_context(
            frame,
            &written(self.probe.controls(), &self.plan.fixed, point),
            schedule,
            self.probe.controls(),
        )
    }

    /// `--compare`, `--ref`, `--check` on one render, that of the point `row`.
    fn verify(
        &self,
        row: usize,
        point: &Point,
        rendered: &Rendered<'_>,
    ) -> Result<Verdict, String> {
        let plan = &self.plan;
        if !plan.verification.requested {
            return Ok(Verdict::default());
        }
        let render = Samples {
            start: plan.spec.skip,
            channels: rendered.collected.clone(),
        };
        let spec = plan.spec_of(row);
        let subject = Subject {
            args: self.args,
            factory: &self.compiled.factory,
            probe: self.probe,
            spec: &spec,
            fixed: &plan.fixed,
            point,
            row,
            measures: &plan.measures,
            measured: &rendered.measured,
            fmt: &self.fmt,
        };
        plan.verification.judge(&subject, &render, |frame| {
            self.context(point, &spec.schedule, frame)
        })
    }

    /// One render, as an entry of the JSON document's `runs`.
    fn json_run(
        &self,
        row: usize,
        point: &Point,
        rendered: &Rendered<'_>,
        compared: serde_json::Map<String, serde_json::Value>,
    ) -> serde_json::Value {
        let stats = &rendered.stats;
        let mut entry = serde_json::Map::new();
        // the values the render used
        let values = |point: &Point| -> serde_json::Map<String, serde_json::Value> {
            applied(self.probe.controls(), point)
                .into_iter()
                .map(|(path, value)| (path, json_number(value)))
                .collect()
        };
        entry.insert("set".to_owned(), values(point).into());
        if let Some((frame, next)) = self.plan.change(row) {
            entry.insert(
                "change".to_owned(),
                serde_json::json!({ "frame": frame, "set": values(next) }),
            );
        }
        if !rendered.clamps.is_empty() {
            entry.insert(
                "clamped".to_owned(),
                serde_json::Value::Array(rendered.clamps.iter().map(|c| c.json()).collect()),
            );
        }
        if !rendered.notes.is_empty() {
            entry.insert("notes".to_owned(), serde_json::json!(rendered.notes));
        }
        entry.extend(compared);
        if self.args.non_finite == NonFinite::Report {
            entry.insert(
                "non_finite".to_owned(),
                rendered
                    .non_finite
                    .as_ref()
                    .map_or(serde_json::Value::Null, NonFiniteRender::json),
            );
        }
        entry.insert("window".to_owned(), window_json(stats));
        let measures = &self.plan.measures;
        if let Some((name, values)) = measures.reduced_json(&rendered.measured) {
            entry.insert(name, values);
        } else {
            // Without an explicit reduction, report the full statistics
            // rather than nothing: a sweep with no numbers is useless.
            entry.insert("channels".to_owned(), channels_json(stats));
        }
        if self.plan.segment.is_some() {
            entry.insert("segments".to_owned(), segments_json(&rendered.segments));
        }
        measures.describe_into(&mut entry, &rendered.measured);
        if !rendered.bargraphs.is_empty() {
            let mut shown = serde_json::Map::new();
            for (path, value) in &rendered.bargraphs {
                shown.insert(path.clone(), json_number(*value));
            }
            entry.insert("bargraphs".to_owned(), serde_json::Value::Object(shown));
        }
        if let Some(timing) = &stats.timing {
            let mut timing = timing_json(timing);
            if let (Some(passes), Some(object)) = (&rendered.passes, timing.as_object_mut()) {
                object.insert("passes".to_owned(), passes_json(passes));
            }
            entry.insert("timing".to_owned(), timing);
        }
        serde_json::Value::Object(entry)
    }

    /// One render, as a row of a sweep.
    fn sweep_row(&self, point: &Point, rendered: &Rendered<'_>) -> Vec<String> {
        let (fmt, stats) = (&self.fmt, &rendered.stats);
        // the value the render used: the requested one, unless `--clamp`
        // clamped it, and then the row must not claim the requested one
        let mut row: Vec<String> = applied(self.probe.controls(), point)
            .into_iter()
            .map(|(_, value)| format!("{value}"))
            .collect();
        if self.measures_in_rows() {
            row.extend(self.plan.measures.row(&rendered.measured, stats, fmt));
        }
        if self.args.bargraphs {
            row.extend(rendered.bargraphs.iter().map(|(_, v)| fmt.sample(*v)));
        }
        if self.args.non_finite == NonFinite::Report {
            match &rendered.non_finite {
                Some(non_finite) => row.extend([
                    non_finite.first.frame.to_string(),
                    non_finite.channel.to_string(),
                ]),
                None => row.extend([String::new(), String::new()]),
            }
        }
        row
    }

    /// One render, as the statistics block.
    fn statistics(&self, rendered: &Rendered<'_>, verdict: &Verdict) {
        let (args, fmt, stats) = (self.args, &self.fmt, &rendered.stats);
        // With `--quiet` or `--out` the statistics are the whole output, so
        // they go to stdout and can be redirected; otherwise they annotate a
        // dump that already owns stdout, and belong on stderr.
        let sink = Sink::beside(rendered.dumping);
        sink.say(format!(
            "# frames={} sr={} window={}..{} ({} frames)",
            args.render,
            args.sr,
            stats.window_start,
            stats.window_start + stats.window_len,
            stats.window_len
        ));
        sink.say_all(&self.plan.legend);
        sink.say_all(channel_lines(stats, fmt));
        if let Some(non_finite) = &rendered.non_finite {
            sink.say_all(non_finite.lines(""));
        }
        sink.say_all(segment_lines(&rendered.segments, fmt));
        sink.say_all(self.plan.measures.lines(&rendered.measured, fmt));
        for (path, value) in &rendered.bargraphs {
            sink.say(format!("# bargraph {path}={}", fmt.sample(*value)));
        }
        sink.say_all(rendered.clamps.iter().map(|c| c.line()));
        sink.say_all(rendered.notes.iter().map(|note| format!("# note: {note}")));
        sink.say_all(&verdict.lines);
        if let Some(timing) = &stats.timing {
            sink.say_all(render_time_lines(self.compiled.seconds, timing));
        }
        sink.say_all(rendered.passes.as_ref().map(passes_line));
    }
}
