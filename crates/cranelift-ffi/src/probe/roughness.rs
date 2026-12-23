//! `roughness`: the sensation of beats too fast to be followed, from about 20
//! to 250 Hz, in asper. FFI-free, so unit-testable.
//!
//! The definition is the published one of Daniel & Weber (1997), cited in full
//! below. One asper is the roughness of a 1 kHz tone at 60 dB SPL, fully
//! modulated in amplitude at 70 Hz.
//!
//! # References
//! - P. Daniel, R. Weber, *Psychoacoustical roughness: implementation of an
//!   optimized model*, Acustica united with Acta Acustica 83 (1997) 113-123:
//!   the model below, after W. Aures (1985).
//! - E. Terhardt, *Calculating virtual pitch*, Hearing Research 1 (1979): the
//!   slopes of the excitation.
//! - H. Fastl, E. Zwicker, *Psychoacoustics: facts and models* (2007), ch. 11:
//!   the unit, the measured roughness the tests compare with, the
//!   transmission of the outer and middle ear `a0`.
//! - SQAT (MIT), `Roughness_Daniel1997`, and MoSQITo (Apache-2.0),
//!   `roughness_dw`: where the model and the curves of the paper were read, as
//!   tables of numbers, with SQAT's correction of September 2026 (`g(z)`
//!   weighs the roughness, not its square root). No code is taken from either.
//!
//! # Definition
//! On each frame of [`super::psychoacoustics`] (200 ms, every 100 ms):
//!
//! 1. Every component of the spectrum is weighted by `a0`; those under the
//!    threshold in quiet are dropped.
//! 2. 47 channels, one Bark wide, every half Bark. A channel receives the
//!    components of its band as they are, and those outside it lowered by the
//!    slopes of the excitation up to its nearest edge: 27 dB per Bark from
//!    above, `24 + 230/f - 0.2 L` dB per Bark from below.
//! 3. The envelope `e` of each channel, and its mean `h0`. Its movement from
//!    15 Hz up is weighted by `H(fmod)`, a band-pass that depends on the
//!    channel: highest near 30 Hz in the low channels, near 70 Hz above 1 kHz.
//!    The RMS of what is left, over `h0`, is the modulation depth `m`, at
//!    most 1.
//! 4. The correlation `k` of that movement with the one of the channels one
//!    Bark below and above: a modulation counts when neighbours move
//!    together. That is what tells it from noise, whose channels each have
//!    their own. A channel that does not move correlates with none.
//! 5. The roughness of a channel is `g(z) (m k_below k_above)²`, and the
//!    roughness of the frame the sum over the channels, scaled to the asper.
//!
//! The roughness of a stretch is the mean over its frames; an inaudible frame
//! counts 0, a stretch with nothing audible is `NaN`.
//!
//! # Where it departs from Daniel & Weber (1997)
//! The envelope is the magnitude of the analytic signal, not the rectified
//! signal: `|sin|` moves at twice the frequency of the sine, which read as
//! 0.08 asper in a steady 100 Hz tone. The two agree above 250 Hz. `H` is
//! read in five tables, for the channels 1-4, 5-15, 16-20, 21-41 and 42-47,
//! as in the two implementations cited.

use super::psychoacoustics::{Analysis, Spectrum, bark, interpolate, inverse_fft};
use super::spectrum::fft;

const CHANNELS: usize = 47;

/// Length of the transform that gives an envelope: at 5 Hz per bin, 40.96 kHz,
/// the sample rate of Daniel & Weber (1997).
const SYNTHESIS: usize = 8192;

/// The modulation bins read, 15 to 645 Hz: under them, the 5 and 10 Hz of the
/// window itself; above them `H` is 0.
const MODULATION: std::ops::Range<usize> = 3..130;

/// Brings the reference tone to 1 asper. Daniel & Weber (1997) have 0.25.
const SCALE: f64 = 0.2508;

/// The depth of modulation (-120 dB) under which an envelope is still. A
/// channel that holds a single component has none, but for what the rounding of
/// the transforms leaves, near 1e-15: its correlation with a neighbour that
/// does move is a number at random, which would reach the fourth decimal of the
/// roughness and differ from a machine to another.
const STILL: f64 = 1e-6;

