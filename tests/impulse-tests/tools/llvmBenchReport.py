#!/usr/bin/env python3
"""Summarize tools/llvmBench.sh CSVs (phase L5).

Usage: python3 tools/llvmBenchReport.py base.csv [label=variant.csv ...]

`base.csv` holds the reference backends (llvm-cpp, llvm-rs, cranelift-rs,
static-rs); each `label=file.csv` holds one more llvm-rs run, reported under
`label`. For every backend it prints, over the DSPs every backend measured:
the geometric mean of its throughput relative to llvm-cpp and to static-rs,
the share of DSPs where it is within 5 % of llvm-cpp or faster, and the
median and total factory-creation time. Then the ten DSPs where llvm-rs lags
llvm-cpp the most.
"""

import csv
import math
import statistics
import sys


def load(path, rename=None):
    rows = {}
    with open(path, newline="") as f:
        for row in csv.DictReader(f):
            # A program without audio inputs or outputs moves no bytes (0
            # MB/s), and a compute below the timer's resolution reads as
            # infinite: neither says anything.
            if row["status"] != "ok" or not 0 < float(row["mbytes"]) < math.inf:
                continue
            backend = rename or row["backend"]
            rows[(row["dsp"], backend)] = (float(row["mbytes"]), float(row["create_ms"]))
    return rows


def geomean(values):
    return math.exp(sum(math.log(v) for v in values) / len(values)) if values else float("nan")


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    rows = load(argv[1])
    labels = []
    for spec in argv[2:]:
        label, path = spec.split("=", 1)
        rows.update(load(path, rename=label))
        labels.append(label)
    backends = ["llvm-cpp", "llvm-rs", *labels, "cranelift-rs", "static-rs"]
    dsps = sorted({dsp for dsp, _ in rows})
    common = [d for d in dsps if all((d, b) in rows for b in backends)]
    print(f"{len(common)} DSPs measured by every backend (of {len(dsps)})\n")
    print("| backend | vs llvm-cpp (geomean) | vs static-rs (geomean) | within 5 % of llvm-cpp or faster | create ms (median) | create ms (total) |")
    print("|---|---|---|---|---|---|")
    for b in backends:
        vs_cpp = [rows[(d, b)][0] / rows[(d, "llvm-cpp")][0] for d in common]
        vs_static = [rows[(d, b)][0] / rows[(d, "static-rs")][0] for d in common]
        within = sum(1 for r in vs_cpp if r >= 0.95)
        creates = [rows[(d, b)][1] for d in common]
        create = "n/a" if b == "static-rs" else f"{statistics.median(creates):.1f}"
        total = "n/a" if b == "static-rs" else f"{sum(creates) / 1000:.1f} s"
        print(f"| {b} | {geomean(vs_cpp):.3f} | {geomean(vs_static):.3f} | {within}/{len(common)} | {create} | {total} |")
    for b in ["llvm-rs", *labels]:
        print(f"\nLargest lag of {b} behind llvm-cpp:\n")
        print("| dsp | llvm-cpp MB/s | " + b + " MB/s | ratio |")
        print("|---|---|---|---|")
        worst = sorted(common, key=lambda d: rows[(d, b)][0] / rows[(d, "llvm-cpp")][0])[:10]
        for d in worst:
            c, r = rows[(d, "llvm-cpp")][0], rows[(d, b)][0]
            print(f"| {d} | {c:.0f} | {r:.0f} | {r / c:.2f} |")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
