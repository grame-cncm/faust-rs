#!/usr/bin/env python3
"""Real-world differential corpus: faust-rs vs C++ Faust on "Powered by Faust".

The projects listed on the Faust website's "Powered by Faust" page
(`faustwebsite/mkdocs/docs/community/powered-by-faust.md`) are mostly open
source and contain real `.dsp` programs, written for real products rather than
for a test suite. This script turns them into a differential corpus:

1. **Collect.** Extract every forge repository linked from the page (GitHub,
   GitLab, Codeberg, sourcehut, Framagit, Huma-Num GitLab) and shallow-clone it
   into a work directory outside this repository. Clones are cached and reused;
   the commit of each clone is recorded so a run can be reproduced.
2. **Compile parity.** Compile every distinct `.dsp` (deduplicated by content)
   with the C++ Faust compiler and with faust-rs (`-lang cpp -double`), and
   classify the pair:
   - `ok`          both compile;
   - `rs-panic`    faust-rs panicked (always a faust-rs defect);
   - `rs-fail`     C++ compiles, faust-rs rejects (defect candidate);
   - `rs-timeout`  C++ compiles, faust-rs exceeds the timeout;
   - `cpp-fail`    faust-rs compiles, C++ rejects (faust-rs too permissive,
                   a Rust-only form, or a C++ version difference);
   - `both-fail`   neither compiles (library files, missing assets, ...).
   Compile times of both compilers are recorded: a large faust-rs/C++ ratio is
   a compilation-cost finding in the sense of AGENTS.md section 9bis.
3. **Impulse parity** (`--impulse`). For every `ok` pair, wrap both outputs
   in the impulse-test architecture of `tests/impulse-tests` (the same 4-pass
   protocol as `make cpp`), build and run them, and compare the responses
   with `tools/filesCompare`: `match`, `mismatch`, or the step that failed.
   A C++ compiler that knows `-norui` (Faust >= 2.95, which constrains
   controls to their range by default) gets it, so both sides leave the
   controls unconstrained as the pinned reference does; `--cpp-rui` keeps the
   newer default.

The corpus stays outside the repository on purpose (AGENTS.md section 3: no
third-party DSP or library copies are committed); only this script is.

Safety: the cloned repositories are untrusted. The script only reads `.dsp`
and `.lib` files from them (symbolic links are skipped), never runs their build
scripts, and `git clone` runs no repository hook. The impulse stage does build
and run native code generated from those DSPs; programs whose generated code
uses a symbol declared by `ffunction`, `fconstant` or `fvariable` (arbitrary C
symbols), in the `.dsp` or in a project library it imports, are skipped by
that stage unless `--allow-foreign` is given. A declared symbol the program
never uses does not reach the generated code and does not skip it.

Usage (from the faust-rs checkout, after `cargo build --release -p compiler`):

    python3 scripts/powered_by_faust_diff.py                     # clone + compile parity
    python3 scripts/powered_by_faust_diff.py --impulse -j 8      # + impulse parity
    python3 scripts/powered_by_faust_diff.py --only magnetophon --impulse
    python3 scripts/powered_by_faust_diff.py --offline           # reuse clones only

Results go to `<work-dir>/results.csv`, `<work-dir>/summary.md` and one log per
DSP under `<work-dir>/logs/`.
"""
from __future__ import annotations

import argparse
import csv
import hashlib
import os
import re
import shutil
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from pathlib import Path
from typing import Dict, List, Optional, Tuple

ROOT = Path(__file__).resolve().parent.parent
IMPULSE_DIR = ROOT / "tests" / "impulse-tests"

DEFAULT_PAGE = (
    Path.home() / "Developpements/faustwebsite/mkdocs/docs/community/powered-by-faust.md"
)
DEFAULT_WORK = Path.home() / ".cache" / "faust-rs-powered-by-faust"

