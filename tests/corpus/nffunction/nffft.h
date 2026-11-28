/*
 * Real FFT adapters for the `nffunction` examples of tests/corpus
 * (nffunction_*.dsp; porting/nffunction-multiple-outputs-proposal-2026-10-08-en.md).
 *
 * For each size N in {256, 1024, 4096}, two functions per precision, with the
 * two-pointer ABI of `nffunction`:
 *
 *   nf_rfft<N>f / nf_rfft<N>d   : N real inputs  -> N + 2 outputs, the bins
 *                                 0 .. N/2 as interleaved (re, im) pairs,
 *                                 X[k] = sum_n x[n] exp(-2 i pi k n / N);
 *   nf_irfft<N>f / nf_irfft<N>d : N + 2 inputs in that layout -> N real
 *                                 outputs, the inverse (scaled by 1/N), the
 *                                 bins above N/2 taken as the conjugates of
 *                                 the bins below.
 *
 * The default implementation is portable C (an iterative radix-2 FFT in
 * double precision). Define NFFFT_USE_VDSP on Apple platforms to use vDSP for
 * the single-precision functions, and link with -framework Accelerate; the
 * vDSP plans are created on first use and shared by every instance.
 *
 * Usable from C and C++.
 *
 * The functions are `static inline` (NFFFT_LINKAGE). Define NFFFT_LINKAGE
 * empty to export them, for a shared library that a JIT host binds
 * (`faustprobe --foreign-lib`; the JITs do not compile this header):
 *
 *   cc -shared -fPIC -O3 -DNFFFT_LINKAGE= -x c nffft.h -o libnffft.so
 *
 * adding -DNFFFT_USE_VDSP -framework Accelerate for vDSP.
 */
#ifndef NFFFT_H
#define NFFFT_H

#include <math.h>

#ifndef NFFFT_LINKAGE
#define NFFFT_LINKAGE static inline
#endif

#if defined(NFFFT_USE_VDSP)
#include <Accelerate/Accelerate.h>
#endif

#define NFFFT_PI 3.14159265358979323846

/* In-place complex FFT of size n (a power of two); inverse uses exp(+i...),
 * unscaled. */
static inline void nffft_complex(double* re, double* im, int n, int inverse)
{
    for (int i = 1, j = 0; i < n; i++) {
        int bit = n >> 1;
        for (; j & bit; bit >>= 1) {
            j ^= bit;
        }
        j ^= bit;
        if (i < j) {
            double t = re[i]; re[i] = re[j]; re[j] = t;
            t = im[i]; im[i] = im[j]; im[j] = t;
        }
    }
    for (int len = 2; len <= n; len <<= 1) {
        int half = len >> 1;
        for (int k = 0; k < half; k++) {
            double angle = (inverse ? 2.0 : -2.0) * NFFFT_PI * k / len;
            double wr = cos(angle), wi = sin(angle);
            for (int i = 0; i < n; i += len) {
                double xr = re[i + k + half] * wr - im[i + k + half] * wi;
                double xi = re[i + k + half] * wi + im[i + k + half] * wr;
                re[i + k + half] = re[i + k] - xr;
                im[i + k + half] = im[i + k] - xi;
                re[i + k] += xr;
                im[i + k] += xi;
            }
        }
    }
}

#define NFFFT_DEFINE_PORTABLE(N, T, SUFFIX)                                   \
    NFFFT_LINKAGE void nf_rfft##N##SUFFIX(const T* in, T* out)                \
    {                                                                         \
        double re[N], im[N];                                                  \
        for (int i = 0; i < N; i++) {                                         \
            re[i] = in[i];                                                    \
            im[i] = 0.0;                                                      \
        }                                                                     \
        nffft_complex(re, im, N, 0);                                          \
        for (int k = 0; k <= N / 2; k++) {                                    \
            out[2 * k] = (T)re[k];                                            \
            out[2 * k + 1] = (T)im[k];                                        \
        }                                                                     \
    }                                                                         \
    NFFFT_LINKAGE void nf_irfft##N##SUFFIX(const T* in, T* out)               \
    {                                                                         \
        double re[N], im[N];                                                  \
        for (int k = 0; k <= N / 2; k++) {                                    \
            re[k] = in[2 * k];                                                \
            im[k] = in[2 * k + 1];                                            \
        }                                                                     \
        for (int k = 1; k < N / 2; k++) {                                     \
            re[N - k] = re[k];                                                \
            im[N - k] = -im[k];                                               \
        }                                                                     \
        nffft_complex(re, im, N, 1);                                          \
        for (int i = 0; i < N; i++) {                                         \
            out[i] = (T)(re[i] / N);                                          \
        }                                                                     \
    }

#if defined(NFFFT_USE_VDSP)
/* vDSP real DFT: packed split format, DC in the real part of slot 0 and
 * Nyquist in its imaginary part, the forward result scaled by 2. */
#define NFFFT_DEFINE_FLOAT(N)                                                 \
    NFFFT_LINKAGE void nf_rfft##N##f(const float* in, float* out)             \
    {                                                                         \
        static vDSP_DFT_Setup setup = 0;                                      \
        if (!setup) setup = vDSP_DFT_zrop_CreateSetup(0, N, vDSP_DFT_FORWARD); \
        float ir[N / 2], ii[N / 2], orr[N / 2], oi[N / 2];                    \
        DSPSplitComplex z = {ir, ii};                                         \
        vDSP_ctoz((const DSPComplex*)in, 2, &z, 1, N / 2);                    \
        vDSP_DFT_Execute(setup, ir, ii, orr, oi);                             \
        out[0] = 0.5f * orr[0];                                               \
        out[1] = 0.0f;                                                        \
        out[N] = 0.5f * oi[0];                                                \
        out[N + 1] = 0.0f;                                                    \
        for (int k = 1; k < N / 2; k++) {                                     \
            out[2 * k] = 0.5f * orr[k];                                       \
            out[2 * k + 1] = 0.5f * oi[k];                                    \
        }                                                                     \
    }                                                                         \
    NFFFT_LINKAGE void nf_irfft##N##f(const float* in, float* out)            \
    {                                                                         \
        static vDSP_DFT_Setup setup = 0;                                      \
        if (!setup) setup = vDSP_DFT_zrop_CreateSetup(0, N, vDSP_DFT_INVERSE); \
        float ir[N / 2], ii[N / 2], orr[N / 2], oi[N / 2];                    \
        ir[0] = in[0];                                                        \
        ii[0] = in[N];                                                        \
        for (int k = 1; k < N / 2; k++) {                                     \
            ir[k] = in[2 * k];                                                \
            ii[k] = in[2 * k + 1];                                            \
        }                                                                     \
        vDSP_DFT_Execute(setup, ir, ii, orr, oi);                             \
        DSPSplitComplex z = {orr, oi};                                        \
        vDSP_ztoc(&z, 1, (DSPComplex*)out, 2, N / 2);                         \
        const float scale = 1.0f / N;                                         \
        vDSP_vsmul(out, 1, &scale, out, 1, N);                                \
    }
#else
#define NFFFT_DEFINE_FLOAT(N) NFFFT_DEFINE_PORTABLE(N, float, f)
#endif

#define NFFFT_DEFINE(N)                                                       \
    NFFFT_DEFINE_FLOAT(N)                                                     \
    NFFFT_DEFINE_PORTABLE(N, double, d)

NFFFT_DEFINE(256)
NFFFT_DEFINE(1024)
NFFFT_DEFINE(4096)

#endif
