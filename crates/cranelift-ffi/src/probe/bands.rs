//! Bands: the level in one (`--describe band:HZ`) and how long it rings
//! (`--describe t60:HZ`).
//!
//! # The bands
//! Those of IEC 61260-1:2014, named by their nominal frequency, 20 Hz to
//! 20 kHz: `1250` is centred on `1000 · 10^(1/10)` = 1258.9 Hz. A band goes from
//! its centre over `10^(1/20)` to its centre times it, so that the bands touch
//! and the powers of all of them add up to that of the sound.
//!
//! `LO-HI` is any other band, by its exact edges: `2000-5000`. Its centre is
//! `sqrt(LO HI)`.
//!
//! # Level
//! The mean square of the sound in the band, dB: a full-scale sine reads
//! -3.01 dB in its band. It is read on power spectra of a periodic Hann
//! window, hop half of it, the transform being the shortest power of two that
//! puts 4 bins in the band (17 to 35 ms at 1 kHz, 0.17 to 0.35 s at 100 Hz): a tone at
//! the centre of a band is wholly in it. A bin that crosses an edge counts for its
//! share on each side. For `LO-HI`, the 4 bins are in the narrower of the band and of
//! the third octave that starts at `LO`: a wide band also needs a lower edge as
//! sharp, or it counts the low sounds it leaves out.
//!
//! # Decay
//! The reverberation time of ISO 3382, T30: the energy left after each instant
//! (M. R. Schroeder's backward integration, *New method of measuring
//! reverberation time*, JASA 37, 1965), from the loudest frame on; a line is
//! fitted to its level between -5 and -35 dB, and the time is what that line
//! takes to fall by 60 dB. `NaN` when the last tenth of the sound is not 50 dB
//! below its loudest frame: it still rings, or is held, and the energy after
//! the window's end is missing from the integral.
//!
//! The band is taken by the magnitude of the third-order Butterworth band-pass
//! of the standard, `1 / sqrt(1 + (Q (f/fm - fm/f))^6)`, without its phase, over a
//! spectrum padded with as many zeros. The filter rings too: a time shorter than
//! about `16 / (0.23 HZ)` s (70 ms at 1 kHz) is the filter's as much as the sound's.

use std::fmt;

use super::spectrum::fft;

/// The nominal frequencies of the bands, Hz.
pub(crate) const NOMINAL: [f64; 31] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0,
    8000.0, 10_000.0, 12_500.0, 16_000.0, 20_000.0,
];
/// Those from 100 Hz to 10 kHz, which `bands` stands for.
pub(crate) const USUAL: &[f64] = NOMINAL.split_at(7).1.split_at(21).0;
/// The place of 1 kHz in [`NOMINAL`].
const REFERENCE: f64 = 17.0;
/// The fewest bins in a band.
const BINS: f64 = 4.0;
/// How far below the loudest frame the end of a decay must be, dB.
const FALL: f64 = 50.0;

/// A band of frequencies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Band {
    /// The third-octave band of this nominal frequency, Hz.
    Nominal(f64),
    /// Between two frequencies, Hz: `LO-HI`.
    Between(f64, f64),
}

/// `1000`, `2000-5000`.
impl fmt::Display for Band {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nominal(hz) => write!(f, "{hz}"),
            Self::Between(low, high) => write!(f, "{low}-{high}"),
        }
    }
}

/// The exact centre of the band of nominal frequency `hz`.
fn centre(hz: f64) -> f64 {
    let place = NOMINAL.iter().position(|n| *n == hz).unwrap_or(0) as f64;
    // a power of a known 10 is `exp10` in an optimized build and `pow` in a debug
    // one, a last digit apart at 400 Hz: the 10 is hidden from the compiler
    1000.0 * std::hint::black_box(10f64).powf((place - REFERENCE) / 10.0)
}

