// Spectral gate in polar form: each bin keeps its phase and keeps its
// magnitude only above a threshold. A steady partial (one strong bin) passes,
// broadband noise (many weak bins) is removed. N = 1024, Hann/Hann STFT at hop
// N/4 (`sp.stft`), latency N - 1.
//
// Threshold in dB relative to a full-scale sine: under the Hann window, a
// sine of amplitude A peaks near A * N / 4 in its bin.
//
// Checked in crates/compiler/tests/spectral_lib.rs (at N = 32): a sine above
// the threshold passes at its level, one below it is removed.
//
// Requires -I libraries and the Faust libraries (analyzers.lib).

sp = library("spectral.lib");
N = 1024;

thr = hslider("threshold [unit:dB]", -40, -90, 0, 0.1);
level = pow(10.0, thr / 20.0) * N / 4;

gate(k, mag, ph) = mag * (mag > level), ph;

process = sp.stft(N, sp.polarfx(N, gate));
