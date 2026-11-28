# Session Handoff

Date: 2026-11-28

## Repo State

- Branch: `llvm-jit-backend-plan`, in the main checkout. Not pushed (the user
  pushes).
- HEAD: the commit containing this handoff. Its parent is `eead5a95`.
- **Ready to merge into `main-dev`** as a fast-forward: `main-dev` (`fb82dd2f`)
  is an ancestor of the branch, so no rebase is needed.

Commits since `main-dev` (oldest first):

- `5aa06f31` — the LLVM JIT backend plan, from an analysis of onda's LLVM usage.
- `7dbe3313` — L0, the `llvm-ffi` build skeleton and an LLJIT self-test.
- `41705b95` — L1, FIR → native code, bit-identical to the interpreter.
- `df39eb4d` — L2, soundfiles and foreign variables; impulse tests 133/133.
- `0643801b` — L3a, the libfaust LLVM C/C++ API under its canonical names.
- `c505cc28` — L3b, `-mem0` and both memory-manager entry points.
- `daf02c9d` — L4, bitcode, IR and machine-code serialization.
- `493080ed` — L5, performance against libfaust-LLVM.
- `ef8997e1` — decisions D3 and D5, L6 closed.
- `9998afd0` — `faustprobe --engine llvm`.
- `3a3284be` — `faust-rs -lang llvm`, decision D1 option (b).
- `eead5a95` — the CI LLVM job also checks and tests `cranelift-ffi --features llvm`.

## Working Tree

- Tracked changes: none.
- Untracked, the user's, not touched: `.claude/`, `FAD-svg/`, `FOO-svg/`,
  `tests/impulse-tests/reference-spectral/`.

## Current Goal(s)

- None open; the branch waits for the user's merge. The plan
  (`porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md`) is
  complete: L0 to L5 implemented, L6 closed (§7.8), §7.9 and §7.10 done, and
  decisions D1 to D5 taken (§9).

## What Changed This Session

