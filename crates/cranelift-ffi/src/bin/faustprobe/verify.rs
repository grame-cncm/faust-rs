//! `--compare`, `--ref` and `--check`: did this change a sample?
//!
//! Two halves. [`Verification::prepare`] settles everything before any render,
//! like the rest of the command line: the tolerance, the checks, the second
//! program compiled and its own writes checked, the reference file read.
//! [`Verification::judge`] then looks at one render's samples and returns
//! what is said of them and whether the command fails. `--compare` may do so at
//! each point of a sweep: a row per point ([`Verification::row`]), then what is
//! said of them all ([`Verification::summary`]).

use std::rc::Rc;

use cranelift_ffi::probe::audio_file::read_channels;
use cranelift_ffi::probe::compare::{ChannelDiff, Comparison, Samples, Tolerance, compare};
use cranelift_ffi::probe::engine::{Factory, Probe, RenderSpec};
use cranelift_ffi::probe::number::NumberFormat;
use cranelift_ffi::probe::schedule::Schedule;
use cranelift_ffi::probe::sweep::{Axis, Point};

use crate::cli::{Args, Format, refuse, verification_requested};
use crate::determinism;
use crate::failure::failure_context;
use crate::measure::{Likeness, Measured, Measures};
use crate::report::{json_number, non_finite_name};
use crate::setup::{assignments, compile_program, compiler_args, sweep_flag};
use crate::writes::{Clamps, check_value, written};

/// An invariant `--check` verifies on the render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Check {
    /// The same samples at this block size.
    Block(usize),
    /// The same samples again after a reset of the instance.
    Reset,
    /// The same samples from an instance first initialized at this rate and
    /// run, then initialized again at the render's rate.
    Reinit(i32),
    /// The same samples from a second compilation.
    Determinism,
    /// The distance between the two sample widths.
    Width,
}

impl Check {
    pub(crate) fn name(self) -> String {
        match self {
            Self::Block(size) => format!("block={size}"),
            Self::Reset => "reset".to_owned(),
            Self::Reinit(rate) => format!("reinit={rate}"),
            Self::Determinism => "determinism".to_owned(),
            Self::Width => "width".to_owned(),
        }
    }
}

/// Block sizes `--check block` tries when none is given: a sample at a time,
/// a size that divides nothing, and a large one.
pub(crate) const DEFAULT_CHECK_BLOCKS: [usize; 3] = [1, 7, 512];

/// Parses the `--check` occurrences. `block` sizes equal to the render's own
/// are dropped: that render is what the others are compared with.
pub(crate) fn parse_checks(specs: &[String], own_block: usize) -> Result<Vec<Check>, String> {
    let mut checks = Vec::new();
    let mut push = |check: Check| {
        if check != Check::Block(own_block) && !checks.contains(&check) {
            checks.push(check);
        }
    };
    for spec in specs {
        match spec.as_str() {
            "reset" => push(Check::Reset),
            "determinism" => push(Check::Determinism),
            "width" => push(Check::Width),
            "block" => DEFAULT_CHECK_BLOCKS
                .into_iter()
                .for_each(|n| push(Check::Block(n))),
            "all" => {
                DEFAULT_CHECK_BLOCKS
                    .into_iter()
                    .for_each(|n| push(Check::Block(n)));
                push(Check::Reset);
                push(Check::Determinism);
                push(Check::Width);
            }
            other if other.starts_with("reinit=") => {
                for rate in other["reinit=".len()..].split(',') {
                    match rate.trim().parse::<i32>() {
                        Ok(sr) if sr > 0 => push(Check::Reinit(sr)),
                        _ => {
                            return Err(format!(
                                "`--check {other}`: `{rate}` is not a sample rate"
                            ));
                        }
                    }
                }
            }
            other => {
                let sizes = other.strip_prefix("block=").ok_or_else(|| {
                    format!(
                        "unknown check `{other}` (expected block[=N1,N2,...], reset, reinit=SR0[,SR1,...], determinism, width or all)"
                    )
                })?;
                for size in sizes.split(',') {
                    match size.trim().parse::<usize>() {
                        Ok(n) if n > 0 => push(Check::Block(n)),
                        _ => {
                            return Err(format!("`--check {other}`: `{size}` is not a block size"));
                        }
                    }
                }
            }
        }
    }
    Ok(checks)
}

