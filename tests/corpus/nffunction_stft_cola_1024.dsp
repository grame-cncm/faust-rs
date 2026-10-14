// Overlap-add STFT identity with the FFT called through `nffunction`
// (`nffunction/nffft.h`): periodic Hann analysis window, hop N/2, so the
// overlapped windows sum to 1 (COLA). Same structure as
// ondemand_stft_cola_016.dsp at N = 1024.
//
// Two outputs: [1, wet]; wet rises over the first frames and then stays at 1.
//
// Build: see nffunction_fft_roundtrip_id_1024.dsp.

il = library("interleave.lib");
N = 1024;
hop = N / 2;

rfft = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]), "nffft.h", "");
irfft = nffunction((float[N]) nf_irfft1024f|nf_irfft1024d(float[N + 2]), "nffft.h", "");

PI = 3.14159265358979323846;
wa(n) = 0.5 - 0.5 * cos(2.0 * PI * n / N);
win = par(n, N, *(wa(n)));

process = 1 <: _, il.interleave_hop(N, hop, win : rfft : irfft);
