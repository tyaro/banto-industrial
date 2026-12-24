# KT-J4125 での Hub・ChronoGazer 24 時間運転

**`0.3.0-alpha.10` の公開前の検証版を使う手順**。両セットアップのビルド元は `cd8d3a43` で、2026-12-24 に公開した `v0.3.0-alpha.10`（`ade36bd4`）とは別のビルド。この検証版での結果は、公開版の受入にはならない。配布・本番導入や 72 時間の出荷判定は対象外。

試験 PC は Windows x64。管理者として開いた 64 ビット版のシェルを使う。資源監視は Windows PowerShell 5.1 と PowerShell 7.7.0 で検証済み。回収には Windows PowerShell 5.1 を使う。回収処理は .NET の `Add-Type` による C# のコンパイルと Windows の `winsqlite3.dll` を利用する。PowerShell の実行ポリシーとコード実行は環境の規定に従い、許可されない場合は中断する。集計は開発 PC の Python 3.11 以上で行う。

**同じ検証環境での再測定**では、前回のキット・測定結果・製品データを保持する。修正版を別の場所に展開し、ハッシュを照合する。前回と同じ試験専用サービス・設定・保存先で両製品が稼働中なら、再導入・再設定・運用モードの再切替は不要。前回の測定が終了していることを確認し、§1 の変数に実際の保存先と新しい測定先・回収先（例 `measure-02`、`export-02`）を指定する。§2 の承認と稼働・記録、空き容量を確認してから、修正版で全期間を測り直す。

## 1. 新規の試験専用 PC で準備する

試験 LAN を外した状態で始める。**既存の製品、サービス、プロファイルまたはデータがあれば中断する**。上書きや削除で準備しない。「アプリと機能」と次の出力を確認する。

```powershell
Get-CimInstance Win32_Service -Filter "Name='BantoHub' OR Name='ChronoGazer'" |
    Select-Object Name, State, PathName
Test-Path "$env:ProgramData\BantoHub"
Test-Path "$env:ProgramData\ChronoGazer"
```

1. `Get-FileHash .\KT-J4125-soak.zip -Algorithm SHA256` を、開発側で控えた `KT-J4125-soak.zip.sha256` の値と照合する。一致したら新規フォルダーに展開し、以降はその直下で操作する。各ファイルの SHA-256 は `SHA256SUMS.txt`、ビルド元は `SOURCE_COMMIT.txt` で照合する。
2. 直下の Hub と ChronoGazer のセットアップを順に実行する。新規導入時はセットアップがそれぞれ `BantoHub` と `ChronoGazer` を登録し、サービスは停止状態で始まる。運用モードへの切替は導入後に行う。上のサービス照会を再実行し、両方の実名・実行パスと `Stopped` を確認する。登録漏れや想定外の起動があれば中断する。
3. 同梱の `config/README.md` に従い、接続を無効にしたまま両製品に読取専用の設定を用意する。`config/hub-tags.csv` は Hub 専用。試験中のスリープ・自動再起動の有無、保持期間、空き容量、時刻とタイムゾーンを確認して記録する。

```powershell
$hubRoot = "$env:ProgramData\BantoHub\profiles\default"
$hubData = "$hubRoot\data"
$hubDb = "$hubRoot\config\banto-hub.sqlite3"
$chronoData = "$env:ProgramData\ChronoGazer\data"
$measurement = 'C:\KT-Soak\measure-01'
$export = 'C:\KT-Soak\export-01'
```

`C:\KT-Soak` はアクセスを試験担当者に限定した作業用の親フォルダーとして用意する。測定先・回収先には毎回別の未作成のパスを使い、製品の保存先の外に置く。

## 2. 承認後にだけ接続して測定する

**利用者と設備担当者が試験専用 R08ENCPU の対象、読取範囲、空きポート、同時接続と運転期間を確認し、承認するまで、配線・接続テスト・収集を行わない。** 書込み、生存信号、時計合わせ、意図的な断線は行わない。

