"""合成した回収用ファイルで暖機からの参考起点を検証する。"""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from ..soak_report.test_sources import make_tstore


def warm(offset=0):
    return [(offset + i * 1000, 1, 2) for i in range(60)]


class InspectRunTest(unittest.TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.hub = self.folder / "hub/data"
        self.chrono = self.folder / "chrono/data"
        self.hub.mkdir(parents=True)
        self.chrono.mkdir(parents=True)
        meta = {"start_ms": 60000, "end_ms": 86460500, "duration_seconds": 86401}
        (self.folder / "measurement.json").write_text(json.dumps(meta), encoding="utf-8-sig")

    def inspect(self, expected, *options):
        proc = subprocess.run(
            [sys.executable, "-X", "utf8", "-B", "-m", "scripts.kt_soak.inspect_run", self.folder, *options],
            cwd=Path(__file__).resolve().parents[2], capture_output=True, encoding="utf-8",
        )
        self.assertEqual(proc.returncode, expected, proc.stderr + proc.stdout)
        self.assertNotIn("SECRET", proc.stdout + proc.stderr)
        return proc.stdout

    def test_independent_origins_across_files_ignore_missing_during_measurement(self):
        rows = warm()
        rows[10] = (10014, 1, 2)
        make_tstore(self.hub / "19700101-001.sqlite3", [(-1, 0, 0)] + rows[:30])
        make_tstore(self.hub / "19700101-002.sqlite3", rows[30:] + [(69012, 1, 1)])
        make_tstore(self.chrono / "19700101-001.sqlite3",
                    warm(750) + [(60000, None, 0)], group="grp:3")
        output = self.inspect(0)
        self.assertIn("--hub-group grp:1 --hub-start-ms 60000", output)
        self.assertIn("--chrono-group grp:3 --chrono-start-ms 60750", output)
        self.assertEqual(output.count("暖機 60 行"), 2)
        self.assertIn("最大ずれ（位相幅）14 ms", output)
        self.assertIn("遅延や枠境界の判定は参考値", output)
        self.assertEqual(output.count("24 時間分の監視期間を確認できません"), 1)

    def test_duration_changes_the_required_monitoring_period(self):
        make_tstore(self.hub / "19700101-001.sqlite3", warm())
        make_tstore(self.chrono / "19700101-001.sqlite3", warm())
        self.assertNotIn("監視期間を確認できません", self.inspect(0))
        self.assertEqual(self.inspect(0, "--duration-secs", "259200")
                         .count("この起点から 72 時間分の監視期間を確認できません"), 2)
        meta = {"start_ms": 60000, "end_ms": 259380000, "duration_seconds": 259320}
        (self.folder / "measurement.json").write_text(json.dumps(meta), encoding="utf-8")
        self.assertNotIn("監視期間を確認できません",
                         self.inspect(0, "--duration-secs", "259200"))
        self.inspect(2, "--duration-secs", "0")

    def test_late_first_sample_does_not_shift_the_origin(self):
        make_tstore(self.hub / "19700101-001.sqlite3", [(10, 1, 2)] + warm()[1:])
        make_tstore(self.chrono / "19700101-001.sqlite3", warm(20))
        output = self.inspect(0)
        self.assertIn("--hub-start-ms 60000", output)
        self.assertIn("最大ずれ（位相幅）10 ms", output)
        self.assertIn("--chrono-start-ms 60020", output)

    def test_insufficient_and_missing_plus_duplicate_are_not_usable(self):
        make_tstore(self.hub / "19700101-001.sqlite3", warm()[1:] + [(60000, 1, 1)])
        make_tstore(self.chrono / "19700101-001.sqlite3", warm()[:10] + warm()[11:])
        make_tstore(self.chrono / "19700101-002.sqlite3", [(15000, 1, 2)])
        output = self.inspect(2)
        self.assertIn("暖機 59 行", output)
        self.assertIn("最大ずれ（位相幅）1000 ms", output)
        self.assertNotIn("-start-ms", output)

    def test_multiple_groups_wrong_period_and_null(self):
        make_tstore(self.hub / "19700101-001.sqlite3", warm())
        make_tstore(self.hub / "19700101-002.sqlite3", warm(), group="grp:9", period_ms=500)
        make_tstore(self.chrono / "19700101-001.sqlite3", [(0, None, 1)] + warm()[1:])
        output = self.inspect(2)
        self.assertIn("複数", output)
        self.assertIn("grp:9、周期 500 ms", output)
        self.assertIn("NULL を含む行 1 件", output)
        self.assertNotIn("-start-ms", output)

    def test_unknown_group_does_not_leak(self):
        make_tstore(self.hub / "19700101-001.sqlite3", [], group="SECRET")
        self.assertEqual(self.inspect(2), "")
