# llvm-ffi

The faust-rs LLVM ORC JIT backend. It is in progress: the design and its
phases are in
[`porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md`](../../porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md).

Phases L0 to L4 are done:

- the build: LLVM linking, target initialization, and `self_test()`;
- `LlvmDspFactory` / `LlvmDspInstance`: FIR, Faust source or a Faust file to
  native code through an ORC `LLJIT`, with the C++ lifecycle. Its output is
  bit-identical to the interpreter's on the self-contained corpus, and it
  passes the 133 impulse tests (`impulse-llvm`, `make llvm` in
  `tests/impulse-tests`);
- the libfaust LLVM C and C++ API under its canonical names
  ([`include/llvm-dsp-c.h`](include/llvm-dsp-c.h),
  [`include/llvm-dsp.h`](include/llvm-dsp.h)), linked into `libfaust-rs`
  with `cargo build -p faust-ffi --features llvm`, and
  `faust::Backend::Llvm` with the `faust` crate's `llvm` feature. Status per
  function: `porting/llvm-dsp-ffi-parity-matrix-en.md`.

- `-mem0`: a factory compiled with it takes its tables from a host memory
  manager, bound with `setCLLVMMemoryManager` (versioned ABI,
  `include/faust-memory-manager.h`), the C++ `setCMemoryManager`, or
  `llvm_dsp_factory::setMemoryManager`.

- serialization: a factory is written as bitcode, IR or a host object file,
  and read back without the Faust compiler (`LlvmDspFactory::write_*` /
  `read_*`, the C `read/writeCDSPFactory*` functions, base64 strings as in
  libfaust). This works for the host target only, and not for `-mem0`
  factories. The files embed a faust-rs manifest, so C++ libfaust cannot read
  them, nor faust-rs read C++ libfaust's.
- `faust-rs -lang llvm` (decision D1): this crate builds a `faust-rs` with
  the LLVM backend registered (`cargo build --release -p llvm-ffi --features
  llvm --bin faust-rs`). It writes the module's IR text on stdout, or its
  bitcode to `-o`, as C++ `faust -lang llvm` does;
- floating point: no fast-math flags by default, so the output is
  bit-identical to the interpreter's. `LlvmCompileOptions::fast_math` (or
  `FAUST_RS_LLVM_FAST_MATH=1` for the C/C++ API) applies the C++ backend's
  flags, as an experiment (phase L5). By decision D3, the default stays
  without fast math. Its effect is measured
  in `porting/llvm-jit-performance-report-2026-11-23-en.md`, with the harness
  `bench/jit_bench.cpp` (`make llvm-bench` in `tests/impulse-tests`).

```rust
let factory = llvm_ffi::LlvmDspFactory::from_source("gain.dsp", "process = *(0.5);", &[], 3)?;
let mut dsp = factory.create_instance()?;
// Written and read back: the same code, without the compiler.
let again = llvm_ffi::LlvmDspFactory::read_object(&factory.write_object()?, &Default::default())?;
dsp.init(48_000);
dsp.compute(64, &[&input], &mut [&mut output])?;
```

## Building

The `llvm` feature is off by default. Without it the crate needs no LLVM and
`self_test()` returns `LlvmError::NotBuilt`.

With the feature, LLVM **21** is required:

```bash
LLVM_SYS_211_PREFIX=/usr/lib/llvm-21 cargo test -p llvm-ffi --features llvm
```

| Variable | Meaning |
|---|---|
| `LLVM_SYS_211_PREFIX` | LLVM installation prefix. Without it, `llvm-config-21` or `llvm-config` is looked up on `PATH`. |
| `FAUST_LLVM_LINK_MODE` | `auto` (default: shared if the install has a shared LLVM, else static), `shared`, or `static`. |
| `FAUST_LLVM_SYSTEM_LIB_DIRS` | Extra directories (a `PATH`-style list) for the system libraries of a static LLVM, when they are neither in a system directory nor in a `lib` directory near the prefix. |

Example prefixes: `/usr/lib/llvm-21` (apt.llvm.org `llvm-21-dev`),
`/opt/homebrew/opt/llvm@21` (Homebrew), `/opt/local/libexec/llvm-21`
(MacPorts).

In shared mode the crate's own tests get an rpath to the LLVM library
directory; another crate that links LLVM shared through this one must make
the library findable itself. Windows has not been tried yet: an install
without `llvm-config` is linked through `LLVM-C.lib` in shared mode only.
