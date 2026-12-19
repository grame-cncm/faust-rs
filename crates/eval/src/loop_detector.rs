//! Infinite loop detector and per-pass evaluator caches.

use std::ffi::OsStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use tlib::TreeId;

use crate::Environment;
use crate::SymId;
use crate::environment::{
    ApplyMemoKey, ClosureValue, EnvFrameKey, EvalCacheKey, EvalValue, PatternMatcherValue,
};
use crate::error::{DepthContext, DepthGuard, DepthLimit, DepthLimitSource, EvalError};

/// What a run collecting undefined symbols holds.
#[derive(Clone, Debug)]
pub(crate) struct UndefinedCollection {
    /// When the run ends, whatever it reached by then.
    pub(crate) deadline: Instant,
    /// The symbols met, each once, in the order of evaluation.
    pub(crate) found: Vec<EvalError>,
}

/// Infinite loop detector for recursive symbol expansion.
///
/// Detects two failure modes during evaluation:
/// 1. **Recursive loop**: a node is being evaluated while it is already on the call stack
///    (cyclic definition such as `x = x;`).
/// 2. **Depth exceeded**: the call stack grows beyond `max_depth`, indicating runaway recursion
///    in deeply nested but non-cyclic programs.
///
/// # C++ correspondence — `loopDetector.hh` / `loopDetector.cpp` (adapted)
///
/// The C++ `loopDetector` is a sliding window: `detect(cons(exp, env))` (`eval.cpp`) writes
/// each evaluated `(expression, environment)` pair into a 1024-entry ring buffer and, every 400
/// steps, reports a cycle if the current pair already occurs in the window
/// (`gLoopDetector(1024, 400)` in `global.cpp`). Runaway depth is caught separately by
/// `stackOverflowDetector`, which measures the native stack.
///
/// The Rust version keeps an exact stack of in-flight frames instead:
///
/// | Aspect | C++ | Rust (`LoopDetector`) |
/// |---|---|---|
/// | Cycle tracking | ring buffer of recent `cons(exp, env)` trees, checked periodically | `Vec<LoopFrame>` of in-flight `(node or symbol, environment)` frames, linear scan on every entry |
/// | Depth limit | `stackOverflowDetector` (native stack size) | `call_stack.len()` against `max_depth`, plus structural and nesting budgets |
///
/// # Performance
/// - `enter`: O(depth) scan of the call stack.
/// - `leave`: O(1) — `Vec::pop`.
/// - Memory: one `LoopFrame` (a node or symbol id plus an environment frame key) and one
///   `SymId` per frame.
///
/// # Evaluation-phase caches
///
/// `LoopDetector` is threaded through every recursive evaluator call, making it the
/// natural carrier for caches that must survive across the whole evaluation phase:
/// `automaton_cache`, `eval_cache`, `apply_memo`, `symbolic_box_cache`,
/// `closure_intern`, `normal_form_cache`, `evaluated_boxes`, `box_arity_cache`,
/// `control_widgets_cache` and the constant-folding `fold` caches (see
/// `porting/MEMOIZATION.md` §2.2-§2.5b). For example, `automaton_cache` memoises
/// the compiled `pattern_matcher::Automaton` for each **evaluated** `Case`
/// rule-list, keyed by the resulting rule-list `TreeId`: the same raw `case`
/// syntax can yield different effective patterns under different lexical
/// environments.
#[derive(Clone, Debug)]
pub struct LoopDetector {
    pub(crate) call_stack: Vec<LoopFrame>,
    /// The identifier each `call_stack` frame resolves, index for index:
    /// the definition of a `SymbolEnv` frame, the name bound to the box of a
    /// `TreeEnv` frame. Kept apart so that it plays no part in frame identity;
    /// it is what names the definitions of a cycle
    /// ([`EvalError::LoopDetected`]).
    pub(crate) call_names: Vec<SymId>,
    /// Where on `call_stack` the last cycle started: the index of the frame
    /// that was entered again. Read by [`Self::cycle_names`].
    pub(crate) cycle_start: Option<usize>,
    pub(crate) max_depth: usize,
    /// Where `max_depth` came from, for the diagnostic of an exhausted guard.
    pub(crate) max_depth_source: DepthLimitSource,
    /// Where `structural_max_depth` came from.
    pub(crate) structural_source: DepthLimitSource,
    /// Where `nesting_max_depth` came from.
    pub(crate) nesting_source: DepthLimitSource,
    /// Syntactic nesting depth of [`eval_value`](crate::eval_value) calls, and
    /// its budget: see [`Self::enter_eval`].
    pub(crate) eval_depth: usize,
    pub(crate) nesting_max_depth: usize,
    /// Structural lowering depth cap for this evaluator pass.
    ///
    /// This is read when the detector is constructed so one evaluation pass has
    /// stable recursion semantics even if the process environment changes later.
    pub(crate) structural_max_depth: usize,
    /// Cooperative cancellation flag.
    ///
    /// When set to `true`, the next `eval_value` call returns
    /// `EvalError::Cancelled`. This is the library-safe alternative to
    /// `process::exit`: the CLI sets this from a watchdog thread after the
    /// configured `--timeout`, and libfaust hosts can set it from any thread
    /// (e.g. on user abort).
    pub(crate) cancel: Arc<AtomicBool>,
    /// The undefined symbols of a run that goes on past them, when this is
    /// one; see [`crate::further_undefined_symbols`].
    pub(crate) collection: Option<UndefinedCollection>,
    /// Compiled automata keyed by the `TreeId` of the evaluated `Case` rule-list.
    /// Definition-name map populated during eval: `box_id → definition_name`.
    ///
    /// When a named closure is forced to a box, the result `BoxId` is recorded
    /// here with the definition's string name. Consumed after eval by the SVG
    /// draw module to decorate / fold named sub-diagrams.
    ///
    /// C++ equivalent: `setDefNameProperty(result, id)` in `eval.cpp`.
    pub(crate) def_names: std::collections::HashMap<tlib::TreeId, String>,
    /// The source composition each composition box built by evaluation comes
    /// from (`None` once two sources built the same box), handed to
    /// [`EvalStats::composition_origins`](crate::EvalStats::composition_origins).
    pub(crate) composition_origins: std::collections::HashMap<tlib::TreeId, Option<tlib::TreeId>>,
    /// Non-fatal findings, handed to [`EvalStats::warnings`](crate::EvalStats::warnings) at the end of the run.
    pub(crate) warnings: Vec<crate::EvalWarning>,
    pub(crate) automaton_cache: crate::pattern_matcher::AutomatonCache,
    /// Dense store of `PatternMatcherValue` referenced by `boxPatternMatcher` nodes.
    ///
    /// Each `boxPatternMatcher` tree node carries a `boxInt(key)` child that
    /// indexes into this vector. The indirection is necessary because PM values
    /// contain environments and automatons that cannot be hash-consed.
    ///
    /// # C++ equivalent
    /// In C++, `boxPatternMatcher` inlines all PM state (automaton pointer,
    /// state index, environments, consumed args) in the tree. Rust keeps the
    /// complex data here and stores only a handle in the tree.
    pub(crate) pm_store: Vec<PatternMatcherValue>,
    /// Dense store of `ClosureValue` referenced by `boxClosure` nodes.
    ///
    /// Each `boxClosure` tree node carries a `boxInt(key)` child that indexes
    /// into this vector. This parallels `pm_store` for pattern matchers.
    ///
    /// # C++ equivalent
    /// In C++, `closure(expr, genv, visited, lenv)` is a tree node. Rust keeps
    /// the closure data here and stores only a handle in the tree.
    pub(crate) closure_store: Vec<ClosureValue>,
    /// Canonical key per distinct `(expr, environment identity)` closure, so
    /// [`Self::store_closure`] hands equal closures the same dense key.
    pub(crate) closure_intern: ahash::HashMap<(TreeId, EnvFrameKey), i32>,
    /// Monotonic slot id source used by `a2sb` when lowering residual closures.
    ///
    /// Source provenance (C++):
    /// - `compiler/evaluate/eval.cpp`
    /// - `gGlobal->gBoxSlotNumber`
    ///
    /// The Rust port keeps this counter local to one evaluation pass instead of
    /// storing it in global state. The numeric payload is only used as a stable,
    /// debuggable slot label; semantic identity is carried by the unique `BoxId`
    /// of each `boxSlot(...)` node.
    pub(crate) next_slot_id: i32,
    /// Memoized `a2sb` lowering results keyed by original box identity.
    ///
    /// Source provenance (C++):
    /// - `compiler/evaluate/eval.cpp`
    /// - `gGlobal->gSymbolicBoxProperty`
    ///
    /// This cache preserves sharing when the same residual closure or pattern
    /// matcher appears multiple times in a diagram. Without it, each occurrence
    /// would allocate a fresh symbolic slot during lowering, changing arity and
    /// semantics for expressions such as `x-x` where both `x` uses must share
    /// one future input.
    pub(crate) symbolic_box_cache: ahash::HashMap<TreeId, TreeId>,
    /// Memoized evaluator results keyed by source expression and lexical environment.
    ///
    /// Source provenance (C++):
    /// - `compiler/evaluate/eval.cpp`
    /// - `getEvalProperty`
    /// - `setEvalProperty`
    ///
    /// Mapping status: `adapted`.
    /// The C++ evaluator stores this property directly on the tree arena. Rust
    /// keeps it inside the per-pass [`LoopDetector`] so one evaluation session
    /// preserves sharing without requiring mutable properties on tree nodes.
    pub(crate) eval_cache: ahash::HashMap<EvalCacheKey, EvalValue>,
    /// Memoized function applications: the beta-reduction of an abstraction
    /// closure by one argument, and the rule selected by a fresh pattern
    /// matcher for its full argument list (`apply.rs`).
    ///
    /// Source provenance (C++):
    /// - `compiler/evaluate/eval.cpp`
    /// - `applyList` / `gApplyMemo` (upstream `6789c5da8`, #1290)
    ///
    /// Mapping status: `adapted`. The key is [`ApplyMemoKey`]: C++ keys on the
    /// hash-consed closure or `boxPatternMatcher` tree and the evaluated
    /// argument list, Rust on the expression, the identity of the environment
    /// it closes over and the arguments. [`eval_cache`](Self::eval_cache)
    /// cannot see these repeats: its key holds the environment of the call
    /// site, and every application evaluates its body in a layer of its own.
    /// Only successful `Box`/`Closure` results are stored, and an application
    /// in progress has no entry, so loop and depth detection are unchanged.
    pub(crate) apply_memo: ahash::HashMap<ApplyMemoKey, EvalValue>,
    /// Probes and hits of [`apply_memo`](Self::apply_memo) per
    /// [`ApplyMemoKind`], printed at the end of the pass when
    /// `FAUST_EVAL_APPLY_PROFILE` is set.
    pub(crate) apply_memo_probes: [u64; 2],
    pub(crate) apply_memo_hits: [u64; 2],
    /// One handle per environment store named by an [`ApplyMemoKey`] or an
    /// [`EvalCacheKey`]: an [`EnvFrameKey`] holds raw store and
    /// source-context pointers, and a store freed during the pass (the empty
    /// roots of `a2sb`) could hand its address to a new one whose layers
    /// would then hit stale entries.
    pub(crate) pinned_environments: ahash::HashMap<(usize, usize), Environment>,
    /// The store last pinned by [`pin_environment`](Self::pin_environment):
    /// nearly every key names the program's own store, so the insertion path
    /// compares two pointers instead of probing `pinned_environments`.
    pub(crate) last_pinned: Option<(usize, usize)>,
    /// Memoized verdicts of `normal_form::is_normal_form`, per tree: a tree in
    /// normal form evaluates to itself in every environment and skips the
    /// walk and the per-layer cache.
    pub(crate) normal_form_cache: ahash::HashMap<TreeId, bool>,
    /// Memoized verdicts of the evaluator's arity oracle
    /// (`apply::infer_box_arity_cached`), per box. Exact for the life of the
    /// arena, and what keeps `apply_list`'s per-application probe linear on a
    /// shared box DAG instead of once per path.
    pub(crate) box_arity_cache: crate::apply::BoxArityCache,
    /// Control inputs and bargraphs of a lowered box, per box: what
    /// `cinputs`, `cinput`, `coutputs`, `coutput` and the wildcard modulation
    /// read. `cinput(i, e)` in a `par(i, N, ...)` asks N times for the same box.
    pub(crate) control_widgets_cache: ahash::HashMap<TreeId, Arc<propagate::ControlWidgets>>,
    /// The boxes the evaluator has produced: only those may take the
    /// normal-form fast path, a source tree of the same shape still having
    /// its constants to fold.
    pub(crate) evaluated_boxes: ahash::HashSet<TreeId>,
    /// Structural recursion depth for `a2sb` / `a2sb_value` lowering.
    ///
    /// These paths create fresh slot nodes on every iteration, so the identity
    /// cache on `call_stack` never triggers. Without a separate counter, a
    /// legitimately diverging user program (mutual recursion that is not broken
    /// by `~`) overflows the OS stack and aborts the process. Incrementing this
    /// counter at each structural lowering entry lets us return
    /// `RecursionDepthExceeded` gracefully, matching the reference C++
    /// compiler's `"stack overflow in eval"` error.
    pub(crate) structural_depth: usize,
    /// The `case` applications in progress that dispatch an argument on
    /// numeric patterns, outermost first.
    ///
    /// Pushed and popped with the structural frame of
    /// `apply_pattern_matcher_value`, only for such a dispatch. When a depth
    /// budget runs out, they tell a recursion that does not reach its numeric
    /// base case because its argument is not a compile-time constant
    /// ([`EvalError::CaseArgumentNotConstant`]) from a recursion that does
    /// progress on a number but is too deep, or never stops for another
    /// reason ([`EvalError::RecursionDepthExceeded`]).
    pub(crate) numeric_dispatches: Vec<NumericDispatch>,
    /// The caches of constant folding, kept for the pass: a fold costs what
    /// is new in the expression, as in C++ (`crate::simplify::FoldCache`).
    pub(crate) fold: crate::simplify::FoldCache,
}

