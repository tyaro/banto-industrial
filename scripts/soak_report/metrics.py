"""Hub の連続運転記録を時刻順に 1 回だけ読み、周期枠と切断を集計する。"""

from collections import Counter
from collections.abc import Iterable, Sequence
from dataclasses import dataclass

Intervals = Sequence[tuple[int, int]]


@dataclass
class _Gaps:
    """観測済み・除外済みの範囲の間に残る空き。単位は枠。"""

    cursor: int = 0
    missing: int = 0
    longest: int = 0
    start: int | None = None

    def cover(self, begin: int, end: int) -> None:
        gap = begin - self.cursor
        self.missing += gap
        if gap > self.longest:
            self.longest = gap
            self.start = self.cursor
        self.cursor = end


def _excluded_slots(exclusions: Intervals, start_ms: int, period_ms: int):
    for start, end in exclusions:
        # 予定断線の両端で一部だけ重なる枠は判定に残す。
        first = (start - start_ms + period_ms - 1) // period_ms
        stop = (end - start_ms) // period_ms
        if first < stop:
            yield first, stop


def _percentile(delays: Counter[int], percent: int) -> int | None:
    """Nearest-rank。観測した枠数 × 百分率を切り上げた順位を度数から求める。"""
    rank = (delays.total() * percent + 99) // 100
    for delay in sorted(delays):
        rank -= delays[delay]
        if rank <= 0:
            return delay
    return None


def summarize_group(
    rows: Iterable[tuple[int, bool]],
    start_ms: int,
    end_ms: int,
    period_ms: int,
    exclusions: Intervals,
    late_ms: int,
) -> dict:
    """[start_ms, end_ms) 内の昇順の行と、同範囲内の重ならない昇順の予定断線を使う。"""
    slots = (end_ms - start_ms) // period_ms
    excluded = iter(_excluded_slots(exclusions, start_ms, period_ms))
    upcoming = next(excluded, None)
    raw, after = _Gaps(), _Gaps()
    count = duplicate_slots = extra_rows = excluded_slots = 0
    null_rows = null_rows_after = late_slots = 0
    previous = max_interval = None
    delays = Counter()
    omit = duplicate = False

    for ptime, any_null in rows:
        if not start_ms <= ptime < end_ms or (previous is not None and ptime < previous):
            raise ValueError("記録時刻が集計範囲外または逆順です")
        if previous is not None:
            max_interval = max(max_interval or 0, ptime - previous)
        previous = ptime
        count += 1
        slot, delay = divmod(ptime - start_ms, period_ms)
        if slot < raw.cursor:
            extra_rows += 1
            if not duplicate:
                duplicate_slots += 1
                duplicate = True
        else:
            duplicate = False
            raw.cover(slot, slot + 1)
            # 欠測の途中に断線があれば、前後を別々の連続欠測として数える。
            while upcoming is not None and upcoming[0] <= slot:
                after.cover(*upcoming)
                excluded_slots += upcoming[1] - upcoming[0]
                upcoming = next(excluded, None)
            omit = slot < after.cursor
            if not omit:
                after.cover(slot, slot + 1)
                delays[delay] += 1
                if delay > late_ms:
                    late_slots += 1
        if any_null:
            null_rows += 1
            if not omit:
                null_rows_after += 1

    while upcoming is not None:
        after.cover(*upcoming)
        excluded_slots += upcoming[1] - upcoming[0]
        upcoming = next(excluded, None)
    raw.cover(slots, slots)
    after.cover(slots, slots)
    remaining = slots - excluded_slots
    return {
        "slots": slots,
        "rows": count,
        "missing": raw.missing,
        "duplicate_slots": duplicate_slots,
        "extra_rows": extra_rows,
        "longest_missing_start_ms": None if raw.start is None else start_ms + raw.start * period_ms,
        "longest_missing_ms": raw.longest * period_ms,
        "excluded_slots": excluded_slots,
        "missing_after": after.missing,
        "slots_after": remaining,
        "missing_pct_after": 100 * after.missing / remaining if remaining else None,
        "longest_missing_after_start_ms": None if after.start is None else start_ms + after.start * period_ms,
        "longest_missing_after_ms": after.longest * period_ms,
        "null_rows": null_rows,
        "null_rows_after": null_rows_after,
        "max_delay_ms": max(delays, default=None),
        "p95_delay_ms": _percentile(delays, 95),
        "p99_delay_ms": _percentile(delays, 99),
        "late_slots": late_slots,
        "max_interval_ms": max_interval,
    }


