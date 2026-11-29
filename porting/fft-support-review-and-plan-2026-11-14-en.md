---
title: "FFT support on serializeout-spec: review after the rebase, and plan"
date: 2026-11-14
---

# FFT support on `serializeout-spec`: review after the rebase, and plan

Date: 2026-11-14

Status: **review and plan; nothing in it is implemented.** It reviews the
fourteen commits of branch `serializeout-spec` (renamed `fft-wip` on
2026-11-29) after their rebase onto
`main-dev` (`0f628210`), re-measures the claims the branch's own analysis
([`fft-processing-gaps-analysis-2026-10-14-en.md`](fft-processing-gaps-analysis-2026-10-14-en.md),
"the nine gaps") rests on, and replaces the order of its §3. The nine gaps
stay the reference for their findings; this note changes two of them (2.1 and
2.4) and adds what they do not cover.

## 1. Summary

- The branch is sound: after the rebase the workspace tests, clippy, the five
  structure gates and `golden-check` pass. FAD through `sp.stft` is correct
  on two probes (§3.7). Every backend compiles an STFT program (§3.6).
- **The frame cost is the unrolled FFT.** At N = 1024 the pure Faust FFT pair
  is about 95 % of the cost of a frame (41 µs against 2.6 µs with vDSP), and
  the generated code is 72,000 lines and 1.7 MB of machine code executed once
  per hop (§3.1).
- **The "59 % of the budget" burst is the first frame only.** Over 3,750
  frames the worst block is always the first fire. In steady state a frame
  uses 3 to 9 % of a 64-frame budget (§3.2). Gap 2.1 is not the real-time
  blocker it was ranked as; the cold first frame is a gap of its own, and it
  has the same cause as the point above.
- A naive looped radix-2 FFT, with its sines computed inside the loop, is
  already 2.4 times faster than the unrolled network (§3.1). The main
  proposal follows: **an FFT kernel lowered to FIR loops** (§5.2), on every
  backend, with no external ABI, differentiable. It supersedes gap 2.4 and
  most of gap 2.3.
- Three small additions pay at once: steady-state timing in `faustprobe
  --time` (§5.1), frame clocks with a phase so that several instances do not
  fire on the same tick (§5.3), and housekeeping the rebase made visible
  (§5.7).

## 2. What the branch delivers

| Piece | Where | State after the rebase |
|---|---|---|
| `serializeout(N)`, the overlap-add ring | `crates/transform/src/signal_fir/module/serialize_out.rs`, [spec](serializein-serializeout-spec-2026-10-13-en.md), DIFF-SRC-005 | scalar lowering on every backend, FAD, RAD diagnostic, vector fallback; 3133 → 6.2 ns/sample at N = 1024 |
| `nffunction`, an external call with N inputs and M outputs | `signal_fir/module/nffunction.rs`, [proposal](nffunction-multiple-outputs-proposal-2026-10-08-en.md) §10, DIFF-SRC-006 | C and C++ only, homogeneous lists, refused by name elsewhere (Mojo and AssemblyScript included, checked) |
| `interleave.lib` 1.0.1 | `libraries/interleave.lib` | harness only, `serialize_out` bound to the primitive |
| `spectral.lib` 0.2.0 | `libraries/spectral.lib` | `rfft`/`irfft` over `an.fft`, polar form, `stft`, `stft2`, `stft_with`, `stft2_with` |
| Examples and fixtures | `tests/corpus/spectral_*`, `nffunction_*`, `ondemand_stft_pv_freqshift_016.dsp` | six polar effects, five C-FFT programs, the ring-modulator fixture fixed |
| Gates | `tests/impulse-tests/dsp-spectral/` (nine programs), `spectral_freeze` in both compile-budget baskets, `library_docs.rs` | lane local only; budget units estimated (§5.7) |
| Guide | [`docs/interleave-fft-guide-en.md`](../docs/interleave-fft-guide-en.md) | model, layout, effects, reference |

Of the nine gaps, three are closed on the branch (2.2 `stft_with`, 2.7
gates, 2.9 fixture); six are open (§4).

