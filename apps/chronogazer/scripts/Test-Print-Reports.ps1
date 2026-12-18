#requires -Version 5.1
# 外部通信、ログイン、Excel、プリンターへのアクセスを行わない。
. (Join-Path $PSScriptRoot 'Print-Reports.ps1')
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Assert-Condition($Condition, $Reason) {
    if (!$Condition) { throw "失敗 $Reason" }
}

function Invoke-ReportApi($Client, $Path, $Payload = $null, [switch]$Excel) {
    if ($Path -like '*/xlsx') { $script:downloads++ }
    switch -Exact ($Path) {
        '/api/report-print/claim' {
            $script:claims++
            if ($case -eq 'empty') { return }
            return @{
                token = 'fixture'
                job = @{
                    id = 3
                    printer = if ($case -eq 'wrongJob') { '他' } else { '事務所' }
                    reportId = 8
                    kind = 'daily'
                    period = '2026-01-02'
                    revision = if ($case -eq 'rebuild') { 2 } else { 1 }
                }
            }
        }
        '/api/report-finals/8/daily/2026-01-02/1/xlsx' {
            if (!$Excel) { throw 'Excel を指定してください。' }
            return ,([byte[]](1, 2, 3))
        }
        '/api/report-print/3/finish' {
            $script:finishes++
            $script:result = $Payload
            if ($case -eq 'lostAck') { throw '応答なし' }
        }
        default { throw '不明なリクエスト' }
    }
}

function Get-ReportPrinter([string]$Name) {
    if ($case -eq 'beforeClaim' -or ($case -eq 'changedPort' -and $claims -gt 0)) { return "$Name on Ne05:" }
    return "$Name on Ne04:"
}

function New-ReportExcel {
    $books = [pscustomobject]@{}
    $books | Add-Member ScriptMethod Open {
        param($File, $UpdateLinks, $ReadOnly)
        $script:opened = $File
        if ($UpdateLinks -ne 0 -or !$ReadOnly -or ![IO.File]::Exists($File)) { throw '開き方' }
        $book = [pscustomobject]@{}
        $book | Add-Member ScriptMethod PrintOut {
            param($From, $To, $Copies, $Preview, $Target, $ToFile)
            $script:sent++
            if ($Copies -ne 1 -or $Preview -or $Target -cne '事務所 on Ne04:' -or $ToFile) {
                throw '印刷設定'
            }
            if ($case -eq 'printError') { throw '印刷失敗' }
        }
        $book | Add-Member ScriptMethod Close { $script:closed++ }
        return $book
    }
    $excel = [pscustomobject]@{
        AutomationSecurity = 0
        EnableEvents = $true
        DisplayAlerts = $true
        Workbooks = $books
        Selected = '別 on Ne02:'
    }
    $excel | Add-Member ScriptProperty ActivePrinter { $this.Selected } {
        if ($case -ne 'wrongPort') { $this.Selected = $args[0] }
    }
    $excel | Add-Member ScriptMethod Quit {
        $script:quit++
        $script:disabled = ($this.AutomationSecurity -eq 3 -and !$this.EnableEvents)
    }
    return $excel
}

Assert-ReportServer 'http://127.0.0.1:8721'
Assert-ReportServer 'https://127.0.0.1/'
foreach ($url in @('https://example.com', 'http://127.0.0.1@host', 'http://127.0.0.1:80/path')) {
    $denied = $false
    try { Assert-ReportServer $url } catch { $denied = $true }
    Assert-Condition $denied $url
}

foreach ($case in @('beforeClaim', 'empty', 'success', 'wrongJob', 'rebuild', 'changedPort', 'wrongPort', 'printError', 'lostAck')) {
    $downloads = $claims = $finishes = $sent = $closed = $quit = 0
    $opened = $result = $null
    $failed = $disabled = $false
    try { Invoke-ReportPoll $null '事務所' '事務所 on Ne04:' } catch { $failed = $true }
    Assert-Condition ($failed -eq ($case -notin 'empty','success')) "$case 終了"
    if ($case -eq 'beforeClaim') {
        Assert-Condition ($claims -eq 0 -and $downloads -eq 0 -and $finishes -eq 0 -and $sent -eq 0) "$case 印刷待ちは未取得"
        continue
    }
    Assert-Condition ($claims -eq 1) "$case 取得回数"
    Assert-Condition ($sent -eq [int]($case -in 'success','printError','lostAck')) "$case 送信回数"
    Assert-Condition ($finishes -eq [int]($case -ne 'empty')) "$case 完了通知回数"
    if ($case -ne 'empty') {
        Assert-Condition ($result.token -ceq 'fixture') "$case ジョブ確認"
        Assert-Condition ($result.submitted -eq ($case -in 'success','lostAck')) "$case 送信結果"
    }
    Assert-Condition ($downloads -eq [int]($case -notin 'empty','wrongJob','rebuild')) "$case Excel 取得回数"
    if ($case -notin 'empty','wrongJob','rebuild') {
        Assert-Condition ($disabled -and $closed -eq 1 -and $quit -eq 1) "$case Excel の設定と終了"
        Assert-Condition (!(Test-Path -LiteralPath (Split-Path -Parent $opened))) "$case 一時領域"
    }
}
Write-Host 'オフライン試験に合格しました。'
