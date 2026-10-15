//! `libraries/spectral.lib` (prefix `sp`): the real FFT pair in the
//! half-spectrum layout (bins `0 .. N/2` as `N+2` interleaved signals), the
//! polar conversions, the Hann/Hann STFT wrappers, and the
//! `tests/corpus/spectral_*.dsp` examples built on them (guide:
//! `docs/interleave-fft-guide-en.md`).
//!
//! The tests are self-contained. The real `spectral.lib` and
//! `interleave.lib` are compiled, but `analyzers.lib` is replaced by a
//! test-local stand-in written to a temporary directory: a direct DFT with
//! the documented conventions of faustlibraries' `an.fft` (interleaved
//! complex bus, unscaled), `an.ifft` (conjugate kernel, scaled by `1/N`) and
//! `an.c_select_pos_freqs` (bins `0 .. N/2`). The examples are compiled at
//! N = 32 instead of 1024 (their `N = 1024;` line is rewritten), which keeps
//! the direct DFT small. Over the real `analyzers.lib`, `rfft`/`irfft` agree
//! with hand-written full-spectrum references to 1e-15, and the examples at
//! N = 256 and 1024 were checked with `faustprobe` (journal 2026-10-14).

use std::f64::consts::PI;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use codegen::backends::interp::opcode::FbcOpcode;
use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use compiler::{Compiler, SignalFirLane};

/// Test-local stand-in for the three `analyzers.lib` functions the library
/// uses.
const ANALYZERS_STUB: &str = r#"
fft(N) = dft(N, -1.0, 1.0);
ifft(N) = dft(N, 1.0, 1.0 / N);
c_select_pos_freqs(N) = par(i, N / 2 + 1, (_, _)), par(i, N / 2 - 1, (!, !));
dft(N, s, g) = par(i, 2 * N, _) <: par(k, N, (re(k), im(k)))
with {
    w(k, n) = 2.0 * 3.14159265358979323846 * k * n / N;
    re(k) = par(n, N, (*(cos(w(k, n))), *(0.0 - s * sin(w(k, n))))) :> *(g);
    im(k) = par(n, N, (*(s * sin(w(k, n))), *(cos(w(k, n))))) :> *(g);
};
"#;

/// The size the corpus examples are compiled at.
const EXAMPLE_N: usize = 32;

fn workspace_dir(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join(rel)
}

/// A fresh temporary directory for one test, holding the program and,
/// when `with_analyzers` is set, the `analyzers.lib` stand-in.
fn scratch_dir(stem: &str, with_analyzers: bool) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "faust-rs-spectral-lib-{stem}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("create the scratch directory");
    if with_analyzers {
        std::fs::write(dir.join("analyzers.lib"), ANALYZERS_STUB).expect("write the stand-in");
    }
    dir
}

fn compile(dir: &Path, stem: &str, source: &str) -> Result<String, String> {
    let path = dir.join(format!("{stem}.dsp"));
    std::fs::write(&path, source).expect("write the program");
    Compiler::new()
        .compile_file_to_interp_with_lane(
            &path,
            &[dir.to_path_buf(), workspace_dir("libraries")],
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .map_err(|e| e.to_string())
}

/// A control change at a frame: `(frame, label, value)`.
type Event<'a> = (usize, &'a str, f32);

