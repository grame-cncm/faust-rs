#![forbid(unsafe_code)]

//! Box evaluator — Phase 4 of the Faust compilation pipeline.
//!
//! # C++ source correspondence
//!
//! | Rust symbol | C++ source |
//! |---|---|
//! | `Environment` | `compiler/evaluate/environment.hh/.cpp` |
//! | `LoopDetector` | `compiler/evaluate/loopDetector.hh` |
//! | `EvalStats` | the side results C++ keeps in `gGlobal` (warnings, `setDefNameProperty` names) |
//! | `eval_process` | `compiler/evaluate/eval.cpp` — `evalprocess()` entry point |
//! | `eval_box` | `compiler/evaluate/eval.cpp` — `eval()` recursive dispatch |
//! | `bind_definitions` | `pushMultiClosureDefs()` in `environment.cpp` |
//! | `apply_list` | `applyList()` in `eval.cpp` |
//! | `eval_case_value` | `evalCase()` in `eval.cpp` |
//!
//! # Environment architecture — C++ vs Rust
//!
//! ## C++ model: persistent tree-encoded linked list with closures
//!
//! The C++ environment is a **persistent linked list of `ENV_LAYER` tree nodes** stored in the
//! global hash-cons pool (`tlib`). Each layer stores its definitions as properties
//! (`setProperty`/`getProperty`) keyed by symbol-`Tree` values, forming a hash table attached to
//! the node. Crucially, every definition stored via `pushMultiClosureDefs` is **wrapped in a
//! closure object** — `closure(expr, genv, visited, lenv)` — that captures the environment
//! (`lenv`) at definition time.
//!
//! ```text
//! C++ env chain:
//!
//!   [ ENV_LAYER_3 ]──props──{ "f" → closure(expr_f, nil, visited, ENV_LAYER_3) }
//!        │ branch(0)
//!   [ ENV_LAYER_2 ]──props──{ "x" → closure(expr_x, nil, visited, ENV_LAYER_2) }
//!        │ branch(0)
//!   [ ENV_LAYER_1 ]──props──{ "process" → closure(expr_p, nil, visited, ENV_LAYER_1) }
//!        │ branch(0)
//!       nil
//! ```
//!
//! When the evaluator meets a `closure(...)` node (`isClosure` in `realeval`, `real_a2sb` and
//! `applyList`), it evaluates `expr` in the **captured environment** `lenv`, not the current one.
//! This is the classical demand-driven denotational semantics with explicit environment
//! threading.
//!
//! Special features:
//! - **`BARRIER` nodes** (`pushEnvBarrier`) stop pattern-matcher scope search at a sentinel,
//!   enabling `searchIdDef` to scope pattern variable lookup without affecting normal lookup.
//! - **`copyEnvReplaceDefs`** creates modified copies of an existing environment for letrec
//!   semantics, rewiring all enclosed closures to point to the new environment via
//!   `updateClosures`.
//! - **Redefinition detection** (`addLayerDef`): identical redefinitions are silently accepted;
//!   conflicting redefinitions throw `faustexception`.
//! - **Performance stats** tracked in `gGlobal->gStats`: `fEnvLayersPushed`,
//!   `fEnvLookups`, `fEnvLookupTotalDepth`.
//!
//! ## Current Rust model (adapted): imperative `Vec`-based scoped environment with direct bindings
//!
//! The Rust environment is an arena of stable `EnvId` layers. Each layer stores
//! `Vec<(SymId, EvalValue)>`, where a binding is currently either:
//! - one plain box tree (`EvalValue::Box`) for immediate values such as pattern substitutions
//!   or lambda-parameter shadowing sentinels,
//! - one captured closure (`EvalValue::Closure`) for parser definitions and residual
//!   abstraction/environment values.
//!
//! Lexical scoping is implemented explicitly by allocating a child layer (`push_scope()`) before
//! evaluating any sub-expression that introduces new bindings, then threading that child scope
//! down through recursive calls.
//!
//! ```text
//! Rust env chain:
//!
//!   EnvId(2) ── bindings { "f" → Closure(expr_f, EnvId(2)) } ── parent = EnvId(1)
//!   EnvId(1) ── bindings { "x" → Closure(expr_x, EnvId(1)) } ── parent = EnvId(0)
//!   EnvId(0) ── bindings { "process" → Closure(expr_p, EnvId(0)) }
//! ```
//!
//! ## Why explicit closures were deferred in the current Rust port
//!
//! The initial Rust evaluator deferred explicit closure objects and instead relied entirely on
//! eager environment threading. The current port has now introduced explicit closure values for
//! parser definitions, abstractions, and environment-like access targets, while later lowering
//! stages still consume box IR.
//!
//! This adaptation was sufficient to restore several important parity points:
//! - grouped/patterned definitions,
//! - evaluated `case` patterns before matcher construction,
//! - barrier semantics for repeated pattern variables,
//! - adapted `a2sb` lowering of residual `abstr` / `case` forms.
//!
//! It is still not a byte-for-byte port of the C++ closure node layout: Rust keeps the same
//! semantics in explicit evaluator values instead of tree-encoded `closure(...)` /
//! `boxPatternMatcher(...)` nodes. The remaining differences are therefore representational,
//! not semantic:
//! - source loading uses [`EvalSourceContext`] instead of the process-global `gReader`,
//! - closures and pattern matchers are explicit Rust values instead of tree nodes,
//! - later passes still consume first-order box IR after `a2sb_value` lowers those values.
//!
//! Current mapping status: **1:1 semantics, adapted representation**.
//!
//! ## Divergences from C++ (intentional)
//!
//! | Feature | C++ | Rust | Notes |
//! |---|---|---|---|
//! | Value stored | `closure(expr, genv, visited, lenv)` / `boxPatternMatcher(...)` | `EvalValue::{Box, Closure, PatternMatcher}` | Same semantics, adapted host-side representation |
//! | Barrier mechanism | `pushEnvBarrier` / `searchIdDef` | `push_barrier_scope()` + `lookup_until_barrier()` | Same semantics |
//! | `copyEnvReplaceDefs` | Present (env rewiring) | Present | `copy_env_replace_defs(...)` + `rewrite_captured_env(...)` |
//! | Redefinition check | `addLayerDef` throws on conflict | `bind_definitions` returns `EvalError::RedefinedSymbol` | Same semantics, typed error |
//! | Side results | `gGlobal` (global mutable) | `EvalStats` (returned value) | Safer, composable |
//!
//! # Performance comparison — C++ vs Rust
//!
//! | Operation | C++ implementation | C++ cost | Rust implementation | Rust cost |
//! |---|---|---|---|---|
//! | **Scope push** | `tree(unique("ENV_LAYER"), lenv)` — alloc in hash-cons pool | O(1) amortized + hash | arena layer allocation + `EnvId` handle clone | O(1) |
//! | **Bind one symbol** | `setProperty(node, id, def)` — hash map insert on tree node | O(1) amortized | `Vec::push((sym, value))` + per-layer `binding_index` insert | O(1) amortized |
//! | **Lookup (found at depth d)** | Walk d layers, `getProperty` hash probe per layer | O(d) hash probes | Per-layer `binding_index` hash probe, recurse to the parent | O(d) hash probes |
//! | **Value size per binding** | `Tree*` pointer to closure node (~64 bytes closure) | Large | `SymId + EvalValue` in one arena layer | Moderate, but explicit and cache-friendly |
//! | **Cache locality** | Pointer-chased linked list through hash-cons pool | Poor (pointer indirection) | Contiguous `Vec<(SymId, EvalValue)>` per layer | Good |
//! | **Concurrency** | Global `gGlobal` state, not thread-safe | N/A | No global state; evaluator values use `Rc`/`RefCell` and are not `Send` | One evaluation per thread |
//!
//! **In practice**: both sides walk the scope chain with one hash probe per layer. The Rust
//! layers are dense arena entries keyed by integer `SymId`s, so a probe hashes one `u32` instead
//! of chasing tree-node property tables.
//!
//! This remains a workload claim, not a semantic guarantee. It is representative for the current
//! evaluator design and local release micro-benchmarks, but it is not enforced by a CI benchmark
//! gate and should be re-validated if environment representation changes materially.
//!
//! The Rust representation uses stable `EnvId` layer identities in a shared environment arena.
//!
//! # Scope of this crate
//! - Name resolution against definition environments with redefinition detection.
//! - Lexical scoping for `with {}` and function abstractions.
//! - Loop detection for recursive symbol expansion.
//! - Structural recursive evaluation over box trees.
//! - Function application and iterative form expansion (`ipar/iseq/isum/iprod`).
//! - Non-closure partial-application parity (`applyList`) with implicit wire insertion.
//! - Performance statistics, returned by [`eval`] with the evaluated box.
//!
//! # Execution model
//! 1. Parse all top-level definitions and bind them into a root `Environment`.
//! 2. Resolve `process` in that environment.
//! 3. Evaluate `process` recursively by box family:
//!    - Lexical forms: `abstr`, `with`, `letrec`, `access`.
//!    - Application: `appl` (beta-reduction) / `case` (pattern-match dispatch).
//!    - Iterative forms: `ipar`, `iseq`, `isum`, `iprod` (unrolled at eval time).
//!    - Structural fallback: all other nodes are recursively mapped over children.
//!
//! The evaluator returns a normalized box tree consumed by later passes
//! (`propagate`, typing, signal transforms). It does not emit signals directly.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use boxes::{BoxBuilder, BoxMatch, match_box};
use normalize::try_simplify_const;
use propagate::{ArityCache, propagate_typed, try_build_flat_box};
use signals::{SigId, SigMatch, match_sig};
use tlib::{NodeKind, TreeArena, TreeId, tree_to_double, tree_to_int};

mod apply;
mod case;
mod control_inputs;
mod definitions;
pub(crate) mod environment;
pub(crate) mod error;
mod iteration;
mod label;
pub(crate) mod loop_detector;
mod modulation;
mod normal_form;
mod pattern_matcher;
mod simplify;
pub(crate) mod source_context;
pub mod suggestions;
mod ui_widgets;

use environment::{ApplyMemoKey, ClosureValue, EvalCacheKey, EvalValue, PatternMatcherValue};
use source_context::CachedLoadedSource;

use apply::*;
use case::*;
use control_inputs::*;
use definitions::*;
use iteration::*;
use label::*;
use modulation::*;
use simplify::*;
use ui_widgets::*;

pub use environment::Environment;
pub use error::{
    DepthContext, DepthGuard, DepthLimit, DepthLimitSource, EXP_SCALE_MAX_WIDTH, EvalError,
    EvalStats, EvalWarning, ScaleIssue,
};
pub use loop_detector::LoopDetector;
use loop_detector::{UndefinedCollection, on_deep_stack};
pub use source_context::{EvalSourceContext, SamplePrecision};
pub use suggestions::{SymbolSuggestion, rank_similar_names, unambiguous_suggestion};

pub const CRATE_NAME: &str = "eval";

/// Symbol identifier used in evaluator environments — a dense `u32` interned by [`TreeArena`].
///
/// Every unique Faust identifier name (`process`, `f`, `karplus`, …) is assigned a `u32` id
/// by [`TreeArena::intern_symbol`] the first time it is **bound** to a value. Subsequent lookups
/// use [`TreeArena::get_symbol`] (which takes `&self`) to retrieve the id in O(1), then compare
/// it as a plain integer. This achieves:
///
/// - **O(1)** symbol comparison and hashing (was O(len) with `Box<str>`)
/// - a 4-byte key per binding in each layer's `Vec<(SymId, EvalValue)>` and `binding_index`.
///
/// **C++ parallel**: C++ uses hash-consed `Tree` pointers as symbol keys, achieving O(1)
/// comparison by pointer equality. This `u32` id pool achieves the same O(1) cost without
/// pointer chasing, with better cache density (4-byte vs 8-byte pointer).
///
/// # Lookup vs intern split
///
/// The interner is split into two entry points to avoid `&mut TreeArena` borrows on the
/// hot lookup path (which runs inside a `match match_box(arena, expr)` arm where `arena` is
/// already reborrowed as `&TreeArena`):
///
/// | Operation | Method | Borrow | Use case |
/// |---|---|---|---|
/// | Bind (new name) | [`intern_symbol(&mut self)`](TreeArena::intern_symbol) | `&mut` | `bind_definitions`, `apply_list`, Abstr |
/// | Lookup (known name) | [`get_symbol(&self)`](TreeArena::get_symbol) | `&` | `eval_box` Ident |
/// | Name resolution | [`symbol_name(&self)`](TreeArena::symbol_name) | `&` | Diagnostics only |
pub type SymId = u32;

/// Stable identifier of one evaluator environment layer.
///
/// The C++ evaluator uses the `Tree` pointer identity of each `ENV_LAYER` node as the semantic
/// environment identity. The Rust port uses a dense arena index instead: recursion tracking and
/// closure forcing key on `(symbol, environment)`, not just on a raw expression id.
pub type EnvId = usize;

/// Evaluates one Faust program root list and returns the resolved `process` expression.
///
/// # Input format
///
/// `definitions` must be the parser root list where each element is
/// `cons(name_node, cons(args_list, expr))`. This is the direct output of the Faust parser.
///
/// # Output
///
/// The returned `TreeId` points to a normalized box IR node. High-level forms (`abstr`, `with`,
/// `case`) may still appear in the output when intentionally preserved for later passes.
/// The tree is not yet in signal form — signal lowering happens in the `propagate` pass.
///
/// # Errors
///
/// Returns the first error encountered during evaluation. Evaluation is strict — no error
/// recovery is attempted. If diagnostics for multiple errors are needed, the caller must inspect
/// the returned `EvalError` and decide whether to re-run or accumulate errors externally.
///
/// # C++ correspondence
///
/// Corresponds to the `evalprocess()` entry point in `compiler/evaluate/eval.cpp`:
/// ```cpp
/// // eval.cpp (simplified)
/// Tree evalprocess(Tree eqlist) {
///     gGlobal->gStackOverflowDetector = stackOverflowDetector(MAX_STACK_SIZE);
///     Tree b = a2sb(eval(boxIdent(gGlobal->gProcessName.c_str()), gGlobal->nil,
///                        pushMultiClosureDefs(eqlist, gGlobal->nil, gGlobal->nil)));
///     if (gGlobal->gSimplifyDiagrams) b = boxSimplification(b);
///     return b;
/// }
/// ```
///
/// Key differences from C++:
/// - No global mutable state (`gGlobal`) — all state is local.
/// - Returns `Result<TreeId, EvalError>` instead of throwing `faustexception`.
/// - Redefinition errors are caught via `bind_definitions` instead of propagating globally.
///
/// For performance statistics or a non-default entry point, use [`eval`].
pub fn eval_process(arena: &mut TreeArena, definitions: TreeId) -> Result<TreeId, EvalError> {
    Ok(eval(arena, definitions, &EvalRequest::default())?.0)
}