# Forges whose URLs map to a cloneable `https://host/owner/repo` root. The
# value is the number of path components forming the repository root; sourcehut
# repositories are `~owner/repo`, the others `owner/repo`.
FORGES = {
    "github.com": 2,
    "gitlab.com": 2,
    "codeberg.org": 2,
    "git.sr.ht": 2,
    "framagit.org": 2,
    "gitlab.huma-num.fr": 2,
}
URL_RE = re.compile(r"https?://[^\s)\"'<>\]]+")
# GitHub paths that are not repositories.
GITHUB_RESERVED = {
    "orgs", "users", "sponsors", "topics", "features", "marketplace", "about",
    "settings", "apps", "collections", "search", "login", "explore",
}
# Repositories the page links to as tooling rather than as projects using
# Faust: Faust's own infrastructure (its examples and tests would swamp the
# corpus with programs that are not third-party usage) and generic frameworks.
# `--no-default-exclude` keeps them.
DEFAULT_EXCLUDE = {
    "github.com/grame-cncm/faust",
    "github.com/grame-cncm/faustlibraries",
    "github.com/grame-cncm/faustwasm",
    "github.com/grame-cncm/faust2webaudio",
    "github.com/distrho/dpf",
    "github.com/julianstorer/juce",
    "github.com/juce-framework/juce",
    "github.com/pybind/pybind11",
    "github.com/copier-org/copier",
    "github.com/supercollider/supercollider",
    "github.com/agraef/pure-lang",
    "github.com/agraef/pd-lua",
    "github.com/software-mansion/react-native-audio-api",
    "github.com/orottier/web-audio-api-rs",
    "github.com/billydm/firewheel",
    "github.com/fedden/renderman",
}
FOREIGN_DECL_RE = re.compile(r"\b(?:ffunction|fconstant|fvariable)\s*\(\s*([^,(]*)")
C_IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
IMPORT_RE = re.compile(r"\b(?:import|library|component)\s*\(\s*\"([^\"]+)\"")
COMMENT_RE = re.compile(r"//[^\n]*|/\*.*?\*/", re.S)
MAX_DSP_BYTES = 2 * 1024 * 1024


@dataclass
class Repo:
    url: str
    slug: str  # filesystem-safe name, also the CSV key
    entries: List[str] = field(default_factory=list)  # page headings citing it
    commit: str = ""
    status: str = ""  # cloned / cached / clone-failed


@dataclass
class Dsp:
    repo: Repo
    path: Path
    digest: str
    rel: str
    duplicates: int = 0


@dataclass
class Outcome:
    returncode: Optional[int]  # None = timeout
    seconds: float
    stderr: str


# --------------------------------------------------------------------------
# 1. Collect


def repo_root(url: str) -> Optional[str]:
    """Map any forge URL to its `https://host/owner/repo` root, or None."""
    m = re.match(r"https?://([^/]+)/(.*)", url)
    if not m:
        return None
    host = m.group(1).lower()
    if host.startswith("www."):
        host = host[4:]
    depth = FORGES.get(host)
    if depth is None:
        return None
    parts = [p for p in m.group(2).split("?")[0].split("#")[0].split("/") if p]
    if len(parts) < depth:
        return None
    parts = parts[:depth]
    if host == "github.com" and parts[0].lower() in GITHUB_RESERVED:
        return None
    if parts[-1].endswith(".git"):
        parts[-1] = parts[-1][:-4]
    return f"https://{host}/" + "/".join(parts)


def collect_repos(page: Path) -> List[Repo]:
    """Every forge repository linked from the page, with the entries citing it."""
    repos: Dict[str, Repo] = {}
    heading = ""
    for line in page.read_text(encoding="utf-8").splitlines():
        if line.startswith("### "):
            m = re.match(r"### \[([^\]]+)\]", line)
            heading = m.group(1) if m else line[4:].strip()
        if not heading:
            continue
        for raw in URL_RE.findall(line):
            root = repo_root(raw.rstrip(".,;"))
            if root is None:
                continue
            key = root.lower()
            if key not in repos:
                slug = re.sub(r"[^A-Za-z0-9._-]+", "_", root.split("://", 1)[1])
                repos[key] = Repo(url=root, slug=slug)
            if heading not in repos[key].entries:
                repos[key].entries.append(heading)
    return sorted(repos.values(), key=lambda r: r.slug.lower())