/// The transmission of the outer and middle ear, dB against Bark.
const A0: [(f64, f64); 21] = [
    (0.0, 0.0),
    (10.0, 0.0),
    (12.0, 1.15),
    (13.0, 2.31),
    (14.0, 3.85),
    (15.0, 5.62),
    (16.0, 6.92),
    (16.5, 7.38),
    (17.0, 6.92),
    (18.0, 4.23),
    (18.5, 2.31),
    (19.0, 0.0),
    (20.0, -1.43),
    (21.0, -2.59),
    (21.5, -3.57),
    (22.0, -5.19),
    (22.5, -7.41),
    (23.0, -11.3),
    (23.5, -20.0),
    (24.0, -40.0),
    (25.0, -130.0),
];

/// The threshold in quiet, dB SPL against Bark.
const THRESHOLD: [(f64, f64); 27] = [
    (0.0, 130.0),
    (0.01, 70.0),
    (0.17, 60.0),
    (0.8, 30.0),
    (1.0, 25.0),
    (1.5, 20.0),
    (2.0, 15.0),
    (3.3, 10.0),
    (4.0, 8.1),
    (5.0, 6.3),
    (6.0, 5.0),
    (8.0, 3.5),
    (10.0, 2.5),
    (12.0, 1.7),
    (13.3, 0.0),
    (15.0, -2.5),
    (16.0, -4.0),
    (17.0, -3.7),
    (18.0, -1.5),
    (19.0, 1.4),
    (20.0, 3.8),
    (21.0, 5.0),
    (22.0, 7.5),
    (23.0, 15.0),
    (24.0, 48.0),
    (24.5, 60.0),
    (25.0, 130.0),
];

/// The weight `g(z)` of each critical band, at 0, 1, ... 24 Bark: Aures (1985),
/// as Daniel & Weber (1997) use it.
const G: [f64; 25] = [
    0.15, 0.26, 0.38, 0.47, 0.54, 0.65, 0.76, 0.83, 0.90, 0.98, 0.98, 0.90, 0.80, 0.70, 0.62, 0.54,
    0.49, 0.43, 0.39, 0.35, 0.30, 0.30, 0.30, 0.30, 0.30,
];

/// The weight of a modulation frequency (Hz) in the channels up to the given
/// one, counted from 1 (Daniel & Weber 1997, figure 2).
const H: [(usize, &[(f64, f64)]); 5] = [
    (
        4,
        &[
            (0.0, 0.0),
            (17.0, 0.8),
            (23.0, 0.95),
            (25.0, 0.975),
            (32.0, 1.0),
            (37.0, 0.975),
            (48.0, 0.9),
            (67.0, 0.8),
            (90.0, 0.7),
            (114.0, 0.6),
            (171.0, 0.4),
            (206.0, 0.3),
            (247.0, 0.2),
            (294.0, 0.1),
            (358.0, 0.0),
        ],
    ),
    (
        15,
        &[
            (0.0, 0.0),
            (32.0, 0.8),
            (43.0, 0.95),
            (56.0, 1.0),
            (69.0, 0.975),
            (92.0, 0.9),
            (120.0, 0.8),
            (142.0, 0.7),
            (165.0, 0.6),
            (231.0, 0.4),
            (277.0, 0.3),
            (331.0, 0.2),
            (397.0, 0.1),
            (502.0, 0.0),
        ],
    ),
    (
        20,
        &[
            (0.0, 0.0),
            (23.5, 0.4),
            (34.0, 0.6),
            (47.0, 0.8),
            (56.0, 0.9),
            (63.0, 0.95),
            (79.0, 1.0),
            (100.0, 0.975),
            (115.0, 0.95),
            (135.0, 0.9),
            (159.0, 0.85),
            (172.0, 0.8),
            (194.0, 0.7),
            (215.0, 0.6),
            (244.0, 0.5),
            (290.0, 0.4),
            (348.0, 0.3),
            (415.0, 0.2),
            (500.0, 0.1),
            (645.0, 0.0),
        ],
    ),
    (
        41,
        &[
            (0.0, 0.0),
            (19.0, 0.4),
            (44.0, 0.8),
            (52.5, 0.9),
            (58.0, 0.95),
            (75.0, 1.0),
            (101.5, 0.95),
            (114.5, 0.9),
            (132.5, 0.85),
            (143.5, 0.8),
            (165.5, 0.7),
            (197.5, 0.6),
            (241.0, 0.5),
            (290.0, 0.4),
            (348.0, 0.3),
            (415.0, 0.2),
            (500.0, 0.1),
            (645.0, 0.0),
        ],
    ),
    (
        CHANNELS,
        &[
            (0.0, 0.0),
            (15.0, 0.4),
            (41.0, 0.8),
            (49.0, 0.9),
            (53.0, 0.965),
            (64.0, 0.99),
            (71.0, 1.0),
            (88.0, 0.95),
            (94.0, 0.9),
            (106.0, 0.85),
            (115.0, 0.8),
            (137.0, 0.7),
            (180.0, 0.6),
            (238.0, 0.5),
            (290.0, 0.4),
            (348.0, 0.3),
            (415.0, 0.2),
            (500.0, 0.1),
            (645.0, 0.0),
        ],
    ),
];