/// Renders `probe` from a cleared instance with `sets` written, keeping the
/// window's samples. A reference that is not finite cannot be compared with.
pub(crate) fn render_for_comparison(
    probe: &Probe,
    spec: &RenderSpec,
    sets: &[(&str, f64)],
    what: &str,
) -> Result<Samples, String> {
    probe.reset();
    render_as_it_is(probe, spec, sets, what)
}

/// [`render_for_comparison`] on the instance as it is, not reset first.
fn render_as_it_is(
    probe: &Probe,
    spec: &RenderSpec,
    sets: &[(&str, f64)],
    what: &str,
) -> Result<Samples, String> {
    for (path, value) in sets {
        probe.set(path, *value)?;
    }
    let (stats, samples) = probe.collect(spec);
    if let Some((channel, located)) = stats.first_non_finite() {
        return Err(format!(
            "{what} produced non-finite samples: first at frame {}, out{channel} ({}){}",
            located.frame,
            non_finite_name(located.value),
            failure_context(
                located.frame,
                &written(probe.controls(), sets, &Point::default()),
                &spec.schedule,
                probe.controls()
            )
        ));
    }
    Ok(samples)
}

/// One comparison, as the lines printed with the statistics. `gate` says
/// whether a disagreement fails the command or is only reported (`--check
/// width` without a tolerance).
pub(crate) fn comparison_lines(
    tag: &str,
    comparison: &Comparison,
    gate: bool,
    in_db: bool,
    fmt: &NumberFormat,
) -> Vec<String> {
    comparison
        .channels
        .iter()
        .map(|(ch, diff)| {
            if diff.identical {
                return format!("# {tag} out{ch}: identical");
            }
            let at = diff.max_abs_at.map_or_else(
                || "a non-finite sample".to_owned(),
                |frame| format!("frame {frame}"),
            );
            let verdict = match diff.first_beyond {
                Some(d) if gate => format!(
                    "first beyond tolerance: frame {} ({} vs {})",
                    d.frame,
                    fmt.sample(d.value),
                    fmt.sample(d.reference)
                ),
                Some(d) => format!("first difference: frame {}", d.frame),
                None => "within tolerance".to_owned(),
            };
            let db = if in_db {
                format!(
                    ", max_db={}, rms_db={}",
                    fmt.computed(decibels(diff.max_rel)),
                    fmt.computed(decibels(diff.rms_rel))
                )
            } else {
                String::new()
            };
            format!(
                "# {tag} out{ch}: max_abs={} at {at}, max_rel={}{db}, {verdict}",
                fmt.computed(diff.max_abs),
                fmt.computed(diff.max_rel)
            )
        })
        .collect()
}

/// `max_rel` or `rms_rel` in decibels, rounded to 0.01 dB (half away from
/// zero): the three faustprobes compute a logarithm with three math libraries,
/// which may part in the last bit, never in the second decimal. Minus infinity
/// for identical renders, plus infinity against a silent reference.
pub(crate) fn decibels(relative: f64) -> f64 {
    if relative == 0.0 {
        f64::NEG_INFINITY
    } else {
        (20.0 * relative.log10() * 100.0).round() / 100.0
    }
}