/// The two applications [`LoopDetector::apply_memo`] holds, for its counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApplyMemoKind {
    /// The beta-reduction of an abstraction closure by one argument.
    Abstraction = 0,
    /// A fresh pattern matcher applied to its full argument list.
    Case = 1,
}

impl ApplyMemoKind {
    const ALL: [Self; 2] = [Self::Abstraction, Self::Case];
}

/// One dispatch of a `case` argument on numeric patterns: see
/// [`LoopDetector::numeric_dispatches`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NumericDispatch {
    /// The rules of the `case`, as `PatternMatcherValue::original_rules`.
    pub(crate) rules: TreeId,
    /// 1-based position of the argument.
    pub(crate) position: usize,
    /// `None` when the argument is a number. Otherwise the argument as the
    /// matcher dispatched on it, which can reach none of the patterns.
    pub(crate) nonconstant: Option<NonConstantArgument>,
}

/// An argument that is not a number, dispatched on numeric patterns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NonConstantArgument {
    /// The argument as the matcher dispatched on it.
    pub(crate) argument: TreeId,
    /// The numeric patterns it cannot reach, rendered.
    pub(crate) patterns: Vec<String>,
}

/// How many nested applications of one `case` on a non-constant argument make
/// a depth overflow a recursion on that argument. A non-recursive function
/// with a numeric pattern applied to a signal appears once.
const NONCONSTANT_RECURSION_REPEATS: usize = 3;

/// Environment variable overriding the default evaluator recursion budget.
const DEFAULT_EVAL_MAX_DEPTH_ENV: &str = crate::error::EVAL_MAX_DEPTH_VAR;

/// Environment variable overriding the structural lowering recursion cap.
const STRUCTURAL_HARD_MAX_DEPTH_ENV: &str = crate::error::STRUCTURAL_MAX_DEPTH_VAR;

/// Environment variable overriding the syntactic nesting budget of the
/// evaluator, [`DEFAULT_EVAL_NESTING_DEPTH`].
const DEFAULT_EVAL_NESTING_DEPTH_ENV: &str = crate::error::EVAL_NESTING_DEPTH_VAR;

