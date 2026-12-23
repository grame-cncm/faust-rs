//! The pitch a render plays against the one it is asked: `--describe pitch`,
//! `--describe clarity`.
//!
//! # Definition
//! Every 5 ms from the start of a stretch, a window of `max(18 ms, 2.2
//! periods)` is compared with the sound `k` periods later, `k` periods lasting
//! at least 2.5 ms (one below 400 Hz, five at most). The comparison is the
//! normalised square difference of McLeod & Wyvill (*A smarter way to find
//! pitch*, ICMC 2005), the means removed:
//!
//! `d(lag) = 1 - 2 cov(x, x_lag) / (var(x) + var(x_lag))`
//!
//! 0 when the sound repeats exactly, 1 when the two have nothing in common. A
//! noise `N` dB under a periodic sound reads `1 / (1 + 10^(N/10))`: 0.09 at
//! 10 dB, 0.24 at 5 dB. (A period of few samples reads a little high, up to 0.05
//! at 4 kHz and 44.1 kHz: the bottom of its dip falls between two of them.)
//!
//! - The **pitch** is the lag of the deepest dip of `d` within 120 cents of the
//!   period asked, interpolated by a parabola, in cents from the pitch asked at
//!   the middle of what is compared. A sound an octave above repeats at that
//!   period too: when `1/2`, `1/3` or `1/5` of the period does as well, within
//!   0.02, the sound plays that harmonic and its cents say so (+1200, ...).
//! - Its **clarity** is `1 - d` there, 0 when no dip is found: a noise, a
//!   silence between two sounds, or a pitch more than 120 cents away.
//!
//! What cannot be compared is left out, and counts for nothing: a window
//! below -120 dBFS, one asked no pitch from 20 Hz to 5 kHz, and one within which
//! the pitch asked moves by more than 50 cents (two notes would be mixed).
//!
//! Over a stretch, `pitch` is the median of the cents of the windows whose
//! clarity is at least 0.8, `clarity` the mean over all of them.
//!
//! This is the measure of `faustcheck`'s suite `pitch` (`metrics.pitch_near`),
//! which judges it; here the window follows the pitch asked where it starts.

/// Seconds between two windows.
pub(crate) const HOP_SECONDS: f64 = 0.005;
/// The pitches that are followed, Hz.
const RANGE: std::ops::RangeInclusive<f64> = 20.0..=5000.0;
/// How far from the pitch asked the one played is searched, cents.
const SPAN: f64 = 120.0;
/// The shortest window, seconds.
const WINDOW_SECONDS: f64 = 0.018;
/// And in periods.
const WINDOW_PERIODS: f64 = 2.2;
/// The shortest lag, seconds, which gives a high note its resolution.
const LAG_SECONDS: f64 = 0.0025;
/// The harmonics a sound that repeats sooner may play.
const HARMONICS: [u32; 3] = [2, 3, 5];
/// The most the pitch asked may move within a window, cents.
const STEADY: f64 = 50.0;
/// The variance under which a window is silent (-120 dBFS).
const SILENT: f64 = 1e-12;
/// The clarity from which a pitch is one.
pub(crate) const CLEAR: f64 = 0.8;

/// One window's pitch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PitchFrame {
    /// Its first sample.
    pub(crate) start: usize,
    /// Cents from the pitch asked; `NaN` when no dip is found.
    pub(crate) cents: f64,
    /// 1 for a periodic sound, 0 for one that does not repeat.
    pub(crate) clarity: f64,
}

impl PitchFrame {
    /// Whether it has a clear pitch around the one asked, no harmonic of it.
    pub(crate) fn is_near(&self) -> bool {
        self.clarity >= CLEAR && self.cents.abs() <= SPAN
    }
}

/// `cents` as a ratio of frequencies.
pub(crate) fn ratio(cents: f64) -> f64 {
    (cents / 1200.0).exp2()
}

/// Whether a pitch asked is followed.
pub(crate) fn is_followed(hz: f64) -> bool {
    RANGE.contains(&hz)
}

/// Whether the pitches `asked` stay within 50 cents of the first.
pub(crate) fn is_steady(asked: &[f64]) -> bool {
    let steady = ratio(STEADY);
    let first = asked.first().copied().unwrap_or(f64::NAN);
    asked
        .iter()
        .all(|hz| hz / first <= steady && first / hz <= steady)
}

