# Native `interleave`: semantic analysis, performance case, and implementation plan

Date: 2026-07-22 (revised same day after cross-checking against the 2026-07-09
measurements, `libraries/interleave.lib`, the corpus, and `mix_signals`)

Status: **superseded** (historical record, recovered 2026-11-29 from the
unmerged `serialize_out` branch, commit `2a8dbf8a`). Its recommendation, a
structured `serializeout` primitive with `serialize_in` kept in Faust, was
specified and implemented in
[serializein-serializeout-spec-2026-10-13-en.md](serializein-serializeout-spec-2026-10-13-en.md),
which is the reference. Kept for its analysis of floating-point summation
order (§10.2), the runtime ceiling (§8.2), the fused-`interleave` question
(Phase 5) and multi-channel generalization (§10.7). Measurements and code
paths below date from 2026-07-22.

Original status: analysis and proposed plan; no implementation decision is locked yet.
Refines the “Phase C” sketch of
[fft-scalability-cse-in-clocked-blocks-2026-07-09-en.md](fft-scalability-cse-in-clocked-blocks-2026-07-09-en.md)
— see §2.1 for where the two deliberately differ.

## 1. Executive conclusion

`libraries/interleave.lib` already gives `interleave` a precise, executable,
pure-Faust meaning. Making the same spelling a compiler primitive is useful
**only if the node remains structured until native lowering**. A primitive that
is immediately expanded back to the current delays, masks, and sums would not
materially improve either compilation or generated code.

The evidence supports a narrower first native operation rather than an opaque,
monolithic `interleave`:

1. Keep `il.interleave` and `il.interleave_hop` as the public semantic API and
   reference implementation.
2. Implement the output `serialize_out` / overlap-add scatter as a structured
   compiler operation. This is the part that pure Faust cannot lower to the
   classical shared accumulator ring buffer.
3. Keep `serialize_in` in Faust initially. It is already lowered efficiently
   and measured at 4.2 ns/sample for `N=1024`.
4. Consider a fused internal `interleave` node later only if stage-by-stage
   measurements show that the remaining O(N) wrapper expansion is still a
   material compilation cost.
5. Do not turn the FFT payload into an opaque external primitive. Keeping
   `FX` as ordinary Faust preserves composition, state at frame time,
   multi-backend generation, and FAD/RAD visibility.

This distinction matters:

- **Compilation:** an early structured node can remove O(N) framing glue, but
  it cannot remove the O(N log N) expansion of the pure-Faust FFT body. The
  expected compilation gain is therefore modest to medium, not a solution to
  every large-FFT front-end cost.
- **Generated runtime:** native overlap-add changes the resynthesis glue from
  O(N) work per sample to O(N) per hop plus O(1) per sample. Existing N=1024
  measurements identify this as the dominant runtime opportunity, and they also
  **bound it**: 385 ns/sample is the already measured payload cost, so the best
  possible result is `385 + native scatter overhead`, with a theoretical
  ceiling of about 5.5× (§8.2). The identity harness has a different target: it
  should approach the scatter/read-clear overhead alone.
- **Analysis-only FFT:** it has no `serialize_out`, so a native overlap-add
  operation should not make it faster. Its gains must come from FFT, CSE,
  vectorization, or real-FFT work instead.

Two results below reduce the open design space more than the phase structure
suggests, and both are worth reading before the plan:

- **The node needs no `hop` field or `N + hop` headroom.** A logical capacity of
  N slots is sufficient for *any* boolean clock, including irregular and
  back-to-back fires (§5.6). A power-of-two physical allocation is an optional
  lowering choice for masked indexing, not part of the semantics.
- **Floating-point parity cannot be decided from `mix_signals` alone, but it is
  still predictable.** The raw merge is left-associated in lane order, and
  normalization then flattens and rebuilds additive terms in canonical `SigId`
  order, so source order does not survive. It does not need to: every current
  reconstruction case has at most two active contributions (`hop = N` or `N/2`),
  and a sum whose remaining terms are exact zeros is permutation-invariant on
  finite values. **Bit parity is therefore predicted for the whole current
  corpus regardless of the order normalization chose** — to be confirmed on the
  normalized/FIR output, not assumed. What genuinely needs a decision is
  narrower than it first appears: signed zero is a deterministic one-line
  difference, and non-finite masked lanes are a real semantic widening
  (§10.2).

## 2. Sources examined

The normative implementation and tests are:

- [`../libraries/interleave.lib`](../libraries/interleave.lib), the current
  pure-Faust definitions;
- [`interleave-spectral-primitive-2026-07-07-en.md`](interleave-spectral-primitive-2026-07-07-en.md),
  which locks the phase and latency convention;
- `crates/compiler/tests/ondemand_pipeline.rs`, which checks identity, gain,
  and frame-local delay behavior;
- `crates/compiler/tests/interleave_fft.rs`, which checks framed FFT bins
  against a direct DFT;
- [`fft-scalability-cse-in-clocked-blocks-2026-07-09-en.md`](fft-scalability-cse-in-clocked-blocks-2026-07-09-en.md),
  which records compile-size and runtime measurements **and already contains a
  design sketch for this work under the name “Phase C”**.

### 2.1 Relationship to the existing “Phase C” sketch

This is not an independent proposal. The 2026-07-09 scalability note already
concluded that the missing operation is a shared scatter-add and sketched a
`SerializeOut { clock, hop, lanes: &[SigId] }` signal node reusing the
`ondemand` lowering path. The present document is that sketch's **analysis and
plan layer**: it establishes the semantics formally (§5), justifies the node
boundary against alternatives (§6, §9), and adds pass criteria and risks
(§10–§12). Where the two differ, the differences are deliberate and are marked
below:

| Point | 07-09 sketch | This plan | Why |
|---|---|---|---|
| Node name | `SerializeOut` | keep `SerializeOut` | matches the library function it replaces; §11 Phase 2 |
| `hop` field | carried on the node | **dropped** | §5.6 proves it is not needed, and dropping it is what buys "any boolean clock" |
| Ring length | `L = N + hop` (headroom) | **logical minimum N**; physical N or `next_pow2(N)` depending on indexing | §5.6; hop headroom is unnecessary and power-of-two storage is an implementation choice |
| Float parity | asserted as "bit-parity" | **checked after normalization per overlap depth and input class** | §10.2; source lane order does not survive canonical additive normalization unchanged |
| `serialize_in` | "secondary, verify it is not top-rate" | measured at 4.2 ns/sample; deferred until the polyphase use case | §9.2 |
| Identity-harness target | "should drop from ~1.75 µs toward the amortized FFT cost (~0.4 µs)" | **separate baseline**: the identity harness contains no FFT, so its target is the native scatter/read-clear cost alone | §8.2; the two baselines answer different questions and conflating them hides a slow scatter behind a fast transform |

The 07-09 note also sized the work as roughly one box tag, one signal node and
one lowering module, comparable to the `ondemand` lowering, and named the
honest cost: `interleave.lib` stops being pure `ondemand` sugar and gains a
second backing primitive. This plan adopts the scale estimate, but not the box
tag for the internal prototype: a public box form is only one of the Phase 3
options.

