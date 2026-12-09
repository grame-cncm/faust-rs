# `faustprobe`: ITU-R BS.1770 loudness. Analysis and plan

Date: 2026-12-09

## Scope

The seven Rumori applications (Faust PWAs played on phones in schools) were
level-normalized on 2026-12-09 from measurements made by
`rumori/tools/loudness.py` (branch `loudness` of the Rumori repository). That
script renders each application with
`faustprobe --double --sr 48000 --out x.npy ...`, then computes in numpy and
scipy:

- the integrated loudness of ITU-R BS.1770 (K-weighting from the biquads
  published for 48 kHz, 400 ms blocks with 75 % overlap, absolute gate
  -70 LUFS, relative gate -10 LU), **on output 0 only**;
- the largest momentary loudness (400 ms block), on the 100 ms block grid;
- the same integrated loudness after a 4th-order 400 Hz Butterworth high-pass
  (`scipy.signal.butter`), an approximation of a phone loudspeaker;
- the sample peak in dBFS.

The question is whether `faustprobe` should measure loudness itself, so that a
study like this one needs no numpy post-processing. This document is the
analysis and the plan. Every claim about the tool as it was before was read
from `main-dev` at `ef75a1a2`. **Status: L1–L4 implemented on 2026-12-09
(§8), with the decisions of §7 as recommended.**

## 1. Where it fits

### 1.1 `--describe`, not `--reduce`

`--reduce R` gives one number **per output** (`rms_out0`, `peak_out1`, ...).
BS.1770 loudness is a **program** measure: each channel is filtered and its
mean square taken, then the channels are summed with weights before the
logarithm. One number per output would be the wrong quantity for a stereo
program (it is the loudness of each channel played alone).

`--describe LIST` gives program-level numbers, and already has everything a
loudness study needs:

- it reads the window after `--skip`, which is Rumori's "measure after the
  start-up second";
- it works for a single render (`# describe` line), a sweep (`--sweep`), a
  list of points (`--points`), polyphony (`--nvoices`), and JSON (`describe`
  object, non-finite values `null`);
- it is checked before any render (`probe::describe::check`), and a value that
  does not exist is `NaN`/`-inf` with a `# note:` saying why, never a floored
  number.

**Recommendation:** new descriptors of `--describe`; no `--reduce lufs`.

### 1.2 The name conflict

`--describe loudness` exists: the loudest 10 ms envelope frame of the **mid**
(the mean of the outputs), `10 log10(e_peak)` dBFS, unweighted. It is the
descriptor of the `faust-elements` sound atlas and reproduces the atlas's 671
stored values (guide §7). Renaming it would break that reproduction and every
script that calls it.

**Recommendation:** keep `loudness` unchanged, and say in its guide row that it
is not BS.1770 loudness. The new names carry the unit, so the two cannot be
confused:

| Descriptor | Quantity | Unit |
|---|---|---|
| `lufs` | integrated loudness, gated (BS.1770 / EBU "I") | LUFS |
| `lufs-momentary` | largest momentary loudness, 400 ms (EBU "max M") | LUFS |
| `lufs-short` | largest short-term loudness, 3 s (EBU "max S") | LUFS |
| `lra` | loudness range (EBU Tech 3342 "LRA") | LU |
| `sample-peak` | largest sample magnitude over every output | dBFS |
| `true-peak` | largest 4x-oversampled magnitude over every output (BS.1770 Annex 2) | dBTP |

None takes a parameter in the first version. `sample-peak` is needed because a
`--describe` sweep drops the per-output `peak/rms/dc` columns (they are printed
only when there is neither a reduction nor a descriptor:
`measure.rs`, `Measures::header`); `--reduce peak` gives a linear peak per
output, not a dBFS program peak.

## 2. Definitions

These go, word for word, into the module documentation, the `--help` text and
the guide. `n` is the number of samples of the window, `sr` the sample rate,
`x_i` output `i`.

### 2.1 K-weighting, at any sample rate

