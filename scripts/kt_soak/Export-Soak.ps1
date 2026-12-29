#Requires -Version 5.1
<#
試験終了後の専用プロファイルから回収する。停止・再起動・チェックポイント処理は行わない。
回収中も停止を保つこと。失敗時は出力を使用せず別の新規フォルダーを指定する。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$MeasurementDir,
    [Parameter(Mandatory)][string]$HubDataDir,
    [Parameter(Mandatory)][string]$ChronoDataDir,
    [Parameter(Mandatory)][string]$HubDb,
    [Parameter(Mandatory)][string]$OutputDir,
    # 操作者が監視プロセスの終了を確認した場合だけ指定する。
    [switch]$RecoverUnconfirmed
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-LocalPath([string]$Path) {
    if ($Path -notmatch '^[a-z]:[\\/]' -or $Path.Substring(2) -match '[:*?]') {
        throw '固定ドライブの絶対パスを指定してください。'
    }
    $full = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    $drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($full))
    if ($full.Length -le 3 -or $drive.DriveType -ne 'Fixed') { throw '固定ドライブの下に指定してください。' }
    for ($p = $full; $p; $p = [IO.Path]::GetDirectoryName($p)) {
        if ((Test-Path -LiteralPath $p) -and ([IO.File]::GetAttributes($p) -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'リンクを経由するパスは指定できません。'
        }
    }
    return $full
}

function Assert-Stopped([string[]]$Names) {
    if ($Names[0] -eq $Names[1]) { throw '異なるサービス名が必要です。' }
    foreach ($name in $Names) {
        if ($name -notmatch '^[\p{L}\p{N}_][\p{L}\p{N}_. -]{0,255}$') { throw 'サービス名が不正です。' }
        $svc = Get-Service -Name $name -ErrorAction Stop
        if (!$svc -or $svc.ServiceName -ne $name -or $svc.Status -ne 'Stopped') {
            throw '両方の試験サービスを停止してから回収してください。'
        }
    }
}

function Assert-Database([string]$Path) {
    if (![IO.File]::Exists($Path) -or ([IO.FileInfo]::new($Path)).Length -eq 0) {
        throw "DB が見つからないか空です: $Path"
    }
    foreach ($suffix in '-wal','-journal') {
        $sidecar = "$Path$suffix"
        if ((Test-Path -LiteralPath $sidecar) -and ([IO.FileInfo]::new($sidecar)).Length -ne 0) {
            throw "未反映の WAL または journal があります。削除せず整合性を確認してください: $Path"
        }
    }
}

function Get-DayFiles([string]$Folder) {
    foreach ($file in [IO.DirectoryInfo]::new($Folder).EnumerateFiles()) {
        if ($file.Name -cnotmatch '^([0-9]{8})-[0-9]{3}\.sqlite3$') { continue }
        $day = $Matches[1]
        $null = [DateTime]::ParseExact($day, 'yyyyMMdd', [Globalization.CultureInfo]::InvariantCulture)
        $path = Get-LocalPath $file.FullName
        Assert-Database $path
        [pscustomobject]@{ path = $path; day = $day; name = $file.Name }
    }
}