The supplied external `INTERLEAVED.md` discussion was also reviewed. It is
useful design history, but it is not normative. In particular, its earlier
`2N-1` latency concern and claim that zero-stuff output required a new primitive
were superseded by the working `up0(H, y) = y * (H != 0)` construction and the
locked runtime tests.

## 3. What the corpus actually uses

There are 21 `tests/corpus/*.dsp` programs importing `interleave.lib`. They
exercise four usage families:

| Family | Corpus coverage | Shape |
|---|---:|---|
| Analysis-only framed FFT | N = 4, 8, 16, 32, 64, 128, 256 | `serialize_in : ondemand(FFT)`, 2N held real outputs, no resynthesis |
| FAD spectral loss | N = 8 | `serialize_in : ondemand(fad(lossFX, g))`, loss and tangent held at frame rate |
| Non-overlapping FFT effects | N = 16 and 32 | complete `interleave(N, FX)`: round trip, masks, robot effect, circular convolution |
| Overlap-add STFT | N = 16 and N = 1024 | `interleave_hop`: COLA identity, phase-vocoder state, frequency shift, robot effect, denoiser |

Representative programs include:

- [`../tests/corpus/ondemand_fft_framed_256.dsp`](../tests/corpus/ondemand_fft_framed_256.dsp):
  analysis-only FFT;
- [`../tests/corpus/ondemand_fad_spectral_loss_008.dsp`](../tests/corpus/ondemand_fad_spectral_loss_008.dsp):
  differentiable frame loss;
- [`../tests/corpus/ondemand_fft_roundtrip_id_016.dsp`](../tests/corpus/ondemand_fft_roundtrip_id_016.dsp):
  non-overlapping reconstruction;
- [`../tests/corpus/ondemand_stft_cola_016.dsp`](../tests/corpus/ondemand_stft_cola_016.dsp):
  overlap-add and COLA;
- [`../tests/corpus/ondemand_stft_pv_freqshift_016.dsp`](../tests/corpus/ondemand_stft_pv_freqshift_016.dsp):
  state that advances once per frame inside `FX`;
- [`../tests/corpus/ondemand_stft_denoiser_1024.dsp`](../tests/corpus/ondemand_stft_denoiser_1024.dsp):
  the large production-shaped stress case.

This inventory is important for the design decision. A monolithic 1-in/1-out
`interleave` primitive would help complete resynthesis programs, but it would
not cover the analysis-only and FAD-loss shapes. The reusable compiler concept
is therefore **blocking/deblocking around `ondemand`**, not “FFT” and not only
the current `interleave(N, FX)` function signature.

## 4. Current pure-Faust definition

For a frame width `N`, hop `h`, and `FX : N -> N`, the library is:

```faust
frame_clock_hop(N, h) = ((+(1) : %(h)) ~ _) == 0;
serialize_in(N) = _ <: par(i, N, @(N-1-i));
up0(H, y) = y * (H != 0);
serialize_out(N, H) = par(j, N, up0(H) : @(j)) :> _;

interleave_hop(N, h, FX) =
    serialize_in(N) : od : serialize_out(N, frame_clock_hop(N, h))
with {
    od = (frame_clock_hop(N, h), par(i, N, _)) : ondemand(FX);
};
```

`interleave(N, FX)` is the special case `h = N`.

The word “primitive” in earlier spectral notes describes its conceptual role.
Today it is not a parser/box/signal primitive: it is library expansion around
the existing compiler primitive `ondemand`.

## 5. Exact semantics

### 5.1 Static contract

For the current full reconstruction form:

- `N >= 1` is a compile-time integer;
- `h >= 1` is a compile-time integer;
- `FX` has exactly N inputs and N outputs;
- `interleave_hop(N, h, FX)` has one input and one output;
- values before sample zero use Faust's normal zero-initialized delay state.

The documented STFT use has `1 <= h <= N`. The current library also has a
deterministic meaning for `h > N`: frames are separated by zero-output gaps.
An implementation should either preserve that behavior or reject it
explicitly; it must not silently clamp the hop.

### 5.2 Frame clock and gather

The outer-rate fire instants are

```text
f_k = (k + 1)h - 1,    k = 0, 1, 2, ...
```

At `f_k`, the N lanes entering `FX` are

```text
v_k[i] = x[f_k - (N - 1 - i)]
       = x[(k + 1)h - N + i],    0 <= i < N.
```

Thus the frame is ordered oldest to newest and ends at the fire sample. With
`h < N`, successive frames overlap. With `h = N`, they form contiguous,
non-overlapping blocks.

### 5.3 `FX` is a frame-time stream processor

`FX` is not restricted to a stateless vector function. It executes exactly
once per fire in the local `ondemand` time domain. If

```text
w_k = [[FX]](v)_k,
```

then a unit delay inside `FX` means one **frame** delay, not one outer sample.
For example, with `h = N`, the locked test gives

```text
interleave(N, par(i, N, @(1))) == @(2N - 1).
```

More generally, one local frame delay adds `h` outer samples to the base
`N-1` framing latency.

### 5.4 Scatter and overlap-add

Lane `j` of frame `k` is emitted at outer time `f_k + j`. The output is

```text
z[t] = sum { w_k[t - f_k]
             | k >= 0 and 0 <= t - f_k < N }.
```

This equation covers all cases:

- `h = N`: at most one contribution; identity `FX` reconstructs exactly after
  the framing latency;
- `h < N`: several frames contribute and are overlap-added; window/COLA
  correctness belongs to `FX` and the caller;
- `h > N`: there are output instants with no contribution, hence zero gaps.

The clock is boolean. A native implementation must execute `FX` and add its
frame into the output accumulator only on fire samples.

### 5.5 Why the latency is `N-1`, not `N`

A frame containing

```text
x[t0], x[t0 + 1], ..., x[t0 + N - 1]
```

is complete at sample `t0 + N - 1`. Faust's synchronous semantics permits the
combinational body `FX` to produce its result at that same sample. The first
output lane, corresponding to `x[t0]`, is therefore emitted at
`t0 + N - 1`, so its delay is

```text
(t0 + N - 1) - t0 = N - 1.
```

`N` counts the number of sample instants in the frame; `N-1` counts the number
of unit-delay intervals from the first instant to the last. Waiting until
`t0 + N` would add an unnecessary scheduling delay after the frame is already
available.

The boundary cases make the convention unambiguous:

- `N = 1`: `interleave(1, id)` must be the zero-latency identity, not `mem`;
- `N = 2`: the locked sample table gives `interleave(2, id) == mem`;
- general `N`: the runtime tests give `interleave(N, id) == @(N-1)` for N = 2,
  4, and 8.

This is DSP graph latency. An audio architecture may add callback buffering or
device latency, but that is outside the Faust expression's semantics.

A native ring-buffer lowering must preserve the same-tick order:

1. gather the fire-time frame;
2. execute `FX`;
3. scatter-add the new frame, including lane zero;
4. read and clear the current output slot.

Reading the slot before step 3 would introduce the unwanted extra sample and
change the contract from `N-1` to `N`.

### 5.6 Ring sizing: N logical slots suffice for *any* boolean clock

The 07-09 sketch proposed `L = N + hop` as headroom. The tighter bound is exact,
and proving it is what lets the node drop its `hop` field.

Let `p` be the cursor at outer time `t`, with the invariant that slot `p`
corresponds to output instant `t`. A fire at `t` scatters lanes `n = 0..N-1`
into slots `p+n (mod L)`, i.e. into output instants `t..t+N-1` — by §5.4 every
lane of a frame fired at `t` lands at an instant `>= t`. Take `L = N`:

- **No aliasing within one fire.** `n` ranges over `0..N-1 = 0..L-1`, so the N
  target slots are pairwise distinct.
- **Every target slot is already clear of stale data.** Slot `(p+n) mod N` was
  last visited at outer time `t+n-N <= t-1`, where the read-and-clear of step 4
  zeroed it. Anything written into it since then belongs to instants `>= t`,
  which is exactly the overlap-add contribution we want to preserve.

Both arguments are independent of the fire spacing, so the bound holds for a
hop larger than, equal to, or smaller than `N`, and for irregular or
back-to-back fires. Consecutive fires are the tightest case and still work: a
fire at `t+1` targets instants `t+1..t+N`, and `t+N` maps to the slot read and
cleared at `t`.

Two consequences:

1. **`hop` is not a property of the node.** The node only reacts to fires on its
   clock input. This is the mechanical reason the generic operation of §9 is
   available at no extra cost — genericity here is a simplification, not a
   feature bought with complexity.
2. **Physical indexing is a lowering choice.** There are at least two compact
   implementations:
   - allocate exactly N slots and wrap the cursor with a comparison/subtraction;
     because `0 <= cursor,j < N`, `cursor+j < 2N`, so one conditional
     subtraction is sufficient and no integer division is needed;
   - allocate `L = next_pow2(N)` physical slots and use the existing masked
     circular-index helpers. The extra slots are padding, not semantic
     headroom, and the logical contribution horizon remains N samples.

The second form is attractive for reuse, and every FFT size in the current
corpus is already a power of two. The generic primitive must nevertheless not
make “N is a power of two” part of its public contract merely to reuse a mask.

Note that step 4's clear is not bookkeeping that a cleverer implementation can
drop: it is what makes a slot reusable after all contributions for its output
instant have been consumed.

## 6. Three different meanings of “make it a primitive”

### 6.1 Parser primitive that desugars immediately

The parser could accept `interleave(N, h, FX)` and evaluation could rebuild the
current library expression.

This improves spelling and diagnostics, but performance is essentially
unchanged. Every delay, mask, sum, and body node still enters propagation,
normalization, FIR lowering, and the backend.

**Recommendation:** do not implement this for performance reasons.

### 6.2 Structured blocking node with native state lowering

A structured node can retain frame width, clock, frame lanes, and overlap-add
intent until `signal_fir`. It can then lower the output side to one shared
accumulator ring rather than N independent delayed signals summed every sample.

This can improve both compilation and runtime while leaving the payload as
ordinary Faust.

**Recommendation:** this is the useful meaning of a native primitive.

### 6.3 Opaque FFT or foreign buffer kernel

An opaque FFT call could reduce code size and use an optimized library, but it
is a different feature. It introduces backend ABI, allocation, planning,
complex-number, lifecycle, and FAD/RAD rules, and it makes `FX` less
transparent.

**Recommendation:** keep it out of the `interleave` proposal. It may be
evaluated independently as an optional backend/library facility.

## 7. Can it accelerate compilation?

### 7.1 What an early structured node can remove

The current full reconstruction wrapper materializes:

- N window taps;
- a periodic clock expression;
- N held `ondemand` outputs;
- N clock masks;
- N output delays;
- an N-way sum.

Keeping blocking/scatter structured can remove most of this O(N) glue from box,
signal, normalization, and FIR expression processing. A compact loop/state
lowering can also reduce generated source and backend parse/optimization work.

### 7.2 What it cannot remove

The FFT body in `analyzers.lib` is a spatial radix-2 circuit. It still expands
to O(N log N) arithmetic and routing. `an.fft : effect : an.ifft` remains the
dominant body of the large round-trip examples, and a structured `interleave`
does not remove evaluator recursion inside those definitions.

The existing per-scope FIR CSE fix already changed the framed N=256 FFT from
9.2 million to about 60,000 interpreter lines and compile time from 8.6 s to
1.8 s. The N=1024 denoiser still records roughly 0.5 million interpreter lines
and about 40 seconds of compilation with a raised evaluator depth budget. A
native wrapper can improve these numbers, but it is not a substitute for:

- iterative or less depth-sensitive evaluation;
- propagation memoization;
- compact FFT/rFFT representation if measurements eventually justify it;
- backend work on large generated functions.

### 7.3 Expected answer

| Implementation | Front-end compile gain | Backend/source gain |
|---|---|---|
| Syntax that immediately desugars | negligible | none |
| Late FIR pattern rewrite | little front-end gain | medium for the wrapper |
| Early structured scatter/blocking node | medium for full reconstruction | medium; potentially large if emitted as compact loops |
| Opaque/native FFT payload | potentially large | potentially large, but separate semantics and portability cost |

Therefore: **yes, a real structured primitive can accelerate compilation, but
the gain must be measured and is bounded because the FFT body remains
expanded.** No compile-time claim should be made from the primitive name alone.

## 8. Can it accelerate generated code?

### 8.1 Analysis-only FFT

The analysis-only corpus stops after `serialize_in : ondemand(FFT)`. There is
no overlap-add output. Existing measurement for N=1024 gather plus a trivial
frame reduction is 4.2 ns/sample, so native `interleave` glue has little runtime
headroom here.

For these programs, the useful optimizations are payload-side: real FFT,
twiddle folding, vector/SIMD scheduling, cache behavior, or an optional native
FFT kernel.

### 8.2 Full reconstruction and STFT

The pure-Faust output is

```faust
par(j, N, up0(H) : @(j)) :> _
```

It performs about N masked delay reads and N additions every outer sample:
O(N) per sample. A native accumulator performs:

```text
L = N or next_pow2(N)                 # see 5.6; avoid division in the sample path

on fire:
    for j in 0..N:
        ola[wrap(cursor + j, L)] += frame[j]

every sample, after the fire-time scatter:
    out = ola[cursor]
    ola[cursor] = 0                   # the clear is what makes the slot reusable
    cursor = wrap(cursor + 1, L)
```

Its cost is O(N) per fire plus O(1) per sample, or amortized
O(N/h + 1) per sample. For common STFT hops proportional to N, this is O(1).

The recorded N=1024 denoiser measurements are:

| Component | Cost |
|---|---:|
| Full Faust `ondemand` STFT | 2136 ns/sample |
| `interleave_hop` harness with identity `FX` | 1751 ns/sample |
| FFT + IFFT + gate, amortized | about 385 ns/sample |
| Hand-written radix-2 STFT with ring OLA | 93.6 ns/sample |

About 82% of the Faust cost is framing output rather than the transform. This
makes native overlap-add the strongest current runtime case for a primitive.

**The ceiling is quantified, and it should be stated before the work starts.**
Removing the O(N)/sample scatter cannot take the complete program below the
already measured transform cost. Its scatter-only lower bound is therefore
`385 + native scatter overhead` ns/sample, versus 2136 today: at most roughly
5.5×. The realized speedup will be lower because fire-time stores, top-rate
read-clear, cursor maintenance, and cache traffic remain.

The identity-`FX` harness must be measured separately. It contains no FFT/IFFT
payload, so its target is the native scatter/read-clear cost alone, not
~0.4 µs. Conflating those two baselines would hide either an unexpectedly slow
scatter or an unexpectedly fast full transform.

This is still the largest single measured opportunity — larger than the
estimated rfft and SIMD gains — but the residual full-STFT gap remains
payload-side (no rfft, complex-of-real doubling the work, an 82 k-line fully
unrolled `compute()` stressing the I-cache, no SIMD or cache blocking) and is
the subject of Phase 6.

Stating the ceiling matters for the pass criteria: the implementation must
show that the O(N) work moved under the fire guard, while the measured speedup
is reported separately for the identity harness and the complete denoiser.

### 8.3 Generated-code quality versus a reasonably optimized C++ FFT

The relevant comparison is not between the Faust source and an idealized FFT
library. It is between generated machine code for the same N, hop, window,
spectral operation, precision, and compiler flags. The existing N=1024 figures
provide one such anchor: the complete Faust STFT costs 2136 ns/sample, its
FFT + IFFT + gate component is estimated at about 385 ns/sample, and the
measured hand-written iterative radix-2 C++ STFT with ring-buffer overlap-add
costs 93.6 ns/sample.

The notes record that result, but the repository does not currently contain the
corresponding C++ benchmark source. Treat 93.6 ns/sample as a historical anchor,
not yet as a reproducible acceptance threshold. Phase 0 must preserve the C++
source, build command, compiler version/flags, CPU, and benchmark protocol
before using it for a code-quality claim.

Consequently, replacing only `serialize_out` cannot make the current Faust FFT
competitive with that C++ reference. Even with a zero-cost native scatter, the
unchanged Faust payload would remain about `385 / 93.6 = 4.1` times the cost of
the **entire** C++ pipeline. This is a lower bound for the scatter-only phase,
not a fundamental lower bound for Faust: the 385 ns component is itself an
optimization target.

**What “flattened before the backend” means.** Conceptually,
`an.fftb(1024)` is ten radix-2 stages containing 512 butterflies each. The
Faust evaluator expands its recursive macros, `par` constructs, routing, and
complex arithmetic into separate scalar signal nodes. Scoped CSE keeps the
result at O(N log N), but it does not reconstruct an array or a loop. The FIR
handed to the C++ backend is therefore equivalent to the following illustrative
shape (the names are schematic, not literal generated output):

```cpp
if (frame_clock) {
    float t0 = x0 + x512;
    float t1 = x0 - x512;
    float t2 = x1 + x513;
    float t3 = x1 - x513;
    // ... thousands of scalar assignments for all stages ...
    y1022 = /* scalar expression */;
    y1023 = /* scalar expression */;
}
```

The backend no longer receives “ten stages over a 1024-element frame”; it
receives a large guarded basic block. A structure-preserving lowering would
instead retain an indexable frame and an explicit butterfly-stage operation
until it can emit code equivalent to:

```cpp
if (frame_clock) {
    for (int stage = 0; stage < 10; ++stage) {
        const int span = 1 << (stage + 1);
        const int half = span >> 1;
        for (int base = 0; base < 1024; base += span) {
            for (int j = 0; j < half; ++j) {
                const Complex a = frame[base + j];
                const Complex b = frame[base + j + half]
                                * twiddle(stage, j);
                frame[base + j] = a + b;
                frame[base + j + half] = a - b;
            }
        }
    }
}
```

The second form does not change FFT semantics or asymptotic arithmetic. It
changes what downstream code generation can see: compact loops, an explicit
buffer lifetime and layout, reusable working storage, and loop dimensions that
can drive SIMD. A general C/C++ optimizer may simplify or locally vectorize the
first form, but it cannot be expected to recover the second form reliably from
thousands of unrelated scalar assignments.

| Axis | Current pure-Faust path | Reasonably optimized C++ radix-2 | Nature of the gap |
|---|---|---|---|
| Arithmetic complexity | shared radix-2 DAG, O(N log N) after scoped CSE | O(N log N) | no asymptotic limitation |
| Real input/output | promotes N real samples to N complex values and runs full complex FFT and IFFT | normally exploits Hermitian symmetry with an rFFT/irFFT or equivalent packing | missing algorithmic specialization, not a Faust semantic limit |
| Code shape | N scalar lanes expanded into a guarded, fully unrolled DAG; the measured N=1024 `compute()` is about 82 k source lines | compact stage/butterfly loops over an indexable buffer | current representation loses the loop structure before codegen |
| Working storage | many named scalar intermediates; register reuse and spills are left to the host compiler | contiguous in-place or ping-pong arrays with explicit lifetime and locality | current scalar lowering hides the intended buffer layout |
| Twiddles | compile-time constants, but special rotations can remain as near-zero residues and redundant multiplies | exact ±1/±j cases plus a table or generated constants for the rest | constant-folding/canonicalization gap |
| Bit reversal | compile-time routing can remove a runtime index pass, but expands wiring and temporaries | in-place permutation, precomputed indices, or a Stockham layout | a small-N advantage that becomes a code-size tradeoff at large N |
| SIMD | the current clocked FFT is a scalar island; a C/C++ optimizer may find local instruction parallelism but cannot be relied on to recover bin vectors | explicit SIMD-friendly loops and layout, or intrinsics | vector-plan and lowering gap |
| Instruction/cache footprint | O(N log N) emitted instructions create I-cache and register-pressure costs at large N | compact loop body with O(N) data/twiddle footprint | fundamental to the current *fully expanded path*, not to the language semantics |
| Numerical result | correct radix-2 result; association, FMA selection, and residual twiddles determine low bits | also implementation-dependent and not generally bit-identical | compare error bounds, not cross-implementation bit identity |
| Portability and AD | arithmetic remains visible to every backend and to supported symbolic AD placements; the current RAD clock-boundary gap remains (§10.5) | a hand-written or library call is opaque unless every target and derivative rule is supplied | deliberate Faust advantage and engineering tradeoff |

