//! What a program that declares `soundfile(...)` reads: the fixture that
//! faustprobe and `impulse-cranelift` install in the place of the file, which
//! is written in the precision of the program.
//!
//! It used to hold double samples whatever the program: compiled in `-single`,
//! a program read their halves as floats, a NaN for some of them.

use std::process::Command;

mod common;
use common::{Fixtures, probe_source};

/// Both channels of the second part, read from their first sample: the length,
/// the rate, and the two samples.
const PROGRAM: &str =
    "process = 1, (+(1) ~ _ : -(1)) : soundfile(\"s[url:{'a.wav';'b.wav'}]\", 2);\n";

/// The fixture: `sin(part + channel + 2*pi*i/4096)`.
fn expected(channel: f64, sample: usize) -> f64 {
    (1.0 + channel + 2.0 * std::f64::consts::PI * sample as f64 / 4096.0).sin()
}

/// The rows of a CSV dump, without the frame number.
fn rows(stdout: &str) -> Vec<Vec<f64>> {
    stdout
        .lines()
        .filter(|line| line.starts_with(|c: char| c.is_ascii_digit()))
        .map(|line| {
            line.split(',')
                .skip(1)
                .map(|value| value.parse().expect("a number"))
                .collect()
        })
        .collect()
}

#[test]
fn a_soundfile_is_read_in_the_precision_of_the_program() {
    for (precision, name) in [("--single", "sound_single"), ("--double", "sound_double")] {
        let (ok, stdout, stderr) =
            probe_source(name, PROGRAM, &[precision, "--in", "zero", "-n", "300"]);
        assert!(ok, "{precision}: {stderr}");
        let rows = rows(&stdout);
        assert_eq!(rows.len(), 300, "{precision}");
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row[..2], [4096.0, 44100.0], "{precision}, frame {i}");
            for channel in 0..2 {
                let exact = expected(channel as f64, i);
                // the sample as the program holds it: no other rounding
                let held = if precision == "--single" {
                    f64::from(exact as f32)
                } else {
                    exact
                };
                let read = if precision == "--single" {
                    f64::from(row[2 + channel] as f32)
                } else {
                    row[2 + channel]
                };
                assert_eq!(read, held, "{precision}, frame {i}, channel {channel}");
            }
        }
    }
}

#[test]
fn a_voice_reads_its_soundfile_in_the_precision_of_the_program() {
    // A polyphonic instrument makes its instances another way.
    let source = "freq = hslider(\"freq\", 440, 20, 2000, 1);\n\
                  gain = hslider(\"gain\", 0, 0, 1, 0.01);\n\
                  gate = button(\"gate\");\n\
                  process = (0, (+(1) ~ _ : -(1)) : soundfile(\"s[url:{'a.wav'}]\", 1) : !, !, _)\n\
                  * (freq * gain * gate > 0);\n";
    let args = ["--nvoices", "1", "--note", "69:127@0..400", "-n", "400"];
    let peak = |precision: &str, name: &str| -> f64 {
        let (ok, stdout, stderr) = probe_source(name, source, &[&[precision], &args[..]].concat());
        assert!(ok, "{precision}: {stderr}");
        rows(&stdout)
            .iter()
            .map(|row| row[0].abs())
            .fold(0.0, f64::max)
    };
    let double = peak("--double", "voice_double");
    // the first 400 samples of 4096 rise to sin(2*pi*399/4096), 0.575
    assert!((0.5..0.6).contains(&double), "{double}");
    let single = peak("--single", "voice_single");
    assert!((single - double).abs() < 1e-6, "{single} against {double}");
}

#[test]
fn the_impulse_runner_reads_a_soundfile_in_both_precisions() {
    let fixtures = Fixtures::new("impulse_sound");
    let program = fixtures.write("sound.dsp", PROGRAM);
    let render = |precision: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_impulse-cranelift"))
            .args([precision, "-n", "300", &program])
            .output()
            .expect("run impulse-cranelift");
        assert!(
            out.status.success(),
            "{precision}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| !line.starts_with("number_of_"))
            .filter_map(|line| line.split_once(" : "))
            .map(|(_, samples)| {
                samples
                    .split_whitespace()
                    .map(|value| value.parse::<f64>().expect("a number"))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    for precision in ["-single", "-double"] {
        let rows = render(precision);
        assert_eq!(rows.len(), 300, "{precision}");
        for (i, row) in rows.iter().enumerate() {
            for channel in 0..2 {
                // six decimals are printed
                let error = (row[2 + channel] - expected(channel as f64, i)).abs();
                assert!(
                    error < 1e-6,
                    "{precision}, frame {i}, channel {channel}: {error}"
                );
            }
        }
    }
}
