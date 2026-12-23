//! `--describe`: what a render sounds like, as a few numbers.
//!
//! The descriptors of a sound-space atlas (`faust-elements`'
//! `scripts/gen_atlas.mjs`) and of a port checked against its original, where
//! two implementations cannot be compared sample by sample but their
//! envelopes and their brightness can. FFI-free, so unit-testable.
//!
//! # Definitions
//! Every descriptor reads the **window** of the render (the frames after
//! `--skip`), and every time is counted in seconds from its first frame: a
//! note meant to be measured starts there.
//!
//! - The **mid** signal is the mean of the outputs, `m = (x0 + ... + xN-1) / N`.
//! - Its **envelope** is the mean of `m²` over consecutive frames of `hop`
//!   seconds (rounded to whole samples), from the window's start; a last
//!   partial frame is left out. The loudest frame is the first largest one.
//! - `loudness`: the loudest frame, `10 log10(e_peak)` dBFS (`-inf` for a
//!   silent window). A full-scale sine on every output reads -3.01 dB.
//! - `attack`: the start of the first frame whose energy reaches `0.81
//!   e_peak` (90 % in amplitude). Resolution: one hop; 0 means "within the
//!   first hop".
//! - `decay:X` (`decay` is `decay:30`): from the loudest frame to the first
//!   later frame at or below `e_peak · 10^(-X/10)`, in whole hops. `NaN` when
//!   the window ends first: not reached, which is not the window's length.
//! - `sustain:A..B`: the mean energy of the frames lying wholly within
//!   `[A, B)`, in dB against the loudest frame.
//! - `centroid[:A..B]`: the spectral centroid of the mid in Hz, over `[A, B)`
//!   (default the whole window): power spectra of `fft` samples, periodic
//!   Hann window, hop `fft/2`, summed; bins 2 to `fft/2 - 1` (DC and the bin
//!   beside it out, Nyquist out). `NaN` when that band holds no energy.
//! - `width[:A..B]`: side against mid energy of a program with two outputs,
//!   `10 log10(Σ(x0-x1)²) - 10 log10(Σ(x0+x1)²)` over `[A, B)` (default the
//!   whole window). `-inf` for two identical outputs.
//! - `roughness[:A..B]`: the roughness of the mid in asper, over `[A, B)`
//!   (default the whole window): the published definition of P. Daniel and
//!   R. Weber (Acustica 83, 1997), given in [`super::roughness`]. `NaN` when
//!   nothing is audible.
//! - `sharpness[:A..B]`: its sharpness in acum, over the same: DIN 45692 on
//!   the loudness of ISO 532-1, defined in [`super::sharpness`]. `NaN` when it
//!   has no loudness.
//!
//! These two depend on the level the sound is heard at: `--describe-spl` is
//! the sound pressure level of an RMS of 1 (0 dBFS as `loudness` counts it).
//!
//! The others are `describe()` of `gen_atlas.mjs`, with the same hop, window and
//! bands, except where a number would have hidden a fact there: a decay not
//! reached is `NaN` (not the render's end), and no level is floored.
//!
//! # Loudness (ITU-R BS.1770, EBU R 128)
//! `loudness` above is not BS.1770 loudness: it is unweighted and reads the
//! mid. The following are, and are defined in [`super::bs1770`]. They read
//! every output, K-weighted from zero state at the window's first frame, and
//! sum them with the weights of `--lufs-weights` (default 1 for each of 1 to
//! 3 outputs: mono, stereo, L/R/C; a program of more outputs must give them).
//!
//! - `lufs`: integrated loudness, LUFS: 400 ms blocks every 100 ms, absolute
//!   gate -70 LUFS, relative gate -10 LU; `-inf` when no block passes.
//! - `lufs-momentary`: the largest 400 ms loudness at any sample offset,
//!   ungated, LUFS.
//! - `lufs-short`: the same over 3 s.
//! - `lra`: loudness range of EBU Tech 3342, LU; `NaN` when no 3 s block
//!   passes its gates.
//! - `sample-peak`: the largest sample magnitude of every output, dBFS.
//! - `true-peak`: the same, oversampled 4x below 96 kHz (2x below 192 kHz),
//!   dBTP.

use std::fmt;

use super::bs1770;
use super::psychoacoustics::{DEFAULT_SPL, FRAME_SECONDS, frame_samples};
use super::roughness::roughness;
use super::sharpness::sharpness;
use super::spectrum::fft;

/// Envelope hop, transform length and loudness weights: the parameters the
/// descriptors share.
#[derive(Debug, Clone, PartialEq)]
pub struct DescribeSettings {
    /// Envelope frame, seconds (`--describe-hop`).
    pub hop_seconds: f64,
    /// Transform length of `centroid`, a power of two (`--describe-fft`).
    pub fft: usize,
    /// The BS.1770 weight of each output (`--lufs-weights`); `None` is 1 for
    /// each of 1 to 3 outputs.
    pub weights: Option<Vec<f64>>,
    /// The sound pressure level of an RMS of 1, dB (`--describe-spl`), which
    /// `roughness` and `sharpness` hear the render at; `None` is 94.
    pub spl: Option<f64>,
}

