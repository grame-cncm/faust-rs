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
//!   Under `--describe-outputs each`, what is said below of the mid is read on
//!   each output alone, which is its own mid ([`Descriptor::reads_the_mid`]).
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
//! - `pitch[:A..B]`: how far the mid plays from the pitch asked, in cents,
//!   over `[A, B)` (default the whole window): the median of the windows of
//!   [`super::pitch`] that have a clear one. `NaN` when none has.
//! - `clarity[:A..B]`: how clear that pitch is, the mean over those windows, 1
//!   for a sound that repeats at the period asked and 0 for one that does not.
//!   `NaN` when there is nothing to compare.
//!
//! - `band:HZ[:A..B]`: the level of the mid in a third-octave band, dB,
//!   defined in [`super::bands`]; a full-scale sine reads -3.01 in its band.
//!   Here and below, `LO-HI` in the place of `HZ` is any other band.
//! - `t60[:HZ][:A..B]`: how long the mid, or a band of it, takes to fall by
//!   60 dB, seconds: the T30 of ISO 3382, given there. `NaN` when it does
//!   not fall by 50 dB before the end.
//! - `click[:A..B]`: the largest jump of an output against those around it,
//!   dB, defined in [`super::clicks`]: about 0 for what repeats, tens of dB
//!   for a cut. `click-at[:A..B]`: when it is, seconds from the window's
//!   start; `NaN` under 6 dB, where there is no click.
//! - `noise[:A..B]`: what the mid holds beside the harmonics of the pitch it
//!   plays, dB against the whole, and `noise-band:HZ[:A..B]`: the level of
//!   that in a band, as `band` counts it, both defined in [`super::noise`].
//! - `vibrato[:A..B]` and `vibrato-rate[:A..B]`: the depth in cents and the
//!   rate in Hz of the regular modulation of the pitch, from 0.5 to 20 Hz;
//!   `tremolo[:A..B]` (dB) and `tremolo-rate[:A..B]`: those of the level.
//!   Defined in [`super::modulation`].
//!
//! `bands[:A..B]`, `t60-bands[:A..B]` and `noise-bands[:A..B]` stand for the 21
//! descriptors of the bands from 100 Hz to 10 kHz.
//!
//! The pitch asked is given with the samples, in Hz at each frame.
//!
//! `roughness` and `sharpness` depend on the level the sound is heard at: `--describe-spl` is
//! the sound pressure level of an RMS of 1 (0 dBFS as `loudness` counts it).
//!
//! # In time
//! [`follow`] gives the descriptors of a sound that changes, on consecutive
//! stretches of the window: each value is the descriptor's own definition on
//! the samples of that stretch alone. A descriptor that needs more (200 ms for
//! `roughness`, one transform for `centroid`, 400 ms for `lufs-momentary`) is
//! read over its shortest, centred on the stretch and moved within the
//! window, or within its own `A..B`, at the ends. (A click alone is compared
//! with what is around it, in the stretch or not.) Those that describe a whole
//! note or programme (`attack`, `decay`, `t60`, `sustain`, `lufs`, `lra`) are not
//! followed, nor is `true-peak`, whose interpolation reads across stretches.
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

use super::bands;
use super::bs1770;
use super::clicks;
use super::modulation;
use super::noise;
use super::pitch;
use super::psychoacoustics::{DEFAULT_SPL, FRAME_SECONDS, frame_samples};
use super::roughness::roughness;
use super::sharpness::sharpness;
use super::spectrum::fft;

