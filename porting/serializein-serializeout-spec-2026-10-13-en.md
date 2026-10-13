---
title: serializein and serializeout — specification of the blocking primitives
date: 2026-10-13
---

# serializein and serializeout — specification of the blocking primitives

Status: **`serializeout` implemented** (2026-10-13): scalar lowering, FAD,
the RAD diagnostic and the explicit vector fallback (D3; certified vector
support deferred), tested in `crates/compiler/tests/serializeout.rs`. At
N = 1024 the identity `interleave` harness went from 3133 to 6.2 ns/sample.
This note replaces the Phase C design sketch of
[fft-scalability-cse-in-clocked-blocks-2026-07-09-en.md](fft-scalability-cse-in-clocked-blocks-2026-07-09-en.md)
§5 as the reference for implementing `serializeout`, the compiler primitive
behind the `serialize_out` function of `interleave.lib`, and records why
`serializein`, behind `serialize_in`, needs no primitive. The phase convention of
[interleave-spectral-primitive-2026-07-07-en.md](interleave-spectral-primitive-2026-07-07-en.md)
is unchanged.

::: toc+
- **Scope and findings** — what is slow, measured, and what this note decides.
- **Reference semantics** — the library definitions as normative equations.
- **serializeout: the overlap-add primitive** — surface, node, typing, state, algorithm, proof.
  - **Surface and signal node** — spelling, arity, library binding.
  - **Typing and intervals** — natures, intervals, integer wrapping.
  - **State and per-tick algorithm** — ring buffer, cursor, ordering.
  - **Equivalence** — invariant and proof against the reference.
  - **Numerical differences** — summation order, non-finite values, signed zero.
  - **Equivalence criterion** — what the tests accept, and why.
  - **Scalar lowering** — where each statement goes in FIR.
  - **Vector mode** — supported only with an explicit writer-before-reader order.
  - **Automatic differentiation** — FAD and RAD rules.
  - **Backends** — what FIR already provides.
- **serializein: no primitive** — measured cost and the regression guard to add.
- **Decisions** — the choices this note makes and the ones left open.
- **Validation and acceptance** — tests and performance targets.
- **Measurements** — the data behind the findings.
- **References** — related notes and code.
:::

## Scope and findings

`interleave.lib` builds every frame-based structure (STFT, block convolution,
filter banks, frame features) from three stages:

```faust
frame_clock(N)     = ((+(1) : %(N)) ~ _) == 0;
serialize_in(N)    = _ <: par(i, N, @(N-1-i));
up0(H, y)          = y * (H != 0);
serialize_out(N, H) = par(j, N, up0(H) : @(j)) :> _;
interleave(N, FX)  = serialize_in(N) : od : serialize_out(N, frame_clock(N))
with { od = (frame_clock(N), par(i, N, _)) : ondemand(FX); };
```

