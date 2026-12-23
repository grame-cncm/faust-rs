//! `sharpness`: how much of a sound's loudness lies high, in acum. FFI-free,
//! so unit-testable.
//!
//! One acum is the sharpness of a band of noise one critical band wide around
//! 1 kHz, at 60 dB SPL.
//!
//! # References
//! - DIN 45692:2009, *Measurement technique for the simulation of the auditory
//!   sensation of sharpness*: the weighting below, and the 41 test sounds of
//!   its tables A.2 and A.3, which the tests synthesize.
//! - ISO 532-1:2017, *Methods for calculating loudness - Part 1: Zwicker
//!   method*, stationary sounds in a free field: the specific loudness, and
//!   its tables, after the program of E. Zwicker, H. Fastl, U. Widmann,
//!   K. Kurakata, S. Kuwano, S. Namba, *Program for calculating loudness
//!   according to DIN 45631*, J. Acoust. Soc. Japan (E) 12 (1991).
//! - MoSQITo (Apache-2.0), `loudness_zwst`, and SQAT, `Sharpness_DIN45692`:
//!   where the tables of the two standards were read, as numbers. No code is
//!   taken from either.
//!
//! # Definition
//! On each frame of [`super::psychoacoustics`] (200 ms, every 100 ms):
//!
//! 1. The levels of the 28 third-octave bands from 25 Hz to 12.5 kHz, from
//!    the power of the bins through the response of the filters of ISO 532-1
//!    (third-order Butterworth band-passes designed at 48 kHz).
//! 2. The specific loudness `N'(z)`, sone per Bark every 0.1 Bark up to 24,
//!    and its integral, the loudness `N`: ISO 532-1.
//! 3. `S = 0.11 ∫ N'(z) g(z) z dz / N`, with `g(z) = 1` up to 15.8 Bark
//!    (3.1 kHz) and `0.15 exp(0.42 (z - 15.8)) + 0.85` above: DIN 45692.
//!
//! The two integrals are summed over the frames of a stretch before the
//! division, so that a frame counts by its loudness and the silence after a
//! note not at all. A stretch with no loudness is `NaN`.
//!
//! The standard measures stationary sounds; here each frame is taken for one.
//! It allows 5 % on its test sounds: this is within 4 % on all of them.

use super::psychoacoustics::{Analysis, NOISE_BANDWIDTH, Spectrum};

/// The third-octave bands, 25 Hz to 12.5 kHz.
const BANDS: usize = 28;
/// The bands up to 250 Hz, which three critical bands gather.
const LOW_BANDS: usize = 11;
/// The critical bands of the method, the last one empty.
const CRITICAL_BANDS: usize = 21;
/// Samples of the specific loudness: every 0.1 Bark up to 24.
const PATTERN: usize = 240;
/// Brings the reference sound to 1 acum: DIN 45692 leaves it between 0.105
/// and 0.115.
const SCALE: f64 = 0.11;
/// The sample rate at which ISO 532-1 gives its filters.
const FILTER_RATE: f64 = 48_000.0;

/// Upper limits of the ranges of level of [`LOW_CORRECTION`], dB.
const LOW_RANGES: [f64; 8] = [45.0, 55.0, 65.0, 71.0, 80.0, 90.0, 100.0, 120.0];

/// Correction of the low bands after the equal-loudness contours, dB, by
/// range of level.
const LOW_CORRECTION: [[f64; LOW_BANDS]; 8] = [
    [
        -32.0, -24.0, -16.0, -10.0, -5.0, 0.0, -7.0, -3.0, 0.0, -2.0, 0.0,
    ],
    [
        -29.0, -22.0, -15.0, -10.0, -4.0, 0.0, -7.0, -2.0, 0.0, -2.0, 0.0,
    ],
    [
        -27.0, -19.0, -14.0, -9.0, -4.0, 0.0, -6.0, -2.0, 0.0, -2.0, 0.0,
    ],
    [
        -25.0, -17.0, -12.0, -9.0, -3.0, 0.0, -5.0, -2.0, 0.0, -2.0, 0.0,
    ],
    [
        -23.0, -16.0, -11.0, -7.0, -3.0, 0.0, -4.0, -1.0, 0.0, -1.0, 0.0,
    ],
    [
        -20.0, -14.0, -10.0, -6.0, -3.0, 0.0, -4.0, -1.0, 0.0, -1.0, 0.0,
    ],
    [
        -18.0, -12.0, -9.0, -6.0, -2.0, 0.0, -3.0, -1.0, 0.0, -1.0, 0.0,
    ],
    [
        -15.0, -10.0, -8.0, -4.0, -2.0, 0.0, -3.0, -1.0, 0.0, -1.0, 0.0,
    ],
];

