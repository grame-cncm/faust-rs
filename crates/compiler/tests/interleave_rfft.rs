//! `il.rfft` and `il.irfft` of `libraries/interleave.lib`: the half-spectrum
//! layout (bins `0 .. N/2` as `N+2` interleaved `(re, im)` signals) built on
//! `an.fft`/`an.ifft` (guide: `docs/interleave-fft-guide-en.md`).
//!
//! The tests are self-contained. The real `libraries/interleave.lib` is
//! compiled, but `analyzers.lib` is replaced by a test-local stand-in written
//! to a temporary directory: a direct DFT with the documented conventions of
//! faustlibraries' `an.fft` (interleaved complex bus, unscaled), `an.ifft`
//! (conjugate kernel, scaled by `1/N`) and `an.c_select_pos_freqs` (bins
//! `0 .. N/2`). What is checked is therefore the adapter itself: the layout,
//! the conjugate rebuilding of the upper half in `irfft`, the bins it ignores,
//! and the composition with `interleave`. The same programs over the real
//! `analyzers.lib` agree with hand-written full-spectrum references to
//! 1e-15 (`faustprobe --double --compare`, journal 2026-10-14).

use std::f64::consts::PI;
use std::io::Cursor;
use std::path::{Path, PathBuf};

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
        "faust-rs-interleave-rfft-{stem}-{}-{:?}",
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

/// Compiles `source` (with the stand-in) and renders `frames` samples with
/// `inputs[c][t]` on input `c`.
fn render(stem: &str, source: &str, inputs: &[Vec<f32>], frames: usize) -> Vec<Vec<f32>> {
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
    let outputs = usize::try_from(instance.get_num_outputs()).expect("outputs");
    let input_slices: Vec<&[f32]> = inputs.iter().map(Vec::as_slice).collect();
    let mut out = vec![vec![0.0_f32; frames]; outputs];
    let mut slices: Vec<&mut [f32]> = out.iter_mut().map(Vec::as_mut_slice).collect();
    instance
        .try_compute(
            i32::try_from(frames).expect("frames"),
            &input_slices,
            &mut slices,
        )
        .expect("compute");
    out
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

/// Renders a stateless frame program on constant inputs and returns its
/// outputs at the first sample.
fn frame_outputs(stem: &str, source: &str, inputs: &[f64]) -> Vec<f64> {
    #[allow(clippy::cast_possible_truncation)]
    let channels: Vec<Vec<f32>> = inputs.iter().map(|&v| vec![v as f32; 4]).collect();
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

#[test]
fn rfft_gives_bins_zero_to_half_interleaved() {
    for n in [4_usize, 8, 16] {
        let x = values(n as u64, n);
        let source = format!("il = library(\"interleave.lib\");\nprocess = il.rfft({n});\n");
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
        let source = format!("il = library(\"interleave.lib\");\nprocess = il.irfft({n});\n");
        let got = frame_outputs(&format!("irfft_{n}"), &source, &half);
        assert_close(&format!("irfft({n})"), &got, &irfft_reference(&half), 1e-5);
    }
}

#[test]
fn rfft_then_irfft_is_the_identity() {
    for n in [4_usize, 8, 16] {
        let x = values(200 + n as u64, n);
        let source =
            format!("il = library(\"interleave.lib\");\nprocess = il.rfft({n}) : il.irfft({n});\n");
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
        "il = library(\"interleave.lib\");
N = {n};
d = {d};
rot(k, re, im) = re * c - im * s, re * s + im * c
with {{ c = cos(-2.0 * 3.14159265358979323846 * k * d / N);
       s = sin(-2.0 * 3.14159265358979323846 * k * d / N); }};
process = il.rfft(N) : par(k, N / 2 + 1, rot(k)) : il.irfft(N);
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
        "il = library(\"interleave.lib\");\nprocess = il.interleave({n}, il.rfft({n}) : il.irfft({n}));\n"
    );
    #[allow(clippy::cast_possible_truncation)]
    let input = vec![x.iter().map(|&v| v as f32).collect::<Vec<f32>>()];
    let got: Vec<f64> = render("interleave", &source, &input, frames)[0]
        .iter()
        .map(|&v| f64::from(v))
        .collect();
    let want: Vec<f64> = (0..frames)
        .map(|t| if t + 1 >= n { x[t + 1 - n] } else { 0.0 })
        .collect();
    assert_close("interleave(rfft : irfft)", &got, &want, 1e-5);
}

/// `rfft`/`irfft` import `analyzers.lib` in their own `with` scope, so a
/// program that uses only the rest of `interleave.lib` never reads it. An
/// `analyzers.lib` that does not parse shadows any installed one (explicit
/// search paths come first): `interleave` alone must compile, `rfft` must not.
#[test]
fn interleave_without_rfft_never_reads_analyzers_lib() {
    let dir = scratch_dir("broken_analyzers", false);
    std::fs::write(dir.join("analyzers.lib"), "this is not ( Faust\n")
        .expect("write the broken library");
    let plain = compile(
        &dir,
        "plain",
        "il = library(\"interleave.lib\");\nprocess = il.interleave(4, par(i, 4, _));\n",
    );
    let with_rfft = compile(
        &dir,
        "with_rfft",
        "il = library(\"interleave.lib\");\nprocess = il.interleave(4, il.rfft(4) : il.irfft(4));\n",
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(plain.is_ok(), "interleave alone: {}", plain.unwrap_err());
    let error = with_rfft.expect_err("rfft must read the broken analyzers.lib");
    assert!(
        error.contains("analyzers.lib"),
        "the error names the library: {error}"
    );
}
