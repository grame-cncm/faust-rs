# LLVM JIT performance report (phase L5, 2026-11-23)

Plan: [`llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md`](llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md),
§7.7. This report measures the faust-rs LLVM JIT (`crates/llvm-ffi`) against
upstream libfaust-LLVM, faust-rs Cranelift and a static clang build of the
same programs, then the effect of each optimization tried.

Status: done. Two code changes are kept, `noalias` and exact intrinsics.
Together they take the LLVM JIT from 0.65 to 0.82 of libfaust-LLVM's
throughput, and from 0.81 to 1.03 of a clang `-O3` build of the same FIR. The
output stays bit-identical to the interpreter's. The experimental fast math
reaches 0.98 of libfaust-LLVM; it stays off by default, as the user decided
for D3 after this report.

## 1. Method

### 1.1 One harness for every backend

`crates/llvm-ffi/bench/jit_bench.cpp` is built four times from one source:

| Build | Library | Header |
|---|---|---|
| `llvm-cpp` | upstream libfaust 2.95.3 with LLVM (`/usr/local/lib/libfaust.dylib`) | `faust/dsp/llvm-dsp.h` |
| `llvm-rs` | libfaust-rs with `--features llvm` (LLVM 21.1.8) | `crates/llvm-ffi/include/llvm-dsp.h` |
| `cranelift-rs` | libfaust-rs | `crates/cranelift-ffi/include/cranelift-dsp.h` |
| `static-rs` | none: `faust-rs -lang cpp` output compiled into the harness by clang `-O3 -march=native`, without `-ffast-math` | `faust/dsp/dsp.h` |

Each build times factory creation with a steady clock (front end and JIT;
0 for `static-rs`). It then measures compute throughput with
`measure_dsp_real` of `faust/dsp/dsp-bench.h`, the code `faustbench-llvm
-single` uses: 512-frame blocks, 0.5 s per run, 3 runs, the best run's median
in MB/s. Single precision.

`tests/impulse-tests/tools/llvmBench.sh` runs every program of
`tests/impulse-tests/dsp` (133) through each build serially, on an idle
machine, and writes one CSV. `tools/llvmBenchReport.py` summarizes them.
Run with `make llvm-bench`.

The two LLVM builds use different front ends (upstream Faust 2.95.3 and
faust-rs). The `static-rs` ceiling shares faust-rs's FIR with `llvm-rs`, so
`llvm-rs` against `static-rs` isolates the JIT's code quality.

### 1.2 Machine

Apple M5 (10 cores), 32 GB, macOS 26.7.3, Apple clang 21.0.0, MacPorts LLVM
21.1.8.

### 1.3 Variants of `llvm-rs`

| Variant | What changes | Kept |
|---|---|---|
| `base` | HEAD before L5 (`daf02c9d`) | |
| `noalias` | `noalias` on the pointer parameters of the host entry points (`compute`, `instanceConstants`, `instanceResetUserInterface`, `instanceClear`, `staticInit`), as libfaust declares them | yes |
| `intrinsics` | `noalias`, plus exact LLVM intrinsics in place of 11 host math calls (§3.2) | yes |
| `intrinsics-fast` | `intrinsics`, plus the experimental fast-math flags (`FAUST_RS_LLVM_FAST_MATH=1`) | opt-in |
| `O0`, `O1`, `O2` | `intrinsics` at a lower optimization level (the others are at O3) | |

### 1.4 Noise and exclusions

Each backend ran once per program, so a single program's ratio carries
run-to-run noise of about ±10 %. The geometric means over 86 or 125 programs
are steadier, within a few percent. Excluded:

- programs that move no audio (0 MB/s) or compute below the timer's
  resolution (infinite MB/s): `panpot` (llvm-rs base), `echo` and
  `upsampling_03_multi_counter` (static-rs);
- `sound`, which needs a soundfile the harness does not provide;
- `math` from `static-rs`: its C++ calls `isnanf`, which only the impulse
  harness's architecture defines;
- 42 programs from `llvm-cpp`, which upstream Faust 2.95.3 does not compile
  here (most `ondemand_*`, `downsampling_*` and `upsampling_*`, plus
  `noisemetadata` and `norm3`). They are why the comparisons with `llvm-cpp`
  use 86 programs and those with `static-rs` 125.

## 2. Results

### 2.1 Throughput

Against libfaust-LLVM, over the 86 programs every build measured (geometric
mean of the per-program ratio):

