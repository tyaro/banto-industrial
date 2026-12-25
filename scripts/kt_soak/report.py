"""KT-J4125 から回収した停止後のコピーを開発 PC で集計する。"""

import argparse
import csv
import json
import math
from pathlib import Path
import re
import sqlite3
import statistics
import sys

from ..soak_report.__main__ import markdown, report
from . import heartbeat


PRODUCTS = {"hub": "Hub", "chrono": "ChronoGazer"}
FIELDS = {
    "working_set_bytes": "ワーキングセット (MiB)",
    "private_bytes": "プライベート (MiB)",
    "cpu_pct": "CPU (%)",
    "handles": "ハンドル",
    "data_bytes": "データ (MiB)",
    "free_bytes": "ディスク空き (MiB)",
}


def arguments():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("directory", type=Path, help="回収ディレクトリ")
    parser.add_argument("--duration-secs", type=int, default=86400, help="両製品の集計秒数")
    parser.add_argument("--estimated-starts", action="store_true", help="暖機中の記録から推定した起点を使用")
    parser.add_argument("--late-ms", required=True, type=int, help="遅延の境界 (ms)")
    for role in PRODUCTS:
        parser.add_argument(f"--{role}-start-ms", required=True, type=int, help="初回予定 UTC epoch ms")
        parser.add_argument(f"--{role}-group", required=True, action="append",
                            metavar="grp:1", help="1 秒周期のグループ。複数指定可")
    args = parser.parse_args()
    if args.duration_secs <= 0 or args.late_ms < 0:
        parser.error("秒数は正、遅延の境界は 0 以上にしてください")
    for role in PRODUCTS:
        groups = getattr(args, f"{role}_group")
        if len(set(groups)) != len(groups) or any(not re.fullmatch(r"grp:[1-9][0-9]*", g) for g in groups):
            parser.error("グループは grp:1 の形式で重複なく指定してください")
    return args


def read_monitor(directory):
    with (directory / "measurement.json").open(encoding="utf-8-sig") as stream:
        meta = json.load(stream)
    if not isinstance(meta, dict) or any(
        type(meta.get(key)) is not int for key in
        ("start_ms", "end_ms", "duration_seconds", "interval_seconds", "elapsed_ms", "samples")
    ):
        raise ValueError("監視の開始・終了と経過時間を確認できません")
    if min(meta["duration_seconds"], meta["interval_seconds"]) <= 0:
        raise ValueError("監視の期間・周期が不正です")
    rows = {role: [] for role in PRODUCTS}
    with (directory / "resources.csv").open(encoding="utf-8-sig", newline="") as stream:
        for row in csv.DictReader(stream, strict=True):
            role = row["role"]
            if role not in rows or not row["service"] or row["service"] != meta[role + "_service"]:
                raise ValueError("対象サービスが一致しません")
            for key in ("epoch_ms", "elapsed_ms"):
                row[key] = int(row[key])
            for key in FIELDS:
                value = row[key]
                if value == "":
                    row[key] = None
                    continue
                number = float(value) if key == "cpu_pct" else int(value)
                if number < 0 or not math.isfinite(number):
                    raise ValueError("資源値が不正です")
                row[key] = number / 2**20 if key.endswith("_bytes") else number
            rows[role].append(row)
    return meta, rows


