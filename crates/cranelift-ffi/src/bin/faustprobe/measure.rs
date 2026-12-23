//! What a render is measured by, beyond its statistics: `--reduce` (one
//! number per output) and `--describe` (what it sounds like). Shared by the
//! scalar and the polyphonic renders, so that the two say the same of the
//! same samples.

use cranelift_ffi::probe::describe::{
    DescribeSettings, Descriptor, Followed, check, check_every, check_pitch, describe, follow,
    parse_descriptors, stretches,
};
use cranelift_ffi::probe::number::NumberFormat;
use cranelift_ffi::probe::params::ControlMap;
use cranelift_ffi::probe::render::RenderStats;
use cranelift_ffi::probe::schedule::Schedule;
use cranelift_ffi::probe::spectrum::{dominant_frequency, sfdr_db, thd_db};
use cranelift_ffi::probe::sweep::{Point, Reduction, parse_reduction};

use crate::cli::Args;
use crate::report::json_number;

/// `--reduce` and `--describe`, validated before any render.
pub(crate) struct Measures {
    pub(crate) reduction: Option<Reduction>,
    descriptors: Vec<Descriptor>,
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
    /// The descriptors' values, in their order.
    described: Vec<f64>,
    /// Those that `--describe-every` follows.
    followed: Vec<Followed>,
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
        Ok(Self {
            reduction,
            descriptors,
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
    /// statistics; then one column per descriptor.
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
        header.extend(self.descriptors.iter().map(ToString::to_string));
        if self.every.is_some() {
            for descriptor in self.descriptors.iter().filter(|d| d.is_followed()) {
                header.extend(EXTREMES.map(|of| format!("{descriptor}_{of}")));
                header.push(format!("{descriptor}_missing"));
            }
        }
        header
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
            };
        }
        let (sr, list, settings) = (self.sr, &self.descriptors, &self.settings);
        let asked = self
            .asked
            .as_ref()
            .map(|asked| asked.track(point, self.skip, self.window))
            .unwrap_or_default();
        Measured {
            reduced,
            described: describe(collected, sr, list, settings, &asked),
            followed: self.every.map_or_else(Vec::new, |every| {
                follow(collected, sr, list, settings, &asked, every)
            }),
        }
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
        for followed in &measured.followed {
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
    /// measured; nothing without them.
    pub(crate) fn describe_into(
        &self,
        entry: &mut serde_json::Map<String, serde_json::Value>,
        measured: &Measured,
    ) {
        if let Some(described) = self.described_json(measured) {
            entry.insert("describe".to_owned(), described);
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
        let mut descriptors = serde_json::Map::new();
        for followed in &measured.followed {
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
        Some(serde_json::json!({
            "seconds": json_number(every),
            "at": starts,
            "descriptors": descriptors,
        }))
    }

    /// The `describe` object of a render's JSON entry, a non-finite value
    /// being `null`; `None` without `--describe`.
    fn described_json(&self, measured: &Measured) -> Option<serde_json::Value> {
        if self.descriptors.is_empty() {
            return None;
        }
        let mut object = serde_json::Map::new();
        for (descriptor, value) in self.descriptors.iter().zip(&measured.described) {
            object.insert(descriptor.to_string(), json_number(*value));
        }
        Some(serde_json::Value::Object(object))
    }

    /// The `# describe NAME=VALUE ...` line of a single render, and the notes
    /// that say why a value is `NaN`.
    pub(crate) fn lines(&self, measured: &Measured, fmt: &NumberFormat) -> Vec<String> {
        if self.descriptors.is_empty() {
            return Vec::new();
        }
        let pairs: Vec<String> = self
            .descriptors
            .iter()
            .zip(&measured.described)
            .map(|(descriptor, value)| format!("{descriptor}={}", fmt.computed(*value)))
            .collect();
        let mut lines = vec![format!("# describe {}", pairs.join(" "))];
        for (descriptor, value) in self.descriptors.iter().zip(&measured.described) {
            if let Some((what, why)) = why_no_value(*descriptor, *value) {
                lines.push(format!("# note: {descriptor} is {what}: {why}"));
            }
        }
        if let Some(every) = self.every {
            lines.extend(self.every_lines(every, &measured.followed, fmt));
        }
        lines
    }

    /// The `# every` lines: the values of each stretch, then the extremes of
    /// each descriptor and where they are, and on how many stretches it has
    /// no value.
    fn every_lines(&self, every: f64, followed: &[Followed], fmt: &NumberFormat) -> Vec<String> {
        let mut lines = Vec::new();
        for k in 0..stretches(self.window, every, self.sr) {
            let pairs: Vec<String> = followed
                .iter()
                .filter_map(|f| Some((f, f.values[k]?)))
                .map(|(f, value)| format!("{}={}", f.descriptor, fmt.computed(value)))
                .collect();
            if !pairs.is_empty() {
                let (from, to) = (self.start_of(k), self.start_of(k + 1));
                lines.push(format!("# every {k} {from}..{to} {}", pairs.join(" ")));
            }
        }
        for f in followed {
            let name = f.descriptor;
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
                && let Some((what, why)) = why_no_value(name, f64::NAN)
            {
                lines.push(format!(
                    "# note: {name} is {what} on {missing} of {} stretch(es): {why}",
                    f.values.iter().flatten().count(),
                ));
            }
        }
        lines
    }

    /// After a sweep's rows: for each descriptor that was `NaN` somewhere, at
    /// how many of the points and why.
    pub(crate) fn sweep_notes(&self, all: &[Measured]) -> Vec<String> {
        let mut notes = Vec::new();
        for (index, descriptor) in self.descriptors.iter().enumerate() {
            let missing: Vec<_> = all
                .iter()
                .filter_map(|m| why_no_value(*descriptor, m.described[index]))
                .collect();
            if let Some((what, why)) = missing.first() {
                notes.push(format!(
                    "# note: {descriptor} is {what} at {} of {} point(s): {why}",
                    missing.len(),
                    all.len(),
                ));
            }
        }
        notes
    }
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