/// The edges of `band`, Hz.
pub(crate) fn edges(band: Band) -> (f64, f64) {
    match band {
        Band::Nominal(hz) => {
            let half = 10f64.powf(0.05);
            (centre(hz) / half, centre(hz) * half)
        }
        Band::Between(low, high) => (low, high),
    }
}

/// The transform that reads `band`, and so the fewest samples it needs.
pub(crate) fn transform(band: Band, sr: f64) -> usize {
    let (low, high) = edges(band);
    let width = match band {
        Band::Nominal(_) => high - low,
        Band::Between(..) => (high - low).min(low * (10f64.powf(0.1) - 1.0)),
    };
    ((BINS * sr / width).ceil() as usize).next_power_of_two()
}

/// The part of `power`, one value per bin of a transform of `n` samples, that
/// lies from `low` to `high` Hz.
pub(crate) fn within(power: &[f64], n: usize, sr: f64, (low, high): (f64, f64)) -> f64 {
    let (low, high) = (low * n as f64 / sr, high * n as f64 / sr);
    let mut sum = 0.0;
    for (k, p) in power.iter().enumerate() {
        let k = k as f64;
        let share = (k + 0.5).min(high) - (k - 0.5).max(low);
        if share > 0.0 {
            sum += share * p;
        }
    }
    sum
}

/// The mean square of `signal` in `band`.
pub(crate) fn power(signal: &[f64], sr: f64, band: Band) -> f64 {
    let n = transform(band, sr);
    let hann: Vec<f64> = (0..n)
        .map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos())
        .collect();
    let mut power = vec![0.0; n / 2];
    let (mut re, mut im) = (vec![0.0; n], vec![0.0; n]);
    let mut frames = 0.0;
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
        frames += 1.0;
        start += n / 2;
    }
    // the square of the window sums to 3n/8
    let scale = 2.0 / (n as f64 * n as f64 * 0.375 * frames);
    scale * within(&power, n, sr, edges(band))
}

/// `signal` through `band`.
pub(crate) fn filter(signal: &[f64], sr: f64, band: Band) -> Vec<f64> {
    let n = (2 * signal.len()).next_power_of_two();
    let mut re = signal.to_vec();
    re.resize(n, 0.0);
    let mut im = vec![0.0; n];
    fft(&mut re, &mut im);
    let (low, high) = edges(band);
    let middle = match band {
        Band::Nominal(hz) => centre(hz),
        Band::Between(..) => (low * high).sqrt(),
    };
    let quality = middle / (high - low);
    // a real and even gain: the inverse is a second forward transform, of the
    // conjugate; twice the positive frequencies stand for both
    for k in 0..n {
        let mut gain = 0.0;
        if k > 0 && k < n / 2 {
            let f = k as f64 * sr / n as f64;
            let x = quality * (f / middle - middle / f);
            let cube = x * x * x;
            gain = 2.0 / (n as f64 * (1.0 + cube * cube).sqrt());
        }
        re[k] *= gain;
        im[k] *= -gain;
    }
    fft(&mut re, &mut im);
    re.truncate(signal.len());
    re
}

/// How long `signal` takes to fall by 60 dB, seconds, by the T30 of ISO 3382,
/// from its loudest frame of `hop` samples; `NaN` when it does not fall enough.
pub(crate) fn t60(signal: &[f64], sr: f64, hop: usize) -> f64 {
    let energy = |x: &[f64]| x.iter().map(|v| v * v).sum::<f64>();
    let (mut start, mut peak) = (0, 0.0);
    for (k, frame) in signal.chunks_exact(hop).enumerate() {
        let mean = energy(frame) / hop as f64;
        if mean > peak {
            (start, peak) = (k * hop, mean);
        }
    }
    let sound = &signal[start..];
    let tail = &sound[sound.len() - (sound.len() / 10).max(1).min(sound.len())..];
    let left = energy(tail) / tail.len() as f64;
    if !(peak > 0.0 && left <= peak * 10f64.powf(-FALL / 10.0)) {
        return f64::NAN;
    }
    // the energy from each sample to the end
    let mut after: Vec<f64> = sound.to_vec();
    let mut sum = 0.0;
    for v in after.iter_mut().rev() {
        sum += *v * *v;
        *v = sum;
    }
    // the line through its level from -5 to -35 dB
    let (mut n, mut st, mut sl, mut stt, mut stl) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let mut first = None;
    for (i, e) in after.iter().enumerate() {
        let level = 10.0 * (e / sum).log10();
        if level > -5.0 {
            continue;
        }
        if level < -35.0 {
            break;
        }
        let t = (i - *first.get_or_insert(i)) as f64;
        n += 1.0;
        st += t;
        sl += level;
        stt += t * t;
        stl += t * level;
    }
    let slope = (n * stl - st * sl) / (n * stt - st * st);
    if n >= 2.0 && slope < 0.0 {
        -60.0 / slope / sr
    } else {
        f64::NAN
    }
}

