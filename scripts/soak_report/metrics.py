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


def summarize_lateness(rows: Iterable[tuple], start_ms: int,
                       gaps: Iterable[tuple[int, int]] = ()) -> dict:
    """収集の遅れの開始と復帰を（接続, グループ）ごとに古い順で組にする。

    rows には開始時点で続いていた遅れが分かるよう、start_ms より前の出来事も含める。
    遅れの行は (時刻, 接続, 種類, グループと数値または None)。gaps は集計終了より前に始まる
    出来事の欠け。組を取り違え得るときは、組から出す値を None（未測定）にする。
    """
    rows = list(rows)
    restarts = ("collection_started", "abnormal_end")
    first_late = min((row[0] for row in rows
                      if row[0] >= start_ms and row[2].startswith("collection_late_")), default=None)
    # 欠けより後、開始前か期間内の最初の遅れより前に組をやり直していれば、その欠けは影響しない。
    missing, stale_until = False, None
    for _, hi in gaps:
        reset = min((row[0] for row in rows if row[2] in restarts and row[0] > hi), default=None)
        if hi >= start_ms or reset is None or (first_late is not None and reset >= first_late):
            missing = True
        elif reset >= start_ms:
            stale_until = hi if stale_until is None else max(hi, stale_until)

    pending: dict[tuple, list[int]] = {}
    unclosed = []
    entered = unmatched = carried = 0
    unknown_group = False
    open_at_start = longest = max_late = over = skipped = worst = None

    def still_open():
        return sorted(since for values in pending.values() for since in values)

    for ts, key, kind, *info in rows:
        inside = ts >= start_ms
        if inside and open_at_start is None:
            open_at_start = len(still_open())
        if kind in restarts:
            # 収集が作り直されたら、残っていた遅れに復帰の記録は来ない。
            if inside:
                unclosed.extend(still_open())
            else:
                unknown_group = False
            pending.clear()
            continue
        if kind not in ("collection_late_entered", "collection_late_cleared"):
            continue
        entering = kind == "collection_late_entered"
        entered += inside and entering
        if stale_until is not None and ts <= stale_until:
            continue
        values = info[0]
        if values is None:
            unknown_group = True
            continue
        pair = key, values["group"]
        if inside:
            late = values["late_ms"] if entering else values["max_late_ms"]
            # 始まりと復帰が同じ刻みを指すときは、内訳のある方を採る。
            if max_late is None or late > max_late or (late == max_late and worst is None):
                worst = values.get("breakdown")
            max_late = late if max_late is None else max(max_late, late)
        if entering:
            pending.setdefault(pair, []).append(ts)
            continue
        if inside:
            over = (over or 0) + values["over_count"]
            skipped = (skipped or 0) + values["skipped"]
        if pending.get(pair):
            since = pending[pair].pop(0)
            if inside:
                carried += since < start_ms
                longest = ts - since if longest is None else max(longest, ts - since)
        elif inside:
            unmatched += 1
    if open_at_start is None:
        open_at_start = len(still_open())
    unclosed.extend(still_open())

    reasons = []
    if missing:
        reasons.append("出来事の欠けがあり、遅れの開始か復帰が失われている可能性があります")
    if unknown_group:
        reasons.append("グループと数値を読み取れない遅れの記録があります")
    paired = not reasons
    return {
        "entered": entered,
        "open_at_start": open_at_start if paired and stale_until is None else None,
        "max_duration_ms": longest if paired else None,
        "unclosed_since_ms": sorted(unclosed) if paired else None,
        "unmatched_cleared": unmatched if paired else None,
        "cleared_from_before": carried if paired else None,
        "max_late_ms": None if unknown_group else max_late,
        "max_late_breakdown": None if unknown_group else worst,
        "over_count": None if unknown_group else over,
        "skipped": None if unknown_group else skipped,
        "incomplete_reasons": reasons,
    }
