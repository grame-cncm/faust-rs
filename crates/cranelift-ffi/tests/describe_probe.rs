//! `--describe`, `--points`, and sweeps of a polyphonic instrument, through
//! the binary.
//!
//! The descriptors' formulas are checked on synthetic signals by the unit
//! tests of `probe::describe`; these check what only a render shows: the
//! values of programs whose output is known in closed form, the rows of a
//! sweep against the same renders made one by one, and the refusals.

mod common;
use common::{Fixtures, json, probe, probe_source};

/// A stereo sine at 1000 Hz, the right output at half the left's level.
const STEREO_SINE: &str = r#"
SR = fconstant(int fSamplingFreq, <math.h>);
n = (+(1) ~ _) - 1;
process = sin(6.283185307179586 * 1000 * n / SR) <: _, *(0.5);
"#;

/// A one-pole decay: its impulse response loses 20 log10(1/0.999) dB per
/// sample.
const DECAY: &str = "process = + ~ *(0.999);\n";

/// Two outputs that differ, or the one `OUT` keeps.
const TWO: &str = r#"
SR = fconstant(int fSamplingFreq, <math.h>);
time = (+(1) ~ _) - 1;
osc(f) = sin(6.283185307179586 * f * time / SR);
env(r) = 1 - 1' : + ~ *(r);
left = osc(1000) * env(0.9995);
right = osc(3000) * env(0.999) * 0.3;
"#;

/// A gated, decaying sine voice with a brightness control the sweep moves.
const VOICE: &str = r#"
SR = fconstant(int fSamplingFreq, <math.h>);
fracp(x) = x - floor(x);
phasor(f) = (+(f / SR) : fracp) ~ _;
freq = hslider("freq", 440, 20, 20000, 0.01);
gain = hslider("gain", 0.8, 0, 1, 0.001);
gate = button("gate");
bright = hslider("bright", 0.5, 0, 1, 0.01);
env = (gate * 0.002) : (+ ~ *(0.998));
saw = 2 * phasor(freq) - 1;
process = saw * gain * env : + ~ *(bright * 0.9);
"#;

fn number(value: &serde_json::Value) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("not a number: {value}"))
}

#[test]
fn a_stereo_sine_has_its_level_its_frequency_and_its_width() {
    let (ok, stdout, stderr) = probe_source(
        "stereo_sine",
        STEREO_SINE,
        &[
            "--double",
            "--sr",
            "32000",
            "-n",
            "32000",
            "--in",
            "zero",
            "--format",
            "json",
            "--describe",
            "loudness,centroid,width",
        ],
    );
    assert!(ok, "{stderr}");
    let doc = json(&stdout);
    let described = &doc["runs"][0]["describe"];
    // the mid is 0.75 sin: 10 log10(0.75² / 2)
    let loudness = number(&described["loudness"]);
    assert!(
        (loudness - 10.0 * (0.5625f64 / 2.0).log10()).abs() < 1e-6,
        "{loudness}"
    );
    // 1000 Hz is bin 64 of 2048 at 32 kHz: Hann leaks symmetrically
    let centroid = number(&described["centroid"]);
    assert!((centroid - 1000.0).abs() < 1e-6, "{centroid}");
    // side 0.5 sin, mid 1.5 sin
    let width = number(&described["width"]);
    assert!(
        (width - 10.0 * (0.25f64 / 2.25).log10()).abs() < 1e-9,
        "{width}"
    );
}