/// The roughness of `signal` at `sr`, asper, by the published definition of
/// Daniel & Weber (1997): the mean over its frames, `NaN`
/// when none is audible or `signal` is shorter than one. A signal of RMS 1 is
/// heard at `spl` dB SPL.
#[must_use]
pub(crate) fn roughness(signal: &[f64], sr: f64, spl: f64) -> f64 {
    let analysis = Analysis::new(sr, spl);
    let (mut total, mut frames, mut audible) = (0.0, 0_usize, false);
    for spectrum in analysis.frames(signal) {
        frames += 1;
        if let Some(value) = frame_roughness(&spectrum) {
            audible = true;
            total += value;
        }
    }
    if audible {
        total / frames as f64
    } else {
        f64::NAN
    }
}

/// A component of the spectrum above the threshold.
struct Component {
    bin: usize,
    re: f64,
    im: f64,
    /// Critical-band rate, Bark.
    z: f64,
    /// Level, dB SPL.
    level: f64,
    /// Fall of its excitation above it, dB per Bark.
    upper_slope: f64,
}

fn audible_components(spectrum: &Spectrum) -> Vec<Component> {
    let parts = spectrum.re.iter().zip(&spectrum.im);
    parts
        .enumerate()
        .filter_map(|(i, (re, im))| {
            let hz = spectrum.hz(i);
            let z = bark(hz);
            let a0 = 10f64.powf(interpolate(&A0, z) / 20.0);
            let (re, im) = (a0 * re, a0 * im);
            let level = 10.0 * (re * re + im * im).log10();
            (level > interpolate(&THRESHOLD, z)).then(|| Component {
                bin: spectrum.first + i,
                re,
                im,
                z,
                level,
                upper_slope: (24.0 + 230.0 / hz - 0.2 * level).max(0.0),
            })
        })
        .collect()
}

/// The movement of one channel's envelope, weighted by `H`.
struct Movement {
    /// The mean of the envelope.
    mean: f64,
    /// Its transform on the bins of [`MODULATION`].
    re: Vec<f64>,
    im: Vec<f64>,
    /// The mean square of the movement.
    power: f64,
}

impl Movement {
    fn depth(&self) -> f64 {
        if self.mean > 0.0 {
            (self.power.sqrt() / self.mean).min(1.0)
        } else {
            0.0
        }
    }

    /// The correlation coefficient of two movements, 0 when one is still.
    fn correlation(&self, other: &Self) -> f64 {
        let norm = (self.power * other.power).sqrt();
        if norm <= 0.0 {
            return 0.0;
        }
        let re = self.re.iter().zip(&other.re).map(|(a, b)| a * b);
        let im = self.im.iter().zip(&other.im).map(|(a, b)| a * b);
        2.0 * (re.sum::<f64>() + im.sum::<f64>()) / norm
    }
}

