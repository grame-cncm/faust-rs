//! What a render is measured by, beyond its statistics: `--reduce` (one
//! number per output) and `--describe` (what it sounds like). Shared by the
//! scalar and the polyphonic renders, so that the two say the same of the
//! same samples.

use cranelift_ffi::probe::describe::{
    DescribeSettings, Descriptor, Followed, check, check_every, check_pitch, describe, follow,
    mid_cancels, parse_descriptors, stretches,
};
use cranelift_ffi::probe::number::NumberFormat;
use cranelift_ffi::probe::params::ControlMap;
use cranelift_ffi::probe::render::RenderStats;
use cranelift_ffi::probe::schedule::Schedule;
use cranelift_ffi::probe::spectrum::{dominant_frequency, sfdr_db, thd_db};
use cranelift_ffi::probe::sweep::{Point, Reduction, parse_reduction};

use crate::cli::{Args, DescribeOutputs};
use crate::report::json_number;

mod likeness;

use likeness::Judgement;
pub(crate) use likeness::Likeness;

/// `--reduce` and `--describe`, validated before any render.
pub(crate) struct Measures {
    pub(crate) reduction: Option<Reduction>,
    descriptors: Vec<Descriptor>,
    /// What is read of a render, in the order of a sweep's columns: the
    /// descriptors, each on every output under `--describe-outputs each`.
    readings: Vec<Reading>,
    /// The outputs `--describe-outputs each` reads by themselves; `None`
    /// for `mid`.
    each: Option<usize>,
    settings: DescribeSettings,
    f0: Option<f64>,
    sr: f64,
    /// The frames of the window, and the first of them.
    window: usize,
    skip: usize,
    /// `--describe-pitch`, once [`Measures::ask`] knows what it means.
    asked: Option<Asked>,
    /// `--describe-every`, seconds.
    every: Option<f64>,
    /// `--describe-tolerance` and `--describe-floor`.
    judgement: Judgement,
}

/// A descriptor, and the output it is read on alone; `None` for one that reads
/// the mid, or every output.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reading {
    descriptor: Descriptor,
    output: Option<usize>,
}

impl Reading {
    /// Its column in a sweep's rows.
    fn column(&self) -> String {
        match self.output {
            Some(ch) => format!("{}_out{ch}", self.descriptor),
            None => self.descriptor.to_string(),
        }
    }

    /// Whether it is read on one of `outputs` (`--compare-outputs`), or on more
    /// than one output.
    fn is_compared(&self, outputs: Option<&[usize]>) -> bool {
        match (self.output, outputs) {
            (Some(ch), Some(outputs)) => outputs.contains(&ch),
            _ => true,
        }
    }
}

/// What a note or an extreme is about.
impl std::fmt::Display for Reading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.descriptor)?;
        self.output.map_or(Ok(()), |ch| write!(f, " of out{ch}"))
    }
}

/// The pitch a run asks, Hz.
struct Asked {
    /// Before the first frame, at each point of a sweep (one of a render).
    initial: Vec<f64>,
    /// The writes of `--at`, by frame.
    writes: Vec<(usize, f64)>,
}

impl Asked {
    /// Every pitch asked in a window, over all the points, with the frames of
    /// the window it is asked for.
    fn spans(&self, skip: usize, window: usize) -> Vec<(std::ops::Range<usize>, f64)> {
        let ends = self.writes.iter().map(|(at, _)| *at).chain([usize::MAX]);
        self.initial
            .iter()
            .flat_map(|hz| {
                [(0, *hz)]
                    .into_iter()
                    .chain(self.writes.iter().copied())
                    .zip(ends.clone())
            })
            .map(|((from, hz), to)| {
                let within = |frame: usize| frame.saturating_sub(skip).min(window);
                (within(from)..within(to), hz)
            })
            .filter(|(frames, _)| !frames.is_empty())
            .collect()
    }