/// Per critical band: its level at the threshold in quiet, the transmission
/// of the ear in a free field, and what brings the level of its third-octave
/// band to the level of the critical band, all in dB.
const CRITICAL: [(f64, f64, f64); CRITICAL_BANDS - 1] = [
    (30.0, 0.0, -0.25),
    (18.0, 0.0, -0.6),
    (12.0, 0.0, -0.8),
    (8.0, 0.0, -0.8),
    (7.0, 0.0, -0.5),
    (6.0, 0.0, 0.0),
    (5.0, 0.0, 0.5),
    (4.0, 0.0, 1.1),
    (3.0, 0.0, 1.5),
    (3.0, 0.0, 1.7),
    (3.0, -0.5, 1.8),
    (3.0, -1.6, 1.8),
    (3.0, -3.2, 1.7),
    (3.0, -5.4, 1.6),
    (3.0, -5.6, 1.4),
    (3.0, -4.0, 1.2),
    (3.0, -1.5, 0.8),
    (3.0, 2.0, 0.5),
    (3.0, 5.0, 0.0),
    (3.0, 12.0, -0.5),
];

/// Upper edges of the critical bands, Bark.
const EDGES: [f64; CRITICAL_BANDS] = [
    0.9, 1.8, 2.8, 3.5, 4.4, 5.4, 6.6, 7.9, 9.2, 10.6, 12.3, 13.8, 15.2, 16.7, 18.1, 19.3, 20.6,
    21.8, 22.7, 23.6, 24.0,
];

/// Lower limits of the ranges of specific loudness of [`FALLS`], sone/Bark.
const FALL_RANGES: [f64; 18] = [
    21.5, 18.0, 15.1, 11.5, 9.0, 6.1, 4.4, 3.1, 2.13, 1.36, 0.82, 0.42, 0.30, 0.22, 0.15, 0.10,
    0.035, 0.0,
];

/// How fast the specific loudness falls above a critical band, sone/Bark per
/// Bark, by range of specific loudness and by band from the second to the
/// ninth, which stands for those above it.
const FALLS: [[f64; 8]; 18] = [
    [13.0, 8.2, 6.3, 5.5, 5.5, 5.5, 5.5, 5.5],
    [9.0, 7.5, 6.0, 5.1, 4.5, 4.5, 4.5, 4.5],
    [7.8, 6.7, 5.6, 4.9, 4.4, 3.9, 3.9, 3.9],
    [6.2, 5.4, 4.6, 4.0, 3.5, 3.2, 3.2, 3.2],
    [4.5, 3.8, 3.6, 3.2, 2.9, 2.7, 2.7, 2.7],
    [3.7, 3.0, 2.8, 2.35, 2.2, 2.2, 2.2, 2.2],
    [2.9, 2.3, 2.1, 1.9, 1.8, 1.7, 1.7, 1.7],
    [2.4, 1.7, 1.5, 1.35, 1.3, 1.3, 1.3, 1.3],
    [1.95, 1.45, 1.3, 1.15, 1.1, 1.1, 1.1, 1.1],
    [1.5, 1.2, 0.94, 0.86, 0.82, 0.82, 0.82, 0.82],
    [0.72, 0.67, 0.64, 0.63, 0.62, 0.62, 0.62, 0.62],
    [0.59, 0.53, 0.51, 0.50, 0.42, 0.42, 0.42, 0.42],
    [0.40, 0.33, 0.26, 0.24, 0.24, 0.22, 0.22, 0.22],
    [0.27, 0.21, 0.20, 0.18, 0.17, 0.17, 0.17, 0.17],
    [0.16, 0.15, 0.14, 0.12, 0.11, 0.11, 0.11, 0.11],
    [0.12, 0.11, 0.10, 0.08, 0.08, 0.08, 0.08, 0.08],
    [0.09, 0.08, 0.07, 0.06, 0.06, 0.06, 0.06, 0.05],
    [0.06, 0.05, 0.03, 0.02, 0.02, 0.02, 0.02, 0.02],
];

