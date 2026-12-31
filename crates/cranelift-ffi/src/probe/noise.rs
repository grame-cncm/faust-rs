//! What a pitched sound holds beside its partials: `--describe noise` and
//! `--describe noise-band:HZ`.
//!
//! # Definition
//! Power spectra of `n` samples, a power of two that holds 16 periods of the
//! pitch asked, hop `n/2`, four-term Blackman-Harris window (F. J. Harris, *On
//! the use of windows for harmonic analysis with the discrete Fourier
//! transform*, Proc. IEEE 66, 1978: sidelobes under -92 dB). The pitch played at the
//! middle of each is that of [`super::pitch`], or the one asked where none is clear
//! within 120 cents.
//!
//! The spectrum is cut into one stretch per harmonic of that pitch, half the
//! pitch on each side. The strongest bin within an eighth of the pitch of the
//! harmonic's place is a partial when it is more than 5 times (7 dB) the mean
//! of the bins farther than 5 from it. The partial is then that bin and 5 on
//! each side, under which the noise is that mean; all the rest is noise. What lies
//! under half the pitch is noise too, but for the constant.
//!
//! - `noise`: the noise over the whole sound, dB: -20 for a noise 20 dB below
//!   the rest, 0 for a sound that has no partials there, `NaN` for a silence
//!   (under -120 dBFS, but for a constant).
//! - `noise-band:HZ` (or `LO-HI`): the level of that noise in a band, dB as
//!   `band:HZ` counts it: the difference of the two is what the partials rise
//!   above it.
//!
//! What is not at a harmonic is noise: breath, bow and hiss, but also aliasing,
//! the partials of a bell, a second note, and what a fast vibrato or a decay
//! spreads beyond 5 bins. A steady stretch reads best. A pure tone reads
//! under -75 dB, and white noise alone 0 dB within 0.5. A lone tone between two
//! partials reads up to 5 dB high: what is under them is guessed from it.

use super::bands::{self, Band};
use super::pitch;
use super::spectrum::fft;

/// The fewest periods, and so of bins between two partials.
const PERIODS: f64 = 16.0;
/// Bins of a partial on each side of its strongest.
const LOBE: usize = 5;
/// How many times the mean of the others the strongest bin of a partial is.
const PARTIAL: f64 = 5.0;
/// The mean square under which a sound is silent (-120 dBFS).
pub(crate) const SILENT: f64 = 1e-12;
/// The bins that hold a constant.
const CONSTANT: usize = 4;

/// The transform for the pitch `asked`, and for `band`.
fn transform(asked: f64, band: Option<Band>, sr: f64) -> usize {
    let periods = (PERIODS * sr / asked).ceil() as usize;
    let pitched = pitch::shortest(&[asked], sr).unwrap_or(1);
    let n = periods.max(pitched).next_power_of_two();
    band.map_or(n, |band| n.max(bands::transform(band, sr)))
}

/// The fewest samples a stretch needs for one spectrum at every pitch of
/// `asked`; `None` when none of them is followed.
pub(crate) fn shortest(asked: &[f64], band: Option<Band>, sr: f64) -> Option<usize> {
    let mut longest = None;
    let mut last = f64::NAN;
    for hz in asked {
        // a track repeats its pitch
        if *hz != last && pitch::is_followed(*hz) {
            longest = longest.max(Some(transform(*hz, band, sr)));
        }
        last = *hz;
    }
    longest
}

/// Splits the spectrum `power` of a sound of pitch `spacing`, in bins: what
/// is left in it is the noise.
fn remove_partials(power: &mut [f64], spacing: f64) {
    let search = (spacing / 8.0) as usize;
    let mut k = 1.0;
    loop {
        let place = k * spacing;
        let from = (place - 0.5 * spacing).round() as usize;
        let to = ((place + 0.5 * spacing).round() as usize).min(power.len());
        let near = place.round() as usize;
        if near >= power.len() {
            return;
        }
        let first = near - search;
        let mut best = first;
        for i in first..=(near + search).min(power.len() - 1) {
            if power[i] > power[best] {
                best = i;
            }
        }
        let partial = best.saturating_sub(LOBE).max(from)..(best + LOBE + 1).min(to);
        let others = to - from - partial.len();
        let sum: f64 = power[from..partial.start].iter().sum::<f64>()
            + power[partial.end..to].iter().sum::<f64>();
        let mean = if others > 0 { sum / others as f64 } else { 0.0 };
        if power[best] > PARTIAL * mean {
            power[partial].fill(mean);
        }
        k += 1.0;
    }
}