The current hard limit is therefore **representational, not mathematical**.
Faust's scalar signal graph has no first-class fixed-size frame value: `par` and
the recursive `fftb` macro create separate scalar lanes, and the butterfly
stage/array structure is gone by the time a backend sees FIR. A general C/C++
optimizer cannot be expected to reconstruct nested FFT loops, infer that a
complex transform has real/Hermitian inputs, choose a Stockham or split-radix
layout, and create a stable SIMD data layout from an 82 k-line scalar program.
Native overlap-add fixes none of that; it only removes the dominant output
framing cost.

This is not a fundamental limit of what the Faust compiler could generate.
The existing FIR and backends already represent arrays and counting loops. A
late internal FFT/butterfly-stage form could preserve an indexable frame until
lowering, then emit compact portable loops, while the pure-Faust expansion
remains the semantic oracle. If that specialization runs after symbolic AD, it
also preserves today's supported transparent differentiation paths. Adding an
rFFT form, exact special-twiddle folding, a SIMD-oriented complex layout, and a checked
vector lowering could plausibly approach a good portable hand-written radix-2
C++ implementation. That claim must be benchmarked; it does not follow merely
from adding an `FFT` node.

Matching a tuned FFT library is a different target. FFTW/PFFFT-class code uses
architecture-specific kernels, multiple radices, cache-aware planning, and
explicit SIMD. Reaching that level generally requires either backend-specific
kernel generation or an external/native call. Both are compatible with Faust
only after defining fallbacks for every supported backend and explicit JVP/VJP
rules; otherwise they trade away the portability, composability, and AD
visibility that motivate the pure-Faust FFT.

The implementation ladder and honest claims are therefore:

1. **Native scatter only:** large end-to-end gain, but a floor near
   `385 + scatter overhead` ns/sample with the current payload; still at least
   about 4.1× the measured complete C++ STFT.
2. **rFFT + exact twiddles:** remove avoidable arithmetic while retaining a
   transparent graph; quantify the gain rather than assuming a factor of two.
3. **Structured frame/FFT lowering + SIMD:** the first level that can
   credibly target portable hand-written C++ code quality at N=1024.
4. **Tuned native kernel:** the route to library-class performance, with an
   explicit multi-backend and AD contract.

Phase 0 should compare these levels with the same harness and report full-STFT
and isolated gather/FFT/gate/IFFT/scatter costs, generated source and object
`.text` size, vectorization evidence, and — where available — instructions,
cycles, L1-I misses, and spills. Small-N competitiveness is a hypothesis, not a
claim, until the same measurements cover N=16..1024. The reproducible C++
reference source and commands are a deliverable of that phase, not external
context assumed to remain available.

### 8.4 Generated-code size nuance

The first implementation may still emit N constant-index scatter-add
statements because the outputs of `FX` are N separate FIR values. This already
moves those operations under the fire guard and gives the desired amortized
runtime. Achieving O(1)-sized wrapper source requires materializing the frame as
an indexable array and emitting a loop; that is an additional representation
step, not automatic merely because a primitive exists.

## 9. Why a lower-level overlap-add primitive is preferable

A monolithic `Interleave { N, hop, FX }` node has disadvantages:

- it duplicates `ondemand` clock-domain machinery that already works;
- it only naturally covers N-in/N-out, 1-in/1-out reconstruction;
- it does not cover the corpus's analysis-only N-in/2N-out FFT and scalar-loss
  forms;
- it couples generic blocking to one periodic-clock constructor;
- it creates a large new FAD/RAD surface around a stateful body.

A lower-level operation, provisionally written as

```text
overlap_add(N) : (boolean_clock, N frame lanes) -> 1 output
```

is more general. `ondemand(FX)` remains responsible for frame-time execution;
the new node only expresses the missing shared scatter-add state. It can accept
any boolean clock, including but not limited to `frame_clock_hop`.

The existing library API can then remain the readable composition of:

```text
contiguous gather -> ondemand(FX) -> native overlap-add scatter
```

The final public name is a language-design choice. `overlap_add`,
`serialize_out`, or a compiler-internal node are all preferable to calling the
low-level operation `fft`.

### 9.1 It is a missing multirate operator, not FFT sugar

The strongest argument for this node is architectural rather than
FFT-specific. In the polyphase framework, multirate LTI systems are generated by
{up-sampler, down-sampler, serial/parallel blocking operators, delays}. faust-rs
already has the **rate-change** axis — the P3 `upsampling` / `downsampling`
primitives. `serialize_in`/`serialize_out` are the **blocking** axis, and only
the gather half is currently expressible efficiently. The scatter is the one
hole in the set.

The FFT is merely the payload that exposed it. Every frame-based structure
that serializes overlapping output frames pays the identical O(N)/sample
`serialize_out` cost:

- synthesis and analysis/synthesis filter banks;
- block and partitioned convolution;
- per-frame generators and neural networks that synthesize an output frame;
- LPC and other frame-rate analysis/resynthesis paths.

None of these needs an FFT, and at large N their output glue encounters the
same real-time bottleneck. Analysis-only feature extraction does not: like the
framed-FFT analyzer, it has no `serialize_out`. This boundary is a reason to
keep the node generic over the clock (§5.6) without claiming that it optimizes
every frame-based program.

Three caveats bound the claim honestly:

1. It optimizes the **glue**, not the payload. The block body still needs the
   per-scope FIR CSE already landed, and Phase 6 for the transform itself.
2. It does **not change rate**. `interleave` is 1-in/1-out at the input rate;
   true rate conversion is the orthogonal `upsampling`/`downsampling` axis.
3. It is **contiguous-only** until `serialize_in` gains a strided variant
   (§9.2).

### 9.2 When `serialize_in` would earn a native form

Deferring the gather is a measurement-based decision (4.2 ns/sample, already
O(1)/sample + O(N)/hop). The current `serialize_in(N)` API is contiguous, but
pure Faust can spell a strided variant with taps such as `@(i * stride)`; this
is a library/API gap, not a language expressiveness gap.

A native gather becomes justified if a polyphase/strided benchmark shows a
real regression, or if the compact FFT lowering of §8.3 needs to materialize an
indexable frame buffer rather than N unrelated scalar lanes. Two secondary
motives — hard-guaranteeing fire-time lowering against future scheduler changes
and symmetry with `serialize_out` — are insufficient on their own. Land it with
one of those measured consumers, not speculatively.

## 10. Semantic and implementation risks

### 10.1 Same-tick scheduling

At a fire sample, lane zero must be added before the current accumulator slot
is read. Reversing those operations changes latency to N and fails the identity
anchor.

### 10.2 Floating-point addition order

The source wiring order is known, but the generated arithmetic order is not
fixed by that fact alone.

