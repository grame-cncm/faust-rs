# Memoization Roadmap

This document tracks memoization sites that already exist in `faust-rs` and
the ones that should be added progressively as parity and performance work
continues.

It complements:

- `porting/phases/phase-0-memoization-strategy-en.md`
- `porting/faust-rust-porting-plan-en.md`

The goal here is operational rather than conceptual:

- identify concrete hot paths,
- describe the cache key and cached payload,
- record the expected semantic constraints,
- keep the rollout incremental and testable.

## 1. Rules

Memoization should only be added when all of the following hold:

1. The computation is structurally re-entrant on a DAG and can revisit the same
   node many times.
2. The cached result is stable for an explicit key.
3. The cache boundary can be documented clearly enough that reuse does not hide
   context-sensitive semantics.
4. A structural or differential non-regression test can be added with the
   change.
5. **The repeat rate is measured, not assumed** — on an input where the stage
   in question dominates.
6. **The key names everything the value depends on.** A node identity is not a
   context: the same `SigId` means one thing inside a clock domain and another
   in its sibling (§2.12d), one thing inside a recursion binder and another
   outside it (§2.17), one class at one de Bruijn level and another at the next
   (§2.18). A key that is too coarse is not slow, it is wrong, and no test that
   only checks compile time will see it.
7. **Count the cost of the key itself.** A key computed by a walk that is
   exponential where the graph is shared can cost more than everything the cache
   saves: §2.19 spent five minutes and ten gigabytes building keys before
   lowering a single instruction, and the fix was the key function, not the
   cache.

Rules 6 and 7 were added 2026-09-11, after a sweep of the sites added since
June found that both had been learned the expensive way.

Rule 5 was added 2026-08-06 because rules 1–4 only test whether a computation
*could* be memoized. §3.1 satisfied all four and turned out to be a
pessimization: 12 % hit rate, 748 k entries stored to avoid 123 k
recomputations. Choose the input deliberately too — the impulse corpus puts
propagation at 2.2 % of compile time where a real DSP puts it at 82 %.

Preferred Rust pattern:

- keep pass-global caches explicit,
- thread them through one pass/session context,
- separate analysis caches from operational lowering caches,
- **and pick the owner by what the cached value depends on, not by habit.**

That last point replaces a flat "do not attach mutable pass state to arena
nodes" (2026-08-06). The prohibition is right about *pass state* — a value that
depends on where the pass currently is must not be parked on a node shared by
every pass. It is wrong about a value that is a pure function of the node
itself: for those the arena is the *correct* owner, because a `TreeId` is only
meaningful to the arena that issued it, so arena ownership makes the memo's
lifetime and its keys expire together and removes invalidation as something
anyone has to remember. That is what C++ does through `CTree::setProperty`, and
it is how §2.5 was fixed. The test that distinguishes the two cases is whether
a fresh arena must see an empty table — if yes, the arena should own it.

## 2. Implemented

Entries are numbered in the order they were written down, not by crate: a
letter suffix marks a sibling of an existing entry, a new number an area the
document had not covered. The inventory was last swept against the code on
2026-09-11, over every commit since 2026-06-22; §2.11, §2.15 and §2.23 were
updated or added with the W7 cost corrections of 2026-10-10 and 2026-10-11;
§2.4e was added and §2.3, §2.4c and §3.7 corrected on 2026-10-16, §2.4e
and §2.4b updated the same day when pattern matchers became persistent, and
§2.4b again for the size of its entries and the pinning of its stores; §2.24
was added and §2.11 and §2.20 updated on 2026-10-16 too; §2.27 was added on
2026-10-24; §2.30 and §2.31 on 2026-11-09; §2.30 was re-keyed on 2026-11-10
(bound recursion variables); §2.15 was re-keyed on 2026-12-30 for the boxes that
hold a clocked block, with §2.6, §2.8, §2.17 and §2.22 updated.

### 2.1 `parser`: imported-source expansion cache

Status: implemented

Location:

- `crates/parser/src/source_reader.rs`

Cache:

- `SourceReader.file_cache: HashMap<PathBuf, ExpandedSource>`

Purpose:

- avoids re-reading and re-expanding the same imported Faust file during one
  source-loading session,
- keeps import expansion deterministic while preventing repeated filesystem and
  parser work.

### 2.1b `parser`: remote import cache

Status: implemented 2026-08-11 (`6be7e164`)

Location:

- `crates/parser/src/source_reader.rs`, in `read_locator`

Cache:

- `SourceReader.remote_cache: HashMap<Url, (Arc<str>, Url)>`, the remote
  sibling of §2.1's field on the same struct,
- the payload is the fetched source and the **final** URL, the one reached after
  redirects.

Purpose:

- one network fetch per URL per session, where a repeat is not merely slow but
  non-deterministic,
- **redirect aliasing**: every successful fetch inserts two entries, under the
  requested URL and under the final one, so a redirect target is canonical and
  cannot slip past the reader's duplicate and cycle detection, nor change the
  base of relative imports.

Constraints:

- failures are not cached: the fetch and the UTF-8 decode both return before any
  insert, so a failing URL is retried at each occurrence,
- the cache is one parse session wide and networking exists only if the host
  installed a fetcher through `with_remote_fetcher`.

Validation:

- `crates/parser/tests/api_bridge.rs` (four remote cases),
  `crates/compiler/tests/remote_fetch_transport.rs` (eight),
- gap: no test counts fetches, so the fetch-once property itself is untested;
  the redirect alias is covered only indirectly.

### 2.1c `parser`: process-wide lexer definition and combined DFAs

Status: implemented 2026-08-06 (`0691179e`)

Location:

- `crates/parser/src/lib.rs`: `LEXERDEF` and `DFAS`, two `std::sync::OnceLock`s

Purpose:

- `lexerdef()` compiles the 128 rules of `faustlexer.l` into automata in 2.3 ms
  and used to be called **once per file**: a two-line DSP importing
  `stdfaust.lib` lexes 453 836 bytes over ten files, so it rebuilt the same
  constant ten times, 23 ms of a 249 ms compile.

Constraint:

- these are the one kind of cache the §1 rules do not govern: the value has no
  key and depends on nothing a compilation owns. It is sound because the
  definition is immutable and every piece of mutable state — position, the
  `comment` / `doc` / `lst` start conditions — lives in the lexer the definition
  hands back.

Validation:

- `cargo run --release -p parser --example lexbench` is kept as the evidence.

### 2.2 `eval`: loaded-source session cache

Status: implemented

Location:

- `crates/eval/src/source_context.rs`

Cache:

- `EvalSourceContext.cache: Arc<Mutex<HashMap<PathBuf, CachedLoadedSource>>>`

Purpose:

- reuses already parsed/loaded source files across `component`/`library`
  evaluation within one evaluator session,
- mirrors the role of the C++ source-reader file cache at the evaluation layer.

Constraint:

- scoped to one `EvalSourceContext`,
- keyed by resolved path, not by raw import string.

### 2.3 `eval`: pattern-matcher automaton cache

Status: implemented

Location:

- `crates/eval/src/lib.rs`
- `crates/eval/src/pattern_matcher.rs`

Cache:

- `LoopDetector.automaton_cache: AutomatonCache`

Purpose:

- memoizes the compiled automaton for one already evaluated `case` rule list,
- avoids recompiling the same effective matcher structure when the same rule
  list is forced multiple times.

Constraint:

- the key is the evaluated rule-list `TreeId`, not the raw syntax tree,
- this is important because lexical evaluation can change the effective rules.

Payload (2026-10-16): the cached automaton is an `Rc<Automaton>`, shared with
every `PatternMatcherValue` built from it. It is immutable once built; before,
each evaluation of a `case`, each lookup of a name bound to a matcher and each
read of a `boxPatternMatcher` handle copied its `Vec<State>`, a clone and a
drop that showed in the profile of the coopiano voice.

### 2.4 `eval`: symbolic `a2sb` lowering cache

Status: implemented

Location:

- `crates/eval/src/lib.rs`

Cache:

- `LoopDetector.symbolic_box_cache: ahash::HashMap<TreeId, TreeId>`

Purpose:

- memoizes `a2sb(expr)` by original box identity,
- preserves residual-value sharing when the same closure or pattern matcher is
  lowered multiple times in one evaluator session,
- matches Faust C++ `gSymbolicBoxProperty`, which ensures repeated uses of one
  residual value lower to one shared symbolic-slot shape.

Constraint:

- the key is the original pre-lowered `TreeId`, not an arity signature or
  normalized form,
- the cache is session-local because the lowered result depends on the current
  closure/PM side stores and slot-number stream,
- this cache is semantic, not just a speed optimization: without it, repeated
  occurrences of one residual node can allocate fresh slots and silently change
  arity and behavior.

### 2.4b `eval`: expression/environment result cache

Status: implemented

Location:

- `crates/eval/src/lib.rs`

Cache:

- `LoopDetector.eval_cache: ahash::HashMap<EvalCacheKey, EvalValue>`

Purpose:

- memoizes `eval(expr, env)` for one evaluator session,
- mirrors the role of C++ `getEvalProperty(...)` / `setEvalProperty(...)`,
- collapses repeated evaluation of shared higher-order box subgraphs such as
  `jpverb` in `demos.lib`, where the same closure-heavy subtree is revisited
  under the same lexical environment many times.

Constraint:

- the key is the original `TreeId` plus the full lexical environment identity
  (`store`, `env_id`, `source_context`),
- this cache is session-local and must not outlive one evaluation pass,
- `EvalValue::PatternMatcher` is not cached. The reason given when this was
  written, that application mutated the rule environments, no longer holds
  since 2026-10-16 (matchers are persistent, §2.4e); C++ keeps one matcher
  per rule list and environment (`getPMProperty`), and caching it here is
  left until a measurement asks for it,
- this is therefore a parity-oriented adapted cache: semantically aligned with
  C++ for first-order boxes and closures, but still narrower than the C++
  tree-property cache because of the current Rust value representation,
- every store a key names is pinned for the pass
  (`LoopDetector::eval_cache_insert`, `pinned_environments`, shared with
  §2.4e), since 2026-10-16: an `EnvFrameKey` holds raw store and
  source-context pointers, and a store freed during the pass, such as an
  `Environment::empty()` root of `a2sb`, could otherwise hand its address to
  a new store whose layers would hit stale entries. No such hit had been
  observed; the pin closes the question §2.4e had left open.

Entry size (2026-10-16):

- an entry is the 32-byte key and an `EvalValue`, which is as large as its
  largest variant. `EvalValue::PatternMatcher` held its 96-byte
  `PatternMatcherValue` inline, so every entry, though only boxes and
  closures are stored, took 128 bytes. The variant is now
  `PatternMatcher(Box<PatternMatcherValue>)`: `EvalValue` is 40 bytes (a
  32-byte `ClosureValue` and a tag), an entry 72. Matchers are few and none
  is stored here, so the extra allocation is off the hot path; environment
  bindings, which hold `EvalValue` too, shrink the same way;
- the pin costs one comparison per insertion: `LoopDetector::last_pinned`
  remembers the store pinned last, which is the program's own store for
  nearly every key, and `pinned_environments` is only probed when it changes.
  On the coopiano voice 9 stores are pinned, holding 76 360 layers, 3 more
  than the stores the apply memo alone pinned;
- measured on the coopiano voice (`faust-coopiano/dsp/coopiano_hammer.dsp`,
  `-double -I .`, release binaries before and after, five interleaved runs,
  `/usr/bin/time -l`): 10.05 M entries, unchanged; evaluation 2.14 s to
  1.80 s best of five (medians 2.27 s to 1.84 s); maximum resident set
  4.51 GB to 2.83 GB; peak memory footprint 4.04 GB to 2.47 GB; whole
  compilation 12.5 s to 12.2 s best of five; generated C++ byte-identical.
  The table has 2^24 buckets at that size: 2.2 GB before, 1.2 GB after, and
  the transient peak was its rehash from 2^23 buckets, both tables live at
  once. The maximum resident set is no longer set by evaluation: the freed
  table's pages stay resident (the live footprint after evaluation is 0.5 GB
  to 0.6 GB in both builds, from `footprint`), and the resident set now
  peaks at the end of the compilation;
- the pin alone, against the boxed variant without it: evaluation 1.78 s
  and 1.80 s best of five, 1.93 s and 1.84 s median, within noise;
- validation: `environment.rs`
  `an_eval_value_is_a_closure_and_a_tag` (the size bound; the inline variant
  gives 96 bytes and fails it), `loop_detector.rs`
  `a_store_named_by_a_memo_key_outlives_its_environment` (two roots
  evaluated with one detector, the first dropped: its store stays alive and
  every key's store is pinned; rejects the pin removed from
  `eval_cache_insert`).

### 2.4c `eval`: normal-form fast path

Status: implemented 2026-09-10 (`2616786f`)

Location:

- `crates/eval/src/normal_form.rs` (the predicate)
- `crates/eval/src/lib.rs`, the two call sites in `eval_value`

Caches:

- `LoopDetector.normal_form_cache: ahash::HashMap<TreeId, bool>`
- `LoopDetector.evaluated_boxes: ahash::HashSet<TreeId>`

Purpose:

- a tree the evaluator has itself produced and that is in normal form — numbers,
  wires, cuts, slots (since 2026-12-19), primitives, waveforms, widgets whose
  label carries no `%` variable and whose parameters are in normal form, and
  the compositions of those — evaluates to itself in every environment, so
  `eval_value` returns it without walking it and without writing an entry per
  environment layer,
- this removes the cubic cost of `ba.take` over a long list: in
  `take(n, (x, xs)) = take(n - 1, xs)` the variable `xs` is bound to the tail of
  the list, already evaluated, and every recursion level is a fresh layer that
  §2.4b's `(expr, env)` key has never seen, so the tail was walked whole at
  every level, `O(n)` per level, `O(n³)` in all.

Key:

- the verdict is keyed by `TreeId` alone, because "is in normal form" is a pure
  function of the tree; by §1 the arena would be its natural owner, and the
  table sits on the session's `LoopDetector` only because the companion set —
  which trees the evaluator produced — is session state,
- the predicate walk is iterative: a list of a thousand elements is a tree a
  thousand levels deep.

Constraints, both found by failing tests rather than by reasoning:

- a **source** tree never takes the path, whatever its shape: it still has its
  constants to fold and it must still be counted against the evaluator's nesting
  budget,
- a `:` whose left side is a numerical tuple is not a fixed point: applying a
  primitive to constants yields `(20 : log)` unfolded and relies on its next
  evaluation to fold it, which the seed of a `fad` in `descend_1D` depends on.
  While that exclusion was missing, the tutorial's `s05_2` and `s07_2` stopped
  learning, seed and occurrence no longer being the same tree,
- identifiers, applications, abstractions, closures, `case`, `with`, `letrec`,
  iterations, accesses, components, metadata, routes, foreign declarations,
  clock-domain blocks and the AD primitives are excluded by construction.

Validation:

- `crates/compiler/tests/eval_normal_form.rs`: a 480-element `ba.take`, the sum
  of the list checked,
- 480 elements go from more than two minutes to 1.0 s and 1090 elements compile
  in 3.1 s, where the C++ compiler takes 6.9 s; goldens, `expand_corpus` and the
  tutorial's learning programs are unchanged.
- slots, 2026-12-19: a slot is the argument `a2sb` gives to the function it
  lowers, and evaluates to itself. Rules that do not end on a slot
  (`process = 3 : fact;`) bind an argument that grows by one node per level,
  `slot - 1 - 1...`; out of the normal form, it was walked whole at each
  level, a time quadratic in the depth budget: 1.0 s at 4 000 levels in
  release, 68 s extrapolated at the release budget of 32 768, so the command
  line ended on its 120 s timeout in place of `FRS-EVAL-0012`. With the slot a
  leaf the same program is refused in 0.9 s
  (`rules_that_do_not_end_on_a_slot_are_refused_in_linear_time` in
  `crates/eval/src/loop_detector.rs`, which times out without it); goldens
  unchanged.

Note: this is a workaround for a representation difference, not parity. The
reason C++ does not pay this cost is **not** hash-consed environments, as this
note said until 2026-10-16: its layers are unique, `pushNewLayer` builds
`tree(unique("ENV_LAYER"), lenv)` (`compiler/evaluate/environment.cpp`); only
the pattern-matching barriers, `tree(BARRIER, lenv)`, are hash-consed. What
C++ does is evaluate a bound value under the *empty* environment:
`evalIdDef` ends with `eval(def, visited, nil)`, so the `(tree, env)` key of
the tail of the list is `(tail, nil)` at every recursion level, and hits. The
Rust `eval_ident_value` evaluates a bound box under the environment of the
lookup, a fresh layer per level. See §3.7, reframed accordingly.