/// What a window at the pitch `asked` compares.
#[derive(Debug, Clone, Copy)]
struct Shape {
    periods: f64,
    width: usize,
    /// The samples it reads, the longest lag included.
    reach: usize,
}

impl Shape {
    fn of(asked: f64, sr: f64) -> Self {
        let periods = (LAG_SECONDS * asked).ceil().clamp(1.0, 5.0);
        let width = (WINDOW_SECONDS.max(WINDOW_PERIODS / asked) * sr).round() as usize;
        let longest = ((periods + 0.5) * sr / asked * ratio(SPAN)) as usize + 3;
        Self {
            periods,
            width,
            reach: width + longest,
        }
    }
}

/// The fewest samples a stretch needs for one window of every pitch of
/// `asked`; `None` when none of them is followed.
pub(crate) fn shortest(asked: &[f64], sr: f64) -> Option<usize> {
    asked
        .iter()
        .filter(|hz| RANGE.contains(hz))
        .map(|hz| Shape::of(*hz, sr).reach)
        .max()
}

/// The seconds a window at the pitch `asked` lasts, and those between the two
/// sounds it compares.
pub(crate) fn spans(asked: f64, sr: f64) -> (f64, f64) {
    let shape = Shape::of(asked, sr);
    (shape.width as f64 / sr, shape.periods / asked)
}

/// The pitch played in the middle of `signal`, Hz: that of the window there, or
/// the one asked when it has no clear one around it.
pub(crate) fn at_the_middle(signal: &[f64], asked: &[f64], sr: f64) -> f64 {
    let half = signal.len() / 2;
    let Shape {
        periods,
        width,
        reach,
    } = Shape::of(asked[half], sr);
    let start = signal.len().saturating_sub(reach) / 2;
    // what `window` counts its cents from
    let first = asked[start];
    let want = start + (width + (periods * sr / first) as usize) / 2;
    window(&signal[start..], &asked[start..], sr, start)
        .filter(PitchFrame::is_near)
        .map_or(asked[half], |frame| asked[want] * ratio(frame.cents))
}

/// The normalised difference of `x[..width]` and `x[lag..lag + width]`.
fn difference(x: &[f64], width: usize, lag: usize) -> f64 {
    let (a, b) = (&x[..width], &x[lag..lag + width]);
    let n = width as f64;
    let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (p, q) in a.iter().zip(b) {
        sa += p;
        sb += q;
        saa += p * p;
        sbb += q * q;
        sab += p * q;
    }
    let spread = (saa - sa * sa / n) + (sbb - sb * sb / n);
    if spread > f64::MIN_POSITIVE {
        1.0 - 2.0 * (sab - sa * sb / n) / spread
    } else {
        1.0
    }
}

/// The variance of `x`.
fn variance(x: &[f64]) -> f64 {
    let n = x.len() as f64;
    let mean = x.iter().sum::<f64>() / n;
    x.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / n
}

/// The pitch of `signal`, every 5 ms, against `asked`: the pitch asked at each
/// of its samples, Hz. The windows left out are not in the result.
pub(crate) fn track(signal: &[f64], asked: &[f64], sr: f64) -> Vec<PitchFrame> {
    let hop = ((HOP_SECONDS * sr).round() as usize).max(1);
    (0..signal.len())
        .step_by(hop)
        .filter_map(|start| window(&signal[start..], &asked[start..], sr, start))
        .collect()
}

