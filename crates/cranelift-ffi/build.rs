//! Build script of `cranelift-ffi`: one loader path to set, and whether the
//! sources were modified.
//!
//! With the `llvm` feature, faustprobe's `--engine llvm` links `llvm-ffi`,
//! which links a shared LLVM when the installation has one. A shared LLVM
//! outside the loader path (MacPorts, Homebrew, `/usr/lib/llvm-N`) needs an
//! rpath in each binary that loads it, and `llvm-ffi` can set one only for
//! its own targets. It hands its library directory over through its `links`
//! key (`DEP_FAUST_LLVM_LIBDIR`), which this script adds as an rpath to this
//! package's binaries and tests. Nothing is emitted for a static LLVM, or
//! without the feature.
//!
//! faustprobe's provenance (`"provenance"` in its JSON documents, and
//! `-v --format json`) says which commit it was built from, which the
//! `compiler` crate records (`FAUST_RS_COMMIT`), and whether the sources it
//! was built from differ from that commit, which this script records:
//! `FAUSTPROBE_MODIFIED` is `true` when `git status` lists a change, tracked
//! or not, under `crates/*/src`, `crates/*/build.rs`, `crates/*/Cargo.toml`,
//! `Cargo.toml` or `Cargo.lock`, `false` when it lists none. It is not set
//! outside a Git checkout of this repository. Those paths are watched, so the
//! script runs again when one of them changes, and when `HEAD` moves.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    record_modified();
    if std::env::var_os("CARGO_FEATURE_LLVM").is_none()
        || std::env::var("CARGO_CFG_TARGET_FAMILY").as_deref() != Ok("unix")
    {
        return;
    }
    if let Some(dir) = std::env::var_os("DEP_FAUST_LLVM_LIBDIR") {
        let dir = dir.to_string_lossy();
        println!("cargo:rustc-link-arg-bins=-Wl,-rpath,{dir}");
        println!("cargo:rustc-link-arg-tests=-Wl,-rpath,{dir}");
    }
}

/// Runs `git -C dir args` and returns its standard output, or `None` when
/// `git` is missing or fails.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A path printed by `git rev-parse`, which may be relative to `dir`.
fn git_path(dir: &Path, printed: &str) -> PathBuf {
    let path = PathBuf::from(printed.trim());
    if path.is_absolute() {
        path
    } else {
        dir.join(path)
    }
}

/// Sets `FAUSTPROBE_MODIFIED` (see the module documentation).
fn record_modified() {
    let manifest_dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"),
    );
    // Only a checkout of this repository, as `crates/compiler/build.rs`.
    let Some(top) = git(&manifest_dir, &["rev-parse", "--show-toplevel"]) else {
        return;
    };
    let top = PathBuf::from(top.trim());
    let expected = top.join("crates").join("cranelift-ffi");
    if expected.canonicalize().ok() != manifest_dir.canonicalize().ok() {
        return;
    }

    // What is watched is what is asked of `git status`: a change elsewhere
    // (a journal, a test's recording) neither runs the script nor counts.
    let mut watched = vec![top.join("Cargo.toml"), top.join("Cargo.lock")];
    if let Ok(crates) = std::fs::read_dir(top.join("crates")) {
        let mut dirs: Vec<PathBuf> = crates.flatten().map(|entry| entry.path()).collect();
        dirs.sort();
        for dir in dirs {
            for name in ["src", "build.rs", "Cargo.toml"] {
                watched.push(dir.join(name));
            }
        }
    }
    if let Some(git_dir) = git(&manifest_dir, &["rev-parse", "--git-dir"]) {
        let git_dir = git_path(&manifest_dir, &git_dir);
        let common_dir = git(&manifest_dir, &["rev-parse", "--git-common-dir"])
            .map_or_else(|| git_dir.clone(), |dir| git_path(&manifest_dir, &dir));
        watched.push(git_dir.join("HEAD"));
        watched.push(common_dir.join("packed-refs"));
        watched.push(common_dir.join("refs").join("heads"));
    }
    // Only existing paths: Cargo runs a script on every build while a
    // watched path is missing.
    for path in watched.iter().filter(|path| path.exists()) {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let Some(status) = git(
        &top,
        &[
            "status",
            "--porcelain",
            "--",
            "crates/*/src/*",
            "crates/*/build.rs",
            "crates/*/Cargo.toml",
            "Cargo.toml",
            "Cargo.lock",
        ],
    ) else {
        return;
    };
    let modified = !status.trim().is_empty();
    println!("cargo:rustc-env=FAUSTPROBE_MODIFIED={modified}");
}