/// The sharpness of `signal` at `sr`, acum; `NaN` when it has no loudness or
/// is shorter than a frame. A signal of RMS 1 is heard at `spl` dB SPL.
#[must_use]
pub(crate) fn sharpness(signal: &[f64], sr: f64, spl: f64) -> f64 {
    let analysis = Analysis::new(sr, spl);
    let mut responses: Option<Vec<Vec<f64>>> = None;
    let (mut loudness, mut moment) = (0.0, 0.0);
    for spectrum in analysis.frames(signal) {
        let responses = responses.get_or_insert_with(|| filter_responses(&spectrum));
        let specific = SpecificLoudness::new(&core_loudness(&band_levels(&spectrum, responses)));
        loudness += specific.total;
        moment += specific.weighted_moment();
    }
    if loudness > 0.0 {
        SCALE * moment / loudness
    } else {
        f64::NAN
    }
}

/// The power response of each third-octave filter on the bins of `spectrum`.
fn filter_responses(spectrum: &Spectrum) -> Vec<Vec<f64>> {
    // the bilinear transform's frequency axis
    let warp = |hz: f64| (std::f64::consts::PI * hz / FILTER_RATE).tan();
    (0..BANDS)
        .map(|band| {
            let centre = 10f64.powf((band + 14) as f64 / 10.0);
            let edges = [-0.05, 0.05].map(|e| warp(centre * 10f64.powf(e)));
            let (product, width) = (edges[0] * edges[1], edges[1] - edges[0]);
            (0..spectrum.re.len())
                .map(|i| {
                    let w = warp(spectrum.hz(i));
                    1.0 / (1.0 + ((w * w - product) / (width * w)).powi(6))
                })
                .collect()
        })
        .collect()
}

/// The levels of the third-octave bands, dB SPL.
fn band_levels(spectrum: &Spectrum, responses: &[Vec<f64>]) -> [f64; BANDS] {
    std::array::from_fn(|band| {
        let bins = spectrum.re.iter().zip(&spectrum.im).zip(&responses[band]);
        let power: f64 = bins
            .map(|((re, im), response)| response * (re * re + im * im))
            .sum();
        10.0 * (power / NOISE_BANDWIDTH).log10()
    })
}

/// The loudness of each critical band without what its neighbours spread
/// over it, sone/Bark.
fn core_loudness(levels: &[f64; BANDS]) -> [f64; CRITICAL_BANDS] {
    let low: [f64; LOW_BANDS] = std::array::from_fn(|band| {
        let level = levels[band];
        let range = LOW_RANGES
            .iter()
            .zip(&LOW_CORRECTION)
            .find(|(top, correction)| level <= **top - correction[band]);
        10f64.powf((level + range.map_or(0.0, |(_, correction)| correction[band])) / 10.0)
    });
    let gathered = [&low[..6], &low[6..9], &low[9..]].map(|powers| {
        let power: f64 = powers.iter().sum();
        10.0 * power.log10()
    });
    let mut core = [0.0; CRITICAL_BANDS];
    let bands = gathered.iter().chain(&levels[LOW_BANDS..]);
    for ((core, level), (threshold, ear, width)) in core.iter_mut().zip(bands).zip(CRITICAL) {
        let level = level - ear;
        if level > threshold {
            let over = 10f64.powf((level - width - threshold) / 10.0);
            let value =
                0.0635 * 10f64.powf(0.025 * threshold) * ((0.75 + 0.25 * over).powf(0.25) - 1.0);
            *core = value.max(0.0);
        }
    }
    // the threshold falls steeply within the lowest band
    core[0] *= (0.4 + 0.32 * core[0].powf(0.2)).min(1.0);
    core
}

/// The specific loudness of a frame.
struct SpecificLoudness {
    /// Its integral, the loudness, sone.
    total: f64,
    /// Its values at 0.1, 0.2, ... 24 Bark, sone/Bark.
    pattern: Vec<f64>,
}

