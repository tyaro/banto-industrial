"""停止後に確定した単一ファイルのコピー専用。稼働中の DB は対象外。"""

import heapq
import re
import sqlite3
from collections.abc import Iterator
from contextlib import ExitStack, closing, contextmanager
from datetime import date
from pathlib import Path

_DAY = 86_400_000
_EPOCH = date(1970, 1, 1).toordinal()


@contextmanager
def _open(path: Path):
    # immutable は WAL や journal を反映しない。取りこぼさないよう先に拒否する。
    for suffix in ("-wal", "-journal"):
        try:
            if path.with_name(path.name + suffix).stat().st_size:
                raise ValueError("未反映の WAL または journal を含むコピーです")
        except FileNotFoundError:
            pass
    uri = path.absolute().as_uri() + "?mode=ro&immutable=1"
    with closing(sqlite3.connect(uri, uri=True)) as conn:
        conn.execute("PRAGMA trusted_schema=OFF")
        yield conn


def _midnight(day: str) -> int:
    if not isinstance(day, str) or not re.fullmatch(r"[0-9]{8}", day):
        raise ValueError("日付の形式が不正です")
    return (date.fromisoformat(day).toordinal() - _EPOCH) * _DAY


def _files(data_dir: Path, start_ms: int, end_ms: int):
    # banto-tstore の candidate_date_range と同じく、両側を 24 時間広げる。
    for path in data_dir.iterdir():
        if not re.fullmatch(r"[0-9]{8}-[0-9]{3}\.sqlite3", path.name) or not path.is_file():
            continue
        day = path.name[:8]
        try:
            midnight = _midnight(day)
        except ValueError:
            continue
        if midnight - _DAY < end_ms and start_ms < midnight + 2 * _DAY:
            yield path, day


def _rows(cursor: sqlite3.Cursor) -> Iterator[tuple[int, bool]]:
    for row in cursor:
        if not isinstance(row[0], int):
            raise ValueError("採取時刻が整数ではありません")
        yield row[0], None in row[1:]


def samples(data_dir: Path, group: str, period_ms: int, start_ms: int,
            end_ms: int) -> Iterator[tuple[int, bool]]:
    """対象グループを時刻順に併合する。同時刻でも別ファイルなら別行。"""
    with ExitStack() as stack:
        streams = []
        for path, day in _files(data_dir, start_ms, end_ms):
            db = stack.enter_context(_open(path))
            meta = dict(db.execute(
                "SELECT key, value FROM tstore_meta WHERE key IN ('format_version','local_date')"
            ))
            if meta != {"format_version": "1", "local_date": day}:
                raise ValueError("tstore の形式または日付が一致しません")
            groups = db.execute(
                "SELECT period_ms, table_name FROM tstore_groups WHERE group_key=?", (group,)
            ).fetchall()
            if not groups:
                continue
            if len(groups) != 1:
                raise ValueError("tstore のグループが重複しています")
            period, table = groups[0]
            if not isinstance(table, str) or not re.fullmatch(r"samples_[1-9][0-9]*", table):
                raise ValueError("tstore の表名が不正です")
            cursor = db.execute(
                f"SELECT * FROM {table} WHERE ptime >= ? AND ptime < ? ORDER BY ptime",
                (start_ms, end_ms),
            )
            if period != period_ms:
                if cursor.fetchone() is not None:
                    raise ValueError("期間中の収集周期が指定と異なります")
                continue
            columns = [name for name, *_ in cursor.description]
            if len(columns) < 2 or columns != ["ptime", *[f"c{i}" for i in range(1, len(columns))]]:
                raise ValueError("tstore の採取列が不正です")
            streams.append(_rows(cursor))
        if not streams:
            raise ValueError("期間に対応する指定グループと周期を確認できません")
        yield from heapq.merge(*streams, key=lambda row: row[0])


# 出来事の保存の欠け（banto-collect の event_queue.rs。Hub の collect_events に残る）。
# 回収（Export-Soak.ps1）は、読み取れたときだけ同じ文を lost_detail 列に入れる。
_LOST_EVENTS = re.compile("保存できなかった出来事があります"
                          "（件数 [0-9]{1,18}、最初 ([0-9]{1,18})ms、最後 ([0-9]{1,18})ms）")