pub use super::bands::Band;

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
    /// Cents from the pitch asked to the pitch played.
    Pitch(Option<Range>),
    /// How clear that pitch is, 0 to 1.
    Clarity(Option<Range>),
    /// Level in a band, dB.
    Band(Band, Option<Range>),
    /// Time to fall by 60 dB, in a band when one is given, seconds.
    T60(Option<Band>, Option<Range>),
    /// Largest jump against those around it, dB.
    Click(Option<Range>),
    /// When it is, seconds from the window's start.
    ClickAt(Option<Range>),
    /// What is beside the partials against the whole, dB.
    Noise(Option<Range>),
    /// The level of it in a band, dB.
    NoiseBand(Band, Option<Range>),
    /// Depth of the modulation of the pitch, cents.
    Vibrato(Option<Range>),
    /// Its rate, Hz.
    VibratoRate(Option<Range>),
    /// Depth of the modulation of the level, dB.
    Tremolo(Option<Range>),
    /// Its rate, Hz.
    TremoloRate(Option<Range>),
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

    /// Whether it compares the render with the pitch asked, which
    /// `--describe-pitch` gives.
    #[must_use]
    pub fn needs_pitch(self) -> bool {
        self.shortest_pitched(&[440.0], 48_000.0).is_some()
    }

    /// Whether it reads the mean of the outputs, so that `--describe-outputs`
    /// can have it read each output instead; the others read every output.
    #[must_use]
    pub fn reads_the_mid(self) -> bool {
        !(self.is_bs1770_loudness()
            || matches!(
                self,
                Self::Width(_)
                    | Self::Click(_)
                    | Self::ClickAt(_)
                    | Self::SamplePeak
                    | Self::TruePeak
            ))
    }

    /// The fewest samples it needs to compare the render with every pitch of
    /// `asked`; `None` when it reads no pitch, or none of these is followed.
    fn shortest_pitched(self, asked: &[f64], sr: f64) -> Option<usize> {
        match self {
            Self::Pitch(_) | Self::Clarity(_) => pitch::shortest(asked, sr),
            Self::Noise(_) => noise::shortest(asked, None, sr),
            Self::NoiseBand(band, _) => noise::shortest(asked, Some(band), sr),
            Self::Vibrato(_) | Self::VibratoRate(_) => modulation::shortest_vibrato(asked, sr),
            _ => None,
        }
    }

    /// The band it reads, if it reads one.
    fn band(self) -> Option<Band> {
        match self {
            Self::Band(band, _) | Self::NoiseBand(band, _) => Some(band),
            Self::T60(band, _) => band,
            _ => None,
        }
    }

    /// Its name, without its parameters.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Loudness => "loudness",
            Self::Attack => "attack",
            Self::Decay(_) => "decay",
            Self::Sustain(_) => "sustain",
            Self::Centroid(_) => "centroid",
            Self::Width(_) => "width",
            Self::Roughness(_) => "roughness",
            Self::Sharpness(_) => "sharpness",
            Self::Pitch(_) => "pitch",
            Self::Clarity(_) => "clarity",
            Self::Band(..) => "band",
            Self::T60(..) => "t60",
            Self::Click(_) => "click",
            Self::ClickAt(_) => "click-at",
            Self::Noise(_) => "noise",
            Self::NoiseBand(..) => "noise-band",
            Self::Vibrato(_) => "vibrato",
            Self::VibratoRate(_) => "vibrato-rate",
            Self::Tremolo(_) => "tremolo",
            Self::TremoloRate(_) => "tremolo-rate",
            Self::Lufs => "lufs",
            Self::LufsMomentary => "lufs-momentary",
            Self::LufsShort => "lufs-short",
            Self::Lra => "lra",
            Self::SamplePeak => "sample-peak",
            Self::TruePeak => "true-peak",
        }
    }

    /// The stretch it is given, if it takes one and has it.
    fn range(self) -> Option<Range> {
        match self {
            Self::Sustain(range) => Some(range),
            Self::Centroid(range)
            | Self::Width(range)
            | Self::Roughness(range)
            | Self::Sharpness(range)
            | Self::Pitch(range)
            | Self::Clarity(range)
            | Self::Band(_, range)
            | Self::T60(_, range)
            | Self::Click(range)
            | Self::ClickAt(range)
            | Self::Noise(range)
            | Self::NoiseBand(_, range)
            | Self::Vibrato(range)
            | Self::VibratoRate(range)
            | Self::Tremolo(range)
            | Self::TremoloRate(range) => range,
            _ => None,
        }
    }

    /// Whether [`follow`] gives it in time.
    #[must_use]
    pub fn is_followed(self) -> bool {
        self.shortest(&DescribeSettings::default(), &[], 1.0)
            .is_some()
    }

    /// The fewest samples it is read over; `None` for one that [`follow`]
    /// does not follow.
    fn shortest(self, settings: &DescribeSettings, asked: &[f64], sr: f64) -> Option<usize> {
        match self {
            Self::Loudness => Some(hop_samples(settings, sr)),
            Self::Centroid(_) => Some(settings.fft),
            Self::Width(_) | Self::SamplePeak | Self::Click(_) | Self::ClickAt(_) => Some(1),
            Self::Roughness(_) | Self::Sharpness(_) => Some(frame_samples(sr)),
            Self::Band(band, _) => Some(bands::transform(band, sr)),
            Self::Tremolo(_) | Self::TremoloRate(_) => Some(modulation::shortest(sr)),
            Self::Pitch(_)
            | Self::Clarity(_)
            | Self::Noise(_)
            | Self::NoiseBand(..)
            | Self::Vibrato(_)
            | Self::VibratoRate(_) => Some(self.shortest_pitched(asked, sr).unwrap_or(1)),
            Self::LufsMomentary => Some(bs1770::BLOCK_STEPS * bs1770::step_samples(sr)),
            Self::LufsShort => Some(bs1770::SHORT_TERM_STEPS * bs1770::step_samples(sr)),
            Self::Attack
            | Self::Decay(_)
            | Self::T60(..)
            | Self::Sustain(_)
            | Self::Lufs
            | Self::Lra
            | Self::TruePeak => None,
        }
    }
}

impl fmt::Display for Descriptor {
    /// The canonical spelling, which heads the descriptor's column: the same
    /// descriptor always has the same name (`decay` is `decay:30`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())?;
        if let Self::Decay(db) = self {
            write!(f, ":{db}")?;
        }
        if let Some(band) = self.band() {
            write!(f, ":{band}")?;
        }
        if let Some(range) = self.range() {
            write!(f, ":{range}")?;
        }
        Ok(())
    }
}

/// The names `--describe` accepts, for its messages.
const ACCEPTED: &str = "loudness, attack, decay[:DB], sustain:A..B, centroid[:A..B], \
    width[:A..B], roughness[:A..B], sharpness[:A..B], pitch[:A..B], clarity[:A..B], \
    band:BAND[:A..B], bands[:A..B], t60[:BAND][:A..B], t60-bands[:A..B], \
    click[:A..B], click-at[:A..B], noise[:A..B], \
    noise-band:BAND[:A..B], noise-bands[:A..B], vibrato[:A..B], vibrato-rate[:A..B], \
    tremolo[:A..B], tremolo-rate[:A..B], lufs, lufs-momentary, lufs-short, lra, sample-peak, \
    true-peak, where BAND is HZ or LO-HI";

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

/// A descriptor of a stretch, the whole window without one.
type OfStretch = fn(Option<Range>) -> Descriptor;
/// The same in a band.
type OfBand = fn(Band, Option<Range>) -> Descriptor;

/// The descriptors whose only parameter is an optional stretch, by name.
const STRETCHED: [(&str, OfStretch); 13] = [
    ("centroid", Descriptor::Centroid),
    ("width", Descriptor::Width),
    ("roughness", Descriptor::Roughness),
    ("sharpness", Descriptor::Sharpness),
    ("pitch", Descriptor::Pitch),
    ("clarity", Descriptor::Clarity),
    ("click", Descriptor::Click),
    ("click-at", Descriptor::ClickAt),
    ("noise", Descriptor::Noise),
    ("vibrato", Descriptor::Vibrato),
    ("vibrato-rate", Descriptor::VibratoRate),
    ("tremolo", Descriptor::Tremolo),
    ("tremolo-rate", Descriptor::TremoloRate),
];

