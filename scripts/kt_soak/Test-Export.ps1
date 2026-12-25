#Requires -Version 5.1
# 開発機専用。実サービスの代わりにこのスコープの関数を呼び、合成 DB だけを扱う。
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$mockServices = @{running=''; checks=0}
function Get-Service {
    [CmdletBinding()]
    param([string]$Name)
    if ($Name -notin 'MockHub','MockChrono') { throw '予期しないサービスです。' }
    $mockServices.checks++
    [pscustomobject]@{ ServiceName=$Name; Status=$(if ($Name -eq $mockServices.running) {'Running'} else {'Stopped'}) }
}

$exporter = Join-Path $PSScriptRoot 'Export-Soak.ps1'
$base = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$name = "kt-soak-試験 # ' " + [Guid]::NewGuid().ToString('N')
$root = Join-Path $base $name
$null = New-Item -ItemType Directory -Path $root
$params = @{
    MeasurementDir="$root\measure"; HubDataDir="$root\hub"; ChronoDataDir="$root\chrono"
    HubDb="$root\settings.sqlite3"; OutputDir="$root\out"
}

function Assert-Refused([string]$Text) {
    try { & $exporter @params }
    catch {
        if ($_.Exception.Message -notmatch $Text) { throw }
        return
    }
    throw "回収拒否が必要です: $Text"
}

Push-Location (Join-Path $PSScriptRoot '..\..')
try {
    @'
from pathlib import Path
import json, sqlite3, sys
from scripts.soak_report.test_sources import make_tstore, make_hub, make_historian
p = Path(sys.argv[1])
for folder in ('measure','hub','chrono/events'):
    (p/folder).mkdir(parents=True)
(p/'measure/measurement.json').write_text(json.dumps(dict(
    hub_service='MockHub', chrono_service='MockChrono', status='completed')))
(p/'measure/resources.csv').write_text('test')
for product in ('hub','chrono'):
    make_tstore(p/product/'19700101-001.sqlite3', [(1000,1,2)])
    make_tstore(p/product/'19700102-001.sqlite3', [(86400000,1,2)])
    (p/product/'other.sqlite3').write_bytes(b'SECRET')
late = ['collection_late_entered', 'collection_late_cleared']
make_hub(p/'settings.sqlite3', [(1000,'conn:1','plc_disconnected'),
    (1200,'conn:1',late[0]), (1250,'conn:1',late[1])])
with sqlite3.connect(p/'settings.sqlite3') as db:
    db.execute("CREATE TABLE settings AS SELECT 'SECRET' AS private")
make_historian(p/'chrono/events/events.sqlite3', [
    (1000,'conn:2','plc_disconnected'), (1100,'conn:2','plc_disconnected'),
    (1300,'conn:2','plc_reconnected'), (1400,'conn:2','plc_connected'),
    (1500,'conn:2','plc_connected'), (1600,'conn:2','plc_connected'),
    (1700,'conn:2',late[0]), (1800,'conn:2',late[1])])
with sqlite3.connect(p/'chrono/events/events.sqlite3') as db:
    db.executescript("""
      UPDATE events SET replaces_seq=1 WHERE seq=2;
      UPDATE events SET voided=1 WHERE seq=4;
      UPDATE events SET category='note' WHERE seq=5;
      UPDATE events SET producer='other' WHERE seq=6;
      INSERT INTO event_gaps VALUES ('local','19700101','19700101',100,200);
      INSERT INTO event_gaps VALUES ('other','19700101','19700101',100,200);
      PRAGMA user_version=1;
    """)
'@ | python -B - $root
    if ($LASTEXITCODE) { throw '合成 DB の作成失敗' }
    foreach ($service in 'MockHub','MockChrono') {
        $mockServices.running = $service
        Assert-Refused '停止'
    }
    $mockServices.running = ''
    foreach ($suffix in 'settings.sqlite3-wal','chrono\events\events.sqlite3-journal','hub\19700101-001.sqlite3-wal') {
        $file = Join-Path $root $suffix
        [IO.File]::WriteAllText($file, 'pending')
        Assert-Refused 'WAL'
        Remove-Item -LiteralPath $file
    }
    Assert-Refused '形式 2'
    'import sqlite3,sys; sqlite3.connect(sys.argv[1]).execute("PRAGMA user_version=2")' |
        python -B - "$root\chrono\events\events.sqlite3"
    if ($LASTEXITCODE) { throw '形式 2 の設定失敗' }
    $before = $mockServices.checks
    & $exporter @params
    if (($mockServices.checks - $before) -ne 4) { throw '両サービスの停止確認不足' }
    Assert-Refused '新規'
    @'
from pathlib import Path
import sqlite3, sys
from scripts.soak_report.sources import events, samples
p = Path(sys.argv[1])
out = p/'out'
assert len([f for f in out.rglob('*') if f.is_file()]) == 8
for f in out.rglob('*'):
    if f.is_file(): assert b'SECRET' not in f.read_bytes()
for name in ('measurement.json','resources.csv'):
    assert (out/name).read_bytes() == (p/'measure'/name).read_bytes()
for product in ('hub','chrono'):
    assert list(samples(out/product/'data','grp:1',1000,0,90000000)) == [(1000,False),(86400000,False)]
late = ['collection_late_entered', 'collection_late_cleared']
source, rows, warnings, gaps = events(out/'hub/events.sqlite3',0,3000)
assert source == 'hub' and not gaps
assert rows == [(1000,'conn:1','plc_disconnected'),(1200,'conn:1',late[0]),(1250,'conn:1',late[1])], rows
source, rows, warnings, gaps = events(out/'chrono/events.sqlite3',0,3000)
assert source == 'chronogazer' and gaps and warnings
assert rows == [(1100,'conn:2','plc_disconnected'),(1300,'conn:2','plc_reconnected'),
                (1700,'conn:2',late[0]),(1800,'conn:2',late[1])], rows
with sqlite3.connect(out/'chrono/events.sqlite3') as db:
    assert db.execute('SELECT count(*) FROM events').fetchone()[0] == 4
    assert db.execute('SELECT count(*) FROM event_gaps').fetchone()[0] == 1
assert not any(p.rglob('*-shm'))
'@ | python -B - $root
    if ($LASTEXITCODE) { throw '回収内容の検証失敗' }
    $params.OutputDir = "$root\recovery"
    $json = "$root\measure\measurement.json"
    [IO.File]::WriteAllText($json, [IO.File]::ReadAllText($json).Replace('completed','running'))
    Assert-Refused '終了していません'
    $params.RecoverUnconfirmed = $true
    $mockServices.running = 'MockChrono'
    Assert-Refused '停止'
    $mockServices.running = ''
    $writer = [IO.File]::Open("$root\measure\resources.csv", 'Open', 'Write', 'Read')
    try { Assert-Refused 'CSV の書き手' }
    finally { $writer.Dispose() }
    if (Test-Path -LiteralPath $params.OutputDir) { throw '拒否時に出力が作成されました。' }
    Write-Output 'Export-Soak mock checks passed'
} finally {
    Pop-Location
    if ([IO.Path]::GetFullPath($root) -eq [IO.Path]::Combine($base, $name) -and
        [IO.Path]::GetFileName($root) -eq $name) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
