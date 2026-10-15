// Phase-vocoder frequency shift on `sp.stft_with`, the STFT of spectral.lib
// with the FFT pair as a parameter, here the C real FFT called through
// `nffunction` (`nffunction/nffft.h`) once per frame. The effect is the one of
// ondemand_stft_pv_freqshift_016.dsp, unchanged: the half-spectrum layout of
// `nf_rfft`/`nf_irfft` is the one of `sp.rfft`/`sp.irfft`, so the same effect
// runs with either FFT.
//
// Every partial moves up by an eighth of the bin spacing, SR / 8192 (5.9 Hz at
// 48 kHz with N = 1024), single sideband. Hann at analysis and synthesis, hop
// N/4, latency N - 1.
//
// Checked in crates/compiler/tests/nffunction.rs (at N = 256, built in C++
// with the portable header, and with vDSP on macOS): a sine comes out at
// f + s with more than 95 % of the power and less than 1 % at f - s.
//
// Build: see nffunction_fft_roundtrip_id_1024.dsp; also -I libraries
// (spectral.lib, interleave.lib). analyzers.lib is not read: sp.rfft is not
// used.

sp = library("spectral.lib");
N = 1024;

rfft = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]), "nffft.h", "");
irfft = nffunction((float[N]) nf_irfft1024f|nf_irfft1024d(float[N + 2]), "nffft.h", "");

PI = 3.14159265358979323846;
shift = 2.0 * PI * 0.125 / N;          // an eighth of a bin, in rad/sample

pv(k, mag, ph) = mag, psi
with {
    adv = sp.bin_advance(N, k);
    incr = adv + sp.princarg(ph - ph' - adv);
    psi = (incr + shift * sp.stft_hop(N)) : ((+ : sp.princarg) ~ _);
};

process = sp.stft_with(N, rfft, irfft, sp.polarfx(N, pv));
