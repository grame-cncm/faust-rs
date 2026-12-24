//! The time limit of a compilation (`--timeout`).
//!
//! `faust-rs`'s watchdog and diagnostic ([`compiler::cli::timer`]), armed for
//! each program a probe compiles and disarmed when it is compiled: a render is
//! never limited, however long, and each program has the whole limit.
//!
//! The evaluator's cooperative cancel flag is not used: the phases after the
//! evaluation do not check it, and a cancelled inline `effect` would read as
//! an instrument without one. Nothing can stop a thread from outside, so what
//! ends the compilation is what the caller does on expiry: `faustprobe`
//! reports the failure and exits.

use std::sync::{Arc, Mutex, PoisonError};

use compiler::cli::timer::{Watchdog, deadline, timeout_diagnostic};

use super::CompileFailure;
use crate::factory::{complete_error_color, diagnostic_texts, set_complete_error_color};

/// What to do with the failure of a compilation that ran out of time.
type OnExpiry = Arc<dyn Fn(CompileFailure) + Send + Sync>;

/// The limit in seconds, and what happens beyond it.
static LIMIT: Mutex<Option<(u64, OnExpiry)>> = Mutex::new(None);

/// Limits every compilation from now on to `seconds`, 0 for no limit.
///
/// Beyond it `on_expiry` is called with the `FRS-COMP-0008` failure, from the
/// watchdog's thread, the compilation still running: a caller that wants it to
/// end exits the process. If `on_expiry` returns, the compilation goes on.
pub fn set_compile_timeout(
    seconds: u64,
    on_expiry: impl Fn(CompileFailure) + Send + Sync + 'static,
) {
    let limit = (seconds > 0).then(|| (seconds, Arc::new(on_expiry) as OnExpiry));
    *LIMIT.lock().unwrap_or_else(PoisonError::into_inner) = limit;
}

/// Watches the compilation of `program` until the value returned is dropped;
/// `None` without a limit.
pub(crate) fn watch(program: &str) -> Option<Watchdog> {
    let (seconds, on_expiry) = LIMIT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()?;
    let program = program.to_owned();
    // the choice of color is per thread, and this is the one it was made on
    let color = complete_error_color();
    Some(Watchdog::arm(deadline(seconds)?, move || {
        set_complete_error_color(color);
        let diagnostic =
            timeout_diagnostic(seconds, None, None).with_note(format!("program: `{program}`"));
        let (text, report) = diagnostic_texts(diagnostic);
        on_expiry(CompileFailure {
            text,
            diagnostics_json: Some(report),
        });
    }))
}
