// Phase-vocoder frequency shifter with INTER-FRAME phase accumulation, built
// on the frame-rate `ondemand` block (`sp.stft`, over il.interleave_hop). This
// is the piece the earlier spectral fixtures could not express: per-bin state
// that updates ONCE PER FRAME inside the ondemand block, a one-frame phase
// memory (ph') and a synthesis phase accumulator (psi), both running on the
// frame clock.
//
// Per bin k = 0 .. N/2, each frame (hop = N/4 samples):
//   mag, ph = |X_k|, arg X_k                               // sp.polarfx
//   incr = adv_k + princarg(ph - ph' - adv_k)             // true per-hop advance
//   psi  = princarg(psi' + incr + shift * hop)             // frame-rate recursion
//   bin  = mag * (cos psi, sin psi)
// with adv_k = sp.bin_advance(N, k) = 2*pi*k*hop/N. Adding the same phase rate
// to every bin moves every partial up by the same frequency: a single-sideband
// frequency shift (not a transposition: harmonic ratios are not kept).
//
// Two conditions make it a shift, and the earlier version of this fixture
// (2026-07-09 to 2026-10-14) met neither, so it was a ring modulator (half the
// power at f - s, half at f + s):
// - the effect runs on the half spectrum (bins 0 .. N/2, `sp.polarfx`). On
//   the N bins of `an.fft`, the bins above N/2 are negative frequencies: adding
//   +shift to them too breaks the conjugate symmetry, and taking the real part
//   after the inverse turns the shift into an amplitude modulation;
// - the shift is a fraction of the bin spacing SR / N. A phase vocoder moves a
//   partial within its bins by phase alone; a shift of a whole bin would need
//   the magnitudes moved to other bins (the earlier SR / 16 at N = 16 was one
//   bin).
// The synthesis is windowed too (`sp.stft`: Hann at analysis and synthesis,
// hop N/4): the phase changes, so a frame no longer fades out by itself.
//
// Here the shift is an eighth of the bin spacing, SR / 128 (375 Hz at 48 kHz).
// Measured (faustprobe --double, 16 kHz): a 4000 Hz sine comes out at 4125 Hz
// with 100.00 % of the power and 0.00 % at 3875 Hz; a 3700 Hz sine, between
// bins, at 3825 Hz, 100.00 %. Checked in crates/compiler/tests/spectral_lib.rs.
//
// NOTE on time-stretch: changing DURATION (analysis hop != synthesis hop) is not
// expressible in a synchronous 1-in/1-out Faust process at constant rate. The
// inter-frame phase machinery itself, the actual gap vs SuperCollider/Csound,
// is what these fixtures demonstrate; its correct constant-rate product is a
// frequency shifter. A duration-changing stretch needs an external
// rate-decoupling buffer (out of the synchronous model).
//
// Requires -I libraries (spectral.lib, interleave.lib) and the Faust libraries
// (analyzers.lib).

sp = library("spectral.lib");

N = 16;
PI = 3.14159265358979323846;
shift = 2.0 * PI * 0.125 / N;          // an eighth of a bin, in rad/sample

pv(k, mag, ph) = mag, psi
with {
    adv = sp.bin_advance(N, k);
    incr = adv + sp.princarg(ph - ph' - adv);
    psi = (incr + shift * sp.stft_hop(N)) : ((+ : sp.princarg) ~ _);
};

process = sp.stft(N, sp.polarfx(N, pv));