impl Default for DescribeSettings {
    fn default() -> Self {
        Self {
            hop_seconds: 0.01,
            fft: 2048,
            weights: None,
            spl: None,
        }
    }
}

impl DescribeSettings {
    /// The weight of each of `outputs` outputs. Call [`check`] first: it
    /// refuses a default for more than 3.
    fn weights(&self, outputs: usize) -> Vec<f64> {
        self.weights.clone().unwrap_or_else(|| vec![1.0; outputs])
    }
}

/// A stretch of the window, in seconds from its first frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range {
    pub from: f64,
    pub to: f64,
}

impl Range {
    /// The samples `[from, to)` at `sr`.
    fn samples(self, sr: f64) -> (usize, usize) {
        (
            seconds_to_samples(self.from, sr),
            seconds_to_samples(self.to, sr),
        )
    }
}

/// `seconds · sr` rounded to whole samples; ranges are checked non-negative
/// before they are used.
fn seconds_to_samples(seconds: f64, sr: f64) -> usize {
    (seconds * sr).round().max(0.0) as usize
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.from, self.to)
    }
}

/// One descriptor of `--describe`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Descriptor {
    Loudness,
    Attack,
    /// Fall from the loudest frame, dB.
    Decay(f64),
    Sustain(Range),
    Centroid(Option<Range>),
    Width(Option<Range>),
    /// Roughness by the definition of Daniel & Weber (1997), asper.
    Roughness(Option<Range>),
    /// DIN 45692 sharpness, acum.
    Sharpness(Option<Range>),
    /// BS.1770 integrated loudness, LUFS.
    Lufs,
    /// Largest momentary (400 ms) loudness, LUFS.
    LufsMomentary,
    /// Largest short-term (3 s) loudness, LUFS.
    LufsShort,
    /// EBU Tech 3342 loudness range, LU.
    Lra,
    /// Largest sample magnitude, dBFS.
    SamplePeak,
    /// BS.1770 Annex 2 true peak, dBTP.
    TruePeak,
}

impl Descriptor {
    /// Whether it is a BS.1770 loudness, which `--lufs-weights` weights.
    #[must_use]
    pub(crate) fn is_bs1770_loudness(self) -> bool {
        matches!(
            self,
            Self::Lufs | Self::LufsMomentary | Self::LufsShort | Self::Lra
        )
    }

    /// Whether it depends on the level the render is heard at, which
    /// `--describe-spl` sets.
    fn is_psychoacoustic(self) -> bool {
        matches!(self, Self::Roughness(_) | Self::Sharpness(_))
    }
}

impl fmt::Display for Descriptor {
    /// The canonical spelling, which heads the descriptor's column: the same
    /// descriptor always has the same name (`decay` is `decay:30`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loudness => f.write_str("loudness"),
            Self::Attack => f.write_str("attack"),
            Self::Decay(db) => write!(f, "decay:{db}"),
            Self::Sustain(range) => write!(f, "sustain:{range}"),
            Self::Centroid(None) => f.write_str("centroid"),
            Self::Centroid(Some(range)) => write!(f, "centroid:{range}"),
            Self::Width(None) => f.write_str("width"),
            Self::Width(Some(range)) => write!(f, "width:{range}"),
            Self::Roughness(None) => f.write_str("roughness"),
            Self::Roughness(Some(range)) => write!(f, "roughness:{range}"),
            Self::Sharpness(None) => f.write_str("sharpness"),
            Self::Sharpness(Some(range)) => write!(f, "sharpness:{range}"),
            Self::Lufs => f.write_str("lufs"),
            Self::LufsMomentary => f.write_str("lufs-momentary"),
            Self::LufsShort => f.write_str("lufs-short"),
            Self::Lra => f.write_str("lra"),
            Self::SamplePeak => f.write_str("sample-peak"),
            Self::TruePeak => f.write_str("true-peak"),
        }
    }
}

/// The names `--describe` accepts, for its messages.
const ACCEPTED: &str = "loudness, attack, decay[:DB], sustain:A..B, centroid[:A..B], \
    width[:A..B], roughness[:A..B], sharpness[:A..B], lufs, lufs-momentary, lufs-short, lra, sample-peak, true-peak";

/// The descriptors that take no parameter, by name.
const PLAIN: [(&str, Descriptor); 8] = [
    ("loudness", Descriptor::Loudness),
    ("attack", Descriptor::Attack),
    ("lufs", Descriptor::Lufs),
    ("lufs-momentary", Descriptor::LufsMomentary),
    ("lufs-short", Descriptor::LufsShort),
    ("lra", Descriptor::Lra),
    ("sample-peak", Descriptor::SamplePeak),
    ("true-peak", Descriptor::TruePeak),
];