承認後は `config/README.md` の手順で両製品から別ポートで直接収集する。各製品の試験設定を保存してから、試験 PC のデスクトップアプリで管理者として次の操作を行う。ブラウザーからは切り替えられない。

- **Hub** は「状態」→「Windows サービス」→「運用モードに切り替える」。切替後は「Hub の実行場所」に「運用モード（サービスで Hub を動かしています）」と出ることを確認する。
- **ChronoGazer** は「設定」→「運用モード」→「このPCで常時記録する（運用モード）」。試験用のため「Windows の起動時に自動で開始する（推奨）」のチェックを外して「運用モードに切り替える」を押し、確認画面で承認する。

`Get-Service -Name BantoHub,ChronoGazer` で両方が `Running` であることを確認する。各製品の設定とログで実際の保存先を確認し、§1 の既定パスと異なる場合は実際のフルパスに置き換える。**サービス切替後に両製品とも 2 分以上暖機**し、各製品で 16 点の値・品質と 1 秒周期の記録、日別 DB の作成を確認する。測定前に遅延の境界（ms）を決める。収集予定の基準時刻とグループ ID は製品ごとに控える。

管理者権限でタスクが参照するため、キットは他の一般ユーザーが書き込めないローカル固定ドライブの専用フォルダーへコピーし、ハッシュ照合後にそこで実行する。共有フォルダーから直接起動しない。

**起動前に、タスクが使う Windows PowerShell 5.1 の実行ポリシーを確かめる。** PowerShell 7 とは設定が別で、起動用のシェルで動いてもタスク側では拒否されることがある。

```powershell
& "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -Command 'Get-ExecutionPolicy -List'
```

`MachinePolicy`・`UserPolicy`・`Process`・`CurrentUser`・`LocalMachine` の順に見て、最初の `Undefined` 以外の値が有効になる。`RemoteSigned` なら引数は足さず、下のファイルの確認へ進む。すべて `Undefined` のとき（Windows クライアントの既定は `Restricted`）か、`CurrentUser`・`LocalMachine` の値が `Restricted` のときは、タスクからスクリプトを起動できない。`Start-SoakTask.ps1` は実行ポリシーを変えないので、**環境の規定で許され、管理者の承認を得た場合だけ**、同じフォルダーに起動用のコピーを作り、このタスクの引数にだけ `-ExecutionPolicy RemoteSigned` を足す。PC の設定と、ハッシュを照合した元のファイルは変えない。

```powershell
$from = '-NoProfile -NonInteractive -WindowStyle Hidden -File'
$source = [IO.File]::ReadAllText("$PWD\Start-SoakTask.ps1")
if (($source -split [regex]::Escape($from)).Count -ne 2) { throw '置き換える箇所が 1 つではありません。' }
$to = '-NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -WindowStyle Hidden -File'
[IO.File]::WriteAllText("$PWD\Start-SoakTask-RemoteSigned.ps1", $source.Replace($from, $to), [Text.UTF8Encoding]::new($true))
```

この場合は、起動でコピーのほうを実行し、コピーを使ったことと承認者を試験の記録に残す。`MachinePolicy`・`UserPolicy` の値は引数では変えられず、`AllSigned` の環境では未署名のキットを使えない。どちらも規定を回避せず中断する。

**次に、スクリプトにダウンロード由来の印（`Zone.Identifier`）が無いことと、タスクと同じ PowerShell で読み込めることを確かめる。** `RemoteSigned` でも、インターネット由来の印が付いた未署名のスクリプトは拒否される。ハッシュの照合ではこの印は分からない。

```powershell
Get-Item -Path "$PWD\*.ps1" -Stream Zone.Identifier -ErrorAction SilentlyContinue | Select-Object FileName
& "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -File "$PWD\Measure-Soak.ps1"
```

