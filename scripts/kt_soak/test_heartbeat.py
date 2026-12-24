"""日別ファイルの境界を含め、製品ごとに D10001 の実測だけを数える。"""

from contextlib import closing
from pathlib import Path
import sqlite3
import tempfile
import unittest

from ..soak_report.test_sources import make_tstore
from .heartbeat import summarize


class HeartbeatTest(unittest.TestCase):
    def setUp(self):
        self.data = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def store(self, seq, rows, column="c2"):
        path = self.data / f"19700101-{seq:03d}.sqlite3"
        make_tstore(path, rows)
        with closing(sqlite3.connect(path)) as db, db:
            db.execute("CREATE TABLE tstore_columns(group_key TEXT, column_name TEXT, tag_name TEXT)")
            db.execute("INSERT INTO tstore_columns VALUES ('grp:1', ?, 'D10001')", (column,))
            db.execute("INSERT INTO tstore_columns VALUES ('grp:2', 'c1', 'D10001')")

    def test_rollover_and_column_change(self):
        self.store(1, [(99, 0, 1), (100, 5, 65535), (1100, 5, 0)])
        self.store(2, [(2101, 0, 3), (3100, 0, 4), (4100, 4, 5)], "c1")
        self.assertEqual(summarize(self.data, "grp:1", 100, 4100), (1, 2000))

    def test_null_and_missing_slot_break_continuity(self):
        self.store(1, [(0, 0, 8), (1000, 0, None), (2000, 1, 8), (4000, 1, 9), (5000, 2, 9)])
        self.assertEqual(summarize(self.data, "grp:1", 0, 6000), (0, 1000))

    def test_null_or_missing_column_is_unmeasured(self):
        self.store(1, [(0, 1, None), (1000, 2, None)])
        self.assertIsNone(summarize(self.data, "grp:1", 0, 6000))
        make_tstore(self.data / "19700101-002.sqlite3", [(2000, 1, 2), (3000, 2, 3)])
        self.assertIsNone(summarize(self.data, "grp:1", 0, 6000))
