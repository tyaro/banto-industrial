"""実 DB を使わず、読取り対象の列だけを用意する。"""

import sqlite3
import unittest
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory

from .sources import BREAKDOWN, events, gaps, samples, save_until_stop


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


# 収集の遅れの詳細文（banto-collect の task.rs の固定書式）。回収（Test-Export.ps1）と
# Python の解釈の両方を、同じ例文で試す。
ENTERED, CLEARED = "collection_late_entered", "collection_late_cleared"


def breakdown(plc, wake, other, pc, runtime):
    """遅れの内訳。前の 3 つの合計が遅れ。pc が None は「測れず」。"""
    pc = "測れず" if pc is None else f"{pc}ms"
    return (f"PLC の応答待ち {plc}ms、起きるのが遅れた {wake}ms、そのほか {other}ms。"
            f"同じ時間帯の見張りの遅れ: PC {pc}、収集の処理 {runtime}ms")


def entered_detail(group, late_ms, why=None):
    """why が無ければ、内訳を残す前の版の文。"""
    return (f"グループ {group} の読み始めが予定より {late_ms}ms 遅れました（境界 500ms）"
            + (f"。内訳: {breakdown(*why)}" if why else ""))


def cleared_detail(group, over, max_ms, skipped, stopping=False, why=None):
    how = "が続いたまま収集を止めました" if stopping else "が収まりました"
    return (f"グループ {group} の読み始めの遅れ{how}"
            f"（超えた回数 {over}、最大 {max_ms}ms、飛ばした刻み {skipped}）"
            + (f"。最大のときの内訳: {breakdown(*why)}" if why else ""))


# 同じ接続の 2 グループが、始まりと逆の順に復帰する。最長の継続は grp:1 の 200 ms。
# grp:2 だけ内訳のある書式。
FIRST_WHY, WORST_WHY = (600, 90, 10, None, 31), (30, 850, 20, 840, 870)
TWO_GROUPS = [
    (1700, "conn:1", ENTERED, entered_detail("grp:1", 600)),
    (1710, "conn:1", ENTERED, entered_detail("grp:2", 700, FIRST_WHY)),
    (1770, "conn:1", CLEARED, cleared_detail("grp:2", 2, 900, 3, True, WORST_WHY)),
    (1900, "conn:1", CLEARED, cleared_detail("grp:1", 4, 800, 1)),
]
# 行の破棄の記録（収集全体の出来事で接続キーは無い）。理由の文は回収で持ち出さない。
DROPS = [
    (1950, None, "save_dropped_entered", "保存待ちが上限を超えたため、古い行から捨て始めました（記録に残りません）"),
    (1960, None, "save_dropped_cleared", "行を捨てる状態が終わりました（捨てた行 12）"),
    (1970, None, "save_dropped_entered", "SECRET"),
    (1980, None, "save_dropped_cleared",
     "行を捨てる状態が終わりました（捨てた行 5。うち最後の書き出しの失敗で 3: SECRET）\n（SECRET）"),
    (1981, None, "save_late_entered", "値の保存が遅れ始めました（待ち 1600ms、境界 1500ms、保存待ち 2 行）"),
    (1982, None, "save_late_cleared",
     "値の保存の遅れが収まりました（最大 2900ms、保存待ちの最大 4 行、捨てた行 0）"),
    (1983, None, "save_late_entered", "値の保存が遅れ始めました（待ち 1700ms、境界 1500ms、保存待ち 9 行）"),
    (1984, None, "save_late_cleared",
     "値の保存の遅れが続いたまま収集を止めました（最大 1800ms、保存待ちの最大 9 行、捨てた行 1）"),
    (1985, None, "save_late_entered", "値の保存が遅れ始めました（待ち 9999ms、境界 1500ms、保存待ち 9 行）SECRET"),
    (1986, None, "save_late_cleared",
     "値の保存の遅れが収まりました（最大 SECRETms、保存待ちの最大 4 行、捨てた行 0）"),
]
SAVE_LATE = {"save_late": 3, "max_save_late_ms": 2900, "max_save_late_rows": 9,
             "save_late_unreadable": 2}  # DROPS の分
