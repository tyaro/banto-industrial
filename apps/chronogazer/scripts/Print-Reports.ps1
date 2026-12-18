#requires -Version 5.1
# Windows のログイン中に明示起動。例 .\Print-Reports.ps1 -Printer "事務所"
[CmdletBinding()]
param(
    [string]$Printer,
    [string]$BaseUrl = 'http://127.0.0.1:8721',
    [ValidateRange(5, 3600)][int]$PollSeconds = 30,
    [switch]$Once
)

function Assert-ReportServer([string]$Url) {
    if ($Url -cnotmatch '\Ahttps?://127\.0\.0\.1(:[0-9]{1,5})?/?\z' -or
        ([uri]$Url).Port -lt 1) { throw 'この PC の 127.0.0.1 のみ指定できます。' }
}

function Invoke-ReportApi($Client, $Path, $Payload = $null, [switch]$Excel) {
    $content = $response = $null
    try {
        if ($null -eq $Payload) {
            $response = $Client.GetAsync($Path).GetAwaiter().GetResult()
        } else {
            $content = [System.Net.Http.StringContent]::new(
                ($Payload | ConvertTo-Json -Compress), [Text.Encoding]::UTF8, 'application/json')
            $response = $Client.PostAsync($Path, $content).GetAwaiter().GetResult()
        }
        if ([int]$response.StatusCode -ne 200) { throw '応答が正常ではありません。' }
        if ($Excel) {
            if ($response.Content.Headers.ContentType.MediaType -ne
                'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet') {
                throw 'Excel 形式ではありません。'
            }
            return ,$response.Content.ReadAsByteArrayAsync().GetAwaiter().GetResult()
        }
        $text = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        if ($text) { ConvertFrom-Json -InputObject $text }
    } finally {
        if ($response) { $response.Dispose() }
        if ($content) { $content.Dispose() }
    }
}

function Get-ReportPrinter([string]$Name) {
    if ([string]::IsNullOrWhiteSpace($Name)) { throw '-Printer にプリンター名を指定してください。' }
    $devices = Get-Item -LiteralPath 'HKCU:\Software\Microsoft\Windows NT\CurrentVersion\Devices'
    try {
        $device = $devices.GetValue($Name)
        if ($device -notmatch '\Awinspool,([^,\r\n]+)\z') { throw 'プリンターのポートを確認できません。' }
        return "$Name on $($Matches[1])"
    } finally { $devices.Close() }
}

function New-ReportExcel {
    New-Object -ComObject Excel.Application
}

function Close-ReportObject($Object) {
    if ($null -ne $Object -and [Runtime.InteropServices.Marshal]::IsComObject($Object)) {
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($Object)
    }
}

function Send-ReportWorkbook($File, $Name, $FullName, [ref]$Sent) {
    $app = $books = $book = $null
    try {
        $app = New-ReportExcel
        $app.AutomationSecurity = 3 # msoAutomationSecurityForceDisable
        $app.EnableEvents = $false
        $app.DisplayAlerts = $false
        $books = $app.Workbooks
        $book = $books.Open($File, 0, $true)
        $app.ActivePrinter = $FullName
        if ((Get-ReportPrinter $Name) -cne $FullName -or $app.ActivePrinter -cne $FullName) { throw '印刷先が一致しません。' }
        $skip = [Type]::Missing
        [void]$book.PrintOut($skip, $skip, 1, $false, $FullName, $false)
        $Sent.Value = $true # Close や Quit が失敗しても送信済み
    } finally {
        try {
            if ($book) { [void]$book.Close($false) }
        } finally {
            try {
                if ($app) { [void]$app.Quit() }
            } finally {
                Close-ReportObject $book
                Close-ReportObject $books
                Close-ReportObject $app
            }
        }
    }
}

function Invoke-ReportPoll($Client, $Name, $FullName) {
    if ((Get-ReportPrinter $Name) -cne $FullName) { throw '印刷先が変わったため、印刷待ちを取得せず停止します。' }
    $claim = Invoke-ReportApi $Client '/api/report-print/claim' @{ printer = $Name }
    if ($null -eq $claim) { return }
    $job = $claim.job
    $id = [long]$job.id
    if ($id -lt 1 -or !$claim.token) { throw '印刷要求を確認できません。' }
    $submitted = $false
    try {
        if ($job.printer -cne $Name -or $job.kind -cnotmatch '\A(daily|monthly|yearly)\z' -or
            $job.period -cnotmatch '\A[0-9]{4}(-[0-9]{2}){0,2}\z' -or
            [long]$job.reportId -lt 1 -or [string]$job.revision -cne '1') {
            throw '印刷要求の内容が不正です。'
        }
        $path = '/api/report-finals/{0}/{1}/{2}/{3}/xlsx' -f
            [long]$job.reportId, $job.kind, $job.period, [long]$job.revision
        $bytes = Invoke-ReportApi $Client $path -Excel
        $folder = Join-Path ([IO.Path]::GetTempPath()) ("cg-print-" + [guid]::NewGuid().ToString('N'))
        $null = New-Item -ItemType Directory -Path $folder
        try {
            $file = Join-Path $folder 'report.xlsx'
            [IO.File]::WriteAllBytes($file, $bytes)
            Send-ReportWorkbook $file $Name $FullName ([ref]$submitted)
        } finally {
            if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file }
            [IO.Directory]::Delete($folder)
        }
    } finally {
        # 印刷結果が不明な場合も自動で取り直さない。finish の失敗時は停止する。
        $null = Invoke-ReportApi $Client "/api/report-print/$id/finish" @{
            token = $claim.token
            submitted = $submitted
        }
    }
    Write-Host "印刷ジョブ $id を送信しました。"
}

if ($MyInvocation.InvocationName -eq '.') { return }
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
Assert-ReportServer $BaseUrl
$destination = Get-ReportPrinter $Printer
Add-Type -AssemblyName System.Net.Http
$handler = [System.Net.Http.HttpClientHandler]::new()
$handler.AllowAutoRedirect = $false
$handler.UseProxy = $false
$handler.UseCookies = $false
$http = [System.Net.Http.HttpClient]::new($handler)
try {
    $http.BaseAddress = [uri]$BaseUrl
    $http.DefaultRequestHeaders.Add('X-Banto-Client', 'banto')
    $credential = Get-Credential -Message 'ChronoGazer 管理者のアカウント'
    $login = Invoke-ReportApi $http '/api/auth/login' @{
        username = $credential.UserName
        password = $credential.GetNetworkCredential().Password
    }
    $credential = $null
    if (!$login.token) { throw 'ログインできません。' }
    $http.DefaultRequestHeaders.Authorization = [System.Net.Http.Headers.AuthenticationHeaderValue]::new(
        'Bearer', $login.token)
    try {
        $identity = Invoke-ReportApi $http '/api/auth/identity'
        if ($identity.kind -cne 'account' -or $identity.role -cne 'admin') { throw '管理者が必要です。' }
        do {
            Invoke-ReportPoll $http $Printer $destination
            if (!$Once) { Start-Sleep -Seconds $PollSeconds }
        } until ($Once)
    } finally {
        $null = Invoke-ReportApi $http '/api/auth/logout' @{}
    }
} catch {
    throw '印刷処理を停止しました。接続・管理者権限・印刷先・ジョブの状態を確認してください。自動再送はしません。'
} finally {
    $http.Dispose()
}
