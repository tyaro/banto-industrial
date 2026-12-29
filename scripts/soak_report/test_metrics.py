import unittest

from .metrics import summarize_events, summarize_group, summarize_lateness


def entered(ts, conn="a", group="grp:1", late=600):
    return ts, conn, "collection_late_entered", {"group": group, "late_ms": late}


def cleared(ts, conn="a", group="grp:1", max_ms=800, over=1, skipped=0):
    return ts, conn, "collection_late_cleared", {
        "group": group, "over_count": over, "max_late_ms": max_ms, "skipped": skipped}


def started(ts):
    return ts, None, "collection_started"


class LatenessMetrics(unittest.TestCase):
    def test_counts_pairs_and_keeps_unclosed(self):
        self.assertEqual(summarize_lateness([
            entered(10),                    # 開始時点で続いている
            entered(110, "b"), cleared(130, max_ms=900, over=2, skipped=3), cleared(150, "b"),
            cleared(160, "b"),              # 対応する開始なし
            entered(170, late=1000), started(180), entered(190),
        ], 100), {
            "entered": 3, "open_at_start": 1, "max_duration_ms": 120,
            "unclosed_since_ms": [170, 190], "unmatched_cleared": 1, "cleared_from_before": 1,
            "max_late_ms": 1000, "max_late_breakdown": None, "over_count": 4, "skipped": 3,
            "incomplete_reasons": [],
        })

    def test_breakdown_is_that_of_the_latest_read(self):
        def with_why(row, name):
            return *row[:3], {**row[3], "breakdown": name}

        rows = [with_why(entered(110, late=600), "first"), cleared(150, max_ms=600),
                with_why(entered(160, late=700), "start"), with_why(cleared(190, max_ms=900), "worst"),
                with_why(entered(200, late=800), "later")]
        self.assertEqual(summarize_lateness(rows, 100)["max_late_breakdown"], "worst")
        self.assertEqual(summarize_lateness(rows[:2], 100)["max_late_breakdown"], "first")
        self.assertEqual(summarize_lateness(
            [entered(110, late=600), with_why(cleared(150, max_ms=600), "end")],
            100)["max_late_breakdown"], "end")
        self.assertIsNone(summarize_lateness([cleared(150)], 100)["max_late_breakdown"])

    def test_groups_on_one_connection_are_paired_separately(self):
        result = summarize_lateness([
            entered(0), entered(10, group="grp:2"),
            cleared(70, group="grp:2"), cleared(200),
        ], 0)
        self.assertEqual((result["max_duration_ms"], result["unclosed_since_ms"]), (200, []))

    def test_no_events_and_open_only_before_the_window(self):
        self.assertIsNone(summarize_lateness([], 0)["max_duration_ms"])
        result = summarize_lateness([entered(10)], 100)
        self.assertEqual((result["entered"], result["open_at_start"], result["unclosed_since_ms"]),
                         (0, 1, [10]))
        self.assertIsNone(result["max_late_ms"])

    def test_clock_regression_never_gives_a_negative_duration(self):
        # 時刻順に読むので、開始より前の時刻の復帰は組にならない。
        result = summarize_lateness([cleared(50), entered(100)], 0)
        self.assertEqual((result["max_duration_ms"], result["unmatched_cleared"],
                          result["unclosed_since_ms"]), (None, 1, [100]))

    def test_unknown_group_leaves_only_the_count(self):
        unknown = (110, "a", "collection_late_entered", None)
        result = summarize_lateness([unknown, entered(120), cleared(130)], 100)
        self.assertEqual(result["entered"], 2)
        for key in ("open_at_start", "max_duration_ms", "unclosed_since_ms", "unmatched_cleared",
                    "cleared_from_before", "max_late_ms", "over_count", "skipped"):
            self.assertIsNone(result[key], key)
        self.assertEqual(len(result["incomplete_reasons"]), 1)
        # 開始前に収集を作り直していれば、それより前の記録は結果に入らない。
        old = (10, "a", "collection_late_entered", None)
        self.assertEqual(summarize_lateness([old, started(50), entered(120)], 100)
                         ["incomplete_reasons"], [])

    def test_gap_before_the_window_hides_paired_values(self):
        rows = [entered(10), entered(1100), cleared(1200)]
        result = summarize_lateness(rows, 1000, [(20, 30)])
        self.assertEqual(result["entered"], 1)
        for key in ("open_at_start", "max_duration_ms", "unclosed_since_ms", "cleared_from_before"):
            self.assertIsNone(result[key], key)
        self.assertEqual((result["max_late_ms"], result["over_count"]), (800, 1))
        self.assertEqual(len(result["incomplete_reasons"]), 1)

    def test_restart_after_a_gap_makes_it_harmless(self):
        rows = [entered(10), started(40), entered(1100), cleared(1200)]
        result = summarize_lateness(rows, 1000, [(20, 30)])
        self.assertEqual((result["max_duration_ms"], result["unclosed_since_ms"],
                          result["open_at_start"], result["incomplete_reasons"]), (100, [], 0, []))
        # 期間内でも最初の遅れより前ならよい。欠けより前の開始は、未復帰にも数えない。
        rows = [entered(10), started(1050), entered(1100), cleared(1200)]
        result = summarize_lateness(rows, 1000, [(20, 30)])
        self.assertEqual((result["max_duration_ms"], result["unclosed_since_ms"],
                          result["open_at_start"], result["incomplete_reasons"]), (100, [], None, []))
        # 遅れより後の作り直しと、期間に重なる欠けは不完全のまま。
        for rows, gap in (([entered(10), cleared(1100), started(1200)], (20, 30)),
                          ([started(40), entered(1100)], (900, 1000))):
            self.assertTrue(summarize_lateness(rows, 1000, [gap])["incomplete_reasons"])