impl SpecificLoudness {
    /// Spreads each core loudness above its band: `N'` rises at once to a
    /// louder band, and falls to a softer one by the slopes of [`FALLS`].
    fn new(core: &[f64; CRITICAL_BANDS]) -> Self {
        let mut pattern = Vec::with_capacity(PATTERN);
        let (mut total, mut value, mut z) = (0.0_f64, 0.0_f64, 0.0_f64);
        for (band, (core, edge)) in core.iter().zip(EDGES).enumerate() {
            while z < edge {
                let (fall, floor) = if value <= *core {
                    value = *core;
                    (0.0, *core)
                } else {
                    // the first range whose lower limit is under the value
                    let range = FALL_RANGES.partition_point(|limit| *limit >= value);
                    let fall = FALLS[range][band.saturating_sub(1).min(7)];
                    (fall, FALL_RANGES[range].max(*core))
                };
                let reached = z + (value - floor) / fall;
                // `fall` is 0 on a flat stretch, which goes to the edge
                let (next, end) = if fall > 0.0 && reached < edge {
                    (reached, floor)
                } else {
                    (edge, value - fall * (edge - z))
                };
                while pattern.len() < PATTERN {
                    let at = (pattern.len() + 1) as f64 * 0.1;
                    if at > next + 1e-9 {
                        break;
                    }
                    pattern.push(value - fall * (at - z));
                }
                total += (value + end) / 2.0 * (next - z);
                (value, z) = (end, next);
            }
        }
        Self { total, pattern }
    }

    /// `∫ N'(z) g(z) z dz`.
    fn weighted_moment(&self) -> f64 {
        let weighted = self.pattern.iter().enumerate().map(|(i, value)| {
            let z = (i + 1) as f64 * 0.1;
            let g = if z > 15.8 {
                0.15 * (0.42 * (z - 15.8)).exp() + 0.85
            } else {
                1.0
            };
            value * g * z * 0.1
        });
        weighted.sum()
    }
}

#[cfg(test)]
mod tests {
    use super::super::psychoacoustics::DEFAULT_SPL;
    use super::super::psychoacoustics::signals::{band_noise, sine};
    use super::*;

    const SR: f64 = 48_000.0;

    /// Edges of the critical bands from 2 to 23 Bark, Hz (Zwicker 1961).
    const BAND_EDGES: [f64; 22] = [
        200.0, 300.0, 400.0, 510.0, 630.0, 770.0, 920.0, 1080.0, 1270.0, 1480.0, 1720.0, 2000.0,
        2320.0, 2700.0, 3150.0, 3700.0, 4400.0, 5300.0, 6400.0, 7700.0, 9500.0, 12_000.0,
    ];
    /// Their centres, 2.5 to 22.5 Bark.
    const BAND_CENTRES: [f64; 21] = [
        250.0, 350.0, 450.0, 570.0, 700.0, 840.0, 1000.0, 1170.0, 1370.0, 1600.0, 1850.0, 2150.0,
        2500.0, 2900.0, 3400.0, 4000.0, 4800.0, 5800.0, 7000.0, 8500.0, 10_500.0,
    ];

    /// Loudness (sone) and sharpness (acum) of a flat band at `db` dB SPL, from
    /// its spectrum: what a long measure of the noise tends to.
    fn flat_band((from, to): (f64, f64), db: f64) -> (f64, f64) {
        let mut spectrum = Spectrum {
            bin_hz: 1.0,
            first: 20,
            re: vec![0.0; 19_981],
            im: vec![0.0; 19_981],
        };
        let power = 10f64.powf(db / 10.0) * NOISE_BANDWIDTH / (to - from);
        for hz in from as usize..to as usize {
            spectrum.re[hz - 20] = power.sqrt();
        }
        thread_local! {
            static RESPONSES: std::cell::OnceCell<Vec<Vec<f64>>> =
                const { std::cell::OnceCell::new() };
        }
        let levels = RESPONSES.with(|responses| {
            let responses = responses.get_or_init(|| filter_responses(&spectrum));
            band_levels(&spectrum, responses)
        });
        let specific = SpecificLoudness::new(&core_loudness(&levels));
        let sharpness = SCALE * specific.weighted_moment() / specific.total;
        (specific.total, sharpness)
    }

    /// The sharpness of a flat band brought to 4 sone, as DIN 45692 asks.
    fn at_4_sone(band: (f64, f64)) -> f64 {
        let (mut low, mut high) = (30.0, 90.0);
        for _ in 0..12 {
            let middle = (low + high) / 2.0;
            if flat_band(band, middle).0 < 4.0 {
                low = middle;
            } else {
                high = middle;
            }
        }
        flat_band(band, low).1
    }