def _hub_gap_ranges(conn: sqlite3.Connection) -> Iterator[tuple[int, int]]:
    columns = {r[1] for r in conn.execute("PRAGMA table_info(collect_events)")}
    detail = next((c for c in ("lost_detail", "detail") if c in columns), "NULL")
    for ts, text in conn.execute(
        f"SELECT ts, {detail} FROM collect_events WHERE kind='events_dropped'"
    ):
        if not isinstance(ts, int):
            raise ValueError("出来事の時刻が整数ではありません")
        match = _LOST_EVENTS.fullmatch(text) if isinstance(text, str) else None
        # 読み取れなければ、いつから欠けたか分からない。
        yield (int(match[1]), int(match[2])) if match else (-(2**62), ts)


def _gap_ranges(conn: sqlite3.Connection, end_ms: int) -> Iterator[tuple[int, int]]:
    if not conn.execute("SELECT 1 FROM sqlite_schema WHERE name='event_gaps'").fetchone():
        if conn.execute("SELECT 1 FROM sqlite_schema WHERE name='collect_events'").fetchone():
            yield from ((lo, hi) for lo, hi in _hub_gap_ranges(conn) if lo < end_ms)
        return
    # GapRange は両端を含む。日しかない場合は記録時の時差が不明なので ±14h を考慮。
    pad = 14 * 3_600_000
    for first, last, lo, hi in conn.execute(
        "SELECT first_day, last_day, from_ms, to_ms FROM event_gaps WHERE producer='local'"
    ):
        if lo is None and hi is None:
            lo = _midnight(first) - pad
            hi = _midnight(last) + _DAY + pad - 1
        if not isinstance(lo, int) or not isinstance(hi, int) or lo > hi:
            raise ValueError("出来事の欠けの範囲が不正です")
        if lo < end_ms:
            yield lo, hi


def gaps(db: Path, end_ms: int) -> list[tuple[int, int]]:
    """end_ms より前に始まるローカルの出来事の欠け。"""
    with _open(db) as conn:
        return list(_gap_ranges(conn, end_ms))


LATE = ("collection_late_entered", "collection_late_cleared")
# 詳細文の固定書式（banto-collect の task.rs）。全文が一致しなければ使わない。
# 同じ書式の解釈が scripts/kt_soak/Export-Soak.ps1 にもある。
_NUM = "([0-9]{1,18})"
_GROUP = "グループ (grp:[0-9]{1,18}) "
# 遅れの内訳（banto-collect の schedule.rs の LateBreakdown）。2026-12-29 より前の版の文には無い。
# PC の見張りは、測れなかったら数値の代わりに「測れず」。breakdown の pc_stall_ms は None にする
# （0 とは別）。回収は pc_stall_ms の列だけを NULL にする。
_WHY = (f"PLC の応答待ち {_NUM}ms、起きるのが遅れた {_NUM}ms、そのほか {_NUM}ms。"
        f"同じ時間帯の見張りの遅れ: PC (?:{_NUM}ms|測れず)、収集の処理 {_NUM}ms")
BREAKDOWN = ("plc_ms", "wake_ms", "other_ms", "pc_stall_ms", "runtime_stall_ms")
_DETAIL = {
    "collection_late_entered": (
        re.compile(f"{_GROUP}の読み始めが予定より {_NUM}ms 遅れました（境界 [0-9]{{1,18}}ms）"
                   f"(?:。内訳: {_WHY})?"),
        ("late_ms",),
    ),
    "collection_late_cleared": (
        re.compile(f"{_GROUP}の読み始めの遅れ(?:が収まりました|が続いたまま収集を止めました)"
                   f"（超えた回数 {_NUM}、最大 {_NUM}ms、飛ばした刻み {_NUM}）"
                   f"(?:。最大のときの内訳: {_WHY})?"),
        ("over_count", "max_late_ms", "skipped"),
    ),
}
_EXPORTED = ("group_key", "late_ms", "over_count", "max_late_ms", "skipped")

