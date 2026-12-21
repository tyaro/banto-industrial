#Requires -Version 5.1
<#
収集開始・暖機後の専用サービスを読み取りだけで監視する。サービス名は表示名ではない。
出力先は両データフォルダーの外に新規作成する。途中で止めるときは Ctrl+C。
予定期間は start_ms から duration_seconds 秒間。終了時にも 1 回採取する。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidatePattern('^[\p{L}\p{N}_][\p{L}\p{N}_. -]{0,255}$')][string]$HubService,
    [Parameter(Mandatory)][ValidatePattern('^[\p{L}\p{N}_][\p{L}\p{N}_. -]{0,255}$')][string]$ChronoService,
    [Parameter(Mandatory)][string]$HubDataDir,
    [Parameter(Mandatory)][string]$ChronoDataDir,
    [Parameter(Mandatory)][string]$OutputDir,
    [ValidateRange(1, 31536000)][int]$DurationSeconds = 86400,
    [ValidateRange(1, 86400)][int]$IntervalSeconds = 60
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-LocalPath([string]$Path) {
    if ($Path -notmatch '^[a-z]:[\\/]' -or $Path.Substring(2) -match '[:*?]') {
        throw "ローカルの絶対パスが必要です: $Path"
    }
    $full = [IO.Path]::GetFullPath($Path)
    $drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($full))
    if ($drive.DriveType -ne 'Fixed') { throw "固定ドライブを指定してください: $full" }
    if ($full.Length -le 3) { throw "ドライブ直下は指定できません: $full" }
    return $full.TrimEnd('\')
}

function Get-TreeBytes([string]$Path) {
    # PS 5.1 の再帰列挙でジャンクションを辿り、別の領域を合算しない。
    $pending = [Collections.Generic.Stack[IO.DirectoryInfo]]::new()
    $pending.Push([IO.DirectoryInfo]::new($Path))
    $total = 0L
    while ($pending.Count) {
        $dir = $pending.Pop()
        if ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'reparse point' }
        foreach ($item in $dir.EnumerateFileSystemInfos()) {
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'reparse point' }
            if ($item -is [IO.DirectoryInfo]) { $pending.Push($item) }
            else { $total += $item.Length }
        }
    }
    return $total
}

function Get-ResourceRow($Target, [long]$Epoch, [long]$Elapsed) {
    $row = [ordered]@{
        epoch_ms = $Epoch; elapsed_ms = $Elapsed; role = $Target.role; service = $Target.name
        state = $null; pid = $null; started_ms = $null; stopped = $null; restarted = $null
        cpu_pct = $null; working_set_bytes = $null; private_bytes = $null; handles = $null
        free_bytes = $null; data_bytes = $null; error = ''
    }
    $issues = @()
    try {
        $svc = Get-CimInstance -ClassName Win32_Service -Filter "Name='$($Target.name)'" -OperationTimeoutSec 10
        if (!$svc -or !$svc.State) { throw 'service unavailable' }
        $row.state = $svc.State
        $row.stopped = [int]($svc.State -ne 'Running')
    } catch { $issues += 'service' }
    if ($row.state -eq 'Running') {
        $proc = $null
        try {
            $id = [int]$svc.ProcessId
            if ($id -le 0) { throw 'invalid service PID' }
            $proc = Get-Process -Id $id
            $started = ([DateTimeOffset]$proc.StartTime).ToUnixTimeMilliseconds()
            $cpu = $proc.TotalProcessorTime.TotalMilliseconds
            $now = [Diagnostics.Stopwatch]::GetTimestamp()
            $row.pid = $id
            $row.started_ms = $started
            $row.restarted = [int]($Target.last -and ($Target.last.id -ne $id -or $Target.last.start -ne $started))
            if ($Target.last -and !$row.restarted -and $now -gt $Target.last.time) {
                $ms = 1000.0 * ($now - $Target.last.time) / [Diagnostics.Stopwatch]::Frequency
                $pct = 100.0 * ($cpu - $Target.last.cpu) / $ms / [Environment]::ProcessorCount
                if ($pct -ge 0) { $row.cpu_pct = $pct.ToString('F3', [Globalization.CultureInfo]::InvariantCulture) }
                else { $issues += 'process' }
            }
            $Target.last = @{id=$id; start=$started; time=$now; cpu=$cpu}
            $row.working_set_bytes = $proc.WorkingSet64
            $row.private_bytes = $proc.PrivateMemorySize64
            $row.handles = $proc.HandleCount
        } catch { $issues += 'process' }
        finally { if ($proc) { $proc.Dispose() } }
    }
    try { $row.free_bytes = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($Target.path)).AvailableFreeSpace }
    catch { $issues += 'disk' }
    try { $row.data_bytes = Get-TreeBytes $Target.path }
    catch { $issues += 'data' }
    $row.error = $issues -join '|'
    return [pscustomobject]$row
}

function Write-MeasurementError([Management.Automation.ErrorRecord]$Failure, [string]$Operation, [int]$Attempt = 1, [bool]$Retry = $false) {
    # ログ先も書けないときに元のエラーを隠さない。
    try {
        $cause = $Failure.Exception.GetBaseException()
        $entry = [ordered]@{
            timestamp = [DateTimeOffset]::Now.ToString('o')
            operation = $Operation; samples = $record.samples
            attempt = $Attempt; retry = $Retry
            hresult = '0x{0:X8}' -f $cause.HResult
            message = $cause.Message; stack = $Failure.ScriptStackTrace
            exception_stack = $cause.StackTrace
        }
        [IO.File]::AppendAllText($errorLog, (($entry | ConvertTo-Json -Compress) + [Environment]::NewLine), [Text.UTF8Encoding]::new($false))
    } catch {
        [Console]::Error.WriteLine("監視エラーログの保存失敗: $($_.Exception.Message)")
    }
}

