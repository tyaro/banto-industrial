# banto-hub

FA-Server 型の独立タグサーバー。産業用 PLC（Modbus TCP / MELSEC SLMP）から
タグを収集し、**REST / WebSocket / MQTT publish / gRPC** の4経路で外部
（MES・クラウド・自作画面等）へ公開する。**Tauri は使わない、axum + SQLite
のヘッドレス単一 exe**（`banto-hub.exe`）で、管理 UI もこのプロセス自身が
配信する。

設計の背景・決定事項は [../../docs/hub/tag-server-design.md](../../docs/hub/tag-server-design.md)、
現場での運用手順（API キー運用・TLS/リバースプロキシ・Windows サービス化・
インストーラ等）は [../../docs/hub/banto-hub-operations.md](../../docs/hub/banto-hub-operations.md)
を参照。本 README は最小限の起動方法のみを扱う。

## 起動方法

唯一の起動経路は `banto-hub` バイナリ（パッケージ `banto-hub-host`、
`host/src/bin/banto-hub.rs`。本体のライブラリは `banto-hub-core`）。

```sh
# 管理UIの静的ビルドを埋め込まずに起動（REST/WS/MQTT/gRPC の動作確認用。
# 管理UI自体はプレースホルダページになる）
cargo run -p banto-hub-host --bin banto-hub

# 管理UIも含めて動かす場合は、先にフロントエンドをビルドしてから
# embed-ui feature を付けて起動する
pnpm --filter banto-hub build
cargo run -p banto-hub-host --bin banto-hub --features embed-ui
```

引数なしはコンソールモード（Ctrl-C で停止）。Windows では
`banto-hub.exe install` / `uninstall` / `run-service` でサービス化もできる
（`host/src/bin/banto_hub/win_service.rs`。手順は
[../../docs/hub/banto-hub-operations.md](../../docs/hub/banto-hub-operations.md) の
「Windows サービス化」節を参照）。

管理UIの画面だけを Vite の dev server（ホットリロード付き）で動かしたい
場合は、上記の `cargo run`（既定ポート 8722）をバックエンドとして別プロセス
で起動した状態で `pnpm --filter banto-hub dev` を実行する（`/api` への
fetch を `vite.config.ts` のプロキシ設定で 127.0.0.1:8722 へ中継する）。

## 既定のポート・bind・gRPC

| 項目                             | 既定値                                                   | 変更方法                                               |
| -------------------------------- | -------------------------------------------------------- | ------------------------------------------------------ |
| 管理UI / REST / WebSocket ポート | `8722`                                                   | 環境変数 `PORT`                                        |
| 管理UI / REST / WebSocket bind   | `127.0.0.1`                                              | 環境変数 `BANTO_BIND`                                  |
| LAN 用 HTTPS / WSS               | 無効                                                     | `BANTO_HUB_LAN_TLS_LISTEN`（例 `192.168.11.5:8727`）   |
| gRPC                             | **既定無効**（有効化時ポート `50051`・bind `127.0.0.1`） | 管理UIの設定画面（gRPC設定、`PUT /api/grpc-settings`） |

gRPC は API キー認証が必須だが TLS が無いため、既定では起動せず、有効化は
管理者が設定画面で明示的に行う（有効化すると API キーが平文で流れるため、
公開範囲は bind の設定と合わせて検討すること）。

## 初回セットアップ

banto v8 から、初回セットアップの画面・`POST /api/auth/setup`・
`BANTO_ALLOW_SETUP` は無い。新しい DB ではローカル管理モードで起動する。既定の待ち受けは `127.0.0.1`。
最初の管理者は、**Hub・サービスを止めてから** `banto-hub create-admin` で作る。
管理者の作成とロックダウン（ログイン必須）を 1 つのトランザクションで行う。

```powershell
Stop-Service BantoHub            # サービスで動かしているとき（管理者の PowerShell）
.\banto-hub.exe create-admin --username owner --display-name "オーナー"
Start-Service BantoHub
```

パスワードは端末からは非表示で 2 回尋ねる。スクリプトからは標準入力の 1 行目を
読む（`Get-Content password.txt | .\banto-hub.exe create-admin --username owner`）。
DB の場所は起動と同じ env（`BANTO_HUB_ROOT`・`BANTO_HUB_PROFILE`・`BANTO_DB`）で決まる
ので、サービスに env を設定しているときは同じ値で実行する。Hub が動いている間は
何も書かずに断る。