/// The names that stand for one descriptor per band of [`bands::USUAL`].
const BANDED: [(&str, OfBand); 3] = [
    ("bands", Descriptor::Band),
    ("t60-bands", |band, range| {
        Descriptor::T60(Some(band), range)
    }),
    ("noise-bands", Descriptor::NoiseBand),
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
        let (name, parameter) = split_name(item);
        let descriptors = match BANDED.iter().find(|(banded, _)| *banded == name) {
            Some((_, of)) => {
                let range = parameter.map(|p| parse_range(item, p)).transpose()?;
                let usual = bands::USUAL.iter();
                usual.map(|hz| of(Band::Nominal(*hz), range)).collect()
            }
            None => vec![parse_descriptor(item)?],
        };
        for descriptor in descriptors {
            if list.contains(&descriptor) {
                return Err(format!("`{descriptor}` is given twice in `{text}`"));
            }
            list.push(descriptor);
        }
    }
    Ok(list)
}

/// The name of a descriptor and what follows its first colon.
fn split_name(item: &str) -> (&str, Option<&str>) {
    match item.split_once(':') {
        Some((name, parameter)) => (name, Some(parameter)),
        None => (item, None),
    }
}

/// `BAND`, `A..B` or `BAND:A..B`, each optional; `BAND` is `HZ` or `LO-HI`.
fn parse_band(
    item: &str,
    parameter: Option<&str>,
) -> Result<(Option<Band>, Option<Range>), String> {
    let Some(parameter) = parameter else {
        return Ok((None, None));
    };
    let (hz, range) = match parameter.split_once(':') {
        Some((hz, range)) => (Some(hz), Some(range)),
        None if parameter.contains("..") => (None, Some(parameter)),
        None => (Some(parameter), None),
    };
    let range = range.map(|range| parse_range(item, range)).transpose()?;
    let Some(hz) = hz else {
        return Ok((None, range));
    };
    let number = |text: &str| text.trim().parse::<f64>().ok();
    if let Some((low, high)) = hz.split_once('-') {
        return match (number(low), number(high)) {
            (Some(low), Some(high)) if 0.0 < low && low < high && high.is_finite() => {
                Ok((Some(Band::Between(low, high)), range))
            }
            _ => Err(format!(
                "`{hz}` is not a band LO-HI in `{item}`: it takes 0 < LO < HI, in Hz"
            )),
        };
    }
    match number(hz).filter(|hz| bands::NOMINAL.contains(hz)) {
        Some(hz) => Ok((Some(Band::Nominal(hz)), range)),
        None => {
            let names: Vec<String> = bands::NOMINAL.iter().map(ToString::to_string).collect();
            Err(format!(
                "`{hz}` is not a third-octave band in `{item}`; they are {} (Hz), and LO-HI is \
                 any other band",
                names.join(", ")
            ))
        }
    }
}