/// White noise for the tests of the descriptors.
#[cfg(test)]
pub(crate) fn white(seed: u64, n: usize) -> Vec<f64> {
    let noise = super::render::InputMode::White { seed };
    (0..n).map(|i| noise.sample(0, i, 48_000.0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    fn sine(hz: f64, seconds: f64, sr: f64) -> Vec<f64> {
        (0..(seconds * sr) as usize)
            .map(|i| (std::f64::consts::TAU * hz * i as f64 / sr).sin())
            .collect()
    }

    fn level(signal: &[f64], sr: f64, hz: f64) -> f64 {
        level_in(signal, sr, Band::Nominal(hz))
    }

    fn level_in(signal: &[f64], sr: f64, band: Band) -> f64 {
        10.0 * power(signal, sr, band).log10()
    }

    fn nominal(hz: f64) -> (f64, f64) {
        edges(Band::Nominal(hz))
    }

    #[test]
    fn the_bands_touch_and_have_their_nominal_names() {
        for pair in NOMINAL.windows(2) {
            assert!((nominal(pair[0]).1 / nominal(pair[1]).0 - 1.0).abs() < 1e-12);
        }
        for hz in NOMINAL {
            assert!((centre(hz) / hz - 1.0).abs() < 0.013, "{hz}");
        }
        assert_eq!(centre(1000.0), 1000.0);
    }

    #[test]
    fn a_tone_is_in_its_band_and_in_no_other() {
        for sr in [44_100.0, 48_000.0, 96_000.0] {
            for hz in [50.0, 100.0, 1000.0, 16_000.0] {
                let x = sine(centre(hz), 1.5, sr);
                assert!((level(&x, sr, hz) + 3.0103).abs() < 0.02, "{hz} at {sr}");
                let place = NOMINAL.iter().position(|n| *n == hz).unwrap();
                assert!(level(&x, sr, NOMINAL[place - 1]) < -25.0, "{hz} at {sr}");
                assert!(level(&x, sr, NOMINAL[place - 2]) < -60.0, "{hz} at {sr}");
            }
        }
    }

    #[test]
    fn the_bands_add_up_to_the_sound() {
        // white noise: each band has the share of its width
        let x = white(7, (10.0 * SR) as usize);
        let whole = x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64;
        for hz in [100.0, 1000.0, 10_000.0] {
            let (low, high) = nominal(hz);
            let expected = 10.0 * (whole * (high - low) / (SR / 2.0)).log10();
            let tolerance = 4.0 / (high - low).sqrt() + 0.05;
            assert!((level(&x, SR, hz) - expected).abs() < tolerance, "{hz}");
        }
        // a tone between two bands is shared by them
        let x = sine(nominal(1000.0).1, 1.0, SR);
        let sum = power(&x, SR, Band::Nominal(1000.0)) + power(&x, SR, Band::Nominal(1250.0));
        assert!((10.0 * sum.log10() + 3.0103).abs() < 0.1);
    }

    /// Noise that falls by 60 dB in `seconds`.
    fn decay(seconds: f64, length: f64) -> Vec<f64> {
        white(3, (length * SR) as usize)
            .iter()
            .enumerate()
            .map(|(i, v)| v * 10f64.powf(-3.0 * i as f64 / SR / seconds))
            .collect()
    }

    #[test]
    fn a_decay_is_as_long_as_it_is_made() {
        for seconds in [0.3, 1.0, 2.0] {
            let got = t60(&decay(seconds, 1.5 * seconds), SR, 480);
            assert!((got / seconds - 1.0).abs() < 0.03, "{seconds}: {got}");
        }
        // two bands of one sound, each with its own time
        let x: Vec<f64> = (0..96_000)
            .map(|i| {
                let t = f64::from(i) / SR;
                let tone = |hz: f64, t60: f64| {
                    (std::f64::consts::TAU * hz * t).sin() * 10f64.powf(-3.0 * t / t60)
                };
                tone(250.0, 1.5) + tone(4000.0, 0.4)
            })
            .collect();
        for (hz, seconds) in [(250.0, 1.5), (4000.0, 0.4)] {
            let got = t60(&filter(&x, SR, Band::Nominal(hz)), SR, 480);
            assert!((got / seconds - 1.0).abs() < 0.02, "{hz}: {got}");
            // and between two frequencies
            let between = Band::Between(0.8 * hz, 1.2 * hz);
            let got = t60(&filter(&x, SR, between), SR, 480);
            assert!((got / seconds - 1.0).abs() < 0.02, "{between}: {got}");
        }
    }

    #[test]
    fn what_still_rings_has_no_time() {
        assert!(t60(&decay(2.0, 1.0), SR, 480).is_nan());
        assert!(t60(&sine(440.0, 1.0, SR), SR, 480).is_nan());
        assert!(t60(&vec![0.0; 48_000], SR, 480).is_nan());
    }

    #[test]
    fn the_filter_keeps_its_band() {
        let x = sine(1000.0, 1.0, SR);
        let rms = |y: &[f64]| {
            let y = &y[12_000..36_000];
            10.0 * (y.iter().map(|v| v * v).sum::<f64>() / y.len() as f64).log10()
        };
        let band = Band::Nominal(1000.0);
        assert!((rms(&filter(&x, SR, band)) + 3.0103).abs() < 0.001);
        // the same between the same edges
        let (low, high) = edges(band);
        let between = filter(&x, SR, Band::Between(low, high));
        let same = filter(&x, SR, band).into_iter().zip(between);
        assert!(same.fold(0.0, |m: f64, (a, b)| m.max((a - b).abs())) < 1e-12);
        // the edge is at -3 dB
        let x = sine(high, 1.0, SR);
        assert!((rms(&filter(&x, SR, band)) + 6.0206).abs() < 0.01);
    }

    #[test]
    fn a_wide_band_holds_what_is_between_its_edges() {
        let wide = Band::Between(100.0, 10_000.0);
        assert!((level_in(&sine(120.0, 4.0, SR), SR, wide) + 3.0103).abs() < 0.02);
        assert!(level_in(&sine(60.0, 4.0, SR), SR, wide) < -60.0);
        assert!(
            (level_in(&sine(3000.0, 1.0, SR), SR, Band::Between(2000.0, 5000.0)) + 3.0103).abs()
                < 0.001
        );
        // four third octaves, and one band from the first edge to the last
        let x = white(5, 96_000);
        let sum: f64 = [2000.0, 2500.0, 3150.0, 4000.0]
            .iter()
            .map(|hz| power(&x, SR, Band::Nominal(*hz)))
            .sum();
        let whole = Band::Between(nominal(2000.0).0, nominal(4000.0).1);
        assert!((level_in(&x, SR, whole) - 10.0 * sum.log10()).abs() < 0.02);
        // a narrow one is read as finely as it is narrow
        assert_eq!(transform(Band::Between(1000.0, 1010.0), SR), 32_768);
        assert_eq!(transform(Band::Between(1000.0, 9000.0), SR), 1024);
    }
}