    /// The pitch asked at each frame of a window, in the render `point`.
    fn track(&self, point: usize, skip: usize, window: usize) -> Vec<f64> {
        let mut writes = self.writes.iter().peekable();
        let mut hz = self.initial[point];
        (skip..skip + window)
            .map(|frame| {
                while let Some((_, value)) = writes.next_if(|(at, _)| *at <= frame) {
                    hz = *value;
                }
                hz
            })
            .collect()
    }
}

/// What a control of a scalar program goes through in a run.
pub(crate) struct Writes<'a> {
    pub(crate) controls: &'a ControlMap,
    pub(crate) fixed: &'a [(&'a str, f64)],
    pub(crate) points: &'a [Point],
    pub(crate) schedule: &'a Schedule,
}

/// One render, measured.
pub(crate) struct Measured {
    /// The reduction of each output, under `--reduce`.
    reduced: Option<Vec<f64>>,
    /// The values of the readings, in their order.
    described: Vec<f64>,
    /// Those that `--describe-every` follows, with the output of each.
    followed: Vec<(Option<usize>, Followed)>,
    /// Whether the outputs cancel in the mid that a descriptor reads.
    cancels: bool,
}

impl Measures {
    /// Parses `--reduce` and `--describe`, and checks the descriptors against
    /// a program of `outputs` outputs rendering a window of `window` frames.
    pub(crate) fn prepare(
        args: &Args,
        outputs: usize,
        window: usize,
        sample_rate: i32,
    ) -> Result<Self, String> {
        let reduction = args.reduce.as_deref().map(parse_reduction).transpose()?;
        let settings = DescribeSettings {
            hop_seconds: args.describe_hop,
            fft: args.describe_fft,
            weights: (!args.lufs_weights.is_empty()).then(|| args.lufs_weights.clone()),
            spl: args.describe_spl,
        };
        let sr = f64::from(sample_rate);
        let descriptors = match args.describe.as_deref() {
            Some(list) => {
                let descriptors = parse_descriptors(list)?;
                check(&descriptors, &settings, outputs, window, sr)?;
                check_asked(&descriptors, args.describe_pitch.is_some())?;
                if let Some(every) = args.describe_every {
                    check_every(&descriptors, every, window, sr)?;
                }
                descriptors
            }
            None => Vec::new(),
        };
        let each = (args.describe_outputs == DescribeOutputs::Each).then_some(outputs);
        let readings: Vec<Reading> = descriptors
            .iter()
            .flat_map(|&descriptor| {
                let outputs: Vec<Option<usize>> = match each {
                    Some(outputs) if descriptor.reads_the_mid() => (0..outputs).map(Some).collect(),
                    _ => vec![None],
                };
                outputs
                    .into_iter()
                    .map(move |output| Reading { descriptor, output })
            })
            .collect();
        Ok(Self {
            reduction,
            judgement: Judgement::prepare(args, &readings)?,
            descriptors,
            readings,
            each,
            settings,
            f0: args.f0,
            sr,
            window,
            skip: args.skip,
            asked: None,
            every: args.describe_every,
        })
    }

    /// Reads `--describe-pitch`: a frequency, or a control of a scalar
    /// program, which `writes` gives (a polyphonic one has a value per voice).
    /// Called once the writes are known to be valid, before any render.
    pub(crate) fn ask(
        &mut self,
        pitch: Option<&str>,
        writes: Option<&Writes<'_>>,
    ) -> Result<(), String> {
        let Some(pitch) = pitch else {
            return Ok(());
        };
        let asked = match (pitch.parse::<f64>(), writes) {
            (Ok(hz), _) => Asked {
                initial: vec![hz; writes.map_or(1, |w| w.points.len())],
                writes: Vec::new(),
            },
            (Err(_), Some(writes)) => asked_by_control(pitch, writes)?,
            (Err(_), None) => {
                return Err(format!(
                    "--describe-pitch `{pitch}` is not a frequency in Hz: with --nvoices, every \
                     voice has its own controls"
                ));
            }
        };
        let spans = asked.spans(self.skip, self.window);
        check_pitch(&self.descriptors, &spans, self.window, self.sr)?;
        self.asked = Some(asked);
        Ok(())
    }