def git(args: List[str], cwd: Optional[Path] = None, timeout: int = 300) -> subprocess.CompletedProcess:
    env = dict(os.environ, GIT_TERMINAL_PROMPT="0", GIT_ASKPASS="true")
    return subprocess.run(
        ["git", "-c", "core.symlinks=false", "-c", "advice.detachedHead=false", *args],
        cwd=cwd, env=env, capture_output=True, text=True, timeout=timeout,
    )


def clone(repo: Repo, clones: Path, offline: bool, refresh: bool) -> None:
    dest = clones / repo.slug
    if dest.exists() and refresh:
        shutil.rmtree(dest)
    if dest.exists():
        repo.status = "cached"
    elif offline:
        repo.status = "not-cloned"
        return
    else:
        try:
            r = git(["clone", "--depth", "1", "--quiet", repo.url, str(dest)])
        except subprocess.TimeoutExpired:
            shutil.rmtree(dest, ignore_errors=True)
            repo.status = "clone-timeout"
            return
        if r.returncode != 0:
            shutil.rmtree(dest, ignore_errors=True)
            repo.status = "clone-failed"
            return
        repo.status = "cloned"
    r = git(["rev-parse", "HEAD"], cwd=dest, timeout=30)
    repo.commit = r.stdout.strip()[:12] if r.returncode == 0 else ""


def find_dsps(repos: List[Repo], clones: Path) -> List[Dsp]:
    """Distinct `.dsp` files of the cloned repos, first occurrence wins."""
    seen: Dict[str, Dsp] = {}
    for repo in repos:
        base = clones / repo.slug
        if not base.is_dir():
            continue
        for dirpath, dirnames, filenames in os.walk(base):
            dirnames[:] = [d for d in dirnames if d != ".git"]
            for name in sorted(filenames):
                if not name.endswith(".dsp"):
                    continue
                path = Path(dirpath) / name
                if path.is_symlink() or path.stat().st_size > MAX_DSP_BYTES:
                    continue
                digest = hashlib.sha1(path.read_bytes()).hexdigest()
                if digest in seen:
                    seen[digest].duplicates += 1
                    continue
                rel = path.relative_to(base).as_posix()
                seen[digest] = Dsp(repo=repo, path=path, digest=digest, rel=rel)
    return list(seen.values())


# --------------------------------------------------------------------------
# 2./3. Compile and impulse parity


def run(cmd: List[str], cwd: Path, timeout: int, stdout=subprocess.DEVNULL) -> Outcome:
    start = time.perf_counter()
    try:
        r = subprocess.run(cmd, cwd=cwd, stdout=stdout, stderr=subprocess.PIPE, timeout=timeout)
        rc: Optional[int] = r.returncode
        err = r.stderr.decode("utf-8", "replace")
    except subprocess.TimeoutExpired as e:
        rc = None
        err = (e.stderr or b"").decode("utf-8", "replace")
    return Outcome(rc, time.perf_counter() - start, err)


def first_error_line(text: str) -> str:
    """The first line naming an error, else the first non-warning line.

    faust-rs diagnostics start with a location line, so the first line alone
    would often be a bare path.
    """
    lines = [l.strip() for l in text.splitlines() if l.strip()]
    for line in lines:
        if re.search(r"\berror\b", line, re.I):
            return line[:200]
    for line in lines:
        if not line.startswith("WARNING"):
            return line[:200]
    return ""


def include_dirs(dsp: Dsp, clones: Path, faustlibs: Path) -> List[str]:
    """The DSP's own directory, the repository root, then the standard libraries.

    faust-rs does not add system library paths when `-I` is given, so the
    standard library directory is passed explicitly to both compilers.
    """
    dirs = [dsp.path.parent, clones / dsp.repo.slug, faustlibs]
    out: List[str] = []
    for d in dirs:
        out += ["-I", str(d)]
    return out


@dataclass
class Config:
    faust_cpp: str
    faust_rs: str
    faustlibs: Path
    clones: Path
    work: Path
    timeout: int
    impulse: bool
    frames: int
    allow_foreign: bool
    cxx: str
    cxxflags: List[str]
    compare: Path
    precision: Optional[str]
    cpp_flags: List[str]


