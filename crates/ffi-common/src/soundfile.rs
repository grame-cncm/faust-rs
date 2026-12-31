//! Soundfile fixture for the reference impulse-test protocol.
//!
//! A DSP declaring `soundfile(...)` receives a pointer the host must fill in.
//! When nothing does, the pointer stays null and the first `compute`
//! dereferences it — which is a segfault, not a diagnostic. Both the impulse
//! runner and the probe therefore install this in-memory reader, matching the
//! C++ suite's own fixture so the rendered `.ir` is comparable.
//!
//! Shared rather than duplicated (the Cranelift and LLVM impulse runners and
//! `faustprobe`): the buffer sizes and the per-channel content are
//! numerically load-bearing, and two copies would drift.
//!
//! `fBuffers` holds the real channels only (`fChannels` pointers), as the C++
//! `Soundfile` does since channels stopped being duplicated up to `MAX_CHAN`:
//! the generated code reads channel `chan % fChannels`.
//!
//! The samples have the width of the program, as those of the C++
//! `TestMemoryReader` under `fIsDouble`: the generated code reads `fBuffers`
//! at its own `FAUSTFLOAT` and never looks at `fIsDouble`.

use std::ffi::c_void;

#[repr(C)]
#[derive(Debug)]
pub struct RawSoundfile {
    buffers: *mut c_void,
    lengths: *mut i32,
    sample_rates: *mut i32,
    offsets: *mut i32,
    channels: i32,
    parts: i32,
    is_double: bool,
}

#[derive(Debug)]
pub struct TestSoundfile {
    raw: Box<RawSoundfile>,
    #[allow(dead_code)]
    pub(crate) lengths: Vec<i32>,
    #[allow(dead_code)]
    pub(crate) sample_rates: Vec<i32>,
    #[allow(dead_code)]
    pub(crate) offsets: Vec<i32>,
    #[allow(dead_code)]
    pub(crate) channel_ptrs: Vec<*mut c_void>,
    #[allow(dead_code)]
    pub(crate) buffers: Samples,
}

/// The samples of each channel, in the width of the program.
#[derive(Debug)]
pub(crate) enum Samples {
    Single(Vec<Vec<f32>>),
    Double(Vec<Vec<f64>>),
}

impl Samples {
    fn channel_ptrs(&mut self) -> Vec<*mut c_void> {
        match self {
            Self::Single(channels) => channels.iter_mut().map(|c| c.as_mut_ptr().cast()).collect(),
            Self::Double(channels) => channels.iter_mut().map(|c| c.as_mut_ptr().cast()).collect(),
        }
    }
}

impl TestSoundfile {
    /// The fixture of a resource of `num_real_parts` parts, for a program
    /// compiled in double precision (`double`) or in single.
    #[must_use]
    pub fn impulse_test_memory_reader(num_real_parts: usize, double: bool) -> Self {
        const SOUND_CHAN: usize = 2;
        const SOUND_LENGTH: usize = 4096;
        const SOUND_SR: i32 = 44100;
        const BUFFER_SIZE: usize = 1024;
        const MAX_SOUNDFILE_PARTS: usize = 256;

        let real_parts = num_real_parts.min(MAX_SOUNDFILE_PARTS);
        let mut lengths = Vec::with_capacity(MAX_SOUNDFILE_PARTS);
        let mut sample_rates = Vec::with_capacity(MAX_SOUNDFILE_PARTS);
        let mut offsets = Vec::with_capacity(MAX_SOUNDFILE_PARTS);
        let mut offset = 0usize;

        for _part in 0..real_parts {
            lengths.push(SOUND_LENGTH as i32);
            sample_rates.push(SOUND_SR);
            offsets.push(offset as i32);
            offset += SOUND_LENGTH;
        }
        for _part in real_parts..MAX_SOUNDFILE_PARTS {
            lengths.push(BUFFER_SIZE as i32);
            sample_rates.push(SOUND_SR);
            offsets.push(offset as i32);
            offset += BUFFER_SIZE;
        }

        let mut buffers = vec![vec![0.0; offset]; SOUND_CHAN];
        for (part, part_offset) in offsets.iter().copied().enumerate().take(real_parts) {
            let part_offset = part_offset as usize;
            // Each channel has its own phase (`sin(part + chan + ...)`, the
            // C++ `TestMemoryReader`), so the channel wrap is observable.
            for sample in 0..SOUND_LENGTH {
                for (chan, channel) in buffers.iter_mut().enumerate() {
                    channel[part_offset + sample] = (part as f64
                        + chan as f64
                        + (2.0 * std::f64::consts::PI * sample as f64 / SOUND_LENGTH as f64))
                        .sin();
                }
            }
        }

        // computed in double and rounded once, as the C++ reader does
        let mut buffers = if double {
            Samples::Double(buffers)
        } else {
            let rounded = |channel: Vec<f64>| channel.into_iter().map(|x| x as f32).collect();
            Samples::Single(buffers.into_iter().map(rounded).collect())
        };
        let mut channel_ptrs = buffers.channel_ptrs();

        let raw = Box::new(RawSoundfile {
            buffers: channel_ptrs.as_mut_ptr().cast::<c_void>(),
            lengths: lengths.as_mut_ptr(),
            sample_rates: sample_rates.as_mut_ptr(),
            offsets: offsets.as_mut_ptr(),
            channels: SOUND_CHAN as i32,
            parts: real_parts as i32,
            is_double: double,
        });

        Self {
            raw,
            lengths,
            sample_rates,
            offsets,
            channel_ptrs,
            buffers,
        }
    }