/// Parse a `--describe` list: descriptors separated by commas.
///
/// # Errors
/// An unknown name (with the accepted ones), a malformed parameter, an empty
/// list or a descriptor given twice.
pub fn parse_descriptors(text: &str) -> Result<Vec<Descriptor>, String> {
    let mut list: Vec<Descriptor> = Vec::new();
    for item in text.split(',') {
        let item = item.trim();
        if item.is_empty() {
            return Err(format!("empty descriptor in `{text}`; expected {ACCEPTED}"));
        }
        let descriptor = parse_descriptor(item)?;
        if list.contains(&descriptor) {
            return Err(format!("`{descriptor}` is given twice in `{text}`"));
        }
        list.push(descriptor);
    }
    Ok(list)
}

fn parse_descriptor(item: &str) -> Result<Descriptor, String> {
    let (name, parameter) = match item.split_once(':') {
        Some((name, parameter)) => (name, Some(parameter)),
        None => (item, None),
    };
    let range = |parameter: &str| parse_range(item, parameter);
    if let Some((_, descriptor)) = PLAIN.iter().find(|(plain, _)| *plain == name) {
        return match parameter {
            None => Ok(*descriptor),
            Some(_) => Err(format!("`{name}` takes no parameter, got `{item}`")),
        };
    }
    match (name, parameter) {
        ("decay", None) => Ok(Descriptor::Decay(30.0)),
        ("decay", Some(db)) => {
            let db: f64 = db
                .parse()
                .map_err(|_| format!("`{db}` is not a number of dB in `{item}`"))?;
            if !(db.is_finite() && db > 0.0) {
                return Err(format!(
                    "`{item}`: the fall must be a positive number of dB"
                ));
            }
            Ok(Descriptor::Decay(db))
        }
        ("sustain", Some(parameter)) => Ok(Descriptor::Sustain(range(parameter)?)),
        ("sustain", None) => Err(
            "`sustain` needs the stretch it measures, in seconds from the window's start: \
             `sustain:A..B`"
                .to_owned(),
        ),
        ("centroid", parameter) => Ok(Descriptor::Centroid(parameter.map(range).transpose()?)),
        ("width", parameter) => Ok(Descriptor::Width(parameter.map(range).transpose()?)),
        ("roughness", parameter) => Ok(Descriptor::Roughness(parameter.map(range).transpose()?)),
        ("sharpness", parameter) => Ok(Descriptor::Sharpness(parameter.map(range).transpose()?)),
        _ => Err(format!("unknown descriptor `{item}`; expected {ACCEPTED}")),
    }
}

fn parse_range(item: &str, parameter: &str) -> Result<Range, String> {
    let (from, to) = parameter
        .split_once("..")
        .ok_or_else(|| format!("expected A..B (seconds) in `{item}`"))?;
    let number = |text: &str| -> Result<f64, String> {
        text.trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("`{text}` is not a number of seconds in `{item}`"))
    };
    let range = Range {
        from: number(from)?,
        to: number(to)?,
    };
    if !(range.from >= 0.0 && range.from < range.to) {
        return Err(format!("`{item}`: the stretch must satisfy 0 <= A < B"));
    }
    Ok(range)
}