Each output is filtered by two biquads in cascade, from zero state at the
**first sample of the window**: the meter is reset at the start of the
measurement, as Tech 3341 requires ("the loudness meter shall be reset before
each measurement"), and as Rumori's script does (`x[skip:]` then `lfilter`).

The coefficients are derived from the analog parameters by the bilinear
transform with frequency pre-warping, with the constants of libebur128 (MIT),
which are fitted so that the 48 kHz result is the published one:

```
stage 1, high shelf:
  f0 = 1681.974450955533   G = 3.999843853973347 dB   Q = 0.7071752369554196
  K = tan(pi f0 / sr)   Vh = 10^(G/20)   Vb = Vh^0.4996667741545416
  a0 = 1 + K/Q + K^2
  b = [(Vh + Vb K/Q + K^2)/a0, 2(K^2 - Vh)/a0, (Vh - Vb K/Q + K^2)/a0]
  a = [1, 2(K^2 - 1)/a0, (1 - K/Q + K^2)/a0]
stage 2, high-pass:
  f0 = 38.13547087602444   Q = 0.5003270373238773   K = tan(pi f0 / sr)
  b = [1, -2, 1]
  a = [1, 2(K^2 - 1)/(1 + K/Q + K^2), (1 - K/Q + K^2)/(1 + K/Q + K^2)]
```

Checked on 2026-12-09 (Python, scratch): at 48 kHz these give the seven
published BS.1770 coefficients to within `8.9e-16`. pyloudnorm's rounded
parameters (about 1500 Hz, 4 dB, Q 0.707; 38 Hz, Q 0.5) are an approximation
of the same curve and are not used.

The 1 kHz gain of the cascade, which sets the reading of the conformance
sines, drifts a little with the rate because the bilinear transform warps the
shelf: `-0.691 dB + gain(1 kHz)` is `+0.0067` dB at 48 kHz, `+0.0095` at
44.1 kHz, `-0.0106` at 96 kHz, `+0.036` at 22.05 kHz and `+0.047` at 16 kHz,
all inside the ±0.1 LU of Tech 3341. `check` refuses a rate at or below
`2 * 1681.97` Hz, where the shelf is above Nyquist.

### 2.2 Blocks, channels, weights

- **Step** `s = round(sr / 10)` samples, **block** `b = 4 s` (400 ms, 75 %
  overlap exactly, as libebur128; 19 200 and 4 800 at 48 kHz, as Rumori's
  `int(0.4 * SR)`, `int(0.1 * SR)`); **short-term window** `w = 30 s` (3 s).
- `y_i` is `x_i` K-weighted. The mean square of output `i` over samples
  `[t, t + L)` is `z_i(t, L) = (1/L) Σ y_i²`.
- The loudness of a stretch is `l = -0.691 + 10 log10 Σ_i G_i z_i`.
- **Weights `G_i`**: BS.1770 gives 1.0 for L, R and C, 1.41 for the
  surrounds, and leaves LFE out. A Faust program does not declare a layout,
  so `faustprobe` cannot know which output is which. Rule: one weight per
  output given by a new option `--lufs-weights G0,G1,...`; without it, every
  weight is 1.0 for a program of 1 to 3 outputs (exactly BS.1770 for mono,
  stereo and L/R/C), and a program of more than 3 outputs is **refused** with
  a message naming the option and the 5.1 weights `1,1,1,0,1.41,1.41`. A
  zero weight leaves an output out.
- Consequences to state in the guide:
  - a stereo program whose two outputs are equal reads **+3.01 LU** above the
    same signal measured on one output (`--lufs-weights 1,0`);
  - a mono program played on two loudspeakers ("dual mono" of EBU R 128 and
    libebur128) is `--lufs-weights 2`;
  - the mid of `loudness` is not used: `lufs` of `x, -x` is the loudness of
    two channels, not of silence.

### 2.3 The descriptors

- `lufs`: blocks start at `k s` for every `k ≥ 0` with `k s + b ≤ n` (a last
  incomplete block is discarded, Tech 3341 §2.3). `J_a = { j : l_j > -70 }`.
  `Γ_r = -0.691 + 10 log10 (Σ_i G_i mean_{j∈J_a} z_ij) - 10`.
  `J = { j ∈ J_a : l_j > Γ_r }`.
  `lufs = -0.691 + 10 log10 (Σ_i G_i mean_{j∈J} z_ij)`. `-inf` when `J_a` is
  empty, with the note "every 400 ms block is below the absolute gate
  (-70 LUFS)". Strict inequalities, as BS.1770 and Rumori's `lk > -70`.
- `lufs-momentary`: `max_t l(t, b)` over **every sample offset**
  `0 ≤ t ≤ n - b`, ungated. Not the 100 ms grid: Tech 3341 test 13 (a 400 ms
  tone after `i · 20 ms` of silence must read -23.0 ±0.1 for every `i`) fails
  on the grid, where a tone off it by 20 to 50 ms reads 0.22 to 0.58 LU low. Computed with a
  running sum per output, re-summed exactly at every block boundary so that
  the rounding drift of a long render stays bounded (a unit test compares it
  with a direct sum after a loud-then-quiet signal).
- `lufs-short`: the same with `w` (3 s), ungated (Tech 3341 test 10).
- `lra`: the short-term loudness `l(k s, w)` for every `k` with
  `k s + w ≤ n` (10 Hz sampling, the minimum of Tech 3342 §3.1); absolute
  gate `≥ -70`; relative gate `≥ 10 log10(mean of 10^(l/10) over the
  absolute-gated values) - 20`; the gated values sorted ascending, `v`, of
  length `m`; `lra = v[round((m-1)·0.95)] - v[round((m-1)·0.10)]` (0-based),
  the nearest-rank percentiles of the MATLAB reference of Tech 3342 §5.
  Inclusive inequalities, as that reference. `NaN` when no value passes,
  with the note "no 3 s block above the gates". Rounding is half away from
  zero, as MATLAB's `round`.
- `sample-peak`: `20 log10 max_i max_t |x_i(t)|`, unweighted, every output
  (weights do not apply to peaks); `-inf` when silent.
- `true-peak`: each output upsampled by `F` with a polyphase windowed-sinc
  interpolator, `20 log10` of the largest magnitude. `F = 4` below 96 kHz,
  2 below 192 kHz, 1 above (libebur128's choice; BS.1770 Annex 2 specifies
  4x at 48 kHz). Filter: 49 taps, as libebur128,
  `h[k] = sinc((k - 24)/F) · (0.5 - 0.5 cos(2 pi k / 48))`, `k = 0..48`,
  split into `F` phases, odd and centred, so phase 0 returns the input
  samples exactly. Every sample of the window counts, but an interpolated
  point only when the filter's support lies wholly within the window (6
  input samples on each side at 4x): the first implementation assumed zero
  samples outside the window, and a 1 kHz sine at -20 dBFS cut mid-period
  read -19.25 dBTP, the Gibbs ringing of the step to zero. Inter-sample
  peaks within 6 samples of either edge are therefore not seen;
  `true-peak ≥ sample-peak` holds. No 12.04 dB input attenuation (Annex 2
  needs it for fixed point; this is f64).

