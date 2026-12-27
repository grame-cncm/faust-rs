//! `faustprobe` — generic DSP probing: set controls, render offline, measure.
//!
//! # Why this lives here
//! `impulse-runner` can be its own crate because the interpreter it drives is
//! safe Rust reachable from the compiler core. Instantiating and calling
//! Cranelift-compiled code is not: it needs the factory/instance handles and
//! the `UIGlue` callback table this crate exports. The workspace layering
//! contract (`cargo run -p xtask -- ffi-boundary-check`) forbids a core crate
//! from depending rightward on an FFI adapter, which settles the question the
//! design left open: the probe belongs beside `impulse-cranelift`, inside the
//! adapter that owns the runtime it drives.
//!
//! # Why a third runner
//! `impulse-runner` and `impulse-cranelift` answer *did the behaviour change?*
//! They render a fixed protocol — sample rate 44100, block 64, an impulse on
//! frame 0, buttons held for the first block only, sliders left at their
//! defaults — and emit `.ir` for `filesCompare -part` against the C++ oracle.
//! The protocol is fixed by construction: regression testing requires that
//! nothing varies.
//!
//! Neither can answer *is the behaviour correct?*, which needs the opposite:
//! varying exactly the thing under test. Comparing a ladder filter against its
//! analytic transfer function needs a chosen cutoff and resonance; measuring a
//! release time needs a gate held for tens of thousands of samples; observing a
//! ping-pong delay needs an impulse on one channel alone.
//!
//! Cranelift rather than the interpreter because rendering there is roughly
//! five times faster once JIT cost is amortised, which is what makes parameter
//! sweeps inside one process worthwhile rather than merely possible.
//!
//! Full rationale, phases and validation criteria:
//! `porting/faustprobe-generic-test-tool-design-2026-08-14-en.md`.
//!
//! # Layout
//! - [`params`] — control discovery, the `UIGlue` walk producing a path map.
//! - [`render`] — excitation and reductions; FFI-free, so unit-testable.
//! - [`engine`] — JIT lifecycle and the block loop.
//! - [`poly`] — polyphonic voice allocation, stealing and mixing; FFI-free
//!   like `render`, with the FFI wiring living in `engine::PolyProbe`.
//! - [`protocol`] — the reference impulse-test protocol and `.ir` format.
//! - [`soundfile`] — the in-memory soundfile fixture both runners install.
//! - [`schedule`] — frame-scheduled parameter changes and note events.
//! - [`sweep`] — parameter sweeps and the reductions applied to each point.
//! - [`spectrum`] — the radix-2 FFT behind the `f0` reduction.
//! - [`bs1770`] — ITU-R BS.1770 loudness and true peak, EBU R 128 measures
//!   (`--describe lufs`, ...); FFI-free.
//! - [`roughness`] and [`sharpness`] — the psychoacoustic models of
//!   `--describe roughness, sharpness` (Daniel & Weber 1997, asper; DIN 45692,
//!   acum), on the frames of [`psychoacoustics`]; FFI-free.
//! - [`pitch`] — the pitch played against the pitch asked (`--describe pitch,
//!   clarity`); FFI-free.
//! - [`describe`] — what a render sounds like: loudness, envelope times,
//!   centroid, width, roughness, sharpness, pitch, third-octave bands, clicks,
//!   noise beside the partials, vibrato and tremolo (`--describe`), over the
//!   window or followed in time (`--describe-every`); FFI-free.
//! - [`describe_diff`] — the descriptors of two renders compared, each in its
//!   unit, within a tolerance (`--describe-tolerance`); FFI-free.
//! - [`number`] — the text of a number: round-trip at the program's width.
//! - [`eval`] — `--eval`: expressions evaluated in a file's scope.
//! - [`compare`] — two renders compared, first differing frame first; FFI-free.
//! - [`audio_out`] — a render written to `.npy`, `.wav` or a raw file (`--out`).
//! - [`timing`] — what the `compute` calls cost, against real time (`--time`).
//! - [`freqresp`] — the frequency response of a linear program, and the checks
//!   that it is one (`--freqresp`); FFI-free.
//! - [`audio_file`] — an excitation read from a `.wav`, `.npy` or raw file
//!   (`--in file:PATH`).
//! - [`train`] — the gradient-descent host loop and finite-difference gradient
//!   check (`--train`, `--fd-check`).
//! - [`diagram`] — the block diagrams of the probed program (`--svg`).

pub mod audio_file;
pub mod audio_out;
pub(crate) mod bands;
pub(crate) mod bs1770;
pub(crate) mod clicks;
pub mod compare;
pub mod describe;
pub mod describe_diff;
pub mod diagram;
pub mod engine;
pub mod eval;
pub mod freqresp;
pub(crate) mod modulation;
pub(crate) mod noise;
pub mod number;
pub mod params;
pub(crate) mod pitch;
pub mod poly;
pub mod protocol;
pub(crate) mod psychoacoustics;
pub mod render;
pub(crate) mod roughness;
pub mod schedule;
pub(crate) mod sharpness;
pub mod soundfile;
pub mod spectrum;
pub mod sweep;
pub mod timing;
pub mod train;