/// The noise of a stretch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Noise {
    /// Its mean square, in the band asked when one is.
    pub(crate) noise: f64,
    /// That of the sound, but for the constant.
    pub(crate) whole: f64,
}

/// The noise of `signal` against `asked`, the pitch asked at each of its
/// samples, over it or in `band`; `None` when nothing could be read.
pub(crate) fn split(signal: &[f64], asked: &[f64], sr: f64, band: Option<Band>) -> Option<Noise> {
    let mut window: Vec<f64> = Vec::new();
    let mut squares = 0.0;
    let (mut noise, mut whole, mut frames) = (0.0, 0.0, 0.0);
    let hop = (pitch::HOP_SECONDS * sr).round().max(1.0) as usize;
    let mut start = 0;
    while start < signal.len() {
        let hz = asked[start];
        let n = pitch::is_followed(hz).then(|| transform(hz, band, sr));
        // a higher pitch after one that has no room may have some
        let Some(n) = n.filter(|n| start + n <= signal.len()) else {
            start += hop;
            continue;
        };
        let (x, want) = (&signal[start..start + n], &asked[start..start + n]);
        start += n / 2;
        if !pitch::is_steady(want) {
            continue;
        }
        if window.len() != n {
            window = blackman_harris(n);
            squares = window.iter().map(|w| w * w).sum();
        }
        let mut re: Vec<f64> = x.iter().zip(&window).map(|(x, w)| x * w).collect();
        let mut im = vec![0.0; n];
        fft(&mut re, &mut im);
        let mut power: Vec<f64> = (0..n / 2).map(|k| re[k] * re[k] + im[k] * im[k]).collect();
        power[..CONSTANT].fill(0.0);
        let scale = 2.0 / (n as f64 * squares);
        whole += scale * power.iter().sum::<f64>();
        let played = pitch::at_the_middle(x, want, sr);
        remove_partials(&mut power, played * n as f64 / sr);
        noise += scale
            * match band {
                Some(band) => bands::within(&power, n, sr, bands::edges(band)),
                None => power.iter().sum::<f64>(),
            };
        frames += 1.0;
    }
    (frames > 0.0).then_some(Noise {
        noise: noise / frames,
        whole: whole / frames,
    })
}

