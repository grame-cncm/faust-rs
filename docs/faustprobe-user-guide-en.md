---
title: "faustprobe: user guide"
date: 2026-08-16
page-size: A4
margins: 20 22
page-numbers: true
font-body: Roboto
font-heading: Roboto Condensed
font-mono: Roboto Mono
---

**Date:** 2026-08-16

**Audience:** anyone who needs to render a Faust DSP offline and get numbers
out of it — checking that a filter is stable, that an oscillator does not
alias, that a compressor's attack lands where it should, or that a change to a
library function did not move its output.

**Companion:** the design note
[`faustprobe-generic-test-tool-design-2026-08-14-en.md`](../porting/faustprobe-generic-test-tool-design-2026-08-14-en.md),
which explains why the tool exists and what it deliberately does not do.

---

## 1. What it is

`faustprobe` compiles a `.dsp` through the Cranelift JIT, renders it offline
with a chosen excitation, and prints either the samples or a summary. It sets
controls, schedules changes at exact frames, sweeps parameters, and reduces a
render to a single number per channel.

It is a *measuring* tool. It hands over samples and scalars; it does not plot,
does not compare against a reference, and stops short of anything that needs a
spectrum rather than a number. Where that boundary falls is §9.

```
faustprobe [OPTIONS] <FILE>
```

Exit status is `0` on success and `1` on any error — an unresolvable control, a
value outside its control's range, a malformed argument, a program that does
not compile, a render that produced non-finite samples or went above
`--fail-above`. That makes it usable directly in a shell gate.

## 2. First contact

```bash
faustprobe -I /path/to/faustlibraries filter.dsp
```

With no other flag this renders 15 000 frames at 44 100 Hz, feeds an impulse to
every input, and prints CSV on stdout with a `#`-prefixed summary on stderr:

```
frame,out0
0,1.0
1,0.78
2,0.6083999
…
# frames=15000 sr=44100 window=0..15000 (15000 frames)
# out0: peak=1.0 rms=0.013047670922390269 dc=0.0003030302538287278 finite=yes peak_at=0
```

(`filter.dsp` is `process = _ : + ~ *(0.78);`, in single precision.) `peak_at` is
the frame of the first sample that reached the peak, `none` for a silent
render: whether a maximum is the onset, a control event or a level still rising
at the end of the render is the first thing to know about it.

The split matters when piping: `> samples.csv` keeps the data and lets the
summary reach the terminal.

## 3. Compiling and rendering

| Flag | Meaning |
|---|---|
| `-I, --import-dir DIR` | Faust library search path, repeatable |
| `--engine cranelift\|llvm` | the JIT that compiles and runs the program (default `cranelift`); `llvm` needs a faustprobe built with `--features llvm` (§15) |
| `--opt-level N` | the JIT's optimisation level (default 0 for Cranelift, -1, the maximum, for LLVM) |
| `--timeout SECONDS` | maximum compilation time of each program (default 0, no limit; see "A compilation that does not end") |
| `--sr HZ` | sample rate (default 44100) |
| `--block N` | frames per `compute` call (default 64) |
| `-n, --render N` | frames to render (default 15000) |
| `--fail-above LEVEL` | fail when a sample of the window exceeds `LEVEL` in magnitude, and say where first (see "When a render fails") |

### The compiler's options

The `faust-rs` options that choose the program or change the code the JIT
runs are forwarded to the compiler. They are `faust-rs`'s own declaration
(`compiler::CompileOptionArgs`), shared rather than copied: the same names,
single-dash spellings, defaults, value checks and help text as `faust-rs`.

| Flag | Meaning |
|---|---|
| `-pn NAME`, `--process-name NAME` | compile the definition `NAME` instead of `process` |
| `-double`, `-single` | double- or single-precision samples (single, the default); the last one given wins |
| `-vec`, `-vs N`, `-lv 0\|1` | vector mode, its chunk size (default 32) and loop variant (default 0); without `-vec`, `-vs` and `-lv` have no effect, as with `faust-rs` |
| `-ss N`, `--scheduling-strategy N` | scheduling strategy (0 depth-first, the default) |
| `-mcd N`, `-dlt N` | delay-line thresholds: shifted copy up to `-mcd` (default 16), exact-size buffer above `-dlt` |
| `-ct 0\|1`, `--check-table 0\|1` | table index range check (default 1) |
| `-ftz 0\|1\|2`, `--flush-to-zero 0\|1\|2` | flush subnormal values of the recursive signals to zero (default 0); `2` uses a bitcast of the exponent, `1` a comparison with the smallest normal number |
| `-table-init runtime\|const`, `--table-init-sample-rate HZ` | how `rdtable`/`rwtable` content is produced |
| `-bra-tape N` | samples one `rad` reverse tape holds, the largest `--block` over which the gradients of a `rad` through delays and recursions are exact (default 8192, a power of two) |

One test of a library's test file, without writing a file around it:

```bash
faustprobe -I . -pn parametric_eq_demo_test -n 4096 --quiet tests/demos_tests.dsp
```

They apply to FILE and to the OTHER of `--compare`, and to both processes of
`--check determinism`; `--check width` changes only the precision.
`--process-name` is refused with `--eval`, whose expressions are the program,
and every one of them but the precision with `--nvoices`, whose voices are
compiled without them. `-mem0`, `-ec` and `-os` are declared but refused: they
would need a host that supplies a memory manager, calls `control`, or drives
`frame`. The options that describe an output (`-o`, `-lang`, `-a`, the dumps)
are not declared at all. Either way it is an error, never an option ignored.

### When the program does not compile

Nothing is rendered, the exit status is `1`, and the error on stderr is the
compiler's complete diagnostic, the one `faust-rs` prints: the location, the
source line with its markers, the notes and the suggested fix.

```
reverb.dsp:2:21: error [FRS-PARSE-0001] syntax error: unexpected `;`, expected `)`
  2 | process = _ : *(0.5 ;
    |                     ^ unexpected token
    |                ^ `(` opened here
  = fix (machine-applicable): insert `)`
```

So the probe answers "does it compile?" as well as `faust-rs` does, and for the
path it measures: the Cranelift JIT in the width asked, which is not the path
`faust-rs -lang cpp` takes. `faustprobe -n 1 file.dsp` is the shortest such
check. (The probe compiles through the C API, whose `error_msg` buffer is 4096
bytes by contract and carries the summary line only; the rest comes from
`getCCompleteCraneliftDSPFactoryError`, which any host of that API can call.)

**`--error-format json`** is the same failure for a program instead of a
person: the compiler's diagnostics-v2 report on stdout, one JSON document and
nothing else, and the summary line alone on stderr. It carries what the text
renders, typed: the code, the byte ranges in each source, the facts, and the
fixes with their edits, so that a machine-applicable fix is applied without
reading prose:

```json
"code": "FRS-PARSE-0001",
"fixes": [{
  "applicability": "machine_applicable",
  "edits": [{ "range": { "source_id": 0, "start": 38, "end": 38 }, "replacement": ")" }],
  "title": "insert `)`"
}]
```

It is the complete report, the one the WebAssembly bindings return (every
label, fact, trace and fix), with `"request": {"backend": "cranelift"}`; the
schema is that of `faust-rs --check --error-format json`
(`docs/user-diagnostics-guide-en.md`). Only a compile failure has a report: any
other error (a value out of range, a non-finite render, a failed comparison)
is text on stderr under either format, and stdout is then empty. FILE and the
OTHER of `--compare` are compiled before anything is printed, so the document
is alone on stdout. It is refused with `--eval`: the report's ranges are byte
offsets in the source that was compiled, which is then the file wrapped and
followed by the expressions, and a fix applied to the file at those offsets
would land elsewhere. The probe reads the report as any host of the C API
can, from `getCCraneliftDSPFactoryErrorDiagnostics` (the README's "Compile
errors" has the four such functions and their contract).

**`--color auto|always|never`** colors the human text of a compile failure, as
`faust-rs` does: by default when stderr is a terminal, following `NO_COLOR`,
`CLICOLOR` and `CLICOLOR_FORCE`, and never when stderr is redirected, so a
script or an agent reading it gets plain text. `always` and `never` outrank the
environment. Measurements on stdout and the JSON report are never colored.

### A compilation that does not end: `--timeout`

A recursion without a base case is refused in any case, when the evaluator
runs out of depth. One that ends, but only after an exponential number of
calls, is compiled for ever:

```faust
f(0, x) = x;
f(n, x) = f(n - 1, x), f(n - 1, x + 1) :> _;
process = _ <: f(40, _);
```

`--timeout SECONDS` (or `-timeout`) limits the compilation, as with
`faust-rs`. Beyond the limit the command fails as on any program that does not
compile, with exit status `1` and nothing on stdout:

```text
$ faustprobe -n 1 --timeout 5 explode.dsp
error [FRS-COMP-0008] compilation timeout (5s limit exceeded)
  = note: program: `explode.dsp`
  = help: raise `--timeout`, or set it to 0 to disable it; a recursion whose argument never becomes a constant can also run until the limit
```

and, under `--error-format json`, with the diagnostics report on stdout.

- **Only compilations are limited**, never a render: a long `-n`, a sweep or
  a `--train` takes the time it takes.
- **Each program has the whole limit**: FILE, the OTHER of `--compare`, the
  effect of `--nvoices`, the second compilation of `--check width` and
  `--check determinism`, the small program that counts the outputs of several
  `--eval`. A command that compiles two programs can take twice the limit.
  The note names the one that exceeded it.
- **Every phase is covered**, from the parser to the JIT. With `--svg` it is
  the evaluation and the drawing.
- **The default is no limit**, where `faust-rs` has 120 s: a large program
  that takes minutes to compile is no error here. Give one in a script or to
  an agent, which would otherwise wait for ever; such a program also takes
  gigabytes of memory within seconds.

### Evaluating an expression: `--eval`

`--eval EXPR` probes an expression evaluated **in the scope of the file**
instead of the file's `process`. The file may be a `.lib`, which has no
`process` and could not otherwise be given to the tool; the expression sees its
definitions unprefixed, as inside the library, and its imports:

```
$ faustprobe --double -n 1 --in zero \
      --eval 'absorb_pole_exact(1709, 2.0, 0.5)' --eval 'absorb_pole(1709, 2.0, 0.5)' jot.lib
frame,"absorb_pole_exact(1709, 2.0, 0.5)","absorb_pole(1709, 2.0, 0.5)"
0,0.1981164814632339,0.5019283066233194
```

A question about a sub-expression costs a command, not a file with an `import`
and a `process`. The flag repeats, the expressions' outputs standing side by
side in the order given; an expression with several outputs gets `EXPR[0]`,
`EXPR[1]`, … (the columns are attributed by the number of outputs of each
expression, which a second, tiny program computes with `outputs(EXPR)`). A
header field that holds a comma is quoted, as CSV has it. With the statistics
comes a legend, `# eval out1 = EXPR`, which is what names the outputs under
`--quiet`, in a sweep (whose columns keep their `REDUCTION_outN` names) and in
JSON (an `eval` array).

Everything else applies to the program the expressions make: an expression
with inputs is a processor and is fed by `--in`
(`--eval 'fi.lowpass(2, 1000)' filters.lib` is an impulse response); its
controls are listed, set and swept, under the paths they have in the file, and
only those the expressions use exist; `--out`, `--fail-above` and `--train`
work as usual.

Faust evaluates lazily, and that decides what an `--eval` checks: **only what
the expression uses is evaluated**. `--eval 0 file.lib` therefore checks that
the library parses and that its imports resolve, nothing more: an undefined
symbol in a function nobody calls passes. To check a function, evaluate it; the
error then cites the library's own line:

```
$ faustprobe --eval 0 jot.lib               # passes: `gamma` is not evaluated
$ faustprobe --eval 'gamma(2.0)' jot.lib
jot.lib:81:14: error [FRS-EVAL-0002] undefined symbol `oops`
  81 | gamma(t60) = oops + exp(0.0 - 3.0 * LN10 / (t60 * ma.SR));
```

What an expression sees is the file's **top-level** definitions: one local to
a `with` block is not in scope, and the error says so. The file's own `process`
is not evaluated at all, so a program that does not define one, or whose
`process` is broken, can still be asked about its parts.

When the compilation fails, a location in the file is the file's own line (the
wrapper `--eval` puts around the file shares its first line, whose columns
alone are shifted), and a location in an expression is `<eval k>`, with the
expression as its source line:

```
$ faustprobe --eval scale --eval 'third(1) + quarter' small.lib
<eval 1>:1:12: error [FRS-EVAL-0002] undefined symbol `quarter`
  8 | third(1) + quarter
    |            ^^^^^^^ failing use
  1 | __faustprobe_env = environment{ // a small library
    | ^^^^^^^^^^^^^^^^ enclosing definition
  …
  = note: <eval 1> is `--eval 'third(1) + quarter'`, line 8 of the source as wrapped
  = note: `__faustprobe_env = environment{...` and `process = ...` are the wrapper `--eval` puts around the file
```

A literal argument is folded at compile time, a control is computed at run
time, and the two can differ in the last bit:
`absorb_pole(967, 2.0, 0.5)` reads `0.28400507460781155` and the same function
of two sliders at 2.0 and 0.5 reads `0.2840050746078115`. `--eval` is how to
tell which one a program's output is. It does not combine with `--nvoices` or
the impulse-test protocol.

`--double` is worth reaching for whenever the measurement is near the noise
floor, or when the DSP evaluates trigonometric functions of a large argument —
single precision loses accuracy there and the loss can be mistaken for a defect
in the DSP.

`--block` changes how the render is chopped, not what it computes: a correct DSP
gives the same samples at any block size. A result that moves with `--block` is
itself a finding.

## 4. Excitation

`--in MODE` chooses what enters the DSP:

| Mode | Signal |
|---|---|
| `zero` | silence — the right choice for a generator, which needs no input |
| `impulse` | 1 on the first frame of every input, then 0 (the default) |
| `impulse:CH` | the same, on channel `CH` only; a channel the program does not have is an error (`the program has 2 inputs, channels 0 to 1`), where it used to excite nothing and leave a silence to explain |
| `dc` | constant 1 |
| `white[:SEED]` | white noise; the seed makes it reproducible |
| `sine:HZ` | a sine at `HZ` |
| `file:PATH[:CH]` | the channels of an audio file, `.wav` (PCM or float), `.f64` or `.f32` (raw little-endian, mono); input `i` reads channel `i`, a mono file feeds every input, `:CH` picks one channel for all; silence past the end. The samples are read at `--sr`: give the file's rate there (a WAV at another rate gets a warning; a raw file carries none) |

```bash
faustprobe --in zero -n 4 gen.dsp          # a generator drives itself
faustprobe --in "white:7" reverb.dsp       # reproducible noise
faustprobe --in "sine:1000" clipper.dsp    # drive a nonlinearity
```

`--skip N` drops the first `N` frames from both the dump and the statistics,
which is how a start-up transient is excluded. `--every N` prints one frame in
`N`, for eyeballing a long render.

## 5. Controls

`--list-params` shows what the DSP exposes, with the kind of every entry
(`slider`, `nentry`, `checkbox`, `button`, `bargraph`), and exits:

```
$ faustprobe --list-params synth.dsp
path                                         kind            init        min        max       step
/osc/freq                                    slider         440.0       50.0     2000.0       0.01
/osc/gain                                    slider           0.5        0.0        1.0      0.001
/osc/level                                   bargraph         0.0        0.0        1.0        0.0
```

A bargraph is listed with the controls because it shares their address
space, but it is an output of the program: see "Bargraphs" below.

With `--format json` the list is a document, for a script that builds its
command lines from the program: `controls[]` (`path`, `kind`, `init`, `min`,
`max`, `step`), `inputs` and `outputs`, with the `schema_version`,
`provenance`, `dsp` and `sr` of every document. The numbers are the shortest
text at the program's width read back as JSON numbers, whatever `--precision`
says: a step of `0.01` in a single-precision program is `0.01`. Under
`--nvoices` it lists the controls of one voice, with `nvoices`,
`voice_inputs`, `outputs` and `effect` (`null`, or its `inputs` and
`outputs`).

`--set PATH=VALUE` writes a control before rendering, repeatable. `PATH` may be
a full address or a trailing fragment of one, so `--set freq=100` finds
`/osc/freq`. An ambiguous fragment is reported rather than resolved arbitrarily:

```
$ faustprobe --set gain=1 stereo.dsp
faustprobe: `gain` is ambiguous, matches: /amb/left/gain, /amb/right/gain
```

Everything a render will write is checked before any render: an unknown
path, an ambiguous fragment, a bargraph or **a value outside the control's
range** in `--set`, `--sweep` or `--at` is an error, not a render:

```
$ faustprobe --sweep gain=0.5,1,7 --reduce peak synth.dsp
faustprobe: `gain`=7 is outside the range [0, 1] of /osc/gain (--clamp accepts it, clamped to the range)
```

A Faust host never writes outside a widget's range and a DSP is not compiled to
expect it, so the render would clamp the value; and a render at 1 in a row
labelled 7 looks like a measurement of 7. `--clamp` accepts such a value, and
says what it did: `# clamped /osc/gain: 7 -> 1` with the statistics (on stderr
before a sweep's rows), a `clamped` array in the JSON runs concerned, and sweep
rows that carry the value used, `1`, not the one asked for. With `--train` the
same holds for `--set`: a starting point outside the range is an error. A
`nan` is held by no range: under `--clamp` it is the control's initial value
(`# clamped /osc/gain: NaN -> 0.5`), and the render, a scheduled write or a
descent runs with that value, which is what the line says.

The bounds reach a host in single precision, whatever the program's width: a
range declared `[0.1, 0.7]` is known as `[0.100000001, 0.699999988]`. A value is
in range at that precision, so `--set x=0.7` is accepted, and a
double-precision program receives the `0.7` that was typed, not the float below
it; the error message prints the range as declared.
Under `--nvoices` the rule is the same, for the control of every voice and
for the effect's (§10).

`--at FRAME PATH=VALUE` writes a control at an exact frame. The render cuts
the block it falls in into slices so the change lands on the requested frame
rather than at the next block boundary — which is what makes an attack
measurable. The grid of `--block` frames stays: the block is handed over
whole, as a host calls `compute` with its buffer size and gets its timed
events rendered inside (faustwasm's `FaustOfflineProcessor`), and the last
block has the frames left:

```bash
faustprobe --at 0 gate=1 --at 1 gate=0 --in zero -n 5000 pluck.dsp
```

That pair is the idiom for a one-sample trigger on a `button`.

### Bargraphs

A `hbargraph` or `vbargraph` is how a Faust program shows a value: a level, a
detector's state, a learned coefficient, the parameters a preset selected.
The program writes it, once per sample; a host reads it. `faustprobe` reads
every bargraph after a render and reports it with the statistics,

```
$ faustprobe --double --quiet --set preset=4 jot_presets_bargraph.dsp
# frames=15000 sr=44100 window=0..15000 (15000 frames)
# out0: peak=1.2899768930149773 rms=0.04545460382493471 dc=0.0005037494887966796 finite=yes peak_at=1510
# out1: peak=1.2899768930149773 rms=0.04262056900393426 dc=0.00012935283157617836 finite=yes peak_at=1510
# bargraph /jot_presets_bargraph/T60_at_dc=1.9215
# bargraph /jot_presets_bargraph/T60_at_half_the_sample_rate=0.527
# bargraph /jot_presets_bargraph/gain=29.954550372874973
# bargraph /jot_presets_bargraph/long_lines=1.0
```

and, in `--format json`, as a `bargraphs` object in every run, keyed by path
(the key is absent when the program has none; the schema version is
unchanged, the key being an addition). `--bargraphs` puts them in the rows as
well: one column per bargraph, named by its path, after the outputs in the
per-frame CSV dump and after the reductions in a sweep's rows, where it is the
value at the end of each point's render:

```
$ faustprobe --double -n 2000 --sweep preset=0,4,7 --reduce rms --bargraphs jot_presets_bargraph.dsp
preset,rms_out0,rms_out1,/jot_presets_bargraph/T60_at_dc,...
0,0.048635476498202976,0.04863887969523716,0.29,...
4,0.06132501143284588,0.06132501143284588,1.9215,...
7,0.024210882299051106,0.024210882299051106,6.9848,...
```

A bargraph's zone holds the value of the last sample computed, so in a
per-frame dump a row carries the value at the end of the block of the grid
its frame belongs to, a block that `--at` cut included: the time resolution
is `--block`. Lower `--block` to follow a meter more finely. Until 2026-12-12
the grid restarted at each `--at`, and a row read the value at the write. A bargraph
cannot be written: `--set`, `--sweep` and `--at` refuse one,

```
$ faustprobe --set level=1 synth.dsp
faustprobe: `/osc/level` is a bargraph, an output of the program: it cannot be set
```

since the program would overwrite the value at the next block and a sweep
over it would print identical rows that look like a measurement. `--bargraphs`
does not combine with `--format ir`, `--train`, the impulse-test protocol or
`--nvoices`.

## 6. Output formats

`--format` selects what the frames look like.

**`csv`** (default) is `frame,out0,out1,…`, directly pipeable.

**The text of a number** is, everywhere but in `.ir`, the shortest decimal
string that parses back to the same float **at the width the program was
compiled in**, plain or scientific according to the magnitude: `0.78`,
`0.6083999`, `3.3333333333333334e-8`, `NaN`, `inf`. A script that reads it
with `float()` gets the very sample, so a comparison with a reference can use
the tolerance the programs deserve rather than one set by the printing. Samples,
peaks, bargraphs and a control's bounds are at the program's width (an `f32` is
printed as the `f32` it is, `0.001`, not as its double,
`0.0010000000474974513`); means, RMS values, reductions and trained controls
are computed in `f64` and printed as such. `--precision N` prints `N` fixed
decimals instead, and `--precision 9` is the text this tool printed before it
had the flag, for anything pinned to it. Fixed decimals lose small values,
which is why they are no longer the default: `3.3e-8` prints `0.000000033`,
two significant digits, in either width.

**`--out FILE`** writes the rendered window (after `--skip`) to a file and
leaves only the statistics on stdout: the way to hand a long render to a
script, binary and exact instead of one decimal string per sample.

| Extension | Content |
|---|---|
| `.npy` | NumPy array, shape `(frames, outputs)`, `<f8` or `<f4` by width: `numpy.load` returns what parsing the CSV used to build |
| `.wav` | IEEE float, 64 or 32 bits, every output, with the sample rate; `--in file:` reads it back, so a render becomes the excitation or the reference of another |
| `.f64`, `.f32` | raw little-endian samples of a program with **one** output, the layout `--in file:` reads; `.f32` is refused for a double-precision program |

Every frame of the window is written: `--out` refuses `--every`, and also
`--sweep`, `--train` and `--format ir`. Under `--nvoices` it writes the
instrument's outputs, the effect's when there is one (§10).

**`ir`** reproduces the reference impulse-test text, header and zero-clamp
included, for byte comparison against the existing corpus:

```
number_of_inputs  :   1
number_of_outputs :   1
number_of_frames  :      3
     0 :  1.000000
```

**`json`** emits one versioned object. It is the format that carries the full
structure of a sweep.

Every JSON document, the index of `--svg` and the list of `--list-params`
included, says which tool wrote it, so that a result kept in a file can be
traced back:

```json
"provenance": {
  "commit": "b7769e19cfd92e517938aacaa05a996c3a0bb2fc",
  "engine": "cranelift",
  "implementation": "rust",
  "libfaust": null,
  "modified": false,
  "version": "0.9.9"
}
```

`implementation` is `rust` here, `c++` for the port in the Faust repository
and `typescript` for `@grame/faustprobe`, which promise the same options and
output; `version` is the package's; `commit` is the commit of the repository
the binary was built from and `modified` whether its sources differed from it
(both `null` for a build outside a checkout); `engine` is `cranelift` or
`llvm` (`--engine`); `libfaust` is the version of the libfaust a port runs
on, `null` here. `faustprobe -v --format json` prints the provenance alone,
for the engine of `--engine`.

`--quiet` suppresses the per-frame dump and prints only the statistics. Under
`--quiet` (or `--out`) those statistics *are* the output, so they go to stdout
and can be redirected; without it they annotate a dump that already owns stdout
and go to stderr.

### Subnormal samples

A decaying tail ends in subnormal numbers, the ones below the smallest normal
float (about `1.2e-38` in single precision, `2.2e-308` in double), and on a
target that does not flush them to zero each costs far more than a normal
number. When a window holds some, the statistics count them and say where they
start:

```text
$ faustprobe -n 200 --quiet halving.dsp          # process = + ~ *(0.5);
# out0: peak=1.0 rms=0.0816496580927726 dc=0.01 finite=yes peak_at=0 subnormal=23 subnormal_at=127
```

An impulse halved at every sample is `2^-k` at frame `k`: subnormal in single
precision from frame 127 to frame 149, and zero after. The count is **at the
width the program was compiled in**: the same render under `--double` has
none before frame 1023. The fields appear only when the count is not zero; the
JSON channels always carry `subnormal` and `subnormal_at` (null when there is
none). Only the outputs are seen: a subnormal inside a feedback loop that a
later stage absorbs, or that a gain lifts back, does not show here.

### When a render fails

A render with a non-finite sample is an error (except in `--format ir`, where
the artifact is what is judged), and the error says where it starts:

```
$ faustprobe --in dc -n 4000 --quiet --set drive=2 --at 1000 g=1.5 --at 3000 g=0.2 loop.dsp
faustprobe: render produced non-finite samples
  first: frame 1213, out0 (+inf); 2787 of 4000 frames affected
  controls written by then: /loop/drive=2 /loop/g=1.5
  last scheduled write before it: frame 1000, /loop/g=1.5
```

The first frame and its output, how many frames are affected (once and
recovered, or for good), the controls the command line had written by that
frame with their values then (the others are at their initial values), and the
last `--at` before it; a write scheduled after the failure is not listed.

A feedback loop that leaves its stable region runs away for hundreds of frames
before it overflows. `--fail-above LEVEL` fails the render at the first sample
of the window whose magnitude exceeds `LEVEL`, which is where to look:

```
$ faustprobe … --fail-above 1000 loop.dsp
faustprobe: a sample exceeds --fail-above 1000
  first: frame 1011, out0 = 1033.9707
  the render turns non-finite at frame 1213, out0 (+inf)
  controls written by then: /loop/drive=2 /loop/g=1.5
  last scheduled write before it: frame 1000, /loop/g=1.5
```

It also turns "stays bounded under these control changes" into an exit status:
schedule the jumps with `--at`, set a level no sane signal reaches. The level is
checked in the window only (a transient before `--skip` is not measured),
non-finite samples everywhere.

A sweep that looks for where a program breaks wants the opposite: every point
rendered, the broken ones said. `--non-finite report` (the default is `fail`)
makes a non-finite render a result. The statistics say what the failure would
have said, as `# non-finite:` lines; a sweep's rows get two columns,
`non_finite_frame` and `non_finite_out`, empty for a finite render, and the
lines on stderr, after the row, tagged with its number:

```
$ faustprobe --double -n 64 --in dc --sweep g=0,1,0.25 --reduce peak --non-finite report nan_sqrt.dsp
g,peak_out0,peak_out1,non_finite_frame,non_finite_out
0,1.0,1.7071067811865475,,
1,1.0,0.0,0,1
0.25,1.0,1.5,,
# non-finite: row 2: frame 0, out1 (NaN); 64 of 64 frames affected
# non-finite: row 2: controls written by then: /nan_sqrt/g=1
faustprobe: 1 of 3 renders produced non-finite samples
```

A JSON run gets `non_finite`: `null`, or `frame`, `output`, `value` (`"NaN"`,
`"+inf"`, `"-inf"`), `frames`, `controls` and `last_scheduled_write`. The
reductions and descriptors of a non-finite render are computed on what it
holds (a NaN peak reads `NaN`); read them with its `non_finite`. The exit
status is still 1 when a render was non-finite, after the whole output. A
runaway that `--fail-above` sees first stops the command as before. A plain
render, `--sweep`, `--points` and `--random` only: `--nvoices`, `--freqresp`, `--train`,
`--fd-check`, `--compare`, `--ref`, `--check` and `--format ir` refuse it.

### A long render, part by part: `--segment SECONDS`

The statistics of a whole window hide when things happen: a level that grows
slowly, a tail that never reaches zero, a NaN after a minute. `--segment
SECONDS` measures the window in segments of that length too, from its first
frame (after `--skip`), the last one shorter. Each segment gets the line of an
output's statistics, with its frames, and the first non-finite sample in it:

```
$ faustprobe --quiet -n 3000 --segment 0.02 --set fb=0.9 runaway.dsp   # process = _ : + ~ *(fb);
# frames=3000 sr=44100 window=0..3000 (3000 frames)
# out0: peak=1.0 rms=0.041885385742687506 dc=0.0033333325044899815 finite=yes peak_at=0 subnormal=2171 subnormal_at=829
# segment 0 0..882 out0: peak=1.0 rms=0.07724828639566775 dc=0.01133786566153055 finite=yes peak_at=0 subnormal=53 subnormal_at=829
# segment 1 882..1764 out0: peak=4.3841e-41 rms=3.386488026749194e-42 dc=5.019540070542563e-43 finite=yes peak_at=882 subnormal=882 subnormal_at=882
# segment 2 1764..2646 out0: peak=6e-45 rms=5.605193857299268e-45 dc=5.605193857299268e-45 finite=yes peak_at=1764 subnormal=882 subnormal_at=1764
# segment 3 2646..3000 out0: peak=6e-45 rms=5.605193857299268e-45 dc=5.605193857299268e-45 finite=yes peak_at=2646 subnormal=354 subnormal_at=2646
```

The decay of a one-pole in single precision stops at `6e-45`, where `0.9`
times the smallest subnormals rounds back to them: every sample after frame 829
is subnormal, for ever. With `--non-finite report`, the segment where an output
turns non-finite says so, `non_finite_at=FRAME` at the end of its line. In JSON,
each run gets a `segments` array: `start`, `frames`, `non_finite_frames`, and
per output the fields of `channels` with `first_non_finite` (a frame or
`null`).

One plain render: `--sweep`, `--points`, `--random`, `--format ir`, `--nvoices`,
`--freqresp`, `--train`, `--fd-check` and `--protocol impulse-test` refuse it.
A length shorter than a frame is refused.

### Silence

When every output is **exactly** zero over the window, the statistics come with
the facts the tool has that explain it, as `# note:` lines (a `notes` array in
JSON; once, on stderr, for a sweep that is silent at every point):

```
$ faustprobe -n 4096 --quiet synth.dsp
# out0: peak=0.0 rms=0.0 dc=0.0 finite=yes peak_at=none
# note: every output is exactly zero over the window
# note: buttons and checkboxes at 0: /synth/gate
```

The other notes are `input is `zero` and the program has N input(s)` and, with
`--nvoices`, `no --note or --chord is scheduled: every voice stays free`. The
exit status stays 0, silence being sometimes the right answer, and a quiet
signal is not a silent one: the comparison is with zero, not with a threshold.

## 7. Sweeps and reductions

`--sweep PATH=V1,V2,…` renders once per value. Repeating the flag takes the
cartesian product, with the **last axis varying fastest**:

```
$ faustprobe --precision 9 --sweep freq=100,200 --sweep gain=0.1,0.9 --reduce peak dsp.dsp
freq,gain,peak_out0
100,0.1,0.099999368
100,0.9,0.899994314
200,0.1,0.099999368
200,0.9,0.899994314
```

Every point renders from a cleared instance, so one configuration cannot
contaminate the next: the controls at their defaults, the state at zero, and
the `rwtable`s filled again with their initial content (`instanceInit`;
`instanceClear` alone leaves them as the point before wrote them).

`--sweep` combines with `--at`, which is what measuring a *triggered* instrument
against a swept parameter requires — attack level against pitch, for example.
The one rejected combination is a schedule that writes a control the sweep is
also driving, since the scheduled write would silently override the swept value
and the reported axis would not be what the render used.

`--reduce R` collapses each render to one number per channel:

| Reduction | Meaning |
|---|---|
| `rms` | root mean square over the window |
| `peak` | largest absolute value |
| `energy` | sum of squares |
| `dc` | mean — non-zero flags an offset |
| `f0` | frequency of the strongest non-DC bin |
| `sfdr` | spurious-free dynamic range (§8) |
| `thd` | total harmonic distortion (§8) |

With `--format csv` a sweep prints one row per point, as above. With
`--format json` it prints the full structure, including the window each point
used. `--format ir` cannot hold a sweep and is rejected.

### A list of points: `--points FILE`

A cartesian product is the wrong shape for presets or random patches.
`--points FILE` reads the points from a CSV file: the first line that is
neither empty nor a `#` comment names the controls (paths or fragments, as
`--set` takes them), and each following line is one point. Everything else is
a sweep's: one compilation, every point from a cleared instance, one row per
point headed by the controls in the file's order, every value checked against
its range before the first render (`--clamp` to accept and report). It cannot
be combined with `--sweep`, `--train` or `--freqresp`.

```
$ cat points.csv
# two cutoffs, two resonances
cutoff,q
500,1
2000,4
$ faustprobe --double --in sine:1000 -n 4096 --points points.csv --reduce rms filt.dsp
cutoff,q,rms_out0,rms_out1
500,1,0.19702361563033663,0.6323246724172475
2000,4,0.9274345242605067,0.3146324951847318
```

### Points drawn at random: `--random N[:SEED]`

A list written by hand holds the settings one thought of. `--random N[:SEED]` draws N
points: every control of the program that `--set`, `--set-a`, `--set-b` or `--at` does
not write, each at a step of its range (anywhere in it when it has no step), a button
or a checkbox at 0 or 1.

```
$ faustprobe --double --in dc -n 8 --random 5 --reduce peak knobs.dsp
gain,mute,pan,peak_out0,peak_out1
0,1,0,0.0,0.0
1,1,-0.5,0.0,0.0
0.1,0,-0.5,0.15000000000000002,0.05
0.4,0,1,0.0,0.8
0.2,0,-0.5,0.30000000000000004,0.1
```

- The same seed (0 by default) gives the same points, in every faustprobe, and the first
  ones whatever N is: a longer run continues a shorter one.
- The rows hold the values as `--set` takes them, under the path of the control without
  the name of the program: a point that fails can be rendered again alone.
- A button drawn at 1 is held from the first frame. Give the `gate` of an instrument with
  `--set gate=1` or `--at`, or half of the points are silent.
- The scale of a control does not count: a `cutoff` from 20 to 20000 is drawn under 2000
  once in ten.
- Not with `--sweep`, `--points`, `--nvoices`, `--freqresp`, `--train`, `--repeat`,
  `--segment` or `--out`.

### A change during each render: `--change-at FRAME`

Every point of a sweep holds its settings from the first frame to the last. With
`--change-at FRAME` each render goes, at that frame, to the values of the next point, the
last one to those of the first. The row is named by the values its render starts with;
JSON runs hold both (`set`, and `change` with `frame` and `set`):

```
$ faustprobe --double --in dc -n 8 --sweep gain=0.2,0.8,1 --change-at 4 gain.dsp
gain,peak_out0,rms_out0,dc_out0
0.2,0.8,0.5830951894845301,0.5
0.8,1.0,0.9055385138137417,0.9
1,1.0,0.7211102550927979,0.6000000000000001
```

It takes two points or more, and a frame after the first. The writes land on their exact
frame, as those of `--at`, which can still write other controls. `--describe-pitch` takes
a frequency there, not a control.

### Describing a render: `--describe`

When two implementations of one sound cannot be compared sample by sample (a
port against its original, a model against a recording), or when a sweep
should say what a control does to the *sound*, `--describe LIST` measures each
render with a few descriptors, separated by commas:

| Descriptor | Value |
|---|---|
| `loudness` | the loudest envelope frame, `10 log10(e_peak)` dBFS (`-inf` when silent); unweighted, on the mid: **not** BS.1770 loudness, for which see `lufs` below |
| `attack` | start of the first frame reaching `0.81 e_peak` (90 % in amplitude), s |
| `decay[:DB]` | from the loudest frame to the first later one at or below `e_peak - DB` dB, s; `decay` is `decay:30`; `NaN` when the window ends first |
| `sustain:A..B` | mean energy of the frames lying wholly within `[A, B)` s, against the loudest, dB |
| `centroid[:A..B]` | spectral centroid over `[A, B)` s (default: the window), Hz |
| `width[:A..B]` | `10 log10(Σ(x0-x1)²) - 10 log10(Σ(x0+x1)²)` over `[A, B)` s, dB; two outputs only |
| `roughness[:A..B]` | how much it beats too fast to be followed (20 to 250 Hz), asper; see [below](#roughness-and-sharpness) |
| `sharpness[:A..B]` | how much of its loudness lies high, acum; see [below](#roughness-and-sharpness) |
| `pitch[:A..B]` | how far it plays from the pitch asked, cents; see [below](#the-pitch-played-against-the-pitch-asked) |
| `clarity[:A..B]` | how clear that pitch is, 0 to 1; see [below](#the-pitch-played-against-the-pitch-asked) |
| `band:HZ[:A..B]` | level in a third-octave band, or in any other as `LO-HI` (`band:2000-5000`), here and below, dB; see [below](#third-octave-bands-where-the-sound-is-and-how-long-it-rings) |
| `t60[:HZ][:A..B]` | time to fall by 60 dB, of the whole or of a band, s; see [below](#third-octave-bands-where-the-sound-is-and-how-long-it-rings) |
| `click[:A..B]`, `click-at[:A..B]` | the largest jump against those around it, dB, and when, s; see [below](#clicks) |
| `noise[:A..B]`, `noise-band:HZ[:A..B]` | what is beside the partials of the pitch asked: against the whole, and its level in a band, dB; see [below](#noise-beside-the-partials) |
| `vibrato[:A..B]`, `vibrato-rate[:A..B]` | depth (cents) and rate (Hz) of the modulation of the pitch; see [below](#vibrato-and-tremolo) |
| `tremolo[:A..B]`, `tremolo-rate[:A..B]` | depth (dB) and rate (Hz) of that of the level; see [below](#vibrato-and-tremolo) |
| `bands`, `t60-bands`, `noise-bands` `[:A..B]` | the 21 descriptors of the bands from 100 Hz to 10 kHz |

Each is one number for the window; `--describe-every` gives them
[in time](#in-time---describe-every).

The definitions, which every number depends on:

- Everything reads the **window** (the frames after `--skip`), and every time
  is in seconds from its first frame: start the note there.
- The signal is the **mid**, the mean of the outputs, except for `width`, `click` and the loudness
  descriptors below, which read every output. `--describe-outputs each` reads
  [each output](#each-output---describe-outputs) instead of the mid.
- The **envelope** is the mean of `mid²` over frames of `--describe-hop`
  seconds (default 0.01, rounded to whole samples) from the window's start; a
  last partial frame is left out. Times are whole frames: resolution one hop,
  and `attack=0` means "within the first frame".
- `centroid` sums the power spectra of `--describe-fft` samples (default 2048,
  a power of two), periodic Hann window, hop of half a transform, over bins 2
  to `N/2 - 1` (DC, the bin beside it and Nyquist out).
- A value that does not exist is not replaced by a number: a decay not
  reached is `NaN` (not the length of the window), a silent window has a
  loudness of `-inf`, two identical outputs a width of `-inf`. CSV prints
  `NaN`/`-inf`, JSON `null`; a `# note:` says why.

A single render prints a `# describe` line after the channels; a sweep's rows
get one column per descriptor, named in its canonical spelling (`decay:30`,
`sustain:0.8..1`), after the reduction when `--reduce` is given and instead of
the three statistics otherwise; JSON runs get a `describe` object.

```
$ faustprobe --double --in sine:1000 -n 8192 --sweep cutoff=500,2000 --describe loudness,centroid,decay:10 filt.dsp
cutoff,loudness,centroid,decay:10
500,-13.16734661477514,999.999989494145,NaN
2000,-7.869588693465957,1000.0000001514137,NaN
# note: decay:10 is NaN at 2 of 2 point(s): not reached before the window ends (or the window is silent)
```

What cannot be measured is refused before any render: `width` on a program
that does not have two outputs, a stretch beyond the window or holding no
whole frame, a `centroid` stretch shorter than one transform. `--describe` is
not taken by `--freqresp`, `--train` or the impulse-test protocol.

Except `roughness`, `sharpness`, `pitch` and `clarity`, these are the descriptors of the `faust-elements` sound atlas
(`scripts/gen_atlas.mjs`, `describe()`), with its hop, window and bands. Its
first 124 points, rendered with `--points` in single precision as the page's
wasm renders them (voice and body as one program, `process = e.process :
e.effect`, at the atlas's gain of 0.7, `--at 32000 gate=0`), reproduce the 671
values the atlas stores to their four digits; a decay not reached is the one
deliberate difference (the script reports the end of the render). Through
`--nvoices` the velocity is a MIDI one, 89/127 for 0.7, and the levels move by
a few hundredths of a dB. Spectral
flatness and harmonicity, which that script also computes, are not here: the
first depends on a floor and a band more than on the sound, the second needs
a fundamental and a tolerance that are the study's choices. Compute them from
`--out` renders.

### Roughness and sharpness

`centroid` says where the energy lies, not how it is heard; and nothing above
tells a harsh sound from a smooth one of the same spectrum. Two descriptors
are models of hearing, in the units of psychoacoustics:

| Descriptor | Unit | 1 is | Definition |
|---|---|---|---|
| `roughness[:A..B]` | asper | a 1 kHz tone at 60 dB SPL, fully modulated in amplitude at 70 Hz | Daniel & Weber, *Psychoacoustical roughness: implementation of an optimized model*, Acustica 83 (1997) |
| `sharpness[:A..B]` | acum | a critical band of noise (920 to 1080 Hz) at 60 dB SPL | DIN 45692:2009, on the loudness of ISO 532-1:2017 (Zwicker), free field |

Both read the mid over `[A, B)` s (default: the window), in frames of 200 ms
every 100 ms, whatever the sample rate.

- **`roughness`**: the spectrum of a frame, weighted by the transmission of
  the ear, is spread over 47 channels one Bark wide; the envelope of each is
  band-passed (15 Hz up, highest near 70 Hz above 1 kHz and near 30 Hz in
  the low channels) and its RMS divided by its mean gives a modulation depth;
  a channel counts by the square of that depth times its correlation with the
  channels one Bark away, 0 for a channel that does not move. The value is the
  mean over the frames.
- **`sharpness`**: the third-octave levels of a frame give its specific
  loudness `N'(z)`, and `S = 0.11 ∫ N' g(z) z dz / ∫ N' dz`, `g` rising above
  15.8 Bark (3.1 kHz). A frame counts by its loudness.

**The level.** Hearing depends on level, and a render does not say how loud it
is played. `--describe-spl DB` is the sound pressure level of a signal of RMS
1, which `loudness` reads as 0 dBFS; the default, 94, reads a sample as a
pressure in pascals, so that a sound at `loudness=-20` is heard at 74 dB.
Roughness follows the level (the reference tone is 0.50 asper at 40 dB, 1 at
60, 1.36 at 80), sharpness hardly (3 % from 60 to 80 dB). Two renders are
compared at the same `--describe-spl` and, for roughness, at the same loudness.

What to expect (48 kHz, 60 dB SPL unless said otherwise):

| Signal | asper |
|---|---|
| steady sine, any frequency | 0.000 |
| 1 kHz, modulated at 4 Hz (a tremolo, which the ear follows) | 0.000 |
| 1 kHz, modulated at 30 / 50 / 70 / 100 / 160 Hz | 0.38 / 0.83 / 1.00 / 0.74 / 0.31 |
| 1 kHz, modulated at 500 Hz (heard as three tones) | 0.000 |
| white noise, 70 dB SPL | 0.02 |
| the same, modulated at 70 Hz | 2.2 |
| a 196 Hz sawtooth with noise from 1 to 6 kHz, 70 dB SPL in all: the noise steady / in one burst per period | 0.10 / 1.20 |

A difference under 17 % is not heard, nor a roughness under about 0.07 asper.

**What it does not say.** The partials of a low note beat with each other at
its fundamental: a steady note under about 150 Hz is rough by itself (1.1
asper for the open C of a cello model, 0.05 for its open A), and its roughness
depends on the phases of its partials. Compare a note with the same note, not
with another. And roughness is a sensation, not a fault: the grain of a bowed
string is rough on purpose.

```
$ faustprobe --double --sr 48000 -n 48000 --in zero --sweep fm=4,70,500 --describe roughness,sharpness am.dsp
fm,roughness,sharpness
4,0.0001352887031160794,1.0097180960492056
70,1.0000836278422094,1.0007947771326462
500,0.0003847281269511321,0.9992231482519477
```

The roughness is checked against the measurements of Fastl & Zwicker for
modulated tones: within 0.12 asper from 125 Hz to 1 kHz and at 8 kHz, up to 0.2
too high at 2 and 4 kHz for modulations above 60 Hz. White noise reads what the
paper gives (0.02), modulated white noise lower (2.2 for 3), as in SQAT's
implementation of the model. The sharpness reads the 41 test sounds of
DIN 45692 within 4 %, where the standard allows 5 %. One deliberate difference from the paper: the envelope
is that of the analytic signal, not the rectified signal, which read 0.08 asper
in a steady 100 Hz sine. Definitions, tables and sources are in
`probe::roughness`, `probe::sharpness` and `probe::psychoacoustics`.

What cannot be measured is refused before any render: a stretch shorter than
200 ms, `--describe-spl` without one of the two. A stretch in which nothing is
heard is `NaN`, with a `# note:`.

### The pitch played against the pitch asked

`--reduce f0` finds the strongest bin of a spectrum, whatever was asked. An
instrument is asked a pitch, and what goes wrong (a string that is flat under
a heavy bow, a waveguide whose filters detune it, a note that jumps to its
octave) is a distance from that pitch. `--describe-pitch` gives the pitch asked:

- a frequency in Hz, `--describe-pitch 440`;
- or the control that asks for it, `--describe-pitch freq`, a path or its end as
  for `--set`: its values are followed through `--set`, `--sweep`, `--points`
  and `--at`. A control named `key`, `note` or `midi` holds a MIDI key (69 is
  440 Hz), any other a frequency in Hz; `midi:PATH` or `hz:PATH` says otherwise.
  With `--nvoices`, where every voice has its own controls, a frequency only.

A pitch asked by a bargraph or an expression (a glide, a vibrato) is not taken:
set the vibrato to 0, or measure where it is steady.

- **`pitch`**, in cents: every 5 ms, a window of 18 ms or 2.2 periods, the
  longer, is compared with the sound one period later (several for a note
  above 400 Hz, 2.5 ms at least) by the normalised square difference of McLeod
  & Wyvill (*A smarter way to find pitch*, ICMC 2005). The pitch is the lag of
  the deepest dip within 120 cents of the one asked, between samples by a
  parabola. The value is the median of the windows of clarity 0.8 or more.
- **`clarity`**: 1 minus the difference at that dip, the mean of all the
  windows. 1 is a sound that repeats exactly; a noise `N` dB below it reads
  `1 - 1 / (1 + 10^(N/10))`: 0.99 at 20 dB, 0.91 at 10 dB, 0.76 at 5 dB; 0 is a
  sound that has not that pitch at all. Above 1.5 kHz a period holds few
  samples and a perfect sound may read down to 0.95.

A sound an octave above also repeats at the period asked: it reads +1200, a
twelfth +1902 (harmonics 2, 3 and 5). One an octave below, or more than 120
cents away, has no clear pitch there: `NaN`, with a low `clarity`. Silence
(below -120 dBFS), a pitch asked outside 20 Hz to 5 kHz, and the few windows that
hold a change of the pitch asked are left out.

The error is under 2 cents from 41 Hz to 4.2 kHz at 44.1, 48 and 192 kHz. It is
the measure of `faustcheck`'s suite `pitch`, which plays the notes of an
instrument and judges them; here it is a number to look at, sweep or fit.

A stretch shorter than one comparison of the lowest pitch asked in it is refused
(93 ms at 41 Hz, 24 ms at 440 Hz), and so are `pitch` without `--describe-pitch` and
the reverse.

### Third-octave bands: where the sound is, and how long it rings

`centroid` says that a sound is brighter than another; `band:HZ` says where. The
bands are those of IEC 61260-1, by their nominal frequency from 20 to 20000
Hz (20, 25, 31.5, 40, 50, 63, 80, 100, ...); `bands` stands for the 21 from 100 Hz to
10 kHz, one column each.

- **`band:HZ`** is the mean square of the mid in the band, dB: a full-scale sine
  reads -3.01 in its band, and the powers of the bands add up to that of the sound.
  It is read by power spectra under a Hann window, of the shortest power of two
  with 4 bins in the band: 43 ms at 1 kHz, 0.34 s at 100 Hz, 1.4 s at 25 Hz at 48
  kHz. A shorter stretch is refused.
- **`LO-HI`** in the place of `HZ`, wherever a band is, is the band between two
  frequencies: `band:2000-5000` for a presence, `band:100-10000` for what a small
  speaker plays, `t60:4000-4200` for one partial. The edges are taken as given. Its
  transform puts the 4 bins in the narrower of the band and of the third octave that
  starts at `LO`, for a lower edge as sharp: a 60 Hz tone reads -66 dB in
  `band:100-10000`. The centre of the band-pass of a decay is `sqrt(LO HI)`.
- **`t60`** is the reverberation time of ISO 3382 (T30): from the loudest frame of
  `--describe-hop` on, the energy still to come (Schroeder's backward integral), a
  line fitted to its level from -5 to -35 dB, and the time that line takes to
  fall by 60 dB. `t60:HZ` is that of the band, through the third-order band-pass of
  the standard. `NaN` when the last tenth of the stretch is not 50 dB below the
  loudest frame: render longer. `decay` is another thing: the first time the
  envelope is down, bumps and beats included.

```
$ faustprobe --double --sr 48000 -n 192000 --quiet --describe t60,t60:125,t60:1000,t60:8000 hall.dsp
# describe t60=1.8636326805683021 t60:125=2.7441465422759883 t60:1000=1.9672128668821005 t60:8000=0.9557756373338006
```

(`hall.dsp` is `re.zita_rev1_stereo` set to 3 s in the low, 2 s in the middle.) A
band-pass rings too: a time under about `16 / (0.23 HZ)` s, 70 ms at 1 kHz and 0.7 s at
100 Hz, is the filter's as much as the sound's. A tone that is not in the band
leaks into it, and the leak falls with the tone: read `t60:HZ` with `band:HZ`.
The loudest frame of a reverberation can be its direct sound, whose time is then the one
read: start after it, `t60:1000:0.1..4`.

### A decay whose end is not heard

`t60` needs the end of the sound, 50 dB down: 17 s of a string that takes 20 s to fall by
60 dB. Render it that long, or read the level of its band at two instants:

```
$ faustprobe --double -n 44100 --quiet --set two=1 --set t60=20 --describe t60:300-600,band:300-600:0..0.2,band:300-600:0.6..0.8 fall.dsp
# frames=44100 sr=44100 window=0..44100 (44100 frames)
# out0: peak=0.9872183151830283 rms=0.30343490518710764 dc=7.215594407875063e-5 finite=yes peak_at=25
# describe t60:300-600=NaN band:300-600:0..0.2=-9.307870882195212 band:300-600:0.6..0.8=-11.107870882195058
# note: t60:300-600 is NaN: it does not fall by 50 dB, or still rings when its stretch ends (or is silent)
```

(`fall.dsp` is 440 Hz that takes 20 s to fall and 4 kHz that takes 0.2 s, heard 1 s.)
It falls by 1.8 dB in 0.6 s: 60 dB take `60 * 0.6 / 1.8` = 20 s. The two stretches have the
same length, and the band holds one partial, or partials that fall together. Nothing here
says that the level falls along a line: a third instant does, by giving the same time.

### Clicks

A control that is not smoothed, a note cut short, a table read past its end:
a jump of a few samples, that no level shows. **`click`** compares the second
difference of each output with the largest one from 2 to 50 ms on each side, or
with 1e-5 where it is quieter, and gives the largest ratio, dB; **`click-at`** is when,
in seconds from the window's start.

```
$ faustprobe --double --sr 48000 --in zero -n 96000 --at 48010 gain=0.1 --sweep smooth=0,1 --describe click,click-at step.dsp
smooth,click,click-at
0,42.39563963222583,1.0001875
1,2.9122689489908785e-13,NaN
```

- What repeats at 20 Hz or more reads about 0 dB however sharp its edges, noise 1
  to 4 dB, a cut in a smooth sound tens of dB. Under 6 dB there is no click, and
  `click-at` is `NaN`. The same step reads more at a higher sample rate.
- It is a ratio: a step of the level of a sawtooth, no sharper than its own edges, is
  not seen. Test the control on a sine, or on a low-passed sound.
- Jumps closer than 50 ms hide one another: zipper noise is a buzz for `noise`, not a
  click. The onset of a struck note is a corner and reads as one: `--skip` it,
  or give the stretch after it.
- With `--describe-every`, `click-at` lists the clicks, one per stretch at most.

### Noise beside the partials

**`noise`** is what a pitched sound holds beside its harmonics, dB against the whole:
-20 for a breath 20 dB under the tone. **`noise-band:HZ`** is the level of it in a band,
counted as `band:HZ` is, so that the difference of the two is what the partials
rise above it there. Both need `--describe-pitch`; they follow the pitch the sound
plays, within 120 cents of the one asked.

It is read on power spectra of 16 periods or more (Blackman-Harris, 43 ms at 440 Hz,
0.68 s at 41 Hz at 48 kHz). Around each harmonic, the strongest bin is a partial when it
is more than 7 dB above the others; under it, the noise is taken to be what it
is beside it. A pure tone reads under -75 dB; the noise under a tone is right
within 0.6 dB from 10 to 60 dB below; white noise alone reads 0 within 0.5.

Whatever is not at a harmonic counts: breath, bow, hiss, and also **aliasing** (1318.5
Hz at 48 kHz: -14 dB for a naive sawtooth, -30 for `os.sawN(3)`), a second note, the
partials of a bell. So does what moves within a spectrum: a vibrato spreads the
high partials, an attack all of them. Compare like with like, and set the
vibrato to 0 to measure the breath.

### Vibrato and tremolo

**`vibrato`** is the depth of the regular modulation of the pitch, in cents, half of
what it moves from end to end, and `vibrato-rate` its rate, Hz; **`tremolo`** (dB) and
`tremolo-rate` are those of the level. The pitch is that of `pitch`, every 5 ms, and
needs `--describe-pitch`; the level is that of the mid over 20 ms. The line that fits
it best is removed (a glide, a decay), then the sinusoid from 0.5 to 20 Hz that
explains the most of the rest is the modulation, corrected for what the windows
smooth: the rate within 0.05 Hz, the depth within 3 % up to 8 Hz and 5 % up to 19.
Under 110 Hz the windows of the pitch are long, and a fast vibrato reads up to 12 %
too deep; over 14 Hz at 41 Hz, it is smoothed away and not looked for.

A gain of `1 + m sin` moves the level by `17.37 (1 - sqrt(1 - m²)) / m` dB: 0.87 for
`m` = 0.1, 4.65 for 0.5. Give a stretch where the note is held: half a second at
least (and one comparison of the pitch), two cycles of the slowest rate. The depth is
that of one sinusoid: a sound that wanders has one too, small and with a rate that means
nothing. Under 1 cent or 0.1 dB there is no rate.

### Each output: `--describe-outputs`

The mid hides what differs from one output to another: two outputs exchanged have the same
mid, two opposite ones have none. `--describe-outputs each` reads every descriptor of
the mid on each output by itself, as a program of that output alone would be read:

```
$ faustprobe --double -n 8820 --in zero --quiet --describe loudness,centroid,width --describe-outputs each pair.dsp
# frames=8820 sr=44100 window=0..8820 (8820 frames)
# out0: peak=0.4999968282268047 rms=0.35355339059327456 dc=-2.6836683543093354e-17 finite=yes peak_at=8368
# out1: peak=0.24998572714134096 rms=0.17677669529663803 dc=-1.3124107494895735e-17 finite=yes peak_at=7045
# describe out0: loudness=-9.030899869919429 centroid=1000.000000049072
# describe out1: loudness=-15.051499783199045 centroid=3000.0000000002638
# describe width=2.4868995751603507e-14
```

- `width`, `click`, `click-at`, `lufs`, `lufs-momentary`, `lufs-short`, `lra`, `sample-peak`
  and `true-peak` read every output already: they are given once, after the outputs.
- A sweep's rows get a column per output, `loudness_out0`, `loudness_out1`, in the place of
  the descriptor's; so do the columns of `--describe-every`, whose lines say `out0:` too.
- JSON runs get a `describe_outputs` array, an object per output, beside a `describe`
  object that keeps what is given once, and `describe_every` an `outputs` array.
- `mid`, the default, says when the outputs cancel, their mean being more than 60 dB below
  the strongest: `# note: the mid of the outputs is more than 60 dB below them: they cancel
  (see --describe-outputs each)`.

### In time: `--describe-every`

A median over a note does not see its first 80 ms, nor a string that loses its
pitch for a moment. `--describe-every SECONDS` also gives each descriptor on the
consecutive stretches of that length, from the window's start:

```
$ faustprobe --double --sr 48000 -n 14400 --in zero --quiet --describe pitch,clarity --describe-pitch freq --describe-every 0.05 late.dsp
# frames=14400 sr=48000 window=0..14400 (14400 frames)
# out0: peak=0.19911455836515224 rms=0.11503339823964014 dc=-0.0007276137742931646 finite=yes peak_at=0
# describe pitch=0.23373529988495373 clarity=0.9959825736765473
# every 0 0..0.05 pitch=-60.22490167965512 clarity=0.9997475755830523
# every 1 0.05..0.1 pitch=-60.096098656260516 clarity=0.9700520838990071
# every 2 0.1..0.15 pitch=0.30365434203569863 clarity=0.9994998546750284
# every 3 0.15..0.2 pitch=0.30365434202724306 clarity=0.9994998546750364
# every 4 0.2..0.25 pitch=0.30365434201878755 clarity=0.9994998546750441
# every 5 0.25..0.3 pitch=0.30365434200956326 clarity=0.9994998546750533
# every pitch: min=-60.22490167965512 at 0, max=0.30365434203569863 at 0.1
# every clarity: min=0.9700520838990071 at 0.05, max=0.9997475755830523 at 0
```

(`late.dsp` starts 60 cents flat and reaches its pitch after 80 ms.)

- A value is the descriptor's own definition on that stretch alone. One that
  needs more is read over the shortest it can be, centred on the stretch
  and moved within the window at its ends: `--describe-fft` samples for
  `centroid`, 200 ms for `roughness` and `sharpness`, 400 ms and 3 s for
  `lufs-momentary` and `lufs-short`, one comparison of the lowest pitch asked for
  `pitch` and `clarity`, one spectrum for `band`, `noise` and `noise-band`, half a second
  for `vibrato` and `tremolo`. A change then shows a little before and after it is.
  A click is compared with what is around it, in the stretch or not.
- `attack`, `decay`, `t60`, `sustain`, `lufs` and `lra` describe a whole note or
  programme, and `true-peak` reads across stretches: they are not followed, they
  keep their one value, and
  `--describe-every` with nothing else is refused.
- A descriptor given its own stretch (`pitch:0.1..1`, past the attack) is followed
  on the stretches that lie within it, and has no value elsewhere.
- `min` and `max` are the smallest and the largest value, `at` the start of the
  first stretch that has it (within 1e-6), in seconds from the window's start; a
  `# note:` says on how many stretches there was no value.

In a sweep, a followed descriptor adds the columns `_min`, `_min_at`, `_max`,
`_max_at` and `_missing`, the number of stretches without a value: the worst of
a note, for each setting.

```
$ faustprobe --double --sr 48000 -n 14400 --in zero --sweep cents=0,-30,-200 --describe pitch --describe-pitch freq --describe-every 0.05 late.dsp
cents,pitch,pitch_min,pitch_min_at,pitch_max,pitch_max_at,pitch_missing
0,0.31307746701447453,0.3130774669702752,0.0,0.31307746701447453,0.0,0
-30,0.2705562199937868,-30.018296108259385,0.0,0.29141719493236173,0.1,0
-200,0.2835722063484002,0.28357220632687674,0.1,0.2835722063530124,0.1,2
```

Read `_missing` with the others: the last row looks right but for its two
stretches with no clear pitch, 200 cents away from the one asked. JSON runs get
a `describe_every` object: `seconds`, `at` (the start of each stretch) and, per
descriptor, `values` (`null` for none) and the same five figures.

### Loudness: ITU-R BS.1770 and EBU R 128

Six more descriptors measure loudness as broadcast and streaming normalize
it, so that a level study needs no post-processing of `--out` renders:

| Descriptor | Value |
|---|---|
| `lufs` | integrated loudness (EBU "I"), LUFS; `-inf` when no block passes the absolute gate |
| `lufs-momentary` | the largest 400 ms loudness at any frame (EBU "max M"), LUFS |
| `lufs-short` | the largest 3 s loudness at any frame (EBU "max S"), LUFS |
| `lra` | loudness range of EBU Tech 3342, LU; `NaN` when no 3 s block passes its gates |
| `sample-peak` | the largest sample magnitude of any output, dBFS |
| `true-peak` | the same, oversampled (BS.1770 Annex 2), dBTP |

The definitions:

- They read the window, like the others, but **every output** rather than
  the mid. Each output is K-weighted (BS.1770's head shelf and 38 Hz
  high-pass, derived for the sample rate from libebur128's analog constants:
  at 48 kHz they are the coefficients BS.1770 publishes), **from zero state
  at the window's first frame**: the meter is reset where the measurement
  starts, so `--skip` past a start-up transient keeps it out of the
  filters too.
- The loudness of a stretch is `-0.691 + 10 log10 Σ_i G_i z_i`, `z_i` the
  mean square of K-weighted output `i` and `G_i` its weight.
- `lufs`: blocks of 400 ms starting every 100 ms (`round(sr/10)` frames), a
  last incomplete one discarded; the blocks above -70 LUFS, then those more
  than 10 LU above their mean; the loudness of what is left.
- `lufs-momentary`, `lufs-short`: ungated, at **every frame offset**, not on
  the 100 ms grid (EBU Tech 3341 test 13: a 400 ms tone that starts between
  grid points must still read its level).
- `lra`: 3 s loudness every 100 ms, gates `>= -70` LUFS then `>= -20` LU
  below their power mean, the 95th minus the 10th percentile by nearest
  rank, as the MATLAB reference of Tech 3342.
- `true-peak`: 4x oversampling below 96 kHz, 2x below 192 kHz, none above,
  with a 49-tap Hann-windowed sinc. Every sample counts, but an
  interpolated point only when the filter lies wholly within the window: a
  window cut mid-signal is a step whose ringing would otherwise read up to
  0.75 dB high. Inter-sample peaks within 6 frames of either edge are not
  seen.
- What cannot be measured is refused before any render: a window shorter
  than 400 ms (`lufs`, `lufs-momentary`) or 3 s (`lufs-short`, `lra`), a
  sample rate at or below 3364 Hz (the K shelf above Nyquist).

**The weights.** BS.1770 weighs L, R and C by 1, the surrounds by 1.41, and
leaves LFE out. A Faust program does not say which output is which, so the
weights are `--lufs-weights G0,G1,...`, one per output. Without it every
weight is 1 for a program of 1 to 3 outputs (mono, stereo, L/R/C), and a
program of more outputs is refused (5.1 as L,R,C,LFE,Ls,Rs is
`--lufs-weights 1,1,1,0,1.41,1.41`). What follows from the sum:

- two equal outputs read **3.01 LU above one output alone**: a mono sound
  duplicated to stereo is louder, by the standard, than its mono render;
- `--lufs-weights 1,0` measures the first output alone, `2` a mono program
  played on two loudspeakers (EBU R 128's "dual mono");
- `x` and `-x` are not silence, as they are for the mid of `loudness`.

```
$ faustprobe --double --sr 48000 -n 192000 --in sine:1000 --quiet --describe lufs,lufs-momentary,true-peak gain.dsp
# frames=192000 sr=48000 window=0..192000 (192000 frames)
# out0: peak=0.5 rms=0.35355339059327373 dc=1.2214831287641707e-16 finite=yes peak_at=12
# describe lufs=-9.024203573843753 lufs-momentary=-9.023679186525172 true-peak=-6.020599913279624
```

A 1 kHz sine at -6 dBFS on one output reads -9.02 LUFS: -6, minus 3.01 for
one channel, plus the K-weighting's +0.007 dB at 1 kHz. On two equal
outputs it would read -6.0.

To measure what a given loudspeaker lets through, put its curve in Faust
rather than in the tool, around the program under test, with the same
`--set` and `--at`:

```faust
// phone.dsp: what a phone loudspeaker, which renders little below 400 Hz, lets through
import("stdfaust.lib");
process = component("app.dsp") : par(i, 2, fi.highpass(4, 400));
```

The values were checked against EBU Tech 3341 (2023, cases 1–6, 9, 10, 12,
13, 15–23) and Tech 3342 (2023, cases 1–4), whose signals the unit tests of
`probe::bs1770` synthesize; the "authentic programme" cases need EBU's
files and are not in the tests.

## 8. Measuring aliasing and distortion

`sfdr` and `thd` answer opposite questions about the same spectrum.

**`sfdr`** — spurious-free dynamic range — is the distance in dB from the
fundamental down to the loudest component *off* its harmonic grid. Larger is
cleaner. This is the measurement for a band-limited oscillator or an
antialiased waveshaper, where the harmonics are wanted and everything else is
not:

```
$ faustprobe --precision 9 --f0 187.5 --sweep k=1,3,6,14 --reduce sfdr --skip 2048 -n 10240 gen.dsp
k,sfdr_out0
1,303.736996229
3,304.525727177
6,304.945901462
14,306.857783832
```

**`thd`** is the companion and the opposite question: the energy in harmonics 2,
3, … relative to the fundamental. Here the harmonics are what is measured rather
than what is excluded — the right choice for characterising a saturator.

Both need a fundamental. `--f0 HZ` pins it; without it the strongest bin is
used, which is wrong for any signal whose loudest partial is not the fundamental
— a bright pluck, a filtered saw.

Two properties decide whether the number means anything.

**The window sets the floor.** Both use a Blackman-Harris window, whose
sidelobes are 92 dB down. An arbitrary tone therefore reads about **93 dB SFDR
however clean the DSP is**, and a result near that number measures the transform
rather than the signal. Choosing a frame count that puts `f0` on a bin centre
removes the leakage and takes the floor to numerical precision — that is why the
example above reads 304 dB.

**The window must be stationary.** Measuring while a spectrum decays smears
every partial, and the smearing appears as off-grid energy: a decaying pluck can
read 20 dB while being perfectly alias-free. Use `--skip` and `-n` to select a
steady stretch.

## 9. Where the tool stops

A `--reduce` returns one scalar per channel. That covers every property that can
gate a build: level, offset, dominant frequency, aliasing, distortion, and any
of them across a parameter sweep.

`--describe` (§7) adds a few numbers per render that are not per channel:
level, envelope times, brightness, width, pitch, the measures of what a sound is
rather than of what a channel holds; `--describe-outputs each` gives them for each
output, `--describe-every` in time.

What it does not cover is anything needing a *vector*. Comparing a hundred
partials against a predicted curve, or tracking each of their decay slopes over
time, asks for a spectrum, and no further reduction can supply it. Those belong
in an analysis script reading the CSV — which is the intended division of
labour, not a missing feature.

One vector is the tool's own: the frequency response of a linear program
(§16). It is what is asked first of any filter, it is domain-neutral, and it
cost a sine sweep; and what must come with it, the check that the program
*has* a frequency response, needs renders that only the tool can make. Band
filters, decay times and modal fits stay in the scripts, for a second reason:
a numerical reference is worth something because it shares no code with the
tool it checks.

## 10. Polyphony

`--nvoices N` compiles `N` instances from one JIT and drives them through the
polyphonic wrapper ported from `poly-dsp.h`: allocation, stealing, mixing, and
reclamation of a releasing voice once it falls below `--voice-stop-level`
(default `0.00003162`, i.e. −90 dB, the value from `poly-dsp.h`; it must be in
]0, 0.01], up to −40 dB, as `poly-dsp.h` and faustwasm accept it).

**The render keeps a grid of `--block` frames**, as a host calls `compute`
with its buffer size, and a note or a write cuts the block it falls in into
slices, so it lands on its exact frame: this is how faustwasm's
`FaustPolyWebAudioDsp` renders timed events, and the TypeScript faustprobe
(`@grame/faustprobe`) renders through it, sample for sample the same. A
releasing voice is freed at the end of a block, on the loudest of its slices.
A note that has to steal takes the voice allocated longest ago, on one clock
for the whole instrument (`poly-dsp.h`'s `fDate`). The stolen voice plays out
the note it is losing until the end of the block, then crossfades over the
next whole block: the old note, its gate down, faded out on the first half,
the new one faded in on the second.

Until 2026-12-12 the grid restarted at each event, a releasing voice was
judged on its last slice, the allocation date was counted per voice (a slot
reused by released notes looked younger than a note held since, and the
younger note was stolen), and a stolen block faded out without fading in.

```bash
faustprobe --nvoices 4 --note "60@0" --note "64@2000" -n 8000 --quiet synth.dsp
```

`--note PITCH[:VEL]@ON[..OFF]` plays one note; velocity defaults to 100, and
omitting `..OFF` holds it to the end of the render, which is how an attack is
measured without a release in the way. `--chord P1,P2,…[:VEL]@ON[..OFF]` plays
several pitches at once.

`--effect FILE` runs a separate effect DSP on the mixed output. A single file
declaring both `process` and `effect` has its effect extracted automatically,
the way `FaustPolyDspGenerator` does, so the flag is only needed to override
that guess or to pair files.

**The effect gives the instrument its outputs.** The voices are mixed on a bus
of their own width, the effect takes that bus, and what it returns is what the
render, its statistics, the CSV dump and `--out` have: five voice channels into
a stereo body make a stereo instrument. `--list-params` says so
(`2 voice(s), 0 input(s)/voice, 2 output(s), effect: yes (5 -> 2)`). An
explicit `--effect FILE` must take the voices' width. An inline `effect` goes
through `poly-dsp.h`'s adaptor, as in `faust2xxx -effect auto`: the voices'
channels are split into the effect's inputs when it has at least as many, and
merged into them otherwise, so one count must be a multiple of the other
(5 -> 5, 1 -> 2, 4 -> 2, not 3 -> 2). An inline `effect` that compiles and that
the adaptor refuses is left out with a warning on stderr, rather than in
silence:

```text
warning: the program's `effect` takes 2 input(s) but a voice has 3 output(s), which `poly-dsp.h`'s adaptor does not reconcile (one count must be a multiple of the other): the effect is left out; pass a matching --effect FILE
```

Until this was fixed an effect that changed the channel count stopped the
probe (`index out of bounds`), the render being sized on the voices, and one
that the adaptor did not reconcile was dropped without a word. The adaptor
itself had rules for one and two channels only, in Faust C++ too, which found
no effect behind a five-channel voice.

`--out FILE` writes the render as for a scalar program (§6), the instrument's
outputs at the width the voices were compiled in; the statistics are then the
output and go to stdout. It refuses `--every`:

```bash
faustprobe --double --nvoices 16 --chord 60,64,67:90@0..44100 -n 88200 --out chord.npy piano.dsp
```

`--set` and `--at` broadcast: the control a path or fragment names is written
on **every voice**, and on the **effect** when it resolves there too, each
against its own range. They follow the rule of §5, and are checked before
anything is rendered: an unknown path, a fragment ambiguous on a voice or on
the effect, a bargraph, and a value outside the range are errors, the last
one naming where it would have landed:

```text
$ faustprobe --nvoices 2 --note 60@0 --set level=7 synth.dsp
faustprobe: `level`=7 is outside the range [0, 1] of /synth/level on every voice (--clamp accepts it, clamped to the range)
```

Under `--clamp` the value is clamped on the voices and on the effect alike and
reported (`# clamped /synth/level: 7 -> 1` with the statistics, a `clamped`
array in the JSON document). Until this was fixed the two halves of an
instrument disagreed, and neither said anything: a voice took `7` as it was, a
state no host produces, and the effect clamped in silence.

What a **note** writes is another matter: `poly-dsp.h` sets a voice's frequency
from the pitch, its gain from the velocity and its gate, whatever the sliders
declare, and so does the probe. Note 127 is 12 543.85 Hz on a `freq` slider that
stops at 1000, and reaches the voice as computed.

**`--in` reaches the voices.** `poly-dsp.h` hands the host's inputs to every
playing voice, and so does the probe: an instrument whose voices have an input
(a per-note filter on an external signal, a vocoder band) is excited by `--in`
as a scalar program is, every playing voice receiving the same signal, a
stolen voice its own half of the block. One held note under `--in dc` on a
voice that passes its input is `peak=1.0`; a chord of two is `2.0`. Until this
was fixed every voice was given silence, and `--in` was accepted under
`--nvoices` and meant nothing. For an instrument without inputs, the usual
case, nothing changes; a silent render of one that has some under `--in zero`
says so.

**Sweeps.** `--sweep`, `--points`, `--reduce` and `--describe` work as for a
scalar program (§7). Every point renders from a reset instrument: every voice
and the effect at their declared defaults with their state cleared, every
voice free, then `--set`, the point's values, and the notes of the schedule
played again. A point therefore renders what the same command with `--set`
renders alone, whatever the points before it, and one compilation serves them
all: a JIT of `faust-elements` costs about 1.2 s, its 124 atlas points render
in 4 s in all.

```
$ faustprobe --nvoices 1 --sr 32000 -n 64000 --note 57:89@0..32000 --points presets.csv \
    --describe loudness,attack,decay,sustain:0.8..1,centroid:0.05..1,width:0..1 -I dsp dsp/elements_poly.dsp
```

`--out` and `--every` are refused with a sweep, and so is an `--at` that
writes a swept control, as on the scalar path.

**Statistics and failures are those of a scalar render.** The header line adds
the voices (`# frames=300 sr=44100 nvoices=1 active_voices=1 window=0..300 (300
frames)`), and each output has the line of §6: `peak`, `rms`, `dc`, `finite`,
`peak_at`, and `subnormal=N subnormal_at=FRAME` when the mix holds subnormal
samples, counted at the instrument's width (a released voice decays through
them before it is reclaimed). The JSON channels carry the same fields, and the
document its `window`. `--skip`, `--fail-above` and `--time` apply.

A render that is not finite, or that exceeds `--fail-above`, fails, and says
what an instrument's failure is explained with: where it starts, the controls
written by then on the voices and on the effect with the values they took, the
last scheduled write before it, and **the notes held then**:

```text
$ faustprobe --double --nvoices 2 --note 60@0 --note 64@0..100 --at 500 fb=4 -n 2000 --quiet synth.dsp
faustprobe: render produced non-finite samples
  first: frame 1011, out0 (+inf); 989 of 2000 frames affected
  controls written by then: /synth/fb=4
  last scheduled write before it: frame 500, /synth/fb=4
  notes held then: 60 (on at frame 0)
```

Note 64, released at frame 100, is not among them; a write scheduled after the
failure would not be listed either. Until this was fixed the polyphonic render
kept statistics of its own, a peak and an RMS over the samples that were
finite: the render above printed `peak=1.0486543286696841e308 rms=inf` and
succeeded.

## 11. The impulse-test protocol

`--protocol impulse-test` pins every rendering condition to the reference
values — 44 100 Hz, block 64, impulse on every input, buttons held for the first
block, `.ir` output — and **rejects any flag that would perturb them**:

```
$ faustprobe --protocol impulse-test --sr 48000 dsp.dsp
faustprobe: --protocol impulse-test fixes the rendering conditions; remove --sr
```

Refusing rather than silently overriding is the point: a regression run that
was quietly mis-configured produces a `.ir` that looks valid and compares wrong.

One deliberate asymmetry in this mode: a non-finite sample is an error
everywhere else, but not here. The reference corpus contains DSPs whose expected
output contains NaN, and the artifact is what the comparison judges — the exit
code says whether the render was produced, not whether the DSP diverged.

## 12. Recipes

**Is this filter stable?**

```bash
faustprobe --in impulse -n 200000 --quiet filter.dsp
```

A `peak` that grows with `-n`, or `finite=no`, is the answer.

**Does this oscillator alias?**

```bash
faustprobe --in zero --f0 3000 --reduce sfdr --skip 4096 -n 12288 osc.dsp
```

Read §8 first: pin `--f0`, and prefer a frame count that puts it on a bin
centre.

**Where does this compressor's gain settle?**

```bash
faustprobe --in "sine:1000" --at 0 "threshold=-20" --skip 20000 --reduce rms comp.dsp
```

**Did this library change move anything?**

```bash
faustprobe --protocol impulse-test dsp.dsp > new.ir && diff old.ir new.ir
```

**What is this filter's response?**

```bash
faustprobe --double --eval 'fi.peak_eq(6, 1000, 200)' --freqresp 256 <faustlibraries>/stdfaust.lib
```

No file to write (§3, `--eval`), one render instead of a sine sweep, and a
refusal if the program is not a filter (§16).

**How does a parameter affect the output?**

```bash
faustprobe --sweep cutoff=100,200,400,800,1600 --reduce rms --in "white:1" filt.dsp
```

## 13. Host loops: `--train` and `--fd-check`

Some programs learn nothing themselves: they output a loss and, from `rad`,
the per-sample contributions of its gradient with respect to their sliders,
and leave the optimisation to a host (`tests/corpus/ddsp_rad_host_block_resonator.dsp`,
`ddsp_rad_gru_amp_host.dsp`, see `libraries/ddsp-examples-en.md`). The block
reverse sweep makes the sum of a gradient lane over a `compute` block the
gradient of the block's loss. `--train` is that host:

```bash
faustprobe --double -I libraries -I <faustlibraries> --in white:1 --block 256 \
    --train a1,a2 --fd-check --lr 0.01 --blocks 600 --every 100 \
    tests/corpus/ddsp_rad_host_block_resonator.dsp
```

`--train` names the controls, exact paths or unique suffixes, in the order
of their gradient lanes; `--loss-lane` (default 0) and `--grad-lane`
(default 1, the lanes of the controls follow it) say where the lanes are;
`--optimizer adam|sgd`, `--lr` and `--blocks` set the loop, `--block` the
block size, `--in` the excitation (`white:SEED` for a reproducible one,
`file:PATH` for a recording). Per block, the controls are written, the
block computed on the same instance (the state carries across blocks:
truncated backpropagation through time for a recurrent model), the loss
and gradient lanes averaged, the controls stepped and kept in their range.
With `--reset-per-block` every block starts instead from a cleared state
and from frame 0 of the excitation: one pass over the same response per
block, the offline calibration of a program whose target is a measured
response given by `--in file:` and whose block is the whole response
(`--block` its length, `--bra-tape` the next power of two, `--sr` the
rate of the recording). One CSV row per block, thinned by
`--every`, then the trained values, the first and last loss, and the lowest:

```text
block,loss,a1,a2
100,2.388789543804934e-4,-1.1946213530521381,0.7152390374663387
200,2.7272607473475966e-10,-1.2000005084309235,0.7200039032015184
...
600,3.462933533296437e-28,-1.1999999999999915,0.7199999999999901
# trained /ddsp_rad_host_block_resonator/a1=-1.1999999999999915
# trained /ddsp_rad_host_block_resonator/a2=0.7199999999999901
# loss: block 1 4.615726e-1, block 600 3.462934e-28
# loss: minimum 3.462934e-28 at block 600
```

The GRU of the second example trains its 27 sliders the same way,
`--train wz1,wz2,...,bo --lr 0.005 --blocks 2000`, in a fraction of a
second; `--reduce`, `--at`, `--bargraphs`, `--out`, `--format ir`, the
comparisons of §14 and the impulse-test protocol do not combine with it.
`--format json` prints one document instead of the rows and the `#` lines
(below).

`--set` does, with two meanings. On a trained control it is the descent's
starting point, in place of the slider's initial value: `--set a1=-0.4
--train a1,a2` leaves from `-0.4` (a value outside the control's range is an
error, or under `--clamp` a reported clamp, as for a render), and `--fd-check`
checks the gradients there. On any other control it
is a fixed value, rewritten on every fresh instance and after every
`--reset-per-block` reset, since a reset restores the widgets' defaults: the
way to fit a program whose other controls select a variant (`--set exact=1`)
without editing it.

### What the descent says about itself

A loss and the controls are not enough to read a descent. What follows was
learned by reading tables afterwards, and is now said by the loop.

**A control that ends on a bound is stopped, not converged.** Keeping the
controls in their range is part of the algorithm; its having been active is
information. The fit of a Jot reverberator to a studio's impulse response
(300 passes over a response of 77 202 frames):

```text
# trained /jot_fit/lt0=-1.0596905749387509
# trained /jot_fit/ltpi=-3.5 (on its lower bound for 84 of 300 blocks, the last one included)
# loss: block 1 1.090139e-5, block 300 2.712435e-6
# loss: minimum 2.712433e-6 at block 248
# note: a control that ends on a bound is stopped, not converged: /jot_fit/ltpi
```

The high-frequency decay time wanted to go below what its slider allows: the
minimum is outside the range, and the value printed is the range's, not the
room's. A control that met a bound and left it says so too (`on its upper
bound for 3 of 6 blocks, not the last one`); one that never did is printed as
before. A block counts when its step leaves the control on the bound.

**The lowest loss, its block, and whether the descent left it.** The last
block is not the best one when the step is too large or the loss noisy. `#
loss: minimum` gives the lowest block loss and the first block that reached
it; when the last loss is more than ten times that minimum (a ratio, so for a
positive loss only), a note says so **with the controls that block ran with**,
which are the ones to keep:

```text
# note: the last loss is 992 times the minimum, which block 5 reached with /jumps/x=0.53125
```

With a streamed excitation (no `--reset-per-block`) every block sees another
stretch of the input, and block losses differ for that reason alone: ten is
a wide margin on purpose, and the note is a fact to look at, not a verdict.

**`--train-verbose`: the gradient behind each step.** A control that stops
moving has a vanishing gradient (a flat loss, or a minimum) or a vanishing
step (a learning rate too small for the gradient's scale), and the controls
alone do not say which. The flag adds one `grad_CONTROL` column per trained
control: the block's mean gradient, at the controls the block ran with.

```text
block,loss,a1,a2,grad_a1,grad_a2
200,2.7272607473475966e-10,-1.2000005084309235,0.7200039032015184,1.296604290850353e-4,7.069383848568409e-5
```

**A loss that is not finite** stops the descent with the block and the
controls it ran with (`the loss is not finite at block 12`, then `controls of
that block: ...`).

### `--fd-check`: is the gradient right, and where

`--fd-check` compares each gradient lane, summed over one block from a fresh
instance, with finite differences of the summed loss lane, and fails the
command when a relative error `|rad - fd| / max(|fd|, 1)` exceeds
`--fd-tolerance` (default 0.02). It is the first thing to run when a gradient
looks wrong:

```text
# fd-check /ddsp_rad_host_block_resonator/a1: rad 476.523699 fd 476.523699 relative error 3.27e-13
# fd-check /ddsp_rad_host_block_resonator/a2: rad 335.872145 fd 335.872145 relative error 4.53e-13
# fd-check: block 256 frames, step 0.001, worst relative error 4.53e-13 (tolerance 0.02)
```

Where it runs is the flag's value:

| | |
|---|---|
| `--fd-check`, `--fd-check=start` | at the descent's starting point, before it; alone with `--blocks 0` |
| `--fd-check=end` | at the trained values, after the descent |
| `--fd-check=both` | both |

The value needs its `=`: `--fd-check FILE` is the bare flag followed by the
program. A descent is finished where the gradient is small *and* right, and a
gradient checked where the descent starts can be wrong where it stops (a
branch of a `select2`, a clipped value, a table read outside the region the
start explored): `end` checks there. Its lines are tagged and in scientific
notation, the gradient being small by then:

```text
# fd-check end /ddsp_rad_host_block_resonator/a1: rad 1.218757e-11 fd 2.030098e-8 relative error 2.03e-8
```

The check at the end fails the command after the rows and the trained values
were printed.

*On a bound.* The differences never set a control outside its range: a value
the program never sees otherwise can take it anywhere, and a table read at
`int(x * N)` with `x` just below its minimum reads before the table (the
faust-elements `signature` at 0 crashed the probe that way). Within
`--fd-step` of a bound they are one-sided, away from it, with the formula of
the same order, `(-3 f(x) + 4 f(x + h) - f(x + 2h)) / 2h` at the lower bound
and its mirror at the upper one, and the same extrapolation; the line names
it:

```text
# fd-check /probe_signature/unit/signature: rad 0.000000 fd 0.000000 relative error 0.00e0 (forward, at a bound)
```

A range narrower than two steps on both sides of the value is refused with
the range and the remedy, a smaller `--fd-step`.

*The reference.* `fd` is the central difference (one-sided on a bound) at `--fd-step` (default
1e-3) and at half of it, extrapolated to a zero step, `(4 D(h/2) - D(h)) / 3`.
A plain central difference is off by the loss's third derivative times `h^2 /
6`, an error that does not shrink with the gradient: on the resonator above it
was the whole of the `3.98e-6` this check used to print, and at the end of
that descent, where the gradient is `1e-11`, it was `1.7e-2`, a hair under
the tolerance, for a gradient that is right to thirteen digits. The
extrapolation leaves a term in `h^4`. The JSON document keeps the plain
difference as `fd_plain`: by how much the two differ is the error the plain
one had. Below `--fd-step 1e-4` rounding takes over and the agreement
degrades again; in single precision finite differences say little at any
step, so check in `--double`.

### Grid, then descent: `--sweep` with `--train`

A non-convex loss wants a good starting point more than a good optimiser
(`libraries/optimizers-overview-en.md`). `--sweep` on trained controls
evaluates the loss of **one block** at every point of the grid, each from a
cleared instance with the `--set` controls written and the other trained
controls at their starting values, and the descent leaves from the best:

```bash
faustprobe --double -I libraries --in white:1 --block 256 --train a1,a2 \
    --sweep a1=-1.5,-0.5,0.5 --sweep a2=0.2,0.8 --lr 0.01 --blocks 600 --every 300 \
    tests/corpus/ddsp_rad_host_block_resonator.dsp
```

```text
# grid /ddsp_rad_host_block_resonator/a1=-1.5 /ddsp_rad_host_block_resonator/a2=0.2 loss=1.11108788577618e64
# grid /ddsp_rad_host_block_resonator/a1=-1.5 /ddsp_rad_host_block_resonator/a2=0.8 loss=1.5689772403942457e0
# grid /ddsp_rad_host_block_resonator/a1=-0.5 /ddsp_rad_host_block_resonator/a2=0.2 loss=6.269462583346836e-1 (best)
...
# grid: 6 points, one block of 256 frames each; the descent starts from the best
block,loss,a1,a2
300,1.1748024609909106e-12,-1.2000004274129334,0.7200003990537392
...
# loss: block 1 6.269463e-1, block 600 2.387594e-26
```

The first point is an unstable filter, and its loss says so; a point where the
loss is not finite is listed and never chosen. The descent's first block is
the grid's block at the best point: the same number, which is a check that
the two agree. The last axis varies fastest, a tie keeps the first point, a
swept control must be a trained one (`--set` fixes any other), a value out of
range is an error or a reported `--clamp`, and on a control given both `--set`
and `--sweep` the grid decides. `--fd-check` then runs at the best point. This
replaces the two commands, and the parsing between them, that a grid start
took.

### The JSON document of a descent

`--format json` prints, at the end or with the failure that ended the run,
one document: `schema_version`, `dsp`, `sr`, and `train` with `options` (the
optimiser, `lr`, `block`, `blocks`, `reset_per_block`), `clamped`, `grid`
(`points[]` with `set` and `loss`, `best`), `fd_check` (`start` and `end`:
`checks[]` with `path`, `rad`, `fd`, `fd_plain`, `relative_error`, `scheme`:
`"central"`, `"forward"` or `"backward"`; `worst_relative_error`,
`tolerance`, `passes`), `rows[]` (`block`, `loss`, `values`, and `grads`
always, thinned by `--every`), `trained[]` (`path`, `value`, `min`, `max`,
`blocks_on_lower`, `blocks_on_upper`, `ends_on`: `"lower"`, `"upper"` or
null), `loss` (`first`, `last`, `min`, `min_block`, `values_at_min`), `notes`
and, under `--time`, `timing`.

## 14. Comparing renders and checking invariants

"Did this change a sample?" is the question behind a refactoring, behind two
routes to one result (`fad` and `rad`, a preset and the adjustable program set to
its values), behind a new compiler version. The answer used to be two renders,
two parses and the maximum of a difference in a script. The maximum is also the
least informative answer: **the first frame that differs** says whether two
programs part at the onset, at a control event, or slowly.

### `--compare OTHER` and `--ref FILE`

`--compare OTHER.dsp` compiles a second program in the same process and renders
it under the same excitation, schedule and window. `--ref FILE` takes the
samples of a file instead (`.npy`, `.wav`, `.f64`, `.f32`: what `--out` wrote),
which must hold the same window. Per output:

```
$ faustprobe --double --in dc -n 512 --quiet --compare departs.dsp half.dsp
# frames=512 sr=44100 window=0..512 (512 frames)
# out0: peak=0.5 rms=0.5 dc=0.5 finite=yes peak_at=0
# compare: against departs.dsp, tolerance abs=0 rel=0
# compare out0: max_abs=9.99999999995449e-6 at frame 100, max_rel=1.9999600007908822e-5, first beyond tolerance: frame 100 (0.5 vs 0.50001)
faustprobe: the render differs from `departs.dsp` beyond the tolerance
  first: frame 100, out0: 0.5 vs 0.50001
  controls then: all at their initial values
```

An output whose every sample has the reference's bits reads `identical`. The
error carries the context a failed render has (§6): the controls written by
that frame and the last `--at` before it, which is what names the control event
two programs respond to differently. The exit status is 1 beyond the tolerance;
the lines above are printed first, and `--format json` prints its document
first too, with a `compare` object in the run (`agrees`, and per output
`identical`, `max_abs`, `max_abs_at`, `max_rel`, `first_beyond`). A second program
that produces a non-finite sample stops the command, with the frame and its own controls.

**Tolerance.** A pair of samples agrees when `|a - b| <= ABS + REL * peak`,
`peak` being the reference's largest magnitude on that output: `--tolerance ABS`,
`--rel-tolerance REL`. Both default to 0, and then agreement is **bit
equality**, which is what a refactoring, another block size or a second
compilation owe. A non-finite sample agrees only with the very same bits.
`--tolerance-db DB` gives the relative tolerance in decibels instead
(`-60` is `1e-3` of the peak; not with `--rel-tolerance`), and every
comparison line then gives two gaps in decibels, rounded to 0.01 dB (in JSON
too, `null` for an identical output):

- `max_db`, the largest difference against the reference's peak: what the
  tolerance judges;
- `rms_db`, the RMS of the difference against the RMS of the reference: how much of
  the sound it is. A click and a gain slightly off can have the same `max_db`; the
  click has a much lower `rms_db`.

```
$ faustprobe --double --quiet -n 64 --compare gain.dsp --set-a gain=0.5 --set-b gain=0.5006 --tolerance-db -60 gain.dsp
# compare: against gain.dsp, tolerance abs=0 db=-60
# compare out0: max_abs=0.0006000000000000449 at frame 0, max_rel=0.001198561725928975, max_db=-58.43, rms_db=-58.43, first beyond tolerance: frame 0 (0.5 vs 0.5006)
```
`--compare-outputs 0,2` restricts a comparison, and the checks below, to some
outputs.

**Controls.** `--set` applies to both programs, a trailing fragment resolving in
each (`--set T60_at_dc=2` reaches `/jot_presets/...` and `/jot_reverb/...`),
and must resolve in both; `--set-a` and `--set-b` address FILE or OTHER alone.
`--at` applies to both. What the second program is given is validated like the
first's: unknown path, bargraph, value outside the range.

```bash
# a preset against the adjustable program set to the values it displays
faustprobe --double -n 44100 --quiet --set dry=0 --set wet=1 --set-a preset=4 \
    --set-b T60_at_dc=1.9215 --set-b T60_at_half_the_sample_rate=0.527 \
    --set-b gain=29.954550372874973 --set-b long_lines=1 \
    --rel-tolerance 1e-12 --compare jot_reverb.dsp jot_presets.dsp
```

The two programs must have the same number of outputs; their inputs may differ,
each being fed the excitation. `--eval` applies to FILE, so an expression can be
compared with a program.

### What it sounds like: `--describe` with `--compare` or `--ref`

Two renders may differ by their samples and sound the same: single against double
precision, a port that orders its operations differently, a chaotic feedback. With
`--describe`, the descriptors are read on both, and `--describe-tolerance` judges them in
the place of the samples:

```
$ faustprobe --double -n 44100 --quiet --compare fall.dsp --set-a t60=1 --set-b t60=1.01 --describe t60,band:300-600 --describe-tolerance 0.2,t60=2% fall.dsp
# frames=44100 sr=44100 window=0..44100 (44100 frames)
# out0: peak=0.4980426887902298 rms=0.09511958878921703 dc=0.0001806167290156587 finite=yes peak_at=25
# describe t60=0.999717731106393 band:300-600=-21.509765033902042
# compare: against fall.dsp (a report: --describe-tolerance judges the descriptors)
# compare out0: max_abs=0.001829842307894708 at frame 6490, max_rel=0.0036739247538543672, first difference: frame 1
# compare describe: tolerance 0.2 dB, t60=2%, levels read down to -80.39138708214226 dB
# compare describe: t60=0.999717731106393 vs 1.0096726288185793, diff=-0.009954897712186384 s, within tolerance
# compare describe: band:300-600=-21.509765033902042 vs -21.45270762588146, diff=-0.05705740802058301 dB, within tolerance
```

- `--describe-tolerance` is a list: `VALUE`, for every descriptor in dB; `NAME=VALUE`, in
  the unit of the descriptor, for all those of that name (`band=0.5`) or for one
  (`band:1000=2`); `NAME=VALUE%`, of the reference's value, for what is in Hz or in
  seconds. The most precise wins. What has no tolerance is given and not judged; a name
  that is not asked is refused.
- The samples are then a report. Give `--tolerance`, `--rel-tolerance` or
  `--tolerance-db` too, and both are judged. Without `--describe-tolerance`, the
  descriptors are the report and the samples are judged, as ever.
- A level is read down to a **floor**, 60 dB under the loudest output of the reference
  (`--describe-floor DB`): two bands at -110 and -140 dB hold rounding, and are as
  silent. Under it, a level counts as the floor.
- A band is not read on less than its transform: the attack of a note has no `band:63`, which
  needs 0.34 s at 48 kHz.
- A value that one of the two has not (`NaN`) is beyond every tolerance; two that have
  none agree.
- `--describe-every` adds, for each descriptor, the RMS and the largest of the differences
  over the stretches, and when; they are not judged. A sweep adds the columns `NAME_diff`,
  and says which row has the largest.
- In JSON, `compare` gets a `describe` array (`name`, `output`, `unit`, `value`,
  `reference`, `diff`, `tolerance`, `agrees`) and `describe_floor`.

### At many settings: `--compare` with `--random`, `--points` or `--sweep`

Two programs that agree at their initial values may part at others. With a sweep,
both are compiled once and compared at every point, each from a cleared instance: 24
settings cost two compilations, not 48. `knobs_latch.dsp` is `knobs.dsp` rewritten with
two faults, one of which shows at one setting only:

```
$ faustprobe --double --in white:1 -n 4096 --random 6:7 --set mute=0 --tolerance-db -60 --compare knobs_latch.dsp knobs.dsp
gain,pan,max_abs_out0,max_db_out0,rms_db_out0,first_beyond_out0,max_abs_out1,max_db_out1,rms_db_out1,first_beyond_out1
0,-0.5,0.0,-inf,-inf,,0.0,-inf,-inf,
1,-0.5,0.0,-inf,-inf,,0.0,-inf,-inf,
0.1,0.5,0.0,-inf,-inf,,2.7755575615628914e-17,-314.65,-318.18,
0,0.5,0.0,-inf,-inf,,0.0,-inf,-inf,
0.5,1,0.0,-inf,-inf,,0.04999845128067959,-25.58,-25.58,0
0.3,-1,0.0,-inf,-inf,,0.0,-inf,-inf,
# compare: against knobs_latch.dsp, tolerance abs=0 db=-60
# compare: largest max_db=-25.58 at row 5, out1; largest rms_db=-25.58 at row 5, out1
faustprobe: 1 of 6 points: the render differs from `knobs_latch.dsp` beyond the tolerance
  first: row 5, frame 0, out1: -0.32366679745602056 vs -0.30748345758321954
  controls written by then: /knobs/mute=0 /knobs/gain=0.5 /knobs/pan=1
```

A row holds, per output compared, `max_abs`, `max_db`, `rms_db` and `first_beyond`, the
first frame beyond the tolerance, empty when there is none. `--reduce` and `--describe`
add their columns before them; the three statistics of a sweep are left out. Every point
has its row, and the exit status is 1 when one of them is beyond the tolerance. The
error is that of the first. In JSON each run has its `compare` object, with `max_db` and
`rms_db`.

The second fault, a gain read at the first sample only, shows at no setting as long as it
does not change. `--change-at` finds it:

```
$ faustprobe --double --in white:1 -n 4096 --random 3:7 --change-at 2048 --set mute=0 --tolerance-db -60 --compare-outputs 0 --compare knobs_latch.dsp knobs.dsp
gain,pan,max_abs_out0,max_db_out0,rms_db_out0,first_beyond_out0
0,-0.5,1.498265890137168,inf,inf,2048
1,-0.5,0.4494797670411504,-10.47,-10.96,2048
0.1,0.5,0.14982658901371682,0.0,-0.46,2048
# compare: against knobs_latch.dsp, tolerance abs=0 db=-60
# compare: largest max_db=inf at row 1, out0; largest rms_db=inf at row 1, out0
faustprobe: 3 of 3 points: the render differs from `knobs_latch.dsp` beyond the tolerance
  first: row 1, frame 2048, out0: 0.2221613852073061 vs 0.0
  controls written by then: /knobs/mute=0 /knobs/gain=1 /knobs/pan=-0.5
  last scheduled write before it: frame 2048, /knobs/pan=-0.5
```

A gap of `inf` is one against a silent reference. A control of a point must exist in both
programs, and its value be in the range of each (`--clamp` to accept and report). One that
only one of them has is not swept: `--set-a` and `--set-b` fix it.

### `--check`

Invariants of the render, each a second render compared with the one the command
makes. The flag repeats.

| Check | The second render | Expected |
|---|---|---|
| `block[=N1,N2,...]` | a fresh instance at another block size (default 1, 7 and 512; the render's own `--block` is what they are compared with) | the same samples: a DSP that moves with the block size has a defect, or is a `rad` program, see below |
| `reset` | the same instance again, after a reset | the same samples. Every sweep point and every `--reset-per-block` pass relies on it: a reset that left state behind would contaminate them in silence |
| `reinit=SR0[,SR1,...]` | a fresh instance initialized at `SR0`, given the same `--set` and run over the same frames and schedule, then initialized again at `--sr` (`init`, as a host does when its rate changes), the `--set` applied again | the same samples: a constant of the rate that `init` does not recompute, a table filled once for all, a state not cleared, would show here. Not part of `all` |
| `determinism` | a second compilation and render in an independent process, with its own factory cache | the very bits, whatever the tolerance; the line says whether the two compilations gave the same program key |
| `width` | the other sample width (`--double` or not) | a **report** of the distance: `max_abs`, where, the first differing frame. A gate only when a tolerance is given |
| `all` | all of the above but `reinit` | |

```
$ faustprobe --double -n 8192 --quiet --check all jot_reverb.dsp
# check block=1 out0: identical
...
# check reset out0: identical
# check determinism: a second compilation gives the same program key
# check determinism out0: identical
# check width: this render in double precision against the single one (a report: no tolerance given)
# check width out0: max_abs=4.7656649737604084e-9 at frame 1708, max_rel=4.7656649737604084e-9, first difference: frame 502
```

```
$ faustprobe --double --quiet -n 512 --sr 48000 --check reinit=44100,192000 osc.dsp
# check reinit=44100: 512 frames at 44100 Hz, then init(48000) on the same instance
# check reinit=44100 out0: identical
# check reinit=192000: 512 frames at 192000 Hz, then init(48000) on the same instance
# check reinit=192000 out0: identical
```

A large `width` distance marks a numerically fragile program: a long
accumulation, a near-cancellation. `+(0.1) ~ _` is 3.0e-3 apart after 2000
frames (1.5e-5 of its value).

**`rad` and the block size.** The gradient lanes of a `rad` program are defined
per block (the block reverse sweep), so they do move with `--block` and
`--check block` fails on them, correctly. The loss lane does not:
`--compare-outputs 0` checks it alone. On
`tests/corpus/ddsp_rad_host_block_resonator.dsp`, `--check block=256` reads
`out0: identical` and reports `out1` and `out2` from frames 1 and 2.

`--ref` and `--check` look at one render: they do not combine with `--sweep`,
`--points` or `--random`. None of the three combines with `--train`, `--nvoices`,
`--format ir` or the impulse-test protocol. JSON carries the checks as a `checks` array in the run.

## 15. What a run cost: `--time`

A compiler change that doubles the cost of a program shows in no sample.
`--time` adds the account of the run to the statistics:

```text
$ faustprobe -I <faustlibraries> -n 600000 --quiet --time zita.dsp
# out0: peak=0.14208001 rms=0.00045856125430063227 dc=1.4800001305893652e-6 finite=yes peak_at=9035
# time: compile 49.6 ms
# time: compute 34.6 ms for 13.6 s of audio (600000 frames in 9375 blocks): 393x real time
# time: worst block: frame 182144, 64 frames in 56.5 us, 3.89% of its 1.45 ms budget
```

- **compile**: the front end and the JIT, for FILE (with `--nvoices`, the
  voices and the effect).
- **compute**: the time spent in the `compute` calls and in nothing else: not
  the excitation, not the statistics, not the printing of the rows, which for
  a CSV dump is most of the wall-clock time. The factor is the audio's
  duration over that time: below 1 the program cannot run live on this
  machine.
- **worst block**: a host has a deadline per block, and the mean hides the
  block that would have clicked. The worst is the largest share of its **own**
  budget: the last block of a render and one cut by an `--at` are shorter, and
  so is their deadline. It is often the first, which pays for the cold caches.

The lines go where the statistics go. A sweep's rows and an `.ir` text have
no statistics block, and get one account for all their renders on stderr (`#
time: 3 renders`, then the three lines); the `.ir` text itself is untouched.
With `--train` the blocks are the descent's (the grid and `--fd-check` are not
counted), and the worst is named by its number: `worst block: block 31`.
`--format json` carries `timing` per run (`compute_s`, `audio_s`, `frames`,
`blocks`, `realtime_factor`, `worst_block` with `frame`, `frames`, `seconds`,
`budget_s`, `budget_fraction`) and `timing.compile_s` on the document.

One run's time is the cost plus what a scheduler or a cold cache added, and
that only adds. `--repeat N` renders N times, each pass from the cleared
instance and the same writes, and reports the fastest; a last line gives the
spread of the N, which says whether to trust it:

```text
$ faustprobe --double --quiet --time --repeat 3 -n 4096 filt.dsp
…
# time: compute 44.6 us for 92.9 ms of audio (4096 frames in 64 blocks): 2083x real time
# time: worst block: frame 0, 64 frames in 1.08 us, 0.07% of its 1.45 ms budget
# time: 3 passes: compute min 44.6 us, median 44.9 us, max 51.9 us, spread 16.4%
```

The samples, statistics and measures are those of the last pass, the same as
without the flag; the first N - 1 are timed only. JSON adds `timing.passes`
(`count`, `min_s`, `median_s`, `max_s`, `spread`, the median of an even count
being the mean of the two middle times). One render: a sweep, `--points`,
`--random`, `--nvoices`, `--freqresp` and `--train` refuse it, and it needs `--time`.

These are the only numbers of the tool that differ from one run to the next,
which is why they are behind a flag: the default output being the same twice
is a property the tool is tested for. Compare two timings on a quiet machine,
with a render long enough for the clock (a second of compute is plenty), and
use the release build of `faustprobe`: the JIT-compiled code runs at the same
speed in either build, the compiler does not (four hundred one-poles in
parallel: compute 60.4 ms against 60.8 ms, compile 230 ms against 5.65 s in a
debug build).

### Two JITs: `--engine`

`--engine llvm` runs the same program on the LLVM JIT (`crates/llvm-ffi`)
instead of Cranelift, through the same probe. Every mode applies: renders,
sweeps, polyphony, `--train` and `--check`. Both engines are exact and share
the FIR, so their samples are identical, and `--time` is the comparison
that differs:

```text
$ faustprobe --engine cranelift --quiet --time -n 88200 freeverb.dsp
# time: compute 2.77 ms for 2.00 s of audio (88200 frames in 1379 blocks): 721x real time
$ faustprobe --engine llvm --quiet --time -n 88200 freeverb.dsp
# time: compute 1.51 ms for 2.00 s of audio (88200 frames in 1379 blocks): 1325x real time
```

The LLVM engine optimizes at its maximum unless `--opt-level` says otherwise.
Its compilation costs more: about 2.5 times Cranelift's at the median of the
impulse corpus (`porting/llvm-jit-performance-report-2026-11-23-en.md`). A
compile error is reported with the same diagnostics, the front end being
shared. The engine needs a faustprobe built with LLVM 21:

```text
LLVM_SYS_211_PREFIX=/path/to/llvm-21 cargo build --release -p cranelift-ffi --features llvm --bin faustprobe
```

## 16. Frequency response: `--freqresp`

The magnitude response of a filter used to take a sine per frequency: a render
each, a steady-state window to choose for each, for information that one
impulse response holds in full. `--freqresp N[:FMIN:FMAX]` renders that
response (`-n` frames) and evaluates its transform at `N` log-spaced
frequencies, from 20 Hz to half the sample rate or from `FMIN` to `FMAX`:

```text
$ faustprobe --double -I <faustlibraries> --eval 'fi.lowpass(4, 1000)' --freqresp 5:250:4000 stdfaust.lib
hz,mag_db_out0,phase_out0
250.0,-6.54311006605819e-5,-0.6580867865538877
500.0,-0.016760676978043003,-1.3588227827828372
1000.0,-3.0102999566397597,3.141592653589781
2000.0,-24.276023235260567,1.3531323337502958
4000.0,-49.06460729328156,0.6420005338117702
# freqresp: 5 frequencies from 250.0 to 4000.0 Hz, from the response of 15000 frames to an impulse on the input
# eval out0 = fi.lowpass(4, 1000)
# freqresp: linear and time-invariant within 1e-9 of the peak (homogeneity 1.83e-322, time_invariance 0.0, superposition 2.9005534296216863e-15)
# freqresp out0: peak=0.0542977764131825 peak_at=20, the last tenth of the window holds 0.0 of the energy
```

One pair of columns per output: `mag_db_outN`, `20 log10 |H|` (`-inf` where
the response is exactly zero), and `phase_outN`, the argument of `H` in
radians, in `(-pi, pi]`, not unwrapped (the fourth-order Butterworth above is
half a turn late at its cutoff, and 3.0103 dB down). The sum `H(w) = sum h[n]
exp(-j w n)` is evaluated at the frequencies asked for, so no bin grid decides
where the response is known; `1:1000:1000` is one frequency. The points
between the two bounds are rounded to twelve digits, and the response is
evaluated at the frequency that is printed. Against the sine route on a
resonant four-pole ladder, the two agree to `1e-13` dB.

The excitation is `--in impulse` (the default: every input at once, the
response to a common input) or `--in impulse:CH` for the responses from one
input; anything else is refused, and so is a program without inputs. `--set`
fixes the controls and `--sweep` varies them (below); `--eval`, `--double`,
`--sr`, `--block`, `--precision`, `--quiet` (the `#` lines alone, on stdout),
`--time` and `--format json` apply. `--reduce`, `--at`, `--skip`, `--every`,
`--out`, `--bargraphs`, `--fail-above`, the comparisons of §14, `--train`,
`--nvoices`, `--format ir` and the impulse-test protocol do not combine with
it.

### A family of curves: `--sweep`

`--sweep` gives one response per point, the swept controls heading the rows as
in a sweep of renders (repeat the flag for the cartesian product, the last axis
varying fastest):

```text
$ faustprobe --double -I <faustlibraries> --freqresp 3:500:2000 --sweep q=1,8 \
    --eval 'fi.resonlp(hslider("fc", 1000, 100, 10000, 1), hslider("q", 1, 0.5, 20, 0.1), 1)' stdfaust.lib
q,hz,mag_db_out0,phase_out0
1,500.0,0.9000687595424967,-0.5870262849847706
1,1000.0,5.785964799319721e-15,-1.570796326794909
1,2000.0,-11.234933943905691,-2.5574999716557243
8,500.0,2.4615011014203776,-0.08296627913722658
8,1000.0,18.06179973983898,-1.57079632679498
8,2000.0,-9.690021607648786,-3.0591507325662475
# freqresp: 3 frequencies from 500.0 to 2000.0 Hz, from the response of 15000 frames to an impulse on the input, at each of 2 sweep points
# freqresp [q=1]: linear and time-invariant within 1e-9 of the peak (homogeneity 1.3e-322, time_invariance 0.0, superposition 4.295553430345061e-15)
# freqresp [q=1] out0: peak=0.0775513726569672 peak_at=9, the last tenth of the window holds 0.0 of the energy
# freqresp [q=8]: linear and time-invariant within 1e-9 of the peak (homogeneity 0.0, time_invariance 0.0, superposition 5.484530576646706e-15)
# freqresp [q=8] out0: peak=0.12904145063144237 peak_at=11, the last tenth of the window holds 8.799264642916371e-105 of the energy
```

A resonant low-pass at its resonance: 0 dB for a quality factor of 1, `20
log10(8) = 18.06` dB for 8, a quarter turn late either way. **Every point is a
measurement of its own**: four renders from a cleared instance with the `--set`
controls and the point's written (after `--settle` frames of silence, when
given), its three checks, and its own lines, tagged with the point; a note
about a response cut while ringing names the point it concerns (`# note:
[a=0.999] out0 is still ringing ...`). A family with a member that is not a
frequency response is **refused whole**, nothing being printed, with the point
that broke: `--freqresp: at `drive=0.5`, the program is not linear ...`. A
swept value follows the rule of every write (§5): outside its range it is an
error, or under `--clamp` a clamp said once, the rows carrying the value that
was used. `--time` gives one account for all the responses.

### A program that has no frequency response is refused

The transform of an impulse response is a transfer function only if the
program is linear and time-invariant, and nothing in a Faust program says
whether it is. So three more renders come first, each compared with what the
response `h` to the unit impulse predicts:

| Property | Excitation | Expected | Who fails |
|---|---|---|---|
| homogeneity | an impulse of `-0.5` | `-0.5 h` | a saturator, a rectifier (hence the negative factor), a threshold, an offset or a generator mixed in |
| time invariance | the impulse 37 frames later | `h`, 37 frames later | an LFO on a coefficient, a tremolo, an envelope, a noise source, **a smoothed control that has not settled** |
| superposition | `1` at frame 0 and `0.5` at frame 1 | `h[n] + 0.5 h[n-1]` | a median, a min or max over neighbouring samples: homogeneous, time-invariant, and not additive |

A program that fails is not measured, and the error says which property broke
and at which frame first:

```text
$ faustprobe --double --eval 'ef.cubicnl(0.5, 0)' --freqresp 8 stdfaust.lib
faustprobe: --freqresp: the program is not linear and time-invariant: its impulse response has no transfer function to give
  homogeneity: the response to an impulse of -0.5 is not -0.5 times the response to an impulse of 1
  first: frame 0, out0: -0.6666666666666667 where -0.33333333333333337 was expected (tolerance 1e-9 of the peak)
  usual cause: a saturation, a rectifier, a threshold, or an output that does not come from the input
  a program that is not linear is measured at one level and one frequency at a time: --in sine:HZ --skip N --reduce rms
```

When the render of silence explains the refusal (a DC offset, an oscillator
mixed in), the error adds `with no input at all the program outputs a signal
(out0 peaks at 0.25)`.

Time invariance is then checked again over two long shifts, 23.71 % and
41.29 % of the window (`-n`), the ones longer than 37 frames. A modulation
slower than a few hundred frames does not move in 37, least of all near its
peak or its trough: a low-pass swept by a 0.5 Hz LFO, measured after half a
second of `--settle` at 48 kHz, has its LFO at the crest and passed the short
check. The fractions are not round, so that common LFO rates come back at
another phase. A refusal by a long shift adds `a shift of 37 frames did not
see it change`:

```text
$ faustprobe --sr 48000 -n 48000 --freqresp 4 --settle 24000 tests/output/dsp/slow_lfo.dsp
faustprobe: --freqresp: the program is not linear and time-invariant: its impulse response has no transfer function to give
  time invariance: the response to an impulse at frame 35380 is not the response to an impulse at frame 24000, 11380 frames later
  first: frame 35380, out0: 0.08233951 where 0.08966061 was expected (tolerance 1e-4 of the peak)
  usual cause: a modulation (an LFO on a coefficient, a tremolo), an envelope, a noise source
  a shift of 37 frames did not see it change: a slow modulation, or one near its peak or its trough at frame 24000
  ...
```

It also catches a smoothed control still moving below what 37 frames show:
`si.smoo` (a pole of 0.999) in double precision is within 1e-9 only after some
21000 frames, so `--settle 20000` is refused and `--settle 30000` passes. A
modulation slower than the window, or whose period divides a shift, still
passes.

The factors are powers of two, so that in a linear program the first two
checks hold **to the bit**: scaling by a power of two and shifting in time
commute with every rounding. What they print is then a measurement:
`homogeneity 0.0` above, and `6.1e-18` for `re.zita_rev1_stereo`, which with
no input at all outputs `2e-20`, its guard against subnormals. Superposition
holds to rounding (`1e-15`), hence a tolerance: `--linearity-tolerance REL`,
relative to the expected response's peak, by default `1e-9` in double
precision and `1e-4` in single, where the rounding of a resonant filter is
that large; measure in `--double`.

These are necessary conditions, observed at the amplitudes 1 and 0.5 of one
excitation. A limiter whose threshold the impulse response never reaches
passes, and is linear there; a nonlinearity 120 dB down (`x + 1e-6 x^3`) is
refused by default and accepted under `--linearity-tolerance 1e-5`.

### `--settle N`: smoothed controls

Most programs smooth their sliders (`si.smoo`), and a smoothed gain is an
envelope until it has reached its value: after a reset, the program *is*
time-varying, and is refused for it, with the hint:

```text
$ faustprobe --double --eval 'dm.zita_light' --freqresp 3:100:10000 -n 100000 stdfaust.lib
  time invariance: the response to an impulse at frame 37 is not the response to an impulse at frame 0, 37 frames later
  first: frame 37, out0: 0.0093484857615766 where 0.0002505936168136361 was expected (tolerance 1e-9 of the peak)
  ...
  a smoothed control (si.smoo) is such an envelope until it has settled: --settle N renders N frames of silence before the impulse
```

`--settle 44100` renders a second of silence first; the impulse lands on frame
44100, and the response and its `-n` frames are counted from there (`to an
impulse on all 2 inputs at once at frame 44100`). A pole of 0.999, that of
`si.smoo`, is within `1e-9` after 21 000 frames.

### The window

A response still ringing at the last frame is truncated, and the transform is
that of the truncation. The last `# freqresp outN` line gives the share of the
response's energy held by the last tenth of the window; above `1e-6` a note
says the response was cut and by about how much the magnitude near a resonance
is off (the square root of that share):

```text
$ faustprobe --double -n 1000 --freqresp 4 --quiet slow.dsp          # process = + ~ *(0.999);
# freqresp out0: peak=1.0 peak_at=0, the last tenth of the window holds 0.03463246878183396 of the energy
# note: out0 is still ringing 1000 frames after the impulse: what -n cut off is of the order of the last tenth's share, and near a resonance the magnitude is off by about its square root (18.6%); raise -n
```

An output that nothing reaches from the excited input says so (`the response
is exactly zero: nothing reaches this output from input 1`) and reads `-inf`.

### JSON

`--format json`: `schema_version`, `dsp`, `sr`, `frames`, and `freqresp` with
`input` (null for every input), `settle`, `hz[]` and `runs[]`, one run per
sweep point and a single one without a sweep, as in a render's document. A run
holds `set` (the swept controls at that point, empty without a sweep),
`linearity` (`tolerance`, `shift`, and the three measured departures
`homogeneity`, `time_invariance`, `superposition`; `long_shifts[]` and
`time_invariance_long`, the largest departure over them, when the window has
long shifts), `outputs[]` (`output`,
`mag_db[]`, `phase[]`, `peak`, `tail_energy_fraction`), and `clamped`, `notes`,
`timing` when there is something to say; `eval` and `timing.compile_s` are on
the document. A magnitude of `-inf` is `null`. (For the few hours between the
introduction of `--freqresp` and that of its sweep, `linearity` and `outputs`
sat directly under `freqresp`.)


## 17. Block diagrams: `--svg`

`--svg DIR` draws the block diagrams of the program into `DIR`, created if
needed, and exits. The drawing is faust-rs's own (the `draw` crate, the port
of the C++ `-svg`), on the program the other modes probe: `-I`, `-pn NAME` and
`--eval` choose it exactly as they do for a render, so a figure and a
measurement are of the same thing.

```text
$ faustprobe -I .. --svg figs/fdn fdn.dsp
file,name
process.svg,process
encoder.svg,encoder
inDomain.svg,inDomain
decoder.svg,decoder
encoder-2.svg,encoder
...
feedbackNetwork.svg,feedbackNetwork
```

- **Draw-only.** Nothing is compiled to code and nothing is rendered, so the
  flags of a render (`--set`, `-n`, `--in`, `--sweep`, `--freqresp`,
  `--train`, `--compare`, ...) are refused rather than ignored. A figure is a
  question about structure, and the index and a render's rows would compete
  for stdout.
- **Only in `DIR`.** Nothing is written next to the source, unlike
  `faust-rs -svg`, which makes `<name>-svg/` in the working directory. Files
  already in `DIR` are overwritten, never removed: give each figure a
  directory of its own, or a diagram left by an earlier run stays beside the
  new ones.
- **Stable names.** A folded sub-diagram is named by its definition,
  `feedbackNetwork.svg`, then `feedbackNetwork-2.svg` for a second distinct
  diagram of the same name (the same function applied to other arguments), in
  drawing order. Names are compared without case, so two files never differ by
  case alone. The same input gives the same files and the same bytes on every
  run, and an edit that does not change what is drawn does not rename them;
  `faust-rs -svg` and the C++ compiler suffix each name with a tree index or
  an address instead (`decoder-000034e8.svg`, `layer-98768.svg`), which moves
  with anything evaluated before.
- **Shared sub-diagrams.** A sub-diagram used in several places (a
  recursion with shared subproblems, a constant computed once and used twice)
  is folded even without a name, as in upstream Faust (#1290): its file is
  `diagram.svg`, `diagram-2.svg`, ..., and its label, in the index too, is its
  own expression (`_,0.35355338f : *`). Every use is a link to that one file,
  so the drawing grows with the program, not with its expansion:
  `cheb(n,x) = 2*x*cheb(n-1,x) - cheb(n-2,x)` at `n = 100` draws 808 KB.
- **The index** is on stdout: a `file,name` CSV row per diagram, root first,
  the name quoted when it holds a comma. With `--format json`, one document:
  `schema_version`, `dsp`, `eval` (under `--eval`), `svg_dir`, and
  `diagrams[]` with `file` and `name`.

The root is `process.svg`, or `NAME.svg` under `-pn NAME`. Under `--eval` the
root is the expressions, drawn as one diagram titled with their text, in
`process.svg`; a `.lib` works as for a render, its definitions unprefixed:

```text
$ faustprobe -I .. --svg figs/parallel --eval 'sc.parallel(7, 4, mk)' texture.dsp
file,name
process.svg,"sc.parallel(7, 4, mk)"
harmonics.svg,harmonics
harmonics-2.svg,harmonics
...
```

An expression that does not compile fails as with any `--eval`, located in
`<eval k>`, and nothing is written.

### Drawing options

The C++ compiler's, under `faust-rs`'s spellings (the single-dash forms are
accepted too):

| flag | C++ | default | effect |
|---|---|---|---|
| `--fold N` | `-f N` | 25 | fold out every named sub-diagram of a diagram whose complexity exceeds N into a file of its own; `0` draws everything in one file |
| `--fold-complexity N` | `-fc N` | 2 | smallest complexity worth a file of its own |
| `--max-name-size N` | `-mns N` | 40 | longest label; a longer one keeps its first and last thirds around `...` |
| `--simplify-diagrams` | `-sd` | off | draw every constant sub-diagram as its value (`_, (1 <: _, _ : +) : *` draws `_, 2 : *`) |
| `--scaled-svg` | `-sc` | off | size the SVG by its viewBox alone, to scale with its container |
| `--shadow-blur` | `-blur` | off | a drop shadow under the boxes |
| `--draw-route-frame` | `-drf` | off | a frame around route boxes |

`-sd` changes the drawing only: unlike the C++ option, the program compiled by
the other modes is not simplified (it would compute the same values). A
sub-diagram the simplification rewrites keeps its definition name, as in C++.
Each option without `--svg` is refused.

A sub-diagram built by a factory, a function applied to arguments, is labelled
with the function's name (`feedbackNetwork`, `matrix`): the C++ compiler
labels the same boxes with a truncated print of the applied closure
(`feedbackNetwo...ER5[nil]]]}`) or `diagram_13`.