/// The roughness of one frame (Daniel & Weber 1997), `None` when nothing in it
/// is audible.
fn frame_roughness(spectrum: &Spectrum) -> Option<f64> {
    let components = audible_components(spectrum);
    if components.is_empty() {
        return None;
    }
    // two channels per transform: a real envelope in each part
    let mut movements: Vec<Movement> = Vec::with_capacity(CHANNELS + 1);
    for channel in (1..=CHANNELS).step_by(2) {
        let mut first = envelope(&components, channel);
        let mut second = if channel < CHANNELS {
            envelope(&components, channel + 1)
        } else {
            vec![0.0; SYNTHESIS]
        };
        fft(&mut first, &mut second);
        movements.extend(split_movements(&first, &second, channel, spectrum.bin_hz));
    }
    movements.truncate(CHANNELS);

    let together: Vec<f64> = (0..CHANNELS - 2)
        .map(|i| movements[i].correlation(&movements[i + 2]))
        .collect();
    let sum: f64 = movements
        .iter()
        .enumerate()
        .map(|(i, movement)| {
            let below = if i >= 2 { together[i - 2] } else { 1.0 };
            let above = together.get(i).copied().unwrap_or(1.0);
            let z = (i + 1) as f64 / 2.0;
            let low = z.floor() as usize;
            let weight = G[low] + (G[low + 1] - G[low]) * z.fract();
            weight * (movement.depth() * below * above).powi(2)
        })
        .sum();
    Some(SCALE * sum)
}

/// The envelope of `channel` (counted from 1) over one frame.
fn envelope(components: &[Component], channel: usize) -> Vec<f64> {
    let centre = channel as f64 / 2.0;
    let (lower_edge, upper_edge) = (centre - 0.5, centre + 0.5);
    let thresholds = [lower_edge, upper_edge].map(|z| interpolate(&THRESHOLD, z));
    let (mut re, mut im) = (vec![0.0; SYNTHESIS], vec![0.0; SYNTHESIS]);
    for c in components {
        let (fall, threshold) = if c.z > upper_edge {
            (27.0 * (c.z - upper_edge), thresholds[1])
        } else if c.z < lower_edge {
            (c.upper_slope * (lower_edge - c.z), thresholds[0])
        } else {
            (0.0, f64::NEG_INFINITY)
        };
        if c.level - fall > threshold {
            let gain = 10f64.powf(-fall / 20.0);
            (re[c.bin], im[c.bin]) = (gain * c.re, gain * c.im);
        }
    }
    // only positive frequencies: the inverse transform is the analytic signal
    inverse_fft(&mut re, &mut im);
    re.iter().zip(&im).map(|(a, b)| a.hypot(*b)).collect()
}

/// The movements of `channel` and `channel + 1`, from the transform of the
/// first envelope plus `i` times the second.
fn split_movements(re: &[f64], im: &[f64], channel: usize, bin_hz: f64) -> [Movement; 2] {
    let n = SYNTHESIS as f64;
    let curves = [channel, channel + 1].map(|channel| {
        H.iter()
            .find(|(last, _)| channel <= *last)
            .map_or(H[H.len() - 1].1, |(_, curve)| *curve)
    });
    let mut movements = [re[0], im[0]].map(|sum| Movement {
        mean: sum / n,
        re: Vec::with_capacity(MODULATION.len()),
        im: Vec::with_capacity(MODULATION.len()),
        power: 0.0,
    });
    for k in MODULATION {
        let (a, b) = (re[k], im[k]);
        let (c, d) = (re[SYNTHESIS - k], im[SYNTHESIS - k]);
        let parts = [(a + c, b - d), (b + d, c - a)];
        for ((movement, curve), (x, y)) in movements.iter_mut().zip(curves).zip(parts) {
            let weight = interpolate(curve, k as f64 * bin_hz) / (2.0 * n);
            let (x, y) = (weight * x, weight * y);
            movement.re.push(x);
            movement.im.push(y);
            movement.power += 2.0 * (x * x + y * y);
        }
    }
    for movement in &mut movements {
        if movement.depth() < STILL {
            movement.power = 0.0;
        }
    }
    movements
}

#[cfg(test)]
mod tests {
    use super::super::psychoacoustics::DEFAULT_SPL;
    use super::super::psychoacoustics::signals::{am, at, band_noise, sine};
    use super::*;

    const SR: f64 = 48_000.0;

