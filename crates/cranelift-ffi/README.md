# cranelift-ffi

C/C++ FFI export crate for the experimental Cranelift backend (`cranelift_dsp` family).

## Purpose

This crate hosts the Rust-side C ABI and C++ wrappers for a Faust backend
implemented with Cranelift.

It mirrors the overall strategy used by `llvm_dsp` / `interpreter_dsp`:

- factory cache and factory lifecycle
- instance lifecycle and `compute`
- UI / metadata callback dispatch (`UIGlue` / `MetaGlue`)
- C API + C++ wrapper headers

## Current status (important)

This crate is **experimental** and remains in active bring-up.

What is already implemented:

- executable C ABI
- factory/instance opaque types
- owned, reference-counted factory and DSP-instance cache
- source factory creation through `compiler -> FIR -> codegen::backends::cranelift`
- textual `.clif` (`FAUST_CLIF_V1`) bitcode-family payload with deterministic
  factory rebuild from its source fallback
- FIR-derived native runtime descriptor for state/UI/meta handling
- native JIT-backed `compute` path for file/string factory constructors
- mode-zero custom memory ownership for object, instance-buffer, and generated
  class-table zones
- strict version-2 factory JSON with memory layout and `compute_cost`
- header smoke tests (C and C++)

What is not final yet:

- full backend/runtime parity
- final Cranelift backend serialization format
- full C++ wrapper behavioral implementation parity
- full V1 export surface completeness (some families intentionally deferred)

## Crate outputs

`Cargo.toml` currently builds:

- `rlib` (needed for Rust examples/tests)
- three binaries: `faustprobe` (offline probe: set controls, render, measure),
  `impulse-cranelift` (scalar impulse-test runner, `.ir` output) and
  `mem0-json-check` (semantic checker for mem0 impulse-lane JSON)

Library name:

- Rust lib target name: `cranelift_ffi`

Distribution note:

- final `cdylib` / `staticlib` artifacts are produced by `crates/faust-ffi`,
  which links `cranelift-ffi` alongside the other FFI backend crates.

## Headers

Headers are in `include/`:

- `include/cranelift-dsp-c.h`
- `include/cranelift-dsp.h`
- `include/faust-memory-manager.h` (the `faust_memory_manager` ABI-v1 table,
  included by `cranelift-dsp-c.h`)

Related files:

- `cpp/cranelift-dsp.cpp` (translation unit for the inline C++ wrapper)
- `tests/header-smoke/` (syntax smoke for C/C++ headers)

The headers document the currently exposed compatibility surface and explicitly
list V1-deferred families where relevant.

## Internal structure

- `src/types.rs`
  - opaque factory/instance wrappers
  - re-exports shared `UIGlue` / `MetaGlue`
- `src/cache.rs`
  - global lifecycle wrappers over `ffi_common::FactoryCache<T, I>`
- `src/factory.rs`
  - Cranelift factory `extern "C"` API
  - compiler/FIR/JIT factory construction
  - bitcode family (`.clif` container write, rebuild on read)
- `src/instance.rs`
  - instance lifecycle / UI / metadata / compute exports
- `src/runtime.rs`
  - FIR-derived native runtime descriptor builder shared by factories/instances
- `src/clif.rs`
  - textual `.clif` container helpers used by factory persistence
