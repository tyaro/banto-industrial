"""実 SQLite と python -m の入出力を通した集計試験。"""

import json
from contextlib import closing
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

from .test_sources import (ENTERED, TWO_GROUPS, entered_detail, cleared_detail, CLEARED,
                           dropped, make_historian, make_hub, make_tstore)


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
        self.assertEqual(result["connection_status"], "observed")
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
        self.assertEqual(result["connection_status"], "unmeasured")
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
        self.assertEqual(result["connection_status"], "observed")

    def test_restart_keeps_previous_disconnect_unconfirmed(self):
        make_hub(self.events, [
            (START, "conn:1", "plc_disconnected"),
            (START + 1000, None, "collection_stopped"),
            (START + 2000, None, "collection_started"),
            (START + 2500, "conn:1", "plc_connected"),
            (START + 3000, "conn:1", "plc_disconnected"),
            (START + 3400, "conn:1", "plc_reconnected"),
        ])
        output = self.cli("--events", self.events, "--format", "json").stdout
        stats = json.loads(output)["connections"]["conn:1"]
        self.assertEqual(stats["unconfirmed_since_ms"], [START])
        self.assertEqual(stats["max_outage_ms"], 400)
        self.assertEqual(stats["repeated_disconnects"], 0)
        self.assertEqual(stats["reconnects"], 1)
        self.assertIn(f"復帰未確認の切断開始 (UTC epoch ms) | {START}",
                      self.cli("--events", self.events).stdout)

    def test_new_connection_task_separates_only_its_own_outages(self):
        for make in (make_hub, make_historian):
            with self.subTest(source=make.__name__):
                path = self.data / f"{make.__name__}.sqlite3"
                make(path, [
                    (START + 1000, "conn:1", "plc_disconnected"),
                    (START + 1200, "conn:2", "plc_disconnected"),
                    (START + 2000, "conn:1", "plc_connected"),
                    (START + 2200, "conn:3", "plc_connected"),
                    (START + 2500, "conn:2", "plc_reconnected"),
                    (START + 3000, "conn:1", "plc_disconnected"),
                    (START + 3400, "conn:1", "plc_reconnected"),
                ])
                output = self.cli("--events", path, "--format", "json",
                                  "--exclude", f"{START + 1000}:{START + 2000}").stdout
                stats = json.loads(output)["connections"]
                self.assertNotIn("conn:3", stats)
                first = stats["conn:1"]
                self.assertEqual(first["unconfirmed_since_ms"], [START + 1000])
                self.assertEqual(first["max_outage_ms"], 400)
                self.assertEqual(first["repeated_disconnects"], 0)
                self.assertEqual(first["reconnects"], 1)
                self.assertIsNone(first["max_recovery_ms"])
                self.assertEqual(stats["conn:2"]["unconfirmed_since_ms"], [])
                self.assertEqual(stats["conn:2"]["max_outage_ms"], 1300)
                self.assertEqual(stats["conn:2"]["max_recovery_ms"], 500)

    def test_historian_gap_marks_empty_and_nonempty_connection_summaries_incomplete(self):
        for rows in ([], [(START + 100, "conn:1", "plc_disconnected")]):
            with self.subTest(rows=rows):
                make_historian(self.events, rows)
                with closing(sqlite3.connect(self.events)) as db, db:
                    db.execute("INSERT INTO event_gaps VALUES ('local','20261220','20261220',?,?)",
                               (START - 1, START))
                output = self.cli("--events", self.events).stdout
                self.assertIn("不完全", output.split("## 接続イベント")[1].split("## 注意")[0])
                self.assertNotIn("期間内の切断・再接続記録なし", output)
                data = json.loads(self.cli("--events", self.events, "--format", "json").stdout)
                self.assertEqual(data["connection_status"], "incomplete")
                self.assertEqual(len(data["connections"]), len(rows))
                self.events.unlink()

    def test_two_groups_on_one_connection_in_both_products(self):
        for make in (make_hub, make_historian):
            with self.subTest(source=make.__name__):
                path = self.data / f"{make.__name__}.sqlite3"
                make(path, [(START + ts, *rest) for ts, *rest in TWO_GROUPS])
                data = json.loads(self.cli("--events", path, "--format", "json").stdout)
                late = data["lateness"]
                self.assertEqual(late["max_duration_ms"], 200)
                self.assertEqual(late["unclosed_since_ms"], [])
                self.assertEqual((late["max_late_ms"], late["over_count"], late["skipped"]),
                                 (900, 6, 4))
                output = self.cli("--events", path).stdout
                self.assertIn("最大の遅れ (ms) | 900", output)
                self.assertIn("最大の遅れのうち起きるのが遅れた分 (ms) | 850", output)
                self.assertIn("最大の遅れのときの見張りの遅れ PC (ms) | 840", output)
                self.assertNotIn("未測定", output.split("## 収集の遅れ", 1)[1])

    def test_an_unmeasured_pc_watch_is_shown_as_such_not_as_zero(self):
        why = (600, 90, 10, None, 31)
        make_historian(self.events, [
            (START + 100, "conn:1", ENTERED, entered_detail("grp:1", 700, why)),
            (START + 200, "conn:1", CLEARED, cleared_detail("grp:1", 1, 700, 0, why=why)),
        ])
        data = json.loads(self.cli("--events", self.events, "--format", "json").stdout)
        self.assertIsNone(data["lateness"]["max_late_breakdown"]["pc_stall_ms"])
        self.assertIn("最大の遅れのときの見張りの遅れ PC (ms) | 測れず",
                      self.cli("--events", self.events).stdout)

    def test_gap_before_the_window_makes_lateness_incomplete(self):
        make_historian(self.events, [
            (START - 100, "conn:1", ENTERED, entered_detail("grp:1", 600)),
            (START + 1100, "conn:1", ENTERED, entered_detail("grp:1", 600)),
            (START + 1200, "conn:1", CLEARED, cleared_detail("grp:1", 1, 700, 0)),
        ])
        with closing(sqlite3.connect(self.events)) as db, db:
            db.execute("INSERT INTO event_gaps VALUES ('local','20261219','20261219',?,?)",
                       (START - 80, START - 70))
        data = json.loads(self.cli("--events", self.events, "--format", "json").stdout)
        self.assertEqual(data["connection_status"], "observed")
        self.assertIsNone(data["lateness"]["max_duration_ms"])
        self.assertIsNone(data["lateness"]["unclosed_since_ms"])
        self.assertEqual(data["lateness"]["entered"], 1)
        section = self.cli("--events", self.events).stdout.split("## 収集の遅れ", 1)[1]
        self.assertIn("不完全", section)
        self.assertIn("最長の継続時間 (ms) | 未測定", section)

    def test_saving_until_the_stop_after_the_window(self):
        run = [(START - 100, None, "collection_started"), (START + 9000, None, "collection_stopped")]
        for name, rows, status, text in (
            ("ok", run, "confirmed", "**確認済み: 捨てた行 0**"),
            ("lost", [*run, *dropped(START + 8000, 7)], "failed", "**不合格の扱い: 捨てた行 7（"),
            ("open", run[:1], "unconfirmed", "**未確認: "),
        ):
            with self.subTest(name=name):
                path = self.data / f"{name}.sqlite3"
                make_hub(path, rows)
                data = json.loads(self.cli("--events", path, "--format", "json").stdout)
                self.assertEqual(data["save_until_stop"]["status"], status)
                # 期間の外の出来事は、期間内の注意には出ない。
                self.assertFalse([w for w in data["warnings"] if w.startswith("期間中に")])
                self.assertEqual(len(data["warnings"]), status != "confirmed")
                section = self.cli("--events", path).stdout.split("## 停止までの保存", 1)[1]
                self.assertIn(text, section)
        self.assertIsNone(json.loads(self.cli("--format", "json").stdout)["save_until_stop"])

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
