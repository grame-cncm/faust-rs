//! `faustprobe --timeout`: what limits a compilation, and nothing else.
//!
//! The programs that do not end are cut after a second, wherever they are in
//! the compiler: [`ENDLESS_EVALUATION`] in the evaluator, which checks a
//! cancel flag, [`ENDLESS_PROPAGATION`] after it, where nothing does.

use std::time::{Duration, Instant};

mod common;
use common::{Fixtures, json, probe, probe_source};

/// 2^60 calls, no two alike.
const ENDLESS_EVALUATION: &str = "f(0, x) = 0;\n\
     f(n, x) = max(f(n - 1, 2 * x), f(n - 1, 2 * x + 1));\n\
     process = _ * f(60, 1);\n";

/// Evaluated at once, the calls being shared, and propagated for ever: 2^40
/// paths, no two alike. It has one input: a program of 2^40 inputs asks for
/// their list at once, 4 TiB that Linux and Windows refuse before the limit is
/// reached.
const ENDLESS_PROPAGATION: &str = "f(0) = _;\n\
     f(n) = _ <: (*(2) : f(n - 1)), (*(2) : +(1) : f(n - 1)) :> _;\n\
     process = f(40);\n";

const TIMEOUT: &str = "error [FRS-COMP-0008] compilation timeout (1s limit exceeded)";

#[test]
fn an_endless_evaluation_is_a_compile_error() {
    for flag in ["--timeout", "-timeout"] {
        let (ok, stdout, stderr) =
            probe_source("evaluation", ENDLESS_EVALUATION, &["-n", "1", flag, "1"]);
        assert!(!ok);
        assert_eq!(stdout, "");
        assert!(stderr.starts_with(TIMEOUT), "{stderr}");
        assert!(stderr.contains("evaluation.dsp"), "{stderr}");
        assert!(stderr.contains("raise `--timeout`"), "{stderr}");
    }
}

#[test]
fn an_endless_propagation_is_a_compile_error() {
    let (ok, stdout, stderr) = probe_source(
        "propagation",
        ENDLESS_PROPAGATION,
        &["-n", "1", "--timeout", "1"],
    );
    assert!(!ok);
    assert_eq!(stdout, "");
    assert!(stderr.starts_with(TIMEOUT), "{stderr}");
}

#[test]
fn a_timeout_has_its_json_report() {
    let args = ["-n", "1", "--timeout", "1", "--error-format", "json"];
    let (ok, stdout, stderr) = probe_source("report", ENDLESS_EVALUATION, &args);
    assert!(!ok);
    assert_eq!(
        stderr,
        "faustprobe: compilation timeout (1s limit exceeded)\n"
    );
    let report = json(&stdout);
    assert_eq!(report["status"], "failed");
    assert_eq!(report["diagnostics"][0]["code"], "FRS-COMP-0008");

    // the envelope is that of any other compile failure
    let (_, stdout, _) = probe_source("report", "process = nothing;\n", &args);
    let other = json(&stdout);
    for key in ["schema_version", "compiler", "request", "status"] {
        assert_eq!(report[key], other[key], "{key}");
    }
}

#[test]
fn zero_is_no_limit() {
    let without = probe_source("zero", "process = _ * 0.5;\n", &["-n", "2"]);
    assert!(without.0, "{}", without.2);
    for flag in ["--timeout", "-timeout"] {
        let with = probe_source("zero", "process = _ * 0.5;\n", &["-n", "2", flag, "0"]);
        assert_eq!(with, without);
    }
}

#[test]
fn a_render_longer_than_the_limit_is_not_stopped() {
    let limit = Duration::from_secs(2);
    let mut frames = 1_000_000_usize;
    loop {
        let started = Instant::now();
        let (ok, stdout, stderr) = probe_source(
            "render",
            "process = _ : + ~ *(0.5);\n",
            &["--quiet", "--timeout", "2", "-n", &frames.to_string()],
        );
        assert!(ok, "{stderr}");
        assert!(stdout.contains("finite=yes"), "{stdout}");
        // The compilation is a small part of it: past twice the limit, the
        // render alone was longer than the limit.
        if started.elapsed() > 2 * limit {
            return;
        }
        frames *= 4;
    }
}

#[test]
fn every_program_of_a_command_is_limited() {
    let fixtures = Fixtures::new("every_program");
    let endless = fixtures.write("endless.dsp", ENDLESS_EVALUATION);
    let gain = fixtures.write("gain.dsp", "process = _ * 0.5;\n");
    // An inline `effect` that fails to compile reads as "no effect": one that
    // does not end must not.
    let voice = fixtures.write(
        "voice.dsp",
        &ENDLESS_EVALUATION.replace("process", "process = button(\"gate\");\neffect"),
    );
    let svg = fixtures.path("svg");
    let commands: [&[&str]; 4] = [
        &["--compare", &endless, &gain],
        &["--nvoices", "1", "--effect", &endless, &gain],
        &["--nvoices", "1", &voice],
        &["--svg", &svg, &endless],
    ];
    for command in commands {
        let args: Vec<&str> = ["--timeout", "1"].iter().chain(command).copied().collect();
        let (ok, stdout, stderr) = probe(&args);
        assert!(!ok, "{command:?}");
        assert_eq!(stdout, "", "{command:?}");
        assert!(stderr.starts_with(TIMEOUT), "{command:?}: {stderr}");
    }
    assert!(!fixtures.dir().join("svg").exists());
}
