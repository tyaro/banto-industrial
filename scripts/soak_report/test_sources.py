"""実 DB を使わず、読取り対象の列だけを用意する。"""

import sqlite3
import unittest
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory

from .sources import events, samples


def make_tstore(path, rows, group="grp:1", period_ms=1000, table="samples_1"):
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript("""
            CREATE TABLE tstore_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE tstore_groups(group_key TEXT PRIMARY KEY, period_ms INTEGER, table_name TEXT);
            CREATE TABLE samples_1(ptime INTEGER PRIMARY KEY, c1 REAL, c2 REAL);
        """)
        db.executemany("INSERT INTO tstore_meta VALUES (?, ?)",
                       [("format_version", "1"), ("local_date", path.name[:8])])
        db.execute("INSERT INTO tstore_groups VALUES (?, ?, ?)", (group, period_ms, table))
        db.executemany("INSERT INTO samples_1 VALUES (?, ?, ?)", rows)


def make_hub(path, rows):
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("""CREATE TABLE collect_events(
            id INTEGER PRIMARY KEY, ts INTEGER, connection_key TEXT, kind TEXT, detail TEXT
        )""")
        db.executemany("INSERT INTO collect_events VALUES (NULL, ?, ?, ?, 'SECRET')", rows)


def make_historian(path, rows):
    with closing(sqlite3.connect(path)) as db, db:
        db.executescript("""
            PRAGMA user_version=2;
            CREATE TABLE events(
                seq INTEGER PRIMARY KEY, time_ms INTEGER, connection_key TEXT, kind TEXT,
                producer TEXT DEFAULT 'local', category TEXT DEFAULT 'collection',
                voided INTEGER DEFAULT 0, replaces_seq INTEGER, internal_detail TEXT DEFAULT 'SECRET'
            );
            CREATE TABLE event_gaps(
                producer TEXT, first_day TEXT, last_day TEXT, from_ms INTEGER, to_ms INTEGER
            );
        """)
        db.executemany("INSERT INTO events(time_ms,connection_key,kind) VALUES (?, ?, ?)", rows)


