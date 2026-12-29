#Requires -Version 5.1
# 開発 PC 用。合成した 24 時間分と 72 時間分の記録を回収し、実際の CLI で集計する。
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$checks = @{}
function Get-Service {
    [CmdletBinding()]
    param([string]$Name)
    if (!$checks.ContainsKey($Name)) { throw '試験対象外のサービス照会です。' }
    $checks[$Name]++
    [pscustomobject]@{ ServiceName=$Name; Status='Stopped' }
}
function Assert-Contains([string]$Text, [string[]]$Fragments) {
    foreach ($fragment in $Fragments) {
        if (!$Text.Contains($fragment)) { throw "集計結果に見つかりません: $fragment" }
    }
}

foreach ($seconds in 86400, 259200) {
    $hours = $seconds / 3600
    $checks.MockHub = 0
    $checks.MockChrono = 0
    $base = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
    $name = 'KT 結合試験 ' + [guid]::NewGuid().ToString('N')
    $root = (New-Item -ItemType Directory -Path (Join-Path $base $name)).FullName
    $out = Join-Path $root 'export'
    $savedConsole = [Console]::OutputEncoding
    $savedOutput = $OutputEncoding
    Push-Location (Join-Path $PSScriptRoot '..\..')
    try {
        # Windows PowerShell 5.1 のパイプの送受信を両方とも UTF-8 にする。
        [Console]::OutputEncoding = $OutputEncoding = [Text.UTF8Encoding]::new($false)
        $origins = @'
from contextlib import closing
from datetime import datetime, timedelta, timezone
from pathlib import Path
import csv, json, sqlite3, sys
from scripts.soak_report.test_sources import make_hub, make_historian, cleared_detail, entered_detail

p = Path(sys.argv[1])
for folder in ("measure", "hub", "chrono/events"):
    (p / folder).mkdir(parents=True)
start = int(datetime(2026, 12, 1, 12, tzinfo=timezone(timedelta(hours=9))).timestamp() * 1000)
length = int(sys.argv[2])
duration = length + 120
meta = dict(start_ms=start, end_ms=start + duration*1000, duration_seconds=duration,
            interval_seconds=60, elapsed_ms=duration*1000, status="completed", clock_changed=False,
            samples=duration//60 + 1, hub_service="MockHub", chrono_service="MockChrono")
(p / "measure/measurement.json").write_text(json.dumps(meta), encoding="utf-8")
with (p / "measure/resources.csv").open("w", encoding="utf-8-sig", newline="") as f:
    writer = csv.writer(f, quoting=csv.QUOTE_ALL)
    writer.writerow("epoch_ms elapsed_ms role service state pid started_ms stopped restarted "
                     "cpu_pct working_set_bytes private_bytes handles free_bytes data_bytes error".split())
    for t in range(0, duration+1, 60):
        for role in ("hub", "chrono"):
            # ChronoGazer は 1 時間後に PID を再利用して再起動。
            restart = role == "chrono" and t >= 3600
            writer.writerow([start+t*1000, t*1000, role, meta[role+"_service"], "Running",
                             42 if role == "hub" else 43, start+(3600000 if restart else -300000),
                             0, int(restart and t == 3600), "" if t == 0 or (restart and t == 3600) else 2,
                             64*2**20, 32*2**20, 120, 10**10-t*100, t*100, ""])

def samples(role, origin, begin, end):
    for i in range(begin, end):
        if role == "hub" and i in (0, 3600):
            continue  # 冒頭と途中を 1 枠ずつ欠測。暖機や終了後の行で埋めない。
        values = [0]*16
        values[1] = (65534+i) % 65536  # D10001。65535 → 0 も変化に数える。
        if role == "chrono" and i == 4200:
            values[-1] = None  # 最後の列だけ NULL、D10001 は途切れない。
        yield (origin + i*1000, *values)

for role, group, offset in (("hub", "grp:1", 100), ("chrono", "grp:2", 600)):
    origin = start + offset
    print(origin)
    # 暖機 3 分、JST 正午から 24 時間または 72 時間、その後の余裕 2 分。日別ファイルは 0 時で分ける。
    edges = [-180, *range(43200, length, 86400), duration]
    for day, (first, stop) in enumerate(zip(edges, edges[1:]), 1):
        date = f"202612{day:02}"
        path = p / role / (date+"-001.sqlite3")
        with closing(sqlite3.connect(path)) as db, db:
            db.executescript("""
                CREATE TABLE tstore_meta(key TEXT PRIMARY KEY, value TEXT);
                CREATE TABLE tstore_groups(group_key TEXT PRIMARY KEY, group_name TEXT,
                                           period_ms INTEGER, table_name TEXT);
                CREATE TABLE tstore_columns(group_key TEXT, column_name TEXT, column_index INTEGER,
                                            tag_key TEXT, tag_name TEXT, data_type TEXT, unit TEXT, decimals INTEGER);
            """)
            db.executemany("INSERT INTO tstore_meta VALUES (?,?)", [("format_version","1"),("local_date",date)])
            db.execute("INSERT INTO tstore_groups VALUES (?, 'Read1s', 1000, 'samples_1')", (group,))
            db.executemany("INSERT INTO tstore_columns VALUES (?,?,?,?,?,'u16',NULL,0)",
                           [(group,f"c{i+1}",i,f"tag:{i+1}",f"D{10000+i}") for i in range(16)])
            columns = ",".join(f"c{i+1} REAL" for i in range(16))
            db.execute(f"CREATE TABLE samples_1(ptime INTEGER PRIMARY KEY,{columns})")
            db.executemany("INSERT INTO samples_1 VALUES ("+",".join(["?"]*17)+")",
                           samples(role, origin, first, stop))
    events = [(origin-1000, "conn:1", "plc_disconnected"),
              (origin+3600000, "conn:1", "plc_disconnected"),
              (origin+3601250, "conn:1", "plc_reconnected"),
              (origin+length*1000, "conn:1", "plc_disconnected"),
              (origin+7200000, "conn:1", "collection_late_entered", entered_detail(group, 600, (590, 0, 10, 0, 0))),
              (origin+7262000, "conn:1", "collection_late_cleared", cleared_detail(group, 1, 600, 0, why=(590, 0, 10, 0, 0)))]
    if role == "hub":
        make_hub(p / "settings.sqlite3", events)
    else:
        make_historian(p / "chrono/events/events.sqlite3", events)
'@ | python -X utf8 -B - $root $seconds
        if ($LASTEXITCODE -or $origins.Count -ne 2) { throw '試験データの生成失敗' }

        $messages = @(& "$PSScriptRoot\Export-Soak.ps1" -MeasurementDir "$root\measure" -HubDataDir "$root\hub" `
            -ChronoDataDir "$root\chrono" -HubDb "$root\settings.sqlite3" -OutputDir $out)
        if ($messages[-1] -cne "回収が完了しました。公開せず保護して保管してください: $out") { throw '通常回収の終了表示が不正です。' }
        if ($checks.MockHub -ne 2 -or $checks.MockChrono -ne 2) { throw '回収前後の停止確認不足' }
        $inspect = python -X utf8 -B -m scripts.kt_soak.inspect_run $out --duration-secs $seconds
        if ($LASTEXITCODE) { throw '暖機の検査失敗' }
        Assert-Contains ($inspect -join "`n") @("--hub-group grp:1 --hub-start-ms $($origins[0])",
                                               "--chrono-group grp:2 --chrono-start-ms $($origins[1])")
        $lines = python -X utf8 -B -m scripts.kt_soak.report $out --duration-secs $seconds --late-ms 100 `
            --hub-group grp:1 --hub-start-ms $origins[0] --chrono-group grp:2 --chrono-start-ms $origins[1]
        if ($LASTEXITCODE) { throw "$hours 時間の集計失敗" }
        $text = $lines -join "`n"
        if ($text -match '未測定|監視に欠け|時計変更|短縮集計|SECRET') { throw '集計範囲または回収対象の異常' }
        Assert-Contains $text @("採取 $($seconds / 60 + 3) 点", 'Hub grp:1 の欠測 2 枠、NULL を含む行 0 行',
            'ChronoGazer grp:2 の欠測 0 枠、NULL を含む行 1 行', 'ChronoGazer の停止・非稼働 0 点、再起動検知 1 点')
        $parts = $text -split '## (?:Hub|ChronoGazer) の収集・接続'
        Assert-Contains $parts[1] @("| 行数 | $($seconds - 2) |", "D10001 は $($seconds - 4) 回変化", "| 最長欠測の開始 (UTC epoch ms) | $($origins[0]) |")
        Assert-Contains $parts[2] @("| 行数 | $seconds |", "D10001 は $($seconds - 1) 回変化")
        foreach ($part in $parts[1..2]) {
            Assert-Contains $part @("| 枠数 | $seconds |", '| 遅れが始まった回数 | 1 |', '| 最大の遅れのうち PLC の応答待ち (ms) | 590 |', '| 復帰が記録された遅れの最長の継続時間 (ms) | 62000 |', '| 切断回数 | 1 |', '| 再接続回数 | 1 |', '| 最長切断時間 (ms) | 1250 |')
        }
        # 最終 CSV は確定したが、進捗 JSON が 1 回前のまま置換に失敗した場合。
        $json = "$root\measure\measurement.json"
        $meta = & "$PSScriptRoot\Read-Measurement.ps1" -MeasurementDir "$root\measure"
        $meta.status = 'running'
        $meta.samples--
        $meta.elapsed_ms -= 60000
        $meta.end_ms -= 60000
        [IO.File]::WriteAllText($json, ($meta | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
        $before = @{}
        foreach ($file in 'measurement.json','resources.csv') {
            $before[$file] = (Get-FileHash -LiteralPath "$root\measure\$file").Hash
        }
        $recovered = "$root\recovered"
        $messages = @(& "$PSScriptRoot\Export-Soak.ps1" -MeasurementDir "$root\measure" -HubDataDir "$root\hub" `
            -ChronoDataDir "$root\chrono" -HubDb "$root\settings.sqlite3" -OutputDir $recovered `
            -RecoverUnconfirmed -WarningVariable warnings)
        if ($messages[-1] -cne "測定完了未確認として回収しました。公開せず保護して保管してください: $recovered") { throw '完了未確認での回収の終了表示が不正です。' }
        Assert-Contains ($warnings -join "`n") @('完了未確認')
        if ($checks.MockHub -ne 4 -or $checks.MockChrono -ne 4) { throw '救済回収前後の停止確認不足' }
        foreach ($folder in "$root\measure",$recovered) {
            foreach ($file in $before.Keys) {
                if ((Get-FileHash -LiteralPath "$folder\$file").Hash -ne $before[$file]) { throw "原本と不一致: $file" }
            }
        }
        $lines = python -X utf8 -B -m scripts.kt_soak.report $recovered --duration-secs $seconds --late-ms 100 `
            --hub-group grp:1 --hub-start-ms $origins[0] --chrono-group grp:2 --chrono-start-ms $origins[1]
        if ($LASTEXITCODE) { throw '完了未確認の集計失敗' }
        Assert-Contains ($lines -join "`n") @('監視の完了または予定時間の到達を確認できません','監視に欠け')
        Write-Output "KT-J4125 Export/Inspect/Report OK ($hours 時間、PowerShell $($PSVersionTable.PSVersion))"
    } finally {
        [Console]::OutputEncoding = $savedConsole
        $OutputEncoding = $savedOutput
        Pop-Location
        if ($root -eq [IO.Path]::Combine($base, $name) -and [IO.Path]::GetFileName($root) -eq $name) {
            Remove-Item -LiteralPath $root -Recurse -Force
        }
    }
}
