//! What `roughness` and `sharpness` share: the frames they analyse, the sound
//! pressure level a sample stands for, the critical-band rate. FFI-free, so
//! unit-testable.
//!
//! # Level
//! Hearing depends on level and a render has none: 0 dBFS is as loud as the
//! listener sets it. A signal whose RMS is 1 is taken to be `spl` dB SPL
//! (`--describe-spl`, default [`DEFAULT_SPL`], which reads a sample as a
//! pressure in pascals). `loudness` says where a render lies: at -20 dBFS it
//! is heard at 74 dB.
//!
//! # Frames
//! 200 ms, every 100 ms, Blackman window (Daniel & Weber 1997), whatever the
//! sample rate: bins are 5 Hz apart at every rate, so that neither the
//! resolution nor the result depends on it. A frame is therefore not a power
//! of two, and its transform goes through [`super::spectrum::fft`] by
//! Bluestein's chirp algorithm (L. Bluestein, *A linear filtering approach to
//! the computation of discrete Fourier transform*, 1970).
//!
//! Bins from 20 Hz to 20 kHz are kept: what lies outside is not heard.

use super::spectrum::fft;

/// Length of a frame, seconds.
pub(crate) const FRAME_SECONDS: f64 = 0.2;

/// The sound pressure level of a signal whose RMS is 1, dB: 1 Pa.
pub(crate) const DEFAULT_SPL: f64 = 94.0;

/// The equivalent noise bandwidth of the periodic Blackman window, bins:
/// dividing a sum of `|X|²` by it gives a power.
pub(crate) const NOISE_BANDWIDTH: f64 = 3046.0 / 1764.0;

const LOWEST_HZ: f64 = 20.0;
const HIGHEST_HZ: f64 = 20_000.0;

/// Samples of a frame at `sr`, at least one.
#[must_use]
pub(crate) fn frame_samples(sr: f64) -> usize {
    ((FRAME_SECONDS * sr).round() as usize).max(1)
}

/// Critical-band rate of `hz`, Bark (Zwicker & Terhardt, *Analytical
/// expressions for critical-band rate and critical bandwidth as a function of
/// frequency*, J. Acoust. Soc. Am. 68, 1980).
#[must_use]
pub(crate) fn bark(hz: f64) -> f64 {
    let khz = hz / 1000.0;
    13.0 * (0.76 * khz).atan() + 3.5 * (khz / 7.5).powi(2).atan()
}

/// `table` (abscissas ascending) at `x`, linear between its points, its end
/// values beyond them.
#[must_use]
pub(crate) fn interpolate(table: &[(f64, f64)], x: f64) -> f64 {
    let after = table.partition_point(|(at, _)| *at <= x);
    if after == 0 {
        return table[0].1;
    }
    let (x0, y0) = table[after - 1];
    match table.get(after) {
        Some((x1, y1)) => y0 + (y1 - y0) * (x - x0) / (x1 - x0),
        None => y0,
    }
}

/// The spectrum of one frame. `re` and `im` are scaled so that a sinusoid of
/// `L` dB SPL on a bin has `10 log10(re² + im²) = L` there.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Spectrum {
    /// Distance between bins, Hz: 5 when a frame is a whole number of samples.
    pub(crate) bin_hz: f64,
    /// The bin of `re[0]` and `im[0]`.
    pub(crate) first: usize,
    pub(crate) re: Vec<f64>,
    pub(crate) im: Vec<f64>,
}

impl Spectrum {
    /// The frequency of element `i`, Hz.
    pub(crate) fn hz(&self, i: usize) -> f64 {
        (self.first + i) as f64 * self.bin_hz
    }
}

/// The frames of a signal at one sample rate.
pub(crate) struct Analysis {
    length: usize,
    bins: std::ops::Range<usize>,
    bin_hz: f64,
    /// The Blackman window, times the scale of [`Spectrum`].
    window: Vec<f64>,
    /// `exp(-iπ n²/N)`.
    chirp: Vec<(f64, f64)>,
    /// The transform of the conjugate chirp, which the frames are convolved
    /// with.
    kernel: (Vec<f64>, Vec<f64>),
}

