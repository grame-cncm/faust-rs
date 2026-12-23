//! ITU-R BS.1770 loudness and true peak, and the EBU R 128 measures built on
//! them: what `--describe lufs, lufs-momentary, lufs-short, lra, sample-peak,
//! true-peak` computes. FFI-free, so unit-testable.
//!
//! Plan and rationale:
//! `porting/faustprobe-bs1770-loudness-plan-2026-12-09-en.md`.
//!
//! # References
//! - ITU-R BS.1770-5 (11/2023), *Algorithms to measure audio programme
//!   loudness and true-peak audio level*: K-weighting, the 400 ms gating
//!   blocks with 75 % overlap, the absolute (-70 LUFS) and relative (-10 LU)
//!   gates, the channel weights, true peak by oversampling (Annex 2).
//! - EBU Tech 3341 (2023): momentary (0.4 s) and short-term (3 s) loudness,
//!   ungated, and the minimum-requirements test signals of its Table 1, which
//!   the tests below synthesize.
//! - EBU Tech 3342 (2023): loudness range, from 3 s short-term values sampled
//!   at 10 Hz or more, gates -70 LUFS and -20 LU, 10th to 95th percentile by
//!   nearest rank (its MATLAB reference, §5); test signals of its Table 1.
//! - libebur128 (MIT): the analog constants of the K-weighting biquads, which
//!   give the 48 kHz coefficients BS.1770 publishes and every other rate by
//!   the bilinear transform; the 100 ms step `round(sr / 10)`; the 49-tap
//!   Hann-windowed sinc interpolator and its oversampling factors.
//!
//! # The power signal
//! Every loudness here is `-0.691 + 10 log10` of a weighted sum over the
//! outputs of K-weighted mean squares. That sum is linear in the per-sample
//! weighted power `p(t) = Σ_i G_i y_i(t)²`, so the outputs are collapsed into
//! `p` once ([`weighted_power`]) and every measure reads `p`.
//!
//! # Filter state
//! The K-weighting starts from zero state on the first sample it is given:
//! the meter is reset at the start of the measurement (Tech 3341). Callers
//! pass the measured window, not the samples before it.

use std::f64::consts::PI;

/// The absolute gate of the integrated loudness and of the loudness range,
/// LUFS.
pub(crate) const ABSOLUTE_GATE: f64 = -70.0;
/// The relative gate of the integrated loudness, LU below the
/// absolute-gated loudness.
pub(crate) const RELATIVE_GATE: f64 = -10.0;
/// The relative gate of the loudness range, LU (Tech 3342).
pub(crate) const LRA_RELATIVE_GATE: f64 = -20.0;
/// A momentary block, in 100 ms steps (0.4 s).
pub(crate) const BLOCK_STEPS: usize = 4;
/// A short-term window, in 100 ms steps (3 s).
pub(crate) const SHORT_TERM_STEPS: usize = 30;
/// Centre frequency of the K-weighting shelf, Hz: a sample rate must exceed
/// twice this.
pub(crate) const SHELF_HZ: f64 = 1_681.974_450_955_533;

/// A second-order section, `a[0] = 1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Biquad {
    pub(crate) b: [f64; 3],
    pub(crate) a: [f64; 3],
}

impl Biquad {
    /// Filters `x` in place from zero state (transposed direct form II, as
    /// `scipy.signal.lfilter`).
    pub(crate) fn run(&self, x: &mut [f64]) {
        let [b0, b1, b2] = self.b;
        let [_, a1, a2] = self.a;
        let (mut s1, mut s2) = (0.0_f64, 0.0_f64);
        for v in x.iter_mut() {
            let input = *v;
            let output = b0 * input + s1;
            s1 = b1 * input - a1 * output + s2;
            s2 = b2 * input - a2 * output;
            *v = output;
        }
    }
}

/// The two K-weighting stages of BS.1770 at one sample rate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct KWeighting {
    /// Stage 1, the high shelf (the head's acoustic effect).
    pub(crate) shelf: Biquad,
    /// Stage 2, the RLB high-pass.
    pub(crate) highpass: Biquad,
}