    fn asper(x: &[f64]) -> f64 {
        roughness(x, SR, DEFAULT_SPL)
    }

    /// The roughness of a tone at 60 dB, fully modulated.
    fn modulated(fc: f64, fm: f64) -> f64 {
        asper(&am(SR, 0.2, fc, fm, 1.0, 60.0))
    }

    #[test]
    fn the_reference_tone_is_one_asper_at_every_rate() {
        for sr in [44_100.0, 48_000.0, 96_000.0] {
            let value = roughness(&am(sr, 0.2, 1000.0, 70.0, 1.0, 60.0), sr, DEFAULT_SPL);
            assert!((value - 1.0).abs() < 0.005, "{sr}: {value}");
        }
        // 32 kHz has nothing above 16 kHz, where the tone puts nothing
        let value = roughness(
            &am(32_000.0, 0.2, 1000.0, 70.0, 1.0, 60.0),
            32_000.0,
            DEFAULT_SPL,
        );
        assert!((value - 1.0).abs() < 0.005, "{value}");
    }

    #[test]
    fn a_steady_sine_is_not_rough() {
        for (hz, db) in [
            (50.0, 80.0),
            (100.0, 70.0),
            (440.0, 74.0),
            (1003.7, 60.0),
            (6000.0, 90.0),
        ] {
            let value = asper(&sine(SR, 0.2, hz, db));
            assert!(value < 0.005, "{hz} Hz at {db} dB: {value}");
        }
    }

    #[test]
    fn roughness_is_a_band_pass_of_the_modulation_frequency() {
        let at_70 = modulated(1000.0, 70.0);
        // slower, the ear follows the beats (fluctuation, not roughness);
        // faster, it hears the side bands as tones
        assert!(modulated(1000.0, 4.0) < 0.005);
        assert!(modulated(1000.0, 500.0) < 0.005);
        let mut last = 0.0;
        for fm in [20.0, 30.0, 45.0, 60.0] {
            let value = modulated(1000.0, fm);
            assert!(value > last && value < at_70, "{fm} Hz: {value}");
            last = value;
        }
        last = at_70;
        for fm in [90.0, 120.0, 160.0, 250.0] {
            let value = modulated(1000.0, fm);
            assert!(value < last, "{fm} Hz: {value}");
            last = value;
        }
    }

    #[test]
    fn it_follows_the_measured_roughness_of_modulated_tones() {
        // Fastl & Zwicker, figure 11.2, as MoSQITo's validation digitizes it:
        // carrier, modulation frequency, asper, and how far the model is
        for (fc, fm, measured, within) in [
            (125.0, 40.0, 0.33, 0.12),
            (250.0, 40.0, 0.48, 0.12),
            (500.0, 50.0, 0.67, 0.12),
            (1000.0, 30.0, 0.43, 0.12),
            (1000.0, 50.0, 0.85, 0.12),
            (1000.0, 100.0, 0.75, 0.12),
            (8000.0, 70.0, 0.44, 0.12),
            // rougher than measured above 60 Hz of modulation
            (2000.0, 70.0, 0.84, 0.2),
            (4000.0, 100.0, 0.49, 0.2),
        ] {
            let value = modulated(fc, fm);
            assert!(
                (value - measured).abs() < within,
                "{fc} Hz at {fm} Hz: {value} for {measured}"
            );
        }
    }

    #[test]
    fn it_grows_with_the_depth_of_the_modulation() {
        // Daniel & Weber (1997), figure 5, at 70 dB: 1.36 m^1.6. The smallest difference
        // heard is 17 %, 0.23 asper at full depth
        for depth in [0.25, 0.5, 1.0] {
            let value = asper(&am(SR, 0.2, 1000.0, 70.0, depth, 70.0));
            let expected = 1.36 * f64::powf(depth, 1.6);
            assert!(
                (value - expected).abs() < 0.17,
                "{depth}: {value} for {expected}"
            );
        }
    }