1 行目は、何も出なければ印は無い。2 行目は引数を渡さないので測定は始まらない。**必須パラメーター（`HubService` など）の不足のエラーなら読み込めている**。「読み込めません」「デジタル署名されていません」なら、実行ポリシーで拒否されている。起動用のコピーを使うときは、2 行目の `-File` の前にも `-ExecutionPolicy RemoteSigned` を足して確かめる。

印があれば起動しない。環境の規定で許され、管理者の承認を得た場合だけ、ハッシュを照合したキットのファイルに限って `Unblock-File` で印を外し（中身とハッシュは変わらない）、上の 2 つをもう一度確かめて、外したファイルと承認者を記録に残す。許可されない場合は中断する。

**最後に、起動用スクリプトを動かすシェル自身の実行ポリシーを確かめる。** タスク側の確認だけでは、起動できるとは限らない。起動に使う管理者のシェルで `Get-ExecutionPolicy -List` を実行し、上と同じ順で有効な値を見る。`RemoteSigned` ならそのまま起動する。`Restricted` のときは、起動用のコピーも実行できない。環境の規定で許され、管理者の承認を得た場合だけ、このシェルに限って次を実行し、記録に残す。シェルを閉じれば元に戻る。許可されない場合は中断する。

```powershell
Set-ExecutionPolicy -Scope Process -ExecutionPolicy RemoteSigned
```

この設定は、同じシェルから開く PowerShell にも引き継がれるが、タスクには引き継がれない。先に実行するとタスク側の確認が `RemoteSigned` に見えてしまうので、**必ずタスク側の確認をすべて終えてから実行する**。やり直すときは新しいシェルで始める。

```powershell
.\Start-SoakTask.ps1 -HubService BantoHub -ChronoService ChronoGazer `
    -HubDataDir $hubData -ChronoDataDir $chronoData -OutputDir $measurement `
    -DurationSeconds 86520 -IntervalSeconds 60
```

測定は 24 時間と前後の余裕計 120 秒。タスクスケジューラに `\Banto-KT-Soak` をトリガーなしで登録し、その場で 1 回起動する。現在の管理者の対話ログオンで Windows 標準の PowerShell 5.1 を使い、パスワードは保存しない。実行上限は測定時間に 1 時間を加えた長さ。既存の同名タスクや測定先には上書きしない。

初回採取が表示されたら起動用の窓や Codex は閉じてよい。**Windows からサインアウトせず、スリープ・再起動・時計変更を避ける**。設定や展開先を変更しない。自動再実行は行わず、異常・中断時も別の運転とつなぎ合わせない。

### 進捗と異常時の確認

別のウィンドウで修正版の展開先を開き、同じ `$measurement` を指定する。進捗の確認には次のコマンドを使う。削除共有（`FileShare.Delete`）を許可して読み、ファイルを閉じてから JSON を解析する。監視中はエディターや `Get-Content` で進捗ファイルを直接開かない。

```powershell
.\Read-Measurement.ps1 -MeasurementDir $measurement
Get-ScheduledTask -TaskPath '\' -TaskName Banto-KT-Soak | Select-Object State,Actions
Get-ScheduledTaskInfo -TaskPath '\' -TaskName Banto-KT-Soak | Select-Object LastRunTime,LastTaskResult
```

開始から 60 秒後にも採取数と `end_ms` が進み、タスクが Running であることを確認する。初回採取の確認が 30 秒でタイムアウトしても裏で測定が続く場合がある。再起動せず上記の状態と CSV を調べる。`running` のまま更新が止まり、タスクが終了していれば中断扱いとする。

終了後は今回の実行先・開始時刻を照合し、タスクが Ready に戻ったことと終了コードを記録する。正常終了には `LastTaskResult` が 0 であることと §3 の測定結果の両方が必要。監視プロセスの終了を確認後、今回作成したタスクだけを `Unregister-ScheduledTask -TaskPath '\' -TaskName Banto-KT-Soak` で解除する。異常時も測定原本を保持する。