### 2.4d `eval`: closure interning

Status: implemented 2026-08-30 (`db7a0668`)

Location:

- `crates/eval/src/loop_detector.rs`, `LoopDetector::store_closure`

Cache:

- `closure_intern: ahash::HashMap<(TreeId, EnvFrameKey), i32>`, the dense index
  into the existing `closure_store: Vec<ClosureValue>` — the integer carried by
  the `boxClosure(boxInt(key))` node.

Purpose:

- the key is exactly the equality `ClosureValue` already defines, expression
  plus environment identity. Before this, `store_closure` minted a fresh key per
  call, so *n* re-evaluations of one residual abstraction produced *n* distinct
  handles; `a2sb` then lowered each to a *fresh* slot, and propagation saw *n*
  structurally identical bodies under *n* distinct slot environments,
- C++ has no such mode because `closure(...)` is a hash-consed tree node: equal
  closures *are* one node. This restores that identity in the Rust handle
  representation, so it is hash-consing parity rather than caching of a
  computation.

Effect on the other caches:

- §2.4's `symbolic_box_cache` now yields one slot per residual abstraction
  instead of one per occurrence, §2.4b hits more often, and §2.15's key stops
  seeing one fresh slot environment per miss.

Constraint:

- the key holds a raw store pointer; the stored `ClosureValue` clone keeps the
  environment's `Rc` alive, so a pointer inside a live key cannot be recycled.

Validation:

- on `virtualAnalog.dsp`: propagation calls 974 935 to 52 963 (C++ about 8 600),
  eval 0.89 s to 0.47 s, propagation 0.89 s to 0.66 s, total 2.22 s to 1.54 s,
  output byte-identical; over `examples/`, the ratio against C++ goes from 0.74×
  to 0.63×,
- gap: no dedicated test was added; the path is exercised indirectly by the
  residual-closure cases of `crates/eval/tests/core_eval.rs`.

### 2.4e `eval`: function-application memo (`gApplyMemo`)

Status: implemented 2026-10-16

Location:

- `crates/eval/src/apply.rs`, `beta_reduce` and the head of
  `apply_pattern_matcher_value`
- `crates/eval/src/loop_detector.rs`, `LoopDetector::apply_memo`,
  `apply_memo_get`, `apply_memo_insert`

Cache:

- `apply_memo: ahash::HashMap<ApplyMemoKey, EvalValue>`, with
  `ApplyMemoKey { fun, env_key, args }` (`environment.rs`).