What `check` refuses before any render: `lufs` and `lufs-momentary` on a window
shorter than one block (400 ms); `lufs-short` and `lra` on one shorter than
3 s; more than 3 outputs without `--lufs-weights`; a `--lufs-weights` whose
count is not the number of outputs, or with a negative or non-finite weight;
`--lufs-weights` without a loudness descriptor (a Clap `requires`, as
`--describe-hop`).

### 2.4 The phone filter

Rumori's "phone loudness" is `lufs` after a 4th-order 400 Hz Butterworth
high-pass. Two ways:

- **(a) in Faust, nothing new in `faustprobe`** (recommended): a wrapper
  `process = component("bulleur.dsp") : par(i, 2, fi.highpass(4, 400));`
  measured with the same `--set`/`--at`. `fi.highpass(N, fc)` is a
  bilinear Butterworth with pre-warping, the same design as `scipy`'s
  `butter(4, 400, "highpass")`; their agreement is checked in phase L4 below,
  not assumed. Cost: a second render per scenario, which is milliseconds.
- (b) a descriptor parameter, `lufs:hp400`. More code, more names, for a
  filter that is Rumori's model of one device class; a different study would
  want a different curve, which a Faust wrapper already expresses.

## 3. What Rumori's script becomes

```
faustprobe --double --sr 48000 -n 384000 --skip 48000 --in zero --quiet \
    --format json --describe lufs,lufs-momentary,sample-peak \
    --set ON=1 --set rate=0.2 bulleur/bulleur.dsp
```