監視側は `measurement.json` の置換で共有違反（`0x80070020`）が発生したときだけ、100 ミリ秒間隔で最大 5 回再試行する。CSV の同じ測定行は再出力しない。再試行で回復した場合も、測定先の `measurement-errors.jsonl` に例外発生日時、処理名、測定数、試行番号、再試行の有無、HResult、メッセージ、スタックを残す。

失敗時は終了状態の保存を別途 1 回だけ試みる。保存できないと進捗が `running` のまま残る場合がある。監視プロセスの終了、画面のエラー、ログと CSV の末尾を確認する。JSON・CSV・ログ・残った一時ファイルを元の場所で保全し、手修正や前回分への追記は行わない。ログにはローカルパスなどが含まれるため、通常の回収には含めない。

## 3. 正常停止して回収する

`status` が `completed`、`clock_changed` が `false` で、予定時間を満たすか確認する。結果と終了時刻を控え、各画面で収集・記録を停止して画面を閉じる。対象が上で確認した試験専用サービスと一致することを再確認し、正常停止する。

```powershell
Stop-Service -Name ChronoGazer
Stop-Service -Name BantoHub
Get-Service -Name BantoHub,ChronoGazer
```

両方が `Stopped` であることを確認してから実行する。停止に失敗したら強制終了せず中断する。DB の WAL や journal を削除して回収を続けない。

```powershell
.\Export-Soak.ps1 -MeasurementDir $measurement -HubDataDir $hubData `
    -ChronoDataDir $chronoData -HubDb $hubDb -OutputDir $export
```

正常終了した回収先だけを開発 PC に移す。直下に `measurement.json` と `resources.csv`、`hub` と `chrono` の各配下に `data` と `events.sqlite3` がある。後者は集計用の抜粋。`-HubDb` は試験 PC 内でイベントを読み出すための入力に限る。**両製品の設定 DB や資格情報は開発 PC に転送しない。** 回収した時系列にも実測値が含まれるため、持ち出し先を制限する。

### 最終保存に失敗して進捗が running のまま残った場合

通常の回収は `running` を拒否する。**操作者が監視プロセスの終了を確認できた場合だけ**、両試験サービスを上記の手順で正常停止し、両方が `Stopped` であることを確認してから、次のコマンドで完了未確認の資料を回収する。CSV は最終 JSON 保存より先に閉じるため、CSV が開けることや時刻の更新が止まったことだけで終了を判断しない。終了を確認できなければ回収を保留する。

```powershell
.\Export-Soak.ps1 -MeasurementDir $measurement -HubDataDir $hubData `
    -ChronoDataDir $chronoData -HubDb $hubDb -OutputDir $export -RecoverUnconfirmed
```

毎回新しい回収先を指定する。CSV に書き手が残っている場合や、回収中に進捗内容の変更を検出した場合は回収を中止する。失敗した回収先は使用しない。JSON と CSV は原本のままコピーされる。最終の CSV 行があっても `completed` には変更せず、原本や回収先に手を加えない。回収時の「完了未確認」と集計時の「監視の完了または予定時間の到達を確認できません」を記録し、正常完了として扱わない。

## 4. 開発 PC で集計する

リポジトリのルートで実行する。日別 DB の `tstore_groups` で `Read1s` の `group_key` と `period_ms=1000` を照合する。専用コマンドには周期を付けず、各製品の実際のキーを渡す。時刻はすべて UTC epoch ミリ秒。

```powershell
$copy = 'D:\KT-Soak\export-01'
python -X utf8 -m scripts.kt_soak.inspect_run $copy
```

測定開始以降の最初の収集予定時刻を製品ごとに指定する。暖機中の予定時刻に 1000 ms の整数倍を足して求める。実測の先頭行に合わせ直すと冒頭の欠測や遅延を見落とす。刻みにそろえて記録する版（[設計](../crates/banto-collect-clock-grid-design.md)）では、予定時刻は毎秒ちょうどなので、測定開始以降の最初の秒を指定し、`--estimated-starts` は使わない。この版の遅延の欄は 0 になるので、遅れは収集の遅れのイベントで見る。