Rebase record: 14 commits replayed on `0f628210`. Conflicts: the generated
`docs/code-graphs/public-api-index.md` twice (regenerated with `xtask
code-graphs`), then `JOURNAL.md`, `porting/journal/README.md`,
`porting/journal/2026-10-25.md` and the "Last reviewed" line of the
differences registry in the last commit (both sides kept, in date order). No
source conflict.

## 3. Findings

Protocol of the measurements below: rebased branch, release build, Apple M5,
one machine under load (load average 5 to 8), so indicative. C++ figures:
`faust-rs -lang cpp`, `clang -O3`, single precision, 48 kHz, blocks of 64
frames, 20 s of audio, each block timed, statistics over the last 18 s, two
or three runs. `sp.stft` has a hop of N/4 = 256: one block in four holds a
frame.

### 3.1 The frame cost is the unrolled FFT

| Program, N = 1024 | C++ lines | ns/sample | per frame | fire block, p99 |
|---|---:|---:|---:|---:|
| `sp.stft`, identity effect, `an.fft` | 71,678 | 160 | 41 µs | 47 µs |
| `sp.stft`, freeze, `an.fft` (`spectral_freeze_1024.dsp`) | 79,406 | 155 | 40 µs | 46 µs |
| `sp.stft_with`, identity, C FFT, vDSP | 7,340 | 10 – 16 | 2.6 – 4 µs | 2.3 – 3.8 µs |
| `sp.stft_with`, freeze, C FFT, vDSP | 19,158 | 26 – 42 | 6.6 – 10 µs | 8 – 15 µs |
| `sp.stft_with`, identity, C FFT, portable `nffft.h` | 7,340 | 68 – 87 | 17 – 22 µs | 18 – 36 µs |

- The FFT pair is about 95 % of a frame on the pure Faust path. The polar
  freeze of 513 bins (`atan2`, `sqrt`, `cos`, `sin`, state) adds 4 to 6 µs:
  the effect is not the cost.
- The pure Faust network is 15 times slower than vDSP, and 2.4 times slower
  than the portable adapter, which is a textbook radix-2 that calls `cos` and
  `sin` in its inner loop. The network does less arithmetic than that
  adapter: what it loses, it loses to its size. The executable has 1.77 MB of
  text against 82 kB, run once every 256 samples, so it never stays in the
  instruction caches.
- Compile cost of the same program: `faust-rs` 4.3 s then `clang -O3` 17 s
  (1.7 s and 3.7 s over the C FFT); 12 to 14 s in `faustprobe` (Cranelift).
- The pure Faust pair has no measurement at N = 4096: the journal of
  2026-10-13 left it out of that run.

Consequence: gap 2.4 (a complex FFT of size N/2) halves at best a cost whose
cause is the form of the code, not its operation count.

### 3.2 The burst of gap 2.1 is the cold first frame

`faustprobe --time` reports the maximum over every block. On
`spectral_freeze_1024.dsp`, 960,000 frames in 15,000 blocks of 64 (3,750
frames of the STFT), the worst block is **frame 192, the block of the first
fire**, at 745 to 911 µs (51 to 63 % of 1.45 ms) on every run and at
`--opt-level 0` too. The mean block costs 16.9 µs, hence a mean fire block of
about 68 µs: **4.7 % of the budget**.

In C++:

| | first fire | steady state, fire block p99 | steady state, maximum |
|---|---:|---:|---:|
| `an.fft` path, first run of the binary | 1.9 – 2.3 ms (144 – 172 %) | 47 – 61 µs (3.5 – 4.6 %) | 117 – 168 µs (9 – 13 %) |
| `an.fft` path, later runs | 0.09 – 0.42 ms | 45 – 47 µs | 117 – 126 µs |
| C FFT, vDSP | 0.05 – 0.36 ms | 2.3 – 15 µs | 21 – 64 µs |

The steady maxima include the scheduling noise of a loaded machine.

Two conclusions:

- Gap 2.1 ("one more instance, N = 2048, or a 32-frame block, and the audio
  drops out") does not hold in steady state: about ten instances fit a
  64-frame block at N = 1024 on the pure Faust path. Its pass criterion,
  "worst block at most twice the mean", cannot be met either: with a hop of
  four blocks the fire block is four times the mean by construction.
- The cold first frame is real: 0.8 ms on a fresh JIT instance, 2 ms on a
  binary not yet paged in. It happens once per instance, at the first fire.
  It comes from running megabytes of straight-line code for the first time,
  the cause of §3.1.

### 3.3 The frame boundaries are unrolled too

In the C FFT identity program the 7,340 lines are four families of N
isomorphic statements, each indexed by the lane:

```text
fNfIn0[j] = w_j * fVec48[(fIOTA - (N-1-j)) & 1023];   // taps × window, 1024
fNfIn1[j] = fNfOut0[j];                               // identity FX, 1026
fPerm_j   = w_j * (2/3) * fNfOut1[j];                 // held outputs, 1024 fields
fOla0[(p + j) & 1023] += fPerm_j;                     // scatter, 1024
```

The proposal's §6.1 measured that, once the transform is a library call,
these O(N) boundaries weigh as much as the transform. They also explain the
code size left after the FFT is gone, and the per-bin bodies of `polarfx` add
12,000 lines for the freeze (513 isomorphic copies).

### 3.4 A wrong frame size gives an unrelated diagnostic

`sp.stft(1000, …)`, `sp.stft(12, …)` and `sp.stft(6, …)` all stop on
`FRS-PROP-0002 sequential composition mismatch: left outputs (6) != right
inputs (4)`, raised inside `an.fft`; `sp.stft(0, …)` on `FRS-EVAL-0099
invalid route expression`. Nothing says that N must be a power of two, at
least 4.

### 3.5 Vector mode

A program containing `serializeout` or `nffunction` compiles through the
scalar path as a whole, without a message on the command line. The journal of
2026-10-13 expected a loss of certified programs. Measured: of the 22
`tests/corpus` programs below N = 512 that import `interleave.lib`, none has
a chunked loop (`vindex`) under `-vec` on `main-dev` either. The fallback
removes nothing that existed; certified support (decision D3 of the
specification) stays open, with a low priority.

### 3.6 Backends

An STFT at N = 64 compiles on c, cpp, rust, julia, wasm, cmajor, codebox,
mojo, interp, cranelift, asc and fir. The spectral lane runs seven of them
(cpp, c, rust, julia, wasm, assemblyscript, cranelift at three settings)
against the interpreter. Mojo, Cmajor and codebox are compiled, never run;
Mojo's batch mode (`fir::batch::promote_state`) has not met the ring and its
cursor. The lane needs the real faustlibraries and is not in CI: at run time,
CI covers the FFT path on the interpreter only, over a direct-DFT stand-in.

### 3.7 Automatic differentiation

`fad` through `sp.stft` is right on two probes at N = 64: a gain inside the
frame (tangent = 2 × primal at g = 0.5, exactly) and a gain before a squared
magnitude (tangent = 4 × primal). `rad` stops with `FRS-PROP-0001 … (serializeout)`
and a help line, as specified. Nothing new: gap 2.8 stands.

### 3.8 Items of the specifications not delivered

- `serializeout` specification, validation item 8: the 2× target over the
  `serialize_in` floor is missed at N = 256 (4.9 against 1.4 ns/sample, a few
  nanoseconds), and the cost guard of its `serializein` section
  (`serialize_in(1024)` within 4× of its cost at 256) was not found in the
  tests.
- Item 7, one test per backend: replaced by the local spectral lane.
- The "shared clock" option (the scatter joining the guard of the block that
  produces the lanes) is not used: the scatter has its own guard and reads
  the held copies (§3.3).

## 4. The nine gaps, revised

| Gap | State | Revised position |
|---|---|---|
| 2.1 CPU burst | open | steady state is 3 – 9 % of a 64-frame budget (§3.2). Split in two: the cold first frame (→ §5.2) and the alignment of several instances (→ §5.3). Stage spreading is deferred to N ≥ 4096 or 16-frame blocks, after §5.2 |
| 2.2 `stft_with` | done | — |
| 2.3 `nffunction` narrow | open | the kernel of §5.2 gives every backend a fast FFT; `nffunction` stays the door to vendor libraries (§5.6) |
| 2.4 real FFT of size N/2 | open | **dropped if §5.2 is accepted** (the kernel is a real FFT); otherwise still worth at most 2× |
| 2.5 fast convolution | open | after §5.2, on the kernel (§5.5) |
| 2.6 windows, `stft_win`, `analyze`, `stftn` | open | unchanged (§5.5) |
| 2.7 gates | done | budget units to replace, lane not in CI (§5.7) |
| 2.8 `rad` across the frame boundary | open | owned by P8/P9; the kernel needs its adjoint rule (§5.2) |
| 2.9 full-spectrum fixtures | fixed | review of the other `ondemand_*` fixtures still open (§5.7) |

## 5. Proposed improvements and additions

### 5.1 `faustprobe --time`: steady state apart from the first frame (S)

**Why.** The single "worst block" figure produced the conclusion of gap 2.1.

**Deliverables.** `--time` reports the worst block of a warm-up prefix and of
the rest separately, with the median and the 99th percentile of the rest;
JSON fields for the same. The text of gap 2.1 and the guide's cost section
corrected with the figures of §3.2.

**Pass criteria.** On `spectral_freeze_1024.dsp` the two figures differ by
more than 5×; a program without frames reports the same value for both
within noise; the output harness of `faustprobe` updated on purpose.

### 5.2 An FFT kernel lowered to FIR loops (L, decision needed)

**Why.** §3.1 and §3.2: the cost, the code size, the compile time, the cold
first frame and the N = 4096 limit all come from compiling the FFT as a
network of N log N scalar signals. `nffunction` removes them for C and C++
only, behind an ABI and a lifecycle that need decisions of their own.

**Proposal.** A primitive pair with the contract of `sp.rfft(N)` and
`sp.irfft(N)` (half-spectrum layout, unscaled forward, inverse scaled by 1/N
that ignores the imaginary parts of DC and Nyquist), following the
`serializeout` precedent: the library definition over `an.fft` stays the
normative reference, the primitive is what the library binds.

- *Shape.* The `nffunction` lowering already has it: one call per
  `(node, arguments, clock context)`, an argument array, a result array,
  placement by variability, M output nodes over one argument list. The kernel
  replaces the external symbol with a FIR function: bit reversal and
  butterfly stages as loops over the arrays, twiddle factors in a table
  filled once (the table-init path).
- *Front end.* One node per output instead of N log N: evaluation,
  propagation, normalization and typing see O(N) signals. N is checked at
  evaluation, which gives §3.4 its diagnostic (power of two, at least 2).
- *Typing.* Real, with an interval (|X[k]| ≤ Σ|x_n|), where `nffunction` has
  none.
- *Backends.* Loops, tables, loads and stores only: every backend, like
  `serializeout`. Vector mode: the `nffunction` fallback at first.
- *Differentiation.* Linear: the FAD tangent is the kernel applied to the
  tangents, which removes the "argument depends on a seed" refusal of
  `nffunction`. The RAD adjoint is the transposed kernel, to be derived in the
  specification (per-bin weights on the inverse); inside one clock domain it
  needs nothing from P8.
- *Numerics.* Not bit-identical to the `an.fft` network (another operation
  order): a relative criterion against the library path, a registry entry,
  the lane references regenerated.

**Alternatives.**

1. `nffunction` on every backend with a shipped portable adapter: a native
   symbol per backend (the interpreter, Cranelift, Rust, Julia), host imports
   in WebAssembly, and the ABI and lifecycle decisions of gap 2.3 first.
2. A FIR pass that re-rolls the unrolled network into loops: the front end
   still pays for N log N nodes (12 to 14 s at N = 1024), and recovering the
   stage structure from the normalized code depends on the normalizer, the
   reason idiom matching was rejected for `serialize_out` (decision D5).
3. Gap 2.4 alone: at most 2×, same form of code.

**Decisions for the user (`AGENTS.md` §12).** The surface: spelling of the
two keywords (they cannot be `rfft`/`irfft`, which the library defines);
whether `sp.rfft` binds the kernel by default, changing the last bits of
every `sp.stft` program, or whether a second pair coexists with the `an.fft`
one; the size limit.

**Deliverables.** A specification in `porting/` (semantics, algorithm, proof
obligations, AD rules, numeric criterion, decisions) before the code; then
the primitive, its lowering, FAD, the diagnostics, the registry entry;
`spectral.lib` bound to it; the guide.

**Pass criteria.** At N = 1024, identity `sp.stft`, C++ `clang -O3`:

- a frame at most 3 times the vDSP figure of §3.1 and at least 4 times
  faster than the `an.fft` path;
- under 10,000 lines of C++; `faustprobe` compiles it in under 2 s;
- the first fire block under 10 % of a 64-frame budget on Cranelift;
- N = 4096 and 8192 compile and run;
- outputs within 1e-12 relative of the library path in double precision, on
  every lane of the spectral harness;
- cargo tests run the real kernel, with no `analyzers.lib` stand-in;
- mutations rejected: a twiddle sign flipped, the bit reversal skipped, the
  1/N scale dropped, the conjugate of the inverse dropped;
- a `compile-budget-check` case on the kernel path.

### 5.3 Frame clocks with a phase (S)

**Why.** Every `sp.stft` of a program fires on the same tick: two channels
double the fire block, K voices multiply it by K. `serializeout` accepts any
fire pattern and the latency is N − 1 whatever the fire tick, so instances
can fire on different ticks at no cost. With hop/block instances staggered by
one block, the load is flat.

**Deliverables.** `il.frame_clock_phase(HOP, PH)`, `il.interleave_hop_phase`,
and a phase argument on the STFT wrappers (`sp.stft_phase` or a parameter of
`stft_with`; naming to decide), in the library format with their Test
entries. `stft2` keeps one clock for its two streams.

**Pass criteria.** `sp.stft_phase(N, PH, FX)` equals `sp.stft(N, FX)` in
steady state for every PH (same latency; the first frames differ); two
channels with phases 0 and HOP/2 have a steady worst block within 1.2× of the
mono one (measured with §5.1), against 2× unstaggered.

### 5.4 Loops at the frame boundaries (M, measure first)

**Why.** §3.3. After §5.2 the four families of N statements are what remains
of the code size and, by the proposal's §6.1, about half of the frame cost.

**Proposal.** In the FIR, per the project's preference for FIR-to-FIR passes:
the held outputs of an `ondemand` block consumed only by a `serializeout` of
the same clock stored as one array (or read directly from the result array,
with no hold), then a re-rolling pass that turns a run of statements
isomorphic up to the lane index into a loop, the per-lane constants (the
window) into a table. The per-bin bodies of `polarfx` are a case for
[`fir-outline-shared-instances-plan-2026-11-10-en.md`](fir-outline-shared-instances-plan-2026-11-10-en.md):
add `spectral_freeze` to its qualifying programs.

**Deliverables.** The share of the boundaries measured once §5.2 has landed;
a plan document if it exceeds a quarter of the frame; then the pass with its
structural tests.

**Pass criteria.** Identity `sp.stft` at N = 1024 under 1,500 lines of C++;
outputs bit-identical (storage and loop form only); no case of the
compile-budget baskets slower.

### 5.5 Library breadth (M each, after §5.2)

Gaps 2.5 and 2.6, unchanged in content: `sp.fconv` then `sp.pconv`; a window
family and `stft_win` with its compile-time COLA check; `sp.analyze` for
frame features without resynthesis; `stftn`. Their deliverables and pass
criteria stand. They come after the kernel because their costs and their
tests (N = 4096 responses) depend on it.

### 5.6 `nffunction` as the door to vendor FFTs (M, decision needed)

Kept for FFTW, vDSP or a host library. Still open from gap 2.3: the
lifecycle hook (the plans of `nffft.h` are created lazily in statics, a data
race between two instances), a shipped adapter for any power of two, and the
held copy of the results. The refusal test `other_backends_reject_nffunction`
predates the Mojo backend: add `mojo` and `asc` to its list (both refuse
today, checked by hand).

### 5.7 Housekeeping

- **Compile-budget units.** The `spectral_freeze` entries are estimates
  (759 front-end units, 730 codegen), computed before the rebase;
  `main-dev` has since changed the front-end cost (incremental sum
  normalization, 2026-10-25). Replace both with the figures of the first CI
  run, in a commit of their own.
- **The spectral lane is local.** Until §5.2, CI runs the FFT path on the
  interpreter and a stand-in only. State it in the lane's README; §5.2
  removes the dependency on the real libraries.
- **Stale statements.** The gaps analysis still opens with "nothing in it is
  implemented"; its §3 order is replaced by §6 below. The guide's support
  matrix (§16) should name the backends the lane runs and those only
  compiled (§3.6).
- **French twins.** The branch adds
  `fft-processing-gaps-analysis-2026-10-14-fr.md` and updates two other
  `-fr.md` notes in `porting/`; design notes there are English-only since
  2026-10-18. Remove the new twin or freeze it with a header saying so.
- **Specification leftovers** (§3.8): add the `serialize_in` cost guard or
  record why not; record the N = 256 target as missed by a few nanoseconds.
- **Fixtures.** The review of the other `ondemand_*` fixtures for per-bin
  operations that break the conjugate symmetry (gap 2.9) is still to do.
- **Mojo.** One STFT program run through the Mojo backend, batch mode
  included, before the guide claims "all backends".

## 6. Proposed order

| Order | Item | Why here | Size |
|---|---|---|---|
| 1 | §5.1 `--time`, §5.7 housekeeping | corrects the measurements and the documents the rest relies on | S |
| 2 | §5.3 clocks with a phase | library only, removes the alignment of instances | S |
| 3 | §5.2 FFT kernel: specification, decisions, implementation | the cause of cost, code size, compile time, cold first frame and the N limit | L |
| 4 | §5.4 loops at the boundaries | what remains once the kernel is in; measured first | M |
| 5 | §5.5 convolution, windows, analysis | breadth, on the kernel | M each |
| 6 | §5.6 `nffunction` lifecycle and adapter | needs ABI and lifecycle decisions | M |
| 7 | gap 2.8, `rad` across the frame boundary | owned by P8/P9 | L |

Dependencies: §5.1 before every pass criterion that names a worst block;
§5.2 before §5.4 and §5.5; gap 2.4 is closed without work if §5.2 is
accepted.

## 7. Method

Each item follows the project's phase methodology: a plan with deliverables
and pass criteria before the code, tests in the touched crate and in the
library `#### Test` entries first, mutations the new checks reject, the guide,
the registry and the journal in the same change. §5.2 adds a primitive and a
lowering whose errors would be audible, not silent: standard testing
(library equivalence, lanes, mutations) is the assurance level, as for
`serializeout`. §5.4 changes storage and statement order in the FIR: it needs
an output-identity differential over `tests/` and `examples/`.

## 8. References

- [`fft-processing-gaps-analysis-2026-10-14-en.md`](fft-processing-gaps-analysis-2026-10-14-en.md):
  the nine gaps.
- [`serializein-serializeout-spec-2026-10-13-en.md`](serializein-serializeout-spec-2026-10-13-en.md):
  `serializeout`, decisions D1 to D7.
- [`nffunction-multiple-outputs-proposal-2026-10-08-en.md`](nffunction-multiple-outputs-proposal-2026-10-08-en.md):
  `nffunction`, §6.1 prototype, §10 version 1.
- [`docs/interleave-fft-guide-en.md`](../docs/interleave-fft-guide-en.md):
  the frame model and the reference of both libraries.
- [`fir-outline-shared-instances-plan-2026-11-10-en.md`](fir-outline-shared-instances-plan-2026-11-10-en.md):
  one function per group of isomorphic outlined blocks.
- [`ondemand-vec-fad-interleave-synthesis-2026-07-07-en.md`](ondemand-vec-fad-interleave-synthesis-2026-07-07-en.md):
  P8/P9.
- [`faust-rs-vs-faust-cpp-differences-en.md`](faust-rs-vs-faust-cpp-differences-en.md):
  DIFF-SRC-005, DIFF-SRC-006.