/// One comparison, for the JSON document; `max_db` and `rms_db` with each
/// output when the tolerance was given in decibels, or at the points of a sweep
/// (`null` when infinite).
pub(crate) fn comparison_json(comparison: &Comparison, in_db: bool) -> serde_json::Value {
    let channels: Vec<serde_json::Value> = comparison
        .channels
        .iter()
        .map(|(ch, diff)| {
            let mut json = serde_json::json!({
                "output": ch,
                "identical": diff.identical,
                "max_abs": json_number(diff.max_abs),
                "max_abs_at": diff.max_abs_at,
                "max_rel": json_number(diff.max_rel),
                "first_beyond": diff.first_beyond.map(|d| serde_json::json!({
                    "frame": d.frame,
                    "value": json_number(d.value),
                    "reference": json_number(d.reference),
                })),
            });
            if in_db {
                json["max_db"] = json_number(decibels(diff.max_rel));
                json["rms_db"] = json_number(decibels(diff.rms_rel));
            }
            json
        })
        .collect();
    serde_json::json!({ "agrees": comparison.agrees(), "channels": channels })
}

/// What `--compare`, `--ref` and `--check` need, settled before any render.
pub(crate) struct Verification<'a> {
    /// Whether any of the three was given.
    pub(crate) requested: bool,
    tolerance: Tolerance,
    /// Whether `--tolerance`, `--rel-tolerance` or `--tolerance-db` was
    /// given: `--check width` is a gate with one, a report without.
    explicit_tolerance: bool,
    /// `--tolerance-db`: the relative tolerance, as given in decibels.
    tolerance_db: Option<f64>,
    compared_outputs: Option<&'a [usize]>,
    checks: Vec<Check>,
    /// `--compare`: the second program, and the values it alone is given.
    other: Option<(&'a str, Probe)>,
    other_sets: Vec<(&'a str, f64)>,
    /// `--ref`: the render saved earlier.
    reference: Option<(&'a str, Samples)>,
    /// Whether the render is one of a sweep's.
    sweeping: bool,
    /// Whether a sample beyond the tolerance fails the command, or is only
    /// reported: `--describe-tolerance` alone judges the descriptors instead.
    judges_samples: bool,
}

/// The render that is judged, and what rendering it again takes.
pub(crate) struct Subject<'a> {
    pub(crate) args: &'a Args,
    pub(crate) factory: &'a Rc<Factory>,
    pub(crate) probe: &'a Probe,
    pub(crate) spec: &'a RenderSpec,
    /// The `--set` values of FILE.
    pub(crate) fixed: &'a [(&'a str, f64)],
    /// The point of a sweep it renders, empty without one.
    pub(crate) point: &'a Point,
    /// Its place among them.
    pub(crate) row: usize,
    /// What the render is measured by, and what it measured.
    pub(crate) measures: &'a Measures,
    pub(crate) measured: &'a Measured,
    pub(crate) fmt: &'a NumberFormat,
}

/// A comparison or a check that failed: what did, and where first.
#[derive(Debug, Clone)]
pub(crate) struct Disagrees {
    what: String,
    first: String,
}

impl Disagrees {
    /// The error of a render alone.
    pub(crate) fn text(&self) -> String {
        format!("{}\n  first: {}", self.what, self.first)
    }

    /// The error of a sweep of which `count` renders of `of` disagree, this one,
    /// at `row`, being the first.
    pub(crate) fn at_row(&self, row: usize, count: usize, of: usize) -> String {
        format!(
            "{count} of {of} points: {}\n  first: row {row}, {}",
            self.what, self.first
        )
    }
}

/// What is said of a render that was verified.
#[derive(Default)]
pub(crate) struct Verdict {
    /// The `# compare` and `# check` lines.
    pub(crate) lines: Vec<String>,
    /// Their JSON counterparts, `compare` and `checks`.
    pub(crate) json: serde_json::Map<String, serde_json::Value>,
    /// The first comparison or check that failed: reported after the output,
    /// which carries its details.
    pub(crate) failure: Option<Disagrees>,
    /// The comparison with the second program or the saved render.
    pub(crate) comparison: Option<Comparison>,
    /// The same of the descriptors, under `--describe`.
    pub(crate) likeness: Option<Likeness>,
}