/// Checks `descriptors` against what a run will render, before it renders:
/// `outputs` channels, a window of `window` samples at `sr`.
///
/// # Errors
/// `width` on a program that does not have two outputs, a stretch that ends
/// beyond the window or holds no whole frame (no envelope frame for
/// `sustain`, fewer samples than one transform for `centroid`, less than
/// 200 ms for `roughness` and `sharpness`), a listening level that is not a
/// finite number or that nothing reads, an envelope
/// hop shorter than a sample, or a transform length that is not a power of
/// two of at least 8; for the BS.1770 descriptors, a window shorter than
/// their block (400 ms, or 3 s for `lufs-short` and `lra`), a sample rate at
/// or below twice the K-weighting shelf, more than 3 outputs without
/// weights, or weights that are not one finite non-negative number per
/// output with one positive; weights without a BS.1770 loudness.
pub fn check(
    descriptors: &[Descriptor],
    settings: &DescribeSettings,
    outputs: usize,
    window: usize,
    sr: f64,
) -> Result<(), String> {
    if !(settings.hop_seconds.is_finite() && settings.hop_seconds > 0.0) {
        return Err("--describe-hop must be a positive number of seconds".to_owned());
    }
    let hop = hop_samples(settings, sr);
    check_loudness(descriptors, settings, outputs, window, sr)?;
    if hop == 0 {
        return Err(format!(
            "--describe-hop {} is shorter than one sample at {sr} Hz",
            settings.hop_seconds
        ));
    }
    if !(settings.fft.is_power_of_two() && settings.fft >= 8) {
        return Err(format!(
            "--describe-fft {} must be a power of two of at least 8",
            settings.fft
        ));
    }
    if outputs == 0 {
        return Err("--describe needs a program with outputs".to_owned());
    }
    if let Some(spl) = settings.spl {
        if !spl.is_finite() {
            return Err(format!("--describe-spl {spl} is not a number of dB"));
        }
        if !descriptors.iter().any(|d| d.is_psychoacoustic()) {
            return Err(
                "--describe-spl is the level `roughness` and `sharpness` are heard at; \
                 neither is asked"
                    .to_owned(),
            );
        }
    }
    let duration = window as f64 / sr;
    let within = |descriptor: &Descriptor, range: Range| -> Result<(usize, usize), String> {
        let (from, to) = range.samples(sr);
        if to > window {
            return Err(format!(
                "`{descriptor}` ends at {} s, beyond the window of {duration} s ({window} frames)",
                range.to
            ));
        }
        Ok((from, to))
    };
    for descriptor in descriptors {
        match *descriptor {
            Descriptor::Loudness | Descriptor::Attack | Descriptor::Decay(_) => {
                if window < hop {
                    return Err(format!(
                        "`{descriptor}` needs one envelope frame ({hop} samples); \
                         the window has {window}"
                    ));
                }
            }
            Descriptor::Sustain(range) => {
                let (from, to) = within(descriptor, range)?;
                if frames_within(from, to, hop).is_empty() {
                    return Err(format!(
                        "`{descriptor}` holds no whole envelope frame of {hop} samples"
                    ));
                }
            }
            Descriptor::Centroid(range) => {
                let (from, to) = match range {
                    Some(range) => within(descriptor, range)?,
                    None => (0, window),
                };
                if to - from < settings.fft {
                    return Err(format!(
                        "`{descriptor}` covers {} samples, fewer than one transform of {} \
                         (--describe-fft)",
                        to - from,
                        settings.fft
                    ));
                }
            }
            Descriptor::Roughness(range) | Descriptor::Sharpness(range) => {
                let (from, to) = match range {
                    Some(range) => within(descriptor, range)?,
                    None => (0, window),
                };
                let frame = frame_samples(sr);
                if to - from < frame {
                    return Err(format!(
                        "`{descriptor}` covers {} samples, fewer than one frame of \
                         {FRAME_SECONDS} s ({frame})",
                        to - from
                    ));
                }
            }
            Descriptor::Lufs
            | Descriptor::LufsMomentary
            | Descriptor::LufsShort
            | Descriptor::Lra
            | Descriptor::SamplePeak
            | Descriptor::TruePeak => {}
            Descriptor::Width(range) => {
                if outputs != 2 {
                    return Err(format!(
                        "`{descriptor}` compares two outputs; this program has {outputs}"
                    ));
                }
                if let Some(range) = range {
                    within(descriptor, range)?;
                }
            }
        }
    }
    Ok(())
}

/// The BS.1770 part of [`check`].
fn check_loudness(
    descriptors: &[Descriptor],
    settings: &DescribeSettings,
    outputs: usize,
    window: usize,
    sr: f64,
) -> Result<(), String> {
    let loudness: Vec<Descriptor> = descriptors
        .iter()
        .copied()
        .filter(|d| d.is_bs1770_loudness())
        .collect();
    if loudness.is_empty() {
        if settings.weights.is_some() {
            return Err("--lufs-weights weights the BS.1770 loudness descriptors \
                 (lufs, lufs-momentary, lufs-short, lra); none is asked"
                .to_owned());
        }
        return Ok(());
    }
    if sr <= 2.0 * bs1770::SHELF_HZ {
        return Err(format!(
            "`{}` needs a sample rate above {:.0} Hz, twice the K-weighting shelf; got {sr}",
            loudness[0],
            2.0 * bs1770::SHELF_HZ
        ));
    }
    match &settings.weights {
        None if outputs > 3 => {
            return Err(format!(
                "`{}` sums the outputs with the weights of BS.1770, which depend on what \
                 each output is; this program has {outputs}: give one weight per output with \
                 --lufs-weights (5.1 as L,R,C,LFE,Ls,Rs is 1,1,1,0,1.41,1.41)",
                loudness[0]
            ));
        }
        None => {}
        Some(weights) => {
            if weights.len() != outputs {
                return Err(format!(
                    "--lufs-weights gives {} weight(s); this program has {outputs} output(s)",
                    weights.len()
                ));
            }
            if let Some(bad) = weights.iter().find(|g| !(g.is_finite() && **g >= 0.0)) {
                return Err(format!(
                    "--lufs-weights: `{bad}` is not a finite non-negative weight"
                ));
            }
            if !weights.iter().any(|g| *g > 0.0) {
                return Err("--lufs-weights: every weight is zero".to_owned());
            }
        }
    }
    let step = bs1770::step_samples(sr);
    for descriptor in loudness {
        let (steps, length) = match descriptor {
            Descriptor::Lufs | Descriptor::LufsMomentary => (bs1770::BLOCK_STEPS, "400 ms"),
            _ => (bs1770::SHORT_TERM_STEPS, "3 s"),
        };
        if window < steps * step {
            return Err(format!(
                "`{descriptor}` needs a window of at least {length} ({} frames at {sr} Hz); \
                 the window has {window}",
                steps * step
            ));
        }
    }
    Ok(())
}