/// Default budget for the syntactic nesting of `eval_value` calls.
///
/// A deeply nested but acyclic expression, `1 + 1 + ... + 1` two hundred
/// thousand times, recurses through `eval_value` without pushing a
/// [`LoopDetector::call_stack`] frame, so `max_depth` never sees it. The
/// native stack is no longer what bounds it either: every recursive entry of
/// the evaluator runs through [`on_deep_stack`], which continues on a
/// heap-allocated stack segment when the current one runs low, whatever the
/// size of the thread that called the compiler. What remains to bound is the
/// resource such an input may consume, about 2 KiB per entry, and the answer
/// is the clean [`EvalError::RecursionDepthExceeded`], "stack overflow in
/// eval", that the C++ compiler gives for the same inputs.
///
/// The unit is an `eval_value` entry, not a syntactic level: a chain of
/// binary operators costs two entries per level (the application, then its
/// left operand), so the budget below is 200 000 levels of such a chain. The
/// previous evaluator, bound by the CLI's 512 MiB stack, accepted 150 000
/// levels and aborted at 200 000; this budget accepts everything it did, and
/// costs at most about 800 MiB of stack segments before it reports. Set
/// [`DEFAULT_EVAL_NESTING_DEPTH_ENV`] to a positive integer to override.
const DEFAULT_EVAL_NESTING_DEPTH: usize = 400_000;

/// The C++ evaluator's stack-address check becomes, in Rust, a move to a
/// fresh stack segment instead of a throw ([`tlib::stack`]): no depth of input
/// overflows the native stack. The recursion is bounded separately, by
/// [`LoopDetector::enter_eval`] and the structural budget.
pub(crate) use tlib::on_deep_stack;

/// Default fallback budget for identity-tracked evaluator recursion.
///
/// C++ detects evaluator stack overflow by watching the current stack address
/// and throws once it gets too close to the configured stack ceiling. Rust does
/// not have a portable thread-stack introspection API here, so normal evaluator
/// recursion is bounded by a logical frame count instead. This limit is applied
/// to [`LoopDetector::call_stack`], where frames carry stable tree/environment
/// identities and can therefore detect direct cycles as well as excessive
/// acyclic depth. Set [`DEFAULT_EVAL_MAX_DEPTH_ENV`] to a positive integer to
/// override this fallback for newly created detectors.
///
/// Raising it does not slow cycle detection: a genuine cycle is caught by frame
/// identity, not by exhausting the budget. The budget only bounds *acyclic*
/// runaway, so its only cost is how much real stack a runaway may consume
/// before it is reported.
///
/// # Choosing the value
///
/// # Why the value depends on the build profile
///
/// A logical frame does not cost a fixed amount of real stack: recursive `case`
/// evaluation puts several Rust frames on the stack per logical frame, and
/// debug builds make each of those far fatter. Measured 2026-08-06 (and
/// re-confirmed 2026-08-30) with the unbounded `fact` recursion
/// `diagnostic_errors` uses, on the 64 MiB thread entry points spawned then:
///
/// | build | last budget that reports cleanly | first that aborts | ≈ stack/frame |
/// |---|---|---|---|
/// | release | 16 384 | 32 768 | ~4 KiB |
/// | debug | 1 024 | 4 096 | ~64 KiB |
///
/// The stack/frame column is the durable finding; the two budget columns just
/// divide 64 MiB by it. The CLI thread has since grown to 512 MiB (an untouched
/// stack is virtual memory, so headroom is free), which at ~4 KiB/frame keeps a
/// factor of 4 against a diverging release-budget run (32 768 × 4 KiB =
/// 128 MiB). Raising the budget without that stack is what turns
/// `diagnostic_errors::diverging_recursive_case_reports_eval_error_instead_of_aborting`
/// from a passing test into a `SIGABRT` that takes the whole test binary with
/// it. That test is the guard for this constant; it also skips itself when the
/// *environment variable* raises the budget, which makes an env-var experiment
/// look like it passed when it merely opted out.
///
/// Debug keeps 1 024: at ~64 KiB/frame its ceiling scales with the stack too,
/// but no debug workflow needs deep programs, and the guard test is sized for
/// this value.
///
/// # What this buys
///
/// 1 024 rejected eight of the 297 DSPs in the reference `examples/` tree — all
/// finite-difference physical models — with `FRS-EVAL-0099` rather than any
/// real limitation. Seven need at most 4 096; the last,
/// `physicalModeling/fds/2dKirchhoffThinPlate.dsp` (a 20×10 mesh whose
/// `route()` expands to ~15 000 connections), needs just over 30 000 frames —
/// terminating structural depth, ~2 KiB/frame, not the diverging-`case` worst
/// case. 32 768 lets the whole reference tree compile by default; anything
/// deeper still gets the clean `FAUST_RS_DEFAULT_EVAL_MAX_DEPTH` opt-in.
const DEFAULT_EVAL_MAX_DEPTH: usize = if cfg!(debug_assertions) {
    DEBUG_DEFAULT_EVAL_MAX_DEPTH
} else {
    RELEASE_DEFAULT_EVAL_MAX_DEPTH
};

/// [`DEFAULT_EVAL_MAX_DEPTH`] of each profile, which the diagnostic of a debug
/// build quotes.
pub(crate) const DEBUG_DEFAULT_EVAL_MAX_DEPTH: usize = 1_024;
pub(crate) const RELEASE_DEFAULT_EVAL_MAX_DEPTH: usize = 32_768;

/// Default fallback hard cap for structural lowering recursion.
///
/// Structural lowering (`a2sb` / `a2sb_value`) cannot use identity-based cycle
/// detection because some paths allocate fresh symbolic slots while descending.
/// It therefore keeps a separate depth counter and clamps even explicit
/// `with_max_depth(...)` requests to this value. Set
/// [`STRUCTURAL_HARD_MAX_DEPTH_ENV`] to a positive integer to override this
/// fallback for newly created detectors. Raising it opts into the risk that a
/// deeply recursive structural lowering path may overflow the real OS stack
/// before Rust can report `RecursionDepthExceeded`.
///
/// Kept at least [`DEFAULT_EVAL_MAX_DEPTH`]: this cap clamps even explicit
/// `with_max_depth` requests, so leaving it lower would silently cap a caller
/// that asked for more, which is how a raised evaluator budget would appear to
/// have no effect. It follows the profile for the same reason.
const STRUCTURAL_HARD_MAX_DEPTH: usize = if cfg!(debug_assertions) {
    DEBUG_STRUCTURAL_HARD_MAX_DEPTH
} else {
    RELEASE_STRUCTURAL_HARD_MAX_DEPTH
};

/// [`STRUCTURAL_HARD_MAX_DEPTH`] of each profile.
pub(crate) const DEBUG_STRUCTURAL_HARD_MAX_DEPTH: usize = 4_096;
pub(crate) const RELEASE_STRUCTURAL_HARD_MAX_DEPTH: usize = 32_768;

impl LoopDetector {
    /// Records that evaluating the source composition `source` built the
    /// composition box `built`. Positions are the parser's, on source nodes:
    /// a box built by evaluation has none, and its first located descendant
    /// is usually inside a called function's body, not the faulty
    /// composition. A box built from two sources has no single origin.
    pub(crate) fn record_composition_origin(&mut self, built: tlib::TreeId, source: tlib::TreeId) {
        if built == source {
            return;
        }
        self.composition_origins
            .entry(built)
            .and_modify(|origin| {
                if *origin != Some(source) {
                    *origin = None;
                }
            })
            .or_insert(Some(source));
    }

    /// Creates a detector with the default maximum recursion depth.
    ///
    /// The default is deliberately lower than the structural hard cap: recursive
    /// `case` evaluation can put several Rust frames on the real stack for each
    /// logical evaluator frame, so the default must trip before debug test
    /// threads overflow. Callers that know they are evaluating a deep acyclic
    /// program may opt into a higher budget with [`Self::with_max_depth`] or by
    /// setting `FAUST_RS_DEFAULT_EVAL_MAX_DEPTH` before creating the detector.
    ///
    /// `FAUST_RS_STRUCTURAL_HARD_MAX_DEPTH` controls the structural lowering cap
    /// used by `enter_structural`. Both environment variables must be
    /// positive decimal integers; invalid, missing, or zero values fall back to
    /// the compiled defaults.
    #[must_use]
    pub fn new() -> Self {
        let max_depth = depth_limit_from_env(DEFAULT_EVAL_MAX_DEPTH_ENV, DEFAULT_EVAL_MAX_DEPTH);
        Self::with_parts(max_depth, Arc::new(AtomicBool::new(false)))
    }

    /// Creates a detector with a pre-existing cooperative cancellation flag.
    ///
    /// The caller retains an `Arc<AtomicBool>` clone and can set it to `true`
    /// from any thread to request cancellation.  The next `eval_value` call
    /// will return `EvalError::Cancelled`.
    ///
    /// This is the library-safe alternative to `process::exit`: the CLI spawns
    /// a watchdog thread that sets the flag after `--timeout`, and libfaust
    /// hosts can set it on user abort without killing the process.
    #[must_use]
    pub fn with_cancel(cancel: Arc<AtomicBool>) -> Self {
        let max_depth = depth_limit_from_env(DEFAULT_EVAL_MAX_DEPTH_ENV, DEFAULT_EVAL_MAX_DEPTH);
        Self::with_parts(max_depth, cancel)
    }