設定 DB を控えから戻したときは、起動の前に `banto-hub disable-opcua`（Hub・サービスを
止めて実行）で OPC UA を無効にできる。手順は運用ガイドの
[控えから戻す・別の PC へ写すとき](../../docs/hub/banto-hub-operations.md#控えから戻す別の-pc-へ写すときopc-ua)。

詳細は
[../../docs/hub/banto-hub-operations.md](../../docs/hub/banto-hub-operations.md)
の「起動・環境変数」節を参照。

## ローカル管理中の LAN 配信

Hub と同じ PC からループバックで管理画面を開き、別 PC のアプリに渡す API キーを発行する。別 PC ではキーの権限とタグの公開設定に従い、REST の参照・即時読出し・書き込み、WebSocket の購読（`/api/v1/stream`）、専用キーでの取込ができる。管理画面用の `/api/tag-stream`、設定変更、MCP は同じ PC からのみ利用できる。

LAN には下記の HTTPS / WSS を推奨する。平文 HTTP / WS を選ぶ場合は、共通認証の発行元・参加登録・LAN 用 TLS がない構成で `BANTO_BIND` を明示する。平文ではキーや値が暗号化されない。待ち受けの選び方と管理画面への接続は[運用ガイド §19](../../docs/hub/banto-hub-operations.md#ローカル管理中の-lan-配信)を参照。

## LAN から HTTPS で利用する

平文 HTTP は `127.0.0.1` のままにする。LAN 用の待ち受けは明示的に設定したときだけ有効になる。ローカル管理中も配信でき、ロックダウン後は LAN から管理 UI にログインできる。gRPC は対象外。

Windows の既定サービスでは、管理者がサービスを停止して次のコマンドを実行する。DNS 名と IP は接続先に合わせる。

```powershell
.\banto-hub-elev.exe prepare-lan-tls --dns hub.example.lan --ip 192.168.11.5
.\banto-hub-elev.exe lan-tls-fingerprint
```

サービスの起動環境に `BANTO_HUB_LAN_TLS_LISTEN=192.168.11.5:8727` を設定して起動する。証明書を作るだけでは LAN に公開されない。クライアントは管理者が別の経路で伝えた証明書の SHA-256 指紋を照合してから接続する。ブラウザでは接続先の名前に合い、その端末が信頼する証明書を使う。

[運用ガイド §6](../../docs/hub/banto-hub-operations.md#6-tls--リバースプロキシ) に証明書の配備、更新、コンソール版の設定を記載。別 PC からの参加は[指紋の照合手順](../../docs/common-auth/common-auth-design.md#別-pc-から参加する)を参照。

## 共通認証の発行元を準備する（Windows サービス）

同じ PC や別 PC のアプリに Hub の利用者でログインするための発行元を準備できる。Hub 自身は従来どおり自前のアカウントでログインする。参加側のアプリを切り替える作業は別途必要。

1. 既定の `default` プロファイルと標準の設定 DB を使い、平文の待ち受けを `127.0.0.1` に限定する。上記の管理者作成とロックダウンを済ませる。
2. サービスを止め、管理者の PowerShell で以下を実行する。すでに有効な鍵は再利用する。

```powershell
.\banto-hub-elev.exe prepare-hub-tls
.\banto-hub-elev.exe prepare-identity
.\banto-hub-elev.exe identity-fingerprint
```

3. サービスを起動する。発行元の管理 API はサービスの既定の `https://127.0.0.1:8723/api/identity/` 配下だけで提供する。LAN 用 TLS では参加用 API を提供する。平文の 8722、環境変数で指定した TLS、デスクトップ版の TLS では提供しない。発行元の公開鍵の指紋と TLS 証明書の指紋は別々に扱う。

参加アプリの登録にはロックダウン済みの Hub の管理者アカウントが必要。登録がある場合、資格を失効させてもローカル管理モードには戻せない。管理者の復旧には `reset-password` を使う。
鍵を作り直す `prepare-identity --replace` は通常の準備では使わない。既存の証明を再照合できなくなる。鍵の置き場と切替条件は[共通認証の設計書 §4.2](../../docs/common-auth/common-auth-design.md#42-鍵の配り方と固定)を参照。

## 同じアカウントの操作を調べる

管理者は、書込み監査と操作・認証の監査ログを利用者の識別子で照合できる。識別子は Hub の `users.account_uid` で、共通認証に参加したアプリに渡す `sub` と同じ値になる。利用者名を変えても識別子は変わらず、同じ名前でアカウントを作り直すと別の値になる。

管理画面で監査の行を選び、詳細の「利用者 UID」をコピーする。調べたい監査画面の「利用者 UID（完全一致）」に貼り付けて「UID で絞り込む」を押す。タグや結果などの条件はそのまま残る。「UID を解除」で識別子の条件だけを外せる。

管理 API の `POST /api/write-audit/list` と `POST /api/audit-log/list` では、`filters` 配列に `{"field":"actorUid","op":"eq","value":"調べる識別子"}` を追加する。`GET /api/log-feed` の書込みと操作・認証の行では `actor_uid` として返る。

ログインなしの操作、API キーの書込み、識別子の記録開始前の行には値がない。API キーで渡された操作者の自己申告（`operator_claim`）は別に扱う。

## OPC UA 外部クライアント smoke

Python `asyncua==1.1.8` の独立クライアントで、実 Hub の OPC UA endpoint を確認する。
試験は専用一時 DB/data directory と loopback ポートを使い、REST API 経由で
試験タグを作る。

次のコマンドはリポジトリルートから実行する。

```sh
cargo build --locked -p banto-hub-host --bin banto-hub
python3.12 -m venv /tmp/banto-hub-opcua-interop-venv
/tmp/banto-hub-opcua-interop-venv/bin/python -m pip install -r interop/opcua/requirements.txt
/tmp/banto-hub-opcua-interop-venv/bin/python interop/opcua/smoke.py target/debug/banto-hub
```

自動試験の範囲と Windows Service / UaExpert の手動試験の結果は
[../../docs/testing/banto-hub-opcua-verification.md](../../docs/testing/banto-hub-opcua-verification.md)
を参照。

## 関連ドキュメント

- 設計: [../../docs/hub/tag-server-design.md](../../docs/hub/tag-server-design.md)
- 運用ガイド: [../../docs/hub/banto-hub-operations.md](../../docs/hub/banto-hub-operations.md)
- 全体計画（T系マイルストーン）: [../../docs/plan.md](../../docs/plan.md) §4c