impl<'a> Verification<'a> {
    /// Validates the three flags and what they name. `clamped` receives the
    /// clamps of the second program's writes, which every render runs under.
    pub(crate) fn prepare(
        args: &'a Args,
        probe: &Probe,
        schedule: &Schedule,
        axes: &[Axis],
        clamps: &mut Clamps,
    ) -> Result<Self, String> {
        let requested = verification_requested(args);
        let sweeping = !axes.is_empty();
        if sweeping {
            refuse(
                &[
                    ("--ref", args.reference.is_some()),
                    ("--check", !args.checks.is_empty()),
                ],
                |flag| {
                    format!(
                        "{} cannot be combined with {flag}, which looks at one render",
                        sweep_flag(args)
                    )
                },
            )?;
        }
        if requested && args.format == Format::Ir {
            return Err(
                "--format ir cannot be combined with --compare, --ref or --check".to_owned(),
            );
        }
        if args.compare.is_some() && args.reference.is_some() {
            return Err("--compare and --ref both name the reference: give one".to_owned());
        }
        if args.compare.is_none() && (!args.set_a.is_empty() || !args.set_b.is_empty()) {
            return Err("--set-a and --set-b address the two programs of --compare".to_owned());
        }
        for (flag, value) in [
            ("--tolerance", args.tolerance),
            ("--rel-tolerance", args.rel_tolerance),
        ] {
            if value.is_some_and(|v| !(v >= 0.0 && v.is_finite())) {
                return Err(format!("{flag} must be a non-negative number"));
            }
        }
        if args.tolerance_db.is_some_and(|db| !db.is_finite()) {
            return Err("--tolerance-db must be a number of decibels".to_owned());
        }
        if args.tolerance_db.is_some() && args.rel_tolerance.is_some() {
            return Err(
                "--rel-tolerance and --tolerance-db both give the relative tolerance: give one"
                    .to_owned(),
            );
        }
        if let Some(&beyond) = args
            .compare_outputs
            .iter()
            .find(|&&ch| ch >= probe.outputs())
        {
            return Err(format!(
                "--compare-outputs {beyond}: the program has {} output(s)",
                probe.outputs()
            ));
        }
        let checks = parse_checks(&args.checks, args.block)?;
        // the second program, with the values it alone is given
        let other_sets = assignments(args.sets.iter().chain(&args.set_b))?;
        let other = match &args.compare {
            Some(path) => Some((
                path.as_str(),
                other_program(args, path, probe, &other_sets, schedule, axes, clamps)?,
            )),
            None => None,
        };
        let reference = match &args.reference {
            Some(path) => {
                let (channels, _) = read_channels(std::path::Path::new(path))?;
                Some((
                    path.as_str(),
                    Samples {
                        start: args.skip,
                        channels,
                    },
                ))
            }
            None => None,
        };
        let explicit_tolerance =
            args.tolerance.is_some() || args.rel_tolerance.is_some() || args.tolerance_db.is_some();
        Ok(Self {
            requested,
            tolerance: Tolerance {
                abs: args.tolerance.unwrap_or(0.0),
                rel: args
                    .rel_tolerance
                    .or_else(|| args.tolerance_db.map(|db| 10f64.powf(db / 20.0)))
                    .unwrap_or(0.0),
            },
            explicit_tolerance,
            judges_samples: explicit_tolerance || args.describe_tolerance.is_none(),
            tolerance_db: args.tolerance_db,
            compared_outputs: (!args.compare_outputs.is_empty())
                .then_some(args.compare_outputs.as_slice()),
            checks,
            other,
            other_sets,
            reference,
            sweeping,
        })
    }

    /// Whether `max_db` and `rms_db` go with a comparison.
    fn in_db(&self) -> bool {
        self.tolerance_db.is_some() || self.sweeping
    }