    /// Creates a detector with an explicit maximum recursion depth.
    ///
    /// Use a lower value (e.g. 64) for unit tests that should never recurse
    /// deeply. Use a higher value for programs with known deep but non-cyclic
    /// definition chains. This explicit value is not read from
    /// `FAUST_RS_DEFAULT_EVAL_MAX_DEPTH`; structural lowering is still clamped
    /// by `FAUST_RS_STRUCTURAL_HARD_MAX_DEPTH` or its compiled fallback.
    #[must_use]
    pub fn with_max_depth(max_depth: usize) -> Self {
        Self::with_parts(
            DepthLimit {
                value: max_depth,
                source: DepthLimitSource::Api,
            },
            Arc::new(AtomicBool::new(false)),
        )
    }

    /// Shared constructor behind [`new`](Self::new), [`with_cancel`](Self::with_cancel)
    /// and [`with_max_depth`](Self::with_max_depth).
    ///
    /// Reads the structural hard-limit from the environment, then initializes all
    /// empty stacks, caches and side-tables from the given `max_depth` and
    /// `cancel` flag.
    fn with_parts(max_depth: DepthLimit, cancel: Arc<AtomicBool>) -> Self {
        let structural =
            depth_limit_from_env(STRUCTURAL_HARD_MAX_DEPTH_ENV, STRUCTURAL_HARD_MAX_DEPTH);
        let nesting =
            depth_limit_from_env(DEFAULT_EVAL_NESTING_DEPTH_ENV, DEFAULT_EVAL_NESTING_DEPTH);
        Self {
            call_stack: Vec::new(),
            call_names: Vec::new(),
            cycle_start: None,
            max_depth: max_depth.value,
            max_depth_source: max_depth.source,
            structural_source: structural.source,
            nesting_source: nesting.source,
            eval_depth: 0,
            nesting_max_depth: nesting.value,
            structural_max_depth: structural.value,
            cancel,
            collection: None,
            def_names: std::collections::HashMap::new(),
            composition_origins: std::collections::HashMap::new(),
            warnings: Vec::new(),
            automaton_cache: crate::pattern_matcher::AutomatonCache::new(),
            pm_store: Vec::new(),
            closure_store: Vec::new(),
            closure_intern: ahash::HashMap::with_hasher(ahash::RandomState::new()),
            next_slot_id: 0,
            symbolic_box_cache: ahash::HashMap::with_hasher(ahash::RandomState::new()),
            normal_form_cache: ahash::HashMap::with_hasher(ahash::RandomState::new()),
            box_arity_cache: crate::apply::BoxArityCache::with_hasher(ahash::RandomState::new()),
            control_widgets_cache: ahash::HashMap::with_hasher(ahash::RandomState::new()),
            evaluated_boxes: ahash::HashSet::with_hasher(ahash::RandomState::new()),
            eval_cache: ahash::HashMap::with_hasher(ahash::RandomState::new()),
            apply_memo: ahash::HashMap::with_hasher(ahash::RandomState::new()),
            apply_memo_probes: [0; 2],
            apply_memo_hits: [0; 2],
            pinned_environments: ahash::HashMap::with_hasher(ahash::RandomState::new()),
            last_pinned: None,
            structural_depth: 0,
            numeric_dispatches: Vec::new(),
            fold: crate::simplify::FoldCache::default(),
        }
    }

    /// The error for a depth budget of `max_depth` that ran out.
    ///
    /// [`EvalError::CaseArgumentNotConstant`] when one `case` is being
    /// applied, nested at least [`NONCONSTANT_RECURSION_REPEATS`] times, with
    /// an argument at the same position that cannot reach its numeric
    /// patterns, and no application of that `case` from the first of them on
    /// dispatches any argument on a number: the recursion makes no progress
    /// a numeric rule could stop. The outermost of those applications is
    /// reported. Otherwise the generic [`EvalError::RecursionDepthExceeded`]:
    /// a recursion that descends on a number is too deep or misses its base
    /// case, whatever its other arguments are.
    fn depth_exceeded(&self, guard: DepthGuard) -> EvalError {
        let max_depth = match guard {
            DepthGuard::Definitions => self.max_depth,
            DepthGuard::Structural => self.max_depth.min(self.structural_max_depth),
            DepthGuard::Nesting => self.nesting_max_depth,
        };
        let frames = &self.numeric_dispatches;
        for (i, d) in frames.iter().enumerate() {
            let Some(arg) = &d.nonconstant else { continue };
            let mut repeats = 0;
            let mut stalled = true;
            for e in frames[i..].iter().filter(|e| e.rules == d.rules) {
                stalled &= e.nonconstant.is_some();
                repeats += usize::from(e.position == d.position && e.nonconstant.is_some());
            }
            if stalled && repeats >= NONCONSTANT_RECURSION_REPEATS {
                return EvalError::CaseArgumentNotConstant {
                    node: d.rules,
                    position: d.position,
                    argument: arg.argument,
                    patterns: arg.patterns.clone(),
                    max_depth,
                };
            }
        }
        EvalError::RecursionDepthExceeded {
            max_depth,
            context: self.depth_context(guard),
        }
    }

    /// The guard that fired and the three limits, with where each came from.
    fn depth_context(&self, guard: DepthGuard) -> DepthContext {
        DepthContext {
            guard,
            definitions: DepthLimit {
                value: self.max_depth,
                source: self.max_depth_source,
            },
            structural: DepthLimit {
                value: self.structural_max_depth,
                source: self.structural_source,
            },
            nesting: DepthLimit {
                value: self.nesting_max_depth,
                source: self.nesting_source,
            },
        }
    }

    /// A detector with the given syntactic nesting budget, for tests.
    #[cfg(test)]
    pub(crate) fn with_nesting_max_depth(nesting_max_depth: usize) -> Self {
        let mut detector = Self::new();
        detector.nesting_max_depth = nesting_max_depth;
        detector.nesting_source = DepthLimitSource::Api;
        detector
    }

    /// Enters one level of syntactic evaluation, an `eval_value` call.
    ///
    /// Records no identity, like `enter_structural`: it only counts the
    /// nesting and fails with [`EvalError::RecursionDepthExceeded`] past
    /// `nesting_max_depth`, so a deeply nested acyclic expression ends in the
    /// clean "stack overflow in eval" of the C++ compiler instead of running
    /// for ever deeper (the native stack itself is grown on demand by
    /// [`on_deep_stack`]). Pair with [`leave_eval`](Self::leave_eval).
    pub(crate) fn enter_eval(&mut self) -> Result<(), EvalError> {
        if self.eval_depth >= self.nesting_max_depth {
            return Err(self.depth_exceeded(DepthGuard::Nesting));
        }
        self.eval_depth += 1;
        Ok(())
    }

    /// Leaves a level entered by [`enter_eval`](Self::enter_eval).
    pub(crate) fn leave_eval(&mut self) {
        self.eval_depth = self.eval_depth.saturating_sub(1);
    }

    /// Returns a clone of the cancellation flag for external threads to signal abort.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    /// Returns `Err(EvalError::Cancelled)` if the cancel flag has been set.
    #[inline]
    fn past_collection_deadline(&self) -> bool {
        self.collection
            .as_ref()
            .is_some_and(|collection| Instant::now() >= collection.deadline)
    }

    /// Records an undefined symbol in a run that collects them, and says
    /// whether the run goes on past it. A full list ends the run.
    pub(crate) fn record_undefined(&mut self, error: &EvalError) -> bool {
        /// Enough to see that a pass over the file is needed.
        const LIMIT: usize = 8;
        let Some(collection) = &mut self.collection else {
            return false;
        };
        if !collection.found.contains(error) {
            collection.found.push(error.clone());
        }
        collection.found.len() < LIMIT
    }

