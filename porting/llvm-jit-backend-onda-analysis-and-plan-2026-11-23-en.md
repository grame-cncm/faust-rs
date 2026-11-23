# An LLVM JIT backend for faust-rs: what onda does, and how faust-rs could do it (2026-11-23)

Status: phases L0 to L5 implemented and L6 closed (2026-11-23, §7.1–7.8): the FIR →
LLVM JIT is bit-identical to the interpreter on the self-contained corpus
and passes the impulse tests 133/133. The libfaust LLVM C/C++ API uses its
canonical names, with `-mem0` and both memory-manager entry points, and the
backend is reachable from libfaust-rs and the `faust` crate. Factories are
written and read back as bitcode, IR and machine code (133/133 through each).
L5 measured the backend against libfaust-LLVM: with `noalias` and exact
intrinsics it reaches 0.82 of libfaust-LLVM's throughput (0.98 with the
experimental fast math) and 1.03 of clang `-O3` on the same FIR
([report](llvm-jit-performance-report-2026-11-23-en.md)). Open: D3 (fast
math, decided since: no fast math by default), `faustprobe --engine llvm`
(§7.5, done since: §7.9). L6 (SLEEF) was closed as not justified (§7.8,
D5). D1 was decided and `faust-rs -lang llvm` implemented (§7.10).

## 0. Summary