    /// The line that names the reference and the tolerance.
    fn heading(&self, name: &str) -> String {
        if !self.judges_samples {
            return format!(
                "# compare: against {name} (a report: --describe-tolerance judges the descriptors)"
            );
        }
        match self.tolerance_db {
            Some(db) => format!(
                "# compare: against {name}, tolerance abs={} db={db}",
                self.tolerance.abs
            ),
            None => format!(
                "# compare: against {name}, tolerance abs={} rel={}",
                self.tolerance.abs, self.tolerance.rel
            ),
        }
    }

    /// Whether the points of a sweep are compared with a second program.
    pub(crate) fn compares(&self) -> bool {
        self.other.is_some()
    }

    /// `--compare-outputs`.
    pub(crate) fn outputs(&self) -> Option<&[usize]> {
        self.compared_outputs
    }

    /// What is said once, before the rows of a sweep that compares.
    pub(crate) fn sweep_heading(&self) -> Option<String> {
        self.other.as_ref().map(|(path, _)| self.heading(path))
    }

    /// The columns a comparison adds to a sweep's rows; none without one.
    pub(crate) fn header(&self, outputs: usize) -> Vec<String> {
        if self.other.is_none() {
            return Vec::new();
        }
        let all: Vec<usize> = (0..outputs).collect();
        self.compared_outputs
            .unwrap_or(&all)
            .iter()
            .flat_map(|ch| {
                ["max_abs", "max_db", "rms_db", "first_beyond"]
                    .map(|name| format!("{name}_out{ch}"))
            })
            .collect()
    }

    /// The fields of [`Verification::header`] for one point.
    pub(crate) fn row(verdict: &Verdict, fmt: &NumberFormat) -> Vec<String> {
        verdict
            .comparison
            .iter()
            .flat_map(|comparison| &comparison.channels)
            .flat_map(|(_, diff)| {
                [
                    fmt.computed(diff.max_abs),
                    fmt.computed(decibels(diff.max_rel)),
                    fmt.computed(decibels(diff.rms_rel)),
                    diff.first_beyond
                        .map_or_else(String::new, |d| d.frame.to_string()),
                ]
            })
            .collect()
    }

    /// What is said once, after the rows: the largest difference of all the
    /// points, as a peak and as an RMS, and where each is.
    pub(crate) fn summary(comparisons: &[Comparison], fmt: &NumberFormat) -> Option<String> {
        if comparisons.is_empty() {
            return None;
        }
        if comparisons.iter().all(Comparison::identical) {
            return Some("# compare: identical at every point".to_owned());
        }
        let worst = |of: fn(&ChannelDiff) -> f64| {
            let mut found = (f64::NEG_INFINITY, 0, 0);
            for (row, comparison) in comparisons.iter().enumerate() {
                for (ch, diff) in &comparison.channels {
                    if of(diff) > found.0 {
                        found = (of(diff), row + 1, *ch);
                    }
                }
            }
            let (relative, row, ch) = found;
            format!("{} at row {row}, out{ch}", fmt.computed(decibels(relative)))
        };
        Some(format!(
            "# compare: largest max_db={}; largest rms_db={}",
            worst(|diff| diff.max_rel),
            worst(|diff| diff.rms_rel)
        ))
    }

