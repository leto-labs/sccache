#!/usr/bin/env python3
"""Summarize active, gate, and replay test-cache JSONL logs."""

import argparse
from collections import Counter, defaultdict
from datetime import date, datetime, timedelta, timezone
import json
import os
from pathlib import Path
from statistics import median
import sys
import tempfile


NS = 1_000_000_000
ACTIONS = ("replayed", "verified", "stored", "impure", "miss", "quarantined", "bypassed", "unavailable")


def identity(row):
    return row["project"], row["binary_id"], row["test"]


def measurements(data):
    if not data:
        return None
    modes = {}
    for run in data["runs"]:
        modes.setdefault(run["mode"], {"runs": []})["runs"].append(run)
    for mode in modes.values():
        mode["median_wall_s"] = median(row["wall_s"] for row in mode["runs"])
    if "plain" in modes:
        baseline = modes["plain"]
        by_pair = {run["pair"]: run["wall_s"] for run in baseline["runs"] if "pair" in run}
        for mode in modes.values():
            paired = [
                run["wall_s"] - by_pair[run["pair"]] for run in mode["runs"]
                if "pair" in run and run["pair"] in by_pair
            ]
            mode["paired_deltas_s"] = [round(delta, 4) for delta in paired]
            delta = (
                median(paired) if len(paired) == len(mode["runs"])
                else mode["median_wall_s"] - baseline["median_wall_s"]
            )
            mode["added_wall_s"] = round(delta, 4)
            mode["added_percent_of_gate"] = round(100 * delta / data["gate_budget_reference_s"], 3)
    return {**data, "modes": modes}


def stage_one(rows):
    groups = defaultdict(list)
    projects = defaultdict(Counter)
    quarantines = {}
    for row in rows:
        cache = row.get("cache")
        if not isinstance(cache, dict):
            continue
        groups[(cache["mode"], row["project"], row["worktree"], row["run_id"])].append(row)
        projects[row["project"]]["runs"] += 1
        projects[row["project"]][cache.get("action", "unknown")] += 1
        projects[row["project"]]["duration_ns"] += row.get("duration_ns", 0)
        projects[row["project"]]["setup_ns"] += row.get("setup_ns", 0)
        if cache.get("quarantined"):
            quarantines[identity(row)] = row
    runs = []
    totals = Counter({key: 0 for key in (
        "passed", "replayed", "verified", "stored", "impure",
        "mismatches", "output_mismatches", "cancelled", "quarantined_runs",
    )})
    for (mode, project, worktree, run_id), invocations in groups.items():
        final = {identity(row): row for row in invocations}
        counts = {
            "passed": sum(row["outcome"] == {"exit": 0} for row in final.values()),
            "replayed": sum(row["cache"]["action"] == "replayed" for row in final.values()),
            "stored": sum(row["cache"]["action"] == "stored" for row in final.values()),
            "impure": sum(row["cache"]["action"] == "impure" for row in final.values()),
            "verified": sum(row["cache"].get("verification") == "matched" for row in invocations),
            "mismatches": sum(row["cache"].get("verification") == "mismatch" for row in invocations),
            "output_mismatches": sum(row["cache"].get("verification") == "output_mismatch" for row in invocations),
            "cancelled": sum(row["cache"].get("verification") == "cancelled" for row in invocations),
            "quarantined_runs": sum(bool(row["cache"].get("quarantined")) for row in invocations),
        }
        totals.update(counts)
        runs.append({
            **counts, "mode": mode, "project": project, "worktree": worktree, "run_id": run_id,
            "time_ns": invocations[-1]["time_ns"],
        })
    return {
        "totals": dict(totals),
        "projects": {name: dict(counts) for name, counts in sorted(projects.items())},
        "runs": sorted(runs, key=lambda row: row["time_ns"]),
        "quarantine": [
            {"project": project, "binary_id": binary_id, "test": test, "run_id": row["run_id"],
             "time_ns": row["time_ns"]}
            for (project, binary_id, test), row in sorted(quarantines.items())
        ],
    }