/// Compiles `source` (with the stand-in) and renders `frames` samples with
/// `inputs[c][t]` on input `c`, applying `events` at their frames.
fn render_with(
    stem: &str,
    source: &str,
    inputs: &[Vec<f32>],
    frames: usize,
    events: &[Event<'_>],
) -> Vec<Vec<f32>> {
    let dir = scratch_dir(stem, true);
    let fbc = compile(&dir, stem, source).unwrap_or_else(|e| panic!("{stem}: {e}"));
    let _ = std::fs::remove_dir_all(&dir);
    let mut factory = read_fbc::<f32>(&mut Cursor::new(fbc)).expect("parse the bytecode");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    assert_eq!(
        usize::try_from(instance.get_num_inputs()).expect("inputs"),
        inputs.len(),
        "input count of {stem}"
    );
    let ui = instance.ui_instructions().to_vec();
    let outputs = usize::try_from(instance.get_num_outputs()).expect("outputs");
    let mut out = vec![vec![0.0_f32; frames]; outputs];
    let mut bounds: Vec<usize> = events.iter().map(|e| e.0).collect();
    bounds.push(frames);
    let mut start = 0;
    for (i, &end) in bounds.iter().enumerate() {
        if end > start {
            let input_slices: Vec<&[f32]> = inputs.iter().map(|c| &c[start..end]).collect();
            let mut slices: Vec<&mut [f32]> = out.iter_mut().map(|c| &mut c[start..end]).collect();
            instance
                .try_compute(
                    i32::try_from(end - start).expect("frames"),
                    &input_slices,
                    &mut slices,
                )
                .expect("compute");
            start = end;
        }
        if let Some(&(_, label, value)) = events.get(i) {
            // A control, not a group: the top box is labelled after the file.
            let zone = ui
                .iter()
                .find(|instr| {
                    instr.label == label
                        && matches!(
                            instr.opcode,
                            FbcOpcode::AddButton
                                | FbcOpcode::AddCheckButton
                                | FbcOpcode::AddHorizontalSlider
                                | FbcOpcode::AddVerticalSlider
                                | FbcOpcode::AddNumEntry
                        )
                })
                .unwrap_or_else(|| panic!("{stem}: no control {label}"))
                .offset;
            instance.set_real_zone(zone, value);
        }
    }
    out
}

fn render(stem: &str, source: &str, inputs: &[Vec<f32>], frames: usize) -> Vec<Vec<f32>> {
    render_with(stem, source, inputs, frames, &[])
}

/// The corpus example `spectral_<name>_1024.dsp` with N = `EXAMPLE_N`.
fn example(name: &str) -> String {
    let path = workspace_dir("tests/corpus").join(format!("spectral_{name}_1024.dsp"));
    let text = std::fs::read_to_string(&path).expect("read the example");
    assert_eq!(
        text.matches("\nN = 1024;\n").count(),
        1,
        "{name}: one N line"
    );
    text.replace("\nN = 1024;\n", &format!("\nN = {EXAMPLE_N};\n"))
}

/// Deterministic values in `[-1, 1)`.
fn values(seed: u64, n: usize) -> Vec<f64> {
    let mut state = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
    (0..n)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let top = u32::try_from(state >> 40).expect("24 bits");
            f64::from(top) / f64::from(1_u32 << 23) - 1.0
        })
        .collect()
}

#[allow(clippy::cast_possible_truncation)]
fn to_f32(x: &[f64]) -> Vec<f32> {
    x.iter().map(|&v| v as f32).collect()
}

/// A sine of amplitude `amp` centred on bin `k` of an `EXAMPLE_N` frame.
fn bin_sine(amp: f64, k: usize, frames: usize) -> Vec<f64> {
    (0..frames)
        .map(|t| amp * (2.0 * PI * (k * t) as f64 / EXAMPLE_N as f64).sin())
        .collect()
}

/// Renders a stateless frame program on constant inputs and returns its
/// outputs at the first sample.
fn frame_outputs(stem: &str, source: &str, inputs: &[f64]) -> Vec<f64> {
    let channels: Vec<Vec<f32>> = inputs.iter().map(|&v| to_f32(&[v; 4])).collect();
    render(stem, source, &channels, 4)
        .iter()
        .map(|channel| f64::from(channel[0]))
        .collect()
}

fn assert_close(stem: &str, got: &[f64], want: &[f64], tolerance: f64) {
    assert_eq!(got.len(), want.len(), "{stem}: output count");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert!(
            (g - w).abs() <= tolerance,
            "{stem}: output {i} is {g}, expected {w} (tolerance {tolerance})"
        );
    }
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

/// Power of `x` in each bin of an `x.len()`-point DFT, bins `0 .. len/2`.
fn power_spectrum(x: &[f32]) -> Vec<f64> {
    let n = x.len();
    (0..=n / 2)
        .map(|k| {
            let (mut re, mut im) = (0.0, 0.0);
            for (t, &v) in x.iter().enumerate() {
                let w = 2.0 * PI * ((k * t) % n) as f64 / n as f64;
                re += f64::from(v) * w.cos();
                im -= f64::from(v) * w.sin();
            }
            re * re + im * im
        })
        .collect()
}

