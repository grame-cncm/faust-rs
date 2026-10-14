// Whisperization in polar form: every bin keeps its magnitude and gets a
// random phase in every frame. The spectral envelope stays, the pitch goes:
// a voice becomes a whisper. Overlapping frames with unrelated phases add in
// power rather than in amplitude, so the level drops (about 6 dB with the
// four overlapping frames of `sp.stft`). Latency N - 1.
//
// One generator per bin, advanced once per frame (it runs inside the STFT):
// a linear congruential sequence in [-1, 1), seeded by the bin index.
//
// Checked in crates/compiler/tests/spectral_lib.rs (at N = 32): the output is
// finite, keeps energy, and no longer follows the input.
//
// Requires -I libraries and the Faust libraries (analyzers.lib).

sp = library("spectral.lib");
N = 1024;
PI = 3.14159265358979323846;

rnd(k) = ((+(12345 + k * 7919) : *(1103515245)) ~ _) / 2147483648.0;
whisper(k, mag, ph) = mag, PI * rnd(k);

process = sp.stft(N, sp.polarfx(N, whisper));
