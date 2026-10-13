//! Evaluator error types and diagnostic conversions.

use std::fmt::{Display, Formatter};
use std::path::PathBuf;

use diagnostics::codes;
use diagnostics::{Diagnostic, DiagnosticBundle, Severity, Stage, ToDiagnostic};
use tlib::TreeId;

use crate::suggestions::{SymbolSuggestion, rank_similar_names};

/// A non-fatal finding of the evaluator.
///
/// The compiler reports these under its semantic-warnings option, the class
/// the reference compiler prints under `-wall`; they never change the result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvalWarning {
    /// A widget modulation whose target matches no widget of its body. The
    /// body is left as it is, with a dangling extra input when the modulator
    /// has two inputs, as the reference compiler does.
    ///
    /// C++ equivalent: `WARNING : no modulation of: '...' took place in: ...`
    /// pushed on `gWarningMessages` by the modulation branch of `eval.cpp`.
    ModulationNoMatch {
        /// The modulation node.
        node: TreeId,
        /// The evaluated target, as the program wrote it (interpolated).
        target: String,
    },
    /// A `[scale:...]` metadata that a slider or a nentry cannot follow over
    /// its range. The widget is kept as it is.
    ///
    /// C++ equivalent: the `WARNING : [scale:...] ...` messages pushed on
    /// `gWarningMessages` by `SignalChecker::checkScale`
    /// (`compiler/transform/sigPromotion.cpp`, Faust `master-dev` `0fc389b66`,
    /// not in the pinned reference), printed under `-wall`. C++ checks the
    /// widgets of the signals that reach the outputs; the evaluator checks
    /// every widget it builds, once per label, scale and range.
    SliderScaleNotFollowed {
        /// The source widget node.
        node: TreeId,
        /// `hslider`, `vslider` or `nentry`.
        kind: &'static str,
        /// The widget label, metadata included, as evaluated.
        label: String,
        /// The value of the `scale` metadata.
        scale: String,
        /// Why the scale cannot be followed.
        issue: ScaleIssue,
        /// `f64::to_bits` of the minimum.
        min_bits: u64,
        /// `f64::to_bits` of the maximum.
        max_bits: u64,
    },
}

/// Why a slider cannot follow its `[scale:...]` metadata, for
/// [`EvalWarning::SliderScaleNotFollowed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScaleIssue {
    /// `[scale:log]` with min = 0 and max > 0: log(0) is not defined. The C++
    /// architectures (`ValueConverter.h`) use a floor 60 dB under max.
    LogZeroMinimum,
    /// `[scale:log]` over a range that is not positive (min < 0, or both
    /// bounds 0): the scale has no meaning, and the C++ architectures use a
    /// linear scale.
    LogNotPositive,
    /// `[scale:exp]` over a range wider than [`EXP_SCALE_MAX_WIDTH`]: the lower
    /// half of the range takes less than 0.1% of the travel of the slider.
    ExpTooWide,
    /// A scale other than `lin`, `log` and `exp`, which the architectures
    /// treat as linear.
    Unknown,
}

/// The widest range, max - min, over which a `[scale:exp]` slider is not
/// reported: `exp(value)` is linear in the position of the slider, so the
/// lower half of the range takes `1/(1+exp((max-min)/2))` of its travel, which
/// is 0.1% for a width of `2*ln(999)`, about 13.8.
pub const EXP_SCALE_MAX_WIDTH: f64 = 13.813_509_557_297_108;

impl ScaleIssue {
    /// The issue of a slider with this `scale` over `[min, max]`, `min <= max`,
    /// or `None` when the scale can be followed.
    ///
    /// Source provenance (C++): `SignalChecker::checkScale` in
    /// `compiler/transform/sigPromotion.cpp`.
    #[must_use]
    pub fn of(scale: &str, min: f64, max: f64) -> Option<Self> {
        match scale {
            "lin" => None,
            "log" if min > 0.0 => None,
            "log" if min == 0.0 && max > 0.0 => Some(Self::LogZeroMinimum),
            "log" => Some(Self::LogNotPositive),
            "exp" if max - min <= EXP_SCALE_MAX_WIDTH => None,
            "exp" => Some(Self::ExpTooWide),
            _ => Some(Self::Unknown),
        }
    }
}

/// Side results of an evaluation, returned by [`eval`](crate::eval) alongside
/// the evaluated box tree.
///
/// Unlike C++, which keeps them in `gGlobal`, they are collected locally and
/// returned by value. The C++ evaluator profiling counters (`gStats.fEnv*`,
/// printed only by the `-lang fir` output of a `FIR_BUILD` compiler) have no
/// counterpart: nothing in `faust-rs` read them, and fields that were never
/// populated were removed on 2026-10-18.
#[derive(Clone, Debug, Default)]
pub struct EvalStats {
    /// Non-fatal findings collected during the evaluation, in order.
    pub warnings: Vec<EvalWarning>,
    /// Definition-name map: evaluated `BoxId` → source definition name.
    ///
    /// Populated during eval whenever a named closure is forced to a concrete box.
    /// Used by the SVG draw module to label / fold named sub-diagrams.
    ///
    /// C++ equivalent: the property set by `setDefNameProperty(result, id)` in
    /// `compiler/evaluate/eval.cpp`.
    pub def_names: std::collections::HashMap<tlib::TreeId, String>,
    /// For each composition box (`:`, `,`, `<:`, `:>`, `~`) the evaluation
    /// built, the source composition it was evaluated from, or `None` when
    /// two sources built the same box. Lets a later arity error point at the
    /// composition written in the program rather than inside a function the
    /// composition called.
    pub composition_origins: std::collections::HashMap<tlib::TreeId, Option<tlib::TreeId>>,
}

/// Evaluator error.
///
/// Each variant corresponds to a distinct failure mode of the evaluation phase. All variants
/// carry enough context to produce rich diagnostics via [`ToDiagnostic`].
///
/// # C++ correspondence
///
/// C++ errors are thrown as `faustexception` with a formatted string message and global
/// `gGlobal->gErrorCount` increment. The Rust model uses typed `Result<_, EvalError>` returns
/// with structured context, enabling richer diagnostics without global state.
///
/// | Rust variant | C++ trigger |
/// |---|---|
/// | `MissingProcessDefinition` | `evalerror("... process is not defined")` in `eval.cpp` |
/// | `UndefinedSymbol` | `evalerror("... unknown id")` in `eval.cpp` |
/// | `RedefinedSymbol` | `throw faustexception("redefinition of symbols …")` in `environment.cpp` |
/// | `LoopDetected` | `loopDetector::detect` in `loopDetector.cpp`: `endless evaluation cycle of <k> steps` |
/// | `RecursionDepthExceeded` | `stackOverflowDetector::detect()` in C++ loop detector |
/// Which depth guard of the evaluator stopped it
/// ([`EvalError::RecursionDepthExceeded`]).
///
/// API mapping status: `adapted`. C++ has one guard, a check of the stack
/// address (`stackOverflowDetector`); Rust bounds three logical depths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepthGuard {
    /// Nested applications of definitions, the frames the cycle detector
    /// tracks by identity (`FAUST_RS_DEFAULT_EVAL_MAX_DEPTH`).
    Definitions,
    /// Lowering the evaluated expression to a box (`a2sb`), bounded by the
    /// smaller of the definitions limit and the structural cap
    /// (`FAUST_RS_STRUCTURAL_HARD_MAX_DEPTH`).
    Structural,
    /// The syntactic nesting of the expression, entries of `eval`
    /// (`FAUST_RS_DEFAULT_EVAL_NESTING_DEPTH`).
    Nesting,
}

