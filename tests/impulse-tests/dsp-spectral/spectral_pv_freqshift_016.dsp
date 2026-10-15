// faust-rs-only program (ondemand, serializeout): no C++ Faust oracle. The
// reference comes from the faust-rs interpreter (Make.ref-rad with
// dspdir=dsp-spectral, see the Makefile spectral lane); every backend lane
// compares against it. spectral.lib is imported by a path relative to this
// directory so that no -I is needed (compile-budget-check passes none);
// analyzers.lib comes from the Faust libraries.
//
// The test signal is generated inside, so the 15000-frame scalar pass sees
// steady partials and noise rather than a lone impulse: two sines (on and
// between bins), deterministic noise, and the input (the impulse) added.
//
// Phase-vocoder frequency shift: tests/corpus/ondemand_stft_pv_freqshift_016.dsp
// (N = 16, an eighth of a bin).

sp = library("../../../libraries/spectral.lib");

PI = 3.14159265358979323846;
osc(f) = (+(f) ~ _) : *(2.0 * PI) : sin;          // f in cycles per sample
noise = (+(12345) : *(1103515245)) ~ _ : /(2147483648.0);
sig = _ + 0.4 * osc(0.0625) + 0.3 * osc(0.0213) + 0.01 * noise;

N = 16;
shift = 2.0 * PI * 0.125 / N;
pv(k, mag, ph) = mag, psi
with {
    adv = sp.bin_advance(N, k);
    incr = adv + sp.princarg(ph - ph' - adv);
    psi = (incr + shift * sp.stft_hop(N)) : ((+ : sp.princarg) ~ _);
};
process = sig : sp.stft(N, sp.polarfx(N, pv));