/// `Re X[k], Im X[k]` for `k = 0 .. N/2`, `X[k] = Σ x[n] e^{-2iπkn/N}`.
fn rfft_reference(x: &[f64]) -> Vec<f64> {
    let n = x.len();
    let mut out = Vec::with_capacity(n + 2);
    for k in 0..=n / 2 {
        let (mut re, mut im) = (0.0, 0.0);
        for (j, &v) in x.iter().enumerate() {
            let w = 2.0 * PI * ((k * j) % n) as f64 / n as f64;
            re += v * w.cos();
            im -= v * w.sin();
        }
        out.push(re);
        out.push(im);
    }
    out
}

/// The real inverse of a half spectrum: the upper half rebuilt as conjugates,
/// the imaginary parts of DC and Nyquist dropped, scaled by `1/N`.
fn irfft_reference(half: &[f64]) -> Vec<f64> {
    let n = half.len() - 2;
    (0..n)
        .map(|j| {
            let mut sum = half[0] + half[n] * if j % 2 == 0 { 1.0 } else { -1.0 };
            for k in 1..n / 2 {
                let w = 2.0 * PI * ((k * j) % n) as f64 / n as f64;
                sum += 2.0 * (half[2 * k] * w.cos() - half[2 * k + 1] * w.sin());
            }
            sum / n as f64
        })
        .collect()
}

// --------------------------------------------------------------- real FFT

#[test]
fn rfft_gives_bins_zero_to_half_interleaved() {
    for n in [4_usize, 8, 16] {
        let x = values(n as u64, n);
        let source = format!("sp = library(\"spectral.lib\");\nprocess = sp.rfft({n});\n");
        let got = frame_outputs(&format!("rfft_{n}"), &source, &x);
        assert_eq!(got.len(), n + 2, "rfft({n}) has N+2 outputs");
        assert_close(&format!("rfft({n})"), &got, &rfft_reference(&x), 1e-5);
    }
}

#[test]
fn irfft_rebuilds_the_conjugate_half_and_ignores_dc_and_nyquist_imaginary_parts() {
    for n in [4_usize, 8, 16] {
        // An arbitrary half spectrum: not the transform of anything in
        // particular, with non-zero imaginary parts on DC and Nyquist.
        let half = values(100 + n as u64, n + 2);
        assert!(half[1] != 0.0 && half[n + 1] != 0.0);
        let source = format!("sp = library(\"spectral.lib\");\nprocess = sp.irfft({n});\n");
        let got = frame_outputs(&format!("irfft_{n}"), &source, &half);
        assert_close(&format!("irfft({n})"), &got, &irfft_reference(&half), 1e-5);
    }
}

#[test]
fn rfft_then_irfft_is_the_identity() {
    for n in [4_usize, 8, 16] {
        let x = values(200 + n as u64, n);
        let source =
            format!("sp = library(\"spectral.lib\");\nprocess = sp.rfft({n}) : sp.irfft({n});\n");
        let got = frame_outputs(&format!("roundtrip_{n}"), &source, &x);
        assert_close(&format!("rfft : irfft ({n})"), &got, &x, 1e-5);
    }
}

/// A phase rotation `e^{-2iπkd/N}` on every bin is a circular delay by `d`
/// of the frame. A gain cannot tell a missing conjugate in `irfft`; a phase
/// rotation can: without it, the upper half rotates the wrong way.
#[test]
fn a_phase_rotation_between_rfft_and_irfft_is_a_circular_delay() {
    let n = 16_usize;
    let d = 3_usize;
    let x = values(300, n);
    let source = format!(
        "sp = library(\"spectral.lib\");
N = {n};
d = {d};
rot(k, re, im) = re * c - im * s, re * s + im * c
with {{ c = cos(-2.0 * 3.14159265358979323846 * k * d / N);
       s = sin(-2.0 * 3.14159265358979323846 * k * d / N); }};
process = sp.rfft(N) : par(k, N / 2 + 1, rot(k)) : sp.irfft(N);
"
    );
    let got = frame_outputs("rotation", &source, &x);
    let want: Vec<f64> = (0..n).map(|j| x[(j + n - d) % n]).collect();
    assert_close("rotation", &got, &want, 1e-5);
}