$measurement = Get-LocalPath $MeasurementDir
$hub = Get-LocalPath $HubDataDir
$chrono = Get-LocalPath $ChronoDataDir
$out = Get-LocalPath $OutputDir
$config = Get-LocalPath $HubDb
$historian = Get-LocalPath "$chrono\events\events.sqlite3"
if ($hub -eq $chrono -or (Test-Path -LiteralPath $out)) { throw '別々のデータフォルダーと新規の出力先が必要です。' }
foreach ($dir in $measurement,$hub,$chrono) {
    if (("$out\").StartsWith("$dir\", [StringComparison]::OrdinalIgnoreCase)) {
        throw '回収先は入力フォルダーの外に置いてください。'
    }
}
$json = Get-LocalPath "$measurement\measurement.json"
$csv = Get-LocalPath "$measurement\resources.csv"
$record = & "$PSScriptRoot\Read-Measurement.ps1" -MeasurementDir $measurement
$services = @($record.hub_service, $record.chrono_service)
Assert-Stopped $services
if ($RecoverUnconfirmed) {
    if ($record.status -ne 'running') { throw '完了未確認の running だけが対象です。通常の回収を使ってください。' }
    # CSV は最終 JSON の更新より先に閉じる。書き手の不在だけで終了とは判断しない。
    try { $probe = [IO.File]::Open($csv, 'Open', 'Read', 'Read') }
    catch { throw "CSV の書き手が残っているか読み取れません。回収を中止します: $_" }
    $probe.Dispose()
    Write-Warning '測定の完了未確認。監視プロセスの終了を確認済みの資料として原本のまま回収します。'
} elseif ($record.status -eq 'running') { throw '測定が終了していません。' }
Assert-Database $config
Assert-Database $historian
$daily = @{hub = @(Get-DayFiles $hub); chrono = @(Get-DayFiles $chrono)}
if (!$daily.hub.Count -or !$daily.chrono.Count) { throw '両製品の日別ファイルが必要です。' }

# 配布先に SQLite CLI や Python は不要。出力側を開き、入力側は読み取り専用で接続する。
if (-not ('KtSoakSqlite' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;

[assembly: DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
public static class KtSoakSqlite {
    [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
    delegate int Row(IntPtr arg, int count, IntPtr values, IntPtr names);
    [DllImport("winsqlite3.dll", CallingConvention=CallingConvention.Cdecl)]
    static extern int sqlite3_open_v2(byte[] path, out IntPtr db, int flags, IntPtr vfs);
    [DllImport("winsqlite3.dll", CallingConvention=CallingConvention.Cdecl)]
    static extern int sqlite3_exec(IntPtr db, byte[] sql, Row callback, IntPtr arg, IntPtr error);
    [DllImport("winsqlite3.dll", CallingConvention=CallingConvention.Cdecl)]
    static extern int sqlite3_close(IntPtr db);

    static byte[] Utf8(string s) { return Encoding.UTF8.GetBytes(s + "\0"); }
    public static string Run(string path, string sql) {
        IntPtr db = IntPtr.Zero;
        try {
            // READWRITE | CREATE | URI
            int rc = sqlite3_open_v2(Utf8(path), out db, 0x46, IntPtr.Zero);
            if (rc != 0) throw new Exception("SQLite open: " + rc);
            string scalar = null;
            Row row = delegate(IntPtr arg, int count, IntPtr values, IntPtr names) {
                scalar = Marshal.PtrToStringAnsi(Marshal.ReadIntPtr(values));
                return 0;
            };
            rc = sqlite3_exec(db, Utf8(sql), row, IntPtr.Zero, IntPtr.Zero);
            if (rc != 0) throw new Exception("SQLite query: " + rc);
            return scalar;
        } finally {
            if (db != IntPtr.Zero) sqlite3_close(db);
        }
    }
}
'@
}

function Get-AttachSql([string]$Path) {
    $uri = [Uri]::new($Path).AbsoluteUri.Replace("'", "''")
    return "PRAGMA trusted_schema=OFF; ATTACH '${uri}?mode=ro&immutable=1' AS src;"
}

$hubSql = Get-AttachSql $config
$chronoSql = Get-AttachSql $historian
if ([KtSoakSqlite]::Run(':memory:', "$chronoSql PRAGMA src.user_version;") -ne '2') {
    throw 'ChronoGazer の出来事 DB は形式 2 が必要です。'
}

$null = New-Item -ItemType Directory -Path $out
foreach ($role in 'hub','chrono') {
    $destination = "$out\$role\data"
    $null = [IO.Directory]::CreateDirectory($destination)
    foreach ($file in $daily[$role]) {
        $sql = Get-AttachSql $file.path
        $sql += "SELECT value FROM src.tstore_meta WHERE key='format_version' AND EXISTS
            (SELECT 1 FROM src.tstore_meta WHERE key='local_date' AND value='$($file.day)');"
        if ([KtSoakSqlite]::Run(':memory:', $sql) -ne '1' -or $file.path -eq $config) {
            throw '時系列 DB の日付または形式が不正です。'
        }
        [IO.File]::Copy($file.path, "$destination\$($file.name)")
    }
}

# 収集の遅れの 2 種類は、詳細文が固定書式（banto-collect の task.rs）と全文一致するときだけ、
# グループのキーと数値（あれば内訳も）を列にして持ち出す。合わなければ NULL。詳細文そのものは
# 持ち出さない。内訳（banto-collect の schedule.rs の LateBreakdown）の無い前の版の文も読む。
# PC の見張りが「PC 測れず」の文は、pc_stall_ms の列だけを NULL にする。
# 保存の遅れ（save.rs の LateReport）は数だけの固定書式なので、全文一致した文を save_late_detail
# 列に入れる。
# 行の破棄の終わりは、捨てた行の数（と最後の書き出しの失敗の数）だけを取り出し、決まった文に
# 組み立て直して dropped_detail 列に入れる。理由の文は持ち出さない。
# 出来事の保存の欠け（Hub の events_dropped）は、件数と時刻の範囲だけを取り出し、同じように
# lost_detail 列に入れる。
# 同じ書式の解釈が scripts/soak_report/sources.py にもある。
function Get-Between([string]$Column, [string]$Left, [string]$Right) {
    $from = "instr($Column,'$Left')+$($Left.Length)"
    return "substr($Column,$from,instr($Column,'$Right')-($from))"
}
function Test-Digits([string]$Value) {
    return "length($Value) BETWEEN 1 AND 18 AND $Value NOT GLOB '*[^0-9]*'"
}
function Get-LateSql([string]$Columns, [string]$Detail, [string]$From) {
    $group = "substr(g,1,4)='grp:' AND $(Test-Digits 'substr(g,5)')"
    $entered = "kind='collection_late_entered' AND d='グループ '||g||' の読み始めが予定より '||a||
        'ms 遅れました（境界 '||b||'ms）'||CASE WHEN why_ok THEN '。内訳: '||w ELSE '' END
        AND $group AND $(Test-Digits 'a') AND $(Test-Digits 'b')"
    $why = "w='PLC の応答待ち '||w1||'ms、起きるのが遅れた '||w2||'ms、そのほか '||w3||
        'ms。同じ時間帯の見張りの遅れ: PC '||w4||'、収集の処理 '||w5||'ms' AND $(Test-Digits 'w1')
        AND $(Test-Digits 'w2') AND $(Test-Digits 'w3') AND $(Test-Digits 'w5')
        AND (w4='測れず' OR (substr(w4,-2)='ms' AND $(Test-Digits 'substr(w4,1,length(w4)-2)')))"
    $cleared = "kind='collection_late_cleared' AND
        substr(d,1,length(d)-CASE WHEN why_ok THEN length('。最大のときの内訳: '||w) ELSE 0 END) IN (
        'グループ '||g||' の読み始めの遅れが収まりました（超えた回数 '||n||'、最大 '||m||'ms、飛ばした刻み '||s||'）',
        'グループ '||g||' の読み始めの遅れが続いたまま収集を止めました（超えた回数 '||n||'、最大 '||m||'ms、飛ばした刻み '||s||'）')
        AND (NOT why_ok OR substr(d,-length('。最大のときの内訳: '||w))='。最大のときの内訳: '||w)
        AND $group AND $(Test-Digits 'n') AND $(Test-Digits 'm') AND $(Test-Digits 's')"
    $saveEntered = "kind='save_late_entered' AND d='値の保存が遅れ始めました（待ち '||la||'ms、境界 '||lb||
        'ms、保存待ち '||lc||' 行）' AND $(Test-Digits 'la') AND $(Test-Digits 'lb') AND $(Test-Digits 'lc')"
    $saveCleared = "kind='save_late_cleared' AND d IN (
        '値の保存の遅れが収まりました（最大 '||lm||'ms、保存待ちの最大 '||ln||' 行、捨てた行 '||ld||'）',
        '値の保存の遅れが続いたまま収集を止めました（最大 '||lm||'ms、保存待ちの最大 '||ln||' 行、捨てた行 '||ld||'）')
        AND $(Test-Digits 'lm') AND $(Test-Digits 'ln') AND $(Test-Digits 'ld')"
    $head = '行を捨てる状態が終わりました（捨てた行 '
    $failed = '。うち最後の書き出しの失敗で '
    $alone = "kind='save_dropped_cleared' AND d='$head'||r||'）' AND $(Test-Digits 'r')"
    $lost = "kind='save_dropped_cleared' AND instr(d,'$head'||t||'$failed'||f||': ')=1
        AND substr(d,-1)='）' AND $(Test-Digits 't') AND $(Test-Digits 'f')"
    return "SELECT $Columns,
        CASE WHEN $alone THEN '$head'||r||'）'
             WHEN $lost THEN '$head'||t||'$failed'||f||'）' END AS dropped_detail,
        CASE WHEN kind='events_dropped' AND d='保存できなかった出来事があります（件数 '||ec||
                '、最初 '||ef||'ms、最後 '||et||'ms）' AND $(Test-Digits 'ec')
                AND $(Test-Digits 'ef') AND $(Test-Digits 'et') THEN
            '保存できなかった出来事があります（件数 '||ec||'、最初 '||ef||'ms、最後 '||et||'ms）'
        END AS lost_detail,
        CASE WHEN ($saveEntered) OR ($saveCleared) THEN d END AS save_late_detail,
        CASE WHEN e_ok OR c_ok THEN g END AS group_key,
        CASE WHEN e_ok THEN CAST(a AS INTEGER) END AS late_ms,
        CASE WHEN c_ok THEN CAST(n AS INTEGER) END AS over_count,
        CASE WHEN c_ok THEN CAST(m AS INTEGER) END AS max_late_ms,
        CASE WHEN c_ok THEN CAST(s AS INTEGER) END AS skipped,
        CASE WHEN why_ok AND (e_ok OR c_ok) THEN CAST(w1 AS INTEGER) END AS plc_ms,
        CASE WHEN why_ok AND (e_ok OR c_ok) THEN CAST(w2 AS INTEGER) END AS wake_ms,
        CASE WHEN why_ok AND (e_ok OR c_ok) THEN CAST(w3 AS INTEGER) END AS other_ms,
        CASE WHEN why_ok AND (e_ok OR c_ok) AND w4<>'測れず' THEN CAST(w4 AS INTEGER) END AS pc_stall_ms,
        CASE WHEN why_ok AND (e_ok OR c_ok) THEN CAST(w5 AS INTEGER) END AS runtime_stall_ms
      FROM (SELECT *, $entered AS e_ok, $cleared AS c_ok
      FROM (SELECT *, COALESCE($why, 0) AS why_ok
      FROM (SELECT *, $(Get-Between 'w' 'PLC の応答待ち ' 'ms、起きる') AS w1,
        $(Get-Between 'w' '起きるのが遅れた ' 'ms、そのほか') AS w2,
        $(Get-Between 'w' 'そのほか ' 'ms。同じ') AS w3,
        $(Get-Between 'w' '見張りの遅れ: PC ' '、収集の処理') AS w4,
        rtrim(substr(w,instr(w,'収集の処理 ')+6),'ms') AS w5
      FROM (SELECT $Columns, $Detail AS d,
        CASE WHEN instr($Detail,'内訳: ')>0 THEN substr($Detail,instr($Detail,'内訳: ')+4) END AS w,
        $(Get-Between $Detail '（待ち ' 'ms、境界 ') AS la,
        $(Get-Between $Detail '、境界 ' 'ms、保存待ち ') AS lb,
        $(Get-Between $Detail '、保存待ち ' ' 行）') AS lc,
        $(Get-Between $Detail '（最大 ' 'ms、保存待ちの') AS lm,
        $(Get-Between $Detail '保存待ちの最大 ' ' 行、捨てた') AS ln,
        $(Get-Between $Detail '、捨てた行 ' '）') AS ld,
        substr($Detail,6,instr($Detail,' の読み始め')-6) AS g,
        $(Get-Between $Detail '予定より ' 'ms 遅れました') AS a,
        $(Get-Between $Detail '（境界 ' 'ms）') AS b,
        $(Get-Between $Detail '超えた回数 ' '、最大 ') AS n,
        $(Get-Between $Detail '、最大 ' 'ms、飛ばした') AS m,
        $(Get-Between $Detail '飛ばした刻み ' '）') AS s,
        $(Get-Between $Detail '（捨てた行 ' '）') AS r,
        $(Get-Between $Detail '（捨てた行 ' '。うち') AS t,
        $(Get-Between $Detail '失敗で ' ': ') AS f,
        $(Get-Between $Detail '（件数 ' '、最初 ') AS ec,
        $(Get-Between $Detail '、最初 ' 'ms、最後 ') AS ef,
        $(Get-Between $Detail '、最後 ' 'ms）') AS et
        FROM $From))))"
}

# 自由記述・名前・詳細・設定は転送しない。集計用の抜粋であり、復元用 DB ではない。
$kinds = "('plc_connected','plc_disconnected','plc_reconnected','collection_started',
           'collection_stopped','clock_regression_entered','clock_regression_cleared',
           'append_failure_entered','append_failure_cleared','collection_late_entered',
           'collection_late_cleared','save_dropped_entered','save_dropped_cleared','events_dropped',
           'save_late_entered','save_late_cleared','abnormal_end')"
$null = [KtSoakSqlite]::Run("$out\hub\events.sqlite3", "$hubSql
    CREATE TABLE collect_events AS $(Get-LateSql 'id,ts,kind,connection_key' 'detail' `
        "src.collect_events WHERE kind IN $kinds");")
$null = [KtSoakSqlite]::Run("$out\chrono\events.sqlite3", "$chronoSql
    BEGIN;
    CREATE TABLE events AS $(Get-LateSql `
        'seq,time_ms,kind,connection_key,producer,category,voided,replaces_seq' 'internal_detail' `
        "src.events e WHERE producer='local' AND kind IN $kinds
          AND (category='collection' OR (category='store' AND kind='abnormal_end'))
          AND voided=0 AND NOT EXISTS (SELECT 1 FROM src.events n WHERE n.replaces_seq=e.seq)");
    CREATE INDEX events_replaced ON events(replaces_seq);
    CREATE TABLE event_gaps AS SELECT producer,first_day,last_day,from_ms,to_ms
    FROM src.event_gaps WHERE producer='local';
    PRAGMA user_version=2;
    COMMIT;")
Assert-Stopped $services
$source = [IO.File]::Open($csv, 'Open', 'Read', 'Read')
try {
    $destination = [IO.File]::Open("$out\resources.csv", 'CreateNew', 'Write', 'None')
    try { $source.CopyTo($destination) }
    finally { $destination.Dispose() }
    # 監視終了処理との競合で別の状態を取り込まないよう、検査した内容をそのまま保存する。
    $inputJson = [IO.File]::Open($json, 'Open', 'Read', ([IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete))
    try {
        $destination = [IO.File]::Open("$out\measurement.json", 'CreateNew', 'Write', 'None')
        try { $inputJson.CopyTo($destination) }
        finally { $destination.Dispose() }
    } finally { $inputJson.Dispose() }
    $saved = & "$PSScriptRoot\Read-Measurement.ps1" -MeasurementDir $out
    if (($saved | ConvertTo-Json -Compress) -cne ($record | ConvertTo-Json -Compress)) {
        throw '回収中に進捗が変化しました。終了確認後、新しい回収先でやり直してください。'
    }
} finally { $source.Dispose() }
if ($RecoverUnconfirmed) {
    Write-Output "測定完了未確認として回収しました。公開せず保護して保管してください: $out"
} else {
    Write-Output "回収が完了しました。公開せず保護して保管してください: $out"
}
