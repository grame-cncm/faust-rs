# LLVM DSP FFI parity matrix

Date: 2026-11-23

Reference: the C++ libfaust LLVM API on the pinned branch
`master-dev-ocpp-od-fir-2-FIR19` (`8eebea429`):
`architecture/faust/dsp/llvm-dsp-c.h` and `llvm-dsp.h`, implemented in
`compiler/generator/llvm/llvm_dsp_aux.cpp` and `llvm_dynamic_dsp_aux.cpp`.

Target: `crates/llvm-ffi` — the C API in `src/capi/`, the headers in
`include/llvm-dsp-c.h` and `include/llvm-dsp.h`. The surface is distributed
by `libfaust-rs` (`faust-ffi`) with its `llvm` feature, and by the `faust`
crate's `Backend::Llvm` (its `llvm` feature).

Plan: `llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md`, phase L3.

Status values: `1:1` (same contract), `adapted` (same name, a documented
difference), `deferred` (not implemented yet, with its phase).

## 1. Decisions

- **D4, the names (user, 2026-11-23): the canonical libfaust names.** The
  C and C++ symbols are those of C++ libfaust, so a libfaust-LLVM host builds
  unchanged. A process cannot load C++ libfaust and an LLVM-enabled
  libfaust-rs together.
- **The shared globals.** `getCLibFaustVersion`, `startMTDSPFactories`,
  `stopMTDSPFactories` and `freeCMemory` are exported once in libfaust-rs, by
  `interp-ffi`. `llvm-ffi` exports them only with its
  `standalone-capi-globals` feature, as `cranelift-ffi` does.
- **The memory manager (user, 2026-11-23): both entry points**, implemented
  in L3b with `-mem0`:
  - the C++ `setCMemoryManager(MemoryManagerGlue*)` and
    `llvm_dsp_factory::setMemoryManager(dsp_memory_manager*)`, the latter
    through the adapter Cranelift uses;
  - plus the versioned `faust_memory_manager` ABI (`setCLLVMMemoryManager`).

## 2. C API (`llvm-dsp-c.h`)

| Function | Status | Notes |
|---|---|---|
| `getCLibFaustVersion` | `1:1` | Shared global (see §1). |
| `getCDSPMachineTarget` | `1:1` | `<triple>:<cpu>` of the host, as C++. |
| `getCDSPFactoryFromSHAKey` | `1:1` | Acquires a reference, as C++. |
| `createCDSPFactoryFromFile` | `adapted` | `target` must be null, empty or the host target: the JIT only runs on the host. A cross target is an error, where C++ compiles for it (that is the `writeDSPFactoryToMachine` use, phase L4). |
| `createCDSPFactoryFromString` | `adapted` | As above. |
| `createCDSPFactoryFromSignals` | `adapted` | As above; `getCDSPCode` returns the FIR dump, as Cranelift does. |
| `createCDSPFactoryFromBoxes` | `adapted` | As above. |
| `deleteCDSPFactory` | `1:1` | Releases one reference; deleting the factory deletes its instances. |
| `getCName`, `getCSHAKey`, `getCDSPCode`, `getCDSPFactoryJSON`, `getCDSPFactoryCompileOptions`, `getCTarget` | `adapted` | The SHA key is a SHA-1 of the FIR fingerprint, the global `declare`s, options, opt level and registered foreign names, not of the source. The compile options are `-lang llvm` plus the argv. The JSON is the shared FIR serializer's, with the program's global `declare`s in `meta`. |
| `getCDSPFactoryLibraryList`, `getCDSPFactoryIncludePathnames` | `adapted` | Empty, as in the Cranelift API. |
| `getCWarningMessages` | `adapted` | Empty: the front end's warnings do not reach the factory yet. |
| `deleteAllCDSPFactories`, `getAllCDSPFactories` | `1:1` | |
| `classCInit` | `1:1` | Runs `staticInit`, which fills the generated tables shared by every instance. |
| `startMTDSPFactories`, `stopMTDSPFactories` | `adapted` | Shared globals. The cache is synchronized in both modes. |
| `getNumInputsCDSPInstance` … `computeCDSPInstance` | `1:1` | The compiled lifecycle in the contract's order (`backend-lifecycle-contract-en.md`). |
| `buildUserInterfaceCDSPInstance` | `1:1` | Replays the shared runtime descriptor (`codegen::backends::runtime_descriptor`) with zones in the instance state. |
| `metadataCDSPInstance` | `adapted` | The program's global `declare`s first, which FIR `metadata` lacks, carried by `FirCompileOutput::top_level_meta` (the same fix as the Cranelift and interpreter APIs, `69b7068d`). The keys C++ adds itself (`compile_options`, `filename`, implicit `name`) are not replayed: DIFF-API-011. |
| `cloneCDSPInstance` | `1:1` | A new, uninitialized instance of the factory, as C++ `clone`. |
| `createCDSPInstance`, `deleteCDSPInstance` | `1:1` | |
| `registerCForeignFunction` | `1:1` | A name only; the JIT finds the function among the process's symbols and calls it with the types of its `ffunction` declaration. |
| `setCMemoryManager` | `adapted` | Binds a C++ `MemoryManagerGlue` to a `-mem0` factory. The glue has only `allocate(size)`/`destroy(ptr)`, so the zones are not described and each allocation's alignment is checked. Ignored for a factory without `-mem0` (the C++ function returns nothing). |
| `setCLLVMMemoryManager` | extension | The versioned `faust_memory_manager` ABI (`faust-memory-manager.h`), as `setCCraneliftMemoryManager`: describes the zones, refuses a replacement after allocation, reports errors. |
| `readCDSPFactoryFrom{Bitcode,IR,Machine}{,File}`, `writeCDSPFactoryTo{Bitcode,IR,Machine}{,File}` | `deferred` | Phase L4; not declared in the header. |