#[test]
fn interleave_rfft_then_irfft_is_a_delay_of_n_minus_one() {
    let n = 8_usize;
    let frames = 8 * n + 5;
    let x = values(400, frames);
    let source = format!(
        "il = library(\"interleave.lib\");\nsp = library(\"spectral.lib\");\n\
         process = il.interleave({n}, sp.rfft({n}) : sp.irfft({n}));\n"
    );
    let got = &render("interleave", &source, &[to_f32(&x)], frames)[0];
    let got: Vec<f64> = got.iter().map(|&v| f64::from(v)).collect();
    let want: Vec<f64> = (0..frames)
        .map(|t| if t + 1 >= n { x[t + 1 - n] } else { 0.0 })
        .collect();
    assert_close("interleave(rfft : irfft)", &got, &want, 1e-5);
}

/// `rfft`/`irfft` import `analyzers.lib` in their own `with` scope: the
/// conversions, and `interleave.lib`, never read it. An `analyzers.lib` that
/// does not parse shadows any installed one (explicit search paths come
/// first): `sp.polar` must compile, `sp.rfft` must not.
#[test]
fn only_the_fft_functions_read_analyzers_lib() {
    let dir = scratch_dir("broken_analyzers", false);
    std::fs::write(dir.join("analyzers.lib"), "this is not ( Faust\n")
        .expect("write the broken library");
    let interleave = compile(
        &dir,
        "interleave",
        "il = library(\"interleave.lib\");\nprocess = il.interleave(4, par(i, 4, _));\n",
    );
    let polar = compile(
        &dir,
        "polar",
        "sp = library(\"spectral.lib\");\nprocess = sp.topolar(8) : sp.tocart(8);\n",
    );
    let with_rfft = compile(
        &dir,
        "with_rfft",
        "sp = library(\"spectral.lib\");\nprocess = sp.rfft(4) : sp.irfft(4);\n",
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        interleave.is_ok(),
        "interleave: {}",
        interleave.unwrap_err()
    );
    assert!(polar.is_ok(), "polar conversions: {}", polar.unwrap_err());
    let error = with_rfft.expect_err("rfft must read the broken analyzers.lib");
    assert!(
        error.contains("analyzers.lib"),
        "the error names the library: {error}"
    );
}

// ------------------------------------------------------ polar conversions

#[test]
fn topolar_gives_magnitude_and_phase_of_each_bin_and_tocart_inverts_it() {
    let n = 8_usize;
    let x = values(500, n);
    let cartesian = rfft_reference(&x);
    let polar: Vec<f64> = cartesian
        .chunks(2)
        .flat_map(|b| [b[0].hypot(b[1]), b[1].atan2(b[0])])
        .collect();
    let source =
        format!("sp = library(\"spectral.lib\");\nprocess = sp.rfft({n}) : sp.topolar({n});\n");
    let got = frame_outputs("topolar", &source, &x);
    assert_eq!(got.len(), n + 2);
    for (k, (g, w)) in got.chunks(2).zip(polar.chunks(2)).enumerate() {
        assert!(
            (g[0] - w[0]).abs() <= 1e-5,
            "magnitude of bin {k}: {} vs {}",
            g[0],
            w[0]
        );
        // A real bin of ±0 imaginary part may come out at ±π: compare angles.
        let dphi = (g[1] - w[1]).rem_euclid(2.0 * PI);
        let dphi = dphi.min(2.0 * PI - dphi);
        assert!(
            w[0] < 1e-6 || dphi <= 1e-4,
            "phase of bin {k}: {} vs {}",
            g[1],
            w[1]
        );
    }
    let source = format!(
        "sp = library(\"spectral.lib\");\nprocess = sp.rfft({n}) : sp.topolar({n}) : sp.tocart({n});\n"
    );
    let got = frame_outputs("tocart", &source, &x);
    assert_close("topolar : tocart", &got, &cartesian, 1e-5);
}

#[test]
fn princarg_wraps_to_minus_pi_pi() {
    let p = [0.0, 1.0, -1.0, 3.0 * PI, -3.0 * PI + 0.25, 7.0, -7.0, 100.0];
    let source = format!(
        "sp = library(\"spectral.lib\");\nprocess = par(i, {}, sp.princarg);\n",
        p.len()
    );
    let got = frame_outputs("princarg", &source, &p);
    for (g, &x) in got.iter().zip(&p) {
        assert!((-PI - 1e-5..PI + 1e-5).contains(g), "princarg({x}) = {g}");
        let d = (g - x).rem_euclid(2.0 * PI);
        assert!(
            d.min(2.0 * PI - d) <= 1e-4,
            "princarg({x}) = {g} is not x mod 2π"
        );
    }
}

