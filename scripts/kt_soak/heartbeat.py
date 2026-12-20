"""記録済み D10001 の変化を各製品の 1 秒枠内で調べる。PLC には接続しない。"""

from contextlib import ExitStack
import heapq
from pathlib import Path
import re

from ..soak_report.sources import _files, _open


def _samples(directory, group, start, end):
    # 通常の集計で検証済みの日別 DB を再読。列の配置はファイルごとに引き直す。
    with ExitStack() as stack:
        streams = []
        for path, _ in _files(directory, start, end):
            db = stack.enter_context(_open(path))
            result = db.execute(
                "SELECT table_name FROM tstore_groups WHERE group_key=? AND period_ms=1000",
                (group,),
            ).fetchone()
            if not result:
                continue
            table = result[0]
            if not isinstance(table, str) or not re.fullmatch(r"samples_[1-9][0-9]*", table):
                raise ValueError("採取表名が不正です")
            window = f"FROM {table} WHERE ptime >= ? AND ptime < ?"
            probe = db.execute(f"SELECT * {window} LIMIT 1", (start, end))
            if not probe.fetchone():
                continue
            if not db.execute("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='tstore_columns'").fetchone():
                yield None
                return
            columns = db.execute(
                "SELECT column_name FROM tstore_columns WHERE group_key=? AND tag_name='D10001'",
                (group,),
            ).fetchall()
            if len(columns) != 1:
                yield None
                return
            column = columns[0][0]
            if not isinstance(column, str) or not re.fullmatch(r"c[1-9][0-9]*", column):
                raise ValueError("採取列名が不正です")
            if column not in {item[0] for item in probe.description}:
                yield None
                return
            streams.append(db.execute(f"SELECT ptime, {column} {window} ORDER BY ptime", (start, end)))
        yield from heapq.merge(*streams, key=lambda row: row[0])


def summarize(directory: Path, group: str, start: int, end: int):
    """連続する有効な観測の間だけ比較し、欠測枠・NULL をまたがない。"""
    prev_time = prev_value = run_start = None
    changes = pairs = longest = 0
    for sample in _samples(directory, group, start, end):
        if sample is None:
            return None
        time, value = sample
        if value is None:
            prev_value = None
            continue
        if not isinstance(value, (int, float)) or not (0 <= value <= 65535 and value == int(value)):
            return None
        slot = (time - start) // 1000
        if prev_value is None or slot > (prev_time - start) // 1000 + 1:
            run_start = time
        elif time == prev_time:
            if value != prev_value:
                return None  # 同一時刻に異なる値があり、順序を決められない
        else:
            pairs += 1
            if value == prev_value:
                longest = max(longest, time - run_start)
            else:
                changes += 1  # 65535 → 0 も通常の変化
                run_start = time
        prev_time, prev_value = time, value
    return (changes, longest) if pairs else None