## 3. C++ API (`llvm-dsp.h`)

The classes and free functions are implemented inline over the C API, which
the header declares under private opaque type names, as `cranelift-dsp.h`
does.

| Item | Status | Notes |
|---|---|---|
| `class llvm_dsp : public dsp` | `1:1` | Every `dsp` method; `buildUserInterface`/`metadata` through `CGlue.h`. |
| `class llvm_dsp_factory : public dsp_factory` | `adapted` | Each factory function returns a new wrapper holding one cache reference: two calls returning one cached factory give two pointers. Release each with `deleteDSPFactory`. |
| `getTarget`, `classInit` | `1:1` | |
| `setMemoryManager`, `getMemoryManager` | `adapted` | Binds the `dsp_memory_manager` through the versioned ABI (`begin`/`info`/`end` receive the `-mem0` zones; the faust-rs `Int64`/`Bool` categories map to `kObj`/`kObj_ptr`), as the `cranelift_dsp_factory` wrapper does. A failed binding keeps the previous manager. |
| `createDSPFactoryFromFile`, `createDSPFactoryFromString` | `adapted` | As the C functions. |
| `createDSPFactoryFromSignals(tvec)`, `createDSPFactoryFromBoxes(Box)` | `adapted` | As the C functions. The header defines `tvec` as `std::vector<Signal>`, an identical redefinition of the upstream one. |
| `getDSPFactoryFromSHAKey`, `deleteDSPFactory`, `deleteAllDSPFactories`, `getAllDSPFactories`, `getDSPMachineTarget`, `registerForeignFunction` | `1:1` | |
| Bitcode / IR / machine / object families | `deferred` | Phase L4. |

## 4. Rust API

- **`faust::Backend::Llvm`** (feature `llvm`) calls the C API above, as the
  crate calls the interpreter and Cranelift APIs. The crate's tests (`api`,
  `ddsp`, `allocation`) run on it too.
- **`llvm_ffi::LlvmDspFactory` / `LlvmDspInstance`** are the lower Rust
  surface of phases L1–L2.

## 5. Validation

- `crates/llvm-ffi/tests/capi.rs`, which calls the C functions as a host:
  - the cache and reference counts, and the getters;
  - errors: a front-end error, a non-host target, `-mem0`;
  - instances: the lifecycle, the `UIGlue` replay with the zone `compute`
    reads, and `metadata` with the global `declare`s;
  - `registerCForeignFunction` with `fdimf`;
  - `deleteAllCDSPFactories`.
- **`faust` crate tests** with `--features llvm`: every API, DDSP and
  allocation test on the three backends.
- **The C++ client** `crates/llvm-ffi/tests/header-smoke/llvm_cpp_client.cpp`
  covers the cache, `MapUI`, the global `declare`s, compute, and `-mem0`
  through `setMemoryManager`. `xtask libfaust-export-check` builds and runs it
  against an LLVM-enabled `libfaust-rs` when `LLVM_SYS_211_PREFIX` is set.
- **`crates/llvm-ffi/tests/mem0.rs`** checks both binding paths, audited.
