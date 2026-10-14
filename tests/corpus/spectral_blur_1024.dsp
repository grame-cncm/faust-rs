// Spectral blur in polar form: each bin's magnitude is smoothed over frames
// by a one-pole filter running once per frame, the phase is kept. Transients
// are smeared, steady partials pass. N = 1024, `sp.stft`, latency N - 1.
//
// Why polar: smoothing (re, im) instead averages vectors that rotate from one
// frame to the next, and a steady sine cancels (about -24 dB measured at
// 1 kHz with N = 256), while smoothing the magnitude leaves it intact.
//
// Checked in crates/compiler/tests/spectral_lib.rs (at N = 32): a steady sine
// passes at its level, the same smoothing on (re, im) attenuates it.
//
// Requires -I libraries and the Faust libraries (analyzers.lib).

sp = library("spectral.lib");
N = 1024;

a = hslider("blur", 0.9, 0, 0.999, 0.001);
smooth = *(1 - a) : + ~ *(a);          // inside the STFT: one step per frame

blur(k, mag, ph) = smooth(mag), ph;

process = sp.stft(N, sp.polarfx(N, blur));