def gate_summary(run):
    summary = (f"{run['passed']:,} passed ({run['replayed']:,} replayed, "
               f"{run['verified']:,} verified by rerun)")
    if run["mismatches"]:
        noun = "mismatch" if run["mismatches"] == 1 else "mismatches"
        summary += f", {run['mismatches']:,} verification {noun}"
    return summary


def aggregate(rows, start, end, benchmark=None):
    rows = sorted(
        (row for row in rows if start <= row["time_ns"] < end and "cache" in row),
        key=lambda row: row["time_ns"],
    )
    stage = stage_one(rows)
    return {
        "stage1": stage,
        "benchmark": measurements(benchmark),
    }


FIELDS = ("time_ns", "key", "binary", "worktree", "run_id", "duration_ns", "setup_ns",
          "outcome", "project", "binary_id", "test", "attempt", "stress", "cache")


def slim(row):
    return {field: row[field] for field in FIELDS if field in row}


def select_logs(directory, kind, first_day, last_day, max_bytes):
    """Day files in [first_day, last_day], newest first, within max_bytes."""
    chosen, budget, truncated = [], max_bytes, False
    directories = (directory,) if isinstance(directory, Path) else directory
    paths = sorted(
        (path for root in directories for path in (root / kind).glob("*.jsonl")),
        key=lambda path: path.name, reverse=True,
    )
    for path in paths:
        if not first_day <= path.stem <= last_day:
            continue
        if budget <= 0:
            truncated = True
            break
        size = path.stat().st_size
        chosen.append((path, min(size, budget)))
        truncated = truncated or size > budget
        budget -= size
    return chosen[::-1], truncated


def logs(selected, kind, stats=None):
    errors = 0
    for path, length in selected:
        with path.open("rb") as source:
            size = os.fstat(source.fileno()).st_size
            if length < size:
                source.seek(size - length)
                source.readline()
            for line in source:
                try:
                    yield slim(json.loads(line))
                except ValueError:
                    errors += 1
            if stats is not None:
                stats["bytes_read"] = stats.get("bytes_read", 0) + length
    if errors:
        print(f"Skipped {errors} malformed {kind} records.", file=sys.stderr)


def table_text(value):
    return str(value).replace("\\", "\\\\").replace("|", "\\|").replace("\n", " ")


