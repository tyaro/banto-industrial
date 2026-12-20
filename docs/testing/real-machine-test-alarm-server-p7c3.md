# 警報サーバー P7c-3 実機の受入の手順書（#1439）

> これは共通認証 I3 より前の版の試験記録です。現行版で利用者を設定するときは、§2 の `create-admin` と利用者管理の代わりに[警報サーバーの参加手順](../alarm-server/alarm-server-design.md#i3-での変更2026-12-12)を使ってください。以下の結果には I3 の実機確認は含みません。

作成日: 2026-12-10
状態: **実施済み（2026-12-10）**。結果は §13。確かめた範囲は、同じ版の exe での置き換え・VM（Hyper-V の Default Switch）からの LAN の接続・PRESHUTDOWN の経路まで。**未確認**: 異なる版への更新、Hub 側の証明書の作り直し（§6 の実サービスでの更新。ループバックでの再生成は確認済み）、PRESHUTDOWN の 30 秒の判定、実 LAN でのファイアウォールの規則の要否、§10 の実 LAN での一斉再接続。2026-12-20 に隔離したループバックでの計測結果を §10 に追記した。実施で見つけた手順の誤り（§6 の `prepare-place` の順、§7 の exe の出力の文字コード）は直してある。
関連: [alarm-server-design.md](../alarm-server/alarm-server-design.md) §6「P7c で決めたこと」（P7c-3 の項と「更新」の手順）、CI の更新・戻しの一巡 `.github/workflows/alarm-server-service-acceptance.yml`（#1499）、[product-structure.md](../product-structure.md)。

管理者の **PowerShell 7（`pwsh`）** で行う（`-SkipHttpErrorCheck`・`-SkipCertificateCheck` を使うので、Windows PowerShell 5.1 では動かない。別の PC の §9 も同じ）。`<…>` は自分の値に置き換える。キー・パスワード・API キーの値はこの文書にも記録にも書かない（指紋・版・時刻・終了コードだけ書く）。

## 0. 分担（どこで何を確かめるか）

| 確かめること                                                                                                                    | どこで                                                         |
| ------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| 警報サーバー単体と Hub の組み合わせ（exe を手で置き、サブコマンドを手で実行する）                                               | **このリポジトリの P7c-3（この手順書）**                       |
| インストーラによる新規・更新・戻し・アンインストール                                                                            | temp-scada の tyaro/temp-scada#534                             |
| SCADA の端末の側（指紋の登録の画面、401 を受けたらログインし直す、ACK のログインの小窓、別の PC の SCADA から実際につなぐこと） | tyaro/temp-scada#480（P6b）                                    |
| 更新・戻しの境界（exe だけ／`apply` で DB も戻る／`new-db` で退避／退避の失敗／判定できない）                                   | CI（#1499、S0〜S8 が緑）。実機では §7 の「正常な更新」1 本だけ |

temp-scada のインストーラはまだ無いので、この手順書はそれを待たない。

## 1. 準備

### 1.1 exe の作り方

`scripts/build-release.ps1` が `cargo build --release -p banto-alarm-server-host` をして、`dist/<version>/` に次を置き `SHA256SUMS.txt` に載せる（まだ pre-release には載っていない）。

- `banto-alarm-server-v<version>-windows-x86_64.exe`
- `banto-alarm-server.toml.example`

```powershell
# リポジトリの直下で（Hub のインストーラは要らないので -SkipInstaller。`-OutDir` は出力先）
pwsh .\scripts\build-release.ps1 -SkipInstaller -OutDir dist\p7c3
Get-Content dist\p7c3\SHA256SUMS.txt
```

記録する物: コミット、exe の SHA-256（`SHA256SUMS.txt` と一致すること）。

### 1.2 既存のサービスと置き場の確かめ（exe を置く前に）

exe を置く**前に**確かめる。既存の登録が同じパスを指していると、更新の確かめ（`check`）も DB の控えも無しに旧い exe を上書きしてしまうため。新規の前提（登録が無い・置き場が無い・置く先に exe が無い）に合わなければ、**何もコピーせずに止める**。

```powershell
$ErrorActionPreference = 'Stop'
$exe = 'C:\Program Files\BantoAlarmServer\banto-alarm-server.exe'   # 置く先（例。置き場所は自由）
$problems = @()
if (Get-Service BantoAlarmServer -ErrorAction SilentlyContinue) {
  $problems += "サービス BantoAlarmServer が登録済み（実行ファイル: $((Get-CimInstance Win32_Service -Filter "Name='BantoAlarmServer'").PathName)）"
}
if (Test-Path "$env:ProgramData\BantoAlarmServer") { $problems += "置き場 $env:ProgramData\BantoAlarmServer が残っている" }
if (Test-Path $exe) { $problems += "$exe が既にある" }
if ($problems) { $problems; throw '新規の前提に合わない。コピーせずに止める（下の分岐へ）' }
```

止まったときの分岐（どれにしたかを記録する）:

- 登録済みで、そのデータを残して試すなら、**§2〜§6 を飛ばして §7 の更新の手順**で新しい exe を入れる。
- 前の試験の物で要らないなら、**オーナーに確かめてから** `Stop-Service` → `& <登録済みの exe> uninstall` → 置き場と exe を手で消して、§1.2 からやり直す（`uninstall` は置き場・DB・鍵を消さない）。

### 1.3 置く

§1.2 が通ったときだけ。exe は登録後に動かさない（登録済みのパスは `install` では変わらない）。以降 `$exe` と書く。

```powershell
New-Item -ItemType Directory -Force (Split-Path $exe) | Out-Null
Copy-Item .\dist\p7c3\banto-alarm-server-v*-windows-x86_64.exe $exe
(Get-FileHash $exe -Algorithm SHA256).Hash     # SHA256SUMS.txt と一致すること
```

### 1.4 Hub（同じ PC）

- Hub がサービスで動いていて、TLS の口 `https://127.0.0.1:8723` があること。

```powershell
sc.exe query BantoHub
Test-NetConnection 127.0.0.1 -Port 8723
$cert = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2 "$env:ProgramData\BantoHub\tls\hub-cert.pem"
$cert.NotBefore; $cert.NotAfter; $cert.Thumbprint   # 期限が試験の間に切れないこと
```

- [Hub の購読キーの手順](../alarm-server/alarm-server-design.md#32-hub-からの値の取り方)で、警報サーバーの設定の `[hub].api_key` を用意する。キーの値は試験記録に残さない。
- Hub の `hub_id` を管理画面で確かめる。
- ビットを変える試験用のタグを Hub に 1 つ登録しておく（§5 で使う）。

## 2. 新規（手で実行する）

exe の置き方は §1.3。以降の順は設計書 §6「P7c で決めたこと」の新規と同じ。

```powershell
# ① install: 置き場 %ProgramData%\BantoAlarmServer\ を作って整え、サービスを手動開始で登録する
& $exe install
sc.exe qc BantoAlarmServer          # BINARY_PATH_NAME が $exe、START_TYPE が DEMAND_START
sc.exe qfailure BantoAlarmServer
# PRESHUTDOWN の設定は sc.exe に確かめる口が無い。§8.2 の再起動で実際に測る

# ③ TLS の身元（無ければ作る）。LAN で使うなら --dns/--ip は §9 で
& $exe prepare-tls --if-missing
# もう一度実行して「何も変えずに今の指紋が出る」ことを確かめる（冪等）
& $exe prepare-tls --if-missing

# ④ 設定: 雛形を置き場へコピーして管理者のメモ帳で編集する（外で作ったファイルを移動しない）
Copy-Item .\dist\p7c3\banto-alarm-server.toml.example "$env:ProgramData\BantoAlarmServer\banto-alarm-server.toml"
Start-Process notepad "$env:ProgramData\BantoAlarmServer\banto-alarm-server.toml" -Verb RunAs -Wait
#   hub_id = "<§1.4 の hub_id>"
#   [hub] url = "https://127.0.0.1:8723" / api_key = "<§1.4 のキー>"
#   tls_pinned_certs = ["""<%ProgramData%\BantoHub\tls\hub-cert.pem の PEM 全体>"""]

# ⑤ メモ帳で保存すると所有者が変わるので整える（編集のたびに実行）
& $exe prepare-place
```

期待する結果:

- `prepare-tls --if-missing` は 2 回目も終了コード 0 で、指紋・SAN・期限を出す（SAN にコンピューター名・`localhost`・`127.0.0.1`）。指紋が 1 回目と同じ。
- `prepare-place` の後、`Get-Acl "$env:ProgramData\BantoAlarmServer"` の所有者と ACL が SYSTEM と Administrators だけ。

### 2.1 `create-admin`（Windows の配布での非表示の入力）

2 通りを**両方**確かめる。

```powershell
# (a) コンソールで打つ: パスワードは表示されず、2 回尋ねられ、一致して空でなければ作られる
& $exe create-admin --username p7c3admin

# (b) 標準入力で渡す（インストーラの形）。パスワードをコマンドラインに書かない
#   （PSReadLine の履歴 ConsoleHost_history.txt に残るため）。非表示で読んでから標準入力へ流す。
#   管理者が既にいる DB でも動く（first_admin.rs。作り直しの復旧の用途）ので、別の名前で作る。
$pw = Read-Host -AsSecureString 'p7c3admin2 のパスワード'
[System.Net.NetworkCredential]::new('', $pw).Password | & $exe create-admin --username p7c3admin2
Remove-Variable pw

# (c) 同じ名前でもう一度: 断られ、既存のアカウントは変わらない
$pw = Read-Host -AsSecureString '任意'
[System.Net.NetworkCredential]::new('', $pw).Password | & $exe create-admin --username p7c3admin2
Remove-Variable pw
```

期待する結果:

- (a) は入力が画面に出ない（エコーなし）。2 回の不一致・空は断られる。
- (b) は成功し、パスワードがファイルに残らない: `ConsoleHost_history.txt`（`(Get-PSReadLineOption).HistorySavePath`）と `Get-History` にパスワードが無い。`$env:TEMP` と置き場に平文の入力ファイルが作られていない。
- (c) は非ゼロで断られ、(b) で作ったアカウントでログインできる（§4 のログインで確かめる）。

`create-admin` はサービスを止めて実行する（データのフォルダの排他で止まっていることを確かめる）。ここではまだ §2.2 の起動の前なので止まっている。

### 2.2 起動と指紋

```powershell
Start-Service BantoAlarmServer
& $exe tls-fingerprint          # サービスと同じ設定で。SCADA に登録する指紋はこの出力（§2 ③ の出力ではない）
```

記録する物: 指紋（SHA-256、コロン区切り）、SAN、期限。

## 3. 実 SCM での登録・起動・停止

```powershell
sc.exe queryex BantoAlarmServer                 # RUNNING、PID を控える
Invoke-RestMethod http://127.0.0.1:8725/api/v1/status   # 認証なし
Stop-Service BantoAlarmServer
sc.exe query BantoAlarmServer                   # STOPPED
Start-Service BantoAlarmServer
Get-Content "$env:ProgramData\BantoAlarmServer\logs\banto-alarm-server-service.log" -Tail 30
```

期待する結果:

- `GET /api/v1/status` の本文が `{"version":"<版>","engine":{"state":"..."}}`（認証なしで読めるのは `version` と `engine.state` だけ）。`version` が §1.1 の版。定義を適用する前の `engine.state` は `not_applied`。
- 起動・停止がログ `logs\banto-alarm-server-service.log` に出て、STOP が成功（`STOPPED`、サービスの終了コードが 0）。

記録する物: `version`、`engine.state`、ログの起動・停止の行。

## 4. 認証の準備（以降の API 呼び出し用）

詳細の status・snapshot・定義の適用は認証が要る。API キーは `alarm.read` のスコープで読める。定義の適用は **`alarm.define` を持つログインのセッションだけ**（API キーは不可）。ログインのセッションはメモリだけに持たれ、**警報サーバーの再起動（§6・§7・§8 の再起動、§8.2 の OS の再起動）で切れる**。

### 4.1 試験用の利用者 eng を作る（最初の 1 回だけ）

`eng` のパスワードはオーナーが決め、**オーナーのパスワードの管理の道具（いつも使っている物）に控える**。この手順書・試験の記録・シェルの履歴には書かない（下は非表示で読んで変数に持つだけ）。

```powershell
$base = 'http://127.0.0.1:8725'
$csrf = @{ 'X-Banto-Client' = 'banto' }     # セッションの要求に要る（CSRF）

# 管理者でログイン（§2.1 で作った利用者）
$pw  = Read-Host -AsSecureString 'p7c3admin のパスワード'
$plain = [System.Net.NetworkCredential]::new('', $pw).Password
$login = Invoke-RestMethod -Method Post "$base/api/auth/login" -Headers $csrf -ContentType 'application/json' `
  -Body (@{ username = 'p7c3admin'; password = $plain } | ConvertTo-Json)
Remove-Variable plain, pw
$admin = @{ 'X-Banto-Client' = 'banto'; Authorization = "Bearer $($login.token)" }

# eng を作り、警報の権限（alarm.read・alarm.ack・alarm.define）を付ける
$pw  = Read-Host -AsSecureString 'eng に付けるパスワード（控えてから入力）'
$plain = [System.Net.NetworkCredential]::new('', $pw).Password
$u = Invoke-RestMethod -Method Post "$base/api/users" -Headers $admin -ContentType 'application/json' `
  -Body (@{ username = 'eng'; password = $plain; displayName = 'eng'; role = 'viewer' } | ConvertTo-Json)
Remove-Variable plain, pw
Invoke-RestMethod -Method Put "$base/api/users/$($u.id)" -Headers $admin -ContentType 'application/json' `
  -Body (@{ displayName = 'eng'; role = 'viewer'; permissions = @('alarm.read','alarm.ack','alarm.define') } | ConvertTo-Json) | Out-Null
```

管理者は既定では警報の権限を持たない（権限はロールとは別の軸）ので、`status/detail` などを読むには `eng` を使う。

### 4.2 eng でログインする（再起動の後は毎回ここから）

`eng` が既にあるときは §4.1 をやり直さない（同じ名前では作れない）。警報サーバーが応答してから（`GET /api/v1/status` が返ってから）ログインする。

```powershell
$base = 'http://127.0.0.1:8725'
$csrf = @{ 'X-Banto-Client' = 'banto' }
Invoke-RestMethod "$base/api/v1/status" | Out-Null      # 応答しないならログインに進まない
$pw  = Read-Host -AsSecureString 'eng のパスワード（控えた物）'
$plain = [System.Net.NetworkCredential]::new('', $pw).Password
$l2 = Invoke-RestMethod -Method Post "$base/api/auth/login" -Headers $csrf -ContentType 'application/json' `
  -Body (@{ username = 'eng'; password = $plain } | ConvertTo-Json)
Remove-Variable plain, pw
$eng = @{ 'X-Banto-Client' = 'banto'; Authorization = "Bearer $($l2.token)" }
Invoke-RestMethod "$base/api/v1/status/detail" -Headers $eng | Out-Null   # 401 ならログインに失敗している
```

## 5. 同じ PC の Hub に正しい PEM でつなぐ（REST の Hub ID の照合・WSS の購読・判定）

前提: §2 の設定が正しい PEM・API キー・`hub_id`。

### 5.1 定義の前（まだ Hub につながない）

警報サーバーは、定義が参照するタグがあるときだけ Hub への接続を作り、購読もそのタグだけを張る（`core/src/server.rs` の Hub の接続の作成、`hub.rs`）。定義がまだ無い間は、PEM・API キー・`hub_id` が正しくても Hub につながない。接続の確かめは §5.2 で最初の定義を適用した後に行う。

```powershell
Restart-Service BantoAlarmServer          # 設定を書き換えた後は再起動
# 再起動でセッションが切れたので §4.2 でログインし直す（$eng を作り直す）
$d = Invoke-RestMethod "$base/api/v1/status/detail" -Headers $eng
$d.hub          # 定義の前は null
$d.engine       # state・reason・pending_reconcile・unavailable_conditions・store_error
```

期待する結果: `hub` が null（まだつながない。これは正しい状態で、不合格にしない）、`engine.state` が `not_applied`。

### 5.2 定義の適用

最小の定義 1 件（警報ビット）。`source.tag` は §1.4 の試験用タグの Hub 上の名前。`hash` は警報サーバーが `definitions` から計算し直して照合する。**手で計算せず**、まず仮の hash で送って 400 の `computed` を読み、その値で送り直してよい（本番の SCADA は自分で計算する）。

```powershell
$defs = @(@{
  id = 'p7c3-alarm-1'; name = 'P7c-3 試験'; enabled = $true; severity = 'high'
  source = @{ kind = 'bit'; tag = '<試験用タグ名>'; activeWhen = $true }
  message = 'P7c-3 試験の警報'; onDelayMs = 0; offDelayMs = 0; ackMode = 'manual'
})
function Put-Defs($hash) {
  $body = @{ project_id = 'p7c3-project'; revision = 1; hash = $hash; definitions = $defs } | ConvertTo-Json -Depth 8
  Invoke-WebRequest -Method Put "$base/api/v1/definitions/<hub_id>" -Headers ($eng + @{ 'If-None-Match' = '*' }) `
    -ContentType 'application/json' -Body $body -SkipHttpErrorCheck
}
$r = Put-Defs ('0' * 64)      # 400 hash_mismatch。本文の computed が正しい hash
($r.Content | ConvertFrom-Json).computed
$r = Put-Defs '<上の computed>'   # 200。ETag が返る
```

適用した後に、Hub につながったこと（REST の Hub ID の照合・WSS の購読）を確かめる。

```powershell
$d = Invoke-RestMethod "$base/api/v1/status/detail" -Headers $eng
$d.hub          # connection・observed_hub_id・hub_id_matches（last_error は失敗のときだけ出る）
$d.engine
```

期待する結果: `hub.hub_id_matches` が `true`（`observed_hub_id` が設定の `hub_id` と同じ。REST の Hub ID の照合）、`hub.connection` が購読中を表す値 `live`（2026-12-10 の実機で確かめた綴り。つながらない間は `reconnecting`）。つながるまで数秒かかることがあるので、少し待って読み直してよい。

- 最初の適用は `If-None-Match: *`。2 回目以降は `If-Match: <GET の ETag>`（無いと 428）。
- API キーでの適用は 403（定義の適用は人のセッションだけ）。これも 1 回確かめる。

### 5.3 判定まで届くこと（ビットを変える）

ビットは試験用の PLC で変える（メモリ上の既定の機材: R08ENCPU `192.168.11.200:5200`、安全なアドレスは M1000〜2000。手元の模擬 PLC `gx3sim --slmp`〔`D:\develop\GXSimulator`〕でもよい）。Hub に試験用タグを登録して収集を開始し、そのタグが `<試験用タグ名>`。

```powershell
# 1) 0 → 1 に変える前: 定義を適用した後、初期値が来て Running になること
(Invoke-RestMethod "$base/api/v1/status/detail" -Headers $eng).engine.state    # reconciling → running
# 2) PLC のビットを 1 にする → 発報
Invoke-RestMethod "$base/api/v1/alarms/snapshot" -Headers $eng | ConvertTo-Json -Depth 8
# 3) 履歴
Invoke-RestMethod "$base/api/v1/alarms/history" -Headers $eng | ConvertTo-Json -Depth 8
# 4) ビットを 0 にして復帰、ACK（ここでは alarm.ack を持つログインのセッションを使う。alarm.read だけのキーは不可）
```

期待する結果:

- `engine.state` が `running`。`snapshot` に `p7c3-alarm-1` が発報中で出る。
- `history` に発報のイベントが 1 件（復帰・ACK の後は続きが増える）。
- WebSocket の購読（`GET /api/v1/alarms/stream`）で変化を受けたい場合は `wscat` などで接続（`Authorization: Bearer <トークン>` と `X-Banto-Client: banto`）。最初に snapshot、続いて変化が来る（SCADA 側の確認は #480）。
- ACK の本文の形は `core/src/ack.rs` の doc（`POST /api/v1/alarms/ack`、本文は `{"items":[{"id","occurrence","recurrence"}]}`。値は snapshot の condition から取る）。2026-12-10 の実機で 200・`result: "accepted"` を確かめた。復帰して確認した condition は snapshot に `display: "normal"` で残る（消えない）。

記録する物: `hub` の欄、`engine` の欄、snapshot と history の発報・復帰・ACK の時刻と値。

## 6. Hub の証明書の更新（古い PEM なら未接続、直すと戻る）

### 6.1 隔離した結合試験（2026-12-20 合格）

```powershell
cargo test --locked -p banto-alarm-server-core --test hub_integration hub_certificate_renewal_requires_replacing_the_pin_to_resume_subscription
```

[結合試験](../../apps/banto-alarm-server/core/tests/hub_integration.rs) では、一時 Hub の内部ビットを警報サーバーが購読する。Hub の `generate_identity` で証明書を 2 回生成し、同じループバックの TLS 待ち受けで切り替えた。各段階で警報サーバーを再起動し、同じ定義を再利用した。

| 待ち受け / 警報サーバーの pin | 確認結果                                                                                |
| ----------------------------- | --------------------------------------------------------------------------------------- |
| 更新前 / 旧                   | 購読が live、Hub ID が一致、判定が Running                                              |
| 更新後 / 旧                   | TLS 接続失敗、reconnecting、last_error は transport、判定は Unavailable（Disconnected） |
| 更新後 / 新                   | 購読が live に戻り、Hub ID が一致、last_error が消え、判定が Running                    |

TLS の終端は試験用で、接続先は試験内の Hub に限定した。配布版の更新コマンド、保護されたファイルへの保存、Windows サービスの再起動を通す確認は次の手順で行う。

### 6.2 試験機でのサービス更新

別の項目として行う。**Hub の証明書を作り直すと、同じ PC の Hub の他のクライアントの pin も変わる**ので、試験機で行う（ChronoGazer・sink を同じ Hub で使っているなら、その pin の書き換えも要る）。

```powershell
# Hub のサービスの証明書を作り直す（管理者。作り直したら pin しているクライアントを書き換える）
banto-hub-elev.exe prepare-hub-tls --renew      # パスは Hub の配置に合わせる（要確認: 実機の banto-hub-elev.exe の場所）
Restart-Service BantoHub                          # 新しい証明書で待ち受けさせる（要確認: 再起動が要るか）
Restart-Service BantoAlarmServer
# 再起動でセッションが切れたので §4.2 でログインし直す（$eng を作り直す）
(Invoke-RestMethod "$base/api/v1/status/detail" -Headers $eng).hub     # 古い PEM のまま: 未接続・last_error に理由
```

その後、`Stop-Service BantoAlarmServer` → `tls_pinned_certs` を新しい `%ProgramData%\BantoHub\tls\hub-cert.pem` に直す → `prepare-place` → `Start-Service BantoAlarmServer` → §4.2 でログインし直して、戻ることを確かめる（`prepare-place` は置き場の DB・ログも確かめるので、サービスが動いたままだと使用中〔os error 32〕で何も変えずに終了コード 1 になる。必ず止めてから）。切り替えの間は旧い証明書と新しい証明書の 2 件を並べてもよい。

**Hub の証明書を作り直せないとき（2026-12-10 の実施はこちら。オーナー決定）**: 同じ Hub を他のクライアント（temp-scada・ChronoGazer など）が pin していて作り直せない試験機では、Hub には触れず、警報サーバーの `tls_pinned_certs` を違う PEM（例: 警報サーバー自身の `tls\alarm-server.crt`）に替えて同じ状態（pin と Hub の証明書が合わない）を作る。止める → 設定の控えを置き場の中に取る → pin を替える → `prepare-place` → 起動、で未接続を見て、控えに戻して同じ順で復帰を見る。この方法では Hub 側の作り直しの手順（`prepare-hub-tls --renew`・Hub の再起動の要否）は確かめられないので、記録に「未」と書く。

期待する結果: 古い PEM のままだと `hub.connection` が接続中を示さず `hub.last_error` に失敗が出て、`engine.state` が `unavailable`（`reason` が `disconnected`）。正しい PEM に直すと、定義が残っているので §5.2 の適用の後と同じ状態（`hub_id_matches` が `true`・購読中）に戻り、判定が再開する。

記録する物: 古い PEM の間の `hub`・`engine`、直した後の `hub`・`engine`。

## 7. 更新の後に SCM から新しい版が起動する（手で 1 回）

境界（置き換えた後の失敗・戻し）は CI で確かめ済みなので、実機は「正常な更新」だけ。新しい版がまだ無いときは、**同じ版の exe で置き換えて**手順だけ確かめる（`version` が変わらないことは記録して「版の確認は未」と書く）。設計書の「更新」の 1〜9 を手で行う。

```powershell
# 前提: サービスが動いていて（§5 の後）、§5.3 の snapshot・history と指紋を控えてある
$ErrorActionPreference = 'Stop'
# exe はパイプの先へ UTF-8 で書く。PowerShell は既定（日本語の Windows は cp932）で読むので、これが無いと
# 文字化けして行が崩れ、下の db-migration= の行が読めずに 5 で止まる（2026-12-10 の 1 回目。implementation-checklist §3）
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
function Invoke-Step($label, [scriptblock]$cmd) {
  $out = & $cmd 2>&1 | Out-String
  $code = $LASTEXITCODE
  Write-Host "--- $label (exit $code)`n$out"
  if ($code -ne 0) { throw "$label が失敗（exit $code）。ここで止める。次の段に進まない" }
  return $out
}
function Get-RegisteredExe {
  # SCM に登録された実行ファイル（PathName は引用符付きのパスの後に引数が続く）
  $path = (Get-CimInstance Win32_Service -Filter "Name='BantoAlarmServer'").PathName
  $m = [regex]::Match($path, '^\s*"([^"]+)"|^\s*(\S+)')
  # 引用符付きなら 1 番目、無ければ 2 番目の捕獲（パイプラインに通すと 1 件の文字列に展開されて [0] が 1 文字になる）
  $raw = if ($m.Groups[1].Success) { $m.Groups[1].Value } else { $m.Groups[2].Value }
  [IO.Path]::GetFullPath($raw)
}
function Assert-ServiceIsExe($label) {
  # SCM のサービスの PID・平文の口（既定の listen 127.0.0.1:8725。設定で変えたならその値に）の待ち受けの PID・そのプロセスの実行ファイルが $exe と揃っていること
  $svcPid = (Get-CimInstance Win32_Service -Filter "Name='BantoAlarmServer'").ProcessId
  $listenPids = @(Get-NetTCPConnection -LocalAddress 127.0.0.1 -LocalPort 8725 -State Listen -ErrorAction SilentlyContinue |
    Select-Object -ExpandProperty OwningProcess -Unique)
  $procPath = (Get-Process -Id $svcPid).Path
  Write-Host "--- ${label}: service pid=$svcPid listen=$($listenPids -join ',') path=$procPath"
  if ($svcPid -eq 0 -or $listenPids.Count -ne 1 -or $listenPids[0] -ne $svcPid) { throw "${label}: 待ち受けがサービスのプロセスではない。ここで止める" }
  if ([IO.Path]::GetFullPath($procPath) -ne [IO.Path]::GetFullPath($exe)) { throw "${label}: 動いている実行ファイルが `$exe ではない。ここで止める" }
}
# 更新先は SCM の登録と同じパスでなければならない（違えば固定パス側を入れ替えても SCM は旧い実体を起動する）
if ((Get-RegisteredExe) -ne [IO.Path]::GetFullPath($exe)) { throw "`$exe（$exe）が SCM の登録（$(Get-RegisteredExe)）と違う。`$exe を登録のパスに直してからやり直す" }
Assert-ServiceIsExe '更新の前'
$new = 'C:\Temp\banto-alarm-server-new.exe'      # 登録済みのパスとは別の一時の場所
Copy-Item .\dist\p7c3\banto-alarm-server-v*-windows-x86_64.exe $new
$newHash = (Get-FileHash $new -Algorithm SHA256).Hash
$fpBefore = Invoke-Step 'tls-fingerprint (更新の前)' { & $exe tls-fingerprint }

# 1-2 止める前の確かめ（サービスは止めない）。非ゼロならここで止まり、何も止めていない
Invoke-Step '1 prepare-tls' { & $new prepare-tls --if-missing } | Out-Null
Invoke-Step '1 check' { & $new check } | Out-Null
# 3 動いていたかを控える（この試験は動いている前提）
if ((Get-Service BantoAlarmServer).Status -ne 'Running') { throw '前提: サービスが動いていること' }
# 4 止める
Stop-Service BantoAlarmServer
# 5 止めた直後の確かめ（これを正とする）。apply・unknown なら backup
$chk = Invoke-Step '5 check' { & $new check }
# 実際の行は `banto-alarm-server: check: db-migration=apply（…）`。頭の印を許し、値は知っている語だけに区切って取る（最後の 1 件）
$mm = [regex]::Matches($chk, '(?m)^(?:banto-alarm-server:\s*)?(?:check:\s*)?db-migration=(none|new-db|apply|unknown|refused)(?=（|\s|$)')
$migration = if ($mm.Count) { $mm[$mm.Count - 1].Groups[1].Value } else { '' }
$ds = [regex]::Matches($chk, '(?m)^(?:banto-alarm-server:\s*)?(?:check:\s*)?db-state=(\S+?)(?=（|\s|$)')
$dbState = if ($ds.Count) { $ds[$ds.Count - 1].Groups[1].Value } else { '' }   # 失敗したときの check --after-stop に渡す
"db-migration=$migration db-state=$dbState"
# 判定の行が無い・知らない値なら置き換えに進まない
if ($migration -notin 'none', 'new-db', 'apply', 'unknown') { throw "5 db-migration の行が読めない（'$migration'）。置き換えずに止める" }
# 止めた直後の db-state も読めなければ、後で失敗したときに戻し方を決められないので置き換えない
if (-not $dbState) { throw '5 db-state の行が読めない。置き換えずに止める' }
if ($migration -in 'apply', 'unknown') {
  $bk = Invoke-Step '5 backup' { & $new backup }
  $backupFile = ([regex]::Match($bk, '(?m)^(?:banto-alarm-server:\s*)?backup-file=(.+?)\s*$')).Groups[1].Value
  # DB はあるはずなので、控えのファイルがあることを確かめてから入れ替える
  if (-not $backupFile -or $backupFile -eq 'none' -or -not (Test-Path -LiteralPath $backupFile)) { throw "5 DB の控えを確かめられない（'$backupFile'）。置き換えずに止める" }
}
# 6 置き換え（旧い exe は、新しい版で起動して定義・履歴が残ったと確かめるまで消さない）
Move-Item $exe "$exe.previous"
Copy-Item $new $exe
# 7 install（登録済みなら起動種別・実行ファイル・ACL は変えず PRESHUTDOWN だけ揃える）→ prepare-tls
Invoke-Step '7 install' { & $exe install } | Out-Null
Invoke-Step '7 prepare-tls' { & $exe prepare-tls --if-missing } | Out-Null
# 8 起動し、status の version が新しい版で engine が返ること
Start-Service BantoAlarmServer
$deadline = (Get-Date).AddSeconds(60)
do { Start-Sleep 1; $s = try { Invoke-RestMethod http://127.0.0.1:8725/api/v1/status } catch { $null } } until ($s -or (Get-Date) -gt $deadline)
if (-not $s) { throw '8 新しい版が 60 秒以内に status に答えない。ここで止める' }
$s
$fpAfter = Invoke-Step 'tls-fingerprint (更新の後)' { & $exe tls-fingerprint }
if ($fpAfter -ne $fpBefore) { throw '指紋が変わった。ここで止める' }
# 同じ版の置き換えでは status と指紋では取り違えを見抜けないので、実体も突き合わせる
if ((Get-RegisteredExe) -ne [IO.Path]::GetFullPath($exe)) { throw 'SCM の登録が $exe から変わった。ここで止める' }
if ((Get-FileHash $exe -Algorithm SHA256).Hash -ne $newHash) { throw '登録先の exe が新しい exe と違う。ここで止める' }
Assert-ServiceIsExe '更新の後'
```

ここまでのどこかで止まったら、**次の段に進まず**、`.previous` と `$new` を消さずに残して、設計書 §6「更新の途中で失敗したとき」の判定（`& $new check --after-stop $dbState`。`$dbState` は 5 で控えた止めた直後の値）と出力をオーナーに見せて、戻し方を決める（戻しの道は CI で確かめてあるが、実機では手で 1 段ずつ行う）。

最後まで通ったら、§4.2 でログインし直し、§5.3 と同じ snapshot・history を読んで、更新の前に適用した定義・履歴が残っていることを確かめる。**確かめられた後だけ** 9 に進む。

```powershell
# 9 新しい版で起動し、定義・履歴が残ったと確かめた後だけ、旧い exe の控えと一時の exe を消す。DB の控えは backups\ に残す
Remove-Item "$exe.previous", $new
```

期待する結果: 途中で止まらず最後まで通る。`check` が 0、`install` が「登録済み」の分岐で成功（`sc.exe qc` の BINARY_PATH_NAME が変わらない）、`Start-Service` の後に `status` の `version` が新しい版（同じ版の置き換えなら同じ版）で `engine` が返る、指紋が変わらない、更新の前に適用した定義・履歴が残る（§5.3 の snapshot・history が同じ）。

記録する物: 更新の前後の exe の SHA-256・`version`・指紋、`check` の `db-migration=`・`db-state=`、`backup-file=`。

## 8. 停止の時間（通常の STOP と PRESHUTDOWN を別に測る）

### 8.1 通常の STOP

```powershell
1..5 | ForEach-Object {
  Start-Service BantoAlarmServer
  Start-Sleep 5
  (Measure-Command { Stop-Service BantoAlarmServer }).TotalSeconds
}
```

期待する結果: 毎回成功（`STOPPED`）で、所要時間が数秒。5 回の最大・中央値を記録する。定義を適用して発報中の状態（§5.3 の後）でも 1 回測る。

### 8.2 PRESHUTDOWN（OS のシャットダウンで止まる経路と、30 秒の予算）

サービスの PRESHUTDOWN の待ち時間は 30 秒（`install` が設定する）。#1439 の計測対応版では、制御ハンドラが最初の停止通知を受けてから警報サーバー本体の `shutdown` が戻るまでを単調時計で測る。再起動後、対象の起動と停止に対応するログを確認する。

```powershell
Get-Content "$env:ProgramData\BantoAlarmServer\logs\banto-alarm-server-service.log" -Tail 60 |
  Select-String '起動します|停止します|server_shutdown|停止しました|報告に失敗'
```

- `signal=OsPreshutdown` の行だけを対象にする。`ServiceStop` は通常停止。今回の計測行が無ければ未計測とし、過去の停止行を使わない。
- `elapsed_ms` はミリ秒に切り上げて表示する。判定は丸める前に行う。`result=ok` で `server_timing=within_work_budget` は本体が 27 秒以内に終了、`in_report_margin` は 27 秒を超え 30 秒以内で、停止報告のための余裕 3 秒を一部または全部使ったことを示す。`exceeded` は 30 秒超。`result=error` は停止失敗。
- `scm_stopped=not_measured` のとおり、サービス管理機構（SCM）への Stopped 報告完了までは含まない。本体の所要時間と、以下のイベントログによる参考値を別に記録する。

```powershell
# 試験の前に: サービスが Running で、定義を適用した発報中の状態にしておく。時刻を控える
Get-Date
# 再起動（シャットダウン）。試験機でオーナーが行う
shutdown /r /t 0

# 起動した後に、直前のシャットダウンの 1074（開始）とサービスの停止（7036）と 6006（イベントログの停止）を引く
$from = (Get-Date).AddMinutes(-15)
Get-WinEvent -FilterHashtable @{ LogName = 'System'; Id = 1074, 6006, 6005, 6008; StartTime = $from } |
  Sort-Object TimeCreated | Format-Table TimeCreated, Id, Message -AutoSize -Wrap
# 7036 はサービスを内部名でなく表示名（`Banto 警報サーバー`、host/src/service.rs の SERVICE_DISPLAY_NAME）で
# 書くので、表示名で絞る（Properties[0] が表示名、[1] が状態）
$display = (Get-Service BantoAlarmServer).DisplayName
Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'Service Control Manager'; Id = 7036; StartTime = $from } |
  Where-Object { $_.Properties[0].Value -eq $display } | Sort-Object TimeCreated |
  Format-Table TimeCreated, Message -AutoSize -Wrap
Get-Content "$env:ProgramData\BantoAlarmServer\logs\banto-alarm-server-service.log" -Tail 40

# 手動開始で登録しているので、再起動の後は止まったまま。復元を確かめる前に起動し、応答を待つ
Start-Service BantoAlarmServer
$deadline = (Get-Date).AddSeconds(60)
do { Start-Sleep 1; $s = try { Invoke-RestMethod http://127.0.0.1:8725/api/v1/status } catch { $null } } until ($s -or (Get-Date) -gt $deadline)
$s
# §4 のセッションは再起動で切れている（メモリだけに持つ）。上の status が返ってから §4.2 でログインし直し、その後で下を確かめる
```

- **PRESHUTDOWN の経路を通ったことの証拠**: サービスのログ（`logs\banto-alarm-server-service.log`）の、再起動の直前の「停止します（…）」の行の括弧の中が PRESHUTDOWN を表す値で、その後に「Windows サービスを停止しました」が出ていること（`host/src/service.rs` が受けた停止の理由と正常な停止をログに出す）。7036 の「停止状態」が出ていること。
- 2026-12-10 の実機（Windows 11 Pro 26300）では、BantoAlarmServer の 7036 は停止・起動とも 1 件も記録されなかった。1074→7036 の参考値は取れないので、代わりに 1074（再起動の要求）→ 6006（イベントログの停止）の差を「再起動の要求からイベントログの停止まで」の参考値として書く（サービスの停止の所要時間でも、OS の停止全体の上限でもない）。
- Hub のサービスも手動開始なので、OS の再起動の後は Hub も止まったまま。`Start-Service BantoHub` するまで警報サーバーは `hub.connection: reconnecting`・`engine.state: unavailable` になる（不合格ではない）。
- **30 秒の合否**は、本体ですでに 30 秒を超えた場合は超過とする。通知から SCM への停止報告までを確認できない場合、本体が 30 秒以内でも全体の判定は「未計測」とする。1074 から 7036 までの差は通知より前の時間を含むため参考値に限る。
- 異常終了（6008・7034）、本体の停止失敗、サービス状態の報告失敗を確認する。サービスの停止完了行まで残っているかも確認する。
- 再起動の後（上で `Start-Service` してから）、DB が壊れず、`history_id` が変わらず、定義・発報中の状態が復元されること（`status/detail` と snapshot）。

記録する物: ログの「停止します（…）」と「停止しました」の行、1074 の時刻、BantoAlarmServer の停止の 7036 の時刻、差（秒、参考値）、再起動後の `history_id`・snapshot。8.1 と 8.2 は結果を別の行に書く。

## 9. LAN（TLS の口・LAN のアドレス・別の PC から指紋の照合）

別の PC の SCADA はまだ無いので、別の PC から証明書の指紋を取り、`tls-fingerprint` と比べる。

```powershell
# サーバーの PC: LAN のアドレスを確かめ、その IP を SAN に入れて身元を作り直す
Get-NetIPAddress -AddressFamily IPv4 | Where-Object PrefixOrigin -ne WellKnown
Stop-Service BantoAlarmServer
& $exe prepare-tls --replace --ip <LAN のアドレス>
# 設定に tls_listen = "<LAN のアドレス>:8726" を書き（まず特定のアドレス）、prepare-place → 起動
Start-Service BantoAlarmServer
& $exe tls-fingerprint                          # 控える
# 再起動でセッションが切れたので §4.2 でログインし直す（$eng を作り直す）
(Invoke-RestMethod "$base/api/v1/status/detail" -Headers $eng).tls     # listen・fingerprint・not_after_ms・expires_soon・expired
netstat -ano | Select-String ':8726'            # 待ち受けのアドレスと PID（サービスの PID と同じ）
```

```powershell
# 別の PC から: 証明書の SHA-256 を取って tls-fingerprint の出力と比べる
$tcp = New-Object Net.Sockets.TcpClient('<LAN のアドレス>', 8726)
$ssl = New-Object Net.Security.SslStream($tcp.GetStream(), $false, { $true })   # 検証しない（指紋を取るだけ）
$ssl.AuthenticateAsClient('<LAN のアドレス>')
$c = New-Object Security.Cryptography.X509Certificates.X509Certificate2 $ssl.RemoteCertificate
($c.GetCertHashString('SHA256') -replace '(..)(?!$)', '$1:')
$tcp.Close()
# または: openssl s_client -connect <LAN のアドレス>:8726 </dev/null | openssl x509 -noout -fingerprint -sha256
# 続けて、LAN の口で status が読めること（自己署名なので -SkipCertificateCheck は指紋が一致した後だけ）
Invoke-RestMethod "https://<LAN のアドレス>:8726/api/v1/status" -SkipCertificateCheck
```

期待する結果: 別の PC で取った指紋が `tls-fingerprint` の出力（コロン区切りの大文字・小文字は無視）と一致。`status/detail` の `tls.fingerprint` も同じ。次に `0.0.0.0:8726` でも bind できて同じ結果になること。

Windows のファイアウォールの受信の規則: 別の PC から届くか確かめる。届かなければ、必要な規則（TCP 8726、プロファイルは Private/Domain）と、その規則を**誰が足すか**（インストーラの責務かどうか）を記録する。**要確認**: 規則を足す責任の所在は temp-scada#534 のインストーラの設計で決める（この手順書では確かめるだけで足さない）。

```powershell
Get-NetFirewallRule -DisplayName '*alarm*' -ErrorAction SilentlyContinue
Get-NetFirewallApplicationFilter | Where-Object Program -like '*banto-alarm-server*'
```

また、`tls_listen` の期限切れ・30 日以内の挙動は CI・単体の試験の範囲なので、実機では `status/detail` の `tls.expires_soon`・`tls.expired` が `false` であることだけ見る。

## 10. TLS の handshake の上限（10 秒・同時 32）を決めるための計測

### 10.1 ローカルでの再現手順

リポジトリのルートから [手動計測試験](../../apps/banto-alarm-server/core/tests/tls_listen/reconnect.rs) を実行する。管理者権限、既存のサービス、PLC は不要。接続先は試験が一時ディレクトリで起動した警報サーバーのループバックだけ。通常の CI では計測試験を除外する。

```powershell
cargo test --locked -p banto-alarm-server-core --test tls_listen measure_tls_reconnect -- --ignored --nocapture
```

条件ごとにサーバーと証明書を作り直す。全クライアントが待機してから一斉に開始し、TLS セッションの再開を無効にして毎回新しく TCP 接続する。クライアントは証明書の指紋を照合する。

- `handshake` は TCP 接続開始から TLS 完了まで。`snapshot` はさらに試験専用の読み取りキーで WSS に接続し、最初の snapshot に定義済みの警報があることを確認するまで。起動やキー発行の時間は含まない。
- `min/median/max_ms` は成功した接続の最小・中央値・最大。`recovery_ms` は一斉開始の合図から最後の成功までで、1 件でも失敗したら `n/a`。TCP の拒否と WebSocket の HTTP エラーは `refused`、クライアントのタイムアウトは `timeout`、その他は `other`。クライアントの試行上限は 20 秒、準備と停止を含む 1 条件の上限は 90 秒。

### 10.2 Windows での参考値（2026-12-20）

Windows ビルド 26300、非最適化のテストビルド、Tokio ワーカー 4、同一 PC。各回とも本数 8・16・32・64 の順。表はミリ秒で、各回の欄は最小/中央値/最大。全 720 接続が成功し、拒否・タイムアウト・その他の失敗は各 0 件。

| 完了条件  | 本数 | 1 回目                 | 2 回目                  | 3 回目                  | 全接続完了（1 / 2 / 3 回目） |
| --------- | ---- | ---------------------- | ----------------------- | ----------------------- | ---------------------------- |
| handshake | 8    | 9.191/13.523/14.743    | 7.875/12.285/16.300     | 10.837/13.651/15.234    | 15.542 / 17.040 / 16.097     |
| handshake | 16   | 15.665/21.693/28.646   | 16.484/20.785/27.887    | 11.510/17.259/22.499    | 29.954 / 28.363 / 23.545     |
| handshake | 32   | 31.053/40.197/49.579   | 28.739/43.998/53.550    | 16.568/35.448/46.079    | 51.931 / 54.187 / 48.138     |
| handshake | 64   | 44.617/85.561/128.289  | 54.809/89.425/118.203   | 27.418/56.335/85.656    | 134.052 / 124.738 / 89.985   |
| snapshot  | 8    | 17.680/20.080/37.023   | 19.104/23.656/69.458    | 10.202/22.659/67.829    | 37.060 / 69.466 / 67.878     |
| snapshot  | 16   | 27.231/32.289/36.769   | 36.507/42.318/53.910    | 22.306/24.809/82.446    | 37.531 / 54.429 / 82.511     |
| snapshot  | 32   | 66.524/74.276/237.605  | 61.351/80.314/347.156   | 37.759/57.344/61.276    | 238.895 / 349.259 / 63.183   |
| snapshot  | 64   | 83.481/172.217/199.523 | 160.502/174.786/266.555 | 139.041/149.642/176.922 | 206.309 / 266.712 / 177.283  |

同時 32 件の上限を超える 64 接続も完了した。全接続の完了は TLS で最大 134.052 ms、snapshot で最大 349.259 ms（32 接続時）。3 回の参考値から台数に対する傾向は断定しない。試験は起動済みのプロセスと警報 1 点を使い、実 LAN の遅延やサービス再起動、実配備の警報件数は含まない。現行の 10 秒・同時 32 件を維持し、実配備に近い条件での上限決定はオーナーが行う。

## 11. P7b-2 の時点で作った身元の作り直し

P7b-2 の時点（P7b-3 より前）で作った身元は、SAN に `localhost`・`127.0.0.1` が無い。試験機に前の身元が残っていれば、`--replace` で作り直す。

```powershell
Stop-Service BantoAlarmServer
& $exe tls-fingerprint                          # 作り直す前の SAN を控える（localhost・127.0.0.1 が無ければ対象）
& $exe prepare-tls --replace --ip <LAN のアドレス>
& $exe tls-fingerprint                          # SAN に localhost・127.0.0.1 が入り、指紋が変わったこと
Start-Service BantoAlarmServer
```

指紋が変わるので、SCADA に登録していた指紋は**登録し直す**（SCADA の側は #480）。前の身元が無い試験機では「該当なし」と書く。

## 12. 後片付け

```powershell
Stop-Service BantoAlarmServer
& $exe uninstall
sc.exe query BantoAlarmServer                    # 1060（登録が無い）
Test-Path "$env:ProgramData\BantoAlarmServer"    # True のまま（置き場・DB・鍵と証明書は残る）
Get-ChildItem "$env:ProgramData\BantoAlarmServer" -Force
```

期待する結果: サービスの登録だけが消え、置き場・DB・`tls\` の鍵と証明書・`backups\` は残る。消すなら管理者が手で消す（試験の記録に、消したか残したかを書く）。exe は手で消す。試験用の `eng`・API キー・Hub 側のキーが不要なら失効する。

**サービスを残す場合（次の段で使うなど）**: 試験で広げた物を試験の前の形に戻し、残した物を記録する。想定外の LAN への公開を残さない。

- `tls_listen` を消して（止める → 設定から行を消す → `prepare-place` → 起動）、サービスの待ち受けが `127.0.0.1:8725` だけ・8726 が無い・`status/detail` の `tls` が null であることを確かめる。§9 で作り直した身元（`tls\`）は残してよい（使うときに `tls_listen` を書けばその指紋で待ち受ける）。残した指紋・SAN を記録する。
- §5.3 で変えた試験用の PLC のビットは、試験の前の値（§5.3 の前に Hub の画面で控える）に戻し、Hub の現在値で戻ったことを確かめて記録する。
- 残した利用者・API キー（警報サーバー側・Hub 側）を記録する。期限を付けたキーは期限も書く。

## 13. 結果の記録

実施日・実施者・コミット・exe の SHA-256・OS の版を先頭に書く。値（キー・パスワード）は書かない。

### 13.1 2026-12-10 の実施

- 実施: オーナー（管理者の PowerShell 7.6.11）と Claude。PC: 試験機（Windows 11 Pro 10.0.26300）。
- コミット `9ae7ffd5`（版 `0.3.0-alpha.7`。公開済みの alpha.7 とは別のコミット）。exe の SHA-256 `D5A89225337980563865A1666805EC8FCE138314835AD687692CF4A4654CFEFC`（`SHA256SUMS.txt` と一致）。
- Hub は同じ PC のサービス（手動開始、`hub_id` `8ca1c8cb-…`）。試験用のタグは既存の `plc_slmp.group1.SCADA_04_M1510`（R08 の M1510、安全な範囲）で、ビットは Hub の管理画面の書き込みで変えた。
- 設定（§2 ④）はメモ帳でなく、置き場の中に PowerShell で直接書いた（PEM の貼り間違いを避けるため。外で作って移動はしていない）。

| 項目                                                                | 節  | 結果                                   | 記録した物                                                                                                                                                                                                                                                        | 備考                                                              |
| ------------------------------------------------------------------- | --- | -------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| 準備                                                                | 1   | 合格                                   | 既存の登録・置き場・exe なし。Hub RUNNING・8723 応答、Hub の証明書は 2036-11-14 まで                                                                                                                                                                              |                                                                   |
| `install`・`prepare-tls --if-missing` の冪等・設定・`prepare-place` | 2   | 合格                                   | DEMAND_START・LocalSystem・PRESHUTDOWN 10000→30000 ms。指紋 `DF:F4:…:F7:4C` は 2 回目も同じ（「何も変えていません」）、SAN にコンピューター名・`localhost`・`127.0.0.1`。置き場と設定の所有者は Administrators、ACL は SYSTEM・Administrators の FullControl だけ | `qfailure` は回復の動作なし（期待値は未定）                       |
| `create-admin`（a）                                                 | 2.1 | 合格                                   | エコーなし。不一致・空は「DB には触れていません」で終了コード 1、一致で作成                                                                                                                                                                                       | 尋ね直さずに終わる                                                |
| `create-admin`（b）（c）                                            | 2.1 | 合格                                   | (b) 作成、履歴・`%TEMP%` にパスワードなし。(c) 「既に使用されています」で終了コード 1、(b) の利用者でログインできる                                                                                                                                               | 8 文字未満は REST と同じく断る（banto の `validate_new_account`） |
| 起動と `tls-fingerprint`                                            | 2.2 | 合格                                   | 指紋は §2 ③ と同じ                                                                                                                                                                                                                                                |                                                                   |
| 実 SCM の登録・起動・停止                                           | 3   | 合格                                   | `version` `0.3.0-alpha.7`・`engine.state` `not_applied`（認証なしはこの 2 つだけ）。待ち受けの PID がサービスと同じ。STOP で `STOPPED`・終了コード 0、ログに「停止します（ServiceStop）」                                                                         | ログの行は起動の見出しにしか時刻が無い                            |
| Hub ID の照合・購読                                                 | 5.2 | 合格                                   | 定義の前 `hub` null。適用の 5 秒後に `connection` `live`・`hub_id_matches` true・`engine` `running`                                                                                                                                                               |                                                                   |
| 定義の適用                                                          | 5.2 | 合格                                   | 仮の hash で 400 `hash_mismatch`（`computed`）→ 200・ETag。API キー（`alarm.read`）で GET 200・PUT 403・ACK 403                                                                                                                                                   |                                                                   |
| 発報・復帰・ACK                                                     | 5.3 | 合格                                   | `occurred`（値の時刻から判定まで約 0.25 秒）→ `returned`（約 0.09 秒）→ `acked`（`accepted`、actor eng）                                                                                                                                                          |                                                                   |
| Hub の証明書の更新（代わりの方法）                                  | 6   | 合格（Hub 側の作り直しは未）           | 違う PEM で `reconnecting`・`last_error` `transport`・`engine` `unavailable`（`disconnected`）。戻すと `live`・`running`                                                                                                                                          | 1 回目は `prepare-place` を動いたまま実行して失敗（§6 を直した）  |
| 更新の後に SCM から新しい版が起動する                               | 7   | 合格（版の確認は未。同じ版で置き換え） | `check` は `db-migration=none`・`db-state=none`、`install` は「既に登録」で不変。PID・待ち受け・実行ファイル・SHA-256 がそろう、指紋不変、`history_id`・定義・condition が残る                                                                                    | 1 回目は文字化けで 5 で止まった（置き換えなし。§7 を直した）      |
| 通常の STOP の所要時間                                              | 8.1 | 合格                                   | 5 回 0.25〜0.27 秒（中央値 0.26）。発報中 0.27 秒                                                                                                                                                                                                                 |                                                                   |
| PRESHUTDOWN の経路で止まる                                          | 8.2 | 合格（30 秒の判定は未計測）            | ログ「停止します（OsPreshutdown）」→「停止しました」。6008・7034 なし。1074→6006（再起動の要求からイベントログの停止まで）は 12.6 秒（参考値。サービスの所要時間ではない）。再起動の後に起動し、`history_id`・定義・発報中の状態を復元                            | 7036 は記録されなかった。Hub も手動開始で止まったまま             |
| LAN のアドレスの bind・別の PC から指紋の照合                       | 9   | 合格                                   | 別の PC は Hyper-V の VM、アドレスは Default Switch の `172.24.112.1`（オーナー決定）。`--replace --ip` で指紋 `C6:2F:…:C4:57`、VM から TLS 1.3 で取った指紋が一致し、その指紋に固定して `status` 200                                                             |                                                                   |
| `0.0.0.0` の bind                                                   | 9   | 合格                                   | 待ち受け `0.0.0.0:8726` がサービスの PID、指紋不変、VM から同じ結果                                                                                                                                                                                               |                                                                   |
| ファイアウォールの受信の規則                                        | 9   | 未                                     | 警報サーバーの規則は無いまま、Default Switch では届いた                                                                                                                                                                                                           | 実 LAN で要るか・誰が足すかは temp-scada#534                      |
| handshake の上限の計測                                              | 10  | 未                                     | 道具が無い                                                                                                                                                                                                                                                        |                                                                   |
| P7b-2 の身元を `--replace` で作り直す                               | 11  | 該当なし                               | 試験機の身元は今回作った物（SAN に `localhost`・`127.0.0.1` あり）                                                                                                                                                                                                |                                                                   |
| `uninstall` で置き場・DB・鍵が残る                                  | 12  | 合格                                   | 1060、置き場に DB・設定・`tls\`・`logs\` が残る。`install` で入れ直すと同じ指紋・`history_id`・定義で動く。その後 `tls_listen` を消してループバックだけに戻した（§13.2）                                                                                          | P6b のため入れ直したまま（オーナー決定）                          |

設計書 §6「P7c で決めたこと」の P7c-3 の項と冒頭の `状態:` に反映した。記録は temp-scada#480・#534 の担当分と区別して残す。

### 13.2 試験の後の状態（2026-12-10、#1504 のレビューで追記）

警報サーバーは P6b（temp-scada#480）で使うため、サービスを残した（オーナー決定）。

- 待ち受け: `tls_listen` を消して試験の前と同じループバックだけに戻した。サービスの待ち受けは `127.0.0.1:8725` だけ、8726 は無し、`status/detail` の `tls` は null、`hub` は `live`・`engine` は `running` を確かめた。
- 身元: §9 で作り直した物を残した（指紋 `C6:2F:51:E5:6D:71:BA:30:7D:6A:39:6B:09:13:23:47:B1:15:5D:25:B0:E9:63:23:43:6B:88:B6:6A:41:C4:57`、SAN はコンピューター名・`172.24.112.1`・`localhost`・`127.0.0.1`）。P6b で LAN に出すときは `tls_listen` を書き、この指紋を SCADA に登録する（待ち受けるアドレスが SAN に無ければ `--replace` で作り直す）。
- 定義: `p7c3-project` の revision 1（`p7c3-alarm-1`）が適用されたまま。condition は `returned_unacked`（OS の再起動の前の回を確認せずに復帰）。
- 試験用の PLC のビット M1510: 試験の前は 0（§5.3 の前に Hub の画面で確かめた）。最後にオフを書き（Hub の書き込みの監査 ID 12）、Hub の現在値が 0・品質は良好であることを確かめた。
- 残した利用者: `p7c3admin`・`p7c3admin2`（管理者）、`eng`（`alarm.read`・`alarm.ack`・`alarm.define`）。警報サーバー側の API キー: 読み取り用 2 本（`alarm.read`、期限付き〔発行から 6 時間・4 時間〕で自然に切れる）、§5.2 の 403 の確かめに使った 1 本は失効済み。Hub 側の API キー: `banto-alarm-server-p7c3`（read、無期限）を警報サーバーが使っている。
