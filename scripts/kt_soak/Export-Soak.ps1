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
    [Parameter(Mandatory)][string]$OutputDir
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
if ($record.status -eq 'running') { throw '測定が終了していません。' }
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

# 自由記述・名前・詳細・設定は転送しない。集計用の抜粋であり、復元用 DB ではない。
$kinds = "('plc_connected','plc_disconnected','plc_reconnected','collection_started',
           'collection_stopped','clock_regression_entered','clock_regression_cleared',
           'append_failure_entered','append_failure_cleared','abnormal_end')"
$null = [KtSoakSqlite]::Run("$out\hub\events.sqlite3", "$hubSql
    CREATE TABLE collect_events AS SELECT id,ts,kind,connection_key FROM src.collect_events
    WHERE kind IN $kinds;")
$null = [KtSoakSqlite]::Run("$out\chrono\events.sqlite3", "$chronoSql
    BEGIN;
    CREATE TABLE events AS SELECT seq,time_ms,kind,connection_key,producer,category,voided,replaces_seq
    FROM src.events e WHERE producer='local' AND kind IN $kinds
      AND (category='collection' OR (category='store' AND kind='abnormal_end'))
      AND voided=0 AND NOT EXISTS (SELECT 1 FROM src.events n WHERE n.replaces_seq=e.seq);
    CREATE INDEX events_replaced ON events(replaces_seq);
    CREATE TABLE event_gaps AS SELECT producer,first_day,last_day,from_ms,to_ms
    FROM src.event_gaps WHERE producer='local';
    PRAGMA user_version=2;
    COMMIT;")
Assert-Stopped $services
[IO.File]::Copy($csv, "$out\resources.csv")
[IO.File]::Copy($json, "$out\measurement.json")
Write-Output "回収が完了しました。公開せず保護して保管してください: $out"
