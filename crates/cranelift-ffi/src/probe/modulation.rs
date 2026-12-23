//! Slow modulations: `--describe vibrato`, `vibrato-rate`, `tremolo` and
//! `tremolo-rate`.
//!
//! # Definition
//! What moves is read every 5 ms:
//!
//! - for the **vibrato**, the pitch played, in cents from the pitch asked: the windows of
//!   [`super::pitch`] that have a clear one within 120 cents;
//! - for the **tremolo**, the level of the mid, in dB: the mean square under a Hann window
//!   of 20 ms, no lower than 60 dB under the loudest.
//!
//! The straight line that fits it best is removed (a glide, a decay), then the
//! sinusoid is found that explains the most of it, under a Hann window over the
//! stretch, from 0.5 to 20 Hz, with at least two cycles in the stretch and at
//! most three quarters of one in a window (14 Hz for a note of 41 Hz). The
//! **depth** is its amplitude, half of what it moves from end to end, corrected
//! for what the windows smooth; the **rate** its frequency, Hz.
//!
//! A gain `1 + m sin` has a level that moves by `17.37 (1 - sqrt(1 - m²)) / m`
//! dB: 0.87 dB for `m` = 0.1, 4.65 dB for 0.5.
//!
//! The depth is `NaN` when fewer than half of the windows can be read or
//! nothing moves back and forth, the rate also when the depth is under 1 cent
//! or 0.1 dB: there is no modulation to time. A sound that
//! wanders has a depth too: the regular part is what one sinusoid explains.

use super::pitch;

/// The rates, Hz.
const SLOWEST: f64 = 0.5;
const FASTEST: f64 = 20.0;
/// The most of a cycle in a window: it smooths a whole one away.
const SMOOTHED: f64 = 0.75;
/// The fewest cycles in a stretch.
const CYCLES: f64 = 2.0;
/// The shortest stretch, seconds.
const SHORTEST: f64 = 0.5;
/// The window of the level, seconds.
const LEVEL_SECONDS: f64 = 0.02;
/// The lowest level against the loudest, as a mean square (-60 dB).
const LOWEST: f64 = 1e-6;
/// The depths from which there is a rate.
const LEAST_CENTS: f64 = 1.0;
const LEAST_DB: f64 = 0.1;

/// A sinusoid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Modulation {
    pub(crate) depth: f64,
    /// `NaN` when the depth is too small for one.
    pub(crate) rate: f64,
}

const NONE: Modulation = Modulation {
    depth: f64::NAN,
    rate: f64::NAN,
};

fn hop(sr: f64) -> usize {
    ((pitch::HOP_SECONDS * sr).round() as usize).max(1)
}

/// The fewest samples of a stretch for a tremolo.
pub(crate) fn shortest(sr: f64) -> usize {
    ((SHORTEST + LEVEL_SECONDS) * sr).round() as usize
}

/// The same for a vibrato around the pitches `asked`; `None` when none of
/// them is followed.
pub(crate) fn shortest_vibrato(asked: &[f64], sr: f64) -> Option<usize> {
    pitch::shortest(asked, sr).map(|reach| (SHORTEST * sr).round() as usize + reach)
}

/// `sin(πx) / πx`.
fn sinc(x: f64) -> f64 {
    let y = std::f64::consts::PI * x;
    if y.abs() < 1e-9 { 1.0 } else { y.sin() / y }
}

