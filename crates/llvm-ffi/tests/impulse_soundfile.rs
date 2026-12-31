//! `impulse-llvm` installs a soundfile fixture in the precision of the
//! program: double samples read by a `-single` program are not a sound.

#![cfg(feature = "llvm")]

use std::process::Command;

/// Both channels of the second part, read from their first sample: the length,
/// the rate, and the two samples.
const PROGRAM: &str =
    "process = 1, (+(1) ~ _ : -(1)) : soundfile(\"s[url:{'a.wav';'b.wav'}]\", 2);\n";

#[test]
fn the_impulse_runner_reads_a_soundfile_in_both_precisions() {
    let dir = std::env::temp_dir().join(format!("impulse-llvm-sound-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let program = dir.join("sound.dsp");
    std::fs::write(&program, PROGRAM).expect("write");
    for precision in ["-single", "-double"] {
        let out = Command::new(env!("CARGO_BIN_EXE_impulse-llvm"))
            .args([precision, "-n", "300"])
            .arg(&program)
            .output()
            .expect("run impulse-llvm");
        assert!(
            out.status.success(),
            "{precision}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let rows: Vec<Vec<f64>> = stdout
            .lines()
            .filter(|line| !line.starts_with("number_of_"))
            .filter_map(|line| line.split_once(" : "))
            .map(|(_, samples)| {
                samples
                    .split_whitespace()
                    .map(|value| value.parse().expect("a number"))
                    .collect()
            })
            .collect();
        assert_eq!(rows.len(), 300, "{precision}");
        for (i, row) in rows.iter().enumerate() {
            for channel in 0..2 {
                let phase = 2.0 * std::f64::consts::PI * i as f64 / 4096.0;
                // six decimals are printed
                let error = (row[2 + channel] - (1.0 + channel as f64 + phase).sin()).abs();
                assert!(
                    error < 1e-6,
                    "{precision}, frame {i}, channel {channel}: {error}"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