    /// Judges one render. `context` explains a frame, as for a failed render.
    pub(crate) fn judge(
        &self,
        subject: &Subject<'_>,
        render: &Samples,
        context: impl Fn(usize) -> String,
    ) -> Result<Verdict, String> {
        let mut verdict = Verdict::default();
        if !self.requested {
            return Ok(verdict);
        }
        let fmt = subject.fmt;
        let mut failure: Option<Disagrees> = None;
        // the descriptors beyond their tolerance: said when no sample is
        let mut unlike: Option<Disagrees> = None;
        let mut failed = |what: String, comparison: &Comparison| {
            if failure.is_none()
                && let Some((channel, d)) = comparison.first_beyond()
            {
                failure = Some(Disagrees {
                    what,
                    first: format!(
                        "frame {}, out{channel}: {} vs {}{}",
                        d.frame,
                        fmt.sample(d.value),
                        fmt.sample(d.reference),
                        context(d.frame)
                    ),
                });
            }
        };
        let reference = match (&self.other, &self.reference) {
            (Some((path, other)), _) => {
                let mut sets = self.other_sets.clone();
                sets.extend(
                    subject
                        .point
                        .assignments
                        .iter()
                        .map(|(p, v)| (p.as_str(), *v)),
                );
                let what = format!("`{path}`");
                Some((
                    *path,
                    render_for_comparison(other, subject.spec, &sets, &what)?,
                ))
            }
            (None, Some((path, samples))) => Some((*path, samples.clone())),
            (None, None) => None,
        };
        if let Some((name, reference)) = reference {
            let comparison = compare(render, &reference, self.tolerance, self.compared_outputs)
                .map_err(|error| format!("cannot compare with `{name}`: {error}"))?;
            verdict.lines.push(self.heading(name));
            let in_db = self.in_db();
            verdict.lines.extend(comparison_lines(
                "compare",
                &comparison,
                self.judges_samples,
                in_db,
                fmt,
            ));
            let mut json = comparison_json(&comparison, in_db);
            json["reference"] = serde_json::json!(name);
            if subject.measures.judges() {
                json["gate"] = serde_json::json!(self.judges_samples);
            }
            if self.judges_samples {
                failed(
                    format!("the render differs from `{name}` beyond the tolerance"),
                    &comparison,
                );
            }
            verdict.comparison = Some(comparison);
            let Subject { measures, .. } = subject;
            verdict.likeness = measures.against(
                subject.measured,
                &reference.channels,
                subject.row,
                self.compared_outputs,
            );
            if let Some(likeness) = &verdict.likeness {
                verdict.lines.extend(measures.likeness_lines(likeness, fmt));
                likeness.json_into(&mut json);
                if let Some(first) = likeness.first_beyond(fmt) {
                    unlike = Some(Disagrees {
                        what: format!("the descriptors differ from `{name}` beyond the tolerance"),
                        first,
                    });
                }
            }
            verdict.json.insert("compare".to_owned(), json);
        }
        let mut checks_json = Vec::new();
        for check in &self.checks {
            let tag = format!("check {}", check.name());
            let (samples, gate, limit) =
                self.render_again(*check, &tag, subject, &mut verdict.lines)?;
            let comparison = compare(render, &samples, limit, self.compared_outputs)
                .map_err(|error| format!("{tag}: {error}"))?;
            let in_db = self.in_db();
            verdict
                .lines
                .extend(comparison_lines(&tag, &comparison, gate, in_db, fmt));
            let mut json = comparison_json(&comparison, in_db);
            json["check"] = serde_json::json!(check.name());
            json["gate"] = serde_json::json!(gate);
            checks_json.push(json);
            if gate && !comparison.agrees() {
                failed(
                    format!("--{tag} failed: the render is not the same"),
                    &comparison,
                );
            }
        }
        if !checks_json.is_empty() {
            verdict
                .json
                .insert("checks".to_owned(), serde_json::Value::Array(checks_json));
        }
        verdict.failure = failure.or(unlike);
        Ok(verdict)
    }

