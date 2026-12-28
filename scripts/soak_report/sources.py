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


def _gap_ranges(conn: sqlite3.Connection, end_ms: int) -> Iterator[tuple[int, int]]:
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
    """end_ms より前に始まるローカルの出来事の欠け。欠けの表が無い Hub は常に空。"""
    with _open(db) as conn:
        if not conn.execute("SELECT 1 FROM sqlite_schema WHERE name='event_gaps'").fetchone():
            return []
        return list(_gap_ranges(conn, end_ms))


LATE = ("collection_late_entered", "collection_late_cleared")
# 詳細文の固定書式（banto-collect の task.rs）。全文が一致しなければ使わない。
# 同じ書式の解釈が scripts/kt_soak/Export-Soak.ps1 にもある。
_NUM = "([0-9]{1,18})"
_GROUP = "グループ (grp:[0-9]{1,18}) "
_DETAIL = {
    "collection_late_entered": (
        re.compile(f"{_GROUP}の読み始めが予定より {_NUM}ms 遅れました（境界 [0-9]{{1,18}}ms）"),
        ("late_ms",),
    ),
    "collection_late_cleared": (
        re.compile(f"{_GROUP}の読み始めの遅れ(?:が収まりました|が続いたまま収集を止めました)"
                   f"（超えた回数 {_NUM}、最大 {_NUM}ms、飛ばした刻み {_NUM}）"),
        ("over_count", "max_late_ms", "skipped"),
    ),
}
_EXPORTED = ("group_key", "late_ms", "over_count", "max_late_ms", "skipped")

# 行の破棄の終わり（banto-collect の save.rs）。理由の文は使わない。回収
# （Export-Soak.ps1）は数だけで組み立て直した文を dropped_detail 列に入れる。
_DROPPED = re.compile(
    f"行を捨てる状態が終わりました（捨てた行 {_NUM}"
    f"(?:。うち最後の書き出しの失敗で {_NUM}(?:: .*)?)?）", re.DOTALL)


def _drop_warnings(entered: int, cleared: list) -> list[str]:
    """捨てた行の合計。cleared は終わりの記録の詳細文。"""
    matches = [_DROPPED.fullmatch(v) if isinstance(v, str) else None for v in cleared]
    found = [m for m in matches if m]
    out = []
    if found:
        total = sum(int(m[1]) for m in found)
        final = sum(int(m[2] or 0) for m in found)
        out.append(f"期間中に捨てた行は {total} 行です（うち最後の書き出しの失敗で {final} 行）")
    if len(found) < len(matches):
        out.append("捨てた行の数を読み取れない記録があります")
    if entered > len(cleared):
        out.append("期間内に終わりの記録がない行の破棄があります（捨てた行の数は不明）")
    return out


def _late_info(kind: str, values: tuple) -> dict | None:
    """回収で取り出した列、または詳細文 1 列から、遅れのグループと数値を作る。"""
    pattern, names = _DETAIL[kind]
    if len(values) == 1:
        match = pattern.fullmatch(values[0]) if isinstance(values[0], str) else None
        if match is None:
            return None
        group, *numbers = match.groups()
        return {"group": group, **dict(zip(names, map(int, numbers)))}
    row = dict(zip(_EXPORTED, values))
    group = row["group_key"]
    if not isinstance(group, str) or not re.fullmatch(r"grp:[0-9]+", group):
        return None
    if any(type(row[name]) is not int or row[name] < 0 for name in names):
        return None
    return {"group": group, **{name: row[name] for name in names}}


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
    "abnormal_end": "期間中に異常終了が記録されています",
}


def events(db: Path, start_ms: int,
           end_ms: int) -> tuple[str, list[tuple[int, str | None, str]], list[str], bool]:
    """初回接続・切断・復帰、収集の遅れと収集の境界を同じ順序で返す。欠けの有無は警告文と分離する。

    収集の遅れの行だけは 4 列目にグループと数値を持つ。取り出せなければ None。
    """
    rows = []
    warnings = []
    has_gaps = False
    drops_entered = 0
    drops_cleared = []
    with _open(db) as conn:
        tables = {r[0] for r in conn.execute("SELECT name FROM sqlite_schema WHERE type='table'")}
        if "events" in tables and "collect_events" not in tables:
            source, query, table, detail = "chronogazer", _HISTORIAN, "events", "internal_detail"
            if conn.execute("PRAGMA user_version").fetchone()[0] != 2:
                raise ValueError("未対応の historian の形式です")
            has_gaps = any(hi >= start_ms for _, hi in _gap_ranges(conn, end_ms))
            if has_gaps:
                warnings.append("期間に重なる可能性のあるローカルの出来事の欠けがあります")
        elif "collect_events" in tables and "events" not in tables:
            source, query, table, detail = "hub", _HUB, "collect_events", "detail"
        else:
            raise ValueError("出来事の DB の種類を特定できません")
        columns = {r[1] for r in conn.execute(f"PRAGMA table_info({table})")}
        if "group_key" in columns:
            extra = ", ".join(_EXPORTED)
            extra += ", dropped_detail" if "dropped_detail" in columns else ", NULL"
        else:
            extra = detail if detail in columns else "NULL"
        for timestamp, key, kind, *values in conn.execute(query.format(extra=extra), (start_ms, end_ms)):
            if not isinstance(timestamp, int):
                raise ValueError("出来事の時刻が整数ではありません")
            if kind in ("plc_connected", "plc_disconnected", "plc_reconnected"):
                if not isinstance(key, str) or not re.fullmatch(r"conn:[0-9]+", key):
                    raise ValueError("出来事の接続キーが不正です")
                rows.append((timestamp, key, kind))
            elif kind in LATE:
                if not isinstance(key, str) or not re.fullmatch(r"conn:[0-9]+", key):
                    raise ValueError("出来事の接続キーが不正です")
                rows.append((timestamp, key, kind, _late_info(kind, tuple(values[:len(_EXPORTED)]))))
            elif kind in ("collection_started", "collection_stopped", "abnormal_end"):
                rows.append((timestamp, None, kind))
            elif kind == "save_dropped_entered":
                drops_entered += 1
            elif kind == "save_dropped_cleared":
                drops_cleared.append(values[-1])
            if kind in _WARN and _WARN[kind] not in warnings:
                warnings.append(_WARN[kind])
    warnings.extend(_drop_warnings(drops_entered, drops_cleared))
    return source, rows, warnings, has_gaps