class GroupMetrics(unittest.TestCase):
    def test_duplicate_rows_never_cancel_missing_slots(self):
        # 先頭・末尾を含めて 3 枠が空。総行数は予定枠数と一致する。
        rows = [(1150, False), (1180, True), (1190, False), (1351, True),
                (1399, True), (1400, False)]
        self.assertEqual(summarize_group(iter(rows), 1000, 1600, 100, [], 50), {
            "slots": 6, "rows": 6, "missing": 3, "duplicate_slots": 2, "extra_rows": 3,
            "longest_missing_start_ms": 1000, "longest_missing_ms": 100,
            "excluded_slots": 0, "missing_after": 3, "slots_after": 6,
            "missing_pct_after": 50, "longest_missing_after_start_ms": 1000, "longest_missing_after_ms": 100,
            "null_rows": 3, "null_rows_after": 3,
            "max_delay_ms": 51, "p95_delay_ms": 51, "p99_delay_ms": 51,
            "late_slots": 1, "max_interval_ms": 161,
        })

    def test_delay_percentiles_use_only_the_first_row_of_retained_slots(self):
        # 採用する 101 枠では 95.95 位と 99.99 位を切り上げ、96 位と 100 位を取る。
        first = [100, 99, 98, 97, 96, 95] + [90] * 95
        rows = [(slot * 200 + delay, False)
                for slot, head in enumerate(first) for delay in (head, 199)]
        rows.extend((slot * 200 + 180, False) for slot in range(101, 110))
        stats = summarize_group(rows, 0, 22000, 200, [(20200, 22000)], 95)
        self.assertEqual(stats["p95_delay_ms"], 95)
        self.assertEqual(stats["p99_delay_ms"], 99)
        self.assertEqual(stats["max_delay_ms"], 100)
        self.assertEqual(stats["late_slots"], 5)

    def test_only_whole_slots_are_removed_and_gaps_are_split(self):
        rows = [(5, False), (699, True), (699, True), (805, True)]
        stats = summarize_group(rows, 0, 1000, 100, [(199, 401), (600, 700), (900, 1000)], 5)
        self.assertEqual(stats["missing"], 7)
        self.assertEqual(stats["longest_missing_start_ms"], 100)
        self.assertEqual(stats["longest_missing_ms"], 500)
        self.assertEqual(stats["excluded_slots"], 4)
        self.assertEqual(stats["slots_after"], 6)
        self.assertEqual(stats["missing_after"], 4)
        self.assertAlmostEqual(stats["missing_pct_after"], 100 * 4 / 6)
        self.assertEqual(stats["longest_missing_after_start_ms"], 400)
        self.assertEqual(stats["longest_missing_after_ms"], 200)
        self.assertEqual(stats["null_rows"], 3)
        self.assertEqual(stats["null_rows_after"], 1)
        self.assertEqual(stats["max_delay_ms"], 5)
        self.assertEqual(stats["max_interval_ms"], 694)
        self.assertEqual(stats["late_slots"], 0)

    def test_empty_72_hours_and_fully_excluded_span(self):
        duration = 72 * 3600 * 1000
        empty = summarize_group([], 0, duration, 100, [(100, duration - 100)], 20)
        self.assertEqual(empty["missing"], 2_592_000)
        self.assertEqual(empty["missing_pct_after"], 100)
        self.assertEqual(empty["longest_missing_after_ms"], 100)
        self.assertIsNone(empty["max_delay_ms"])
        only = summarize_group([(20, True)], 20, 120, 100, [(20, 120)], 0)
        self.assertIsNone(only["missing_pct_after"])
        self.assertIsNone(only["longest_missing_start_ms"])
        self.assertIsNone(only["longest_missing_after_start_ms"])
        self.assertIsNone(only["max_interval_ms"])
        self.assertIsNone(only["max_delay_ms"])
        self.assertIsNone(only["p95_delay_ms"])
        self.assertIsNone(only["p99_delay_ms"])

    def test_sparse_72_hours_with_planned_outages_at_both_ends_and_inside(self):
        hour = 3_600_000
        start = 1_777_000_000_123
        exclusions = [(start + h * hour, start + (h + 1) * hour) for h in (0, 30, 71)]
        rows = ((start + h * hour, False) for h in (1, 70))
        stats = summarize_group(rows, start, start + 72 * hour, 1000, exclusions, 10)
        self.assertEqual(stats["slots"], 259_200)
        self.assertEqual(stats["missing"], 259_198)
        self.assertEqual(stats["excluded_slots"], 10_800)
        self.assertEqual(stats["missing_after"], 248_398)
        self.assertEqual(stats["longest_missing_ms"], 69 * hour - 1000)
        self.assertEqual(stats["longest_missing_after_start_ms"], start + 31 * hour)
        self.assertEqual(stats["longest_missing_after_ms"], 39 * hour)

    def test_invalid_row_time_is_not_counted_as_a_duplicate(self):
        for times in [[100, 99], [-1], [200]]:
            with self.subTest(times=times), self.assertRaises(ValueError):
                summarize_group(((t, False) for t in times), 0, 200, 100, [], 50)