[onda](https://github.com/onda-lang/onda) (v0.9.2, commit `dcdf2eaf`) is a
Rust audio-DSP compiler. Its native backend, the `onda_codegen_llvm` crate,
JIT-compiles through **LLVM 21's ORC `LLJIT`, driven from Rust through the raw
C API of `llvm-sys` 211**. It adds a 40-line C++ shim and a pinned, statically
linked LLVM that it builds and publishes itself. It does not use `inkwell`,
the legacy MCJIT or textual IR. Its IR is built directly with the
`LLVMBuild*` builder calls, then optimized by the new pass manager with the
host `TargetMachine`. It is then handed to an `LLJIT` instance owned by an
RAII Rust object. The same module path also emits relocatable objects for
cross targets.

The same design suits faust-rs. FIR plays the part of onda's MIR. The FIR →
native lowering, the `dsp` struct layout, the host math inventory, the
foreign-function registry, the `-mem0` analysis and the FIR-derived runtime
descriptor already exist for the Cranelift backend and can be reused. The C
and C++ API of a faust-rs LLVM backend can carry the **canonical libfaust
LLVM names** (`createCDSPFactoryFromString`, `llvm_dsp_factory`, ...), which
no faust-rs crate exports today. Hosts written for libfaust-LLVM would then
link unchanged, which closes DIFF-GAP-010.

The recommendation:

- a new adapter crate `crates/llvm-ffi` behind a cargo feature that is off by
  default;
- `llvm-sys` with onda's link-mode `build.rs` and RAII wrappers;
- FIR → LLVM IR through the builder API;
- target-aware `default<O3>`, then one ORC `LLJIT` per factory;
- the libfaust LLVM C and C++ API on top.

The work is laid out as phases L0–L6 (§7), and §9 lists five decisions that
belong to the user.

## 1. Why faust-rs would want an LLVM backend

1. **API parity (DIFF-GAP-010).** The C++ `llvm_dsp` / `llvm_dsp_factory` API
   (`architecture/faust/dsp/llvm-dsp.h`, `llvm-c-dsp.h`) is what most libfaust
   hosts embed, for instance live-coding environments, plugin hosts and
   language bindings. faust-rs offers `interpreter_dsp` and a Rust-only
   `cranelift_dsp` with different symbol names (`createCCraneliftDSPFactoryFromString`).
   A host written for libfaust-LLVM cannot switch to faust-rs today without
   source changes.
2. **Speed of the generated code.** Cranelift is a fast, lightly optimizing
   code generator. It has no loop vectorizer, no LICM comparable to LLVM's,
   and no target cost model for SIMD. The measurements so far, made on the
   Cranelift and wasm backends, put the generated code behind clang-compiled
   C++. See the faust-coopiano `pow(x, 2)` case in
   [journal 2026-10-16](journal/2026-10-16.md) and the compute figures in
   [wasm-compute-speed-analysis-and-plan-2026-10-16-en.md](wasm-compute-speed-analysis-and-plan-2026-10-16-en.md).
   An LLVM JIT running `-O3` with the host CPU features should reach C++-like
   performance in-process, `-vec` mode included.
3. **Compile time on very large functions.** Cranelift's `regalloc2`
   backtracking allocator dominates the compile time of huge `compute`
   functions: 91 % of the samples, and ×35 for ×4 of code
   ([long-fir-iir-compile-cost-plan-2026-10-25-en.md](long-fir-iir-compile-cost-plan-2026-10-25-en.md) §5.2).
   LLVM has its own super-linear passes, so this is **not** a claimed win, only
   a second engine to measure against (§8).
4. **True serialization and AOT.** The C++ API reads and writes bitcode,
   textual IR, machine code and object files. The Cranelift "bitcode" in
   faust-rs is a source-backed payload that rebuilds the factory
   (registry: "It is not LLVM bitcode"). LLVM provides the real formats.

The costs are real too: a heavy native dependency, LLVM version churn, binary
size, CI complexity and per-DSP JIT latency (§8).

## 2. How onda uses LLVM

Paths are relative to the onda repository.

### 2.1 Dependency and linking

- `crates/onda_codegen_llvm/Cargo.toml`: `llvm-sys = "211.0.0"` (the major
  version encodes LLVM 21.1), optional behind a feature `llvm-orc`, with
  features `no-llvm-linking` and `disable-alltargets-init`. `llvm-sys` thus
  supplies only the Rust declarations. onda's own build script does the
  linking and the target initialization.
- `build.rs` reads `LLVM_SYS_211_PREFIX`, which must name an LLVM 21 install
  with headers and libraries, and `ONDA_LLVM_LINK_MODE=auto|shared|static`:
  - **shared**, when a `libLLVM-C` dylib / `LLVM-C.dll` exists: it links
    `dylib=LLVM-C`, and on Windows copies the DLLs next to the test binaries;
  - **static** otherwise: it asks `llvm-config --link-static --libnames` for
    the components `core orcjit native passes`, plus the code generators of
    the AOT targets actually built (`X86`, `AArch64`, `ARM`, `WebAssembly`),
    links those archives and the `--system-libs`, then `c++` / `stdc++`.
- The LLVM itself comes from `deps/llvm-bootstrap`, a git submodule that is
  also a release repository. It builds pinned LLVM `llvmorg-21.1.2` as a
  **static, minimal** package: Release, no assertions, no zlib/zstd/libxml2/
  terminfo, targets `X86;AArch64;WebAssembly`, the `/MT` CRT on Windows and a
  macOS 11.0 deployment target. It publishes one archive per host. CI
  downloads the prebuilt archive (`scripts/bootstrap-llvm.sh`,
  `scripts/use-llvm-env.sh --flavor prebuilt`). Local builds default to
  building it from source.

### 2.2 The C++ shim and the gaps of the C API

The C API is almost enough. Three things are not covered:

- **Target initialization.** `LLVMInitializeAll*` are `static inline` in
  `llvm-c/Target.h`, so they need a compiled C or C++ unit.
  `native/target.cpp`, compiled by `cc` against the LLVM headers, exports
  `onda_initialize_codegen_targets()`. It is placed in onda's own archive
  because "a wrapper in a later dependency archive fails with GNU ld". It runs
  once, under a `OnceLock` shared by the JIT and the AOT paths, because "LLVM's
  unsynchronized registry" must be initialized exactly once.
- **Resolved CPU features.** `LLVMGetHostCPUFeatures` returns only the
  overrides. The ISA selection for the vector math library needs the features
  implied by the CPU name, which the shim reads from `MCSubtargetInfo`
  (`onda_vector_math_features`, `onda_expensive_short_masked_memory`).
- **A binding missing from `llvm-sys` 211.0.0**:
  `LLVMOrcCreateNewThreadSafeContextFromLLVMContext`, declared by hand in
  `src/orc_backend/llvm_helpers.rs`. (`llvm-sys` 211.1.1 binds it, and
  drops `LLVMOrcThreadSafeContextGetContext`, which LLVM 21 removed; faust-rs
  requires 211.1.1, §7.1.)

### 2.3 Building the IR

`src/orc_backend/mir_native.rs` and its submodules (about 10 k lines) lower
validated MIR straight to LLVM with `LLVMBuild*`. Its main features:

- **One `LLVMContext` per compilation.** `build_native_module` creates the
  context and the module, sets the triple and the data layout from the target
  machine, lowers the types, and then computes the physical layouts (state,
  parameters, ports) **from the data layout**. The host-side runtime metadata
  therefore always agrees with the code.
- **Proven attributes.** It emits `noalias` / `readonly` on the host pointer
  parameters, integer `range` attributes from MIR range analysis, and
  `!alias.scope` / `!noalias` metadata separating the host buffers from the
  state regions (`state_alias.rs`).
- **Floating-point policy per instruction.** `LLVMSetFastMathFlags` sets either
  `LLVMFastMathAll` or a selected subset (`reassoc`, `contract`) according to
  a `FloatMathPolicy`. Fast math is **off** by default.
- **Exported entry points with the C calling convention.** It emits
  `onda_process`, `onda_processor_init`, `onda_event_<i>`, ...
- **Verification.** `LLVMVerifyModule` runs after emission and again after
  optimization.

### 2.4 Target machine and optimization

`src/orc_backend/jit_utils.rs`:

- `create_host_target_machine` builds the target machine from the default
  triple, `LLVMGetHostCPUName` and `LLVMGetHostCPUFeatures`, with
  `LLVMCodeModelJITDefault`. The AOT path instead resolves an explicit
  triple, CPU, features, relocation model, code model and ABI.
- `run_default_pass_pipeline` calls
  `LLVMRunPasses(module, "default<O3>", tm, options)`. The new pass manager
  receives the **target machine**, so the loop and SLP vectorizers use the
  real target cost model (TTI).

### 2.5 Vector math (SLEEF in bitcode)

`src/orc_backend/mir_native/vector_math.rs` and `math-kernel/`:

- The SLEEF 3.9.0 kernels (`sin cos tan tanh atan atan2 log exp exp2 pow`,
  f32/f64) are precompiled to **freestanding LLVM bitcode**, one module per
  ISA: SSE2, AVX, AVX2-128, AVX2, AVX-512, AArch64 AdvSIMD. The bitcode is
  embedded with `include_bytes!`. Nothing is downloaded or linked at build
  time.
- Calls carry VFABI mappings (`vector-function-abi-variant`), so the loop
  vectorizer can replace `sin` by `Sleef_*` variants. The declarations are kept
  alive through `llvm.compiler.used` until the vectorizer has run.
- **After** application optimization, the used kernels are parsed
  (`LLVMParseBitcodeInContext2`) and linked (`LLVMLinkModules2`), made
  internal, and the unused functions are removed. The helper bodies are never
  re-optimized under application fast math, which keeps SLEEF's accuracy
  bounds (`u35`/`u10`).
- Scalar tails still call the platform libm.

### 2.6 The JIT: ORC `LLJIT`

`compile_native_jit` in `mir_native.rs`:

1. `LLVMOrcCreateLLJITBuilder`, then a `JITTargetMachineBuilder` created from
   the host target machine
   (`LLVMOrcJITTargetMachineBuilderCreateFromTargetMachine`), then
   `LLVMOrcCreateLLJIT`.
2. It reads the JIT's triple and data layout
   (`LLVMOrcLLJITGetTripleString`, `...GetDataLayoutStr`) and builds the
   module for exactly those.
3. It optimizes and verifies the module, then links the vector helpers.
4. It registers the **scalar libm addresses as absolute symbols**
   (`LLVMOrcAbsoluteSymbols` + `LLVMOrcJITDylibDefine` on the main
   `JITDylib`). `build.rs` generates the `(name, address)` table from the same
   function list. Process symbol lookup would otherwise fail on Windows with a
   static CRT.
5. It wraps context and module in a `ThreadSafeContext` / `ThreadSafeModule`
   and adds them with `LLVMOrcLLJITAddLLVMIRModule`.
6. It calls `LLVMOrcLLJITLookup` for each entry point and `transmute`s the
   address to an `unsafe extern "C" fn` type.

There is **one `LLJIT` per compiled program**. Dropping the program disposes
the `LLJIT` and frees its code.

### 2.7 Ownership and threads

- `OwnedLlvm<T>` is a generic RAII guard: a value plus its
  `unsafe extern "C" fn(T)` disposer. It has `get()` and `release()` for the
  ownership transfers (module → thread-safe module → JIT).
- `NativeOrcProcess { lljit, process, init, events, .. }` disposes the
  `LLJIT` in `Drop`. It is declared `Send + Sync` with written `SAFETY`
  arguments. All `LLJIT` mutation finishes before publication. The entry
  points are immutable code addresses. Each call receives disjoint
  host-owned storage. The `Arc` owner keeps the `LLJIT` alive while any caller
  can still hold an entry point.
- There is no global lock. Each compilation has its own context, so
  compilations can run in parallel. Only target initialization is serialized.

### 2.8 AOT objects

The same `build_native_module` runs for a resolved target. Then
`LLVMTargetMachineEmitToMemoryBuffer(..., LLVMObjectFile, ..)` produces the
object bytes, and onda validates them: object format, and for wasm, the
custom sections. The supported targets are Linux and macOS x64/arm64, Windows
x64 MSVC, and wasm32.

### 2.9 Tests and CI

The crate has unit tests over IR text (it checks that `noalias`,
`!alias.scope` and the expected intrinsics appear) and integration tests
(`math_policy`, `vector_math`, `slice_optimization`, `target_initialization`,
`dsp_optimizations`, ...). CI pins `LLVM_VERSION: 21.1.2`, bootstraps the
prebuilt archive on Linux, macOS and Windows, and runs these tests on all
three, plus an LLVM-versus-Binaryen parity job.

### 2.10 What does not transfer

The following are specific to onda's language and do not map to Faust: the
12-argument host ABI, the event and delegate payloads, the runtime failure
statuses, task continuations and state snapshots. faust-rs has its own
contract (`dsp` struct and lifecycle, §4).

## 3. How the C++ reference does it

`compiler/generator/llvm/` on the pinned branch (`8eebea429`):

- **IR**: `llvm_instructions.hh` (1 468 lines) is a FIR visitor over
  `IRBuilder`. The `dsp` is a named struct `struct.dsp<cn>`. Locals are
  `alloca`s, which `mem2reg`/SROA promote later. Math uses intrinsics
  (`sqrt`, `fabs`, `floor`, `ceil`, `rint`, `round`, `exp`, `log`, `log10`,
  `cos`, `pow`, ...) or `Builtin`-attributed libm calls. Pointer parameters get
  `noalias` "for non paired arguments". `-fm` maps math functions to
  `fast_*` names.
- **Emitted functions**: `allocate<cn>`, `destroy<cn>`,
  `instanceConstants<cn>`, `instanceClear<cn>`, `classInit<cn>`,
  `staticInit<cn>`, `compute<cn>` and `getJSON<cn>`. The UI and metadata are
  **not** code: `llvm_dsp` decodes the JSON returned by `getJSON` with
  `JSONUIDecoder`. This is also how a factory reloaded from bitcode or machine
  code gets its interface back (`findJSON(fModule)`).
- **Fast math is on by default.** It is set both on the `IRBuilder`
  (`FastMathFlags`) and in the JIT `TargetOptions` (`UnsafeFPMath`,
  `NoInfs`, `NoNaNs`, `AllowFPOpFusion::Fast`), unless `FAUST_LLVM_NO_FM` is
  set. `NoSignedZerosFPMath` is set unconditionally and the denormal mode is
  IEEE.
- **Engine**: legacy **MCJIT** through `EngineBuilder`
  (`llvm_dynamic_dsp_aux.cpp`), with `CodeGenOptLevel::Aggressive`, MCPU from
  the target string or `sys::getHostCPUName()`, and an `ObjectCache` for the
  machine-code round trip. The IR pipeline is
  `PassBuilder::buildPerModuleDefaultPipeline(O<n>)`. The `PassBuilder` is
  constructed **without a `TargetMachine`** (`PassBuilder PB;`). If that
  reading is right, the C++ middle end vectorizes with the default TTI rather
  than the host cost model. This should be confirmed by measurement before it
  is relied on (§8).
- **Foreign functions**: `registerForeignFunction(name)` only records a name.
  MCJIT then resolves it among the process's symbols.
- **API families** (`llvm-dsp.h`): create a factory from a file, a string,
  signals or boxes; the SHA-key cache; `deleteDSPFactory` and
  `deleteAllDSPFactories`; `startMTDSPFactories`; read and write
  bitcode / IR / machine code (string and file); `writeDSPFactoryToObjectcodeFile`;
  `getDSPMachineTarget`; `registerForeignFunction`; the memory manager. The C
  versions are in `llvm-c-dsp.h`, a global `LOCK_API` mutex serializes the
  API, and a `-1` opt level means "maximum".

Note: the pinned reference binary on this machine (`RUST/faust/build/bin/faust`)
is built without LLVM (`otool -L` shows only libc++ and libSystem). An LLVM
oracle would need a separate LLVM-enabled build.

## 4. What faust-rs already has

| Piece | Where | Reuse for LLVM |
|---|---|---|
| FIR after scheduling and `fir::schedule` | `crates/fir`, `crates/transform` | the input, as for Cranelift and wasm |
| FIR → native lowering, by node kind | `crates/codegen/src/backends/cranelift/lowering.rs` (≈7 k lines in the module) | the case analysis and the subset pre-check (`subset.rs`) carry over one-to-one; only the instruction builder changes |
| `dsp` struct layout plan | `cranelift::StructLayoutPlan`, `jit_data.rs` | cross-check against the offsets LLVM computes from its data layout |
| Host math inventory | `cranelift/host.rs` (`HOST_MATH`, 65 C symbols) + `foreign_call::libm_functions()` (28) | which math calls become intrinsics and which become symbol registrations |
| Foreign-function registry | `cranelift-ffi` `registerCCranelift*`, `ExternFunction`, `extern_data_symbols` | the same name → address map, defined as ORC absolute symbols |
| `-mem0` analysis | `codegen::memory_layout::analyze_mem0` | backend-independent already |
| FIR-derived runtime descriptor (UI, meta, init/reset) | `crates/cranelift-ffi/src/runtime.rs` | covers UI and metadata on the compile path without a JSON decoder |
| Factory cache, SHA keys, error and diagnostics plumbing | `cranelift-ffi/src/cache.rs`, `factory.rs`, `ffi-common` | generalize or copy |
| Lifecycle contract and its conformance test | `porting/backend-lifecycle-contract-en.md` | mandatory before any gate (AGENTS §5) |
| Impulse harness, 8 backends, 133 DSPs | `tests/impulse-tests`, `crates/impulse-runner` | the parity gate for a 9th backend |
| Safe Rust API | `crates/faust` (`Backend` enum) | a `Backend::Llvm` behind a feature |
| `faustprobe` | `crates/cranelift-ffi/src/bin/faustprobe` | an `--engine llvm` option for timing comparisons |

`crates/codegen/src/backends/llvm/mod.rs` is a 17-line placeholder that only
reserves the identifier `llvm`.

## 5. Proposed design

### 5.1 Where the code goes

The workspace sets `unsafe_code = "forbid"`, and `ffi-boundary-check` allows
`unsafe` only in the adapter and distribution crates. Every `llvm-sys` call
is `unsafe`, so the backend **cannot live in `codegen`**, where Cranelift
lives because `cranelift-jit` is a safe Rust API.

Proposal: a new adapter crate **`crates/llvm-ffi`**, added to
`ADAPTER_CRATES` and `UNSAFE_ALLOWLIST`. Its internal modules:

- `sys/`: the RAII guards (an `OwnedLlvm<T>` as in onda), error conversion,
  the C++ shim build, the target initialization `OnceLock`;
- `lower/`: FIR → LLVM IR, organized like `cranelift/lowering.rs`;
- `jit.rs`: the ORC `LLJIT` factory object;
- `factory/`, `instance/`: the C and C++ API (§5.7);
- `serialize.rs`: bitcode, IR, machine code, objects (§5.8).

`faust-ffi` (libfaust-rs) and `faust` gain an optional `llvm` feature that
re-exports it.

One consequence must be settled (decision **D1**): the `faust-rs` CLI lives in
`crates/compiler`, a core crate, which may not depend on an adapter. A
`-lang llvm` that writes `.ll`, `.bc` or `.o` files must therefore either (a)
be a binary of `llvm-ffi`, as `faustprobe` is a binary of `cranelift-ffi`, or
(b) go through an optional registration hook in `compiler`, or (c) justify an
`unsafe` exception for a core crate `llvm-codegen`. The recommendation is
(a): `-lang llvm` is a feature build, as in C++, where it only exists when
libfaust is built with LLVM.

### 5.2 Dependency and build

- `llvm-sys` with `no-llvm-linking` and `disable-alltargets-init`, and a
  `build.rs` ported from onda's: `LLVM_SYS_<NNN>_PREFIX`, `auto|shared|static`
  link mode, a minimal `llvm-config` component list (`core orcjit native
  passes`, plus the AOT code generators actually built), and `c++` / `stdc++`
  for static builds.
- The feature `llvm` is **off by default**. Without it, `build.rs` returns
  early and the crate builds to a stub, so `cargo clippy --workspace
  --all-targets` and `cargo test --workspace` keep working on machines and CI
  runners without LLVM. Clippy `--all-features` must therefore not be used in
  the default gates.
- The LLVM version is decision **D2**. Pinning one major keeps one
  `llvm-sys` and one set of C API signatures. LLVM 21 matches both onda and
  the `LLVM_VERSION_MAJOR >= 21` code in the C++ reference.
  `llvm-sys-211.0.0` is the one in the local cargo registry, and newer majors
  should be checked on crates.io before choosing. For local development,
  MacPorts `llvm-21` (present on this machine under
  `/opt/local/libexec/llvm-21`), Homebrew `llvm@21` and apt.llvm.org
  `llvm-21-dev` all provide shared installs. Distribution builds want a
  static, minimal LLVM like onda's `llvm-bootstrap`.
- The C++ shim (`native/shim.cpp`, compiled with `cc`) holds the target
  initialization and, if needed, the resolved-feature queries. It is the only
  C++ in the crate. Its archive must come before the LLVM archives on the
  link line (the GNU ld trap from §2.2).

### 5.3 FIR → LLVM IR

The lowering mirrors `cranelift/lowering.rs` node by node, with these choices:

| FIR | LLVM |
|---|---|
| `dsp` struct (globals) | named struct `struct.dsp<cn>`; field offsets read back with `LLVMOffsetOfElement` from the JIT's data layout, then fed to the runtime descriptor; a structural test checks them against `StructLayoutPlan` |
| locals, loop counters | `alloca` in the entry block (promoted by `mem2reg`/SROA, as in C++) |
| `for` / `while` / `if` | basic blocks; FIR `Select2` → `select` |
| scalar arithmetic, casts, compares | `LLVMBuild*`; `-double` picks `double` for `FAUSTFLOAT` |
| `sqrt fabs floor ceil rint round trunc fma min max copysign` | intrinsics (`llvm.sqrt.*`, ...) |
| the other math (`sin`, `exp`, `pow`, ...) | C symbol calls marked `Builtin`, resolved by ORC from the `HOST_MATH` + `libm_functions` inventory (§5.5) |
| integer powers | already `faustpower` helpers in FIR (DIFF-BEH-022), nothing to do |
| tables, `rdtable`/`rwtable`, `-mem0` slots | globals or struct fields; `-mem0` pointer slots as in Cranelift |
| foreign functions / `fvariable` | external declarations resolved by the registry |
| `compute(dsp*, count, inputs**, outputs**)` | `noalias` on the pointer parameters (as C++ does), `nounwind` |

**Emitted functions.** They follow the lifecycle contract and the C++ names:
`instanceConstants<cn>`, `instanceClear<cn>`, `classInit<cn>`,
`staticInit<cn>`, `compute<cn>`, `getJSON<cn>`, and
`allocate<cn>` / `destroy<cn>` when no memory manager is in charge. `init`
and `instanceInit` are composed host-side from these, as the Cranelift
runtime already does. Emitting `getJSON` in the module, as C++ does, is what
makes bitcode and machine-code reloading self-contained (§5.8).

**Floating point** is decision **D3**:

- (a) C++ parity: fast-math flags on every FP instruction by default, with a
  way to turn them off;
- (b) numerical agreement with the interpreter and Cranelift: no fast math by
  default, and fast math on request.

Option (b) keeps the impulse-tests comparison and the `opt0` versus `optmax`
check meaningful; option (a) matches what libfaust-LLVM users get today. In
both cases the denormal mode stays IEEE, and `-ftz` is handled in FIR as for
the other backends.

### 5.4 Optimization

- The host `TargetMachine` is built from the default triple,
  `LLVMGetHostCPUName` and `LLVMGetHostCPUFeatures`, or from the CPU named in
  the C++ `target` string (`getDSPMachineTarget` format).
- The pipeline is `LLVMRunPasses(module, "default<O{n}>", tm, opts)` **with
  the target machine**, so vectorization uses the host cost model. The C++
  `opt_level` maps as `-1` → 3, then 0..3.
- `LLVMVerifyModule` runs after emission in every build, as the FIR verifier
  does on the FIR side.
- `FAUST_LLVM1`/`FAUST_LLVM2`-style dumps of the IR before and after
  optimization, behind the existing debug options, help diagnose regressions.

### 5.5 The JIT engine

The engine follows onda's six steps (§2.6): an `LLJIT` per factory, a
`JITTargetMachineBuilder` from the host target machine, a `ThreadSafeModule`,
`AddLLVMIRModule`, a lookup of each lifecycle symbol, and disposal in `Drop`.

**Symbol resolution:**

- The math inventory and the registered foreign functions are defined as
  **absolute symbols** in the main `JITDylib`, from the same tables the
  Cranelift registration reads. This is explicit, works with a static Windows
  CRT, and keeps the precedence rule documented in DIFF-BACK-001: host
  registrations come first and may replace a libm function.
- `LLVMOrcCreateDynamicLibrarySearchGeneratorForProcess` is added after them.
  It reproduces the C++ semantics of `registerForeignFunction` (name only,
  resolved among the process's symbols) for the libfaust-compatible API.

**One `LLJIT` per factory** is the simplest safe model: dropping the factory
frees the code. Creating an `LLJIT` costs a few milliseconds. If that shows
up in measurements, the alternative is one shared `LLJIT` with a `JITDylib`
and a `ResourceTracker` per factory (`LLVMOrcResourceTrackerRemove`). Measure
before choosing it.

### 5.6 Ownership and threads

The model is onda's:

- RAII guards for every LLVM handle;
- one `LLVMContext` per compilation, which allows parallel factory creation;
  the C++ `LOCK_API` global mutex becomes unnecessary, and the factory cache
  keeps its own lock;
- target initialization in a `OnceLock`;
- the compiled-code owner declared `Send + Sync` with written `SAFETY`
  arguments, held by an `Arc` that every instance shares, so no instance can
  outlive the code.

The `faust` crate's existing `Send`/`Sync` reasoning for `Dsp` extends to the
new backend.

### 5.7 The C and C++ API

The C and C++ API exports the **libfaust LLVM names**:

- C: `createCDSPFactoryFromString`/`FromFile`/`FromSignals`/`FromBoxes`,
  `getCDSPFactoryFromSHAKey`, `deleteCDSPFactory`, `createCDSPInstance`,
  `readCDSPFactoryFromBitcode`, ..., `getCDSPMachineTarget`,
  `registerCForeignFunction`;
- C++: the `llvm_dsp_factory` and `llvm_dsp` classes of `llvm-dsp.h`, through
  a C++ wrapper over the C entry points with its headers, as
  `cranelift-ffi` does with `cpp/cranelift-dsp.cpp` and
  `include/cranelift-dsp.h`.

Each family gets a `1:1` / `adapted` / `deferred` status in a parity matrix,
modeled on `cranelift-dsp-ffi-parity-matrix-en.md`. Known adaptations up
front:

- the `target` string format;
- the opt level;
- machine code not portable across LLVM majors, which is also the case in
  C++.

Exporting the same symbols as C++ libfaust has one consequence: a process
cannot load both libfaust and an LLVM-enabled libfaust-rs. This is a
packaging rule (one or the other), to be stated in the registry entry.

### 5.8 Serialization

| C++ family | faust-rs LLVM |
|---|---|
| `writeDSPFactoryToBitcode` / `read...` | `LLVMWriteBitcodeToMemoryBuffer` / `LLVMParseBitcodeInContext2`, then the normal optimize + JIT path |
| `writeDSPFactoryToIR` / `read...` | `LLVMPrintModuleToString` / `LLVMParseIRInContext` |
| `writeDSPFactoryToMachine` / `read...` | object bytes from `LLVMTargetMachineEmitToMemoryBuffer`, reloaded with `LLVMOrcLLJITAddObjectFile`; the target string is checked against the host |
| `writeDSPFactoryToObjectcodeFile` | the same object bytes written to a file, for any target LLVM was built for (onda's AOT path) |

A factory read back from any of these has no FIR, so its runtime descriptor
must come from the module. That means the `getJSON<cn>` function (C++
parity), plus a **JSON → runtime-descriptor decoder**, the counterpart of
`JSONUIDecoder`. faust-rs has none today; it is new work for phase L4.
(As implemented, §7.6: an embedded manifest replaces both, since the JSON
alone does not give the struct offsets a native instance needs.)

### 5.9 SLEEF vector math (optional)

Without a vector math library, a `-vec` loop that calls `sin` or `exp` stays
scalar. onda's approach (§2.5) works: freestanding SLEEF bitcode per ISA,
embedded, mapped through VFABI, linked after optimization, never re-optimized.
SLEEF is under the Boost license. This is phase L6, to undertake only if the
L5 measurements show that transcendental-heavy loops are where the time goes.
It changes numerical results within SLEEF's documented ULP bounds, so it
needs its own registry entry and an opt-in.

## 6. Validation

- **Lifecycle conformance test** for the `llvm` backend (AGENTS §5) before
  any gate: `init = classInit → instanceInit`, `instanceInit` order,
  `instanceInit` does not call `classInit`, no ad-hoc clearing, and compiled
  `instanceConstants` authoritative.
- **Structural tests** on the IR text, as onda does: `noalias` on `compute`'s
  pointers, intrinsics where expected, no fast-math flags under D3(b), the
  layout offsets equal to `StructLayoutPlan`.
- **Impulse tests**: the 133 DSPs through a 9th runner, to reach 133/133 as
  the other eight backends do.
- **`opt_level=0` versus `opt_level=max`** on a representative subset
  (AGENTS §5, optimization-sensitive paths).
- **Differential tests** against Cranelift and the interpreter, which share
  the FIR. An LLVM-enabled C++ build would be the libfaust oracle (§3, last
  note).
- **Performance**: `faustprobe --time` with the Cranelift and LLVM engines on
  the existing benchmark programs (coopiano voice, the tf2 cascade and
  `fi.iir` from the compile-cost plan, the wasm-speed bank), scalar and
  `-vec`, plus a clang `-O3` build of the C++ output as the ceiling. Record
  JIT time and compute time separately.
- **Compile budget**: the LLVM JIT is not on the gate's default path. A
  separate, LLVM-feature-only measurement of JIT time per DSP keeps the cost
  visible without making the gate depend on LLVM.
- **CI**: one feature job on Linux and macOS (shared LLVM from the package
  manager) to start, and Windows later with a prebuilt static archive. The
  existing jobs stay LLVM-free.

## 7. Phases

Each phase lists its deliverable and its pass criterion.

| Phase | Deliverable | Pass criterion |
|---|---|---|
| **L0** build skeleton | `llvm-ffi` crate, `llvm` feature, `build.rs` (shared and static), C++ shim, a hand-built `add(f32,f32)` JIT-ed and called; CI feature job on Linux | all default gates unchanged and LLVM-free; the feature job green; `ffi-boundary-check` OK with the new adapter |
| **L1** scalar core | FIR → IR for scalar `compute` and the lifecycle functions, runtime descriptor reused, `LLVMVerifyModule`, `getJSON` emitted | lifecycle conformance test; layout cross-check test; a dozen corpus DSPs match the interpreter sample for sample (fast math off) |
| **L2** full FIR coverage | tables, foreign functions and variables, `-double`, `-vec`, soundfiles, clocked domains (`-mem0` moved to L3 on 2026-11-23, §7.3) | impulse 133/133; `opt0`/`optmax` parity; a subset pre-check that refuses rather than stubs (no silent no-op `compute`) |
| **L3** API | libfaust LLVM C and C++ API, factory cache, `Backend::Llvm` in `faust`, `faustprobe --engine llvm`, parity matrix; `-mem0` with the memory-manager API and its JSON description | API tests mirroring the Cranelift ones; a host written for libfaust-LLVM builds against libfaust-rs unchanged; DIFF-GAP-010 narrowed or closed |
| **L4** serialization | bitcode, IR, machine code, object files; JSON → descriptor decoder | round-trip tests (write, read, identical output); machine code refused on a target mismatch |
| **L5** performance | target-aware O3, `noalias`, alias scopes if they pay; benchmark report | the report in `porting/`; a baseline for JIT time recorded |
| **L6** (optional) | SLEEF vector math | only if L5 shows that transcendental loops dominate; ULP bounds documented; opt-in |

### 7.1 L0 as implemented (2026-11-23)

What landed:

- `crates/llvm-ffi`, an adapter in `ffi-boundary-check` with an `unsafe`
  opt-in; public surface `is_available`, `llvm_version`, `self_test`,
  `LlvmError` (`docs/code-graphs/public-api-baseline.txt`).
- `llvm-sys` 211.1.1 with `no-llvm-linking` and `disable-alltargets-init`, so
  its own build script never looks for LLVM.
- `build.rs`:
  - finds LLVM through `LLVM_SYS_211_PREFIX` or `llvm-config-21` /
    `llvm-config` on `PATH`, and refuses any major but 21, read from
    `llvm/Config/llvm-config.h`;
  - `FAUST_LLVM_LINK_MODE=auto|shared|static`: shared links what
    `llvm-config --link-shared --libs` names (the monolithic `libLLVM-21`),
    plus an rpath for the crate's own tests; static links the components
    `core orcjit native passes` and their system libraries;
  - with no `llvm-config`, as in the Windows installers, shared mode links
    `LLVM-C.lib`;
  - emits the shim archive before the LLVM ones.
- `native/shim.cpp`: `faust_llvm_initialize_native_target`, behind a
  `OnceLock` in `src/sys.rs`.
- `src/jit.rs`:
  - `HostJit`, an ORC `LLJIT` from `LLVMOrcJITTargetMachineBuilderDetectHost`,
    disposed of in `Drop`;
  - `Module`, a module with its own context, made for the engine's triple
    and data layout, and verified;
  - moving a module in through a thread-safe context and module;
  - the lookup;
  - `self_test`, which runs `float add(float, float)` and checks
    `add(1.5, 2.25) == 3.75`.
- CI job `llvm_backend` (Ubuntu 24.04, apt.llvm.org `llvm-21-dev`): clippy
  with the feature, then the tests in shared and in static mode.

Decision D2 is taken provisionally as LLVM 21, the recommendation; the
distribution form (static minimal versus system shared) stays open, since
`build.rs` supports both.

Validation on macOS arm64 with MacPorts `llvm-21` (21.1.8):

- 8 tests pass with the feature, in shared mode and in static mode; the
  static test binary has no `libLLVM` dependency;
- the stub test passes without the feature;
- the workspace fmt, clippy and tests pass, and so do the five structure
  gates.

The CI job could not be run locally; its first run is the check of the
pass criterion "feature job green".

Findings:

- **System libraries.** A static LLVM's `--system-libs` can name `-lzstd` or
  `-lxml2` without a directory: MacPorts keeps them in `/opt/local/lib`.
  `build.rs` looks for them in the `lib` directories of the prefix's
  ancestors, and `FAUST_LLVM_SYSTEM_LIB_DIRS` adds others.
- **Shared libraries are found through rpath.** The shared `libLLVM` of
  MacPorts has the install name `@rpath/libLLVM.dylib`, so a test binary
  without an rpath does not start. The `rustc-link-arg` rpath reaches only
  this package's targets: a dependent that links LLVM shared (`faust-ffi`,
  `faust` in L3) must handle its own loader path.
- **Windows** is untried.

### 7.2 L1 as implemented (2026-11-23)

What landed in `crates/llvm-ffi`:

- **`src/lower/`**, the FIR → LLVM IR lowering (`mod.rs` for the module,
  `function.rs` for the statements, `expr.rs` for the expressions, `ir.rs`
  for the types and conversions):
  - the `dsp` struct is a named LLVM struct, and its offsets come from the
    data layout;
  - static tables are module globals: constant for a `DeclareTable`, zeroed
    and writable for an array `DeclareVar` filled by `staticInit`;
  - every FIR function with a body becomes `<name><class>`, as in the C++
    LLVM backend, except `buildUserInterface` and `metadata`;
  - locals are entry-block `alloca`s, promoted by `mem2reg`;
  - generated-table sub-modules are flattened first, their state merged into
    the struct, as for Cranelift.
- **`src/opt.rs`**: `default<O{n}>` with the host target machine.
- **`src/dsp.rs`**: `LlvmDspFactory` (`from_source`, `from_fir`) and
  `LlvmDspInstance`. The instance has the lifecycle of the contract,
  `compute`/`compute_f64` that check the buffers, and `field`/`set_field`
  for scalar struct fields.
- **`codegen::backends::cranelift::resolve_native_host_call`**, a new public
  function: it exposes the Cranelift host-function inventory with addresses,
  so both JITs call the same `sinf`. The JIT defines these functions as
  absolute symbols under `faust.host.<symbol>` and adds the process symbol
  search for what LLVM emits itself (`memset`, `memmove`, `fmodf`).

Semantic choices, all aimed at bit-identical results with the interpreter
and Cranelift (decision D3 stays open for the fast path):

- No fast-math flag is set anywhere.
- Math functions are called under private names, so LLVM cannot rewrite
  them as C library calls (`pow(2, x)` into `exp2`). The price is that no
  math intrinsic gets inlined or vectorized; L5 decides what to trade.
- Real → integer conversions use `llvm.fptosi.sat`, as Cranelift's
  `fcvt_to_sint_sat`.
- **Integer `/` and `%` follow the interpreter** where C is undefined:
  divisor 0 gives 0, and `MIN / -1` wraps. Shift amounts are taken modulo
  the width. LLVM's raw `sdiv`/`srem`/`shl` are undefined there, and x86
  `idiv` traps. The C++ LLVM backend emits them raw. The corpus case that
  found this is `rep_18_stream_wrappers` (a down-sampling counter
  `% int(x)` with `int(x) == 0`).
- A host math function is marked `memory(none) nounwind willreturn`. A
  host-registered foreign function is not.
- Struct field initializers are not replayed: the state is zeroed once and
  the compiled lifecycle bodies are authoritative (contract rule 5), as for
  Cranelift.
- The runtime descriptor of `cranelift-ffi` is **not** reused in L1, a
  change from the deliverable as planned. FIR carries
  `instanceResetUserInterface` as code, so the descriptor is needed only to
  replay UI and metadata callbacks, which is the L3 API.

Not lowered, and refused with `LlvmError::Unsupported` (never a stub):

- host-bound globals (`fvariable`), soundfiles;
- `-mem0`;
- `IteratorForLoop` / `DeclareBufferIterators`;
- `Quad` / `FixedPoint`.

These are L2.

Validation (`cargo test -p llvm-ffi --features llvm`, macOS arm64, MacPorts
LLVM 21.1.8, shared and static):

- **Interpreter parity, bit for bit**: every self-contained corpus program
  (230), at `O3`, each output sample's bits equal
  (`tests/interp_parity.rs`). Three exclusions, with their reasons:
  - `rep_42`: a component path that is relative to the file;
  - `rep_74`: the interpreter rejects the soundfile part these inputs give;
  - `rep_77`: `fvariable`.
- **`-double` parity** on every fourth program. `rep_78` (`float
  sinf(float)`) is excluded: the JITs narrow to `float` as C does
  (DIFF-BACK-001) and the interpreter does not. A dedicated test checks the
  narrowing against Rust's `f32::sin`.
- **`O0` against `O3`** on every eighth program: identical.
- **Lifecycle conformance** (`tests/contract.rs`): the digit fixture of the
  contract gives `1123` for `init` and `123` for `instanceInit`, and
  `instanceClear` alone runs only its body.
- **Layout**: field by field, the offsets equal Cranelift's
  `StructLayoutPlan` on every corpus program both backends compile (200 or
  more).
- **IR policy**: no fast-math flag; `@faust.host.sinf`, never `@sinf`;
  functions named `<name><class>`.
- **Refusal and threads**: `fvariable` is refused as `Unsupported`; wrong
  buffers are `Usage` errors; instances of one factory on four threads give
  identical outputs.

Observed in the optimized IR, kept for L5: a recursive state such as
`fRec0` is stored back to the struct at every sample inside the loop. LLVM
cannot prove that the output buffer does not alias the `dsp` struct, which
the C++ backend's `noalias` on `compute`'s pointers addresses.

### 7.3 L2 as implemented (2026-11-23)

What landed:

- **Soundfiles.** `LoadSoundfileLength`/`Rate`/`Channels`/`Buffer` read the
  C++ `Soundfile` struct as the Cranelift backend does (`lower/expr.rs`).
  The host installs the `Soundfile*` with
  `LlvmDspInstance::set_pointer_field`.
- **Foreign variables.** An `fvariable` is an external LLVM global under its
  C name. The JIT resolves it to a host binding
  (`LlvmCompileOptions::extern_variables`), else to a process symbol, as the
  C++ backend's MCJIT does; an unresolved one fails the factory. The
  Cranelift FFI has no `fvariable` binding.
- **Widgets.** `LlvmDspFactory::controls()` lists the widgets of FIR
  `buildUserInterface` (`src/ui.rs`): buttons, check buttons, sliders,
  bargraphs, soundfiles, each with its `dsp` field. This is the seed of the
  L3 `UIGlue` replay.
- **`LlvmDspFactory::from_file`**, with `-I` and the Cranelift factory's
  search-path rules.
- **`impulse-llvm`** (`src/bin/impulse_llvm.rs`, `required-features =
  ["llvm"]`), the counterpart of `impulse-cranelift`. It is registered as a
  normalized Clap entry point in `cli-parser-check`. The harness gains
  `Make.llvm` and the opt-in targets `make llvm`, `llvm-vec0`, `llvm-vec1`,
  `llvm-o0`, `llvm-ss<N>` and `llvm-vec<k>-ss<N>`.
- **The impulse-test soundfile fixture** (`TestSoundfile`) moved from
  `cranelift-ffi/src/probe/soundfile.rs` to `ffi-common/src/soundfile.rs`,
  so both runners share one fixture. `cranelift-ffi` re-exports it under
  its old path.
- **ORC session errors** are consumed by a reporter instead of being printed
  to stderr; they still fail the call that met them.
- **`-mem0`** is refused explicitly (`LlvmError::Unsupported`), and so is
  any option the backend would otherwise ignore. By the user's decision
  (2026-11-23) it moves to L3, next to the memory-manager API and the factory
  JSON its harness lane validates.

Already covered by L1, so L2 needed no lowering work for them:

- tables (`rdtable`, `rwtable`, generated tables through flattened
  sub-modules);
- registered foreign functions;
- `-double`;
- clocked domains (`ondemand`, `upsampling`, `downsampling`);
- the `-vec` FIR: no impulse program produced a construct the L1 lowering
  lacks (`IteratorForLoop` is still refused if it ever appears).

The pass criterion "a subset pre-check that refuses rather than stubs" is met
by construction: the lowering refuses any construct it does not know, and
there is no stub path at all.

Validation:

- **Impulse tests**, macOS arm64, MacPorts LLVM 21.1.8, `-double`, scalar
  prefix, `filesCompare -part` against the pinned C++ reference: **133/133**
  in every lane run:
  - the default (`default<O3>`);
  - `--opt-level 0`;
  - `-vec -lv 0` and `-vec -lv 1`;
  - `-ss 0`, `1`, `2` and `3`, scalar and with `-vec -lv 1`.

  The 133 programs take 12 s per lane with the release runner.
- **Contract tests**: an `fvariable` reads its host binding; an unbound one
  fails to compile; a soundfile reads the reference fixture bit for bit;
  `-mem0` is refused. The interpreter parity test keeps its three
  exclusions; `rep_77` (its `fvariable` has no binding) is the case these
  contract tests cover.

### 7.4 L3a as implemented (2026-11-23)

L3 is split in two:

- **L3a** (this section): the API;
- **L3b**: `-mem0` with both memory-manager entry points (user decision), the
  automated C++ header check, and `faustprobe --engine llvm`.

The function-by-function status is in
[`llvm-dsp-ffi-parity-matrix-en.md`](llvm-dsp-ffi-parity-matrix-en.md).

Decisions taken by the user on 2026-11-23:

- **D4 is the canonical libfaust names.** A process cannot load C++
  libfaust and an LLVM-enabled libfaust-rs together.
- **`-mem0` gets both entry points**: the C++ `setCMemoryManager` /
  `setMemoryManager` through the legacy adapter, and the versioned
  `faust_memory_manager` ABI.

What landed:

- **`crates/llvm-ffi/src/capi/`**, the C API of `llvm-dsp-c.h`, minus
  serialization (L4) and `setCMemoryManager` (L3b):
  - the factory cache is `ffi_common::FactoryCache`, with the reference's
    reference-count contract;
  - factories are built from file, string, signals and boxes;
  - the getters, `classCInit`, the instance lifecycle and `compute`;
  - `UIGlue`/`MetaGlue` replay;
  - `registerCForeignFunction`, a name resolved among the process's symbols
    with the types of its `ffunction` declaration (new
    `LlvmCompileOptions::process_functions`);
  - the shared globals are exported only with `standalone-capi-globals`.
- **`crates/llvm-ffi/include/llvm-dsp-c.h` and `llvm-dsp.h`**, the
  reference's declarations. The C++ classes are inline over the C API, as in
  `cranelift-dsp.h`.
- **The runtime descriptor** moved from `cranelift-ffi/src/runtime.rs` to
  `codegen::backends::runtime_descriptor` (public), shared by both JIT
  adapters; `cranelift-ffi` re-exports it under its old path.
  `LlvmDspFactory::controls()` now reads it.
- **`compiler::FirCompileOutput::top_level_meta`**: the global `declare`s,
  which FIR `metadata` lacks, for `metadata()` and the factory JSON. The field
  landed on `main-dev` with the Cranelift and interpreter fix (`69b7068d`),
  onto which this branch was rebased. As in that fix, the declares are part
  of the factory's cache key (two programs differing only by a declare lower
  to the same FIR), and `metadata()` lists them first. The keys C++ adds
  itself (`compile_options`, `filename`) are not replayed (DIFF-API-011).
- **`libfaust-rs` (`faust-ffi`)** gains an `llvm` feature that links the
  API; **`faust`** gains `Backend::Llvm` under its own `llvm` feature.

Validation:

- `tests/capi.rs`: 6 tests calling the C functions as a host, one of
  them for programs that differ only by a declare.
- The `faust` crate's API, DDSP and allocation tests run on three backends
  with `--features llvm`: 25 + 12 + 1 pass, so `compute` allocates nothing.
- A C++ client of `llvm-dsp.h`, built by hand against the debug
  `libfaust-rs` with `--features llvm`, ran correctly: `MapUI`, `metadata`
  with a global `declare`, the cache, and deletion.
- Impulse tests still 133/133.
- fmt, and clippy for every feature combination (`llvm`,
  `standalone-capi-globals`, `faust` and `faust-ffi` with `llvm`, and the
  workspace).
- The five structure gates.

Not yet automated: the C++ client check needs an LLVM-enabled
`libfaust-rs` in `xtask libfaust-export-check` (L3b). When `libfaust-rs` links
a shared LLVM, a host also needs LLVM's library directory on its loader path;
a static LLVM link avoids that.

### 7.5 L3b as implemented (2026-11-23)

What landed:

- **The `-mem0` layout** (`lower/`). The analysis's instance-buffer zones
  become pointer fields of the `dsp` struct, and its class static-table zones
  become pointer-slot globals, exported so the factory can find their
  addresses. Table accesses and `ShiftArrayVar` go through the loaded
  pointer. The analysis is the shared `codegen::memory_layout::analyze_mem0`
  with the `Cranelift` flavor, the native-JIT object model the LLVM struct
  follows; the plan checks that its DSP object zone holds the LLVM struct.
- **The runtime** (`src/memory.rs`, `dsp.rs`), the Cranelift FFI's model:
  - binding a manager describes the runtime-allocated zones once
    (`begin`/`info`/`end`); a manager cannot be replaced once storage
    exists, and rebinding the same one is a no-op;
  - the class zones are allocated with the first instance and their slots
    filled; each instance allocates its object and buffers through the
    manager, zeroed, and gives them back in reverse order;
  - `class_init` fills the class tables once per sample rate;
  - a `-mem0` factory makes no instance before a manager is bound;
    `LlvmDspFactory::create_instance` is now fallible.
- **Both entry points (user decision)**:
  - `setCLLVMMemoryManager(factory, const faust_memory_manager*,
    error_msg)`, the versioned ABI, a faust-rs extension as
    `setCCraneliftMemoryManager` is;
  - the C++ `setCMemoryManager(factory, MemoryManagerGlue*)`: allocate and
    destroy only, so no description, and each allocation's alignment
    checked;
  - in `llvm-dsp.h`, `llvm_dsp_factory::setMemoryManager(dsp_memory_manager*)`
    adapts the C++ manager to the versioned ABI, as the
    `cranelift_dsp_factory` wrapper does, so its `begin`/`info`/`end` receive
    the zones. `faust-memory-manager.h` is copied into
    `crates/llvm-ffi/include`, and a test keeps it identical to Cranelift's.
- **The factory JSON** carries the `memory_manager`/`memory_layout`/
  `compute_cost` blocks under `-mem0` (`backend: "llvm"`).
- **`impulse-llvm`** now drives the C API, as `impulse-cranelift` does. With
  `-mem0` it binds an auditing manager and writes `--json-output`. The
  harness gains `make llvm-mem0`.
- **`xtask libfaust-export-check`** gains an LLVM C++ client step
  (`crates/llvm-ffi/tests/header-smoke/llvm_cpp_client.cpp`), run when
  `LLVM_SYS_211_PREFIX` is set. It builds an LLVM-enabled `libfaust-rs` in its
  own target directory, so the export baseline stays the default one.

Validation:

- `tests/mem0.rs`:
  - no instance before a manager;
  - the output equals the non-`-mem0` factory's, bit for bit;
  - aligned storage, all of it given back, rebinding refused after
    allocation;
  - both C entry points and the JSON.
- `capi.rs` and `contract.rs` updated: `-mem0` is accepted, and the refusal
  test now uses an `IteratorForLoop`.
- Impulse tests through the C API: `make llvm` 133/133, and `make llvm-mem0`
  130/133 with the JSON checked.
- The LLVM C++ client ran correctly against an LLVM-enabled `libfaust-rs`:
  the cache, `MapUI`, the global `declare`s, and `-mem0` through
  `setMemoryManager` with every allocation given back.

Pre-existing problems on `main-dev`, both proposed as their own sessions:

- **The shared mem0 analysis rejects `DeclareDependency`** (the header of an
  `ffunction`), which fails `bs`, `echo_bug` and `math` in the LLVM and the
  Cranelift mem0 lanes.
- **`libfaust-export-check` fails in its libfaust C++ client** ("a long
  compile error was cut: 293 bytes"), so the check stops before reaching the
  LLVM step. The step was run by hand.

Both were fixed on `main-dev` (`daf70315` and `cb2b6a60`), and the branch
was rebased onto them: `make llvm-mem0` now passes 133/133, and
`libfaust-export-check` runs through to the LLVM C++ client step.

Not done: `faustprobe --engine llvm`. The probe's engine is built on the
Cranelift C API (23 calls, polyphony, compile diagnostics), so an LLVM engine
needs that layer abstracted first. Its use is the timing comparisons of L5.

### 7.6 L4 as implemented (2026-11-23)

What landed:

- **The embedded manifest** (`src/manifest.rs`). Every compiled module
  holds an exported constant C string, `faust_rs_llvm_manifest_v1`, with a
  JSON manifest:
  - the class name, the arities and the precision;
  - the target, `<triple>:<cpu>`;
  - the struct size and alignment, and each field's index, type, offset and
    `-mem0` flag;
  - the compiled lifecycle functions and the `faust.host.*` symbols;
  - the widgets, metadata and sample-rate fields of the runtime descriptor.

  It replaces both the `getJSON<cn>` function and the JSON decoder of §5.8:
  the factory JSON does not give the offsets a native instance needs. The
  C API adds a second global when it writes a factory,
  `faust_rs_llvm_api_v1`: the name, source, compile options, factory JSON
  and global `declare`s its getters return. Both are read by a JIT lookup,
  the same way for the three formats.
- **One construction path** (`dsp.rs`). `compile()` embeds the manifest,
  optimizes, keeps the optimized bitcode in the factory, and hands over to
  `assemble()`. A reader calls the same `assemble()`, from the manifest
  alone.
- **The writers and readers** (`src/serial.rs`, `jit.rs`, `opt.rs`):
  - the writers parse the kept bitcode into a fresh context, add the API
    global when given, and re-encode it, print it, or compile it to a host
    object (`LLVMTargetMachineEmitToMemoryBuffer`, host CPU and features);
  - a reader builds an engine and binds every host math function under
    `faust.host.<symbol>`, from the new
    `codegen::backends::cranelift::native_host_symbols` (the whole
    inventory, because an object links before its manifest can be read).
    It then binds the host functions and variables passed in its options,
    and the process's symbols;
  - for bitcode and IR, the reader checks the module's triple and data
    layout against the engine's, verifies the module, and re-optimizes it
    at the requested level, as C++ does. An object is linked as it is,
    with `LLVMOrcLLJITAddObjectFile`, and its manifest's target must be the
    host's;
  - bitcode is read with `LLVMParseBitcodeInContext`, the deprecated
    variant that returns a message: `LLVMParseBitcodeInContext2` reports
    through the context's default diagnostic handler, which exits the
    process on invalid input.
- **The Rust API**: `LlvmDspFactory::write_{bitcode,ir,object}` and
  `read_{bitcode,ir,object}`.
- **The C API** (`src/capi/serial.rs`): the twelve `read/writeCDSPFactory*`
  functions of `llvm-dsp-c.h`, under their canonical names and argument
  orders, including `readCDSPFactoryFromMachine(code, error_msg, target)`.
  Strings and files follow C++:
  - bitcode and machine-code strings are base64, and files hold the raw
    bytes;
  - a factory read back is keyed by the SHA-1 of what was read, so reading
    the same code twice returns the cached factory.

  `llvm-dsp.h` adds the C++ functions, and `writeDSPFactoryToObjectcodeFile`
  writes the machine-code object file.
- **`impulse-llvm --via bitcode|ir|machine`** renders the factory after a
  write and read through the C API. The harness gains `make
  llvm-via-bitcode`, `llvm-via-ir` and `llvm-via-machine`.

Limits, recorded in DIFF-API-011:

- **The host target only.** Only the native target is initialized, so a
  writer refuses another target (C++ recompiles for it). Cross-compilation
  belongs with the AOT work.
- **No `-mem0` factory is written.** Its struct holds pointers into the
  host's storage, which a reader cannot rebind yet.
- **A factory read from machine code writes machine code only**, the bytes it
  was read from, since it has no module.
- **Foreign code.** Host functions registered with an address must be given
  again to the reader. The format is faust-rs's own, so neither faust-rs nor
  C++ libfaust can read the other's files.

Validation:

- `tests/serial.rs`:
  - every format renders bit-identically to the compiled factory, with the
    same interface (arities, precision, struct size, controls with the
    bargraph);
  - a factory read from bitcode writes again; one read from machine code
    writes the same bytes and refuses bitcode;
  - `-double` survives;
  - refusals: invalid bitcode, IR and object, a module of another triple,
    a module without a manifest, `-mem0`;
  - the C API: strings and files of the three formats, the name, source and
    JSON preserved, the SHA-1 key, the cache hit on a second read, a foreign
    target refused, invalid base64, and `-mem0`.
- Impulse tests: `make llvm-via-bitcode`, `llvm-via-ir` and
  `llvm-via-machine`, 133/133 each against the C++ reference.
- The LLVM C++ client (`llvm_cpp_client.cpp`) round-trips the three string
  forms through `llvm-dsp.h`, in the LLVM step of `xtask
  libfaust-export-check`, which passes end to end since the rebase onto
  `main-dev` `daf70315` (§7.5).

### 7.7 L5 plan (2026-11-23)

User decisions for this phase:

- **The measuring tool** is one shared C++ harness, not `faustprobe
  --engine llvm`, which stays deferred.
- **Fast math (D3)** is measured as an experimental opt-in only. The default
  stays without it, bit-identical to the interpreter and Cranelift, and the
  report recommends a default.

Deliverables:

- **`jit-bench`** (`crates/llvm-ffi/bench/jit_bench.cpp`), built from one
  source against three libraries, so every backend is timed by the same
  code: `measure_dsp_real` of `faust/dsp/dsp-bench.h`, the code
  `faustbench-llvm -single` uses. It times factory creation (front end plus
  JIT), then compute throughput in MB/s. The three builds are:
  - upstream libfaust with LLVM (`faust/dsp/llvm-dsp.h`), the libfaust-LLVM
    reference;
  - libfaust-rs with LLVM (this crate's `llvm-dsp.h`);
  - libfaust-rs Cranelift (`cranelift-dsp.h`).

  `faustbench` (generated C++ built with clang `-O3`) is the ceiling.
- **A driver** in `tests/impulse-tests` (`Make.llvmbench`) that runs the
  corpus and writes one CSV.
- **Experiments**, each kept only if it pays and keeps parity:
  - `noalias` on `compute`'s buffers and the `dsp` pointer;
  - exact LLVM intrinsics in place of host calls (`llvm.sqrt`, `llvm.smin`,
    `llvm.minnum`, ...), added during the phase after the first campaign
    showed `min_i`/`max_i` calls in inner loops;
  - the target options of the JIT;
  - opt levels 0 to 3 for JIT time against compute time;
  - fast math as an opt-in.
- **The report**, `porting/llvm-jit-performance-report-2026-11-23-en.md`:
  compute and JIT time per backend, the effect of each experiment, a
  recommended default opt level and fast-math policy, and a recorded JIT-time
  baseline.

Pass criteria:

- the report and the JIT-time baseline are in `porting/`;
- every experiment kept passes the interpreter parity test
  (`tests/interp_parity.rs`) and `make llvm` 133/133, except the fast-math
  option, which is checked against a tolerance and stays off by default;
- no performance claim without a measurement in the report.

Outcome (2026-11-23), in
[`llvm-jit-performance-report-2026-11-23-en.md`](llvm-jit-performance-report-2026-11-23-en.md):

- **Kept**: `noalias` on the host entry points (+10 %), and 11 host math
  calls emitted as the LLVM intrinsics that compute exactly the same (+14 %).
  The geometric mean goes from 0.65 to 0.82 of libfaust-LLVM, and from 0.81
  to 1.03 of a clang `-O3` build of the same FIR. Interpreter parity, a
  new edge-value test of the intrinsics, and `make llvm`, `llvm-vec1`,
  `llvm-mem0` and `llvm-via-machine` (133/133 each) pass.
- **Opt-in**: fast math (`LlvmCompileOptions::fast_math`,
  `FAUST_RS_LLVM_FAST_MATH=1`) reaches 0.98 of libfaust-LLVM; the default
  stays exact until the user decides D3.
- **Opt level**: O3 stays the default. O1 is the cheapest for interactive
  use, and O0 is never better.
- **JIT-time baseline**:
  [`generated/llvm-jit-time-baseline-2026-11-23.csv`](generated/llvm-jit-time-baseline-2026-11-23.csv);
  the median factory creation takes 15.7 ms at O3, against 10.5 ms for
  libfaust-LLVM and 6.4 ms for Cranelift.
- The target options needed no experiment: the JIT already compiles for the
  host CPU and its features (§5.4).

### 7.8 L6 entry check (2026-11-23)

L6 (SLEEF vector math) was to be undertaken only if L5 showed that
transcendental loops are where the time goes (§5.9). L5 did not: the gaps
were aliasing, host calls of exact functions, and floating-point policy. A
direct check bounds what vector math could bring.

Method:

- each corpus program is compiled by `faust-rs -lang cpp -vec -lv 1` and then
  by clang `-O3 -march=native`, with and without
  `-fveclib=Darwin_libsystem_m` (macOS's vector libm, the role SLEEF would
  play);
- the build with `-fveclib` is checked for linked `_simd_*` functions;
- both builds are timed with the L5 harness.

Result:

- 131 programs compiled; 10 link a vector math function; 2 gain:
  - `pow` (a stateless test of `pow`, 5455 → 8479 MB/s);
  - `waveform6` (`y * sin(table(x))` per sample, 1567 → 20135 MB/s).
- The other 8 (`osc`, `osci`, `comb_delay1/2`, `grain3`, `modulations`,
  `tester`, `tester2`) are unchanged within noise: their vectorized call is
  outside the hot loop or rarely executed.
- In scalar mode, the default, a recursion makes the sample loop
  non-vectorizable, so no program can gain.

Conclusion: the entry condition is not met on this corpus. Vector math helps
stateless per-sample transcendental code in `-vec` mode only, which the
corpus's two winners are tests of.

**Decided (user, 2026-11-23): L6 is closed as not justified, and SLEEF is out
of scope for now (D5).** No code was written. Reopen it if a real workload,
such as stateless waveshaping or additive synthesis in `-vec` mode, shows
the need; the check above is the way to measure it. The script is in the
journal entry of the day.

### 7.9 `faustprobe --engine llvm` plan (2026-11-23)

The last open item of §7.5. faustprobe is built on the Cranelift C API, but
its use of that API is narrow and confined to `probe/engine/`:

- `factory.rs`: create from a file or a string, the SHA key, the failure
  text and diagnostics, and the lowered-`compute` check;
- `probe.rs`: instance creation, `init`, the arities, `buildUserInterface`,
  reset and clear, `compute`, and deletion.

`PolyProbe` and every mode go through those two types.

Design:

- **Two handle enums.** A private `engine/backend.rs` holds `FactoryHandle`
  and `InstanceHandle`, each Cranelift or LLVM. Every operation dispatches
  to that engine's C API (`llvm_ffi::capi`): both take the same `UIGlue`,
  and differ only in `compute`'s pointer type.
- **The engine is a process setting** (`probe::engine::set_engine`), read
  where every factory is created. This keeps the forty call sites of
  `Factory::compile*` and `Probe::compile*`, the tests included, unchanged.
  faustprobe sets it from `--engine cranelift|llvm` and passes it on to the
  child process of `--check determinism`.
- **Behind a feature.** `cranelift-ffi` gains an `llvm` feature
  (`dep:llvm-ffi`, `llvm-ffi/llvm`). Without it, `--engine llvm` is refused
  with the build command. An adapter depending on an adapter is allowed by
  `ffi-boundary-check`, and `llvm-ffi` does not depend on `cranelift-ffi`, so
  there is no cycle.
- **The optimization level.** `--opt-level` now defaults per engine: 0 for
  Cranelift, as today, and -1 (O3, libfaust's default) for LLVM, since O0 is
  never representative (L5 report §3.4).
- **Diagnostics.** The LLVM C API fills only the 4096-byte summary. On a
  failure, the probe compiles the program once more through Cranelift: if
  the front end fails there too, its complete text and diagnostics-v2 JSON
  are used, since the front end is shared. Otherwise the error is LLVM's
  own (an unsupported construct), reported as its summary.
- **The lowered-`compute` check** is Cranelift's alone: an LLVM factory
  never has a no-op `compute`, because the backend refuses what it cannot
  lower.

Pass criteria:

- every faustprobe mode runs under `--engine llvm`;
- a test renders the same programs through both engines and finds the
  outputs bit-identical (both are exact and share the FIR), the polyphonic
  path included;
- a compile error gives the same diagnostics under both engines;
- the default build and its tests are unchanged, LLVM-free;
- the five structure gates pass.

Outcome (2026-11-23): implemented as designed, every criterion met.

- `crates/cranelift-ffi/tests/llvm_engine_probe.rs`:
  - four programs (delays, recursion, a table, math calls, a slider, a
    bargraph, a stereo program) render identically on both engines, in
    single and double precision;
  - a four-voice polyphonic mix is identical on both;
  - a syntax error carries the same text and diagnostics-v2 JSON on both.
- A CLI test covers `--engine` and the per-engine `--opt-level` default.
- The `--help` snapshots now show `--engine`.
- One build detail: `llvm-ffi` now has a `links` key and publishes its LLVM
  library directory (`DEP_FAUST_LLVM_LIBDIR`). A new `cranelift-ffi` build
  script adds it as an rpath to faustprobe and the crate's tests: an rpath
  set by a dependency's build script reaches only that dependency's own
  targets, and a shared LLVM outside the loader path would not load.
- On this machine, faustprobe's `--time` gives `freeverb` 1325× real time
  on LLVM against 721× on Cranelift, with the same statistics.

### 7.10 `faust-rs -lang llvm` plan (D1, option b, 2026-11-23)

User decision: **D1 is option (b)**, `faust-rs -lang llvm` itself, through a
registration hook in `compiler`.

The constraint is the layer rule. The `faust-rs` CLI is built in `compiler`,
a core crate, which may not depend on `llvm-ffi`, an adapter. A `faust-rs`
binary that knows LLVM must therefore be linked by a crate that depends on
both, and the CLI must be reachable from such a crate.

Design:

- **The CLI moves into the `compiler` library** as `compiler::cli`
  (`#[doc(hidden)]`), unchanged. Its sources already sit under `src/cli/`.
  `extern crate self as compiler;` keeps its `compiler::` paths valid, and
  `code-graphs` already reads those files, so the public-API baseline does
  not move.
  - The launcher (512 MiB compiler thread, panic report) becomes
    `compiler::cli::launch`.
  - `crates/compiler/src/main.rs` keeps the allocator choice (`mimalloc`) and
    calls `launch`.
- **The hook**: `compiler::cli::hooks::register_llvm_emitter(fn)`. The emitter
  takes the FIR module, the precision and the `-mem0` mode, and whether the
  output is text, and returns the bytes.
  - `CliLang::Llvm` always exists.
  - With no emitter registered, `-lang llvm` fails with a message that names
    the build to use, instead of clap's "invalid value".
- **The second `faust-rs` binary**: `crates/llvm-ffi/src/bin/faust_rs.rs`,
  `required-features = ["llvm"]`, `doc = false`. Its `main` registers the
  LLVM emitter and calls `launch`, with the same allocator. Build:
  `cargo build --release -p llvm-ffi --features llvm --bin faust-rs`.
  - The default workspace build still produces only `compiler`'s
    `faust-rs`.
  - The two binaries share a name, so they collide only in a single cargo
    invocation that builds both, which no gate does; this is documented.
- **The output follows C++ `-lang llvm`** (`libcode.cpp`, `compileLLVM` and
  the factory's `write`):
  - without `-o`, the module's IR text goes to stdout;
  - with `-o FILE`, the bitcode, whatever the file's extension;
  - the module is unoptimized (`opt_level` 0), as C++ writes it before any
    JIT. A reader (`readDSPFactoryFromBitcode`, `readCDSPFactoryFromIR`)
    optimizes it at its own level. It carries the faust-rs manifest
    (phase L4), not C++'s `getJSON`.
  - `-mem0` is refused (phase L4 limit), and so is `--architecture`.
  - `--json` writes the companion JSON as for the other backends.

Pass criteria:

- the LLVM `faust-rs` writes IR text to stdout and bitcode to `-o`; both
  read back through the L4 readers and render like a direct compile;
- the default `faust-rs` rejects `-lang llvm` with the build hint, and its
  tests (now library tests) pass unchanged;
- the `cli-parser-check`, `ffi-boundary-check` and `code-graphs --check`
  gates pass.

Outcome (2026-11-23): implemented as designed, every criterion met.

- `crates/llvm-ffi/tests/cli.rs`: stdout IR and `-o` bitcode render like a
  direct compile once read back; `-o x.ll` writes the same bitcode; the rest
  of the command line (`-lang cpp`) is unchanged; `-mem0` is refused.
- `crates/compiler/tests/cli_lang_llvm.rs`: the default `faust-rs` exits 2
  with the build command, not clap's "invalid value".
- The CLI's own tests now run as library tests (`cargo test -p compiler
  --lib`), and the `-lang` token list includes `llvm`. `--fir-fixture` mode
  takes `-lang llvm` too.

## 8. Risks

- **LLVM version churn.** The C API is fairly stable, but `llvm-sys` follows
  majors, and machine code and bitcode compatibility across majors is not
  guaranteed. Mitigation: one pinned major (D2), upgrades as deliberate
  commits.
- **Binary size and build time.** A static LLVM with the components above
  adds tens of MB to libfaust-rs. Building LLVM from source takes a long time,
  hence prebuilt archives.
- **Windows.** This is the hardest platform: the static CRT, the missing
  `LLVM-C.dll` in some distributions, DLL staging. onda's scripts and its
  absolute-symbol registration solve the parts it met.
- **JIT latency.** LLVM `-O3` is slower to compile than Cranelift for small
  and medium DSPs. Large functions can also hit super-linear LLVM passes. The
  measurement in L5 decides whether the default opt level should be lower
  for interactive use. This must be measured before any claim either way
  (§1.3).
- **The C++ `PassBuilder` without a TargetMachine (§3).** If confirmed, a
  faust-rs LLVM backend could be *faster* than libfaust-LLVM, which is a
  difference in observable performance, not in semantics. Report it, do not
  hide it.
- **Numerics.** Under D3(a), results differ from the interpreter and
  Cranelift by fast-math reassociation. Under SLEEF (L6), they differ within
  ULP bounds. Each needs a registry entry.
- **Symbol clash with C++ libfaust** (§5.7): a packaging constraint, to be
  documented.

## 9. Decisions for the user

- **D1** (decided by the user, 2026-11-23: option (b), implemented in
  §7.10): where `-lang llvm` lives: (a) a binary of `llvm-ffi`
  (recommended), (b) a registration hook in `compiler`, or (c) an `unsafe`
  exception for a core crate.
- **D2**: the pinned LLVM major (21 recommended, to match onda and the C++
  reference's code paths), and the distribution form: a static minimal build
  like onda's `llvm-bootstrap`, or system shared libraries.
- **D3**: fast math by default (C++ parity) or not (agreement with the other
  faust-rs backends). **Decided (user, 2026-11-23): no fast math by
  default.** The LLVM output stays bit-identical to the interpreter's and
  Cranelift's. The experimental opt-in of L5 (`LlvmCompileOptions::fast_math`,
  `FAUST_RS_LLVM_FAST_MATH=1`) remains available.
- **D4**: the exported names: the canonical libfaust LLVM names (recommended,
  for drop-in compatibility), or prefixed names like Cranelift's that can
  coexist with libfaust in one process.
- **D5**: whether SLEEF vector math (L6) is in scope at all. **Decided (user,
  2026-11-23): not for now.** L6 is closed on the measurement of §7.8.

## 10. Registry impact

None until code lands. DIFF-GAP-010 in
[faust-rs-vs-faust-cpp-differences-en.md](faust-rs-vs-faust-cpp-differences-en.md)
now links this plan. L3 narrows or closes it. D3(a) or D4 (canonical names)
add entries when they are implemented.