Measured on 2026-10-13 (faust-rs scalar, `clang -O3`, mono, 48 kHz, Apple M5,
load ≈ 1.5, table in [Measurements](#measurements)), at N = 1024:

- `serialize_in` whose N taps are read inside the `ondemand` block costs
  **≈ 3 ns/sample**: it is already O(1) per sample plus O(N) per fire.
- `interleave(1024, identity)` costs **≈ 3130 ns/sample**. Removing
  `serialize_out` brings it back to the `serialize_in` floor:
  `serialize_out` is **≈ 99 %** of the harness cost.
- A full FFT + IFFT inside the block adds nothing measurable (3083 vs
  3133 ns/sample): the payload is not the bottleneck.
- `serialize_out` grows faster than N: ×17 for N ×4 (256 → 1024). Its N
  delay lines of lengths 0…N−1 hold N(N−1)/2 samples, about 520 000 at
  N = 1024, all touched every sample.

This note specifies `serializeout`, a compiler primitive implementing
`serialize_out` with O(1) work per sample and O(N) work per fire, and keeps
`serialize_in` as library code: `serializein` stays a reserved name.

## Reference semantics

All signals are zero for $t < 0$. N is a compile-time integer, $N ≥ 1$.

::: definition [serialize_in]
For an input $x$, `serialize_in(N)` has N outputs

$$y_i(t) = x\bigl(t - (N-1-i)\bigr), \qquad 0 ≤ i < N.$$

Lane 0 is the oldest sample of the window, lane N−1 the current one.
:::

::: definition [serialize_out]
For a fire signal $H$ and N lanes $y_0 … y_{N-1}$, `serialize_out(N, H)` has
one output

$$\mathrm{out}(t) = \sum_{j=0}^{N-1} [H(t-j) ≠ 0]\; y_j(t-j).$$
:::

Let $F = \{τ ≥ 0 : H(τ) ≠ 0\}$ be the set of fire ticks. Substituting
$τ = t - j$ gives the **overlap-add form**, which the primitive implements:

```math \label{eq:ola}
\mathrm{out}(t) = \sum_{\substack{τ ∈ F \\ t-N < τ ≤ t}} y_{t-τ}(τ)
```

At a fire τ, the frame $y_0(τ) … y_{N-1}(τ)$ is laid out on the output at
ticks τ, τ+1, …, τ+N−1. Lane j comes out j ticks after the fire, so **lane 0
comes out at the fire tick itself.** Overlapping frames add.

Nothing in the definition depends on a hop: H may fire with any pattern
(periodic, irregular, every tick). The existing anchors stay normative:
`interleave(N, id) = @(N−1)` and `interleave(2, id) = mem`
(`crates/compiler/tests/ondemand_pipeline.rs`).

## serializeout: the overlap-add primitive

### Surface and signal node

The primitive is a box with N + 1 inputs and one output. Its first input is the
fire signal, the same convention as `ondemand`:

```adt
Box    ::= serializeout(N)                     (* N ∈ ℕ, N ≥ 1, compile-time *)
Signal ::= SerializeOut(N, H, Lanes)          (* one node, N lanes *)
Lanes  ::= y₀ … y_{N−1}                      (* signals of the node's domain *)
```

`serializeout` is a keyword, like `ondemand`. `interleave.lib` keeps its
public functions and binds `serialize_out` to the primitive:

```faust
serialize_out(N, H) = (H, par(j, N, _)) : serializeout(N);
```

The surface spelling is decision **D1** (see [Decisions](#decisions)). The
node follows the `ondemand` path, a box tag
(`boxes/src/tags.rs`, beside `BOX_ONDEMAND_TAG`) and a signal tag
(`signals/src/lib.rs`, beside `SIG_OD_TAG`), each with a builder and a
`SigMatch` arm. N is checked at evaluation: a non-constant, zero, negative or
overflowing N is a diagnostic, never a silent fallback.

Recognizing the `par(j, N, up0(H) : @(j)) :> _` idiom in `signal_fir`, instead
of adding a primitive, is rejected. Normalization reshapes sums and products,
so the match would depend on the exact output of the normalizer and would
break silently.

### Typing and intervals

- The output nature is the join of the lane natures, exactly as for the
  library sum. Integer lanes give an integer output, accumulated with the
  same wrapping addition (`faust_wrap_add`) as the library.
- The output interval is the one the library expression has today:
  $\sum_j \mathrm{hull}(I_j ∪ \{0\})$. Changing it would change delay
  sizing and table guards downstream.
- H is any numeric signal; only $H ≠ 0$ is used.
- The node lives in the domain of its consumer, normally the top rate. H and
  the lanes are signals of that domain. Lanes produced by an `ondemand` block
  are its held outputs.

### State and per-tick algorithm

Per instance, the primitive keeps:

Ring
:   $A[L]$ of the output type, with $L$ the smallest power of two $≥ N$.
    Zeroed by `instanceClear`.

Cursor
:   $p$, an `int` in $[0, L)$, the ring slot of the current tick. Set to 0 by
    `instanceClear`.

```algorithm "serializeout, one tick" \label{alg:tick}
Input: fire value h, lanes y[0..N-1] at this tick
Output: out
if h ≠ 0 then
  for j from 0 to N - 1 do
    A[(p + j) & (L - 1)] ← A[(p + j) & (L - 1)] + y[j]
  end
end
out ← A[p]
A[p] ← 0
p ← (p + 1) & (L - 1)
return out
```

::: warning [Same-tick order]
The scatter of a fire at τ must run **before** the read of τ: lane 0 belongs to
the output of the fire tick itself. The lanes must be read **after** the block
that produces them has run at τ. Both orders are within one tick. Getting
either one wrong shifts or drops a frame, and on 2026-10-13 the vector
pipeline was found to certify exactly this kind of misordering for variable
delays.
:::

The work is O(N) per fire for the scatter and O(1) per tick for the read. With
a hop h it averages $O(N/h)$ per tick, O(1) when h is proportional to N.

### Equivalence

::: theorem [OLA equivalence]
With $L ≥ N$, the algorithm \ref{alg:tick} computes $\mathrm{out}(t)$ of
\ref{eq:ola} for every $t ≥ 0$.
:::

::: proof
Invariant, just after the scatter of tick t and before its read: for
$0 ≤ k < N$,
$A[(t+k) \bmod L] = \sum_{τ ∈ F,\; t+k-N < τ ≤ t} y_{t+k-τ}(τ)$, and every
other slot is 0.

It holds at $t = 0$ after `instanceClear`, since only the fire at 0, if any,
has written. From t to t+1: the read clears slot $t \bmod L$, whose sum is
complete because no later fire writes position t. The ticks t+1 … t+N−1 keep
their partial sums. A fire at t+1 adds lane k to position t+1+k for
$0 ≤ k < N$. These N positions are distinct modulo L because $L ≥ N$. The only
one beyond the previous window is t+N, and since every position at or before t
has been cleared, its slot holds 0 before the write, so no stale sum survives.
The read at t returns the invariant's $k = 0$ term, which is
\ref{eq:ola}.
:::

### Numerical differences

The primitive is exact in the algebra of reals. With floating-point lanes it
differs from the library in three ways:

Summation order
:   An output is the sum of up to $\lceil N/h \rceil$ contributions. The
    library adds them in the order the normalizer gives to the `:>` sum. The
    ring adds them in fire order. With at most two contributions per output
    (hop ≥ N/2, the usual COLA case) addition is commutative and the results
    are identical. With three or more they can differ in the last bits.

Non-finite lanes
:   `up0` multiplies a held lane by 0 on every non-fire tick. An infinite held
    lane therefore produces NaN on the library path, for up to N ticks. The
    primitive reads lanes only at fires and does not produce these NaN.

Signed zero
:   The library adds $y·0 = −0$ terms. An output that the library returns as
    −0 may come out as +0.

These three differences are intended. They go in
`porting/faust-rs-vs-faust-cpp-differences-en.md` in the implementing commit,
since Faust C++ compiles the library definition. Validation compares against
the library with the criterion below (decision **D2**), not bit for bit,
except for the two-contribution case.

### Equivalence criterion

Let $c_1 … c_{K(t)}$ be the non-zero contributions to $\mathrm{out}(t)$ in
\ref{eq:ola}, one per fire $τ ∈ F$ with $t-N < τ ≤ t$, so that
$K(t) ≤ \lceil N/h \rceil$ for a hop h. The masked zero terms of the library
sum are added exactly and do not count. With $u$ the unit roundoff
($2^{-53}$ in double precision, $2^{-24}$ in single) and
$γ_n = n u / (1 - n u)$, a recursive sum of K terms in any order is within
$γ_{K-1} \sum |c_k|$ of the exact sum, so two orders differ by at most twice
that:

```math \label{eq:d2}
\bigl|\mathrm{out}_{\text{primitive}}(t) - \mathrm{out}_{\text{library}}(t)\bigr|
  \;≤\; 2\,γ_{K(t)-1} \sum_{k=1}^{K(t)} |c_k|
```

The criterion of the validation tests is:

- **$K(t) ≤ 2$: bit-for-bit equality**, up to the sign of zero (D7). Two
  terms commute exactly.
- **$K(t) ≥ 3$: the bound \ref{eq:d2}**, evaluated for each tick by the test,
  which knows the lanes and the fire ticks and therefore every $c_k$.
- **Integer lanes: bit-for-bit equality** whatever K. Wrapping addition is
  associative and commutative.
- **Non-finite lanes** follow D7 and are excluded from this comparison.

A fixed relative tolerance is not used: it would be too loose for small K and
could be too tight for large K. The bound accepts exactly the differences that
the order of the additions can produce.

### Scalar lowering

The lowering mirrors the held-state pattern of `ondemand` in
`signal_fir/module/clocked.rs`:

- **State.** The ring is a per-instance writable table, declared through the
  existing path (`module/tables.rs`, `ensure_wrtbl_table`). The cursor is a
  per-instance `int`. Both are cleared in `instanceClear`, as the lifecycle
  contract requires.
- **Scatter.** A guarded region `if (H != 0)`, emitted after the statements
  defining the lanes at this tick, holds N read-modify-write statements
  `A[(p + j) & m] += y_j`. The lanes are N distinct signals, so the statements
  are unrolled. They run only at fires, and the code size stays O(N), as it is
  today. An implementation may emit a loop when the lanes are already stored
  contiguously, such as the held outputs of one `ondemand` block.
- **Read.** At the top rate, after the guarded region: load `A[p & m]`, store
  0, advance the cursor.
- **Shared clock.** When H is the clock of the `ondemand` block that produces
  the lanes (the `interleave` case, a hash-consed identical signal), the
  scatter may join that block's guard, after its body. With a different H, it
  has its own guard.

### Vector mode

The vector pipeline is certified by independent checkers: plan, state plan,
assembly. Version 1 must do one of two things:

- **Support the node** as a serial loop owning the ring and the cursor, with
  explicit state actions. The writer-before-reader order between the loop
  that produces the lanes and the loop of the node has to be part of the
  certificate and checked: the lanes are immediate dependencies. A fused group
  must order its members accordingly. The bug found on 2026-10-13 (a variable
  delay that can reach 0, read before its writer in a fused group) is the
  failure mode this rule excludes.
- **Reject the node** with an explicit fallback reason, so that the program
  compiles through the scalar path.

Certifying the node without that order is not acceptable. This is decision
**D3**.

### Automatic differentiation

The node is linear in its lanes, and H is piecewise constant.

```inference (FAD-SerializeOut)
\dot y_j \text{ tangents of } y_j
---
\dot{\mathrm{out}} = \mathrm{SerializeOut}(N, H, \dot y_0 … \dot y_{N-1})
```

The adjoint is a gather, $\bar y_j(τ) \mathrel{+}= [H(τ) ≠ 0]\,
\overline{\mathrm{out}}(τ + j)$: it reads the output adjoint j ticks in the
future. RAD has to provide it through the reverse-time machinery. Otherwise,
differentiating the node in RAD is an explicit diagnostic (decision **D4**).

### Backends

The lowering uses only existing FIR: tables, loads, stores, integer masking,
guarded blocks. The C, C++, Rust, interpreter, Cranelift and WebAssembly
backends therefore need no specific work. Each one is covered by the
validation tests.

## serializein: no primitive

The contiguous `serialize_in(N)` is one delay line read at N taps. When the
taps are inputs of an `ondemand` block, faust-rs reads them inside the guard:
measured 2.9 ns/sample at N = 256 and 3.2 ns/sample at N = 1024. Its cost is
O(1) per sample plus O(N) per fire already, so no primitive is needed.

The strided form that a polyphase bank needs,
$y_i(t) = x\bigl(t - s(N-1-i)\bigr)$, is also expressible in the library
(`par(i, N, @(s*(N-1-i)))`) and lowers the same way.

The name `serializein` stays reserved. If a gather that the library cannot
lower efficiently appears, the primitive takes that name: a keyword box
`serializein(N)` with one input and N outputs, with the semantics of the
definition of `serialize_in` above.

Version 1 adds a **structure guard** rather than a primitive. A test checks
that the taps of `serialize_in` feeding an `ondemand` block are loaded inside
the guarded region, so that a scheduler change cannot move them to the top
rate unnoticed. A cost guard checks that `serialize_in(1024)` into `ondemand`
stays at no more than 4× its 256 cost.

## Decisions

| Id | Question | Decision in this note | Status |
| :- | :------- | :-------------------- | :----- |
| D1 | Surface spelling of the primitive | `serializeout(N)`, a keyword box with N+1 inputs (fire first), bound by `interleave.lib` | Decided |
| D2 | Equivalence criterion | Bit-for-bit up to two contributions per output and for integer lanes; beyond, the summation-error bound $2γ_{K-1}\sum\lvert c_k\rvert$ | Decided |
| D3 | Vector mode, version 1 | Support with a certified writer-before-reader order, or explicit fallback | Decided |
| D4 | RAD | Gather adjoint through reverse time, or explicit diagnostic | Decided |
| D5 | Idiom matching instead of a primitive | Rejected: depends on the normalizer | Decided |
| D6 | A `serializein` primitive | Not needed: structure and cost guards instead; the name stays reserved | Decided |
| D7 | Non-finite and signed-zero differences | Intended, recorded in the differences registry | Decided |

## Validation and acceptance

Tests are self-contained: no installed Faust library, with an inline
`interleave` prelude as in `ondemand_pipeline.rs`.

1. **Reference anchors.** `interleave(N, id) = @(N−1)` for N in {1, 2, 3, 4,
   8, 16, 1024}, and `interleave(2, id) = mem`.
2. **Random lanes against the library.** The primitive and the library
   definition on the same lanes, rendered for at least 4N + 64 ticks. This
   covers hops 1, 2, N/4, N/2 − 1, N/2, N − 1, N and N + 3, an irregular clock,
   a clock that fires every tick, integer lanes, N = 1, and N not a power of
   two. Compared with the [equivalence criterion](#equivalence-criterion):
   bit for bit up to two contributions per output and for integer lanes,
   the bound \ref{eq:d2} beyond.
3. **COLA anchor.** `ondemand_stft_cola_016` reproduces its constant output.
4. **Lifecycle.** `instanceClear` in the middle of a run restarts at the
   initial state: a zeroed ring and a cursor at 0.
5. **Non-finite lanes.** An infinite held lane gives the documented primitive
   behavior (D7).
6. **Vector mode.** Scalar against vector, `-lv 0/1`, every scheduling
   strategy, vector sizes 32 and 24, over at least 4N ticks, **never 64 frames
   only**. Or, for version 1, the explicit fallback with its reason.
7. **Backends.** The impulse-runner effect checks unchanged, and one test per
   backend listed in [Backends](#backends).
8. **Performance.** `interleave(N, identity)` within 2× of the
   `serialize_in` floor at N = 256, 1024, 4096. The target at N = 1024 is
   under 10 ns/sample, against ≈ 3130 today. The `compile-budget-check` gate
   passes.

## Measurements

| Stage (faust-rs scalar, `clang -O3`, ns/sample) | N = 256 | N = 1024 |
| :------------------------------------------------ | ------: | -------: |
| `serialize_in(N)`, summed at the top rate | 125 | 413 |
| `serialize_in(N)` into `ondemand`, summed inside the block | 2.9 | 3.2 |
| `serialize_in(N)` into `ondemand(identity)`, summed at the top rate | 101 | 398 |
| `interleave(N, identity)`: adds `serialize_out` | 261 | 3133 |
| `interleave(N, FFT then IFFT)` | 270 | 3083 |

The difference between the third and fourth rows is the cost of
`serialize_out`. The top-rate sum of the third row reads N held lanes per tick,
as `serialize_out` does. The 2026-07-09 note reported 1751 ns/sample for the
identity harness at N = 1024, on another machine and load. The target in
[Validation and acceptance](#validation-and-acceptance) is relative to the
`serialize_in` floor for that reason.

## References

- [fft-scalability-cse-in-clocked-blocks-2026-07-09-en.md](fft-scalability-cse-in-clocked-blocks-2026-07-09-en.md)
  §5 Phase C and §6: the original sketch and the denoiser measurement.
- [interleave-spectral-primitive-2026-07-07-en.md](interleave-spectral-primitive-2026-07-07-en.md):
  phase convention.
- [docs/ondemand-note-en.md](../docs/ondemand-note-en.md): `ondemand` clock
  domains.
- [nffunction-multiple-outputs-proposal-2026-10-08-en.md](nffunction-multiple-outputs-proposal-2026-10-08-en.md):
  a library FFT core. It is complementary: it does not change
  `serialize_out` (its §6).
- [libraries/interleave.lib](../libraries/interleave.lib) and
  [crates/compiler/tests/ondemand_pipeline.rs](../crates/compiler/tests/ondemand_pipeline.rs).
- [backend-lifecycle-contract-en.md](backend-lifecycle-contract-en.md): the
  `instanceClear` obligations.