fn hop_samples(settings: &DescribeSettings, sr: f64) -> usize {
    seconds_to_samples(settings.hop_seconds, sr)
}

/// The envelope frames lying wholly within the samples `[from, to)`.
fn frames_within(from: usize, to: usize, hop: usize) -> std::ops::Range<usize> {
    from.div_ceil(hop)..to / hop
}

/// The values of `descriptors` on the window `channels` (one `Vec` per
/// output, all of one length) at `sr`, in their order. Call [`check`] first:
/// this assumes what it verified.
#[must_use]
pub fn describe(
    channels: &[Vec<f64>],
    sr: f64,
    descriptors: &[Descriptor],
    settings: &DescribeSettings,
) -> Vec<f64> {
    let mid = mid(channels);
    // the K-weighted power of every output, once for every loudness
    let power = descriptors
        .iter()
        .any(|d| d.is_bs1770_loudness())
        .then(|| bs1770::weighted_power(channels, sr, &settings.weights(channels.len())));
    let power = power.as_deref().unwrap_or_default();
    let step = bs1770::step_samples(sr);
    let hop = hop_samples(settings, sr);
    let envelope = envelope(&mid, hop);
    // the first largest frame
    let (peak_frame, peak) =
        envelope.iter().enumerate().fold(
            (0, 0.0_f64),
            |best, (k, e)| if *e > best.1 { (k, *e) } else { best },
        );
    let seconds = |frames: usize| (frames * hop) as f64 / sr;
    let spl = settings.spl.unwrap_or(DEFAULT_SPL);
    let stretch = |range: Option<Range>| {
        let (from, to) = range.map_or((0, mid.len()), |r| r.samples(sr));
        &mid[from..to]
    };
    descriptors
        .iter()
        .map(|descriptor| match *descriptor {
            Descriptor::Loudness => db(peak),
            Descriptor::Attack => {
                if peak > 0.0 {
                    let frame = envelope.iter().position(|e| *e >= 0.81 * peak);
                    frame.map_or(f64::NAN, seconds)
                } else {
                    f64::NAN
                }
            }
            Descriptor::Decay(fall) => {
                if peak > 0.0 {
                    let floor = peak * 10f64.powf(-fall / 10.0);
                    envelope[peak_frame..]
                        .iter()
                        .position(|e| *e <= floor)
                        .map_or(f64::NAN, seconds)
                } else {
                    f64::NAN
                }
            }
            Descriptor::Sustain(range) => {
                let (from, to) = range.samples(sr);
                let frames = frames_within(from, to, hop);
                let count = frames.len() as f64;
                let mean = envelope[frames].iter().sum::<f64>() / count;
                if peak > 0.0 {
                    db(mean) - db(peak)
                } else {
                    f64::NAN
                }
            }
            Descriptor::Centroid(range) => centroid(stretch(range), sr, settings.fft),
            Descriptor::Roughness(range) => roughness(stretch(range), sr, spl),
            Descriptor::Sharpness(range) => sharpness(stretch(range), sr, spl),
            Descriptor::Width(range) => {
                let (from, to) = range.map_or((0, mid.len()), |r| r.samples(sr));
                width(&channels[0][from..to], &channels[1][from..to])
            }
            Descriptor::Lufs => bs1770::integrated(power, sr),
            Descriptor::LufsMomentary => bs1770::max_sliding(power, bs1770::BLOCK_STEPS * step),
            Descriptor::LufsShort => bs1770::max_sliding(power, bs1770::SHORT_TERM_STEPS * step),
            Descriptor::Lra => bs1770::loudness_range(power, sr),
            Descriptor::SamplePeak => bs1770::sample_peak(channels),
            Descriptor::TruePeak => bs1770::true_peak(channels, sr),
        })
        .collect()
}

/// `10 log10(energy)`, `-inf` for zero.
fn db(energy: f64) -> f64 {
    10.0 * energy.log10()
}

/// The mean of the outputs, frame by frame.
fn mid(channels: &[Vec<f64>]) -> Vec<f64> {
    let n = channels.len() as f64;
    let len = channels.first().map_or(0, Vec::len);
    (0..len)
        .map(|i| channels.iter().map(|c| c[i]).sum::<f64>() / n)
        .collect()
}

