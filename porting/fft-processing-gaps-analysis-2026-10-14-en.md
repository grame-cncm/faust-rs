---
title: "Frame-based FFT processing in faust-rs: nine missing pieces"
date: 2026-10-14
---

# Frame-based FFT processing in faust-rs: nine missing pieces

Date: 2026-10-14

Status: **analysis and plan; nothing in it is implemented.** French version:
[fft-processing-gaps-analysis-2026-10-14-fr.md](fft-processing-gaps-analysis-2026-10-14-fr.md)
(same content; keep both in sync).

This note reviews what is missing for FFT processing in faust-rs to be usable
beyond demonstrations, now that the frame harness, the FFT pair and the
spectral tools exist. It lists nine gaps, with the evidence for each (a
measurement or the code), the impact, the options, and the deliverables with
their pass criteria. It ends with a proposed order.

## 1. Baseline

What exists on branch `serializeout-spec` (2026-10-14):

| Piece | Where | State |
|---|---|---|
| Frame harness `serialize_in` → `ondemand` → `serialize_out` | `libraries/interleave.lib` | latency N − 1, every backend; `serialize_out` is the `serializeout` primitive since `fcfec6fe` (3133 → 6.2 ns/sample at N = 1024) |
| Real FFT pair in the half-spectrum layout | `libraries/spectral.lib` (`sp.rfft`, `sp.irfft`) | pure Faust over `an.fft`/`an.ifft` |
| External FFT | `nffunction` (`6c21b9c0`), adapter `tests/corpus/nffunction/nffft.h` | C and C++ backends only |
| Polar form, STFT | `sp.polar`, `sp.cart`, `sp.topolar`, `sp.tocart`, `sp.polarfx`, `sp.stft`, `sp.stft2` | Hann/Hann, hop N/4 |
| Examples | `tests/corpus/spectral_*_1024.dsp`, `nffunction_*_1024.dsp`, `ondemand_fft_*`, `ondemand_stft_*` | six polar effects measured |
| Guide | [`docs/interleave-fft-guide-en.md`](../docs/interleave-fft-guide-en.md) | model, layout, effects, reference |

The measurements below were taken on that branch with `faustprobe` (release,
`--double` unless noted), Apple M5, one machine. They are indicative.

## 2. The nine gaps

### 2.1 The CPU burst at each frame (real-time blocker)

**Finding.** The whole work of a frame (window, FFT, effect, inverse FFT,
window) runs in the guarded block of one sample tick: nothing of it happens
on the other `hop − 1` ticks. Measured on `spectral_freeze_1024.dsp`
(N = 1024, hop 256, blocks of 64 frames, 48 kHz): **77 times faster than
real time on average, but the block holding a frame's FFT uses 59 % of its
real-time budget**.

**Impact.** The average says "cheap", the worst block says "one more instance,
N = 2048, or a 32-frame block, and the audio drops out". An audio host runs
on the worst block, not on the average. This is the gap that separates the
current tools from live use.

**Options.**

1. *Library-level stage spreading.* Split the transform into its log₂ N
   butterfly stages and run each in its own `ondemand` block, fired on
   successive ticks after the frame tick (clocks with phases `hop − 1`,
   `hop`, `hop + 1`, …). Each stage reads the held outputs of the previous
   one. The effect and the inverse FFT are spread the same way. Cost: the
   latency grows by the number of stages (about 2·log₂ N + 1 ticks), and
   every stage boundary holds N complex values. It needs no compiler change,
   but only the pure Faust FFT can be split this way, not an `nffunction`
   call.
2. *Bin slicing of the effect.* Run the effect on a slice of the bins per
   tick. It only helps when the effect dominates (polar conversions at large
   N), not the FFT.
3. *Compiler-level deadline spreading.* Let the scheduler spread an
   `ondemand` body over the ticks up to its next fire when its outputs are
   consumed with a known delay. Generic, works for `nffunction` too only if
   the call itself is split, and it is a scheduling change: it falls under
   the producer/checker methodology
   ([`lean-rust-certified-porting-plan-2026-07-11-en.md`](lean-rust-certified-porting-plan-2026-07-11-en.md)).