impl KWeighting {
    /// The K-weighting at `sr`, from libebur128's analog constants by the
    /// bilinear transform with pre-warping. At 48 kHz this is the
    /// coefficient table of BS.1770 to the last digit it prints.
    #[must_use]
    pub(crate) fn new(sr: f64) -> Self {
        let (g, q) = (3.999_843_853_973_347, 0.707_175_236_955_419_6);
        let k = (PI * SHELF_HZ / sr).tan();
        let vh = 10f64.powf(g / 20.0);
        let vb = vh.powf(0.499_666_774_154_541_6);
        let a0 = 1.0 + k / q + k * k;
        let shelf = Biquad {
            b: [
                (vh + vb * k / q + k * k) / a0,
                2.0 * (k * k - vh) / a0,
                (vh - vb * k / q + k * k) / a0,
            ],
            a: [1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        };
        let (f0, q) = (38.135_470_876_024_44, 0.500_327_037_323_877_3);
        let k = (PI * f0 / sr).tan();
        let a0 = 1.0 + k / q + k * k;
        let highpass = Biquad {
            b: [1.0, -2.0, 1.0],
            a: [1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        };
        Self { shelf, highpass }
    }

    /// `x` K-weighted, from zero state.
    #[must_use]
    pub(crate) fn apply(&self, x: &[f64]) -> Vec<f64> {
        let mut y = x.to_vec();
        self.shelf.run(&mut y);
        self.highpass.run(&mut y);
        y
    }
}

/// The 100 ms step at `sr`, whole samples (libebur128's `(sr + 5) / 10`).
#[must_use]
pub(crate) fn step_samples(sr: f64) -> usize {
    (sr / 10.0).round().max(1.0) as usize
}

/// `-0.691 + 10 log10(power)`: the loudness of a weighted mean square,
/// `-inf` for zero.
#[must_use]
pub(crate) fn lufs_of(power: f64) -> f64 {
    -0.691 + 10.0 * power.log10()
}

/// The per-sample weighted power `Σ_i G_i y_i(t)²` of `channels` (one `Vec`
/// per output, all of one length), `y_i` being output `i` K-weighted at
/// `sr`. An output of weight 0 is not filtered.
#[must_use]
pub(crate) fn weighted_power(channels: &[Vec<f64>], sr: f64, weights: &[f64]) -> Vec<f64> {
    let len = channels.first().map_or(0, Vec::len);
    let k = KWeighting::new(sr);
    let mut power = vec![0.0_f64; len];
    for (x, &g) in channels.iter().zip(weights) {
        if g == 0.0 {
            continue;
        }
        for (p, y) in power.iter_mut().zip(k.apply(x)) {
            *p += g * y * y;
        }
    }
    power
}

/// The mean of `power` over windows of `steps` steps of `step` samples, one
/// window starting at every step and wholly inside `power` (a last partial
/// window is discarded). Summed by steps, so each sample is added once.
fn stepped_means(power: &[f64], step: usize, steps: usize) -> Vec<f64> {
    let sums: Vec<f64> = power.chunks_exact(step).map(|c| c.iter().sum()).collect();
    let len = (step * steps) as f64;
    sums.windows(steps)
        .map(|w| w.iter().sum::<f64>() / len)
        .collect()
}

/// The integrated loudness of BS.1770, LUFS: 400 ms blocks every 100 ms,
/// absolute gate -70 LUFS, relative gate -10 LU, both strict. `-inf` when no
/// block passes the absolute gate (or the window holds no whole block).
#[must_use]
pub(crate) fn integrated(power: &[f64], sr: f64) -> f64 {
    let blocks = stepped_means(power, step_samples(sr), BLOCK_STEPS);
    let above = |gate: f64| -> Vec<f64> {
        blocks
            .iter()
            .copied()
            .filter(|z| lufs_of(*z) > gate)
            .collect()
    };
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let absolute = above(ABSOLUTE_GATE);
    if absolute.is_empty() {
        return f64::NEG_INFINITY;
    }
    let relative = lufs_of(mean(&absolute)) + RELATIVE_GATE;
    // the relative gate is above the absolute one: only it needs testing
    let gated: Vec<f64> = absolute
        .into_iter()
        .filter(|z| lufs_of(*z) > relative)
        .collect();
    lufs_of(mean(&gated))
}

/// The largest loudness of a window of `len` samples over **every** sample
/// offset, ungated, LUFS: the maximum momentary (`len` = 400 ms) or
/// short-term (3 s) loudness of a file-based meter (Tech 3341 tests 10 and
/// 13). `-inf` for a silent window or one shorter than `len`.
///
/// A running sum, re-summed exactly at every multiple of `len` so that
/// rounding drift cannot accumulate past one window.
#[must_use]
pub(crate) fn max_sliding(power: &[f64], len: usize) -> f64 {
    if len == 0 || power.len() < len {
        return f64::NEG_INFINITY;
    }
    let mut best = 0.0_f64;
    let mut sum = 0.0_f64;
    for start in 0..=power.len() - len {
        if start % len == 0 {
            sum = power[start..start + len].iter().sum();
        } else {
            sum += power[start + len - 1] - power[start - 1];
        }
        best = best.max(sum);
    }
    lufs_of(best / len as f64)
}

/// The loudness range of Tech 3342, LU: short-term loudness (3 s) every
/// 100 ms, absolute gate `>= -70` LUFS, relative gate `>= -20` LU below the
/// power mean of the absolute-gated values, then the 95th minus the 10th
/// percentile by nearest rank (`round((m - 1) p / 100)`, 0-based, halves
/// away from zero, as its MATLAB reference). `NaN` when no value passes.
#[must_use]
pub(crate) fn loudness_range(power: &[f64], sr: f64) -> f64 {
    let levels: Vec<f64> = stepped_means(power, step_samples(sr), SHORT_TERM_STEPS)
        .into_iter()
        .map(lufs_of)
        .filter(|l| *l >= ABSOLUTE_GATE)
        .collect();
    if levels.is_empty() {
        return f64::NAN;
    }
    let mean_power = levels.iter().map(|l| 10f64.powf(l / 10.0)).sum::<f64>() / levels.len() as f64;
    let relative = 10.0 * mean_power.log10() + LRA_RELATIVE_GATE;
    let mut gated: Vec<f64> = levels.into_iter().filter(|l| *l >= relative).collect();
    gated.sort_by(f64::total_cmp);
    let rank = |percent: usize| ((gated.len() - 1) * percent + 50) / 100;
    gated[rank(95)] - gated[rank(10)]
}

/// The largest sample magnitude over every output, dBFS (`-inf` when
/// silent).
#[must_use]
pub(crate) fn sample_peak(channels: &[impl AsRef<[f64]>]) -> f64 {
    let peak = channels
        .iter()
        .flat_map(AsRef::as_ref)
        .fold(0.0_f64, |m, v| m.max(v.abs()));
    20.0 * peak.log10()
}

/// The oversampling factor of [`true_peak`] at `sr`: 4 below 96 kHz, 2 below
/// 192 kHz, 1 above (libebur128).
#[must_use]
pub(crate) fn oversampling(sr: f64) -> usize {
    if sr < 96_000.0 {
        4
    } else if sr < 192_000.0 {
        2
    } else {
        1
    }
}

/// Taps of the true-peak interpolator, odd: the centre tap is 1 and the
/// other taps of its phase 0, so the input samples come out unchanged.
const INTERPOLATOR_TAPS: usize = 49;

/// The interpolator of [`true_peak`] for factor `f`:
/// `h[k] = sinc((k - 24) / f) · (0.5 - 0.5 cos(2 pi k / 48))`.
fn interpolator(f: usize) -> Vec<f64> {
    let centre = (INTERPOLATOR_TAPS / 2) as f64;
    (0..INTERPOLATOR_TAPS)
        .map(|k| {
            let k = k as f64;
            let t = PI * (k - centre) / f as f64;
            let sinc = if t == 0.0 { 1.0 } else { t.sin() / t };
            let window = 0.5 - 0.5 * (2.0 * PI * k / (INTERPOLATOR_TAPS - 1) as f64).cos();
            sinc * window
        })
        .collect()
}

/// The true peak of BS.1770 Annex 2 over every output, dBTP: each output
/// oversampled by [`oversampling`] with a 49-tap Hann-windowed sinc,
/// `20 log10` of the largest magnitude.
///
/// Every sample of the window counts, but an interpolated point only when
/// the filter's support lies wholly within the window (6 input samples on
/// each side at 4x): a window cut mid-signal is a step to the unknown
/// samples outside it, whose ringing, up to 9 % of the step (Gibbs), would be
/// the filter's and not the signal's. Inter-sample peaks within 6 samples of
/// either edge are therefore not seen. Never below [`sample_peak`]: phase 0
/// returns the input samples.
#[must_use]
pub(crate) fn true_peak(channels: &[Vec<f64>], sr: f64) -> f64 {
    let f = oversampling(sr);
    if f == 1 {
        return sample_peak(channels);
    }
    let h = interpolator(f);
    let mut peak = 0.0_f64;
    for x in channels {
        let Some(last) = x.len().checked_sub(1) else {
            continue;
        };
        // the zero-stuffed input u[m] = x[m / f] (m % f == 0), convolved
        // with h: y[q] = Σ_k h[k] u[q - k], for every q whose support
        // u[q - 48 ..= q] lies within u[0 ..= last f]
        for q in (INTERPOLATOR_TAPS - 1)..=(last * f) {
            let mut acc = 0.0_f64;
            let mut k = q % f;
            while k < INTERPOLATOR_TAPS {
                acc += h[k] * x[(q - k) / f];
                k += f;
            }
            peak = peak.max(acc.abs());
        }
    }
    20.0 * peak.max(10f64.powf(sample_peak(channels) / 20.0)).log10()
}

#[cfg(test)]
mod tests {
    //! The minimum-requirements test signals of EBU Tech 3341 and 3342
    //! (2023), synthesized: "stereo" is two equal outputs at weight 1, a
    //! level in dBFS is the peak of each channel's sine.
    use super::*;

    const SR: f64 = 48_000.0;
    const STEREO: [f64; 2] = [1.0, 1.0];

    fn amplitude(dbfs: f64) -> f64 {
        10f64.powf(dbfs / 20.0)
    }

    /// Seconds and level of each segment of [`tones`].
    type Segments = [(f64, Option<f64>)];

    /// Segments of a 1 kHz sine (`dbfs = None` for silence), phase
    /// continuous across segments.
    fn tones(segments: &Segments, sr: f64) -> Vec<f64> {
        let mut x = Vec::new();
        for &(seconds, dbfs) in segments {
            let n = (seconds * sr).round() as usize;
            let a = dbfs.map_or(0.0, amplitude);
            let start = x.len();
            x.extend((start..start + n).map(|i| a * (2.0 * PI * 1000.0 * i as f64 / sr).sin()));
        }
        x
    }

    fn stereo(x: &[f64]) -> Vec<Vec<f64>> {
        vec![x.to_vec(), x.to_vec()]
    }

    fn power(x: &[f64], sr: f64) -> Vec<f64> {
        weighted_power(&stereo(x), sr, &STEREO)
    }

    fn momentary(p: &[f64], sr: f64) -> f64 {
        max_sliding(p, BLOCK_STEPS * step_samples(sr))
    }

    fn short_term(p: &[f64], sr: f64) -> f64 {
        max_sliding(p, SHORT_TERM_STEPS * step_samples(sr))
    }

    fn near(value: f64, expected: f64, tolerance: f64, what: &str) {
        assert!(
            (value - expected).abs() <= tolerance,
            "{what}: {value}, expected {expected} ±{tolerance}"
        );
    }

    #[test]
    fn the_48k_coefficients_are_the_published_ones() {
        let k = KWeighting::new(48_000.0);
        let published = [
            (k.shelf.b[0], 1.535_124_859_586_97),
            (k.shelf.b[1], -2.691_696_189_406_38),
            (k.shelf.b[2], 1.198_392_810_852_85),
            (k.shelf.a[1], -1.690_659_293_182_41),
            (k.shelf.a[2], 0.732_480_774_215_85),
            (k.highpass.a[1], -1.990_047_454_833_98),
            (k.highpass.a[2], 0.990_072_250_366_21),
        ];
        for (got, want) in published {
            assert!((got - want).abs() < 1e-12, "{got} against {want}");
        }
        assert_eq!(k.highpass.b, [1.0, -2.0, 1.0]);
    }

    #[test]
    fn tech3341_case_1_and_2_at_every_rate() {
        for sr in [32_000.0, 44_100.0, 48_000.0, 88_200.0, 96_000.0] {
            for level in [-23.0, -33.0] {
                let p = power(&tones(&[(20.0, Some(level))], sr), sr);
                let what = format!("{level} dBFS at {sr} Hz");
                near(integrated(&p, sr), level, 0.1, &format!("I, {what}"));
                near(momentary(&p, sr), level, 0.1, &format!("M, {what}"));
                near(short_term(&p, sr), level, 0.1, &format!("S, {what}"));
            }
        }
    }

    #[test]
    fn tech3341_cases_3_to_5_gate() {
        let cases: [&Segments; 3] = [
            &[
                (10.0, Some(-36.0)),
                (60.0, Some(-23.0)),
                (10.0, Some(-36.0)),
            ],
            &[
                (10.0, Some(-72.0)),
                (10.0, Some(-36.0)),
                (60.0, Some(-23.0)),
                (10.0, Some(-36.0)),
                (10.0, Some(-72.0)),
            ],
            &[
                (20.0, Some(-26.0)),
                (20.1, Some(-20.0)),
                (20.0, Some(-26.0)),
            ],
        ];
        for (i, segments) in cases.iter().enumerate() {
            let p = power(&tones(segments, SR), SR);
            near(integrated(&p, SR), -23.0, 0.1, &format!("case {}", i + 3));
        }
    }

    #[test]
    fn tech3341_case_6_weights_the_surrounds() {
        // L, R, C, Ls, Rs
        let levels = [-28.0, -28.0, -24.0, -30.0, -30.0];
        let channels: Vec<Vec<f64>> = levels
            .iter()
            .map(|l| tones(&[(20.0, Some(*l))], SR))
            .collect();
        let p = weighted_power(&channels, SR, &[1.0, 1.0, 1.0, 1.41, 1.41]);
        near(integrated(&p, SR), -23.0, 0.1, "case 6");
    }

    #[test]
    fn tech3341_case_9_short_term_is_constant() {
        let period = [(1.34, Some(-20.0)), (1.66, Some(-30.0))];
        let segments: Vec<(f64, Option<f64>)> = period.iter().copied().cycle().take(10).collect();
        let p = power(&tones(&segments, SR), SR);
        near(short_term(&p, SR), -23.0, 0.1, "case 9");
    }

    #[test]
    fn tech3341_case_10_max_short_term_at_any_offset() {
        for i in 0..20 {
            let silence = i as f64 * 0.15;
            let x = tones(&[(silence, None), (3.0, Some(-23.0)), (1.0, None)], SR);
            near(
                short_term(&power(&x, SR), SR),
                -23.0,
                0.1,
                &format!("case 10, i = {i}"),
            );
        }
    }

    #[test]
    fn tech3341_case_12_momentary_is_constant() {
        let period = [(0.18, Some(-20.0)), (0.22, Some(-30.0))];
        let segments: Vec<(f64, Option<f64>)> = period.iter().copied().cycle().take(50).collect();
        let p = power(&tones(&segments, SR), SR);
        near(momentary(&p, SR), -23.0, 0.1, "case 12");
    }

    #[test]
    fn tech3341_case_13_max_momentary_at_any_offset() {
        for i in 0..20 {
            let silence = i as f64 * 0.02;
            let x = tones(&[(silence, None), (0.4, Some(-23.0)), (1.0, None)], SR);
            near(
                momentary(&power(&x, SR), SR),
                -23.0,
                0.1,
                &format!("case 13, i = {i}"),
            );
        }
    }

    #[test]
    fn a_tone_below_the_absolute_gate_has_no_integrated_loudness() {
        let p = power(&tones(&[(5.0, Some(-80.0))], SR), SR);
        assert_eq!(integrated(&p, SR), f64::NEG_INFINITY);
        // ungated, the momentary loudness still reads it
        near(momentary(&p, SR), -80.0, 0.1, "momentary");
    }

    #[test]
    fn silence_and_short_windows() {
        let p = vec![0.0; 48_000];
        assert_eq!(integrated(&p, SR), f64::NEG_INFINITY);
        assert_eq!(momentary(&p, SR), f64::NEG_INFINITY);
        assert!(loudness_range(&p, SR).is_nan());
        assert_eq!(sample_peak(&[vec![0.0; 10]]), f64::NEG_INFINITY);
        // shorter than a short-term window
        assert_eq!(short_term(&p, SR), f64::NEG_INFINITY);
    }

    #[test]
    fn the_running_sum_matches_a_direct_one_after_a_loud_passage() {
        // full scale, then 100 dB quieter: drift of the running sum would
        // show on the quiet windows
        let mut p: Vec<f64> = vec![1.0; 30_000];
        p.extend((0..50_000).map(|i| 1e-10 * (1.0 + (i % 7) as f64)));
        let len = 19_200;
        let tail = &p[p.len() - 40_000..];
        let direct = tail
            .windows(len)
            .map(|w| w.iter().sum::<f64>())
            .fold(0.0_f64, f64::max);
        let sliding = max_sliding(tail, len);
        near(sliding, lufs_of(direct / len as f64), 1e-9, "quiet tail");
    }

    #[test]
    fn tech3342_cases_1_to_4() {
        let cases: [(&Segments, f64); 4] = [
            (&[(20.0, Some(-20.0)), (20.0, Some(-30.0))], 10.0),
            (&[(20.0, Some(-20.0)), (20.0, Some(-15.0))], 5.0),
            (&[(20.0, Some(-40.0)), (20.0, Some(-20.0))], 20.0),
            (
                &[
                    (20.0, Some(-50.0)),
                    (20.0, Some(-35.0)),
                    (20.0, Some(-20.0)),
                    (20.0, Some(-35.0)),
                    (20.0, Some(-50.0)),
                ],
                15.0,
            ),
        ];
        for (i, (segments, expected)) in cases.iter().enumerate() {
            let p = power(&tones(segments, SR), SR);
            near(
                loudness_range(&p, SR),
                *expected,
                1.0,
                &format!("3342 case {}", i + 1),
            );
        }
    }

    #[test]
    fn tech3342_percentiles_by_nearest_rank() {
        // The two-level signals of Tech 3342 read the same range whatever the
        // percentiles: 40 steps of a rising level give 11 short-term values,
        // all distinct and within the gates, and (11 - 1) 95 / 100 = 9.5
        // rounds up to the last (1-based round((n - 1) p / 100 + 1) of its
        // MATLAB reference).
        let step = step_samples(SR);
        let ramp: Vec<f64> = (0..40)
            .flat_map(|k| {
                std::iter::repeat_n(10f64.powf((-30.0 + 0.5 * f64::from(k)) / 10.0), step)
            })
            .collect();
        let window = SHORT_TERM_STEPS * step;
        let levels: Vec<f64> = (0..)
            .map(|i| i * step)
            .take_while(|start| start + window <= ramp.len())
            .map(|start| lufs_of(ramp[start..start + window].iter().sum::<f64>() / window as f64))
            .collect();
        assert_eq!(levels.len(), 11);
        near(
            loudness_range(&ramp, SR),
            levels[10] - levels[1],
            1e-9,
            "nearest rank",
        );
    }

    /// A stereo sine at `fs / divisor`, `amplitude` of full scale, starting
    /// phase `degrees`, 1 s with 10 ms fades (Tech 3341 cases 15 to 19).
    fn peaked_sine(divisor: f64, amplitude: f64, degrees: f64) -> Vec<Vec<f64>> {
        let n = SR as usize;
        let fade = (0.01 * SR) as usize;
        let x: Vec<f64> = (0..n)
            .map(|i| {
                let ramp = (i.min(n - 1 - i) as f64 / fade as f64).min(1.0);
                let phase = 2.0 * PI * i as f64 / divisor + degrees.to_radians();
                ramp * amplitude * phase.sin()
            })
            .collect();
        stereo(&x)
    }

    #[test]
    fn tech3341_cases_15_to_19_true_peak() {
        let cases = [
            (4.0, 0.5, 0.0, -6.0),
            (4.0, 0.5, 45.0, -6.0),
            (6.0, 0.5, 60.0, -6.0),
            (8.0, 0.5, 67.5, -6.0),
            (4.0, 1.41, 45.0, 3.0),
        ];
        for (i, (divisor, a, degrees, expected)) in cases.into_iter().enumerate() {
            let tp = true_peak(&peaked_sine(divisor, a, degrees), SR);
            let what = format!("case {}: {tp} dBTP, expected {expected}", i + 15);
            assert!(tp <= expected + 0.2 && tp >= expected - 0.4, "{what}");
        }
    }

    /// Tech 3341 cases 20 to 23: at 4 fs, a fs/6 sine at 0.5 holding one
    /// period of a fs/4 sine at 1.0, continuous in phase on both sides;
    /// low-passed and decimated to fs at `offset`.
    fn burst(offset: usize) -> Vec<Vec<f64>> {
        let up = 4;
        let rate = SR * up as f64;
        let (before, after) = ((0.2 * rate) as usize, (0.2 * rate) as usize);
        let mut x = Vec::new();
        // whole periods of fs/6 (24 samples at 4 fs), so the burst starts on
        // a zero crossing going up, and the tone resumes there
        let low = |i: usize| 0.5 * (2.0 * PI * i as f64 / 24.0).sin();
        x.extend((0..before / 24 * 24).map(low));
        x.extend((0..16).map(|i| (2.0 * PI * i as f64 / 16.0).sin()));
        x.extend((0..after / 24 * 24).map(low));
        // fades of 10 ms
        let fade = (0.01 * rate) as usize;
        let n = x.len();
        for (i, v) in x.iter_mut().enumerate() {
            *v *= (i.min(n - 1 - i) as f64 / fade as f64).min(1.0);
        }
        // anti-aliasing low-pass at fs/2: Blackman-windowed sinc, 511 taps
        let taps = 511;
        let centre = (taps / 2) as f64;
        let h: Vec<f64> = (0..taps)
            .map(|k| {
                let k = k as f64;
                let t = PI * (k - centre) / up as f64;
                let sinc = if t == 0.0 { 1.0 } else { t.sin() / t };
                let w = 0.42 - 0.5 * (2.0 * PI * k / (taps - 1) as f64).cos()
                    + 0.08 * (4.0 * PI * k / (taps - 1) as f64).cos();
                sinc * w / up as f64
            })
            .collect();
        let filtered: Vec<f64> = (0..n)
            .map(|q| {
                (0..taps)
                    .filter_map(|k| {
                        let j = (q + taps / 2).checked_sub(k)?;
                        x.get(j).map(|v| h[k] * v)
                    })
                    .sum()
            })
            .collect();
        let down: Vec<f64> = filtered.iter().skip(offset).step_by(up).copied().collect();
        stereo(&down)
    }

    #[test]
    fn tech3341_cases_20_to_23_true_peak_between_samples() {
        for offset in 0..4 {
            let tp = true_peak(&burst(offset), SR);
            let what = format!("case {}: {tp} dBTP, expected 0.0", offset + 20);
            assert!((-0.4..=0.2).contains(&tp), "{what}");
        }
    }

    #[test]
    fn a_window_cut_mid_signal_does_not_ring() {
        // a 1 kHz sine at -20 dBFS cut at both ends at a non-zero sample:
        // zero padding would read about -19.25 dBTP
        for sr in [44_100.0, 48_000.0, 96_000.0] {
            let x: Vec<f64> = (100..(sr as usize))
                .map(|i| 0.1 * (2.0 * PI * 1000.0 * i as f64 / sr).sin())
                .collect();
            near(
                true_peak(&[x], sr),
                -20.0,
                0.02,
                &format!("cut sine at {sr} Hz"),
            );
        }
        // too short for any interpolated point: the sample peak
        assert_eq!(true_peak(&[vec![0.5; 5]], SR), sample_peak(&[vec![0.5; 5]]));
        assert_eq!(true_peak(&[Vec::new()], SR), f64::NEG_INFINITY);
    }

    #[test]
    fn the_true_peak_is_never_below_the_sample_peak() {
        let x = peaked_sine(4.0, 0.5, 45.0);
        assert!(true_peak(&x, SR) >= sample_peak(&x));
        near(
            sample_peak(&x),
            20.0 * (0.5 * 0.5f64.sqrt()).log10(),
            1e-9,
            "sample peak",
        );
        // above 192 kHz there is no oversampling
        assert_eq!(true_peak(&x, 192_000.0), sample_peak(&x));
    }
}