/// The sinusoid that explains the most of `values`, one every `step` seconds,
/// each read over `width` seconds, `NaN` where there is none.
fn fit(values: &[f64], step: f64, width: f64) -> Modulation {
    let count = values.len() as f64;
    let mut points: Vec<(f64, f64, f64)> = values
        .iter()
        .enumerate()
        .filter(|(_, v)| !v.is_nan())
        .map(|(i, v)| {
            let half = (std::f64::consts::PI * (i as f64 + 0.5) / count).sin();
            ((i as f64 + 0.5 - 0.5 * count) * step, *v, half * half)
        })
        .collect();
    if points.is_empty() || 2 * points.len() < values.len() {
        return NONE;
    }
    // the line, under the same window
    let sum = |f: &dyn Fn(&(f64, f64, f64)) -> f64| points.iter().map(f).sum::<f64>();
    let weight = sum(&|p| p.2);
    let (mt, mv) = (sum(&|p| p.2 * p.0) / weight, sum(&|p| p.2 * p.1) / weight);
    let slope = sum(&|p| p.2 * (p.0 - mt) * (p.1 - mv)) / sum(&|p| p.2 * (p.0 - mt) * (p.0 - mt));
    for (t, v, _) in &mut points {
        *v -= mv + slope * (*t - mt);
    }
    let amplitude = |rate: f64| {
        let (mut re, mut im) = (0.0, 0.0);
        for (t, v, w) in &points {
            let (sin, cos) = (std::f64::consts::TAU * rate * t).sin_cos();
            re += w * v * cos;
            im += w * v * sin;
        }
        2.0 * (re * re + im * im).sqrt() / weight
    };
    let seconds = count * step;
    let slowest = SLOWEST.max(CYCLES / seconds);
    let between = 0.25 / seconds;
    // one rate beyond each end, so that the ends can be the largest
    let fastest = FASTEST.min(SMOOTHED / width);
    let rates = ((fastest - slowest) / between) as usize + 3;
    let rate = |k: usize| slowest + (k as f64 - 1.0) * between;
    let found: Vec<f64> = (0..rates).map(|k| amplitude(rate(k))).collect();
    let mut best: Option<usize> = None;
    for k in 1..rates - 1 {
        if found[k] > found[k - 1]
            && found[k] >= found[k + 1]
            && best.is_none_or(|b| found[k] > found[b])
        {
            best = Some(k);
        }
    }
    let Some(best) = best else {
        return NONE;
    };
    // the top is where the slope of the amplitude changes sign: a value there
    // is as flat as rounding, its slope is not
    let rises = |rate: f64| {
        let (mut re, mut im, mut dre, mut dim) = (0.0, 0.0, 0.0, 0.0);
        for (t, v, w) in &points {
            let (sin, cos) = (std::f64::consts::TAU * rate * t).sin_cos();
            re += w * v * cos;
            im += w * v * sin;
            dre -= w * v * t * sin;
            dim += w * v * t * cos;
        }
        re * dre + im * dim > 0.0
    };
    let (mut low, mut high) = (rate(best - 1), rate(best + 1));
    for _ in 0..50 {
        let middle = 0.5 * (low + high);
        if rises(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    let rate = 0.5 * (low + high);
    Modulation {
        depth: amplitude(rate),
        rate,
    }
}

/// `found` without what the windows smooth, and without a rate under `least`.
fn corrected(found: Modulation, kept: f64, least: f64) -> Modulation {
    let depth = found.depth / kept;
    Modulation {
        depth,
        rate: if depth >= least { found.rate } else { f64::NAN },
    }
}

/// The vibrato of `signal` around `asked`, the pitch asked at each sample.
pub(crate) fn vibrato(signal: &[f64], asked: &[f64], sr: f64) -> Modulation {
    let hop = hop(sr);
    let Some(reach) = pitch::shortest(asked, sr).filter(|n| *n <= signal.len()) else {
        return NONE;
    };
    let mut cents = vec![f64::NAN; (signal.len() - reach) / hop + 1];
    for frame in pitch::track(signal, asked, sr) {
        if let Some(value) = cents.get_mut(frame.start / hop)
            && frame.is_near()
        {
            *value = frame.cents;
        }
    }
    // a window compares `width` samples with those a lag later: it averages the
    // pitch over both
    let hz = asked.iter().copied().find(|hz| pitch::is_followed(*hz));
    let (width, lag) = pitch::spans(hz.unwrap_or(f64::NAN), sr);
    let found = fit(&cents, hop as f64 / sr, width);
    let kept = sinc(found.rate * width) * sinc(found.rate * lag);
    corrected(found, kept, LEAST_CENTS)
}

/// The tremolo of `signal`.
pub(crate) fn tremolo(signal: &[f64], sr: f64) -> Modulation {
    let hop = hop(sr);
    let width = (LEVEL_SECONDS * sr).round().max(1.0) as usize;
    if signal.len() < width {
        return NONE;
    }
    let window: Vec<f64> = (0..width)
        .map(|i| {
            let half = (std::f64::consts::PI * (i as f64 + 0.5) / width as f64).sin();
            half * half
        })
        .collect();
    let mut levels: Vec<f64> = (0..=signal.len() - width)
        .step_by(hop)
        .map(|start| {
            let x = &signal[start..start + width];
            x.iter().zip(&window).map(|(x, w)| w * x * x).sum::<f64>()
        })
        .collect();
    let loudest = levels.iter().copied().fold(0.0, f64::max);
    if loudest <= 0.0 {
        return NONE;
    }
    for level in &mut levels {
        *level = 10.0 * (*level / loudest).max(LOWEST).log10();
    }
    let seconds = width as f64 / sr;
    let found = fit(&levels, hop as f64 / sr, seconds);
    let x = found.rate * seconds;
    corrected(found, sinc(x) / (1.0 - x * x), LEAST_DB)
}

#[cfg(test)]
mod tests {
    use super::super::bands::white;
    use super::*;

    const SR: f64 = 48_000.0;

    /// A tone of four harmonics, its cents and its gain given at each second.
    fn tone(hz: f64, cents: impl Fn(f64) -> f64, gain: impl Fn(f64) -> f64, s: f64) -> Vec<f64> {
        let mut phase = 0.0_f64;
        (0..(s * SR) as usize)
            .map(|i| {
                let t = i as f64 / SR;
                phase = (phase + hz * pitch::ratio(cents(t)) / SR).fract();
                (1..=4)
                    .map(|k| (std::f64::consts::TAU * f64::from(k) * phase).sin() / f64::from(k))
                    .sum::<f64>()
                    * 0.3
                    * gain(t)
            })
            .collect()
    }

    fn swing(rate: f64, t: f64) -> f64 {
        (std::f64::consts::TAU * rate * t + 0.7).sin()
    }

    #[test]
    fn a_vibrato_is_as_deep_and_as_fast_as_it_is_made() {
        for hz in [55.0, 196.0, 440.0, 1760.0] {
            for (rate, depth) in [(1.3, 10.0), (5.5, 30.0), (8.0, 50.0), (15.0, 20.0)] {
                // a glide under it is not a vibrato
                let x = tone(hz, |t| 8.0 * t + depth * swing(rate, t), |_| 1.0, 2.0);
                let got = vibrato(&x, &vec![hz; x.len()], SR);
                assert!((got.rate - rate).abs() < 0.05, "{hz} {rate}: {got:?}");
                assert!(
                    (got.depth / depth - 1.0).abs() < 0.05,
                    "{hz} {depth}: {got:?}"
                );
            }
        }
    }

    #[test]
    fn a_low_note_smooths_a_fast_one_away() {
        let vibrato = |rate: f64| {
            let x = tone(41.2, |t| 20.0 * swing(rate, t), |_| 1.0, 2.0);
            vibrato(&x, &vec![41.2; x.len()], SR)
        };
        let got = vibrato(8.0);
        assert!(
            (got.rate - 8.0).abs() < 0.05 && (got.depth - 20.0).abs() < 0.6,
            "{got:?}"
        );
        // one cycle in a window: next to nothing is left, and it is not made up
        let got = vibrato(19.0);
        assert!(
            (0.0..1.0).contains(&got.depth) && got.rate.is_nan(),
            "{got:?}"
        );
    }

    #[test]
    fn a_tremolo_is_as_deep_and_as_fast_as_it_is_made() {
        for hz in [55.0, 95.0, 440.0] {
            for (rate, m) in [(1.3, 0.5), (5.5, 0.1), (12.0, 0.3), (19.0, 0.2)] {
                // under a decay of 10 dB/s
                let gain = |t: f64| (1.0 + m * swing(rate, t)) * 10f64.powf(-0.5 * t);
                let got = tremolo(&tone(hz, |_| 0.0, gain, 2.0), SR);
                let depth = 40.0 / std::f64::consts::LN_10 * (1.0 - (1.0 - m * m).sqrt()) / m;
                assert!((got.rate - rate).abs() < 0.05, "{hz} {rate}: {got:?}");
                assert!(
                    (got.depth / depth - 1.0).abs() < 0.05,
                    "{hz} {depth}: {got:?}"
                );
            }
        }
    }

    #[test]
    fn what_is_steady_has_no_rate() {
        let x = tone(220.0, |_| 12.0, |_| 1.0, 1.0);
        let got = vibrato(&x, &vec![220.0; x.len()], SR);
        assert!(got.depth.max(0.0) < 0.1 && got.rate.is_nan(), "{got:?}");
        let got = tremolo(&x, SR);
        assert!(got.depth.max(0.0) < 0.05 && got.rate.is_nan(), "{got:?}");
        // each without the other
        let x = tone(220.0, |_| 0.0, |t| 1.0 + 0.5 * swing(6.0, t), 1.0);
        assert!(vibrato(&x, &vec![220.0; x.len()], SR).depth.max(0.0) < 1.0);
        let x = tone(220.0, |t| 40.0 * swing(6.0, t), |_| 1.0, 1.0);
        assert!(tremolo(&x, SR).depth.max(0.0) < 0.1);
        // and what has no pitch, or no sound, has none
        let asked = vec![220.0; 48_000];
        assert!(vibrato(&white(1, 48_000), &asked, SR).depth.is_nan());
        assert!(vibrato(&vec![0.0; 48_000], &asked, SR).depth.is_nan());
        assert!(tremolo(&vec![0.0; 48_000], SR).depth.is_nan());
    }

    #[test]
    fn the_shortest_stretch_holds_a_fast_one() {
        let n = shortest_vibrato(&[220.0], SR).unwrap().max(shortest(SR));
        let mut x = tone(
            220.0,
            |t| 30.0 * swing(7.0, t),
            |t| 1.0 + 0.2 * swing(9.0, t),
            1.0,
        );
        x.truncate(n);
        let got = vibrato(&x, &vec![220.0; n], SR);
        assert!(
            (got.rate - 7.0).abs() < 0.3 && (got.depth / 30.0 - 1.0).abs() < 0.1,
            "{got:?}"
        );
        let got = tremolo(&x, SR);
        assert!((got.rate - 9.0).abs() < 0.3, "{got:?}");
    }
}