4. *Outside the synchronous model.* Hand the frame to another thread (the
   usual approach of plug-in hosts). Out of scope for the generated code
   itself; noted for completeness.

**Deliverables and pass criteria.** A plan document first (stage clocks,
latency budget, holds), then option 1 as `sp.stft` variant:

- worst 64-frame block at most twice the mean block cost, on
  `spectral_freeze_1024.dsp` at N = 1024 (measured with `faustprobe --time`);
- output identical to the current `sp.stft` delayed by the documented extra
  latency (bit for bit in double precision);
- the extra latency stated in the library documentation and the guide.

### 2.2 The FFT is not interchangeable inside `sp.stft`

**Finding.** `sp.stft` and `sp.stft2` call `sp.rfft`/`sp.irfft`, the pure
Faust pair. Using the C FFT of `nffunction` means rewriting the whole chain
(windows, hop, scaling) by hand.

**Impact.** The point of the common half-spectrum layout, one effect for both
FFTs, stops at the STFT wrapper.

**Option.** `stft_with(N, RFFT, IRFFT, FX)` and `stft2_with(...)`, the FFT pair
as parameters; `stft(N, FX) = stft_with(N, rfft(N), irfft(N), FX)`.

**Status (2026-10-15): done.** `spectral.lib` 0.2.0 has both, with `stft` and
`stft2` defined on them. `spectral_lib.rs` runs the phase-vocoder shift and a
cross-synthesis through `stft_with`/`stft2_with` over a direct-sum FFT pair
written in the test and finds `stft`/`stft2`'s output within 1e-4 (a sign
error in that pair's inverse fails it). The new
`tests/corpus/nffunction_stft_freqshift_1024.dsp` runs the same shift over
the C FFT; `nffunction.rs` builds it in C++ (portable and vDSP) and finds
more than 95 % of the power at f + s, less than 1 % at f − s (a whole-bin
shift fails it). Not done: a numeric comparison of the C++ build with the
pure Faust `stft`, which would need `analyzers.lib` in the test (the property
check replaces it).

**Deliverables and pass criteria.** The two functions in `spectral.lib`, with
documentation and tests in the library format (`library_docs.rs`); `stft`
unchanged bit for bit; one `nffunction` example on `stft_with`, built in C++
(`nffunction.rs`), within 1e-5 of the pure Faust `stft`. Small: a few hours.

### 2.3 `nffunction` is narrow

**Finding** (registry entry DIFF-SRC-006 and the version-1 section of
[`nffunction-multiple-outputs-proposal-2026-10-08-en.md`](nffunction-multiple-outputs-proposal-2026-10-08-en.md)):

- only the C and C++ backends emit it; the interpreter, Cranelift, Rust,
  WebAssembly and Julia reject it. **`faustprobe` (Cranelift) cannot run an
  `nffunction` program**, so the measurement tool of the project does not
  reach the fast FFT path;
- vector mode falls back to scalar; FAD keeps the exact zero tangent only when
  no argument depends on a seed, RAD rejects it;
- no lifecycle hook: in `nffft.h` the vDSP plans are created lazily on first
  call (`static vDSP_DFT_Setup setup = 0; if (!setup) ...`), which is a data
  race if two instances make their first call concurrently, and never freed;
- the adapter header lives in `tests/corpus/nffunction/`, for N ∈ {256, 1024,
  4096} only: there is no shipped header, and no FFTW or KissFFT variant;
- homogeneous lists only (all `int` or all `float` on each side).

**Impact.** The fast FFT exists for C/C++ builds only, cannot be measured with
the project's own tool, and its adapter is not production-grade.

**Options.** (a) Interpreter and Cranelift support: the call must reach a
native symbol (Cranelift can link one; the interpreter needs a registry of
callable functions). (b) A shipped adapter (location to decide: `libraries/`
or an architecture directory) for any power of two, with portable, vDSP,
FFTW and KissFFT back ends and an explicit initialization (a `classInit`-time
hook, the lifecycle extension of §4.3 of the proposal). (c) FAD through the
call, given a user-supplied derivative (the FFT is linear: its tangent is the
FFT of the tangent).

