---
title: "Frame-based FFT processing with interleave.lib: serialize_in, ondemand, serializeout"
author: "Claude Opus 5.5"
date: "2026-10-14"
---

# Frame-based FFT processing in `faust-rs`

French version: [interleave-fft-guide-fr.md](interleave-fft-guide-fr.md) (same
content; keep both in sync on amendment).

This guide explains how a Faust program runs an FFT, a spectral effect and an
inverse FFT once per block of N samples, with the harness of `interleave.lib`:
`serialize_in`, an `ondemand` block and the `serializeout` primitive.

- **Part I** is for the Faust programmer: the computation model, the layout of
  the spectrum, how to write a spectral effect, and the pitfalls. It assumes no
  knowledge of the compiler.
- **Part II** is the technical reference: exact definitions, the `serializeout`
  algorithm, the contract of the FFT adapter and of `il.rfft`/`il.irfft`, the
  support matrix and the costs.

Everything here is a `faust-rs` extension. `ondemand`, `serializeout` and
`nffunction` are unknown to the Faust C++ compiler (entries DIFF-SRC-005 and
DIFF-SRC-006 of
[`faust-rs-vs-faust-cpp-differences-en.md`](../porting/faust-rs-vs-faust-cpp-differences-en.md)).

---

# Part I — The computation model

## 1. The problem: blocks in a sample-by-sample language

A Faust program computes one output sample per tick. An FFT works on a
different scale: it takes a block (a **frame**) of N samples at once and
returns N numbers describing its spectrum. Using it inside Faust takes three
steps:

1. gather the last N samples into a frame;
2. run the FFT, the spectral effect and the inverse FFT **once per frame**, not
   once per sample;
3. turn the processed frame back into a stream, one sample per tick.

`interleave.lib` (prefix `il`) does the three steps around any frame operator
`FX` with N inputs and N outputs:

```faust
il = library("interleave.lib");
process = il.interleave(N, FX);        // FX: N inputs -> N outputs, once per frame
```

## 2. The pipeline

```
1 wire ──serialize_in──► N wires ──FX──► N wires ──serializeout──► 1 wire
(stream)                 (frame)         (processed frame)          (stream)
                         └─── ondemand: runs once per frame ───┘
```

- **`serialize_in`** keeps a sliding window of the last N samples on N wires.
- **`ondemand`** runs `FX` only when a frame is ready. Between two runs, its
  outputs keep their last value.
- **`serializeout`** plays the N values of the processed frame back, one per
  tick, and adds overlapping frames together.

For an FFT effect, `FX` has three stages of its own. With the real FFT of the
examples, at N = 1024:

```
1024 wires ──rfft──► 1026 wires ──effect──► 1026 wires ──irfft──► 1024 wires
(samples)            (spectrum)             (modified spectrum)    (samples)
```

## 3. Timeline and latency

With `il.interleave(N, FX)`, `FX` runs at ticks t = N−1, 2N−1, 3N−1, …, each
time N new samples have arrived. For N = 1024:

```
t = 0 … 1023    samples x(0) … x(1023) arrive
t = 1023        FX runs on the frame x(0) … x(1023) and returns y0 … y1023
t = 1023        output y0      (x(0), processed)
t = 1024        output y1
…
t = 2046        output y1023
t = 2047        FX runs on x(1024) … x(2047), and so on
```

Sample x(n) comes out at tick n + N − 1. **The latency is N − 1 samples**,
whatever `FX` does and whatever the hop: 1023 samples, about 21 ms at 48 kHz,
for N = 1024. With an identity `FX`, `il.interleave(N, FX)` is exactly
`@(N-1)`.

## 4. What `FX` receives

At a run tick t, wire i of the frame holds the sample x(t − (N−1−i)):

| wire | content at the first run (t = 1023) |
|---|---|
| 0 | x(0), the oldest sample |
| 1 | x(1) |
| … | … |
| 1023 | x(1023), the newest sample |

The frame is in **chronological order**: wire n is the index n of the FFT
formula. On the output side, wire j of `FX` comes out j ticks after the run.

## 5. The spectrum: bins, real and imaginary parts

### 5.1 What a bin is

An FFT of size N turns N samples into N complex numbers X[0] … X[N−1], the
**bins**. Bin k stands for the frequency

    f_k = k · SR / N

and has a real part `re` and an imaginary part `im`:

- its **magnitude** sqrt(re² + im²) is how much of that frequency the frame
  contains;
- its **phase** atan2(im, re) is where the cycle of that frequency starts in
  the frame.

At 48 kHz with N = 1024, bins are 46.875 Hz apart: bin 1 is 46.9 Hz, bin 64 is
3 kHz, bin 512 is 24 kHz (Nyquist). Doubling N halves the spacing between bins
and doubles the latency.

### 5.2 Why only N/2 + 1 bins

For a real signal, and audio always is one, the upper half of the spectrum
mirrors the lower half: X[N−k] is the complex conjugate of X[k], with the same
real part and the opposite imaginary part. It carries no new information, so
the **real FFT** keeps only bins 0 … N/2:

| | general | N = 1024 |
|---|---|---|
| bins kept | N/2 + 1 | 513 |
| wires (re + im) | N + 2 | 1026 |

Two of these bins are always real, with an imaginary part of 0:

- **X[0]**, the DC component, is the sum of the samples;
- **X[N/2]**, the Nyquist bin, is their alternating sum.

So 1026 − 2 = 1024 numbers carry information, as many as the input frame.
Nothing is lost and nothing is added.

### 5.3 The interleaved layout

The real FFT puts each bin on two consecutive wires, real part first:

| wire | content |
|---|---|
| 0 | Re X[0] (DC) |
| 1 | Im X[0], always 0 |
| 2 | Re X[1] |
| 3 | Im X[1] |
| … | … |
| 2k | Re X[k] |
| 2k + 1 | Im X[k] |
| … | … |
| N | Re X[N/2] (Nyquist) |
| N + 1 | Im X[N/2], always 0 |

In Faust, a bin is therefore a group of two wires `(re, im)`, and a per-bin
effect is a `par` over the bins:

```faust
effect = par(k, N/2 + 1, f(k));        // f(k): (re, im) -> (re', im')
```

The inverse real FFT rebuilds the mirrored upper half by itself, so **its
output is always real**, whatever the effect does to the bins. It ignores the
imaginary parts of DC and Nyquist (wires 1 and N + 1).

## 6. Writing a spectral effect

A bin effect takes `(re, im)` and returns `(re', im')`:

| effect | Faust, for one bin | what it does |
|---|---|---|
| real gain g | `*(g), *(g)` | scales the magnitude, keeps the phase |
| brickwall low-pass | `*(k <= kc), *(k <= kc)` | removes the bins above kc |
| magnitude only | `setmag(re, im) = sqrt(re*re + im*im), 0;` | "robot" voice: phase set to 0 |
| product with a fixed spectrum H[k] | `mul(hr, hi, re, im) = re*hr - im*hi, re*hi + im*hr;` | filtering |

A brickwall low-pass, from
[`nffunction_fft_lowpass_1024.dsp`](../tests/corpus/nffunction_fft_lowpass_1024.dsp):

```faust
il = library("interleave.lib");
N = 1024;

rfft  = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]),  "nffft.h", "");
irfft = nffunction((float[N]) nf_irfft1024f|nf_irfft1024d(float[N + 2]), "nffft.h", "");

kc   = hslider("cutoff bin", 64, 0, N / 2, 1);
mask = par(k, N / 2 + 1, (*(k <= kc), *(k <= kc)));

process = il.interleave(N, rfft : mask : irfft);
```

- `rfft` and `irfft` call the C functions of the adapter header
  [`nffft.h`](../tests/corpus/nffunction/nffft.h) once per frame.
  `float[N]` means N consecutive `float` wires (§15). For every backend,
  use `il.rfft(N)` and `il.irfft(N)` instead, with the same `mask` (§8).
- The cutoff in Hz is kc · SR / N.
- A control read inside `FX` takes effect at the next frame.

## 7. Overlapping frames: the STFT

With `il.interleave`, frames follow each other without overlapping: the
**hop**, the distance between the starts of two frames, equals N. That is fine
for an identity or for analysis. But an effect that changes the spectrum
changes each frame on its own, and the frame boundaries become audible as a
discontinuity, a click, every N samples.

The usual remedy is the short-time Fourier transform (STFT): overlapping
frames, each weighted by a window, added back together. From
[`nffunction_stft_robot_ola_1024.dsp`](../tests/corpus/nffunction_stft_robot_ola_1024.dsp):

