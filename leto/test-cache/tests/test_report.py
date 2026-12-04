import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("test_cache_report", ROOT / "report.py")
report = importlib.util.module_from_spec(spec)
spec.loader.exec_module(report)


class ReportTest(unittest.TestCase):
    def test_stage_one_counts_and_gate_summary(self):
        base = {"project": "toy", "worktree": "/toy", "binary_id": "toy", "run_id": "gate-id"}
        rows = [
            {**base, "test": test, "time_ns": time, "outcome": {"exit": exit_code},
             "cache": {"mode": "gate", "action": action, "verification": verification,
                       "quarantined": quarantined}}
            for time, test, exit_code, action, verification, quarantined in [
                (1, "replayed", 0, "replayed", None, False),
                (2, "verified", 0, "verified", "matched", False),
                (3, "stored", 0, "stored", None, False),
                (4, "bad", 125, "quarantined", "mismatch", True),
                (5, "bad", 125, "quarantined", None, True),
                (6, "cancelled", 15, "miss", "cancelled", False),
            ]
        ]
        stage = report.aggregate(map(report.slim, rows), 0, 7)["stage1"]
        run, = stage["runs"]
        self.assertEqual(report.gate_summary(run),
                         "3 passed (1 replayed, 1 verified by rerun), 1 verification mismatch")
        self.assertEqual(run["cancelled"], 1)
        self.assertEqual(run["quarantined_runs"], 2)
        self.assertEqual([row["test"] for row in stage["quarantine"]], ["bad"])
        with tempfile.TemporaryDirectory() as temp:
            store = Path(temp)
            (store / "runs").mkdir()
            log = store / "runs/2026-11-19.jsonl"
            log.write_text("".join(json.dumps(row) + "\n" for row in rows))
            result = subprocess.run(
                [sys.executable, str(ROOT / "report.py"), "--week", "2026-W47",
                 "--store", str(store), "--gate-summary", "--run-id", "gate-id"],
                check=False, capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 1)
            self.assertEqual(result.stdout.strip(), report.gate_summary(run))

    def test_active_summary_and_weekly_report(self):
        rows = [
            {
                "project": "markets-rs", "worktree": "/wt", "binary_id": "backtest",
                "run_id": "active-1", "test": f"t{i}", "time_ns": 100 + i,
                "duration_ns": 1_000_000, "setup_ns": 100_000,
                "outcome": {"exit": 0},
                "cache": {"mode": "active", "action": action, "verification": ver, "quarantined": False},
            }
            for i, (action, ver) in enumerate([
                ("stored", None),
                ("replayed", None),
                ("verified", "matched"),
                ("impure", None),
            ])
        ]
        benchmark = {
            "gate_budget_reference_s": 235,
            "runs": [
                {"mode": "plain", "wall_s": 100, "pair": 1},
                {"mode": "active", "wall_s": 40, "pair": 1},
            ],
        }
        result = report.aggregate(map(report.slim, rows), 0, 1_000, benchmark)
        self.assertEqual(result["stage1"]["totals"]["passed"], 4)
        self.assertEqual(result["stage1"]["totals"]["replayed"], 1)
        self.assertEqual(result["stage1"]["totals"]["verified"], 1)
        self.assertEqual(result["stage1"]["totals"]["stored"], 1)
        self.assertEqual(result["stage1"]["totals"]["impure"], 1)
        self.assertEqual(result["benchmark"]["modes"]["active"]["added_wall_s"], -60)
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            report.write_report(output, "2026-W49", result)
            self.assertEqual((output / "latest.json").readlink(), Path("2026-W49.json"))
            self.assertIn("markets-rs", (output / "latest.md").read_text())


if __name__ == "__main__":
    unittest.main()