**Deliverables and pass criteria.** Per option, a design note first (it
touches the external C ABI and the lifecycle contract, both of which
`AGENTS.md` §12 reserves for a decision with the user). For (a):
`faustprobe` runs `nffunction_fft_roundtrip_id_1024.dsp` with the output of
the C++ build within 1e-6. For (b): a thread-safety test (two instances
initialized concurrently under ThreadSanitizer).

### 2.4 The pure Faust real FFT computes a complex FFT

**Finding.** `sp.rfft(N) = par(i, N, (_, 0)) : an.fft(N) : an.c_select_pos_freqs(N)`:
a complex FFT of size N on a signal whose imaginary part is zero, then half of
the bins discarded. Measured with `an.fft` at N = 1024: 40.1 ns/sample for an
FFT round trip in `interleave`, against 4.0 for the C FFT; the six
`spectral_*_1024` examples compile in 9 to 23 s.

**Impact.** About half of the arithmetic, and of the compile time, is spent on
zeros and on bins that are thrown away. The faustlibraries revision matters
too (measured 2026-10-15, 2.7): the CI-pinned `ecf2fdc2` builds
`an.c_bit_reverse_shuffle` from `<:` and `ba.cselector`, quadratic in N,
where recent revisions use a `route`; at N = 256 the front-end cost of
`spectral_freeze_256.dsp` is about 20 % higher with the older one. How much the compiler already folds
(multiplications by the zero imaginary inputs) is not measured.

**Option.** The standard real-FFT algorithm: pack the frame as N/2 complex
values `z[n] = x[2n] + i·x[2n+1]`, run a complex FFT of size N/2, then
separate:
`X[k] = (Z[k] + conj Z[N/2−k])/2 − (i/2)·e^{−2iπk/N}·(Z[k] − conj Z[N/2−k])`
for k = 0 … N/2, and the converse for the inverse. Both in `spectral.lib`,
over `an.fft(N/2)`.

**Deliverables and pass criteria.** First measure the folding (operation count
of the generated code for the current `sp.rfft`). Then the new pair: outputs
within 1e-12 of the current one in double precision (the
`spectral_lib.rs` tests unchanged), and at N = 1024 at least 1.6× faster at
run time and at compile time, measured. A `compile-budget-check` case (2.7)
guards the result.

### 2.5 No fast convolution

**Finding.** Convolution with a long impulse response (reverberation, cabinet
simulation) is the first use of the FFT in audio, and there is no helper. The
fixtures `ondemand_fft_fastconv_016/032.dsp` multiply the spectrum of
contiguous frames by a fixed kernel spectrum: a **circular** convolution per
frame, as their header says, not the linear convolution of the stream.

**Impact.** Users must design overlap-add with zero padding themselves, and a
long response (seconds of reverberation) needs partitioning, which is a
substantial design.

**Options.**

1. *Block convolution (overlap-add).* Frames of L new samples zero-padded to
   N = 2L, hop L, a kernel of at most L + 1 taps whose spectrum is a
   compile-time constant; it is expressible today with `interleave_hop` and a
   window that zeroes the second half of the frame (guide §9).
2. *Uniformly partitioned convolution.* The response cut into P blocks of L
   samples; a frequency-domain delay line of the last P input spectra, held
   in the frame domain (`x'`, `x''`, … or a `rwtable` per bin), and a complex
   multiply-accumulate per bin per frame. The partition spectra are constants
   when the response is written in the program; from a `soundfile` they would
   be computed once, in `instanceConstants`, which needs checking.
3. *Non-uniform partitions* for a latency below the block size (later).

**Deliverables and pass criteria.** `sp.fconv(L, h)` (option 1) then
`sp.pconv(L, P, h)` (option 2): output equal to the direct convolution
(`par`/`@` sum, or `fi.fir`) within 1e-6 relative, for a 4096-tap response at
L = 256; cost per sample measured against the direct form; the latency stated.

### 2.6 The tools are rigid

**Finding.**

- one window (periodic Hann); `sp.stft` fixes the hop at N/4 and the scaling
  at 2/3, which are right only for Hann at analysis and synthesis;
- `sp.stft2` takes two streams; three or more (a mixer, a multi-band
  cross-synthesis) need new code;