| Build | vs llvm-cpp | vs static-rs | within 5 % of llvm-cpp or faster |
|---|---|---|---|
| llvm-cpp | 1.000 | 1.275 | 86/86 |
| llvm-rs `base` | 0.651 | 0.831 | 17/86 |
| `noalias` | 0.714 | 0.911 | 18/86 |
| `intrinsics` | **0.816** | 1.041 | 32/86 |
| `intrinsics-fast` | 0.977 | 1.246 | 47/86 |
| `O2` | 0.851 | 1.086 | 39/86 |
| `O1` | 0.783 | 0.999 | 36/86 |
| `O0` | 0.416 | 0.530 | 4/86 |
| cranelift-rs | 0.454 | 0.579 | 4/86 |
| static-rs (clang `-O3`) | 0.784 | 1.000 | 34/86 |

Against the clang ceiling of the same FIR, over 125 programs:

| Build | vs static-rs | within 5 % of static-rs or faster |
|---|---|---|
| llvm-rs `base` | 0.813 | 62/125 |
| `noalias` | 0.887 | 55/125 |
| `intrinsics` | **1.031** | 85/125 |
| `intrinsics-fast` | 1.226 | 115/125 |
| cranelift-rs | 0.577 | 28/125 |

### 2.2 Factory creation (front end + JIT)

| Build | median | 90th percentile | slowest | total over the corpus |
|---|---|---|---|---|
| llvm-cpp | 10.5 ms | | 1171 ms (`reverb_designer`) | 5.2 s (86 programs) |
| llvm-rs O3 | 15.7 ms | 61 ms | 1385 ms (`bells`) | 7.7 s (86) |
| llvm-rs O2 | 14.3 ms | 59 ms | 1190 ms | 6.7 s (86) |
| llvm-rs O1 | 12.6 ms | 44 ms | 713 ms | 4.7 s (86) |
| llvm-rs O0 | 11.4 ms | | 2217 ms (`spectral_level`) | 11.0 s (86) |
| cranelift-rs | 6.4 ms | | 351 ms | 2.6 s (86) |

The slowest programs:

| dsp | llvm-cpp | O0 | O1 | O2 | O3 | cranelift-rs |
|---|---|---|---|---|---|---|
| bells | 402 | 645 | 467 | 677 | 1385 | 96 |
| reverb_designer | 1171 | 1045 | 713 | 1190 | 1167 | 351 |
| spectral_level | 433 | 2217 | 454 | 661 | 672 | 300 |
| phaser_flanger | 386 | 832 | 415 | 541 | 534 | 285 |
| cubic_distortion | 229 | 586 | 191 | 268 | 497 | 128 |
| virtual_analog_oscillators | 310 | 701 | 267 | 454 | 449 | 172 |
| parametric_eq | 327 | 1264 | 303 | 437 | 434 | 207 |

## 3. Findings

### 3.1 `noalias` (+10 %)

Without `noalias` on `dsp`, LLVM must assume that a store to an output buffer
may change the struct. It then reloads and stores every state field once per
sample. With it, the state stays in registers and is stored once after the
loop, as in the libfaust IR.

The gain is real but uneven. On `karplus`, the stores were off the critical
path and nothing changed, whereas `echo_bug` went from 2804 to 6700 MB/s and
`vumeter` from 2930 to 6056. The C++ backend declares the same parameters
`noalias`. Internal FIR functions are left alone, because they could receive
two pointers into one struct.

### 3.2 Exact intrinsics (+14 %)

The first campaign showed `@faust.host.min_i` and `@faust.host.max_i` calls in
the inner loops of `subcontainer1` and `table1`, for the clamp of a table
index. The calls blocked inlining, vectorization and folding. The host
functions are Rust methods that LLVM itself lowers through intrinsics, so
these 11 symbols now emit those intrinsics:

- `sqrt` → `llvm.sqrt`, `fabs` → `llvm.fabs`;
- `floor`, `ceil` and `round` → `llvm.floor`, `llvm.ceil` and `llvm.round`;
- `rint` (`round_ties_even`) → `llvm.roundeven`;
- `fmin`/`fmax` → `llvm.minnum`/`llvm.maxnum`, which Rust emits for
  `f32::min`/`max`;
- `copysign` → `llvm.copysign`;
- `min_i`/`max_i` → `llvm.smin`/`llvm.smax`.

The result is the same bit for bit. The interpreter parity test passes, and
`exact_intrinsics_compute_what_the_host_functions_compute` checks NaN, ±0,
±∞, subnormals and halfway values against the Rust methods.

| dsp | before | after | static-rs |
|---|---|---|---|
| subcontainer1 | 3610 | 15751 | 15625 |
| table1 | 3350 | 9413 | 9390 |
| dbmeter | 1963 | 4150 | 3875 |
| modulations | 78 | 141 | 123 |
| carre_volterra | 527 | 938 | 1047 |