// ------------------------------------------------------------------- STFT

#[test]
fn stft_with_an_identity_effect_in_polar_form_is_a_delay_of_n_minus_one() {
    let n = 16_usize;
    let frames = 12 * n;
    let x = values(600, frames);
    let source = format!(
        "sp = library(\"spectral.lib\");\nprocess = sp.stft({n}, sp.polarfx({n}, \\(k, m, p).(m, p)));\n"
    );
    let got = &render("stft_identity", &source, &[to_f32(&x)], frames)[0];
    // Full overlap from the fourth frame on.
    for t in 2 * n..frames {
        let want = x[t + 1 - n];
        assert!(
            (f64::from(got[t]) - want).abs() <= 1e-4,
            "frame {t}: {} vs {want}",
            got[t]
        );
    }
}

/// `stft2` frames two streams together: an effect that keeps the bins of
/// one input returns that input, delayed by N - 1.
#[test]
fn stft2_pairs_the_bins_of_its_two_inputs() {
    let n = 16_usize;
    let frames = 12 * n;
    let a = values(700, frames);
    let b = values(800, frames);
    for (keep, want) in [("(_, _, !, !)", &a), ("(!, !, _, _)", &b)] {
        let source = format!(
            "sp = library(\"spectral.lib\");\nprocess = sp.stft2({n}, par(k, {n} / 2 + 1, {keep}));\n"
        );
        let got = &render("stft2", &source, &[to_f32(&a), to_f32(&b)], frames)[0];
        for t in 2 * n..frames {
            assert!(
                (f64::from(got[t]) - want[t + 1 - n]).abs() <= 1e-4,
                "{keep}, frame {t}: {} vs {}",
                got[t],
                want[t + 1 - n]
            );
        }
    }
}

// --------------------------------------------------------------- examples

/// Frames after which every output sample comes from full frames.
const SETTLED: usize = 4 * EXAMPLE_N;

#[test]
fn example_gate_passes_a_sine_above_the_threshold_and_removes_one_below() {
    let frames = 16 * EXAMPLE_N;
    let source = example("gate");
    // -40 dB by default: 0.5 (-6 dB) passes, 0.001 (-60 dB) does not.
    let loud = bin_sine(0.5, 4, frames);
    let got = &render("gate_loud", &source, &[to_f32(&loud)], frames)[0];
    for t in SETTLED..frames {
        let want = loud[t + 1 - EXAMPLE_N];
        assert!((f64::from(got[t]) - want).abs() <= 1e-4, "loud, frame {t}");
    }
    let quiet = bin_sine(0.001, 4, frames);
    let got = &render("gate_quiet", &source, &[to_f32(&quiet)], frames)[0];
    assert!(
        rms(&got[SETTLED..]) < 1e-7,
        "quiet sine not removed: {}",
        rms(&got[SETTLED..])
    );
}

/// Bin 3 advances by 3π/2 per hop of 8 samples: smoothing (re, im) averages
/// rotating vectors, smoothing the magnitude does not.
#[test]
fn example_blur_keeps_a_steady_sine_where_cartesian_smoothing_cancels_it() {
    let frames = 40 * EXAMPLE_N;
    let x = bin_sine(0.5, 3, frames);
    let input = rms(&to_f32(&x[SETTLED..]));
    let got = &render("blur", &example("blur"), &[to_f32(&x)], frames)[0];
    let polar = rms(&got[20 * EXAMPLE_N..]);
    assert!(
        (polar / input - 1.0).abs() < 0.02,
        "polar blur: {polar} vs input {input}"
    );
    let cartesian_source = format!(
        "sp = library(\"spectral.lib\");\nN = {EXAMPLE_N};\nsmooth = *(1 - 0.9) : + ~ *(0.9);\n\
         process = sp.stft(N, par(k, N / 2 + 1, (smooth, smooth)));\n"
    );
    let got = &render("blur_cartesian", &cartesian_source, &[to_f32(&x)], frames)[0];
    let cartesian = rms(&got[20 * EXAMPLE_N..]);
    assert!(
        cartesian < 0.2 * input,
        "cartesian blur: {cartesian} vs input {input}"
    );
}

