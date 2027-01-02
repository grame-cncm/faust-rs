# box-ffi

Faust-style C/C++ export for box construction, matching, and conversion to
signals/source, backed by Rust `boxes::BoxBuilder` and `boxes::match_box`.

## Scope

- Exposes a broad `Cbox*` constructor family (`libfaust-box-c.h` style):
  primitives, arithmetic and comparison operators, math functions, routing
  (`CboxPar*`, `CboxSeq`, `CboxSplit`, `CboxMerge`, `CboxRec`, `CboxRoute`),
  tables, selectors, UI widgets, soundfiles, waveforms, and foreign
  primitives (`CboxFFun`).
- Exposes the broad matcher family declared by the maintained C header,
  including `CisBoxPrim0..5`, `CisBoxAppl`, `CisBoxAccess`, and
  `CisBoxMetadata`.
- Exposes the pipeline-conversion helpers:
  - `CDSPToBoxes` — compile DSP source text to a box graph,
  - `CboxesToSignals` / `CboxesToSignals2` — propagate a box graph to signals,
    which keep the controls and the clocked blocks of the box,
  - `CcreateSourceFromBoxes` — generate backend source from a box graph, in
    `asc`, `c`, `cmajor`, `codebox`, `cpp`, `fir`, `interp`, `julia`, `mojo`,
    `rust` or `wast`, with the compile options of the command line.
- Prints boxes as Faust source (`CprintBox`) and signals as expressions
  (`CprintSignal`).
- Exposes the C++ interface of the reference (`libfaust-box.h`) as inline
  functions over the C API, with the same signatures. An applied constructor
  (`boxAdd(Box, Box)`) also has the C spelling (`boxAddAux(Box, Box)`).
  DIFF-API-009 lists what a client can see differ.
- Adds two Rust-port constructors, `CboxFad` and `CboxRad`, absent from the
  reference header.
- Uses `tree-ffi` for shared tree handles, context-owned C strings,
  null-terminated handle arrays, and common Box/Signal enum definitions
  (`SType`, `SOperator`).

## Context model

A process-global context (`createLibContext` / `destroyLibContext`), owned by
`tree-ffi`, holds one mutable `TreeArena` and maps opaque C handles
(`Box` / `Signal`) to arena node ids. `box-ffi` and `signal-ffi` share this
single context, so handles created by either crate are interchangeable in the
common helpers.

## Notes

- `Box` handles are opaque and stable within one active context.
- `Ctree2str` and `CprintBox` return heap C strings allocated by Rust, and
  `CboxesToSignals*` null-terminated `Signal*` arrays; release both with
  `freeCMemory`, also after `destroyLibContext`.
- Matcher out-parameters and error buffers are written only on success;
  invalid pointers produce `null` / `false` / `0` results.
- A signal holds the number of its control or of its clock domain. The shared
  context has one table of each, so that signals of several boxes can be
  combined (`src/adopt.rs`).

## Errors

`error_msg` (`CDSPToBoxes`, `CboxesToSignals*`, `CcreateSourceFromBoxes`) is
4096 bytes by the reference contract, caller-allocated, its size never passed,
so it cannot grow. `getCCompleteBoxError()`, an addition of this port, returns
the complete text of the last error this thread reported through one: the
message, not cut, followed for a `CDSPToBoxes` failure by the compiler's
rendered diagnostics (location, source snippet, notes, fixes), where the buffer
only gets "parse failed for x: errors=1, recoveries=0, diagnostics=1". The other
failures of this API concern boxes built through it, which have no source text:
their complete text is their message. Per thread, owned by the library (do not
free it), null before the thread's first error, valid until its next one, not
reset by a success; same contract as `getCCompleteDSPError` and the backends'
entry points.

`getCBoxErrorDiagnostics()` returns the typed form of a `CDSPToBoxes` failure,
the compiler's complete diagnostics-v2 JSON report (codes, byte ranges, facts,
fixes with their edits and applicability; `request.backend` is `"box"`), and
**null for every other failure of this API**, which has no typed diagnostics,
even right after a `CDSPToBoxes` failure that had some.

## Source provenance

The exported C symbol names and signatures mirror the C++ reference header
`architecture/faust/dsp/libfaust-box-c.h`, plus the additions listed above, and
`libfaust-box.h` those of `architecture/faust/dsp/libfaust-box.h`.

## Relationship to other crates

- `boxes` — owns `BoxBuilder` / `match_box`; this crate only adapts them to the
  C ABI.
- `tree-ffi` — shared handle model, global context, and enum definitions.
- `signal-ffi` — sibling C ABI crate sharing the same context.
- `compiler`, `propagate`, `codegen`, `transform` — drive the conversion
  helpers (`CDSPToBoxes`, `CboxesToSignals*`, `CcreateSourceFromBoxes`).
- `faust-ffi` — re-exports these symbols (`box_api`) in the unified
  `libfaust-rs` distribution artifact.