# 行の破棄の終わり（banto-collect の save.rs）。理由の文は使わない。回収
# （Export-Soak.ps1）は数だけで組み立て直した文を dropped_detail 列に入れる。
_DROPPED = re.compile(
    f"行を捨てる状態が終わりました（捨てた行 {_NUM}"
    f"(?:。うち最後の書き出しの失敗で {_NUM}(?:: .*)?)?）", re.DOTALL)


# 保存の遅れ（banto-collect の save.rs の LateReport）。回収は同じ文を save_late_detail 列に入れる。
_SAVE_LATE = {
    "save_late_entered": re.compile(
        f"値の保存が遅れ始めました（待ち {_NUM}ms、境界 [0-9]{{1,18}}ms、保存待ち {_NUM} 行）"),
    "save_late_cleared": re.compile(
        f"値の保存の遅れ(?:が収まりました|が続いたまま収集を止めました)"
        f"（最大 {_NUM}ms、保存待ちの最大 {_NUM} 行、捨てた行 [0-9]{{1,18}}）"),
}


def _late_info(kind: str, values: tuple) -> dict | None:
    """回収で取り出した列、または詳細文 1 列から、遅れのグループと数値を作る。

    内訳のある文なら breakdown も入れる。
    """
    pattern, names = _DETAIL[kind]
    if len(values) == 1:
        match = pattern.fullmatch(values[0]) if isinstance(values[0], str) else None
        if match is None:
            return None
        group, *numbers = match.groups()
        info = {"group": group, **dict(zip(names, map(int, numbers)))}
        why = numbers[len(names):]
        if why[0] is not None:
            info["breakdown"] = {name: None if value is None else int(value)
                                 for name, value in zip(BREAKDOWN, why)}
        return info
    row = dict(zip(_EXPORTED + BREAKDOWN, values))
    group = row["group_key"]
    if not isinstance(group, str) or not re.fullmatch(r"grp:[0-9]+", group):
        return None
    if any(type(row[name]) is not int or row[name] < 0 for name in names):
        return None
    info = {"group": group, **{name: row[name] for name in names}}
    why = {name: row[name] for name in BREAKDOWN}
    if any(value is not None for value in why.values()):
        if any(type(value) is not int or value < 0 for name, value in why.items()
               if not (name == "pc_stall_ms" and value is None)):
            return None
        info["breakdown"] = why
    return info


_HUB = """
    SELECT ts, connection_key, kind, {extra} FROM collect_events
    WHERE ts >= ? AND ts < ? ORDER BY ts, id
"""
_HISTORIAN = """
    SELECT time_ms, connection_key, kind, {extra} FROM events e
    WHERE time_ms >= ? AND time_ms < ? AND producer='local'
      AND (category='collection' OR (category='store' AND kind='abnormal_end'))
      AND voided=0 AND NOT EXISTS (SELECT 1 FROM events n WHERE n.replaces_seq=e.seq)
    ORDER BY time_ms, seq
"""
_WARN = {
    "collection_started": "期間中に収集開始が記録されています",
    "collection_stopped": "期間中に収集停止が記録されています",
    "clock_regression_entered": "期間中に時計の逆行が記録されています",
    "clock_regression_cleared": "期間中に時計の逆行からの復帰が記録されています",
    "append_failure_entered": "期間中に記録失敗が発生しています",
    "append_failure_cleared": "期間中に記録失敗からの復帰が記録されています",
    "collection_late_entered": "期間中に収集の遅れが記録されています",
    "collection_late_cleared": "期間中に収集の遅れからの復帰が記録されています",
    "save_dropped_entered": "期間中に行の破棄が記録されています",
    "save_dropped_cleared": "期間中に行の破棄の終わりが記録されています",
    "save_late_entered": "期間中に保存の遅れが記録されています",
    "save_late_cleared": "期間中に保存の遅れからの復帰が記録されています",
    "abnormal_end": "期間中に異常終了が記録されています",
}


