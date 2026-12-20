#Requires -Version 5.1
# サービス・プロセス照会を差し替え、計測ファイルは専用の一時領域だけで確かめる。
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
function Assert-Measure([bool]$Condition, [string]$Message) {
    if (!$Condition) { throw $Message }
}

$mock = @{hub=0; chrono=0; interrupt=$false}
function Get-CimInstance($ClassName, $Filter, $OperationTimeoutSec) {
    if ($Filter -eq "Name='SoakHub'") {
        $mock.hub++
        if ($mock.hub -eq 2) { return [pscustomobject]@{State='Stopped'; ProcessId=0} }
        return [pscustomobject]@{State='Running'; ProcessId=42}
    }
    $mock.chrono++
    if ($mock.chrono -eq 3) { throw 'mock: unavailable' }
    return [pscustomobject]@{State='Running'; ProcessId=43}
}
function Get-Process($Id) {
    $second = [int]($Id -eq 42 -and $mock.hub -gt 2)
    $p = [pscustomobject]@{
        StartTime = [DateTime]::new(2020,1,1,0,0,$second,[DateTimeKind]::Utc)
        TotalProcessorTime = [TimeSpan]::FromMilliseconds(30 * $mock.hub)
        WorkingSet64 = 200; PrivateMemorySize64 = 300; HandleCount = 5
    }
    $p | Add-Member -MemberType ScriptMethod -Name Dispose -Value {}
    return $p
}
function Start-Sleep($Milliseconds) {
    if ($mock.interrupt) { throw [OperationCanceledException]::new() }
    [Threading.Thread]::Sleep($Milliseconds)
}

$temp = [IO.Path]::GetTempPath()
$name = 'kt-soak-' + [guid]::NewGuid().ToString('N')
$root = (New-Item -ItemType Directory -Path (Join-Path $temp $name)).FullName
try {
    $measure = Join-Path $PSScriptRoot 'Measure-Soak.ps1'
    $params = @{
        HubService='SoakHub'; ChronoService='SoakChrono'
        HubDataDir=(New-Item -ItemType Directory -Path "$root\Hub Data").FullName
        ChronoDataDir=(New-Item -ItemType Directory -Path "$root\Chrono").FullName
        OutputDir="$root\result"; DurationSeconds=8; IntervalSeconds=4
    }
    $folder = New-Item -ItemType Directory -Path "$root\Hub Data\nested"
    [IO.File]::WriteAllText("$folder\sample.txt", 'abc')
    & $measure @params
    $meta = Get-Content "$root\result\measurement.json" -Encoding UTF8 -Raw | ConvertFrom-Json
    Assert-Measure ($meta.status -eq 'completed' -and $meta.samples -eq 3) "完了・回数 $meta"
    Assert-Measure ($meta.elapsed_ms -ge 8000 -and !$meta.clock_changed) '経過時間'
    $rows = @(Import-Csv "$root\result\resources.csv" -Encoding UTF8)
    Assert-Measure ($rows.Count -eq 6 -and $rows[0].epoch_ms -eq $meta.start_ms -and $rows[5].epoch_ms -eq $meta.end_ms) '範囲'
    Assert-Measure ($rows[0].data_bytes -eq '3' -and $rows[1].data_bytes -eq '0') '容量'
    Assert-Measure ($rows[0].cpu_pct -eq '' -and $rows[3].cpu_pct -ne '') 'CPU差分'
    Assert-Measure ($rows[2].stopped -eq '1' -and $rows[2].pid -eq '') '停止'
    Assert-Measure ($rows[4].restarted -eq '1' -and $rows[4].cpu_pct -eq '') 'PID再利用'
    Assert-Measure ($rows[5].error -eq 'service' -and $rows[5].state -eq '') '取得失敗'

    foreach ($invalid in @(@{}, @{IntervalSeconds=0; OutputDir="$root\invalid"}, @{HubService='SoakChrono'; OutputDir="$root\same"}, @{OutputDir="$root\Chrono\out"})) {
        $bad = $params.Clone()
        foreach ($key in $invalid.Keys) { $bad[$key] = $invalid[$key] }
        $failed = $false
        try { & $measure @bad } catch { $failed = $true }
        Assert-Measure $failed '既存出力・無効引数を拒否'
    }
    Assert-Measure (@(Import-Csv "$root\result\resources.csv").Count -eq 6) '既存内容を維持'
    $params.OutputDir = "$root\cancel"
    $mock.interrupt = $true
    try { & $measure @params } catch [OperationCanceledException] {}
    $meta = Get-Content "$root\cancel\measurement.json" -Encoding UTF8 -Raw | ConvertFrom-Json
    Assert-Measure ($meta.status -eq 'interrupted' -and $meta.samples -eq 1) '中断の記録'
    Write-Output "Measure-Soak OK (PowerShell $($PSVersionTable.PSVersion))"
} finally {
    if ($root -eq [IO.Path]::GetFullPath((Join-Path $temp $name))) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