予定が不明な場合は上のコマンドが監視開始前 60 秒の記録から推定した起点を使い、下のコマンドの `--duration-secs 86400` の後ろに **`--estimated-starts` を追加**する。両製品の枠と遅延は参考値として扱う。推定できない場合は時刻を補わず未測定と記録する。

```powershell
$hubStart = Read-Host 'Hub の初回予定 (ms)'
$chronoStart = Read-Host 'ChronoGazer の初回予定 (ms)'
$hubGroup = Read-Host 'Hub のキー（例 grp:1）'
$chronoGroup = Read-Host 'ChronoGazer のキー（例 grp:1）'
$late = Read-Host '運転前に決めた遅延の境界 (ms)'
$savedEncoding = [Console]::OutputEncoding
try {
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    $result = python -X utf8 -m scripts.kt_soak.report $copy `
        --hub-start-ms $hubStart --chrono-start-ms $chronoStart `
        --hub-group $hubGroup --chrono-group $chronoGroup --late-ms $late --duration-secs 86400
    if ($LASTEXITCODE -ne 0) { throw '集計に失敗しました' }
} finally {
    [Console]::OutputEncoding = $savedEncoding
}
$result | Set-Content -Encoding UTF8 -LiteralPath "$copy\report.md"
```

両製品とも初回予定から 86,400 秒間（終端を含まない）。資源は余裕時間を含む監視全体を使用する。監視期間外はその製品を未測定とする。短縮・中断・監視の欠け、停止や再起動、時計のずれ、収集の欠測と重複、遅延、接続イベント、1 時間後からのメモリ推移を確認し、異常時刻と対応を追記する。NULL を含む行と行のない枠は別集計。監視点の間の短い停止を含め、観測だけでは断定できないことを残す。終了コード 0 は集計処理の終了を示し、合否は判定しない。

D10001 は各製品の測定期間で値の変化回数と最長同値期間を確認する。65535 → 0 は通常の変化として数える。欠測枠・NULL をまたがず、比較できる記録がないときや列がないときは未測定とする。両製品の採取時刻は独立しているため、行単位の一致は求めない。

## 5. 開発側でキットを再生成する

開発 PC のリポジトリ直下で次の試験を行う。サービス照会は模擬し、PLC や実サービスは操作しない。結合試験は日付をまたぐ 24 時間分の模擬データを使う。

```powershell
node --test scripts/kt_soak/config/test-config.mjs
python -X utf8 -B -m unittest discover -s scripts/soak_report -t .
python -X utf8 -B -m unittest discover -s scripts/kt_soak -t .
powershell.exe -NoProfile -File scripts/kt_soak/Test-Measure.ps1
powershell.exe -NoProfile -File scripts/kt_soak/Test-SoakTask.ps1
powershell.exe -NoProfile -File scripts/kt_soak/Test-Export.ps1
powershell.exe -NoProfile -File scripts/kt_soak/Test-Kit.ps1
```

セットアップを作り直す場合は、指定したビルド元の作業ツリーで `scripts/build-release.ps1` と `scripts/build-release-chronogazer.ps1` をこの順に PowerShell 7 で実行する。それぞれ `-OutDir` で別々の空の出力先を指定する。

同じビルド元の検証用セットアップ 2 本を用意し、手順・設定・スクリプトを含むリポジトリのルートで実行する。再生成先は未作成のディレクトリにする。

```powershell
$source = git rev-parse 'cd8d3a43^{commit}'
$hubSetup = Read-Host 'Hub セットアップの絶対パス'
$chronoSetup = Read-Host 'ChronoGazer セットアップの絶対パス'
.\scripts\kt_soak\New-Kit.ps1 -HubSetup $hubSetup -ChronoSetup $chronoSetup `
    -SourceCommit $source -OutDir 'D:\KT-Soak\kit-01'
```

出力は `KT-J4125-soak.zip` と `KT-J4125-soak.zip.sha256`。再生成のたびにハッシュを取り直し、使用した版とともに保存する。
