"""実機に接続せず回収コピーに相当する一時ファイルだけで検証する。"""

import csv
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from ..soak_report.test_sources import (cleared_detail, entered_detail, make_historian, make_hub,
                                        make_tstore)


class ReportTest(unittest.TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.meta = dict(start_ms=0, end_ms=86410005, elapsed_ms=86410005, duration_seconds=86410,
                         interval_seconds=60, status="completed", clock_changed=False,
                         hub_service="Hub", chrono_service="Chrono")
        self.rows = []
        for t in [*range(0, 86410000, 60000), 86410005]:
            for role in ("hub", "chrono"):
                self.rows.append(dict(epoch_ms=t, elapsed_ms=t, role=role, service=role.title(),
                                      state="Running", pid=12, started_ms=-1000, stopped=0,
                                      restarted=0, cpu_pct=2.5 if t else "", working_set_bytes=2**20,
                                      private_bytes=2**19, handles=60, free_bytes=2**30, data_bytes=t,
                                      error=""))
        self.meta["samples"] = len(self.rows) // 2
        for role, start, make in [("hub", 1000, make_hub), ("chrono", 1500, make_historian)]:
            folder = self.folder / role
            (folder / "data").mkdir(parents=True)
            make_tstore(folder / "data" / "19700101-001.sqlite3",
                        [(start - 1, 0, 0), (start + 50, 1, 2), (start + 2150, 3, 4)])
            make(folder / "events.sqlite3", [(start, "conn:1", "plc_disconnected"),
                                            (start + 300, "conn:1", "plc_reconnected")])

    def cli(self, seconds=86400, expected=0, estimated=False):
        (self.folder / "measurement.json").write_text(json.dumps(self.meta), encoding="utf-8-sig")
        with (self.folder / "resources.csv").open("w", encoding="utf-8-sig", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=list(self.rows[0]))
            writer.writeheader()
            writer.writerows(self.rows)
        proc = subprocess.run(
            [sys.executable, "-X", "utf8", "-B", "-m", "scripts.kt_soak.report", self.folder,
             "--hub-group", "grp:1", "--chrono-group", "grp:1", "--hub-start-ms", "1000",
             "--chrono-start-ms", "1500", "--late-ms", "100", "--duration-secs", str(seconds),
             *(["--estimated-starts"] if estimated else [])],
            cwd=Path(__file__).resolve().parents[2], encoding="utf-8", capture_output=True,
        )
        self.assertEqual(proc.returncode, expected, proc.stderr)
        self.assertNotIn("SECRET", proc.stdout + proc.stderr)
        if expected:
            self.assertEqual(proc.stdout, "")
        return proc.stdout

    def test_distinct_origins_and_recovery(self):
        result = self.cli()
        for text in ("[1000, 86401000)", "[1500, 86401500)", "3600.000 | 1.00 | 0.50", "CPU (%)"):
            self.assertIn(text, result)
        for text in ("行の無い枠 | 86398", "再接続回数 | 1", "遅延枠数 | 1"):
            self.assertEqual(result.count(text), 2)
        self.assertNotIn("短縮集計", result)
        self.assertNotIn("秒より短い", result)
        self.assertEqual(result.count("遅れが始まった回数 | 0"), 2)

    def test_lateness_is_counted_per_product_or_unmeasured(self):
        (self.folder / "hub" / "events.sqlite3").unlink()
        make_hub(self.folder / "hub" / "events.sqlite3", [
            (2000, "conn:1", "collection_late_entered", entered_detail("grp:1", 600)),
            (64000, "conn:1", "collection_late_cleared", cleared_detail("grp:1", 1, 600, 0)),
            (70000, "conn:1", "collection_late_entered", entered_detail("grp:1", 700))])
        (self.folder / "chrono" / "events.sqlite3").unlink()
        _, hub, chrono = self.cli().split("の収集・接続")
        for text in ("遅れが始まった回数 | 2", "最長の継続時間 (ms) | 62000", "未復帰 70000"):
            self.assertIn(text, hub)
        self.assertIn("### 収集の遅れ\n\n未測定", chrono)
        self.assertNotIn("遅れが始まった回数", chrono)

    def test_short_aggregation_of_a_longer_plan_is_flagged(self):
        self.meta["duration_seconds"] = 259320
        self.assertIn("監視の予定 259320 秒より短い 86400 秒", self.cli())
        self.assertNotIn("秒より短い", self.cli(259200))

    def test_incomplete_and_restart(self):
        self.rows[2].update(stopped=1, state="Stopped", pid="", started_ms="", error="secret-message")
        for row in self.rows[4::2]:
            row.update(pid=13)
        del self.rows[10]
        self.meta.update(status="interrupted", clock_changed=True)
        (self.folder / "chrono" / "events.sqlite3").unlink()
        result = self.cli(3)
        for text in ("短縮集計", "不完全", "停止・非稼働 1 点", "再起動検知 1 点",
                     "時計変更", "監視に欠け", "接続イベントが未測定", "最大間隔 120000"):
            self.assertIn(text, result)
        self.assertNotIn("secret-message", result)

    def test_estimated_origins_are_labeled_in_summary(self):
        summary = self.cli(estimated=True).split("## 資源監視")[0]
        self.assertIn("周期枠と遅延は参考値", summary)
        self.assertIn("D10001 は未測定", summary)

    def test_out_of_range_is_not_silently_truncated(self):
        result = self.cli(86409)
        self.assertIn("ChronoGazer の集計期間", result)
        self.assertEqual(result.count("行の無い枠"), 1)

    def test_reject_swapped_events_database(self):
        events = self.folder / "hub" / "events.sqlite3"
        events.unlink()
        make_historian(events, [])
        self.cli(expected=2)
