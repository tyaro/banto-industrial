"""回収後の KT-J4125 の暖機記録から 1 秒周期の参考起点を調べる。"""

import argparse
import json
from pathlib import Path
import re
import sqlite3
import sys

from ..soak_report import sources
from .report import PRODUCTS


def inspect_product(directory, role, start):
    """起点の計算には監視開始前 60 秒だけを使う。監視中の最初の実績には合わせない。"""
    begin = start - 60_000
    groups = set()
    for path, _ in sources._files(directory, begin, start):
        with sources._open(path) as db:
            for key, period in db.execute("SELECT group_key, period_ms FROM tstore_groups"):
                if (not isinstance(key, str) or not re.fullmatch(r"grp:[1-9][0-9]*", key)
                        or not isinstance(period, int) or period <= 0):
                    raise ValueError("グループ ID または周期が不正です")
                groups.add((key, period))

    lines = [f"## {PRODUCTS[role]}"]
    if not groups:
        return lines + ["暖機期間のグループを確認できません。"], None
    if len(groups) > 1:
        lines.append("複数のグループまたは周期があります。構成と位相を個別に確認してください。")
    origin = None
    for key, period in sorted(groups):
        lines.append(f"- {key}、周期 {period} ms")
        if period != 1000:
            lines.append("  対象の 1 秒周期ではありません。")
            continue
        count = nulls = 0
        earliest = latest = None
        for ts, any_null in sources.samples(directory, key, period, begin, start):
            # 初回の遅れを全枠に持ち越さないよう、同じ周期の起点に戻して比較する。
            phase = ts - count * period
            earliest = phase if earliest is None else min(earliest, phase)
            latest = phase if latest is None else max(latest, phase)
            count += 1
            nulls += any_null
        lines.append(f"  暖機 {count} 行（期待 60 行）、NULL を含む行 {nulls} 件。")
        if not count:
            continue
        drift = latest - earliest
        lines.append(f"  暖機の基準 {earliest}、最大ずれ（位相幅）{drift} ms。")
        # 半周期以上ずれると、隣の予定時刻の行と区別できない。
        if count != 60 or nulls or drift * 2 >= period:
            lines.append("  暖機不足・行数不一致・NULL・半周期以上のずれを確認してください。")
        elif len(groups) == 1:
            origin = start + (earliest - start) % period
            lines.append(f"  参考起点 {origin}（監視開始から +{origin - start} ms）")
            lines.append(f"  --{role}-group {key} --{role}-start-ms {origin}")
    return lines, origin


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="停止後の回収ディレクトリ")
    parser.add_argument("--duration-secs", type=int, default=86400,
                        help="集計する秒数。監視期間が足りるかの確認に使う")
    args = parser.parse_args()
    if args.duration_secs <= 0:
        parser.error("秒数は正にしてください")
    hours, rest = divmod(args.duration_secs, 3600)
    length = f"{args.duration_secs} 秒" if rest else f"{hours} 時間"
    try:
        with (args.directory / "measurement.json").open(encoding="utf-8-sig") as stream:
            meta = json.load(stream)
        if not isinstance(meta, dict) or type(meta.get("start_ms")) is not int:
            raise ValueError
        start = meta["start_ms"]
        lines = [
            f"暖機の範囲は UTC epoch ms [{start - 60000}, {start})。",
            "参考起点は暖機の各行で採取時刻から行番号（0 始まり）× 周期を引き、"
            "その最小値を監視開始以降まで整数周期で進めた推定値です。",
            "実際の計画時刻とは異なる可能性があります。遅延や枠境界の判定は参考値です。",
            "監視中の欠測は判定していません。最初の実績に起点を合わせず、別途 report で確認してください。",
        ]
        ready = True
        for role in PRODUCTS:
            section, origin = inspect_product(args.directory / role / "data", role, start)
            lines.extend(["", *section])
            if origin is None:
                lines.append("参考起点を提示できません。")
                ready = False
            elif (type(meta.get("end_ms")) is not int or type(meta.get("duration_seconds")) is not int
                  or origin + args.duration_secs * 1000 > min(meta["end_ms"], start + meta["duration_seconds"] * 1000)):
                lines.append(f"この起点から {length}分の監視期間を確認できません。")
    except (OSError, ValueError, sqlite3.Error, OverflowError):
        print("測定情報、日別 DB とグループの構成を確認してください。", file=sys.stderr)
        return 2
    print("\n".join(lines))
    return 0 if ready else 2


if __name__ == "__main__":
    sys.exit(main())