```faust
hop = N / 2;
PI = 3.14159265358979323846;
wa(n) = 0.5 - 0.5 * cos(2.0 * PI * n / N);     // periodic Hann window
win = par(n, N, *(wa(n)));

setmag(re, im) = sqrt(re * re + im * im), 0;
robot = par(k, N / 2 + 1, setmag);

process = il.interleave_hop(N, hop, win : rfft : robot : irfft);
```

- **One frame every `hop` samples** instead of every N. With hop = N/2, every
  sample belongs to two frames.
- **The window** fades each frame in and out: it is 0 at the edges and 1 in
  the middle, so the edges of a frame no longer carry weight.
- **Overlap-add**: `serializeout` adds the frames that cover the same tick.
- **COLA** (constant overlap-add): two periodic Hann windows shifted by N/2 add
  up to exactly 1 at every sample. With an identity effect, the signal comes
  out unchanged, still N − 1 samples late, once the first frames have filled.
  [`nffunction_stft_cola_1024.dsp`](../tests/corpus/nffunction_stft_cola_1024.dsp)
  checks it.

The cost is one run of `FX` every `hop` samples: twice as many runs as
`interleave` for hop = N/2. Other window and hop pairs work as long as the
shifted windows add up to a constant.

## 8. Choosing the FFT

### 8.1 One spectrum layout, two FFTs

The harness does not depend on the FFT, and neither does a spectral effect
written for the half-spectrum layout of §5.3. Two pairs of functions produce
and consume that layout:

```faust
il = library("interleave.lib");

// pure Faust, every backend: il.rfft / il.irfft, built on an.fft / an.ifft
process = il.interleave(N, il.rfft(N) : effect : il.irfft(N));

// C, through nffunction: the adapter of nffft.h (§15)
rfft  = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]),  "nffft.h", "");
irfft = nffunction((float[N]) nf_irfft1024f|nf_irfft1024d(float[N + 2]), "nffft.h", "");
process = il.interleave(N, rfft : effect : irfft);
```

The same `effect` goes in both, unchanged, and both give the same samples up
to rounding. Choose by target and size:

| | `il.rfft` / `il.irfft` | `nffunction` + C adapter (`nffft.h`) |
|---|---|---|
| written in | Faust: the butterflies of `an.fft` unrolled at compile time | C: portable radix-2, or Apple vDSP |
| needs | `analyzers.lib` on the import path | the adapter header when compiling the C/C++ output |
| backends | all | C and C++ only |
| forward AD (`fad`) | yes | no, once the FFT input depends on a seed |
| cost at N = 256 \* | 10.4 ns/sample | 4.7 ns/sample |
| cost at N = 1024 \* | 40.1 ns/sample | 4.0 ns/sample |
| suited to | small N, every backend, differentiation | large N, C/C++ targets |

\* FFT round trip inside `il.interleave` with `an.fft`, which `il.rfft` wraps,
faust-rs scalar mode, `clang -O3`, Apple M5, 2026-10-13, one machine
([`nffunction` proposal](../porting/nffunction-multiple-outputs-proposal-2026-10-08-en.md)
§10). Indicative only.

### 8.2 Why the layout of `nffunction` is the reference

`an.fft` and the C real FFT do not present the spectrum the same way: `an.fft`
gives all N bins (2N wires), the real FFT only bins 0 … N/2 (N + 2 wires).
One of the two layouts has to be the one effects are written for, and the
other FFT is adapted to it. `il.rfft`/`il.irfft` adapt `an.fft` to the
half-spectrum layout of `nffunction`, not the other way round, for one main
reason and three secondary ones.

**Only the half spectrum gives a well-defined result.** The two conversions
are not symmetric. Half to full is exact and unique: the upper bins are
mirrored and conjugated. Full to half drops the upper half, which is lossless
only if the effect kept the conjugate symmetry. With the full spectrum as the
reference, an effect that breaks the symmetry would give two different results
depending on the FFT. Measured with a mask written on the full spectrum as
`m <= 3`, without the mirror `min(m, N − m)` (N = 16, white noise, double
precision): the `an.fft` path and the half-spectrum path differ by up to
**0.61**. With the half spectrum as the reference, this cannot happen: there
is no upper half to make inconsistent.