def markdown(week, report):
    stage = report["stage1"]
    totals = stage["totals"]
    lines = [
        f"# Test cache report · {week}", "",
        gate_summary(totals) + ".",
        f"{totals['stored']:,} stored, {totals['impure']:,} impure, "
        f"{totals['cancelled']:,} cancelled verifications, "
        f"{len(stage['quarantine']):,} test identities encountered in quarantine.", "",
        "| Project | Invocations | Replayed | Verified | Stored | Impure | Quarantined | Bypassed |",
        "|---|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for name, counts in sorted(stage["projects"].items()):
        vals = [counts.get(k, 0) for k in ("runs", "replayed", "verified", "stored", "impure", "quarantined", "bypassed")]
        lines.append(f"| {table_text(name)} | " + " | ".join(f"{v:,}" for v in vals) + " |")
    if stage["quarantine"]:
        lines += ["", "## Quarantine", ""]
        for row in stage["quarantine"][:20]:
            test_name = table_text(row["test"]).replace(chr(96), "")
            lines.append(f"- {table_text(row['project'])} / {table_text(row['binary_id'])} / "
                         f"`{test_name}`.")
    lines += ["", "## Overhead", ""]
    if benchmark := report["benchmark"]:
        reference = benchmark["gate_budget_reference_s"]
        lines += [
            f"Gate budget reference · {reference:g} s. Added wall uses the median paired difference "
            "when every run has a plain control in its pair.", "",
            "| Mode | Wall runs (s) | Median (s) | Added wall (s) | Share of gate |",
            "|---|---|---:|---:|---:|",
        ]
        for mode, result in benchmark["modes"].items():
            values = ", ".join(f"{run['wall_s']:.2f}" for run in result["runs"])
            lines.append(f"| {table_text(mode)} | {values} | {result['median_wall_s']:.2f} | "
                         f"{result['added_wall_s']:+.2f} | {result['added_percent_of_gate']:+.2f}% |")
        if notes := benchmark.get("notes"):
            lines.extend(["", notes])
    else:
        lines.append("Provide paired run timings with `--benchmark` to measure wall overhead.")
    source = report.get("input")
    if source and source["truncated"]:
        lines += ["", f"Input capped at {source['max_bytes'] >> 20} MiB of logs, newest first; "
                      "older records were left out."]
    lines.append("")
    return "\n".join(lines)


def write_report(output, stem, report):
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as temporary:
        temporary = Path(temporary)
        for suffix, content in (
            ("json", json.dumps(report, indent=2, sort_keys=True) + "\n"),
            ("md", markdown(stem, report)),
        ):
            name = f"{stem}.{suffix}"
            (temporary / name).write_text(content, encoding="utf-8")
            (temporary / f"latest.{suffix}").symlink_to(name)
            os.replace(temporary / name, output / name)
            os.replace(temporary / f"latest.{suffix}", output / f"latest.{suffix}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    now = datetime.now(timezone.utc)
    parser.add_argument("--week", default=now.strftime("%G-W%V"), help="UTC ISO week, e.g. 2026-W47")
    parser.add_argument("--store", type=Path, help="read only this store")
    parser.add_argument("--gate-summary", action="store_true", help="print a single run's summary")
    parser.add_argument("--mode", choices=("gate", "active", "replay"), help="filter mode for --gate-summary (default: gate or active)")
    parser.add_argument("--run-id", help="select this nextest run for --gate-summary")
    parser.add_argument("--worktree", type=Path, help="select this worktree for --gate-summary")
    parser.add_argument("--output", type=Path, default=Path.home() / "data/core/test-cache")
    parser.add_argument("--benchmark", type=Path, help="JSON containing gate_budget_reference_s and runs (mode, wall_s)")
    parser.add_argument("--max-bytes", type=int, default=256 << 20,
                        help="read at most this many log bytes, newest first (default 256 MiB)")
    options = parser.parse_args()
    override = options.store or os.environ.get("LETO_TEST_CACHE_DIR")
    stores = (Path(override),) if override else (Path.home() / ".cache/leto-test-results/v1",)
    year, week = options.week.split("-W")
    monday = date.fromisocalendar(int(year), int(week), 1)
    monday = datetime.combine(monday, datetime.min.time(), timezone.utc)
    start = int(monday.timestamp()) * NS
    end = int((monday + timedelta(days=7)).timestamp()) * NS
    benchmark = json.loads(options.benchmark.read_text()) if options.benchmark else None
    first_day = monday.date().isoformat()
    last_day = (monday + timedelta(days=6)).date().isoformat()
    runs, truncated = select_logs(stores, "runs", first_day, last_day, options.max_bytes)
    read = {}
    if options.gate_summary:
        worktree = str(options.worktree.resolve()) if options.worktree else None
        allowed_modes = (options.mode,) if options.mode else ("gate", "active")
        rows = sorted(
            (row for row in logs(runs, "runs", read)
             if row.get("cache", {}).get("mode") in allowed_modes
             and (options.run_id is None or row["run_id"] == options.run_id)
             and (worktree is None or row["worktree"] == worktree)),
            key=lambda row: row["time_ns"],
        )
        summaries = stage_one(rows)["runs"]
        if not summaries:
            parser.exit(1, "No matching run in the test cache event log.\n")
        run = summaries[-1]
        print(gate_summary(run))
        return int(run["mismatches"] > 0)
    report = aggregate(logs(runs, "runs", read), start, end, benchmark)
    report["input"] = {"bytes_read": read.get("bytes_read", 0), "max_bytes": options.max_bytes,
                       "truncated": truncated, "first_file": runs[0][0].name if runs else None}
    report["week"] = options.week
    write_report(options.output, options.week, report)
    print(options.output / f"{options.week}.md")


if __name__ == "__main__":
    sys.exit(main())
