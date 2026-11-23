//! Cache identity of a Cranelift factory: the key under which the process-wide
//! factory cache (`crate::cache`) shares one compilation between callers.
//!
//! The key must name everything a factory depends on, or two different
//! compilations coalesce (see `porting/MEMOIZATION.md` §4).

use std::os::raw::c_int;

use codegen::json::JsonMetaEntry;
use compiler::SchedulingStrategy;

/// Canonical `-ss <n>` token for one decoded [`SchedulingStrategy`], used only
/// for factory cache identity (see [`canonicalize_cache_identity_argv`]).
fn canonical_scheduling_strategy_token(strategy: SchedulingStrategy) -> &'static str {
    match strategy {
        SchedulingStrategy::DepthFirst => "0",
        SchedulingStrategy::BreadthFirst => "1",
        SchedulingStrategy::Special => "2",
        SchedulingStrategy::ReverseBreadthFirst => "3",
    }
}

/// Rewrites the `-ss <n>` value token in `argv` to its canonical decoded form
/// for factory cache identity (`compile_options`/`sha_key`) purposes only.
///
/// `SchedulingStrategy::decode` maps every `n >= 3` to the same
/// `ReverseBreadthFirst` strategy, so `-ss 3` and `-ss 42` must contribute the
/// same cache identity even though their raw argv tokens differ — otherwise
/// two factories that will compile and behave identically would land in
/// different cache slots. Every other token, and a malformed/missing `-ss`
/// value (left for [`ffi_common::parse_ffi_compile_args`] to reject during actual
/// compilation), passes through unchanged, so cache identity for every other
/// option is byte-identical to the pre-`-ss` behavior.
pub(super) fn canonicalize_cache_identity_argv(argv: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len());
    let mut i = 0;
    while i < argv.len() {
        if matches!(
            argv[i].as_str(),
            "-mem" | "-mem0" | "--memory-manager" | "--memory-manager0"
        ) {
            if !out.iter().any(|arg| arg == "-mem0") {
                out.push("-mem0".to_owned());
            }
            i += 1;
            continue;
        }
        out.push(argv[i].clone());
        if argv[i] == "-ss"
            && let Some(value) = argv.get(i + 1)
        {
            if let Ok(n) = value.parse::<u32>() {
                out.push(
                    canonical_scheduling_strategy_token(SchedulingStrategy::decode(n)).to_owned(),
                );
            } else {
                out.push(value.clone());
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

/// The Cranelift factory cache key: everything a compilation depends on.
pub(super) fn format_factory_sha_key(
    opt_level: c_int,
    identity_argv: &[String],
    foreign_function_fingerprint: &str,
    semantic_fingerprint: &str,
) -> String {
    format!(
        "cranelift:{}:{}:{}:{}",
        opt_level,
        identity_argv.join("\x1f"),
        foreign_function_fingerprint,
        semantic_fingerprint
    )
}

/// `semantic_fingerprint` extended with the program's global `declare`s, which
/// the FIR does not carry (its `metadata` body is empty on the fast lane).
///
/// Two programs that differ only by a `declare` lower to the same FIR, yet
/// their factories differ: `metadata()` and the JSON `meta` replay the
/// `declare`s. The C++ factory cache keys on the expanded source, which
/// contains them; folding them in here keeps the cache from handing out a
/// factory whose `metadata()` belongs to another program. Nothing is appended
/// when there are none, so the key of a program without `declare`s is
/// unchanged.
pub(super) fn with_top_level_meta_identity(
    mut semantic_fingerprint: String,
    top_level_meta: &[JsonMetaEntry],
) -> String {
    if !top_level_meta.is_empty() {
        semantic_fingerprint.push_str("\x1emeta");
        for entry in top_level_meta {
            semantic_fingerprint.push('\x1f');
            semantic_fingerprint.push_str(&entry.key);
            semantic_fingerprint.push('\x1d');
            semantic_fingerprint.push_str(&entry.value);
        }
    }
    semantic_fingerprint
}