**Nothing is lost.** `il.interleave` takes a real stream and returns a real
stream. Taking the real part after the inverse replaces every bin by its
symmetric part, (Y[k] + conj(Y[N−k])) / 2, so every effect written on the full
spectrum equals some effect on the half spectrum. For the mask above, that is
a gain of 1 at DC and 0.5 on bins 1 to 3; written that way on the half
spectrum, it matches the `an.fft` path to **4e-16**. The full spectrum adds
only the possibility of writing an inconsistent effect, and the error is
silent: here bins 1 to 3 come out 6 dB down, without a message.

The three secondary reasons:

- **Cost.** The effect runs on N/2 + 1 bins instead of N.
- **Readability.** Bin k is the frequency k · SR / N. In the full spectrum,
  the bins above N/2 are negative frequencies: a gain needs `min(m, N − m)`,
  a phase change a conjugate, two chances of a mistake.
- **The standard convention.** `numpy.fft.rfft`, FFTW (`r2c`), KissFFT
  (`kiss_fftr`) and vDSP once unpacked all give N/2 + 1 bins. A C adapter
  plugs in directly, and a result compares with numpy as it is.

The full spectrum is the right layout for *complex* signals (an analytic
signal, two real channels packed as x + i·y, I/Q data), where all N bins carry
information. That is another transform, not another presentation of the same
one; `nffunction` can declare it too (2N inputs to 2N outputs). For
`il.interleave`, real in and real out, the half spectrum is always enough.

### 8.3 Using `an.fft` directly

Without `il.rfft`, the FFT input is complex: pair each sample with a zero
imaginary part, and keep only the real parts after the inverse:

```faust
an = library("analyzers.lib");
fx(N) = par(i, N, (_, 0)) : an.fft(N) : effect : an.ifft(N) : par(i, N, (_, !));
```

The effect then sees all N bins and must keep the spectrum symmetric itself.
A real gain g(k) must satisfy g(k) = g(N − k): for a low-pass, write
`float(min(k, N - k) <= kc)`, as in
[`ondemand_fft_lowpass_016.dsp`](../tests/corpus/ondemand_fft_lowpass_016.dsp).
This is the form of the `ondemand_fft_*` examples; `il.rfft`/`il.irfft` make
the symmetry automatic.

## 9. Pitfalls

- **N** must be a compile-time constant, and a power of two for both FFTs. The
  `nffft.h` adapter provides N = 256, 1024 and 4096.
- **Multiplying two spectra is a *circular* convolution.** Without overlap and
  zero padding, the tail of a filter wraps around to the start of the frame.
  Use `interleave_hop` with a COLA window. For an exact linear convolution,
  keep the data in the first half of the frame and zeros in the second half
  (hop N/2, a window equal to 1 on wires 0 … N/2 − 1 and 0 above), with a
  kernel of at most N/2 + 1 taps.
- **The imaginary parts of DC and Nyquist are ignored** by the inverse real
  FFT. Writing a value there has no effect.
- **The latency** is N − 1 samples for every hop. For a dry/wet mix, delay the
  dry path by `@(N-1)`.
- **`nffunction` programs** compile to C or C++ source, which must then be
  compiled with the adapter header on the include path: `-I
  tests/corpus/nffunction` for the portable version, plus `-DNFFFT_USE_VDSP
  -framework Accelerate` for vDSP on macOS.

## 10. Examples

| program | what it shows |
|---|---|
| [`nffunction_fft_roundtrip_id_1024.dsp`](../tests/corpus/nffunction_fft_roundtrip_id_1024.dsp) | `rfft : irfft` round trip: wet = dry delayed by N − 1 |
| [`nffunction_fft_lowpass_1024.dsp`](../tests/corpus/nffunction_fft_lowpass_1024.dsp) | brickwall low-pass, cutoff as a slider |
| [`nffunction_stft_cola_1024.dsp`](../tests/corpus/nffunction_stft_cola_1024.dsp) | Hann window, hop N/2: the windows add up to 1 |
| [`nffunction_stft_robot_ola_1024.dsp`](../tests/corpus/nffunction_stft_robot_ola_1024.dsp) | robot voice over an STFT |
| `ondemand_fft_*_016.dsp`, `ondemand_stft_*_016.dsp` | the same programs with `an.fft` used directly (§8.3), at N = 16 |

To run an `nffunction_*` program on every backend, replace its `rfft` and
`irfft` by `il.rfft(N)` and `il.irfft(N)`: the effect does not change.

---

# Part II — Technical reference