then `json.load` of the `describe` object. The scenario loop, the `--at`
gestures and the table stay in Python, but with the standard library only.
What still needs numpy:

- the synthetic voice of the `hurleur` scenarios (`voice()`, a filtered
  sawtooth with scipy band-passes) — it can become a small Faust program
  rendered once with `--out` (`.f64`) and fed back with `--in file:`;
- nothing else.

**Measured differences to expect** (to confirm in L4):

- `lufs` with default weights is **+3.01 LU** above the script, which measures
  output 0 alone; `--lufs-weights 1,0` reproduces the script's convention;
- `lufs-momentary` is at or above the script's `momentary_max` (sample-exact
  maximum against the 100 ms grid), typically by a few hundredths of a LU on
  sustained sounds and up to a few tenths on short hits (`resonateur`).

The convention to keep for Rumori (one output, the target -16 unchanged; or
BS.1770 stereo, every number and the target +3.01) is a Rumori decision, not a
`faustprobe` one: the tool defaults to the standard and offers both.

## 4. Validation

### 4.1 Conformance signals, synthesized in the tests

Tech 3341 (November 2023, Table 1) and Tech 3342 (November 2023, Table 1),
read from the EBU PDFs on 2026-12-09. The signals are generated in the unit
tests of the new module (sines, segments, fades): nothing downloaded, nothing
committed, as AGENTS.md §3 requires. "Stereo" is two equal outputs, default
weights.

| Test | Signal | Expected |
|---|---|---|
| 3341 #1 | stereo 1 kHz sine, -23.0 dBFS peak, 20 s | `lufs`, `lufs-momentary`, `lufs-short` = -23.0 ±0.1 |
| 3341 #2 | as #1 at -33.0 dBFS | -33.0 ±0.1 |
| 3341 #3 | 10 s at -36, 60 s at -23, 10 s at -36 dBFS | `lufs` = -23.0 ±0.1 |
| 3341 #4 | 10 s -72, 10 s -36, 60 s -23, 10 s -36, 10 s -72 | `lufs` = -23.0 ±0.1 |
| 3341 #5 | 20 s -26, 20.1 s -20, 20 s -26 | `lufs` = -23.0 ±0.1 |
| 3341 #6 | 5.0 sine, L/R -28, C -24, Ls/Rs -30 dBFS, `--lufs-weights 1,1,1,1.41,1.41` | `lufs` = -23.0 ±0.1 |
| 3341 #9 | (1.34 s at -20, 1.66 s at -30) × 5 | `lufs-short` = -23.0 ±0.1 |
| 3341 #10 | for each `i` in 0..20: `i·0.15` s silence, 3 s at -23, 1 s silence, measured alone | `lufs-short` = -23.0 ±0.1 |
| 3341 #12 | (0.18 s at -20, 0.22 s at -30) × 25 | `lufs-momentary` = -23.0 ±0.1 |
| 3341 #13 | for each `i`: `i·20` ms silence, 400 ms at -23, 1 s silence | `lufs-momentary` = -23.0 ±0.1 |
| 3341 #15–#19 | stereo sines at fs/4, fs/6, fs/8, amplitude 0.5 or 1.41 FFS, phases 0–67.5°, 10 ms fades | `true-peak` -6.0 or +3.0, +0.2/-0.4 |
| 3341 #20–#23 | fs/6 sine 0.5 FFS with one period of fs/4 at 1.0, synthesized at 4 fs, low-passed, decimated at offsets 0–3 | `true-peak` 0.0, +0.2/-0.4 |
| 3342 #1 | 20 s at -20 then 20 s at -30 dBFS | `lra` = 10 ±1 |
| 3342 #2 | -20 then -15 | `lra` = 5 ±1 |
| 3342 #3 | -40 then -20 | `lra` = 20 ±1 |
| 3342 #4 | 20 s each at -50, -35, -20, -35, -50 | `lra` = 15 ±1 |

Tests 3341 #7/#8 and 3342 #5/#6 use the EBU "authentic programme" files.
They cannot be committed and are not downloaded by the tests; L4 runs them
once by hand if the files are at hand, and records the result.