impl Analysis {
    /// Frames at `sr`, a signal of RMS 1 being `spl` dB SPL.
    #[must_use]
    pub(crate) fn new(sr: f64, spl: f64) -> Self {
        let n = frame_samples(sr);
        let bin_hz = sr / n as f64;
        let first = (LOWEST_HZ / bin_hz).ceil() as usize;
        let last = ((HIGHEST_HZ / bin_hz).floor() as usize).min(n.div_ceil(2) - 1);
        let bins = first..(last + 1).max(first);
        // a sinusoid of amplitude A on a bin gives A·N·0.42/2; its RMS is A/√2
        let scale = 10f64.powf(spl / 20.0) * std::f64::consts::SQRT_2 / (n as f64 * 0.42);
        let window = (0..n)
            .map(|i| {
                let phase = std::f64::consts::TAU * i as f64 / n as f64;
                scale * (0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos())
            })
            .collect();
        let chirp: Vec<(f64, f64)> = (0..n.max(bins.end))
            .map(|i| {
                // n² reduced modulo 2N before it becomes an angle
                let square = (i as u64 * i as u64) % (2 * n as u64);
                let angle = -std::f64::consts::PI * square as f64 / n as f64;
                (angle.cos(), angle.sin())
            })
            .collect();
        let size = (n + bins.end).next_power_of_two();
        let (mut re, mut im) = (vec![0.0; size], vec![0.0; size]);
        for (i, (c, s)) in chirp.iter().enumerate() {
            if i < bins.end {
                (re[i], im[i]) = (*c, -*s);
            }
            if (1..n).contains(&i) {
                (re[size - i], im[size - i]) = (*c, -*s);
            }
        }
        fft(&mut re, &mut im);
        Self {
            length: n,
            bins,
            bin_hz,
            window,
            chirp,
            kernel: (re, im),
        }
    }

    /// The spectra of the frames lying wholly within `signal`, the first one
    /// at its start.
    pub(crate) fn frames<'a>(&'a self, signal: &'a [f64]) -> impl Iterator<Item = Spectrum> + 'a {
        signal
            .windows(self.length)
            .step_by((self.length / 2).max(1))
            .map(|frame| self.spectrum(frame))
    }

    fn spectrum(&self, frame: &[f64]) -> Spectrum {
        let (kernel_re, kernel_im) = &self.kernel;
        let size = kernel_re.len();
        let (mut re, mut im) = (vec![0.0; size], vec![0.0; size]);
        for (i, x) in frame.iter().enumerate() {
            let (c, s) = self.chirp[i];
            let x = x * self.window[i];
            (re[i], im[i]) = (x * c, x * s);
        }
        fft(&mut re, &mut im);
        for i in 0..size {
            let (a, b) = (re[i], im[i]);
            re[i] = a * kernel_re[i] - b * kernel_im[i];
            im[i] = a * kernel_im[i] + b * kernel_re[i];
        }
        inverse_fft(&mut re, &mut im);
        let product = |k: usize| {
            let (c, s) = self.chirp[k];
            (
                (re[k] * c - im[k] * s) / size as f64,
                (re[k] * s + im[k] * c) / size as f64,
            )
        };
        let (re, im) = self.bins.clone().map(product).unzip();
        Spectrum {
            bin_hz: self.bin_hz,
            first: self.bins.start,
            re,
            im,
        }
    }
}

/// The inverse of [`fft`], without its `1/n`: exchanging the real and
/// imaginary parts conjugates the transform.
pub(crate) fn inverse_fft(re: &mut [f64], im: &mut [f64]) {
    fft(im, re);
}

/// The test signals of the two descriptors.
#[cfg(test)]
pub(crate) mod signals {
    use super::DEFAULT_SPL;
    use std::f64::consts::TAU;