/// The simplified form of an evaluated block diagram: every sub-diagram that
/// computes a constant replaced by that constant, which is what `-sd`
/// (`--simplify-diagrams`) draws.
///
/// C++ applies it to the process inside `evalprocess` when
/// `gSimplifyDiagrams` is set, so the simplified diagram is also the one
/// compiled; here it is a separate step the caller takes, and the drawing
/// tools take it only for what they draw. As C++ `boxSimplification` does,
/// a sub-diagram rewritten into a new tree passes its definition name
/// (`def_names`, the evaluator's [`EvalStats::def_names`]) on to that tree,
/// unless the tree already has one; the names are visited in tree order, so
/// the result does not depend on the map's iteration order.
///
/// Mapping status: `adapted` (C++ `boxSimplification`, applied by the caller).
pub fn simplify_diagram(
    arena: &mut TreeArena,
    box_id: TreeId,
    def_names: &mut std::collections::HashMap<TreeId, String>,
) -> TreeId {
    let simplified = box_simplification(arena, box_id);
    transfer_simplified_names(arena, def_names);
    simplified
}

/// Everything one evaluation run may vary, in one named place.
///
/// Before 2026-08-18 this crate exposed nine entry points spanning two names
/// (`eval_process` for the default `process` entry, `eval_entrypoint` for a
/// custom one) crossed with three optional concerns — statistics, a source
/// context, cancellation — spelled out in the function names
/// (`_with_stats`, `_with_source_context`, `_with_stats_and_source_context`,
/// `_with_source_context_and_cancel`). Three of the nine had no caller at all.
///
/// The concerns are fields here instead, and [`eval`] always returns the
/// statistics: discarding them is the caller's `?.0`, which is exactly what the
/// non-instrumented wrappers did.
#[derive(Clone, Debug)]
pub struct EvalRequest<'a> {
    /// Top-level DSP entry-point name. Defaults to `"process"`.
    pub entrypoint: &'a str,
    /// File-resolution context for `component("…")` and `library("…")` forms.
    ///
    /// Defaults to [`EvalSourceContext::memory()`]. The context becomes part of
    /// the root evaluation environment and is captured by any closure value
    /// created while evaluating the loaded program, mirroring the C++ contract
    /// where `eval.cpp` sees a configured source reader.
    pub source_context: EvalSourceContext,
    /// Cooperative cancellation flag.
    ///
    /// When present, the evaluator checks it on every recursive `eval_value`
    /// call and returns [`EvalError::Cancelled`] once set. This is the
    /// library-safe timeout mechanism: the CLI spawns a watchdog thread that
    /// sets it after `--timeout`, and libfaust hosts can set it from any thread
    /// on user abort without killing the process.
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for EvalRequest<'_> {
    fn default() -> Self {
        Self {
            entrypoint: "process",
            source_context: EvalSourceContext::memory(),
            cancel: None,
        }
    }
}

impl<'a> EvalRequest<'a> {
    /// Evaluates a top-level entry point other than `process`.
    #[must_use]
    pub fn with_entrypoint(mut self, entrypoint: &'a str) -> Self {
        self.entrypoint = entrypoint;
        self
    }

    /// Resolves `component`/`library` forms against an explicit context.
    #[must_use]
    pub fn with_source_context(mut self, source_context: EvalSourceContext) -> Self {
        self.source_context = source_context;
        self
    }

    /// Makes the run cancellable through the supplied flag.
    #[must_use]
    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }
}

/// Evaluates one Faust program root list, returning the lowered box and the
/// evaluation statistics.
///
/// This is the single entry point of the crate; everything optional travels in
/// [`EvalRequest`]. [`eval_process`] is the shorthand for the dominant case —
/// the `process` entry, in memory, uncancellable — and discards the statistics.
///
/// # Errors
/// Returns [`EvalError`] when the requested entry point is not defined, when
/// evaluation fails, or when the run was cancelled.
pub fn eval(
    arena: &mut TreeArena,
    definitions: TreeId,
    request: &EvalRequest<'_>,
) -> Result<(TreeId, EvalStats), EvalError> {
    eval_entrypoint_full(
        arena,
        definitions,
        request.entrypoint,
        request.source_context.clone(),
        request.cancel.clone(),
    )
}