The live-meter tests (#11, #14) measure successive values of a running meter,
which a descriptor does not report; #10 and #13 are their file-based
counterparts.

Rates: #1 is also run at 32, 44.1, 88.2 and 96 kHz (K-weighting derived per
rate, §2.1), and a coefficient test checks the derived 48 kHz biquads against
the published ones to `1e-12`.

### 4.2 What each test rejects

Following the phase methodology, each test is kept only if a plausible
mistake makes it fail (checked once by mutating the code, recorded in the
journal entry):

| Mutation | Fails |
|---|---|
| no K-weighting | #1 (reads -23.70) |
| mid of the outputs instead of the weighted sum | #1 (-26.0) |
| relative gate left out | #3 (-24.2), #4 |
| absolute gate left out | an added test: a -80 dBFS tone alone reads `-inf`, not -80 |
| block maximum on the 100 ms grid | #13 |
| surround weight 1.0 | #6 (-23.39) |
| no oversampling | #16–#19 (#16 reads -9.0) |
| LRA gate at -10 instead of -20 | 3342 #3 |

### 4.3 Against Rumori's script (qualification, L4)

On the 47 renders of `loudness.py` (written with `--out`), compare per
scenario: `lufs --lufs-weights 1,0` against the script's `lufs` (expected
equal to 1e-6 LU: same filter to 1e-15, same blocks, same gates);
`lufs-momentary` against `momentary_max` (expected ≥, difference reported);
the Faust-wrapper phone loudness against the script's `phone_lufs` (tolerance
to set from the measured `fi.highpass`/`butter` difference); `sample-peak`
against `peak_dbfs` (equal). Result recorded in the journal, not committed as
a test (it needs the Rumori sources and the Faust libraries).

## 5. Implementation

- **New module** `crates/cranelift-ffi/src/probe/bs1770.rs`, FFI-free and
  unit-tested: `KWeighting::new(sr)`, block mean squares, `integrated`,
  `max_sliding`, `loudness_range`, `true_peak`, `sample_peak`, and the
  conformance tests. Kept out of `describe.rs` (619 lines) so that file stays
  under the structure-check thresholds. Rustdoc cites BS.1770-5 (11/2023),
  Tech 3341 and 3342 (2023) and libebur128 for the constants.
- **`describe.rs`**: six `Descriptor` variants, their parse and `Display`,
  their `check` rules; `DescribeSettings` gains `weights: Option<Vec<f64>>`
  (it is `Copy` today: it becomes `Clone`, or the weights travel beside it).
  `describe()` computes the K-weighted outputs once when any loudness
  descriptor is asked, shared by all of them.
- **`measure.rs`**: `why_nan`/`-inf` notes for the new descriptors.
- **`cli.rs`**: `--lufs-weights` (Clap `value_delimiter = ','`,
  `requires = "describe"`), the `--describe` help text.
- **Memory**: `--describe` already keeps the window's samples in memory
  (`Vec<f64>` per output); 10 minutes of stereo at 48 kHz is 46 MB, plus the
  K-weighted copy. Streaming is not needed for this use and is not planned.

### Maintenance surfaces

- `crates/cranelift-ffi/tests/output_snapshots.rs`: four cases — a single
  render (`# describe lufs=...`), a sweep with the six columns, JSON, and the
  refusals (window too short, 4 outputs without weights, wrong weight count).
- `docs/faustprobe-user-guide-en.md` §7: a subsection "Loudness (BS.1770)"
  with the table of §1.2, the definitions of §2, the weights and their +3 dB
  consequence, the phone wrapper example; the `loudness` row says it is not
  LUFS.
- `~/.claude/skills/faustprobe/SKILL.md` (outside the repository): the
  `--describe` list in the description and in its section, and one line on
  `--lufs-weights`.
- `porting/faust-rs-vs-faust-cpp-differences-en.md`, DIFF-CLI-011
  (`faustprobe`, extension): mention the loudness descriptors and
  `--lufs-weights`.
- `docs/code-graphs/public-api-baseline.txt`: the new `pub` module and items
  (regenerate with `cargo run -p xtask -- code-graphs`).
- `JOURNAL.md` / `porting/journal/2026-12-xx.md`.
- No compile-budget impact: `cranelift-ffi` is not in the compilation
  pipeline.

## 6. Phases and estimate

