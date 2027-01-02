//! Builds and verifies the local libfaust-rs C/C++ distribution surface.
//!
//! The check intentionally exercises the installed shape of the Rust port:
//! build the unified `faust-ffi` dynamic library, compare exported symbols
//! against a checked-in baseline and maintained C headers, and syntax-check
//! tiny C and C++ clients with callback-table layout assertions.

use super::*;

const EXPORT_BASELINE_REL_PATH: &str = "porting/generated/libfaust-rs-exported-symbols.txt";

/// Builds `faust-ffi`, publishes the native `libfaust-rs` artifacts, checks
/// exported C symbols against the checked-in baseline and local headers, and
/// syntax-checks tiny C/C++ clients using the maintained wrapper headers,
/// including `UIGlue`, `MetaGlue`, and `FAUSTFLOAT` layout assertions.
///
/// `--bless` refreshes the exported-symbol baseline after the header coverage
/// check succeeds. Baseline refreshes are explicit because removing an export
/// is an external ABI change even when no Rust caller observes it.
pub(crate) fn libfaust_export_check(
    args: LibfaustExportCheckArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    let dynamic_library = build_libfaust_distribution(false)?;

    let workspace = workspace_root();
    if !dynamic_library.exists() {
        return Err(format!(
            "expected libfaust-rs dynamic library after build: {}",
            dynamic_library.display()
        )
        .into());
    }

    let header_symbols = expected_header_symbols(&workspace)?;
    let exported = exported_dynamic_symbols(&dynamic_library)?;
    let missing = header_symbols
        .difference(&exported)
        .cloned()
        .collect::<Vec<String>>();
    if !missing.is_empty() {
        return Err(format!(
            "libfaust-rs dynamic library is missing header-declared exports: {}",
            missing.join(", ")
        )
        .into());
    }

    let baseline_path = workspace.join(EXPORT_BASELINE_REL_PATH);
    if args.bless {
        write_export_baseline(&baseline_path, &exported)?;
        let non_header_exports = exported
            .difference(&header_symbols)
            .cloned()
            .collect::<Vec<String>>();
        println!(
            "non-header exports captured by the baseline ({}): {}",
            non_header_exports.len(),
            display_symbol_diff(&non_header_exports)
        );
    } else {
        let baseline = read_export_baseline(&baseline_path)?;
        let removed = baseline
            .difference(&exported)
            .cloned()
            .collect::<Vec<String>>();
        let added = exported
            .difference(&baseline)
            .cloned()
            .collect::<Vec<String>>();
        if !removed.is_empty() || !added.is_empty() {
            return Err(format!(
                "libfaust-rs exports differ from {}:\nremoved: {}\nadded: {}\nrefresh intentionally with `cargo run -p xtask -- libfaust-export-check --bless`",
                EXPORT_BASELINE_REL_PATH,
                display_symbol_diff(&removed),
                display_symbol_diff(&added)
            )
            .into());
        }
    }

    syntax_check_headers(&workspace)?;
    run_libfaust_cpp_client(&workspace, &dynamic_library)?;
    run_free_c_memory_c_client(&workspace, &dynamic_library)?;
    run_box_overloads_cpp_client(&workspace, &dynamic_library)?;
    run_box_signal_cpp_client(&workspace, &dynamic_library)?;
    run_wrapper_cpp_clients(&workspace, &dynamic_library)?;
    run_llvm_cpp_client(&workspace)?;

    println!(
        "libfaust-rs export check: {} exports, {} header declarations, baseline {}{}",
        exported.len(),
        header_symbols.len(),
        EXPORT_BASELINE_REL_PATH,
        if args.bless { " refreshed" } else { " matched" }
    );
    println!(
        "libfaust-rs export artifact: {}",
        workspace_relative_path(&dynamic_library)
    );
    Ok(())
}

fn display_symbol_diff(symbols: &[String]) -> String {
    if symbols.is_empty() {
        "(none)".to_owned()
    } else {
        symbols.join(", ")
    }
}

fn read_export_baseline(path: &Path) -> Result<BTreeSet<String>, Box<dyn std::error::Error>> {
    let contents = fs::read_to_string(path).map_err(|error| {
        format!(
            "cannot read libfaust export baseline {}: {error}; create it with `cargo run -p xtask -- libfaust-export-check --bless`",
            workspace_relative_path(path)
        )
    })?;
    let symbols = contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect::<BTreeSet<String>>();
    if symbols.is_empty() {
        return Err(format!(
            "libfaust export baseline is empty: {}",
            workspace_relative_path(path)
        )
        .into());
    }
    Ok(symbols)
}

fn write_export_baseline(
    path: &Path,
    symbols: &BTreeSet<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut output = String::from(
        "# Unified libfaust-rs exported C symbol baseline.\n\
         # Refresh intentionally with:\n\
         # cargo run -p xtask -- libfaust-export-check --bless\n",
    );
    for symbol in symbols {
        writeln!(output, "{symbol}")?;
    }
    fs::write(path, output)?;
    Ok(())
}

/// Builds and publishes the C/C++ distribution artifacts.
///
/// Rust library target names cannot contain hyphens, so `faust-ffi` builds
/// internal `faust_rs` artifacts and this packaging step publishes the stable
/// native names: `libfaust-rs.a` plus the platform dynamic-library equivalent.
/// Returns the published dynamic-library path.
pub(crate) fn build_libfaust_distribution(
    release: bool,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let mut command = Command::new("cargo");
    command.args(["build", "-p", "faust-ffi"]);
    if release {
        command.arg("--release");
    }
    let status = command.status()?;
    if !status.success() {
        return Err("cargo build -p faust-ffi failed".into());
    }

    let profile = if release { "release" } else { "debug" };
    let artifact_dir = workspace_root().join("target").join(profile);
    Ok(publish_libfaust_native_artifacts(&artifact_dir)?)
}

/// Parses and runs the explicit native C/C++ distribution workflow.
pub(crate) fn build_libfaust_distribution_command(
    args: BuildLibfaustArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    let dynamic_library = build_libfaust_distribution(args.release)?;
    println!(
        "libfaust-rs native distribution ready: {}",
        workspace_relative_path(&dynamic_library)
    );
    Ok(())
}