/// The window at the start of `x`; `None` when it is left out.
fn window(x: &[f64], asked: &[f64], sr: f64, start: usize) -> Option<PitchFrame> {
    let first = *asked.first()?;
    if !RANGE.contains(&first) {
        return None;
    }
    let Shape {
        periods,
        width,
        reach,
    } = Shape::of(first, sr);
    if x.len() < reach {
        return None;
    }
    let compared = width + (periods * sr / first) as usize;
    if !is_steady(&asked[..compared]) {
        return None;
    }
    if variance(&x[..width]) < SILENT {
        return None;
    }
    let want = asked[compared / 2];
    let around = periods * sr / want;
    let span = ratio(SPAN);
    let low = ((around / span) as usize).saturating_sub(1).max(1);
    let high = (((around * span) as usize) + 2).min(x.len() - width);
    let d: Vec<f64> = (low..=high).map(|lag| difference(x, width, lag)).collect();
    let deepest = (1..d.len().saturating_sub(1))
        .filter(|&i| {
            let lag = (low + i) as f64;
            lag >= around / span && lag <= around * span && d[i] <= d[i - 1] && d[i] <= d[i + 1]
        })
        .min_by(|&i, &j| d[i].total_cmp(&d[j]));
    let Some(i) = deepest else {
        return Some(PitchFrame {
            start,
            cents: f64::NAN,
            clarity: 0.0,
        });
    };
    let (a, b, c) = (d[i - 1], d[i], d[i + 1]);
    let curve = a - 2.0 * b + c;
    let offset = if curve > 1e-15 {
        0.5 * (a - c) / curve
    } else {
        0.0
    };
    let least = (b - 0.25 * (a - c) * offset).max(0.0);
    let period = ((low + i) as f64 + offset) / periods;
    let mut cents = 1200.0 * (sr / period / want).log2();
    for k in HARMONICS {
        let lag = (periods + 1.0 / f64::from(k)) * period;
        let near = lag.round() as usize;
        if near + 1 + width > x.len() {
            continue;
        }
        let [a, b, c] = [near - 1, near, near + 1].map(|lag| difference(x, width, lag));
        let t = lag - near as f64;
        let value = b + 0.5 * t * (c - a) + 0.5 * t * t * (a - 2.0 * b + c);
        if value < least + 0.02 {
            cents += 1200.0 * f64::from(k).log2();
            break;
        }
    }
    Some(PitchFrame {
        start,
        cents,
        clarity: (1.0 - least).clamp(0.0, 1.0),
    })
}

/// The median of the cents of the windows that have a clear pitch; `NaN`
/// without one.
pub(crate) fn pitch(frames: &[PitchFrame]) -> f64 {
    median(
        frames
            .iter()
            .filter(|f| f.clarity >= CLEAR && f.cents.is_finite())
            .map(|f| f.cents)
            .collect(),
    )
}

/// The mean clarity; `NaN` when every window is left out.
pub(crate) fn clarity(frames: &[PitchFrame]) -> f64 {
    frames.iter().map(|f| f.clarity).sum::<f64>() / frames.len() as f64
}

