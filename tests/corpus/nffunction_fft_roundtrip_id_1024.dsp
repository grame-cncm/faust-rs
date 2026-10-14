// FFT round trip through a library FFT: `nffunction` calls the real FFT and
// its inverse of `nffunction/nffft.h` once per frame, inside the `ondemand`
// block of `il.interleave(N, FX)`. Same structure as
// ondemand_fft_roundtrip_id_016.dsp, whose butterflies are written in Faust;
// here N = 1024 compiles in a fraction of a second.
//
// Framing is rectangular, non-overlapping (hop = N): with an identity FX the
// wet output equals the dry input delayed by N - 1 samples.
//
// Build: faust-rs -I libraries -lang cpp this.dsp -o out.cpp, then compile with
// -I tests/corpus/nffunction (portable C FFT), or on macOS
// -DNFFFT_USE_VDSP -framework Accelerate. C and C++ backends only.

il = library("interleave.lib");
N = 1024;

rfft = nffunction((float[N + 2]) nf_rfft1024f|nf_rfft1024d(float[N]), "nffft.h", "");
irfft = nffunction((float[N]) nf_irfft1024f|nf_irfft1024d(float[N + 2]), "nffft.h", "");

// Two outputs: [dry, wet]; wet = dry @ (N - 1).
process = _ <: _, il.interleave(N, rfft : irfft);
