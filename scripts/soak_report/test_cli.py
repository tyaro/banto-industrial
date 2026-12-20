"""実 SQLite と python -m の入出力を通した集計試験。"""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from .test_sources import make_historian, make_hub, make_tstore


START = 1_797_724_800_000  # 2026-12-20 00:00 UTC


class CliTest(unittest.TestCase):
    def setUp(self):
        self.data = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.events = self.data / "events.sqlite3"
        make_tstore(self.data / "20261220-001.sqlite3", [
            (START, 1, 2),
            (START + 10, None, 2),
            (START + 3200, 1, 2),
            (START + 4000, 1, 2),  # 集計終了時刻は含まない
        ])

    def cli(self, *options, expected=0):
        proc = subprocess.run(
            [sys.executable, "-X", "utf8", "-B", "-m", "scripts.soak_report",
             "--data", self.data, "--start-ms", str(START), "--end-ms", str(START + 4000),
             "--group", "grp:1=1000", "--late-ms", "100", *options],
            cwd=Path(__file__).resolve().parents[2], capture_output=True, encoding="utf-8",
        )
        self.assertEqual(proc.returncode, expected, proc.stderr)
        self.assertNotIn("Traceback", proc.stderr)
        self.assertNotIn("SECRET", proc.stdout + proc.stderr)
        if expected:
            self.assertEqual(proc.stdout, "")
        return proc

    def test_hub_json_keeps_missing_and_extra_separate(self):
        make_hub(self.events, [
            (START + 1000, "conn:1", "plc_disconnected"),
            (START + 2100, "conn:1", "plc_reconnected"),
            (START + 4000, "conn:1", "plc_disconnected"),
        ])
        proc = self.cli("--events", self.events, "--format", "json",
                        "--exclude", f"{START + 1000}:{START + 2000}")
        result = json.loads(proc.stdout)
        self.assertEqual(result["event_source"], "hub")
        self.assertEqual(result["exclusions"], [[START + 1000, START + 2000]])
        group = result["groups"]["grp:1"]
        for key, value in {
            "period_ms": 1000, "slots": 4, "rows": 3, "missing": 2, "extra_rows": 1,
            "missing_after": 1, "longest_missing_after_start_ms": START + 2000,
            "null_rows_after": 1, "late_slots": 1, "max_delay_ms": 200,
        }.items():
            self.assertEqual(group[key], value, key)
        events = result["connections"]["conn:1"]
        self.assertEqual(events["disconnects"], 1)
        self.assertEqual(events["unplanned_disconnects"], 0)
        self.assertEqual(events["max_recovery_ms"], 100)

    def test_historian_markdown(self):
        make_historian(self.events, [
            (START, None, "collection_started"),
            (START + 100, "conn:2", "plc_disconnected"),
        ])
        output = self.cli("--events", self.events).stdout
        for text in ("chronogazer", "grp:1", "行の無い枠 | 2", "収集開始", "conn:2",
                     "意図しない切断回数 | 1", str(START + 100), "p95", "p99"):
            self.assertIn(text, output)

    def test_unmeasured_events_and_no_remaining_slots(self):
        self.assertIn("未測定", self.cli().stdout)
        output = self.cli("--format", "json", "--exclude", f"{START}:{START + 4000}").stdout
        result = json.loads(output)
        self.assertIsNone(result["connections"])
        self.assertIsNone(result["event_source"])
        self.assertIsNone(result["groups"]["grp:1"]["missing_pct_after"])

    def test_multiple_periods_and_sorted_exclusions(self):
        make_tstore(self.data / "20261220-002.sqlite3", [(START, 1, 2)],
                    group="grp:2", period_ms=2000)
        make_hub(self.events, [])
        output = self.cli("--format", "json", "--events", self.events, "--group", "grp:2=2000",
                          "--exclude", f"{START + 3000}:{START + 4000}",
                          "--exclude", f"{START}:{START + 1000}").stdout
        result = json.loads(output)
        self.assertEqual(result["exclusions"][0], [START, START + 1000])
        self.assertEqual(result["groups"]["grp:1"]["excluded_slots"], 2)
        self.assertEqual(result["groups"]["grp:2"]["excluded_slots"], 0)
        self.assertEqual(result["connections"], {})

    def test_invalid_inputs_leave_stdout_empty(self):
        for options in [
            ("--group", "grp:1=1000"),
            ("--group", "grp:2=3000"),
            ("--group", "grp:0=0"),
            ("--exclude", f"{START - 1}:{START}"),
            ("--exclude", f"{START}:{START + 2}", "--exclude", f"{START + 1}:{START + 3}"),
            ("--events", self.events),
        ]:
            with self.subTest(options=options):
                self.cli(*options, expected=2)
        self.assertFalse(self.events.exists())

    def test_bad_database_value_is_not_printed(self):
        make_hub(self.events, [(START, "private-detail", "plc_disconnected")])
        proc = self.cli("--events", self.events, expected=2)
        self.assertNotIn("private-detail", proc.stderr)
