/*
 * jit-bench: one benchmark source for the JIT backends (phase L5 of
 * porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md, §7.7).
 *
 * Built against one library, chosen at compile time:
 *   -DJIT_BENCH_LLVM_UPSTREAM  libfaust (C++) with LLVM, faust/dsp/llvm-dsp.h
 *   -DJIT_BENCH_LLVM_RS        libfaust-rs with LLVM, crates/llvm-ffi/include/llvm-dsp.h
 *   -DJIT_BENCH_CRANELIFT_RS   libfaust-rs Cranelift, crates/cranelift-ffi/include/cranelift-dsp.h
 *   -DJIT_BENCH_STATIC='"x.cpp"' the C++ that `faust-rs -lang cpp -cn mydsp` generated
 *                              for the program, compiled into the harness: the ceiling
 *                              (create_ms is then 0; the file argument names the DSP only)
 *
 * Every build times the same way: factory creation (front end and JIT)
 * with a steady clock, then compute throughput with `measure_dsp_real` of
 * faust/dsp/dsp-bench.h, as `faustbench-llvm -single` does.
 *
 * Usage: jit-bench [-double] [-bs <frames>] [-run <n>] [-sec <seconds>]
 *                  [-opt <level>] [-ir <out.ll>] [Faust options...] file.dsp
 * (-ir, LLVM builds only: writes the factory's LLVM IR, writeDSPFactoryToIR.)
 * Output: one line, `key=value` pairs:
 *   backend=... file=... create_ms=... mbytes=... sd=... cpu=...
 * where mbytes is the best of the runs' median throughputs (MB/s), sd its
 * standard deviation in percent, and cpu the load at 44.1 kHz.
 */

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#if defined(JIT_BENCH_LLVM_UPSTREAM)
#include "faust/dsp/llvm-dsp.h"
#define JIT_BENCH_BACKEND "llvm-cpp"
#elif defined(JIT_BENCH_LLVM_RS)
#include "llvm-dsp.h"
#define JIT_BENCH_BACKEND "llvm-rs"
#elif defined(JIT_BENCH_CRANELIFT_RS)
#include "cranelift-dsp.h"
#define JIT_BENCH_BACKEND "cranelift-rs"
#elif defined(JIT_BENCH_STATIC)
#include <algorithm>
#include <cmath>
#include "faust/dsp/dsp.h"
#include "faust/gui/meta.h"
#include "faust/gui/UI.h"
#include JIT_BENCH_STATIC
#define JIT_BENCH_BACKEND "static-rs"
#else
#error "define one of JIT_BENCH_LLVM_UPSTREAM, JIT_BENCH_LLVM_RS, JIT_BENCH_CRANELIFT_RS, JIT_BENCH_STATIC"
#endif

#include "faust/dsp/dsp-bench.h"

namespace {

struct Options {
    bool is_double = false;
    int buffer_size = 512;
    int run = 3;
    double seconds = 1.0;
    int opt = -1;
    std::string ir;
    std::vector<std::string> faust_args;
    std::string file;
};

bool parse(int argc, char* argv[], Options& options)
{
    if (argc < 2) return false;
    options.file = argv[argc - 1];
    for (int i = 1; i < argc - 1; i++) {
        std::string arg = argv[i];
        auto value = [&](const char* what) -> const char* {
            if (i + 1 >= argc - 1) {
                std::fprintf(stderr, "jit-bench: %s needs a value\n", what);
                std::exit(2);
            }
            return argv[++i];
        };
        if (arg == "-bs") {
            options.buffer_size = std::atoi(value("-bs"));
        } else if (arg == "-run") {
            options.run = std::atoi(value("-run"));
        } else if (arg == "-sec") {
            options.seconds = std::atof(value("-sec"));
        } else if (arg == "-opt") {
            options.opt = std::atoi(value("-opt"));
        } else if (arg == "-ir") {
            options.ir = value("-ir");
        } else {
            if (arg == "-double") options.is_double = true;
            options.faust_args.push_back(arg);
        }
    }
    return true;
}

template <typename REAL>
void measure(::dsp* instance, const Options& options, double& best, double& sd, double& cpu)
{
    measure_dsp_real<REAL> bench(instance, options.buffer_size, options.seconds, false, false);
    best = 0;
    for (int i = 0; i < options.run; i++) {
        bench.measure();
        std::pair<double, double> stats = bench.getStats();
        if (stats.first > best) {
            best = stats.first;
            sd = stats.second;
            cpu = bench.getCPULoad();
        }
    }
}

}  // namespace

int main(int argc, char* argv[])
{
    Options options;
    if (!parse(argc, argv, options)) {
        std::fprintf(stderr,
                     "usage: jit-bench [-double] [-bs <frames>] [-run <n>] [-sec <s>] [-opt <level>] "
                     "[Faust options] file.dsp\n");
        return 2;
    }
    std::vector<const char*> args;
    for (const std::string& arg : options.faust_args) args.push_back(arg.c_str());
    args.push_back(nullptr);
    int nargs = int(args.size()) - 1;

    std::string error;
    auto start = std::chrono::steady_clock::now();
#if defined(JIT_BENCH_STATIC)
    (void)nargs;
    ::dsp* instance = new mydsp();
    double create_ms = 0;
#else
#if defined(JIT_BENCH_CRANELIFT_RS)
    cranelift_dsp_factory* factory = createCraneliftDSPFactoryFromFile(
        options.file, nargs, args.data(), error, options.opt < 0 ? 0 : options.opt);
#else
    llvm_dsp_factory* factory =
        createDSPFactoryFromFile(options.file, nargs, args.data(), "", error, options.opt);
#endif
    auto stop = std::chrono::steady_clock::now();
    if (!factory) {
        std::fprintf(stderr, "jit-bench: %s: %s\n", options.file.c_str(), error.c_str());
        return 1;
    }
    double create_ms = std::chrono::duration<double, std::milli>(stop - start).count();
#if defined(JIT_BENCH_LLVM_UPSTREAM) || defined(JIT_BENCH_LLVM_RS)
    if (!options.ir.empty()) {
        std::string ir = writeDSPFactoryToIR(factory);
        FILE* out = std::fopen(options.ir.c_str(), "w");
        if (!out) {
            std::fprintf(stderr, "jit-bench: cannot write %s\n", options.ir.c_str());
            return 1;
        }
        std::fwrite(ir.data(), 1, ir.size(), out);
        std::fclose(out);
    }
#endif

    ::dsp* instance = factory->createDSPInstance();
    if (!instance) {
        std::fprintf(stderr, "jit-bench: %s: no instance\n", options.file.c_str());
        return 1;
    }
#endif
    double best = 0, sd = 0, cpu = 0;
    // measure_dsp_real owns and deletes the instance.
    if (options.is_double) {
        measure<double>(instance, options, best, sd, cpu);
    } else {
        measure<float>(instance, options, best, sd, cpu);
    }
#if defined(JIT_BENCH_CRANELIFT_RS)
    deleteCraneliftDSPFactory(factory);
#elif !defined(JIT_BENCH_STATIC)
    deleteDSPFactory(factory);
#endif
    std::printf("backend=%s file=%s create_ms=%.3f mbytes=%.3f sd=%.3f cpu=%.5f\n",
                JIT_BENCH_BACKEND, options.file.c_str(), create_ms, best, sd, cpu);
    return 0;
}
