//! Clicks: `--describe click` and `--describe click-at`.
//!
//! # Definition
//! A click is a jump of a sound or of its slope that nothing around it
//! explains. The second difference `|x[n+1] - 2 x[n] + x[n-1]|` of an output
//! is compared with the largest one from 2 to 50 ms before and after, or with
//! 1e-5 (-100 dBFS) where the sound is quieter:
//!
//! - a sound that repeats at 20 Hz or more, however sharp its edges, has the
//!   same jumps around and reads about 0 dB; a noise reads 1 to 4 dB;
//! - a cut, a step or a corner in a smooth sound reads tens of dB: more at a higher
//!   sample rate, where a smooth sound bends less from a sample to the next.
//!
//! `click` is the largest ratio of a stretch over every output, dB (`-inf` for
//! a silence), `click-at` when it is, in seconds from the window's start, `NaN` under
//! 6 dB: nothing there is a click.
//!
//! Jumps that repeat within 50 ms hide one another: a control read once per block, a
//! train of clicks at 20 Hz or more, are a buzz, not clicks. The onset of a
//! struck sound is a corner, and reads as one: measure after it. What
//! happens at the first and the last sample of the window has no neighbour and is
//! not seen.

/// The surroundings, seconds: from here
const NEAR_SECONDS: f64 = 0.002;
/// to there.
const FAR_SECONDS: f64 = 0.05;
/// The jump under which nothing is heard (-100 dBFS).
const FLOOR: f64 = 1e-5;
/// The ratio from which there is a click (6 dB).
const CLICK: f64 = 2.0;

/// The fewest samples of a window whose clicks have surroundings.
pub(crate) fn shortest(sr: f64) -> usize {
    (2.0 * FAR_SECONDS * sr).round() as usize
}

/// The largest of `x[i..i + n]` for each `i`, what lies beyond the end being 0.
fn sliding_max(x: &[f64], n: usize) -> Vec<f64> {
    let mut largest = vec![0.0; x.len()];
    // the candidates, the largest last, from the end of `x`
    let mut queue = std::collections::VecDeque::new();
    for i in (0..x.len()).rev() {
        while queue.back().is_some_and(|&k: &usize| x[k] <= x[i]) {
            queue.pop_back();
        }
        queue.push_back(i);
        if queue.front().is_some_and(|&k| k >= i + n) {
            queue.pop_front();
        }
        largest[i] = queue.front().map_or(0.0, |&k| x[k]);
    }
    largest
}

/// At each sample, how many times its jump is the largest around it, the
/// outputs' largest.
pub(crate) fn track(channels: &[Vec<f64>], sr: f64) -> Vec<f64> {
    let near = ((NEAR_SECONDS * sr).round() as usize).max(2);
    let far = ((FAR_SECONDS * sr).round() as usize).max(near);
    let mut ratios = vec![0.0; channels.first().map_or(0, Vec::len)];
    for x in channels {
        // as many zeros before the start as the surroundings reach
        let mut jumps = vec![0.0; far + x.len()];
        for n in 1..x.len().saturating_sub(1) {
            jumps[far + n] = (x[n + 1] - 2.0 * x[n] + x[n - 1]).abs();
        }
        let around = sliding_max(&jumps, far - near + 1);
        for (n, ratio) in ratios.iter_mut().enumerate() {
            let after = around.get(far + n + near).copied().unwrap_or(0.0);
            let level = jumps[far + n] / around[n].max(after).max(FLOOR);
            *ratio = level.max(*ratio);
        }
    }
    ratios
}

/// The largest ratio of a stretch of [`track`], dB.
pub(crate) fn largest(ratios: &[f64]) -> f64 {
    20.0 * ratios.iter().copied().fold(0.0, f64::max).log10()
}

/// Where the click of a stretch of [`track`] is, in samples: the first of its
/// largest ratios, but for the last digits. `None` when there is none.
pub(crate) fn place(ratios: &[f64]) -> Option<usize> {
    let largest = ratios.iter().copied().fold(0.0, f64::max);
    if largest < CLICK {
        return None;
    }
    ratios.iter().position(|r| *r >= largest * (1.0 - 1e-6))
}