- `crates/llvm-ffi`: an LLVM 21 ORC `LLJIT` backend behind the off-by-default
  `llvm` feature (`llvm-sys` 211, onda's link-mode `build.rs`, RAII wrappers).
  FIR is lowered through the `LLVMBuild*` builder, optimized with `default<O3>`
  for the host `TargetMachine`, and output is bit-identical to the interpreter
  (`tests/interp_parity.rs`).
- The libfaust LLVM C and C++ API under its canonical names
  (`createCDSPFactoryFromString`, `llvm_dsp_factory`, ...), mapped function by
  function in `porting/llvm-dsp-ffi-parity-matrix-en.md`; reachable from
  libfaust-rs (`faust-ffi --features llvm`) and `faust::Backend::Llvm`.
- `-mem0` (`setCMemoryManager`, `setMemoryManager`, the versioned
  `setCLLVMMemoryManager`) and factory serialization as bitcode, IR and machine
  code.
- `codegen` gains public, additive helpers shared by both native JITs:
  `resolve_native_host_call`, `native_host_symbols`, `runtime_descriptor`. No
  emitter output changes.
- `compiler::cli`: the CLI moved from the binary into the library, with a hook
  (`register_llvm_emitter`). The `faust-rs` built by `llvm-ffi` registers
  `-lang llvm`; the default `faust-rs` refuses it with the build command.
- `faustprobe --engine cranelift|llvm` (`cranelift-ffi` gains an `llvm`
  feature; both engines render the same samples, `tests/llvm_engine_probe.rs`).
- Impulse lanes `llvm`, `llvm-vec0`, `llvm-vec1`, `llvm-o0`, `llvm-mem0`,
  `llvm-via-{bitcode,ir,machine}`, `llvm-bench`.
- CI: a new Ubuntu job `llvm_backend` installs LLVM 21 from apt.llvm.org,
  runs clippy and tests for `llvm-ffi` (shared and static link), `faust`,
  `faust-ffi` and `cranelift-ffi` with `--features llvm`.
- Registry: DIFF-GAP-010 (narrowed and extended), DIFF-CLI-010 (`-mem0` on
  LLVM), DIFF-CLI-011 (`--engine llvm`).

## Decisions / Constraints (important for resume)

- D1 (user): option (b), `faust-rs -lang llvm` through a registration hook,
  since `compiler` may not depend on an adapter crate.
- D3 (user): no fast math by default. The experimental opt-in stays:
  `LlvmCompileOptions::fast_math`, `FAUST_RS_LLVM_FAST_MATH=1`.
- D4: the canonical libfaust LLVM names are exported.
- D5 (user): SLEEF out of scope; L6 closed on the measurement of §7.8.
- The default build never depends on `llvm-sys`; only the `llvm` features do.
- Build with `LLVM_SYS_211_PREFIX=/opt/local/libexec/llvm-21` on this Mac.
- Never push. Run the AGENTS §3 gates before every commit.

## Validation Run

Merge readiness, on `eead5a95` (2026-11-28, this Mac):

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -D
  warnings`: clean.
- `cargo test --workspace --all-targets`: pass.
- The five structure gates (`cli-parser-check`, `error-model-check`,
  `ffi-boundary-check`, `structure-check`, `code-graphs --check`) and
  `golden-check`: pass.
- With `LLVM_SYS_211_PREFIX=/opt/local/libexec/llvm-21`: `cargo clippy -p
  llvm-ffi -p faust -p faust-ffi -p cranelift-ffi --all-targets --features llvm
  -D warnings` clean; `cargo test -p llvm-ffi|faust|cranelift-ffi --features
  llvm` pass.

Earlier (2026-11-23, journal of the day):

- `make llvm`, `llvm-vec1`, `llvm-mem0`, `llvm-via-bitcode`, `llvm-via-ir`,
  `llvm-via-machine`: 133/133 each.
- L5: 0.82 of libfaust-LLVM's throughput (geomean over 86 programs), 0.98
  with the fast-math opt-in, 1.03 of clang `-O3` on the same FIR
  (`porting/llvm-jit-performance-report-2026-11-23-en.md`).

Not run:

- `compile-budget-check`: it cannot run on this machine (calibration under the
  floor). The pipeline crates change additively only; CI runs the gate.
- The CI job `llvm_backend` has never run, since the branch was never pushed.
  Its apt.llvm.org install is the step most likely to need a fix.

## Open Issues / Blockers

- No blocker.
- Performance leftovers from L5 (none requested): nested-domain `ondemand`
  code (0.34 of clang), the FIR behind `karplus32` and `prefix`, `bells`' O3
  compile time, a `tester2` regression under fast math.
- Narrower than C++ (DIFF-GAP-010): host target only, no `-mem0` factory
  written, machine-code factories write machine code only, serialized files
  not interchangeable with C++ libfaust.

## Next Steps (ordered)

1. The user fast-forwards `main-dev` to this branch and pushes.
2. Watch the first run of the `llvm_backend` CI job and of
   `compile-budget-check`.
3. If wanted: the L5 performance leftovers above.

## Useful Commands to Resume

```bash
export LLVM_SYS_211_PREFIX=/opt/local/libexec/llvm-21
```

```bash
cargo test -p llvm-ffi --features llvm
```

```bash
cargo build --release -p llvm-ffi --features llvm --bin faust-rs
```

```bash
make -C tests/impulse-tests llvm
```

```bash
make -C tests/impulse-tests llvm-bench
```

## Notes

- The impulse LLVM lanes need the `impulse-llvm` runner
  (`target/release/impulse-llvm`, see `tests/impulse-tests/Make.llvm`), built
  with `cargo build --release -p llvm-ffi --features llvm --bin impulse-llvm`.
- `tests/impulse-tests/build/ref/cpp-oracle-manifest.mk` is a local, untracked
  file that excludes clock-domain programs from the lanes; pass
  `CPP_ORACLE_UNSUPPORTED=` to include them.