## 11. Exact definitions

From [`libraries/interleave.lib`](../libraries/interleave.lib):

```faust
frame_clock(N)          = ((+(1) : %(N)) ~ _) == 0;
frame_clock_hop(N, hop) = ((+(1) : %(hop)) ~ _) == 0;
serialize_in(N)         = _ <: par(i, N, @(N-1-i));
serialize_out(N, H)     = (H, par(j, N, _)) : serializeout(N);

interleave(N, FX) = serialize_in(N) : od : serialize_out(N, frame_clock(N))
with { od = (frame_clock(N), par(i, N, _)) : ondemand(FX); };

interleave_hop(N, hop, FX) =
    serialize_in(N) : od : serialize_out(N, frame_clock_hop(N, hop))
with { od = (frame_clock_hop(N, hop), par(i, N, _)) : ondemand(FX); };
```

All signals are 0 for t < 0.

- **Clocks.** The counter of `frame_clock_hop(N, h)` starts from the state 0,
  so it is 1 at t = 0. The clock fires (is 1) when t ≡ h − 1 (mod h), at
  t = h − 1, 2h − 1, … `frame_clock(N)` is `frame_clock_hop(N, N)`.
- **`serialize_in(N)`** has N outputs:
  $y_i(t) = x(t - (N-1-i))$ for $0 ≤ i < N$. Lane 0 is the oldest sample,
  lane N − 1 the current one.
- **`ondemand(FX)`** with clock H advances `FX` only at ticks where H ≠ 0 and
  holds its outputs in between ([`ondemand-note-en.md`](ondemand-note-en.md)).
- **`serializeout(N)`**, with fire signal H and lanes $y_0 … y_{N-1}$, has one
  output:
  $$\mathrm{out}(t) = \sum_{j=0}^{N-1} [H(t-j) ≠ 0]\; y_j(t-j).$$
  With F the set of fire ticks, substituting τ = t − j gives the overlap-add
  form:
  $$\mathrm{out}(t) = \sum_{τ ∈ F,\; t-N < τ ≤ t} y_{t-τ}(τ).$$
  The frame of a fire at τ is laid out on ticks τ … τ + N − 1, lane 0 at the
  fire tick itself, and overlapping frames add.

**Latency.** With an identity `FX`, a fire at τ holds $y_j(τ) = x(τ-(N-1-j))$
and emits it at τ + j. The sample x(s), with s = τ − N + 1 + j, therefore comes
out at s + N − 1. With hop N, each sample is covered by exactly one frame; with
a smaller hop, by ⌈N/hop⌉ frames, and the window must make their contributions
add up to 1. The normative anchors are `interleave(N, id) = @(N−1)` and
`interleave(2, id) = mem`
([`ondemand_pipeline.rs`](../crates/compiler/tests/ondemand_pipeline.rs)).

## 12. `serialize_in`: one delay line read at N taps

`serialize_in(N)` is a single delay line of N − 1 samples read at N taps. When
the taps feed an `ondemand` block, faust-rs reads them inside the guard of the
block: the line is written once per sample, and the N reads happen once per
fire. Measured at 2.9 ns/sample for N = 256 and 3.2 ns/sample for N = 1024. It
therefore stays library code. The name `serializein` is reserved for a
primitive, in case a gather appears that the library cannot lower efficiently.

## 13. `ondemand`: the per-frame block

The body of `ondemand(FX)` is emitted in a guarded region of the sample loop,
`if (clock != 0) { … }`. Its outputs are stored in per-instance variables and
read at every tick by the consumer: these are the held values.

An `nffunction` call whose arguments vary at frame rate is placed in that
guarded region. The generated code writes the window straight into the
argument array of the call and reads the results from its result array. The
only remaining copy is the hold of the results by `ondemand` (`fPerm*`).

## 14. `serializeout`: the overlap-add ring

### 14.1 Why a primitive

Until 2026-10-13, `serialize_out` was library code:

```faust
up0(H, y)           = y * (H != 0);
serialize_out(N, H) = par(j, N, up0(H) : @(j)) :> _;
```

That is N delay lines of lengths 0 … N − 1, N(N − 1)/2 = 523,776 samples at
N = 1024, all advanced at every sample. `interleave(1024, identity)` cost
≈ 3130 ns/sample, 99 % of it in `serialize_out`; a full FFT and IFFT inside the
block added nothing measurable. Recognizing the idiom in the compiler was
rejected, because the normalizer reshapes sums and the match would break
silently. Hence the primitive `serializeout(N)`: a box with N + 1 inputs, the
fire signal first (the `ondemand` convention), and one output.

