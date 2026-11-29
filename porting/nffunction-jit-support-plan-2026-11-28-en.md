---
title: "nffunction on the Cranelift and LLVM JITs: plan"
date: 2026-11-28
---

# `nffunction` on the Cranelift and LLVM JITs: plan

Date: 2026-11-28

Status: **J0 to J4 implemented (2026-11-28, outcomes at the end of each
phase in §5). Decisions D1, D2, D3 and D5 taken (the recommended options).** Branch `serializeout-spec`,
renamed `fft-wip` on 2026-11-29
(rebased on `main-dev` `2fcc3d54`, which brought the LLVM JIT). It extends
`nffunction` (DIFF-SRC-006,
[proposal §10](nffunction-multiple-outputs-proposal-2026-10-08-en.md#10-version-1-implementation-2026-10-13))
from the C and C++ backends to the two native JITs, and answers option (a) of
gap 2.3 in
[`fft-processing-gaps-analysis-2026-10-14-en.md`](fft-processing-gaps-analysis-2026-10-14-en.md).
It does not touch the FFT kernel of
[`fft-support-review-and-plan-2026-11-14-en.md`](fft-support-review-and-plan-2026-11-14-en.md)
§5.2; §8 below says how the two relate.

## 1. Summary

- The FIR of an `nffunction` call is already backend-neutral: two arrays in
  the `dsp` struct, the argument stores, one `void` call
  `name(&in, &out)`, and loads of the results (§2.1). Nothing in it needs a
  C compiler.
- **The LLVM JIT already runs it** when the host binds the function: an
  experiment on 2026-11-28 (§2.2) compiled and ran an `nffunction` program
  through `LlvmDspFactory::from_fir` with the address in
  `LlvmCompileOptions::extern_functions`, outputs exact.
- **Cranelift stops on one missing node**, `LoadVarAddress` of a struct array
  (§2.2), and its call path for host functions registered without a
  signature assumes a result.
- The real question is not code generation but **where a JIT gets the native
  symbol**: it cannot compile the header `nffunction` names (`nffft.h`
  defines its functions in the header). Hosts can register addresses today;
  `faustprobe` and other stand-alone tools have nothing to register. That
  choice, and checked signatures with pointer types, are the decisions of §4.
- Five phases (§5): J0 lock in LLVM, J1 Cranelift lowering, J2 checked
  pointer signatures, J3 validation and diagnostics, J4 `faustprobe`. J0 to J3
  are small to medium; J4 depends on decision D2.

## 2. Current state

### 2.1 What the FIR contains

`crates/transform/src/signal_fir/module/nffunction.rs` lowers the M outputs
of one call over one argument list to, once per `(descriptor, arguments,
clock context)`:

```text
declare fNfIn{k}[N], fNfOut{k}[M]           // AccessType::Struct
fNfIn{k}[0] = arg_0; ...                     // StoreTable, one per argument
drop(name(LoadVarAddress(fNfIn{k}),          // FunCall, typ Void,
          LoadVarAddress(fNfOut{k})))        //   args Ptr(T), Ptr(U)
output j = LoadTable(fNfOut{k}, j)
```

placed by variability (`instanceConstants`, block rate, or the guarded block
of the `ondemand` domain), with `fNfOut{k}` cleared by `instanceClear` unless
the call is constant. A `ForeignFunProto` (`void name(T*, U*)`, include,
library) is recorded for the C-family emitters.

### 2.2 Measured on 2026-11-28

Two throw-away tests (not committed), program
`op = nffunction((float[3]) nf_sumdiff|nf_sumdiffd(float[2]), "nf.h", ""); process = op;`
with a Rust `extern "C" fn nf_sumdiff(*const f32, *mut f32)` bound by
address, signature `None`:

| JIT | Entry point | Result |
|---|---|---|
| LLVM | `LlvmDspFactory::from_fir`, `extern_functions` | compiles, runs, the three outputs exact on four frames |
| Cranelift | `generate_cranelift_module`, `extern_function_symbols`, strict | `FRS-CGEN-CLIF-0002`: unsupported expr `LoadVarAddress { name: "fNfIn0", access: Struct, typ: Ptr(Float32) }` |

From the code:

- LLVM lowers `LoadVarAddress` (`crates/llvm-ffi/src/lower/expr.rs`), `void`
  calls and `Drop`, and resolves an unsigned host function with the types of
  the FIR declaration (`lower/mod.rs`, `host_function`). It also resolves
  `registerCForeignFunction` names among the process's symbols
  (`process_function`), as C++ libfaust-LLVM does.
- Cranelift has no `LoadVarAddress` arm in `lowering.rs` nor in
  `subset.rs`. Its unsigned host-function path (`lower_fun_call`) declares a
  result and reads `inst_results(call)[0]`: a `void` call needs its own
  branch.
- Host registration: Cranelift has `registerCCraneliftForeignFunction` (address,
  types of the declaration) and `...WithSignature` (address, checked C
  prototype); the LLVM C API has `registerCForeignFunction` (name only,
  process symbols), the Rust API `extern_functions` (address).
  `HostFunctionSignature` (`crates/codegen/src/backends/host_function.rs`)
  knows `int`, `float` and `double` only: no pointer, no `void` result.
- Paths that refuse today, and how:
  - `faust-rs -lang cranelift` and the other CLI lowerings go through
    `validate_backend_primitives` (`crates/compiler/src/execution.rs`), which
    admits `c`, `cpp` and `fir` only;
  - the embedding paths (`compile_source_to_fir`, used by `cranelift-ffi`,
    `llvm-ffi` and `faustprobe`) are not validated: they fail at code
    generation with the generic "`nf_rfft1024f` has no Cranelift
    implementation ... no host function is registered" message;
  - `faustprobe --engine llvm` prints a message that starts with "cranelift
    backend code generation failed": on an LLVM failure it recompiles through
    Cranelift for diagnostics and reports Cranelift's, not LLVM's.

## 3. Goals and non-goals

Goals:

1. A program with `nffunction` compiles and runs on both JITs when its
   functions are bound, with the same outputs as the C and C++ builds of the
   same program and the same adapter.
2. An unbound function, or a binding of the wrong shape, fails at factory
   creation with a message that names the function, the declaration and the
   way to bind it.
3. `faustprobe` can run an `nffunction` program (decision D2).

Non-goals:

- the interpreter (it needs a registry of callable native functions of its
  own; separate work);
- the other backends (Rust, Julia, WebAssembly, AssemblyScript, Cmajor,
  codebox, Mojo keep refusing by name);
- differentiation through the call (no derivative rule; unchanged);
- vector mode (the scalar fallback `FRS-VEC-FALLBACK-NFFUNCTION` stays);
- the adapter's own lifecycle (plans created in statics, §4.3 of the
  proposal): the JIT calls what the host gives it;
- shipping an FFT adapter.

## 4. Decisions for the user (`AGENTS.md` §12)

Each touches the external C API, host registration or the CLI, so none is
taken here. Recommendations are marked.

**D1. How an embedding host binds an `nffunction` symbol.**

- (a) *Recommended:* reuse the existing entry points. Cranelift:
  `registerCCraneliftForeignFunction` / `...WithSignature`; LLVM:
  `registerCForeignFunction` (process symbols) and the Rust
  `extern_functions`; `faust` crate: its existing foreign-function binding,
  if any, extended to both. No new C symbol.
- (b) A dedicated `registerC...NFFunction(name, fn_ptr)` per JIT. Clearer in
  a header, but a new exported surface for the same table.

**Decided (user, 2026-11-28): (a).** No new C symbol.

**D2. Where `faustprobe` (and any stand-alone tool) finds the symbol.**

- (a) *Recommended:* `--foreign-lib <PATH>`, repeatable: the probe loads the
  shared library and binds every foreign function name of the program
  (`ffunction` and `nffunction`) it exports. The user builds the adapter once
  (`cc -shared -O3 adapter.c -o libnf.dylib`). Needs a dynamic-loading
  dependency (`libloading`, or `libc` `dlopen` plus a Windows branch) in
  `cranelift-ffi`, the FFI adapter crate.
- (b) An FFT built into the JIT runtimes, a real FFT and its inverse in
  Rust for any power of two, bound automatically under fixed names. The
  probe works with nothing installed, but this fixes a naming contract and
  competes with the FIR kernel of the review's §5.2 (its alternative 1).
- (c) Nothing: `faustprobe` keeps refusing; only embedding hosts gain the
  feature.

**Decided (user, 2026-11-28): (a).**

**D3. Checked signatures with pointer types.** Extend `HostFunctionSignature`
with `const float*`, `float*`, `const double*`, `double*`, `const int*`,
`int*` and a `void` result, so that
`registerCCraneliftForeignFunctionWithSignature(name, f, "void(const float*, float*)")`
is accepted and checked against the `nffunction` declaration (element type
and argument count; the array lengths are not part of a C prototype).
*Recommended:* yes; small, and it turns a crash on a mismatched binding into
a factory error.
**Decided (user, 2026-11-28): yes.** Implemented as a form of its own
beside `HostFunctionSignature` rather than inside it (§5, J2 outcome).

**D4. The `library` string of `nffunction`.** It holds linker options
today (`"-framework Accelerate"`), consumed by C/C++ builds. A JIT could read
it as library paths to load. *Recommended:* no, keep its meaning; D2(a)
gives the probe an explicit option instead.

**D5. `faust-rs -lang cranelift` and `-lang llvm`.** These CLI paths dump
code and have no host to bind anything. *Recommended:* keep refusing there
(the validator stays as is for them), and admit the JITs only on the
embedding paths, where a binding exists.

**Decided (user, 2026-11-28): yes.**

## 5. Phases

Each phase follows the project's method: deliverables and pass criteria
first, tests in the touched crate, the registry entry DIFF-SRC-006 and the
guide updated in the same change, the journal. Assurance level: standard
testing (an `nffunction` error is a wrong or missing output, not a silent
structural artifact).

### J0 — LLVM: lock in what works (S)

**Deliverables.** `crates/llvm-ffi/tests/nffunction.rs`:

- the `nf_sumdiff` program of §2.2 bound by address (`extern_functions`),
  in `-single` and `-double` (the `|name_d` variant);
- an `ondemand` frame program, written inline with the primitives (no
  library import): N held lanes into one call per frame, outputs read in the
  guarded block, so the placement in a clock domain and the `instanceClear`
  of `fNfOut` are exercised;
- a constant-argument call (placed in `instanceConstants`);
- a binding through `registerCForeignFunction` if a symbol of the test
  binary can be found among the process's symbols on the three CI systems;
  otherwise recorded as untestable in CI, with the reason.

**Pass criteria.** Outputs bit-identical to a Rust reference computed in
the test, both precisions; `-mem0` covered once (the arrays live in the
struct, the manager path must not move them); `instanceClear` resets
`fNfOut` (a second `init` gives the same first frames).

**Outcome (2026-11-28).** `crates/llvm-ffi/tests/nffunction.rs`, six
tests, all passing:

- one call per sample, results bit-exact, `-single`;
- `-double` binds the second name (`nf_sumdiffd`, the first one unbound);
- inside `ondemand`, one call per frame (64 calls for 256 samples, a frame
  every 4), outputs bit-identical to the pure Faust twin of the callee
  compiled by the same JIT, and a second `init` repeats the first frames;
- constant arguments: one call per `init` (in `instanceConstants`), none in
  `compute`, results kept by the `instanceClear` that follows;
- `-mem0`: same outputs and call count as the plain build;
- a process symbol found by name (`process_functions`, the path of
  `registerCForeignFunction`), macOS only: on Linux a test executable's
  symbols are not in its dynamic symbol table without `-rdynamic`, so the
  CI job (Ubuntu) cannot run it; the process lookup itself stays covered on
  every system by `capi.rs` (`fdimf`).

**A defect found and fixed.** Under `-mem0` the program crashed (SIGBUS):
a table moved to the manager's storage leaves only its address in the
struct field, which `element_ptr` follows but `var_ptr`, used for
`LoadVarAddress`, did not; the callee wrote its results over the fields
around the slot. `lower/function.rs` gains `var_address`, which follows the
slot of an external struct field or static. `nffunction` is the only
producer of `LoadVarAddress`, so no other program's code changes. J1 must
handle the same case in Cranelift.

Mutations rejected: the constant call moved to the sample loop (the
`instanceConstants` test fails); `var_address` reverted (the `-mem0` test
crashes). Not run locally: the static LLVM link mode of the CI job.

### J1 — Cranelift lowering (M)

**Deliverables.**

- `LoadVarAddress` for struct arrays in `lowering.rs` and `subset.rs`: the
  `dsp` base pointer plus the field offset, and, under `-mem0`, the pointer
  read from the field's slot when the array is manager-allocated
  (`StructLayoutPlan` decides);
- a `void` result in the unsigned host-function path of `lower_fun_call`
  and in `ensure_import` (no return parameter, no result read), with `Drop`
  of such a call;
- the J0 programs run through the Cranelift C API
  (`registerCCraneliftForeignFunction`) in `crates/cranelift-ffi/tests/`.

**Pass criteria.** The J0 programs bit-identical between Cranelift, LLVM
and the Rust reference, both precisions, `-mem0` included; no change to the
Cranelift output of any program without `nffunction` (the impulse lanes
`cranelift` 133/133, and the generated CLIF of the self-contained corpus
unchanged); mutations rejected: an address offset by one element, the
output array passed first.

**Outcome (2026-11-28).** `crates/codegen/src/backends/cranelift/`:

- `lowering.rs`: `lower_load_var_address` (struct field through
  `struct_table_base`, static through `static_table_base`, so a `-mem0`
  table is followed through its slot from the start); `lower_void_fun_call`,
  reached from `Drop` of a `void` `FunCall`, for a host function registered
  without a signature; `ensure_import` takes an optional result (the cache
  key of every existing import is unchanged);
- `subset.rs`: `LoadVarAddress` of a struct or static array accepted.

`crates/cranelift-ffi/tests/nffunction_probe.rs`, through the C API, eight
tests, all passing: the J0 programs (one call per sample, `-double` with
`double` buffers, one call per frame inside `ondemand` bit-identical to the
pure Faust twin, a second `init` that starts over, constant arguments in
`instanceConstants`, `-mem0`), an unbound name refused with the function and
`registerCCraneliftForeignFunction` named, a registration with a signature
refused (the signed-call shape check names the `void` result), and, with
the `llvm` feature, the two JITs rendering the same samples.

Mutations rejected: the address offset by one element (the process aborts),
the arguments reversed so the output array comes first (four tests fail).
No other program can change: `LoadVarAddress` and `void` calls are produced
by `nffunction` only, and every other import keeps its result. Checked: the
impulse lane `cranelift` passes 93/93 with the runner rebuilt from this
change (the default local manifest; its 40 clock-domain programs need
references the C++ oracle of this machine cannot produce), and the
`codegen`, `cranelift-ffi` and `compiler` tests pass. Not run:
`compile-budget-check` (it cannot run on this machine; the change is in the
Cranelift backend, outside the C++ codegen path the budget times).

### J2 — Checked pointer signatures (S, after D3)

**Deliverables.** `HostFunctionSignature` and its parser extended (D3);
`resolve_native_host_call` checks an `nffunction` call against a signed
binding (two pointer parameters of the declared element types, `void`
result) for both JITs.

**Pass criteria.** A signed binding of the right shape runs as an unsigned
one; factory creation fails, naming the declaration and the prototype, for:
`float*` against an `int` list, `double*` under `-single`, one parameter
instead of two, a `float` result; the existing scalar prototypes parse and
check as before (their tests unchanged).

**Outcome (2026-11-28).** Rather than adding pointer variants to
`HostScalarType`, which the interpreter and the math-function checks use as
scalars only, `crates/codegen/src/backends/host_function.rs` gains a form of
its own:

- `HostParam` (a scalar, or a pointer to one, `const` or not),
  `HostPointerSignature` (`ret: Option<HostScalarType>`, `params`), and
  `HostSignature` (`Scalar` or `Pointers`) with `parse`, `prototype` and
  `Display`. `HostSignature::parse` hands a prototype with no pointer and no
  `void` result to `HostFunctionSignature::parse`, so scalar prototypes
  parse as before; the interpreter's registration keeps
  `HostFunctionSignature::parse`, which still refuses pointers. A `void`
  result needs a pointer parameter: `void(float)` and `void()` stay refused
  at registration, as `typed_foreign_function_probe.rs` requires (no Faust
  call can use them).
- `ExternFunction::signature` is an `Option<HostSignature>`; the
  `cranelift-ffi` registry stores one, and
  `registerCCraneliftForeignFunctionWithSignature` parses it.
- `check_pointer_call` (`cranelift/math.rs`, public, re-exported) checks a
  `void` call against the registered function: no signature passes, a
  pointer prototype passes when it is `void name(const T*, U*)` for the two
  arrays' element types (the input may be written without `const`),
  anything else is refused naming both prototypes. Cranelift calls it in
  `lower_void_fun_call` and in `subset.rs`; LLVM in `lower/expr.rs` for a
  name bound in `extern_functions` (a process symbol has no signature).
  `resolve_call` refuses a pointer prototype for an `ffunction` call, and a
  scalar one for an `nffunction` call.

The public API baseline gains eight items in `codegen` (the three types,
their methods, `check_pointer_call`): the boundary widening D3 asked for.

Tests: two unit tests in `cranelift/tests.rs` (the parser, including the
scalar parser still refusing pointers; the check, with five refusals and
the scalar and unbound cases), and in both JIT test files a signed binding
of the right shape running as an unsigned one (`-double` too on Cranelift)
and factory creation refused, naming both prototypes, for `float*` against
an `int` list, `double*` under `-single`, one parameter instead of two and
a `float` result (and a scalar prototype on LLVM). Mutation rejected: the
element types ignored in the check. Impulse lane `cranelift` 93/93 with
the runner rebuilt from this change; `codegen`, `cranelift-ffi`,
`interp-ffi`, `compiler` tests, and `llvm-ffi` / `cranelift-ffi` with the
`llvm` feature, pass.

### J3 — Validation and diagnostics (S)

**Deliverables.**

- An unbound `nffunction` symbol fails factory creation on both JITs with a
  dedicated message: the function, "`nffunction` needs a host function: the
  JIT does not compile `<header>`", and the binding entry point of that JIT;
- `faustprobe --engine llvm` reports LLVM's own message when the Cranelift
  recompilation for diagnostics fails on the same construct;
- the CLI validator per D5;
- `other_backends_reject_nffunction` updated (the JITs per D5, `mojo` and
  `asc` added: both refuse today, checked by hand on 2026-11-28);
- DIFF-SRC-006 updated: the JITs, how to bind, what stays C/C++ only.

**Pass criteria.** Each message checked by a test (human text and the
diagnostics JSON code); the interpreter and the other backends still refuse
by name.

**Outcome (2026-11-28).**

- Unbound name: `check_pointer_call` takes the calling JIT's binding entry
  points, `CRANELIFT_NFFUNCTION_BINDING` (crate-private in `codegen`) or
  LLVM's private `LLVM_NFFUNCTION_BINDING`; the message names the function, the
  prototype to bind, says the JIT does not compile the header the
  `nffunction` names (generic: the FIR call does not carry the header
  name), and lists that JIT's entry points only. LLVM now checks every
  `void` call not bound among the process's symbols, so an unbound one
  gets this message instead of the Cranelift-worded "no Cranelift
  implementation" of `resolve_call`.
- `faustprobe --engine llvm`: after an LLVM failure the probe recompiles
  through Cranelift for front-end diagnostics; a Cranelift failure whose
  report is `FRS-CODEGEN-0001` (its own code generation) no longer counts
  as a front-end failure, so LLVM's message is reported, prefixed `LLVM:`.
- D5: `faust-rs -lang llvm` refuses a program with an `nffunction`
  (detected in the FIR as a prototype-only `void (T*, U*)` declaration,
  `execution::fir_calls_nffunction`) with `FRS-EXEC-NFFUNCTION-BACKEND`, as
  `-lang cranelift` already did; for the two JITs the refusal adds that they
  run it when embedded with the function bound. `other_backends_reject_nffunction`
  gains `mojo` and `asc`.

Tests: the unbound messages on both JITs (text, and on Cranelift the
probe's diagnostics JSON, `FRS-CODEGEN-0001` / `FRS-CGEN-CLIF-0002`), the
LLVM engine's message, `-lang cranelift` and `-lang llvm` refusing with the
`FRS-EXEC-NFFUNCTION-BACKEND` detail code in the JSON report (written to
standard output). Mutation rejected: the probe's backend-failure guard
removed.

### J4 — `faustprobe` (M, after D2)

For D2(a):

**Deliverables.** `--foreign-lib <PATH>` (repeatable) in the probe's Clap
CLI; the library loaded once, every foreign function name of the program
looked up in it and bound before the factory is created, on both engines;
an unresolved name reported with the J3 message plus the libraries searched;
the faustprobe user guide and its `--help` snapshot.

**Pass criteria.** A test that builds a tiny adapter with the system C
compiler when one is present (as `crates/compiler/tests/nffunction.rs`
does), loads it and runs an `nffunction` program on both engines, outputs
within 1e-6 of the C++ build of the same program and adapter (criterion of
gap 2.3(a)); the probe's byte-for-byte output harness updated on purpose;
`cli-parser-check` passes.

For D2(b), the phase becomes a design note first (names, sizes, real-FFT
layout, numerical criterion against `an.fft`), to be weighed against the
FIR kernel.

**Outcome (2026-11-28), D2(a).**

- `faustprobe --foreign-lib PATH` (Clap, repeatable;
  `src/bin/faustprobe/cli.rs`), bound before any factory is created
  (`setup::bind_foreign_libraries`, called once per process after the
  engine is set; the `--check determinism` child receives the option too).
- `crates/cranelift-ffi/src/probe/foreign_lib.rs`: `ForeignLibraries` loads
  each library with `libloading` 0.8 (new dependency of `cranelift-ffi`,
  already in the local registry), `RTLD_NOW | RTLD_GLOBAL` on Unix, and keeps
  it loaded for the process; `bind` registers each exported name with
  `registerCCraneliftForeignFunction` (address) and, with the `llvm`
  feature, `registerCForeignFunction` (name, found among the process's
  symbols). Names the JITs already resolve (`native_host_symbols`) are left
  alone. No C entry point is added (D1).
- The names come from the program's signals, both precisions' (one run may
  compile either): `compiler::execution::foreign_function_names`, public.
  A front-end failure there binds nothing; the compilation that follows
  reports it with its diagnostics.
- A name no library exports is reported (`faustprobe: `x` is in none of the
  --foreign-lib libraries (...)`), then the factory fails with the J3
  message.
- `tests/corpus/nffunction/nffft.h` gains `NFFFT_LINKAGE` (default
  `static inline`, unchanged for the C/C++ builds); `-DNFFFT_LINKAGE=`
  exports its functions for a shared library. With it, the STFT at
  N = 1024 over vDSP runs in `faustprobe` at 3,128 times real time on LLVM
  and 739 times on Cranelift (release, this Mac).
- The faustprobe user guide (§3, "Foreign functions") and the `--help`
  snapshots.

Tests: `crates/cranelift-ffi/tests/foreign_lib_probe.rs` builds a tiny
adapter with the system C compiler (skipped with a message without one) and
runs the probe binary on both engines and both precisions; the outputs are
the adapter's own arithmetic, bit for bit (a stricter reference than the
1e-6 against a C++ build of the pass criterion, the functions being the
same), plus the unbound, missing-name and unloadable-library cases, and the
names read from the signals. Mutation rejected: the LLVM registration
removed. Loading without `RTLD_GLOBAL` is not detectable on macOS, where
`dlopen` makes symbols global by default; the Ubuntu CI job, where the
default is local, covers it.

## 6. Order and sizes

| Order | Phase | Needs | Size |
|---|---|---|---|
| 1 | J0 LLVM tests | — | S |
| 2 | J1 Cranelift lowering | — | M |
| 3 | J3 validation and diagnostics | D1, D5 | S |
| 4 | J2 pointer signatures | D3 | S |
| 5 | J4 `faustprobe` | D2 | M |

J0 and J1 change no public surface and can start without any decision.

## 7. Risks

- **ABI trust.** An unsigned binding is called with the declaration's types,
  as for `ffunction`: a wrong host function corrupts memory instead of
  failing. J2 is the mitigation; the unsigned path stays for C++ parity of
  `registerForeignFunction`.
- **Serialization.** An LLVM factory written as bitcode or machine code
  names its host calls by symbol; functions bound by address must be passed
  again to the reader (DIFF-GAP-010 already states this). Process-symbol
  bindings survive. Cranelift serialization rebinding (DIFF-API-003) needs
  the same check for the two-pointer calls; add one case to each
  serialization test.
- **`-mem0`.** If the memory manager moves struct arrays to managed storage,
  `LoadVarAddress` must follow the pointer slot; J0 and J1 test it.
- **Dynamic loading (J4).** Platform differences (`dlopen` / `LoadLibrary`,
  `.dylib` / `.so` / `.dll`); the test builds the library itself or is
  skipped with a message where no C compiler exists.
- **Thread safety of adapters.** Unchanged and out of scope; the guide must
  keep saying that `nffft.h` creates its vDSP plans lazily in statics.

## 8. Relation to the FFT kernel

The FIR kernel of the review's §5.2 would give every backend a fast,
differentiable FFT with no external ABI. This plan gives the two JITs the
external door (vDSP, FFTW, a host library) that C and C++ already have:
the fastest path where a vendor library exists, the only path to a host's
own DSP code. The two do not overlap except under D2(b), which is why D2(b)
is not recommended.

## 9. Registry and documentation impact

None until code lands. Then: DIFF-SRC-006 (backends, binding, refusal
paths), the faustprobe user guide (J4), the `interleave-fft-guide-en.md`
support matrix, the parity matrix of `crates/llvm-ffi` if a C entry point
changes (D1(b) only).

## 10. References

- [`nffunction-multiple-outputs-proposal-2026-10-08-en.md`](nffunction-multiple-outputs-proposal-2026-10-08-en.md): the primitive, §4 ABI, §10 version 1.
- [`fft-processing-gaps-analysis-2026-10-14-en.md`](fft-processing-gaps-analysis-2026-10-14-en.md): gap 2.3.
- [`fft-support-review-and-plan-2026-11-14-en.md`](fft-support-review-and-plan-2026-11-14-en.md): §5.2 FFT kernel, §5.6 `nffunction`.
- [`llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md`](llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md): the LLVM JIT, host calls, serialization.
- [`llvm-dsp-ffi-parity-matrix-en.md`](llvm-dsp-ffi-parity-matrix-en.md): `registerCForeignFunction`.
- [`faust-rs-vs-faust-cpp-differences-en.md`](faust-rs-vs-faust-cpp-differences-en.md): DIFF-SRC-006, DIFF-GAP-010, DIFF-API-003.