    /// `x` brought to `db` dB SPL (its RMS) at the default level.
    pub(crate) fn at(mut x: Vec<f64>, db: f64) -> Vec<f64> {
        let rms = (x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt();
        let gain = 10f64.powf((db - DEFAULT_SPL) / 20.0) / rms;
        x.iter_mut().for_each(|v| *v *= gain);
        x
    }

    pub(crate) fn sine(sr: f64, seconds: f64, hz: f64, db: f64) -> Vec<f64> {
        am(sr, seconds, hz, 1.0, 0.0, db)
    }

    /// `(1 + depth·sin(2π·fm·t))·sin(2π·fc·t)` at `db` dB SPL.
    pub(crate) fn am(sr: f64, seconds: f64, fc: f64, fm: f64, depth: f64, db: f64) -> Vec<f64> {
        let x = (0..(seconds * sr).round() as usize)
            .map(|i| {
                let t = i as f64 / sr;
                (1.0 + depth * (TAU * fm * t).sin()) * (TAU * fc * t + 0.3).sin()
            })
            .collect();
        at(x, db)
    }

    /// Noise of equal partials with random phases every `step` Hz over
    /// `[from, to)`, at `db` dB SPL: a flat band with exact edges.
    pub(crate) fn band_noise(
        sr: f64,
        seconds: f64,
        (from, to): (f64, f64),
        step: f64,
        db: f64,
    ) -> Vec<f64> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut x = vec![0.0; (seconds * sr).round() as usize];
        let mut hz = from + step / 2.0;
        while hz < to {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let phase = TAU * (state >> 11) as f64 / (1_u64 << 53) as f64;
            // a rotation per sample rather than a sine: many partials
            let (turn_re, turn_im) = ((TAU * hz / sr).cos(), (TAU * hz / sr).sin());
            let (mut re, mut im) = (phase.cos(), phase.sin());
            for v in &mut x {
                *v += im;
                (re, im) = (re * turn_re - im * turn_im, re * turn_im + im * turn_re);
            }
            hz += step;
        }
        at(x, db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sine_reads_its_level_on_its_bin_at_every_rate() {
        for sr in [22_050.0, 44_100.0, 48_000.0, 96_000.0] {
            let x = signals::sine(sr, 0.2, 1000.0, 60.0);
            let analysis = Analysis::new(sr, DEFAULT_SPL);
            let frames: Vec<Spectrum> = analysis.frames(&x).collect();
            assert_eq!(frames.len(), 1);
            let spectrum = &frames[0];
            assert!((spectrum.bin_hz - 5.0).abs() < 1e-12, "{sr}");
            let power: Vec<f64> = spectrum
                .re
                .iter()
                .zip(&spectrum.im)
                .map(|(re, im)| re * re + im * im)
                .collect();
            let peak = (0..power.len())
                .max_by(|a, b| power[*a].total_cmp(&power[*b]))
                .unwrap();
            assert!((spectrum.hz(peak) - 1000.0).abs() < 1e-9, "{sr}");
            let level = 10.0 * power[peak].log10();
            assert!((level - 60.0).abs() < 1e-6, "{sr}: {level}");
            // the window spreads a sine over five bins, and no further
            let total = 10.0 * (power.iter().sum::<f64>() / NOISE_BANDWIDTH).log10();
            assert!((total - 60.0).abs() < 1e-6, "{sr}: {total}");
            assert!(power[peak + 3] < 1e-12, "{sr}: {}", power[peak + 3]);
        }
    }

    #[test]
    fn the_chirp_transform_is_the_transform() {
        // against the definition, on a signal with no structure
        let sr = 500.0; // 100 samples: bins 20..250 Hz
        let x: Vec<f64> = (0..100)
            .map(|i| ((i * i * 7 + 3) % 31) as f64 / 31.0 - 0.5)
            .collect();
        let analysis = Analysis::new(sr, DEFAULT_SPL);
        let spectrum = analysis.spectrum(&x);
        assert_eq!((spectrum.first, spectrum.re.len()), (4, 46));
        for k in 0..spectrum.re.len() {
            let (mut re, mut im) = (0.0, 0.0);
            for (n, v) in x.iter().enumerate() {
                let angle = -std::f64::consts::TAU * ((k + 4) * n % 100) as f64 / 100.0;
                re += v * analysis.window[n] * angle.cos();
                im += v * analysis.window[n] * angle.sin();
            }
            assert!((re - spectrum.re[k]).abs() < 1e-8, "{k}");
            assert!((im - spectrum.im[k]).abs() < 1e-8, "{k}");
        }
    }

    #[test]
    fn frames_overlap_by_half_and_lie_within_the_signal() {
        let analysis = Analysis::new(1000.0, DEFAULT_SPL);
        for (length, frames) in [(199, 0), (200, 1), (299, 1), (300, 2), (1000, 9)] {
            assert_eq!(analysis.frames(&vec![0.1; length]).count(), frames);
        }
        // a rate at which nothing can be heard has frames of no bin
        let frames: Vec<Spectrum> = Analysis::new(2.0, DEFAULT_SPL).frames(&[0.1; 8]).collect();
        assert!(frames.len() == 8 && frames.iter().all(|s| s.re.is_empty()));
    }

    #[test]
    fn the_critical_band_rate_is_zwickers() {
        // the centres of three bands of Zwicker's table, which the formula
        // approaches within a quarter of a Bark
        for (hz, z) in [(250.0, 2.5), (1000.0, 8.5), (4000.0, 17.5)] {
            assert!((bark(hz) - z).abs() < 0.25, "{hz}: {}", bark(hz));
        }
    }

    #[test]
    fn a_table_is_linear_between_its_points_and_flat_beyond() {
        let table = [(1.0, 10.0), (2.0, 20.0), (4.0, 0.0)];
        for (x, y) in [
            (0.0, 10.0),
            (1.0, 10.0),
            (1.5, 15.0),
            (3.0, 10.0),
            (9.0, 0.0),
        ] {
            assert_eq!(interpolate(&table, x), y, "{x}");
        }
    }
}