### 14.2 State and per-tick algorithm

Per instance:

- **ring** A[L] of the output type, L the smallest power of two ≥ N;
- **cursor** p, an `int` in [0, L), the ring slot of the current tick.

Both are cleared by `instanceClear`. At each tick:

```
input:  fire value h, lanes y[0 .. N-1]
if h ≠ 0:                                  # scatter: once per fire
    for j in 0 .. N-1:
        A[(p + j) & (L-1)] += y[j]
out  = A[p]                                # read: once per tick
A[p] = 0                                   # clear
p    = (p + 1) & (L-1)                     # advance
```

The ring is an agenda of the next N ticks. A fire writes its frame into the N
coming slots, adding to what earlier frames already wrote there. Each tick
reads today's slot, empties it for its next use L ticks later, and moves on.

### 14.3 Trace: N = 4, hop = 2

Frames `a`, `b`, `c` fire at t = 0, 2, 4. `^` marks the slot of the current
tick.

| t | fire | ring after the scatter | output | ring after the clear |
|---|---|---|---|---|
| 0 | `a` | `[a0^, a1, a2, a3]` | a0 | `[0, a1, a2, a3]` |
| 1 | — | `[0, a1^, a2, a3]` | a1 | `[0, 0, a2, a3]` |
| 2 | `b` | `[b2, b3, a2+b0^, a3+b1]` | a2+b0 | `[b2, b3, 0, a3+b1]` |
| 3 | — | `[b2, b3, 0, a3+b1^]` | a3+b1 | `[b2, b3, 0, 0]` |
| 4 | `c` | `[b2+c0^, b3+c1, c2, c3]` | b2+c0 | … |

At t = 2, frame `b` wraps around: b2 and b3 land in slots 0 and 1, read and
cleared at t = 0 and 1. Without the clear, t = 4 would output a0 + b2 + c0.

### 14.4 Correctness

Invariant, just after the scatter of tick t: for 0 ≤ k < N, slot
(t + k) mod L holds the sum of the contributions to out(t + k) of the fires
seen so far, and every other slot holds 0.

- The read at t returns a complete sum, because a fire at τ > t writes only
  positions ≥ τ.
- The N positions written by one fire are distinct slots, because L ≥ N.
- The only position a fire at t + 1 adds beyond the previous window is t + N.
  Every position at or before t has been cleared, so that slot holds 0 before
  the write, and no stale sum survives.

The full proof is in the
[specification](../porting/serializein-serializeout-spec-2026-10-13-en.md).

### 14.5 Order within a tick

The scatter of a fire at τ runs **before** the read of τ, since lane 0 belongs
to the output of the fire tick. The lanes are read **after** the `ondemand`
block that produces them has run at τ. Getting either order wrong shifts or
drops a frame.

### 14.6 Typing and numerical differences

- The output nature is the join of the lane natures. Integer lanes are added
  with the same wrapping addition as the library.
- The output interval is the one of the library sum,
  $\sum_j \mathrm{hull}(I_j ∪ \{0\})$, so delay sizing downstream does not
  change.

The primitive is exact in the reals. With floating-point lanes, it differs
from the library sum in three intended ways:

- **Summation order.** Overlapping frames are added in fire order. With at
  most two contributions per output (hop ≥ N/2, the usual COLA case), the
  results are identical. With three or more, the last bits can differ, within
  the rounding bound of a K-term sum.
- **Non-finite lanes.** The library multiplied an infinite held lane by 0 on
  non-fire ticks, which produced NaN. The primitive reads lanes only at fires.
- **Signed zero.** A −0 of the library sum may come out as +0.

### 14.7 Cost

O(N) additions per fire and O(1) work per tick: O(N/hop) per tick on average,
O(1) when the hop is proportional to N. `interleave(1024, identity)` went from
≈ 3130 to 6.2 ns/sample.

## 15. The real FFT adapter

### 15.1 Declaring the call: `nffunction`

```faust
rfft = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]), "nffft.h", "");
//                 └─ outputs ─┘  └─ -single ─┘ └─ -double ─┘ └inputs┘  header     library
```