function Save-Measurement([int]$MaxRetries = 5) {
    # 強制終了しても直前の正常な JSON を残す。
    $operation = 'WriteAllText'
    try {
        [IO.File]::WriteAllText("$metadata.tmp", ($record | ConvertTo-Json), [Text.UTF8Encoding]::new($false))
        if (![IO.File]::Exists($metadata)) {
            $operation = 'Move'
            [IO.File]::Move("$metadata.tmp", $metadata)
            return
        }
    } catch {
        Write-MeasurementError $_ $operation
        throw
    }
    # CSV は確定済み。再採取せず、同じ一時ファイルの置換だけを再試行する。
    for ($attempt = 1; ; $attempt++) {
        try {
            [IO.File]::Replace("$metadata.tmp", $metadata, [NullString]::Value)
            return
        } catch {
            $cause = $_.Exception.GetBaseException()
            $retry = $cause -is [IO.IOException] -and $cause.HResult -eq 0x80070020 -and $attempt -le $MaxRetries
            Write-MeasurementError $_ 'File.Replace' $attempt $retry
            if (!$retry) { throw }
            Start-Sleep -Milliseconds 100
        }
    }
}

if ($HubService -eq $ChronoService) { throw '異なるサービス名を指定してください。' }
$targets = @(
    @{role='hub'; name=$HubService; path=(Get-LocalPath $HubDataDir); last=$null}
    @{role='chrono'; name=$ChronoService; path=(Get-LocalPath $ChronoDataDir); last=$null}
)
$out = Get-LocalPath $OutputDir
foreach ($target in $targets) {
    if (![IO.Directory]::Exists($target.path)) { throw "データフォルダーがありません: $($target.path)" }
    if (("$out\").StartsWith("$($target.path)\", [StringComparison]::OrdinalIgnoreCase)) {
        throw '出力先はデータフォルダーの外に置いてください。'
    }
}
if ($targets[0].path -eq $targets[1].path) { throw '異なるデータフォルダーを指定してください。' }
$null = New-Item -ItemType Directory -Path $out
$metadata = [IO.Path]::Combine($out, 'measurement.json')
$errorLog = [IO.Path]::Combine($out, 'measurement-errors.jsonl')
$csv = [IO.Path]::Combine($out, 'resources.csv')
$writer = [IO.StreamWriter]::new([IO.File]::Open($csv, 'CreateNew', 'Write', 'Read'), [Text.UTF8Encoding]::new($true))
$duration = $DurationSeconds * 1000L
$interval = $IntervalSeconds * 1000L
$watch = [Diagnostics.Stopwatch]::StartNew()
$record = [ordered]@{
    start_ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds(); end_ms = $null
    duration_seconds = $DurationSeconds; interval_seconds = $IntervalSeconds; elapsed_ms = 0L
    status = 'running'; clock_changed = $false; samples = 0
    hub_service = $HubService; chrono_service = $ChronoService
}
$operation = 'Save-Measurement'
try {
    Save-Measurement
    $operation = 'Measure-Soak'
    $due = 0L
    while ($true) {
        while (($wait = $due - $watch.ElapsedMilliseconds) -gt 0) {
            Start-Sleep -Milliseconds ([int][Math]::Min(1000L, $wait))
        }
        $elapsed = $watch.ElapsedMilliseconds
        $epoch = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        if ($record.samples -eq 0) { $elapsed = 0L; $epoch = $record.start_ms }
        if ($epoch -lt $record.end_ms -or [Math]::Abs($epoch - $record.start_ms - $elapsed) -gt 2000) {
            $record.clock_changed = $true
        }
        $rows = foreach ($target in $targets) { Get-ResourceRow $target $epoch $elapsed }
        $lines = $rows | ConvertTo-Csv -NoTypeInformation
        if ($record.samples -eq 0) { $writer.WriteLine($lines[0]) }
        $writer.WriteLine($lines[1])
        $writer.WriteLine($lines[2])
        $writer.Flush()
        $record.samples++
        $record.elapsed_ms = $elapsed
        $record.end_ms = $epoch
        if ($elapsed -ge $duration) { $record.status = 'completed'; break }
        $operation = 'Save-Measurement'
        Save-Measurement
        $operation = 'Measure-Soak'
        # 遅れた枠をまとめて採取したように見せない。次の予定時刻へ進む。
        $due = [Math]::Min($duration, [long]([Math]::Floor($watch.ElapsedMilliseconds / $interval) + 1) * $interval)
    }
} catch [OperationCanceledException] {
    $record.status = 'interrupted'
    throw
} catch {
    $record.status = 'failed'
    if ($operation -ne 'Save-Measurement') { Write-MeasurementError $_ $operation }
    throw
} finally {
    $failed = $record.status -in 'failed', 'interrupted'
    try { $writer.Dispose() }
    catch {
        Write-MeasurementError $_ 'CSV.Dispose'
        if (!$failed) { throw }
    }
    if ($record.status -eq 'running') { $record.status = 'interrupted' }
    if ($failed) {
        # 最初の例外を保ったまま終了状態の保存を一度だけ試す。
        try { Save-Measurement -MaxRetries 0 } catch {}
    } else {
        Save-Measurement
    }
}