def _layout(conn: sqlite3.Connection) -> tuple[str, str, bool]:
    """製品名、出来事を時刻順に読む SQL、行の破棄と出来事の欠けの記録を読めるか（旧い回収は持ち出していない）。"""
    tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_schema WHERE type='table'")}
    if "events" in tables and "collect_events" not in tables:
        source, query, table, detail = "chronogazer", _HISTORIAN, "events", "internal_detail"
        if conn.execute("PRAGMA user_version").fetchone()[0] != 2:
            raise ValueError("未対応の historian の形式です")
    elif "collect_events" in tables and "events" not in tables:
        source, query, table, detail = "hub", _HUB, "collect_events", "detail"
    else:
        raise ValueError("出来事の DB の種類を特定できません")
    columns = {r[1] for r in conn.execute(f"PRAGMA table_info({table})")}
    has_drops = True
    if "group_key" in columns:
        has_drops = "dropped_detail" in columns
        # 旧い回収には無い列は NULL にする。最後の 1 列は行の破棄か保存の遅れの文。
        late = [*_EXPORTED, *(name if name in columns else "NULL" for name in BREAKDOWN)]
        texts = [name for name in ("dropped_detail", "save_late_detail") if name in columns]
        extra = ", ".join([*late, f"COALESCE({', '.join(texts)}, NULL)" if texts else "NULL"])
        # Hub の出来事の欠けを持ち出さない回収でも、確かめられない。
        has_drops = has_drops and (source != "hub" or "lost_detail" in columns)
    else:
        extra = detail if detail in columns else "NULL"
    return source, query.format(extra=extra), has_drops


def events(db: Path, start_ms: int,
           end_ms: int) -> tuple[str, list[tuple[int, str | None, str]], list[str], bool]:
    """初回接続・切断・復帰、収集の遅れと収集の境界を同じ順序で返す。欠けの有無は警告文と分離する。

    収集の遅れの行だけは 4 列目にグループと数値（と内訳）を持つ。取り出せなければ None。
    捨てた行の数は save_until_stop で見る。
    """
    rows = []
    warnings = []
    with _open(db) as conn:
        source, query, _ = _layout(conn)
        has_gaps = any(hi >= start_ms for _, hi in _gap_ranges(conn, end_ms))
        if has_gaps:
            warnings.append("期間に重なる可能性のあるローカルの出来事の欠けがあります")
        for timestamp, key, kind, *values in conn.execute(query, (start_ms, end_ms)):
            if not isinstance(timestamp, int):
                raise ValueError("出来事の時刻が整数ではありません")
            if kind in ("plc_connected", "plc_disconnected", "plc_reconnected"):
                if not isinstance(key, str) or not re.fullmatch(r"conn:[0-9]+", key):
                    raise ValueError("出来事の接続キーが不正です")
                rows.append((timestamp, key, kind))
            elif kind in LATE:
                if not isinstance(key, str) or not re.fullmatch(r"conn:[0-9]+", key):
                    raise ValueError("出来事の接続キーが不正です")
                rows.append((timestamp, key, kind, _late_info(
                    kind, tuple(values[:len(_EXPORTED) + len(BREAKDOWN)]))))
            elif kind in ("collection_started", "collection_stopped", "abnormal_end"):
                rows.append((timestamp, None, kind))
            if kind in _WARN and _WARN[kind] not in warnings:
                warnings.append(_WARN[kind])
    return source, rows, warnings, has_gaps