C++ counterpart: `gApplyMemo`, the memo of `applyList(fun, larg)` keyed by the
hash-consed function tree — a `closure(...)` or a `boxPatternMatcher(...)` —
and the evaluated argument list (`compiler/evaluate/eval.cpp`, upstream
`6789c5da8`, #1290). The reference branch `8eebea429` does not have it.

Key and payload, mapping status `adapted`:

- an abstraction closure: the `abstr` node, the frame key of the environment
  the closure captured, and the one evaluated argument; the value is the
  reduct, the body evaluated with the parameter bound. One beta-reduction
  rather than the whole list: the rest of the list is applied by the caller,
  with the caller's environment, which Rust's `apply_list` reads for a raw
  `abstr` or `case` box. Memoizing the step keeps the key complete (rule 6),
  and a curried application still hits step by step, since a hit returns the
  same closure, over the same layer, as the miss that stored it;
- a fresh pattern matcher: the `case` node, the frame key of the environment
  it was evaluated in, and the list of its first `arity` arguments; the value
  is what the selected rule evaluates to. Arguments past the arity are applied
  to it afterwards. *Fresh* means built by `eval_case_value` and not applied
  yet: `PatternMatcherValue::fresh_env`, taken by the first application,
  partial or not, so a partially applied matcher is not keyed. Copies keep
  it: a matcher stored as a `boxPatternMatcher` handle (`force_value_to_box`)
  or bound to a parameter and read back (`eval_ident_value`) is keyed like
  the fresh one, which is what C++ does, its `boxPatternMatcher` in the
  initial state being one hash-consed tree per rule list and environment.
  That is sound because matchers are persistent: `apply_pattern_matcher`
  binds pattern variables in a layer pushed for the application (C++
  `pushValueDef`) and never writes into the layers a matcher points to.
  (2026-10-16 update.) Until then it bound them in place into the rule
  environments, every copy of a matcher saw the bindings of earlier
  applications (`DIFF-GAP-018`, now closed), and copies were kept off the
  memo, `fresh_env` being cleared on a handle or a read. Lifting that
  restriction was measured: no change in probes, hits or entries on any of
  the 134 DSPs of `tests/impulse-tests/dsp` and `tests/compile-budget/dsp`,
  nor on the coopiano voice, but a `case` passed to itself through a
  recursion with overlapping calls,
  `fibk(k, n) = k(k, n-1) + k(k, n-2); process = fibk(fibk, n);`, which only
  evaluates since the fix, is exponential without it (release, `n = 27`
  2.2 s, the reference `8eebea429` 50.8 s at `n = 25`) and linear with it
  (under 10 ms, as C++ 2.90.8 with `gApplyMemo`);
- only successful `Box` and `Closure` results are stored. Pattern-matcher
  results are not, for the reason §2.4b excludes them; errors are not; an
  application in progress has no entry, so loop and depth detection see the
  same frames as before;
- box functions are not keyed. C++ has no such case: an evaluated abstraction
  is always a closure. In Rust `eval_value` never returns a raw `abstr` or
  `case` as a box either (they are forced to `boxClosure` / `boxPatternMatcher`
  handles, which `apply_list` sends back to the two memoized arms); what
  remains is `(args) : f` for a first-order `f`, cheap and already served by
  §2.5b.

Why the other caches missed these repeats:

- every application evaluates its body in a layer of its own (`push_scope`;
  C++ `pushNewLayer` is unique too), so §2.4b's `(expr, env)` key of a call in
  that body is new. A call inside a lambda,
  `f_i(m) = f_{i-1}(m) : \(x).(x + 0.5 * f_{i-1}(m))`, was evaluated again when
  the lambda was lowered, made a new closure over a new layer, which §2.4d
  interned as a new handle and §2.4 lowered again: `2^D` for a chain of depth
  `D`;
- a `case` recursion with overlapping calls, `fib(n) = fib(n-1) + fib(n-2)` or
  `ma.chebychev(n)`, evaluates each rule in fresh barrier layers: Fibonacci
  growth, the case the upstream commit was written for.

Lifetime and invalidation:

- one evaluation pass, on the `LoopDetector`, like §2.4b;
- an `EnvFrameKey` holds raw store and source-context pointers, so
  `apply_memo_insert` pins the environment of every key
  (`LoopDetector::pinned_environments`): a store freed during the pass, such
  as the `Environment::empty()` roots of `a2sb`, cannot hand its address to a
  new store whose layers would then hit stale entries. §2.4b's table pins its
  stores the same way since 2026-10-16; until then its entries keyed on a
  temporary store were open to that reuse (recorded here as an open
  question, no case observed).

Measured (release, Apple M5, 2026-10-16):

- `faust-coopiano/faust-rs-issues/r01_eval_call_reuse.sh`, lambda column,
  evaluation phase: `D = 8` 1.2 ms to 0.10 ms, `D = 14` 67 ms to 0.10 ms;
  `D = 512` takes 2.3 ms (the same chain without lambda 1.1 ms). The three
  other columns are unchanged;
- `fib(22)` 194 ms to 0.19 ms, `chebychev(22)` 158 ms to 0.20 ms,
  `chebychev(60)` 0.47 ms;
- the coopiano voice (`faust-coopiano/dsp/coopiano_hammer.dsp`, `-double`),
  where evaluation was 56 % of the compile time: evaluation 12.8 s to 2.0 s,
  maximum resident set 11.1 GB to 4.5 GB, peak footprint 15.9 GB to 4.1 GB,
  whole compilation 22.9 s to 12.1 s, generated C++ byte-identical. Rule 5:
  107 774 abstraction probes for 52 135 hits (48 %), 70 matcher probes for
  20 hits, 55 689 entries;
- the compile-budget basket, release binaries before and after, best of five:
  no case slower beyond noise (worst 1.03 on an 8 ms case); `dx7_alg5`
  `--check` 124 ms to 76 ms (0.61), `reverb_designer` 186 ms to 136 ms (0.73),
  the upstream commit reporting the same kind of gain on dx7;
- persistent matchers, 2026-10-16 (release binaries before and after, best of
  five): the compile-budget basket within noise (worst 1.05 on an 11 ms
  case); the coopiano voice identical in probes and hits, its time
  within 12.0 s to 12.3 s and its maximum resident set unchanged, its generated C++
  byte-identical, with 76 392 environment layers before and 76 357 after
  (the one barrier now shared by every rule of a `case` outweighs the
  binding layers); over the 134 corpus DSPs, 30 751 layers before and
  38 186 after, the same eval-cache entries;
- instrument: `FAUST_EVAL_APPLY_PROFILE=1` prints probes and hits per kind,
  the entries of this memo and of §2.4b, and the environment layers;
- what remains of the voice's evaluation is §2.4b itself: 10.0 M entries at
  about 128 bytes, `EvalValue` being 96 bytes because the pattern-matcher
  variant is stored inline; the rehash of that table is the transient 4.3 GB
  peak at the end of evaluation. (Addressed the same day: the variant is
  boxed, entries are 72 bytes, the peak footprint 2.47 GB, §2.4b.)

Validation:

- `crates/eval/src/apply.rs` tests, each under a 60 s budget on a worker:
  `a_call_in_a_lambda_body_is_reduced_once` (48 levels, `2^48` without the
  memo), `an_overlapping_case_recursion_is_linear` (`fib(40)`, its value and a
  bound on the probes), `the_apply_memo_keys_on_the_closed_over_environment`,
  `a_shared_matcher_does_not_answer_for_a_fresh_one`, and since the
  2026-10-16 update `a_case_handle_passed_through_a_recursion_is_memoized`
  (`fibk(fibk, 40)`), `a_shared_matcher_keeps_its_applications_apart` and
  `applying_a_matcher_leaves_its_rule_environments_untouched`;
- mutations rejected: the memo disabled for abstractions or for matchers (both
  time out), the environment dropped from the abstraction key
  (`f(2)(10)` gives 11) or from the matcher key (`g(2)(0)` gives 1), and
  `fresh_env` kept on a stored handle while bindings were still written in
  place (`f(3)` gives 100); since the update, bindings written in place again
  (`f(3)` gives 100, four tests fail) and `fresh_env` cleared on a stored
  handle (`fibk(fibk, 40)` times out);
- goldens (`xtask golden-check`, 292 cases) and the workspace tests pass;
  `compile-budget-check` gives no verdict on the machine where this was
  written (its calibration DSP runs under the 4 ms floor), hence the
  by-hand basket comparison above.

### 2.5 `eval`: box simplification cache

Status: **implemented, on the mainline path, arena-scoped since 2026-08-06.**
See `porting/eval-box-simplification-memoization-analysis-2026-08-06-en.md`.

Location:

- `crates/eval/src/simplify.rs` (the function),
  `crates/eval/src/pattern_matcher.rs` (the callers today; in 2026-08 it was
  `apply.rs`, on every pattern-match dispatch — see the history below)

Cache:

- `PropertyStore<TreeId>` owned by `TreeArena`, under the `simplified-box`
  property key — the Rust shape of C++ `CTree::setProperty` /
  `gGlobal->gSimplifiedBoxProperty`.

Purpose:

- memoizes numeric box simplification on shared box DAGs, once per
  compilation.

History (worth keeping — the failure was subtle and expensive):

- Until 2026-08-06 the cache was an `ahash::HashMap` supplied by the caller,
  and the dominant caller — `apply.rs`, on every pattern-match dispatch —
  allocated a fresh one per argument. The memo existed; its *scope* did not.
  Every dispatch re-simplified its subtree from scratch.
- This roadmap recorded that state as "implemented but not yet promoted to
  production path", `#[allow(dead_code)]`, and "mirrors the C++
  `gSimplifiedBoxProperty` behavior". All three were wrong, which is why the
  cost went unnoticed: the entry read as done.
- Fixing the scope took the corpus from 18.1 s to 10.7 s (3.81× → 2.30× vs
  C++ Faust) and `reverb_designer` from 7.2 s to 0.75 s, which is faster than
  the reference's 0.84 s.
- The lesson for the rules in §1: rule 2 asks for "an explicit key". A key is
  not enough — the *lifetime* of the table the key indexes is the other half,
  and it is the half that is easy to get wrong without any test noticing,
  because a too-short lifetime is merely slow and a too-long one is silently
  incorrect.

### 2.5b `eval`: box arity oracle memo

Status: **implemented 2026-09-16.**

Location:

- `crates/eval/src/apply.rs`, `infer_box_arity` / `infer_box_arity_cached`,
  `BoxArityCache`
- `crates/eval/src/loop_detector.rs`, `LoopDetector::box_arity_cache`

Cache:

- `ahash::HashMap<TreeId, Option<(usize, usize)>>`: one verdict per box,
  `None` included. The pass-wide table lives in the `LoopDetector`; the
  detector-less entry point (`infer_box_arity`, used by `eval_box_to_int_list_node`)
  opens a call-local one.

Key and payload:

- the key is the box's `TreeId`. The arena is hash-consed and append-only, so a
  box's arity never changes and the memo is exact for the life of the arena
  (the same argument as §2.6 on the `propagate` side);
- the payload is the `(inputs, outputs)` verdict of the evaluator's
  first-order oracle, or `None` when the shape is outside its subset.

Purpose:

- `apply_list` probes the arity of the function and of every argument for each
  primitive application (C++ `applyList` / `boxlistOutputs` → `getBoxType`, the
  under-application rewrite `*(x)` → `(_, x) : *`). The C++ oracle is memoized
  through the tree property `gBoxTypeProperty`; the Rust one was a plain
  recursive walk, so on a shared box DAG it cost the number of *paths*, and the
  applications that probe it multiply that by the number of mentions;
- on the string program of §2.15 the evaluation stage, once propagation was
  memoized, still took 1.8 s at `K = 8`, 5.3 s at `K = 24` and 36 s at
  `K = 148`, all of it in `infer_box_arity` (sampled: 4 600 of 4 600 stacks in
  `match_box` under it). With the memo: 12 ms, 17 ms and 57 ms.

Validation:

- `infer_box_arity_is_linear_on_a_shared_dag` (`apply.rs`): a 64-level
  `(x, x) : +` DAG, 2^64 paths, probed within a 60 s budget on a worker
  thread, and the detector holds one verdict per node;
- `crates/compiler/tests/fad_seed_sharing_cost.rs` compiles the self-contained
  `lsq_1D` string at `K = 8` and `K = 32` under one budget;
- generated C++ byte-identical on the repro at `K = 2`, `4`, `8`, `32`.

### 2.6 `propagate`: box arity cache

Status: implemented

Location:

- `crates/propagate/src/lib.rs`

Cache:

- `ArityCache`, a struct of six maps keyed by `FlatBoxId` (since
  2026-09-16; before, the type alias of its first map; `block_identity` and
  `sampling_rate` added 2026-12-30):
  - `typed`: `box_arity_typed` results, `Result<BoxArity, PropagateError>`;
  - `wiring`: `box_arity_wiring` results, the `ForwardAD`-transparent arity
    the `ExpandAfterRec` recursion mode wires on;
  - `forward_ad`: whether a subtree reaches a `ForwardAD` node
    (`contains_forward_ad`);
  - `block_identity`: whether a subtree holds a clocked wrapper or an AD node
    (`contains_block_identity`), asked at every call of the propagation, which
    selects the key of §2.15;
  - `sampling_rate`: whether a subtree reads `ma.SR` (`reads_sampling_rate`),
    asked in a clock domain only, for the same key. The three questions share one
    walk (`flat::contains_node`);
  - `fad_consumed_locally`: keyed by `(FlatBoxId, consumed_by_parent)`, the
    second scan of `rec_fad_mode`.

Purpose:

- avoids repeated arity inference on the same validated flat-box DAG,
- keeps `box_arity*` queries effectively linear on shared subgraphs,
- keeps the walks a `Rec` node triggers over its branches linear too. Until
  2026-09-16 only `typed` was memoized: `box_arity_wiring` re-walked every
  composition node under a recursion branch, and `rec_fad_mode` ran two
  unmemoized reachability scans per `Rec`, in the arity phase and again in
  propagation. On a hash-consed box DAG each costs the number of *paths*,
  exponential in the sharing depth, and every `Rec` in the DAG (a smoothing
  filter, a delay line) pays it anew. Measured on the string program of §2.15
  written with a hand-written learning recursion and no `fad` (the result memo
  therefore on): arity 2.26 s and propagation 2.47 s at `K = 8`, 45 s and 49 s
  at `K = 148`, all in `box_arity_wiring` / `flat_node_kind` / `match_box`
  under the `Rec` arms; with the four maps, 0.1 ms and 2 ms at `K = 8`,
  0.4 ms and 19 ms at `K = 148` (the whole compile 46 ms and 116 ms).

Notes:

- this is an analysis cache,
- it is intentionally kept separate from traversal/lowering memoization,
- since `29bf4df6` (2026-08-12) the type is still defined here but the mainline
  instance is a field of `compiler::BoxCompileOutput`: it is created in
  `pipeline_to_boxes`, filled by the arity phase, and consumed by the
  propagation phase of `pipeline_boxes_to_signals`. Arity and propagation always
  shared it; what changed is that it now crosses a public API boundary, so a
  host that calls `compile_*_to_boxes` may hold the filled table for an
  arbitrary time, or never continue (the `-e` expansion path drops it unused).
  Its keys stay valid because the arena travels in the same struct, which is the
  §1 test: table and keys expire together,
- `crates/compiler/src/diagnostic_enrichment.rs` allocates its own throwaway
  `ArityCache` for the arity queries of a mismatched sequential composition; it
  is not the pipeline's.

Validation:

- `rec_arity_walks_are_linear_on_a_shared_dag` (`crates/propagate/src/tests.rs`):
  `(_, x) : + ~ _` with `x` a 40-level `(x, x) : +` chain over a constant, a
  box DAG with `2^40` paths and a linear signal graph, must type and propagate
  within a 60 s budget and leave one `wiring` and one `forward_ad` verdict per
  level. Removing the `forward_ad` probe hangs it (checked by hand,
  2026-09-16).

### 2.7 `propagate`: grouped-UI DAG visitation cache

Status: implemented

Location:

- `crates/propagate/src/ui_build.rs`

Cache:

- `UiCollector.visited: AHashMap<FlatBoxId, UiCollectSummary>`

Purpose:

- prevents duplicate traversal of shared flat-box subtrees during UI
  extraction,
- avoids ghost controls and duplicated UI ownership artifacts.

### 2.8 `propagate`: De Bruijn lifting and aperture memoization

Status: implemented

Location:

- `crates/propagate/src/engine.rs`

Cache:

- `PropagateMemo.liftn: AHashMap<(TreeId, i64, i64), TreeId>`, by term,
  threshold and number of levels added (`shift_levels`; `liftn` is the shift by
  one). The third component came on 2026-12-30, when a result of §2.15 began to
  be replayed at another depth, up or down
- `PropagateMemo.aperture: AHashMap<TreeId, i64>`
- `PropagateMemo.min_free: AHashMap<(TreeId, i64), i64>`, added 2026-12-30: the
  innermost binder a term reads (`forward_ad::min_free_level`), for the key of
  §2.15
- `PropagateMemo.slot_env_lift: AHashMap<(SlotEnvId, i64), SlotEnvId>`, added
  2026-08-08 (`c5d6bdb2`)

Purpose:

- avoids repeated full-subtree rewrites in recursive propagation,
- specifically targets the `liftn` and `aperture` hotspots observed in
  profiling on recursive/shared DAGs,
- `slot_env_lift` is the environment counterpart of the lifted tree C++
  synthesizes: repeated entry into the same recursion scope reuses one
  `SlotEnvId` (§2.16) instead of building an equal chain again, which is what
  keeps §2.15's key canonical.

Context:

- threaded through `PropagateContext`,
- remains local to one propagation traversal.

### 2.9 `normalize`: simplify traversal cache

Status: implemented

Location:

- `crates/normalize/src/simplify.rs`
- `crates/normalize/src/normalform.rs`

Cache:

- `SimplifyCache { nodes: HashMap<SigId, Option<SigId>> }`

Purpose:

- memoizes recursive signal simplification,
- uses `None` as a cycle-breaking sentinel for recursion groups,
- ensures each shared signal node is simplified at most once per pass,
- keeps the cache explicit in Rust while preserving the important behavior of
  the C++ `gGlobal->SIMPLIFIED` tree property.

Scope:

- `simplify(...)` still allocates a fresh `SimplifyCache` for one standalone
  signal root,
- `simplify_signals_fastlane(...)` now allocates one `SimplifyCache` for the
  whole prepared output forest and threads it through every output root,
- on a caught simplification panic, `simplify_signals_fastlane(...)` clears the
  cache before returning the original root for that output, so no partial
  traversal state is reused after unwinding.

Why the forest scope matters:

- C++ `simplify(Tree sig)` stores results directly on tree nodes via
  `SIMPLIFIED`, so repeated calls over shared roots reuse previous
  simplification results,
- the initial Rust port created a fresh `HashMap` for every output in
  `simplify_signals_fastlane(...)`; large RAD/FAD-expanded DSPs with many
  related outputs could therefore redo the same `sig_map` and
  `normalize_add_term` work across the forest,
- a macOS `sample` on `rad_fxlms1.dsp` showed the active worker dominated by
  `normalize::simplify::sig_map`, `Aterm::add_sig`,
  `normalize_add_term`, `greatest_divisor`, and `mterm::gcd`, matching this
  missing cross-root reuse pattern.

Semantic constraints:

- the cache key is the canonical `SigId` in one `TreeArena`,
- the cached value is valid only for the same `SigType` map and simplification
  pass,
- typed and untyped simplification must not share one cache,
- the cache is not stored in `TreeArena`; callers choose the pass boundary
  explicitly.

Validation:

- `simplify_with_cache_reuses_seen_root` checks that a repeated root reuses the
  same cache entries,
- `rad_fxlms1.dsp` with `N = 512` compiled through the patched release
  `faust-rs` in about 1.6 seconds after this cache was shared across the output
  forest.

### 2.9b `normalize`: table promotion cache

Status: implemented 2026-08-28 (`80e55328`)

Location:

- `crates/normalize/src/table_promote.rs`

Cache:

- `TablePromoter.cache: HashMap<SigId, Option<SigId>>`

Purpose:

- the Rust port of C++ `SignalTablePromotion`: every table read index and every
  writable table write index is clamped to `[0, size - 1]` unless the index
  interval in the supplied type map proves it already in range,
- the memo keeps the rewrite linear and, more importantly, keeps sharing: one
  access reached twice is rewritten once and both parents point at the same
  rewritten node.

The sentinel, and why it is the same one as §2.9:

- `None` means "visited and unchanged, return the node itself"; `Some(r)` means
  "rewritten to `r`". That identity value doubles as the cycle sentinel: a `Rec`
  node is entered into the table as `None` before its body is visited, so a back
  edge returns it unchanged,
- as in §2.9, the rebuilt `rec(new_body)` is deliberately not written back, so a
  second visit yields the original id. This is `sigMap` parity, not an
  oversight.

Constraints:

- the type map must be the annotation of the *current* forest: the pass runs as
  staging step 2.10b, right after a fresh `retype`, because a stale map silently
  mis-decides the clamp,
- the cache is forest-wide but one call long, and the pass runs once per
  prepare, gated by `-ct`.

Validation:

- eleven unit tests, of which `shared_access_is_rewritten_once` is the one that
  pins the memo,
- `crates/compiler/tests/check_table.rs` for the end-to-end behaviour. No
  performance measurement exists for this cache; it was written for sharing, not
  for speed.

### 2.10 `normalize`: promotion cache in normal-form pipeline

Status: implemented

Location:

- `crates/normalize/src/normalform.rs`, `SignalPromoter`

Cache:

- `SignalPromoter.memo: HashMap<SigId, SigId>`

Purpose:

- memoizes only the context-free reconstruction `promote(sig)` during
  normal-form preparation,
- preserves sharing while inserting only the required casts,
- stays sound because parent-owned integer/real coercions (`select2`,
  delay/table indices, `enable`, `wrtbl` writes, mixed arithmetic) are applied
  outside the cache via explicit helpers.

Note:

- this cache no longer lives in `transform::signal_prepare`; the fast-lane
  consumes the shared promotion pass from `normalize`,
- the cache is intentionally *not* context-tagged: remaining memoized results
  are justified as context-invariant after the node-wise C++ parity refactor.

### 2.11 `sigtype` / `transform`: type results, deliberately short-lived

Status: implemented; rewritten 2026-09-11 because the entry described state that
was deleted on 2026-03-19 (`8b217616`, "Unify fast-lane promotion on canonical
sigtype"). `node_types`, `group_types` and `active_groups` no longer exist
anywhere in `crates/transform`.

Location:

- `crates/sigtype/src/rules.rs`, `TypeAnnotator`
- `crates/transform/src/signal_prepare/mod.rs`, `Staging`

Memoized state:

- `TypeAnnotator.env: HashMap<SigId, SigType>`, the memoized type results, with
  `in_progress: HashSet<SigId>` as the cycle guard for recursion groups,
- `Staging.sig_types: HashMap<SigId, SigType>`, the map the typed passes read.

The thing worth recording:

- `Staging::retype()` rebuilds `sig_types` **wholesale** at each of the five
  schedule points of the preparation (2.4, 2.6, 2.9, 2.12, 2.14, plus 2.10a for
  the table clamp), discarding the previous map each time,
- that is deliberate and is the opposite of a long-lived memo: every rewrite
  pass invalidates the typing, so the annotation is memoized *within* one sweep
  and thrown away between sweeps. A pass that read a stale map would clamp,
  promote or simplify against types that no longer describe its forest,
- this is still memoized analysis state rather than a lookup cache: the
  annotator seeds recursion groups and iterates them to a fixpoint.

Within one annotation, the fixpoint (updated 2026-10-11, `9787e027`):

- the recursive groups' types are C++ `typeAnnotation`'s Jacobi iteration,
  `updateRecTypes` over every group reading the previous iteration's
  approximations, and the memo was cleared at every iteration
  (`update_rec_types`, as C++ `startNewVisit`). In a chain of N recursions a
  change crosses one group per iteration: N + 1 iterations of N bodies, run
  six times per compilation by `retype()`,
- `env` now survives the iterations. `GroupCones` records, per group, the
  nodes its body's inference may memoise (stopping at `SYMREC` nodes and
  `SYMREF` variables, whose types are the seeded approximations) and the
  groups that read it. An iteration recomputes only the groups one of whose
  read approximations changed in the previous one, after removing their
  cones from `env`; the others would compute their approximation again,
- the key is still the `SigId`, valid for one assignment of the seeds:
  the cones are exactly what a seed change invalidates (rule 6). `==` on
  types ignores `lsb` and `res`, as in C++, so a change is any field's change,
  which reaches the readers, while the end of the iteration is decided by
  `==`, as in C++. Tracking changes by `==` first left stale `lsb` seeds and
  changed 65 node types of `dm.springreverb_demo`,
- measured: `+ ~ sin` chained N times, `fir-prepare-normalize` took 4.0 s
  at N = 1024 (×4 to ×5 per doubling) and takes 1.1 s at 2048; 30 body
  inferences per group from N = 50 to 800, against N + 1. A
  feedback whose `lsb` falls at every iteration (`+ ~ *(0.5)`) changes all
  the way and costs half the full iteration, still N².

Validation: `the_incremental_fixpoint_gives_the_jacobi_types` against the
full iteration, kept test-only as `solve_recursive_groups_jacobi`, every
field and the warnings; `a_chain_of_recursions_infers_each_body_a_bounded_number_of_times`.
Both solvers were also compared on every annotation of the corpus (4 918) and
of the 2 227 `faustlibraries` tests (18 547), field for field.

Invalidation by changed seed (updated 2026-10-16):

- `GroupCones` is gone. Its cone of a group was every node reachable from
  the body (stopping at the seeds), and an iteration removed the cone of
  every stale group: a node shared by k bodies was listed k times and
  removed k times per iteration. On the faust-coopiano soundboard (2 574
  groups, an outer recursion coupling a bank of inner ones) that was
  31.5 M cone entries built in 1.0 s and 189 M removals in 1.3 s per
  annotation, for 0.19 s of inference: 2.6 s per `retype`, six per
  compilation,
- `SeedWalk` records the walk of the bodies' inference once per
  annotation, upside down: for every node it reaches, the nodes that visit
  it as a child (those whose children inference visits), and each group's
  references. After an iteration that changed seeds, `invalidate` climbs
  from the changed groups' nodes, variables and references: the nodes
  reached are exactly those whose type reads a changed seed, they leave
  `env`, and the bodies among them are the next iteration's stale groups
  (the readers the cones gave). A type that reads no changed seed stays: it
  was computed from seeds that have not changed since, so it is what a
  recomputation would give (rule 6: a memoised type depends on the node and
  on the seeds it reads, and those did not change). Nodes reading no seed
  (tables, controls, closed subexpressions) are never removed. The cost of
  an iteration is the part of the memo that went stale,
- three variants were measured and rejected on the way: cones restricted
  to the nodes that reach a seed (31.5 M → 11.6 M entries, `retype`
  2.6 → 1.45 s: the coupling makes most nodes reach hundreds of groups);
  per-node seed sets with per-group dependents lists (27 M set entries,
  136 M removals: worse); and one downward walk from every body after each
  iteration (`retype` 0.27 s on the soundboard, but every iteration walked
  the whole forest, so chains of recursions, which change one group per
  iteration, were N² again: `spectral_level --check` ×1.9 and
  `parametric_eq` ×1.6 in the compile-budget basket),
- measured: the test bank of 300 inner groups over a 300-node closed
  subexpression (3 612 nodes) climbs from 6 014 nodes over its four
  iterations, where cones visit n·(n + m) = 180 000 nodes per iteration; a
  chain of 200 recursions climbs from 42 378 nodes for 5 646 body
  inferences; on the soundboard `fir-prepare-normalize` goes from 15.6 to
  2.6 s.

Validation: `a_coupled_bank_gives_the_jacobi_types` (the coupled shape,
every field and the warnings), `invalidation_visits_each_node_once_per_iteration`
and `invalidation_in_a_chain_climbs_only_from_what_changed`, plus the two
tests above; every annotation of the corpus compared with the Jacobi reference
field for field, recorded in `porting/journal/2026-10-16.md`.

### 2.12 `transform`: signal-to-FIR lowering cache, scoped by region

Status: implemented; scope stack since 2026-07-15 (`b6d589a6`); parent links
since 2026-10-17

Location:

- `crates/transform/src/signal_fir/module/region.rs` (the type),
  `module/core_lowering.rs` (the single lookup and the single insertion),
  `module/clocked.rs` (push and pop around a guarded body)

Cache:

- `RegionCache { scopes: Vec<HashMap<SigId, FirId>>, parents: Vec<Option<usize>> }`,
  owned by `SignalToFirLower`, so one compiled module long; scope 0 is the
  current top-level sample loop and each open guarded region pushes one scope,
  whose parent is the scope of its clock domain's parent region
  (`open_child_under`, depth from `parent_block_depth`), not necessarily the
  scope below it,
- `get_at(depth, sig)` walks from the effective depth through the parent links;
  `insert_at` writes at the depth the region tracker reports, so an insertion
  redirected to an ancestor clock domain lands in the ancestor's scope and
  legitimately survives the child's close.

Purpose:

- memoizes already lowered FIR expressions for shared signal DAG nodes and keeps
  lowering linear in the shared graph size,
- the scope stack encodes the visibility rule: a value computed in a region may
  be reused in that region and its descendants only; any other reuse has to go
  through named storage.

The failure mode the isolation prevents:

- once shared sample-rate expressions are materialized as stack temporaries at
  their scheduled position, a flat cache lets two sibling `ondemand` blocks
  share a temporary that only the first block declares, and verification rejects
  the second block's load of an out-of-scope variable. A guarded child may only
  narrow reuse, never widen it.
- (2026-10-17) the same failure through the stack order: a block reached from
  an unrelated domain's payload (the payload reads its hold fields) is lowered
  while that domain's block is still open, but emitted in its own parent
  region, before it. Walking contiguous scopes let it reuse a temporary
  declared in the open sibling (`FRS-FIR-0001 use of undeclared variable`,
  faust-coopiano's hammer program). Parent links skip the open sibling; the
  block's clock and guard are emitted at the same parent depth.

Note on what stayed global:

- the first-emission trace (`emission_seen` / `emission_order`) is a separate,
  module-wide set, kept global on purpose so that narrowing lexical visibility
  does not lose the schedule-conformance trace compared against the chosen
  schedule.

Validation:

- `region.rs` unit tests `parent_entries_are_visible_in_children`,
  `child_entries_do_not_escape_to_siblings`,
  `redirected_parent_entries_survive_child_close`,
  `child_opened_under_an_outer_parent_skips_the_open_sibling`,
- `crates/compiler/tests/clocked_emission_structure.rs::sibling_ondemand_regions_do_not_reuse_local_scheduled_temporaries`,
  over all four scheduling strategies, and
  `block_reached_from_a_sibling_payload_sees_only_its_parent_region` (fails
  before the parent links),
- the parent links changed no generated code: the 595 programs of `tests/` and
  `examples/` that compile give byte-identical C++ before and after.

### 2.12b `transform`: FIR common-subexpression materialization, per scope

Status: implemented 2026-07-09 (`03127f30`)

Location:

- `crates/transform/src/signal_fir/cse.rs`

Caches:

- `count_fir_value_uses(...) -> HashMap<FirId, usize>`: how many times each
  shared FIR value is consumed **inside one scope**,
- `RewriteState.materialized: HashMap<FirId, (String, FirType)>`: the temporary
  already emitted for a shared value in the scope being rewritten.

Purpose, and the scope lesson:

- the pass used to run only on the flat tier buckets and deliberately did not
  descend into block or loop bodies. An `ondemand` guarded block is such a body,
  so a fully shared `O(N log N)` butterfly inside it was emitted as about `2N`
  inlined trees, `O(N^2.6)` arithmetic — worse than a naive DFT,
- `materialize_scope` now recurses into `If` / `Control` / loop / `Block` bodies
  as independent scopes: fresh counts, temporaries declared inside the body and
  never hoisted across the guard, with the name counters threaded so names stay
  unique across the scope tree.

Why the counts are recomputed per scope instead of shared:

- a use count is only meaningful for the scope that will emit the temporary;
  reusing a parent's counts would hoist a value across a guard that may not run.

Measurements (framed FFT):

- arithmetic operations at `N = 128`: 234 632 to 5 428, and the family back to
  `O(N log N)`,
- at `N = 256`: interpreter codegen 9.2 M lines to 60 k, compile 8.6 s to 1.8 s,
- numerics unchanged.

Relation to §3.4: occurrence counting already exists here, at FIR level. A
codegen-side cache would have to respect this same per-scope boundary.

### 2.12c `transform`: straight-line scalar table-load reuse

Status: implemented 2026-07-16 (`10c86026`, `28c29bd0`, `68604a30`, `edeb5c32`,
`8ed16955`)

Location:

- `crates/transform/src/signal_fir/cse.rs`, `reuse_straight_line_scalar_loads`

Cache:

- `cached_loads: HashMap<TableLocation, FirId>` with
  `TableLocation { name, access, index }` and
  `CanonicalTableIndex::{Constant(i32), Unknown}`,
- the payload is a load of the *first* stack temporary that already holds that
  table slot, not a re-emitted table read.

Lifetime:

- one flat scalar statement list, that is one sample-loop body; the pass refuses
  to run at all if the list contains a nested execution scope.

Invalidation, which is the whole content of this entry:

- a table store with a literal index invalidates only the slots that may alias
  it, and aliasing is assumed unless *proved* impossible,
- a store with a non-literal index, or an array shift, invalidates every slot of
  that table,
- a call, a tee, a DSP allocation or any nested control structure clears the
  cache entirely,
- a plain scalar store is deliberately **not** a table barrier: FIR names table
  storage explicitly, so committing a scalar cannot alias a table slot. Its
  value is still scanned for a nested call.

Why this is the correctness-sensitive one:

- every other cache in this document is an optimization whose failure is slow
  code. Here a missed alias loses an optimization, but a *false* proof of
  non-aliasing changes what a recursive DSP computes. Hence only literal
  subscripts are exact and two dynamic reads are never conflated.

Validation:

- seven unit tests in `cse.rs`, from `scalar_load_effects_distinguish_exact_and_dynamic_table_writes`
  to `straight_line_load_reuse_does_not_cross_nested_scope`,
- emitted-code witnesses in `crates/compiler/tests/signal_fir_lane.rs`,
- the C++ impulse matrix green for all 92 applicable DSPs under `-ss 0..3`; no
  compile-time change, this is a code-quality pass.

### 2.12d `transform`: FIR state names keyed by clock occurrence

Status: implemented 2026-07-18 (`ab41eada`)

Location:

- `crates/transform/src/signal_fir/module/mod.rs`:
  `state_name_by_node: HashMap<(SigId, Option<u32>), String>`,
  `scheduled_state_updates: HashSet<(SigId, Option<u32>)>`,
- `crates/transform/src/signal_fir/delay/manager.rs`, the delay lines of one
  occurrence.

What happened:

- delay lines, recursion carriers, current-sample bindings and update
  deduplication were keyed by `SigId` alone. Two sibling `ondemand` regions
  consume a shared hash-consed stateful payload, so the second region reused the
  state **and** the stack binding owned by the first, and FIR verification
  reported an undeclared recursion variable.
- The keys are now `(SigId, clock_context)`, with the equivalent contextual keys
  for recursion outputs, and generated names carry a deterministic domain
  suffix.

The rule this leaves behind:

- persistent state and local current-sample bindings may be shared only inside
  the same occurrence clock context. C++ gets this for free because its subgraph
  flow hands each region an independent state instance; the Rust prepared DAG
  keeps one shared node identity across sibling domains, so the key has to carry
  the domain.

Validation:

- focused delay-planner and all-strategy structural regressions, the
  `ondemand_18_toggle_morph.dsp` case compared frame by frame against the C++
  reference over 60 000 frames.

### 2.12e `transform`: delay planner dominance memo

Status: implemented; key extended 2026-07-18 (`ab41eada`)

Location:

- `crates/transform/src/signal_fir/delay/plan.rs`, `DelayPlanner`

Memoized state:

- `best_seen_delay: BTreeMap<(SigId, Option<u32>), i32>`, the largest
  path-accumulated delay a signal occurrence has been reached with,
- `scanned: BTreeSet<(SigId, Option<u32>)>`, the first-visit marker that records
  the per-occurrence carrier maximum.

Purpose and rule:

- one traversal produces both delay-plan maps; a node is revisited only when
  reached with a **strictly larger** accumulated delay, which is what fills the
  recursion-output sizing table without a second pass,
- the two maps are ordered, not hashed: their iteration order becomes struct
  field and clear-loop emission order, so a hash map would make generated code
  non-deterministic between runs.

### 2.13 `transform`: unary symbolic recursion discovery visitation set

Status: implemented

Location:

- `crates/transform/src/signal_prepare/rewrites.rs`

Memoized state:

- `HashSet<SigId>` threaded through `collect_unary_sym_groups(...)`

Purpose:

- memoizes traversal reachability while discovering unary symbolic recursion
  groups during `prepare_signals_for_fir(...)`,
- ensures each shared signal node is analyzed at most once for this discovery
  phase,
- prevents exponential revisitation on shared DAGs such as
  `dsp/cubic_distortion.dsp`.

Constraint:

- this is traversal-state memoization, not a semantic result cache,
- it is scoped to one preparation forest and only guards the read-only
  discovery walk that populates the unary-group map.

### 2.14 `tlib`: de Bruijn recursion conversion memos

Status: implemented

Location:

- `crates/tlib/src/recursion.rs`

Caches:

- `convert_memo: AHashMap<TreeId, TreeId>`
- `substitute_memo: AHashMap<(TreeId, i64, TreeId), TreeId>`
- `aperture_memo: AHashMap<TreeId, i64>`
- additional `(TreeId, i64) -> TreeId` memo for recursive lifting helpers

Purpose:

- preserves graph sharing while converting de Bruijn recursion to symbolic
  recursion,
- avoids repeated substitution and aperture queries on shared recursive trees.

### 2.15 `propagate`: exact Box-to-Signal result memo

Status: implemented 2026-08-08; the slot-environment restriction removed
2026-08-30 (`b196ed7e`); the AD exclusion removed 2026-09-16; the clocked
wrapper exclusion removed 2026-09-18; inner `Par` nodes no longer probed
2026-10-10 (`1abe4c4e`); a box that holds a block keyed on the recursions its
inputs read 2026-12-30

Note (2026-10-10): `par(i, N, _)` is a chain of N `Par` nodes, and each
level was propagated through `propagate_in_slot_env`, interning its N − k
wide input bus as a memo key: the key cost N² (rule 7), 3.10 s of
propagation at N = 16384. The `Par` arm of `propagate_inner` now collects the
leaves of a nested chain and propagates each on its slice, so the leaves and
the outermost `Par` keep their entries and the inner `Par` nodes, which only
concatenate, have none: 0.006 s. `a_nested_par_propagates_each_leaf_once_and_no_inner_par`
counts the probes (2 977 against 6 975 for a 4 000-leaf chain).

Location:

- `crates/propagate/src/result_memo.rs`
- `crates/propagate/src/engine.rs`

Cache:

- `PropagateMemo.results: PropagateResultMemo`, a compilation-scoped
  `AHashMap<PropagateResultKey, BusKey>`.

Key and payload:

- the exact key is `(FlatBoxId, SlotEnvId, UiPathId, PropagationModeKey,
  input bus)`;
- `PropagationModeKey` contains the clock environment/domain and FAD
  suppression state, so future eligibility expansion cannot alias those
  contexts accidentally;
- since 2026-12-30, for a box that holds a clocked wrapper or an AD node
  (`ArityCache::block_identity`), the inputs and the slot bindings are written
  as in the body of the innermost recursion they read, `PropagationModeKey`
  holds that recursion (`RecScopeId`), and the entry holds the number of binders
  between the two (`shift`); see "Why the spelling of the inputs was wrong"
  below;
- zero-, one-, and two-signal buses are stored inline; longer buses are
  canonicalized in a per-run `Arc<[SigId]>` interner;
- the payload is the exact output signal bus, using the same compact bus
  representation.

Purpose:

- adapts C++ `propagate(...)` / `gResult2Memo` to reuse an already propagated
  Box under the same canonical lexical, UI, execution-mode, and input context;
- removes the repeated recursive propagation exposed by smoothed
  Jiles-Atherton parameters while preserving canonical signal sharing and
  diagnostic origins.

Safety and scope:

- a linear whole-root scan of the flat Box DAG runs before the table is
  enabled. Since 2026-09-18 no node kind disqualifies a root: forward/reverse
  AD since 2026-09-16, the `ondemand`/upsampling/downsampling wrappers since
  2026-09-18 (below). The scan is kept as the one place where a node kind
  with a side effect that cannot be replayed would say so, and it reports a
  malformed flat Box before any replay;
- a clocked wrapper allocates one clock domain per propagation **miss**; a
  hit replays the outputs of the first propagation and with them the domain
  they carry. The key holds what C++ `makeClockEnv` names a domain by, the
  tuple `(parent, slotenv, path, box, inputs)` (the parent domain through
  `PropagationModeKey`), so the same wrapper reached again in the same
  context with the same inputs *is* the same block, and two structurally
  identical instances in different contexts still get distinct ids;
- the pending forward-AD seed vector is replayed, not barred. It is write-only
  during propagation (only the `Rec` arm drains it), so the seeds one call
  appends are a function of its exact key: each entry stores that delta next
  to its output bus (`ResultEntry { outputs, pending_fad_seeds }`) and a hit
  appends it again. The per-call barrier on a non-empty vector is gone;
- nothing else is excluded. The table was limited to non-empty lexical slot
  environments between 2026-08-08 and 2026-08-30; that restriction is gone, and
  every eligible call past the warm-up now probes, as the C++ wrapper does;
- an exact-key hit records only its own provenance boundary, while the first
  miss records the full descendant derivation forest;
- the table is intentionally one propagation run wide. It must not cross
  arenas, compilation sessions, or mutable propagation contexts.

Adaptive policy and validation:

- the first 1,024 eligible calls run on the previous allocation-free path; only
  a traversal large enough to amortize hashing and retained input buses
  activates the table;
- the counters `result_memo_probes` and `result_memo_hits` in
  `crates/propagate/src/profile.rs` report the hit rate on stderr, but only if
  `FAUST_PROPAGATE_PROFILE` was set in the environment when the traversal was
  created and the run made at least a thousand calls. That is the instrument
  §1's rule 5 asks for, and it is the C++ flag of the same name;
- unit tests cover inline and interned buses, slot/UI key separation, warm-up,
  replay, and the AD/clock safety gate;
- on the 1,110-symbol faustlibraries corpus, the adaptive result is 71.25 s
  versus the 70.86 s pre-change reference (+0.55%), whereas always-on caching
  cost 79.17 s;
- retained generated C++ is byte-identical. The smoothed stereo sentinel drops
  from roughly 1.23 s to 0.215 s in propagation, and the two production
  Jiles-Atherton cases improve by 12.7x and 5.8x respectively.

Why the AD exclusion was wrong (2026-09-16):

- it switched the memo off for the **whole** root of any program mentioning
  `fad` or `rad`, so every shared box subtree was re-propagated once per
  reference, and the references multiply along the nesting: `op.lsq_1D` on a
  waveguide string, whose seed `p1 = clip(lo, hi, init + prev)` is mentioned a
  dozen times by the interpolated delay and whose `init` was a `K`-lane
  autocorrelation fold, propagated in 9.3 s at `K = 2` (18 M `seq` calls, the
  `fad` box 200 times) and about 4 s more per lane: 34 s at `K = 8`, 115 s at
  `K = 24`. The same program without the `fad` took 0.07 s;
- the exclusion guarded one side effect, the pending seeds, that a two-field
  entry replays exactly. With the replay, propagation of that program is
  0.03 s at `K = 8` and 0.7 s at `K = 148` (5 ms per lane, linear), the
  generated C++ byte-identical, and the `ddsp_examples` / `optimizers_lib`
  fixtures keep their numbers;
- tests: `fad_root_reuses_the_result_memo_for_shared_subtrees` and
  `result_memo_hit_replays_pending_fad_seeds_across_recursions`
  (`crates/propagate/src/tests.rs`; the second one fails without the replay,
  both fail with the old gate), `hit_replays_the_pending_fad_seed_delta`
  and `root_safety_gate_admits_ad_and_clocked_wrappers`
  (`result_memo.rs`), and the end-to-end budget
  `crates/compiler/tests/fad_seed_sharing_cost.rs`. §2.5b is the other half
  of the same finding, on the evaluator side.

Why the clocked wrapper exclusion was wrong (2026-09-18):

- the same shape as the AD exclusion: it switched the memo off for the
  **whole** root of any program mentioning a wrapper. A box shared between
  several wrappers was re-propagated once per reference, and any `fad` over
  it augmented each copy. On the `rir.lib` network held by `op.on_change`
  (an `ondemand` fired when a parameter changes) under the twenty `frame_sum`
  ondemand blocks of an EDR loss, the propagated DAG of the smallest instance
  (2 lines, 2 sections, one tangent) was 141 050 nodes against 4 159 with the
  coefficients taken directly, and the 21-tangent online program of
  faust-diff-rir compiled in 17 min 29 s against 23 s;
- the exclusion guarded a side effect, the fresh domain id, that the output
  bus already carries (as the `SIGCLOCKENV` token of every `Clocked(env, y)`
  the wrapper emits): replaying the bus replays the domain, and the key is
  exactly the C++ identity of that domain. What the side table
  (`clock_domain.rs`) refuses is the *structural* collision of two instances
  in different contexts, which the key keeps apart; "one fresh id per
  propagation" in its documentation now reads "per miss";
- with the replay, the smallest instance is 6 088 nodes, the N=4, B=4, P=4
  case compiles in 0.42 s instead of 12.5 s (propagation 0.038 s instead of
  1.38 s), and the online program in 28 s. The change uncovered a placement
  bug, `FRS-FIR-0001` on a `Konst` value held by a wrapper, fixed the same
  day in `signal_fir/placement.rs` (not a memo). Golden snapshots unchanged,
  the impulse tests and the clocked differential tests keep their samples;
- tests: `a_shared_wrapper_box_is_one_clock_domain_after_the_memo_warms_up`
  (`par(i, 600, g)` on one shared `g = ondemand(...)` counts fewer than 600
  domains; 600 with the gate put back) and
  `different_inputs_of_a_shared_wrapper_box_stay_distinct_domains` (the same
  `g` under two inputs counts two), both in
  `crates/compiler/tests/clocked_shared_box_one_domain.rs`. Journal
  `porting/journal/2026-09-18.md`.

Why the spelling of the inputs was wrong (2026-12-30):

- the key compared the inputs as de Bruijn terms, and a `DEBRUIJNREF(n)` is
  relative to the depth it is read at. For a plain signal that is harmless:
  equal spellings give equal outputs, wherever they are read. For a clocked
  wrapper the outputs carry a domain id, which is not a function of the
  spelling, and the key was wrong in both directions;
- one block with two spellings: `b = block(clock, x + y)` read in
  `outer(y) = b + (inner ~ _)` and in `inner(z) = 0.5*z + b` has `y` at level 1,
  then 2. It was two domains, so two loops and two states, both computed;
- two blocks with one spelling: in `(r1 ~ _), (r2 ~ _)`, a block of `r1` and
  one of `r2` written by the same box each read *their* loop at level 1. They
  were one domain, hence one write position for the long delay lines of both,
  advanced by every fire of either: each read nearer than its delay, and the
  output was wrong;
- C++ has neither: its environment is a tree of the signal graph that holds the
  inputs, `deBruijn2Sym` names its recursions with the rest, and two domains are
  compared after. A Rust id is a leaf, fixed before the conversion, so the key
  has to name the recursions itself. `engine::recursion_place` does: the inputs
  lowered to the innermost recursion they read, and that recursion. A replay
  shifts the outputs and the pending seeds by the difference of depth, and
  `de_bruijn_to_sym` (§2.14) then gives both readings the same nodes;
- a recursion that holds a block is memoised from the first call, like the
  blocks (`allocates_identity`): propagated twice it would be two scopes, and
  its blocks two blocks;
- cost (rule 7): `block_identity` is one lookup per call. The lowering runs only
  for the boxes that hold a block, inside a recursion, and its two walks are
  memoised (§2.8);
- measured: the generated C++ of the `.dsp` of `tests/` and `examples/`, and of
  the projects next to the repository, is the same byte for byte but for the
  programs of this shape, which lose blocks and keep their samples to the bit:
  the network learner `fdn_online_hoist_learn` of faust-diff-fdn 14 clocked
  blocks to 3, the forks of faust-forklift 21 to 12, the X-ray pair of
  faust-diff-demo 3,075 lines of C++ to 2,315;
- tests: `crates/compiler/tests/clocked_block_across_recursions.rs` (blocks
  shared across depths, and blocks that must stay apart, against references that
  do not go through the memo) and `shifting_levels_down_and_up_is_the_identity`
  (`propagate/tests.rs`). Journal `porting/journal/2026-12-30.md`.

The sampling rate, an input the key did not name (2026-12-30):

- `ma.SR` in the body of an `upsampling` or a `downsampling` is multiplied or
  divided by the clock of the block. The box `SR` has no input and no free slot,
  so its key was the domain alone, the same at every depth of `~` in the body.
  Its output is not: a clock that comes from a loop around the block is a de
  Bruijn term, one level further under each binder of the body. The term was not
  lifted, which gave wrong samples whatever the memo did, and lifting it alone
  would have made the memo replay it at another depth;
- a box that reads the rate (`sampling_rate`, §2.6) is therefore keyed like one
  that holds a block, `recursion_place` counting the clocks of the active
  domains with the inputs (`rate_level`). The domain is in the key already and
  says which clocks: only the recursion and the shift had to be added. When no
  clock reads a recursion, which is the usual case, the key is the exact one;
- cost: one lookup per call inside a clock domain, and the lifting of the clocks,
  memoised (§2.8), for the boxes that read the rate;
- tests: the last three of
  `crates/compiler/tests/clocked_block_across_recursions.rs`. Two fail when the
  clock is lifted and the key left alone.

Why the slot-environment restriction was wrong (2026-08-30):

- it barred the memo from the case it matters most for. A program written as
  top-level definitions evaluates to a DAG of shared, slot-free subtrees, and
  every reference re-propagated the whole subtree; C++ memoizes unconditionally
  and cuts each revisit at the first shared node,
- on `virtualAnalog.dsp`, then the worst case in `examples/` at 1.48× the C++
  compile time: propagation volume 7.5 M calls to 0.97 M (C++ about 8 600), the
  propagation stage 1.49 s to 0.89 s, total 2.78 s to 2.22 s, output
  byte-identical; over the whole `examples/` tree the ratio against C++ went
  from 0.81× to 0.74×,
- the 2026-08-08 concern, key bookkeeping on `parametric_eq`, no longer
  reproduces: the A/B is flat to slightly faster. What changed in between is
  that the keys became canonical (§2.16) and buses interned, which is the honest
  reading of the reversal — the original measurement was right about the
  representation it measured.

### 2.16 `propagate`: canonical context identities

Status: implemented 2026-08-08 (`c5d6bdb2`)

Location:

- `crates/propagate/src/context_id.rs`

Interners:

- `SlotEnv.interner: AHashMap<SlotBindingKey, SlotEnvId>`: slot bindings form a
  persistent chain, and equal construction histories receive equal compact ids;
  binding is a hash lookup, restoring a scope is one id assignment, and a
  shadowed binding stays in the parent chain,
- `UiPathContext.interner: AHashMap<Vec<UiGroupPathSegment>, UiPathId>`: one id
  per normalized grouped-UI path, interned once per propagation run.

Purpose:

- C++ passes hash-consed trees as the slot environment and the UI path, which is
  what makes its result-memo key pointer-sized. Rust cannot put a mutable map
  and an owned path in a key at that price; these ids adapt the representation,
- they are what made §2.15 affordable, and §2.8's `slot_env_lift` is built on
  them.

Constraint:

- the ids are one propagation run wide and must not cross arenas or sessions.

Validation:

- `slot_environment_interns_equal_binding_histories`,
  `slot_environment_shadowing_and_restoration_are_lexical`,
  `rebuilt_slot_chain_receives_the_same_identity`,
  `ui_paths_intern_equal_normalized_values_and_restore_exactly`.

### 2.17 `propagate`: forward-AD memos

Status: implemented 2026-07-10 (`e4181cc6`), extended 2026-09-05 (`adaca773`),
rescoped 2026-09-05 (`93f00111`), extended 2026-09-19 (`9e5d9320`, recorded
2026-10-18), extended 2026-10-18 (`zero_folder`), dual cache rescoped by binder
frame 2026-11-08, extended 2026-12-24 (`integer_contents`)

Location:

- `crates/propagate/src/forward_ad.rs`, on `ForwardADTransform`

Caches, all one `fad(expr, seeds)` lowering long:

- `frames: Vec<AHashMap<(SigId, i64), Dual>>` (named `cache` until
  2026-11-08), the dual `{ primal, tangents }` of each rewritten node, one map
  per binder frame: `frames[0]` for the whole lowering, `frames[f]` for the body
  of the `f`-th recursion on the descent path, pushed on entering it and popped
  on leaving it. An entry goes to the frame of the innermost binder its term
  references (`memo_slot`, from `min_free_level`), keyed by the node and the
  depth it was met at (a closed term under `CLOSED_DEPTH`, since it means the
  same thing at every depth). The recursion arm still inserts a placeholder for
  the group being built, in the body's frame,
- `min_free_memo: AHashMap<(TreeId, i64), i64>`: the smallest free reference
  level of a node above a threshold, which places its entry,
- `dependency_memo: AHashMap<(SigId, usize, usize), bool>`: can the subtree
  rooted here depend on a seed? The tuple is the node, the number of binders the
  **transform** has entered, and the number this dependency walk has itself
  descended: seeds are spelled at the sum, reference levels are compared against
  the second alone. Keying on the total depth was tried and served an "internal"
  answer to a transform already inside the recursion, which broke every
  recursive FAD test,
- `aperture_memo: AHashMap<TreeId, i64>`: the de Bruijn aperture, same shape as
  §2.8 and §2.14 but a distinct instance with a narrower life (removed
  2026-11-08 with the closed-entry filter it served),
- `od_aug_cache: AHashMap<SigId, SigId>`: the augmented twin of a clocked
  wrapper. This one is a sharing invariant rather than a speed memo: every
  consumer must route through the *same* augmented block, or a stateful body
  executes twice per fire. Since 2026-12-30 one domain also has one twin *domain*
  per lowering (`domain_rename` is asked before allocating): the same block read
  at two depths of `~` is two nodes, so two entries here, of one twin,
- `env_tokens_memo: AHashMap<SigId, SmallVec<[SigId; 2]>>` (`env_tokens_in`):
  the clock-env tokens of the `Clocked` wrappers a subtree contains, so that a
  subtree no seed reaches is still rebuilt when it carries a token of a block
  whose twin is being built (the twin must not share the original's inputs and
  state). The value is structural: the token set of a subtree does not depend
  on binder depth or on the transform's position, so the node alone is the key,
  and, unlike `cache`, it is kept across recursion bodies. It lives for the
  lowering, without invalidation. Its repeat rate was not measured; it keeps the
  walk linear on shared subgraphs, where an unmemoized walk revisits every
  shared node once per path,
- `zero_folder: DerivativeZeroFolder` (`signals::ad_rules`, a
  `HashMap<SigId, SigId>`): each tangent with its literal zeros folded
  (`0 · x`, `x + 0`, `Clocked(τ, 0)`, `PermVar(0)`, …), so that a zero
  stays a literal through the clock-domain wrappers and the twin does not hold
  it. Key: the node alone, since a fold replaces a node by an equal-valued node
  of the same scope; like `env_tokens_memo` it is kept across recursion bodies
  and lives for the lowering, without invalidation. Each primal is entered as
  a fixed point (`keep`), so a fold walks only the nodes the rule just built
  and never descends a primal chain. It saves no repeated work of its own: it
  keeps the fold linear (each tangent is folded over already-folded operands)
  and bounds its depth. Effect on the faust-coopiano voice with one seed: the
  twin holds 577 tangents instead of 3,097, compile 26.1 s → 15.3 s, compute
  993 → 617 ms (porting/fad-zero-tangent-folding-plan-2026-10-18-en.md).
  Validation: `derivative_zero_folder_*` in `signals`, the two `ondemand_pipeline`
  tests `fad_around_ondemand_folds_the_zero_tangent_of_an_unreached_input` and
  `fad_around_ondemand_constant_tangent_is_held_from_the_first_fire`,
- `seed_sets: Vec<AHashSet<SigId>>`: the seed set lifted `k` times, built on
  demand by `depends_on_seed` for the depths it reaches; derived from
  `original_seeds` alone and never invalidated,
- `integer_contents: AHashMap<SigId, bool>` (`table_holds_integers`): whether a
  table written at run time holds integers, from the type of its initial
  content. That content is a closed term, so the node alone is the key at every
  depth; it lives for the lowering, without invalidation. It spares a
  conversion to symbolic form and a type inference per read of one table, or
  of several with the same content. Repeat rate not measured. Validation:
  `a_table_of_integers_has_no_derivative` in
  `crates/compiler/tests/fad_written_table.rs`.

The lifetime lesson (`93f00111`) — worth reading next to §2.5's:

- the dual cache was keyed by `SigId` alone, and entries were dropped on leaving
  a recursion body but carried **into** it. A de Bruijn term is relative to its
  binders, so one `SigId` means two different things across a binder: the very
  same node is the seed `prev_gain` outside and the back edge of an unrelated
  feedback body inside,
- the result was a wrong gradient, not slow code: an excitation that was itself
  a recursion (a noise generator, a sawtooth) received the seed's tangent, and
  the loss derivative picked up an extra term. It stayed hidden because every
  `optimizers.lib` loop clips its seed, which changes the node,
- the fix keeps, on entering a body, only the entries whose aperture is zero:
  closed terms mean the same thing at every depth, open terms do not and must
  not cross in either direction. The binder is the right boundary because it is
  exactly where the seed spelling changes, so scope and key validity expire
  together,
- a wider scope gives an inner recursion the seed's tangent; a narrower one
  (clearing at each binder) would be correct but lose the sharing.

The binder-frame rescoping (2026-11-08) — the narrower scope above did lose the
sharing, exponentially:

- the 2026-09-05 scope kept closed outer entries on entering a body, but
  dropped everything the body added on leaving it, closed terms and terms that
  only read outer binders included. Two recursions reading the same input `x`
  (each body reads `x` lifted, one node for both) differentiated `x` under each
  of them; when `x` is itself the output of such a stage, the work doubles per
  stage,
- faustlibraries `37ac4eec` (2026-10-05) gave `fi.filterbank` exactly that
  shape, a TPT section and a direct-form section behind every crossover, picked
  by `select2` on a constant that folds only after propagation. `fdn_online` of
  faust-diff-fdn, an `fad` through its band analysis inside the optimiser's
  recursion, went from 3.6 s to beyond the 120 s compilation limit, as did
  `fdn_online_gated`, `_gated_hoist`, `_hoist_learn`, `_p25`, `_p28` and
  `_p40`. A three-line reproducer (`select2(1>0)` over two one-pole
  recursions, cascaded) took 0.2 s at 16 stages and 14.4 s at 22,
- an entry is valid exactly as long as the binders its term reads are those it
  was computed under: the frame of its innermost free reference. Below that
  frame the spelling and the meaning are those of any sibling body at the same
  depth (the seeds are lifted by depth alone), so the entry is shared there;
  popping that binder's frame drops it,
- the value also depends on the clock-domain renames of `augment_block`, which
  are not in the key: a subtree carrying a token of a domain being twinned is
  rebuilt as the twin's (`needs_rebuild`). Keeping entries longer exposed this:
  `fdn_online_hoist_learn` with the September libraries changed its error.
  `invalidate_twinned_entries` now drops the entries `needs_rebuild` selects
  when a rename is added; the old scope had the same latent dependency within
  one body,
- measured: the reproducer at 200 stages in 0.7 s (closed seed) and 0.1 s
  (seed inside a loop); `fdn_online` 1.1 s, `_p40` 3 s (10 s before, with the
  September libraries). Every `.dsp` under `tests/` and `examples/` and in the
  faust-diff-* projects (1,063 programs) compiles to identical C++ or to the
  identical error, except the seven `fdn_online*` programs that timed out
  before; with the September libraries, where the base compiled them, their
  C++ is identical byte for byte.

Validation for the rescoping: `fad_sweep_is_linear_in_a_cascade_of_twin_recursions`
counts `transform_uncached` calls for 10 and 20 stages, with a closed seed and
with the seed of an enclosing loop; the per-body scope (mutation: every entry
in the innermost frame) fails it with 21,484 → 22,020,076 visits.

Validation:

- `outer_seed_does_not_leak_into_an_inner_rec_body` and
  `fad_seed_not_poisoned_by_inner_rec_back_edge` pin the two directions at the
  arena level (since 2026-10-18 they read the folded tangent `1.0`, which a
  leak would turn into a projection of a rebuilt recursion); `recursive_projection_seed_stays_a_leaf_inside_an_unrelated_recursion`
  compares the `fad` gradient with the hand-written one frame by frame and
  failed at frame 0 before the fix,
- `adaca773` is the payoff of `dependency_memo`: a recursion no seed reaches is
  no longer augmented. On the diode-clipper Newton example, 13 391 interpreter
  instructions to 4 643, and single-precision convergence restored, where
  augmenting the whole loop gave `inf * 0`.

### 2.18 `propagate`: stateful-RAD linearity classifier memo

Status: implemented 2026-04-28 (predates this document's first sweep)

Location:

- `crates/propagate/src/stateful_rad.rs`, `LinearityAnalyzer`

Cache:

- `memo: AHashMap<(TreeId, i64), ExprClass>`, the node and the active de Bruijn
  level, giving the triple "depends on the current recursion state", its
  linearity class, and its independent variation.

Purpose and constraint:

- keeps classification linear in the visited DAG for a fixed level,
- the level belongs in the key for the same reason as in §2.17: a node is
  independent in one nested recursion and state-dependent in another, and a
  nested body is classified one level up.

Validation:

- nine unit tests in the file, from `classifier_accepts_constant_coefficient_linear_recursion_as_lti`
  to `classifier_reports_rad_mode_for_de_bruijn_group_and_projection`. No
  published measurement.

### 2.19 `transform`: block-reverse-AD tapes and forward outputs

Status: `grad_cache` predates June; forward-output keys 2026-09-06 (`25a12e99`);
`tape_by_value` 2026-09-10 (`d5da77bd`)

Location:

- `crates/transform/src/signal_fir/module/bra.rs`, `module/build.rs`,
  `module/core_lowering.rs`; all one compiled module long

Caches:

- `grad_cache: HashMap<(SigId, usize), FirId>`: the gradient of one seed of one
  reverse-AD carrier, so a single backward sweep serves every gradient
  projection of the group; the companion `scheduled` set is the re-entry guard
  and this is its value side,
- `forward_output_keys: Option<HashMap<String, usize>>`: the output lane that
  carries a given forward value, built lazily on the first identity miss and
  keyed by the **shared-structure** dump of the signal,
- `tape_by_value: HashMap<FirId, (String, FirType)>`: the tape field already
  allocated for a lowered forward value, checked after lowering, so a second
  signal that lowers to the same value is aliased onto the existing tape instead
  of declaring a second tape array. The older `tape_store_var`, keyed by
  `SigId`, cannot see that: the canonical case is a recursion slot read inside
  its body and outside it, two signal ids for one value.

Why the key function mattered more than the hit rate:

- the forward-output map used to be keyed by the *readable* dump, which prints a
  shared graph as a tree and is therefore exponential in depth. On a six-line
  FDN calibrated against a room impulse response, 40 seeds, one block over the
  whole response, that key cost **5 minutes and 10 GB before a single
  instruction was lowered**; with the structure-preserving dump, 1 second and
  170 MB,
- this is the counter-example to §6's story: what was wrong was neither the
  presence of a cache nor its scope, but the cost of computing its key.

Measurements for `tape_by_value`, jointly with the trivially-evaluable rule
added in the same commit: one biquad section 21 tapes to 5; a 279-parameter FDN
4449 to 1391 tapes and 3.2 s to 1.0 s per 65 536-frame epoch.

Validation:

- `crates/compiler/tests/bra_tapes.rs`, which counts tapes —
  `a_value_read_inside_and_outside_its_recursion_gets_one_tape` is the
  `tape_by_value` regression — plus `bra_tape_size.rs` for the sizing and
  `rad_runtime.rs` for gradients against finite differences.

### 2.20 `transform`: clock-environment inference sweep

Status: implemented 2026-07-07 (`309ba3d7`)

Location:

- `crates/transform/src/clk_env/mod.rs`, `Inference`

Memoized state:

- `cache: AHashMap<SigId, ClkEnv>`, the domain in which a signal is computed.

Lifetime, which is the point:

- one sweep, not one compilation: the fixpoint builds a fresh `Inference` for
  every group in every Kleene round, seeded from the *previous* hypothesis, so
  the iteration is order-independent and deterministic. The final sweep's table
  is then published whole as the annotation map,
- a value is only valid relative to the group hypothesis held in that same
  sweep, which is exactly why it cannot cross rounds: between rounds the
  hypothesis changes and every entry with it.

Note:

- like §2.11, memoized analysis state rather than a lookup cache: two entries
  are written by the pass itself, the hypothesis seed for a recursion group so
  back edges resolve, and the inner domain for a wrapper's clock child.

Validation:

- twelve tests in `clk_env/tests.rs`, one per inference rule;
  `r_proj_fixpoint_pulls_group_into_clocked_domain` and
  `fixpoint_least_solution_keeps_untouched_group_at_audio_rate` are the two that
  a cache surviving across rounds would break, by returning a solution that is
  not the least one.

Shared by the groups of a round (updated 2026-10-16):

- a sweep now serves every group of a round, not one group: all of them are
  inferred against the same previous hypothesis, and the env a sweep gives a
  node depends on the node and that hypothesis only (the graph is acyclic,
  references read the hypothesis, the group seed written for a `SYMREC` is
  overwritten by its result and cannot be reached from its own body). The
  key is still the node, and the lifetime is still the hypothesis it was
  computed under (rule 6); a round is that lifetime. A node memoised for an
  earlier group was inferred without error, so the first error met in group
  order is unchanged,
- C++ `findFixpoint` starts a fresh memo per group, and inferring a group's
  definitions walks the bodies of the groups nested in them: a round cost
  the number of groups times the subgraph they reach. On faust-coopiano's
  voice and body compiled as one program (`voice_out_drawn(…) : body`),
  `fir-clock-analysis` took 70.5 s of 84 s; it takes 1.24 s, total 14.9 s,
  generated C++ identical,
- validation: `a_memo_shared_by_the_groups_of_a_round_gives_the_per_group_fixpoint`
  (400 random forests over a domain tree, against the C++ per-group
  iteration kept test-only as `find_fixpoint_per_group`: same hypotheses
  and same errors), `a_round_infers_each_node_once_whatever_the_groups_reaching_it`,
  and `a_nested_group_reading_its_outer_variable_follows_it_into_the_domain`,
  which, with the property test, rejects a memo carried across rounds;
  every annotation of the corpus compared with the per-group iteration,
  recorded in `porting/journal/2026-10-16.md`.

### 2.21 `transform`: `Special` scheduling sequence summaries

Status: implemented 2026-07-12 (`14376ddd`), finalized 2026-07-14 (`e7edbf08`)

Location:

- `crates/transform/src/schedule/special.rs`

Cache:

- `memo: AHashMap<D::Node, SequenceSummary<D::Node>>`, one per `compact(...)`
  call; the payload is `{ len, last }`, the logical length of the sequence a
  node would produce and the last position of every node in it.

Purpose:

- C++ `spschedule` materializes a duplicate list whose length follows the DAG's
  *path count*, then keeps each node's last occurrence. Memoizing the summary
  computes the same positions without ever building the sequence, so the result
  is the identical order at a cost linear in the shared DAG.

Why it is a change of complexity class, not a constant factor:

- for a two-wide ladder the logical sequence is `2^(layers + 1) - 2`: 20 nodes
  give 2046 entries, 40 nodes about two million, 60 nodes about two billion,
- the guardrail test schedules a 160-node ladder, whose logical sequence has
  about `2^81` entries, in under a second.

Constraints:

- positions are `u128`; if even the logical sequence would overflow that, the
  scheduler falls back to deterministic depth-first rather than wrapping,
- the literal C++ algorithm is kept under `cfg(test)` as an executable oracle,
  and equality with it is checked for one to ten layers.

Validation:

- `crates/transform/src/schedule/tests/growth.rs`, three tests.

### 2.22 `propagate`: the result memo key restricted to a box's free slots

Status: implemented 2026-09-21

Location:

- `crates/propagate/src/flat.rs` (`free_slots`),
  `crates/propagate/src/context_id.rs` (`SlotEnv::restricted_id`),
  `crates/propagate/src/engine.rs` (`propagate`, the key)

Cache:

- `PropagateMemo::free_slots: AHashMap<FlatBoxId, Arc<[TreeId]>>`, the sorted
  free slots of every flat box met, one walk per shared subtree.

What changed in the key of §2 (the exact C++ tuple):

- the slot environment component is the environment *restricted to the box's
  free slots*, interned from the empty environment in slot order; the empty
  id for a closed box. A box reads the environment through its free slots
  alone, so this names everything its outputs depend on (rule 6) and nothing
  more,
- `suppress_fad` is part of the mode only for a box that contains a
  `ForwardAD` node; the flag changes nothing else,
- a `Rec` that contains a `fad` is memoised from the first call, with the
  identity-allocating nodes: its expansion after the group allocates twin
  domains outside the blocks' entries.

Why the full environment was wrong, not merely coarse: for a plain signal a
second propagation rebuilds the same hash-consed tree, so the coarse key cost
time; for a clocked wrapper every miss allocates a domain (`make_clock_env`),
so it cost a *block*. A closed definition read outside and inside any `f ~ g`
with `f` unapplied (a `boxSymbolic` body), the shape of every `optimizers.lib`
descent, was two blocks; the twin a `fad` makes of each, two more. The X-ray
learner of faust-diff-demo went from 8 clocked blocks to 5 and from 55 to 32
ms per second of audio, its leader-and-scout pair from 28 blocks to 15 and
from 207 to 93 (`porting/journal/2026-09-21.md`).

Cost of the key (rule 7): one memoised walk of the flat box DAG for the free
slots, then per call a lookup and an interning per free slot, usually zero to
two.

Left open then, closed 2026-12-30: a box that depends on an enclosing
recursion's variable and is read at two binder depths was still propagated
twice, since the variable is lifted under the inner binder and the restricted
key differed. The key now names the recursion the variable belongs to (§2.15,
"Why the spelling of the inputs was wrong").

Validation:

- `closed_clocked_box_is_one_block_across_slot_environments`,
  `free_slots_stop_at_the_binder` (`propagate/tests.rs`),
  `restricted_id_names_only_the_slots_asked` (`context_id.rs`),
  `crates/compiler/tests/closed_box_memo.rs` (three tests, a four-line
  witness with its reference frames and the X-ray's shape).

### 2.23 `transform`: reverse-time output classifier memo

Status: implemented 2026-10-10 (`f84c6808`)

Location:

- `crates/transform/src/signal_fir/module/mod.rs`,
  `classify_reverse_time_outputs`

Cache:

- `memo: HashMap<SigId, bool>`, one per call, shared by every output:
  whether a reverse-time gradient projection is below the node (stopping at
  `SYMREC` boundaries).

Why: the search started from an empty visited set for each output, and the
outputs of one `ondemand` block share its clocked group, which holds all its
inputs, so `ondemand(par(i, N, _))` walked the block N times: `fir-lowering`
3.47 s at N = 4096, 14 s at 8192. The verdict is a function of the node alone
(rule 6), and hash-consed trees cannot contain themselves, so the
provisional `false` written before the recursion only guards that: 0.035 s
at 4096.

Validation: `outputs_sharing_a_wide_group_classify_each_node_once` counts the
nodes classified, 3N + 1 against 8 004 000 for N = 2 000 with a search per
output.

### 2.24 `normalize`: free recursion variables for isomorphic-group merging

Status: implemented 2026-10-16

Location:

- `crates/normalize/src/rec_merge.rs`, `FreeVars`, used by `open_symrec`
  through `open_signatures`

Cache:

- `sets: HashMap<SigId, Rc<[SigId]>>`: for every node reachable from the
  outputs, the sorted set of recursion variables free in it (`{v}` for
  `SYMREF(v)`, minus `v` at `SYMREC(v, _)`, the union of the children
  otherwise), a set shared with a child holding the same one;
- `binders: HashMap<SigId, usize>`: how many distinct `SYMREC` nodes bind each
  variable.

Lifetime: one per round of `merge_isomorphic_symrec_groups` (rebuilt after a
round that merged, since the reachable forest changed), dropped with it. The
value is a pure function of the node (rule 6), so a longer scope would be
valid; a round is where every query comes from, and the table is not kept for
the rest of the compilation.

Why: to compute the signature of a group, `open_symrec` rebuilds its body with
its own references replaced by a hole, from an empty cache per group, so it
re-interned the whole subgraph below each body, other groups, tables and
controls included. On the faust-coopiano soundboard that was 169 882 421 node
visits for 2 574 groups, 20 to 27 s of a 34 to 39 s `fir-prepare-normalize`,
for a pass that merges nothing there. A subtree in which the group's variable
is not free opens to itself without creating a node, so the walk stops there;
that is exact when one `SYMREC` alone binds the variable (it cannot be reached
from its own body), and a variable bound twice keeps the full walk.

Measured on the soundboard (rules 5 and 7): 221 791 nodes in the table,
52 867 set entries in all, no set larger than 2, 5 157 distinct allocations;
134 375 lookups and 60 335 visits instead of 169 882 421; the pass takes
0.056 s instead of 20 to 27 s. The key is one walk of the forest, the same
size as `collect_symrec_nodes`.

Validation: `pruned_opening_matches_the_full_walk` (300 random forests with
nested, shared, isomorphic and rebound groups, built twice: same signatures,
same merge, same arena length as the full walk);
`opening_cost_is_linear_in_nested_and_sibling_groups` (at most 8 visits per
group against N·M for the full walk); generated C++ byte-identical over the
corpus differential recorded in `porting/journal/2026-10-16.md`.

### 2.25 `tlib`: the contains-recursion bit of every node

Status: implemented 2026-10-16

Location:

- `crates/tlib/src/arena.rs`, `TreeArena::contains_recursion`, read by
  `normalize::mterm::state_order` (`Aterm::normalized_tree`,
  `Mterm::complexity`)

Cache:

- `contains_rec: Vec<bool>`, parallel to the nodes: a `SYMREC`, `SYMREF`,
  `DEBRUIJNREC` or `DEBRUIJNREF` node occurs in the tree. It is computed
  once, when the node is interned, from its tag and its children's bits. Its
  key is the node itself, and the value depends on nothing else.

Lifetime: the arena's. Nodes are hash-consed and never rewritten, so an entry
never goes stale (rule 6), and no invalidation exists.

Why: the late state join of the normalized sums (DIFF-BEH-023, upstream
`d4d51e5ed`) needs "does some state reach this term" for every term of every
sum, and for every factor that `Mterm::complexity` weighs. `greatest_divisor`
calls `complexity` from its pair scan. C++ reads it in O(1) off tlib's
`kContainsRec` bit, synthesized at node creation; a walk per query would be
O(subtree) inside that scan. A walk memoized in a property table would need
`&mut TreeArena` in `complexity`, which takes `&TreeArena`.

Cost: one byte per node, plus an OR over the children of each new node at
intern time; hash-cons hits pay nothing. The cost was measured with a manual
A/B of the compilation baskets; the figures are in the
[journal entry](journal/2026-10-16.md).

Validation: `contains_recursion_marks_recursion_nodes_and_everything_above_them`
(each recursion tag, De Bruijn and symbolic forms, arities 1, 2 and 3 or more,
hash-cons hits), and the normalize tests of DIFF-BEH-023.

### 2.26 `draw`: box complexity, sharing and scheduled schemas of one drawing

Status: implemented 2026-10-22

Location:

- `crates/boxes/src/complexity.rs`, `BoxComplexity` (`box_complexity` opens a
  call-local one);
- `crates/draw/src/translate.rs`, `DrawMemo` (`complexity`, `parents`,
  `synthesized`, `prepared`, `arity`), owned by `draw::draw_diagrams`.

Cache:

- `BoxComplexity`: `HashMap<BoxId, usize>`, the complexity of every box asked
  about, saturating at `MAX_BOX_COMPLEXITY` (10^9, as C++);
- `parents`: per node, the edges from its distinct parents, counted once at
  the start of the drawing (C++ `Occur`, #1290);
- `synthesized`: the label of each folded unnamed shared node;
- `prepared` / `arity`: the folded inside schema of each scheduled diagram,
  built when it is scheduled to read its inputs and outputs, then drawn as its
  file, and its `(inputs, outputs)`.

Key and lifetime: the `BoxId`, for one drawing. A box's complexity, parents,
expression and inside schema are functions of the node, of the root (parents)
and of the `DrawConfig` (the schema), all fixed for the drawing (rule 6). The
complexity is a pure function of the node, so the arena would be its natural
owner (§1); the drawing holds `&TreeArena`, as `contains_recursion` (§2.25)
explains for `normalize`, so the memo is the drawing's.

Why: `box_complexity` recursed over the *expanded* tree at every call, and the
drawing calls it for every sub-diagram; C++ keeps it as a tree property. A
folded diagram's link needed its arity, which Rust read from the *unfolded*
inside schema of the diagram (C++ calls `getBoxType`): both exponential on a
shared DAG. Measured (temporary counter, reverted): 654 distinct boxes and
1 299 repeats on `faust_composition/examples/fdn.dsp`, 9 764 and 19 070 on
`phaser_flanger.dsp`, 96 and 198 on `cheb(23)`, each repeat formerly a walk of
the expanded subtree. `phaser_flanger -svg`: 1.81 s, 595 MB resident, 368 MB
written before; 0.57 s, 91 MB, 19 MB after (with the folding of shared nodes,
DIFF-BEH-025).

Validation: `crates/boxes/tests/shared_dags.rs` (the memo scores as an
unmemoized walk, saturation on a 90-level Fibonacci DAG, the bounded printer),
the `draw` tests of DIFF-BEH-025, `svg_probe.rs`
(`a_recursion_with_shared_subproblems_draws_in_linear_size`), and two
`faustprobe --svg` runs byte-identical on `fdn.dsp` and `texture.dsp`.

### 2.27 `eval`: modulation implanters, per box and group context

Status: implemented 2026-10-24 (label targets); the wildcard memo dates from
the wildcard target and is recorded here with it.

Location: `crates/eval/src/modulation.rs`, `ModulationWalk` (label targets,
`implant_modulation`) and `WildcardWalk` (`"*"` / `"group/*"`,
`implant_wildcard`), each opened by one evaluated modulation and dropped
with it.

Cache: `HashMap<(TreeId, u32), TreeId>`, the rewritten box per box and group
context. For a label target the context is the stack of group labels entered,
outermost first, interned in `ModulationWalk::contexts` (0 is the root); for a
wildcard it is `propagate::UiGroupContext::key()`.

Key and lifetime: the rewrite of a box is a function of the box, of the
modulation (target, circuit, slot: fixed for the walk) and of the groups
entered, which decide whether a widget's path matches (rule 6). Two widgets
of one slider box under two groups are two controls: the context is part of
the key, and `a_box_shared_by_two_groups_is_modulated_in_the_named_group_only`
fails (`[]` instead of `["/b/g"]`) when it is dropped. One walk only: another
modulation has another target.

Why: the C++ implanter (`BoxModulationImplanter`) is a `BoxIdentity`, memoized
per instance, one instance per residual target path. The label walk had no
memo and visited the evaluated DAG as a tree: `f(n) = sin(f(n-1)) +
cos(f(n-1))` under `["g": *(0.5) -> f(n)]` took 0.10 s at n = 18, 1.49 s at
22, 6.05 s at 24 (the unmodulated program 0.00 s), and the faust-elements
voice under `["geometry": (!, _) -> voice]` had not finished after 10 minutes
(module and body: 20 minutes). With the memo: 2.6 s for the voice to C++, of
which the modulation is negligible; 226 191 entries and 161 331 hits on it
(temporary counter, reverted), each hit a subtree walk saved; f(40) at 0.00 s.
C++ output byte-identical at f(18).

Validation: `crates/compiler/tests/modulation_corpus.rs` (the 42 fixtures
against the frozen and the live reference,
`a_widget_shared_by_nested_definitions_is_modulated_in_linear_time` at f(40),
the two-group test above).

### 2.28 `propagate`: one de Bruijn check memo per AD output list

Status: implemented 2026-10-25
(`porting/long-fir-iir-compile-cost-plan-2026-10-25-en.md`, Phase 1).

Location: `crates/propagate/src/forward_ad.rs`, `check_ad_outputs_coherent`,
called at the end of `generate_fad_signals_multi` and of `generate_rad_signals`;
`tlib::check_de_bruijn_coherence_with_memo`.

Cache: an aperture memo `AHashMap<TreeId, i64>` and a coherence memo
`AHashSet<(TreeId, i64)>`, both opened for one output list and dropped with
it.

Key and lifetime: an aperture is a function of the node alone. Coherence is a
function of the node and of the number of binders above it, which is the
memo's second key component (rule 6). The coherence memo records successes
only, so a node that fails is walked again from every root that reaches it,
and the first error and the output it is reported for are those of a fresh
memo per output. One output list only: the next AD call builds other nodes.

Why: the outputs of `fad` and `rad` share most of their DAG, and each was
checked with fresh memos, so the shared part was walked once per output.
Coherence entries visited (temporary counter, reverted), per output against
shared:

| program | per output | shared |
|---|---|---|
| `fi.iir` order 64 under `fad` (130 outputs) | 3,372,005 | 51,094 |
| order 128 (258 outputs) | 26,060,709 | 200,470 |
| `fi.fir` 1024 taps under `rad` | 6,302,726 | 7,174 |
| `fi.iir` order 256 under `rad` | 1,850,915 | 4,115 |

The propagation of the order-128 `fad` went from 1.59 s to 0.072 s; it was
cubic in the order. No arena node is created by either check, so the output
cannot change.

Validation: `coherence_with_a_shared_memo_matches_fresh_memos_root_by_root` in
`crates/tlib/tests/recursive_trees.rs` (the same result and first error, root
by root, including a node coherent under a binder and reached again outside
it); the AD suites (`fad_recursive_runtime.rs`, `rad_runtime.rs`,
`ondemand_pipeline.rs`).

### 2.29 `normalize`: the state of each normalized sum, extended by its parent

Status: implemented 2026-10-25
(`porting/long-fir-iir-compile-cost-plan-2026-10-25-en.md`, Phase 2).

Location: `crates/normalize/src/sum_chain.rs`, `SumMemo`, owned by
`simplify::SimplifyCache` and used by the default `BinOp` path of
`match_simplification`.

Cache: `HashMap<SigId, SumState>`, keyed by a sum `T` that
`normalize_add_term` returned. A state holds:
- the terms of `T` (an `Aterm`);
- the signatures of the terms appended last (pending);
- the folds before and after those were appended;
- the divisor candidate index;
- the greatest signature.

Key and lifetime: the state of `T` depends on `T` and on the type map
(`state_order`, `sig_order`), which is fixed for the `SimplifyCache` that owns
the memo (rule 6). The state is removed when a parent consumes it. A second
parent of the same sum, and a sum of fewer than eight terms, take the full
path. The memo is cleared with the cache.

Why: a `:>` sum is a left chain, and every partial sum was decomposed,
searched for a divisor and folded back in full. That is O(k) per prefix and
O(N²) per sum, and the C++ reference does the same. The parent `T ± y` now
extends the state of `T`, under checks that make it create the full path's
nodes in the full path's order, with a fallback to the full path from scratch
otherwise (module documentation of `sum_chain`).

Measured on `fi.fir` of 4096 taps, plain: `fir-prepare-normalize` went from
5.51 s to 0.049 s, and the compile from 6.35 s to 0.92 s. On `fi.iir` of order
128 under `fad`, it went from 3.53 s to 1.19 s, the rest being linear passes
over an O(N²) graph.

Hit rate (temporary counters, reverted), per simplify pass:
- order-64 IIR under `fad`: 14,591 sums extended, 113 refused because a new
  signature came before the last one, 374 states stored by the full path;
- 2048-tap FIR under `rad`: 2,040 extended.

Limit: only an appended term is extended. A term whose signature comes before
the last one would change every fold after it, and the full path builds those
nodes, so the fast path steps aside there.

Validation:
- in debug builds every fast-path result is recomputed by the full path on
  the same arena, which must return the same node and create no node, so the
  whole debug test suite runs the checker;
- `sum_chain` unit tests: chains joined left, right and with alternating
  signs, a shared factor, an insertion before the end, a sum used twice;
- two mutations the checker rejects: a dropped term, and an ignored common
  factor;
- the base-vs-new codegen differential over `tests/` and `examples/`.

### 2.30 `transform`: read-only table declarations keyed by content modulo clock annotations and bound recursion variables

Status: implemented 2026-11-09 (`DIFF-BEH-029`); re-keyed 2026-11-10, when the
key also forgot the names of the recursion variables a generator binds (below).

Location: `crates/transform/src/signal_fir/table_content.rs`,
`TableContentKeys`, held by the scalar lowerer
(`UiLoweringState::table_contents`, consulted by `ensure_readonly_table` in
`module/tables.rs`) and by the checked vector lowerer (`table_contents` in
`vector/lower/signal.rs`, consulted by its `ensure_readonly_table`).

Cache:
- `owners: HashMap<(size, element kind, canonical generator), SigId>`: the
  first read-only table node declared with that content; the lowerers already
  memoize declarations per table node (`ui.waveform_tables`,
  `readonly_tables`), and a later node of the same content is registered under
  the owner's declaration;
- `copies: HashMap<SigId, SigId>` with a private `TreeArena`: each generator
  node copied once, without its `Clocked(env, x)` wrappers. The private arena's
  hash-consing decides equality exactly, with no fingerprint and no collision;
- `binders: HashMap<SigId, bool>` (2026-11-10): whether a recursion binder
  `SYMREC(var, body)` lies under a node of the private arena. A copy without
  one is its own canonical form; one with binders is rebuilt with the
  variables it binds renamed `rec#0`, `rec#1`, ... in order of first visit
  (`canonical_recursions`, one memoized walk per generator).

Key (rule 6): a table's content depends on its size, its element type and its
generator without the clock annotations, which both fill paths drop before
computing it (the sub-module is prepared with `drop_clock_annotations`, the
`const` interpreter likewise). The table node itself also names the domains
of those annotations, which the content does not depend on: that key was
finer than its value and duplicated the table once per domain. Writable tables
are not keyed: their write port is per-instance state.

The key of 2026-11-09 was still finer than its value for a generator with
state. The prepared forest is in symbolic form, where each recursion group has
a variable of its own, and the domain copies of one generator are as many
groups: `ba.time` in the table of `os.osc` is `SYMREC(W1, …)` in one `ondemand`
body and `SYMREC(W2, …)` in the next, so the declocked copies differed by that
name and the table of the most common generator was never shared (found on
2026-11-10 by checking the commit against `os.osc` in two bodies: three
`mydspSIG` classes). A generator is compiled from a clone of its payload alone,
so the name of a variable bound inside it names nothing the content depends
on, and the key now renames those variables. The renaming is injective and
leaves alone a reference to a group bound outside the generator, whose name is
the only thing that tells it from a reference to another group: two generators
with one canonical form differ by the names of their own groups only.

Lifetime: one compiled module (one lowerer); a nested generator sub-module has
its own. Nothing to invalidate: the prepared arena is immutable during
lowering.

Cost of the key (rule 7): one copy of each read-only generator, shared nodes
copied once across tables. The domain copies of a waveform share every element
but the annotated first one, so the coopiano voice copies the elements of its
admittance tables once and re-interns one 12001-child node per domain (one
hash of its child list, against one compiled sub-module before); programs
without tables pay nothing. The binder test is memoized across tables the same
way (one lookup per child of that node); a generator with a recursion is
walked twice more, once for its bound variables and once to rename them.

Measured (rule 5): the faust-coopiano voice, `cp.voice(60, v, gate)`, has 4
distinct tables behind 73 read-only table nodes (two 12001-point admittance
tables from 24 domains each, a 264-point table from 24 domains, a 2200-point
table once): 73 sub-modules became 4, the C++ 18.5 MB → 4.35 MB, the Mojo
batch output 16.9 MB → 6.06 MB, compiler peak memory 2.8 GB → 2.0 GB,
compile time 9.9 s → 7.9 s. The compile-budget baskets are unchanged within
noise (±5 %, hand-timed: the gate cannot run on the development Mac).

Measured for the re-keying of 2026-11-10: `os.osc` read in two `ondemand`
bodies and at the top level went from 3 sub-modules and tables to 1. Eight
programs of `tests/impulse-tests/dsp` read one oscillator table from several
domains (`ondemand_05`, `07`, `08`, `10`, `15`, `16`, `17`, `18`): 2 or 3
sub-modules each became 1, their C++ 4 to 18 % smaller. The ten compile-budget
programs, scalar and `-vec`, best of nine against the build before: ratios
0.98 to 1.04 (hand-timed, as above).

Rejected first: dropping the annotations inside the generator payloads in
`signal_prepare` (a step 2.1c), so hash-consing would merge the table nodes.
It merged them, but it also detached each generator from the stateful nodes it
shared with the body it is written in: `os.osc` in one `ondemand`
(`ondemand_01_basic`, a single table) gained a dead delay line `iVec11_d0` in
the domain and renamed its state. Keying the declaration leaves the forest, and
every program without a duplicated table, unchanged.

Validation:
- `crates/compiler/tests/ondemand_table_sharing.rs`: one sub-module on six text
  backends and one wasm data segment, `-vec` and const modes, two contents and
  two writable tables kept apart, and the per-domain reads checked sample by
  sample (interp, scalar and `-vec`, `opt_level` 0 and max), which passes with
  and without the keying;
- the unit tests of `table_content.rs` (domain-only differences share an
  owner; content, size and element type keep tables apart);
- the base-vs-new codegen differential over `tests/` and `examples/`
  (scalar, `-vec`, `-double`).
- Re-keying of 2026-11-10: unit tests of `table_content.rs` (groups differing
  by their variable and domain share an owner; different contents, two groups
  in another order and references to two outer groups stay apart; a group
  inside a group; a generator without recursion untouched), four of which fail
  with the renaming off; in `ondemand_table_sharing.rs`, a stateful generator
  read from three domains is one sub-module on six text backends and one table
  under `--table-init const`, two stateful generators of different content stay
  two, and the three domains' reads are checked sample by sample in the
  interpreter; base-vs-new differential over the 646 `.dsp` (C++ scalar,
  `-double`, `-vec`): the eight programs above differ, every other output is
  identical; those eight against the C++ reference on the `interp`,
  `interp-vec0`, `cpp`, `cpp-vec0`, `c`, `cranelift`, `rust` and `wasm` impulse
  lanes: 8/8 on each.

### 2.31 `fir`: candidate block contents of the outlining pass, and its rewrite tables

Status: implemented 2026-11-09 (plan
`porting/mojo-large-program-outlining-plan-2026-11-09-en.md`).

Location: `crates/fir/src/outline/mod.rs`, `Pass::contents` (filled by
`Pass::content_of`); the rewrite tables `Rewriter::memo` (same file) and, in
the checker `crates/fir/src/outline/check.rs`, `Checker::inlined` and
`Substitute::memo`.

Cache:
- `contents: HashMap<FirId, Content>`: for a candidate `then`/`else` block,
  its free local variables with the kinds of access the block makes to each
  (load, store, index-0 table access, anything else), or the reason it can
  never be outlined (a `Return`, a declaration shadowing a free name, a call
  to an outlined function, ...). What depends on the position — the types and
  kinds of the visible variables — is resolved against the scope at each use
  (`resolve`), outside the memo;
- `Rewriter::memo`: one block's rewrite into its function's body (free
  variables turned into parameter accesses), per block;
- `Checker::inlined`: every node of the output with the calls to outlined
  functions inlined back, for the whole check; `Substitute::memo`: one
  inlined body with its parameters turned back into the caller's variables,
  per call;
- phase 2 (added the same day, plan §3.4): `SlotRewriter::memo`
  (`crates/fir/src/outline/split.rs`), one run's or caller statement's
  reads of escaped locals turned into spill-slot reads, per rewrite; and in
  the checker `SlotsBack::memo`, the slot reads of one block turned back into
  the locals, per block. The items of a block being split are scanned once
  per split, without a memo (their sizes, uses and barriers).

Key (rule 6): a block's content depends on its subtree only, which its
hash-consed id names, and on the names of the outlined functions. A name is
fresh when created (never declared in the module), so a call to it exists only
in blocks built after it, whose ids are new: an id cached earlier cannot hold
one. The rewrite tables are keyed by the node being rewritten, under a fixed
substitution for their lifetime.

Lifetime: one pass invocation (`contents`), one block (`Rewriter::memo`), one
check (`inlined`), one call (`Substitute::memo`). Nothing to invalidate.

Cost of the key (rule 7): an id, and the clone of a small map at each hit
(the free variables of a block: 15 to 110 on the coopiano voice).

Measured (rule 5): on the coopiano voice (`fit/voice.dsp`, 51 blocks outlined
from `compute`), 2,475 hits for 99 misses (96 %); the 99 misses cost 0.09 s
together, so the walks the memo avoids would cost about 2.2 s, against a
10 s compilation. The rewrite tables follow the rule of every FIR rewrite of
the workspace (`promote_state`, `layout_voices`): a hash-consed DAG rewritten
without them is walked as a tree.

Rejected first: re-walking the method after each outlining (the pass as first
written, largest candidate first, one at a time) cost 1 s on the voice; the
candidates are now collected once per method with their sizes and selected in
one pass, with the same selection (output identical on both coopiano voices).

Validation:
- `crates/fir/src/outline/tests.rs` (the pass, its refusals, its checker and
  the seven rejecting mutations);
- `crates/compiler/tests/fir_outline_corpus.rs` (every hermetic program of
  `tests/corpus` and `tests/impulse-tests/dsp`, and inline `ondemand`
  programs, with every block outlined; checker and FIR verifier);
- the base-vs-new codegen differential over `tests/` and `examples/`.

### 2.32 `fir`: the reference promotion after outlining — rewrite tables and declaration counts

Status: implemented 2026-11-10 (plan
`porting/fir-outline-reference-promotion-plan-2026-11-10-en.md`).

Location: `crates/fir/src/outline/promote.rs`, `Rewrite::memo`, the
`has_declaration` memo of `declaration_counts`; in the checker
`crates/fir/src/outline/promote_check.rs`, `Demote::memo`.

Cache:
- `Rewrite::memo`: one function body's rewrite (promoted references turned
  into field accesses, their address arguments dropped), per function;
- `has_declaration`: whether a subtree declares anything, per node, for one
  count of the module's declarations: a subtree reached a second time (shared
  by hash-consing) is counted again only when it declares something;
- `Demote::memo`: one output body turned back into its source (fields into
  locals or reference parameters), per function, cleared each time a field
  becomes a local of the body being demoted (the same node then demotes
  differently).

Key (rule 6): the node, under a substitution fixed for the table's lifetime
(the promoted set and the function's removed references); `has_declaration`
depends on the subtree only.

Lifetime: one function (`Rewrite::memo`, `Demote::memo`), one count
(`has_declaration`). Nothing to invalidate.

Cost of the key (rule 7): an id.

Measured (rule 5): the rewrite tables follow the rule of every FIR rewrite of
the workspace (2.31). Rejected first, measured on the 36 × 36 gated-delay
program (1,296 outlined `ondemand` blocks, 23,328 promoted locals): counting
declarations with a map of names per node, memoized, took most of a
120 s timeout — a FIR block is a list, so every cell held the declarations
of the rest of `compute` (quadratic); and filtering the candidates with one
walk of the method each was quadratic too. With one walk of the module for the
counts and one walk of each method for the uses, the promotion and its check
take 1.2 s on that program (0.27 s at 18 × 18, linear).

Validation:
- `crates/fir/src/outline/tests.rs` (promotion, refusal, the three rejecting
  mutations);
- `crates/compiler/tests/cpp_outline.rs` (C++ corpus with promotion on, the
  48 changed impulse programs bit-identical to their plain build).

### 2.33 `normalize` / `codegen`: the `-ftz` rewrite memo and the bitcast scan

Status: implemented 2026-11-21 (`-ftz` port, DIFF-BEH-031).

Location: `crates/normalize/src/ftz_promote.rs`, `FtzPromoter.memo`;
`crates/codegen/src/backends/c_family.rs`, the `seen` set of
`module_uses_bitcast`.

Cache:
- `FtzPromoter.memo: HashMap<SigId, SigId>`: the rebuilt node, per node of the
  forest, as §2.9b: it keeps the rewrite linear and keeps sharing (a
  definition reached twice is wrapped once, both parents point at one node);
- `seen: HashSet<FirId>`: the FIR nodes already scanned for a `Bitcast`, so a
  node shared by hash-consing is scanned once.

Key (rule 6): the node; the mode, the precision and the type map are fixed for
the run. The symbolic form has no cycle, so no sentinel.

Lifetime: one call each — one `promote_ftz_signals` run (only under `-ftz 1|2`),
one C or C++ emission. Nothing to invalidate.

Cost of the key (rule 7): an id.

Measured (rule 5): not measured as caches; both follow the rule of every DAG
walk of the workspace (a walk without them is exponential where the graph is
shared). The scan runs on every C/C++ emission, `-ftz` or not: see the journal
of 2026-11-21 for its cost on the compile-budget basket.

Validation: `crates/normalize/src/ftz_promote.rs` tests, and
`crates/compiler/tests/flush_to_zero.rs` (helpers declared exactly once, and
only under `-ftz 2`).

## 3. Planned Additions

The items below are ordered by expected leverage and safety.

### 3.1 `propagate`: result-memo eligibility expansion

Status: deferred; the original result memo is implemented in §2.15.

The 2026-08-06 experiment used an expensive mutable-environment and owned-bus
key. It was slower on `virtualAnalogForBrowser.dsp` (10.6 s to 13.9 s, 12% hit
rate) despite byte-identical output. That finding rejected the representation,
not exact result replay. Canonical slot/UI identities and compact buses enabled
the current implementation.

AD seed accumulation has its replay protocol since 2026-09-16 (§2.15): the
entry records the seeds a call appended and a hit replays them, and AD roots
are eligible. The remaining work is to replace the conservative whole-root
exclusion of clocked wrappers with a per-subtree eligibility fact, but only
after clock-domain state deltas have an explicit replay protocol of the same
kind. Until then, do not widen §2.15's gate further.

### 3.2 `normalize`: broader normal-form stage caching beyond local simplify/promote passes

Status: planned

Target:

- `crates/normalize`
- possibly helper caches in `crates/signals`

Likely cache shape:

- `AHashMap<SigId, SigId>` or a small staged cache bundle owned by the
  normal-form coordinator

Why:

- the local simplify and promotion passes are already memoized,
- `simplify_signals_fastlane(...)` now shares its local simplify cache across
  one prepared output forest,
- but the overall normal-form pipeline still has room for a more explicit
  staged cache strategy when multiple normalization sub-passes are chained.

Constraint:

- cache keys must reflect the exact sub-pass and typing mode,
- avoid mixing typed and untyped normalization results in one cache.

Validation:

- differential tests against C++ simplification-sensitive corpus cases,
- idempotence tests: `normalize(normalize(x)) == normalize(x)`.

### 3.3 `transform`: recursion / cycle marking cache

Status: planned

Target:

- `crates/transform`

Likely cache shape:

- `AHashMap<SigId, bool>`
- or `HashSet<SigId>` plus an in-progress mark set

Why:

- recursive analyses in scheduling/FIR lowering should not rediscover the same
  cycle structure repeatedly.

Constraint:

- distinguish memoized final state from temporary DFS visitation state,
- document precisely whether the cache means “is recursive”, “can reach
  recursion”, or “already fully explored”.

Validation:

- recursion-heavy FIR structural tests,
- no false positives on acyclic shared graphs.

### 3.4 `codegen`: signal occurrence counting cache

Status: planned in `codegen`; already implemented one layer earlier, in the FIR
common-subexpression pass (§2.12b), where counts are recomputed **per execution
scope** on purpose. Any codegen-side table has to respect that boundary, so what
remains planned is narrower than this entry was written for.

Target:

- `crates/codegen`

Likely cache shape:

- `AHashMap<SigId, usize>`

Why:

- variable scheduling and temporary materialization depend on how many times a
  node is consumed,
- repeated recounting over shared DAGs is wasteful.

Constraint:

- counts must be defined for the exact scheduling scope,
- do not reuse counts across different backend-specific traversal policies.

Validation:

- structural backend tests for temporary emission,
- parity checks on representative shared-expression corpus cases.

### 3.5 `codegen` / runtime lowering: computed delay cache

Status: planned in `codegen`; the accumulated-delay side already exists in
`transform` (§2.12e), as a dominance memo keyed by signal occurrence rather than
a plain `SigId → usize`, which is a warning for this entry: the "precise delay
notion" the constraint below asks for turned out to include the clock
occurrence.

Target:

- `crates/codegen`
- possibly `crates/transform` depending on ownership of delay analysis

Likely cache shape:

- `AHashMap<SigId, usize>`

Why:

- recursive delay computation is reused by memory layout and runtime lowering.

Constraint:

- cache semantics must be tied to one precise delay notion,
- do not mix “minimum delay”, “maximum delay”, and “buffer size” in the same
  cache.

Validation:

- delay-line allocation tests,
- differential runtime checks on delay-heavy corpus cases.

### 3.6 `propagate`: route flattening cache

Status: opportunistic

Target:

- `crates/propagate/src/engine.rs`, `flatten_route_ints`

Likely cache shape:

- `AHashMap<TreeId, Vec<i64>>`

Why:

- `flatten_route_ints` is pure and easy to cache.

Constraint:

- lower expected payoff than the items above,
- only worth adding if profiling shows repeated route decoding.

### 3.7 `eval`: bound values evaluated under a canonical environment

Status: planned; premise corrected 2026-10-16. Until then this item was
"hash-consed environment layers", on the premise that C++ hash-conses its
environments. It does not: `pushNewLayer` builds
`tree(unique("ENV_LAYER"), lenv)`, so every layer is new, as in Rust; only the
pattern-matching barriers, `tree(BARRIER, lenv)`, are hash-consed. C++ gets its
cross-level hits from two other places:

- `evalIdDef` evaluates a bound definition under the empty environment,
  `eval(def, visited, nil)`. A value bound by `pushValueDef` is an evaluated
  tree, so its key is `(value, nil)` whichever layer it is found in, and a
  closure carries its own environment;
- `gApplyMemo`, upstream since `6789c5da8`, for applications: ported as
  §2.4e.

Target:

- `crates/eval/src/lib.rs`, `eval_ident_value`, and the binders of
  `apply.rs`, `iteration.rs` and `pattern_matcher.rs`.

Why:

- Rust's `eval_ident_value` evaluates a bound box under the environment of the
  lookup, a fresh layer at each recursion level, so §2.4b's key is new at each
  level. That is what made a list traversal cubic and forced the workaround in
  §2.4c; under one canonical environment the walk would hit as in C++, and
  §2.4c's fast path would become an optimization rather than a
  correctness-sensitive exception list.

Constraint:

- it is only valid if every box bound in a layer is already evaluated, or
  carries the environment it means something in. The bindings must be
  inventoried first: lambda parameters (evaluated in the closure's
  environment), `apply_list` parameters, iteration indices, pattern variables
  (subtrees of evaluated arguments), and the identifier bound to itself that
  `eval_ident_value` treats as a shadowing sentinel.

Validation:

- the corpus expansions and the tutorial's learning programs, which are what
  caught the two mistakes in §2.4c,
- a repeat of the `ba.take` measurement: the fast path should become
  unnecessary, not merely redundant.

## 4. Explicit Non-Goals

These are not good general-purpose memoization candidates unless profiling and
semantics clearly justify them:

- `eval` deep reduction with an implicit `(Tree, Environment)` cache key,
- fully generic `propagate_inner` caching across arbitrary input/context state,
- tiny tag-decoding helpers where the cost is dominated by larger traversals,
- caches that silently merge results from different precision, typing, or
  backend modes.

Two structures that look like entries for §2 and are not:

- `VectorValueCache` (`crates/transform/src/signal_fir/vector/route/session.rs`)
  is a routing environment, not a memo: its control, owned and inline maps are
  written once, a second definition of a key is a hard error, and a miss is
  either an error or a request to lower inline — recomputation is never the
  alternative, so rule 1 does not apply. Its `transport_loads` field is the one
  real memo inside it, one load node per transport per session,
- the FFI factory cache (`crates/ffi-common/src/factory_cache.rs`) memoizes
  whole compilations keyed by a backend identity string, but it is process-wide,
  outlives every arena, and is driven by host calls; its discipline is reference
  counting and pointer invalidation, with its own contract document. It is worth
  one line here only for the hazard it shares with the list above: the Cranelift
  key has to carry the optimization level, the canonicalized argv, the foreign
  functions and the semantic FIR fingerprint, or two different compilations
  coalesce. The interpreter side had that hazard realized — it keyed by the
  `.fbc` header's field, which the codegen layer writes empty, so the second
  factory created through the FFI was dropped and its caller handed the first.
  Fixed on 2026-09-11: the FFI computes the key libfaust computes, from the
  source and its normalized options, or from the digest of the bitcode text.
  Re-keyed 2026-11-23: the Cranelift key also carries the program's global
  `declare`s when there are any (`with_top_level_meta_identity` in
  `crates/cranelift-ffi/src/factory/identity.rs`). The FIR does not hold
  them, so two programs differing only by a `declare` coalesced, and the
  second was handed the first's `metadata()` once it started replaying them.
  Test:
  `programs_differing_only_by_a_declare_get_distinct_factories`.

## 5. Rollout Discipline

For each new memoization site:

1. Add one local explanation in code near the cache definition.
2. Document the key and invalidation boundary in Rustdoc or nearby comments.
3. Add at least one non-regression test.
4. Prefer one cache at a time, not large speculative cache batches.
5. Re-check that the new cache does not accidentally replace a clearer
   higher-level context boundary.

## 6. Current Priority

Reordered 2026-08-06 on measured evidence rather than expectation
(`porting/eval-box-simplification-memoization-analysis-2026-08-06-en.md`):

1. ~~`eval`: give the existing `box_simplification` memo a compilation-scoped
   lifetime (§2.5).~~ **Done 2026-08-06**; worth 7.4 s of the corpus's 18.1 s.
2. ~~`propagate`: cache only provably context-free closed subtree propagation
   (§3.1).~~ **Attempted and rejected 2026-08-06**: slower, 12 % hit rate.
3. `normalize`: introduce a signal normal-form cache.
4. `codegen`: add occurrence counting cache once the scheduling path is stable.

### What the day's measurements actually changed

The reordering above was the point when it was written, and it was still not
enough. Items 2–4 had been listed first for two years on plausibility; item 2
has since been implemented and measured as a *pessimization*. Three plausible
memoizations were tried on 2026-08-06 and all three lost:

| change | result |
|---|---|
| `box_simplification` scope fix (§2.5) | **3.81× → 2.30×** — the one win |
| `liftn` closed-subterm fast path | no change (14.19 s → 14.49 s) |
| `propagate_in_slot_env` result memo (§3.1) | slower (10.6 s → 13.9 s) |
| `SmallVec` for propagation results | slower (10.7 s → 15.3 s) |

What actually moved the remaining cost was **not memoization at all**: a
combined-DFA lexer (2.13× → 1.21×) and swapping the platform allocator
(1.21× → 0.82×). The corpus now compiles *faster* than C++ Faust.

The standing lesson for items 3 and 4: this roadmap's §1 rules test whether a
computation *could* be memoized, never whether the repeat rate justifies it.
Measure the hit rate on a case where the stage dominates before writing the
cache — and pick that case deliberately, because the impulse corpus put
propagation at 2.2 % where a real DSP puts it at 82 %.

### What happened after that day (swept 2026-09-11)

The table above ends on 2026-08-06, and the entry it marks as a pessimization —
exact result replay in propagation — has since been reversed, not by revisiting
the decision but by changing the representation the key is built from:

| change | result |
|---|---|
| canonical slot/UI identities (§2.16) | the key that made §2.15 affordable |
| exact propagation result memo (§2.15) | the smoothed cases 12.7× and 5.8× |
| dropping its slot-environment gate (§2.15) | 7.5 M calls to 0.97 M |
| closure interning (§2.4d) | 975 k calls to 53 k, 2.22 s to 1.54 s |
| normal-form fast path (§2.4c) | a list of 1090 elements: hours to 3.1 s |
| CSE per execution scope (§2.12b) | the framed FFT back to `O(N log N)` |
| structure-keyed forward outputs (§2.19) | 5 min and 10 GB to 1 s and 170 MB |

Four of those seven are not new caches at all: three are a better key or a
canonical identity, one is a better scope. That is the shape the evidence keeps
taking, and it is why rules 6 and 7 now sit next to rule 5.

Current order, revised 2026-09-11:

1. `eval`: hash-consed environment layers (§3.7) — the last place where the
   port still pays a cost C++ does not, and the fix that would retire §2.4c's
   exception list. *Reframed 2026-10-16*: C++ does not hash-cons its layers;
   §3.7 is now bound values evaluated under a canonical environment, as
   `evalIdDef` does, and the repeated applications it was also expected to
   absorb are §2.4e.
2. `normalize`: a signal normal-form cache (§3.2), unchanged from 2026-08-06.
3. `codegen`: occurrence counting (§3.4), now only the part §2.12b does not
   already cover.

Nothing on this list should be written before its hit rate is measured on a
case where the stage dominates; `FAUST_PROPAGATE_PROFILE` is the model for the
instrument, and every future cache should ship one.

### The W7 cost corrections (2026-10-10, 2026-10-11)

Quadratic costs found by the measurements of
`porting/ondemand-and-foreign-chain-compile-cost-measurements-2026-10-10-en.md`:

| change | result |
|---|---|
| reverse-time classifier memo shared by the outputs (§2.23) | `ondemand(par(i, 4096, _))` 3.95 s → 0.52 s |
| inner `Par` nodes out of the result memo (§2.15) | a 16384-wide bus: 3.10 s → 0.006 s of propagation |
| type fixpoint memo kept across iterations (§2.11) | 2048 chained `+ ~ sin`: 14.1 s → 2.6 s |
| foreign-call barriers through their transitive reduction | 2048 chained `+ ~ w`: 12.2 s → 2.2 s |

The first three are memoization, and two of them a better scope or a key
that costs less rather than a new cache, the shape of the 2026-09-11 table.
The last is not memoization (fewer ordering edges) and is recorded here only
to complete the series; see the journal of 2026-10-11.