#[test]
fn example_robot_repeats_every_hop() {
    let frames = 16 * EXAMPLE_N;
    let hop = EXAMPLE_N / 4;
    let x = bin_sine(0.5, 3, frames);
    let got = &render("robot", &example("robot"), &[to_f32(&x)], frames)[0];
    assert!(rms(&got[SETTLED..]) > 0.05, "robot is silent");
    for t in SETTLED..frames - hop {
        assert!(
            (got[t] - got[t + hop]).abs() <= 1e-4,
            "frame {t}: {} vs {} one hop later",
            got[t],
            got[t + hop]
        );
    }
}

#[test]
fn example_whisper_keeps_energy_but_no_longer_follows_the_input() {
    let frames = 32 * EXAMPLE_N;
    let x = bin_sine(0.5, 3, frames);
    let got = &render("whisper", &example("whisper"), &[to_f32(&x)], frames)[0];
    let out = &got[SETTLED..];
    assert!(out.iter().all(|v| v.is_finite()), "non-finite output");
    let input = &x[SETTLED + 1 - EXAMPLE_N..frames + 1 - EXAMPLE_N];
    assert!(
        rms(out) > 0.1 * rms(&to_f32(input)),
        "whisper lost the energy"
    );
    let dot: f64 = out.iter().zip(input).map(|(&o, &i)| f64::from(o) * i).sum();
    let norm = (out.iter().map(|&o| f64::from(o).powi(2)).sum::<f64>()
        * input.iter().map(|i| i * i).sum::<f64>())
    .sqrt();
    assert!(
        (dot / norm).abs() < 0.5,
        "whisper still follows the input: {}",
        dot / norm
    );
}

#[test]
fn example_freeze_sustains_a_sine_after_the_input_stops() {
    let frames = 64 * EXAMPLE_N;
    let (freeze_at, cut_at) = (16 * EXAMPLE_N, 20 * EXAMPLE_N);
    let mut x = bin_sine(0.5, 3, frames);
    x[cut_at..].iter_mut().for_each(|v| *v = 0.0);
    let input = rms(&to_f32(&x[SETTLED..cut_at]));
    let source = example("freeze");

    let got = &render_with(
        "freeze",
        &source,
        &[to_f32(&x)],
        frames,
        &[(freeze_at, "freeze", 1.0)],
    )[0];
    let tail = &got[cut_at + 2 * EXAMPLE_N..];
    assert!(
        (rms(tail) / input - 1.0).abs() < 0.1,
        "frozen level {} vs input {input}",
        rms(tail)
    );
    let window = &tail[tail.len() - 16 * EXAMPLE_N..];
    let spectrum = power_spectrum(window);
    let peak = spectrum
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(k, _)| k)
        .expect("bins");
    assert_eq!(peak, 3 * 16, "frozen tone at bin 3 of the frame");

    let got = &render("no_freeze", &source, &[to_f32(&x)], frames)[0];
    assert!(
        rms(&got[cut_at + EXAMPLE_N..]) < 1e-6,
        "without freeze the output stops"
    );
}

/// Modulator: a sine on bin 4. Carrier: a flat comb of bins 1 .. 15. The
/// output keeps the carrier's partials where the modulator has energy (bin 4
/// and its Hann neighbours), and drops the others.
#[test]
fn example_cross_keeps_the_carrier_partials_where_the_modulator_has_energy() {
    let frames = 32 * EXAMPLE_N;
    let modulator = bin_sine(1.0, 4, frames);
    let phases = values(900, EXAMPLE_N / 2);
    let carrier: Vec<f64> = (0..frames)
        .map(|t| {
            (1..EXAMPLE_N / 2)
                .map(|k| (2.0 * PI * (k * t) as f64 / EXAMPLE_N as f64 + PI * phases[k]).cos())
                .sum::<f64>()
                / 8.0
        })
        .collect();
    let got = &render(
        "cross",
        &example("cross"),
        &[to_f32(&modulator), to_f32(&carrier)],
        frames,
    )[0];
    let window = &got[frames - 16 * EXAMPLE_N..];
    let spectrum = power_spectrum(window);
    let total: f64 = spectrum.iter().sum();
    let near: f64 = (3..=5).map(|k| spectrum[16 * k]).sum();
    assert!(total > 0.0, "cross is silent");
    assert!(
        near / total > 0.9,
        "only {:.2} of the power near bin 4",
        near / total
    );
}

