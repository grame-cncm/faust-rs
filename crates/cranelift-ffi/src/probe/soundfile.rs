//! Soundfile fixture for the reference impulse-test protocol.
//!
//! The fixture lives in `ffi-common` since the LLVM backend's impulse runner
//! (`crates/llvm-ffi`) needs the same one: its buffer sizes and per-channel
//! content are numerically load-bearing, and two copies would drift. This
//! module keeps the paths the probe and `impulse-cranelift` use.

pub use ffi_common::soundfile::{RawSoundfile, TestSoundfile, soundfile_part_count};