- nothing for **analysis only**: frame features (spectral centroid, flux,
  roll-off, per-band energy) towards a bargraph or a control, without a
  resynthesis; the mechanism exists (`fft_framed`,
  `crates/compiler/tests/interleave_fft.rs`), the library function does not;
- time-stretching is out of the synchronous model (one sample in, one out);
  the `ondemand_stft_pv_*` headers say so. Only a constant-rate product
  (frequency shift, pitch shift by bin remapping) is reachable.

**Options.** A window family (Hann, square-root Hann, Hamming, Blackman,
Kaiser) and `stft_win(N, HOP, WA, WS, FX)` whose output scaling is computed at
compile time from Σ wa·ws over the shifted copies, with the library checking
that the sum is constant (COLA) and rejecting the pair otherwise; `stftn(K,
N, FX)` for K streams; `sp.analyze(N, HOP, F)` returning frame-rate values
held between frames; a phase-vocoder pitch shift by bin remapping.

**Deliverables and pass criteria.** Each function in the library format with
its Test entry; `stft_win` with Hann/Hann at N/4 identical to `stft`; the
COLA check rejecting a non-COLA pair at compile time; an `analyze` example
whose centroid matches numpy within 1e-6 on a known signal.

### 2.7 The quality gates do not see spectral processing

**Finding.**

- `compile-budget-check` has no FFT case. Its baskets
  (`tests/compile-budget/release-baseline.json`) are `APF`, `karplus`,
  `cubic_distortion`, `spectral_level`, `reverb_designer` (codegen) and
  `ja_smoothed_parameter`, `bells`, `parametric_eq`, `reverb_designer`,
  `spectral_level`, `vcf_wah_pedals`, `virtual_analog_oscillators`,
  `dx7_alg5` (front end); `spectral_level` is a filter bank, not an FFT. The
  N = 1024 programs compile in 9 to 23 s: a 2× regression there would be
  invisible, as the 2026-07-30 provenance regression was until a user found
  it.
- No `interleave.lib`/`spectral.lib` program is in `tests/impulse-tests`: the
  examples are checked on the interpreter only. The impulse-tests oracle is
  the C++ compiler, which knows neither `ondemand` nor `serializeout`, so
  these programs need Rust-only references.
- The library tests run at N = 32 over a direct-DFT stand-in for
  `analyzers.lib` (tests may not depend on an installed Faust). The real
  `an.fft` path was checked by hand with `faustprobe` only.

**Status (2026-10-15): done**, with one estimate to replace.

- `compile-budget-check`: a `spectral_freeze` case in both baskets and in
  `REQUIRED_*_CASES`, on `tests/impulse-tests/dsp-spectral/spectral_freeze_256.dsp`
  (STFT, polar phase-vocoder freeze, N = 256, over `an.fft`). Its units are
  an **estimate**: the gate cannot normalize on the author's Mac
  (calibration under its floor), so the case was measured there with the
  CI-pinned faustlibraries `ecf2fdc2` in a scratch copy with the floor
  lowered (front end 463, codegen 445, median of three) and divided by the
  median local/CI ratio of the comparable recorded cases (0.61, range
  0.56–0.65): 759 front-end units, 730 codegen units in both modes (vector
  falls back to scalar). A check run on the scratch copy passes (442 units,
  ceiling 1063). Replace them with the CI-observed values of the first run.
- Measuring with the pinned libraries mattered: that revision builds
  `an.c_bit_reverse_shuffle` with `<:` and `ba.cselector`, quadratic in N,
  where the installed one uses a `route`. With the newer version the same
  case measures about 380 local units instead of 463 (see 2.4).
- impulse-tests: a spectral lane, `dsp-spectral/` with nine programs (the
  six `spectral_*` effects at N = 256, the `stft` identity, the `rfft`
  round trip, the phase-vocoder shift at N = 16), each generating its own
  test signal (two sines, on and between bins, noise, plus the impulse).
  The reference comes from the faust-rs interpreter (`Make.ref-rad`, reused
  with `dspdir=dsp-spectral`); `make all-spectral` compares cpp, c, rust,
  julia, wasm, assemblyscript and cranelift, plus cranelift at
  `--opt-level 0` and `3` against the opt-level-0 interpreter reference (the
  `AGENTS.md` optimization parity). All nine programs match on all nine
  lanes at the default 2e-6; a reference sample moved by 0.001 fails the
  lane. The references are generated and gitignored, like `reference-rad/`.