// ----------------------------------------------------- documented examples

/// `tests/corpus/spectral_all_functions.dsp` mirrors the `#### Test` entry of
/// every documented function (checked in `library_docs.rs`): it compiles and
/// runs, here over the `analyzers.lib` stand-in.
#[test]
fn every_documented_spectral_function_compiles_and_runs() {
    let source = std::fs::read_to_string(workspace_dir("tests/corpus/spectral_all_functions.dsp"))
        .expect("read spectral_all_functions.dsp");
    let out = render("all_functions", &source, &[], 256);
    // rfft 10, irfft 8, polar 2 + 2, cart 2 + 2, topolar 10, tocart 10,
    // polarfx 10, princarg 1 + 1, stft_hop 1, bin_advance 1, hann 8, stft 1,
    // stft_with 1, stft2 1, stft2_with 1.
    assert_eq!(out.len(), 72, "the outputs of every Test entry");
    assert!(
        out.iter().flatten().all(|v| v.is_finite()),
        "non-finite output"
    );
    // stft_hop_test and bin_advance_test: outputs 58 and 59.
    assert_eq!(out[58][0], 256.0, "stft_hop(1024)");
    assert!(
        (f64::from(out[59][0]) - 3.0 * PI / 2.0).abs() < 1e-5,
        "bin_advance(1024, 3)"
    );
}

// ------------------------------------------- phase-vocoder frequency shift

/// Fraction of the power of `x` within ±2 bins of each of `targets` (bins of
/// an `x.len()`-point DFT).
fn power_near(x: &[f32], targets: &[usize]) -> Vec<f64> {
    let spectrum = power_spectrum(x);
    let total: f64 = spectrum.iter().sum();
    targets
        .iter()
        .map(|&b| spectrum[b - 2..=b + 2].iter().sum::<f64>() / total)
        .collect()
}

