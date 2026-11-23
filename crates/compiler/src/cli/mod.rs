//! Command-line interface support for the `faust-rs` binary.
//!
//! The CLI is split by concern:
//! argument parsing and compatibility normalization live in [`args`],
//! diagnostic rendering lives in [`diagnostics`] for the machine channel and
//! [`human`] for the terminal one, global timing support lives
//! in [`timer`], and process-level orchestration lives in [`runner`], which
//! delegates to [`validate`] for the command-line checks and to
//! [`fixture_mode`] / [`source_mode`] for the two per-backend emission
//! ladders.  The
//! crate root keeps `main.rs` intentionally small so the large-stack launcher
//! contract is isolated from the command implementation.

pub mod args;
pub mod diagnostics;
pub mod fixture_mode;
pub mod hooks;
pub mod runner;
pub mod source_mode;
pub mod timer;
pub mod validate;

/// The terminal renderer lives in the library, so that the FFI layers render
/// the same text as this binary.
pub use compiler::diagnostics_human as human;

/// Runs the `faust-rs` command line: what a `faust-rs` binary's `main` calls,
/// after choosing its allocator and registering any backend of its own
/// ([`hooks`]).
pub fn launch() {
    // The evaluator's structural-lowering pass (`a2sb`) can recurse deeply for
    // large programs (e.g. finite-difference meshes whose route() expands to
    // tens of thousands of connections). 512 MiB is the CLI stack contract for
    // the evaluator's guarded recursion budgets: the release budget of 32 768
    // logical frames costs ~4 KiB of real stack each on the diverging-`case`
    // worst path (see `crates/eval/src/loop_detector.rs`), so 128 MiB may
    // actually be touched; the rest is margin, and an untouched stack is
    // virtual memory that costs nothing. It is also the compile stack of
    // `tlib::stack`: a library embedder's thread needs no such headroom, since
    // each pipeline stage entered with less than 256 MiB left moves to a fresh
    // stack of this size, while on this thread the stages run in place.
    let outcome = std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(runner::run_main)
        .expect("failed to spawn compiler thread")
        .join();
    if let Err(payload) = outcome {
        // A panic of the compiler thread is an internal error. Its own report
        // was printed by the panic hook when it has one; a typed payload that
        // escaped the boundary meant to catch it has none (the hook of
        // `normalize::DivisionByZero` is silent on purpose), and `expect` would
        // print it as `Any { .. }`, which tells the user nothing.
        eprintln!(
            "faust-rs: internal error: the compiler thread panicked: {}",
            panic_message(payload.as_ref())
        );
        std::process::exit(101);
    }
}

/// What a panic payload says: the message of `panic!`, or for a typed payload
/// the fact that it is one.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a typed payload left the boundary that should have caught it".to_owned()
    }
}

#[cfg(test)]
mod launcher_tests {
    use super::panic_message;

    #[test]
    fn a_panic_payload_is_reported_by_its_message() {
        let from_str = std::panic::catch_unwind(|| panic!("plain message")).unwrap_err();
        assert_eq!(panic_message(from_str.as_ref()), "plain message");
        let from_string = std::panic::catch_unwind(|| panic!("formatted {}", 7)).unwrap_err();
        assert_eq!(panic_message(from_string.as_ref()), "formatted 7");
        let typed = std::panic::catch_unwind(|| std::panic::panic_any(42_u8)).unwrap_err();
        assert!(panic_message(typed.as_ref()).contains("typed payload"));
    }
}

#[cfg(test)]
mod tests;