The transcendental functions (`sin`, `pow`, `exp`, ...) stay host calls,
because their results depend on the implementation.

### 3.3 Fast math (+20 %, not bit-identical)

On top of the kept changes, the C++ backend's flags (`reassoc nnan ninf nsz
arcp contract`) take the JIT from 0.816 to 0.977 of libfaust-LLVM. What is
left of the libfaust gap is mostly floating-point policy:

- the recursive filters (`lowcut`, `BPF`, `LPF`, `highShelf`) gain about 2×.
  Their fast-math IR carries `contract` on the multiply-adds of the
  recursion, which lets the backend fuse them into FMA and shorten the
  dependency chain. This is the likely cause; it was not isolated;
- `karplus` gains 1.8×: `x * float(b)` becomes a `select`, legal only under
  `nnan`/`nsz`.

None of these is exact: FMA rounds once instead of twice, and the `select`
changes the sign of zero and the result for NaN and infinity.
`fast_math_is_an_opt_in_close_to_the_exact_code` bounds the drift on a test
program at 1e-4. One program got slower under fast math in both campaigns
(`tester2`: 2543 → 1906 MB/s on top of the intrinsics), which was not
analyzed.

### 3.4 Optimization levels

- **O3 stays the default.** Over 126 programs, O2 reaches 0.97 of O3's
  throughput; it wins on the 86-program set only because that set leaves out
  the `ondemand_*` programs, where O2 is up to 4× slower.
- O3 costs 10–25 % more creation time than O2 on typical programs, but 2× on
  `bells`.
- **O1** is the cheapest to create (4.7 s for the corpus against 7.7 s) and
  keeps 0.96 of O3's throughput on the 86-program set.
- **O0 is never worth it.** Its code is 2× slower than O1's, and it is often
  slower to create, because the unoptimized module is bigger to generate.

### 3.5 What is not the JIT

- **`karplus32` and `prefix`** are 3× slower than libfaust-LLVM, but the clang
  build of the same FIR is just as slow: the difference is in faust-rs's FIR,
  not in code generation.
- **The `ondemand_*` programs with nested domains** (`ondemand_08`,
  `ondemand_14`, `ondemand_21`) reach only 0.34 of the clang build, with no
  host call left. `switcher` (0.51), `capture` (0.57) and `volume` (0.62, its
  `pow` calls stay host calls) follow. These are left open.

### 3.6 Creation time against libfaust-LLVM and Cranelift

At O3, faust-rs's factory creation is 1.5× libfaust-LLVM's (median 15.7 ms
against 10.5 ms) and 2.5× Cranelift's (6.4 ms). Cranelift's time bounds the
shared front end. The LLVM backend adds about 9 ms at the median, and up to a
second on the largest programs.

## 4. Recommendations

1. **Keep `noalias` and the exact intrinsics** (done in this phase): +25 %
   throughput with unchanged results.
2. **Keep O3 as the default** of `opt_level = -1`. Hosts that create
   factories interactively can pass 1 (60 % of O3's creation time, 0.96 of
   its throughput). Never recommend 0.
3. **D3, decided by the user after this report: no fast math by default.**
   What the report measured for it:
   - the exact default is 0.82 of libfaust-LLVM, and already 1.03 of clang
     without fast math on the same FIR;
   - fast math brings 0.98 of libfaust-LLVM, at the cost of bit-identity with
     the interpreter and Cranelift.

   A middle option worth measuring is `contract` alone, if FMA fusion is
   indeed what recovers the filter gap (§3.3): one rounding per multiply-add
   would then be the only difference.
4. **Follow-ups outside L5**:
   - the nested-domain `ondemand` code;
   - the FIR differences behind `karplus32` and `prefix` (front end, not
     LLVM);
   - `bells`' O3 compile time;
   - a `tester2` regression under fast math.

## 5. JIT-time baseline

Per-program creation times (front end + JIT) of libfaust-LLVM, llvm-rs at O1
and O3, and cranelift-rs are recorded in
[`generated/llvm-jit-time-baseline-2026-11-23.csv`](generated/llvm-jit-time-baseline-2026-11-23.csv).
Re-run `make llvm-bench` (or `tools/llvmBench.sh` with `TARGET`/`OPT`) and
compare on the same machine. These are wall-clock figures for one machine,
not a gate: like the compile-budget gate's units, a change has to be read
against a fresh measurement of the base. The first program of a run
(`APF`) includes the process's first-use costs.