def summarize_events(rows: Iterable[tuple[int, str | None, str]], exclusions: Intervals) -> dict:
    """接続ごとに最初の断から次の復帰までを組にする。未復帰は時間の最大値に含めない。"""
    result = {}
    periods = iter(exclusions)
    planned = next(periods, None)
    # 切断中の接続だけを保持する。値は予定断線の終了時刻または None。
    pending = {}

    def end_interval(connection):
        stats = result[connection]
        stats["unconfirmed_since_ms"].append(stats["open_since_ms"])
        stats["open_since_ms"] = None
        del pending[connection]

    for ts, key, kind in rows:
        if kind in ("collection_stopped", "collection_started", "abnormal_end"):
            for connection in list(pending):
                end_interval(connection)
            continue
        if key is None:
            raise ValueError("接続キーがありません")
        # 設定反映でこの接続だけ収集タスクが作り直される。初回接続は復帰に数えない。
        if kind == "plc_connected":
            if key in pending:
                end_interval(key)
            continue
        while planned is not None and planned[1] <= ts:
            planned = next(periods, None)
        if key not in result:
            result[key] = {
                "disconnects": 0,
                "unplanned_disconnects": 0,
                "reconnects": 0,
                "unmatched_reconnects": 0,
                "repeated_disconnects": 0,
                "unconfirmed_since_ms": [],
                "open_since_ms": None,
                "max_outage_ms": None,
                "max_recovery_ms": None,
            }
        stats = result[key]
        since = stats["open_since_ms"]
        if kind == "plc_disconnected":
            stats["disconnects"] += 1
            intentional = planned is not None and planned[0] <= ts
            if not intentional:
                stats["unplanned_disconnects"] += 1
            if since is not None:
                stats["repeated_disconnects"] += 1
            else:
                stats["open_since_ms"] = ts
                pending[key] = planned[1] if intentional else None
        elif kind == "plc_reconnected":
            stats["reconnects"] += 1
            if since is None:
                stats["unmatched_reconnects"] += 1
                continue
            stats["open_since_ms"] = None
            stats["max_outage_ms"] = max(stats["max_outage_ms"] or 0, ts - since)
            planned_end = pending.pop(key)
            if planned_end is not None:
                stats["max_recovery_ms"] = max(stats["max_recovery_ms"] or 0, ts - planned_end)
        else:
            raise ValueError("接続イベントの種類が不正です")
    return result


def summarize_lateness(rows: Iterable[tuple[int, str | None, str]], start_ms: int) -> dict:
    """収集の遅れの開始と復帰を接続ごとに古い順で組にする。

    rows には開始時点で続いていた遅れが分かるよう、start_ms より前の出来事も含める。
    出来事の詳細（グループ名）は回収しないので、グループは区別しない。
    """
    pending: dict[str, list[int]] = {}
    unclosed = []
    entered = unmatched = 0
    longest = open_at_start = None

    def still_open():
        return sorted(since for values in pending.values() for since in values)

    for ts, key, kind in rows:
        inside = ts >= start_ms
        if inside and open_at_start is None:
            open_at_start = len(still_open())
        if kind in ("collection_started", "abnormal_end"):
            # 収集が作り直されたら、残っていた遅れに復帰の記録は来ない。
            if inside:
                unclosed.extend(still_open())
            pending.clear()
        elif kind == "collection_late_entered":
            entered += inside
            pending.setdefault(key, []).append(ts)
        elif kind == "collection_late_cleared":
            if pending.get(key):
                since = pending[key].pop(0)
                if inside:
                    longest = max(longest or 0, ts - since)
            elif inside:
                unmatched += 1
    if open_at_start is None:
        open_at_start = len(still_open())
    unclosed.extend(still_open())
    return {
        "entered": entered,
        "open_at_start": open_at_start,
        "max_duration_ms": longest,
        "unclosed_since_ms": unclosed,
        "unmatched_cleared": unmatched,
    }