    /// The second render a check compares the first with: its samples,
    /// whether a disagreement fails the command, and within what tolerance.
    fn render_again(
        &self,
        check: Check,
        tag: &str,
        subject: &Subject<'_>,
        lines: &mut Vec<String>,
    ) -> Result<(Samples, bool, Tolerance), String> {
        let Subject {
            args,
            factory,
            probe,
            spec,
            fixed,
            ..
        } = subject;
        Ok(match check {
            Check::Block(size) => {
                let fresh = Probe::instantiate(factory, args.sr)?;
                let at_size = RenderSpec {
                    block: size,
                    ..(*spec).clone()
                };
                let samples = render_for_comparison(&fresh, &at_size, fixed, tag)?;
                (samples, true, self.tolerance)
            }
            Check::Reset => (
                render_for_comparison(probe, spec, fixed, tag)?,
                true,
                self.tolerance,
            ),
            Check::Reinit(first_rate) => {
                // a first life at the first rate, under the same writes and
                // schedule, whatever it gives; then `init` at the render's
                // rate, and the writes again, as a host does
                let mut again = Probe::instantiate(factory, first_rate)?;
                for (path, value) in *fixed {
                    again.set(path, *value)?;
                }
                let _ = again.render(spec, |_, _| {});
                again.init(args.sr);
                lines.push(format!(
                    "# {tag}: {} frames at {first_rate} Hz, then init({}) on the same instance",
                    spec.frames, args.sr
                ));
                (
                    render_as_it_is(&again, spec, fixed, tag)?,
                    true,
                    self.tolerance,
                )
            }
            Check::Determinism => {
                let (key, samples) = determinism::render(args)?;
                let same_key = key == factory.sha_key();
                lines.push(format!(
                    "# {tag}: a second compilation gives {} program key",
                    if same_key { "the same" } else { "ANOTHER" }
                ));
                lines.push(format!("# {tag}: rendered in an independent process"));
                // two compilations of one source owe each other the very bits
                (samples, true, Tolerance::default())
            }
            Check::Width => {
                let (other_width, _) = compile_program(args, !args.compile.double)?;
                let fresh = Probe::instantiate(&Rc::new(other_width), args.sr)?;
                lines.push(format!(
                    "# {tag}: this render in {} precision against the {} one{}",
                    if args.compile.double {
                        "double"
                    } else {
                        "single"
                    },
                    if args.compile.double {
                        "single"
                    } else {
                        "double"
                    },
                    if self.explicit_tolerance {
                        ""
                    } else {
                        " (a report: no tolerance given)"
                    }
                ));
                (
                    render_for_comparison(&fresh, spec, fixed, tag)?,
                    self.explicit_tolerance,
                    self.tolerance,
                )
            }
        })
    }
}

/// The second program of `--compare`: compiled, of the same arity as the
/// first, and what is written to it checked as for the first.
fn other_program(
    args: &Args,
    path: &str,
    probe: &Probe,
    other_sets: &[(&str, f64)],
    schedule: &Schedule,
    axes: &[Axis],
    clamps: &mut Clamps,
) -> Result<Probe, String> {
    let other_factory = Factory::compile_with_args(
        path,
        &args.import_dirs,
        &compiler_args(args),
        args.compile.double,
        args.opt_level(),
    )
    .map_err(|error| format!("--compare: {error}"))?;
    let other = Probe::instantiate(&Rc::new(other_factory), args.sr)?;
    if other.outputs() != probe.outputs() {
        return Err(format!(
            "--compare: `{}` has {} output(s) and `{path}` {}",
            args.file,
            probe.outputs(),
            other.outputs()
        ));
    }
    for (query, value) in other_sets {
        check_value(
            other.controls(),
            query,
            *value,
            args.clamp,
            &mut clamps.fixed,
        )
        .map_err(|error| format!("--compare `{path}`: {error}"))?;
    }
    for (_, query, value) in schedule.param_writes() {
        check_value(
            other.controls(),
            query,
            value,
            args.clamp,
            &mut clamps.fixed,
        )
        .map_err(|error| format!("--compare `{path}`: {error}"))?;
    }
    clamps
        .check_other_axes(other.controls(), axes, args.clamp)
        .map_err(|error| format!("--compare `{path}`: {error}"))?;
    Ok(other)
}
