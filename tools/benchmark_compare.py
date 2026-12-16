"""Compare two larp-amd benchmark/results.csv files.

On each side, rows for the same route are reduced by the median of the last
--runs rows (default 3). Missing columns from older result files are skipped.

usage:
  python tools/benchmark_compare.py --baseline before/results.csv --candidate after/results.csv
  python tools/benchmark_compare.py --baseline before/results.csv --candidate after/results.csv --route 1
"""

from __future__ import annotations

import argparse
import csv
import statistics
from pathlib import Path


METRICS = [
    "average_fps",
    "low_1_fps",
    "low_01_fps",
    "median_ms",
    "p99_ms",
    "max_ms",
    "slow_50",
    "slow_100",
    "frames",
    "seconds",
]


def rows(path: Path):
    with path.open(newline="", encoding="utf-8-sig") as stream:
        reader = csv.DictReader(stream)
        if not reader.fieldnames or "route" not in reader.fieldnames:
            raise SystemExit(f"{path}: not a benchmark results.csv (missing route column)")
        for raw in reader:
            row = {k: (v or "").strip() for k, v in raw.items() if k is not None}
            if row.get("route"):
                yield row


def select(path: Path, route: str | None, runs: int):
    selected = [r for r in rows(path) if route is None or r["route"] == route]
    if not selected:
        raise SystemExit(f"{path}: no benchmark row for route {route!r}")
    # results.csv is append-only, so the last runs are the end of the file.
    return selected[-runs:], selected[-1]["route"]


def median(rows_, metric: str):
    values = []
    for row in rows_:
        raw = row.get(metric, "")
        if raw == "":
            continue
        try:
            values.append(float(raw))
        except ValueError:
            continue
    return statistics.median(values) if values else None


def compare(baseline_path, candidate_path, route, runs):
    base_rows, base_route = select(baseline_path, route, runs)
    cand_rows, cand_route = select(candidate_path, route, runs)
    if base_route != cand_route and route is None:
        raise SystemExit(
            f"routes differ ({base_route} vs {cand_route}); pass --route explicitly or compare matching files"
        )
    print(f"baseline : {baseline_path} ({len(base_rows)} run(s), route {base_route})")
    print(f"candidate: {candidate_path} ({len(cand_rows)} run(s), route {cand_route})")
    print()
    print(f"{'metric':<16} {'baseline':>12} {'candidate':>12} {'delta':>12} {'delta %':>10}")
    print("-" * 68)
    for metric in METRICS:
        before = median(base_rows, metric)
        after = median(cand_rows, metric)
        if before is None or after is None:
            continue
        delta = after - before
        pct = f"{(delta / before * 100.0):>+9.2f}%" if before else f"{'n/a':>10}"
        print(f"{metric:<16} {before:>12.3f} {after:>12.3f} {delta:>+12.3f} {pct}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    parser.add_argument("--route", default=None, help="route column value: 'all' or a route number")
    parser.add_argument("--runs", type=int, default=3, help="number of trailing runs to median (default 3)")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be >= 1")
    compare(args.baseline, args.candidate, args.route, args.runs)


if __name__ == "__main__":
    main()
