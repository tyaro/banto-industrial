#Requires -Version 5.1
<#
開発 PC で KT-J4125 用の持ち出し ZIP を作る。ビルド元は引数で明示する。
両製品のリリース用スクリプトが出力した同版の x64 セットアップを指定する。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$HubSetup,
    [Parameter(Mandatory)][string]$ChronoSetup,
    [Parameter(Mandatory)][ValidatePattern('^[a-fA-F0-9]{40}$')][string]$SourceCommit,
    [Parameter(Mandatory)][string]$OutDir
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression

function Add-KitEntry([string]$Name, [IO.Stream]$Source) {
    # 同じストリームでハッシュ計算と格納を行う。
    $hash = (Get-FileHash -Algorithm SHA256 -InputStream $Source).Hash.ToLowerInvariant()
    $Source.Position = 0
    $entry = $archive.CreateEntry($Name, [IO.Compression.CompressionLevel]::Fastest)
    $destination = $entry.Open()
    try { $Source.CopyTo($destination) }
    finally { $destination.Dispose() }
    return "$hash  $Name"
}

$hub = Get-Item -LiteralPath $HubSetup
$chrono = Get-Item -LiteralPath $ChronoSetup
if ($hub.Name -notmatch '^BantoHub_([0-9A-Za-z.+-]+)_x64-setup\.exe$') {
    throw 'BantoHub の x64 セットアップを指定してください。'
}
$version = $Matches[1]
if ($chrono.Name -ne "ChronoGazer_${version}_x64-setup.exe") {
    throw "同じ版 ($version) の ChronoGazer x64 セットアップを指定してください。"
}
# 許可したファイルだけを格納する。テスト・集計コードや作業フォルダーの中身は取り込まない。
$files = [ordered]@{
    $hub.Name = $hub.FullName
    $chrono.Name = $chrono.FullName
    'Start-SoakTask.ps1' = "$PSScriptRoot\Start-SoakTask.ps1"
    'Measure-Soak.ps1' = "$PSScriptRoot\Measure-Soak.ps1"
    'Read-Measurement.ps1' = "$PSScriptRoot\Read-Measurement.ps1"
    'Export-Soak.ps1' = "$PSScriptRoot\Export-Soak.ps1"
    'config/README.md' = "$PSScriptRoot\config\README.md"
    'config/hub-tags.csv' = "$PSScriptRoot\config\hub-tags.csv"
    'README.md' = "$PSScriptRoot\..\..\docs\testing\kt-j4125-soak.md"
}
foreach ($path in $files.Values) {
    if (![IO.File]::Exists($path) -or [IO.FileInfo]::new($path).Length -eq 0) {
        throw "同梱するファイルが無いか空です: $path"
    }
}

$output = (New-Item -ItemType Directory -Path $OutDir).FullName
$name = 'KT-J4125-soak.zip'
$zip = [IO.Path]::Combine($output, $name)
$file = [IO.File]::Open("$zip.partial", 'CreateNew', 'Write', 'None')
try {
    $archive = [IO.Compression.ZipArchive]::new($file, 'Create')
    try {
        $lines = foreach ($item in $files.GetEnumerator()) {
            $stream = [IO.File]::OpenRead($item.Value)
            try { Add-KitEntry $item.Key $stream }
            finally { $stream.Dispose() }
        }
        $source = [IO.MemoryStream]::new([Text.Encoding]::ASCII.GetBytes($SourceCommit.ToLowerInvariant() + "`n"))
        try { $lines += Add-KitEntry 'SOURCE_COMMIT.txt' $source }
        finally { $source.Dispose() }
        $sums = [IO.MemoryStream]::new([Text.Encoding]::ASCII.GetBytes(($lines -join "`n") + "`n"))
        try { $null = Add-KitEntry 'SHA256SUMS.txt' $sums }
        finally { $sums.Dispose() }
    } finally { $archive.Dispose() }
} finally { $file.Dispose() }
[IO.File]::Move("$zip.partial", $zip)
$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
$checksum = "$hash  $name"
Set-Content -LiteralPath "$zip.sha256" -Value $checksum -Encoding Ascii
Write-Output $checksum