def foreign_decls(dsp: Dsp, incs: List[str], faustlibs: Path) -> Dict[str, str]:
    """The C names declared by `ffunction`/`fconstant`/`fvariable`, with the
    file declaring each.

    Scans the `.dsp` and, transitively, every file it reaches through
    `import`, `library` or `component`, resolved like the compilers do: first
    next to the importing file, then in the `-I` directories. A foreign
    declaration in a project library (guitarix `valve.h`, abdication
    `tr_read`) needs headers or symbols the impulse build does not have, as
    much as one written in the `.dsp` itself.

    The standard libraries are not scanned: a file resolved in `faustlibs`, or
    named like one of its files (a vendored copy of `maths.lib`), only declares
    C library functions, which the impulse build links. Comments are ignored;
    symbolic links and unresolved names are not followed.
    """
    std = {f.name for f in faustlibs.glob("*.lib")} if faustlibs.is_dir() else set()
    search = [Path(incs[i + 1]) for i in range(0, len(incs) - 1, 2)]
    names: Dict[str, str] = {}
    seen = set()
    todo = [dsp.path]
    while todo:
        path = todo.pop()
        if path in seen:
            continue
        seen.add(path)
        try:
            text = COMMENT_RE.sub("", path.read_text(encoding="utf-8", errors="replace"))
        except OSError:
            continue
        for head in FOREIGN_DECL_RE.findall(text):
            # `float sinf|sin|sinl` or `int fSamplingFreq`: the last word, one
            # name per precision.
            for name in head.split()[-1].split("|") if head.split() else []:
                if C_IDENT_RE.fullmatch(name):
                    names.setdefault(name, str(path))
        for name in IMPORT_RE.findall(text):
            for d in [path.parent, *search]:
                cand = d / name
                if cand.is_file():
                    if not (cand.is_symlink() or cand.name in std or faustlibs in cand.parents):
                        todo.append(cand)
                    break
    return names


def foreign_use(code: str, decls: Dict[str, str]) -> Optional[str]:
    """What makes the generated C++ foreign, or None.

    Only a foreign symbol that reaches the generated code counts: a library
    that declares `ffunction`s the program never calls is built and compared,
    and no C symbol it names is ever compiled. `soundfile` is not foreign: it
    names no C symbol, and the impulse architecture provides its sound file
    fixture (`faustrs_soundfile_fixture.h`).
    """
    for name, where in decls.items():
        if re.search(rf"\b{re.escape(name)}\b", code):
            return f"`{name}` declared in {where}"
    return None


def classify(cpp: Outcome, rs: Outcome) -> str:
    if "panicked at" in rs.stderr or rs.returncode == 101:
        return "rs-panic"
    cpp_ok, rs_ok = cpp.returncode == 0, rs.returncode == 0
    if cpp_ok and rs_ok:
        return "ok"
    if cpp_ok and rs.returncode is None:
        return "rs-timeout"
    if cpp_ok:
        return "rs-fail"
    if rs_ok:
        return "cpp-fail"
    return "both-fail"


def impulse(dsp: Dsp, key: str, cfg: Config, incs: List[str], log: List[str]) -> str:
    build = cfg.work / "build" / key
    build.mkdir(parents=True, exist_ok=True)
    arch = str(IMPULSE_DIR / "archs" / "impulsearch.cpp")
    irs = {}
    for side, compiler in (("cpp", cfg.faust_cpp), ("rs", cfg.faust_rs)):
        src, exe, ir = build / f"{side}.cpp", build / side, build / f"{side}.ir"
        extra = cfg.cpp_flags if side == "cpp" else []
        gen_cmd = [compiler, "-lang", "cpp", "-double", *extra, "-i", "-a", arch, *incs, str(dsp.path),
                   "-o", str(src)]
        o = run(gen_cmd, dsp.path.parent, cfg.timeout)
        log.append(f"$ {' '.join(gen_cmd)}\n{o.stderr}")
        if o.returncode != 0:
            return f"gen-fail-{side}"
        cc_cmd = [cfg.cxx, *cfg.cxxflags, str(src), "-o", str(exe)]
        o = run(cc_cmd, IMPULSE_DIR, max(cfg.timeout, 600))
        log.append(f"$ {' '.join(cc_cmd)}\n{o.stderr[-4000:]}")
        if o.returncode != 0:
            return f"build-fail-{side}"
        with open(ir, "wb") as fh:
            o = run([str(exe), "-n", str(cfg.frames)], build, cfg.timeout, stdout=fh)
        if o.returncode != 0:
            log.append(f"run {side}: rc={o.returncode}\n{o.stderr[-2000:]}")
            return f"run-fail-{side}"
        irs[side] = ir
    cmp_cmd = [str(cfg.compare), str(irs["rs"]), str(irs["cpp"])]
    if cfg.precision:
        cmp_cmd.append(cfg.precision)
    o = run(cmp_cmd, build, cfg.timeout, stdout=subprocess.PIPE)
    log.append(f"$ {' '.join(cmp_cmd)}\nrc={o.returncode}\n{o.stderr[-2000:]}")
    if o.returncode == 0:
        shutil.rmtree(build, ignore_errors=True)
        return "match"
    return "mismatch"