    /// Whether a render must keep its window's samples.
    pub(crate) fn needs_samples(&self) -> bool {
        !self.descriptors.is_empty()
            || matches!(
                self.reduction,
                Some(Reduction::F0 | Reduction::Sfdr | Reduction::Thd)
            )
    }

    /// The columns of a sweep's row after the swept controls: per output the
    /// reduction, or without one (and without descriptors) the three
    /// statistics; then one column per reading.
    pub(crate) fn header(&self, outputs: usize) -> Vec<String> {
        let mut header = Vec::new();
        for ch in 0..outputs {
            match self.reduction {
                Some(r) => header.push(format!("{r}_out{ch}")),
                None if self.descriptors.is_empty() => {
                    header.push(format!("peak_out{ch}"));
                    header.push(format!("rms_out{ch}"));
                    header.push(format!("dc_out{ch}"));
                }
                None => {}
            }
        }
        header.extend(self.readings.iter().map(Reading::column));
        if self.every.is_some() {
            for reading in self.followed_readings() {
                let column = reading.column();
                header.extend(EXTREMES.map(|of| format!("{column}_{of}")));
                header.push(format!("{column}_missing"));
            }
        }
        header
    }

    /// The readings that `--describe-every` follows.
    fn followed_readings(&self) -> impl Iterator<Item = &Reading> {
        self.readings.iter().filter(|r| r.descriptor.is_followed())
    }

    /// What is read together, in the order it is printed: each output under
    /// `--describe-outputs each`, then the mid or every output.
    fn groups(&self) -> impl Iterator<Item = Option<usize>> {
        (0..self.each.unwrap_or(0)).map(Some).chain([None])
    }

    /// Measures one render, that of the point `point` of a sweep: `collected`
    /// holds its window's samples when [`Measures::needs_samples`].
    pub(crate) fn measure(
        &self,
        stats: &RenderStats,
        collected: &[Vec<f64>],
        point: usize,
    ) -> Measured {
        let reduced = self.reduction.map(|r| {
            (0..stats.channels.len())
                .map(|ch| reduce_channel(r, stats, ch, collected, self.sr, self.f0))
                .collect()
        });
        if self.descriptors.is_empty() {
            return Measured {
                reduced,
                described: Vec::new(),
                followed: Vec::new(),
                cancels: false,
            };
        }
        let (described, followed) = self.read(collected, point);
        Measured {
            reduced,
            described,
            followed,
            cancels: self.each.is_none()
                && self.descriptors.iter().any(|d| d.reads_the_mid())
                && mid_cancels(collected),
        }
    }

    /// The values of the readings on the window `collected`, at the point `point`
    /// of a sweep, and those that `--describe-every` follows, in the order of
    /// the columns.
    fn read(
        &self,
        collected: &[Vec<f64>],
        point: usize,
    ) -> (Vec<f64>, Vec<(Option<usize>, Followed)>) {
        let (sr, settings) = (self.sr, &self.settings);
        let asked = self
            .asked
            .as_ref()
            .map(|asked| asked.track(point, self.skip, self.window))
            .unwrap_or_default();
        let mut described = vec![f64::NAN; self.readings.len()];
        let mut followed = Vec::new();
        for output in self.groups() {
            let read = |reading: &Reading| reading.output == output;
            let list: Vec<Descriptor> = self
                .readings
                .iter()
                .filter(|r| read(r))
                .map(|r| r.descriptor)
                .collect();
            if list.is_empty() {
                continue;
            }
            let channels = output.map_or(collected, |ch| std::slice::from_ref(&collected[ch]));
            let places = (0..self.readings.len()).filter(|i| read(&self.readings[*i]));
            for (place, value) in places.zip(describe(channels, sr, &list, settings, &asked)) {
                described[place] = value;
            }
            if let Some(every) = self.every {
                let all = follow(channels, sr, &list, settings, &asked, every);
                followed.extend(all.into_iter().map(|f| (output, f)));
            }
        }
        followed.sort_by_key(|(output, f)| {
            self.readings
                .iter()
                .position(|r| r.output == *output && r.descriptor == f.descriptor)
        });
        (described, followed)
    }

