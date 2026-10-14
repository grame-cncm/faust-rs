// Spectral freeze, a phase-vocoder effect in polar form. While "freeze" is
// off, the sound passes (latency N - 1). When it is switched on, every bin
// holds its magnitude and the last measured phase advance per hop, and keeps
// advancing its phase by it: the sound at that moment sustains indefinitely,
// even after the input stops.
//
// Per bin k, once per frame (inside the STFT, x' is the previous frame):
//   incr = adv + princarg(ph - ph' - adv),  adv = sp.bin_advance(N, k)
//   frozen: mag held, incr held, psi = princarg(psi' + incr)
//
// Checked in crates/compiler/tests/spectral_lib.rs (at N = 32): a sine frozen
// and then cut keeps sounding at its frequency and level; without the freeze
// the output falls silent.
//
// Requires -I libraries and the Faust libraries (analyzers.lib).

sp = library("spectral.lib");
N = 1024;

frz = checkbox("freeze");
hold(c) = holdf ~ _ with { holdf(p, x) = select2(c, x, p); };

freeze(k, mag, ph) = (mag : hold(frz)), psi
with {
    adv = sp.bin_advance(N, k);
    incr = adv + sp.princarg(ph - ph' - adv);
    step(p, x, inc) = select2(frz, x, sp.princarg(p + inc));
    psi = (ph, (incr : hold(frz))) : (step ~ _);
};

process = sp.stft(N, sp.polarfx(N, freeze));