def process(dsp: Dsp, cfg: Config) -> Dict[str, str]:
    key = f"{dsp.repo.slug}__{dsp.digest[:10]}"
    incs = include_dirs(dsp, cfg.clones, cfg.faustlibs)
    out_dir = cfg.work / "out"
    log: List[str] = []
    outcomes = {}
    lines: Dict[str, int] = {}
    code: Dict[str, str] = {}
    for side, compiler in (("cpp", cfg.faust_cpp), ("rs", cfg.faust_rs)):
        target = out_dir / f"{key}.{side}.cpp"
        extra = cfg.cpp_flags if side == "cpp" else []
        cmd = [compiler, "-lang", "cpp", "-double", *extra, *incs, str(dsp.path), "-o", str(target)]
        outcomes[side] = run(cmd, dsp.path.parent, cfg.timeout)
        o = outcomes[side]
        log.append(f"$ {' '.join(cmd)}\nrc={o.returncode} time={o.seconds:.3f}s\n{o.stderr}")
        if o.returncode == 0 and target.is_file():
            code[side] = target.read_text(encoding="utf-8", errors="replace")
            lines[side] = code[side].count("\n")
        target.unlink(missing_ok=True)
    cpp, rs = outcomes["cpp"], outcomes["rs"]
    cls = classify(cpp, rs)
    imp = ""
    if cfg.impulse and cls == "ok":
        foreign = None
        if not cfg.allow_foreign:
            decls = foreign_decls(dsp, incs, cfg.faustlibs)
            foreign = foreign_use(code.get("cpp", ""), decls) or foreign_use(code.get("rs", ""), decls)
        if foreign:
            imp = "skipped-foreign"
            log.append(f"impulse skipped: {foreign}")
        else:
            imp = impulse(dsp, key, cfg, incs, log)
    (cfg.work / "logs" / f"{key}.log").write_text("\n".join(log), encoding="utf-8")
    clone_prefix = str(cfg.clones / dsp.repo.slug) + os.sep

    def short(line: str) -> str:
        return line.replace(clone_prefix, "")

    ratio = ""
    if cls == "ok" and cpp.seconds > 0:
        ratio = f"{rs.seconds / cpp.seconds:.2f}"
    return {
        "class": cls,
        "impulse": imp,
        "repo": dsp.repo.url,
        "commit": dsp.repo.commit,
        "dsp": dsp.rel,
        "duplicates": str(dsp.duplicates),
        "cpp_rc": "timeout" if cpp.returncode is None else str(cpp.returncode),
        "rs_rc": "timeout" if rs.returncode is None else str(rs.returncode),
        "cpp_s": f"{cpp.seconds:.3f}",
        "rs_s": f"{rs.seconds:.3f}",
        "rs_over_cpp": ratio,
        "cpp_lines": str(lines.get("cpp", "")),
        "rs_lines": str(lines.get("rs", "")),
        "rs_over_cpp_lines": (f"{lines['rs'] / lines['cpp']:.2f}"
                              if lines.get("cpp") and "rs" in lines else ""),
        "cpp_error": "" if cpp.returncode == 0 else short(first_error_line(cpp.stderr)),
        "rs_error": "" if rs.returncode == 0 else short(first_error_line(rs.stderr)),
        "log": f"logs/{key}.log",
    }