/// Mean square of `signal` over consecutive frames of `hop` samples.
fn envelope(signal: &[f64], hop: usize) -> Vec<f64> {
    signal
        .chunks_exact(hop)
        .map(|frame| frame.iter().map(|x| x * x).sum::<f64>() / hop as f64)
        .collect()
}

/// Spectral centroid of `signal`: summed Hann-windowed power spectra of `n`
/// samples, hop `n/2`, over bins `2..n/2`.
fn centroid(signal: &[f64], sr: f64, n: usize) -> f64 {
    let hann: Vec<f64> = (0..n)
        .map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos())
        .collect();
    let mut power = vec![0.0_f64; n / 2];
    let mut re = vec![0.0_f64; n];
    let mut im = vec![0.0_f64; n];
    let mut start = 0;
    while start + n <= signal.len() {
        for i in 0..n {
            re[i] = hann[i] * signal[start + i];
            im[i] = 0.0;
        }
        fft(&mut re, &mut im);
        for (k, p) in power.iter_mut().enumerate() {
            *p += re[k] * re[k] + im[k] * im[k];
        }
        start += n / 2;
    }
    let bin = sr / n as f64;
    let (mut total, mut weighted) = (0.0_f64, 0.0_f64);
    for (k, p) in power.iter().enumerate().skip(2) {
        total += p;
        weighted += p * k as f64 * bin;
    }
    if total > 0.0 {
        weighted / total
    } else {
        f64::NAN
    }
}

