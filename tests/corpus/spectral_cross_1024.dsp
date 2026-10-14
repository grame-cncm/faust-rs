// Cross-synthesis in polar form: the magnitude of the first input (the
// modulator, e.g. a voice) with the phase of the second (the carrier, e.g. a
// harmonic synth or noise). The carrier's partials sound where the
// modulator has energy: a "talking" synth. Two inputs, one output; both
// streams are framed together by `sp.stft2`. Latency N - 1.
//
// Checked in crates/compiler/tests/spectral_lib.rs (at N = 32): with a sine as
// modulator and a flat harmonic comb as carrier, the output keeps the
// carrier's partials around the sine and drops the others.
//
// Requires -I libraries and the Faust libraries (analyzers.lib).

sp = library("spectral.lib");
N = 1024;

cross = par(k, N / 2 + 1, xs)
with { xs(ra, ia, rb, ib) = (sp.polar(ra, ia) : (_, !)), (sp.polar(rb, ib) : (!, _)) : sp.cart; };

process = sp.stft2(N, cross);