**Before normalization.** `:>` lowers through `mix_signals`
([`engine.rs`, `mix_signals`](../crates/propagate/src/engine.rs#L1101)), which
for one output bus builds a left-associated chain in ascending lane index:
`((lane0 + lane1) + lane2) + ...`, including lanes whose clock mask is zero.

**After normalization.** Every ordinary `BinOp` reaches
`normalize_add_term`; `Aterm` flattens the additive tree into a deterministic
`BTreeMap` and rebuilds it using term `SigId` and variability order. The final
signal/FIR sum is therefore not guaranteed to retain the original lane order.
A parity proof based only on `mix_signals` is invalid; the normalized signal or
FIR must be inspected.

**Native ring order.** Contributions are accumulated chronologically as their
frames fire, starting from a cleared slot. This order is explicit and may differ
from the canonical order selected by normalization.

Let `M(t)` be the number of active frame contributions at `t`. For periodic
clocks, its steady-state maximum is `ceil(N/h)`:

| Regime | Current reconstruction corpus | Parity expectation |
|---|---|---|
| `M = 1` (`h >= N`) | all non-overlapping `interleave` effects | **parity predicted on finite values** by zero absorption below; verify at FIR level, and treat masked zero/non-finite behavior separately |
| `M = 2` (`N/2 <= h < N`) | every current `interleave_hop` effect uses `h = N/2` | **parity predicted on finite values**, permutation-independent; verify at FIR level |
| `M >= 3` (`h < N/2`) | none today | different association orders can change finite low bits; bit parity is not expected in general |

**Why normalization's reordering does not endanger `M <= 2`.** For finite `x`,
`x + 0.0 = x` exactly, so a sum in which at most two terms are nonzero and the
remainder are exact zeros evaluates to the same value under *every* permutation
and association. Whatever order `Aterm` selects, the pure result at instant `t`
is therefore the exact sum of the active contributions, and for `M = 2` the ring
computes the same two-term sum in the opposite order — bit-identical by IEEE
commutativity. The firm prediction survives the correction above; it simply
rests on zero absorption rather than on lane order, which is why it must still be
*confirmed* on the normalized/FIR form rather than assumed. Only `M >= 3`
genuinely depends on the order normalization picked, because there the inactive
zeros no longer make the permutation harmless.

Two value classes remain, and they behave very differently:

- **Signed zero — decidable, and not order-dependent.** The common assumption
  that inactive lanes contribute `+0.0` is false: `up0` masks by multiplication,
  and for a *negative* held lane `y * 0.0 = -0.0`. Inactive lanes therefore
  contribute a mix of signs. Summation of zeros is nevertheless
  permutation-independent — `(-0) + (-0) = -0`, while a single `+0` pins the
  result to `+0` for the rest of the chain — so the pure behavior is exactly
  characterized:

  > the pure implementation yields `-0.0` iff there is no active finite
  > contribution **and** every masked lane is negative; otherwise `+0.0`.
  > A ring seeded by read-and-clear yields `+0.0` unconditionally.

  This is a deterministic, normalization-independent, one-line difference, not
  an open investigation.

- **NaN/Inf in inactive lanes — a real semantic widening.** `NaN * 0` and
  `Inf * 0` are NaN, so the pure expression propagates a non-finite held lane
  even when its clock slot is inactive, whereas a native scatter only consumes a
  lane at its scheduled fire. The native path is strictly more defined here.

The latter behavior may be considered an improvement, but it is still a
semantic adaptation. Under the project's parity rules it requires an explicit
decision; it cannot be adopted silently in an implementation plan.

**Policy for the prototype:**

1. compare the post-normalization signal/FIR and runtime output against the
   pure implementation;
2. require bit parity on finite values for the whole current corpus. Zero
   absorption predicts it independently of the order `Aterm` chose, so a
   divergence at `M <= 2` indicates a lowering bug and must not be waved through
   as a floating-point difference;
3. use a documented tolerance for `M >= 3` only after confirming that addition
   association is the sole difference;
4. **signed zero: adopt the ring's `+0.0` and record it as `adapted`.**
   Reproducing the pure `-0.0` would require the ring to consult the signs of
   lanes it deliberately never reads — precisely the O(N)/sample work being
   removed — so "preserve by default" is the wrong default here. The difference
   is fully specified by the rule above, so the mapping can be documented
   exactly rather than described as a tolerance;
5. **non-finite lanes: decide explicitly, do not inherit by accident.** The
   native path is more defined, which is a widening and needs approval. A
   differential test that feeds non-finite frames will report this as a failure;
   it must assert the intended outcome so the divergence cannot be "fixed" in
   the wrong direction.

### 10.3 Stateful `FX`

State, UI reads, and frame-local delays inside `FX` advance once per fire. The
native scatter must not cause the body to execute at outer rate, execute twice,
or skip a fire. The phase-vocoder corpus is the required stateful oracle.

### 10.4 Initialization and lifecycle

Input history, frame holds, the overlap accumulator, and cursors are
per-instance state. They must be initialized and cleared through the existing
Faust lifecycle contract, especially `instanceClear`; backends must not add
ad-hoc clearing in `compute`.

### 10.5 FAD and RAD

Gather and overlap-add are linear for a fixed clock. Their mathematical JVP is
the same operation applied to tangent lanes; their VJP is the corresponding
gather/scatter transpose. The clock, N, and hop are structural and are not
differentiated.

However, mutation in a native ring must not become opaque to AD:

- `fad` **inside** `ondemand`, as in the spectral-loss corpus, must remain
  unchanged because the new primitive is downstream of the differentiated body.
  In fact the interaction is *empty*: the only FAD program in the corpus,
  [`../tests/corpus/ondemand_fad_spectral_loss_008.dsp`](../tests/corpus/ondemand_fad_spectral_loss_008.dsp),
  is analysis-only — it calls `il.serialize_in` and `ondemand(fad(...))`
  directly and never reaches `serialize_out`. V1 therefore cannot regress the
  existing differentiable-STFT surface, which is a genuine de-risking of the
  phase and should be checked (not assumed) by confirming the program's
  generated code is byte-identical before and after;
- `fad` around the whole composition needs an explicit JVP rule or must run
  before native specialization;
- `rad` across clock-domain machinery is currently a documented unsupported
  boundary, so a native node must preserve the same diagnostic rather than
  claim new reverse-time semantics accidentally.

The safest first implementation specializes after symbolic AD expansion. A
later native JVP/VJP must be validated independently before moving the node
earlier in the pipeline.

### 10.6 Vector mode

Moving N work under a fire guard is necessary but does not automatically make
the frame body SIMD. The clock-domain vector planner must either treat the
scatter as a scalar guarded region or gain an explicit frame-loop plan. Scalar
and checked-vector output parity are mandatory.

There is a specific coverage risk, but it is broader than one guard.
`reject_unadopted_stateful_reads`
([`clock_ad/check.rs`](../crates/transform/src/signal_fir/vector/clock_ad/check.rs#L410))
does not itself exhaustively match every signal shape: it consumes the verified
dependency certificate and delegates producer classification to
`is_stateful_producer`. The new node therefore needs a coordinated audit of:

- generic signal-child traversal and decoration dependencies;
- effect/state classification;
- `is_stateful_producer`, if a `SerializeOut` value can feed a clocked domain;
- clock-island construction and admission;
- the scalar fallback or explicit vector lowering selected for the node.

A fixture must prove both that the children appear in the certificate and that
the vector planner returns the intended explicit verdict. Merely adding a match
arm to `reject_unadopted_stateful_reads` would not establish either property.

### 10.7 Multi-channel generalization

The current library `interleave` is mono 1-in/1-out. A future form could gather
C input channels and scatter D output frames, but that changes the arity
contract to `C*N -> D*N` inside the body. It should not be inferred silently in
V1.

## 11. Proposed implementation plan

### Phase 0 — baseline and pass criteria

Before changing representation, record for N = 16, 64, 256, and where
practical 1024:

- wall time per compile stage (eval, propagate, normalize, FIR, codegen);
- box/signal/FIR node counts and maximum evaluator depth;
- generated source or FBC line count;
- runtime ns/sample for analysis-only, identity reconstruction, and FFT/IFFT
  reconstruction;
- scalar and vector modes, `f32` and `f64` on a representative subset;
- `opt_level=0` versus maximum interpreter optimization.

Pass criteria for the first native scatter:

- exact phase and N-1 identity latency;
- unchanged results for non-overlap and tolerance/bit policy explicitly met
  for overlap;
- clear runtime improvement on the identity `interleave_hop` floor;
- no regression for analysis-only programs;
- no backend-specific semantic implementation.

### Phase 1 — lock the generic scatter semantics

Add reference tests independent of FFT:

1. `N=1` identity has zero latency;
2. `N=2` reproduces the existing unrolled table and `mem`;
3. N = 4 and 8 identity gives `@(N-1)`;
4. hop = N/2 with rectangular lanes gives the expected two-frame sum;
5. hop = 1 exercises more than two overlapping contributions and locks the
   floating-point order policy of §10.2 (for N > 2 this is an `M >= 3` regime,
   where bit parity is not expected without matching the normalized order);
6. h > N reproduces the pure implementation's zero gaps;
7. one frame-local delay adds exactly h samples;
8. stop/start and irregular boolean clocks for the lower-level scatter node —
   including two fires on consecutive samples, the tightest case for the
   `L = N` bound of §5.6;
9. **signed zero**: compare sign bits as well as values, driving a frame of
   all-negative held lanes with no active contribution — the exact condition
   under which the pure form yields `-0.0` (§10.2). Assert the approved
   `adapted` outcome (`+0.0`), not "whatever the pure form does";
10. **non-finite inactive lanes**: establish the pure `NaN`/`Inf` masking
    behavior and assert the approved outcome explicitly, so a later differential
    run cannot be "fixed" in the wrong direction.

The pure-Faust library is the executable oracle — subject to the
desynchronization trap described in Phase 4, which should be resolved before
these tests are written rather than after.

### Phase 2 — prototype a structured overlap-add signal operation

Introduce an internal descriptor equivalent to:

```text
SerializeOut {
    width: N,          // compile-time literal
    clock: SigId,      // any boolean signal; no hop field, see 5.6
    lanes: [SigId; N]
}
```

The exact representation must follow the project's tree-IR rules: canonical
builder/matcher APIs, deterministic child ordering, and no detached index side
table unless justified. Add structural non-regression tests for interning and
distinct clock-domain instances.

The path can reuse `ondemand`'s clock-domain and region machinery, but it is not
a mechanical twin: `SerializeOut` owns top-rate state, performs writes only on
fires, and reads/clears that state every sample. The prototype must establish
that two-rate scheduling explicitly.

| Stage | `ondemand` today | `SerializeOut` twin |
|---|---|---|
| Box tag | `BOX_ONDEMAND_TAG` ([`tags.rs`](../crates/boxes/src/tags.rs#L101)) | none for the internal Phase 2 prototype; add one only if Phase 3 selects an explicit surface |
| Signal node | `SIG_OD_TAG` → `SigMatch::OnDemand` ([`signals::lib`](../crates/signals/src/lib.rs#L131)) | `SIG_SERIALIZE_OUT_TAG` → `SigMatch::SerializeOut` |
| Lowering | [`../crates/transform/src/signal_fir/module/clocked.rs`](../crates/transform/src/signal_fir/module/clocked.rs) | same module |
| Ring state | `ensure_wrtbl_table` is specific to `rwtable` generators ([`tables.rs`](../crates/transform/src/signal_fir/module/tables.rs#L245)) | factor or reuse the lower-level persistent-array declaration machinery; do not assume the helper is reusable as-is |
| Circular index | delay rings use `cursor_current_index` / `masked_delay_index` ([`circular_pow2.rs`](../crates/transform/src/signal_fir/delay/circular_pow2.rs#L76)); `normalized_table_index` emits real remainder operations | use the mask path with `next_pow2(N)`, or implement the exact-N conditional wrap from §5.6 |
| Fire-time region | `ClockedState` region redirection ([`../crates/transform/src/signal_fir/module/region.rs`](../crates/transform/src/signal_fir/module/region.rs)) | reused |

Lower it to existing FIR arrays, loads, stores, arithmetic, and guarded
statements — **no new FIR node kind should be needed**, and a backend-specific
node is a design failure here, not a shortcut:

- one per-instance accumulator ring with logical horizon N and the chosen
  physical geometry from §5.6;
- one cursor advancing exactly once per outer sample. Reusing the centralized
  top-rate `fIOTA` is preferable if its ownership and finalization rules fit;
  otherwise use a dedicated per-node cursor. Multiple nodes must never each
  advance one shared cursor;
- fire-time scatter-add of all lanes, emitted inside the guarded region exactly
  where `PermVar` payloads already go;
- same-tick read-clear and cursor advance at top rate, outside the guard;
- lifecycle clearing through compiled instance state.

Emitting the scatter-add in the guard and the read-clear at top rate resembles
the two-rate coexistence already used by P3, but it also introduces a new
dependency from fire-time writes to a top-rate same-tick read. A scheduling
fixture must prove the order `guarded scatter -> read -> clear -> cursor bump`
rather than assuming region reuse enforces it.

The first version may unroll N scatter stores. Add an indexable frame buffer and
`SimpleForLoop` only if code-size measurements justify it — but note that the
unrolled form already gets the full runtime win of §8.2, because the cost that
matters is *where* the N operations run (once per hop, under the guard), not how
many statements express them.

### Phase 3 — choose how the source reaches the node

Evaluate two routes:

1. **Late canonical-pattern specialization:** recognize the normalized
   `par(j,N,up0(H):@(j)):>_` shape after AD. This preserves the pure source and
   existing derivative expansion but is structurally fragile.
2. **Explicit experimental box primitive:** add a maintained parser/box form
   taking a compile-time width and `(clock, lanes)` at its inputs. This is
   robust and gives earlier compile savings, but it is a new Faust surface with
   no current C++ counterpart.

Prefer the explicit form if and only if the pattern is not reliably canonical
after normalization. Before exposing it publicly, document its mapping as
`adapted` and decide whether the C++ compiler will gain the same syntax.

An explicit form requires coordinated changes in parser grammar/lexer, `boxes`
tags/builder/matcher/complexity, propagation flat nodes and arity, `signals`
builder/matcher, normalization/verifiers, signal-to-FIR coverage, draw/dump
rendering, and user documentation. Exhaustive matcher tests are part of the
change, not follow-up work.

### Phase 4 — switch `interleave.lib` while keeping the reference

Retain the pure implementation under an internal/reference name and define the
public `serialize_out` through the native operation. Run differential tests
between both implementations over deterministic and randomized frames,
including stateful `FX` and overlap.

Do not delete the pure implementation: it is the semantic oracle and the
fallback for backends or transformation modes that do not yet accept the
structured node.

**The oracle-desynchronization trap.** The locked interleave tests do not read
`libraries/interleave.lib`. They use `INTERLEAVE_PRELUDE`, a hermetic copy of
the definitions inlined at
[`ondemand_pipeline.rs`](../crates/compiler/tests/ondemand_pipeline.rs#L837);
the library header states the two must be kept in sync by hand. If Phase 4
switches only the library, every `interleave_*` test keeps exercising the pure
implementation and keeps passing, while reporting nothing about the native node.
That is a green suite proving the opposite of what it appears to prove.

The phase must therefore decide explicitly which of the two the prelude tracks,
and the safest arrangement is to make the duplication productive rather than
merely correct: keep the prelude pinned to the **pure** definitions and use it
as the differential oracle, while the corpus programs — which do import the
library — exercise the native path. Then a divergence shows up as a test
failure instead of as silence. Whichever arrangement is chosen, add a check that
fails when the two copies drift, because "keep them in sync" as a comment has
already been shown to be the weakest link here.

### Phase 5 — decide whether a fused `interleave` node is warranted

Re-run the Phase 0 profile. Add a monolithic or fused internal node only if:

- wrapper construction still contributes materially to compile time;
- signal/FIR size remains dominated by gather/clock/scatter rather than `FX`;
- fusion does not obscure symbolic AD or frame-local state;
- the fused form also has a credible story for analysis-only outputs.

Otherwise, keep `interleave` as composition. `ondemand` plus a native scatter
already expresses the useful semantics with less compiler surface.

### Phase 6 — independent FFT payload optimizations

After blocking is efficient, evaluate separately:

- real FFT exposing N/2+1 bins;
- exact folding of 0, +/-1, and +/-j twiddles;
- late structured FFT/butterfly-stage recognition that emits compact array
  loops while retaining the pure graph as oracle and specializing after AD;
- frame-loop SIMD/vector lowering;
- iterative evaluation / propagation memoization;
- optional external FFT kernels with explicit backend and AD contracts.

None of these should be described as a semantic requirement for native
`interleave`.

## 12. Validation matrix

| Property | Required evidence |
|---|---|
| Phase/latency | existing `ondemand_pipeline` identity and frame-delay tests plus N=1 |
| FFT correctness | framed bins versus direct DFT for N=4/8 and larger smoke cases |
| Non-overlap reconstruction | `ondemand_fft_roundtrip_id_016` |
| OLA/COLA | `ondemand_stft_cola_016` and randomized overlap oracle |
| Frame-local state | phase-vocoder identity/frequency-shift corpus |
| FAD | `ondemand_fad_spectral_loss_008` finite differences |
| RAD | unchanged explicit clock-boundary diagnostic until supported |
| Runtime | report the N=1024 identity harness and full denoiser separately; compare the denoiser result with the ~5.5× theoretical ceiling of §8.2 |
| C++ code quality | first preserve the iterative radix-2 reference source and benchmark metadata; then compare the same N/hop/precision/flags and report component timings, source and `.text` size, vectorization, and available hardware counters (§8.3) |
| Compile scalability | stage timings and graph/source counts for N=16..1024 |
| Optimization parity | interpreter opt level 0 versus max |
| Backend parity | Interpreter first, then C/C++/Rust/Wasm/Julia supported paths |
| Lifecycle | accumulator/cursor reset through lifecycle conformance tests |
| Ring bound | consecutive-fire clock with N logical slots (§5.6), tested for both exact-N and rounded physical geometries if both are implemented |
| Float parity | compare the normalized/FIR pure and native forms at overlap depths 1, 2, and >2; bit parity is **required** on finite values at depths 1–2 (a divergence there is a lowering bug, not a rounding difference), tolerance only at >2; signed-zero and non-finite outcomes asserted against the approved `adapted` mapping (§10.2) |
| Clocked-vec admission | dependency/effect certificates and the vector planner give an explicit verdict on the new node, including an audited `is_stateful_producer` path and focused fixtures (§10.6) |
| Oracle integrity | `INTERLEAVE_PRELUDE` and `interleave.lib` provably not drifted (Phase 4) |

The normal workspace gates, golden checks, and cross-platform path rules remain
mandatory when implementation begins.

## 13. Final recommendation

Treat the pure-Faust `interleave` as the specification, not as a failed
prototype. It demonstrates that no new semantic clock primitive is required.
The remaining performance mismatch is a representation/lowering problem:
Faust has no compact way to express N simultaneous scatter-adds into one
future-output accumulator.

Therefore the best next implementation is a **generic structured overlap-add
scatter operation used by `interleave.lib`**, followed by measurement. It has a
strong, quantified runtime upper-bound case, a plausible but bounded compile-
time case, and it preserves the FFT as transparent, differentiable Faust. A
monolithic native `interleave` should remain a conditional later fusion, not
the first primitive added.

The framing that makes the case strongest is not the FFT one. faust-rs already
has the rate-change axis of multirate (`upsampling`/`downsampling`) and the
gather half of the blocking axis; the shared scatter-add is the one operator
missing from the set. Any frame-based algorithm that serializes overlapping
output frames — including suitable filter banks, partitioned convolution, and
overlap-add synthesis stages — otherwise pays the same O(N)-per-sample
scatter/sum expansion. The FFT is the payload that exposed the hole, not the
reason to fill it.

Two findings should carry into implementation as decisions rather than open
questions: the node needs neither a `hop` field nor `N + hop` headroom, and N
logical slots suffice (§5.6); the physical ring geometry remains a lowering
choice. Floating-point parity is predicted rather than open: normalization
discards source lane order, but zero absorption makes the pure sum
permutation-invariant at the overlap depths the corpus actually uses, so bit
parity on finite values is a requirement to verify against the normalized/FIR
forms, not a hope. The two residual differences are narrow and specified —
signed zero (adopt `+0.0`, recorded as `adapted`) and non-finite inactive lanes
(a widening needing approval) — and neither is a tolerance question (§10.2).
The compile-time gain does remain open: it is bounded
by the FFT body staying expanded and must be measured against the Phase 0
baseline before any claim is made.

Native scatter is therefore necessary for a production STFT but insufficient
for C++-quality large-N FFT code: with the payload unchanged, the N=1024 floor
is still about 4.1× the complete measured C++ reference. Closing that residual
gap is the separate structured-FFT or native-kernel decision of §8.3 and
Phase 6.
