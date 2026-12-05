#!/usr/bin/env python3
"""Per-package check timing for ecosystem runs (#821).

`run` times one checker invocation: wall seconds, CPU seconds (user + system),
and peak RSS in KiB (CPU and RSS are `NA` where the platform has no `resource`
module). `compare` reads two timing artifacts
written by `ecosystem/run.sh --timings DIR` and prints the largest relative
slowdowns, the largest speedups, and the packages whose diagnostic set changed
most. Comparison is report-only: it never fails on what it finds.

Outliers rank by CPU time: on a loaded machine one unpinned wall-clock run
swings by multiples, CPU time far less. Small ratios are still noise. The artifact is
never committed; it lives outside the reconciled reports so timing cannot make
`run.sh --check` nondeterministic.
"""

import argparse
import math
import subprocess
import sys
import time
from pathlib import Path

try:
    import resource
except ImportError:  # Windows
    resource = None

HEADER = ["package", "suite", "wall_s", "cpu_s", "max_rss_kib", "diagnostics"]


def run(stdout_path, command):
    with open(stdout_path, "wb") as stdout:
        start = time.monotonic()
        status = subprocess.run(command, stdout=stdout).returncode
        wall = time.monotonic() - start
    cpu = rss = "NA"
    if resource is not None:
        # This process waits for exactly one child, so the children totals are
        # that child's. Peak RSS is a maximum that also covers the forked
        # launcher before exec, a floor of about 13 MiB, below any ry check.
        # macOS reports peak RSS in bytes, Linux in KiB.
        usage = resource.getrusage(resource.RUSAGE_CHILDREN)
        cpu = f"{usage.ru_utime + usage.ru_stime:.3f}"
        rss = str(usage.ru_maxrss // 1024 if sys.platform == "darwin" else usage.ru_maxrss)
    print(f"{wall:.3f}\t{cpu}\t{rss}")
    return status


def parse_non_negative_float(value, field, path):
    parsed = float(value)
    if not math.isfinite(parsed) or parsed < 0:
        raise ValueError(f"{path}: invalid {field}: {value!r}")
    return parsed


def parse_non_negative_int(value, field, path):
    parsed = int(value)
    if parsed < 0:
        raise ValueError(f"{path}: invalid {field}: {value!r}")
    return parsed


def load(directory):
    """Return ({package: {suite: row}}, metadata)."""
    path = Path(directory) / "timings.tsv"
    metadata, rows = {}, {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("# "):
            key, _, value = line[2:].partition(": ")
            metadata[key] = value
            continue
        fields = line.split("\t")
        if fields == HEADER or not line:
            continue
        if len(fields) != len(HEADER):
            raise ValueError(f"{path}: malformed row: {line!r}")
        row = dict(zip(HEADER, fields))
        row["wall_s"] = parse_non_negative_float(row["wall_s"], "wall_s", path)
        if row["cpu_s"] == "NA":
            row["seconds"] = row["wall_s"]
        else:
            row["cpu_s"] = parse_non_negative_float(row["cpu_s"], "cpu_s", path)
            row["seconds"] = row["cpu_s"]
        if row["max_rss_kib"] != "NA":
            row["max_rss_kib"] = parse_non_negative_int(row["max_rss_kib"], "max_rss_kib", path)
        row["diagnostics"] = parse_non_negative_int(row["diagnostics"], "diagnostics", path)
        report = Path(directory) / "reports" / f"{row['package']}.{row['suite']}.txt"
        row["identities"] = set(filter(None, report.read_text(encoding="utf-8").splitlines()))
        rows.setdefault(row["package"], {})[row["suite"]] = row
    return rows, metadata


def pair(base_suites, head_suites):
    """Pick one suite measured on both sides. Root includes R/, so it is the
    representative package check; a --local artifact only has R/."""
    for suite in ("root", "R"):
        if suite in base_suites and suite in head_suites:
            return base_suites[suite], head_suites[suite]
    return None


def mib(row):
    return "NA" if row["max_rss_kib"] == "NA" else f"{row['max_rss_kib'] / 1024:.0f}"


def compare(base_dir, head_dir, top, min_seconds):
    base_rows, base_meta = load(base_dir)
    head_rows, head_meta = load(head_dir)
    base, head = {}, {}
    for name in base_rows.keys() & head_rows.keys():
        paired = pair(base_rows[name], head_rows[name])
        if paired:
            base[name], head[name] = paired
    shared = sorted(base)
    lines = ["## Ecosystem timing comparison", ""]
    for label, meta in (("Base", base_meta), ("Head", head_meta)):
        lines.append(f"- {label}: {meta.get('ry', 'unknown ry')} ({meta.get('manifest', 'unknown manifest')})")
    def total(rows, key):
        return sum(rows[name][key] for name in shared)

    lines += [
        f"- Packages compared: {len(shared)}; total CPU {total(base, 'seconds'):.2f} s -> "
        f"{total(head, 'seconds'):.2f} s; total wall {total(base, 'wall_s'):.2f} s -> {total(head, 'wall_s'):.2f} s",
        f"- Ratios use CPU time (wall time where CPU is unavailable) and skip packages under {min_seconds:g} s "
        "in both runs. One unpinned run each: treat small ratios as noise and rerun outliers before acting.",
    ]
    for label, names in (("Only in base", base_rows.keys() - head_rows.keys()),
                         ("Only in head", head_rows.keys() - base_rows.keys()),
                         ("No common suite", (base_rows.keys() & head_rows.keys()) - base.keys())):
        if names:
            lines.append(f"- {label}: {', '.join(sorted(names))}")

    ratios = []
    for name in shared:
        old, new = base[name], head[name]
        if max(old["seconds"], new["seconds"]) < min_seconds:
            continue
        # A 1 ms floor keeps a 0.000 s reading from dividing by zero.
        ratios.append((max(new["seconds"], 0.001) / max(old["seconds"], 0.001), name))

    def timing_table(title, selected):
        out = ["", f"### {title}", ""]
        if not selected:
            return out + ["None."]
        out += ["| Package | Suite | Base CPU s | Head CPU s | Ratio | Base wall s | Head wall s | Base MiB | Head MiB |",
                "| :-- | :-- | --: | --: | --: | --: | --: | --: | --: |"]
        for ratio, name in selected:
            old, new = base[name], head[name]
            out.append(f"| {name} | {new['suite']} | {old['seconds']:.2f} | {new['seconds']:.2f} | {ratio:.2f}x | "
                       f"{old['wall_s']:.2f} | {new['wall_s']:.2f} | {mib(old)} | {mib(new)} |")
        return out

    lines += timing_table(f"Largest slowdowns (top {top})",
                          sorted((r for r in ratios if r[0] > 1), key=lambda r: (-r[0], r[1]))[:top])
    lines += timing_table(f"Largest speedups (top {top})",
                          sorted((r for r in ratios if r[0] < 1), key=lambda r: (r[0], r[1]))[:top])

    changes = []
    for name in shared:
        added = head[name]["identities"] - base[name]["identities"]
        removed = base[name]["identities"] - head[name]["identities"]
        if added or removed:
            changes.append((len(added) + len(removed), name, len(added), len(removed)))
    changes.sort(key=lambda change: (-change[0], change[1]))
    lines += ["", f"### Largest diagnostic-set changes (top {top})", ""]
    if not changes:
        lines.append("None.")
    else:
        lines += ["| Package | Base | Head | Added | Removed |", "| :-- | --: | --: | --: | --: |"]
        for _, name, added, removed in changes[:top]:
            lines.append(f"| {name} | {len(base[name]['identities'])} | {len(head[name]['identities'])} | "
                         f"+{added} | -{removed} |")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    run_parser = commands.add_parser("run", help="time one command; print 'wall_s<TAB>cpu_s<TAB>max_rss_kib'")
    run_parser.add_argument("stdout", help="file that receives the command's standard output")
    run_parser.add_argument("argv", nargs=argparse.REMAINDER, help="-- command ...")
    compare_parser = commands.add_parser("compare", help="report outliers between two timing artifacts")
    compare_parser.add_argument("base", type=Path)
    compare_parser.add_argument("head", type=Path)
    compare_parser.add_argument("--top", type=int, default=10)
    compare_parser.add_argument("--min-seconds", type=float, default=0.1)
    args = parser.parse_args()
    if args.command == "run":
        command = args.argv[1:] if args.argv[:1] == ["--"] else args.argv
        if not command:
            parser.error("run needs a command after --")
        return run(args.stdout, command)
    if args.top <= 0:
        parser.error("--top must be positive")
    if not math.isfinite(args.min_seconds) or args.min_seconds < 0:
        parser.error("--min-seconds must be a finite non-negative number")
    try:
        report = compare(args.base, args.head, args.top, args.min_seconds)
    except (OSError, ValueError) as error:
        # A missing or malformed artifact is an input error, not a finding.
        print(f"timing.py: not a complete timing artifact: {error}", file=sys.stderr)
        return 2
    print(report, end="")
    return 0


if __name__ == "__main__":
    sys.exit(main())