#[test]
fn a_one_pole_decay_takes_its_whole_frames() {
    // 441-sample frames at 44.1 kHz: the energy of each is q = 0.999^882
    // times the last one's (3.83 dB less), so -30 dB is first reached on the
    // eighth frame after the peak, at 0.08 s, and -60 dB on the sixteenth;
    // the frames 50 to 59 hold the mean of q^50 .. q^59 against the first
    let (ok, stdout, stderr) = probe_source(
        "decay",
        DECAY,
        &[
            "--double",
            "-n",
            "44100",
            "--format",
            "json",
            "--describe",
            "attack,decay,decay:60,sustain:0.5..0.6,t60",
        ],
    );
    assert!(ok, "{stderr}");
    let doc = json(&stdout);
    let described = &doc["runs"][0]["describe"];
    assert_eq!(number(&described["attack"]), 0.0);
    assert_eq!(number(&described["decay:30"]), 0.08);
    assert_eq!(number(&described["decay:60"]), 0.16);
    // 60 dB at 20 log10(1/0.999) dB per sample
    let t60 = 3.0 / -0.999f64.log10() / 44_100.0;
    assert!((number(&described["t60"]) / t60 - 1.0).abs() < 1e-3);
    let q = 0.999f64.powi(882);
    let mean = (50..60).map(|k| q.powi(k)).sum::<f64>() / 10.0;
    let sustain = number(&described["sustain:0.5..0.6"]);
    assert!((sustain - 10.0 * mean.log10()).abs() < 1e-6, "{sustain}");
}

#[test]
fn each_output_is_described_as_a_program_of_that_output_alone() {
    const MID: &str =
        "loudness,attack,decay,sustain:0.1..0.2,centroid,sharpness,bands,t60,t60:1000,tremolo";
    let run = |name: &str, out: &str, describe: &str, more: &[&str]| {
        let mut args = vec![
            "--double", "-n", "24000", "--in", "zero", "--format", "json",
        ];
        args.extend(["--describe-every", "0.1", "--describe", describe]);
        args.extend(more);
        let (ok, stdout, stderr) = probe_source(name, &format!("{TWO}process = {out};\n"), &args);
        assert!(ok, "{stderr}");
        json(&stdout)["runs"][0].clone()
    };
    let both = run(
        "each_both",
        "left, right",
        &format!("{MID},sample-peak"),
        &["--describe-outputs", "each"],
    );
    for (ch, out) in ["left", "right"].into_iter().enumerate() {
        let alone = run(&format!("each_{out}"), out, MID, &[]);
        assert_eq!(both["describe_outputs"][ch], alone["describe"], "{out}");
        assert_eq!(
            both["describe_every"]["outputs"][ch], alone["describe_every"]["descriptors"],
            "{out}"
        );
    }
    // what reads every output is given once
    let common: Vec<&String> = both["describe"].as_object().unwrap().keys().collect();
    assert_eq!(common, ["sample-peak"]);
    // and nothing changes without the option
    let mean = run("each_mean", "(left + right) / 2", MID, &[]);
    let mid = run("each_mid", "left, right", MID, &[]);
    assert!(mid.get("describe_outputs").is_none());
    let loudness = |run: &serde_json::Value| number(&run["describe"]["loudness"]);
    assert!((loudness(&mean) - loudness(&mid)).abs() < 1e-9);
}