# --------------------------------------------------------------------------
# Report


CLASS_ORDER = ["rs-panic", "rs-fail", "rs-timeout", "cpp-fail", "ok", "both-fail"]


def cpp_range_flags(compiler: str) -> List[str]:
    """`-norui` when the C++ compiler knows it.

    Since Faust 2.95 the generated code constrains vslider/hslider/nentry
    values to their range (and reads buttons/checkboxes as 0 or 1) by default;
    the pinned reference 2.84.3 does so only under `-rui`, and faust-rs follows
    the reference. The impulse protocol drives controls outside their range,
    so without `-norui` a newer C++ compiler reports that version difference
    as a faust-rs mismatch.
    """
    try:
        r = subprocess.run([compiler, "-h"], capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return []
    return ["-norui"] if re.search(r"(?m)^\s*-norui\b", r.stdout + r.stderr) else []


def version(compiler: str) -> str:
    try:
        r = subprocess.run([compiler, "--version"], capture_output=True, text=True, timeout=30)
        return " / ".join(l.strip() for l in r.stdout.splitlines()[:2] if l.strip())
    except (OSError, subprocess.TimeoutExpired):
        return "unavailable"


def write_report(rows: List[Dict[str, str]], repos: List[Repo], cfg: Config, elapsed: float) -> Path:
    rows.sort(key=lambda r: (CLASS_ORDER.index(r["class"]), r["repo"], r["dsp"]))
    with open(cfg.work / "results.csv", "w", newline="", encoding="utf-8") as fh:
        w = csv.DictWriter(fh, fieldnames=list(rows[0].keys()) if rows else ["class"])
        w.writeheader()
        w.writerows(rows)

    def count(field_: str, value: str) -> int:
        return sum(1 for r in rows if r[field_] == value)

    md: List[str] = [
        "# faust-rs vs C++ Faust on the Powered by Faust corpus",
        "",
        f"- C++ Faust: `{cfg.faust_cpp}` ({version(cfg.faust_cpp)})"
        + (f", with `{' '.join(cfg.cpp_flags)}`" if cfg.cpp_flags else ""),
        f"- faust-rs: `{cfg.faust_rs}` ({version(cfg.faust_rs)})",
        f"- Faust libraries: `{cfg.faustlibs}`",
        f"- Repositories: {len(repos)} linked, "
        + ", ".join(f"{sum(1 for r in repos if r.status == s)} {s}" for s in
                    ("cloned", "cached", "clone-failed", "clone-timeout", "not-cloned")),
        f"- Distinct DSPs: {len(rows)} (duplicates by content skipped: "
        f"{sum(int(r['duplicates']) for r in rows)})",
        f"- Wall time: {elapsed:.0f} s",
        "",
        "## Compile parity",
        "",
        "| class | count | meaning |",
        "|---|---:|---|",
    ]
    meaning = {
        "rs-panic": "faust-rs panicked: always a defect",
        "rs-fail": "C++ accepts, faust-rs rejects: defect candidate",
        "rs-timeout": "C++ accepts, faust-rs exceeds the timeout",
        "cpp-fail": "faust-rs accepts, C++ rejects",
        "ok": "both compile",
        "both-fail": "neither compiles (library file, missing asset, ...)",
    }
    for c in CLASS_ORDER:
        md.append(f"| `{c}` | {count('class', c)} | {meaning[c]} |")
    if cfg.impulse:
        md += ["", "## Impulse parity (on `ok`)", "", "| result | count |", "|---|---:|"]
        for v in sorted({r["impulse"] for r in rows if r["impulse"]}):
            md.append(f"| `{v}` | {count('impulse', v)} |")

    def table(title: str, sel: List[Dict[str, str]], cols: List[Tuple[str, str]]) -> None:
        if not sel:
            return
        md.extend(["", f"## {title}", "", "| " + " | ".join(h for h, _ in cols) + " |",
                   "|" + "---|" * len(cols)])
        for r in sel:
            cells = [r[k].replace("|", "\\|") for _, k in cols]
            md.append("| " + " | ".join(cells) + " |")

    where = [("repo", "repo"), ("dsp", "dsp")]
    for c in ("rs-panic", "rs-fail", "rs-timeout"):
        table(f"`{c}`", [r for r in rows if r["class"] == c],
              where + [("faust-rs error", "rs_error"), ("log", "log")])
    table("`cpp-fail`", [r for r in rows if r["class"] == "cpp-fail"],
          where + [("C++ error", "cpp_error"), ("log", "log")])
    if cfg.impulse:
        table("Impulse mismatches and failures",
              [r for r in rows if r["impulse"] and r["impulse"] not in ("match", "skipped-foreign")],
              where + [("result", "impulse"), ("log", "log")])
    slow = sorted((r for r in rows if r["rs_over_cpp"] and float(r["cpp_s"]) >= 0.05),
                  key=lambda r: -float(r["rs_over_cpp"]))[:20]
    table("Slowest faust-rs compiles relative to C++ (C++ >= 50 ms)", slow,
          where + [("C++ s", "cpp_s"), ("faust-rs s", "rs_s"), ("ratio", "rs_over_cpp")])
    big = sorted((r for r in rows if r["rs_over_cpp_lines"] and float(r["rs_over_cpp_lines"]) >= 1.5),
                 key=lambda r: -float(r["rs_over_cpp_lines"]))[:20]
    table("Largest faust-rs output relative to C++ (generated lines, ratio >= 1.5)", big,
          where + [("C++ lines", "cpp_lines"), ("faust-rs lines", "rs_lines"),
                   ("ratio", "rs_over_cpp_lines")])
    path = cfg.work / "summary.md"
    path.write_text("\n".join(md) + "\n", encoding="utf-8")
    return path


# --------------------------------------------------------------------------


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0],
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--page", type=Path, default=DEFAULT_PAGE,
                    help="powered-by-faust.md of the Faust website checkout")
    ap.add_argument("--work-dir", type=Path, default=DEFAULT_WORK,
                    help="clones, logs and results (outside the repository)")
    ap.add_argument("--faust-cpp", default=os.environ.get("FAUST_CPP", "faust"),
                    help="C++ Faust compiler (default: $FAUST_CPP or `faust` on PATH)")
    ap.add_argument("--faust-rs", default=str(ROOT / "target" / "release" / "faust-rs"))
    ap.add_argument("--faustlibs", type=Path,
                    default=Path(os.environ.get("FAUSTLIBS", "/usr/local/share/faust")),
                    help="Faust standard libraries, passed to both compilers")
    ap.add_argument("--only", help="regex on repository URLs to keep")
    ap.add_argument("--exclude", action="append", default=[],
                    help="regex on repository URLs to drop (repeatable)")
    ap.add_argument("--no-default-exclude", action="store_true",
                    help="keep Faust's own repositories and generic frameworks")
    ap.add_argument("--limit", type=int, help="process at most N repositories")
    ap.add_argument("--offline", action="store_true", help="reuse existing clones, clone nothing")
    ap.add_argument("--refresh", action="store_true", help="re-clone cached repositories")
    ap.add_argument("-j", "--jobs", type=int, default=os.cpu_count() or 4)
    ap.add_argument("--timeout", type=int, default=120, help="seconds per compiler run")
    ap.add_argument("--impulse", action="store_true", help="also compare impulse responses")
    ap.add_argument("--frames", type=int, default=60000,
                    help="impulse frames (60000 = the full 4-pass protocol of make cpp)")
    ap.add_argument("--precision", help="filesCompare tolerance (default 2e-06)")
    ap.add_argument("--allow-foreign", action="store_true",
                    help="build and run DSPs whose generated code uses ffunction/fconstant/fvariable symbols")
    ap.add_argument("--cpp-rui", action="store_true",
                    help="keep the C++ compiler's default range constraint on controls "
                         "(by default `-norui` is passed when the compiler knows it)")
    ap.add_argument("--cpp-tests", default=os.environ.get(
        "CPP_TESTS", str(Path.home() / "Developpements/RUST/faust/tests/impulse-tests")),
        help="C++ Faust tests/impulse-tests (controlTools.h), as in common.mk")
    ap.add_argument("--faust-arch", default=os.environ.get(
        "FAUST_ARCH", str(Path.home() / "Developpements/RUST/faust/architecture")),
        help="C++ Faust architecture directory, as in common.mk")
    args = ap.parse_args()

    if not args.page.is_file():
        ap.error(f"page not found: {args.page}")
    if not Path(args.faust_rs).is_file():
        ap.error(f"faust-rs not found: {args.faust_rs} (cargo build --release -p compiler)")
    if shutil.which(args.faust_cpp) is None and not Path(args.faust_cpp).is_file():
        ap.error(f"C++ Faust compiler not found: {args.faust_cpp}")
    if not (args.faustlibs / "stdfaust.lib").is_file():
        ap.error(f"no stdfaust.lib in {args.faustlibs}")

    work = args.work_dir.expanduser().resolve()
    clones = work / "clones"
    for d in (clones, work / "logs", work / "out", work / "build"):
        d.mkdir(parents=True, exist_ok=True)

    compare = IMPULSE_DIR / "tools" / "filesCompare"
    if args.impulse:
        for p in (Path(args.cpp_tests) / "archs", Path(args.faust_arch)):
            if not p.is_dir():
                ap.error(f"impulse stage needs {p} (see --cpp-tests / --faust-arch)")
        if not compare.is_file():
            subprocess.run(["c++", "-O2", "-std=c++11", str(compare) + ".cpp", "-o", str(compare)],
                           check=True)

    cfg = Config(
        faust_cpp=args.faust_cpp, faust_rs=str(Path(args.faust_rs).resolve()),
        faustlibs=args.faustlibs.resolve(), clones=clones, work=work, timeout=args.timeout,
        impulse=args.impulse, frames=args.frames, allow_foreign=args.allow_foreign,
        cxx=os.environ.get("CXX", "c++"),
        # Same flags as tests/impulse-tests/common.mk (`-fwrapv`: see there).
        cxxflags=["-O3", "-fwrapv", f"-I{args.faust_arch}", f"-I{args.cpp_tests}/archs",
                  f"-I{IMPULSE_DIR / 'archs'}", "-pthread", "-std=c++11"],
        compare=compare, precision=args.precision,
        cpp_flags=[] if args.cpp_rui else cpp_range_flags(args.faust_cpp),
    )

    start = time.perf_counter()
    repos = collect_repos(args.page)
    if not args.no_default_exclude:
        repos = [r for r in repos if r.url.lower().split("://", 1)[1] not in DEFAULT_EXCLUDE]
    if args.only:
        repos = [r for r in repos if re.search(args.only, r.url, re.I)]
    for pattern in args.exclude:
        repos = [r for r in repos if not re.search(pattern, r.url, re.I)]
    if args.limit:
        repos = repos[: args.limit]
    print(f"{len(repos)} repositories linked from {args.page.name}", flush=True)

    with ThreadPoolExecutor(max_workers=min(args.jobs, 8)) as pool:
        list(pool.map(lambda r: clone(r, clones, args.offline, args.refresh), repos))
    failed = [r for r in repos if r.status in ("clone-failed", "clone-timeout")]
    print(f"clones ready; {len(failed)} failed", flush=True)

    dsps = find_dsps(repos, clones)
    print(f"{len(dsps)} distinct .dsp files", flush=True)

    rows: List[Dict[str, str]] = []
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for i, row in enumerate(pool.map(lambda d: process(d, cfg), dsps), 1):
            rows.append(row)
            if row["class"] not in ("ok", "both-fail") or row["impulse"] == "mismatch":
                print(f"[{i}/{len(dsps)}] {row['class']} {row['impulse']} {row['repo']} {row['dsp']}",
                      flush=True)
            elif i % 50 == 0:
                print(f"[{i}/{len(dsps)}]", flush=True)

    with open(work / "repos.csv", "w", newline="", encoding="utf-8") as fh:
        w = csv.writer(fh)
        w.writerow(["repo", "status", "commit", "entries"])
        for r in repos:
            w.writerow([r.url, r.status, r.commit, "; ".join(r.entries)])

    summary = write_report(rows, repos, cfg, time.perf_counter() - start)
    print(f"\n{summary.read_text(encoding='utf-8').split('## Compile parity')[1].split('##')[0]}")
    print(f"summary: {summary}\nresults: {work / 'results.csv'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