/// Where a depth limit of the evaluator came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepthLimitSource {
    /// The compiled default of this build profile.
    Default,
    /// The environment variable of the limit.
    Environment,
    /// The caller, through `LoopDetector::with_max_depth`.
    Api,
}

/// One depth limit and where it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepthLimit {
    /// The limit, in the guard's unit (frames or entries).
    pub value: usize,
    /// Where it came from.
    pub source: DepthLimitSource,
}

/// The depth guard that fired, and the three limits of the detector then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DepthContext {
    /// The guard that fired.
    pub guard: DepthGuard,
    /// `FAUST_RS_DEFAULT_EVAL_MAX_DEPTH`, or the caller's limit.
    pub definitions: DepthLimit,
    /// `FAUST_RS_STRUCTURAL_HARD_MAX_DEPTH`.
    pub structural: DepthLimit,
    /// `FAUST_RS_DEFAULT_EVAL_NESTING_DEPTH`.
    pub nesting: DepthLimit,
}

/// The variables of the three limits.
pub(crate) const EVAL_MAX_DEPTH_VAR: &str = "FAUST_RS_DEFAULT_EVAL_MAX_DEPTH";
pub(crate) const STRUCTURAL_MAX_DEPTH_VAR: &str = "FAUST_RS_STRUCTURAL_HARD_MAX_DEPTH";
pub(crate) const EVAL_NESTING_DEPTH_VAR: &str = "FAUST_RS_DEFAULT_EVAL_NESTING_DEPTH";

