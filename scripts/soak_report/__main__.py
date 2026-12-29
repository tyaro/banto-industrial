"""python -m scripts.soak_report で連続運転の実測値を出力する。"""

import argparse
import json
from pathlib import Path
import re
import sqlite3
import sys

from . import metrics, sources


def arguments():
    parser = argparse.ArgumentParser(
        description="連続運転の記録を集計します。時刻は UTC epoch ms、区間は開始を含み終了を含みません。",
        allow_abbrev=False,
    )
    parser.add_argument("--data", required=True, type=Path, help="日別 SQLite のディレクトリ")
    parser.add_argument("--events", type=Path, help="イベント DB（省略時は未測定）")
    parser.add_argument("--start-ms", type=int, required=True, help="初回収集予定時刻")
    parser.add_argument("--end-ms", type=int, required=True, help="集計終了時刻")
    parser.add_argument("--group", action="append", required=True, metavar="grp:1=1000",
                        help="グループと周期 (ms)。複数指定可")
    parser.add_argument("--exclude", action="append", default=[], metavar="START:END",
                        help="意図した断線の区間。複数指定可")
    parser.add_argument("--late-ms", type=int, required=True, help="遅延と数える境界 (ms、超過時)")
    parser.add_argument("--format", choices=["markdown", "json"], default="markdown")
    args = parser.parse_args()
    if not args.data.is_dir() or (args.events is not None and not args.events.is_file()):
        parser.error("--data はディレクトリ、--events はファイルを指定してください")
    if args.start_ms >= args.end_ms or args.late_ms < 0:
        parser.error("開始は終了より前、--late-ms は 0 以上にしてください")

    groups = {}
    for item in args.group:
        if not re.fullmatch(r"grp:[1-9][0-9]*=[1-9][0-9]*", item):
            parser.error("--group は grp:1=1000 の形で正の ID と周期を指定してください")
        key, period = item.split("=")
        if key in groups:
            parser.error("同じグループを複数指定できません")
        groups[key] = int(period)
        if (args.end_ms - args.start_ms) % groups[key]:
            parser.error("集計時間は各グループの周期の整数倍にしてください")

    exclusions = []
    for item in args.exclude:
        if not re.fullmatch(r"-?[0-9]+:-?[0-9]+", item):
            parser.error("--exclude は START:END の形で指定してください")
        start, end = map(int, item.split(":"))
        if not args.start_ms <= start < end <= args.end_ms:
            parser.error("除外区間は集計期間内に収まる正の長さにしてください")
        exclusions.append((start, end))
    exclusions.sort()
    if any(b > c for (_, b), (c, _) in zip(exclusions, exclusions[1:])):
        parser.error("除外区間が重複しています")
    return args, groups, exclusions


def saving_text(saving):
    if saving["status"] == "confirmed":
        return "確認済み: 捨てた行 0"
    if saving["status"] == "failed":
        return (f"不合格の扱い: 捨てた行 {saving['dropped_rows']}"
                f"（うち最後の書き出しの失敗で {saving['dropped_rows_at_final_flush']}）、"
                f"書き込みの失敗 {saving['append_failures_open_at_start'] + saving['append_failures']} 回"
                f"・復帰 {saving['append_recoveries']} 回")
    return "未確認: 捨てた行が 0 とは確かめられません（合格でも不合格でもない）"


def report(args, groups, exclusions):
    start, end = args.start_ms, args.end_ms
    results = {}
    for key, period in groups.items():
        rows = sources.samples(args.data, key, period, start, end)
        summary = metrics.summarize_group(rows, start, end, period, exclusions, args.late_ms)
        results[key] = {"period_ms": period, **summary}

    source = connections = lateness = saving = None
    connection_status = "unmeasured"
    warnings = []
    if args.events is not None:
        source, events, warnings, has_gaps = sources.events(args.events, start, end)
        connection_status = "incomplete" if has_gaps else "observed"
        connections = metrics.summarize_events(
            (row for row in events if row[2] not in sources.LATE), exclusions)
        before = sources.events(args.events, -(2**62), start)[1]
        lateness = metrics.summarize_lateness(before + events, start, sources.gaps(args.events, end))
        warnings.extend(f"収集の遅れの欄は不完全。{reason}" for reason in lateness["incomplete_reasons"])
        if lateness["open_at_start"]:
            warnings.append("集計開始の時点で収集の遅れが続いていました")
        saving = sources.save_until_stop(args.events, start, end)
        if saving["status"] != "confirmed":
            warnings.append(f"停止までの保存。{saving_text(saving)}")
    return {
        "start_ms": start,
        "end_ms": end,
        "late_ms": args.late_ms,
        "exclusions": exclusions,
        "groups": results,
        "connections": connections,
        "connection_status": connection_status,
        "lateness": lateness,
        "save_until_stop": saving,
        "event_source": source,
        "warnings": warnings,
    }