    /// The columns of a sweep's row after the swept controls, as
    /// [`Measures::header`] names them.
    pub(crate) fn row(
        &self,
        measured: &Measured,
        stats: &RenderStats,
        fmt: &NumberFormat,
    ) -> Vec<String> {
        let mut row = Vec::new();
        match (&measured.reduced, self.reduction) {
            (Some(values), Some(r)) => {
                // a peak is a sample's magnitude; the others are computed
                row.extend(values.iter().map(|value| {
                    if r == Reduction::Peak {
                        fmt.sample(*value)
                    } else {
                        fmt.computed(*value)
                    }
                }));
            }
            _ if self.descriptors.is_empty() => {
                for channel in &stats.channels {
                    row.push(fmt.sample(channel.peak));
                    row.push(fmt.computed(channel.rms));
                    row.push(fmt.computed(channel.dc));
                }
            }
            _ => {}
        }
        row.extend(measured.described.iter().map(|v| fmt.computed(*v)));
        for (_, followed) in &measured.followed {
            row.extend(self.extremes(followed).map(|v| fmt.computed(v)));
            row.push(followed.missing().to_string());
        }
        row
    }

    /// What a render's JSON entry says of the reduction (`"rms": [...]`), or
    /// `None` without one; the caller then gives the full statistics.
    pub(crate) fn reduced_json(&self, measured: &Measured) -> Option<(String, serde_json::Value)> {
        let (r, values) = self.reduction.zip(measured.reduced.as_ref())?;
        let values = values.iter().map(|v| json_number(*v)).collect();
        Some((r.to_string(), serde_json::Value::Array(values)))
    }

    /// What [`EXTREMES`] names, for a followed descriptor: its smallest and its
    /// largest value, each with the start of its stretch; `NaN` without one.
    fn extremes(&self, followed: &Followed) -> [f64; 4] {
        followed
            .extremes()
            .map_or([f64::NAN; 4], |[(k_min, min), (k_max, max)]| {
                [min, self.start_of(k_min), max, self.start_of(k_max)]
            })
    }

    /// Where the stretch `k` of `--describe-every` starts, in seconds, without
    /// the last digits of a product (0.15, not 0.15000000000000002).
    fn start_of(&self, k: usize) -> f64 {
        let seconds = k as f64 * self.every.unwrap_or(0.0);
        (seconds * 1e9).round() / 1e9
    }

    /// Adds to a render's JSON entry what `--describe` and `--describe-every`
    /// measured; nothing without them. `--describe-outputs each` puts what is
    /// read of each output in an array of its own.
    pub(crate) fn describe_into(
        &self,
        entry: &mut serde_json::Map<String, serde_json::Value>,
        measured: &Measured,
    ) {
        if self.descriptors.is_empty() {
            return;
        }
        entry.insert("describe".to_owned(), self.described_json(measured, None));
        if let Some(outputs) = self.each {
            let outputs = (0..outputs).map(|ch| self.described_json(measured, Some(ch)));
            entry.insert("describe_outputs".to_owned(), outputs.collect());
        }
        if let Some(followed) = self.followed_json(measured) {
            entry.insert("describe_every".to_owned(), followed);
        }
    }

    /// The `describe_every` object of a render's JSON entry: the start of
    /// each stretch, then per descriptor its values and its extremes.
    fn followed_json(&self, measured: &Measured) -> Option<serde_json::Value> {
        let every = self.every?;
        let starts: Vec<serde_json::Value> = (0..stretches(self.window, every, self.sr))
            .map(|k| json_number(self.start_of(k)))
            .collect();
        let mut document = serde_json::Map::new();
        document.insert("seconds".to_owned(), json_number(every));
        document.insert("at".to_owned(), starts.into());
        document.insert(
            "descriptors".to_owned(),
            self.followed_of(measured, None).into(),
        );
        if let Some(outputs) = self.each {
            let outputs = (0..outputs).map(|ch| self.followed_of(measured, Some(ch)));
            document.insert("outputs".to_owned(), outputs.collect());
        }
        Some(document.into())
    }