/// `tests/corpus/ondemand_stft_pv_freqshift_016.dsp` shifts a sine by an
/// eighth of a bin, single sideband: the power goes to f + s, none to f - s.
/// The same phase rate added to the N bins of a full complex FFT (the
/// fixture before 2026-10-15) is a ring modulator instead: half the power at
/// f - s, half at f + s. Both are measured, so the test is known to tell the
/// two apart.
#[test]
fn the_pv_freqshift_fixture_shifts_single_sideband() {
    let n = 16_usize;
    let frames = 128 * n;
    // A sine on bin 4 of 16: 256 cycles over the 1024-sample window below;
    // the shift of an eighth of a bin moves it by 8 window bins.
    let x: Vec<f64> = (0..frames)
        .map(|t| 0.5 * (2.0 * PI * (4 * t) as f64 / n as f64).sin())
        .collect();
    let (below, at, above) = (248, 256, 264);
    let window = 32 * n..32 * n + 1024;

    let fixture = std::fs::read_to_string(
        workspace_dir("tests/corpus").join("ondemand_stft_pv_freqshift_016.dsp"),
    )
    .expect("read the fixture");
    let got = &render("pv_freqshift", &fixture, &[to_f32(&x)], frames)[0];
    let p = power_near(&got[window.clone()], &[below, at, above]);
    assert!(p[2] > 0.95, "power at f + s: {:.4}", p[2]);
    assert!(p[0] < 0.01, "power at f - s: {:.4}", p[0]);
    assert!(p[1] < 0.01, "power at f: {:.4}", p[1]);

    // The same effect on the N bins of the full complex spectrum.
    let full = format!(
        "sp = library(\"spectral.lib\");
il = library(\"interleave.lib\");
an = library(\"analyzers.lib\");
N = {n};
PI = 3.14159265358979323846;
shift = 2.0 * PI * 0.125 / N;
pv(k, mag, ph) = mag, psi
with {{
    adv = sp.bin_advance(N, k);
    incr = adv + sp.princarg(ph - ph' - adv);
    psi = (incr + shift * sp.stft_hop(N)) : ((+ : sp.princarg) ~ _);
}};
frame = sp.hann(N) : par(i, N, (_, 0)) : an.fft(N) : par(m, N, sp.polar : pv(m) : sp.cart)
      : an.ifft(N) : par(i, N, (_, !)) : sp.hann(N) : par(i, N, *(2.0 / 3.0));
process = il.interleave_hop(N, sp.stft_hop(N), frame);
"
    );
    let got = &render("pv_freqshift_full", &full, &[to_f32(&x)], frames)[0];
    let p = power_near(&got[window], &[below, at, above]);
    assert!(
        (p[0] - 0.5).abs() < 0.05 && (p[2] - 0.5).abs() < 0.05,
        "full spectrum: {:.4} at f - s, {:.4} at f + s (a ring modulator)",
        p[0],
        p[2]
    );
}

// ------------------------------------------------------------ stft_with

/// A real FFT pair with the contract of `sp.rfft`/`sp.irfft`, written in the
/// test as direct sums (not through `analyzers.lib`).
const OWN_FFT: &str = r#"
own_rfft(N) = par(i, N, _) <: par(k, N / 2 + 1, (re(k), im(k)))
with {
    w(k, n) = 2.0 * 3.14159265358979323846 * k * n / N;
    re(k) = par(n, N, *(cos(w(k, n)))) :> _;
    im(k) = par(n, N, *(0.0 - sin(w(k, n)))) :> _;
};
own_irfft(N) = par(i, N + 2, _) <: par(n, N, x(n))
with {
    w(k, n) = 2.0 * 3.14159265358979323846 * k * n / N;
    g(k) = 2.0 - (k == 0) - (k == N / 2);
    x(n) = par(k, N / 2 + 1, (*(g(k) * cos(w(k, n)) / N), *(0.0 - g(k) * sin(w(k, n)) / N))) :> _;
};
"#;

/// `stft_with` runs the same effect over another FFT pair: with the test's
/// own direct-sum pair it gives `stft`'s output, and `stft2_with` gives
/// `stft2`'s. The effect is the phase-vocoder shift of
/// `ondemand_stft_pv_freqshift_016.dsp`, which depends on the bin order, the
/// sign of the imaginary parts and the conjugate rebuilding.
#[test]
fn stft_with_runs_the_same_effect_over_another_fft_pair() {
    let n = 16_usize;
    let frames = 24 * n;
    let a = values(1000, frames);
    let b = values(1100, frames);
    let source = format!(
        "sp = library(\"spectral.lib\");
{OWN_FFT}
N = {n};
PI = 3.14159265358979323846;
shift = 2.0 * PI * 0.125 / N;
pv(k, mag, ph) = mag, psi
with {{
    adv = sp.bin_advance(N, k);
    incr = adv + sp.princarg(ph - ph' - adv);
    psi = (incr + shift * sp.stft_hop(N)) : ((+ : sp.princarg) ~ _);
}};
xs(ra, ia, rb, ib) = (sp.polar(ra, ia) : (_, !)), (sp.polar(rb, ib) : (!, _)) : sp.cart;
cross = par(k, N / 2 + 1, xs);
process = (_ <: sp.stft(N, sp.polarfx(N, pv)),
                sp.stft_with(N, own_rfft(N), own_irfft(N), sp.polarfx(N, pv))),
          ((_, _) <: sp.stft2(N, cross), sp.stft2_with(N, own_rfft(N), own_irfft(N), cross))
        : (_, _, _, _);
"
    );
    // Inputs: a (to the single-stream pair), then a and b (to the pair of
    // two-stream wrappers).
    let out = render(
        "stft_with",
        &source,
        &[to_f32(&a), to_f32(&a), to_f32(&b)],
        frames,
    );
    assert!(rms(&out[0][SETTLED..]) > 0.05, "stft is silent");
    assert!(rms(&out[2][SETTLED..]) > 0.05, "stft2 is silent");
    for (name, reference, with) in [
        ("stft_with", &out[0], &out[1]),
        ("stft2_with", &out[2], &out[3]),
    ] {
        for (t, (r, w)) in reference.iter().zip(with).enumerate() {
            assert!((r - w).abs() <= 1e-4, "{name}, frame {t}: {w} vs {r}");
        }
    }
}