fn parse_descriptor(item: &str) -> Result<Descriptor, String> {
    let (name, parameter) = split_name(item);
    let range = |parameter: &str| parse_range(item, parameter);
    if let Some((_, descriptor)) = PLAIN.iter().find(|(plain, _)| *plain == name) {
        return match parameter {
            None => Ok(*descriptor),
            Some(_) => Err(format!("`{name}` takes no parameter, got `{item}`")),
        };
    }
    if let Some((_, of)) = STRETCHED.iter().find(|(stretched, _)| *stretched == name) {
        return Ok(of(parameter.map(range).transpose()?));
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
        ("t60", parameter) => {
            let (band, range) = parse_band(item, parameter)?;
            Ok(Descriptor::T60(band, range))
        }
        ("band" | "noise-band", parameter) => match parse_band(item, parameter)? {
            (Some(band), range) if name == "band" => Ok(Descriptor::Band(band, range)),
            (Some(band), range) => Ok(Descriptor::NoiseBand(band, range)),
            (None, _) => Err(format!(
                "`{name}` needs the band it reads, in Hz: a third octave (`{name}:1000`), any \
                 other (`{name}:2000-5000`), or `{name}s` for the third octaves from 100 Hz to \
                 10 kHz"
            )),
        },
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
/// output with one positive; weights without a BS.1770 loudness. What `pitch`
/// and `clarity` need depends on the pitch asked: [`check_pitch`].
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
        let end = descriptor.band().map(|band| bands::edges(band).1);
        if let Some(end) = end.filter(|end| *end > 0.5 * sr) {
            return Err(format!(
                "`{descriptor}`: the band ends at {end:.0} Hz, above half the sample rate ({sr} Hz)"
            ));
        }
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
            Descriptor::Pitch(range)
            | Descriptor::Clarity(range)
            | Descriptor::Noise(range)
            | Descriptor::NoiseBand(_, range)
            | Descriptor::Vibrato(range)
            | Descriptor::VibratoRate(range) => {
                if let Some(range) = range {
                    within(descriptor, range)?;
                }
            }
            Descriptor::Band(_, range)
            | Descriptor::T60(_, range)
            | Descriptor::Tremolo(range)
            | Descriptor::TremoloRate(range) => {
                let (from, to) = match range {
                    Some(range) => within(descriptor, range)?,
                    None => (0, window),
                };
                let needed = match descriptor {
                    Descriptor::T60(..) => T60_FRAMES * hop,
                    _ => descriptor.shortest(settings, &[], sr).unwrap_or(1),
                };
                if to - from < needed {
                    return Err(format!(
                        "`{descriptor}` covers {} samples; it needs {needed} at {sr} Hz",
                        to - from
                    ));
                }
            }
            Descriptor::Click(range) | Descriptor::ClickAt(range) => {
                if let Some(range) = range {
                    within(descriptor, range)?;
                }
                let needed = clicks::shortest(sr);
                if window < needed {
                    return Err(format!(
                        "`{descriptor}` compares a jump with 50 ms on each side: it needs a \
                         window of {needed} samples at {sr} Hz; it has {window}"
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

/// The fewest envelope frames a decay is read over.
const T60_FRAMES: usize = 10;

fn hop_samples(settings: &DescribeSettings, sr: f64) -> usize {
    seconds_to_samples(settings.hop_seconds, sr)
}

/// The envelope frames lying wholly within the samples `[from, to)`.
fn frames_within(from: usize, to: usize, hop: usize) -> std::ops::Range<usize> {
    from.div_ceil(hop)..to / hop
}

/// Checks the pitches `asked` over a run, in Hz with the frames of the window
/// each is asked for, against the descriptors that follow them, before it
/// renders. Call [`check`] first.
///
/// # Errors
/// No pitch from 20 Hz to 5 kHz within a descriptor's stretch, or a stretch too
/// short to compare one of them.
pub fn check_pitch(
    descriptors: &[Descriptor],
    asked: &[(std::ops::Range<usize>, f64)],
    window: usize,
    sr: f64,
) -> Result<(), String> {
    for descriptor in descriptors.iter().filter(|d| d.needs_pitch()) {
        let (from, to) = descriptor.range().map_or((0, window), |r| r.samples(sr));
        // a pitch asked outside its stretch is none of its own
        let within: Vec<f64> = asked
            .iter()
            .filter(|(frames, _)| frames.start.max(from) < frames.end.min(to))
            .map(|(_, hz)| *hz)
            .collect();
        let Some(shortest) = descriptor.shortest_pitched(&within, sr) else {
            return Err(format!(
                "`{descriptor}` follows a pitch asked from 20 Hz to 5 kHz; none is"
            ));
        };
        if to - from < shortest {
            return Err(format!(
                "`{descriptor}` covers {} samples; the lowest pitch asked needs {shortest}",
                to - from
            ));
        }
    }
    Ok(())
}

/// The window of a render, and what several descriptors read of it.
struct Window<'a> {
    channels: &'a [Vec<f64>],
    mid: Vec<f64>,
    /// The K-weighted power of every output, when a loudness is asked.
    power: Vec<f64>,
    /// How each sample jumps against those around it, when a click is asked.
    jumps: Vec<f64>,
    /// The pitch asked at each frame, Hz, when one is.
    asked: &'a [f64],
    settings: &'a DescribeSettings,
    sr: f64,
}

impl<'a> Window<'a> {
    fn new(
        channels: &'a [Vec<f64>],
        sr: f64,
        descriptors: &[Descriptor],
        settings: &'a DescribeSettings,
        asked: &'a [f64],
    ) -> Self {
        let weighted = descriptors.iter().any(|d| d.is_bs1770_loudness());
        Self {
            channels,
            mid: mid(channels),
            power: if weighted {
                bs1770::weighted_power(channels, sr, &settings.weights(channels.len()))
            } else {
                Vec::new()
            },
            jumps: if descriptors
                .iter()
                .any(|d| matches!(d, Descriptor::Click(_) | Descriptor::ClickAt(_)))
            {
                clicks::track(channels, sr)
            } else {
                Vec::new()
            },
            asked,
            settings,
            sr,
        }
    }

    /// `descriptor` on the samples `[from, to)` alone; `None` for one that
    /// describes the whole window ([`Self::whole`]).
    fn over(&self, descriptor: Descriptor, from: usize, to: usize) -> Option<f64> {
        let (sr, settings) = (self.sr, self.settings);
        let mid = &self.mid[from..to];
        let spl = settings.spl.unwrap_or(DEFAULT_SPL);
        let step = bs1770::step_samples(sr);
        let track = || pitch::track(mid, &self.asked[from..to], sr);
        let noise = |band| noise::split(mid, &self.asked[from..to], sr, band);
        let vibrato = || modulation::vibrato(mid, &self.asked[from..to], sr);
        Some(match descriptor {
            Descriptor::Loudness => db(loudest(&envelope(mid, hop_samples(settings, sr))).1),
            Descriptor::Centroid(_) => centroid(mid, sr, settings.fft),
            Descriptor::Roughness(_) => roughness(mid, sr, spl),
            Descriptor::Sharpness(_) => sharpness(mid, sr, spl),
            Descriptor::Pitch(_) => pitch::pitch(&track()),
            Descriptor::Clarity(_) => pitch::clarity(&track()),
            Descriptor::Band(band, _) => db(bands::power(mid, sr, band)),
            Descriptor::T60(band, _) => {
                let hop = hop_samples(settings, sr);
                match band {
                    Some(band) => bands::t60(&bands::filter(mid, sr, band), sr, hop),
                    None => bands::t60(mid, sr, hop),
                }
            }
            Descriptor::Click(_) => clicks::largest(&self.jumps[from..to]),
            Descriptor::ClickAt(_) => clicks::place(&self.jumps[from..to])
                .map_or(f64::NAN, |place| (from + place) as f64 / sr),
            Descriptor::Noise(_) => noise(None)
                .filter(|n| n.whole >= noise::SILENT)
                .map_or(f64::NAN, |n| db(n.noise / n.whole)),
            Descriptor::NoiseBand(band, _) => noise(Some(band)).map_or(f64::NAN, |n| db(n.noise)),
            Descriptor::Vibrato(_) => vibrato().depth,
            Descriptor::VibratoRate(_) => vibrato().rate,
            Descriptor::Tremolo(_) => modulation::tremolo(mid, sr).depth,
            Descriptor::TremoloRate(_) => modulation::tremolo(mid, sr).rate,
            Descriptor::Width(_) => width(&self.channels[0][from..to], &self.channels[1][from..to]),
            Descriptor::LufsMomentary => {
                bs1770::max_sliding(&self.power[from..to], bs1770::BLOCK_STEPS * step)
            }
            Descriptor::LufsShort => {
                bs1770::max_sliding(&self.power[from..to], bs1770::SHORT_TERM_STEPS * step)
            }
            Descriptor::SamplePeak => {
                let stretch: Vec<&[f64]> = self.channels.iter().map(|c| &c[from..to]).collect();
                bs1770::sample_peak(&stretch)
            }
            _ => return None,
        })
    }

    /// The descriptors of a whole note or programme.
    fn whole(&self, descriptor: Descriptor) -> f64 {
        let hop = hop_samples(self.settings, self.sr);
        let envelope = envelope(&self.mid, hop);
        let (peak_frame, peak) = loudest(&envelope);
        let seconds = |frames: usize| (frames * hop) as f64 / self.sr;
        match descriptor {
            Descriptor::Lufs => bs1770::integrated(&self.power, self.sr),
            Descriptor::Lra => bs1770::loudness_range(&self.power, self.sr),
            Descriptor::TruePeak => bs1770::true_peak(self.channels, self.sr),
            // the envelope's times and levels are against its loudest frame
            _ if peak <= 0.0 => f64::NAN,
            Descriptor::Attack => {
                let frame = envelope.iter().position(|e| *e >= 0.81 * peak);
                frame.map_or(f64::NAN, seconds)
            }
            Descriptor::Decay(fall) => {
                let floor = peak * 10f64.powf(-fall / 10.0);
                envelope[peak_frame..]
                    .iter()
                    .position(|e| *e <= floor)
                    .map_or(f64::NAN, seconds)
            }
            Descriptor::Sustain(range) => {
                let (from, to) = range.samples(self.sr);
                let frames = frames_within(from, to, hop);
                let count = frames.len() as f64;
                db(envelope[frames].iter().sum::<f64>() / count) - db(peak)
            }
            // every other one is read by `over`
            _ => f64::NAN,
        }
    }
}

/// The values of `descriptors` on the window `channels` (one `Vec` per
/// output, all of one length) at `sr`, in their order; `asked` is the pitch
/// asked at each frame of the window, Hz, empty when no descriptor needs one.
/// Call [`check`] and [`check_pitch`] first: this assumes what they verified.
#[must_use]
pub fn describe(
    channels: &[Vec<f64>],
    sr: f64,
    descriptors: &[Descriptor],
    settings: &DescribeSettings,
    asked: &[f64],
) -> Vec<f64> {
    let window = Window::new(channels, sr, descriptors, settings, asked);
    descriptors
        .iter()
        .map(|descriptor| {
            let (from, to) = descriptor
                .range()
                .map_or((0, window.mid.len()), |r| r.samples(sr));
            window
                .over(*descriptor, from, to)
                .unwrap_or_else(|| window.whole(*descriptor))
        })
        .collect()
}

/// A descriptor on the consecutive stretches of `--describe-every`.
#[derive(Debug, Clone, PartialEq)]
pub struct Followed {
    pub descriptor: Descriptor,
    /// Its value on each stretch; `None` outside the `A..B` it is given.
    pub values: Vec<Option<f64>>,
}

impl Followed {
    /// The smallest and the largest value, each with the first stretch that
    /// has it, within 1e-6: what a constant sound differs by is rounding, and
    /// says nothing of when. `None` when no value is a number.
    #[must_use]
    pub fn extremes(&self) -> Option<[(usize, f64); 2]> {
        let numbers = || {
            let values = self.values.iter().enumerate();
            values.filter_map(|(k, v)| Some((k, v.filter(|v| !v.is_nan())?)))
        };
        let first = |extreme: f64| {
            numbers()
                .find(|(_, v)| *v == extreme || (v - extreme).abs() <= 1e-6)
                .map(|(k, _)| (k, extreme))
        };
        let least = numbers().map(|(_, v)| v).reduce(f64::min)?;
        let most = numbers().map(|(_, v)| v).reduce(f64::max)?;
        Some([first(least)?, first(most)?])
    }

    /// On how many of its stretches it has no value.
    #[must_use]
    pub fn missing(&self) -> usize {
        self.values.iter().flatten().filter(|v| v.is_nan()).count()
    }
}

/// The samples of the stretch `k` of `every` seconds.
fn stretch(k: usize, every: f64, sr: f64) -> (usize, usize) {
    let at = |k: usize| seconds_to_samples(k as f64 * every, sr);
    (at(k), at(k + 1))
}

/// How many whole stretches of `every` seconds `window` samples hold.
#[must_use]
pub fn stretches(window: usize, every: f64, sr: f64) -> usize {
    let mut count = (window as f64 / (every * sr)) as usize + 1;
    while count > 0 && stretch(count - 1, every, sr).1 > window {
        count -= 1;
    }
    count
}

/// Checks that `descriptors` can be followed every `every` seconds over a
/// window of `window` samples, before it renders. Call [`check`] first.
///
/// # Errors
/// A duration that is not positive, is shorter than a sample or longer than
/// the window, no descriptor that can be followed, or one whose own `A..B`
/// holds no whole stretch.
pub fn check_every(
    descriptors: &[Descriptor],
    every: f64,
    window: usize,
    sr: f64,
) -> Result<(), String> {
    if !(every.is_finite() && every > 0.0) {
        return Err("--describe-every must be a positive number of seconds".to_owned());
    }
    if every * sr < 1.0 {
        return Err(format!(
            "--describe-every {every} is shorter than one sample at {sr} Hz"
        ));
    }
    let count = stretches(window, every, sr);
    if count == 0 {
        return Err(format!(
            "--describe-every {every} is longer than the window of {} s ({window} frames)",
            window as f64 / sr
        ));
    }
    let mut followed = descriptors.iter().filter(|d| d.is_followed()).peekable();
    if followed.peek().is_none() {
        return Err(
            "--describe-every follows every descriptor but attack, decay, t60, sustain, lufs, \
             lra and true-peak; no other is asked"
                .to_owned(),
        );
    }
    for descriptor in followed {
        let Some(range) = descriptor.range() else {
            continue;
        };
        let (from, to) = range.samples(sr);
        if !(0..count).any(|k| holds((from, to), stretch(k, every, sr))) {
            return Err(format!(
                "`{descriptor}` holds no whole stretch of --describe-every {every}"
            ));
        }
    }
    Ok(())
}

/// Whether the samples `inner` lie within `outer`.
fn holds(outer: (usize, usize), inner: (usize, usize)) -> bool {
    outer.0 <= inner.0 && inner.1 <= outer.1
}

/// Those of `descriptors` that can be followed, on each stretch of `every`
/// seconds of the window; the other arguments are those of [`describe`]. Call
/// [`check_every`] first.
#[must_use]
pub fn follow(
    channels: &[Vec<f64>],
    sr: f64,
    descriptors: &[Descriptor],
    settings: &DescribeSettings,
    asked: &[f64],
    every: f64,
) -> Vec<Followed> {
    let window = Window::new(channels, sr, descriptors, settings, asked);
    let whole = (0, window.mid.len());
    let count = stretches(whole.1, every, sr);
    descriptors
        .iter()
        .filter_map(|&descriptor| {
            let bounds = descriptor.range().map_or(whole, |r| r.samples(sr));
            let asked = asked.get(bounds.0..bounds.1).unwrap_or(&[]);
            let shortest = descriptor.shortest(settings, asked, sr)?;
            let values = (0..count)
                .map(|k| {
                    let (from, to) = stretch(k, every, sr);
                    if !holds(bounds, (from, to)) {
                        return None;
                    }
                    let missing = shortest.saturating_sub(to - from);
                    let start = from
                        .saturating_sub(missing / 2)
                        .min(bounds.1.saturating_sub(shortest.max(to - from)))
                        .max(bounds.0);
                    let end = (start + shortest.max(to - from)).min(bounds.1);
                    window.over(descriptor, start, end)
                })
                .collect();
            Some(Followed { descriptor, values })
        })
        .collect()
}

/// The first largest frame of an envelope, and its energy.
fn loudest(envelope: &[f64]) -> (usize, f64) {
    envelope.iter().enumerate().fold(
        (0, 0.0),
        |best, (k, e)| if *e > best.1 { (k, *e) } else { best },
    )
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

/// Whether the outputs cancel in their mean: the energy of the mid is more than
/// 60 dB below that of the strongest output, and says nothing of the sound.
#[must_use]
pub fn mid_cancels(channels: &[Vec<f64>]) -> bool {
    let energy = |signal: &[f64]| signal.iter().map(|x| x * x).sum::<f64>();
    let strongest = channels.iter().map(|c| energy(c)).fold(0.0, f64::max);
    channels.len() > 1 && energy(&mid(channels)) < 1e-6 * strongest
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
        describe(channels, SR, &[descriptor], &settings, &[])[0]
    }

    #[test]
    fn canonical_names_round_trip() {
        let list = parse_descriptors(
            "loudness, attack,decay,decay:60,sustain:0.8..1,centroid,centroid:0.05..1,width:0..1,\
             roughness,roughness:0.2..1,sharpness,sharpness:0..0.5,band:31.5,band:1000:0..1,\
             t60,t60:0..1,t60:500,t60:500:0..1,click,click-at:0.1..0.2,noise,noise-band:12500,\
             vibrato,vibrato-rate:0..1,tremolo,tremolo-rate,band:2000-5000:0..1,noise-band:31.5-100,\
             t60:1e2-1e3,t60:200.5-300:0..1",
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
                "sharpness:0..0.5",
                "band:31.5",
                "band:1000:0..1",
                "t60",
                "t60:0..1",
                "t60:500",
                "t60:500:0..1",
                "click",
                "click-at:0.1..0.2",
                "noise",
                "noise-band:12500",
                "vibrato",
                "vibrato-rate:0..1",
                "tremolo",
                "tremolo-rate",
                "band:2000-5000:0..1",
                "noise-band:31.5-100",
                "t60:100-1000",
                "t60:200.5-300:0..1"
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
            "band",
            "band:0..1",
            "band:1050",
            "band:1000:",
            "band:900",
            "band:0-100",
            "band:-100-200",
            "band:200-100",
            "band:100-100",
            "band:100-",
            "band:100-inf",
            "band:100-200-300",
            "band:100-200,band:1e2-2e2",
            "t60-bands:1000",
            "t60:1000:2",
            "t60:inf",
            "noise-band",
            "noise:1000",
            "bands:1000",
            "bands,band:1000",
            "click:0.1",
        ] {
            assert!(parse_descriptors(text).is_err(), "`{text}` accepted");
        }
    }

    #[test]
    fn a_name_stands_for_a_descriptor_per_band() {
        for (short, first, last) in [
            ("bands:0..1", "band:100:0..1", "band:10000:0..1"),
            ("t60-bands", "t60:100", "t60:10000"),
            ("noise-bands", "noise-band:100", "noise-band:10000"),
        ] {
            let list = parse_descriptors(short).unwrap();
            assert_eq!(list.len(), 21);
            assert_eq!(list[0].to_string(), first);
            assert_eq!(list[20].to_string(), last);
        }
    }

    #[test]
    fn what_the_new_descriptors_need_is_checked_before_a_render() {
        let refusal = |list: &str, window: usize, sr: f64| {
            let settings = DescribeSettings::default();
            check(&parse_descriptors(list).unwrap(), &settings, 1, window, sr).unwrap_err()
        };
        assert!(refusal("band:16000", 96_000, 32_000.0).contains("half the sample rate"));
        assert!(refusal("noise-band:16000", 96_000, 32_000.0).contains("half the sample rate"));
        assert!(refusal("band:100", 4096, 48_000.0).contains("16384"));
        assert!(refusal("band:1000-24001", 96_000, 48_000.0).contains("24001"));
        assert!(refusal("band:100-10000", 4096, 48_000.0).contains("8192"));
        assert!(refusal("tremolo:0..0.5", 48_000, 48_000.0).contains("24960"));
        assert!(refusal("t60:0..0.05", 48_000, 48_000.0).contains("4800"));
        assert!(refusal("click", 4799, 48_000.0).contains("4800"));
        assert!(refusal("vibrato:0..2", 48_000, 48_000.0).contains("beyond"));
        // half a second and one window of the pitch
        let check = |list: &str, asked: &[(std::ops::Range<usize>, f64)]| {
            check_pitch(&parse_descriptors(list).unwrap(), asked, 24_000, 48_000.0)
        };
        assert!(check("vibrato", &[(0..24_000, 440.0)]).is_err());
        assert!(check("noise", &[(0..24_000, 440.0)]).is_ok());
        assert!(check("noise", &[(0..24_000, 20.0)]).is_err());
        assert!(check("noise-band:100", &[(0..24_000, 440.0)]).is_ok());
        assert!(check("noise-band:50", &[(0..24_000, 440.0)]).is_err());
    }

    #[test]
    fn a_constant_holds_no_noise_to_compare() {
        let list = parse_descriptors("noise,noise-band:1000").unwrap();
        let settings = DescribeSettings::default();
        let got = describe(&[vec![0.5; 32_000]], SR, &list, &settings, &[440.0; 32_000]);
        assert!(got[0].is_nan() && got[1] < -250.0, "{got:?}");
    }

    #[test]
    fn a_click_is_followed_in_time_and_on_a_stretch() {
        let mut x = sine(32_000, 440.0, 0.5);
        x[10_000] += 0.1;
        x[25_000] += 0.3;
        let list = parse_descriptors("click,click-at,click-at:0.1..0.5").unwrap();
        let settings = DescribeSettings::default();
        let got = describe(&[x.clone()], SR, &list, &settings, &[]);
        assert!(got[0] > 20.0);
        assert_eq!(got[1..], [25_000.0 / SR, 10_000.0 / SR]);
        let every = follow(&[x], SR, &list, &settings, &[], 0.25);
        let at: Vec<f64> = every[1].values.iter().map(|v| v.unwrap()).collect();
        assert!(at[0].is_nan() && at[2].is_nan());
        assert_eq!([at[1], at[3]], [10_000.0 / SR, 25_000.0 / SR]);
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
    fn the_mid_of_opposite_outputs_cancels() {
        let left = sine(4096, 1000.0, 0.5);
        let scaled = |by: f64| left.iter().map(|x| by * x).collect::<Vec<f64>>();
        assert!(mid_cancels(&[left.clone(), scaled(-1.0)]));
        // 1e-3 of the amplitude left is 60 dB down: the mid is (1 - by) / 2
        assert!(mid_cancels(&[left.clone(), scaled(-0.9981)]));
        assert!(!mid_cancels(&[left.clone(), scaled(-0.9979)]));
        assert!(!mid_cancels(&[left.clone(), scaled(0.0)]));
        assert!(!mid_cancels(std::slice::from_ref(&left)));
        // nothing to cancel
        assert!(!mid_cancels(&[scaled(0.0), scaled(0.0)]));
    }

    #[test]
    fn what_reads_every_output_does_not_read_the_mid() {
        let mid = "loudness,attack,decay,sustain:0..1,centroid,roughness,sharpness,pitch,clarity,\
                   band:1000,t60,t60:125,noise,noise-band:1000,vibrato,vibrato-rate,tremolo,\
                   tremolo-rate";
        let all = "width,click,click-at,lufs,lufs-momentary,lufs-short,lra,sample-peak,true-peak";
        let read = |list| parse_descriptors(list).unwrap().into_iter();
        assert!(read(mid).all(Descriptor::reads_the_mid));
        assert!(!read(all).any(Descriptor::reads_the_mid));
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
        let first = describe(&channels, SR, &[Descriptor::Lufs], &settings, &[])[0];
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
        let read = describe(std::slice::from_ref(&x), SR, &[rough], &quieter, &[])[0];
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

    /// `every` on `channels`, checked as the binary checks it.
    fn followed(channels: &[Vec<f64>], list: &str, asked: f64, every: f64) -> Vec<Followed> {
        let settings = DescribeSettings::default();
        let list = parse_descriptors(list).unwrap();
        let window = channels[0].len();
        check(&list, &settings, channels.len(), window, SR).unwrap();
        check_pitch(&list, &[(0..window, asked)], window, SR).unwrap();
        check_every(&list, every, window, SR).unwrap();
        let asked = vec![asked; window];
        follow(channels, SR, &list, &settings, &asked, every)
    }

    #[test]
    fn what_changes_is_seen_on_its_stretch() {
        // 440 Hz, 60 cents flat and half as loud from 0.4 to 0.5 s
        let mut phase = 0.0_f64;
        let x: Vec<f64> = (0..32_000)
            .map(|i| {
                let low = (12_800..16_000).contains(&i);
                phase += 440.0 * if low { (-0.05f64).exp2() } else { 1.0 } / SR;
                (std::f64::consts::TAU * phase).sin() * if low { 0.25 } else { 0.5 }
            })
            .collect();
        let all = followed(
            &[x],
            "pitch,clarity,loudness,sample-peak,attack",
            440.0,
            0.05,
        );
        // attack is a whole note's
        assert_eq!(all.len(), 4);
        assert!(all.iter().all(|f| f.values.len() == 20));
        let [least, most] = all[0].extremes().unwrap();
        assert!(least.0 == 8 && (least.1 + 60.0).abs() < 1.0, "{least:?}");
        assert!(most.1.abs() < 1.0, "{most:?}");
        for f in &all[2..] {
            let [least, most] = f.extremes().unwrap();
            assert!((8..10).contains(&least.0) && most.0 != 8, "{f:?}");
            assert!((most.1 - least.1 - 6.0206).abs() < 0.1, "{f:?}");
        }
    }

    #[test]
    fn a_stretch_is_read_alone_or_over_the_shortest_that_can_be() {
        let settings = DescribeSettings::default();
        let x: Vec<f64> = (0..32_000)
            .map(|i| (f64::from(i) * f64::from(i) * 1e-5).sin())
            .collect();
        let read = |list: &str, every: f64| followed(std::slice::from_ref(&x), list, 440.0, every);
        let alone = |d: Descriptor, from: usize, to: usize| {
            describe(&[x[from..to].to_vec()], SR, &[d], &settings, &[])[0]
        };
        // 0.1 s is 3200 samples, more than a transform
        let centroid = Descriptor::Centroid(None);
        let values = &read("centroid", 0.1)[0].values;
        assert_eq!(values.len(), 10);
        for (k, v) in values.iter().enumerate() {
            assert_eq!(*v, Some(alone(centroid, k * 3200, (k + 1) * 3200)));
        }
        // 0.01 s is 320: 2048 around it, moved within the window at its ends
        let values = &read("centroid", 0.01)[0].values;
        assert_eq!(values.len(), 100);
        assert_eq!(values[0], Some(alone(centroid, 0, 2048)));
        assert_eq!(
            values[50],
            Some(alone(centroid, 16_000 - 864, 16_000 + 1184))
        );
        assert_eq!(values[99], Some(alone(centroid, 32_000 - 2048, 32_000)));
        // and within its own stretch, outside which it has no value
        let values = &read("centroid:0.2..0.4", 0.01)[0].values;
        assert_eq!(values.iter().flatten().count(), 20);
        assert_eq!((values[19], values[40]), (None, None));
        assert_eq!(values[20], Some(alone(centroid, 6400, 8448)));
        assert_eq!(values[39], Some(alone(centroid, 12_800 - 2048, 12_800)));
    }

    #[test]
    fn stretches_are_whole_and_need_no_exact_division() {
        assert_eq!(stretches(32_000, 0.05, SR), 20);
        assert_eq!(stretches(31_999, 0.05, SR), 19);
        assert_eq!(stretches(44_100, 0.1, 44_100.0), 10);
        assert_eq!(stretches(100, 0.05, SR), 0);
        // 0.7 / 0.1 is 6.999...
        assert_eq!(stretches(33_600, 0.1, 48_000.0), 7);
    }

    #[test]
    fn extremes_leave_out_what_is_no_number() {
        let followed = |values: Vec<Option<f64>>| Followed {
            descriptor: Descriptor::Loudness,
            values,
        };
        let f = followed(vec![None, Some(f64::NAN), Some(2.0), Some(-1.0), Some(2.0)]);
        assert_eq!(f.extremes(), Some([(3, -1.0), (2, 2.0)]));
        assert_eq!(f.missing(), 1);
        assert_eq!(followed(vec![None, Some(f64::NAN)]).extremes(), None);
        // the first of values that rounding alone tells apart
        let f = followed(vec![Some(1.0 + 1e-12), Some(1.0), Some(1.0 + 2e-12)]);
        assert_eq!(f.extremes(), Some([(0, 1.0), (0, 1.0 + 2e-12)]));
        let silent = f64::NEG_INFINITY;
        let f = followed(vec![Some(-3.0), Some(silent), Some(silent)]);
        assert_eq!(f.extremes(), Some([(1, silent), (0, -3.0)]));
    }

    #[test]
    fn refuses_what_cannot_be_followed() {
        let every = |list: &str, every: f64| {
            check_every(&parse_descriptors(list).unwrap(), every, 32_000, SR)
        };
        assert!(every("loudness,attack", 0.05).is_ok());
        for (list, seconds) in [
            ("attack,decay,lufs,true-peak", 0.05),
            ("loudness", 0.0),
            ("loudness", f64::NAN),
            ("loudness", 1e-6),
            ("loudness", 1.5),
            ("centroid:0.21..0.29", 0.1),
        ] {
            assert!(every(list, seconds).is_err(), "{list} {seconds}");
        }
        let pitch = parse_descriptors("pitch:0.1..0.15").unwrap();
        // 0.1..0.15 s is 3200..4800
        let checked =
            |asked: &[(std::ops::Range<usize>, f64)]| check_pitch(&pitch, asked, 32_000, SR);
        assert!(checked(&[(0..32_000, 440.0)]).is_ok());
        assert!(checked(&[(0..4000, 440.0), (4000..32_000, 41.0)]).is_err());
        assert!(checked(&[(0..32_000, 0.0), (0..32_000, 1.0)]).is_err());
        assert!(checked(&[]).is_err());
        // what is asked before and after its stretch does not count
        let around = [(0..3200, 41.0), (3200..4800, 440.0), (4800..32_000, 41.0)];
        assert!(checked(&around).is_ok());
        assert!(checked(&[(0..3200, 440.0), (4800..32_000, 440.0)]).is_err());
    }
}