DROPPED_ROWS = (17, 3)  # DROPS の合計と、うち最後の書き出しの失敗


def dropped(ts, rows):
    """行の破棄の始まりと終わりの 1 組。"""
    return [(ts, None, "save_dropped_entered", DROPS[0][3]),
            (ts, None, "save_dropped_cleared", f"行を捨てる状態が終わりました（捨てた行 {rows}）")]


def lost_events(first, last, count=1):
    """Hub が残す、出来事の保存の欠け。"""
    return (last, None, "events_dropped",
            f"保存できなかった出来事があります（件数 {count}、最初 {first}ms、最後 {last}ms）")


START, STOP = "collection_started", "collection_stopped"
APPEND_FAILED, APPEND_OK = "append_failure_entered", "append_failure_cleared"
# 回収の試験用の 4 つの運転: 期間の後で破棄して停止、破棄なしで停止、停止の記録なし。最後は
# Hub だけで、期間の後に出来事の欠けを残す。
AFTER_WINDOW = [
    (3900, None, START), *dropped(5500, 7), (5600, None, STOP),
    (6900, None, START), (8500, None, STOP), (9900, None, START),
]
HUB_LOST = [(19000, None, START), lost_events(21100, 21200, 3), (21500, None, STOP)]
# (名前, 出来事, 状態, 収集停止の時刻, 捨てた行)。期間は [1000, 2000)。
SAVE_CASES = [
    ("停止の記録だけ", [(500, None, START), (2500, None, STOP)], "confirmed", 2500, 0),
    ("終了時刻ちょうどの停止", [(500, None, START), (2000, None, STOP)], "confirmed", 2000, 0),
    ("期間外だけの破棄", [(500, None, START), *dropped(2400, 7), (2500, None, STOP)],
     "failed", 2500, 7),
    ("期間内の破棄", [(500, None, START), *dropped(1500, 4), (2500, None, STOP)],
     "failed", 2500, 4),
    ("最後の書き出しの失敗（停止の記録は無い）", [(500, None, START), *dropped(2500, 3)],
     "failed", None, 3),
    ("最後の書き出しの失敗の後の別の運転",
     [(500, None, START), *dropped(2500, 3), (3000, None, START), *dropped(3100, 9),
      (3500, None, STOP)], "failed", None, 3),
    ("停止なし", [(500, None, START), (1500, "conn:1", "plc_connected")], "unconfirmed", None, 0),
    ("記録なし", [], "unconfirmed", None, 0),
    ("停止なしで別の運転", [(500, None, START), (3000, None, START), (3500, None, STOP)],
     "unconfirmed", None, 0),
    ("開始の記録も停止も無く別の運転", [(3000, None, START), (3500, None, STOP)],
     "unconfirmed", None, 0),
    ("異常終了の後の別の運転",
     [(500, None, START), (3000, None, "abnormal_end"), (3000, None, START), (3500, None, STOP)],
     "unconfirmed", None, 0),
    ("停止の後の別の運転の破棄",
     [(500, None, START), (2500, None, STOP), (2600, None, START), *dropped(2700, 9),
      (2800, "conn:1", APPEND_FAILED), (2900, None, STOP)], "confirmed", 2500, 0),
    ("測定中の停止と起動",
     [(500, None, START), (1200, None, STOP), (1300, None, START), (2500, None, STOP)],
     "confirmed", 2500, 0),
    ("測定中の停止で終わり、期間の後に別の運転",
     [(500, None, START), (1200, None, STOP), (2600, None, START), *dropped(2700, 9),
      (2900, None, STOP)], "confirmed", 1200, 0),
    ("測定中に停止の記録のない起動",
     [(500, None, START), (1300, None, START), (2500, None, STOP)], "unconfirmed", 2500, 0),
    ("測定中の異常終了",
     [(500, None, START), (1300, None, "abnormal_end"), (1301, None, START), (2500, None, STOP)],
     "unconfirmed", 2500, 0),
    ("期間の前の破棄と失敗は含めない",
     [(500, None, START), *dropped(600, 9), (700, "conn:1", APPEND_FAILED),
      (800, "conn:1", APPEND_OK), (2500, None, STOP)], "confirmed", 2500, 0),
    ("期間の前から続く書き込みの失敗",
     [(500, None, START), (700, "conn:1", APPEND_FAILED), (2500, None, STOP)], "failed", 2500, 0),
    ("期間外の書き込みの失敗",
     [(500, None, START), (2300, "conn:1", APPEND_FAILED), (2500, None, STOP)], "failed", 2500, 0),
    ("終わりの記録がない破棄",
     [(500, None, START), dropped(2400, 7)[0], (2500, None, STOP)], "unconfirmed", 2500, 0),
    ("数を読めない破棄",
     [(500, None, START), (2400, None, "save_dropped_entered"),
      (2400, None, "save_dropped_cleared", "SECRET"), (2500, None, STOP)], "unconfirmed", 2500, 0),
]
BAD_DETAILS = [
    (ENTERED, entered_detail("grp:1", 600) + "SECRET"),
    (ENTERED, "SECRET" + entered_detail("grp:1", 600)),
    (ENTERED, entered_detail("SECRET", 600)),
    (ENTERED, entered_detail("grp:1 SECRET", 600)),
    (ENTERED, entered_detail("grp:1", "SECRET")),
    (ENTERED, entered_detail("grp:1", "６００")),
    (ENTERED, entered_detail("grp:1", -1)),
    (ENTERED, entered_detail("grp:1", "9" * 19)),
    (ENTERED, entered_detail("grp:1", 600) + "\n"),
    (ENTERED, cleared_detail("grp:1", 1, 2, 3)),
    (ENTERED, None),
    (CLEARED, cleared_detail("grp:1", 1, 2, "3 SECRET")),
    (CLEARED, cleared_detail("grp:1", 1, "", 3)),
    (CLEARED, cleared_detail("grp:1", 1, 2, 3).replace("収まりました", "SECRET")),
    (CLEARED, "SECRET"),
    (ENTERED, entered_detail("grp:1", 600, FIRST_WHY) + "SECRET"),
    (ENTERED, entered_detail("grp:1", 600, (600, "SECRET", 0, 0, 0))),
    (ENTERED, entered_detail("grp:1", 600, (600, 0, 0, 0, "SECRET"))),
    (ENTERED, entered_detail("grp:1", 600, FIRST_WHY).replace("測れず", "測れずms")),
    (ENTERED, entered_detail("grp:1", 600) + "。最大のときの内訳: " + breakdown(*FIRST_WHY)),
    (CLEARED, cleared_detail("grp:1", 1, 2, 3, why=(1, 1, 0, "", 0))),
    (CLEARED, cleared_detail("grp:1", 1, 2, 3, why=FIRST_WHY).replace("。最大の", "SECRET。最大の")),
    (CLEARED, cleared_detail("grp:1", 1, 2, 3) + "。内訳: " + breakdown(*FIRST_WHY)),
]


