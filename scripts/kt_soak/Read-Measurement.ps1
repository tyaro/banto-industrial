#Requires -Version 5.1
[CmdletBinding()]
param([Parameter(Mandatory)][string]$MeasurementDir)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# 置換前か置換後のどちらか一方を読み、JSON の解析を始める前に閉じる。
$path = (Get-Item -LiteralPath (Join-Path $MeasurementDir 'measurement.json')).FullName
$share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
$stream = [IO.File]::Open($path, 'Open', 'Read', $share)
try {
    $reader = [IO.StreamReader]::new($stream, [Text.Encoding]::UTF8)
    try { $json = $reader.ReadToEnd() }
    finally { $reader.Dispose() }
} finally {
    $stream.Dispose()
}
$json | ConvertFrom-Json
