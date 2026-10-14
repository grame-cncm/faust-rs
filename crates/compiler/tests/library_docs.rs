//! Documentation conventions of the project libraries `libraries/interleave.lib`
//! and `libraries/spectral.lib`, following the faustlibraries contributing
//! guide (<https://faustlibraries.grame.fr/contributing/>): the library header
//! with its official prefix, one `//---` block per public function with a
//! `#### Usage`, a `Where:` bullet per parameter of the definition and a
//! `#### Test` entry named `functionName_test`, the `author` and SPDX
//! `license` declarations, and no undocumented public definition.
//!
//! Each library's `#### Test` entries are mirrored by
//! `tests/corpus/<library>_all_functions.dsp`, which the test suite compiles
//! and runs (here for `interleave.lib`, which imports nothing; in
//! `spectral_lib.rs` for `spectral.lib`, which needs `analyzers.lib`). The
//! mirror is checked here entry by entry, so a Test entry cannot change
//! without its compiled copy.

use std::io::Cursor;
use std::path::PathBuf;

use codegen::backends::interp::{FbcDspInstance, InterpOptions, read_fbc};
use compiler::{Compiler, SignalFirLane};

fn workspace_dir(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join(rel)
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(workspace_dir(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

/// One `//---` documentation block and the definition that follows it.
struct DocBlock {
    name: String,
    lines: Vec<String>,
    /// The non-blank, non-comment lines after the closing `//---` line, up to
    /// and including the definition.
    after: Vec<String>,
}

/// The function name in a block title line `//---`(pr.)name`---`.
fn title_name(line: &str, prefix: &str) -> Option<String> {
    let open = format!("`({prefix}.)");
    let start = line.find(&open)? + open.len();
    let end = start + line[start..].find('`')?;
    line.starts_with("//---")
        .then(|| line[start..end].to_owned())
}

fn is_rule(line: &str) -> bool {
    line.len() >= 12 && line.starts_with("//") && line[2..].chars().all(|c| c == '-')
}

fn doc_blocks(text: &str, prefix: &str) -> Vec<DocBlock> {
    let lines: Vec<&str> = text.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some(name) = title_name(lines[i], prefix) {
            let mut j = i + 1;
            while !is_rule(lines[j]) {
                j += 1;
            }
            let body = lines[i + 1..j].iter().map(|l| (*l).to_owned()).collect();
            let mut after = Vec::new();
            let mut k = j + 1;
            while k < lines.len() {
                let l = lines[k].trim();
                if !l.is_empty() && !l.starts_with("//") {
                    after.push(l.to_owned());
                    if !l.starts_with("declare ") {
                        break;
                    }
                }
                k += 1;
            }
            blocks.push(DocBlock {
                name,
                lines: body,
                after,
            });
            i = j;
        }
        i += 1;
    }
    blocks
}

/// The code lines of the fenced block that follows the line `heading`.
fn fenced(block: &DocBlock, heading: &str) -> Option<Vec<String>> {
    let at = block.lines.iter().position(|l| l.trim() == heading)?;
    let open = at
        + block.lines[at..]
            .iter()
            .position(|l| l.trim() == "// ```")?;
    let close = open
        + 1
        + block.lines[open + 1..]
            .iter()
            .position(|l| l.trim() == "// ```")?;
    Some(
        block.lines[open + 1..close]
            .iter()
            .map(|l| {
                l.strip_prefix("// ")
                    .unwrap_or(l.trim_start_matches("//"))
                    .to_owned()
            })
            .collect(),
    )
}

/// The parameter names of a definition `name(a, b) = ...` (none for `name = ...`).
fn parameters(definition: &str, name: &str) -> Vec<String> {
    let rest = definition
        .strip_prefix(name)
        .unwrap_or_else(|| panic!("{name}: definition `{definition}`"));
    if !rest.starts_with('(') {
        return Vec::new();
    }
    let close = rest.find(')').expect("closing parenthesis");
    rest[1..close]
        .split(',')
        .map(|p| p.trim().to_owned())
        .collect()
}

/// Top-level public definitions: a name at column 0 followed by `=` or `(`,
/// not a `library` binding, not an `_internal` helper.
fn public_definitions(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in text.lines() {
        let Some(first) = line.chars().next() else {
            continue;
        };
        if !(first.is_ascii_lowercase() || first.is_ascii_uppercase())
            || line.starts_with("declare")
        {
            continue;
        }
        let name: String = line
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let rest = line[name.len()..].trim_start();
        if (rest.starts_with('=') || rest.starts_with('('))
            && !rest.contains("library(")
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    names
}

/// The Test entries of a library (import lines removed), in library order.
fn test_entries(blocks: &[DocBlock]) -> Vec<String> {
    blocks
        .iter()
        .filter_map(|b| fenced(b, "// #### Test"))
        .map(|code| {
            code.into_iter()
                .filter(|l| !l.contains("= library("))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect()
}

fn check_library(lib: &str, prefix: &str) {
    let text = read(&format!("libraries/{lib}"));
    let mut problems = Vec::new();

    let first = text.lines().next().unwrap_or_default();
    if !(first.starts_with("//###") && first.contains(&format!(" {lib} "))) {
        problems.push(format!(
            "the first line is not the `//### {lib} ###` banner"
        ));
    }
    if !text.contains(&format!("Its official prefix is `{prefix}`.")) {
        problems.push(format!("the header does not state the prefix `{prefix}`"));
    }
    for key in ["name", "version"] {
        if !text.contains(&format!("\ndeclare {key} \"")) {
            problems.push(format!("no `declare {key}`"));
        }
    }

    let blocks = doc_blocks(&text, prefix);
    for b in &blocks {
        let n = &b.name;
        let usage = fenced(b, "// #### Usage");
        match &usage {
            None => problems.push(format!("{n}: no #### Usage")),
            Some(code) => {
                let call = code.join(" ");
                if !call.contains(&format!("{n}(")) && !call.contains(&format!(" {n} ")) {
                    problems.push(format!("{n}: the Usage does not call it: `{call}`"));
                }
                if call.contains(&format!("{prefix}.")) {
                    problems.push(format!("{n}: the Usage writes its own prefix: `{call}`"));
                }
                if !call.contains(" : ") {
                    problems.push(format!(
                        "{n}: the Usage shows no input/output shape: `{call}`"
                    ));
                }
            }
        }
        match fenced(b, "// #### Test") {
            None => problems.push(format!("{n}: no #### Test")),
            Some(code) => {
                if !code.iter().any(|l| l.starts_with(&format!("{n}_test = "))) {
                    problems.push(format!("{n}: no `{n}_test` in its Test"));
                }
                if !code
                    .iter()
                    .any(|l| l.contains(&format!("{prefix} = library(\"{lib}\")")))
                {
                    problems.push(format!("{n}: the Test does not import {lib}"));
                }
            }
        }
        for declaration in [
            format!("declare {n} author \"faust-rs\";"),
            format!("declare {n} license \"MIT\";"),
        ] {
            if !b.after.contains(&declaration) {
                problems.push(format!("{n}: no `{declaration}` after its block"));
            }
        }
        let definition = b.after.last().cloned().unwrap_or_default();
        if !definition.starts_with(n.as_str()) {
            problems.push(format!("{n}: the block is not followed by its definition"));
            continue;
        }
        for p in parameters(&definition, n) {
            let bullet = format!("// * `{p}`:");
            if !b.lines.iter().any(|l| l.starts_with(&bullet)) {
                problems.push(format!("{n}: no `Where:` bullet for `{p}`"));
            }
        }
    }

    let documented: Vec<&str> = blocks.iter().map(|b| b.name.as_str()).collect();
    for name in public_definitions(&text) {
        if !name.starts_with('_') && !documented.contains(&name.as_str()) {
            problems.push(format!(
                "{name}: public definition without a documentation block"
            ));
        }
    }

    let stem = lib.trim_end_matches(".lib");
    let mirror = read(&format!("tests/corpus/{stem}_all_functions.dsp"));
    let entries = test_entries(&blocks);
    for entry in &entries {
        if !mirror.contains(entry.as_str()) {
            problems.push(format!(
                "tests/corpus/{stem}_all_functions.dsp lacks the Test entry `{entry}`"
            ));
        }
    }
    let names: Vec<String> = entries
        .iter()
        .flat_map(|e| {
            e.lines()
                .filter_map(|l| l.split_once(" = ").map(|(n, _)| n.to_owned()))
        })
        .filter(|n| n.ends_with("_test"))
        .collect();
    let process = format!("process = {};", names.join(", "));
    if !mirror.contains(&process) {
        problems.push(format!(
            "tests/corpus/{stem}_all_functions.dsp: expected `{process}`"
        ));
    }

    assert!(
        problems.is_empty(),
        "{lib} documentation:\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn interleave_lib_follows_the_faustlibraries_documentation_conventions() {
    check_library("interleave.lib", "il");
}

#[test]
fn spectral_lib_follows_the_faustlibraries_documentation_conventions() {
    check_library("spectral.lib", "sp");
}

/// The mirror of `interleave.lib`'s Test entries compiles and runs; it needs
/// only `libraries/` (the library imports nothing).
#[test]
fn every_documented_interleave_function_compiles_and_runs() {
    let path = workspace_dir("tests/corpus/interleave_all_functions.dsp");
    let fbc = Compiler::new()
        .compile_file_to_interp_with_lane(
            &path,
            &[workspace_dir("tests/corpus"), workspace_dir("libraries")],
            &InterpOptions::default(),
            SignalFirLane::TransformFastLane,
        )
        .unwrap_or_else(|e| panic!("interleave_all_functions: {e}"));
    let mut factory = read_fbc::<f32>(&mut Cursor::new(fbc)).expect("parse the bytecode");
    let mut instance = FbcDspInstance::new(&mut factory);
    instance.init(48_000);
    // frame_clock, frame_clock_hop, serialize_in (4), up0, serialize_out,
    // interleave, interleave_hop.
    let outputs = usize::try_from(instance.get_num_outputs()).expect("outputs");
    assert_eq!(outputs, 10, "the outputs of every Test entry");
    let frames = 64;
    let mut out = vec![vec![0.0_f32; frames]; outputs];
    let mut slices: Vec<&mut [f32]> = out.iter_mut().map(Vec::as_mut_slice).collect();
    instance
        .try_compute(i32::try_from(frames).expect("frames"), &[], &mut slices)
        .expect("compute");
    assert!(
        out.iter().flatten().all(|v| v.is_finite()),
        "non-finite output"
    );
    // interleave_test (output 8): lane i scaled by i + 1 on a ramp 1, 2, ...,
    // 3 samples late: at t = 3 (first fire), lane 0 = x(0) = 1, times 1.
    assert_eq!(out[8][3], 1.0, "interleave_test at its first fire");
    // interleave_hop_test (output 9): two half-weighted overlapping frames
    // rebuild the ramp, 7 samples late, once both frames are full.
    for (t, &v) in out[9].iter().enumerate().skip(16) {
        assert_eq!(v, (t - 6) as f32, "interleave_hop_test at {t}");
    }
}