def save_until_stop(db: Path, start_ms: int, end_ms: int) -> dict:
    """start_ms から、その運転が止まるまでに捨てた行と書き込みの失敗を数える。

    止まった所は end_ms 以後の最初の収集停止。end_ms の時点で止まっていれば、期間内の最後の
    停止。止まった後に始まった別の運転は含めない。`Collector::stop` は最後の書き出しに成功した
    ときだけ収集停止を記録する（banto-collect の collector.rs）ので、停止の記録は、その時点で
    未確定の行が無いことの証拠になる。停止の記録なしに次の収集が始まった所があれば確かめられない。
    同じ範囲の保存の遅れ（save_late_*）も数えるが、行は失われていないので status には使わない。

    期間内の停止より後から end_ms までに出来事の欠けがあれば、起動し直しの記録が失われたかも
    しれないので、その停止で打ち切らず、次の記録まで読む。欠けを調べる範囲も、少なくとも
    end_ms まで。
    """
    running = None  # 記録が無ければ None（分からない）
    stopped_ms = None
    stop_seen = -(2**62)  # 最後に止まったと記録された時刻
    unclean = entered = cleared = rows = final = unreadable = failures = recoveries = 0
    carried = 0  # 期間の開始の時点で続いている書き込みの失敗
    late = late_unreadable = 0
    late_ms = late_rows = None
    with _open(db) as conn:
        _, query, has_drops = _layout(conn)
        ranges = list(_gap_ranges(conn, end_ms))
        for ts, _, kind, *values in conn.execute(query, (-(2**62), 2**62)):
            if not isinstance(ts, int):
                raise ValueError("出来事の時刻が整数ではありません")
            if ts < start_ms:
                if kind in ("collection_started", "collection_stopped", "abnormal_end"):
                    running = kind == "collection_started"
                    carried = 0
                    if not running:
                        stop_seen = ts
                elif kind == "append_failure_entered":
                    carried += 1
                elif kind == "append_failure_cleared":
                    carried = max(carried - 1, 0)
                continue
            if ts >= end_ms and running is False:
                if not (stop_seen < end_ms
                        and any(hi >= max(start_ms, stop_seen) for _, hi in ranges)):
                    break
                running, stopped_ms = None, None
            if kind == "collection_stopped":
                running, stopped_ms, stop_seen = False, ts, ts
            elif kind in ("collection_started", "abnormal_end"):
                # どちらも次の起動の側の記録。前の運転に停止の記録が無かったことが分かる。
                if running or (running is None and (ts >= end_ms or kind == "abnormal_end")):
                    unclean += 1
                running, stopped_ms = kind == "collection_started", None
                if not running:
                    stop_seen = ts
                if ts >= end_ms:
                    break
            elif kind == "save_dropped_entered":
                entered += 1
            elif kind == "save_dropped_cleared":
                cleared += 1
                match = _DROPPED.fullmatch(values[-1]) if isinstance(values[-1], str) else None
                if match:
                    rows += int(match[1])
                    final += int(match[2] or 0)
                else:
                    unreadable += 1
            elif kind in _SAVE_LATE:
                late += kind == "save_late_entered"
                match = (_SAVE_LATE[kind].fullmatch(values[-1])
                         if isinstance(values[-1], str) else None)
                if match:
                    late_ms = max(late_ms or 0, int(match[1]))
                    late_rows = max(late_rows or 0, int(match[2]))
                else:
                    late_unreadable += 1
            elif kind == "append_failure_entered":
                failures += 1
            elif kind == "append_failure_cleared":
                recoveries += 1
        until = 2**62 if stopped_ms is None else max(end_ms, stopped_ms + 1)
        has_gaps = any(hi >= start_ms for _, hi in _gap_ranges(conn, until))

    reasons = []
    if unclean:
        reasons.append("収集停止の記録がないまま、次の収集が始まっています")
    elif stopped_ms is None:
        reasons.append("収集停止の記録がありません")
    if entered > cleared:
        reasons.append("終わりの記録がない行の破棄があります（捨てた行の数は不明）")
    if unreadable:
        reasons.append("捨てた行の数を読み取れない記録があります")
    if not has_drops:
        reasons.append("行の破棄か出来事の欠けを持ち出さない旧い回収の記録です")
    if has_gaps:
        reasons.append("出来事の欠けがあり、行の破棄や失敗の記録が失われている可能性があります")
    if rows or failures or recoveries or carried:
        status = "failed"
    else:
        status = "unconfirmed" if reasons else "confirmed"
    return {
        "status": status,
        "stopped_ms": stopped_ms,
        "dropped_rows": rows,
        "dropped_rows_at_final_flush": final,
        "append_failures_open_at_start": carried,
        "append_failures": failures,
        "append_recoveries": recoveries,
        "save_late": late,
        "max_save_late_ms": late_ms,
        "max_save_late_rows": late_rows,
        "save_late_unreadable": late_unreadable,
        "unconfirmed_reasons": reasons,
    }