pub(crate) fn publish_libfaust_native_artifacts(artifact_dir: &Path) -> Result<PathBuf, io::Error> {
    let static_source = artifact_dir.join(native_static_library_name("faust_rs"));
    let static_destination = artifact_dir.join(native_static_library_name("faust-rs"));
    publish_native_artifact(&static_source, &static_destination)?;

    let dynamic_source = artifact_dir.join(native_dynamic_library_name("faust_rs"));
    let dynamic_destination = artifact_dir.join(native_dynamic_library_name("faust-rs"));
    publish_native_artifact(&dynamic_source, &dynamic_destination)?;
    Ok(dynamic_destination)
}

fn publish_native_artifact(source: &Path, destination: &Path) -> Result<(), io::Error> {
    if source.is_file() {
        if destination.exists() {
            fs::remove_file(destination)?;
        }
        fs::rename(source, destination)?;
        return Ok(());
    }
    if destination.is_file() {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("native library artifact not found at {}", source.display()),
    ))
}

pub(crate) fn native_static_library_name(stem: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{stem}.lib")
    } else {
        format!("lib{stem}.a")
    }
}

pub(crate) fn native_dynamic_library_name(stem: &str) -> String {
    format!(
        "{}{}{}",
        std::env::consts::DLL_PREFIX,
        stem,
        std::env::consts::DLL_SUFFIX
    )
}

fn expected_header_symbols(
    workspace: &Path,
) -> Result<BTreeSet<String>, Box<dyn std::error::Error>> {
    let headers = [
        workspace.join("crates/box-ffi/include/libfaust-box-c.h"),
        workspace.join("crates/signal-ffi/include/libfaust-signal-c.h"),
        workspace.join("crates/interp-ffi/include/interpreter-dsp-c.h"),
        workspace.join("crates/cranelift-ffi/include/cranelift-dsp-c.h"),
        workspace.join("crates/libfaust-ffi/include/libfaust-c.h"),
    ];
    let mut symbols = BTreeSet::new();
    for header in headers {
        for symbol in parse_c_header_function_symbols(&fs::read_to_string(&header)?) {
            symbols.insert(symbol);
        }
    }
    Ok(symbols)
}

fn parse_c_header_function_symbols(header: &str) -> Vec<String> {
    let mut symbols = Vec::new();
    let mut pending = String::new();
    let header = strip_c_comments(header);

    for raw_line in header.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with("//")
            || line == "{"
            || line == "}"
            || line == "};"
            || line == "extern \"C\" {"
        {
            continue;
        }

        if pending.is_empty()
            && (line.starts_with("typedef ")
                || line.starts_with("enum ")
                || line.starts_with("struct "))
        {
            continue;
        }

        if pending.is_empty() && !line.contains('(') {
            continue;
        }

        if !pending.is_empty() {
            pending.push(' ');
        }
        pending.push_str(line);

        if pending.ends_with(';') {
            if let Some(name) = extract_c_function_name(&pending) {
                symbols.push(name);
            }
            pending.clear();
        }
    }

    symbols.sort();
    symbols.dedup();
    symbols
}

fn strip_c_comments(source: &str) -> String {
    let mut output = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut in_block_comment = false;

    while let Some(character) = chars.next() {
        if in_block_comment {
            if character == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block_comment = false;
            } else if character == '\n' {
                output.push('\n');
            }
        } else if character == '/' && chars.peek() == Some(&'*') {
            chars.next();
            in_block_comment = true;
        } else if character == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for comment_character in chars.by_ref() {
                if comment_character == '\n' {
                    output.push('\n');
                    break;
                }
            }
        } else {
            output.push(character);
        }
    }

    output
}