- The list before the names describes the outputs, the list after them the
  inputs. `float[K]` means K consecutive scalar ports of type `float`, not an
  array-valued signal. K is a constant expression, at least 1.
- The name variant follows the precision: the first for `-single`, the second
  for `-double`. Quad and fixed point are rejected.
- The C ABI is `void name(const T* in, U* out)`. Version 1 accepts homogeneous
  lists only (all `int` or all `float` on each side).
- The call happens once per `(descriptor, arguments, clock context)`, and its
  M outputs read the result array.

The compiler infers nothing from the name. Sign convention, normalization and
spectrum layout belong to the adapter.

### 15.2 The contract of `nffft.h`

[`nffft.h`](../tests/corpus/nffunction/nffft.h) defines, for N ∈ {256, 1024,
4096} and both precisions (`f`, `d`):

- **`nf_rfft<N>`**: N real inputs to N + 2 outputs,
  $$X[k] = \sum_{n=0}^{N-1} x[n]\, e^{-2i\pi kn/N}, \qquad
  \texttt{out}[2k] = \mathrm{Re}\,X[k],\;
  \texttt{out}[2k+1] = \mathrm{Im}\,X[k], \qquad 0 ≤ k ≤ N/2.$$
  Unscaled. `out[1]` and `out[N+1]` are 0 for real input.
- **`nf_irfft<N>`**: N + 2 inputs in the same layout to N real outputs. It
  rebuilds the upper half as $X[N-k] = \overline{X[k]}$ for 1 ≤ k < N/2, then
  computes
  $$x[n] = \frac{1}{N}\,\mathrm{Re}\sum_{k=0}^{N-1} X[k]\, e^{+2i\pi kn/N}.$$
  An imaginary part on DC or Nyquist only contributes to the imaginary part of
  the result, which is discarded, so `in[1]` and `in[N+1]` are ignored.
  `nf_irfft(nf_rfft(x)) = x` up to rounding.

Two implementations:

- **Portable** (default): an iterative radix-2 complex FFT computed in double
  precision for both variants.
- **vDSP** (`-DNFFFT_USE_VDSP`, single precision, macOS, link with
  `-framework Accelerate`). vDSP's native real format is packed: DC in the real
  part of slot 0, Nyquist in its imaginary part, the forward result scaled by
  2. The adapter unpacks it to the layout above and scales by 0.5; the inverse
  packs it back and scales by 1/N. The vDSP plans are created on first use and
  shared by every instance: in version 1, the lifetime of an FFT plan is the
  adapter's business.

To use another FFT library (FFTW, KissFFT, …), write an adapter with the same
contract, or adapt the Faust code to its layout.

### 15.3 `an.fft` conventions, for comparison

- `an.fft(N)`: N complex inputs as interleaved `(re, im)` pairs to N complex
  bins, interleaved the same way, unscaled. `an.ifft(N)` applies the 1/N
  scaling, so `an.fft(N) : an.ifft(N)` is the identity.
- `serialize_in(N) : par(i, N, (_, 0))` is `an.rtocv_chrono(N)`: chronological
  order, hence the standard DFT. `an.rtocv` puts the newest sample first and
  gives the DFT of the time-reversed window; do not mix it with
  `serialize_in`.

### 15.4 `il.rfft` and `il.irfft`

The pure Faust pair of [`interleave.lib`](../libraries/interleave.lib) gives
`an.fft` the contract of `nffft.h` (§15.2):

```faust
rfft(N) = par(i, N, (_, 0)) : an.fft(N) : an.c_select_pos_freqs(N)
with { an = library("analyzers.lib"); };

irfft(N) = full : an.ifft(N) : par(i, N, (_, !))
with {
    an = library("analyzers.lib");
    k(m) = min(m, N - m);
    full = route(N + 2, 2 * N, par(m, N, (2 * k(m) + 1, 2 * m + 1, 2 * k(m) + 2, 2 * m + 2)))
         : par(m, N, (_, *(1 - 2 * (m > N / 2))));
};
```

- `rfft` makes the frame complex, runs the full FFT and keeps bins 0 … N/2.
- `irfft` rebuilds the full spectrum: full bin m reads half bin min(m, N − m),
  its imaginary part negated above N/2. The `route` is wiring only; what is
  left at run time is N/2 − 1 negations per frame. The imaginary parts of DC
  and Nyquist reach `an.ifft` but only feed the imaginary part of the result,
  which is dropped, so they are ignored, as by `nf_irfft`.
