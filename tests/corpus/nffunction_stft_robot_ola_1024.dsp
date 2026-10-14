// "Robot" voice: each bin keeps its magnitude and loses its phase, on a Hann
// windowed STFT with hop N/2, the FFT and its inverse called through
// `nffunction` (`nffunction/nffft.h`). Same structure as
// ondemand_stft_robot_ola_016.dsp at N = 1024.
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

setmag(re, im) = sqrt(re * re + im * im), 0;
robot = par(k, N / 2 + 1, setmag);

process = il.interleave_hop(N, hop, win : rfft : robot : irfft);