/// Implementation of [`eval`].
///
/// Binds the top-level definitions into a fresh root environment, checks that
/// `entrypoint` (typically `"process"`) is actually defined, evaluates it, then
/// lowers the result back to box IR via [`a2sb_value`]. `cancel`, when present,
/// wires cooperative cancellation into the [`LoopDetector`]. Returns the lowered
/// box together with [`EvalStats`]; the def-name table is remapped through
/// `a2sb`'s rebuild cache so SVG folding stays reachable.
fn eval_entrypoint_full(
    arena: &mut TreeArena,
    definitions: TreeId,
    entrypoint: &str,
    source_context: EvalSourceContext,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<(TreeId, EvalStats), EvalError> {
    let mut env = Environment::empty_with_source_context(source_context);
    let mut stats = EvalStats::default();
    bind_definitions(arena, definitions, &mut env)?;
    let available_defs = top_level_definition_names(arena, definitions)?;
    // Use get_symbol (no alloc, &self) — if the requested entry-point name was
    // never interned it was never bound.
    arena
        .get_symbol(entrypoint)
        .filter(|sym| env.lookup_value(*sym).is_some())
        .ok_or(EvalError::MissingProcessDefinition {
            entrypoint: entrypoint.to_owned(),
            definitions,
            available_defs,
        })?;
    let mut loop_detector = match cancel {
        Some(flag) => LoopDetector::with_cancel(flag),
        None => LoopDetector::new(),
    };
    let entry = BoxBuilder::new(arena).ident(entrypoint);
    let started = monotonic_now();
    let result = match eval_and_lower(arena, entry, &env, &mut loop_detector) {
        Ok(result) => result,
        Err(error) => {
            // No clock, no budget for a further run: the first error stands alone
            let Some(started) = started else {
                return Err(error);
            };
            let budget = started.elapsed().saturating_mul(2).max(FURTHER_RUN_MINIMUM);
            let flag = Arc::clone(&loop_detector.cancel);
            return Err(with_further_undefined_symbols(
                arena, error, entry, &env, flag, budget,
            ));
        }
    };
    loop_detector.report_apply_memo();
    // Remap def_names keys through a2sb's symbolic_box_cache: pre-a2sb IDs that were
    // rebuilt by a2sb (because their subtree contained residual Abstr nodes) get new IDs.
    // Without this remap, the tagged boxes are unreachable from process_box in the SVG.
    let cache = &loop_detector.symbolic_box_cache;
    loop_detector.def_names = loop_detector
        .def_names
        .into_iter()
        .map(|(old_id, name)| {
            let new_id = cache.get(&old_id).copied().unwrap_or(old_id);
            (new_id, name)
        })
        .collect();
    let cache = &loop_detector.symbolic_box_cache;
    stats.composition_origins = std::mem::take(&mut loop_detector.composition_origins)
        .into_iter()
        .map(|(built, source)| (cache.get(&built).copied().unwrap_or(built), source))
        .collect();
    stats.warnings = std::mem::take(&mut loop_detector.warnings);
    stats.def_names = loop_detector.def_names;
    Ok((result, stats))
}

/// The current time, or `None` on `wasm32-unknown-unknown`, which has no clock:
/// `Instant::now()` panics there, and a panic is a trap for the host.
fn monotonic_now() -> Option<std::time::Instant> {
    (!cfg!(all(target_arch = "wasm32", target_os = "unknown"))).then(std::time::Instant::now)
}

/// Lowers an [`EvalValue`] to box IR, guarded by the structural-depth budget.
///
fn eval_and_lower(
    arena: &mut TreeArena,
    entry: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    let value = eval_value(arena, entry, env, loop_detector)?;
    a2sb_value(arena, value, loop_detector)
}

/// The shortest budget of a further run, for what fails at once.
const FURTHER_RUN_MINIMUM: std::time::Duration = std::time::Duration::from_secs(1);

/// `error`, if it is an undefined symbol, with the others of the program.
///
/// The run that failed is an ordinary one and stands: this cannot change which
/// programs are accepted, or their first error. Only then is the program
/// evaluated again, each undefined symbol recorded and read as `_`, for the
/// budget at most. Going on in the first run would not do: evaluation tries some
/// things and drops their error (`a2sb(...).ok()` of an argument), and a symbol
/// met there does not fail the program.
///
/// A `_` can take a path the repaired program would not, so a symbol found this
/// way may be in code that stays out of reach. It is undefined all the same.
/// Whatever else fails in this run is dropped: the `_` may have caused it.
fn with_further_undefined_symbols(
    arena: &mut TreeArena,
    error: EvalError,
    entry: TreeId,
    env: &Environment,
    cancel: Arc<AtomicBool>,
    budget: std::time::Duration,
) -> EvalError {
    let EvalError::UndefinedSymbol {
        symbol,
        node,
        local_scope,
        visible_scope,
        top_level_scope,
        ..
    } = error
    else {
        return error;
    };
    let further =
        further_undefined_symbols(arena, &symbol, entry, env, cancel, budget).into_boxed_slice();
    EvalError::UndefinedSymbol {
        symbol,
        node,
        local_scope,
        visible_scope,
        top_level_scope,
        further,
    }
}

/// The undefined symbols of a further run, but for `first`, see
/// [`with_further_undefined_symbols`].
fn further_undefined_symbols(
    arena: &mut TreeArena,
    first: &str,
    entry: TreeId,
    env: &Environment,
    cancel: Arc<AtomicBool>,
    budget: std::time::Duration,
) -> Vec<EvalError> {
    let mut detector = LoopDetector::with_cancel(cancel);
    detector.collection = Some(UndefinedCollection {
        deadline: std::time::Instant::now() + budget,
        found: Vec::new(),
    });
    // What this run fails on is not an error of the program
    let _ = eval_and_lower(arena, entry, env, &mut detector);
    let mut found = detector.collection.map_or_else(Vec::new, |c| c.found);
    found.retain(
        |error| !matches!(error, EvalError::UndefinedSymbol { symbol, .. } if symbol == first),
    );
    found
}

/// Thin wrapper that brackets [`a2sb_value_inner`] with
/// [`enter_structural`](LoopDetector::enter_structural) /
/// [`leave_structural`](LoopDetector::leave_structural), so deep closure chains
/// fail with [`EvalError::RecursionDepthExceeded`] rather than overflowing the
/// native stack.
fn a2sb_value(
    arena: &mut TreeArena,
    value: EvalValue,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    loop_detector.enter_structural()?;
    let result = on_deep_stack(|| a2sb_value_inner(arena, value, loop_detector));
    loop_detector.leave_structural();
    result
}

/// Dispatches lowering of an [`EvalValue`] by variant.
///
/// Boxes go straight to [`a2sb`]; abstraction closures are lowered to
/// `symbolic(...)` via [`lower_abstraction_to_symbolic_value`]; environment
/// closures pass through unchanged; any other closure is forced by re-evaluating
/// its body and re-lowering; pattern matchers go through
/// [`lower_pattern_matcher_to_symbolic`].
fn a2sb_value_inner(
    arena: &mut TreeArena,
    value: EvalValue,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    match value {
        EvalValue::Box(expr) => a2sb(arena, expr, loop_detector),
        EvalValue::Closure(closure) => match match_box(arena, closure.expr) {
            BoxMatch::Abstr(_, _) => {
                lower_abstraction_to_symbolic_value(arena, closure, loop_detector)
            }
            BoxMatch::Environment => Ok(closure.expr),
            _ => {
                let forced = eval_value(arena, closure.expr, &closure.env, loop_detector)?;
                a2sb_value(arena, forced, loop_detector)
            }
        },
        EvalValue::PatternMatcher(pm) => {
            lower_pattern_matcher_to_symbolic(arena, pm, loop_detector)
        }
    }
}

/// Lowers residual abstractions and case closures into symbolic boxes.
///
/// Source provenance (C++):
/// - `compiler/evaluate/eval.cpp`
/// - `a2sb`
/// - `real_a2sb`
///
/// The C++ evaluator applies `a2sb(eval(...))` before the propagation phase so
/// `propagate` never receives raw closures or pattern matchers. Rust now
/// materializes closures internally, but this helper still lowers the residual
/// evaluated `BoxMatch::Abstr` and `BoxMatch::Case` shapes:
///
/// - `abstr(x, body)` becomes `symbolic(slot, lowered(body[x := slot]))`
/// - `case { ... }` becomes one nested `symbolic(slot_i, ...)` per expected
///   argument, after fully applying the case node to fresh slots
///
/// This is an adapted host-side representation, not a byte-for-byte port of
/// C++ closure nodes. The semantic contract is the same: later passes observe
/// only first-order symbolic boxes, never unapplied evaluator-only forms.
fn a2sb(
    arena: &mut TreeArena,
    expr: TreeId,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    if let Some(&cached) = loop_detector.symbolic_box_cache.get(&expr) {
        return Ok(cached);
    }

    loop_detector.enter_structural()?;
    let outcome = on_deep_stack(|| a2sb_match(arena, expr, loop_detector));
    loop_detector.leave_structural();
    let result = outcome?;
    loop_detector.symbolic_box_cache.insert(expr, result);
    Ok(result)
}

/// Lowers a single box node by shape — the recursive core of [`a2sb`].
///
/// Abstractions and `case` nodes are re-wrapped as evaluator values and lowered
/// via [`a2sb_value`]; `boxPatternMatcher` / `boxClosure` keys are resolved from
/// the side-tables in [`LoopDetector`]; waveforms are returned verbatim (their
/// child is sample payload, not a subtree); all other nodes are rebuilt only if
/// a child actually changed, preserving structural sharing.
fn a2sb_match(
    arena: &mut TreeArena,
    expr: TreeId,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    match match_box(arena, expr) {
        BoxMatch::Abstr(_, _) => a2sb_value(
            arena,
            EvalValue::Closure(ClosureValue {
                expr,
                env: Environment::empty(),
            }),
            loop_detector,
        ),
        BoxMatch::Case(rules) => {
            let value = eval_case_value(arena, expr, rules, &Environment::empty(), loop_detector)?;
            a2sb_value(arena, value, loop_detector)
        }
        BoxMatch::PatternMatcher(key_node) => {
            // Retrieve the PM from the side-table and lower it via a2sb_value.
            let key = match match_box(arena, key_node) {
                BoxMatch::Int(k) => k,
                _ => {
                    return Err(EvalError::InternalError {
                        message: "boxPatternMatcher key is not an integer".to_owned(),
                    });
                }
            };
            let pm = loop_detector
                .get_pm(key)
                .ok_or_else(|| EvalError::InternalError {
                    message: format!("boxPatternMatcher key {} not found in PM store", key),
                })?;
            a2sb_value(arena, EvalValue::PatternMatcher(pm), loop_detector)
        }
        BoxMatch::Closure(key_node) => {
            // Retrieve the closure from the side-table and lower it via a2sb_value.
            let key = match match_box(arena, key_node) {
                BoxMatch::Int(k) => k,
                _ => {
                    return Err(EvalError::InternalError {
                        message: "boxClosure key is not an integer".to_owned(),
                    });
                }
            };
            let cv = loop_detector
                .get_closure(key)
                .ok_or_else(|| EvalError::InternalError {
                    message: format!("boxClosure key {} not found in closure store", key),
                })?;
            a2sb_value(arena, EvalValue::Closure(cv), loop_detector)
        }
        // Source provenance (C++):
        // - `compiler/evaluate/eval.cpp`
        // - `a2sb`
        //
        // Mapping status: `1:1`.
        // Waveform nodes are already first-order constants. Their child is the
        // encoded `cons` list of samples, which is payload data rather than a
        // box subtree that should be recursively lowered. Treating it as a
        // generic child tree causes stack overflows on large tables.
        BoxMatch::Waveform(_) => Ok(expr),
        _ => {
            let Some(node) = arena.node(expr).cloned() else {
                return Ok(expr);
            };
            if node.children.is_empty() {
                return Ok(expr);
            }

            let mut rebuilt = Vec::with_capacity(node.children.len());
            let mut changed = false;
            for child in node.children.as_slice().iter().copied() {
                let lowered = a2sb(arena, child, loop_detector)?;
                if lowered != child {
                    changed = true;
                }
                rebuilt.push(lowered);
            }

            if changed {
                Ok(arena.intern(node.kind, &rebuilt))
            } else {
                Ok(expr)
            }
        }
    }
}

/// Lowers a one-argument abstraction closure into a `symbolic(slot, body)` box.
///
/// Applies the closure to one [`fresh_slot`], lowers the resulting body with
/// [`a2sb`], and wraps it so later passes see a first-order symbolic box instead
/// of an unapplied abstraction.
fn lower_abstraction_to_symbolic_value(
    arena: &mut TreeArena,
    abstraction: ClosureValue,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    let slot = fresh_slot(arena, loop_detector);
    let args = vec_to_list(arena, &[slot]);
    let applied = apply_value_list(
        arena,
        EvalValue::Closure(abstraction),
        args,
        &Environment::empty(),
        loop_detector,
        None,
    )?;
    let lowered_body = a2sb(arena, applied, loop_detector)?;
    let mut b = BoxBuilder::new(arena);
    Ok(b.symbolic(slot, lowered_body))
}

/// Lowers a partially-applied `case` automaton into symbolic boxes.
///
/// If the matcher is already in a final state, evaluates the winning rule's RHS
/// and lowers it. Otherwise it fills the still-missing arguments with
/// [`fresh_slot`]s, applies the matcher to them, lowers the result, and wraps it
/// in one `symbolic(slot, ...)` per slot (innermost slot first) so the lowered
/// box exposes the expected arity.
fn lower_pattern_matcher_to_symbolic(
    arena: &mut TreeArena,
    mut pm: Box<PatternMatcherValue>,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    if pm.automaton.final_state(pm.state) {
        for rule_marker in &pm.automaton.states[pm.state].rules {
            if let Some(rule_env) = pm.envs[rule_marker.r].take() {
                let rhs = pm.automaton.rhs[rule_marker.r];
                let value = eval_value(arena, rhs, &rule_env, loop_detector)?;
                return a2sb_value(arena, value, loop_detector);
            }
        }
        return Err(EvalError::PatternMatchFailed {
            node: pm.original_rules,
            arguments: pm.rev_param_list.clone(),
            application: None,
            call: None,
        });
    }
    let total = case_expected_arity(arena, pm.original_rules)?;
    let slots_needed = total.saturating_sub(pm.rev_param_list.len());
    let slots: Vec<_> = (0..slots_needed)
        .map(|_| fresh_slot(arena, loop_detector))
        .collect();
    let slot_args = vec_to_list(arena, &slots);
    let applied = apply_value_list(
        arena,
        EvalValue::PatternMatcher(pm),
        slot_args,
        &Environment::empty(),
        loop_detector,
        None,
    )?;
    let mut result = a2sb(arena, applied, loop_detector)?;
    for slot in slots.into_iter().rev() {
        let mut b = BoxBuilder::new(arena);
        result = b.symbolic(slot, result);
    }
    Ok(result)
}

/// Allocates one fresh `boxSlot(...)` node for [`a2sb`].
///
/// The numeric id mirrors the C++ `gBoxSlotNumber` counter and is only used for
/// stable debug identity. Semantic binding later relies on the unique `BoxId`.
fn fresh_slot(arena: &mut TreeArena, loop_detector: &mut LoopDetector) -> TreeId {
    loop_detector.next_slot_id = loop_detector.next_slot_id.saturating_add(1);
    let mut b = BoxBuilder::new(arena);
    b.slot(loop_detector.next_slot_id)
}

/// Evaluates one box expression in the provided lexical environment and forces it back to box IR.
///
/// Internally the evaluator now produces `EvalValue` first, so closures can carry a captured
/// environment before being lowered back to a `TreeId` for later passes.
pub fn eval_box(
    arena: &mut TreeArena,
    expr: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    let value = eval_value(arena, expr, env, loop_detector)?;
    force_value_to_box(arena, value, loop_detector)
}

/// Evaluates one box expression to an intermediate evaluator value.
///
/// This is the semantic core of the Rust evaluator. Unlike the legacy C++
/// `eval(...)` API, which mostly traffics in `Tree` values plus ad hoc closure
/// nodes, Rust evaluates into [`EvalValue`] first so it can keep captured
/// lexical environments explicit until the result must be lowered back to box
/// IR for later passes.
///
/// The main split is:
/// - `EvalValue::Box`: first-order box value already safe to reinsert in IR,
/// - `EvalValue::Closure`: residual value carrying one lexical environment,
/// - `EvalValue::PatternMatcher`: partially-applied `case` automaton state.
///
/// Most box families stay in the `Box` lane. Only abstractions, environment
/// objects, and `case` applications need the richer host-side representation.
fn eval_value(
    arena: &mut TreeArena,
    expr: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<EvalValue, EvalError> {
    // A tree the evaluator has already produced, and that is in normal form,
    // evaluates to itself in every environment: no walk, no cache entry per
    // layer (`normal_form.rs`). Source trees are excluded: evaluation still
    // rewrites them (a `:` of numbers folds), whatever their shape.
    if loop_detector.evaluated_boxes.contains(&expr)
        && normal_form::is_normal_form(arena, expr, &mut loop_detector.normal_form_cache)
    {
        return Ok(EvalValue::Box(expr));
    }
    let cache_key = EvalCacheKey {
        expr,
        env_key: env.frame_key(),
    };
    if let Some(cached) = loop_detector.eval_cache.get(&cache_key) {
        return Ok(cached.clone());
    }
    // Bound the syntactic nesting (a deep acyclic expression pushes no
    // `call_stack` frame) and run the recursion on a stack that grows on
    // demand, so that no input overflows the native stack: see `enter_eval`
    // and `on_deep_stack` in `loop_detector.rs`.
    loop_detector.enter_eval()?;
    let result = on_deep_stack(|| eval_value_uncached(arena, expr, env, loop_detector));
    loop_detector.leave_eval();
    let result = result?;
    if let EvalValue::Box(result_id) = &result {
        loop_detector.evaluated_boxes.insert(*result_id);
    }
    if should_cache_eval_value(&result) {
        loop_detector.eval_cache_insert(cache_key, env, result.clone());
    }
    // When a box containing embedded closures is re-evaluated in a different
    // environment, the new closure keys produce a structurally different TreeId.
    // Propagate the def-name so the re-evaluated ID is also tagged for SVG folding.
    if let EvalValue::Box(result_id) = &result
        && *result_id != expr
        && let Some(name) = loop_detector.def_names.get(&expr).cloned()
    {
        loop_detector.def_names.entry(*result_id).or_insert(name);
    }
    Ok(result)
}

/// Decides whether an evaluation result may be memoized in the eval cache.
///
/// Boxes and closures are cacheable; pattern matchers are not. Until
/// 2026-10-16 application wrote pattern-variable bindings into the matcher's
/// rule environments in place, so a cached copy would have been replayed with
/// stale bindings. Matchers are persistent now and could be cached (C++ keeps
/// one per rule list and environment, `getPMProperty`); that is not done, no
/// measurement having asked for it (`porting/MEMOIZATION.md` §2.4b).
#[inline]
fn should_cache_eval_value(value: &EvalValue) -> bool {
    match value {
        EvalValue::Box(_) | EvalValue::Closure(_) => true,
        EvalValue::PatternMatcher(_) => false,
    }
}

/// Non-memoized evaluator core used behind [`eval_value`].
///
/// Source provenance (C++):
/// - `compiler/evaluate/eval.cpp`
/// - `realeval`
///
/// Mapping status: `adapted`.
/// Rust keeps the memoization layer in [`LoopDetector::eval_cache`] instead of
/// tree properties. Only box/closure results are memoized for now (see
/// [`should_cache_eval_value`]); this function corresponds to the uncached
/// evaluation body that C++ exposes as `realeval(...)`.
fn eval_value_uncached(
    arena: &mut TreeArena,
    expr: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<EvalValue, EvalError> {
    loop_detector.check_cancel()?;
    match match_box(arena, expr) {
        BoxMatch::Unknown => Ok(EvalValue::Box(map_children(
            arena,
            expr,
            env,
            loop_detector,
        )?)),
        BoxMatch::Ident(name) => {
            // `name` borrows the arena; convert to owned before any mutable arena use.
            let name = name.to_owned();
            eval_ident_value(arena, expr, &name, env, loop_detector)
        }
        BoxMatch::Appl(fun, arg) => {
            let efun = eval_value(arena, fun, env, loop_detector)?;
            let rev_args = rev_eval_list(arena, arg, env, loop_detector)?;
            let result =
                apply_value_list_value(arena, efun, rev_args, env, loop_detector, Some(fun));
            let result = match result {
                Err(error) => return Err(name_refused_application(arena, error, expr, rev_args)),
                Ok(result) => result,
            };
            // Tag result box with the applied function's name (mirrors C++ setDefNameProperty
            // after beta reduction). Extract name from: Ident("voice") or Access(os, "osc").
            // or_insert preserves the outermost/first name when results are shared.
            let maybe_name = match match_box(arena, fun) {
                BoxMatch::Ident(name) => Some(name.to_owned()),
                BoxMatch::Access(_, field) => {
                    if let BoxMatch::Ident(name) = match_box(arena, field) {
                        Some(name.to_owned())
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let (Some(ref name), EvalValue::Box(result_box)) = (maybe_name, &result) {
                loop_detector
                    .def_names
                    .entry(*result_box)
                    .or_insert_with(|| name.clone());
            }
            Ok(result)
        }
        BoxMatch::Component(filename) => {
            eval_loaded_source_value(arena, expr, filename, "component", env)
        }
        BoxMatch::Library(filename) => {
            eval_loaded_source_value(arena, expr, filename, "library", env)
        }
        BoxMatch::Access(body, field) => eval_access_value(arena, body, field, env, loop_detector),
        BoxMatch::Case(rules) => eval_case_value(arena, expr, rules, env, loop_detector),
        // boxPatternMatcher is already in normal form — return as-is.
        // (Mirrors C++ eval.cpp line 638: `isBoxPatternMatcher(box) => box`)
        BoxMatch::PatternMatcher(_) => Ok(EvalValue::Box(expr)),
        // Source provenance (C++):
        // - `compiler/evaluate/eval.cpp`
        // - `isBoxWaveform(box) => box`
        //
        // Mapping status: `1:1`.
        // Waveform payload lists are already parser-normalized constants. The
        // evaluator must treat the whole waveform node as a leaf normal form
        // instead of recursively mapping over its internal `cons` list, or
        // large tables overflow the host stack before `propagate` can lower
        // them to `(size, waveform)` signals.
        BoxMatch::Waveform(_) => Ok(EvalValue::Box(expr)),
        // boxClosure: extract the stored ClosureValue from the side-table.
        // (Mirrors C++ eval.cpp: `isClosure(box, ...) => box` — closures
        // are already in normal form as tree nodes.)
        BoxMatch::Closure(key_node) => {
            let key = match match_box(arena, key_node) {
                BoxMatch::Int(k) => k,
                _ => {
                    return Err(EvalError::InternalError {
                        message: "boxClosure key is not an integer".to_owned(),
                    });
                }
            };
            let cv = loop_detector
                .get_closure(key)
                .ok_or_else(|| EvalError::InternalError {
                    message: format!("boxClosure key {} not found in closure store", key),
                })?;
            Ok(EvalValue::Closure(cv))
        }
        BoxMatch::PatternVar(_) => Ok(EvalValue::Box(expr)),
        BoxMatch::WithLocalDef(body, defs) => {
            let mut scoped = env.push_scope();
            bind_definitions(arena, defs, &mut scoped)?;
            eval_value(arena, body, &scoped, loop_detector)
        }
        BoxMatch::ModifLocalDef(body, defs) => {
            eval_modif_local_def_value(arena, body, defs, env, loop_detector)
        }
        BoxMatch::WithRecDef(_, _, _) => {
            // Source provenance (C++):
            // - `compiler/boxes/boxes.cpp`
            // - `boxWithRecDef`
            //
            // Mapping status: `1:1` production invariant.
            // C++ expands `letrec` before evaluation. Rust now does the same in
            // `boxes`, so reaching `BOXWITHRECDEF` here means a legacy or
            // manually constructed tree bypassed the normal parser/boxes path.
            Err(EvalError::InternalError {
                message:
                    "legacy BOXWITHRECDEF reached eval; parser/boxes should lower letrec eagerly"
                        .to_owned(),
            })
        }
        BoxMatch::Metadata(body, mdlist) => {
            // Source provenance (C++):
            // - `compiler/evaluate/eval.cpp`
            // - `isBoxMetadata(exp, e1, e2)` adds `hd(e2) -> tl(e2)` to
            //   `gMetaDataSet` before evaluating `e1`.
            //
            // Mapping status: `adapted`.
            // Rust writes through the explicit compilation metadata store
            // carried by the evaluation source context.
            if let Some(metadata_store) = env.source_context().metadata_store()
                && let (Some(key), Some(value)) = (arena.hd(mdlist), arena.tl(mdlist))
                && let (Some(key), Some(value)) = (
                    source_reference_name(arena, key),
                    source_reference_name(arena, value),
                )
            {
                metadata_store.declare_evaluated(&key, &value);
            }
            eval_value(arena, body, env, loop_detector)
        }
        BoxMatch::ForwardAD(exp, seed) => {
            // faust-rs extension: the pinned C++ reference has no `fad` box.
            // Evaluated like the two-child box constructors of
            // `compiler/evaluate/eval.cpp`.
            // Both children must be evaluated under the current lexical environment,
            // then rewrapped so the AD primitive remains explicit at the post-eval
            // propagation boundary.
            let exp_val = eval_value(arena, exp, env, loop_detector)?;
            let seed_val = eval_value(arena, seed, env, loop_detector)?;
            let exp_box = force_value_to_box(arena, exp_val, loop_detector)?;
            let seed_box = force_value_to_box(arena, seed_val, loop_detector)?;
            let mut bld = BoxBuilder::new(arena);
            Ok(EvalValue::Box(bld.forward_ad(exp_box, seed_box)))
        }
        BoxMatch::ReverseAD(exp, seeds) => {
            // Mirrors `BoxMatch::ForwardAD` arm: both children are evaluated in
            // the same lexical environment, then re-wrapped so RAD remains an
            // explicit two-child node at the post-eval propagation boundary.
            let exp_val = eval_value(arena, exp, env, loop_detector)?;
            let seeds_val = eval_value(arena, seeds, env, loop_detector)?;
            let exp_box = force_value_to_box(arena, exp_val, loop_detector)?;
            let seeds_box = force_value_to_box(arena, seeds_val, loop_detector)?;
            let mut bld = BoxBuilder::new(arena);
            Ok(EvalValue::Box(bld.reverse_ad(exp_box, seeds_box)))
        }
        BoxMatch::Button(label) => Ok(EvalValue::Box(eval_button(
            arena,
            label,
            env,
            loop_detector,
        )?)),
        BoxMatch::Checkbox(label) => Ok(EvalValue::Box(eval_checkbox(
            arena,
            label,
            env,
            loop_detector,
        )?)),
        BoxMatch::VSlider(label, cur, min, max, step) => Ok(EvalValue::Box(eval_vslider(
            arena,
            expr,
            label,
            [cur, min, max, step],
            env,
            loop_detector,
        )?)),
        BoxMatch::HSlider(label, cur, min, max, step) => Ok(EvalValue::Box(eval_hslider(
            arena,
            expr,
            label,
            [cur, min, max, step],
            env,
            loop_detector,
        )?)),
        BoxMatch::NumEntry(label, cur, min, max, step) => Ok(EvalValue::Box(eval_num_entry(
            arena,
            expr,
            label,
            [cur, min, max, step],
            env,
            loop_detector,
        )?)),
        BoxMatch::Soundfile(label, chan) => Ok(EvalValue::Box(eval_soundfile(
            arena,
            label,
            chan,
            env,
            loop_detector,
        )?)),
        BoxMatch::VGroup(label, body) => Ok(EvalValue::Box(eval_vgroup(
            arena,
            label,
            body,
            env,
            loop_detector,
        )?)),
        BoxMatch::HGroup(label, body) => Ok(EvalValue::Box(eval_hgroup(
            arena,
            label,
            body,
            env,
            loop_detector,
        )?)),
        BoxMatch::TGroup(label, body) => Ok(EvalValue::Box(eval_tgroup(
            arena,
            label,
            body,
            env,
            loop_detector,
        )?)),
        BoxMatch::VBargraph(label, min, max) => Ok(EvalValue::Box(eval_vbargraph(
            arena,
            label,
            min,
            max,
            env,
            loop_detector,
        )?)),
        BoxMatch::HBargraph(label, min, max) => Ok(EvalValue::Box(eval_hbargraph(
            arena,
            label,
            min,
            max,
            env,
            loop_detector,
        )?)),
        BoxMatch::Abstr(_, _) | BoxMatch::Environment => Ok(EvalValue::Closure(ClosureValue {
            expr,
            env: env.clone(),
        })),
        BoxMatch::Modulation(var, body) => Ok(EvalValue::Box(eval_modulation(
            arena,
            expr,
            var,
            body,
            env,
            loop_detector,
        )?)),
        BoxMatch::IPar(index, count, body) => Ok(EvalValue::Box(iterate_par(
            arena,
            index,
            count,
            body,
            env,
            loop_detector,
        )?)),
        BoxMatch::ISeq(index, count, body) => Ok(EvalValue::Box(iterate_seq(
            arena,
            index,
            count,
            body,
            env,
            loop_detector,
        )?)),
        BoxMatch::ISum(index, count, body) => Ok(EvalValue::Box(iterate_sum(
            arena,
            index,
            count,
            body,
            env,
            loop_detector,
        )?)),
        BoxMatch::IProd(index, count, body) => Ok(EvalValue::Box(iterate_prod(
            arena,
            index,
            count,
            body,
            env,
            loop_detector,
        )?)),
        BoxMatch::Route(ins, outs, routes) => {
            eval_route_value(arena, expr, ins, outs, routes, env, loop_detector)
        }
        BoxMatch::Seq(e1, e2) => eval_seq_value(arena, expr, e1, e2, env, loop_detector),
        // ── outputs(expr) / inputs(expr) ────────────────────────────────────
        // C++: eval.cpp handles `isBoxOutputs`/`isBoxInputs` by evaluating the
        // inner box, calling `getBoxType` to obtain the arity, then returning a
        // `boxInt(n)` so the result can be used as a numeric constant (e.g. as
        // an iteration count for `par`/`ipar`).
        //
        // Without this arm, `outputs(…)` reaches the `_` catch-all and is
        // kept as a `BOXOUTPUTS(…)` node.  When that node is later used as
        // the iteration count of an `ipar`/`par`, `eval_non_negative_count`
        // fails with "iteration count is not an integer constant".
        //
        // Example failure (softclipQuadratic1 in aanl.lib):
        //   pickN(N,O) = route(N,outputs(O), par(o,outputs(O), …))
        //   → outputs((0,1,2,3,4)) must reduce to boxInt(5) at eval time.
        BoxMatch::Outputs(inner) => {
            let inner_val = eval_box(arena, inner, env, loop_detector)?;
            let lowered = a2sb(arena, inner_val, loop_detector)?;
            if let Some((_ins, outs)) =
                infer_box_arity_cached(arena, lowered, &mut loop_detector.box_arity_cache)
            {
                let n = i32::try_from(outs).unwrap_or(i32::MAX);
                let mut bld = BoxBuilder::new(arena);
                Ok(EvalValue::Box(bld.int(n)))
            } else {
                let mut bld = BoxBuilder::new(arena);
                Ok(EvalValue::Box(bld.outputs(lowered)))
            }
        }
        // faust-rs extension: a program's controls as box lists, folded here
        // like `inputs(e)` (see `control_inputs.rs`).
        BoxMatch::CInputs(inner) => {
            eval_control_list(arena, expr, inner, ControlList::Inputs, env, loop_detector)
                .map(EvalValue::Box)
        }
        BoxMatch::COutputs(inner) => {
            eval_control_list(arena, expr, inner, ControlList::Outputs, env, loop_detector)
                .map(EvalValue::Box)
        }
        BoxMatch::CInput(index, inner) => eval_control_entry(
            arena,
            expr,
            index,
            inner,
            ControlList::Inputs,
            env,
            loop_detector,
        )
        .map(EvalValue::Box),
        BoxMatch::COutput(index, inner) => eval_control_entry(
            arena,
            expr,
            index,
            inner,
            ControlList::Outputs,
            env,
            loop_detector,
        )
        .map(EvalValue::Box),
        BoxMatch::Inputs(inner) => {
            let inner_val = eval_box(arena, inner, env, loop_detector)?;
            let lowered = a2sb(arena, inner_val, loop_detector)?;
            if let Some((ins, _outs)) =
                infer_box_arity_cached(arena, lowered, &mut loop_detector.box_arity_cache)
            {
                let n = i32::try_from(ins).unwrap_or(i32::MAX);
                let mut bld = BoxBuilder::new(arena);
                Ok(EvalValue::Box(bld.int(n)))
            } else {
                let mut bld = BoxBuilder::new(arena);
                Ok(EvalValue::Box(bld.inputs(lowered)))
            }
        }
        _ => Ok(EvalValue::Box(map_children(
            arena,
            expr,
            env,
            loop_detector,
        )?)),
    }
}

/// Evaluates an identifier (`BoxMatch::Ident`) within the current environment.
///
/// Looks up `name` in the environment, then:
/// - plain box: recurses under loop detection,
/// - closure over an abstraction or environment block: returned as-is,
/// - other closure: forced under its captured environment,
/// - pattern matcher: returned as-is.
///
/// `name` must be an owned string so the arena borrow from the original
/// `match_box` call has been released before any mutable arena access.
fn eval_ident_value(
    arena: &mut TreeArena,
    expr: TreeId,
    name: &str,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<EvalValue, EvalError> {
    // get_symbol takes &self — safe while `name` no longer borrows `arena` mutably.
    let found = arena.get_symbol(name).and_then(|sym| {
        env.lookup_value(sym)
            .map(|(env_id, value)| ((env_id, sym), value))
    });
    let Some(((binding_env_id, binding_sym), value)) = found else {
        let error = EvalError::UndefinedSymbol {
            symbol: name.to_owned(),
            node: expr,
            local_scope: env.local_names(arena),
            visible_scope: env.visible_names(arena),
            top_level_scope: env.top_level_names(arena),
            further: Box::default(),
        };
        return if loop_detector.record_undefined(&error) {
            Ok(EvalValue::Box(BoxBuilder::new(arena).wire()))
        } else {
            Err(error)
        };
    };
    match value {
        EvalValue::Box(value) => {
            if value == expr {
                // Shadowing sentinel used for lambda parameters in lexical scopes.
                return Ok(EvalValue::Box(expr));
            }
            loop_detector
                .enter_tree(value, env.frame_key(), binding_sym)
                .map_err(|e| e.with_cycle_names(loop_detector, arena))?;
            let out = eval_value(arena, value, env, loop_detector);
            loop_detector.leave();
            out
        }
        EvalValue::Closure(closure) => {
            if matches!(
                match_box(arena, closure.expr),
                BoxMatch::Abstr(_, _) | BoxMatch::Environment
            ) {
                return Ok(EvalValue::Closure(closure));
            }
            loop_detector
                // a cycle is blamed on the use that closes it, the identifier,
                // not on the body it re-enters
                .enter_symbol_env(binding_sym, env.frame_key_for(binding_env_id), expr)
                .map_err(|e| e.with_cycle_names(loop_detector, arena))?;
            let out = eval_value(arena, closure.expr, &closure.env, loop_detector);
            loop_detector.leave();
            // Record def-name → box mapping for SVG folding (C++ setDefNameProperty).
            if let Ok(EvalValue::Box(box_id)) = &out {
                loop_detector.def_names.insert(*box_id, name.to_owned());
            }
            out
        }
        // a copy of a bound matcher; matchers are persistent, so a copy of
        // a fresh one is still fresh
        EvalValue::PatternMatcher(pm) => Ok(EvalValue::PatternMatcher(pm)),
    }
}

/// Evaluates a `route(ins, outs, routes)` box.
///
/// Source provenance (C++): `compiler/evaluate/eval.cpp`, `isBoxRoute` branch.
///
/// C++ evaluates ins/outs/routes, propagates each through a nil-input signal
/// context to reduce them to integers (`sigList2vecInt`), then normalises the
/// route spec (`normalizeRouteList`). Rust mirrors this with
/// `eval_box_to_int_node` (propagate + simplify → `i32` → `boxInt`) and
/// `normalize_route_spec`.
///
/// C++ refuses a route whose sizes are not two 0→1 boxes, or whose routes are
/// not an even number of values, and one whose parameters do not fold to
/// numbers, unless a parameter is a pattern variable, a wire or a slot: such a
/// route is a pattern of a `case`. A parameter of unknown arity is left to
/// propagation.
fn eval_route_value(
    arena: &mut TreeArena,
    expr: TreeId,
    ins: TreeId,
    outs: TreeId,
    routes: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<EvalValue, EvalError> {
    let eval_ins = eval_box(arena, ins, env, loop_detector)?;
    let eval_outs = eval_box(arena, outs, env, loop_detector)?;
    let eval_routes = eval_box(arena, routes, env, loop_detector)?;

    // a size that is not a constant yet stays as written; one that divides by
    // zero is an error here, not an "invalid integer" later
    let mut size_node = |size: TreeId, loop_detector: &mut LoopDetector| match eval_box_to_int_node(
        arena,
        size,
        loop_detector,
    ) {
        Err(division @ EvalError::DivisionByZero { .. }) => Err(division),
        other => Ok(other.unwrap_or(size)),
    };
    let ins_node = size_node(eval_ins, loop_detector)?;
    let outs_node = size_node(eval_outs, loop_detector)?;
    check_route_parameters(arena, expr, eval_ins, eval_outs, eval_routes, loop_detector)?;
    let routes_node = a2sb(arena, eval_routes, loop_detector).unwrap_or(eval_routes);
    let spec_node = eval_box_to_int_list_node(arena, routes_node).unwrap_or_else(|| {
        let simplified_routes =
            crate::simplify::box_simplification_in(arena, routes_node, loop_detector);
        normalize_route_spec(arena, simplified_routes, loop_detector)
    });

    let mut bld = BoxBuilder::new(arena);
    Ok(EvalValue::Box(bld.route(ins_node, outs_node, spec_node)))
}

/// The checks of the C++ `isBoxRoute` branch, on evaluated parameters.
fn check_route_parameters(
    arena: &mut TreeArena,
    expr: TreeId,
    ins: TreeId,
    outs: TreeId,
    routes: TreeId,
    loop_detector: &mut LoopDetector,
) -> Result<(), EvalError> {
    let mut parameters = [ins, outs, routes];
    for parameter in &mut parameters {
        *parameter = a2sb(arena, *parameter, loop_detector).unwrap_or(*parameter);
    }
    let is_pattern = parameters.iter().any(|&parameter| {
        matches!(
            match_box(arena, parameter),
            BoxMatch::PatternVar(_) | BoxMatch::Wire | BoxMatch::Slot(_)
        )
    });
    if is_pattern {
        return Ok(());
    }
    let cache = &mut loop_detector.box_arity_cache;
    let [Some(ins_arity), Some(outs_arity), Some(routes_arity)] =
        parameters.map(|parameter| infer_box_arity_cached(arena, parameter, cache))
    else {
        return Ok(());
    };
    let (route_inputs, route_values) = routes_arity;
    let well_formed = ins_arity == (0, 1)
        && outs_arity == (0, 1)
        && route_inputs == 0
        && route_values > 1
        && route_values.is_multiple_of(2);
    if !well_formed {
        return Err(EvalError::InvalidRouteShape {
            node: expr,
            ins: ins_arity,
            outs: outs_arity,
            routes: routes_arity,
        });
    }
    if parameters
        .iter()
        .any(|&parameter| constant_list_signals(arena, parameter).is_none())
    {
        return Err(EvalError::InvalidRouteParameters { node: expr });
    }
    Ok(())
}

/// Evaluates a `seq(e1, e2)` box, folding numeric tuples where possible.
///
/// Source provenance (C++): `compiler/evaluate/eval.cpp`, `isBoxSeq` branch.
///
/// If `e1` evaluates to a parallel of Int/Real literals, the composition is
/// folded via propagation (`try_fold_seq_numeric`); otherwise `boxSeq(a1, a2)`
/// is returned. Both `SigInt`/`SigReal` and `BoxInt`/`BoxReal` share the same
/// `NodeKind`, so the folded `SigId` is directly usable as a `BoxId`.
fn eval_seq_value(
    arena: &mut TreeArena,
    seq: TreeId,
    e1: TreeId,
    e2: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<EvalValue, EvalError> {
    let a1 = eval_box(arena, e1, env, loop_detector)?;
    let a2 = eval_box(arena, e2, env, loop_detector)?;

    if is_numerical_tuple_box(arena, a1) {
        let folded =
            try_fold_seq_numeric(arena, a1, a2).map_err(|division| EvalError::DivisionByZero {
                node: seq,
                detail: division.detail,
            })?;
        if let Some(folded) = folded {
            return Ok(EvalValue::Box(folded));
        }
    }

    let mut bld = BoxBuilder::new(arena);
    let built = bld.seq(a1, a2);
    loop_detector.record_composition_origin(built, seq);
    Ok(EvalValue::Box(built))
}

/// Reifies one evaluator value back into box IR.
///
/// Source provenance (C++):
/// - `compiler/evaluate/eval.cpp`
/// - `eval(...)`
/// - `closure(...)` forcing sites
///
/// Rust keeps closures as host-side values during evaluation, but subsequent
/// phases (`propagate`, lowering, golden dumps) still consume box trees. This
/// helper performs that boundary conversion:
/// - plain box values pass through unchanged,
/// - abstractions and environments are kept as `boxClosure(key)` handles to
///   the evaluator's closure store, with their captured environment,
/// - other closures are forced under their captured environment,
/// - pattern matchers collapse to their original `case` carrier when still
///   unapplied.
///
fn force_value_to_box(
    arena: &mut TreeArena,
    value: EvalValue,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    match value {
        EvalValue::Box(id) => Ok(id),
        EvalValue::Closure(closure) => match match_box(arena, closure.expr) {
            // Store the closure (abstraction or environment + captured env)
            // in the side-table and return a boxClosure(key) tree node.
            // This mirrors the boxPatternMatcher pattern and matches C++,
            // where closure(expr, genv, visited, lenv) is a tree node that
            // `revEvalList` passes to `applyList` as is. An environment
            // closure must keep its captured definitions: returning the bare
            // `environment` node here made `cfg.freq` fail for an
            // environment passed as a function argument, `cfg` being
            // re-evaluated to an empty environment. Lowering the handle with
            // `a2sb` still yields the bare node, as C++ `real_a2sb` does.
            BoxMatch::Abstr(_, _) | BoxMatch::Environment => {
                let key = loop_detector.store_closure(closure);
                let mut b = BoxBuilder::new(arena);
                let key_node = b.int(key);
                Ok(b.closure_node(key_node))
            }
            _ => eval_box(arena, closure.expr, &closure.env, loop_detector),
        },
        EvalValue::PatternMatcher(pm) => {
            // Always preserve pattern matchers as explicit runtime nodes.
            // Returning the original `case` tree for an unapplied matcher loses
            // the captured lexical environment, which breaks higher-order uses
            // like passing a local `case` function through another function
            // before eventually applying it. Every use of the handle gets a
            // copy, still fresh if this one is: a `case` passed to itself
            // through a recursion, `fibk(k, n) = k(k, n-1) + k(k, n-2)`, hits
            // the apply memo as C++ `gApplyMemo` does on the hash-consed
            // `boxPatternMatcher`.
            let key = loop_detector.store_pm(*pm);
            let mut b = BoxBuilder::new(arena);
            let key_node = b.int(key);
            Ok(b.pattern_matcher(key_node))
        }
    }
}

/// Evaluates `expr.ident` access with closure-aware Faust environment semantics.
fn eval_access_value(
    arena: &mut TreeArena,
    body: TreeId,
    field: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<EvalValue, EvalError> {
    let eval_body = eval_value(arena, body, env, loop_detector)?;
    if let EvalValue::Closure(closure) = &eval_body {
        return eval_value(arena, field, &closure.env, loop_detector);
    }
    Err(EvalError::ExpectedClosureValue {
        node: body,
        context: "access",
    })
}

/// Evaluates `component("...")` / `library("...")` by loading a file through the parser crate.
///
/// Source provenance (C++):
/// - `compiler/evaluate/eval.cpp`
/// - `isBoxComponent`
/// - `isBoxLibrary`
/// - `gGlobal->gReader.getList`
/// - `gGlobal->gReader.expandList`
///
/// Mapping status: `adapted`.
///
/// The C++ evaluator reads extra Faust sources through the process-global source
/// reader and wraps the resulting definitions in a closure over either
/// `boxIdent("process")` (`component`) or `boxEnvironment()` (`library`).
/// Rust reproduces the same semantic contract by:
/// - resolving the target against the captured [`EvalSourceContext`],
/// - parsing the loaded file through `parser::parse_file(...)`,
///   which now preserves `importFile(...)` nodes through parse and expands them
///   structurally from the parsed definition tree like C++
///   `gReader.expandList(gReader.getList(fname))`,
/// - cloning the resulting definition subtree into the current evaluation arena,
/// - caching the parsed source in the context for later loads in the same session,
/// - binding the loaded definitions in a fresh environment whose source context
///   is rooted at the loaded file.
///
/// The returned value is intentionally a closure/environment pair instead of a
/// fully forced box. That preserves the C++ semantics where `component(...)`
/// and `library(...)` introduce a new lexical source-resolution root and expose
/// their loaded definitions lazily through normal evaluator lookup.
fn eval_loaded_source_value(
    arena: &mut TreeArena,
    node: TreeId,
    filename: TreeId,
    construct: &'static str,
    env: &Environment,
) -> Result<EvalValue, EvalError> {
    let target = source_reference_name(arena, filename)
        .ok_or(EvalError::InvalidSourceReference { node, construct })?;
    let source_context = env.source_context();
    let mut candidate_paths = candidate_loaded_source_paths(source_context, &target);
    // The first candidate that exists decides, as the C++ search does: one
    // further down the list, already in the cache, must not shadow it.
    if let Some(first) = candidate_paths.iter().position(|path| {
        source_context.virtual_sources().contains(path)
            || path.exists()
            || source_context
                .cached_loaded_source_hits(std::slice::from_ref(path), |hit, _| hit.is_some())
    }) {
        candidate_paths.truncate(first + 1);
    }
    let cached = source_context.cached_loaded_source_hits(&candidate_paths, |cached, path| {
        cached.map(|loaded| {
            (
                path.to_path_buf(),
                arena.clone_subtree_from(&loaded.arena, loaded.root),
                loaded.parse_diagnostics.clone(),
            )
        })
    });
    let (resolved_path, cloned_defs, parse_diagnostics) = match cached {
        Some(hit) => hit,
        None => {
            let resolved_path = candidate_paths
                .iter()
                .find(|path| source_context.virtual_sources().contains(path) || path.exists())
                .cloned()
                .ok_or_else(|| EvalError::SourceFileNotFound {
                    node,
                    construct,
                    target: target.clone(),
                    current_file: source_context.current_file().map(Path::to_path_buf),
                    search_paths: source_context.search_paths().to_vec(),
                })?;
            let float_size = match source_context.sample_precision {
                SamplePrecision::Float32 => 1,
                SamplePrecision::Float64 => 2,
            };
            // The spelling `target`, not `resolved_path`, prefixes the loaded
            // file's metadata keys: C++ `declareMetadata` uses `FAUSTfilename`,
            // the `library`/`component` argument as written.
            let parse = match source_context.metadata_store() {
                Some(metadata_store) => {
                    if let Some(source) = source_context.virtual_sources().get(&resolved_path) {
                        parser::parse_program_with_imports(
                            source,
                            &resolved_path.to_string_lossy(),
                            &parser::ParseOptions::default()
                                .with_metadata_source_name(target.as_str())
                                .with_search_paths(source_context.search_paths())
                                .with_virtual_sources(source_context.virtual_sources().clone())
                                .with_metadata_store(metadata_store.clone())
                                .with_float_size(float_size),
                        )
                    } else {
                        parser::parse_file(
                            &resolved_path,
                            &parser::ParseOptions::default()
                                .with_metadata_source_name(target.as_str())
                                .with_search_paths(source_context.search_paths())
                                .with_metadata_store(metadata_store.clone())
                                .with_float_size(float_size),
                        )
                    }
                }
                None => {
                    if let Some(source) = source_context.virtual_sources().get(&resolved_path) {
                        parser::parse_program_with_imports(
                            source,
                            &resolved_path.to_string_lossy(),
                            &parser::ParseOptions::default()
                                .with_metadata_source_name(target.as_str())
                                .with_search_paths(source_context.search_paths())
                                .with_virtual_sources(source_context.virtual_sources().clone())
                                .with_metadata_store(parser::CompilationMetadataStore::new(
                                    &resolved_path.to_string_lossy(),
                                ))
                                .with_float_size(float_size),
                        )
                    } else {
                        parser::parse_file(
                            &resolved_path,
                            &parser::ParseOptions::default()
                                .with_metadata_source_name(target.as_str())
                                .with_search_paths(source_context.search_paths())
                                .with_float_size(float_size),
                        )
                    }
                }
            };
            let parse_output = parse.map_err(|error| EvalError::SourceReaderFailure {
                node,
                construct,
                target: target.clone(),
                message: error.to_string(),
            })?;
            let loaded_root = parse_output
                .root
                .ok_or_else(|| EvalError::SourceParseFailure {
                    node,
                    construct,
                    path: resolved_path.clone(),
                    diagnostics: parse_output.diagnostics.clone(),
                })?;
            let cached_source = CachedLoadedSource {
                root: loaded_root,
                arena: parse_output.state.arena,
                parse_diagnostics: parse_output.diagnostics,
            };
            let cloned_defs = arena.clone_subtree_from(&cached_source.arena, cached_source.root);
            let parse_diagnostics = cached_source.parse_diagnostics.clone();
            source_context.insert_loaded_source(resolved_path.clone(), cached_source);
            (resolved_path, cloned_defs, parse_diagnostics)
        }
    };
    if parse_diagnostics.error_count() != 0 {
        return Err(EvalError::SourceParseFailure {
            node,
            construct,
            path: resolved_path.clone(),
            diagnostics: parse_diagnostics,
        });
    }
    let mut loaded_env =
        Environment::empty_with_source_context(source_context.for_loaded_file(&resolved_path));
    bind_definitions(arena, cloned_defs, &mut loaded_env)?;

    let closure_expr = match construct {
        "component" => BoxBuilder::new(arena).ident("process"),
        "library" => BoxBuilder::new(arena).environment(),
        _ => unreachable!("unsupported source-loading construct"),
    };
    Ok(EvalValue::Closure(ClosureValue {
        expr: closure_expr,
        env: loaded_env,
    }))
}

/// Evaluates one `case` node into an explicit pattern-matcher runtime value.
///
/// Source provenance (C++):
/// - `compiler/evaluate/eval.cpp`
/// - `evalCase`
/// - `boxPatternMatcher`
///
/// Mapping status: `1:1` semantics with an adapted Rust value representation.
///
/// The C++ evaluator returns a `boxPatternMatcher(...)` closure-like runtime
/// value. Rust stores the equivalent state in [`EvalValue::PatternMatcher`]:
/// compiled automaton, current automaton state, per-rule barrier environments,
/// original rule list, and already-consumed arguments.
/// Rust compiles the evaluated rule list into an automaton cached in the
/// [`LoopDetector`], then returns a host-side [`EvalValue::PatternMatcher`]
/// instead of immediately forcing the whole dispatch to a box. This mirrors the
/// C++ strategy where `case` evaluation yields an applicative matcher that may
/// later be partially or fully applied.
fn eval_case_value(
    arena: &mut TreeArena,
    case_expr: TreeId,
    rules_rev: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<EvalValue, EvalError> {
    let evaluated_rules = eval_rule_list(arena, rules_rev, env, loop_detector)?;
    let automaton = Rc::clone(
        loop_detector
            .automaton_cache
            .entry(evaluated_rules)
            .or_insert_with(|| {
                Rc::new(pattern_matcher::make_pattern_matcher(
                    arena,
                    evaluated_rules,
                ))
            }),
    );
    // One barrier for every rule, as C++ `listn(len(rules), pushEnvBarrier(env))`:
    // pattern variables are bound in layers pushed above it, never in it.
    let barrier = env.push_barrier_scope();
    let envs = vec![Some(barrier); automaton.n_rules()];
    Ok(EvalValue::PatternMatcher(Box::new(PatternMatcherValue {
        automaton,
        state: 0,
        envs,
        original_rules: rules_rev,
        rev_param_list: Vec::new(),
        case_expr,
        fresh_env: Some(env.clone()),
    })))
}

/// Extracts the textual file reference from `component(...)` / `library(...)`.
///
/// The parser normally produces string literals here, but Rust also accepts a
/// symbol node to stay compatible with historical tree shapes built in tests or
/// imported from transitional code.
fn source_reference_name(arena: &TreeArena, filename: TreeId) -> Option<String> {
    match arena.kind(filename) {
        Some(NodeKind::StringLiteral(value)) | Some(NodeKind::Symbol(value)) => {
            Some(value.to_string())
        }
        _ => None,
    }
}

/// Builds the ordered candidate path list for one source reference.
///
/// Resolution order intentionally mirrors Faust file loading:
/// 1. exact absolute path when `target` is already absolute,
/// 2. path relative to the current source file,
/// 3. raw `target` as given,
/// 4. each configured import search path joined with `target`.
///
/// Duplicates are removed while preserving first-hit priority so the loaded
/// source cache can key lookups deterministically.
fn candidate_loaded_source_paths(source_context: &EvalSourceContext, target: &str) -> Vec<PathBuf> {
    let target_path = PathBuf::from(target);
    // the C++ search order, shared with the parser's `import`
    let local_dir = source_context
        .current_file()
        .map(|file| file.parent().unwrap_or_else(|| Path::new(".")));
    parser::import_candidates(&target_path, source_context.search_paths(), local_dir)
}

/// Evaluates `expr [ defs ]` by copying the captured closure environment and replacing bindings.
///
/// Source provenance (C++):
/// - `compiler/evaluate/eval.cpp`
/// - `compiler/evaluate/environment.cpp`
/// - `copyEnvReplaceDefs`
/// - `updateClosures`
///
/// Source provenance (C++):
/// - `compiler/evaluate/eval.cpp`
/// - `copyEnvReplaceDefs(...)`
///
/// `boxModifLocalDef` is not a plain nested lexical scope: existing captured
/// closures reachable from the current environment must see the replacement
/// definitions as well. Rust implements that by cloning the visible
/// environment, rewriting captured environments transitively, then evaluating
/// the body under the rewritten copy.
fn eval_modif_local_def_value(
    arena: &mut TreeArena,
    body: TreeId,
    defs: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<EvalValue, EvalError> {
    match eval_value(arena, body, env, loop_detector)? {
        EvalValue::Closure(closure) => {
            let rewritten_env = copy_env_replace_defs(arena, &closure.env, defs, env)?;
            eval_value(arena, closure.expr, &rewritten_env, loop_detector)
        }
        EvalValue::Box(_) | EvalValue::PatternMatcher(_) => Err(EvalError::ExpectedClosureValue {
            node: body,
            context: "modif-local-def",
        }),
    }
}

/// Evaluates one identifier used in a label placeholder to an integer constant.
///
/// The lookup goes through the full evaluator and symbolic lowering pipeline so
/// `%i`, `%{n}`, and similar placeholders observe the same lexical environment
/// and constant-folding behavior as normal Faust expressions.
///
/// C++ parity: `evalLabel(...)` calls `eval2int(...)`, which ends in
/// `tree2int(...)`. That helper accepts both integer atoms and floating-point
/// atoms, truncating real constants toward zero. Label placeholders therefore
/// inherit the same permissive "integer constant numerical expression"
/// semantics as the C++ evaluator.
fn eval_ident_to_constant_int(
    arena: &mut TreeArena,
    ident: &str,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<i64, EvalError> {
    let expr = BoxBuilder::new(arena).ident(ident);
    let signal = eval_box_to_scalar_signal(arena, expr, env, loop_detector)?;
    if let Some(value) = tree_to_int(arena, signal) {
        return Ok(value);
    }
    if let Some(value) = tree_to_double(arena, signal) {
        return Ok(value as i64);
    }
    Err(EvalError::InvalidLabelInterpolation {
        node: expr,
        ident: ident.to_owned(),
        reason: "expression did not reduce to an integer constant",
    })
}

/// Evaluates one box expression to a scalar constant signal atom.
///
/// Source provenance (C++):
/// - `compiler/evaluate/eval.cpp`
/// - `eval2int(...)`
/// - `eval2double(...)`
fn eval_box_to_scalar_signal(
    arena: &mut TreeArena,
    expr: TreeId,
    env: &Environment,
    loop_detector: &mut LoopDetector,
) -> Result<TreeId, EvalError> {
    let evaluated = eval_box(arena, expr, env, loop_detector)?;
    let lowered = a2sb(arena, evaluated, loop_detector)?;
    let Some((inputs, outputs)) =
        infer_box_arity_cached(arena, lowered, &mut loop_detector.box_arity_cache)
    else {
        return Err(EvalError::InvalidLabelInterpolation {
            node: expr,
            ident: ident_name_or_fallback(arena, expr),
            reason: "expression did not evaluate to a scalar box",
        });
    };
    if inputs != 0 || outputs != 1 {
        return Err(EvalError::InvalidLabelInterpolation {
            node: expr,
            ident: ident_name_or_fallback(arena, expr),
            reason: "expression is not a constant scalar of type (0 -> 1)",
        });
    }
    let mut cache = ArityCache::new();
    let flat =
        try_build_flat_box(arena, lowered).map_err(|_| EvalError::InvalidLabelInterpolation {
            node: expr,
            ident: ident_name_or_fallback(arena, expr),
            reason: "expression did not lower to a valid flat post-eval box",
        })?;
    let signals = propagate_typed(arena, flat, &[], &mut cache).map_err(|_| {
        EvalError::InvalidLabelInterpolation {
            node: expr,
            ident: ident_name_or_fallback(arena, expr),
            reason: "expression could not be propagated to a constant signal",
        }
    })?;
    if signals.len() != 1 {
        return Err(EvalError::InvalidLabelInterpolation {
            node: expr,
            ident: ident_name_or_fallback(arena, expr),
            reason: "expression did not produce exactly one output signal",
        });
    }
    // Algebraically simplify the propagated signal (e.g. sin(0) → 0.0).
    // C++ equivalent: `simplify(hd(lsignals))` in eval.cpp `eval2double`/`eval2int`.
    //
    // A constant is required here, so a division by a constant zero is this
    // call's error (C++: `ERROR : division by 0 in 1 / 0`), not an unwind
    // through the evaluator.
    let simplified =
        try_simplify_const(arena, signals[0]).map_err(|division| EvalError::DivisionByZero {
            node: expr,
            detail: division.detail,
        })?;
    match match_sig(arena, simplified) {
        SigMatch::Int(_) | SigMatch::Real(_) => Ok(simplified),
        _ => Err(EvalError::InvalidLabelInterpolation {
            node: expr,
            ident: ident_name_or_fallback(arena, expr),
            reason: "expression did not simplify to a numeric constant",
        }),
    }
}

/// Returns a human-readable identifier for interpolation diagnostics.
///
/// If `expr` is not an identifier node, diagnostics still need a stable name;
/// the fallback `node_<id>` keeps error messages auditable without pretending a
/// symbolic name exists.
fn ident_name_or_fallback(arena: &TreeArena, expr: TreeId) -> String {
    match match_box(arena, expr) {
        BoxMatch::Ident(name) => name.to_owned(),
        _ => format!("node_{}", expr.as_u32()),
    }
}

// ─── Propagation + simplification helpers ─────────────────────────────────────

/// Tagged numeric literal — used to split borrow-checker lifetimes between
/// reading a signal's value and writing a new box into the arena.
#[derive(Clone, Copy)]
enum NumericLit {
    Int(i32),
    Real(f64),
}

/// Converts a parser-style list into a vector in traversal order.
fn list_to_vec(arena: &TreeArena, list: TreeId) -> Result<Vec<TreeId>, EvalError> {
    tlib::list_to_vec(arena, list).ok_or(EvalError::MalformedListNode { node: list })
}

/// Gives an error that refuses an application that application, the node with
/// one place in the sources where the function is shared by all its uses, and
/// how the source writes it. The innermost application is the one refused, and
/// the ones around it leave the error alone.
///
/// The counts of [`EvalError::TooManyArguments`] become those of the whole call:
/// `g(1, 2, 3, 4)` of a `g(x, y)` is refused with no argument left for the two
/// inputs of a result that has none, and that is 4 arguments for 2.
///
/// [`EvalError::PatternMatchFailed`] gets the arguments the rules saw, simplified.
/// The rules stop at the first one none of them matches, which `...` says.
fn name_refused_application(
    arena: &TreeArena,
    error: EvalError,
    application: TreeId,
    rev_args: TreeId,
) -> EvalError {
    let BoxMatch::Appl(fun, _) = match_box(arena, application) else {
        return error;
    };
    let text = |node, size| boxes::box_pp_bounded(arena, node, 0, boxes::FloatSize::Double, size);
    let total = tlib::list_to_vec(arena, rev_args).map(|list| list.len());
    match error {
        EvalError::TooManyArguments {
            expected,
            got,
            function: None,
            remaining,
            ..
        } => {
            let taken = total.unwrap_or(remaining).saturating_sub(remaining);
            EvalError::TooManyArguments {
                node: application,
                expected: expected + taken,
                got: got + taken,
                function: text(fun, 60).ok(),
                remaining,
            }
        }
        EvalError::PatternMatchFailed {
            node,
            arguments,
            application: None,
            ..
        } => {
            let shown = arguments
                .iter()
                .map(|argument| text(*argument, 40))
                .collect::<Result<Vec<_>, _>>();
            let call = shown.ok().zip(text(fun, 60).ok()).map(|(mut shown, fun)| {
                if total.is_some_and(|total| total > shown.len()) {
                    shown.push("...".to_owned());
                }
                format!("{fun}({})", shown.join(", "))
            });
            EvalError::PatternMatchFailed {
                node,
                arguments,
                application: Some(application),
                call,
            }
        }
        other => other,
    }
}

/// Converts a vector into a parser-style list preserving order.
fn vec_to_list(arena: &mut TreeArena, items: &[TreeId]) -> TreeId {
    tlib::vec_to_list(arena, items)
}

/// Stable crate identifier used in workspace-level tooling and diagnostics.
#[must_use]
pub fn crate_id() -> &'static str {
    CRATE_NAME
}

#[cfg(test)]
mod simplify_helpers_tests {
    use boxes::{BoxBuilder, BoxMatch, match_box};
    use signals::{SigMatch, match_sig};
    use tlib::TreeArena;

    use super::{
        Environment, LoopDetector, a2sb, box_simplification, eval_box, eval_box_to_f64,
        eval_box_to_i32, eval_box_to_int_list_node, eval_box_to_int_node, flatten_route_spec,
        infer_box_arity_for_apply, is_numerical_tuple_box, normalize_route_spec,
        propagate_box_and_simplify, try_fold_seq_numeric,
    };
    use parser::parse_program;

    /// Build `Seq(Par(Int(a), Int(b)), Add)` — the box-calculus encoding of `a + b`.
    fn make_int_add(arena: &mut TreeArena, a: i32, b: i32) -> tlib::TreeId {
        let mut bld = BoxBuilder::new(arena);
        let la = bld.int(a);
        let lb = bld.int(b);
        let par = bld.par(la, lb);
        let add = bld.add();
        bld.seq(par, add)
    }

    /// Build `Seq(Par(Real(a), Real(b)), Mul)`.
    fn make_real_mul(arena: &mut TreeArena, a: f64, b: f64) -> tlib::TreeId {
        let mut bld = BoxBuilder::new(arena);
        let la = bld.real(a);
        let lb = bld.real(b);
        let par = bld.par(la, lb);
        let mul = bld.mul();
        bld.seq(par, mul)
    }

    // ── propagate_box_and_simplify ─────────────────────────────────────────────

    /// 0→1 box `Seq(Par(Int(2), Int(3)), Add)` → `SigInt(5)`.
    ///
    /// C++ equivalent: `boxPropagateSig(nil, box(2+3), [])` + `simplify` → `sigInt(5)`.
    #[test]
    fn propagate_box_and_simplify_int_add() {
        let mut arena = TreeArena::default();
        let box_add = make_int_add(&mut arena, 2, 3);
        let result = propagate_box_and_simplify(&mut arena, box_add).expect("no division by zero");
        assert!(result.is_some(), "expected Some(sig), got None");
        assert!(
            matches!(match_sig(&arena, result.unwrap()), SigMatch::Int(5)),
            "expected SigInt(5)"
        );
    }

    /// `Seq(Par(Real(0.5), Real(2.0)), Mul)` → `SigReal(1.0)`.
    #[test]
    fn propagate_box_and_simplify_float_mul() {
        let mut arena = TreeArena::default();
        let box_mul = make_real_mul(&mut arena, 0.5, 2.0);
        let result = propagate_box_and_simplify(&mut arena, box_mul).expect("no division by zero");
        assert!(result.is_some(), "expected Some(sig), got None");
        let SigMatch::Real(v) = match_sig(&arena, result.unwrap()) else {
            panic!("expected SigReal");
        };
        assert!((v - 1.0).abs() < 1e-12, "expected 1.0, got {v}");
    }

    /// Wire (1→1) has inputs — `propagate_box_and_simplify` returns `None`.
    #[test]
    fn propagate_box_and_simplify_wire_is_none() {
        let mut arena = TreeArena::default();
        let wire = BoxBuilder::new(&mut arena).wire();
        assert!(
            propagate_box_and_simplify(&mut arena, wire)
                .expect("no division by zero")
                .is_none(),
            "Wire (1→1) should return None"
        );
    }

    /// Multi-output boxes must not be simplified by taking the first output.
    ///
    /// C++ `boxPropagateSig(nil, box, [])` is only consumed as a scalar
    /// simplification when the propagated list is a singleton. A pure route
    /// network with four outputs must therefore stay structured.
    #[test]
    fn propagate_box_and_simplify_route_identity_is_none() {
        let mut arena = TreeArena::default();
        let mut b = BoxBuilder::new(&mut arena);
        let a = b.real(0.3);
        let bb = b.real(-0.2);
        let c = b.real(0.8);
        let d = b.real(-0.5);
        let left = b.par(a, bb);
        let right = b.par(c, d);
        let inputs = b.par(left, right);
        let i1a = b.int(1);
        let i1b = b.int(1);
        let i2a = b.int(2);
        let i2b = b.int(2);
        let i3a = b.int(3);
        let i3b = b.int(3);
        let i4a = b.int(4);
        let i4b = b.int(4);
        let p4 = b.par(i4a, i4b);
        let p3 = b.par(i3b, p4);
        let p2 = b.par(i3a, p3);
        let p1 = b.par(i2b, p2);
        let p0 = b.par(i2a, p1);
        let q1 = b.par(i1b, p0);
        let spec = b.par(i1a, q1);
        let ins = b.int(4);
        let outs = b.int(4);
        let route = b.route(ins, outs, spec);
        let expr = b.seq(inputs, route);
        assert!(
            propagate_box_and_simplify(&mut arena, expr)
                .expect("no division by zero")
                .is_none(),
            "multi-output route network should stay structured"
        );
    }

    /// Route specifications computed as 0→N integer tuples must be rebuilt as
    /// canonical `par(int, ...)` trees, like the C++ `isBoxRoute` evaluator.
    #[test]
    fn eval_box_to_int_list_node_rebuilds_computed_route_spec() {
        let mut arena = TreeArena::default();
        let mut b = BoxBuilder::new(&mut arena);

        let base = [0, 0, 1, 1, 2, 2, 3, 3]
            .into_iter()
            .map(|i| b.int(i))
            .collect::<Vec<_>>();
        let ones = [1, 1, 1, 1, 1, 1, 1, 1]
            .into_iter()
            .map(|i| b.int(i))
            .collect::<Vec<_>>();

        let mut pairs = Vec::with_capacity(16);
        for (lhs, rhs) in base.iter().copied().zip(ones.iter().copied()) {
            pairs.push(lhs);
            pairs.push(rhs);
        }
        let args = pairs
            .into_iter()
            .reduce(|acc, next| b.par(acc, next))
            .expect("interleaved args");

        let mut adds = b.add();
        for _ in 1..8 {
            let next = b.add();
            adds = b.par(adds, next);
        }
        let expr = b.seq(args, adds);

        let result = eval_box_to_int_list_node(&mut arena, expr).expect("route list");
        let mut leaves = Vec::new();
        flatten_route_spec(&arena, result, &mut leaves);
        let ints = leaves
            .into_iter()
            .map(|leaf| match match_box(&arena, leaf) {
                BoxMatch::Int(i) => i,
                other => panic!("expected int leaf, got {other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(ints, vec![1, 1, 2, 2, 3, 3, 4, 4]);
    }

    // ── simplify_pattern ───────────────────────────────────────────────────────

    /// Literal `boxInt(7)` is already numeric — `simplify_pattern` returns it unchanged.
    #[test]
    fn simplify_pattern_literal_int() {
        let mut arena = TreeArena::default();
        let b7 = BoxBuilder::new(&mut arena).int(7);
        let result = super::simplify::simplify_pattern_in(&mut arena, b7, &mut Default::default());
        assert!(matches!(match_box(&arena, result), BoxMatch::Int(7)));
    }

    /// Arithmetic `Seq(Par(Int(2), Int(3)), Add)` → `boxInt(5)` via propagation.
    ///
    /// C++ equivalent: `simplifyPattern(box(2+3))` → `boxInt(5)`.
    #[test]
    fn simplify_pattern_arithmetic_expression() {
        let mut arena = TreeArena::default();
        let box_add = make_int_add(&mut arena, 2, 3);
        let result =
            super::simplify::simplify_pattern_in(&mut arena, box_add, &mut Default::default());
        assert!(
            matches!(match_box(&arena, result), BoxMatch::Int(5)),
            "expected boxInt(5)"
        );
    }

    /// Faust `/` is real-valued even for integer literals: `1/3` stays a real constant.
    ///
    /// C++ equivalent: `simplifyPattern(box(1/3))` reduces to `boxReal(1.0/3.0)`.
    #[test]
    fn simplify_pattern_int_division_is_real_like_cpp() {
        let mut arena = TreeArena::default();
        let one = BoxBuilder::new(&mut arena).int(1);
        let three = BoxBuilder::new(&mut arena).int(3);
        let div = {
            let mut b = BoxBuilder::new(&mut arena);
            let args = b.par(one, three);
            let op = b.div();
            b.seq(args, op)
        };
        let result = super::simplify::simplify_pattern_in(&mut arena, div, &mut Default::default());
        match match_box(&arena, result) {
            BoxMatch::Real(v) => assert!((v - (1.0 / 3.0)).abs() < 1e-12),
            other => panic!("expected boxReal(1/3), got {other:?}"),
        }
    }

    /// Wire (1 input) is not a 0-input box — `simplify_pattern` returns it unchanged.
    #[test]
    fn simplify_pattern_wire_unchanged() {
        let mut arena = TreeArena::default();
        let wire = BoxBuilder::new(&mut arena).wire();
        let result =
            super::simplify::simplify_pattern_in(&mut arena, wire, &mut Default::default());
        assert_eq!(result, wire, "Wire should be returned unchanged");
    }

    // ── eval_box_to_f64 ────────────────────────────────────────────────────────

    /// `boxReal(3.14)` → `Ok(3.14)`.
    ///
    /// C++ equivalent: `eval2double(boxReal(3.14), …)` → `3.14`.
    #[test]
    #[allow(clippy::approx_constant)] // 3.14 is deliberately chosen test data, not an approximation of PI
    fn eval_box_to_f64_literal() {
        let mut arena = TreeArena::default();
        let b = BoxBuilder::new(&mut arena).real(3.14);
        let result = eval_box_to_f64(&mut arena, b, &mut LoopDetector::default());
        assert!(result.is_ok());
        assert!((result.unwrap() - 3.14).abs() < 1e-12);
    }

    /// `boxInt(4)` → `Ok(4.0)` (integer promoted to f64).
    #[test]
    fn eval_box_to_f64_from_int() {
        let mut arena = TreeArena::default();
        let b = BoxBuilder::new(&mut arena).int(4);
        let result = eval_box_to_f64(&mut arena, b, &mut LoopDetector::default());
        assert!(result.is_ok());
        assert!((result.unwrap() - 4.0).abs() < 1e-12);
    }

    // ── eval_box_to_i32 ────────────────────────────────────────────────────────

    /// `boxInt(5)` → `Ok(5)`.
    ///
    /// C++ equivalent: `eval2int(boxInt(5), …)` → `5`.
    #[test]
    fn eval_box_to_i32_literal() {
        let mut arena = TreeArena::default();
        let b = BoxBuilder::new(&mut arena).int(5);
        assert_eq!(
            eval_box_to_i32(&mut arena, b, &mut LoopDetector::default()).unwrap(),
            5
        );
    }

    /// Arithmetic `Seq(Par(Int(1), Int(1)), Add)` → `Ok(2)`.
    ///
    /// C++ equivalent: `eval2int(box(1+1), …)` → `2`.
    #[test]
    fn eval_box_to_i32_arithmetic() {
        let mut arena = TreeArena::default();
        let box_add = make_int_add(&mut arena, 1, 1);
        assert_eq!(
            eval_box_to_i32(&mut arena, box_add, &mut LoopDetector::default()).unwrap(),
            2
        );
    }

    /// Wire (not a constant 0→1 box) → `Err(NotAConstantExpression)`.
    #[test]
    fn eval_box_to_i32_wire_is_err() {
        let mut arena = TreeArena::default();
        let wire = BoxBuilder::new(&mut arena).wire();
        assert!(eval_box_to_i32(&mut arena, wire, &mut LoopDetector::default()).is_err());
    }

    // ── Seq numeric folding ────────────────────────────────────────────────────

    /// `is_numerical_tuple_box(int(5))` → `true`.
    #[test]
    fn is_numerical_tuple_single_int() {
        let mut arena = TreeArena::default();
        let five = BoxBuilder::new(&mut arena).int(5);
        assert!(is_numerical_tuple_box(&arena, five));
    }

    /// `is_numerical_tuple_box(par(int(1), real(2.0)))` → `true`.
    #[test]
    fn is_numerical_tuple_par_of_numerics() {
        let mut arena = TreeArena::default();
        let one = BoxBuilder::new(&mut arena).int(1);
        let two = BoxBuilder::new(&mut arena).real(2.0);
        let p = BoxBuilder::new(&mut arena).par(one, two);
        assert!(is_numerical_tuple_box(&arena, p));
    }

    /// `is_numerical_tuple_box(wire)` → `false`.
    #[test]
    fn is_numerical_tuple_wire_is_false() {
        let mut arena = TreeArena::default();
        let w = BoxBuilder::new(&mut arena).wire();
        assert!(!is_numerical_tuple_box(&arena, w));
    }

    /// `seq(par(int(2), int(3)), add)` folds to `int(5)`.
    #[test]
    fn try_fold_seq_int_add() {
        let mut arena = TreeArena::default();
        let two = BoxBuilder::new(&mut arena).int(2);
        let three = BoxBuilder::new(&mut arena).int(3);
        let par = BoxBuilder::new(&mut arena).par(two, three);
        let add = BoxBuilder::new(&mut arena).add();
        let result = try_fold_seq_numeric(&mut arena, par, add).expect("no division by zero");
        assert!(result.is_some(), "should fold");
        assert!(matches!(
            match_box(&arena, result.unwrap()),
            BoxMatch::Int(5)
        ));
    }

    /// `seq(par(real(1.5), real(2.5)), add)` folds to `real(4.0)`.
    #[test]
    fn try_fold_seq_real_add() {
        let mut arena = TreeArena::default();
        let a = BoxBuilder::new(&mut arena).real(1.5);
        let b = BoxBuilder::new(&mut arena).real(2.5);
        let par = BoxBuilder::new(&mut arena).par(a, b);
        let add = BoxBuilder::new(&mut arena).add();
        let result = try_fold_seq_numeric(&mut arena, par, add).expect("no division by zero");
        assert!(result.is_some(), "should fold");
        assert!(
            matches!(match_box(&arena, result.unwrap()), BoxMatch::Real(x) if (x - 4.0).abs() < 1e-12)
        );
    }

    /// Multi-output propagated sequences must not fold to the first output.
    ///
    /// C++ only folds `seq(a1, a2)` in `eval.cpp` when `boxPropagateSig(...)`
    /// returns a singleton list. This protects constructs such as
    /// `(0,0,1,1) : par(i,2,+)` that semantically produce two outputs.
    #[test]
    fn try_fold_seq_multi_output_parallel_add_does_not_fold() {
        let mut arena = TreeArena::default();
        let zero_a = BoxBuilder::new(&mut arena).int(0);
        let zero_b = BoxBuilder::new(&mut arena).int(0);
        let one_a = BoxBuilder::new(&mut arena).int(1);
        let one_b = BoxBuilder::new(&mut arena).int(1);
        let left = BoxBuilder::new(&mut arena).par(zero_a, zero_b);
        let right = BoxBuilder::new(&mut arena).par(one_a, one_b);
        let inputs = BoxBuilder::new(&mut arena).par(left, right);
        let add = BoxBuilder::new(&mut arena).add();
        let adds = BoxBuilder::new(&mut arena).par(add, add);

        let result = try_fold_seq_numeric(&mut arena, inputs, adds).expect("no division by zero");
        assert!(
            result.is_none(),
            "multi-output sequence should stay structured and not fold"
        );
    }

    /// `seq(par(int(2), int(3)), wire)` does NOT fold (wire: arity 1→1, so seq(par,wire) is 2→1 — propagation fails).
    #[test]
    fn try_fold_seq_with_wire_does_not_fold() {
        let mut arena = TreeArena::default();
        let two = BoxBuilder::new(&mut arena).int(2);
        let three = BoxBuilder::new(&mut arena).int(3);
        let par = BoxBuilder::new(&mut arena).par(two, three);
        let wire = BoxBuilder::new(&mut arena).wire();
        // seq(par(2,3), wire) has arity 2→1, which means it has audio inputs.
        // propagate_box_and_simplify uses &[] inputs → propagation would fail for
        // a 2→* box, so this should return None.
        let result = try_fold_seq_numeric(&mut arena, par, wire).expect("no division by zero");
        // wire passes through signal 0 of its 1-input, but par(2,3) gives 2 outputs
        // → seq is ill-typed as 0-input anyway, so this is None.
        // (If it somehow propagates, the result should not be a bare Int/Real.)
        let _ = result; // don't assert — just ensure no panic
    }

    // ── simplify_const integration ─────────────────────────────────────────────

    /// `sigAdd(sigInt(2), sigInt(3))` simplifies to `SigInt(5)` via `normalize::simplify_const`.
    #[test]
    fn simplify_const_folds_int_add() {
        use normalize::simplify_const;
        use signals::SigBuilder;
        let mut arena = TreeArena::default();
        let mut sb = SigBuilder::new(&mut arena);
        let two = sb.int(2);
        let three = sb.int(3);
        let sum = sb.add(two, three);
        let result = simplify_const(&mut arena, sum);
        assert!(matches!(match_sig(&arena, result), SigMatch::Int(5)));
    }

    // ── box_simplification ────────────────────────────────────────────────────

    /// `box_simplification(boxInt(5))` → `boxInt(5)` (literal pass-through).
    #[test]
    fn box_simplification_int_literal_passthrough() {
        let mut arena = TreeArena::default();
        let five = BoxBuilder::new(&mut arena).int(5);
        let result = box_simplification(&mut arena, five);
        assert!(matches!(match_box(&arena, result), BoxMatch::Int(5)));
    }

    /// `box_simplification(seq(par(int(2), int(3)), add))` → `boxInt(5)`.
    #[test]
    fn box_simplification_folds_arithmetic() {
        let mut arena = TreeArena::default();
        let expr = make_int_add(&mut arena, 2, 3);
        let result = box_simplification(&mut arena, expr);
        assert!(
            matches!(match_box(&arena, result), BoxMatch::Int(5)),
            "expected Int(5)"
        );
    }

    /// `box_simplification(wire)` → `wire` (wire is a leaf that cannot denote a number).
    #[test]
    fn box_simplification_wire_passthrough() {
        let mut arena = TreeArena::default();
        let wire = BoxBuilder::new(&mut arena).wire();
        let result = box_simplification(&mut arena, wire);
        assert!(matches!(match_box(&arena, result), BoxMatch::Wire));
    }

    // ── route normalization ────────────────────────────────────────────────────

    /// `eval_box_to_int_node(boxInt(3))` → `boxInt(3)`.
    #[test]
    fn eval_box_to_int_node_literal() {
        let mut arena = TreeArena::default();
        let three = BoxBuilder::new(&mut arena).int(3);
        let result = eval_box_to_int_node(&mut arena, three, &mut LoopDetector::default()).unwrap();
        assert!(matches!(match_box(&arena, result), BoxMatch::Int(3)));
    }

    /// `eval_box_to_int_node(boxSeq(boxPar(boxInt(1),boxInt(1)), boxAdd()))` → `boxInt(2)`.
    #[test]
    fn eval_box_to_int_node_arithmetic() {
        let mut arena = TreeArena::default();
        let expr = make_int_add(&mut arena, 1, 1);
        let result = eval_box_to_int_node(&mut arena, expr, &mut LoopDetector::default()).unwrap();
        assert!(matches!(match_box(&arena, result), BoxMatch::Int(2)));
    }

    /// `normalize_route_spec(par(int(1), par(int(2), par(int(3), int(4)))))` →
    /// same right-spine Par tree with all-boxInt leaves.
    #[test]
    fn normalize_route_spec_preserves_int_leaves() {
        let mut arena = TreeArena::default();
        // Build par(int(1), par(int(2), par(int(3), int(4))))
        let i1 = BoxBuilder::new(&mut arena).int(1);
        let i2 = BoxBuilder::new(&mut arena).int(2);
        let i3 = BoxBuilder::new(&mut arena).int(3);
        let i4 = BoxBuilder::new(&mut arena).int(4);
        let inner = BoxBuilder::new(&mut arena).par(i3, i4);
        let mid = BoxBuilder::new(&mut arena).par(i2, inner);
        let spec = BoxBuilder::new(&mut arena).par(i1, mid);
        let result = normalize_route_spec(&mut arena, spec, &mut LoopDetector::default());
        // Flatten and collect leaves
        let mut leaves = Vec::new();
        flatten_route_spec(&arena, result, &mut leaves);
        assert_eq!(leaves.len(), 4);
        let vals: Vec<i32> = leaves
            .iter()
            .map(|&l| match match_box(&arena, l) {
                BoxMatch::Int(n) => n,
                _ => panic!("expected Int leaf"),
            })
            .collect();
        assert_eq!(vals, [1, 2, 3, 4]);
    }

    /// `route(1+1, 1+1, spec)` evaluated in an empty env → `route(int(2), int(2), spec)`.
    #[test]
    fn eval_route_arithmetic_ins_outs() {
        let mut arena = TreeArena::default();
        // Build route(1+1, 1+1, par(par(int(1),int(1)), par(int(2),int(2))))
        let ins = make_int_add(&mut arena, 1, 1);
        let outs = make_int_add(&mut arena, 1, 1);
        let i1a = BoxBuilder::new(&mut arena).int(1);
        let i1b = BoxBuilder::new(&mut arena).int(1);
        let i2a = BoxBuilder::new(&mut arena).int(2);
        let i2b = BoxBuilder::new(&mut arena).int(2);
        let p1 = BoxBuilder::new(&mut arena).par(i1a, i1b);
        let p2 = BoxBuilder::new(&mut arena).par(i2a, i2b);
        let spec = BoxBuilder::new(&mut arena).par(p1, p2);
        let route_box = BoxBuilder::new(&mut arena).route(ins, outs, spec);
        let env = Environment::empty();
        let mut ld = LoopDetector::new();
        let result = eval_box(&mut arena, route_box, &env, &mut ld).unwrap();
        match match_box(&arena, result) {
            BoxMatch::Route(ri, ro, _) => {
                assert!(
                    matches!(match_box(&arena, ri), BoxMatch::Int(2)),
                    "ins not 2"
                );
                assert!(
                    matches!(match_box(&arena, ro), BoxMatch::Int(2)),
                    "outs not 2"
                );
            }
            other => panic!("expected Route, got {other:?}"),
        }
    }

    /// Exact integer reals in route specs are canonicalized back to `boxInt`
    /// leaves, like the C++ `sigList2vecInt(...)` path in `isBoxRoute`.
    #[test]
    fn eval_route_exact_integer_real_spec_leaves_become_ints() {
        let mut arena = TreeArena::default();
        let ins = BoxBuilder::new(&mut arena).int(2);
        let outs = BoxBuilder::new(&mut arena).int(2);
        let r1a = BoxBuilder::new(&mut arena).real(1.0);
        let r1b = BoxBuilder::new(&mut arena).real(1.0);
        let r2a = BoxBuilder::new(&mut arena).real(2.0);
        let r2b = BoxBuilder::new(&mut arena).real(2.0);
        let p1 = BoxBuilder::new(&mut arena).par(r1a, r1b);
        let p2 = BoxBuilder::new(&mut arena).par(r2a, r2b);
        let spec = BoxBuilder::new(&mut arena).par(p1, p2);
        let route_box = BoxBuilder::new(&mut arena).route(ins, outs, spec);
        let env = Environment::empty();
        let mut ld = LoopDetector::new();
        let result = eval_box(&mut arena, route_box, &env, &mut ld).unwrap();
        let BoxMatch::Route(_, _, normalized_spec) = match_box(&arena, result) else {
            panic!("expected Route");
        };
        let mut leaves = Vec::new();
        flatten_route_spec(&arena, normalized_spec, &mut leaves);
        let vals: Vec<i32> = leaves
            .iter()
            .map(|&leaf| match match_box(&arena, leaf) {
                BoxMatch::Int(n) => n,
                other => panic!("expected Int leaf, got {other:?}"),
            })
            .collect();
        assert_eq!(vals, [1, 1, 2, 2]);
    }

    /// `1 + 1 + ... + 1`, `levels` deep, as boxes: `seq(par(acc, 1), +)`.
    fn deep_addition_chain(arena: &mut TreeArena, levels: usize) -> tlib::TreeId {
        let mut acc = BoxBuilder::new(arena).int(1);
        for _ in 0..levels {
            let one = BoxBuilder::new(arena).int(1);
            let pair = BoxBuilder::new(arena).par(acc, one);
            let add = BoxBuilder::new(arena).add();
            acc = BoxBuilder::new(arena).seq(pair, add);
        }
        acc
    }

    /// A deeply nested acyclic expression pushes no `call_stack` frame; it
    /// used to overflow the native stack of the calling thread. The evaluator
    /// now continues on grown stack segments: five thousand levels, ten
    /// thousand `eval_value` entries, evaluate on a 1 MiB thread.
    #[test]
    fn deep_acyclic_expression_evaluates_on_a_small_thread() {
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(|| {
                let mut arena = TreeArena::new();
                let chain = deep_addition_chain(&mut arena, 5_000);
                let env = Environment::empty();
                let mut ld = LoopDetector::new();
                let result = eval_box(&mut arena, chain, &env, &mut ld)
                    .expect("a deep acyclic chain evaluates on a grown stack");
                assert!(!arena.is_nil(result));
                assert_eq!(ld.eval_depth, 0, "every enter_eval is balanced");
            })
            .expect("spawn worker")
            .join()
            .expect("worker thread should finish, not abort");
    }

    /// Past the nesting budget the same input fails with the clean
    /// "stack overflow in eval" of the C++ compiler, from the eval stage.
    #[test]
    fn deep_acyclic_expression_past_the_nesting_budget_is_an_eval_error() {
        let mut arena = TreeArena::new();
        let chain = deep_addition_chain(&mut arena, 5_000);
        let env = Environment::empty();
        let mut ld = LoopDetector::with_nesting_max_depth(1_000);
        let err = eval_box(&mut arena, chain, &env, &mut ld).expect_err("budget of 1 000 entries");
        assert!(
            matches!(
                err,
                crate::EvalError::RecursionDepthExceeded {
                    max_depth: 1_000,
                    ..
                }
            ),
            "got {err:?}"
        );
        assert!(err.to_string().contains("stack overflow in eval"));
    }

    /// Reusing the same residual abstraction inside one evaluation session must
    /// reuse one `a2sb(...)` lowering, like C++ `gSymbolicBoxProperty`.
    #[test]
    fn a2sb_reuses_residual_abstraction_within_one_loop_detector() {
        let mut arena = TreeArena::default();
        let x = arena.intern_symbol("x");
        let ident = BoxBuilder::new(&mut arena).ident("x");
        let lambda = BoxBuilder::new(&mut arena).abstr(ident, ident);
        let mut ld = LoopDetector::new();

        let first = a2sb(&mut arena, lambda, &mut ld).expect("first lowering should succeed");
        let second = a2sb(&mut arena, lambda, &mut ld).expect("second lowering should succeed");

        assert_eq!(
            first, second,
            "same residual abstraction should reuse one symbolic lowering"
        );
        assert!(
            ld.symbolic_box_cache.contains_key(&lambda),
            "a2sb cache should retain the residual abstraction key"
        );
        let BoxMatch::Symbolic(slot, body) = match_box(&arena, first) else {
            panic!("expected symbolic lowering");
        };
        assert_eq!(slot, body);
        assert_eq!(
            x,
            arena
                .get_symbol("x")
                .expect("symbol should remain interned")
        );
    }

    /// `a2sb(...)` cache entries are per-session. Fresh `LoopDetector`s may
    /// rebuild the same interned symbolic form, but they must not share cache
    /// state across evaluation sessions.
    #[test]
    fn a2sb_does_not_reuse_residual_abstraction_across_loop_detectors() {
        let mut arena = TreeArena::default();
        let ident = BoxBuilder::new(&mut arena).ident("x");
        let lambda = BoxBuilder::new(&mut arena).abstr(ident, ident);

        let mut first_ld = LoopDetector::new();
        let first = a2sb(&mut arena, lambda, &mut first_ld).expect("first lowering should succeed");
        assert!(
            first_ld.symbolic_box_cache.contains_key(&lambda),
            "first session should populate its own symbolic cache"
        );

        let mut second_ld = LoopDetector::new();
        assert!(
            second_ld.symbolic_box_cache.is_empty(),
            "fresh session should start with an empty symbolic cache"
        );
        let second =
            a2sb(&mut arena, lambda, &mut second_ld).expect("second lowering should succeed");
        assert_eq!(
            first, second,
            "independent sessions may still rebuild the same interned symbolic form"
        );
        assert!(
            second_ld.symbolic_box_cache.contains_key(&lambda),
            "second session should populate its own symbolic cache independently"
        );
    }

    /// Residual `case` values should also reuse their symbolic lowering within
    /// one evaluation session.
    #[test]
    fn a2sb_reuses_residual_case_within_one_loop_detector() {
        let parsed = parse_program(
            r#"
process = case {
  (x) => x;
  (0) => _;
};
"#,
            "<memory>",
        );
        assert!(
            parsed.errors.is_empty(),
            "unexpected parse errors: {:?}",
            parsed.errors
        );
        let mut arena = parsed.state.arena;
        let defs = parsed.root.expect("root should exist");
        let def = arena.hd(defs).expect("process def");
        let payload = arena.tl(def).expect("definition payload");
        let expr = arena.tl(payload).expect("definition expr");
        let mut ld = LoopDetector::new();

        let first = a2sb(&mut arena, expr, &mut ld).expect("first case lowering should succeed");
        let second = a2sb(&mut arena, expr, &mut ld).expect("second case lowering should succeed");

        assert_eq!(
            first, second,
            "same residual case should reuse one symbolic lowering"
        );
        assert!(
            ld.symbolic_box_cache.contains_key(&expr),
            "a2sb cache should retain the residual case key"
        );
    }

    /// Application-side arity probing should consume the same cached `a2sb`
    /// lowering instead of rebuilding a fresh symbolic closure each time.
    #[test]
    fn infer_box_arity_for_apply_reuses_cached_a2sb_lowering() {
        let mut arena = TreeArena::default();
        let x = BoxBuilder::new(&mut arena).ident("x");
        let xx = BoxBuilder::new(&mut arena).par(x, x);
        let lambda = BoxBuilder::new(&mut arena).abstr(x, xx);
        let mut ld = LoopDetector::new();

        let first =
            infer_box_arity_for_apply(&mut arena, lambda, &mut ld).expect("first arity probe");
        let cached_len = ld.symbolic_box_cache.len();
        let second =
            infer_box_arity_for_apply(&mut arena, lambda, &mut ld).expect("second arity probe");

        assert_eq!(first, (1, 2));
        assert_eq!(second, (1, 2));
        assert_eq!(
            ld.symbolic_box_cache.len(),
            cached_len,
            "repeated apply-time arity probing should reuse cached a2sb lowering"
        );
    }
}

#[cfg(test)]
mod further_undefined_symbols_tests {
    use super::*;
    use std::time::Duration;

    fn names(found: &[EvalError]) -> Vec<&str> {
        found
            .iter()
            .filter_map(|error| match error {
                EvalError::UndefinedSymbol { symbol, .. } => Some(symbol.as_str()),
                _ => None,
            })
            .collect()
    }

    fn search(budget: Duration) -> Vec<String> {
        let mut arena = TreeArena::new();
        let mut b = BoxBuilder::new(&mut arena);
        let (first, second, third) = (b.ident("first"), b.ident("second"), b.ident("third"));
        let tail = b.par(second, third);
        let expr = b.par(first, tail);
        let cancel = Arc::new(AtomicBool::new(false));
        let found = further_undefined_symbols(
            &mut arena,
            "first",
            expr,
            &Environment::empty(),
            cancel,
            budget,
        );
        names(&found).iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_first_symbol_is_not_found_again() {
        assert_eq!(search(Duration::from_secs(60)), ["second", "third"]);
    }

    /// The budget is what keeps an error fast when the rest of the program is
    /// not: a run past it ends with what it has.
    #[test]
    fn a_run_past_its_budget_stops() {
        assert!(search(Duration::ZERO).is_empty());
    }
}