    #[test]
    fn noise_is_hardly_rough_until_it_is_modulated() {
        // Daniel & Weber (1997): 0.02 asper for white noise at 70 dB, 3 when modulated.
        // SQAT's implementation of the model says 2.2, and so does this one
        let noise = band_noise(SR, 0.5, (20.0, 20_000.0), 7.3, 70.0);
        let steady = asper(&noise);
        assert!((0.005..0.05).contains(&steady), "{steady}");
        let beating = noise
            .iter()
            .enumerate()
            .map(|(i, x)| x * (1.0 + (std::f64::consts::TAU * 70.0 * i as f64 / SR).sin()))
            .collect();
        let beating = asper(&at(beating, 70.0));
        assert!((1.7..3.0).contains(&beating), "{beating}");
    }

    #[test]
    fn a_narrow_band_of_noise_beats_by_itself() {
        // its envelope moves up to its bandwidth: rough at 100 Hz, not at 10
        let narrow = asper(&band_noise(SR, 0.6, (995.0, 1005.0), 0.7, 70.0));
        let wide = asper(&band_noise(SR, 0.6, (950.0, 1050.0), 1.7, 70.0));
        assert!(narrow < 0.05, "{narrow}");
        assert!(wide > 5.0 * narrow && wide > 0.2, "{wide} {narrow}");
    }

    #[test]
    fn noise_in_bursts_is_rougher_than_steady_noise_of_the_same_level() {
        // what the noise of a bow does, a burst per period of the string, and
        // what no spectrum shows: both have the same
        let steady = band_noise(SR, 0.4, (1000.0, 6000.0), 7.3, 60.0);
        let bursts = |hz: f64| {
            let period = SR / hz;
            let gated = steady
                .iter()
                .enumerate()
                .map(|(i, x)| {
                    if (i as f64 / period).fract() < 0.25 {
                        *x
                    } else {
                        0.0
                    }
                })
                .collect();
            asper(&at(gated, 60.0))
        };
        let steady_value = asper(&steady);
        let (low, high) = (bursts(98.0), bursts(196.0));
        assert!(steady_value < 0.05, "{steady_value}");
        assert!(
            low > high && high > 10.0 * steady_value,
            "{low} {high} {steady_value}"
        );
    }

    #[test]
    fn the_last_digits_of_the_samples_do_not_show() {
        // what two compilers, or two sine functions, leave in the samples: a
        // channel moved by rounding alone must not count
        for (fm, depth) in [(4.0, 1.0), (30.0, 1.0), (70.0, 1.0), (70.0, 0.3)] {
            let x = am(SR, 0.2, 1000.0, fm, depth, 60.0);
            let rounded: Vec<f64> = x
                .iter()
                .enumerate()
                .map(|(i, v)| v * (1.0 + 1e-14 * ((i * i) % 17) as f64))
                .collect();
            let (value, other) = (asper(&x), asper(&rounded));
            assert!(
                (value / other - 1.0).abs() < 1e-8,
                "{fm} Hz: {value} {other}"
            );
        }
    }

    #[test]
    fn two_tones_beat_within_a_critical_band_only() {
        let pair = |a: f64, b: f64| {
            let sum = sine(SR, 0.2, a, 60.0)
                .iter()
                .zip(sine(SR, 0.2, b, 60.0))
                .map(|(x, y)| x + y)
                .collect();
            asper(&at(sum, 60.0))
        };
        let (close, far) = (pair(1000.0, 1070.0), pair(1000.0, 1500.0));
        assert!(close > 0.4 && far < 0.05, "{close} {far}");
    }

    #[test]
    fn louder_is_rougher_and_silence_has_no_roughness() {
        let mut last = 0.0;
        for db in [40.0, 60.0, 80.0] {
            let value = asper(&am(SR, 0.2, 1000.0, 70.0, 1.0, db));
            assert!(value > last, "{db} dB: {value}");
            last = value;
        }
        // the same samples, heard 20 dB louder
        let x = am(SR, 0.2, 1000.0, 70.0, 1.0, 60.0);
        assert!((roughness(&x, SR, DEFAULT_SPL + 20.0) - last).abs() < 1e-6);
        assert!(asper(&vec![0.0; 9600]).is_nan());
        // under the threshold
        assert!(asper(&sine(SR, 0.2, 1000.0, -5.0)).is_nan());
        // shorter than a frame
        assert!(asper(&x[..9599]).is_nan());
    }
}
