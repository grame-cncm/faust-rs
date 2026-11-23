//! Locates LLVM, compiles the C++ shim, and links LLVM for the `llvm` feature.
//!
//! Without the `llvm` feature this script does nothing and the crate needs no
//! LLVM. With it:
//!
//! - LLVM is found through `LLVM_SYS_211_PREFIX` (the `llvm-sys` convention),
//!   or else through `llvm-config-21` / `llvm-config` on `PATH`. Its major
//!   version must be [`LLVM_MAJOR`], read from `llvm/Config/llvm-config.h`.
//! - `FAUST_LLVM_LINK_MODE=auto|shared|static` selects the linking (default
//!   `auto`: shared when the installation has a shared LLVM, else static).
//!   Shared links the monolithic `libLLVM` that `llvm-config --link-shared`
//!   names (or `LLVM-C.lib` on a Windows install without `llvm-config`);
//!   static links only [`STATIC_COMPONENTS`] and their system libraries,
//!   looked for in the `lib` directories near the LLVM prefix and in
//!   `FAUST_LLVM_SYSTEM_LIB_DIRS`.
//! - The shim archive is emitted before the LLVM libraries: GNU ld resolves
//!   archives left to right, so a shim placed after static LLVM fails to link.
//!
//! The approach follows onda's `onda_codegen_llvm/build.rs`; see
//! `porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md` §2.1
//! and §5.2.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The pinned LLVM major version (decision D2 of the plan); `llvm-sys` 211.
const LLVM_MAJOR: u32 = 21;
const PREFIX_ENV: &str = "LLVM_SYS_211_PREFIX";
const LINK_MODE_ENV: &str = "FAUST_LLVM_LINK_MODE";
/// Extra directories for the system libraries of a static LLVM (`zstd`,
/// `xml2`, ...), as a `PATH`-style list.
const SYSTEM_LIB_DIRS_ENV: &str = "FAUST_LLVM_SYSTEM_LIB_DIRS";
/// LLVM components a static build links: IR, the ORC JIT, the host code
/// generator, and the new pass manager.
const STATIC_COMPONENTS: [&str; 4] = ["core", "orcjit", "native", "passes"];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=native/shim.cpp");
    if env::var_os("CARGO_FEATURE_LLVM").is_none() {
        return;
    }
    println!("cargo:rerun-if-env-changed={PREFIX_ENV}");
    println!("cargo:rerun-if-env-changed={LINK_MODE_ENV}");
    println!("cargo:rerun-if-env-changed={SYSTEM_LIB_DIRS_ENV}");
    println!("cargo:rerun-if-env-changed=PATH");

    let llvm = Llvm::locate();
    llvm.check_version();

    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .include(&llvm.include_dir)
        .file("native/shim.cpp")
        .warnings(false)
        .compile("faust_llvm_shim");

    match llvm.link_mode() {
        LinkMode::Shared(libs) => link_shared(&llvm, &libs),
        LinkMode::Static => link_static(&llvm),
    }
}

struct Llvm {
    prefix: PathBuf,
    config: Option<PathBuf>,
    include_dir: PathBuf,
    lib_dir: PathBuf,
}

enum LinkMode {
    Shared(Vec<String>),
    Static,
}

impl Llvm {
    fn locate() -> Self {
        let (prefix, config) = if let Some(prefix) = env::var_os(PREFIX_ENV) {
            let prefix = PathBuf::from(prefix);
            let config = config_in(&prefix.join("bin"));
            (prefix, config)
        } else if let Some(config) = config_on_path() {
            let prefix = PathBuf::from(run(&config, &["--prefix"]).trim());
            (prefix, Some(config))
        } else {
            panic!(
                "the `llvm` feature needs LLVM {LLVM_MAJOR}: set {PREFIX_ENV} to its installation \
                 prefix, or put `llvm-config-{LLVM_MAJOR}` or `llvm-config` on PATH"
            );
        };
        let dir = |flag: &str, fallback: &str| match &config {
            Some(config) => PathBuf::from(run(config, &[flag]).trim()),
            None => prefix.join(fallback),
        };
        let include_dir = dir("--includedir", "include");
        let lib_dir = dir("--libdir", "lib");
        Self {
            prefix,
            config,
            include_dir,
            lib_dir,
        }
    }

    fn check_version(&self) {
        let header = self.include_dir.join("llvm/Config/llvm-config.h");
        let text = fs::read_to_string(&header).unwrap_or_else(|err| {
            panic!(
                "cannot read {} (LLVM at {}): {err}",
                header.display(),
                self.prefix.display()
            )
        });
        let major = text
            .lines()
            .find_map(|line| line.strip_prefix("#define LLVM_VERSION_MAJOR "))
            .and_then(|value| value.trim().parse::<u32>().ok())
            .unwrap_or_else(|| panic!("no LLVM_VERSION_MAJOR in {}", header.display()));
        if major != LLVM_MAJOR {
            panic!(
                "LLVM at {} is version {major}; the `llvm` feature needs LLVM {LLVM_MAJOR}",
                self.prefix.display()
            );
        }
    }

    fn link_mode(&self) -> LinkMode {
        let requested = env::var(LINK_MODE_ENV)
            .unwrap_or_default()
            .to_ascii_lowercase();
        match requested.as_str() {
            "" | "auto" => self
                .shared_libs()
                .map_or(LinkMode::Static, LinkMode::Shared),
            "shared" | "dynamic" => LinkMode::Shared(self.shared_libs().unwrap_or_else(|| {
                panic!(
                    "{LINK_MODE_ENV}=shared, but LLVM at {} has no shared library",
                    self.prefix.display()
                )
            })),
            "static" => LinkMode::Static,
            other => panic!("unsupported {LINK_MODE_ENV}='{other}': use auto, shared or static"),
        }
    }