/// Side against mid energy of two outputs, dB.
fn width(left: &[f64], right: &[f64]) -> f64 {
    let (mut side, mut mid) = (0.0_f64, 0.0_f64);
    for (l, r) in left.iter().zip(right) {
        side += (l - r) * (l - r);
        mid += (l + r) * (l + r);
    }
    db(side) - db(mid)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 32_000.0;

    fn sine(n: usize, hz: f64, amplitude: f64) -> Vec<f64> {
        (0..n)
            .map(|i| amplitude * (std::f64::consts::TAU * hz * i as f64 / SR).sin())
            .collect()
    }

    fn one(channels: &[Vec<f64>], descriptor: Descriptor) -> f64 {
        let settings = DescribeSettings::default();
        let window = channels[0].len();
        check(&[descriptor], &settings, channels.len(), window, SR).unwrap();
        describe(channels, SR, &[descriptor], &settings)[0]
    }

    #[test]
    fn canonical_names_round_trip() {
        let list = parse_descriptors(
            "loudness, attack,decay,decay:60,sustain:0.8..1,centroid,centroid:0.05..1,width:0..1,\
             roughness,roughness:0.2..1,sharpness,sharpness:0..0.5",
        )
        .unwrap();
        let names: Vec<String> = list.iter().map(ToString::to_string).collect();
        assert_eq!(
            names,
            [
                "loudness",
                "attack",
                "decay:30",
                "decay:60",
                "sustain:0.8..1",
                "centroid",
                "centroid:0.05..1",
                "width:0..1",
                "roughness",
                "roughness:0.2..1",
                "sharpness",
                "sharpness:0..0.5"
            ]
        );
        for name in &names {
            assert_eq!(parse_descriptors(name).unwrap().len(), 1, "{name}");
        }
    }

    #[test]
    fn refuses_malformed_lists() {
        for text in [
            "",
            "loudness,",
            "brightness",
            "sustain",
            "sustain:1..0.5",
            "sustain:-1..1",
            "centroid:0.1",
            "decay:-3",
            "decay:x",
            "attack:3",
            "roughness:0.5",
            "sharpness:1..0",
            "decay,decay:30",
        ] {
            assert!(parse_descriptors(text).is_err(), "`{text}` accepted");
        }
    }

    #[test]
    fn a_full_scale_sine_is_three_db_down() {
        let x = sine(32_000, 1000.0, 1.0);
        let loudness = one(&[x.clone(), x], Descriptor::Loudness);
        assert!(
            (loudness - (-3.010_299_956_639_812)).abs() < 1e-9,
            "{loudness}"
        );
    }

    #[test]
    fn the_centroid_of_a_sine_on_a_bin_is_its_frequency() {
        // bin 64 of 2048 at 32 kHz: 1000 Hz exactly; Hann leaks into bins
        // 63 and 65 symmetrically, so the centroid stays on 1000 Hz
        let x = sine(32_000, 1000.0, 0.5);
        let centroid = one(&[x], Descriptor::Centroid(None));
        assert!((centroid - 1000.0).abs() < 1e-6, "{centroid}");
    }

    #[test]
    fn the_centroid_of_two_equal_sines_is_their_mean() {
        let x: Vec<f64> = sine(32_000, 1000.0, 0.5)
            .iter()
            .zip(sine(32_000, 3000.0, 0.5))
            .map(|(a, b)| a + b)
            .collect();
        let centroid = one(&[x], Descriptor::Centroid(None));
        assert!((centroid - 2000.0).abs() < 1e-6, "{centroid}");
    }

    #[test]
    fn an_exponential_decay_takes_its_time_constant() {
        // energy falls 60 dB per second: 30 dB in 0.5 s, in 10 ms frames
        let x: Vec<f64> = (0..64_000)
            .map(|i| 10f64.powf(-3.0 * i as f64 / SR) * if i % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        let decay = one(std::slice::from_ref(&x), Descriptor::Decay(30.0));
        // frame 50 sits on the floor itself, which rounding may put on
        // either side
        assert!(decay == 0.5 || decay == 0.51, "{decay}");
        let sustain = one(
            &[x],
            Descriptor::Sustain(Range {
                from: 1.0,
                to: 1.01,
            }),
        );
        // frame 100 against frame 0: 60 dB less
        assert!((sustain - -60.0).abs() < 1e-9, "{sustain}");
    }

    #[test]
    fn a_decay_not_reached_is_nan() {
        let x = sine(32_000, 1000.0, 0.5);
        assert!(one(&[x], Descriptor::Decay(30.0)).is_nan());
    }

    #[test]
    fn a_linear_ramp_reaches_ninety_percent_on_its_frame() {
        // amplitude ramps 0 -> 1 over 1 s: 0.9 is reached at 0.9 s, and the
        // frame that starts there holds the first energy above 0.81 of the
        // peak frame's (which is the last one, 0.99..1 s)
        let x: Vec<f64> = (0..32_000)
            .map(|i| (i as f64 / 32_000.0) * if i % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        let attack = one(&[x], Descriptor::Attack);
        assert!((attack - 0.9).abs() <= 0.01, "{attack}");
    }

    #[test]
    fn width_reads_side_against_mid() {
        let x = sine(3200, 500.0, 0.5);
        assert_eq!(
            one(&[x.clone(), x.clone()], Descriptor::Width(None)),
            f64::NEG_INFINITY
        );
        let opposite: Vec<f64> = x.iter().map(|v| -v).collect();
        assert_eq!(
            one(&[x.clone(), opposite], Descriptor::Width(None)),
            f64::INFINITY
        );
        // right at half the left's level: side 0.25, mid 2.25 (in x²)
        let half: Vec<f64> = x.iter().map(|v| 0.5 * v).collect();
        let width = one(&[x, half], Descriptor::Width(None));
        assert!(
            (width - 10.0 * (0.25f64 / 2.25).log10()).abs() < 1e-12,
            "{width}"
        );
    }

    #[test]
    fn silence_has_no_attack_and_no_centroid() {
        let x = vec![0.0; 4096];
        assert_eq!(
            one(std::slice::from_ref(&x), Descriptor::Loudness),
            f64::NEG_INFINITY
        );
        assert!(one(std::slice::from_ref(&x), Descriptor::Attack).is_nan());
        assert!(one(&[x], Descriptor::Centroid(None)).is_nan());
    }

    #[test]
    fn the_loudness_names_round_trip() {
        let text = "lufs,lufs-momentary,lufs-short,lra,sample-peak,true-peak";
        let names: Vec<String> = parse_descriptors(text)
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(names.join(","), text);
        assert!(parse_descriptors("lufs:3").is_err());
        assert!(parse_descriptors("lufs,lufs").is_err());
    }

    #[test]
    fn two_equal_outputs_are_three_db_louder_than_one() {
        let x = sine(32_000, 1000.0, 0.1);
        let both = one(&[x.clone(), x.clone()], Descriptor::Lufs);
        let alone = one(std::slice::from_ref(&x), Descriptor::Lufs);
        assert!(
            (both - alone - 10.0 * 2f64.log10()).abs() < 1e-9,
            "{both} {alone}"
        );
        // the mid of `loudness` would cancel x and -x; BS.1770 does not
        let opposite: Vec<f64> = x.iter().map(|v| -v).collect();
        assert!((one(&[x.clone(), opposite], Descriptor::Lufs) - both).abs() < 1e-9);
        // weights 1,0 measure the first output alone
        let settings = DescribeSettings {
            weights: Some(vec![1.0, 0.0]),
            ..DescribeSettings::default()
        };
        let channels = [x.clone(), x];
        check(&[Descriptor::Lufs], &settings, 2, 32_000, SR).unwrap();
        let first = describe(&channels, SR, &[Descriptor::Lufs], &settings)[0];
        assert!((first - alone).abs() < 1e-12, "{first} {alone}");
    }

    #[test]
    fn check_refuses_what_loudness_cannot_measure() {
        let s = DescribeSettings::default();
        // under 400 ms, under 3 s
        assert!(check(&[Descriptor::Lufs], &s, 2, 12_000, SR).is_err());
        assert!(check(&[Descriptor::Lufs], &s, 2, 12_800, SR).is_ok());
        assert!(check(&[Descriptor::LufsShort], &s, 2, 32_000, SR).is_err());
        assert!(check(&[Descriptor::Lra], &s, 2, 96_000, SR).is_ok());
        // more than 3 outputs without weights
        assert!(check(&[Descriptor::Lufs], &s, 4, 32_000, SR).is_err());
        assert!(check(&[Descriptor::SamplePeak], &s, 6, 32_000, SR).is_ok());
        let with = |weights: &[f64]| DescribeSettings {
            weights: Some(weights.to_vec()),
            ..DescribeSettings::default()
        };
        assert!(
            check(
                &[Descriptor::Lufs],
                &with(&[1.0, 1.0, 1.0, 1.41]),
                4,
                32_000,
                SR
            )
            .is_ok()
        );
        for bad in [&[1.0][..], &[1.0, -1.0], &[0.0, 0.0], &[1.0, f64::NAN]] {
            assert!(
                check(&[Descriptor::Lufs], &with(bad), 2, 32_000, SR).is_err(),
                "{bad:?}"
            );
        }
        // weights without a loudness to weigh
        assert!(check(&[Descriptor::TruePeak], &with(&[1.0, 1.0]), 2, 32_000, SR).is_err());
        // the shelf above Nyquist
        assert!(check(&[Descriptor::Lufs], &s, 1, 32_000, 3000.0).is_err());
    }

    #[test]
    fn roughness_and_sharpness_read_the_mid_at_the_level_given() {
        // 1 kHz fully modulated at 70 Hz, RMS -34 dBFS: 60 dB SPL by default
        let x: Vec<f64> = sine(16_000, 1000.0, 1.0)
            .iter()
            .zip(sine(16_000, 70.0, 1.0))
            .map(|(carrier, modulation)| {
                10f64.powf(-34.0 / 20.0) * carrier * (1.0 + modulation) / 0.75f64.sqrt()
            })
            .collect();
        let rough = Descriptor::Roughness(None);
        let mono = one(std::slice::from_ref(&x), rough);
        assert!((mono - 1.0).abs() < 0.01, "{mono}");
        // the mid of x and silence is x at half its level
        let half = one(&[x.clone(), vec![0.0; x.len()]], rough);
        let quieter = DescribeSettings {
            spl: Some(94.0 - 20.0 * 2f64.log10()),
            ..DescribeSettings::default()
        };
        check(&[rough], &quieter, 1, x.len(), SR).unwrap();
        let read = describe(std::slice::from_ref(&x), SR, &[rough], &quieter)[0];
        assert!((read - half).abs() < 1e-6 && read < mono, "{read} {half}");
        // a stretch is what lies in it
        let late = Descriptor::Roughness(Some(Range { from: 0.5, to: 1.0 }));
        let then_silent: Vec<f64> = x.iter().copied().chain(vec![0.0; 16_000]).collect();
        assert!(one(&[then_silent], late).is_nan());
        let sharp = one(&[x], Descriptor::Sharpness(None));
        assert!((sharp - 1.0).abs() < 0.05, "{sharp}");
    }

    #[test]
    fn check_refuses_a_level_nothing_reads_and_a_stretch_under_a_frame() {
        let at = |spl: f64| DescribeSettings {
            spl: Some(spl),
            ..DescribeSettings::default()
        };
        let rough = Descriptor::Roughness(None);
        assert!(check(&[rough], &at(80.0), 1, 6400, SR).is_ok());
        assert!(check(&[rough], &at(f64::NAN), 1, 6400, SR).is_err());
        assert!(check(&[Descriptor::Loudness], &at(80.0), 1, 6400, SR).is_err());
        for short in [
            rough,
            Descriptor::Sharpness(Some(Range { from: 0.0, to: 0.1 })),
        ] {
            let s = DescribeSettings::default();
            let error = check(&[short], &s, 1, 6399, SR).unwrap_err();
            assert!(error.contains("fewer than one frame"), "{error}");
        }
    }

    #[test]
    fn check_refuses_what_cannot_be_measured() {
        let s = DescribeSettings::default();
        let width = Descriptor::Width(None);
        assert!(check(&[width], &s, 1, 32_000, SR).is_err());
        let late = Descriptor::Sustain(Range { from: 0.5, to: 2.0 });
        assert!(check(&[late], &s, 1, 32_000, SR).is_err());
        let thin = Descriptor::Sustain(Range {
            from: 0.001,
            to: 0.015,
        });
        assert!(check(&[thin], &s, 1, 32_000, SR).is_err());
        assert!(check(&[Descriptor::Centroid(None)], &s, 1, 1000, SR).is_err());
        let odd = DescribeSettings {
            fft: 1000,
            ..s.clone()
        };
        assert!(check(&[Descriptor::Loudness], &odd, 1, 32_000, SR).is_err());
        let tiny = DescribeSettings {
            hop_seconds: 1e-6,
            ..s
        };
        assert!(check(&[Descriptor::Loudness], &tiny, 1, 32_000, SR).is_err());
    }
}