def markdown(data):
    excluded = "、".join(f"[{a}, {b})" for a, b in data["exclusions"])
    lines = [
        "# 連続運転の実測値",
        "",
        f"- 集計期間 (UTC epoch ms) [{data['start_ms']}, {data['end_ms']})",
        f"- 除外区間 (UTC epoch ms) {excluded or 'なし'}",
        f"- 遅延の基準は除外後の枠の開始から先頭行まで {data['late_ms']} ms 超",
        "",
        "除外区間に丸ごと収まる枠だけを除きます。NULL を含む行も行数に含めます。合否は判定しません。",
    ]

    def table(key, values, labels):
        lines.extend(["", f"## {key}", "", "| 項目 | 実測 |", "| --- | ---: |"])
        for name, label in labels.items():
            value = values[name]
            lines.append(f"| {label} | {value if value is not None else '－'} |")

    for group, summary in data["groups"].items():
        table(group, summary, {
            "period_ms": "周期 (ms)",
            "slots": "枠数",
            "rows": "行数",
            "missing": "行の無い枠",
            "duplicate_slots": "同じ枠に 2 行以上",
            "extra_rows": "各枠の 2 行目以降の行数",
            "longest_missing_start_ms": "最長欠測の開始 (UTC epoch ms)",
            "longest_missing_ms": "最長欠測 (ms)",
            "max_interval_ms": "隣接行の最大間隔 (ms)",
            "null_rows": "NULL を含む行",
            "excluded_slots": "除いた枠",
            "slots_after": "除外後の枠数",
            "missing_after": "除外後の欠測枠数",
            "missing_pct_after": "除外後の欠測率 (%)",
            "longest_missing_after_start_ms": "除外後の最長欠測の開始 (UTC epoch ms)",
            "longest_missing_after_ms": "除外後の最長欠測 (ms)",
            "null_rows_after": "除外後の NULL を含む行",
            "max_delay_ms": "除外後の最大遅延 (ms)",
            "p95_delay_ms": "除外後の遅延 p95 (ms、nearest-rank)",
            "p99_delay_ms": "除外後の遅延 p99 (ms、nearest-rank)",
            "late_slots": "除外後の遅延枠数",
        })

    lines.extend(["", "## 接続イベント", ""])
    if data["connections"] is None:
        lines.append("未測定（イベント DB の指定なし）")
    else:
        lines.append(f"記録元 {data['event_source']}")
        incomplete = data["connection_status"] == "incomplete"
        if incomplete:
            lines.append("**不完全（出来事の欠けあり）**。接続の判定は未測定。記録された分だけを参考に示します。")
        elif not data["connections"]:
            lines.append("期間内の切断・再接続記録なし")
        for key, summary in data["connections"].items():
            starts = "、".join(map(str, summary["unconfirmed_since_ms"]))
            table(f"{key}（不完全）" if incomplete else key, {**summary, "starts": starts or None}, {
                "disconnects": "切断回数",
                "unplanned_disconnects": "意図しない切断回数",
                "reconnects": "再接続回数",
                "unmatched_reconnects": "対応する切断のない再接続回数",
                "repeated_disconnects": "切断中の追加の切断回数",
                "starts": "前の収集区間で復帰未確認の切断開始 (UTC epoch ms)",
                "open_since_ms": "未復旧の切断開始 (UTC epoch ms)",
                "max_outage_ms": "最長切断時間 (ms)",
                "max_recovery_ms": "予定断線の終了から再接続までの最大時間 (ms)",
            })
    lines.extend(["", "## 収集の遅れ", ""])
    late = data["lateness"]
    if late is None:
        lines.append("未測定（イベント DB の指定なし）")
    else:
        title = "収集の遅れ"
        missing = None
        if late["incomplete_reasons"]:
            lines.append("**不完全**。記録された分だけを参考に示し、組から出せない値は未測定とします。")
            title += "（不完全）"
            missing = "未測定"
        lines.append("1 回は遅れの始まりから復帰までのひとまとまりで、遅れた読み取りの数ではありません。"
                     "復帰は遅れの無い状態が約 1 分続くか収集を止めたときに記録されます。"
                     "継続時間は遅れの大きさではありません。超えた回数と飛ばした刻みは復帰の記録の合計で、"
                     "未復帰のぶんは入りません。"
                     "この出来事を記録しない版の記録では 0 になり、遅れがなかったという意味ではありません。"
                     "内訳の 3 つの合計が最大の遅れです。見張りの遅れは合計に入らず、同じ時間帯に遅れて"
                     "いれば PC かプロセスの側、遅れていなければ PLC・通信・ドライバーの側を疑う目印です"
                     "（断定はできません）。")
        starts = late["unclosed_since_ms"]
        unclosed = None
        if starts is not None:
            unclosed = f"未復帰 {'、'.join(map(str, starts))}" if starts else "なし"
        values = {**late, "unclosed": unclosed,
                  **(late["max_late_breakdown"] or dict.fromkeys(sources.BREAKDOWN))}
        if late["max_late_breakdown"] and values["pc_stall_ms"] is None:
            values["pc_stall_ms"] = "測れず"
        if missing:
            values = {key: missing if value is None else value for key, value in values.items()}
        table(title + "の回数・時間・大きさ", values, {
            "entered": "遅れが始まった回数",
            "open_at_start": "集計開始の時点で続いていた遅れ",
            "max_duration_ms": "復帰が記録された遅れの最長の継続時間 (ms)",
            "unclosed": "未復帰の遅れの開始 (UTC epoch ms)",
            "unmatched_cleared": "対応する開始のない復帰",
            "cleared_from_before": "開始前からの遅れの復帰（継続時間と下の値に期間前のぶんを含む）",
            "max_late_ms": "最大の遅れ (ms)",
            "plc_ms": "最大の遅れのうち PLC の応答待ち (ms)",
            "wake_ms": "最大の遅れのうち起きるのが遅れた分 (ms)",
            "other_ms": "最大の遅れのうちそのほか (ms)",
            "pc_stall_ms": "最大の遅れのときの見張りの遅れ PC (ms)",
            "runtime_stall_ms": "最大の遅れのときの見張りの遅れ 収集の処理 (ms)",
            "over_count": "境界を超えた回数",
            "skipped": "飛ばした刻み",
        })
    lines.extend(["", "## 停止までの保存", ""])
    saving = data["save_until_stop"]
    if saving is None:
        lines.append("未測定（イベント DB の指定なし）")
    else:
        lines.append(f"**{saving_text(saving)}**")
        lines.extend(f"- {reason}" for reason in saving["unconfirmed_reasons"])
        lines.extend(["", "集計期間の開始から、その運転の収集停止まで（期間の後の停止を含む）の記録です。"
                      "行の破棄を記録しない版の記録では区別できず、確かめたことになりません。"
                      "保存の遅れは記録が遅れただけで行は失われていないので、上の判定には使いません"
                      "（記録しない版では 0）。"])
        table("停止までの保存の記録", saving, {
            "stopped_ms": "収集停止 (UTC epoch ms)",
            "dropped_rows": "記録された捨てた行",
            "dropped_rows_at_final_flush": "うち最後の書き出しの失敗",
            "append_failures_open_at_start": "集計開始の時点で続いていた書き込みの失敗",
            "append_failures": "書き込みの失敗の始まり",
            "append_recoveries": "書き込みの失敗からの復帰",
            "save_late": "保存の遅れの回数",
            "max_save_late_ms": "保存の遅れの最大 (ms)",
            "max_save_late_rows": "保存の遅れの間の保存待ちの最大 (行)",
            "save_late_unreadable": "数値を読み取れない保存の遅れの記録",
        })
    if data["warnings"]:
        lines.extend(["", "## 注意", ""])
        lines.extend(f"- {warning}" for warning in data["warnings"])
    return "\n".join(lines)


def main():
    try:
        args, groups, exclusions = arguments()
        data = report(args, groups, exclusions)
    except (OSError, sqlite3.Error, OverflowError):
        print("入力データを読み込めません。ファイルと時刻を確認してください", file=sys.stderr)
        return 2
    except ValueError as error:
        print(f"入力エラー: {error}", file=sys.stderr)
        return 2
    if args.format == "json":
        print(json.dumps(data, ensure_ascii=False, indent=2, allow_nan=False))
    else:
        print(markdown(data))
    return 0


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    sys.exit(main())