| Phase | Content | Pass criterion | Estimate |
|---|---|---|---|
| L1 | `bs1770.rs` (K-weighting, blocks, `lufs`, `lufs-momentary`, `lufs-short`, `sample-peak`), the `--describe` wiring, `--lufs-weights`, snapshots, guide, skill | 3341 #1–#6, #9, #10, #12, #13 and the rate/coefficient tests pass; the §4.2 mutations fail them | 1 day |
| L2 | `lra` | 3342 #1–#4 | 2 hours |
| L3 | `true-peak` | 3341 #15–#23 | half a day |
| L4 | qualification against Rumori's script and the phone wrapper | §4.3 table recorded | 2 hours |

About 450 lines of Rust with tests for L1–L3, plus documentation. L2 and L3
are independent of each other and of L4; L4 needs only L1.

## 7. Decisions asked

Answered 2026-12-09: L1–L3 implemented, then L4; the phone filter stays in
Faust (a); more than 3 outputs without weights are refused.

1. Scope: L1 alone (what Rumori uses today), or L1–L3 (the full EBU R 128
   set, so that the tool is a conforming file-based meter)? Recommended:
   L1–L3; L2 and L3 are small once L1 exists.
2. Phone filter: Faust wrapper (2.4 a, recommended) or a descriptor
   parameter (b)?
3. Weights by default for more than 3 outputs: refuse (recommended, the
   layout is unknown) or weight 1.0 everywhere with a note?

Rumori's own choice (one-output convention or BS.1770 stereo, §3) is left to
the Rumori side.

## 8. Outcome (2026-12-09)

Implemented as planned, with these adjustments:

- `crates/cranelift-ffi/src/probe/bs1770.rs` is `pub(crate)`: the binary
  reaches it only through `--describe`, so the public API baseline did not
  grow. `DescribeSettings` gained `weights` and lost `Copy`; `check` and
  `describe` take it by reference.
- The integrated loudness, momentary and short-term maxima, LRA and peaks
  read one per-sample weighted power `Σ_i G_i y_i²` (every measure is linear
  in it), computed once per render when a loudness descriptor is asked.
- The `# note:` of a descriptor without a value also covers `lufs = -inf`
  (every block below the absolute gate).
- True peak: the edge rule of §2.3, found by the first run on a cut sine.

**Conformance** (unit tests of `probe::bs1770`): every case of §4.1 passes.
The true-peak margins: cases 15–18 read -6.02, -6.05, -6.00, -6.02 dBTP for
-6.0, case 19 +2.95 for +3.0, cases 20–23 -0.13, -0.08, -0.18, -0.08 for
0.0 (tolerance +0.2/-0.4). Each mutation of §4.2 was applied to the code and
fails at least one test (dropping the K-weighting fails 8 tests; the relative
gate case 3–5; the absolute gate the -80 dBFS test; the 100 ms grid cases 10
and 13; no oversampling cases 15–23; an LRA gate of -10 LU 3342 case 3; zero
padding the cut-sine test). Two integration tests in
`crates/cranelift-ffi/tests/describe_probe.rs` render case 1 as a Faust
program at 44.1, 48 and 96 kHz, and the +3.01 LU of two equal outputs.

**L4, against `rumori/tools/loudness.py`** (branch `loudness`, its 47
scenarios, `faustprobe --skip` for its start-up second; script
`compare.py`, scratch):

| Quantity | faustprobe | Difference over the 47 |
|---|---|---|
| integrated, one output | `lufs --lufs-weights 1,0` | at most 1.4e-12 LU |
| integrated, stereo | `lufs` | +3.010 LU on every scenario |
| largest momentary | `lufs-momentary` | 0 to +0.30 LU (sample offsets against the 100 ms grid; largest on the `hurleur` voice) |
| phone loudness | `lufs` of `component(app) : par(i, 2, fi.highpass(4, 400))` | -1.1e-3 to +1.7e-4 LU against scipy's `butter(4, 400)` |
| sample peak | `sample-peak` | 0 |

`true-peak` adds what the script did not measure: `resonateur` reaches
+0.18 dBTP at 4 hits/s for a sample peak of -1.44 dBFS, and the strong
`accordeur` shakes -0.38 dBTP for -4.24 dBFS, inter-sample peaks that a
sample-peak limiter does not see.
