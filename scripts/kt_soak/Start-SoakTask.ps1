#Requires -Version 5.1
#Requires -RunAsAdministrator
# ログオン中の管理者として一度だけ起動。終了後の結果確認と登録解除は手順書を参照。
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[\p{L}\p{N}_][\p{L}\p{N}_. -]{0,255}\z')][string]$HubService,
    [Parameter(Mandatory)][ValidatePattern('^[\p{L}\p{N}_][\p{L}\p{N}_. -]{0,255}\z')][string]$ChronoService,
    [Parameter(Mandatory)][string]$HubDataDir,
    [Parameter(Mandatory)][string]$ChronoDataDir,
    [Parameter(Mandatory)][string]$OutputDir,
    [ValidateRange(1, 31536000)][int]$DurationSeconds = 86520,
    [ValidateRange(1, 86400)][int]$IntervalSeconds = 60
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-TaskPathArgument([string]$Path) {
    # タスク側の環境変数展開と、終端の \ による引用符のエスケープを避ける。
    if ($Path -notmatch '^[a-z]:[\\/]' -or $Path.Substring(2) -match '[:*?"%\x00-\x1f]') {
        throw "固定ドライブ上の絶対パスを指定してください。% は使用できません: $Path"
    }
    $full = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    if ($full.Length -le 2 -or [IO.DriveInfo]::new([IO.Path]::GetPathRoot($full)).DriveType -ne 'Fixed') {
        throw "固定ドライブ内のパスを指定してください: $Path"
    }
    return $full
}

$monitor = Get-TaskPathArgument "$PSScriptRoot\Measure-Soak.ps1"
$reader = Get-TaskPathArgument "$PSScriptRoot\Read-Measurement.ps1"
$hub = Get-TaskPathArgument $HubDataDir
$chrono = Get-TaskPathArgument $ChronoDataDir
$out = Get-TaskPathArgument $OutputDir
if (![IO.File]::Exists($monitor) -or ![IO.File]::Exists($reader)) { throw '監視・進捗確認スクリプトが必要です。' }
if ($HubService -eq $ChronoService -or $hub -eq $chrono) { throw '両製品で異なるサービスとデータフォルダーを指定してください。' }
foreach ($data in $hub, $chrono) {
    if (![IO.Directory]::Exists($data)) { throw "データフォルダーがありません: $data" }
    if (("$out\").StartsWith("$data\", [StringComparison]::OrdinalIgnoreCase)) {
        throw '出力先はデータフォルダーの外に置いてください。'
    }
}
if (Test-Path -LiteralPath $out) { throw "未作成の出力先を指定してください: $out" }

$name = 'Banto-KT-Soak'
if (Get-ScheduledTask -TaskPath '\' | Where-Object { $_.TaskName -eq $name }) {
    throw "タスク $name は登録済みです。前回の実行状態と結果を確認してください。"
}
# Codex に同梱された pwsh や呼び出し元の PATH には依存しない。
$exe = Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\v1.0\powershell.exe'
$arguments = @(
    '-NoProfile -NonInteractive -WindowStyle Hidden -File "{0}"' -f $monitor
    '-HubService "{0}" -ChronoService "{1}"' -f $HubService, $ChronoService
    '-HubDataDir "{0}" -ChronoDataDir "{1}" -OutputDir "{2}"' -f $hub, $chrono, $out
    "-DurationSeconds $DurationSeconds -IntervalSeconds $IntervalSeconds"
) -join ' '
$action = New-ScheduledTaskAction -Execute $exe -Argument $arguments
$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::FromSeconds($DurationSeconds + 3600))
$null = Register-ScheduledTask -TaskName $name -TaskPath '\' -Action $action -Principal $principal -Settings $settings
$earliest = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - 5000
Start-ScheduledTask -TaskName $name -TaskPath '\'

# 起動要求の成功だけでは採取開始を保証しない。失敗時は診断用に登録を残す。
$watch = [Diagnostics.Stopwatch]::StartNew()
do {
    Start-Sleep -Milliseconds 500
    if (![IO.File]::Exists("$out\measurement.json")) { continue }
    $record = & $reader -MeasurementDir $out
    if ($record.status -notin 'running', 'completed' -or $record.start_ms -lt $earliest -or
        $record.hub_service -ne $HubService -or $record.chrono_service -ne $ChronoService -or
        $record.duration_seconds -ne $DurationSeconds -or $record.interval_seconds -ne $IntervalSeconds) {
        throw "監視の状態または条件が異常です。タスク $name と $out を確認してください。"
    }
    if ($record.samples -ge 1) { return $record }
} while ($watch.Elapsed.TotalSeconds -lt 30)
throw "初回採取を確認できません。再実行前にタスク $name と $out を確認してください。"