/// The median of `values`, the mean of the middle two of an even number;
/// `NaN` for none.
pub(crate) fn median(mut values: Vec<f64>) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) && values[middle - 1] != values[middle] {
        0.5 * (values[middle - 1] + values[middle])
    } else {
        values[middle]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    /// A band-limited sawtooth-like tone, its frequency given at each sample.
    fn tone(hz: impl Fn(f64) -> f64, seconds: f64, sr: f64) -> Vec<f64> {
        let mut phase = 0.0_f64;
        (0..(seconds * sr) as usize)
            .map(|i| {
                let f = hz(i as f64 / sr);
                phase = (phase + f / sr).fract();
                (1..=20)
                    .take_while(|k| f64::from(*k) * f < 0.45 * sr)
                    .map(|k| (std::f64::consts::TAU * f64::from(k) * phase).sin() / f64::from(k))
                    .sum::<f64>()
                    * 0.2
            })
            .collect()
    }

    fn noise(n: usize) -> Vec<f64> {
        let mut state = 12_345_u32;
        (0..n)
            .map(|_| {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                f64::from(state) / f64::from(u32::MAX) * 2.0 - 1.0
            })
            .collect()
    }

    fn against(signal: &[f64], hz: f64, sr: f64) -> (f64, f64) {
        let frames = track(signal, &vec![hz; signal.len()], sr);
        (pitch(&frames), clarity(&frames))
    }

    #[test]
    fn a_tone_is_as_far_as_it_is_detuned() {
        for sr in [44_100.0, 48_000.0, 192_000.0] {
            for hz in [41.2, 110.0, 440.0, 1760.0, 4186.0] {
                for off in [-94.0, -10.0, 0.0, 3.0, 60.0] {
                    let x = tone(|_| hz * ratio(off), 0.2, sr);
                    let (cents, clear) = against(&x, hz, sr);
                    assert!((cents - off).abs() < 2.0, "{hz} Hz {off} at {sr}: {cents}");
                    // the parabola reads a dip of few samples a little high
                    let least = if sr / hz < 30.0 { 0.95 } else { 0.99 };
                    assert!(clear > least, "{hz} Hz {off} at {sr}: {clear}");
                }
            }
        }
    }

    #[test]
    fn an_octave_above_says_so_and_an_octave_below_has_no_clear_pitch() {
        let (cents, _) = against(&tone(|_| 440.0, 0.2, SR), 220.0, SR);
        assert!((cents - 1200.0).abs() < 2.0, "{cents}");
        let (cents, clear) = against(&tone(|_| 110.0, 0.2, SR), 220.0, SR);
        assert!(cents.is_nan() && clear < CLEAR, "{cents} {clear}");
    }

    #[test]
    fn noise_has_no_clear_pitch_and_silence_is_left_out() {
        let (cents, clear) = against(&noise(24_000), 440.0, SR);
        assert!(cents.is_nan() && clear < 0.4, "{cents} {clear}");
        let (cents, clear) = against(&vec![0.0; 24_000], 440.0, SR);
        assert!(cents.is_nan() && clear.is_nan());
        // a constant is a silence, not a period
        let (cents, clear) = against(&vec![0.5; 24_000], 440.0, SR);
        assert!(cents.is_nan() && clear.is_nan());
    }

    #[test]
    fn clarity_is_the_share_of_what_repeats() {
        let x = tone(|_| 440.0, 0.5, SR);
        let n = noise(x.len());
        let (px, pn) = (variance(&x), variance(&n));
        for below in [5.0, 10.0, 20.0_f64] {
            let gain = (px / pn / 10f64.powf(below / 10.0)).sqrt();
            let mixed: Vec<f64> = x.iter().zip(&n).map(|(a, b)| a + gain * b).collect();
            let (cents, clear) = against(&mixed, 440.0, SR);
            let expected = 1.0 - 1.0 / (1.0 + 10f64.powf(below / 10.0));
            assert!(
                (clear - expected).abs() < 0.03,
                "{below} dB: {clear} {expected}"
            );
            if clear >= CLEAR {
                assert!(cents.abs() < 5.0, "{below} dB: {cents}");
            }
        }
    }

    #[test]
    fn a_dive_is_seen_when_it_happens_and_a_vibrato_in_full() {
        // 60 cents down from 0.3 to 0.38 s
        let dive = |t: f64| if (0.3..0.38).contains(&t) { -60.0 } else { 0.0 };
        let x = tone(|t| 440.0 * ratio(dive(t)), 0.6, SR);
        let frames = track(&x, &vec![440.0; x.len()], SR);
        for f in &frames {
            let t = f.start as f64 / SR;
            if (0.3..0.355).contains(&t) {
                assert!((f.cents + 60.0).abs() < 3.0, "{t}: {}", f.cents);
            } else if !(0.275..0.385).contains(&t) {
                assert!(f.cents.abs() < 2.0, "{t}: {}", f.cents);
            }
        }
        let x = tone(
            |t| 440.0 * ratio(30.0 * (std::f64::consts::TAU * 5.0 * t).sin()),
            1.0,
            SR,
        );
        let frames = track(&x, &vec![440.0; x.len()], SR);
        let highest = frames.iter().map(|f| f.cents).fold(f64::MIN, f64::max);
        assert!((highest - 30.0).abs() < 3.0, "{highest}");
    }

    #[test]
    fn a_change_of_the_pitch_asked_mixes_no_two_notes() {
        let hz = |t: f64| if t < 0.3 { 220.0 } else { 330.0 };
        let x = tone(hz, 0.6, SR);
        let asked: Vec<f64> = (0..x.len()).map(|i| hz(i as f64 / SR)).collect();
        let frames = track(&x, &asked, SR);
        assert!(
            frames
                .iter()
                .all(|f| f.cents.abs() < 2.0 && f.clarity > 0.99)
        );
        // and what asks no pitch is not followed
        assert!(track(&x, &vec![0.0; x.len()], SR).is_empty());
        assert_eq!(shortest(&[0.0, f64::NAN], SR), None);
    }

    #[test]
    fn the_shortest_stretch_holds_one_window() {
        for hz in [41.2, 440.0, 4186.0] {
            let n = shortest(&[hz], SR).unwrap();
            let x = tone(|_| hz, 0.2, SR);
            assert_eq!(track(&x[..n], &vec![hz; n], SR).len(), 1);
            assert!(track(&x[..n - 1], &vec![hz; n - 1], SR).is_empty());
        }
    }

    #[test]
    fn the_median_of_an_even_number_is_between_the_two() {
        assert!(median(Vec::new()).is_nan());
        assert_eq!(median(vec![3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(vec![4.0, 1.0, 2.0, 3.0]), 2.5);
        assert_eq!(median(vec![f64::NEG_INFINITY; 2]), f64::NEG_INFINITY);
    }
}
