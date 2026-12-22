#Requires -Version 5.1
# タスクの登録・実行だけを差し替え、渡した引数で Windows PowerShell を実際に起動する。
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$mock = @{ registered=$false; starts=0; child=$null; action=$null }
function Get-ScheduledTask($TaskPath, $TaskName) {
    if ($mock.registered) { [pscustomobject]@{ TaskName='Banto-KT-Soak'; TaskPath='\'; State='Running' } }
}
function New-ScheduledTaskAction($Execute, $Argument) {
    if ($Execute -ne "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -or
        $Argument -notmatch '-File ' -or $Argument -match 'ExecutionPolicy') { throw '起動コマンドが不正' }
    [pscustomobject]@{ Execute=$Execute; Arguments=$Argument }
}
function New-ScheduledTaskPrincipal($UserId, $LogonType, $RunLevel) {
    if (!$UserId -or $LogonType -ne 'Interactive' -or $RunLevel -ne 'Highest') { throw '実行ユーザーが不正' }
    $UserId
}
function New-ScheduledTaskSettingsSet([switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries,
                                      $MultipleInstances, [timespan]$ExecutionTimeLimit) {
    if (!$AllowStartIfOnBatteries -or !$DontStopIfGoingOnBatteries -or $MultipleInstances -ne 'IgnoreNew' -or
        $ExecutionTimeLimit.TotalSeconds -le 4) { throw 'タスク設定が不正' }
    $ExecutionTimeLimit
}
function Register-ScheduledTask($TaskName, $TaskPath, $Action, $Principal, $Settings, $Trigger, [switch]$Force) {
    $mock.registrations++
    if ($mock.registered -or $Force -or $Trigger -or !$Principal -or !$Settings -or
        $TaskName -ne 'Banto-KT-Soak' -or $TaskPath -ne '\') { throw '登録が不正' }
    $mock.action = $Action
    $mock.registered = $true
}
function Start-ScheduledTask($TaskName, $TaskPath) {
    $mock.starts++
    if (!$mock.registered -or $TaskName -ne 'Banto-KT-Soak' -or $TaskPath -ne '\') { throw '起動対象が不正' }
    $mock.child = Start-Process -FilePath $mock.action.Execute -ArgumentList $mock.action.Arguments -WindowStyle Hidden -PassThru
}

$temp = [IO.Path]::GetTempPath()
$name = 'kt task ' + [guid]::NewGuid().ToString('N')
$root = (New-Item -ItemType Directory -Path (Join-Path $temp $name)).FullName
try {
    # 非昇格で試験するため、一時コピーでだけ管理者要件を外す。
    $launcher = "$root\Start-SoakTask.ps1"
    $source = [IO.File]::ReadAllText("$PSScriptRoot\Start-SoakTask.ps1")
    [IO.File]::WriteAllText($launcher, $source.Replace('#Requires -RunAsAdministrator', ''), [Text.UTF8Encoding]::new($true))
    Copy-Item -LiteralPath "$PSScriptRoot\Read-Measurement.ps1","$PSScriptRoot\Measure-Soak.ps1" -Destination $root
    $params = @{
        HubService='Soak Hub'; ChronoService='Soak Chrono'
        HubDataDir=(New-Item -ItemType Directory -Path "$root\Hub データ").FullName
        ChronoDataDir=(New-Item -ItemType Directory -Path "$root\Chrono Data").FullName
        OutputDir="$root\測定 結果"; DurationSeconds=4; IntervalSeconds=1
    }
    $mock.registrations = 0
    foreach ($case in 'existing','duplicate') {
        $bad = $params.Clone()
        $mock.registered = $case -eq 'duplicate'
        if ($case -eq 'existing') { $bad.OutputDir = $root }
        $failed = $false
        try { & $launcher @bad } catch { $failed = $true }
        if (!$failed -or $mock.registrations -or $mock.starts) { throw "登録前の拒否に失敗 $case" }
    }
    $mock.registered = $false
    & $launcher @params
    $first = & "$root\Read-Measurement.ps1" -MeasurementDir $params.OutputDir
    if ($first.status -ne 'running' -or $first.samples -lt 1 -or $mock.starts -ne 1) { throw '初回採取の確認に失敗' }
    if (!$mock.child.WaitForExit(30000) -or $mock.child.ExitCode -ne 0) { throw '測定プロセスの終了に失敗' }
    $final = & "$root\Read-Measurement.ps1" -MeasurementDir $params.OutputDir
    if ($final.status -ne 'completed' -or $final.samples -le $first.samples -or
        $final.hub_service -ne $params.HubService -or $final.chrono_service -ne $params.ChronoService -or
        $final.duration_seconds -ne 4 -or $final.interval_seconds -ne 1) { throw '完了・引数の照合に失敗' }
    Write-Output 'Start-SoakTask OK (mock scheduler)'
} finally {
    if ($mock.child) { $null = $mock.child.WaitForExit(30000); $mock.child.Dispose() }
    if ($root -eq [IO.Path]::GetFullPath((Join-Path $temp $name))) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