- `analyzers.lib` is imported in the `with` scope of each function: a program
  that uses only the rest of `interleave.lib` never reads it.

[`interleave_rfft.rs`](../crates/compiler/tests/interleave_rfft.rs) checks the
layout against a direct DFT, the rebuilding of an arbitrary half spectrum
(non-zero imaginary parts on DC and Nyquist included), the round trip, a
phase rotation that must give a circular delay (a gain cannot reveal a
missing conjugate, a rotation does), `interleave(N, rfft : irfft) = @(N−1)`,
and that `interleave` alone never reads `analyzers.lib`. The tests run with a
test-local `analyzers.lib` (a direct DFT with the conventions of §15.3), so
they need no installed Faust. Over the real `analyzers.lib`, the same
programs agree with hand-written full-spectrum references to 1e-15.

## 16. Support matrix

| | `serialize_in` | `serializeout` | `nffunction` |
|---|---|---|---|
| backends | all | all: lowered to ordinary FIR (a table, loads, stores, a guarded block); the tests run on the interpreter | C and C++ only (`FRS-EXEC-NFFUNCTION-BACKEND`, `FRS-CGEN-RUST-0003`) |
| vector mode | yes | scalar fallback (`FRS-VEC-FALLBACK-SERIALIZEOUT`) | scalar fallback (`FRS-VEC-FALLBACK-NFFUNCTION`) |
| `fad` | yes | yes: the node applied to the lane tangents | exact zero tangent when no argument depends on a seed, rejected otherwise (`FRS-PROP-0001`) |
| `rad` | yes | rejected (`FRS-PROP-0001`): its adjoint reads the output adjoint ahead | rejected (`FRS-PROP-0001`) |
| Faust C++ | needs `ondemand` (unknown) | unknown keyword | unknown keyword |

In vector mode, a fallback compiles the program through the scalar path and
reports the reason. `il.rfft`/`il.irfft` are ordinary Faust (`an.fft`, a
`route`, products): they have no restriction of their own.

## 17. Costs

| stage | how often | work |
|---|---|---|
| `serialize_in` | every sample | O(1) write, N reads per fire |
| window + FFT + effect + IFFT | once per hop | O(N log N) |
| `serializeout` scatter | once per hop | N additions |
| `serializeout` read | every sample | O(1) |

On average, about (N log N)/hop operations per sample.

| measurement (faust-rs scalar, `clang -O3`, Apple M5, 2026-10-13) | N = 256 | N = 1024 |
|---|---:|---:|
| `serialize_in` into `ondemand` | 2.9 | 3.2 |
| `interleave(N, identity)`, library `serialize_out` | — | ≈ 3130 |
| `interleave(N, identity)`, `serializeout` | — | 6.2 |
| FFT + IFFT in `interleave`, `an.fft` | 10.4 | 40.1 |
| FFT + IFFT in `interleave`, `nffunction` (vDSP) | 4.7 | 4.0 |

Values in ns/sample, one machine, indicative only.

## 18. References

- [`libraries/interleave.lib`](../libraries/interleave.lib): the harness.
- [`serializein-serializeout-spec-2026-10-13-en.md`](../porting/serializein-serializeout-spec-2026-10-13-en.md):
  specification of `serializeout`, proof, decisions, measurements.
- [`interleave-spectral-primitive-2026-07-07-en.md`](../porting/interleave-spectral-primitive-2026-07-07-en.md):
  the phase convention of `interleave`.
- [`nffunction-multiple-outputs-proposal-2026-10-08-en.md`](../porting/nffunction-multiple-outputs-proposal-2026-10-08-en.md):
  `nffunction`, syntax, ABI, version 1.
- [`ondemand-note-en.md`](ondemand-note-en.md): clock domains.
- [`ondemand-fft-spectral-comparison-en.md`](ondemand-fft-spectral-comparison-en.md):
  the pure Faust FFT compared with other spectral environments.
- Tests: [`serializeout.rs`](../crates/compiler/tests/serializeout.rs),
  [`ondemand_pipeline.rs`](../crates/compiler/tests/ondemand_pipeline.rs),
  [`nffunction.rs`](../crates/compiler/tests/nffunction.rs),
  [`interleave_rfft.rs`](../crates/compiler/tests/interleave_rfft.rs).