/// The periodic four-term window of Harris, -92 dB.
fn blackman_harris(n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| {
            let t = std::f64::consts::TAU * i as f64 / n as f64;
            0.35875 - 0.48829 * t.cos() + 0.14128 * (2.0 * t).cos() - 0.01168 * (3.0 * t).cos()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::bands::white;
    use super::*;

    const SR: f64 = 48_000.0;

    /// Twenty harmonics, and their mean square.
    fn tone(hz: impl Fn(f64) -> f64, seconds: f64) -> Vec<f64> {
        let mut phase = 0.0_f64;
        (0..(seconds * SR) as usize)
            .map(|i| {
                let f = hz(i as f64 / SR);
                phase = (phase + f / SR).fract();
                (1..=20)
                    .take_while(|k| f64::from(*k) * f < 0.45 * SR)
                    .map(|k| (std::f64::consts::TAU * f64::from(k) * phase).sin() / f64::from(k))
                    .sum::<f64>()
                    * 0.2
            })
            .collect()
    }

    fn mean_square(x: &[f64]) -> f64 {
        x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64
    }

    fn share(x: &[f64], hz: f64) -> f64 {
        let noise = split(x, &vec![hz; x.len()], SR, None).unwrap();
        10.0 * (noise.noise / noise.whole).log10()
    }

    /// `x` with a white noise `below` dB under it.
    fn with_noise(x: &[f64], below: f64) -> Vec<f64> {
        let n = white(5, x.len());
        let gain = (mean_square(x) / mean_square(&n) / 10f64.powf(below / 10.0)).sqrt();
        x.iter().zip(&n).map(|(a, b)| a + gain * b).collect()
    }

    #[test]
    fn a_tone_has_no_noise_and_a_noise_no_partials() {
        for hz in [41.2, 196.0, 440.0, 1760.0, 4186.0] {
            for off in [0.0, 37.0, -80.0] {
                let x = tone(|_| hz * pitch::ratio(off), 1.0);
                let db = share(&x, hz);
                assert!(db < -75.0, "{hz} {off}: {db}");
            }
            let db = share(&white(2, 48_000), hz);
            assert!((-0.5..=0.0).contains(&db), "{hz}: {db}");
        }
        // an octave above is made of partials too
        assert!(share(&tone(|_| 440.0, 1.0), 220.0) < -75.0);
        let silence = split(&[0.0; 48_000], &[440.0; 48_000], SR, None).unwrap();
        assert_eq!(silence.whole, 0.0);
        assert!(split(&[0.0; 48_000], &[0.0; 48_000], SR, None).is_none());
    }

    #[test]
    fn the_noise_under_a_tone_is_measured() {
        for hz in [55.0, 440.0, 1760.0] {
            let x = tone(|_| hz, 2.0);
            for below in [10.0, 20.0, 40.0, 60.0] {
                let db = share(&with_noise(&x, below), hz);
                // over the sum of the two
                let expected = -10.0 * (1.0 + 10f64.powf(below / 10.0)).log10();
                assert!((db - expected).abs() < 0.6, "{hz} {below}: {db} {expected}");
            }
        }
    }

    #[test]
    fn the_noise_of_a_band_is_that_of_the_band() {
        let x = tone(|_| 440.0, 4.0);
        let mixed = with_noise(&x, 20.0);
        let noise: Vec<f64> = mixed.iter().zip(&x).map(|(a, b)| a - b).collect();
        let third_octaves = [400.0, 1000.0, 5000.0, 12_500.0].map(Band::Nominal);
        for band in third_octaves
            .into_iter()
            .chain([Band::Between(2000.0, 5000.0)])
        {
            let got = split(&mixed, &vec![440.0; x.len()], SR, Some(band)).unwrap();
            let expected = bands::power(&noise, SR, band);
            let off = 10.0 * (got.noise / expected).log10();
            assert!(off.abs() < 0.6, "{band}: {off}");
        }
    }

    #[test]
    fn a_change_of_the_pitch_asked_is_left_out() {
        let hz = |t: f64| if t < 0.5 { 220.0 } else { 330.0 };
        let x = tone(hz, 1.0);
        let asked: Vec<f64> = (0..x.len()).map(|i| hz(i as f64 / SR)).collect();
        let noise = split(&x, &asked, SR, None).unwrap();
        assert!(noise.noise / noise.whole < 1e-7, "{noise:?}");
        // one small enough to be followed: the pitch is the one played there
        let hz = |t: f64| 220.0 * pitch::ratio(if t < 0.5 { 0.0 } else { 45.0 });
        let x = tone(|_| 220.0 * pitch::ratio(45.0), 1.0);
        let asked: Vec<f64> = (0..x.len()).map(|i| hz(i as f64 / SR)).collect();
        let noise = split(&x, &asked, SR, None).unwrap();
        assert!(noise.noise / noise.whole < 1e-7, "{noise:?}");
        // and a low pitch at the end hides no higher one after it
        let asked: Vec<f64> = (0..x.len())
            .map(|i| if i < 30_000 { 25.0 } else { 220.0 })
            .collect();
        let noise = split(&x[18_000..], &asked[18_000..], SR, None).unwrap();
        assert!(noise.noise / noise.whole < 1e-7, "{noise:?}");
    }
}