    /// The followed descriptors read on `output`, in JSON.
    fn followed_of(
        &self,
        measured: &Measured,
        output: Option<usize>,
    ) -> serde_json::Map<String, serde_json::Value> {
        let mut descriptors = serde_json::Map::new();
        for (_, followed) in measured.followed.iter().filter(|(of, _)| *of == output) {
            let mut object = serde_json::Map::new();
            let values = followed
                .values
                .iter()
                .map(|v| v.map_or(serde_json::Value::Null, json_number))
                .collect();
            object.insert("values".to_owned(), serde_json::Value::Array(values));
            for (name, value) in EXTREMES.iter().zip(self.extremes(followed)) {
                object.insert((*name).to_owned(), json_number(value));
            }
            object.insert("missing".to_owned(), followed.missing().into());
            descriptors.insert(followed.descriptor.to_string(), object.into());
        }
        descriptors
    }

    /// The descriptors read on `output` and their values, a non-finite one
    /// being `null`.
    fn described_json(&self, measured: &Measured, output: Option<usize>) -> serde_json::Value {
        self.read_on(measured, output)
            .map(|(reading, value)| (reading.descriptor.to_string(), json_number(value)))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    /// The readings of `output`, with their values.
    fn read_on<'a>(
        &'a self,
        measured: &'a Measured,
        output: Option<usize>,
    ) -> impl Iterator<Item = (&'a Reading, f64)> {
        self.readings
            .iter()
            .zip(measured.described.iter().copied())
            .filter(move |(reading, _)| reading.output == output)
    }

    /// The `# describe NAME=VALUE ...` line of a single render, one per output
    /// before it under `--describe-outputs each`, and the notes that say why a
    /// value is `NaN`, or why those of the mid say little.
    pub(crate) fn lines(&self, measured: &Measured, fmt: &NumberFormat) -> Vec<String> {
        if self.descriptors.is_empty() {
            return Vec::new();
        }
        let mut lines = Vec::new();
        for output in self.groups() {
            let pairs: Vec<String> = self
                .read_on(measured, output)
                .map(|(reading, value)| format!("{}={}", reading.descriptor, fmt.computed(value)))
                .collect();
            if !pairs.is_empty() {
                lines.push(format!(
                    "# describe {}{}",
                    of_output(output),
                    pairs.join(" ")
                ));
            }
        }
        for (reading, value) in self.readings.iter().zip(&measured.described) {
            if let Some((what, why)) = why_no_value(reading.descriptor, *value) {
                lines.push(format!("# note: {reading} is {what}: {why}"));
            }
        }
        if measured.cancels {
            lines.push(format!("# note: {CANCELS}{CANCELS_WHY}"));
        }
        if let Some(every) = self.every {
            lines.extend(self.every_lines(every, &measured.followed, fmt));
        }
        lines
    }

    /// The `# every` lines: the values of each stretch, then the extremes of
    /// each descriptor and where they are, and on how many stretches it has
    /// no value.
    fn every_lines(
        &self,
        every: f64,
        followed: &[(Option<usize>, Followed)],
        fmt: &NumberFormat,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        for k in 0..stretches(self.window, every, self.sr) {
            for output in self.groups() {
                let pairs: Vec<String> = followed
                    .iter()
                    .filter(|(of, _)| *of == output)
                    .filter_map(|(_, f)| Some((f, f.values[k]?)))
                    .map(|(f, value)| format!("{}={}", f.descriptor, fmt.computed(value)))
                    .collect();
                if !pairs.is_empty() {
                    let (from, to) = (self.start_of(k), self.start_of(k + 1));
                    let of = of_output(output);
                    lines.push(format!("# every {k} {from}..{to} {of}{}", pairs.join(" ")));
                }
            }
        }
        for (output, f) in followed {
            let name = Reading {
                descriptor: f.descriptor,
                output: *output,
            };
            if f.extremes().is_some() {
                let [min, min_at, max, max_at] = self.extremes(f);
                lines.push(format!(
                    "# every {name}: min={} at {min_at}, max={} at {max_at}",
                    fmt.computed(min),
                    fmt.computed(max),
                ));
            }
            let missing = f.missing();
            if missing > 0
                && let Some((what, why)) = why_no_value(f.descriptor, f64::NAN)
            {
                lines.push(format!(
                    "# note: {name} is {what} on {missing} of {} stretch(es): {why}",
                    f.values.iter().flatten().count(),
                ));
            }
        }
        lines
    }