    pub(crate) fn check_cancel(&self) -> Result<(), EvalError> {
        if self.cancel.load(Ordering::Relaxed) || self.past_collection_deadline() {
            Err(EvalError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Stores a `PatternMatcherValue` and returns its dense key for `boxPatternMatcher` nodes.
    pub(crate) fn store_pm(&mut self, pm: PatternMatcherValue) -> i32 {
        let key = self.pm_store.len() as i32;
        self.pm_store.push(pm);
        key
    }

    /// Retrieves a stored `PatternMatcherValue` by cloning it out, boxed as
    /// [`EvalValue::PatternMatcher`] holds it.
    ///
    /// Returns `None` if the key is out of range.
    pub(crate) fn get_pm(&self, key: i32) -> Option<Box<PatternMatcherValue>> {
        self.pm_store.get(key as usize).cloned().map(Box::new)
    }

    /// Stores a `ClosureValue` and returns its dense key for `boxClosure` nodes.
    ///
    /// Equal closures (same expression, same environment identity — the
    /// equality [`ClosureValue`] itself defines) receive the same key, so the
    /// `boxClosure(boxInt(key))` handle in the tree arena is canonical the way
    /// C++'s hash-consed `closure(exp, genv, visited, lenv)` node is. Without
    /// this, every re-evaluation of the same residual abstraction minted a
    /// fresh handle, `a2sb` then lowered each handle with a fresh slot, and
    /// propagation saw thousands of structurally identical bodies under
    /// distinct slot environments that no memo key could ever equate. The
    /// interned `Environment` is kept alive by the stored clone, so its store
    /// pointer cannot be recycled while the intern entry exists.
    pub(crate) fn store_closure(&mut self, cv: ClosureValue) -> i32 {
        let intern_key = (cv.expr, cv.env.frame_key());
        if let Some(&key) = self.closure_intern.get(&intern_key) {
            return key;
        }
        let key = self.closure_store.len() as i32;
        self.closure_store.push(cv);
        self.closure_intern.insert(intern_key, key);
        key
    }

    /// Looks `key` up in the apply memo, counting the probe under `kind`.
    pub(crate) fn apply_memo_get(
        &mut self,
        key: &ApplyMemoKey,
        kind: ApplyMemoKind,
    ) -> Option<EvalValue> {
        self.apply_memo_probes[kind as usize] += 1;
        let hit = self.apply_memo.get(key).cloned();
        if hit.is_some() {
            self.apply_memo_hits[kind as usize] += 1;
        }
        hit
    }

    /// Records the result of the application `key`, `env` being the
    /// environment its `env_key` names.
    ///
    /// Pattern matchers are not stored, as in the eval cache
    /// (`should_cache_eval_value`). `env` is pinned for the rest of the pass,
    /// so the pointers in `key` cannot be reused by another store while the
    /// entry exists.
    pub(crate) fn apply_memo_insert(
        &mut self,
        key: ApplyMemoKey,
        env: &Environment,
        value: &EvalValue,
    ) {
        if matches!(value, EvalValue::PatternMatcher(_)) {
            return;
        }
        self.pin_environment(key.env_key, env);
        self.apply_memo.insert(key, value.clone());
    }

    /// Records `eval(key.expr, env)` in the eval cache, `env` being the
    /// environment `key.env_key` names, and pins it like
    /// [`apply_memo_insert`](Self::apply_memo_insert) does.
    pub(crate) fn eval_cache_insert(
        &mut self,
        key: EvalCacheKey,
        env: &Environment,
        value: EvalValue,
    ) {
        self.pin_environment(key.env_key, env);
        self.eval_cache.insert(key, value);
    }

    /// Keeps the store and source context `env_key` points to alive for the
    /// rest of the pass, `env` being an environment of that store.
    fn pin_environment(&mut self, env_key: EnvFrameKey, env: &Environment) {
        let store = (env_key.store_ptr, env_key.source_context_ptr);
        // Sound: the last pinned store is held by `pinned_environments`, so
        // no other store can have its address.
        if self.last_pinned == Some(store) {
            return;
        }
        self.pinned_environments
            .entry(store)
            .or_insert_with(|| env.clone());
        self.last_pinned = Some(store);
    }

    /// Prints the apply memo counters when `FAUST_EVAL_APPLY_PROFILE` is set.
    pub(crate) fn report_apply_memo(&self) {
        if std::env::var_os("FAUST_EVAL_APPLY_PROFILE").is_none() {
            return;
        }
        let [abstr, case] = ApplyMemoKind::ALL.map(|kind| {
            (
                self.apply_memo_probes[kind as usize],
                self.apply_memo_hits[kind as usize],
            )
        });
        eprintln!(
            "eval apply memo: abstractions {} probes {} hits, cases {} probes {} hits, \
             {} entries; {} eval-cache entries, {} environment layers in {} stores",
            abstr.0,
            abstr.1,
            case.0,
            case.1,
            self.apply_memo.len(),
            self.eval_cache.len(),
            self.pinned_environments
                .values()
                .map(|env| env.with_store(|store| store.layers.len()))
                .sum::<usize>(),
            self.pinned_environments.len(),
        );
    }

    /// Retrieves a stored `ClosureValue` by cloning it out.
    ///
    /// Returns `None` if the key is out of range.
    pub(crate) fn get_closure(&self, key: i32) -> Option<ClosureValue> {
        self.closure_store.get(key as usize).cloned()
    }

    /// Pushes a frame keyed by `(tree, environment)` and checks for a cycle.
    ///
    /// Used when re-evaluating a tree node in a given environment; returns
    /// [`EvalError::LoopDetected`] if the same pair is already on the stack and
    /// [`EvalError::RecursionDepthExceeded`] past `max_depth`. Pair with
    /// [`leave`](Self::leave).
    pub(crate) fn enter_tree(
        &mut self,
        id: TreeId,
        env_key: EnvFrameKey,
        name: SymId,
    ) -> Result<(), EvalError> {
        self.enter(LoopFrame::TreeEnv { id, env_key }, id, name)
    }

    /// Pushes a frame keyed by `(symbol, environment)` and checks for a cycle.
    ///
    /// Used when resolving a definition; `node` is the tree blamed in a
    /// [`EvalError::LoopDetected`]. Pair with [`leave`](Self::leave).
    pub(crate) fn enter_symbol_env(
        &mut self,
        sym: SymId,
        env_key: EnvFrameKey,
        node: TreeId,
    ) -> Result<(), EvalError> {
        self.enter(LoopFrame::SymbolEnv { sym, env_key }, node, sym)
    }

    /// Pushes `frame` after the cycle and depth checks shared by both `enter_*`
    /// methods.
    ///
    /// Returns [`EvalError::LoopDetected`] (blaming `node`) if `frame` is already
    /// on the stack, or [`EvalError::RecursionDepthExceeded`] once `max_depth` is
    /// reached. The error's cycle is empty: the caller, which has the arena,
    /// names it with [`Self::cycle_names`].
    fn enter(&mut self, frame: LoopFrame, node: TreeId, name: SymId) -> Result<(), EvalError> {
        if let Some(start) = self.call_stack.iter().position(|f| *f == frame) {
            self.cycle_start = Some(start);
            return Err(EvalError::LoopDetected {
                node,
                cycle: Vec::new(),
            });
        }
        if self.call_stack.len() >= self.max_depth {
            return Err(self.depth_exceeded(DepthGuard::Definitions));
        }
        self.call_stack.push(frame);
        self.call_names.push(name);
        Ok(())
    }

    /// The definitions of the cycle last detected, from the one entered again
    /// to the one that refers back to it, closed by the first: `process`,
    /// `effect`, `cut`, `process`. Empty when no cycle was detected.
    pub(crate) fn cycle_names(&self, arena: &tlib::TreeArena) -> Vec<String> {
        let Some(start) = self.cycle_start else {
            return Vec::new();
        };
        let mut names: Vec<String> = self.call_names[start..]
            .iter()
            .map(|sym| arena.symbol_name(*sym).unwrap_or("?").to_owned())
            .collect();
        if let Some(first) = names.first().cloned() {
            names.push(first);
        }
        names
    }

    /// Pops the most recently entered frame, balancing an `enter_*` call.
    pub(crate) fn leave(&mut self) {
        let _ = self.call_stack.pop();
        let _ = self.call_names.pop();
    }

    /// Enters a structural lowering frame (`a2sb` / `a2sb_value`).
    ///
    /// Unlike [`enter`](Self::enter), this path does not record an identity key because
    /// every iteration creates a fresh `boxSlot`, making cycle detection
    /// impossible. The counter only enforces the `max_depth` budget so a
    /// diverging user program fails with `RecursionDepthExceeded` instead of
    /// aborting the process on OS stack overflow.
    pub(crate) fn enter_structural(&mut self) -> Result<(), EvalError> {
        let limit = self.max_depth.min(self.structural_max_depth);
        if self.structural_depth >= limit {
            return Err(self.depth_exceeded(DepthGuard::Structural));
        }
        self.structural_depth += 1;
        Ok(())
    }

    /// Decrements the structural-lowering counter, balancing an
    /// [`enter_structural`](Self::enter_structural) call.
    pub(crate) fn leave_structural(&mut self) {
        self.structural_depth = self.structural_depth.saturating_sub(1);
    }
}

/// Reads a recursion-depth limit from the environment variable `var_name`,
/// falling back to `fallback` when it is unset or invalid.
fn depth_limit_from_env(var_name: &str, fallback: usize) -> DepthLimit {
    depth_limit_from_env_value(std::env::var_os(var_name).as_deref(), fallback)
}

/// Pure core of [`depth_limit_from_env`], taking the raw value directly so it
/// can be unit-tested without touching process environment.
fn depth_limit_from_env_value(raw: Option<&OsStr>, fallback: usize) -> DepthLimit {
    match raw.and_then(parse_depth_limit) {
        Some(value) => DepthLimit {
            value,
            source: DepthLimitSource::Environment,
        },
        None => DepthLimit {
            value: fallback,
            source: DepthLimitSource::Default,
        },
    }
}

/// Parses a depth limit, accepting only strictly positive integers.
///
/// Returns `None` for non-UTF-8, non-numeric, or zero values so the caller can
/// apply its fallback.
fn parse_depth_limit(raw: &OsStr) -> Option<usize> {
    let parsed = raw.to_str()?.trim().parse::<usize>().ok()?;
    (parsed > 0).then_some(parsed)
}

impl Default for LoopDetector {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
/// One recursion stack frame recorded by [`LoopDetector`].
pub(crate) enum LoopFrame {
    TreeEnv { id: TreeId, env_key: EnvFrameKey },
    SymbolEnv { sym: SymId, env_key: EnvFrameKey },
}

#[cfg(test)]
mod tests {
    use boxes::{BoxBuilder, BoxMatch, match_box};

    /// Runs `f` on a thread with the CLI's 512 MiB stack: a debug evaluator
    /// frame costs tens of KiB, more than a test thread holds at budget 64.
    fn on_big_stack<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
        std::thread::Builder::new()
            .stack_size(512 * 1024 * 1024)
            .spawn(f)
            .expect("spawn worker")
            .join()
            .expect("the worker should finish, not abort")
    }

    /// Evaluates `process` of `source` with an identity and structural budget
    /// of `max_depth`, as `eval_entrypoint_full` does with the default one.
    fn eval_process_with_budget(source: &str, max_depth: usize) -> Result<(), super::EvalError> {
        let source = source.to_owned();
        on_big_stack(move || eval_process_with_budget_here(&source, max_depth))
    }

    fn eval_process_with_budget_here(
        source: &str,
        max_depth: usize,
    ) -> Result<(), super::EvalError> {
        let parsed = parser::parse_program(source, "nonconstant_recursion.dsp");
        assert!(parsed.errors.is_empty(), "{source}: {:?}", parsed.errors);
        let mut arena = parsed.state.arena;
        let root = parsed.root.expect("a parsed program");
        let mut env = crate::Environment::empty();
        crate::definitions::bind_definitions(&mut arena, root, &mut env)?;
        let mut detector = super::LoopDetector::with_max_depth(max_depth);
        let entry = BoxBuilder::new(&mut arena).ident("process");
        let value = crate::eval_value(&mut arena, entry, &env, &mut detector)?;
        crate::a2sb_value(&mut arena, value, &mut detector)?;
        assert!(
            detector.numeric_dispatches.is_empty(),
            "every dispatch is popped"
        );
        Ok(())
    }

    /// The store every eval-cache and apply-memo key names stays alive for
    /// the pass: a key holds raw pointers, and a store freed meanwhile could
    /// hand its address to a new one whose layers would hit the old entries.
    /// The roots `a2sb` makes with `Environment::empty()` are such stores;
    /// here two roots are evaluated in turn with one detector, the first
    /// dropped before the second is made.
    #[test]
    fn a_store_named_by_a_memo_key_outlives_its_environment() {
        let parsed = parser::parse_program("g = 3;\nprocess = g + g : *(2);\n", "pinned.dsp");
        assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
        let mut arena = parsed.state.arena;
        let root = parsed.root.expect("a parsed program");
        let mut detector = super::LoopDetector::new();
        let mut stores = Vec::new();
        for _ in 0..2 {
            let mut env = crate::Environment::empty();
            crate::definitions::bind_definitions(&mut arena, root, &mut env)
                .expect("definitions bind");
            let entry = BoxBuilder::new(&mut arena).ident("process");
            crate::eval_value(&mut arena, entry, &env, &mut detector).expect("process evaluates");
            stores.push(std::rc::Rc::downgrade(&env.store));
        }
        assert!(
            stores.iter().all(|store| store.upgrade().is_some()),
            "a dropped root whose layers key cache entries is kept alive"
        );
        let named: std::collections::HashSet<_> = detector
            .eval_cache
            .keys()
            .map(|key| key.env_key)
            .chain(detector.apply_memo.keys().map(|key| key.env_key))
            .map(|key| (key.store_ptr, key.source_context_ptr))
            .collect();
        assert_eq!(named.len(), 2, "each root keys entries of its own");
        assert!(
            named
                .iter()
                .all(|store| detector.pinned_environments.contains_key(store))
        );
    }

    const CHAIN: &str = "chain(0) = _;\nchain(n) = chain(n-1) : *(0.5);\n";

    /// A recursion whose argument, compared with numbers, is a signal does
    /// not reach its base case; the error names the argument's position and
    /// the numbers, and keeps the outermost argument (#21).
    #[test]
    fn a_recursion_on_a_signal_compared_with_numbers_is_named() {
        for (source, position, numbers) in [
            (
                format!("{CHAIN}process = chain(hslider(\"order\", 3, 0, 8, 1));"),
                1,
                vec!["0"],
            ),
            // the shape of fi.bandpass: base cases 0 and 1, step 2
            (
                "bp(0) = _;\nbp(1) = *(0.5);\nbp(o) = bp(o-2) : *(0.25);\nprocess = bp(hslider(\"order\", 4, 1, 8, 1));".to_owned(),
                1,
                vec!["0", "1"],
            ),
            (
                format!("{CHAIN}smooth = *(0.001) : + ~ *(0.999);\nprocess = chain(hslider(\"order\", 3, 0, 8, 1) : smooth);"),
                1,
                vec!["0"],
            ),
            (
                format!("{CHAIN}process = chain(int(hslider(\"order\", 3, 0, 8, 1)));"),
                1,
                vec!["0"],
            ),
            (
                "g(x, 0) = x;\ng(x, n) = g(x*0.5, n-1);\nprocess = g(_, nentry(\"n\", 3, 0, 8, 1));".to_owned(),
                2,
                vec!["0"],
            ),
            (
                "even(0) = 1;\neven(n) = odd(n-1);\nodd(0) = 0;\nodd(n) = even(n-1);\nprocess = even(button(\"b\"));".to_owned(),
                1,
                vec!["0"],
            ),
            (format!("{CHAIN}process = _ <: \\(n).(chain(n));"), 1, vec!["0"]),
        ] {
            match eval_process_with_budget(&source, 64) {
                Err(super::EvalError::CaseArgumentNotConstant {
                    position: got_position,
                    patterns,
                    max_depth,
                    ..
                }) => {
                    assert_eq!(got_position, position, "{source}");
                    assert_eq!(patterns, numbers, "{source}");
                    assert_eq!(max_depth, 64, "{source}");
                }
                other => panic!("{source}: expected CaseArgumentNotConstant, got {other:?}"),
            }
        }
    }

    /// The reported argument is the one the caller passed, before the
    /// recursion rewrote it (`n - 1 - 1 ...`).
    #[test]
    fn the_outermost_argument_is_reported() {
        on_big_stack(the_outermost_argument_is_reported_here);
    }

    fn the_outermost_argument_is_reported_here() {
        let source = format!("{CHAIN}process = chain(hslider(\"order\", 3, 0, 8, 1));");
        let parsed = parser::parse_program(&source, "outermost.dsp");
        let mut arena = parsed.state.arena;
        let root = parsed.root.expect("a parsed program");
        let mut env = crate::Environment::empty();
        crate::definitions::bind_definitions(&mut arena, root, &mut env).unwrap();
        let mut detector = super::LoopDetector::with_max_depth(64);
        let entry = BoxBuilder::new(&mut arena).ident("process");
        let err = crate::eval_value(&mut arena, entry, &env, &mut detector)
            .and_then(|v| crate::a2sb_value(&mut arena, v, &mut detector))
            .expect_err("a recursion on a slider");
        let super::EvalError::CaseArgumentNotConstant { argument, .. } = err else {
            panic!("got {err:?}");
        };
        assert!(
            matches!(match_box(&arena, argument), BoxMatch::HSlider(..)),
            "the slider itself, not slider - 1 - 1 ..."
        );
    }

    /// Valid programs are not affected: a constant, a signal where no number
    /// is tested, a numeric pattern without recursion, and a finite recursion
    /// that descends on a number while a signal is also tested.
    #[test]
    fn valid_programs_still_evaluate() {
        for source in [
            format!("{CHAIN}process = chain(3);"),
            format!("{CHAIN}N = 2 + 1;\nprocess = chain(N);"),
            "g(x, 0) = x;\ng(x, n) = g(x*0.5, n-1);\nprocess = g(hslider(\"x\", 0.5, 0, 1, 0.01), 3);".to_owned(),
            "h(0) = 1;\nh(x) = x*2;\nprocess = h(hslider(\"x\", 0.5, 0, 1, 0.01));".to_owned(),
            "g(0, x) = x;\ng(n, 0) = 0;\ng(n, x) = g(n-1, x);\nprocess = g(3, hslider(\"x\", 0.5, 0, 1, 0.01));".to_owned(),
        ] {
            eval_process_with_budget(&source, 64).unwrap_or_else(|e| panic!("{source}: {e:?}"));
        }
    }

    /// A runaway recursion that progresses on a number, or has no numeric
    /// pattern, keeps the generic error, whatever its other arguments are.
    #[test]
    fn other_runaway_recursions_keep_the_generic_error() {
        for source in [
            // a real missing base case, on constants
            "f(0) = _;\nf(n) = f(n+1) : *(0.5);\nprocess = f(3);".to_owned(),
            // the recursion skips its base case
            "f(0) = _;\nf(n) = f(n-2) : *(0.5);\nprocess = f(3);".to_owned(),
            // descends on a number while a signal is tested against 0
            "g(0, x) = x;\ng(n, 0) = 0;\ng(n, x) = g(n+1, x) : *(0.999);\nprocess = g(3, hslider(\"x\", 0.5, 0, 1, 0.01));".to_owned(),
            // one dispatch on a signal, then a runaway recursion on constants
            "f(0) = _;\nf(n) = f(n+1) : *(0.999);\nh(0) = _;\nh(x) = f(3);\nprocess = h(hslider(\"x\", 0.5, 0, 1, 0.01));".to_owned(),
            // stopped by a run-time test: no numeric pattern
            "f(n) = select2(n > 0, _, f(n-1) : *(0.5));\nprocess = f(hslider(\"n\", 3, 0, 8, 1));".to_owned(),
        ] {
            match eval_process_with_budget(&source, 64) {
                Err(super::EvalError::RecursionDepthExceeded { .. }) => {}
                other => panic!("{source}: expected RecursionDepthExceeded, got {other:?}"),
            }
        }
    }

    /// An evaluation cycle names its definitions, closed by the first one
    /// (#22); a recursion through `~` is not a cycle.
    #[test]
    fn an_evaluation_cycle_names_its_definitions() {
        for (source, cycle) in [
            ("x = x;\nprocess = x;", vec!["x", "x"]),
            ("a = b;\nb = a;\nprocess = a;", vec!["a", "b", "a"]),
            (
                "a = b + 1;\nb = c * 2;\nc = a;\nprocess = a;",
                vec!["a", "b", "c", "a"],
            ),
            // the shape of the issue: `process` passed to a function
            (
                "fade(g) = *(g);\ncut = hslider(\"Cut\", 0, 0, 1, 0.01) : fade(process);\neffect = _ * (1 - cut);\nprocess = effect, cut;",
                vec!["process", "effect", "cut", "process"],
            ),
            (
                "process = f with { f = g + 1; g = f * 2; };",
                vec!["f", "g", "f"],
            ),
        ] {
            match eval_process_with_budget(source, 1024) {
                Err(err @ super::EvalError::LoopDetected { .. }) => {
                    let super::EvalError::LoopDetected { cycle: got, .. } = &err else {
                        unreachable!()
                    };
                    assert_eq!(got, &cycle, "{source}");
                    assert_eq!(
                        err.to_string(),
                        format!("endless evaluation cycle: {}", cycle.join(" → ")),
                        "{source}"
                    );
                }
                other => panic!("{source}: expected LoopDetected, got {other:?}"),
            }
        }
        eval_process_with_budget("process = + ~ *(0.5);", 1024).expect("a recursion through ~");
    }

    /// Folding a pattern argument costs what is new in it (WP2 of the
    /// runaway-recursion plan): `x` grows by one node per level and is
    /// compared with 0 at each level. With caches rebuilt at each fold this
    /// was quadratic, 35 s at 4 000 levels in release; it is now a fraction of
    /// a second. The budget below is two orders of magnitude above the linear
    /// cost of a debug build.
    #[test]
    fn folding_a_growing_argument_is_linear() {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .stack_size(512 * 1024 * 1024)
            .spawn(move || {
                let source = "g(0, x) = x;\ng(n, 0) = 0;\ng(n, x) = g(n-1, x-1);\nprocess = g(2000, hslider(\"x\", 0.5, 0, 1, 0.01));";
                let parsed = parser::parse_program(source, "linear_folding.dsp");
                let mut arena = parsed.state.arena;
                let root = parsed.root.expect("a parsed program");
                let mut env = crate::Environment::empty();
                crate::definitions::bind_definitions(&mut arena, root, &mut env).unwrap();
                // above the debug structural cap of 4 096: 2 000 levels take
                // about 8 000 frames
                let mut detector = super::LoopDetector::with_max_depth(1 << 16);
                detector.structural_max_depth = 1 << 16;
                let entry = BoxBuilder::new(&mut arena).ident("process");
                let result = crate::eval_value(&mut arena, entry, &env, &mut detector)
                    .and_then(|v| crate::a2sb_value(&mut arena, v, &mut detector));
                let _ = sender.send(result.map(|_| ()));
            })
            .expect("spawn worker");
        let evaluated = receiver
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("2 000 levels of folding a growing argument must finish within the budget");
        assert!(
            evaluated.is_ok(),
            "a finite recursion evaluates: {evaluated:?}"
        );
    }

    /// Rules that do not end on a slot are refused in a time linear in the
    /// depth budget. `3 : fact` leaves `fact` unapplied: `a2sb` lowers it by
    /// applying it to a slot, the argument grows by one node per level
    /// (`slot - 1 - 1...`) and never is a number. A slot was not a tree in
    /// normal form (`normal_form.rs`), so the argument was walked again at
    /// each level: 1 s at 4 000 levels in release, 68 s at the release budget
    /// of 32 768, past the 120 s of the command line with a second attempt.
    /// The budget below is that of the test above.
    #[test]
    fn rules_that_do_not_end_on_a_slot_are_refused_in_linear_time() {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .stack_size(512 * 1024 * 1024)
            .spawn(move || {
                let source = "fact(0) = 1;\nfact(n) = n * fact(n - 1);\nprocess = 3 : fact;";
                let parsed = parser::parse_program(source, "rules_on_a_slot.dsp");
                let mut arena = parsed.state.arena;
                let root = parsed.root.expect("a parsed program");
                let mut env = crate::Environment::empty();
                crate::definitions::bind_definitions(&mut arena, root, &mut env).unwrap();
                let mut detector = super::LoopDetector::with_max_depth(1 << 14);
                detector.structural_max_depth = 1 << 14;
                let entry = BoxBuilder::new(&mut arena).ident("process");
                let result = crate::eval_value(&mut arena, entry, &env, &mut detector)
                    .and_then(|v| crate::a2sb_value(&mut arena, v, &mut detector));
                let _ = sender.send(result.map(|_| ()));
            })
            .expect("spawn worker");
        let lowered = receiver
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("16 384 levels of rules applied to a slot must be refused within the budget");
        assert!(
            matches!(
                lowered,
                Err(super::EvalError::CaseArgumentNotConstant { .. })
            ),
            "the recursion is named: {lowered:?}"
        );
    }

    #[test]
    fn eval_nesting_trips_at_its_budget() {
        let mut detector = super::LoopDetector::with_nesting_max_depth(4);
        for _ in 0..4 {
            detector.enter_eval().unwrap();
        }
        assert!(matches!(
            detector.enter_eval(),
            Err(super::EvalError::RecursionDepthExceeded { max_depth: 4, .. })
        ));
        // the budget is separate from the call-stack one
        assert!(detector.call_stack.is_empty());
    }

    #[test]
    fn eval_nesting_leave_restores_the_budget() {
        let mut detector = super::LoopDetector::with_nesting_max_depth(2);
        detector.enter_eval().unwrap();
        detector.enter_eval().unwrap();
        assert!(detector.enter_eval().is_err());
        detector.leave_eval();
        detector.enter_eval().unwrap();
        detector.leave_eval();
        detector.leave_eval();
        detector.leave_eval(); // saturates at zero
        assert_eq!(detector.eval_depth, 0);
    }

    #[test]
    fn deep_stack_runs_on_a_small_thread() {
        // a recursion of forty thousand frames, each holding a kibibyte,
        // would overflow a 256 KiB thread; on the grown stack it completes
        fn descend(n: u32) -> u32 {
            let pad = [n; 256];
            if n == 0 {
                return pad[0];
            }
            super::on_deep_stack(|| descend(n - 1) + pad[(n % 256) as usize] % 2)
        }
        let depth = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(|| descend(40_000))
            .unwrap()
            .join()
            .unwrap();
        assert!(depth <= 40_000);
    }

    use super::*;

    #[test]
    fn structural_depth_uses_default_eval_budget() {
        let mut detector = LoopDetector::new();
        for _ in 0..DEFAULT_EVAL_MAX_DEPTH {
            detector.enter_structural().unwrap();
        }

        assert!(matches!(
            detector.enter_structural(),
            Err(EvalError::RecursionDepthExceeded {
                max_depth: DEFAULT_EVAL_MAX_DEPTH,
                ..
            })
        ));
    }

    #[test]
    fn structural_depth_clamps_explicitly_higher_eval_budget() {
        let mut detector = LoopDetector::with_max_depth(STRUCTURAL_HARD_MAX_DEPTH + 1);
        for _ in 0..STRUCTURAL_HARD_MAX_DEPTH {
            detector.enter_structural().unwrap();
        }

        assert!(matches!(
            detector.enter_structural(),
            Err(EvalError::RecursionDepthExceeded {
                max_depth: STRUCTURAL_HARD_MAX_DEPTH,
                ..
            })
        ));
    }

    /// The error of an exhausted guard: its context, and the diagnostic's
    /// notes, help and facts.
    fn exhausted(result: Result<(), EvalError>) -> (DepthContext, Vec<String>, String) {
        use diagnostics::ToDiagnostic;
        let error = result.expect_err("the guard runs out");
        let EvalError::RecursionDepthExceeded { context, .. } = error else {
            panic!("not a depth error: {error:?}");
        };
        let diagnostic = error.to_diagnostic();
        let notes = diagnostic.notes.iter().map(ToString::to_string).collect();
        let help = diagnostic.help.iter().map(ToString::to_string).collect();
        (context, notes, help)
    }

    /// Each guard names itself and the limit that ran out, with where it
    /// came from (W5 of the 2026-10-08 plan).
    #[test]
    fn an_exhausted_guard_names_itself_and_its_limit() {
        // Definitions, limit from the API.
        let mut arena = tlib::TreeArena::new();
        let env = crate::Environment::empty();
        let name = arena.intern_symbol("f");
        let mut detector = LoopDetector::with_max_depth(2);
        let mut result = Ok(());
        for i in 0..3 {
            let id = BoxBuilder::new(&mut arena).int(i);
            result = detector.enter_tree(id, env.frame_key(), name);
        }
        let (context, notes, help) = exhausted(result);
        assert_eq!(context.guard, DepthGuard::Definitions);
        assert_eq!(context.definitions.source, DepthLimitSource::Api);
        assert!(
            notes[0].contains("definitions applied inside one another more than 2"),
            "{notes:?}"
        );
        assert!(
            notes[1].contains("2 (FAUST_RS_DEFAULT_EVAL_MAX_DEPTH, set by the caller)"),
            "{notes:?}"
        );
        assert!(help.contains("missing base case"), "{help}");
        assert!(
            help.contains("`FAUST_RS_DEFAULT_EVAL_MAX_DEPTH=4`"),
            "{help}"
        );

        // Structural, bound by the definitions limit.
        let mut detector = LoopDetector::with_max_depth(2);
        detector.enter_structural().unwrap();
        detector.enter_structural().unwrap();
        let (context, notes, help) = exhausted(detector.enter_structural());
        assert_eq!(context.guard, DepthGuard::Structural);
        assert!(
            notes[1].contains("the smaller of the definitions limit 2"),
            "{notes:?}"
        );
        assert!(
            help.contains("`FAUST_RS_DEFAULT_EVAL_MAX_DEPTH=4`"),
            "{help}"
        );
        assert!(!help.contains("STRUCTURAL"), "{help}");

        // Structural, bound by the structural cap.
        let mut detector = LoopDetector::with_max_depth(10);
        detector.structural_max_depth = 3;
        for _ in 0..3 {
            detector.enter_structural().unwrap();
        }
        let (_, _, help) = exhausted(detector.enter_structural());
        assert!(
            help.contains("`FAUST_RS_STRUCTURAL_HARD_MAX_DEPTH=6`"),
            "{help}"
        );
        assert!(!help.contains("EVAL_MAX_DEPTH"), "{help}");

        // Structural, the two limits equal: both are named.
        let mut detector = LoopDetector::with_max_depth(3);
        detector.structural_max_depth = 3;
        for _ in 0..3 {
            detector.enter_structural().unwrap();
        }
        let (_, _, help) = exhausted(detector.enter_structural());
        assert!(
            help.contains(
                "`FAUST_RS_DEFAULT_EVAL_MAX_DEPTH=6` and `FAUST_RS_STRUCTURAL_HARD_MAX_DEPTH=6`"
            ),
            "{help}"
        );

        // Nesting.
        let mut detector = LoopDetector::with_nesting_max_depth(1);
        detector.enter_eval().unwrap();
        let (context, notes, help) = exhausted(detector.enter_eval());
        assert_eq!(context.guard, DepthGuard::Nesting);
        assert!(
            notes[0].contains("nested more than 1 evaluation levels deep"),
            "{notes:?}"
        );
        assert!(
            help.contains("`FAUST_RS_DEFAULT_EVAL_NESTING_DEPTH=2`"),
            "{help}"
        );
    }

    /// The default limits are attributed to the build profile.
    #[test]
    fn a_default_limit_names_the_build_profile() {
        let mut detector = LoopDetector::with_max_depth(1);
        detector.max_depth_source = DepthLimitSource::Default;
        detector.enter_structural().unwrap();
        let (_, notes, _) = exhausted(detector.enter_structural());
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        assert!(
            notes[1].contains(&format!("default of this {profile} build")),
            "{notes:?}"
        );
        assert_eq!(
            notes.iter().any(|n| n.starts_with("build: debug")),
            cfg!(debug_assertions),
            "{notes:?}"
        );
    }

    #[test]
    fn structural_depth_uses_detector_structural_budget() {
        let mut detector = LoopDetector::with_max_depth(10);
        detector.structural_max_depth = 3;

        for _ in 0..3 {
            detector.enter_structural().unwrap();
        }

        assert!(matches!(
            detector.enter_structural(),
            Err(EvalError::RecursionDepthExceeded { max_depth: 3, .. })
        ));
    }

    #[test]
    fn depth_limit_env_parser_accepts_positive_values() {
        assert_eq!(
            depth_limit_from_env_value(Some(OsStr::new(" 2048 ")), 64),
            DepthLimit {
                value: 2_048,
                source: DepthLimitSource::Environment,
            }
        );
    }

    #[test]
    fn depth_limit_env_parser_rejects_missing_zero_or_invalid_values() {
        let fallback = DepthLimit {
            value: 64,
            source: DepthLimitSource::Default,
        };
        assert_eq!(depth_limit_from_env_value(None, 64), fallback);
        assert_eq!(
            depth_limit_from_env_value(Some(OsStr::new("0")), 64),
            fallback
        );
        assert_eq!(
            depth_limit_from_env_value(Some(OsStr::new("-1")), 64),
            fallback
        );
        assert_eq!(
            depth_limit_from_env_value(Some(OsStr::new("not-a-depth")), 64),
            fallback
        );
    }
}
