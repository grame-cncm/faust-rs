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
// Spectral freeze: tests/corpus/spectral_freeze_1024.dsp at N = 256, with the
// checkbox replaced by a frame counter (the impulse pass sets no control):
// frozen from the 20th frame on. frz is used inside the STFT, so the counter
// runs on the frame clock.

sp = library("../../../libraries/spectral.lib");

PI = 3.14159265358979323846;
osc(f) = (+(f) ~ _) : *(2.0 * PI) : sin;          // f in cycles per sample
noise = (+(12345) : *(1103515245)) ~ _ : /(2147483648.0);
sig = _ + 0.4 * osc(0.0625) + 0.3 * osc(0.0213) + 0.01 * noise;

N = 256;
frz = ((+(1) ~ _) > 20);
hold(c) = holdf ~ _ with { holdf(p, x) = select2(c, x, p); };
freeze(k, mag, ph) = (mag : hold(frz)), psi
with {
    adv = sp.bin_advance(N, k);
    incr = adv + sp.princarg(ph - ph' - adv);
    step(p, x, inc) = select2(frz, x, sp.princarg(p + inc));
    psi = (ph, (incr : hold(frz))) : (step ~ _);
};
process = sig : sp.stft(N, sp.polarfx(N, freeze));