#[test]
fn a_decay_not_reached_is_nan_and_said() {
    let (ok, stdout, stderr) = probe_source(
        "not_reached",
        STEREO_SINE,
        &[
            "--double",
            "-n",
            "8820",
            "--in",
            "zero",
            "--quiet",
            "--describe",
            "decay",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(stdout.contains("decay:30=NaN"), "{stdout}");
    assert!(
        stdout.contains("# note: decay:30 is NaN: not reached before the window ends"),
        "{stdout}"
    );
    // and null in a document
    let (ok, stdout, stderr) = probe_source(
        "not_reached_json",
        STEREO_SINE,
        &[
            "--double",
            "-n",
            "8820",
            "--in",
            "zero",
            "--format",
            "json",
            "--describe",
            "decay",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(json(&stdout)["runs"][0]["describe"]["decay:30"].is_null());
}

/// A delay line in an `rwtable` that starts at 0.25. A program fills its
/// tables in `instanceConstants`, not in `instanceClear`.
const TABLE: &str = r#"
delay = hslider("delay", 100, 1, 255, 1) : int;
count = +(1) ~ _;
process = rwtable(256, 0.25, count & 255, _, (count - delay) & 255);
"#;

#[test]
fn a_point_does_not_read_the_table_the_one_before_it_wrote() {
    let fixtures = Fixtures::new("written_table");
    let table = fixtures.write("table.dsp", TABLE);
    let points = fixtures.write("points.csv", "delay\n100\n200\n100\n");
    let common = ["--double", "--quiet", "--in", "white:1", "-n", "400"];
    let run = |more: &[&str]| {
        let (ok, stdout, stderr) = probe(&[&common[..], more, &[&table]].concat());
        assert!(ok, "{stderr}");
        stdout
    };
    let swept: Vec<String> = run(&["--points", &points, "--reduce", "rms"])
        .lines()
        .map(|line| line.split_once(',').unwrap().1.to_owned())
        .collect();
    for (point, delay) in swept.iter().zip(["delay=100", "delay=200", "delay=100"]) {
        let alone = run(&["--set", delay]);
        assert!(
            alone.contains(&format!(" rms={point} ")),
            "{delay}: {point}, {alone}"
        );
    }
    let checked = run(&["--check", "reset"]);
    assert!(
        checked.contains("# check reset out0: identical"),
        "{checked}"
    );
}

#[test]
fn points_render_what_the_same_sweep_renders() {
    let fixtures = Fixtures::new("points_vs_sweep");
    let dsp = fixtures.write("voice.dsp", VOICE);
    let points = fixtures.write("points.csv", "# two points\nbright\n0.2\n0.7\n");
    let common = [
        "--double", "-n", "4000", "--in", "zero", "--set", "gate=1", "--reduce", "rms",
    ];
    let mut by_sweep = common.to_vec();
    by_sweep.extend(["--sweep", "bright=0.2,0.7", &dsp]);
    let mut by_points = common.to_vec();
    by_points.extend(["--points", &points, &dsp]);
    let (ok, sweep, stderr) = probe(&by_sweep);
    assert!(ok, "{stderr}");
    let (ok, listed, stderr) = probe(&by_points);
    assert!(ok, "{stderr}");
    assert_eq!(sweep, listed);
    assert_eq!(sweep.lines().count(), 3, "{sweep}");
}

/// The RMS of each run of a polyphonic JSON document.
fn poly_rms(args: &[&str], dsp: &str) -> Vec<f64> {
    let mut all = vec![
        "--double",
        "--nvoices",
        "2",
        "-n",
        "3000",
        "--note",
        "60@0..1000",
        "--format",
        "json",
    ];
    all.extend(args);
    all.push(dsp);
    let (ok, stdout, stderr) = probe(&all);
    assert!(ok, "{stderr}");
    let doc = json(&stdout);
    match doc["runs"].as_array() {
        Some(runs) => runs
            .iter()
            .map(|run| number(&run["channels"][0]["rms"]))
            .collect(),
        None => vec![number(&doc["channels"][0]["rms"])],
    }
}

#[test]
fn a_polyphonic_sweep_renders_every_point_from_a_reset_instrument() {
    let fixtures = Fixtures::new("poly_sweep");
    let dsp = fixtures.write("voice.dsp", VOICE);
    // each point alone, from a fresh compilation
    let alone_low = poly_rms(&["--set", "bright=0.1"], &dsp);
    let alone_high = poly_rms(&["--set", "bright=0.9"], &dsp);
    // the same points in one sweep, in both orders: a voice left releasing,
    // or a state left in the feedback, would change the second point
    let up = poly_rms(&["--sweep", "bright=0.1,0.9"], &dsp);
    let down = poly_rms(&["--sweep", "bright=0.9,0.1"], &dsp);
    assert_eq!(up, [alone_low[0], alone_high[0]]);
    assert_eq!(down, [alone_high[0], alone_low[0]]);
    assert_ne!(alone_low, alone_high);
}

#[test]
fn a_polyphonic_sweep_prints_rows_with_its_descriptors() {
    let fixtures = Fixtures::new("poly_rows");
    let dsp = fixtures.write("voice.dsp", VOICE);
    let (ok, stdout, stderr) = probe(&[
        "--double",
        "--nvoices",
        "2",
        "-n",
        "8820",
        "--note",
        "60@0..4410",
        "--sweep",
        "bright=0.1,0.9",
        "--describe",
        "loudness,attack,decay",
        &dsp,
    ]);
    assert!(ok, "{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines[0], "bright,loudness,attack,decay:30", "{stdout}");
    assert_eq!(lines.len(), 3, "{stdout}");
    assert!(
        lines[1].starts_with("0.1,") && lines[2].starts_with("0.9,"),
        "{stdout}"
    );
}

#[test]
fn what_cannot_be_measured_is_refused_before_rendering() {
    let cases: [(&str, &[&str], &str); 10] = [
        (
            DECAY,
            &["--describe", "width"],
            "compares two outputs; this program has 1",
        ),
        (
            DECAY,
            &["-n", "1000", "--describe", "sustain:0.5..1"],
            "beyond the window",
        ),
        (
            DECAY,
            &["--describe", "brightness"],
            "unknown descriptor `brightness`",
        ),
        (
            DECAY,
            &["--describe", "loudness", "--describe-fft", "1000"],
            "power of two",
        ),
        (
            DECAY,
            &["-n", "4410", "--describe", "roughness"],
            "fewer than one frame of 0.2 s (8820)",
        ),
        (
            DECAY,
            &["--describe", "loudness", "--describe-spl", "80"],
            "neither is asked",
        ),
        (DECAY, &["--describe-spl", "80"], "--describe <LIST>"),
        (
            DECAY,
            &["--describe", "loudness", "--freqresp", "4"],
            "--describe cannot be combined with --freqresp",
        ),
        (
            DECAY,
            &["--describe", "loudness", "--protocol", "impulse-test"],
            "remove --describe",
        ),
        (
            DECAY,
            &["--describe", "loudness", "--train", "x", "--blocks", "0"],
            "--describe cannot be combined with --train",
        ),
    ];
    for (index, (source, args, expected)) in cases.iter().enumerate() {
        let (ok, stdout, stderr) = probe_source(&format!("refused_{index}"), source, args);
        assert!(!ok, "{args:?} accepted:\n{stdout}");
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
    }
}

/// EBU Tech 3341 case 1 as a Faust program: a 1 kHz sine at -23.0 dBFS on
/// both outputs.
const TECH3341_CASE_1: &str = r#"
SR = fconstant(int fSamplingFreq, <math.h>);
n = (+(1) ~ _) - 1;
process = 0.07079457843841379 * sin(6.283185307179586 * 1000 * n / SR) <: _, _;
"#;

#[test]
fn the_ebu_reference_sine_reads_minus_23_lufs_at_every_rate() {
    for sr in ["44100", "48000", "96000"] {
        let frames = (3.5 * sr.parse::<f64>().unwrap()).to_string();
        let (ok, stdout, stderr) = probe_source(
            "tech3341_case_1",
            TECH3341_CASE_1,
            &[
                "--double",
                "--sr",
                sr,
                "-n",
                &frames,
                "--in",
                "zero",
                "--format",
                "json",
                "--describe",
                "lufs,lufs-momentary,lufs-short,lra,sample-peak,true-peak",
            ],
        );
        assert!(ok, "{stderr}");
        let doc = json(&stdout);
        let described = &doc["runs"][0]["describe"];
        for name in ["lufs", "lufs-momentary", "lufs-short"] {
            let value = number(&described[name]);
            assert!((value + 23.0).abs() <= 0.1, "{name} at {sr} Hz: {value}");
        }
        assert!(number(&described["lra"]).abs() < 0.1, "{described}");
        for name in ["sample-peak", "true-peak"] {
            let value = number(&described[name]);
            assert!((value + 23.0).abs() <= 0.02, "{name} at {sr} Hz: {value}");
        }
    }
}

#[test]
fn one_output_of_two_equal_ones_is_three_db_softer() {
    let run = |extra: &[&str]| {
        let mut args = vec![
            "--double",
            "-n",
            "44100",
            "--in",
            "zero",
            "--format",
            "json",
            "--describe",
            "lufs",
        ];
        args.extend_from_slice(extra);
        let (ok, stdout, stderr) = probe_source("tech3341_case_1_weights", TECH3341_CASE_1, &args);
        assert!(ok, "{stderr}");
        number(&json(&stdout)["runs"][0]["describe"]["lufs"])
    };
    let both = run(&[]);
    let first = run(&["--lufs-weights", "1,0"]);
    assert!(
        (both - first - 10.0 * 2f64.log10()).abs() < 1e-9,
        "{both} {first}"
    );
}

/// 1 kHz modulated in amplitude, at -34 dBFS RMS whatever the depth: 60 dB SPL
/// at the level `--describe-spl` takes by default.
const MODULATED: &str = r#"
SR = fconstant(int fSamplingFreq, <math.h>);
n = (+(1) ~ _) - 1;
wave(f) = sin(6.283185307179586 * f * n / SR);
fm = hslider("fm", 70, 0, 1000, 1);
depth = hslider("depth", 1, 0, 1, 0.01);
gain = pow(10, -34.0 / 20) / sqrt(0.5 * (1 + depth * depth / 2));
process = gain * wave(1000) * (1 + depth * wave(fm));
"#;

#[test]
fn the_reference_tone_is_one_asper_and_the_roughest_at_every_rate() {
    for sr in ["44100", "48000", "96000"] {
        let frames = (sr.parse::<f64>().unwrap() * 0.4).to_string();
        let (ok, stdout, stderr) = probe_source(
            &format!("modulated_{sr}"),
            MODULATED,
            &[
                "--double",
                "--sr",
                sr,
                "-n",
                &frames,
                "--in",
                "zero",
                "--sweep",
                "fm=4,30,70,150,500",
                "--describe",
                "roughness,roughness:0.1..0.3",
            ],
        );
        assert!(ok, "{stderr}");
        let mut lines = stdout.lines();
        assert_eq!(lines.next(), Some("fm,roughness,roughness:0.1..0.3"));
        let rows: Vec<Vec<f64>> = lines
            .map(|line| line.split(',').map(|v| v.parse().unwrap()).collect())
            .collect();
        // Fastl & Zwicker: a band-pass around 70 Hz
        for (row, (low, high)) in rows.iter().zip([
            (0.0, 0.005),
            (0.3, 0.5),
            (0.99, 1.01),
            (0.25, 0.5),
            (0.0, 0.005),
        ]) {
            assert!((low..high).contains(&row[1]), "{sr} Hz: {row:?}");
            assert!((row[1] - row[2]).abs() < 0.05, "{sr} Hz: {row:?}");
        }
    }
}

#[test]
fn roughness_and_sharpness_depend_on_the_listening_level() {
    let run = |extra: &[&str]| {
        let mut args = vec![
            "--double",
            "-n",
            "17640",
            "--in",
            "zero",
            "--format",
            "json",
            "--describe",
            "roughness,sharpness",
        ];
        args.extend_from_slice(extra);
        let (ok, stdout, stderr) = probe_source("listening", MODULATED, &args);
        assert!(ok, "{stderr}");
        let described = json(&stdout)["runs"][0]["describe"].clone();
        ["roughness", "sharpness"].map(|name| described[name].as_f64())
    };
    let [Some(rough), Some(sharp)] = run(&[]) else {
        panic!("no value at the default level");
    };
    assert!((rough - 1.0).abs() < 0.01, "{rough}");
    assert!((sharp - 1.0).abs() < 0.05, "{sharp}");
    let [Some(same), _] = run(&["--describe-spl", "94"]) else {
        panic!("no value at 94 dB");
    };
    assert_eq!(same, rough);
    let [Some(louder), _] = run(&["--describe-spl", "114"]) else {
        panic!("no value at 114 dB");
    };
    assert!(louder > 1.2, "{louder}");
    // heard at -46 dB SPL: not heard
    assert_eq!(run(&["--describe-spl", "-12"]), [None, None]);
}

#[test]
fn a_sound_not_heard_says_why_it_has_no_roughness() {
    let (ok, stdout, stderr) = probe_source(
        "silent",
        "process = 0;",
        &[
            "-n",
            "8820",
            "--in",
            "zero",
            "--quiet",
            "--describe",
            "roughness,sharpness",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(
        stdout.contains("# describe roughness=NaN sharpness=NaN"),
        "{stdout}"
    );
    assert!(stdout.contains("threshold of hearing"), "{stdout}");
    assert!(stdout.contains("no loudness"), "{stdout}");
}

/// A tone of eight partials that starts `cents` off the pitch of `freq` and
/// reaches it after 80 ms.
const LATE_NOTE: &str = r#"
SR = fconstant(int fSamplingFreq, <math.h>);
freq = hslider("freq", 220, 20, 2000, 0.01);
key = hslider("key", 57, 0, 127, 1);
cents = hslider("cents", -60, -200, 200, 1);
n = (+(1) ~ _) - 1;
f = freq * pow(2, (n < 0.08 * SR) * cents / 1200);
phase = (+(f / SR) : fr) ~ _ with { fr(x) = x - floor(x); };
process = par(i, 8, sin(6.283185307179586 * (i + 1) * phase) / (i + 1)) :> *(0.2) : +(1e-9 * key);
"#;

/// 0.3 s of [`LATE_NOTE`] at 48 kHz.
fn late_note(name: &str, more: &[&str]) -> (bool, String, String) {
    let mut args = vec!["--double", "--sr", "48000", "-n", "14400", "--in", "zero"];
    args.extend(more);
    probe_source(name, LATE_NOTE, &args)
}

#[test]
fn a_note_that_starts_flat_says_by_how_much_and_when() {
    let (ok, stdout, stderr) = late_note(
        "late_note",
        &[
            "--format",
            "json",
            "--describe",
            "pitch,clarity:0.1..0.3,attack",
            "--describe-pitch",
            "freq",
            "--describe-every",
            "0.05",
        ],
    );
    assert!(ok, "{stderr}");
    let run = &json(&stdout)["runs"][0];
    // over the note, the median does not see its start
    assert!(number(&run["describe"]["pitch"]).abs() < 0.5);
    let every = &run["describe_every"];
    assert_eq!(every["at"].as_array().unwrap().len(), 6);
    let followed = every["descriptors"].as_object().unwrap();
    // attack is a whole note's
    assert_eq!(followed.len(), 2);
    let pitch = &followed["pitch"];
    assert!((number(&pitch["min"]) + 60.0).abs() < 0.5, "{pitch}");
    assert_eq!(number(&pitch["min_at"]), 0.0);
    assert!(number(&pitch["values"][2]).abs() < 0.5, "{pitch}");
    // outside its own stretch, a descriptor has no value and misses none
    let clarity = &followed["clarity:0.1..0.3"];
    assert!(clarity["values"][1].is_null() && clarity["missing"] == 0);
    assert!(number(&clarity["min"]) > 0.99);
}

#[test]
fn a_sweep_of_the_pitch_asked_follows_it_and_ranks_the_points() {
    // the control that asks and the control that is off, two renders each
    let (ok, stdout, stderr) = late_note(
        "late_note_sweep",
        &[
            "--sweep",
            "freq=110,440",
            "--sweep",
            "cents=0,-200",
            "--describe",
            "pitch",
            "--describe-pitch",
            "freq",
            "--describe-every",
            "0.025",
        ],
    );
    assert!(ok, "{stderr}");
    let mut lines = stdout.lines();
    assert_eq!(
        lines.next(),
        Some("freq,cents,pitch,pitch_min,pitch_min_at,pitch_max,pitch_max_at,pitch_missing")
    );
    let rows: Vec<Vec<f64>> = lines
        .map(|l| l.split(',').map(|v| v.parse().unwrap()).collect())
        .collect();
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert!(row[2].abs() < 0.5, "{row:?}");
        if row[1] == 0.0 {
            assert!(row[3].abs() < 0.5 && row[5].abs() < 0.5 && row[7] == 0.0);
        } else {
            // two semitones off is not the pitch asked: no value, and it says so
            assert!(row[7] >= 2.0, "{row:?}");
        }
    }
}

#[test]
fn the_pitch_asked_changes_at_its_frame_and_a_key_is_a_midi_key() {
    let follow = |pitch: &str, more: &[&str]| {
        let mut args = vec![
            "--format",
            "json",
            "--set",
            "cents=0",
            "--describe",
            "pitch,clarity",
            "--describe-pitch",
            pitch,
        ];
        args.extend(more);
        let (ok, stdout, stderr) = late_note("late_note_at", &args);
        assert!(ok, "{pitch}: {stderr}");
        let run = json(&stdout)["runs"][0]["describe"].clone();
        (number(&run["pitch"]), number(&run["clarity"]))
    };
    let (cents, clear) = follow("freq", &["--at", "7200", "freq=330"]);
    assert!(cents.abs() < 0.5 && clear > 0.999, "{cents} {clear}");
    // key 57 is 220 Hz, 58 a semitone above it
    assert!(follow("key", &[]).0.abs() < 0.5);
    assert!((follow("key", &["--set", "key=58"]).0 + 100.0).abs() < 0.5);
    // the unit told otherwise; an octave above
    assert!(follow("midi:key", &[]).0.abs() < 0.5);
    assert!((follow("hz:key", &["--set", "key=110"]).0 - 1200.0).abs() < 0.5);
    assert!((follow("110", &[]).0 - 1200.0).abs() < 0.5);
}

#[test]
fn a_polyphonic_note_is_compared_with_a_frequency() {
    let args = |pitch: &'static str| {
        [
            "--double",
            "--sr",
            "48000",
            "-n",
            "24000",
            "--nvoices",
            "2",
            "--note",
            "69@0",
            "--format",
            "json",
            "--describe",
            "pitch:0..0.2",
            "--describe-every",
            "0.05",
            "--describe-pitch",
            pitch,
        ]
    };
    let (ok, stdout, stderr) = probe_source("poly_pitch", VOICE, &args("440"));
    assert!(ok, "{stderr}");
    let doc = json(&stdout);
    let pitch = number(&doc["describe"]["pitch:0..0.2"]);
    assert!(pitch.abs() < 2.0, "{pitch}");
    let every = &doc["describe_every"]["descriptors"]["pitch:0..0.2"];
    assert!(number(&every["max"]).abs() < 2.0, "{every}");
    let (ok, _, stderr) = probe_source("poly_pitch_path", VOICE, &args("freq"));
    assert!(!ok && stderr.contains("--nvoices"), "{stderr}");
}

/// A sine whose level a control sets, at once.
const SWITCHED: &str = r#"
SR = fconstant(int fSamplingFreq, <math.h>);
n = (+(1) ~ _) - 1;
process = sin(6.283185307179586 * 441 * n / SR) * hslider("gain", 0.5, 0, 1, 0.001);
"#;

#[test]
fn a_control_that_is_not_smoothed_clicks_when_it_is_written() {
    let clicks = |name: &str, at: &str| {
        let (ok, stdout, stderr) = probe_source(
            name,
            SWITCHED,
            &[
                "--double",
                "-n",
                "44100",
                "--in",
                "zero",
                "--format",
                "json",
                "--at",
                at,
                "gain=0.1",
                "--describe",
                "click,click-at,band:400,band:500,band:2000",
            ],
        );
        assert!(ok, "{stderr}");
        json(&stdout)["runs"][0]["describe"].clone()
    };
    // a quarter of a period after a zero of the sine: a jump of 0.4
    let cut = clicks("switched", "22075");
    assert!((number(&cut["click"]) - 20.0 * (0.4f64 / 0.001_974).log10()).abs() < 0.2);
    let at = number(&cut["click-at"]);
    assert!((at * 44_100.0 - 22_075.0).abs() < 1.5, "{at}");
    // after the end, nothing jumps
    let steady = clicks("steady", "50000");
    assert!(steady["click-at"].is_null() && number(&steady["click"]) < 0.1);
    // 441 Hz is near the edge of two bands, 447 Hz, which share its power
    let power = |band: &str| 10f64.powf(number(&steady[band]) / 10.0);
    let level = 10.0 * (power("band:400") + power("band:500")).log10();
    assert!((level - 10.0 * 0.125f64.log10()).abs() < 0.05, "{level}");
    assert!(number(&steady["band:2000"]) < level - 60.0);
}