def make_hub(path, rows):
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("""CREATE TABLE collect_events(
            id INTEGER PRIMARY KEY, ts INTEGER, connection_key TEXT, kind TEXT, detail TEXT
        )""")
        db.executemany("INSERT INTO collect_events VALUES (NULL, ?, ?, ?, ?)",
                       [(*row, "SECRET")[:4] for row in rows])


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
        db.executemany(
            "INSERT INTO events(time_ms,connection_key,kind,internal_detail) VALUES (?, ?, ?, ?)",
            [(*row, "SECRET")[:4] for row in rows])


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
                (4, "conn:1", "collection_late_entered", None),
            ])
            self.assertEqual(len(warnings), 4)
            self.assertNotIn("SECRET", repr(warnings))
            self.db.unlink()

    def test_dropped_rows_are_summed_from_the_cleared_records(self):
        for make in (make_hub, make_historian):
            with self.subTest(source=make.__name__):
                path = self.folder / f"drops-{make.__name__}.sqlite3"
                make(path, DROPS)
                saving = save_until_stop(path, 0, 3000)
                self.assertEqual(saving["status"], "failed")
                self.assertEqual((saving["dropped_rows"], saving["dropped_rows_at_final_flush"]),
                                 DROPPED_ROWS)
                self.assertEqual({key: saving[key] for key in SAVE_LATE}, SAVE_LATE)
                self.assertEqual(saving["unconfirmed_reasons"], ["収集停止の記録がありません"])

    def test_saving_is_followed_until_the_run_stops(self):
        for make in (make_hub, make_historian):
            for i, (name, rows, status, stopped, lost) in enumerate(SAVE_CASES):
                with self.subTest(source=make.__name__, case=name):
                    path = self.folder / f"save-{make.__name__}-{i}.sqlite3"
                    make(path, rows)
                    saving = save_until_stop(path, 1000, 2000)
                    self.assertEqual((saving["status"], saving["stopped_ms"], saving["dropped_rows"]),
                                     (status, stopped, lost), saving)
                    if status != "failed":
                        self.assertEqual(bool(saving["unconfirmed_reasons"]), status == "unconfirmed")
                    self.assertNotIn("SECRET", repr(saving))

    def test_an_event_gap_before_the_stop_leaves_the_saving_unconfirmed(self):
        for gap, status in ((2400, "unconfirmed"), (500, "confirmed"), (2600, "confirmed")):
            with self.subTest(gap=gap):
                make_historian(self.db, [(400, None, START), (2500, None, STOP)])
                with closing(sqlite3.connect(self.db)) as db, db:
                    db.execute("INSERT INTO event_gaps VALUES ('local','19700101','19700101',?,?)",
                               (gap, gap))
                self.assertEqual(save_until_stop(self.db, 1000, 2000)["status"], status)
                self.db.unlink()

    def test_events_the_hub_could_not_save_count_as_a_gap(self):
        unreadable = (2400, None, "events_dropped", "SECRET")
        for row, inside, status in (
            (lost_events(1500, 1600), True, "unconfirmed"),
            (lost_events(500, 1000), True, "unconfirmed"),   # 期間の前から
            (lost_events(2300, 2400), False, "unconfirmed"),  # 期間の後、停止の前
            (lost_events(500, 999), False, "confirmed"),
            (lost_events(2600, 2700), False, "confirmed"),
            (unreadable, True, "unconfirmed"),
        ):
            with self.subTest(row=row):
                make_hub(self.db, [(400, None, START), row, (2500, None, STOP)])
                self.assertEqual(events(self.db, 1000, 2000)[3], inside)
                self.assertEqual(bool(gaps(self.db, 2000)), row[0] < 2000 or row == unreadable)
                saving = save_until_stop(self.db, 1000, 2000)
                self.assertEqual(saving["status"], status)
                self.assertNotIn("SECRET", repr(saving))
                self.db.unlink()

    def test_a_gap_after_an_early_stop_is_looked_for_up_to_the_end_of_the_period(self):
        # 1500 で停止した後、再開の記録を保存できず、収集は期間の終わりまで続いた。
        rows = [(500, None, START), (1500, None, STOP), lost_events(1501, 1800),
                (2500, None, STOP)]
        for exported in (False, True):
            with self.subTest(exported=exported):
                make_hub(self.db, rows)
                if exported:
                    with closing(sqlite3.connect(self.db)) as db, db:
                        for column in ("group_key", "late_ms", "over_count", "max_late_ms",
                                       "skipped", "dropped_detail", "lost_detail"):
                            db.execute(f"ALTER TABLE collect_events ADD COLUMN {column}")
                        db.execute("UPDATE collect_events SET lost_detail=detail "
                                   "WHERE kind='events_dropped'")
                        db.execute("ALTER TABLE collect_events DROP COLUMN detail")
                saving = save_until_stop(self.db, 1000, 2000)
                self.assertEqual((saving["status"], saving["stopped_ms"]),
                                 ("unconfirmed", 2500), saving)
                self.db.unlink()

    def test_a_chronogazer_gap_after_an_early_stop_leaves_the_saving_unconfirmed(self):
        for gap, status in ((1600, "unconfirmed"), (2600, "confirmed")):
            with self.subTest(gap=gap):
                make_historian(self.db, [(500, None, START), (1500, None, STOP)])
                with closing(sqlite3.connect(self.db)) as db, db:
                    db.execute("INSERT INTO event_gaps VALUES ('local','19700101','19700101',?,?)",
                               (gap, gap))
                self.assertEqual(save_until_stop(self.db, 1000, 2000)["status"], status)
                self.db.unlink()

    def test_records_after_the_period_are_read_when_an_early_stop_may_be_stale(self):
        for make in (make_hub, make_historian):
            with self.subTest(source=make.__name__):
                path = self.folder / f"stale-{make.__name__}.sqlite3"
                make(path, [(500, None, START), (1500, None, STOP), *dropped(2100, 5),
                            (2500, None, STOP), (2600, None, START), *dropped(2700, 7)])
                with closing(sqlite3.connect(path)) as db, db:
                    if make is make_hub:
                        db.execute("INSERT INTO collect_events VALUES (NULL,?,?,?,?)",
                                   lost_events(1501, 1800))
                    else:
                        db.execute("INSERT INTO event_gaps VALUES "
                                   "('local','19700101','19700101',1501,1800)")
                saving = save_until_stop(path, 1000, 2000)
                self.assertEqual((saving["status"], saving["stopped_ms"], saving["dropped_rows"]),
                                 ("failed", 2500, 5), saving)

    def test_an_old_export_without_drop_records_is_unconfirmed(self):
        columns = ["group_key", "late_ms", "over_count", "max_late_ms", "skipped"]
        for more, hub, chronogazer in (
            ([], "unconfirmed", "unconfirmed"),
            (["dropped_detail"], "unconfirmed", "confirmed"),
            (["dropped_detail", "lost_detail"], "confirmed", "confirmed"),
        ):
            for make, table, status in ((make_hub, "collect_events", hub),
                                        (make_historian, "events", chronogazer)):
                with self.subTest(more=more, table=table):
                    make(self.db, [(500, None, START), (2500, None, STOP)])
                    with closing(sqlite3.connect(self.db)) as db, db:
                        for column in columns + more:
                            db.execute(f"ALTER TABLE {table} ADD COLUMN {column}")
                    self.assertEqual(save_until_stop(self.db, 1000, 2000)["status"], status)
                    self.db.unlink()

    def test_late_details_are_parsed_only_when_the_whole_text_matches(self):
        for make in (make_hub, make_historian):
            with self.subTest(source=make.__name__):
                bad = [(i, "conn:1", kind, detail) for i, (kind, detail) in enumerate(BAD_DETAILS)]
                make(self.db, TWO_GROUPS + bad)
                rows = events(self.db, 0, 3000)[1]
                self.assertEqual([r[3] for r in rows[:len(bad)]], [None] * len(bad))
                self.assertEqual([r[3] for r in rows[len(bad):]], [
                    {"group": "grp:1", "late_ms": 600},
                    {"group": "grp:2", "late_ms": 700, "breakdown": dict(zip(BREAKDOWN, FIRST_WHY))},
                    {"group": "grp:2", "over_count": 2, "max_late_ms": 900, "skipped": 3,
                     "breakdown": dict(zip(BREAKDOWN, WORST_WHY))},
                    {"group": "grp:1", "over_count": 4, "max_late_ms": 800, "skipped": 1},
                ])
                self.assertNotIn("SECRET", repr(rows))
                self.db.unlink()

    def test_late_saving_does_not_change_the_verdict(self):
        late = [(1500, None, "save_late_entered", DROPS[4][3]), (2400, None, "save_late_cleared", DROPS[5][3])]
        for make in (make_hub, make_historian):
            make(self.db, [(500, None, START), *late, (2500, None, STOP), (2600, None, START),
                           (2700, None, "save_late_entered", DROPS[6][3])])
            saving = save_until_stop(self.db, 1000, 2000)
            self.assertEqual(saving["status"], "confirmed")
            # 期間の後の停止までを含み、次の運転は含めない。
            self.assertEqual((saving["save_late"], saving["max_save_late_ms"],
                              saving["max_save_late_rows"]), (1, 2900, 4))
            self.assertIn("期間中に保存の遅れが記録されています", events(self.db, 1000, 2000)[2])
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
