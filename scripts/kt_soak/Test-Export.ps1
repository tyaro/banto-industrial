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
from scripts.soak_report.test_sources import (AFTER_WINDOW, BAD_DETAILS, DROPS, HUB_LOST,
    TWO_GROUPS, make_tstore, make_hub, make_historian)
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
bad = [(2500+i,'conn:1',kind,detail) for i,(kind,detail) in enumerate(BAD_DETAILS)]
make_hub(p/'settings.sqlite3', [(1000,'conn:1','plc_disconnected'), *TWO_GROUPS, *DROPS, *bad, *AFTER_WINDOW,
    *HUB_LOST])
with sqlite3.connect(p/'settings.sqlite3') as db:
    db.execute("CREATE TABLE settings AS SELECT 'SECRET' AS private")
make_historian(p/'chrono/events/events.sqlite3', [
    (1000,'conn:2','plc_disconnected'), (1100,'conn:2','plc_disconnected'),
    (1300,'conn:2','plc_reconnected'), (1400,'conn:2','plc_connected'),
    (1500,'conn:2','plc_connected'), (1600,'conn:2','plc_connected'),
    (300,None,'collection_started'), *TWO_GROUPS, *DROPS, *bad, *AFTER_WINDOW])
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
from argparse import Namespace
from pathlib import Path
import sqlite3, sys
from scripts.soak_report.__main__ import report
from scripts.soak_report.sources import events, gaps, samples, save_until_stop
from scripts.soak_report.test_sources import (AFTER_WINDOW, BAD_DETAILS, DROPPED_ROWS, DROPS,
    SAVE_LATE, TWO_GROUPS, WORST_WHY)
p = Path(sys.argv[1])
out = p/'out'
assert len([f for f in out.rglob('*') if f.is_file()]) == 8
for f in out.rglob('*'):
    if f.is_file(): assert b'SECRET' not in f.read_bytes()
for name in ('measurement.json','resources.csv'):
    assert (out/name).read_bytes() == (p/'measure'/name).read_bytes()
for product in ('hub','chrono'):
    assert list(samples(out/product/'data','grp:1',1000,0,90000000)) == [(1000,False),(86400000,False)]
# 回収で取り出した列と、元の詳細文から Python で取り出した値は同じになる。
def late_rows(path):
    return [r for r in events(path,0,3000)[1] if r[2].startswith('collection_late_')]
for product, original in (('hub', p/'settings.sqlite3'), ('chrono', p/'chrono/events/events.sqlite3')):
    exported = late_rows(out/product/'events.sqlite3')
    assert exported == late_rows(original), exported
    assert len(exported) == len(TWO_GROUPS) + len(BAD_DETAILS)
    assert [r[3]['group'] for r in exported[:4]] == ['grp:1','grp:2','grp:2','grp:1'], exported
    assert all(r[3] is None for r in exported[4:]), exported
    # 「PC 測れず」は回収の後も内訳として読め、0 にはならない。
    assert exported[1][3]['breakdown']['pc_stall_ms'] is None, exported
    assert exported[2][3]['breakdown']['pc_stall_ms'] == WORST_WHY[3], exported
    # 集計まで通す。書式外の記録を含む期間は不完全になる。
    def lateness(end):
        args = Namespace(data=out/product/'data', events=out/product/'events.sqlite3',
                         start_ms=1000, end_ms=end, late_ms=100)
        return report(args, {'grp:1':1000}, [])['lateness']
    # 捨てた行の数は、回収の後の集計にも出る（接続キーの無い出来事も落ちない）。
    for path in (out/product/'events.sqlite3', original):
        saving = save_until_stop(path,0,3000)
        assert (saving['dropped_rows'], saving['dropped_rows_at_final_flush']) == DROPPED_ROWS, saving
        assert {key: saving[key] for key in SAVE_LATE} == SAVE_LATE, saving
    # 期間の後の停止までの保存も、回収の前後で同じになる（期間の外の出来事も持ち出す）。
    for start, end, status, lost in ((4000,5000,'failed',7), (7000,8000,'confirmed',0),
                                     (10000,11000,'unconfirmed',0)):
        saving = save_until_stop(out/product/'events.sqlite3', start, end)
        assert saving == save_until_stop(original, start, end), saving
        assert (saving['status'], saving['dropped_rows']) == (status, lost), saving
    # 出来事の欠けの範囲も同じになる。
    assert gaps(out/product/'events.sqlite3', 30000) == gaps(original, 30000)
    good = lateness(2000)
    assert good['max_duration_ms'] == 200 and good['unclosed_since_ms'] == [], good
    assert (good['max_late_ms'], good['over_count'], good['skipped']) == (900, 6, 4), good
    assert tuple(good['max_late_breakdown'].values()) == WORST_WHY, good
    assert not good['incomplete_reasons'], good
    broken = lateness(3000)
    assert broken['max_duration_ms'] is None and broken['max_late_ms'] is None, broken
    assert broken['incomplete_reasons'], broken
assert gaps(out/'hub/events.sqlite3', 30000) == [(21100,21200)]
saving = save_until_stop(out/'hub/events.sqlite3', 20000, 21000)
assert (saving['status'], saving['stopped_ms']) == ('unconfirmed', 21500), saving
source, rows, warnings, has_gaps = events(out/'hub/events.sqlite3',20000,22000)
assert has_gaps, warnings
source, rows, warnings, has_gaps = events(out/'hub/events.sqlite3',0,2000)
assert source == 'hub', source
assert [r[:3] for r in rows] == [(1000,'conn:1','plc_disconnected')] + [r[:3] for r in TWO_GROUPS], rows
source, rows, warnings, has_gaps = events(out/'chrono/events.sqlite3',0,2000)
assert source == 'chronogazer' and has_gaps and warnings
assert [r[:3] for r in rows] == [(300,None,'collection_started'), (1100,'conn:2','plc_disconnected'),
    (1300,'conn:2','plc_reconnected')] + [r[:3] for r in TWO_GROUPS], rows
with sqlite3.connect(out/'chrono/events.sqlite3') as db:
    assert db.execute('SELECT count(*) FROM events').fetchone()[0] == 3 + len(TWO_GROUPS) + len(DROPS) + len(BAD_DETAILS) + len(AFTER_WINDOW)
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