    /// After a sweep's rows: for each reading that was `NaN` somewhere, at how
    /// many of the points and why; and at how many the outputs cancel.
    pub(crate) fn sweep_notes(&self, all: &[Measured]) -> Vec<String> {
        let mut notes = Vec::new();
        for (index, reading) in self.readings.iter().enumerate() {
            let missing: Vec<_> = all
                .iter()
                .filter_map(|m| why_no_value(reading.descriptor, m.described[index]))
                .collect();
            if let Some((what, why)) = missing.first() {
                notes.push(format!(
                    "# note: {reading} is {what} at {} of {} point(s): {why}",
                    missing.len(),
                    all.len(),
                ));
            }
        }
        let cancelled = all.iter().filter(|m| m.cancels).count();
        if cancelled > 0 {
            notes.push(format!(
                "# note: {CANCELS} at {cancelled} of {} point(s){CANCELS_WHY}",
                all.len(),
            ));
        }
        notes
    }
}

/// What is said of a mid in which the outputs cancel, and why it matters.
const CANCELS: &str = "the mid of the outputs is more than 60 dB below them";
const CANCELS_WHY: &str = ": they cancel (see --describe-outputs each)";

/// What comes before the values read on `output` in a line.
fn of_output(output: Option<usize>) -> String {
    output.map_or_else(String::new, |ch| format!("out{ch}: "))
}

/// What a sweep's row says of a followed descriptor, after its name, before
/// the number of stretches without a value (`missing`).
const EXTREMES: [&str; 4] = ["min", "min_at", "max", "max_at"];

/// `--describe-pitch` with the descriptors that read it, and not without.
fn check_asked(descriptors: &[Descriptor], asked: bool) -> Result<(), String> {
    match (descriptors.iter().find(|d| d.needs_pitch()), asked) {
        (Some(descriptor), false) => Err(format!(
            "`{descriptor}` compares the render with the pitch asked: give it with \
             --describe-pitch, in Hz or as the control that asks for it"
        )),
        (None, true) => Err(
            "--describe-pitch is the pitch `pitch`, `clarity`, `noise`, `noise-band`, `vibrato` \
             and `vibrato-rate` compare the render with; none is asked"
                .to_owned(),
        ),
        _ => Ok(()),
    }
}

/// The pitch asked by the control `pitch` names, with its unit before it or
/// told by its name: `key`, `note` and `midi` are MIDI keys.
fn asked_by_control(pitch: &str, writes: &Writes<'_>) -> Result<Asked, String> {
    let (midi, query) = match pitch.split_once(':') {
        Some(("midi", query)) => (Some(true), query),
        Some(("hz", query)) => (Some(false), query),
        _ => (None, pitch),
    };
    let controls = writes.controls;
    let control = controls
        .writable(query)
        .map_err(|error| format!("--describe-pitch: {error}"))?;
    let label = control.path.rsplit('/').next().unwrap_or_default();
    let midi = midi.unwrap_or_else(|| {
        ["key", "note", "midi"]
            .iter()
            .any(|name| label.eq_ignore_ascii_case(name))
    });
    let hz = |value: f64| {
        if midi {
            440.0 * ((value - 69.0) / 12.0).exp2()
        } else {
            value
        }
    };
    // the values the control takes, clamped as the render clamps them
    let written = |query: &str, value: f64| {
        controls
            .check_write(query, value)
            .ok()
            .filter(|write| write.control.path == control.path)
            .map(|write| hz(write.applied))
    };
    let last = |assignments: &mut dyn DoubleEndedIterator<Item = (&str, f64)>| {
        assignments
            .rev()
            .find_map(|(query, value)| written(query, value))
    };
    let before = last(&mut writes.fixed.iter().copied()).unwrap_or_else(|| hz(control.init));
    Ok(Asked {
        initial: writes
            .points
            .iter()
            .map(|point| {
                last(&mut point.assignments.iter().map(|(q, v)| (q.as_str(), *v))).unwrap_or(before)
            })
            .collect(),
        writes: writes
            .schedule
            .param_writes()
            .into_iter()
            .filter_map(|(frame, query, value)| Some((frame, written(query, value)?)))
            .collect(),
    })
}