- The real `an.fft` path: covered at compile time in CI by the budget case
  (pinned libraries), and at run time by the spectral lane and by
  `faustprobe`, both local, with the real libraries. The cargo tests keep
  the direct-DFT stand-in, which the rule on installed Faust requires; a
  radix-2 stand-in would add little over the lane.

**Deliverables and pass criteria.** A codegen and a front-end case in the
compile-budget baskets (a `spectral_*` program at N = 256 or 1024, chosen for a
calibration-unit cost the gate can resolve); the `spectral_*` examples in the
impulse-tests harness on every backend that supports `serializeout`, with
Rust references and the `opt_level` 0/max parity check `AGENTS.md` asks for;
a decision, recorded, on how the real `an.fft` path is covered in CI (for
instance a radix-2 FFT written in the test-local stand-in, closer to
`an.fft` than the direct DFT).

### 2.8 Reverse-mode differentiation stops at the frame boundary

**Finding.** `rad` cannot cross an `ondemand` boundary at all. Measured with a
minimal program, `rad((clk, _) : ondemand(*(g)), (g))`:
`FRS-PROP-0001 rad cannot differentiate signal node … (clocked sequencing)`,
"reverse mode across a clock boundary requires the clock-aware tape (roadmap
P8)". `serializeout` and `nffunction` reject RAD as well (DIFF-SRC-005, -006).
What works: `rad` entirely inside one domain (the per-frame spectral loss of
`tests/corpus/ddsp_rad_harmonic_spectral_frame.dsp`), and `fad` across the
boundary (FAD Phase B, `serializeout` included), except through an
`nffunction` whose input depends on a seed.

**Impact.** Fitting many parameters that act at audio rate through an STFT
(a differentiable spectral loss on a resynthesized signal, the DDSP use) has
no reverse-mode path; forward mode costs one tangent per parameter.

**Options.** The roadmap already has them
([`ondemand-vec-fad-interleave-synthesis-2026-07-07-en.md`](ondemand-vec-fad-interleave-synthesis-2026-07-07-en.md)
P8/P9): the general clock-aware tape (P8), or first the LPTV transpose of the
constant-hop STFT (P9), which covers `sp.stft` because its clock is periodic
and independent of the seeds. The adjoint of `serializeout` is a gather
(DIFF-SRC-005).

**Deliverables and pass criteria.** Owned by P8/P9; for this stream: a `rad`
gradient of a gain through `sp.stft` equal to the `fad` one within 1e-9 and
passing `faustprobe --fd-check`; an STFT-loss example.

### 2.9 Full-spectrum fixtures that break the conjugate symmetry

**Finding.** `tests/corpus/ondemand_stft_pv_freqshift_016.dsp` applies a
phase-vocoder frequency shift to the N bins of `an.fft`, bins above N/2
included, as if they were positive frequencies. This is the ambiguous case of
the guide (§8.2): taking the real part after the inverse replaces each bin by
its symmetric part, and the shift becomes an amplitude modulation. Its header
calls it a "single-sideband frequency shift". Measured:

| Program (sine in) | Power around f − s | around f | around f + s |
|---|---:|---:|---:|
| the fixture, N = 16, 4 kHz in, s = 1 kHz, 16 kHz rate | 50 % | 0 % | 50 % |
| same effect on the full spectrum, N = 256, Hann/Hann hop N/4, 3 kHz in, s = 50 Hz | 50 % | 0 % | 50 % |
| same effect on the half spectrum (`sp.polarfx`), same settings | 0 % | 0 % | **100 %** |