class SourcesTest(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        self.file = self.folder / "19700101-001.sqlite3"
        self.db = self.folder / "events.sqlite3"

    def read(self):
        return list(samples(self.folder, "grp:1", 1000, 0, 3000))

    def test_merge_keeps_duplicates_and_detects_null_in_any_column(self):
        make_tstore(self.file, [(-1, 2, 0), (0, 0, 0), (2000, 1, None), (3000, None, None)])
        make_tstore(self.folder / "19700101-002.sqlite3", [(1000, None, 1)])
        make_tstore(self.folder / "19700102-001.sqlite3", [(1000, 2, 1)])
        make_tstore(self.folder / "19691231-001.sqlite3", [(-1, 2, 2)], period_ms=500)
        for name in ("19700101.sqlite3", "19700101-01.sqlite3", "19700132-001.sqlite3",
                     "19700103-001.sqlite3", "hub.sqlite3"):
            (self.folder / name).write_bytes(b"not a database")
        rows = self.read()
        self.assertEqual([t for t, _ in rows], [0, 1000, 1000, 2000])
        self.assertCountEqual(rows, [(0, False), (1000, True), (1000, False), (2000, True)])

    def test_empty_requires_known_group_and_period(self):
        with self.assertRaises(ValueError):
            self.read()
        make_tstore(self.file, [], group="grp:2")
        with self.assertRaises(ValueError):
            self.read()
        make_tstore(self.folder / "19700101-002.sqlite3", [], period_ms=500)
        with self.assertRaises(ValueError):
            self.read()
        make_tstore(self.folder / "19700101-003.sqlite3", [])
        self.assertEqual(self.read(), [])
        make_tstore(self.folder / "19700101-004.sqlite3", [(1000, 2, 3)], period_ms=500)
        with self.assertRaises(ValueError):
            self.read()

    def test_wrong_format_date_or_table(self):
        for sql in (
            "UPDATE tstore_meta SET value='2' WHERE key='format_version'",
            "UPDATE tstore_meta SET value='19700102' WHERE key='local_date'",
            "UPDATE tstore_groups SET table_name='samples_1 WHERE 0 --'",
            "UPDATE tstore_groups SET table_name='samples_0'",
        ):
            with self.subTest(sql=sql):
                make_tstore(self.file, [])
                with closing(sqlite3.connect(self.file)) as db, db:
                    db.execute(sql)
                with self.assertRaises(ValueError):
                    self.read()
                self.file.unlink()

    def test_no_database_or_sidecar_created(self):
        with self.assertRaises(sqlite3.Error):
            events(self.db, 0, 1)
        self.assertFalse(self.db.exists())
        make_hub(self.db, [])
        with closing(sqlite3.connect(self.db)) as db:
            db.execute("PRAGMA journal_mode=WAL")
        original = self.db.read_bytes()
        self.assertEqual(events(self.db, 0, 1), ("hub", [], [], False))
        self.assertEqual(list(self.folder.iterdir()), [self.db])
        self.assertEqual(self.db.read_bytes(), original)
        for suffix in ("-wal", "-journal"):
            sidecar = self.folder / (self.db.name + suffix)
            sidecar.write_bytes(b"pending")
            with self.assertRaises(ValueError):
                events(self.db, 0, 1)
            sidecar.unlink()

    def test_event_order_boundaries_and_warnings(self):
        expected = [(0, "conn:2", "plc_disconnected"), (4, "conn:2", "plc_reconnected")]
        for make, source in ((make_hub, "hub"), (make_historian, "chronogazer")):
            make(self.db, [
                expected[1], (-1, "conn:1", "plc_disconnected"), expected[0],
                (5, "conn:1", "plc_reconnected"), (1, None, "collection_started"),
                (2, None, "collection_stopped"), (3, None, "clock_regression_entered"),
                (4, "conn:1", "collection_late_entered"), (4, None, "SECRET"),
            ])
            kind, rows, warnings, has_gaps = events(self.db, 0, 5)
            self.assertFalse(has_gaps)
            self.assertEqual(kind, source)
            self.assertEqual(rows, [
                expected[0], (1, None, "collection_started"),
                (2, None, "collection_stopped"), expected[1],
                (4, "conn:1", "collection_late_entered"),
            ])
            self.assertEqual(len(warnings), 4)
            self.assertNotIn("SECRET", repr(warnings))
            self.db.unlink()

    def test_historian_excludes_other_sources_and_replaced_or_voided_events(self):
        make_historian(self.db, [(i, "conn:1", "plc_disconnected") for i in range(1, 6)])
        with closing(sqlite3.connect(self.db)) as db, db:
            db.executescript("""
                UPDATE events SET producer='external' WHERE seq=1;
                UPDATE events SET category='alarm' WHERE seq=2;
                UPDATE events SET voided=1 WHERE seq=3;
                UPDATE events SET replaces_seq=4 WHERE seq=5;
                INSERT INTO event_gaps VALUES ('external', '19700101', '19700101', 1, 2);
                INSERT INTO event_gaps VALUES ('local', '19700101', '19700101', 6, 7);
            """)
        self.assertEqual(events(self.db, 0, 6), (
            "chronogazer", [(5, "conn:1", "plc_disconnected")], [], False,
        ))
        self.assertTrue(events(self.db, 7, 8)[2])
        with closing(sqlite3.connect(self.db)) as db, db:
            db.execute("INSERT INTO event_gaps VALUES ('local', '19700101', '19700101', NULL, NULL)")
        self.assertTrue(events(self.db, 0, 6)[2])

    def test_bad_key_not_exposed(self):
        make_hub(self.db, [(0, "SECRET", "plc_disconnected")])
        with self.assertRaises(ValueError) as caught:
            events(self.db, 0, 1)
        self.assertNotIn("SECRET", str(caught.exception))