    fn assert_within_din(band: (f64, f64), expected: f64) {
        let value = at_4_sone(band);
        assert!(
            (value / expected - 1.0).abs() < 0.04,
            "{band:?}: {value} for {expected}"
        );
    }

    #[test]
    fn a_1_khz_tone_doubles_its_loudness_every_ten_db() {
        // the definition of the sone, which ISO 532-1 gives at 40 dB = 1
        for (db, sone) in [(40.0, 1.0), (50.0, 2.0), (60.0, 4.0), (80.0, 16.0)] {
            let (loudness, _) = flat_band((1000.0, 1001.0), db);
            assert!((loudness / sone - 1.0).abs() < 0.05, "{db} dB: {loudness}");
        }
    }

    #[test]
    fn the_narrow_bands_of_din_45692_read_their_sharpness() {
        let expected = [
            0.38, 0.49, 0.60, 0.71, 0.82, 0.93, 1.00, 1.13, 1.26, 1.35, 1.49, 1.64, 1.78, 2.06,
            2.40, 2.82, 3.48, 4.43, 5.52, 6.81, 8.55,
        ];
        for (edges, expected) in BAND_EDGES.windows(2).zip(expected) {
            assert_within_din((edges[0], edges[1]), expected);
        }
    }

    #[test]
    fn the_wide_bands_of_din_45692_read_their_sharpness() {
        let expected = [
            2.70, 2.74, 2.78, 2.85, 2.91, 2.96, 3.05, 3.12, 3.20, 3.30, 3.42, 3.53, 3.69, 3.89,
            4.12, 4.49, 5.04, 5.69, 6.47, 7.46,
        ];
        for (from, expected) in BAND_CENTRES.iter().zip(expected) {
            assert_within_din((*from, 10_000.0), expected);
        }
    }

    #[test]
    fn the_reference_noise_is_one_acum_at_every_rate() {
        for sr in [44_100.0, 48_000.0, 96_000.0] {
            let x = band_noise(sr, 1.0, (920.0, 1080.0), 1.3, 60.0);
            let value = sharpness(&x, sr, DEFAULT_SPL);
            assert!((value - 1.0).abs() < 0.02, "{sr}: {value}");
        }
    }

    #[test]
    fn sharpness_rises_with_frequency_and_little_with_level() {
        let tone = |hz, db| sharpness(&sine(SR, 0.2, hz, db), SR, DEFAULT_SPL);
        let mut last = 0.0;
        for hz in [100.0, 300.0, 1000.0, 3000.0, 6000.0, 10_000.0] {
            let value = tone(hz, 60.0);
            assert!(value > last, "{hz} Hz: {value}");
            last = value;
        }
        let ratio = tone(1000.0, 80.0) / tone(1000.0, 60.0);
        assert!((1.0..1.25).contains(&ratio), "{ratio}");
    }

    #[test]
    fn silence_after_a_note_does_not_count() {
        let mut x = sine(SR, 0.4, 2000.0, 60.0);
        let alone = sharpness(&x, SR, DEFAULT_SPL);
        x.extend(vec![0.0; 48_000]);
        let followed = sharpness(&x, SR, DEFAULT_SPL);
        assert!((followed / alone - 1.0).abs() < 0.02, "{alone} {followed}");
        assert!(sharpness(&x[24_000..], SR, DEFAULT_SPL).is_nan());
        assert!(sharpness(&x[..9599], SR, DEFAULT_SPL).is_nan());
    }

    #[test]
    fn the_pattern_covers_24_bark() {
        let mut core = [0.0; CRITICAL_BANDS];
        core[7] = 5.0;
        core[12] = 0.5;
        let specific = SpecificLoudness::new(&core);
        assert_eq!(specific.pattern.len(), PATTERN);
        // the band itself, 6.6 to 7.9 Bark, and nothing under it
        assert_eq!(specific.pattern[65], 0.0);
        assert_eq!(specific.pattern[66], 5.0);
        assert_eq!(specific.pattern[78], 5.0);
        // then it only falls, down to the floor of the softer band
        assert!(
            specific.pattern[78..]
                .windows(2)
                .all(|w| w[1] <= w[0] + 1e-12 || w[1] == 0.5)
        );
        let sum: f64 = specific.pattern.iter().sum::<f64>() * 0.1;
        assert!((sum / specific.total - 1.0).abs() < 0.05, "{sum}");
    }
}
