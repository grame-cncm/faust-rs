#!/bin/sh
# Phase L5 benchmark of the JIT backends (see
# porting/llvm-jit-backend-onda-analysis-and-plan-2026-11-23-en.md §7.7).
#
# Builds `jit-bench` (crates/llvm-ffi/bench/jit_bench.cpp) against upstream
# libfaust-LLVM, libfaust-rs LLVM and libfaust-rs Cranelift, plus a static
# build of each program's faust-rs C++ output (clang -O3 -march=native, the
# ceiling), then times every DSP of DSPDIR serially and writes one CSV:
#
#   dsp,backend,create_ms,mbytes,sd,cpu,status
#
# Environment (defaults in brackets):
#   DSPDIR [dsp]  OUT [build/llvm-bench/bench.csv]  BACKENDS [llvm-cpp llvm-rs cranelift-rs static-rs]
#   SEC [0.5]  RUN [3]  BS [512]  OPT [-1]  FAUST_OPTS [] (e.g. -double, -vec)
#   FAUST_ARCH [../../../faust/architecture]  LLVM_SYS_211_PREFIX (required for the rs builds)
#   FAUST_LIBS [/usr/local/share/faust]  STATIC_CXXFLAGS [-O3 -march=native]
#   ONLY [] a space-separated list of DSP names (without .dsp) to restrict the run
#   TARGET [../../target/llvm-bench] cargo target directory of the rs builds
#   SKIP_BUILD [0] 1 reuses the libraries and harnesses already in TARGET
#   (an experiment compares two TARGETs; FAUST_RS_LLVM_FAST_MATH=1 is passed through)
#
# Run from tests/impulse-tests:  sh tools/llvmBench.sh   (or `make llvm-bench`)
set -u

ROOT=$(cd ../.. && pwd)
DSPDIR=${DSPDIR:-dsp}
OUT=${OUT:-build/llvm-bench/bench.csv}
BACKENDS=${BACKENDS:-"llvm-cpp llvm-rs cranelift-rs static-rs"}
SEC=${SEC:-0.5}
RUN=${RUN:-3}
BS=${BS:-512}
OPT=${OPT:--1}
FAUST_OPTS=${FAUST_OPTS:-}
FAUST_ARCH=${FAUST_ARCH:-$ROOT/../faust/architecture}
FAUST_LIBS=${FAUST_LIBS:-/usr/local/share/faust}
STATIC_CXXFLAGS=${STATIC_CXXFLAGS:-"-O3 -march=native"}
ONLY=${ONLY:-}
CXX=${CXX:-c++}

TARGET=${TARGET:-$ROOT/target/llvm-bench}
SKIP_BUILD=${SKIP_BUILD:-0}
BIN=$TARGET/bench
WORK=$(dirname "$OUT")/work
mkdir -p "$BIN" "$WORK"
SRC=$ROOT/crates/llvm-ffi/bench/jit_bench.cpp
FAUST_RS=$TARGET/release/faust-rs

die() { echo "llvmBench: $*" >&2; exit 1; }
[ -d "$FAUST_ARCH/faust/dsp" ] || die "no Faust architecture headers in $FAUST_ARCH (set FAUST_ARCH)"

needs_rs=0
for b in $BACKENDS; do case $b in llvm-rs|cranelift-rs|static-rs) needs_rs=1;; esac; done
if [ $needs_rs = 1 ] && [ "$SKIP_BUILD" != 1 ]; then
    [ -n "${LLVM_SYS_211_PREFIX:-}" ] || die "LLVM_SYS_211_PREFIX is not set"
    (cd "$ROOT" && cargo build -q --release -p faust-ffi --features llvm --target-dir "$TARGET" \
        && cargo build -q --release -p compiler --bin faust-rs --target-dir "$TARGET") || die "cargo build failed"
fi
RSLINK="-L$TARGET/release -lfaust_rs -Wl,-rpath,$TARGET/release -Wl,-rpath,${LLVM_SYS_211_PREFIX:-}/lib"
for b in $BACKENDS; do
    [ "$SKIP_BUILD" = 1 ] && [ -x "$BIN/jit-bench-$b" -o $b = static-rs ] && continue
    case $b in
        llvm-cpp) $CXX -O2 -std=c++17 -DJIT_BENCH_LLVM_UPSTREAM -I "$FAUST_ARCH" "$SRC" -o "$BIN/jit-bench-$b" \
                      -L/usr/local/lib -lfaust -Wl,-rpath,/usr/local/lib || die "building $b" ;;
        llvm-rs) $CXX -O2 -std=c++17 -DJIT_BENCH_LLVM_RS -I "$ROOT/crates/llvm-ffi/include" \
                     -I "$ROOT/crates/signal-ffi/include" -I "$FAUST_ARCH" "$SRC" -o "$BIN/jit-bench-$b" $RSLINK \
                     || die "building $b" ;;
        cranelift-rs) $CXX -O2 -std=c++17 -DJIT_BENCH_CRANELIFT_RS -I "$ROOT/crates/cranelift-ffi/include" \
                          -I "$ROOT/crates/signal-ffi/include" -I "$FAUST_ARCH" "$SRC" -o "$BIN/jit-bench-$b" $RSLINK \
                          || die "building $b" ;;
        static-rs) ;;
        *) die "unknown backend $b" ;;
    esac
done

echo "dsp,backend,create_ms,mbytes,sd,cpu,status" > "$OUT"
field() { echo "$1" | tr ' ' '\n' | sed -n "s/^$2=//p"; }

for path in $(find "$DSPDIR" -name '*.dsp' | sort); do
    name=$(basename "$path" .dsp)
    if [ -n "$ONLY" ]; then
        case " $ONLY " in *" $name "*) ;; *) continue;; esac
    fi
    for b in $BACKENDS; do
        exe=$BIN/jit-bench-$b
        if [ $b = static-rs ]; then
            exe=$WORK/static-$name
            if ! "$FAUST_RS" "$path" -lang cpp -cn mydsp $FAUST_OPTS -I "$DSPDIR" -I "$FAUST_LIBS" \
                    -o "$WORK/$name.cpp" > "$WORK/$name.gen.log" 2>&1 \
               || ! $CXX $STATIC_CXXFLAGS -std=c++17 -DJIT_BENCH_STATIC="\"$WORK/$name.cpp\"" -I "$FAUST_ARCH" \
                    "$SRC" -o "$exe" > "$WORK/$name.cc.log" 2>&1; then
                echo "$name,$b,,,,,build-failed" >> "$OUT"; continue
            fi
        fi
        line=$("$exe" -sec "$SEC" -run "$RUN" -bs "$BS" -opt "$OPT" $FAUST_OPTS \
               -I "$DSPDIR" -I "$FAUST_LIBS" "$path" 2> "$WORK/$name.$b.err" | tail -1)
        case $line in
            backend=*) echo "$name,$b,$(field "$line" create_ms),$(field "$line" mbytes),$(field "$line" sd),$(field "$line" cpu),ok" >> "$OUT" ;;
            *) echo "$name,$b,,,,,failed" >> "$OUT" ;;
        esac
    done
    echo "llvmBench: $name done" >&2
done
echo "llvmBench: wrote $OUT" >&2