So the fixture is a **ring modulator**, not a frequency shifter. Its check,
"DC input → pure tone at the shift frequency", cannot tell the two apart
(at DC, both give a tone at s). A second issue hides behind it: its shift is
one full bin (SR/16 at N = 16), which a phase vocoder cannot produce by phase
alone; the half-spectrum version of the fixture at that setting is also
50/50. `ondemand_stft_pv_identity_016.dsp` happens to be correct: the
measured advance of a mirrored bin is the opposite of its partner's modulo
2π, so the full spectrum stays symmetric. The `robot` fixtures are correct
too (real, symmetric).

**Status (2026-10-15): fixed.** The fixture now runs on `sp.stft` and
`sp.polarfx` with a shift of an eighth of a bin: a 4000 Hz sine at 16 kHz comes
out at 4125 Hz with 100.00 % of the power, and a 3700 Hz sine, between bins,
at 3825 Hz. `spectral_lib.rs`
(`the_pv_freqshift_fixture_shifts_single_sideband`) checks it and measures
the full-spectrum version as a ring modulator; a whole-bin shift fails it.
The review of the other fixtures stays open.

**Deliverables and pass criteria.** Rewrite the fixture on `sp.polarfx` (half
spectrum) with a shift below the bin spacing, and fix its header; a test that
tells a frequency shift from a ring modulation (less than 1 % of the power
around f − s, more than 95 % around f + s); a review of the other
`ondemand_*` fixtures for per-bin operations that are not symmetric; a journal
entry. No compatibility registry entry (corpus fixtures only).

## 3. Proposed order

| Order | Gap | Why first | Size |
|---|---|---|---|
| 1 | 2.9 ring-modulator fixture | a wrong claim in the corpus; small, isolated | S |
| 2 | 2.2 `stft_with` | small, unblocks the C FFT in every STFT effect | S |
| 3 | 2.7 budget case and impulse-tests | guards everything after it; cheap before the large changes | S–M |
| 4 | 2.1 CPU burst | the real-time blocker; plan document first | M–L |
| 5 | 2.4 real FFT of size N/2 | halves run and compile time of the pure Faust path; measured first | M |
| 6 | 2.5 fast convolution, then partitioned | the main FFT use in audio | M, then L |
| 7 | 2.6 windows, `stft_win`, `analyze`, `stftn` | breadth, each piece independent | M |
| 8 | 2.3 `nffunction` (interpreter/Cranelift, shipped adapter, lifecycle) | needs ABI and lifecycle decisions with the user | L |
| 9 | 2.8 RAD across the frame boundary | owned by the P8/P9 roadmap | L |

Dependencies: 2.2 before 2.1 (the spread STFT reuses `stft_with`); 2.7 before
2.1, 2.4 and 2.5 (they change cost, the gate must see it); 2.4 before 2.5 if
the convolution uses the pure Faust FFT.

## 4. Method

Each gap follows the project's phase methodology: a plan with deliverables and
pass criteria before the code, tests in the touched crate and in the library
`#### Test` entries first, a mutation that the new checks reject, the guide
and the journal updated in the same change. Gap 2.1 option 3 (compiler-level
spreading) is a scheduling change and would take the producer/independent
checker route; option 1 (library-level) does not.

## 5. References

- [`docs/interleave-fft-guide-en.md`](../docs/interleave-fft-guide-en.md):
  the frame model, the spectrum layout, the reference of both libraries.
- [`serializein-serializeout-spec-2026-10-13-en.md`](serializein-serializeout-spec-2026-10-13-en.md):
  `serializeout`, its cost and its AD rules.
- [`nffunction-multiple-outputs-proposal-2026-10-08-en.md`](nffunction-multiple-outputs-proposal-2026-10-08-en.md):
  `nffunction`, ABI, lifecycle, version 1 limits.
- [`ondemand-vec-fad-interleave-synthesis-2026-07-07-en.md`](ondemand-vec-fad-interleave-synthesis-2026-07-07-en.md):
  clock domains × AD × vector mode, P8/P9.
- [`faust-rs-vs-faust-cpp-differences-en.md`](faust-rs-vs-faust-cpp-differences-en.md):
  DIFF-SRC-005, DIFF-SRC-006.
- [`compile-time-provenance-regression-analysis-and-plan-2026-07-30-en.md`](compile-time-provenance-regression-analysis-and-plan-2026-07-30-en.md):
  why compile cost needs a gate.
