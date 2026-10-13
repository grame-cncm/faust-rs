# `FRS-*` Diagnostic Codes — Engineering Reference

> **Looking for the user-facing list?** See §7 of
> [`docs/faust-error-model-en.md`](faust-error-model-en.md), which groups every
> code by what it means for a Faust programmer. This document is the maintainer
> view: where each code is raised, which ones are currently unreachable and why,
> how the set is derived from source, and what stops it drifting.

This is the engineering reference for the frozen list of stable diagnostic
codes (`FRS-*`) emitted by the compiler's structured diagnostics (`--error-format json`,
`--error-format human`, and the `--check` mode). It is part of the P0 phase of
`porting/mcp-server-analysis-and-plan-2026-07-21-en.md` (§1.4.5: "Stable codes
become a public contract"), and exists so that a consumer — CI, an IDE, or a
future MCP server — can treat the code set as a versioned API rather than
re-deriving it from source on every change.

**Freeze rule.** Adding a new code is fine. Renumbering or repurposing an
existing code is not — it silently breaks every consumer that matched on it.
`crates/compiler/src/cli/tests.rs::frozen_frs_code_table_matches_source`
enforces this by re-running the exact extraction command below and diffing
the result against the table in this document; both adding an undocumented
code and renumbering a documented one fail that test.

**Source of truth / how this table was generated.** The canonical way to
enumerate every code actually present in source is:

```bash
grep -rhoE 'FRS-[A-Z]+-[0-9]+' --include=*.rs crates/ | sort -u
```

This currently returns **41 codes** across **10 stage-family namespaces**:
`FRS-LEX-*` (1), `FRS-PARSE-*` (3), `FRS-SRC-*` (6), `FRS-EVAL-*` (9),
`FRS-PROP-*` (5), `FRS-COMP-*` (4), `FRS-UI-*` (1), `FRS-FIR-*` (2),
`FRS-SFIR-*` (10), `FRS-CODEGEN-*` (1).

Backend emitters additionally own a **separate, finer taxonomy** of 27 codes
shaped `FRS-CGEN-<LANG>-NNNN` (ASC, C, CLIF, CPP, INTERP, JULIA, RUST, WASM).
Those are *not* part of this table and do not appear in `diagnostics::codes`: they
travel inside `FRS-CODEGEN-0001` diagnostics as typed `detail_code` and
`codegen_code` fact values, the same way FIR verifier codes travel inside
`FRS-FIR-000{1,2}` as `detail_code` and `fir_code`.
Note they do not match the extraction regex either (the extra `-<LANG>` segment
means `FRS-[A-Z]+-[0-9]+` never matches), so they cannot silently leak into the
frozen set.

Note the family prefix (`LEX`, `PARSE`, ...) is a naming convention only; the
JSON payload's `"stage"` field comes from the independent `diagnostics::Stage`
enum and does not always equal the family name (e.g. every `FRS-SFIR-*` code
reports `"stage": "transform"`, not `"stage": "sfir"` — there is no `Sfir`
`Stage` variant). Both are listed per code below.

## Important caveat: a few codes are currently unreachable or unused

The extraction command above is a textual grep over `.rs` source, not a
reachability analysis. Building this table required tracing every code from
its `diagnostics::codes::*` constant to an actual call site, and that surfaced
real gaps, recorded here rather than papered over:

- **`FRS-SRC-0001` through `FRS-SRC-0006`** were originally defined in
  `crates/diagnostics/src/codes.rs` without live constructors.

  **Wired up 2026-07-21.** These were never dead reservations:
  `parser::source_reader::SourceReaderError` maps local and remote source
  failures one-to-one onto these codes.
  `SourceReaderError::to_diagnostics` now builds a real bundle for each, and
  `CompilerError::import` attaches it, so source-loading failures no longer fall
  through to the `code: null` envelope:

  | Variant | Code | Diagnostic content |
  |---|---|---|
  | `Io { path, message }` | `FRS-SRC-0001` | path note + readability help |
  | `UnresolvedImport { .. }` | `FRS-SRC-0002` | span on the `import(...)` directive, import name, importing file, ordered list of searched directories, `-I` help |
  | `ImportCycle { path }` | `FRS-SRC-0003` | cycle note + help to break it |
  | `InvalidUrl { .. }` | `FRS-SRC-0004` | invalid reference/scheme and URL correction help |
  | `NetworkDisabled { .. }` | `FRS-SRC-0005` | explicit disabled-network classification and opt-in help |
  | `RemoteFetch { .. }` | `FRS-SRC-0006` | transport-independent category, sanitized URL, and compact detail |

  The reference C++ compiler reports the same conditions as bare strings
  (`ERROR : unable to open file <name>`), with no location and no searched
  paths, so this is deliberately more informative than parity rather than a
  port of it.

- **`FRS-COMP-0001`, `FRS-COMP-0002`, `FRS-COMP-0003` were retired**
  (2026-07-21) — see "Retired codes" below.
- **`FRS-LEX-0001`** is defined and its call site
  (`crates/parser/src/lib.rs:1926`) is live code, but it is not reachable
  from any DSP text found during this audit: `crates/parser/src/grammar/faustlexer.l`
  ends with a catch-all `. 'EXTRA'` rule, so every single byte the lexer
  sees matches *some* token (an `EXTRA` token in the worst case) and the
  failure surfaces one layer up as a `FRS-PARSE-0001` parse error instead of
  a `lrpar::LexParseError::LexError`. Genuinely invalid bytes (e.g. a
  non-UTF-8 byte sequence) are rejected even earlier, at file read time,
  before lexing starts, with no diagnostics bundle at all.

  **Decision (2026-07-21): kept deliberately.** Unlike the dormant `FRS-SRC-*`
  / `FRS-COMP-000{1,2,3}` declarations above, this one is not an unused
  constant: it is one arm of an exhaustive `match` over `lrpar::LexParseError`,
  a third-party enum (`parser_code_for_lex_parse_error`). Removing the code
  would not remove any code path — it would only force that arm to report a
  less accurate code. It becomes reachable again if the lexer's catch-all rule
  is ever narrowed.
- **`FRS-FIR-0001`** (verifier *error*, as opposed to `FRS-FIR-0002`
  warnings) requires the FIR verifier to reject FIR text that a
  *successful* front-end run produced — i.e. a compiler bug, not a user
  DSP mistake. No corpus file triggers it; only `--fir-fixture` bring-up
  fixtures could, and the eight built-in fixtures
  (`--list-fir-fixtures`) are all valid by construction.
- **`FRS-EVAL-0100` was removed from this table** (2026-07-21). It never came
  from `diagnostics::codes`: it was a literal string in
  `crates/diagnostics/src/lib.rs`'s
  own unit test `bundle_counts_error_severity_only`, picked up only because the
  extraction is textual. Documenting it made the table promise a public code
  that nothing emits. The test now uses a real registered code
  (`EVAL_GENERIC_FAILURE`), so the extraction no longer sees a phantom.

Nothing here blocks freezing: a dormant or unreachable code is still a valid,
stable reservation. But a consumer should not assume every documented code is
observable in practice today.

## Code table

### `FRS-LEX-*` — Lexer (1 code)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-LEX-0001` | `lexer` (via `Stage::Parser` in practice — see caveat) | Lexer encountered an invalid token sequence. | `crates/parser/src/lib.rs:1926` (`parser_code_for_lex_parse_error`); currently unreachable, see caveat above. |

### `FRS-PARSE-*` — Parser (3 codes)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-PARSE-0001` | `parser` | Parser encountered an unexpected token. | `crates/parser/src/lib.rs:1917` (default case), `:1927` (`LexParseError::ParseError`) |
| `FRS-PARSE-0002` | `parser` | Parser recovered from an error and emitted recovery diagnostics (warning/remark severity). | `crates/parser/src/lib.rs:1913` |
| `FRS-PARSE-0003` | `parser` | Parser encountered an invalid literal form. | `crates/parser/src/lib.rs:1915` |

### `FRS-SRC-*` — Source reader (6 codes)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-SRC-0001` | `source_reader` | Source reader I/O failure (unreadable file, directory passed as input). | `SourceReaderError::Io` → `to_diagnostics` (`crates/parser/src/source_reader.rs`) |
| `FRS-SRC-0002` | `source_reader` | Imported file could not be resolved. Carries a span on the `import(...)` directive and the ordered list of searched directories. | `SourceReaderError::UnresolvedImport` → `to_diagnostics` |
| `FRS-SRC-0003` | `source_reader` | Import graph contains a cycle. | `SourceReaderError::ImportCycle` → `to_diagnostics` |
| `FRS-SRC-0004` | `source_reader` | Remote source URL is invalid or uses an unsupported scheme. | `SourceReaderError::InvalidUrl` → `to_diagnostics` |
| `FRS-SRC-0005` | `source_reader` | A valid remote source was requested without an injected network capability. | `SourceReaderError::NetworkDisabled` → `to_diagnostics` |
| `FRS-SRC-0006` | `source_reader` | An injected remote transport failed. | `SourceReaderError::RemoteFetch` → `to_diagnostics` |

### `FRS-EVAL-*` — Box evaluation (16 codes)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-EVAL-0001` | `eval` | The entry point (`process`, or the name given to `-pn`) is not defined. The diagnostic has a location only when a definition's name is close to the entry point's, and underlines that definition (`similar definition`); otherwise none, as the reference's `????:-1`. The rename fix is offered for `process` only: a misspelled `-pn` name is fixed on the command line. | `crates/eval/src/error.rs:403` |
| `FRS-EVAL-0002` | `eval` | Symbol lookup failed during eval (undefined symbol). | `crates/eval/src/error.rs:433` |
| `FRS-EVAL-0003` | `eval` | Arity mismatch detected during eval (e.g. too many arguments). | `crates/eval/src/error.rs:471,488` |
| `FRS-EVAL-0004` | `eval` | Invalid iteration construct detected during eval. | `crates/eval/src/error.rs:658` |
| `FRS-EVAL-0005` | `eval` | Symbol redefined with a different value in the same lexical scope. | `crates/eval/src/error.rs:620` |
| `FRS-EVAL-0006` | `eval` | Slider/numentry init value is outside the `[min, max]` range. | `crates/eval/src/error.rs:692` |
| `FRS-EVAL-0007` | `eval` | A constant expression divides by a constant zero (`2.0 / 0`, `1 / (2 - 2)`, `par(i, 2, 1.0 / i)` at `i = 0`), in integers or in reals: the reference compiler's `ERROR : division by 0 in 2 / 0`, no infinity is folded. | `EvalError::DivisionByZero`, raised by `eval_seq_value` where a numeric sequence is folded (`crates/eval/src/lib.rs`) |
| `FRS-EVAL-0008` | `eval` | Warning, with the semantic warnings only: a widget modulation `["target" ... -> e]` whose target matches no widget of `e`. The program is left as it is, a two-input modulator keeping its dangling extra input, as the reference compiler does (its `WARNING : no modulation of: '...' took place`, under `-wall`). | `EvalWarning::ModulationNoMatch`, recorded by `eval_modulation` (`crates/eval/src/modulation.rs`), reported by the compiler's evaluation phase (`crates/compiler/src/lib.rs`) |
| `FRS-EVAL-0009` | `eval` | `cinput(i, e)` or `coutput(i, e)` with an invalid index `i`: not a compile-time integer (the message names `i` and flags swapped arguments when `e` is a constant), negative, or at or past the number of control inputs (bargraphs) of `e`. faust-rs extension, no C++ equivalent. | `EvalError::ControlIndexNotConstant` and `EvalError::ControlIndexOutOfRange`, raised by `eval_control_entry` (`crates/eval/src/control_inputs.rs`) |
| `FRS-EVAL-0010` | `eval` | A wildcard modulation `["*" ... -> e]` or `["group/*" ... -> e]` whose target matches no control input of `e`. An error, where a literal target matching nothing is the warning `FRS-EVAL-0008`. faust-rs extension, no C++ equivalent. | `EvalError::ModulationWildcardNoMatch`, raised by `eval_wildcard_modulation` (`crates/eval/src/modulation.rs`) |
| `FRS-EVAL-0011` | `eval` | A `hslider`, `vslider` or `nentry` init, min, max or step, or a bargraph min or max, that does not evaluate to a compile-time number: a signal known only at run time (an input, a UI control, the argument of a function applied with `:`), the reference's `ERROR : the parameter must be a real constant numerical expression`, or a box that is not `0→1`, its `not a constant expression of type : (0->1)`. The message names the widget, its label, the parameter and the expression. | `EvalError::WidgetParameterNotConstant`, raised by `simplify_slider_param` (`crates/eval/src/ui_widgets.rs`) |
| `FRS-EVAL-0012` | `eval` | A recursion that does not reach its base case because an argument matched against numeric patterns is not a compile-time number: a UI control, an input or a signal derived from one, such as the order of `fi.bandpass` given as a slider. Raised when a depth budget runs out, instead of `FRS-EVAL-0099`, when the same `case` is applied nested at least three times on a non-numeric argument at one position with no numeric progress. The message names the position and the numbers; the guidance names the controls or inputs the argument depends on, and the declared rules (facts `case_argument_position`, `case_argument`, `case_numeric_patterns`, `pattern_rules`). | `EvalError::CaseArgumentNotConstant`, raised by `LoopDetector::depth_exceeded` (`crates/eval/src/loop_detector.rs`) |
| `FRS-EVAL-0013` | `eval` | An evaluation cycle: a definition needed, directly or through other definitions, to evaluate itself (`x = x;`, `a = b + 1; b = c * 2; c = a;`). Detected when a call-stack frame is entered again in the same environment. The message names the definitions of the cycle, closed by the first one (fact `cycle`); each top-level definition of the cycle is labelled. The reference reports `endless evaluation cycle of <k> steps`. | `EvalError::LoopDetected`, raised by `LoopDetector::enter` and named by `EvalError::with_cycle_names` (`crates/eval/src/loop_detector.rs`, `crates/eval/src/lib.rs`) |
| `FRS-EVAL-0014` | `eval` | Warning, with the semantic warnings only: a `[scale:...]` metadata that a `hslider`, `vslider` or `nentry` cannot follow over its range. `[scale:log]` with min = 0 (log(0) is not defined; the C++ architectures use a floor 60 dB under max), `[scale:log]` over a range that is not positive (the scale has no meaning; the C++ architectures use a linear scale), `[scale:exp]` over a range wider than 13.8 (the lower half of the range takes less than 0.1% of the travel of the slider), or a scale other than `lin`, `log` and `exp`. The widget is kept as it is. Facts `widget_scale`, `widget_min`, `widget_max`. The reference's `WARNING : [scale:...]` messages of `SignalChecker::checkScale`, under `-wall` (Faust `master-dev` `0fc389b66`). | `EvalWarning::SliderScaleNotFollowed`, recorded by `check_slider_scale` (`crates/eval/src/ui_widgets.rs`), reported by the compiler's evaluation phase (`crates/compiler/src/lib.rs`) |
| `FRS-EVAL-0015` | `eval` | An `nffunction` signature that evaluation rejects: a group `T[K]` whose size is 0 or puts the input or output count past the `i32` range, or a list (outputs or inputs) mixing `int` and `float` groups, which version 1 does not support. A size that is not a constant integer is `FRS-EVAL-0004`. faust-rs extension. | `EvalError::NFFunctionSignatureInvalid`, raised by `eval_nffunction` (`crates/eval/src/nffunction.rs`) |
| `FRS-EVAL-0099` | `eval` | Generic eval failure fallback code (covers eval-error variants without a dedicated code). | `crates/eval/src/error.rs` (multiple sites, e.g. `:508,517,530,539,554,584,592,603,646,669,704`) |

### `FRS-PROP-*` — Box-to-signal propagation (5 codes)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-PROP-0001` | `propagate` | Unsupported box node encountered in propagate. | `crates/propagate/src/error.rs:227,436` |
| `FRS-PROP-0002` | `propagate` | Arity mismatch in propagate composition rules (`seq`/`split`/`merge`/UI wiring). | `crates/propagate/src/error.rs:235,247,268,301,398,406,414` |
| `FRS-PROP-0003` | `propagate` | Recursion/projection contract mismatch in propagate (`rec` arity/alias). | `crates/propagate/src/error.rs:339` |
| `FRS-PROP-0004` | `propagate` | Automatic differentiation (`fad`/`rad`) reached a clock-domain boundary it cannot cross. | `crates/propagate/src/error.rs:548` |
| `FRS-PROP-0005` | `propagate` | A seed of `fad`/`rad` is computed from another seed of the same call; a seed is an independent variable, so the other seeds' lanes would be zero through it. Also a seed of a block-mode `rad` computed from a seed of an enclosing `fad`. | `crates/propagate/src/error.rs`, `AdDependentSeed`, `FadOfRadWithDependentSeed` |
| `FRS-PROP-0099` | `propagate` | Generic propagate failure fallback code. | `crates/propagate/src/error.rs:372,380,390,422` |

### `FRS-COMP-*` — Top-level compiler pipeline (3 codes)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-COMP-0004` | `type_inference` | Signal type validation failed. | `crates/compiler/src/error_mapping.rs` |
| `FRS-COMP-0005` | `compiler` | Parse reported no errors yet exposed no root node. Internal invariant guard — reaching it means a compiler bug, not a DSP mistake (an empty file fails later with `FRS-EVAL-0001`). | `CompilerError::missing_root` |
| `FRS-COMP-0006` | `transform` | `--table-init const` embedded an explicit `ma.SR` value in a generated table; emitted as a non-fatal `--warn` diagnostic. | `Compiler::pipeline_boxes_to_signals` |
| `FRS-COMP-0007` | `compiler` | `-e` expansion cannot serialize the evaluated program: it has no output signal, or its box contains a shape with no Faust source syntax. Expansion refuses rather than emitting a placeholder, because its contract is that the output re-compiles. | `CompilerError::expand_failed` |
| `FRS-COMP-0008` | `compiler` | The compilation exceeded the CLI `--timeout` limit (0 disables it). Emitted by the CLI from its per-phase check or its watchdog, which then exits with status 1. Human mode prints `ERROR: compilation timeout ...` on stderr; under `--error-format json` it is the run's one diagnostics document on stdout. | `timeout_diagnostic` / `report_timeout` (`crates/compiler/src/cli/timer.rs`) |

### `FRS-CODEGEN-*` — Backend emission (1 code)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-CODEGEN-0001` | `codegen` | Backend code generation failed while emitting from FIR. Carries typed `backend`, `detail_code`, and `codegen_code` fields. | `CompilerError::codegen_diagnostics`, via all backend variants |

One code covers every backend deliberately: the failure class is identical and
the backend is a parameter, so the discriminating detail rides in typed fields rather
than multiplying near-identical `FRS-*` codes.

`FRS-COMP-0001`..`0003` are retired; the numbering gap is deliberate (see
below).

### `FRS-UI-*` — User-interface layout (1 code)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-UI-0001` | `transform` | Two or more UI controls claim the same runtime address, so they are indistinguishable to every host. Carries typed `ui_path`, `control_count`, and `control_labels` fields, and one label per conflicting declaration. | the transform's fast lane once dead widgets are pruned, on the interface the module shows (`SignalFirErrorCode::UiDuplicatePath`, `crates/transform/src/signal_fir/mod.rs`), rendered by `ui_layout_error` (`crates/compiler/src/ui_paths.rs`) |

The C++ compiler raises the equivalent `path '...' is already used` while
serializing JSON. Rust checks the grouped `UiProgram` right after propagation
instead, so the same program is rejected regardless of the selected backend.

### `FRS-FIR-*` — FIR verifier (2 codes)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-FIR-0001` | `fir` | FIR verifier error diagnostic (fatal; verifier code in `detail_code` and typed `fir_code`). | `crates/compiler/src/json_naming.rs:27`; currently unreachable from any known DSP input — see caveat. |
| `FRS-FIR-0002` | `fir` | FIR verifier warning diagnostic (verifier code in `detail_code` and typed `fir_code`); promoted to fatal under `--fir-verify-strict`. | `crates/compiler/src/json_naming.rs:28`; reachable for an ordinary DSP under `--fir-verify-strict`. |

### `FRS-SFIR-*` — Signal-to-FIR lowering (8 codes)

| Code | Stage | Meaning | Raised at |
|---|---|---|---|
| `FRS-SFIR-0001` | `transform` | Invalid options passed to signal→FIR lowering. | `crates/compiler/src/json_naming.rs:51` |
| `FRS-SFIR-0002` | `transform` | Empty signal list provided to signal→FIR lowering. | `crates/compiler/src/json_naming.rs:52` |
| `FRS-SFIR-0003` | `transform` | Signal outputs arity mismatch in signal→FIR lowering. | `crates/compiler/src/json_naming.rs:53` |
| `FRS-SFIR-0004` | `transform` | Unsupported signal node in signal→FIR lowering. | `crates/compiler/src/json_naming.rs:54`; reachable, e.g. `tests/corpus/err_rad_writable_table_block.dsp`. |
| `FRS-SFIR-0005` | `transform` | Unsupported binary operator in signal→FIR lowering. | `crates/compiler/src/json_naming.rs:55` |
| `FRS-SFIR-0006` | `transform` | Input index out of range in signal→FIR lowering. | `crates/compiler/src/json_naming.rs:56` |
| `FRS-SFIR-0007` | `transform` | Clocked node (`ondemand`/`upsampling`/`downsampling`) reached signal→FIR lowering before the clock-domain back half is ported. | `crates/compiler/src/json_naming.rs:57` |
| `FRS-SFIR-0008` | `transform` | Clock-environment inference / hierarchical-graph validation failed. | `crates/compiler/src/json_naming.rs:58` |
| `FRS-SFIR-0009` | `transform` | Foreign runtime variable `count` accessed under `-ec`/`-os` (no block count exists in `control`/`frame`). | `crates/compiler/src/json_naming.rs:59` |
| `FRS-SFIR-0010` | `transform` | Block-sensitive reverse-AD operation (`BlockReverseAD`/`ReverseTimeRec`) under `-os`: block-boundary semantics have no one-sample meaning (D2). | `crates/compiler/src/json_naming.rs:62` |

## The no-bundle fallback (`code: null`)

Some `CompilerError` variants carry no `DiagnosticBundle` at all — backend
codegen failures (`Codegen`, `CodegenC`, `CodegenJulia`, `CodegenInterp`,
`CodegenWasm`) and source/import failures (`Import`, `MissingRoot`). None of
the codes in this table apply to them. Under `--error-format json`,
`crates/compiler/src/cli/diagnostics.rs::format_fallback_diagnostics_json`
still emits a single-diagnostic envelope for these so stdout is always valid
JSON (D1), but with `"code": null` instead of a real `FRS-*` code — this is
intentional, not an omission from this table, and consumers should treat
`code == null` as "unstructured legacy error text" rather than look it up
here.

## Retired codes — never reassign

Deleting a code that was never emitted is safe: no consumer can have matched on
it. Reusing its *number* for a different meaning later is not — that is the same
silent break the freeze rule prevents, just delayed. Retired numbers are
therefore burned permanently.

| Code | Retired | Why |
|---|---|---|
| `FRS-COMP-0001` | 2026-07-21 | "parse stage failed" — already covered by `FRS-PARSE-*`, with spans the wrapper lacked |
| `FRS-COMP-0002` | 2026-07-21 | "eval stage failed" — already covered by `FRS-EVAL-*` (incl. the `0099` fallback) |
| `FRS-COMP-0003` | 2026-07-21 | "propagate stage failed" — already covered by `FRS-PROP-*` (incl. `0099`) |
| `FRS-EVAL-0100` | 2026-07-21 | never a code — a literal in a unit test, captured by the textual extraction |

`FRS-COMP-0004` is deliberately **not** renumbered into the gap left by
`0001`..`0003`: renumbering a live code is the one operation the freeze rule
forbids. A gap in the numbering is the correct end state.

## Where this is enforced

- `crates/compiler/src/cli/tests.rs::frozen_frs_code_table_matches_source` —
  re-runs the extraction grep and diffs it against the set documented above;
  fails on an undocumented new code or a renumbered existing one.
- `crates/compiler/src/cli/tests.rs::code_registry_matches_frozen_table` —
  checks that the runtime registry `diagnostics::codes::all_codes()` lists exactly
  the codes documented here, in both directions. Added 2026-07-21 after the two
  were found to have silently diverged (`FRS-EVAL-0006` was emitted but absent
  from the registry).
- `crates/diagnostics/src/codes.rs`'s own `all_codes_follow_stable_format` /
  `all_codes_are_unique` unit tests check the format/uniqueness invariants of
  the registered set.
- `cargo run -p xtask -- diagnostics-quality-check` — requires every declared
  code to be registered *and* to have a table row in **both** this document and
  the user-facing §7 of `docs/faust-error-model-en.md`, so the reader-friendly
  list cannot quietly fall behind this one. It also requires every variant of a
  serialized diagnostics enum (`Severity`, `Stage`, `DiagnosticCategory`,
  `LabelRole`, `TraceKind`, `Applicability`, `SourceKind`) to appear in
  `docs/diagnostics-v2.schema.json`, and rejects any new code that recovers
  machine meaning from note text.
- `crates/compiler/tests/cli_diagnostics_channel.rs` — validates the v2 payload
  of every negative-corpus entry against the published schema, and enforces the
  single-JSON-document-on-stdout contract.
- `crates/compiler/tests/machine_applicable_fixes.rs` — applies every
  `machine_applicable` fix for real and requires the diagnostic it targets to
  disappear without introducing a new one.
