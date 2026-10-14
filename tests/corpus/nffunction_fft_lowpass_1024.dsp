// Brickwall low-pass in the frequency domain, with the FFT and its inverse
// called through `nffunction` (`nffunction/nffft.h`) once per frame.
// Same structure as ondemand_fft_lowpass_016.dsp at N = 1024.
//
// The real FFT gives the bins 0 .. N/2 as (re, im) pairs; bins above the
// cutoff are zeroed, the inverse rebuilds the conjugate half. The cutoff is a
// slider in bins (bin k is k * SR / N Hz).
//
// Build: see nffunction_fft_roundtrip_id_1024.dsp.

il = library("interleave.lib");
N = 1024;

rfft = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]), "nffft.h", "");
irfft = nffunction((float[N]) nf_irfft1024f|nf_irfft1024d(float[N + 2]), "nffft.h", "");

kc = hslider("cutoff bin", 64, 0, N / 2, 1);
mask = par(k, N / 2 + 1, (*(k <= kc), *(k <= kc)));

process = il.interleave(N, rfft : mask : irfft);