fn exported_dynamic_symbols(path: &Path) -> Result<BTreeSet<String>, Box<dyn std::error::Error>> {
    let output = if cfg!(target_os = "macos") {
        Command::new("nm").args(["-gU"]).arg(path).output()?
    } else if cfg!(target_os = "windows") {
        Command::new("dumpbin").arg("/exports").arg(path).output()?
    } else {
        Command::new("nm")
            .args(["-D", "--defined-only"])
            .arg(path)
            .output()?
    };

    if !output.status.success() {
        return Err(format!(
            "failed to inspect dynamic symbols for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_exported_symbol_lines(&stdout))
}

fn parse_exported_symbol_lines(output: &str) -> BTreeSet<String> {
    output
        .lines()
        .filter_map(|line| {
            line.split_whitespace()
                .last()
                .map(|name| name.trim_start_matches('_').to_string())
                .filter(|name| is_libfaust_c_symbol(name))
        })
        .collect()
}

fn is_libfaust_c_symbol(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "C",
        "buildUserInterface",
        "clear",
        "clone",
        "compute",
        "create",
        "delete",
        "destroy",
        "expand",
        "free",
        "generate",
        "get",
        "init",
        "instance",
        "metadata",
        "read",
        "register",
        "set",
        "start",
        "stop",
        "unregister",
        "write",
    ];

    !name.is_empty()
        && name
            .chars()
            .all(|character| character == '_' || character.is_ascii_alphanumeric())
        && PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

fn syntax_check_headers(workspace: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = workspace.join("target/libfaust-export-check");
    fs::create_dir_all(&out_dir)?;

    let c_file = out_dir.join("smoke-core.c");
    fs::write(
        &c_file,
        r#"#include "libfaust-box-c.h"
#include "libfaust-signal-c.h"

int main(void) {
    Signal s = CsigInput(0);
    Box b = CboxWire();
    const char* box_error = getCCompleteBoxError();
    const char* signal_error = getCCompleteSignalError();
    return (s == 0 || b == 0 || box_error == 0 || signal_error == 0) ? 0 : 0;
}
"#,
    )?;

    let interpreter_c_file = out_dir.join("smoke-interpreter.c");
    fs::write(
        &interpreter_c_file,
        r#"#include <stddef.h>
#include "interpreter-dsp-c.h"

int main(void) {
    _Static_assert(sizeof(FAUSTFLOAT) == sizeof(float), "FAUSTFLOAT must default to float");
    _Static_assert(sizeof(UIGlue) == 14 * sizeof(void*), "UIGlue size");
    _Static_assert(_Alignof(UIGlue) == _Alignof(void*), "UIGlue alignment");
    _Static_assert(offsetof(UIGlue, ui_interface) == 0 * sizeof(void*), "ui_interface offset");
    _Static_assert(offsetof(UIGlue, open_tab_box) == 1 * sizeof(void*), "open_tab_box offset");
    _Static_assert(offsetof(UIGlue, open_horizontal_box) == 2 * sizeof(void*), "open_horizontal_box offset");
    _Static_assert(offsetof(UIGlue, open_vertical_box) == 3 * sizeof(void*), "open_vertical_box offset");
    _Static_assert(offsetof(UIGlue, close_box) == 4 * sizeof(void*), "close_box offset");
    _Static_assert(offsetof(UIGlue, add_button) == 5 * sizeof(void*), "add_button offset");
    _Static_assert(offsetof(UIGlue, add_check_button) == 6 * sizeof(void*), "add_check_button offset");
    _Static_assert(offsetof(UIGlue, add_vertical_slider) == 7 * sizeof(void*), "add_vertical_slider offset");
    _Static_assert(offsetof(UIGlue, add_horizontal_slider) == 8 * sizeof(void*), "add_horizontal_slider offset");
    _Static_assert(offsetof(UIGlue, add_num_entry) == 9 * sizeof(void*), "add_num_entry offset");
    _Static_assert(offsetof(UIGlue, add_horizontal_bargraph) == 10 * sizeof(void*), "add_horizontal_bargraph offset");
    _Static_assert(offsetof(UIGlue, add_vertical_bargraph) == 11 * sizeof(void*), "add_vertical_bargraph offset");
    _Static_assert(offsetof(UIGlue, add_soundfile) == 12 * sizeof(void*), "add_soundfile offset");
    _Static_assert(offsetof(UIGlue, declare) == 13 * sizeof(void*), "declare offset");
    _Static_assert(sizeof(MetaGlue) == 2 * sizeof(void*), "MetaGlue size");
    _Static_assert(_Alignof(MetaGlue) == _Alignof(void*), "MetaGlue alignment");
    _Static_assert(offsetof(MetaGlue, meta_interface) == 0, "meta_interface offset");
    _Static_assert(offsetof(MetaGlue, declare) == sizeof(void*), "meta declare offset");
    UIGlue ui = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0};
    MetaGlue meta = {0, 0};
    interpreter_dsp_factory* factory = getCInterpreterDSPFactoryFromSHAKey("missing");
    return (factory == 0 || ui.ui_interface == 0 || meta.meta_interface == 0) ? 0 : 0;
}
"#,
    )?;

    let cranelift_c_file = out_dir.join("smoke-cranelift.c");
    fs::write(
        &cranelift_c_file,
        r#"#include <stddef.h>
#include "cranelift-dsp-c.h"

int main(void) {
    _Static_assert(sizeof(FAUSTFLOAT) == sizeof(float), "FAUSTFLOAT must default to float");
    _Static_assert(sizeof(UIGlue) == 14 * sizeof(void*), "UIGlue size");
    _Static_assert(_Alignof(UIGlue) == _Alignof(void*), "UIGlue alignment");
    _Static_assert(offsetof(UIGlue, ui_interface) == 0 * sizeof(void*), "ui_interface offset");
    _Static_assert(offsetof(UIGlue, open_tab_box) == 1 * sizeof(void*), "open_tab_box offset");
    _Static_assert(offsetof(UIGlue, open_horizontal_box) == 2 * sizeof(void*), "open_horizontal_box offset");
    _Static_assert(offsetof(UIGlue, open_vertical_box) == 3 * sizeof(void*), "open_vertical_box offset");
    _Static_assert(offsetof(UIGlue, close_box) == 4 * sizeof(void*), "close_box offset");
    _Static_assert(offsetof(UIGlue, add_button) == 5 * sizeof(void*), "add_button offset");
    _Static_assert(offsetof(UIGlue, add_check_button) == 6 * sizeof(void*), "add_check_button offset");
    _Static_assert(offsetof(UIGlue, add_vertical_slider) == 7 * sizeof(void*), "add_vertical_slider offset");
    _Static_assert(offsetof(UIGlue, add_horizontal_slider) == 8 * sizeof(void*), "add_horizontal_slider offset");
    _Static_assert(offsetof(UIGlue, add_num_entry) == 9 * sizeof(void*), "add_num_entry offset");
    _Static_assert(offsetof(UIGlue, add_horizontal_bargraph) == 10 * sizeof(void*), "add_horizontal_bargraph offset");
    _Static_assert(offsetof(UIGlue, add_vertical_bargraph) == 11 * sizeof(void*), "add_vertical_bargraph offset");
    _Static_assert(offsetof(UIGlue, add_soundfile) == 12 * sizeof(void*), "add_soundfile offset");
    _Static_assert(offsetof(UIGlue, declare) == 13 * sizeof(void*), "declare offset");
    _Static_assert(sizeof(MetaGlue) == 2 * sizeof(void*), "MetaGlue size");
    _Static_assert(_Alignof(MetaGlue) == _Alignof(void*), "MetaGlue alignment");
    _Static_assert(offsetof(MetaGlue, meta_interface) == 0, "meta_interface offset");
    _Static_assert(offsetof(MetaGlue, declare) == sizeof(void*), "meta declare offset");
    UIGlue ui = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0};
    MetaGlue meta = {0, 0};
    cranelift_dsp_factory* factory = getCCraneliftDSPFactoryFromSHAKey("missing");
    return (factory == 0 || ui.ui_interface == 0 || meta.meta_interface == 0) ? 0 : 0;
}
"#,
    )?;

    let interpreter_cpp_file = out_dir.join("smoke-interpreter.cpp");
    fs::write(
        &interpreter_cpp_file,
        r#"#include <cstddef>
#include "interpreter-dsp-c.h"

static_assert(sizeof(FAUSTFLOAT) == sizeof(float));
static_assert(sizeof(UIGlue) == 14 * sizeof(void*));
static_assert(alignof(UIGlue) == alignof(void*));
static_assert(offsetof(UIGlue, declare) == 13 * sizeof(void*));
static_assert(sizeof(MetaGlue) == 2 * sizeof(void*));
static_assert(alignof(MetaGlue) == alignof(void*));

int main() {
    UIGlue ui{nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr,
              nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr};
    MetaGlue meta{nullptr, nullptr};
    return (ui.ui_interface == nullptr || meta.meta_interface == nullptr) ? 0 : 0;
}
"#,
    )?;

    let cranelift_cpp_file = out_dir.join("smoke-cranelift.cpp");
    fs::write(
        &cranelift_cpp_file,
        r#"#include <cstddef>
#include "cranelift-dsp-c.h"

static_assert(sizeof(FAUSTFLOAT) == sizeof(float));
static_assert(sizeof(UIGlue) == 14 * sizeof(void*));
static_assert(alignof(UIGlue) == alignof(void*));
static_assert(offsetof(UIGlue, declare) == 13 * sizeof(void*));
static_assert(sizeof(MetaGlue) == 2 * sizeof(void*));
static_assert(alignof(MetaGlue) == alignof(void*));

int main() {
    UIGlue ui{nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr,
              nullptr, nullptr, nullptr, nullptr, nullptr, nullptr, nullptr};
    MetaGlue meta{nullptr, nullptr};
    return (ui.ui_interface == nullptr || meta.meta_interface == nullptr) ? 0 : 0;
}
"#,
    )?;

    let cpp_file = out_dir.join("smoke.cpp");
    fs::write(
        &cpp_file,
        r#"#include "libfaust-box.h"
#include "libfaust-signal.h"

int main() {
    Signal x = sigInput(0);
    Signal y = sigMul(x, sigReal(0.5));
    int op = 0;
    Signal a = nullptr;
    Signal b = nullptr;
    return isSigBinOp(y, op, a, b) ? 0 : 0;
}
"#,
    )?;

    let libfaust_c_file = out_dir.join("smoke-libfaust.c");
    fs::write(
        &libfaust_c_file,
        r#"#include <stddef.h>
#include "libfaust-c.h"

int main(void) {
    char sha_key[64] = {0};
    char error_msg[4096] = {0};
    const char* expanded = expandCDSPFromString("probe", "process = 0;", 0, NULL, sha_key, error_msg);
    /* Declared by libfaust-c.h itself, as in the reference header. */
    freeCMemory((void*)expanded);
    return expanded == NULL ? 1 : 0;
}
"#,
    )?;

    let libfaust_cpp_file = out_dir.join("smoke-libfaust.cpp");
    fs::write(
        &libfaust_cpp_file,
        r#"#include <string>
#include "libfaust.h"

int main() {
    std::string sha_key;
    std::string error_msg;
    std::string expanded = expandDSPFromString("probe", "process = 0;", 0, nullptr, sha_key, error_msg);
    return expanded.empty() ? 1 : 0;
}
"#,
    )?;

    syntax_check_c_like(&c_file, "c")?;
    syntax_check_c_like(&interpreter_c_file, "c")?;
    syntax_check_c_like(&cranelift_c_file, "c")?;
    syntax_check_c_like(&libfaust_c_file, "c")?;
    syntax_check_c_like(&cpp_file, "c++")?;
    syntax_check_c_like(&interpreter_cpp_file, "c++")?;
    syntax_check_c_like(&cranelift_cpp_file, "c++")?;
    syntax_check_c_like(&libfaust_cpp_file, "c++")?;
    Ok(())
}

/// Builds, links and runs a C++ client of `libfaust.h` against the real library.
///
/// The other header checks are syntax-only, which proves the declarations
/// parse but nothing about the contract behind them. `libfaust.h` is entirely
/// inline wrappers over the C ABI — including the `freeCMemory` hand-off for
/// every returned string — so a client that only compiles would leave the part
/// most likely to be wrong untested. This one calls `expandDSPFromString` and
/// checks the answer.
fn run_libfaust_cpp_client(
    workspace: &Path,
    dynamic_library: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = workspace.join("target/libfaust-export-check");
    fs::create_dir_all(&out_dir)?;
    let source = out_dir.join("call-libfaust.cpp");
    fs::write(
        &source,
        r#"#include <iostream>
#include <string>
#include "libfaust.h"

int main() {
    std::string sha_key;
    std::string error_msg;
    std::string expanded =
        expandDSPFromString("probe", "process = 0;", 0, nullptr, sha_key, error_msg);
    if (expanded.empty()) {
        std::cerr << "expansion failed: " << error_msg << std::endl;
        return 1;
    }
    if (expanded.find("process = 0;") == std::string::npos) {
        std::cerr << "unexpected expansion: " << expanded << std::endl;
        return 1;
    }
    if (sha_key.size() != 40) {
        std::cerr << "unexpected sha key: " << sha_key << std::endl;
        return 1;
    }
    if (!error_msg.empty()) {
        std::cerr << "a success left a message: " << error_msg << std::endl;
        return 1;
    }
    // A program that does not compile: `error_msg` is a std::string, so it
    // holds the compiler's complete diagnostic (getCCompleteDSPError), not
    // the one-line summary the C API's 4096-byte buffer receives.
    expanded = expandDSPFromString("probe", "// a comment line\nprocess = _ : *(0.5 ;\n", 0,
                                   nullptr, sha_key, error_msg);
    if (!expanded.empty() || error_msg.rfind("parse failed for", 0) != 0 ||
        error_msg.find(":2:21: error [FRS-PARSE-0001]") == std::string::npos ||
        error_msg.find("  2 | process = _ : *(0.5 ;") == std::string::npos ||
        error_msg.find("insert `)`") == std::string::npos || error_msg.back() == '\n') {
        std::cerr << "incomplete compile error:\n" << error_msg.substr(0, 600) << std::endl;
        return 1;
    }
    // The same failure as a document (getCDSPErrorDiagnostics): its code, and
    // the edit of its machine-applicable fix, which applied makes it compile.
    const std::string report = getDSPErrorDiagnostics();
    if (report.find("\"schema_version\": 2") == std::string::npos ||
        report.find("\"backend\": \"libfaust\"") == std::string::npos ||
        report.find("\"code\": \"FRS-PARSE-0001\"") == std::string::npos ||
        report.find("\"start\": 38") == std::string::npos ||
        report.find("\"replacement\": \")\"") == std::string::npos) {
        std::cerr << "unexpected diagnostics report:\n" << report.substr(0, 800) << std::endl;
        return 1;
    }
    std::string fixed = "// a comment line\nprocess = _ : *(0.5 ;\n";
    fixed.insert(38, ")");
    if (expandDSPFromString("probe", fixed, 0, nullptr, sha_key, error_msg).empty()) {
        std::cerr << "the fix of the report did not repair the program: " << error_msg << std::endl;
        return 1;
    }
    // A message past the 4096 bytes of the C buffer comes back whole. The
    // undefined name is itself longer than the buffer, so the message holds it
    // only if nothing cut it. (A long scope list no longer does: since
    // 2026-10-31 the text sums up lists past twelve names.)
    std::string long_name;
    for (int i = 0; i < 250; ++i) {
        long_name += "a_rather_long_name_";
    }
    long_name += "end_of_the_name";
    expandDSPFromString("probe", "process = _ : " + long_name + ";\n", 0, nullptr, sha_key,
                        error_msg);
    if (error_msg.size() <= 4096 ||
        error_msg.find("undefined symbol `" + long_name + "`") == std::string::npos) {
        std::cerr << "a long compile error was cut: " << error_msg.size() << " bytes" << std::endl;
        return 1;
    }
    if (generateSHA1("abc") != "A9993E364706816ABA3E25717850C26C9CD0D89D") {
        std::cerr << "unexpected sha1: " << generateSHA1("abc") << std::endl;
        return 1;
    }
    std::cout << "ok" << std::endl;
    return 0;
}
"#,
    )?;

    if cfg!(target_os = "windows") {
        // The MSVC link step needs an import library the build does not
        // publish; the syntax check still covers the header there.
        println!("libfaust C++ client: skipped on Windows (no import library published)");
        return Ok(());
    }

    let binary = out_dir.join("call-libfaust");
    let compiler = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
    let library_dir = dynamic_library
        .parent()
        .ok_or("the dynamic library has no parent directory")?;
    let output = Command::new(&compiler)
        .arg("-std=c++17")
        .arg("-I")
        .arg(workspace.join("crates/libfaust-ffi/include"))
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .arg("-L")
        .arg(library_dir)
        .arg("-lfaust-rs")
        .arg("-Wl,-rpath")
        .arg(library_dir)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "linking the libfaust C++ client failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let run = Command::new(&binary).output()?;
    if !run.status.success() {
        return Err(format!(
            "the libfaust C++ client failed at run time:\n{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        )
        .into());
    }
    println!(
        "libfaust C++ client: expandDSPFromString, its complete compile errors, their diagnostics report and generateSHA1 verified"
    );
    Ok(())
}

/// Builds, links and runs a C client of the `freeCMemory` contract against the
/// real library.
///
/// The C headers say that every pointer array they return (`Signal*` from the
/// Box and Signal APIs, `char**` from `getAll*DSPFactories`) is released with
/// `freeCMemory`, the same entry point as for strings, and that a host may do
/// so after `destroyLibContext`. Several adapters define a `freeCMemory` and
/// one is exported, so only a client of the distributed library shows which
/// one a host gets, and that the whole sequence runs. It is not the regression
/// test: under the library's allocator (mimalloc) an array released as a C
/// string goes unnoticed from C. `crates/cranelift-ffi/tests/free_c_memory.rs`
/// is, and fails on that mistake.
fn run_free_c_memory_c_client(
    workspace: &Path,
    dynamic_library: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = workspace.join("target/libfaust-export-check");
    fs::create_dir_all(&out_dir)?;
    let source = out_dir.join("free-c-memory.c");
    fs::write(
        &source,
        r#"#include <stdio.h>
#include <string.h>
#include "libfaust-box-c.h"
#include "libfaust-signal-c.h"
#include "interpreter-dsp-c.h"

static int count(void** array) {
    int n = 0;
    while (array[n]) ++n;
    return n;
}

int main(void) {
    char error[4096] = {0};

    createLibContext();
    Box wires = CboxPar(CboxWire(), CboxWire());
    Signal* signals = CboxesToSignals(wires, error);
    if (!signals || count((void**)signals) != 2) {
        fprintf(stderr, "CboxesToSignals: %s\n", error);
        return 1;
    }
    Signal* normal = CsimplifyToNormalForm2(signals);
    if (!normal || count((void**)normal) != 2) {
        fprintf(stderr, "CsimplifyToNormalForm2 failed\n");
        return 1;
    }
    char* printed = CprintBox(wires, false, 256);
    if (!printed || strlen(printed) == 0) {
        fprintf(stderr, "CprintBox failed\n");
        return 1;
    }
    freeCMemory(printed);
    freeCMemory(normal);
    destroyLibContext();
    /* Still the host's to free after the context is gone. */
    freeCMemory(signals);

    interpreter_dsp_factory* factory = createCInterpreterDSPFactoryFromString(
        "free-c-memory", "process = _;", 0, NULL, error);
    if (!factory) {
        fprintf(stderr, "createCInterpreterDSPFactoryFromString: %s\n", error);
        return 1;
    }
    char** keys = getAllCInterpreterDSPFactories();
    if (!keys || count((void**)keys) < 1 || strlen(keys[0]) != 40) {
        fprintf(stderr, "getAllCInterpreterDSPFactories failed\n");
        return 1;
    }
    for (int i = 0; keys[i]; ++i) freeCMemory(keys[i]);
    freeCMemory(keys);
    deleteCInterpreterDSPFactory(factory);

    printf("ok\n");
    return 0;
}
"#,
    )?;

    if cfg!(target_os = "windows") {
        println!("freeCMemory C client: skipped on Windows (no import library published)");
        return Ok(());
    }

    let binary = out_dir.join("free-c-memory");
    let compiler = std::env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let library_dir = dynamic_library
        .parent()
        .ok_or("the dynamic library has no parent directory")?;
    let mut compile = Command::new(&compiler);
    compile.arg("-std=c11");
    for include_dir in ["box-ffi", "signal-ffi", "interp-ffi"] {
        compile
            .arg("-I")
            .arg(workspace.join("crates").join(include_dir).join("include"));
    }
    let output = compile
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .arg("-L")
        .arg(library_dir)
        .arg("-lfaust-rs")
        .arg("-Wl,-rpath")
        .arg(library_dir)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "linking the freeCMemory C client failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let run = Command::new(&binary).output()?;
    if !run.status.success() {
        return Err(format!(
            "the freeCMemory C client failed at run time:\n{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        )
        .into());
    }
    println!(
        "freeCMemory C client: Signal* arrays (also after destroyLibContext), a printed box, and a getAllCInterpreterDSPFactories char** released"
    );
    Ok(())
}

/// Builds, links and runs a C++ client of `libfaust-box.h` written with the
/// reference spelling of the applied constructors.
///
/// The reference header overloads each primitive: `boxAdd()` is the
/// primitive, `boxAdd(x, y)` the primitive applied to two boxes. This header
/// long offered only the C spelling `boxAddAux(x, y)` for the second form, so
/// a reference client did not compile (DIFF-API-009). The client checks that
/// every applied overload exists and builds `(x, y) : prim` (or `x : prim`),
/// the tree the reference builds.
fn run_box_overloads_cpp_client(
    workspace: &Path,
    dynamic_library: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = workspace.join("target/libfaust-export-check");
    fs::create_dir_all(&out_dir)?;
    let source = out_dir.join("box-overloads.cpp");
    fs::write(
        &source,
        r#"#include <cstdio>
#include "libfaust-box.h"

#define SAME(applied, expected)                                    \
    if ((applied) != (expected)) {                                 \
        std::fprintf(stderr, "%s is not %s\n", #applied, #expected); \
        return 1;                                                  \
    }

int main() {
    createLibContext();
    Box x = boxWire();
    Box y = boxReal(0.5);
    Box z = boxInt(3);
CHECKS
    SAME(boxDelay(x, z), boxSeq(boxPar(x, z), boxDelay()));
    SAME(boxIntCast(y), boxSeq(y, boxIntCast()));
    SAME(boxFloatCast(z), boxSeq(z, boxFloatCast()));
    SAME(boxBinOp(kAdd, x, y), boxAdd(x, y));
    SAME(boxSelect2(z, x, y), boxSelect2Aux(z, x, y));
    SAME(boxSelect3(z, x, y, x), boxSelect3Aux(z, x, y, x));
    SAME(boxReadOnlyTable(z, y, x), boxReadOnlyTableAux(z, y, x));
    SAME(boxWriteReadTable(z, y, x, x, x), boxWriteReadTableAux(z, y, x, x, x));
    SAME(boxVBargraph("v", y, z, x), boxVBargraphAux("v", y, z, x));
    SAME(boxHBargraph("h", y, z, x), boxHBargraphAux("h", y, z, x));
    SAME(boxAttach(x, y), boxAttachAux(x, y));
    SAME(boxPar3(x, y, z), boxPar(x, boxPar(y, z)));
    destroyLibContext();
    std::printf("ok\n");
    return 0;
}
"#
        .replace("CHECKS", BOX_OVERLOAD_CHECKS),
    )?;

    if cfg!(target_os = "windows") {
        println!(
            "libfaust-box.h overload client: skipped on Windows (no import library published)"
        );
        return Ok(());
    }

    let binary = out_dir.join("box-overloads");
    let compiler = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
    let library_dir = dynamic_library
        .parent()
        .ok_or("the dynamic library has no parent directory")?;
    let output = Command::new(&compiler)
        .arg("-std=c++17")
        .arg("-I")
        .arg(workspace.join("crates/box-ffi/include"))
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .arg("-L")
        .arg(library_dir)
        .arg("-lfaust-rs")
        .arg("-Wl,-rpath")
        .arg(library_dir)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "linking the libfaust-box.h overload client failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let run = Command::new(&binary).output()?;
    if !run.status.success() {
        return Err(format!(
            "the libfaust-box.h overload client failed at run time:\n{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        )
        .into());
    }
    println!(
        "libfaust-box.h overload client: the reference-spelled applied constructors build the reference trees"
    );
    Ok(())
}

/// The math primitives' checks of [`run_box_overloads_cpp_client`]: the
/// applied overload against `(x, y) : prim` or `x : prim`.
const BOX_OVERLOAD_CHECKS: &str = "    SAME(boxAdd(x, y), boxSeq(boxPar(x, y), boxAdd()));\n    SAME(boxSub(x, y), boxSeq(boxPar(x, y), boxSub()));\n    SAME(boxMul(x, y), boxSeq(boxPar(x, y), boxMul()));\n    SAME(boxDiv(x, y), boxSeq(boxPar(x, y), boxDiv()));\n    SAME(boxRem(x, y), boxSeq(boxPar(x, y), boxRem()));\n    SAME(boxLeftShift(x, y), boxSeq(boxPar(x, y), boxLeftShift()));\n    SAME(boxLRightShift(x, y), boxSeq(boxPar(x, y), boxLRightShift()));\n    SAME(boxARightShift(x, y), boxSeq(boxPar(x, y), boxARightShift()));\n    SAME(boxGT(x, y), boxSeq(boxPar(x, y), boxGT()));\n    SAME(boxLT(x, y), boxSeq(boxPar(x, y), boxLT()));\n    SAME(boxGE(x, y), boxSeq(boxPar(x, y), boxGE()));\n    SAME(boxLE(x, y), boxSeq(boxPar(x, y), boxLE()));\n    SAME(boxEQ(x, y), boxSeq(boxPar(x, y), boxEQ()));\n    SAME(boxNE(x, y), boxSeq(boxPar(x, y), boxNE()));\n    SAME(boxAND(x, y), boxSeq(boxPar(x, y), boxAND()));\n    SAME(boxOR(x, y), boxSeq(boxPar(x, y), boxOR()));\n    SAME(boxXOR(x, y), boxSeq(boxPar(x, y), boxXOR()));\n    SAME(boxRemainder(x, y), boxSeq(boxPar(x, y), boxRemainder()));\n    SAME(boxPow(x, y), boxSeq(boxPar(x, y), boxPow()));\n    SAME(boxMin(x, y), boxSeq(boxPar(x, y), boxMin()));\n    SAME(boxMax(x, y), boxSeq(boxPar(x, y), boxMax()));\n    SAME(boxFmod(x, y), boxSeq(boxPar(x, y), boxFmod()));\n    SAME(boxAtan2(x, y), boxSeq(boxPar(x, y), boxAtan2()));\n    SAME(boxAbs(x), boxSeq(x, boxAbs()));\n    SAME(boxAcos(x), boxSeq(x, boxAcos()));\n    SAME(boxTan(x), boxSeq(x, boxTan()));\n    SAME(boxSqrt(x), boxSeq(x, boxSqrt()));\n    SAME(boxSin(x), boxSeq(x, boxSin()));\n    SAME(boxRint(x), boxSeq(x, boxRint()));\n    SAME(boxRound(x), boxSeq(x, boxRound()));\n    SAME(boxLog(x), boxSeq(x, boxLog()));\n    SAME(boxLog10(x), boxSeq(x, boxLog10()));\n    SAME(boxFloor(x), boxSeq(x, boxFloor()));\n    SAME(boxExp(x), boxSeq(x, boxExp()));\n    SAME(boxExp10(x), boxSeq(x, boxExp10()));\n    SAME(boxCos(x), boxSeq(x, boxCos()));\n    SAME(boxCeil(x), boxSeq(x, boxCeil()));\n    SAME(boxAtan(x), boxSeq(x, boxAtan()));\n    SAME(boxAsin(x), boxSeq(x, boxAsin()));";

/// Builds and runs `crates/box-ffi/tests/header-smoke/box_signal_cpp_client.cpp`,
/// a C++ host of `libfaust-box.h` and `libfaust-signal.h` with the signatures of
/// the reference headers, once for each order of inclusion.
///
/// Its interpreter factories from boxes and signals need the Faust architecture
/// headers; without them that part is left out, and said so.
fn run_box_signal_cpp_client(
    workspace: &Path,
    dynamic_library: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    if cfg!(target_os = "windows") {
        println!("Box/Signal C++ client: skipped on Windows (no import library published)");
        return Ok(());
    }
    let out_dir = workspace.join("target/libfaust-export-check");
    let imports = out_dir.join("box-signal-imports");
    fs::create_dir_all(&imports)?;
    fs::write(
        imports.join("gain.lib"),
        "gain = hslider(\"gain\", 0.25, 0, 1, 0.01);\n",
    )?;
    let architecture = faust_architecture_dir(workspace);
    let compiler = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
    let library_dir = dynamic_library
        .parent()
        .ok_or("the dynamic library has no parent directory")?;

    for first in ["boxes", "signals"] {
        let binary = out_dir.join(format!("box-signal-{first}-first"));
        let mut compile = Command::new(&compiler);
        compile.arg("-std=c++11");
        if first == "signals" {
            compile.arg("-DSIGNALS_FIRST");
        }
        for crate_name in ["box-ffi", "signal-ffi", "interp-ffi"] {
            compile
                .arg("-I")
                .arg(workspace.join("crates").join(crate_name).join("include"));
        }
        if let Some(architecture) = &architecture {
            compile
                .arg("-DWITH_INTERPRETER")
                .arg("-I")
                .arg(architecture);
        }
        let output = compile
            .arg(workspace.join("crates/box-ffi/tests/header-smoke/box_signal_cpp_client.cpp"))
            .arg("-o")
            .arg(&binary)
            .arg("-L")
            .arg(library_dir)
            .arg("-lfaust-rs")
            .arg("-Wl,-rpath")
            .arg(library_dir)
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "building the Box/Signal C++ client ({first} first) failed:\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        let run = Command::new(&binary).arg(&imports).output()?;
        if !run.status.success() {
            return Err(format!(
                "the Box/Signal C++ client ({first} first) failed at run time:\n{}{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            )
            .into());
        }
    }
    println!(
        "Box/Signal C++ client: reference signatures, both orders of inclusion, sources from boxes and signals{}",
        if architecture.is_some() {
            ", interpreter factories"
        } else {
            " (interpreter factories left out: no Faust architecture headers, set FAUST_ARCH_DIR)"
        }
    );
    Ok(())
}

/// Where the Faust architecture headers (`faust/gui/CGlue.h`, `faust/dsp/dsp.h`)
/// are, if anywhere: the C++ wrappers `cranelift-dsp.h` and `interpreter-dsp.h`
/// include them, and this repository does not ship them.
fn faust_architecture_dir(workspace: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(dir) = std::env::var("FAUST_ARCH_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    candidates.push(workspace.join("../faust/architecture"));
    candidates.push(PathBuf::from("/usr/local/include"));
    candidates.push(PathBuf::from("/opt/homebrew/include"));
    candidates.push(PathBuf::from("/usr/include"));
    candidates.into_iter().find(|dir| {
        dir.join("faust/gui/CGlue.h").is_file() && dir.join("faust/dsp/dsp.h").is_file()
    })
}

/// Builds an LLVM-enabled libfaust-rs in its own target directory (so the
/// export baseline above stays that of the default distribution), then
/// builds and runs `crates/llvm-ffi/tests/header-smoke/llvm_cpp_client.cpp`,
/// a C++ libfaust-LLVM host of `llvm-dsp.h`, against it.
///
/// Skipped, and said so, without `LLVM_SYS_211_PREFIX` (the `llvm` feature
/// needs LLVM 21), without the Faust architecture headers, or on Windows.
fn run_llvm_cpp_client(workspace: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let Some(llvm_prefix) = std::env::var_os("LLVM_SYS_211_PREFIX") else {
        println!("LLVM C++ client: skipped, LLVM_SYS_211_PREFIX is not set");
        return Ok(());
    };
    if cfg!(target_os = "windows") {
        println!("LLVM C++ client: skipped on Windows");
        return Ok(());
    }
    let Some(architecture) = faust_architecture_dir(workspace) else {
        println!("LLVM C++ client: skipped, no Faust architecture headers (set FAUST_ARCH_DIR)");
        return Ok(());
    };
    let target_dir = workspace.join("target/libfaust-export-check-llvm");
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args([
            "build",
            "-p",
            "faust-ffi",
            "--features",
            "llvm",
            "--target-dir",
        ])
        .arg(&target_dir)
        .status()?;
    if !status.success() {
        return Err("cargo build -p faust-ffi --features llvm failed".into());
    }
    let library_dir = target_dir.join("debug");
    let llvm_lib = PathBuf::from(llvm_prefix).join("lib");
    let binary = target_dir.join("llvm-cpp-client");
    let compiler = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
    let output = Command::new(&compiler)
        .arg("-std=c++17")
        .arg("-I")
        .arg(workspace.join("crates/llvm-ffi/include"))
        .arg("-I")
        .arg(workspace.join("crates/signal-ffi/include"))
        .arg("-I")
        .arg(&architecture)
        .arg(workspace.join("crates/llvm-ffi/tests/header-smoke/llvm_cpp_client.cpp"))
        .arg("-o")
        .arg(&binary)
        .arg("-L")
        .arg(&library_dir)
        .arg("-lfaust_rs")
        .arg("-Wl,-rpath")
        .arg(&library_dir)
        // A shared LLVM link: the host also needs LLVM on its loader path.
        .arg("-Wl,-rpath")
        .arg(&llvm_lib)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "building the LLVM C++ client failed:\n{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let run = Command::new(&binary).output()?;
    if !run.status.success() {
        return Err(format!(
            "the LLVM C++ client failed at run time:\n{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        )
        .into());
    }
    println!(
        "LLVM C++ client: llvm-dsp.h host verified against an LLVM-enabled libfaust-rs (Faust headers: {})",
        architecture.display()
    );
    Ok(())
}

/// Builds and runs a C++ host of each wrapper header against the dynamic
/// library: a program that does not compile must reach `std::string&
/// error_msg` with the compiler's complete diagnostic, not with the 4096-byte
/// summary of the C API (`complete_error_cpp_client.cpp` says what is checked).
///
/// Skipped, and said so, where the Faust architecture headers are not found.
fn run_wrapper_cpp_clients(
    workspace: &Path,
    dynamic_library: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    if cfg!(target_os = "windows") {
        println!("C++ wrapper clients: skipped on Windows (no import library published)");
        return Ok(());
    }
    let Some(architecture) = faust_architecture_dir(workspace) else {
        println!(
            "C++ wrapper clients: skipped, no Faust architecture headers (set FAUST_ARCH_DIR)"
        );
        return Ok(());
    };

    let out_dir = workspace.join("target/libfaust-export-check");
    fs::create_dir_all(&out_dir)?;
    let source =
        workspace.join("crates/cranelift-ffi/tests/header-smoke/complete_error_cpp_client.cpp");
    let compiler = std::env::var("CXX").unwrap_or_else(|_| "c++".to_owned());
    let library_dir = dynamic_library
        .parent()
        .ok_or("the dynamic library has no parent directory")?;

    for wrapper in ["CRANELIFT", "INTERPRETER"] {
        let binary = out_dir.join(format!("complete-error-{}", wrapper.to_lowercase()));
        let output = Command::new(&compiler)
            .arg("-std=c++17")
            .arg(format!("-DWRAPPER_{wrapper}"))
            .arg("-I")
            .arg(workspace.join("crates/cranelift-ffi/include"))
            .arg("-I")
            .arg(workspace.join("crates/interp-ffi/include"))
            .arg("-I")
            .arg(&architecture)
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .arg("-L")
            .arg(library_dir)
            .arg("-lfaust-rs")
            .arg("-Wl,-rpath")
            .arg(library_dir)
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "building the {wrapper} C++ wrapper client failed:\n{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        let run = Command::new(&binary).output()?;
        if !run.status.success() {
            return Err(format!(
                "the {wrapper} C++ wrapper client failed at run time:\n{}{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            )
            .into());
        }
    }
    println!(
        "C++ wrapper clients: complete compile errors and their diagnostics reports verified through cranelift-dsp.h and interpreter-dsp.h (Faust headers: {})",
        architecture.display()
    );
    Ok(())
}

fn syntax_check_c_like(path: &Path, language: &str) -> Result<(), Box<dyn std::error::Error>> {
    let workspace = workspace_root();
    let include_dirs = [
        workspace.join("crates/box-ffi/include"),
        workspace.join("crates/signal-ffi/include"),
        workspace.join("crates/interp-ffi/include"),
        workspace.join("crates/cranelift-ffi/include"),
        workspace.join("crates/libfaust-ffi/include"),
    ];

    let compiler_var = if language == "c" { "CC" } else { "CXX" };
    let default_compiler = if cfg!(target_os = "windows") {
        "cl"
    } else if language == "c" {
        "cc"
    } else {
        "c++"
    };
    let compiler = std::env::var(compiler_var).unwrap_or_else(|_| default_compiler.to_string());

    let mut command = Command::new(&compiler);
    if cfg!(target_os = "windows") && compiler.ends_with("cl") {
        command.arg("/nologo").arg("/Zs");
        command.arg(if language == "c" {
            "/std:c11"
        } else {
            "/std:c++17"
        });
        for include_dir in include_dirs {
            command.arg(format!("/I{}", include_dir.display()));
        }
        command.arg(path);
    } else {
        command.arg(if language == "c" {
            "-std=c11"
        } else {
            "-std=c++17"
        });
        command.arg("-fsyntax-only");
        for include_dir in include_dirs {
            command.arg("-I").arg(include_dir);
        }
        command.arg(path);
    }

    let output = command.output()?;
    if !output.status.success() {
        return Err(format!(
            "{} syntax check failed for {}:\n{}{}",
            compiler,
            path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_local_header_function_symbols_without_libfaust_macro() {
        let header = r#"
            #ifdef __cplusplus
            extern "C" {
            #endif
            /* Function-like text in comments must not be parsed:
             * fakeFunction(the, words);
             */
            typedef CTree* Signal;
            typedef void (*callbackFn)(void* context);
            enum SType { kSInt, kSReal };
            void createLibContext(void);
            Signal CsigFFun(enum SType rtype, const char** names,
                            enum SType* atypes, const char* incfile);
            #ifdef __cplusplus
            }
            #endif
        "#;

        assert_eq!(
            parse_c_header_function_symbols(header),
            vec!["CsigFFun".to_string(), "createLibContext".to_string()]
        );
    }

    #[test]
    fn strips_line_and_block_comments_without_joining_declarations() {
        let header = r#"
            /* fakeBlock(one); */
            void realOne(void); // fakeLine(two);
            /*
             * fakeMultiline(
             *     three);
             */
            void realTwo(void);
        "#;

        assert_eq!(
            parse_c_header_function_symbols(header),
            vec!["realOne".to_string(), "realTwo".to_string()]
        );
    }

    #[test]
    fn parses_nm_and_dumpbin_symbol_lines() {
        let output = r#"
            0000000000012340 T _CsigInt
            0000000000012350 T _createLibContext
            0000000000012358 T _getCInterpreterDSPFactoryFromSHAKey
            000000000001235c T _setCCraneliftMemoryManager
              12    B 0000000180001230 CboxInt
            0000000000012360 T _rust_internal_helper
            ordinal hint RVA      name
        "#;

        let symbols = parse_exported_symbol_lines(output);

        assert!(symbols.contains("CsigInt"));
        assert!(symbols.contains("CboxInt"));
        assert!(symbols.contains("createLibContext"));
        assert!(symbols.contains("getCInterpreterDSPFactoryFromSHAKey"));
        assert!(symbols.contains("setCCraneliftMemoryManager"));
        assert!(!symbols.contains("rust_internal_helper"));
        assert!(!symbols.contains("name"));
    }
}