- `src/probe/`
  - the `faustprobe` engine: control discovery, rendering, schedules, sweeps,
    comparisons, frequency responses, training (`engine/` owns the JIT
    factory and instances, Cranelift's or, with the `llvm` feature, the LLVM
    JIT's of `llvm-ffi`: `engine/backend.rs`, `--engine llvm`); design in
    `porting/faustprobe-generic-test-tool-design-2026-08-14-en.md`
- `src/bin/`
  - `faustprobe/` (one module per concern), `impulse_cranelift.rs`,
    `mem0_json_check.rs`
- `src/diff.rs` (test-only)
  - differential runtime tests, interpreter vs Cranelift

## Shared FFI helpers (factorized)

This crate uses shared backend-agnostic FFI helpers from `crates/ffi-common`:

- `UIGlue` / `MetaGlue`
- C string allocation/free helpers
- `freeCMemory` (`free_c_memory`: strings and registered pointer arrays)
- `argv` decoding
- error buffer writing (`4096` bytes)
- C-string argument decoding helpers
- empty `char**` helper
- FFI host-option parsing (`-I`, `-cn`, the four `mem0` aliases, `--warn`);
  program options (`-double`, `-vec`, `-vs`, `-lv`, `-ss`, ...) are read by
  `compiler::CompileOptionArgs::from_argv`

Cranelift-specific factory/runtime state and backend semantics remain local to
this crate.

## Factory and instance ownership

- Factory creation and SHA lookup each acquire one cache reference.
- Repeated creation with the same SHA returns the same pointer and acquires
  another reference.
- `deleteCCraneliftDSPFactory` returns `false` while references remain and
  `true` only for the final release.
- DSP instances may be deleted manually; final factory release and
  `deleteAllCCraneliftDSPFactories` delete any remaining instances.
- `deleteAllCCraneliftDSPFactories` invalidates all outstanding factory and
  instance pointers regardless of reference count.

## Factory creation paths

`createCCraneliftDSPFactoryFromFile` and `createCCraneliftDSPFactoryFromString`
share common FFI boilerplate (error handling, allocation, cache insertion), but
still keep distinct backend preflight paths:

- file path preflight preserves file-based import search semantics
- string preflight uses inline-source compilation path

This is intentional and matches the interpreter FFI refactor strategy.

## Mode-zero custom memory manager

Factories created with `-mem`, `-mem0`, `--memory-manager`, or
`--memory-manager0` retain the canonical mode in their compile options, cache
identity, JSON, and source-backed serialization. Before instance creation, the
host must call `setCCraneliftMemoryManager` with a compatible
`faust_memory_manager` ABI-v1 table. Binding copies and describes the callbacks
but performs no allocation; an unbound `mem0` factory cannot create an
instance.

The manager owns the logical DSP object, eligible instance buffers, and
writable generated class tables. Allocation is checked and transactional;
clone deep-copies instance zones; destruction uses the originally captured
callbacks in reverse order. Final factory release destroys instances, class
storage, then JIT state. Serialized factories never store callbacks or host
pointers and therefore require a fresh binding after restore.

The C++ wrapper's `setMemoryManager`/`getMemoryManager` adapt the legacy
`dsp_memory_manager` contract to this aligned C ABI. The Rust wrapper object
itself remains cache-owned and is not a manager-visible JIT zone.

## Build / test

Targeted checks:

```bash
cargo clippy -p cranelift-ffi --all-targets -- -D warnings
cargo test -p cranelift-ffi -- --nocapture
```

With faustprobe's LLVM engine (`--engine llvm`, LLVM 21):

```bash
LLVM_SYS_211_PREFIX=/path/to/llvm-21 cargo test -p cranelift-ffi --features llvm
```

Header smoke checks (examples):

```bash
cc -fsyntax-only -I crates/cranelift-ffi/include \
  crates/cranelift-ffi/tests/header-smoke/cranelift_dsp_c_header_smoke.c

c++ -std=c++11 -fsyntax-only -I crates/cranelift-ffi/include -I /path/to/faust/architecture \
  crates/cranelift-ffi/tests/header-smoke/cranelift_dsp_cpp_header_smoke.cpp
```

### What `faustprobe` prints

`tests/output_snapshots.rs` runs some four hundred `faustprobe` commands
(every mode, format and refusal, the failure paths, `--help`, the impulse-test
corpus through `--protocol impulse-test`) and compares what each printed with
its recording in `tests/output/expected/`, byte for byte, the numbers of
`--time` and the build's commit, version and modified state in the JSON
`provenance` masked. The other tests assert on fragments; this one is what says a
refactoring changed nothing. A change of output is a decision: record it and
review the diff before committing it.

```bash
cargo test -p cranelift-ffi --test output_snapshots
FAUSTPROBE_BLESS=1 FAUSTPROBE_CORPUS=all cargo test -p cranelift-ffi --test output_snapshots
git diff --stat crates/cranelift-ffi/tests/output/expected
```

A default run takes one corpus program in six; `FAUSTPROBE_CORPUS=all` takes
them all, which a bless of their recordings needs. The comparison is byte for
byte on the platform the recordings were made on (`tests/output/expected/
PLATFORM`); on another, where the last digit of a sine or a tangent is the
math library's, the text must be the same and the numbers within 1e-9
relative, fingerprints not compared. Not on Windows (two recordings carry the
system's wording of a missing file).

Nothing in the default run reads the Faust libraries installed on the
machine. The programs of the hand-written cases use `tests/output/dsp/mini.lib`,
test-local stand-ins for the few library functions they need
(`case_programs_need_no_installed_library` keeps them so), and the corpus
programs that import a library (`stdfaust.lib`, `music.lib`, ...; 80 of 133)
are left out. For a local refactoring gate, `FAUSTPROBE_LIBS=installed` adds
them, compared with `tests/output/expected/installed-libs/`. Those recordings
hold only against the libraries they were blessed with: after the libraries
change, bless them again before the refactoring.

```bash
FAUSTPROBE_LIBS=installed FAUSTPROBE_BLESS=1 FAUSTPROBE_CORPUS=all cargo test -p cranelift-ffi --test output_snapshots
FAUSTPROBE_LIBS=installed FAUSTPROBE_CORPUS=all cargo test -p cranelift-ffi --test output_snapshots
```

### Compile errors

`error_msg` is 4096 bytes by the libfaust contract (caller-allocated, size never
passed) and receives the one-line summary of a compiler error.
`getCCompleteCraneliftDSPFactoryError()` returns the complete text, the summary
followed by the rendered diagnostics (location, source snippet, notes, fixes):
per thread, owned by the library, null before the thread's first error, valid
until its next one, not reset by a success, no trailing newline. It covers
every entry point of `cranelift-dsp-c.h` that takes an `error_msg`, the factories
from boxes and signals included. The C++ wrapper reads it, so
`std::string& error_msg` holds the complete text; `faustprobe` prints it.
`complete_error_cpp_client.cpp` is a C++ host that checks this, run by
`cargo run -p xtask -- libfaust-export-check` where the Faust architecture
headers are found. The workspace
[C and C++ usage guide](../../README.md#compile-errors) has an example and the
functions of the other APIs.

The typed form of the same failure is
`getCCraneliftDSPFactoryErrorDiagnostics()`: the compiler's complete
diagnostics-v2 JSON report (codes, byte ranges, facts, fixes with their edits
and applicability), under the same per-thread contract, and **null when the
last error carried no typed diagnostics**, even if an earlier one did. The
document carries its own `schema_version` (2) and `"request": {"backend":
"cranelift"}`. The C++ wrapper returns it as a `std::string`
(`getCraneliftDSPFactoryErrorDiagnostics()`, empty when there is none), Rust
callers of this crate as an `Option<String>`
(`cranelift_ffi::factory::last_error_diagnostics_json()`), and `faustprobe
--error-format json` prints it. `complete_error_cpp_client.cpp` applies the
report's fix and compiles the result.

## Known limitations

- Some LLVM-specific API families are intentionally omitted/deferred in V1
  (target getters and LLVM IR/machine/object serialization). Cranelift
  foreign-function registration and `mem0` manager hooks are implemented
  separately.
- The bitcode API family writes a textual `FAUST_CLIF_V1` container (CLIF
  function bodies plus a source fallback, from which the factory is rebuilt on
  read; legacy `CRANELIFT_FFI_V2_SOURCE` payloads are still read), not a
  portable native-code snapshot.
- Runtime behavior is still progressing toward full Interpreter/C++ backend
  parity across the complete Faust language and runtime surface.

## Related planning docs

- `porting/cranelift-backend-plan-en.md`
- `porting/cranelift-dsp-ffi-parity-matrix-en.md`