    /// The shared LLVM libraries, if this installation provides them.
    fn shared_libs(&self) -> Option<Vec<String>> {
        if let Some(config) = &self.config {
            let output = Command::new(config)
                .args(["--link-shared", "--libs"])
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let libs: Vec<String> = String::from_utf8_lossy(&output.stdout)
                .split_whitespace()
                .filter_map(lib_name)
                .collect();
            return (!libs.is_empty()).then_some(libs);
        }
        // The official Windows installers ship `LLVM-C.dll` and its import
        // library, but no `llvm-config`.
        self.lib_dir
            .join("LLVM-C.lib")
            .exists()
            .then(|| vec!["LLVM-C".to_owned()])
    }

    fn config(&self) -> &Path {
        self.config.as_deref().unwrap_or_else(|| {
            panic!(
                "a static LLVM link needs llvm-config, absent from {}",
                self.prefix.display()
            )
        })
    }
}

fn link_shared(llvm: &Llvm, libs: &[String]) {
    println!("cargo:rustc-link-search=native={}", llvm.lib_dir.display());
    for lib in libs {
        println!("cargo:rustc-link-lib=dylib={lib}");
    }
    // Lets this crate's tests find a shared LLVM installed outside the loader
    // path (Homebrew, MacPorts, /usr/lib/llvm-N). It applies to this package's
    // own targets only; a dependent that links LLVM shared arranges its own
    // loader path, from `DEP_FAUST_LLVM_LIBDIR` (the `links` key), as
    // `cranelift-ffi`'s build script does for faustprobe.
    if env::var("CARGO_CFG_TARGET_FAMILY").as_deref() == Ok("unix") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{}", llvm.lib_dir.display());
        println!("cargo:libdir={}", llvm.lib_dir.display());
    }
}

fn link_static(llvm: &Llvm) {
    let config = llvm.config();
    let mut args = vec!["--link-static", "--libnames"];
    args.extend(STATIC_COMPONENTS);
    println!("cargo:rustc-link-search=native={}", llvm.lib_dir.display());
    for token in run(config, &args).split_whitespace() {
        if let Some(name) = lib_name(token) {
            println!("cargo:rustc-link-lib=static={name}");
        }
    }
    args[1] = "--system-libs";
    let mut search: Vec<PathBuf> = env::var_os(SYSTEM_LIB_DIRS_ENV)
        .map(|dirs| env::split_paths(&dirs).collect())
        .unwrap_or_default();
    for token in run(config, &args).split_whitespace() {
        let Some(name) = lib_name(token) else {
            continue;
        };
        // `--system-libs` prints either absolute paths or bare `-lzstd`; a
        // bare name may live beside the LLVM install rather than in a system
        // directory (MacPorts `/opt/local/lib`, Homebrew `/opt/homebrew/lib`).
        let path = Path::new(token);
        let dir = if path.is_absolute() {
            path.parent().map(Path::to_path_buf)
        } else {
            dir_near_prefix(&llvm.prefix, &name)
        };
        if let Some(dir) = dir
            && !search.contains(&dir)
        {
            search.push(dir);
        }
        println!("cargo:rustc-link-lib=dylib={name}");
    }
    for dir in search {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    // The C++ runtime static LLVM needs is linked by `cc` for the shim.
}

/// The `lib` directory of an ancestor of the LLVM prefix that holds `name`.
fn dir_near_prefix(prefix: &Path, name: &str) -> Option<PathBuf> {
    let files = [
        format!("lib{name}.a"),
        format!("lib{name}.dylib"),
        format!("lib{name}.so"),
    ];
    prefix
        .ancestors()
        .skip(1)
        .take(3)
        .map(|ancestor| ancestor.join("lib"))
        .find(|dir| files.iter().any(|file| dir.join(file).exists()))
}

/// Library name from an `llvm-config` token: `-lLLVM-21`, `libLLVMCore.a`,
/// `/path/libz.dylib` or `LLVMCore.lib`.
fn lib_name(token: &str) -> Option<String> {
    let token = token.trim().trim_matches('"');
    if let Some(name) = token.strip_prefix("-l") {
        return (!name.is_empty()).then(|| name.to_owned());
    }
    if token.is_empty() || token.starts_with('-') {
        return None;
    }
    let stem = Path::new(token).file_stem()?.to_str()?;
    // `libLLVM.so.21.1` keeps a version suffix in its stem.
    let stem = stem.split(".so").next().unwrap_or(stem);
    Some(stem.strip_prefix("lib").unwrap_or(stem).to_owned())
}

fn config_in(bin: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "llvm-config.exe"
    } else {
        "llvm-config"
    };
    let path = bin.join(name);
    path.is_file().then_some(path)
}

fn config_on_path() -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    let versioned = format!("llvm-config-{LLVM_MAJOR}");
    for name in [versioned.as_str(), "llvm-config"] {
        for dir in env::split_paths(&path) {
            for candidate in [dir.join(name), dir.join(format!("{name}.exe"))] {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn run(program: &Path, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|err| panic!("cannot run {} {args:?}: {err}", program.display()));
    if !output.status.success() {
        panic!(
            "{} {args:?} failed: {}",
            program.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8_lossy(&output.stdout).into_owned()
}