/// Why a descriptor has no value: `NaN`, or the `-inf` of an integrated
/// loudness that no block reaches (a gate, not a level); `None` when it has
/// one.
fn why_no_value(descriptor: Descriptor, value: f64) -> Option<(&'static str, &'static str)> {
    if descriptor == Descriptor::Lufs && value == f64::NEG_INFINITY {
        return Some((
            "-inf",
            "every 400 ms block is below the absolute gate (-70 LUFS)",
        ));
    }
    if !value.is_nan() {
        return None;
    }
    let why = match descriptor {
        Descriptor::Decay(_) => "not reached before the window ends (or the window is silent)",
        Descriptor::Centroid(_) => "its stretch holds no energy above the second bin",
        Descriptor::Width(_) => "both outputs are silent over its stretch",
        Descriptor::Roughness(_) => {
            "nothing in its stretch is above the threshold of hearing (see --describe-spl)"
        }
        Descriptor::Sharpness(_) => "its stretch has no loudness (see --describe-spl)",
        Descriptor::Pitch(_) => "no clear pitch within 120 cents of the one asked",
        Descriptor::Clarity(_) => "its stretch is silent, or asks no steady pitch",
        Descriptor::T60(..) => {
            "it does not fall by 50 dB, or still rings when its stretch ends (or is silent)"
        }
        Descriptor::ClickAt(_) => "no jump is 6 dB above those around it: there is no click",
        Descriptor::Noise(_) | Descriptor::NoiseBand(..) => {
            "its stretch is silent, or asks no steady pitch"
        }
        Descriptor::Vibrato(_) => {
            "fewer than half of its windows have a clear pitch within 120 cents of the one \
             asked, or nothing moves from 0.5 to 20 Hz"
        }
        Descriptor::VibratoRate(_) => "there is no vibrato of 1 cent or more to time",
        Descriptor::Tremolo(_) => "its stretch is silent, or nothing moves from 0.5 to 20 Hz",
        Descriptor::TremoloRate(_) => "there is no tremolo of 0.1 dB or more to time",
        Descriptor::Lra => "no 3 s block is above its gates (-70 LUFS, then -20 LU)",
        Descriptor::Loudness
        | Descriptor::Attack
        | Descriptor::Sustain(_)
        | Descriptor::Band(..)
        | Descriptor::Click(_)
        | Descriptor::Lufs
        | Descriptor::LufsMomentary
        | Descriptor::LufsShort
        | Descriptor::SamplePeak
        | Descriptor::TruePeak => "the window is silent",
    };
    Some(("NaN", why))
}

/// One channel of a rendered window, reduced to a single number.
///
/// Shared by the JSON and CSV paths so the two cannot report different
/// numbers for the same render.
fn reduce_channel(
    r: Reduction,
    stats: &RenderStats,
    ch: usize,
    collected: &[Vec<f64>],
    sr: f64,
    f0: Option<f64>,
) -> f64 {
    match r {
        Reduction::Rms => stats.channels[ch].rms,
        Reduction::Peak => stats.channels[ch].peak,
        Reduction::Energy => stats.channels[ch].rms.powi(2) * stats.window_len as f64,
        Reduction::Dc => stats.channels[ch].dc,
        Reduction::F0 => dominant_frequency(&collected[ch], sr),
        Reduction::Sfdr => sfdr_db(&collected[ch], sr, f0.unwrap_or(0.0)),
        Reduction::Thd => thd_db(&collected[ch], sr, f0.unwrap_or(0.0)),
    }
}