impl DepthContext {
    /// The guard's name in the diagnostics JSON facts.
    fn guard_name(&self) -> &'static str {
        match self.guard {
            DepthGuard::Definitions => "definitions",
            DepthGuard::Structural => "structural",
            DepthGuard::Nesting => "nesting",
        }
    }

    /// The variables whose limit bound, one unless the structural guard's
    /// two limits are equal.
    fn binding_variables(&self) -> Vec<&'static str> {
        match self.guard {
            DepthGuard::Definitions => vec![EVAL_MAX_DEPTH_VAR],
            DepthGuard::Nesting => vec![EVAL_NESTING_DEPTH_VAR],
            DepthGuard::Structural => {
                let (d, s) = (self.definitions.value, self.structural.value);
                match d.cmp(&s) {
                    std::cmp::Ordering::Less => vec![EVAL_MAX_DEPTH_VAR],
                    std::cmp::Ordering::Greater => vec![STRUCTURAL_MAX_DEPTH_VAR],
                    std::cmp::Ordering::Equal => {
                        vec![EVAL_MAX_DEPTH_VAR, STRUCTURAL_MAX_DEPTH_VAR]
                    }
                }
            }
        }
    }

    /// Whether a limit that bound is the compiled default, whose value
    /// depends on the build profile.
    fn binds_a_profile_default(&self) -> bool {
        let defaults = |limit: DepthLimit| limit.source == DepthLimitSource::Default;
        match self.guard {
            DepthGuard::Definitions => defaults(self.definitions),
            DepthGuard::Nesting => false,
            DepthGuard::Structural => self.binding_variables().iter().any(|var| match *var {
                EVAL_MAX_DEPTH_VAR => defaults(self.definitions),
                _ => defaults(self.structural),
            }),
        }
    }

    fn describe(var: &str, limit: DepthLimit) -> String {
        let source = match limit.source {
            DepthLimitSource::Default if cfg!(debug_assertions) => "default of this debug build",
            DepthLimitSource::Default => "default of this release build",
            DepthLimitSource::Environment => "set in the environment",
            DepthLimitSource::Api => "set by the caller",
        };
        format!("{} ({var}, {source})", limit.value)
    }

    /// What the guard counts, for the cause note.
    fn cause(&self, max_depth: usize) -> String {
        match self.guard {
            DepthGuard::Definitions => format!(
                "cause: definitions applied inside one another more than {max_depth} deep (frames of the cycle detector)"
            ),
            DepthGuard::Structural => format!(
                "cause: lowering the evaluated expression to a block diagram went more than {max_depth} levels deep"
            ),
            DepthGuard::Nesting => format!(
                "cause: the expression is nested more than {max_depth} evaluation levels deep (a binary operator costs two)"
            ),
        }
    }

    /// The limit that ran out, and where it came from.
    fn limit_note(&self, max_depth: usize) -> String {
        match self.guard {
            DepthGuard::Definitions => format!(
                "limit: {}",
                Self::describe(EVAL_MAX_DEPTH_VAR, self.definitions)
            ),
            DepthGuard::Nesting => format!(
                "limit: {}",
                Self::describe(EVAL_NESTING_DEPTH_VAR, self.nesting)
            ),
            DepthGuard::Structural => format!(
                "limit: {max_depth}, the smaller of the definitions limit {} and the structural cap {}",
                Self::describe(EVAL_MAX_DEPTH_VAR, self.definitions),
                Self::describe(STRUCTURAL_MAX_DEPTH_VAR, self.structural),
            ),
        }
    }

    /// The help: what to check, and how to raise the limit that bound.
    fn help(&self, max_depth: usize) -> String {
        let raise = self
            .binding_variables()
            .iter()
            .map(|var| format!("`{var}={}`", max_depth.saturating_mul(2)))
            .collect::<Vec<_>>()
            .join(" and ");
        match self.guard {
            DepthGuard::Nesting => format!(
                "a finite expression this deeply nested compiles with a higher limit ({raise}); a long chain is better written with an iteration (`sum`, `par`, `seq`)"
            ),
            DepthGuard::Definitions | DepthGuard::Structural => format!(
                "if the recursion is meant to end, check for a missing base case or a recursive call that does not move towards it; a finite program this deep compiles with a higher limit ({raise})"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Typed evaluator failure surface.
pub enum EvalError {
    MissingProcessDefinition {
        /// Requested top-level DSP entry-point name.
        entrypoint: String,
        /// Parser root definitions list, where a definition whose name is
        /// close to `entrypoint` is looked up to label it.
        definitions: TreeId,
        /// Deterministic list of top-level definition names available in this program.
        available_defs: Vec<String>,
    },
    UndefinedSymbol {
        symbol: String,
        /// Identifier node where resolution failed.
        node: TreeId,
        /// Names bound in the immediate lexical scope.
        local_scope: Vec<String>,
        /// Names visible across lexical parents.
        visible_scope: Vec<String>,
        /// Names bound at top-level.
        top_level_scope: Vec<String>,
        /// The other undefined symbols a further run reached. They do not
        /// decide anything: this error is the failure, and a symbol here may
        /// be in code the repaired program would not reach.
        further: Box<[EvalError]>,
    },
    MalformedDefinitionNode {
        node: TreeId,
    },
    MalformedListNode {
        node: TreeId,
    },
    MalformedCaseNode {
        node: TreeId,
    },
    EmptyArgumentList {
        /// Argument-list node that was expected to contain at least one item.
        node: TreeId,
    },
    NonIdentifierParameter {
        node: TreeId,
    },
    NonIdentifierIterationVariable {
        node: TreeId,
    },
    IterationCountNotInt {
        node: TreeId,
    },
    IterationCountTooLarge {
        value: i64,
    },
    NegativeIterationCount {
        value: i64,
    },
    /// `serializeout(N)` with `N = 0`: the primitive needs at least one lane.
    SerializeOutNoLanes {
        node: TreeId,
    },
    /// An `nffunction` signature rejected by evaluation.
    NFFunctionSignatureInvalid {
        node: TreeId,
        reason: String,
    },
    PatternArityMismatch {
        /// Case-rules root node used to evaluate matching.
        node: TreeId,
        expected: usize,
        got: usize,
    },
    PatternMatchFailed {
        /// Case-rules root node where no rule matched provided arguments.
        node: TreeId,
        /// Arguments consumed by the matcher, in application order.
        ///
        /// These are the already-simplified argument boxes the matcher actually
        /// dispatched on. They let the compiler facade render a rule/attempt
        /// trace without exposing evaluator environments or automaton state.
        arguments: Vec<TreeId>,
        /// The application refused, once the evaluation of its node knows it.
        application: Option<TreeId>,
        /// That application with the arguments the rules saw, as Faust.
        call: Option<String>,
    },
    /// Non-closure application received more arguments than the function input arity.
    TooManyArguments {
        /// The application, once the evaluation of its node has named it, and
        /// until then the function-like node receiving too many arguments.
        node: TreeId,
        expected: usize,
        got: usize,
        /// How the source names the function; `None` until that same point.
        function: Option<String>,
        /// Arguments left when the function refused them: those before were
        /// taken by its parameters.
        remaining: usize,
    },
    InvalidModulationLabel {
        node: TreeId,
    },
    InvalidLabelInterpolation {
        node: TreeId,
        ident: String,
        reason: &'static str,
    },
    InvalidModulationCircuit {
        node: TreeId,
        reason: &'static str,
    },
    InvalidSourceReference {
        node: TreeId,
        construct: &'static str,
    },
    /// `cinputs`, `cinput`, `coutputs` or `coutput` applied to an expression
    /// that does not evaluate to a closed block diagram. faust-rs extension.
    InvalidControlListOperand {
        node: TreeId,
        primitive: &'static str,
    },
    /// `cinput(i, e)` or `coutput(i, e)` with `i` negative or at or past the
    /// count. faust-rs extension.
    ControlIndexOutOfRange {
        node: TreeId,
        primitive: &'static str,
        index: i64,
        count: usize,
    },
    /// `cinput(i, e)` or `coutput(i, e)` with an `i` that is not a
    /// compile-time integer: `index` is its source text, `expression` that of
    /// `e` when `e` is one, the arguments then likely swapped. faust-rs
    /// extension.
    ControlIndexNotConstant {
        node: TreeId,
        primitive: &'static str,
        index: String,
        expression: Option<String>,
    },
    /// A wildcard modulation target (`"*"`, `"group/*"`) that matches no
    /// control input of its body. faust-rs extension: a literal target that
    /// matches nothing is only the warning [`EvalWarning::ModulationNoMatch`].
    ModulationWildcardNoMatch {
        node: TreeId,
        target: String,
    },
    SourceFileNotFound {
        node: TreeId,
        construct: &'static str,
        target: String,
        current_file: Option<PathBuf>,
        search_paths: Vec<PathBuf>,
    },
    SourceReaderFailure {
        node: TreeId,
        construct: &'static str,
        target: String,
        message: String,
    },
    SourceParseFailure {
        node: TreeId,
        construct: &'static str,
        path: PathBuf,
        /// Original parser diagnostics, including imported source snapshots.
        diagnostics: DiagnosticBundle,
    },
    ExpectedClosureValue {
        node: TreeId,
        context: &'static str,
    },
    /// A symbol is redefined with a **different** value within the same lexical scope layer.
    ///
    /// Identical redefinitions (same `first_def == second_def` by `TreeId` identity) are
    /// silently ignored, matching C++ `addLayerDef` behavior:
    /// ```cpp
    /// if (def == olddef) { /* silent — hash-consed equality */ }
    /// else { throw faustexception("redefinition of symbols are not allowed: …"); }
    /// ```
    ///
    /// This check is performed only within the **current scope layer** (`lookup_local`), so
    /// shadowing a name from an outer scope is allowed and does not trigger this error.
    RedefinedSymbol {
        /// The symbol name that was defined more than once.
        symbol: String,
        /// The name as the definition holds it, which carries the provenance of
        /// every definition of the symbol.
        name_node: TreeId,
        /// The `TreeId` of the first (original) definition.
        first_def: TreeId,
        /// The `TreeId` of the conflicting second definition.
        second_def: TreeId,
    },
    /// An evaluation cycle: a definition is entered again, in the same
    /// environment, while its own evaluation is in progress. `x = x;`, or
    /// `a = b + 1; b = c * 2; c = a;`.
    ///
    /// C++ `loopDetector::detect` finds it by sampling (every 400 steps, over
    /// the last 1024) and reports `endless evaluation cycle of <k> steps`;
    /// Rust detects it at once, by frame identity on `LoopDetector`, and
    /// names it.
    LoopDetected {
        /// The use that closes the cycle: the identifier of the definition
        /// entered again.
        node: TreeId,
        /// The definitions of the cycle, closed by the first one:
        /// `["process", "effect", "cut", "process"]`. Empty when unknown.
        cycle: Vec<String>,
    },
    /// A depth guard of the evaluator ran out ("stack overflow in eval", as
    /// C++ says when its stack check fires).
    RecursionDepthExceeded {
        /// The limit that ran out.
        max_depth: usize,
        /// Which guard fired, and the detector's limits.
        context: DepthContext,
    },
    /// A depth budget ran out in a recursion through a `case` whose argument
    /// is matched against numeric patterns but is not a compile-time number:
    /// no numeric rule can match it, every call takes the variable rule, and
    /// the recursion does not reach its base case. `f(0) = _; f(n) = f(n-1);`
    /// applied to a UI control, or a library filter whose order is one
    /// (`fi.bandpass(hslider("Q", ...), fl, fu)`).
    ///
    /// Raised instead of [`Self::RecursionDepthExceeded`] when the same rules
    /// are being applied, nested several times, at the same argument
    /// position on such an argument (see `LoopDetector::depth_exceeded`).
    /// The C++ reference has no such check: it evaluates until its stack
    /// check or its timeout stops it.
    CaseArgumentNotConstant {
        /// Rules of the recursing `case`.
        node: TreeId,
        /// 1-based position of the argument.
        position: usize,
        /// The argument at the outermost application, as dispatched on.
        argument: TreeId,
        /// The numeric patterns it cannot reach, rendered.
        patterns: Vec<String>,
        /// The budget the recursion exhausted.
        max_depth: usize,
    },
    /// A box expression was expected to evaluate to a compile-time numeric
    /// constant (type 0→1 with a numeric value), but did not.
    ///
    /// Occurs in slider parameter evaluation, table-size expressions, and
    /// similar contexts where the C++ compiler calls `eval2int` / `eval2double`.
    ///
    /// C++ equivalent: `evalerror("not a constant expression of type: (0->1)", …)`
    /// thrown by `eval2double` / `eval2int` in `eval.cpp`.
    NotAConstantExpression {
        node: TreeId,
    },
    /// The sizes of a `route` are not two 0→1 boxes, or its routes are not an
    /// even number of values. Each arity is `(inputs, outputs)`.
    ///
    /// C++ equivalent: `evalerror("invalid route expression, first two parameters
    /// should be blocks producing a value, third parameter a list of input/output
    /// pairs", …)` in `eval.cpp`.
    InvalidRouteShape {
        node: TreeId,
        ins: (usize, usize),
        outs: (usize, usize),
        routes: (usize, usize),
    },
    /// The parameters of a `route` have the right shape but do not fold to numbers.
    ///
    /// C++ equivalent: `evalerror("invalid route expression, parameters should be
    /// numbers", …)` in `eval.cpp`.
    InvalidRouteParameters {
        node: TreeId,
    },
    /// Slider or numentry init value is outside the declared [min, max] range.
    ///
    /// C++ equivalent (upstream Faust; absent from the pinned reference
    /// `8eebea429`): the `checkRange` diagnostic in `eval.cpp`:
    /// `"init = ... outside of [min max] range in '...'"`.
    ///
    /// Values are stored as `u64` bit-patterns (via `f64::to_bits`) to keep the
    /// enum `Eq`-derivable; use `f64::from_bits` to recover them.
    SliderInitOutOfRange {
        /// Widget kind: `"hslider"`, `"vslider"`, or `"nentry"`.
        kind: &'static str,
        /// Evaluated label string (e.g. `"gain"`).
        label: String,
        init_bits: u64,
        min_bits: u64,
        max_bits: u64,
    },
    /// A slider, nentry or bargraph parameter that does not evaluate to a
    /// number. `arity` is the arity of the evaluated parameter box: `(0, 1)`
    /// for a signal known only at run time (C++ `tree2double`: "the parameter
    /// must be a real constant numerical expression"), anything else for a box
    /// of the wrong type (C++ `eval2double`: "not a constant expression of
    /// type : (0->1)"), `None` when the arity is unknown.
    WidgetParameterNotConstant {
        node: TreeId,
        widget: &'static str,
        label: String,
        parameter: &'static str,
        expression: String,
        arity: Option<(usize, usize)>,
    },
    /// A constant expression divides by a constant zero: `2.0 / 0`,
    /// `1 / (2 - 2)`, `par(i, 2, 1.0 / i)` at `i = 0`.
    ///
    /// Raised where the evaluator folds a numeric sequence, the point at which
    /// C++ `eval.cpp` lets the `faustexception` of `mterm::operator/=` through
    /// (`ERROR : division by 0 in 2 / 0`). It is an error whatever the width:
    /// the reference does not fold `2.0 / 0` to an infinity.
    DivisionByZero {
        /// The sequence being folded, which carries the source location.
        node: TreeId,
        /// The division as the normalizer saw it, e.g. `2 / 0`.
        detail: String,
    },
    /// Internal evaluator error — indicates a bug in the evaluator, not a user error.
    InternalError {
        message: String,
    },
    /// Cooperative cancellation: the external cancel flag was set (e.g., timeout).
    Cancelled,
}

/// A list of names as the text of a diagnostic shows it. A library brings
/// hundreds of them into scope, which buried the message: past `SHOWN` names the
/// text keeps the count and the ones close to `symbol`. The facts of the
/// diagnostic keep them all.
fn scope_summary(symbol: &str, names: &[String]) -> String {
    const SHOWN: usize = 12;
    if names.is_empty() {
        return "<none>".to_owned();
    }
    if names.len() <= SHOWN {
        return names.join(", ");
    }
    let near: Vec<String> = rank_similar_names(symbol, names.iter().map(String::as_str))
        .into_iter()
        .take(SHOWN)
        .map(|suggestion| suggestion.name)
        .collect();
    if near.is_empty() {
        format!(
            "{} names, none close; all in --error-format json",
            names.len()
        )
    } else {
        format!(
            "{} names, the closest: {}; all in --error-format json",
            names.len(),
            near.join(", ")
        )
    }
}

impl EvalError {
    /// Ranked near-name candidates for an unresolved identifier.
    ///
    /// Candidates are drawn only from the scopes this error already recorded,
    /// so a suggestion can never name a symbol the programmer cannot reach from
    /// the failing site. Returns an empty vector for every other variant.
    ///
    /// The compiler facade uses this to decide whether a rename edit is safe to
    /// propose; see [`crate::suggestions::unambiguous_suggestion`].
    #[must_use]
    pub fn symbol_suggestions(&self) -> Vec<SymbolSuggestion> {
        match self {
            Self::UndefinedSymbol {
                symbol,
                local_scope,
                visible_scope,
                top_level_scope,
                ..
            } => rank_similar_names(
                symbol,
                local_scope
                    .iter()
                    .chain(visible_scope)
                    .chain(top_level_scope)
                    .map(String::as_str),
            ),
            Self::MissingProcessDefinition {
                entrypoint,
                available_defs,
                ..
            } => rank_similar_names(entrypoint, available_defs.iter().map(String::as_str)),
            _ => Vec::new(),
        }
    }
}

/// Attaches ranked near-name guidance without ever widening the visible scope.
///
/// Suggestions become a typed `suggested_symbols` fact plus one note. No fix is
/// created here: an exact rename edit needs the use-site source range, which
/// only the compiler facade owns.
fn with_symbol_suggestions(diagnostic: Diagnostic, suggestions: &[SymbolSuggestion]) -> Diagnostic {
    if suggestions.is_empty() {
        return diagnostic;
    }
    let names = suggestions
        .iter()
        .map(|entry| entry.name.clone())
        .collect::<Vec<_>>();
    diagnostic
        .with_note(format!("did you mean: {}?", names.join(", ")))
        .with_fact("suggested_symbols", names)
        .with_fact(
            "suggestion_distance",
            u64::try_from(suggestions[0].distance).unwrap_or(u64::MAX),
        )
}

impl EvalError {
    /// Names the cycle of a [`Self::LoopDetected`] from the call stack of
    /// `detector`; every other error is returned unchanged.
    pub(crate) fn with_cycle_names(
        self,
        detector: &crate::LoopDetector,
        arena: &tlib::TreeArena,
    ) -> Self {
        match self {
            Self::LoopDetected { node, .. } => Self::LoopDetected {
                node,
                cycle: detector.cycle_names(arena),
            },
            other => other,
        }
    }
}

impl Display for EvalError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingProcessDefinition { entrypoint, .. } => {
                write!(f, "missing `{entrypoint}` definition")
            }
            Self::UndefinedSymbol { symbol, .. } => write!(f, "undefined symbol `{symbol}`"),
            Self::MalformedDefinitionNode { node } => {
                write!(f, "malformed definition node {}", node.as_u32())
            }
            Self::MalformedListNode { node } => {
                write!(f, "malformed list node {}", node.as_u32())
            }
            Self::MalformedCaseNode { node } => {
                write!(f, "malformed case node {}", node.as_u32())
            }
            Self::EmptyArgumentList { .. } => write!(f, "empty argument list"),
            Self::NonIdentifierParameter { node } => {
                write!(
                    f,
                    "abstraction parameter is not an identifier: {}",
                    node.as_u32()
                )
            }
            Self::NonIdentifierIterationVariable { node } => {
                write!(
                    f,
                    "iteration variable is not an identifier: {}",
                    node.as_u32()
                )
            }
            Self::IterationCountNotInt { .. } => {
                write!(f, "iteration count is not an integer constant")
            }
            Self::IterationCountTooLarge { value } => {
                write!(f, "iteration count too large for this target: {value}")
            }
            Self::NegativeIterationCount { value } => {
                write!(f, "iteration count is negative: {value}")
            }
            Self::SerializeOutNoLanes { .. } => {
                write!(f, "serializeout needs at least one lane: N is 0")
            }
            Self::NFFunctionSignatureInvalid { reason, .. } => {
                write!(f, "invalid nffunction signature: {reason}")
            }
            Self::PatternArityMismatch { expected, got, .. } => {
                write!(f, "pattern arity mismatch: expected {expected}, got {got}")
            }
            Self::PatternMatchFailed {
                call: Some(call), ..
            } => write!(f, "no case rule matches `{call}`"),
            Self::PatternMatchFailed { .. } => write!(f, "no case rule matches arguments"),
            Self::TooManyArguments {
                expected,
                got,
                function: Some(function),
                ..
            } => write!(
                f,
                "too many arguments for `{function}`: expected at most {expected}, got {got}"
            ),
            Self::TooManyArguments { expected, got, .. } => {
                write!(
                    f,
                    "too many arguments: expected at most {expected}, got {got}"
                )
            }
            Self::InvalidModulationLabel { .. } => write!(f, "invalid modulation label"),
            Self::InvalidLabelInterpolation { ident, reason, .. } => {
                write!(
                    f,
                    "cannot interpolate label placeholder `%{ident}`: {reason}"
                )
            }
            Self::InvalidModulationCircuit { reason, .. } => {
                write!(f, "invalid modulation circuit: {reason}")
            }
            Self::InvalidControlListOperand { primitive, .. } => write!(
                f,
                "`{primitive}` expects a closed block diagram as its expression"
            ),
            Self::ControlIndexOutOfRange {
                primitive,
                index,
                count,
                ..
            } => {
                let what = match (*primitive == "cinput", *count == 1) {
                    (true, true) => "control input",
                    (true, false) => "control inputs",
                    (false, true) => "bargraph",
                    (false, false) => "bargraphs",
                };
                write!(
                    f,
                    "`{primitive}` index {index} is out of range: the expression has {count} {what}"
                )
            }
            Self::ControlIndexNotConstant {
                primitive, index, ..
            } => write!(
                f,
                "the index of `{primitive}` must be a compile-time integer, and `{index}` is not"
            ),
            Self::ModulationWildcardNoMatch { target, .. } => write!(
                f,
                "the modulation target `{target}` matches no control input of the expression"
            ),
            Self::InvalidSourceReference { construct, .. } => {
                write!(
                    f,
                    "{construct} requires a string-like source filename literal"
                )
            }
            Self::SourceFileNotFound {
                construct, target, ..
            } => {
                write!(f, "{construct} could not resolve source file `{target}`")
            }
            Self::SourceReaderFailure {
                construct, target, ..
            } => {
                write!(f, "{construct} failed while reading source file `{target}`")
            }
            Self::SourceParseFailure {
                construct, path, ..
            } => {
                write!(
                    f,
                    "{construct} loaded `{}` but parsing failed",
                    path.display()
                )
            }
            Self::ExpectedClosureValue { context, .. } => {
                write!(f, "{context} requires a captured closure value")
            }
            Self::RedefinedSymbol { symbol, .. } => {
                write!(
                    f,
                    "symbol `{symbol}` redefined with a different value in the same scope"
                )
            }
            Self::LoopDetected { cycle, .. } => {
                if cycle.is_empty() {
                    write!(f, "endless evaluation cycle")
                } else {
                    write!(f, "endless evaluation cycle: {}", cycle.join(" → "))
                }
            }
            Self::RecursionDepthExceeded { max_depth, .. } => {
                write!(f, "stack overflow in eval (depth budget {max_depth})")
            }
            Self::CaseArgumentNotConstant {
                position, patterns, ..
            } => {
                let numbers = match patterns.as_slice() {
                    [one] => format!("the number {one}"),
                    [init @ .., last] => format!("the numbers {} and {last}", init.join(", ")),
                    [] => "numbers".to_owned(),
                };
                write!(
                    f,
                    "recursion does not reach its base case: argument {position} is matched against {numbers}, but is not a compile-time constant"
                )
            }
            Self::NotAConstantExpression { .. } => {
                write!(
                    f,
                    "expression is not a compile-time numeric constant (type 0→1)"
                )
            }
            Self::InvalidRouteShape { .. } => {
                write!(
                    f,
                    "invalid route expression, first two parameters should be blocks producing a value, third parameter a list of input/output pairs"
                )
            }
            Self::InvalidRouteParameters { .. } => {
                write!(f, "invalid route expression, parameters should be numbers")
            }
            Self::WidgetParameterNotConstant {
                widget,
                label,
                parameter,
                expression,
                arity,
                ..
            } => match arity {
                Some((ins, outs)) if (*ins, *outs) != (0, 1) => write!(
                    f,
                    "the {parameter} of {widget}(\"{label}\") is not a constant expression of type (0->1): `{expression}` has type ({ins}->{outs})"
                ),
                _ => write!(
                    f,
                    "the {parameter} of {widget}(\"{label}\") must be a real constant numerical expression, and `{expression}` is not"
                ),
            },
            // the reference's words: `ERROR : division by 0 in 2 / 0`
            Self::DivisionByZero { detail, .. } => write!(f, "division by 0 in {detail}"),
            Self::SliderInitOutOfRange {
                kind,
                label,
                init_bits,
                min_bits,
                max_bits,
            } => {
                let (init, min, max) = (
                    f64::from_bits(*init_bits),
                    f64::from_bits(*min_bits),
                    f64::from_bits(*max_bits),
                );
                write!(
                    f,
                    "init = {init} outside of [{min} {max}] range in '{kind}(\"{label}\",{init},{min},{max},...)'"
                )
            }
            Self::InternalError { message } => {
                write!(f, "internal evaluator error: {message}")
            }
            Self::Cancelled => write!(f, "evaluation cancelled (timeout or abort)"),
        }
    }
}