    /// Pointer the DSP's soundfile zone must be set to.
    pub fn as_mut_ptr(&mut self) -> *mut c_void {
        self.raw.as_mut() as *mut RawSoundfile as *mut c_void
    }
}

/// Counts the resource parts encoded in a Faust soundfile URL.
#[must_use]
pub fn soundfile_part_count(url: &str) -> usize {
    let trimmed = url.trim();
    let Some(open) = trimmed.find('{') else {
        return usize::from(!trimmed.is_empty()).max(1);
    };
    let Some(close) = trimmed[open + 1..].find('}') else {
        return 1;
    };
    let body = &trimmed[open + 1..open + 1 + close];
    let count = body
        .split(';')
        .filter(|part| !part.trim().trim_matches('\'').is_empty())
        .count();
    count.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soundfile_part_count_follows_sound_ui_menu_urls() {
        assert_eq!(soundfile_part_count("{'sound1';'sound2'}"), 2);
        assert_eq!(soundfile_part_count("sound1"), 1);
        assert_eq!(soundfile_part_count(""), 1);
    }

    #[test]
    fn test_soundfile_holds_real_channels_only() {
        for double in [false, true] {
            let mut sf = TestSoundfile::impulse_test_memory_reader(2, double);
            assert_eq!(sf.lengths[0], 4096);
            assert_eq!(sf.offsets[1], 4096);
            assert_eq!(sf.raw.channels, 2);
            assert_eq!(sf.channel_ptrs.len(), 2);
            assert_eq!(sf.channel_ptrs, sf.buffers.channel_ptrs());
            assert_eq!(sf.raw.buffers, sf.channel_ptrs.as_mut_ptr().cast());
        }
    }

    #[test]
    fn test_soundfile_has_the_width_of_the_program() {
        let exact = |part: usize, chan: usize, sample: usize| {
            (part as f64 + chan as f64 + 2.0 * std::f64::consts::PI * sample as f64 / 4096.0).sin()
        };
        let single = TestSoundfile::impulse_test_memory_reader(2, false);
        let double = TestSoundfile::impulse_test_memory_reader(2, true);
        assert!(!single.raw.is_double);
        assert!(double.raw.is_double);
        let (Samples::Single(s), Samples::Double(d)) = (&single.buffers, &double.buffers) else {
            panic!("the samples do not have the width asked for");
        };
        for chan in 0..2 {
            for sample in 0..4096 {
                let part_1 = 4096 + sample;
                assert_eq!(d[chan][part_1], exact(1, chan, sample));
                assert_eq!(s[chan][part_1], exact(1, chan, sample) as f32);
            }
        }
        // Distinct per-channel content, so a missing wrap cannot pass unseen.
        assert_ne!(s[0][1], s[1][1]);
        assert_ne!(d[0][1], d[1][1]);
    }
}