def resource_table(role, rows, meta, alerts):
    name = PRODUCTS[role]
    interval = meta["interval_seconds"] * 1000
    elapsed = [row["elapsed_ms"] for row in rows]
    gaps = [b - a for a, b in zip(elapsed, elapsed[1:])]
    missed = sum(gap > interval * 1.5 for gap in gaps)
    if (not rows or len(rows) != meta["samples"] or missed or min(gaps, default=1) <= 0
            or elapsed[0] != 0 or abs(elapsed[-1] - meta["elapsed_ms"]) > interval / 2):
        alerts.append(f"{name} の監視に欠け、時刻の重複・逆行または採取数の不一致")
    if any(abs(row["epoch_ms"] - meta["start_ms"] - row["elapsed_ms"]) > 2000 for row in rows):
        alerts.append(f"{name} の監視の UTC と経過時間に 2 秒超のずれ")

    stopped = restarted = errors = 0
    previous = None
    for index, row in enumerate(rows):
        identity = row["pid"], row["started_ms"]
        known = all(identity)
        stopped += row["stopped"] == "1" or row["state"] not in ("Running", "")
        restarted += row["restarted"] == "1" or (known and previous is not None and identity != previous)
        if known:
            previous = identity
        if (row["error"] or not known or not row["state"]
                or any(row[k] not in ("0", "1") for k in ("stopped", "restarted"))
                or any(row[k] is None for k in FIELDS if index or k != "cpu_pct")):
            errors += 1
    if stopped or restarted or errors:
        alerts.append(f"{name} の停止・非稼働 {stopped} 点、再起動検知 {restarted} 点、監視エラー・空欄 {errors} 点")
    lines = [
        f"### {name} の資源", "",
        f"採取 {len(rows)} 点、周期の 1.5 倍を超す間隔 {missed} 回、最大間隔 {max(gaps, default=0)} ms。",
        f"停止・非稼働 {stopped} 点、再起動検知 {restarted} 点、監視エラー・空欄 {errors} 点。", "",
        "| 項目 | 有効点数 | 初回 | 最終 | 最小 | 平均 | 最大 |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]

    def fmt(value):
        return "－" if value is None else f"{value:.2f}"

    for key, label in FIELDS.items():
        values = [row[key] for row in rows if row[key] is not None]
        if values:
            stats = [rows[0][key], rows[-1][key], min(values), statistics.fmean(values), max(values)]
            lines.append(f"| {label} | {len(values)} | " + " | ".join(map(fmt, stats)) + " |")
        else:
            lines.append(f"| {label} | 0 | － | － | － | － | － |")

    lines.extend(["", "1 時間経過後の各時間帯の先頭と最終観測点（MiB）", "",
                  "| 経過 (秒) | ワーキングセット | プライベート |", "| ---: | ---: | ---: |"])
    hour = 0
    for row in rows:
        current = row["elapsed_ms"] // 3_600_000
        if current and (current > hour or row is rows[-1]):
            hour = current
            lines.append(f"| {row['elapsed_ms'] / 1000:.3f} | {fmt(row['working_set_bytes'])} "
                         f"| {fmt(row['private_bytes'])} |")
    if not hour:
        lines.append("| 未測定 | － | － |")
    return "\n".join(lines)


def build(args):
    meta, rows = read_monitor(args.directory)
    start, end = meta["start_ms"], meta["end_ms"]
    duration = meta["duration_seconds"] * 1000
    alerts = []
    if args.estimated_starts:
        alerts.append("参考集計。暖機中の記録を起点の推定に使用したため、"
                      "Hub・ChronoGazer の周期枠と遅延は参考値です")
    if args.duration_secs < 86400:
        alerts.append("短縮集計。24 時間の運転結果として扱えません")
    # 前後の余裕は 120 秒。10 分を超える差は --duration-secs の指定違いとみなす。
    if meta["duration_seconds"] - args.duration_secs > 600:
        alerts.append(f"監視の予定 {meta['duration_seconds']} 秒より短い {args.duration_secs} 秒だけの集計。"
                      "--duration-secs を測定の計画に合わせてください（72 時間は 259200）")
    if meta["status"] != "completed" or meta["elapsed_ms"] < duration or end - start < duration:
        alerts.append("監視の完了または予定時間の到達を確認できません")
    if meta["clock_changed"] is not False or abs(end - start - meta["elapsed_ms"]) > 2000:
        alerts.append("監視中の時計変更または時刻のずれ。UTC 範囲の対応を確認してください")
    if [(r["epoch_ms"], r["elapsed_ms"]) for r in rows["hub"]] != [
            (r["epoch_ms"], r["elapsed_ms"]) for r in rows["chrono"]]:
        alerts.append("両製品の監視時刻が一致しません")
    sections = ["## 資源監視（余裕時間を含む全記録）",
                f"UTC epoch ms [{start}, {end})、予定 {meta['duration_seconds']} 秒、"
                f"経過 {meta['elapsed_ms']} ms、周期 {meta['interval_seconds']} 秒。"]
    for role in PRODUCTS:
        sections.append(resource_table(role, rows[role], meta, alerts))

    for role, name in PRODUCTS.items():
        folder = args.directory / role
        origin = getattr(args, f"{role}_start_ms")
        stop = origin + args.duration_secs * 1000
        sections.append(f"## {name} の収集・接続")
        if origin < start or stop > min(start + duration, end):
            alerts.append(f"{name} の集計期間 [{origin}, {stop}) が監視期間外。未測定")
            sections.append("監視期間外のため集計しません。")
            continue
        events = folder / "events.sqlite3"
        params = argparse.Namespace(data=folder / "data", events=events if events.is_file() else None,
                                    start_ms=origin, end_ms=stop, late_ms=args.late_ms)
        groups = {key: 1000 for key in getattr(args, f"{role}_group")}
        data = report(params, groups, [])
        for group in groups:
            counter = heartbeat.summarize(params.data, group, origin, stop)
            if counter is None:
                alerts.append(f"{name} {group} の D10001 は未測定")
            else:
                changes, longest = counter
                sections.append(f"{group} の D10001 は {changes} 回変化。最長同値期間 {longest} ms"
                                "（欠測枠・NULL をまたがず、65535 → 0 も通常の変化）。")
        if data["event_source"] not in (None, name.lower()):
            raise ValueError("製品とイベント DB が一致しません")
        if data["connection_status"] != "observed":
            alerts.append(f"{name} の接続イベントが未測定または不完全")
        for group, values in data["groups"].items():
            if values["missing"] or values["null_rows"]:
                alerts.append(f"{name} {group} の欠測 {values['missing']} 枠、"
                              f"NULL を含む行 {values['null_rows']} 行")
        alerts.extend(f"{name} の記録。{warning}" for warning in data["warnings"])
        # 通常の集計表を製品ごとに一段下げる。
        sections.append("\n".join("#" + line if line.startswith("#") else line
                                  for line in markdown(data).splitlines()[1:]).strip())

    summary = ["# KT-J4125 連続運転記録", "",
               f"製品別に初回予定から {args.duration_secs} 秒、周期 1 秒。合否は判定しません。"]
    if alerts:
        summary.extend(["", "**要確認（不完全な記録を含む可能性があります）**", ""])
        summary.extend(f"- {text}" for text in alerts)
    return "\n".join(summary) + "\n\n" + "\n\n".join(sections)


def main():
    args = arguments()
    try:
        print(build(args))
    except (OSError, ValueError, KeyError, TypeError, OverflowError, csv.Error, sqlite3.Error):
        print("集計不能。監視記録、回収 DB の形式・製品・周期と指定グループを確認してください。", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    sys.exit(main())