class ConnectionMetrics(unittest.TestCase):
    def test_connections_are_independent_and_repeats_keep_original_start(self):
        down, up = "plc_disconnected", "plc_reconnected"
        rows = [(0, "a", up), (10, "a", down), (19, "a", down),
                (20, "b", down), (25, "a", up), (30, "a", down),
                (35, "a", up), (40, "a", down)]
        stats = summarize_events(iter(rows), [(10, 20), (30, 40)])
        self.assertEqual(stats["a"], {
            "disconnects": 4, "unplanned_disconnects": 1, "reconnects": 3,
            "unmatched_reconnects": 1, "repeated_disconnects": 1,
            "unconfirmed_since_ms": [], "open_since_ms": 40,
            "max_outage_ms": 15, "max_recovery_ms": 5,
        })
        self.assertEqual(stats["b"]["open_since_ms"], 20)
        self.assertEqual(stats["b"]["unplanned_disconnects"], 1)
        self.assertIsNone(stats["b"]["max_outage_ms"])
        self.assertIsNone(stats["b"]["max_recovery_ms"])

    def test_recovery_before_planned_end_and_unplanned_pair(self):
        rows = [(0, "a", "plc_disconnected"), (1, "b", "plc_disconnected"),
                (2, "a", "plc_reconnected"), (2, "b", "plc_reconnected")]
        stats = summarize_events(rows, [(1, 5)])
        self.assertEqual(stats["a"]["max_outage_ms"], 2)
        self.assertIsNone(stats["a"]["max_recovery_ms"])
        self.assertEqual(stats["b"]["max_recovery_ms"], 0)
        self.assertIsNone(stats["b"]["open_since_ms"])
        self.assertEqual(summarize_events([], []), {})

    def test_collection_boundaries_end_all_pending_pairs_and_planned_recoveries(self):
        for boundary in ("collection_stopped", "collection_started", "abnormal_end"):
            with self.subTest(boundary=boundary):
                stats = summarize_events([
                    (1000, "a", "plc_disconnected"), (1500, "b", "plc_disconnected"),
                    (2000, None, boundary), (3500, "b", "plc_reconnected"),
                    (5000, "a", "plc_disconnected"), (5400, "a", "plc_reconnected"),
                ], [(1000, 2000)])
                self.assertEqual(stats["a"]["unconfirmed_since_ms"], [1000])
                self.assertEqual(stats["a"]["max_outage_ms"], 400)
                self.assertEqual(stats["a"]["repeated_disconnects"], 0)
                self.assertIsNone(stats["a"]["max_recovery_ms"])
                self.assertEqual(stats["b"]["unconfirmed_since_ms"], [1500])
                self.assertEqual(stats["b"]["unmatched_reconnects"], 1)
                self.assertIsNone(stats["b"]["max_outage_ms"])