impl std::error::Error for EvalError {}

/// Converts one evaluator error into the workspace diagnostics model.
///
/// This keeps `EvalError` as the local phase error type while exposing
/// stable stage/code metadata for compiler-level aggregation and CLI rendering.
impl ToDiagnostic for EvalError {
    fn to_diagnostic(&self) -> Diagnostic {
        let message = self.to_string();
        match self {
            Self::MissingProcessDefinition {
                entrypoint,
                available_defs,
                ..
            } => {
                let diagnostic = with_symbol_suggestions(
                Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_MISSING_PROCESS,
                    message,
                ),
                &self.symbol_suggestions(),
            )
            .with_note(format!(
                "cause: required top-level `{entrypoint}` definition is missing"
            ))
            .with_note(format!(
                "entrypoint contract: one top-level `{entrypoint} = ...;` definition is required"
            ))
            .with_note(format!(
                "available top-level definitions: {}",
                scope_summary(entrypoint, available_defs)
            ))
            .with_detail_code("missing-entrypoint")
            .with_fact("entrypoint", entrypoint.clone())
            .with_fact("available_definitions", available_defs.clone())
            .with_help(format!(
                "define `{entrypoint} = ...;` in the top-level definitions"
            ))
            .with_help(format!("template: {entrypoint} = _;"));
                // Only a caller's choice (`-pn`, `--process-name`, the API's
                // `with_process_name`) names another entry point.
                if entrypoint == "process" {
                    diagnostic
                } else {
                    diagnostic.with_help(format!(
                        "`{entrypoint}` is the entry point asked for with `-pn`/`--process-name` \
                         instead of `process`: name one of the available definitions there"
                    ))
                }
            }
            Self::UndefinedSymbol {
                symbol,
                local_scope,
                visible_scope,
                top_level_scope,
                ..
            } => with_symbol_suggestions(
                Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_UNDEFINED_SYMBOL,
                    message,
                ),
                &self.symbol_suggestions(),
            )
            .with_note("cause: unresolved identifier in current lexical scope")
            .with_note("rule: referenced identifier must be present in visible lexical scope")
            .with_note(format!(
                "cause: `{symbol}` is not present in current visible scope"
            ))
            .with_note(format!("scope.visible={}", scope_summary(symbol, visible_scope)))
            .with_detail_code("undefined-binding")
            .with_fact("symbol", symbol.clone())
            .with_fact("scope_local", local_scope.clone())
            .with_fact("scope_visible", visible_scope.clone())
            .with_fact("scope_top_level", top_level_scope.clone())
            .with_help("general: define the symbol in scope or fix the identifier name")
            .with_help(format!("template: {symbol} = ...; // define before use"))
            .with_help("general: for top-level aliases, define the target before its first use"),
            Self::PatternArityMismatch { expected, got, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_ARITY_MISMATCH,
                message,
            )
            .with_note("cause: case pattern arity does not match provided argument tuple")
            .with_note("rule: case rule arity must match provided argument tuple arity")
            .with_note(format!(
                "computed: expected={expected}, provided={got}, delta={}",
                *got as i128 - *expected as i128
            ))
            .with_note(format!(
                "suggested target: call case function with exactly {expected} argument(s)"
            ))
            .with_help("adapt the case pattern arity or provide the expected number of arguments")
            .with_help("template: case { (x, y) => ...; }; // 2-argument rule"),
            Self::TooManyArguments { expected, got, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_ARITY_MISMATCH,
                message,
            )
            .with_note("cause: function application provides more arguments than accepted")
            .with_note(
                "rule: non-closure application requires provided arguments <= function input arity",
            )
            .with_note(format!(
                "cause: provided={got}, expected_max={expected}, overflow={}",
                got.saturating_sub(*expected)
            ))
            .with_note(format!(
                "suggested target: remove {} extra argument(s)",
                got.saturating_sub(*expected)
            ))
            .with_help("general: remove extra arguments or expand the function input arity")
            .with_help("template: f(a, b); // keep provided args <= function input arity"),
            Self::InvalidModulationLabel { .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note("cause: modulation target did not resolve to a valid label string")
            .with_note("rule: modulation target must be a string-like Faust label")
            .with_help("use a literal label such as [\"gain\" : _ -> expr]"),
            Self::InvalidLabelInterpolation { ident, reason, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note(format!(
                "cause: label placeholder `{ident}` did not resolve to an integer constant"
            ))
            .with_note(format!("computed: {reason}"))
            .with_help(
                "bind the placeholder name to an integer constant expression before using it in a label",
            ),
            Self::InvalidModulationCircuit { reason, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note("cause: modulation circuit violates Faust box-arity constraints")
            .with_note(format!("cause: {reason}"))
            .with_help("use a modulation circuit with at most 2 inputs and exactly 1 output"),
            Self::InvalidControlListOperand { primitive, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note(format!(
                "cause: the expression of `{primitive}` still holds unapplied functions or free variables once evaluated"
            ))
            .with_help(format!(
                "pass a block diagram, e.g. `{primitive}(component(\"x.dsp\"))` or `{primitive}(hslider(\"g\", 0, 0, 1, 0.01) : *(2))`"
            )),
            Self::ControlIndexOutOfRange {
                primitive, count, ..
            } => {
                let list = if *primitive == "cinput" {
                    "cinputs"
                } else {
                    "coutputs"
                };
                Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_CONTROL_INDEX_INVALID,
                    message,
                )
                .with_note("rule: indices are 0-based, in the order of the program's interface")
                .with_help(if *count == 0 {
                    format!("the expression has none: `outputs({list}(e))` is 0")
                } else {
                    format!(
                        "use an index in [0, {}], or iterate with `par(i, outputs({list}(e)), ...)`",
                        count - 1
                    )
                })
            }
            Self::ControlIndexNotConstant {
                primitive,
                index,
                expression,
                ..
            } => {
                let list = if *primitive == "cinput" {
                    "cinputs"
                } else {
                    "coutputs"
                };
                let diagnostic = Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_CONTROL_INDEX_INVALID,
                    message,
                )
                .with_note(format!(
                    "rule: the signature is `{primitive}(i, e)`, the 0-based index `i` first, a number known at compile time, then the expression `e` whose controls are listed"
                ));
                match expression {
                    Some(expression) => diagnostic
                        .with_note(format!(
                            "computed: the second argument `{expression}` is a constant, the arguments look swapped"
                        ))
                        .with_help(format!("write `{primitive}({expression}, {index})`")),
                    None => diagnostic.with_help(format!(
                        "use an integer constant, or iterate with `par(i, outputs({list}(e)), {primitive}(i, e) : ...)`"
                    )),
                }
            }
            Self::ModulationWildcardNoMatch { target, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_MODULATION_WILDCARD_NO_MATCH,
                message,
            )
            .with_note(
                "rule: a wildcard target must rebind at least one slider, numentry, button or checkbox; bargraphs are never matched",
            )
            .with_note(format!(
                "computed: `{target}` matched nothing; group prefixes are matched on the group labels in order, without a `h:`/`v:`/`t:` type prefix"
            ))
            .with_help("check the group names with `faust-rs -json`, or use `\"*\"` alone to match every control input"),
            Self::InvalidSourceReference { construct, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note(format!(
                "cause: `{construct}` expects a literal source filename carried directly by the box tree"
            ))
            .with_help("template: component(\"file.dsp\") or library(\"file.dsp\")"),
            Self::SourceFileNotFound {
                target,
                current_file,
                search_paths,
                ..
            } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note(format!(
                "current file: {}",
                current_file
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "<memory>".to_owned())
            ))
            .with_note(format!(
                "search paths: {}",
                if search_paths.is_empty() {
                    "<none>".to_owned()
                } else {
                    search_paths
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ))
            .with_help(format!("check that `{target}` exists in the active import path")),
            Self::SourceReaderFailure {
                construct,
                message: detail,
                ..
            } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note(format!("source reader failure in `{construct}`: {detail}")),
            Self::SourceParseFailure { diagnostics, .. } => {
                Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_GENERIC_FAILURE,
                    message,
                )
                .with_detail_code("nested-source-parse-failure")
                .with_fact(
                    "nested_error_count",
                    u64::try_from(diagnostics.error_count()).unwrap_or(u64::MAX),
                )
                .with_note("the original parser diagnostics follow unchanged")
            }
            Self::ExpectedClosureValue { context, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note(
                "cause: evaluator expected a captured lexical environment but received a plain box value",
            )
            .with_note(format!(
                "rule: `{context}` only applies to values that carry a captured environment"
            ))
            .with_help("apply the operator to an environment or abstraction value instead"),
            Self::RedefinedSymbol {
                symbol,
                first_def,
                second_def,
                ..
            } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_REDEFINED_SYMBOL,
                message,
            )
            .with_note(
                "cause: the same symbol is bound twice with conflicting values in the same scope",
            )
            .with_note(
                "rule: each symbol may appear at most once per `with {}` block or definition list",
            )
            .with_note(format!(
                "cause: `{symbol}` first bound to node {}, then to node {} (different values)",
                first_def.as_u32(),
                second_def.as_u32()
            ))
            .with_note(
                "note: identical redefinitions (same expression) are silently accepted — \
                 only conflicting redefinitions are errors",
            )
            .with_help(format!("remove the duplicate `{symbol} = ...;` definition"))
            .with_help(
                "if shadowing was intended, move the inner definition to a nested `with {}` block"
                    .to_string(),
            ),
            Self::PatternMatchFailed { .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note("cause: no case rule matched the provided argument tuple")
            .with_note("rule: at least one case pattern must match the provided argument tuple")
            .with_note("cause: provided tuple did not match any declared case pattern")
            .with_help("general: add a matching case rule or add a catch-all pattern"),
            Self::IterationCountNotInt { .. }
            | Self::IterationCountTooLarge { .. }
            | Self::NegativeIterationCount { .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_ITERATION_INVALID,
                message,
            )
            .with_note("cause: iterative combinator count is not a valid non-negative integer")
            .with_note(
                "rule: iterator count must be integer, non-negative, and within supported range",
            )
            .with_help("iteration count must be a non-negative integer in target range"),
            Self::SerializeOutNoLanes { .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_ITERATION_INVALID,
                message,
            )
            .with_note("cause: `serializeout(N)` was given N = 0")
            .with_note("rule: the lane count N of `serializeout(N)` is a constant integer, at least 1")
            .with_help("give `serializeout` the number of lanes of the frame, N >= 1"),
            Self::NFFunctionSignatureInvalid { .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_NFFUNCTION_SIGNATURE_INVALID,
                message,
            )
            .with_note("cause: the signature of this `nffunction` has a group of size 0, a port count past the i32 range, or a list mixing int and float groups")
            .with_note("rule: each `T[K]` group of an `nffunction` has a constant size K >= 1, and each list (outputs, inputs) uses one type")
            .with_help("write sizes that evaluate to positive integers, and split a mixed list into separate nffunctions"),
            Self::LoopDetected { cycle, .. } => {
                let definitions = cycle.len().saturating_sub(1);
                let diagnostic = Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_EVALUATION_CYCLE,
                    message,
                )
                .with_note("cause: evaluating each of these definitions requires the next one, and the last requires the first: nothing in between ends the recursion")
                .with_note("rule: a definition cannot depend on itself, directly or through other definitions; a signal that feeds back goes through the recursive composition `~`");
                let diagnostic = if cycle.is_empty() {
                    diagnostic
                } else {
                    diagnostic
                        .with_note(format!(
                            "computed: a cycle of {definitions} definition(s), entered again in the same environment"
                        ))
                        .with_fact("cycle", cycle.clone())
                };
                diagnostic.with_help("break the cycle: to feed a signal back, write the loop with `~` (`process = + ~ f;`); otherwise compute the shared part once, without referring back to the definition that uses it")
            }
            Self::RecursionDepthExceeded { max_depth, context } => {
                let mut diagnostic = Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_GENERIC_FAILURE,
                    message,
                )
                .with_note(context.cause(*max_depth))
                .with_note(context.limit_note(*max_depth));
                if context.binds_a_profile_default() && cfg!(debug_assertions) {
                    diagnostic = diagnostic.with_note(format!(
                        "build: debug, whose defaults are lower than release: {EVAL_MAX_DEPTH_VAR} {} and {STRUCTURAL_MAX_DEPTH_VAR} {} (release: {} and {})",
                        crate::loop_detector::DEBUG_DEFAULT_EVAL_MAX_DEPTH,
                        crate::loop_detector::DEBUG_STRUCTURAL_HARD_MAX_DEPTH,
                        crate::loop_detector::RELEASE_DEFAULT_EVAL_MAX_DEPTH,
                        crate::loop_detector::RELEASE_STRUCTURAL_HARD_MAX_DEPTH,
                    ));
                }
                diagnostic
                    .with_fact("depth_guard", context.guard_name())
                    .with_fact("depth_limit", *max_depth as u64)
                    .with_fact(
                        "depth_limit_variables",
                        context
                            .binding_variables()
                            .iter()
                            .map(|var| (*var).to_owned())
                            .collect::<Vec<_>>(),
                    )
                    .with_help(context.help(*max_depth))
            }
            Self::CaseArgumentNotConstant { max_depth, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_CASE_ARGUMENT_NOT_CONSTANT,
                message,
            )
            .with_note("cause: the function chooses its rule by comparing this argument with numbers, and the argument is a signal known only at run time, so no numeric rule can match and every call takes the general rule")
            .with_note("rule: an argument matched against numeric patterns must fold to a number at compile time for the recursion to end")
            .with_note(format!(
                "computed: the recursion went past its budget of {max_depth} frames with the argument still not a number"
            ))
            .with_help("pass a constant number here: a literal, a constant expression or a constant definition. A UI control, an input or a smoothed control is not one; in a library function, such an argument (a filter order, a number of stages) is documented as a constant"),
            Self::DivisionByZero { detail, .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_DIVISION_BY_ZERO,
                message,
            )
            .with_note("cause: a constant expression divides by a constant zero")
            .with_note("rule: the divisor of a constant division must not be zero, in integers or in reals")
            .with_note(format!("computed: `{detail}`, after the operands were folded to constants"))
            .with_help(
                "check the value the divisor takes here: an iteration index starts at 0, \
                 and a function argument may be 0 at this call",
            ),
            Self::SliderInitOutOfRange {
                kind,
                label,
                init_bits,
                min_bits,
                max_bits,
            } => {
                let (init, min, max) = (
                    f64::from_bits(*init_bits),
                    f64::from_bits(*min_bits),
                    f64::from_bits(*max_bits),
                );
                Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_SLIDER_INIT_OUT_OF_RANGE,
                    message,
                )
                .with_note(format!(
                    "cause: widget `{kind}(\"{label}\",...)` has init={init} outside [{min}, {max}]"
                ))
                .with_note("rule: init must satisfy min <= init <= max")
                .with_help(format!("set init to a value in [{min}, {max}], e.g. {min}"))
            }
            Self::WidgetParameterNotConstant { widget, arity, .. } => {
                let parameters = if widget.ends_with("bargraph") {
                    "its min and max"
                } else {
                    "its init, min, max and step"
                };
                let diagnostic = Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_WIDGET_PARAMETER_NOT_CONSTANT,
                    message,
                )
                .with_note(format!(
                    "rule: the parameters of a `{widget}`, {parameters}, are evaluated at compile time and must fold to numbers"
                ));
                if *arity == Some((0, 1)) {
                    diagnostic
                        .with_note("computed: the parameter is a signal known only at run time: an input, a UI control, or the argument of a function applied with `:`")
                        .with_help("pass a constant; a function whose argument sets a widget parameter must be called with it, `f(0.5)`, not composed with it, `0.5 : f`")
                } else {
                    diagnostic.with_help("pass a single constant number")
                }
            }
            Self::NotAConstantExpression { .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note("cause: an expression the compiler evaluates at compile time does not fold to a number")
            .with_note("rule: it must reduce to a single number: a literal, a constant expression, or a constant definition")
            .with_help("pass a constant; a UI control, an input, or the argument of a function applied with `:` is a signal known only at run time"),
            Self::InvalidRouteShape {
                ins, outs, routes, ..
            } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note("rule: `route(ins, outs, pairs)` takes one value for `ins`, one for `outs`, and an even number of values for `pairs`")
            .with_note(format!(
                "computed: `ins` is {}→{}, `outs` is {}→{}, `pairs` is {}→{}",
                ins.0, ins.1, outs.0, outs.1, routes.0, routes.1
            ))
            .with_help("list `pairs` as input, output, input, output: `route(2, 2, 1, 2, 2, 1)` swaps two signals"),
            Self::InvalidRouteParameters { .. } => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note("rule: the parameters of `route` are compile-time numbers")
            .with_help("pass constants; a UI control or an input is a signal known only at run time"),
            Self::Cancelled => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note("cause: the compilation was cancelled before evaluation finished: the `--timeout` limit was reached, or the host asked for it")
            .with_help("raise `--timeout` if the program is large; a recursion whose argument never becomes a constant can also run until the limit"),
            Self::NonIdentifierParameter { .. } | Self::NonIdentifierIterationVariable { .. } => {
                Diagnostic::new(
                    Severity::Error,
                    Stage::Eval,
                    codes::EVAL_GENERIC_FAILURE,
                    message,
                )
                .with_note("cause: a lambda parameter or an iteration variable is not an identifier; the parser rejects this in source, so the box was built through the API")
                .with_help("use an identifier: `\\(x).(...)`, `par(i, N, ...)`")
            }
            // internal forms only: every error a program or a run can cause has
            // its own arm above
            _ => Diagnostic::new(
                Severity::Error,
                Stage::Eval,
                codes::EVAL_GENERIC_FAILURE,
                message,
            )
            .with_note("cause: internal: the evaluator reached a malformed or unsupported intermediate form"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::EvalError;
    use diagnostics::ToDiagnostic;

    fn notes(error: &EvalError) -> Vec<String> {
        error
            .to_diagnostic()
            .notes
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// Only internal forms get the catch-all cause; every error a program, the
    /// API or a run can cause has its own (#22, WP4 of the runaway-recursion
    /// plan).
    #[test]
    fn the_catch_all_cause_is_for_internal_forms_only() {
        let arena = tlib::TreeArena::new();
        let node = arena.nil();
        let internal =
            "cause: internal: the evaluator reached a malformed or unsupported intermediate form";
        for error in [
            EvalError::NotAConstantExpression { node },
            EvalError::Cancelled,
            EvalError::NonIdentifierParameter { node },
            EvalError::NonIdentifierIterationVariable { node },
            EvalError::LoopDetected {
                node,
                cycle: vec!["x".to_owned(), "x".to_owned()],
            },
        ] {
            let notes = notes(&error);
            assert!(notes.iter().any(|n| n.starts_with("cause: ")), "{error:?}");
            assert!(!notes.iter().any(|n| n == internal), "{error:?}: {notes:?}");
        }
        for error in [
            EvalError::MalformedListNode { node },
            EvalError::InternalError {
                message: "test".to_owned(),
            },
        ] {
            assert!(notes(&error).iter().any(|n| n == internal), "{error:?}");
        }
        // no internal node number in the message
        assert_eq!(
            EvalError::NotAConstantExpression { node }.to_string(),
            "expression is not a compile-time numeric constant (type 0→1)"
        );
    }
}