#[cfg(test)]
mod tests {
    use super::super::bands::white;
    use super::*;

    const SR: f64 = 48_000.0;

    fn made(f: impl Fn(f64) -> f64) -> Vec<f64> {
        (0..48_000).map(|i| f(f64::from(i) / SR)).collect()
    }

    fn sine(hz: f64, t: f64) -> f64 {
        0.5 * (std::f64::consts::TAU * hz * t).sin()
    }

    fn click(x: Vec<f64>) -> (f64, Option<usize>) {
        let ratios = track(&[x], SR);
        (largest(&ratios), place(&ratios))
    }

    #[test]
    fn the_largest_of_the_samples_to_come() {
        let x = [3.0, 1.0, 2.0, 0.0, 5.0, 4.0];
        assert_eq!(sliding_max(&x, 1), x);
        assert_eq!(sliding_max(&x, 3), [3.0, 2.0, 5.0, 5.0, 5.0, 4.0]);
        assert_eq!(sliding_max(&x, 9), [5.0, 5.0, 5.0, 5.0, 5.0, 4.0]);
    }

    #[test]
    fn a_sound_that_repeats_and_a_noise_have_none() {
        for hz in [20.5, 110.0, 440.0, 5000.0] {
            let saw = |t: f64| (hz * t).fract() - 0.5;
            for x in [made(|t| sine(hz, t)), made(saw)] {
                let (db, place) = click(x);
                assert!(db < 1.0 && place.is_none(), "{hz}: {db}");
            }
        }
        for seed in 1..6 {
            let (db, place) = click(white(seed, 48_000));
            assert!((0.0..5.0).contains(&db) && place.is_none(), "{db}");
        }
        assert_eq!(click(vec![0.0; 48_000]), (f64::NEG_INFINITY, None));
        // too quiet to be heard
        assert!(
            click(made(|t| if t < 0.5 { 0.0 } else { 0.9e-5 }))
                .1
                .is_none()
        );
    }

    #[test]
    fn a_cut_a_step_and_a_corner_are_found_where_they_are() {
        let jumped = made(|t| sine(440.0, t) * if t < 0.4 { 0.3 } else { 1.0 });
        let cut = made(|t| if t < 0.4004 { sine(440.0, t) } else { 0.0 });
        let corner = made(|t| sine(440.0, t) + (t - 0.4).max(0.0) * 1000.0);
        let step = made(|t| if t < 0.4 { 0.1 } else { 0.2 });
        for (name, x, db) in [
            ("cut", cut, 40.0),
            ("corner", corner, 20.0),
            ("step", step, 79.0),
        ] {
            let (got, place) = click(x);
            assert!(got > db, "{name}: {got}");
            let place = place.unwrap();
            assert!((19_198..19_222).contains(&place), "{name}: {place}");
        }
        // a jump where the sound is 0 is a corner only
        assert!(click(jumped).0 > 10.0);
        // the same in 10 ms is none
        let faded = made(|t| sine(440.0, t) * ((0.4 - t) / 0.01).clamp(0.0, 1.0));
        let (got, place) = click(faded);
        assert!(got < 6.0 && place.is_none(), "{got}");
    }

    #[test]
    fn one_output_is_enough_and_close_clicks_hide_one_another() {
        let quiet = made(|t| sine(440.0, t));
        let mut clicked = quiet.clone();
        clicked[20_000] += 0.2;
        let ratios = track(&[quiet, clicked.clone()], SR);
        assert_eq!(place(&ratios), Some(20_000));
        assert!((largest(&ratios) - click(clicked.clone()).0).abs() < 1e-9);
        // 0.2 twice over the bend of the sine
        let bend = 0.5 * (std::f64::consts::TAU * 440.0 / SR).powi(2);
        let expected = 20.0 * (0.4 / bend).log10();
        assert!((largest(&ratios) - expected).abs() < 0.1, "{expected}");
        clicked[20_000 + 1000] += 0.2;
        assert!(click(clicked).0 < 1.0);
    }
}
