# 警報サーバーの設計（下書き）

作成日: 2026-12-09
状態: **確認の要らない現場の出来事も載せ、種別は `labels` の `class` で分けると決めた（A13）。`label_missing`・`class` の索引・snapshot の `history_id` と `history_seq` を実装（2026-12-25、#1659）**。**対象を現場の警報だけとし（A11）、名前と文言の訳は持たせないと決めた（A12）（2026-12-23、§2.1）**。**定義の上限を 4,096 件に上げた（2026-12-23、#1620）**。**共通認証 I3・I7 を実装（2026-12-12）**。セッション認証は §6「I3 での変更」が現行。SCADA のキーによる ACK（#1527）は警報サーバー側を実装（2026-12-12）。SCADA 側の切替は別途 I8 で行う。P1（`crates/banto-alarm`）実装済み〔2026-12-09〕。P2 実装済み〔2026-12-09〕（`apps/banto-alarm-server` の骨組み: 設定・データの置き場・SQLite の migration・二重起動の拒否・`GET /api/v1/status`）。P3a 実装済み〔2026-12-09〕（判定を回す部分: 入力の口 → `banto-alarm` → イベントと最後の状態を同じトランザクションで保存して確定・再起動の後の復元・status の Engine の状態。定義は仮のファイル。P5a で消した）。P3b 実装済み〔2026-12-09〕（`banto-tagclient` の購読 → 入力の口、`hub_id` の照合、通信断・再接続の照合、保存に失敗した入力の入れ直し、起動の直後は未接続。§7.1「P3b で決めたこと」）。P4a 実装済み〔2026-12-09〕（認証。§6「P4a で決めたこと」）。P4b 実装済み〔2026-12-09〕（`GET /api/v1/alarms/snapshot` と WebSocket の配信 `GET /api/v1/alarms/stream`。§6「P4b で決めたこと」）。P4c-1 実装済み〔2026-12-09〕（ACK の口 `POST /api/v1/alarms/ack`。§6「P4c-1 で決めたこと」）。P4c-2 実装済み〔2026-12-09〕（履歴の口 `GET /api/v1/alarms/history` と古い順の追いつきの口 `GET /api/v1/alarms/events`、復元のサブコマンド `restore`〔履歴の id を新しくする〕。§6「P4c-2 で決めたこと」。保持の削除は未）。P5a 実装済み〔2026-12-09〕（定義の適用の口 `GET`・`PUT /api/v1/definitions/{hubId}`、版と hash の照合、1 トランザクションで写しと condition の終わりを書く、購読の差し替え。§6「P5a で決めたこと」）。P5b 実装済み〔2026-12-09〕（別の Project への引き継ぎの口 `POST /api/v1/definitions/{hubId}/takeover`、今の回を全部 `projectReplaced` で終えて新しい定義で始め直す、購読の世代を必ず進める。§6「P5b で決めたこと」）。P6a 実装済み〔2026-12-09〕（このリポジトリの一巡の試験: 模擬 PLC `banto-plc-sim` → 本物の Hub → 警報サーバー → 試験の取り手。§6「P6a で決めたこと」。残りは P6b〔temp-scada の通常 Runtime〕）。P7a 実装済み〔2026-12-09〕（Windows サービスの登録 `install`・`uninstall`・`run-service`、保護された既定の置き場 `%ProgramData%\BantoAlarmServer\` と `prepare-place`、`join-identity` の非表示の入力。§6「P7a で決めたこと」）。P7b-1 実装済み〔2026-12-09〕（Hub への接続の規則）。P7b-2 実装済み〔2026-12-09〕（待ち受けの TLS の身元: `prepare-tls`・`tls-fingerprint`、置き場の `tls\`、設定の `[tls]`。§6「P7b で決めたこと」）。P7b-3 実装済み〔2026-12-09〕（TLS の待ち受け `tls_listen`・LAN への bind・期限切れでは起動しない・`status/detail` の `tls`・`prepare-tls` の既定の SAN に `localhost`・`127.0.0.1`。§6「P7b で決めたこと」）。P7c-1 実装済み〔2026-12-09〕（temp-scada のインストーラへの同梱の手順: `prepare-tls --if-missing`・更新の前の確かめ `check`・DB の控え `backup`・失敗したときの戻し方の判定 `check --after-stop` と DB の退避 `set-aside-db`・リリースのビルドで exe と設定の雛形を出す。§6「P7c で決めたこと」）。P7c-2a 実装済み〔2026-12-09〕（更新の試験用の新しい版を作る feature `update-test-fixture`）。P7c-2b 実装済み〔2026-12-09〕（#1499。実 SCM で S0〜S8 が緑）。P7c-3 実機の受入を実施〔2026-12-10。結果は docs/testing/real-machine-test-alarm-server-p7c3.md §13。確かめたのは同じ版の exe での置き換え・VM からの LAN の接続・PRESHUTDOWN の経路まで。**未確認**: 異なる版への更新、Hub 側の証明書の作り直し、PRESHUTDOWN の 30 秒の判定、実 LAN でのファイアウォールの規則の要否、handshake の上限の計測〕。#1527 の設計〔2026-12-11、**未実装**〕（SCADA の API キーで、SCADA の利用者名と端末名を付けた ACK を受ける。A8・U1 を改めた。§6「#1527 で決めたこと」）。確認の要求 ID（#1620 の 5）を実装（2026-12-22。§6「#1620 で決めたこと」）。定義の分類キー `labels` と絞り込み（#1620 の 2）を実装（2026-12-22。§6「#1620 で決めたこと（分類キー）」）。#725 の決定（2026-11-24・2026-12-02 オーナー承認）と #1439 の実装計画をもとに、第 1 段階（警報ビット）の形と段取りを書いた。未決は §11（U1〜U4・U12 は決定済み）。2026-12-09 構成の方針の決定（ロガー・ヒストリアン・帳票・警報サーバーの分け方。長期の履歴はヒストリアンの部品が引き取る＝U12 は a′）を反映した。
関連: [#1439](https://github.com/tyaro/banto-industrial/issues/1439)（実装計画: 第 1 段階 警報ビット・第 2 段階 PLC イベントリング）、[#725](https://github.com/tyaro/banto-industrial/issues/725)（警報の置き場の決定）、[#1209](https://github.com/tyaro/banto-industrial/issues/1209)（SCADA 本体と Host の着手）、[#1306](https://github.com/tyaro/banto-industrial/issues/1306)（出来事の Parquet。[historian-archive-design.md](../historian/historian-archive-design.md) §10）、[#1232](https://github.com/tyaro/banto-industrial/issues/1232)（帳票の段 4）、temp-scada の [#480](https://github.com/tyaro/temp-scada/issues/480)（Project の定義の配布と通常 Runtime の接続）・[#393](https://github.com/tyaro/temp-scada/pull/393)（決定の影響の洗い出し）

## 1. 目的と範囲

運転の警報（確認〔ACK〕の要るもの。確認の要らない現場の出来事も載せられる〔§2.1 の A13〕）を、Hub・記録計・SCADA の画面とは別の常駐のサービス（警報サーバー）で判定し、確認の状態と短い期間の履歴を持つ。SCADA（temp-scada）は警報サーバーの API を読んで表示と確認だけを行う。

- **第 1 段階（この設計の中心）**: **警報ビット**。他社の PLC を含め、警報中に PLC が保持するビットを受けるのが標準の入力。Hub のタグの値・品質・時刻から、発報・復帰・ACK・短い期間の履歴を扱う。
- **第 2 段階（§9。要点と未決だけ）**: **PLC イベントリング**。PLC が発報・復帰を記録できる案件で、通信断の間の履歴を後から補う。
- **後に回す**: 変化率・偏差・条件の組み合わせ・抑止・棚上げ（§4.4）、メールなどの外部への知らせ、長期の履歴の書き出し（§7.3）、冗長化。
- **対象外**: Hub での判定（#533・#725）、記録計（ChronoGazer）の確認の要らない上下限の警報（記録計の側に残す）、制御室のブザー（SCADA の端末の機能）、MES とアプリ自身のシステムの警報（見つけたアプリが持つ。§2.1 の A11）。

## 2. 決まっていること

### 2.1 オーナー決定（#725）

| #   | 決定                                                                                                                                                                                                                                                                                                                                                                                                                                                    | 出典                                                                                                           |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| A1  | **Hub は警報を判定しない。** 判定の正は PLC、計器に直につなぐときは使う側が判定する                                                                                                                                                                                                                                                                                                                                                                     | #533（2026-10-08）、[2026-11-24](https://github.com/tyaro/banto-industrial/issues/725#issuecomment-7123568925) |
| A2  | **確認（ack）の要るものは警報サーバー。** 判定・確認の状態・抑止・知らせを持つ。ヒストリアンの重さに巻き込まれないよう別のサービスにする                                                                                                                                                                                                                                                                                                                | [2026-11-24](https://github.com/tyaro/banto-industrial/issues/725#issuecomment-7123568925)                     |
| A3  | **SCADA は表示と確認。** 警報サーバーの API を読む                                                                                                                                                                                                                                                                                                                                                                                                      | 同上                                                                                                           |
| A4  | **記録計は確認の要らない上下限だけ**（ペンごと、不感帯・遅延つき）。「記録の上の印」                                                                                                                                                                                                                                                                                                                                                                    | 同上                                                                                                           |
| A5  | **長期の履歴はヒストリアン（を組み込んだホスト。今は ChronoGazer、後で SCADA Host）の出来事の Parquet**（#1306 §10）。警報サーバーは古い順に読める口を出すだけ                                                                                                                                                                                                                                                                                          | 同上                                                                                                           |
| A6  | **発生元は固定の文字列に Hub の設置の id を添える。** SCADA の一覧の既定は警報サーバーの分だけ                                                                                                                                                                                                                                                                                                                                                          | [2026-12-02 承認](https://github.com/tyaro/banto-industrial/issues/725#issuecomment-7332297598)（5）           |
| A7  | **定義の編集の正本は Project、運転の正本は警報サーバーの適用済みの写し。** 版は Project の id と revision に定義の hash を添える。1 設備に配れる Project は 1 つ。**2026-12-22 改定（#1620）**: 「Project」は temp-scada の Project に限らず、利用側のアプリの案件設定も同じ口で直接当ててよい（§5「当てる側」）                                                                                                                                        | 同上（1）                                                                                                      |
| A8  | **セッションの ACK** は警報サーバーが参加先の Hub の署名を検証し、利用者の `alarm.ack` を確かめる。操作者は証明の `sub`。**SCADA のキーによる ACK**（#1527）は別経路。キーのスコープを検証し、利用者名と端末名は SCADA の申告として記録する                                                                                                                                                                                                             | 同上（3）、[#1527](https://github.com/tyaro/banto-industrial/issues/1527)、共通認証 I3                         |
| A9  | **ブザーは SCADA の端末の機能。** 止めるのも端末ごと。警報サーバーの知らせはメールなど外部への通知に限る                                                                                                                                                                                                                                                                                                                                                | 同上（4）                                                                                                      |
| A10 | 記録計の上下限の印は SCADA のトレンドの線・印だけで出し、一覧に出さず確認の操作も付けない                                                                                                                                                                                                                                                                                                                                                               | 同上（追加の 1 問）                                                                                            |
| A11 | **警報サーバーは現場の警報だけを持つ**（PLC の信号で分かる設備・制御盤の警報、設備の通信異常）。MES の警報（着荷と脱荷の記録の食い違いなど）と、アプリが自分で見つけたシステムの警報は、見つけたアプリ（利用側のアプリなど）が持つ。アプリが警報を送る口は作らない。確認の方式は今のまま変えない。通常は復帰で一覧から消える `autoOnReturn` を選び、`manual` を選んだ警報は復帰しても未確認の間は残す。確認だけで発生中の警報を一覧から消すことはしない | 2026-12-23、[#1621](https://github.com/tyaro/banto-industrial/issues/1621)                                     |
| A12 | **警報の名前と文言の訳は、警報サーバーに持たせない**。定義の `name`・`message` は 1 つの文字列のまま。訳は画面を出すアプリ（SCADA・利用側のアプリ）が持ち、適用済みの定義と一致するときだけ使う。`snapshot`・配信・履歴は原文だけを返す。訳を直しても、定義の版・判定・発報回・ACK に影響しない。temp-scada の形（[temp-scada #607](https://github.com/tyaro/temp-scada/issues/607)）とも合う                                                           | 2026-12-23、[#1622](https://github.com/tyaro/banto-industrial/issues/1622)                                     |
| A13 | **確認の要らない現場の出来事も警報サーバーに載せる**（A2・A11 への補足）。PLC の bit で分かる保守・通知・工程の出来事（立上げ開始・攪拌開始など）を、`ackMode` が `none` の定義として受ける。種別は `labels` のキー `class` に入れ、`severity` は 3 段のまま。種別の名前と扱いは利用側が決め、警報サーバーは判定に使わない。アプリが見つけた出来事を送る口は作らない（A11 のまま）                                                                      | 2026-12-25、[#1659](https://github.com/tyaro/banto-industrial/issues/1659)                                     |

### 2.2 方針だけ承認され、この設計で詰めるもの（#725 の 2・6・7・8・9）

| #   | 方針（2026-12-02 承認）                                                                                                                               | この設計の節 |
| --- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | ------------ |
| 2   | API は temp-scada の段階 3 の IPC（§5.5）を案に。外せないのは「見ている回だけ ACK」と「飛びは取り直し」。転送の方式は未決でよい。ブザーは入れない     | §6           |
| 6   | `scada-alarm` を状態機械の芯として上流の `banto-alarm` へ移す。変化率などは状態機械の前段、抑止は状態機械を広げる。時期は #1209 と一緒に              | §4           |
| 7   | #1294（Live 中の ping）・#1295（Hub の設置の id）が前提。どちらも入っている                                                                           | §3.3         |
| 8   | 確認の状態と短期の履歴の正本は警報サーバーの DB。日を締めたら出来事の Parquet へ。SCADA の履歴の照会はまず警報サーバーだけ。イベントに重複を除ける id | §7           |
| 9   | 状態は引き継がず旧 DB は読むだけ。設置の id ごとに運転の正本は 1 つ。受入に「切替の前に未確認を残さない」                                             | §8           |

### 2.3 ほかの設計書との関係

- [tag-server-design.md](../hub/tag-server-design.md) §2 の非スコープ（「アラーム状態遷移管理（ACK 等）・多段通知」）は変えない。Hub は値を配るだけ。
- [scada-design.md](../scada/scada-design.md) §11.6・§13.2・S10 は Alarm engine の host を「scada-server core」としている（2026-09-30）。#725 で別のサービスに決まったので、この設計が通ったら §11.6 に注記を足す（§11 の未決 U10）。

## 3. 構成

### 3.1 置き場と名前

```text
PLC ──SLMP 等── Hub ──WebSocket 購読（banto-tagclient）── 警報サーバー ──API── temp-scada（通常 Runtime）
                                                              │
                                                              └─（後で）出来事 ──→ ヒストリアン（を組み込んだホスト）の出来事の Parquet
```

- **状態機械の crate**: `crates/banto-alarm`。入出力を持たない純粋な状態機械（temp-scada の `crates/scada-alarm` を移す。§4.2）。
- **アプリ**: `apps/banto-alarm-server`、実行ファイルも `banto-alarm-server`（U3、2026-12-09 オーナー決定）。Hub と同じく `core`（ライブラリ: 購読・判定の回し方・DB・API。パッケージ `banto-alarm-server-core`）と `host`（実行ファイル。パッケージ `banto-alarm-server-host`）に分ける。
- **待ち受け（P2）**: 既定 `127.0.0.1:8725`（ChronoGazer 8721・Hub 8722・Hub の TLS 8723 と衝突しない。8724 は空けておく）。設定ファイル `banto-alarm-server.toml`（TOML、未知のキーは断る。項目は `listen`・`data_dir`・`hub_id`）で変えられる。認証（U1、P4）が入るまではループバックでだけ待ち受け、それ以外を設定したら起動のときに断る。**P7b-3 から**: 平文の `listen` はループバックだけのまま、LAN へは TLS の待ち受け `tls_listen`（IPv4、既定のポート 8726）で出す（§6「P7b で決めたこと」）。
- **データの置き場（P2）**: データのフォルダ（`--data-dir` か設定の `data_dir`）に SQLite `alarm-server.db` と二重起動の診断ファイル `alarm-server.lock` を置く。二重起動は `banto-instance-lock` でフォルダごとに断る（mutex 名 `Global\BantoAlarmServer.<フォルダの範囲の id>`、Hub の `Global\BantoHub.<profile-id>` と同じ形）。既定の置き場は `%ProgramData%\BantoAlarmServer\`（設定ファイルとデータ）で、SYSTEM・Administrators だけが開ける置き場でなければ起動しない（Hub の sink #630 と同じ規則。P7a、§6「P7a で決めたこと」）。
- **サービス版とデスクトップ版**: 第 1 段階は画面を持たない常駐の実行ファイル 1 つにする（U4、2026-12-09 オーナー決定）。P2 はコンソールで動かし（Ctrl-C で止まる）、Windows サービス `BantoAlarmServer` の登録は P7a で足した（既存の `banto-service-control` 系を使う。§6「P7a で決めたこと」）。設定と状態の確認は API と temp-scada の画面から。Tauri は作らない（トレイ・デスクトップ版は後で要れば足す）。
- **同じ PC か別の PC か**: どちらでも動く形にする（Hub・temp-scada とは API だけでつなぐ）。

### 3.2 Hub からの値の取り方

- `banto-tagclient` の購読（WebSocket、`external_name` で bind）。読む値は値 `v`・品質 `q`（good・stale・bad）・時刻 `t`（Hub の値の時刻）・catalog での解決の有無。
- **Hub の購読キー**（#1543）。新規発行する場合は Hub の API キー画面でスコープを空のまま発行し、設定ファイルの `[hub].api_key` に指定する。警報の定義が参照する収集グループが REST・WebSocket に公開されていることを確認する。新方式のキーは同じ経路で公開中の書込可のタグにも書けるため、発行前に各グループの公開範囲とタグの書込可の設定を確認する。有効な旧方式の読取り専用キーは、更新後も従来の読み取りスコープのまま使える。
- **警報ビットの成立**: タグの型が bool（または 0/1 の整数）で、`v` が定義の発報極性（`activeWhen`: 1 で発報か 0 で発報か）と一致したら成立。品質が good のときだけ判定に使う。
- **ワードのビット**（#1620）: 定義の `source.bit` があるときは、整数のタグ（`i16`・`u16`・`i32`・`u32`）のそのビットが発報極性と一致したら成立。型の幅を超えるビットや整数でない値は型不一致（§6「#1620 で決めたこと」）。
- **最初の良好値から判定**: 起動・再接続・定義の適用の直後は「初期値待ち」で、最初の good の値が届いてから判定する。持っていた古い値や欠けた値で発報・復帰させない（temp-scada 段階 3 §4.5 と同じ）。
- **時刻**: 判定と並びは警報サーバーの到着順と単調時計で行う。Hub の `t` は「観測の時刻」の参考の列としてイベントに残す（後戻り・欠けがありうる）。発報の時刻の表示には警報サーバーの壁時計を使い、観測の時刻を添える。
- **通信断の間**: 直前の状態（発報中・未確認など）をそのまま持ち、「評価不能」を示す（新しい発報・復帰は起こさない）。理由の分け方は段階 3 §4.5 の表を引き継ぐ（Engine 単位: 未接続・受信の途絶。condition 単位: 初期値待ち・更新停止〔stale〕・不良〔bad〕・未解決・値なし・型不一致）。Engine 単位の理由はイベントを 1 件だけ書く（接続の揺れで履歴を溢れさせない）。
- **再接続の後の照合**: 全 condition を初期値待ちに戻し、最初の good の値で判定し直す。
  - 発報中で、値もまだ発報 → 同じ回のまま（新しいイベントは書かない）。
  - 発報中で、値が復帰 → 復帰のイベントを書き、「通信断の間に復帰した（正確な時刻は分からない）」の印を付ける。
  - 発報していなくて、値が発報 → 発報のイベントを書き、同じ印を付ける。
  - 通信断の間に発報して復帰したもの（短い発報）は、第 1 段階では見えない。第 2 段階のリングで補う。
- **condition 単位の評価不能の後も同じ印**（2026-12-09 オーナー決定、P6a）: PLC の通信断のように Hub が品質（`stale`・`bad`）で知らせる condition 単位の評価不能でも、明けた後の最初の判定（とその値で始まった待ちの満了）で発報・再発報・復帰したら同じ印（`changedWhileUnavailable`）を付ける。付けるのは、判定できていた condition が初期値待ち以外の理由（更新停止・不良・未解決・値なし・型不一致・非有限）で評価不能になったとき。値が届いても判定できない理由（型不一致など）も、明けた後の最初の判定は断の間の変化を含みうるので含める。起動・定義の変更の後に一度も判定できていない condition（未解決のまま値が無かったものも）は初期値待ちと同じ扱いで付けない。印を外す規則は Engine 単位と同じ（評価不能か、明けた値で始まった待ちが残る間は保つ）。断の前後で値が同じなら遷移は起きず、印は外れるだけ。印は保存しない（再起動の後は起動の直後の未接続が明けたときに付く）。

### 3.3 前提（#725 の 7）

- **#1294**: tagclient は Live の間 ping を送り、無言の停止を切断として扱う（既定 10 秒 / 5 秒）。これで temp-scada の REST の読み直し（`freshness.rs`）は警報サーバーに持ち込まない。ping が示すのは「生きている」ことだけで、配信の取りこぼしが無いことではない。
- **#1295**: `HubStatus.hub_id`（設置ごとに変わらない id）。適用済みの定義は `hub_id` に結び、接続した Hub の `hub_id` が違えば判定を始めない（Engine 単位の評価不能「別の Hub」）。
- **取りこぼしの限界**: tagclient はタグごとの最新の値を配るので、配信の間に「復帰して再発報」が起きると中間が残らない（段階 3 §4.5 と同じ制約）。警報ビットは PLC が発報中に保持するので、多くは足りる。Hub の収集周期より短い発報は Hub でも見えない。どこまで受け入れるかは U5。

## 4. 判定

### 4.1 状態機械

temp-scada の段階 3 §4 の形をそのまま使う。

- condition は (active, occurrence, recurrence, acked, timer, 評価不能の理由, 並びの鍵, 発生の時刻) の組。表示の状態は Normal・ActiveUnacked・ActiveAcked・ReturnedUnacked（＋発生待ち・評価不能）。
- 発報: 成立して発生待ち（on delay）を満了したら新しい occurrence（UUID v7）。未確認のまま復帰した回が再び成立したら、同じ回のまま recurrence を 1 増やす（再発報）。
- 復帰: 不成立で復帰待ち（off delay）を満了したら active を false。確認済みなら Normal、未確認なら ReturnedUnacked（`autoOnReturn` なら自動 ACK）。
- ACK: (occurrence, recurrence) が今の回と同じで未確認のときだけ受ける。違えば「別の回」で断る。
- 入力は 6 種類（値・タイマーの満了・ACK・Engine 単位の評価不能・定義の終了・復元）。crate は時計・乱数を持たず、呼ぶ側が渡す。DB に書けたときに次の状態を確定する。

### 4.2 `scada-alarm` を `banto-alarm` として移す

- 中身: `engine.rs`・`spec.rs`・`state.rs`（Rust 約 1,840 行、試験を含む）と、全遷移の fixture `examples/alarm-cases.json`。
- **移し方（案）**: banto-industrial の `crates/banto-alarm` へ写し、fixture もそのまま持ってきて同じ試験を通す（芯の PR、§10 の P1）。temp-scada は切替（§8）までは自分の写しのまま使い、切替の後に写しを消す（temp-scada に新しい判定は足さない方針）。
- **時期**: #1209 と一緒に決める方針だが、警報サーバーが先に要るので、芯だけ先に移すのを推奨（U2）。
- 名前・公開の API は移すときに `banto-alarm` の名前に改める以外は変えない（fixture が通ることが受入）。

### 4.3 警報ビットの定義（第 1 段階で受けるもの）

| 項目       | 内容                                                                |
| ---------- | ------------------------------------------------------------------- |
| 警報の id  | Project の中で変わらない id（UUID v7）。並びと ACK はこの id で指す |
| タグ       | Hub のタグの `external_name`                                        |
| 発報極性   | `activeWhen`（1 か 0）                                              |
| ビット番号 | 任意の `source.bit`（0〜31。整数のワードの 1 ビット。0 が最下位）   |
| 分類キー   | 任意の `labels`（工程・設備など。§6「#1620 で決めたこと」）         |
| 文言       | 一覧に出す文                                                        |
| 優先度     | severity（段階 3 の値をそのまま）                                   |
| 遅延       | 発報の遅延・復帰の遅延（ミリ秒。無ければ 0）                        |
| ACK の種類 | `manual`・`autoOnReturn`・`none`・`noneWithSound`（段階 3 と同じ）  |

上下限（HH・H・L・LL と不感帯）は状態機械が既に持っているので、受けられる形は残すが、第 1 段階の受入は警報ビットだけ（U6）。

### 4.4 後の段で足すもの

- **変化率・偏差・条件の組み合わせ**: 状態機械の前段の「成立を作る層」に足す（状態機械は「成立しているか」だけを受ける）。式は `banto-expr` を使う案（推測。式の評価を TS で作らない方針と揃う）。
- **抑止・棚上げ**: 状態機械を広げて持つ（新しい状態と入力）。
- **外部への知らせ**（メール）: 警報サーバーの役目（A9）。第 1 段階では作らない。

## 5. 定義の配布

- **当てる側（2026-12-22 オーナー決定、[#1620](https://github.com/tyaro/banto-industrial/issues/1620) の 1）**: 定義の編集の正本は、その `hub_id` に当てる 1 つの「Project」。temp-scada の Project のほか、利用側のアプリの案件設定も Project とみなし、temp-scada を経ずに `PUT /api/v1/definitions/{hubId}` で直接当ててよい。口・検査・hash・版の前提・監査は送り手によらず同じで、警報サーバーは送り手の種類を見分けない。
  - 送り手は、案件ごとに変わらない `project_id`（ほかの案件・temp-scada の Project と重ならないもの。UUID など）と、内容を変えるたびに増える `revision` を自分で持つ。同じ `revision` で内容が違えば 409 `revision_reused`。
  - 当てられるのは今と同じくログインのセッション（`alarm.define`）だけで、API キーは 403。送り手のアプリが無人で当てることはできない。
  - **ログインの成否は HTTP の番号だけで決めない。** `POST /api/auth/login` は、利用者名・パスワードの誤りも HTTP 200 で返す（本文は `{"success": false, "error": "…"}`）。送り手は本文の `success` を見る。失敗が続いたときのロックは 429（`Retry-After` つき）、アカウントの状態を確かめられないときは 503 で、この 2 つの本文に `success` は無い。
  - **案件設定の適用と警報の定義の適用は別の操作**。片方だけ済むと、送り手の画面の設定と実際に判定する定義がずれる。送り手は、当てるべき `project_id`・`revision`・`hash` と、`GET /api/v1/definitions/{hubId}` で読んだ適用済みの版を照合し、違えば（未適用を含む）「警報の定義が未反映」と示す。応答を失った・拒否された・再起動した後も、読み戻して一致するまで反映済みとしない。
  - **案件設定を戻した・古い DB を復元したとき**。警報サーバーが断るのは同じ `revision` で内容が違うときだけで、**古い `revision` は `If-Match` が今の版と合えば通る**。版の後戻りは送り手が防ぐ。適用済みの版を読み、内容を前に戻す場合も、適用済みより大きい新しい `revision` を振って当て直す。`project_id` を新しくして引き継ぎの口で避けない。
  - 1 つの `hub_id` に当てられる Project は 1 つのまま。同じ Hub に利用側のアプリと temp-scada の両方からは当てられない。切り替えは引き継ぎの口（§6「P5b で決めたこと」）で行う。
  - 受けるのは警報ビットだけ。利用側のアプリの計測値の警報（HH・H・L・LL）は PLC で判定し、ビットで受ける（2026-12-22 オーナー決定）。
- **流れ（temp-scada の場合）**: temp-scada の Project で編集 → 「警報サーバーへ適用」（段階 3 の `alarm_apply` を置き換える操作）→ 警報サーバーが検証して、適用済みの写しを自分の DB に保存 → 判定に使う。
- **版**: (Project の id, revision, 警報の定義だけの hash)。hash は警報サーバーも受け取った定義から計算し直して照合する（正規化の規則は U8）。
- **1 設備 1 Project**: 適用の単位は Hub の設置の id（`hub_id`）。同じ `hub_id` に別の Project の id の適用が来たら断る。差し替えるときは明示の「引き継ぎ」の操作（権限つき・監査つき）だけで受ける。
- **適用の API（案）**: `PUT /api/v1/definitions/{hubId}`（本文: Project の id・revision・hash・定義の列、版の前提 `If-Match`）。結果は受理・同じ版（何もしない）・検証の誤り（どの警報の何が悪いか）・別の Project・版の競合。適用は 1 トランザクションで写しと condition の終わり・始まりを書く。
- **定義が変わった condition**: 段階 3 §5.2 の規則（定義の変更・削除で condition を終える。終わる回が未確認なら「定義の変更で終了」のイベントを書く）を引き継ぐ。表示に関わるだけの変更（文言・優先度）で回を終えるかは U9。

## 6. API（temp-scada との契約）

段階 3 の IPC（§5.5）の形を、ネットワークの API に置き換える。転送の方式は未決（U7）。下は REST と WebSocket の場合の案。

| 口                                | 内容                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| --------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /api/v1/alarms/snapshot`     | session id・session の世代番号・変更の連番、全 condition の状態（§4.1）と表示の情報（文言・優先度・分類キー）、分類キーでの絞り込み（`conditions` だけ）、Engine の状態（動作中・未適用・評価不能と理由）、適用中の版、「履歴に書けない」                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| 変化の配信（WebSocket）           | 世代番号・session id・変更の連番と、変わった condition・新しいイベント。受け手は、世代が小さければ捨てる・大きければ取り直す、同じ世代で連番が今以下なら捨てる・次なら当てる・**飛びがあれば取り直す**                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `POST /api/v1/alarms/ack`         | (condition id, occurrence, recurrence) の列。**1 件ずつ**結果（受理・別の回・確認済み・無い・履歴に書けない・Engine 停止中）。「すべて ACK」も画面が見ている回だけを送る                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `GET /api/v1/alarms/history`      | 期間・種類（発報・復帰・ACK・評価不能・定義の適用など）・警報の id・分類キーで絞り、新しい順。続きはイベントの通番のカーソル                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `GET /api/v1/alarms/events`       | **追いつき用**（記録計など、§7.3）。`after=<通番>` より後のイベントを**古い順**に返す。カーソルは**履歴の id ＋ 通番**（`after=<履歴の id>:<通番>`）。配信の session id（起動ごとに変わる）とは別物で、ふつうの再起動ではカーソルはそのまま続く。保持期限・件数の上限で続きが消えたときは「欠け（消えた通番の範囲）」を、履歴を作り直した・置き換えた（履歴の id が違う）ときは「続けられない（作り直し）」を結果に付け、取り手が両者を区別して見えるようにする                                                                                                                                                                                                                                                                                                               |
| `PUT /api/v1/definitions/{hubId}` | 定義の適用（§5。形は §6「P5a で決めたこと」。今の版は同じパスの `GET`。別の Project への引き継ぎは `POST /api/v1/definitions/{hubId}/takeover`、§6「P5b で決めたこと」）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `GET /api/v1/status`              | （P4a で 2 つに分けた。§6「P4a で決めたこと」）認証なしは版と `engine.state` だけ、`GET /api/v1/status/detail`（`alarm.read`）が全部。全部の中身: 版・`hub_id`・つないでいる Hub・Engine の状態（死活の確認用）・TLS の待ち受けの指紋と期限（`tls`、P7b-3。§6「P7b で決めたこと」）。`engine.state` は `not_applied`・`reconciling`（起動の後・Engine 単位の評価不能が明けた後、定義が参照するタグの最初の値をまだ全部は判定して保存し終えていない。`pending_reconcile` が残りのタグの数）・`running`（照合し終えた）・`unavailable`（Engine 単位の評価不能と `reason`）。condition 単位の評価不能は `unavailable_conditions` に理由ごとの数（`initial_value`・`stale`・`bad`・`unresolved`・`no_value`・`type_mismatch`・`non_finite`）で、Engine の状態とは別に出す（§7.1） |

- **ブザーの状態は API に入れない**（A9）。端末は未確認の回の集合から自分で鳴らす。
- **認証と ACK の認可**（A8）:
  - API の利用者（SCADA の接続）と、ACK を押した人を分ける。読む口は接続の資格（API キーか利用者のセッション）で受ける。
  - ACK には `alarm.ack` を持つ利用者のセッションか、`alarm.ack` スコープを付けた SCADA の API キーを使う。読み取り専用のキーは 403。
  - U1 は共通認証 I3 で b に切り替えた。SCADA の利用者名をセッションの本人確認には使わない。
- 監査: ACK・適用・引き継ぎは、誰が・いつ・何を、を警報サーバーのイベントとして残す。

### I3 での変更（2026-12-12）

警報サーバーは同じ PC または別 PC の Hub に参加する。利用者とパスワードを管理するのは Hub。警報の判定や API キーの照合は警報サーバーで続ける。

1. **切替前に停止して控えを取る。** Windows サービスとコンソールを停止する。登録された実行ファイルのパス、旧版の実行ファイル、既定の設定ファイル、そこから参照する旧データフォルダ全体（DB と付随ファイルを含む）を保護された場所に保存する。旧版の履歴・定義・API キーは自動移行しない。新しい参加用 DB は上流の `0001`〜`0006` と警報の `0101`〜`0108` で作る。旧方式の DB は起動と復元で拒否する。
2. **サービスと参加先を揃える。** 管理者が空の新規フォルダを用意し、所有者を Administrators、アクセス許可を SYSTEM と Administrators のみにして継承とリンクを避ける。サービスが読む既定の `%ProgramData%\BantoAlarmServer\banto-alarm-server.toml` の先頭（`[hub]` などの表より前）に、例えば `data_dir = 'C:\ProgramData\BantoAlarmServer\joined'` と実際の絶対パスを設定する。既存の `data_dir` があれば置き換える。設定ファイルの保護も維持する。`prepare-place` は任意の `data_dir` を作らない。
3. **参加前に確認する。** サービス用の新版で `banto-alarm-server check` を実行し、終了コード 0、表示された「データのフォルダ」が新しい場所、`db-state=new-db` であることを確かめる。不一致なら参加せず設定を直す。`check` と `join-identity` はどちらも `--config` と `--data-dir` を付けない。サービスはこれらの引数を引き継がない。
4. [Hub の発行元](../../apps/banto-hub/README.md)を準備し、ロックダウン後に管理者でログインする。既定サービスの TLS で `POST /api/identity/apps` に `{"aud":"alarm:00112233aabbccdd","label":"警報"}` のようにインスタンス固有の宛先を登録する。管理 API にはセッションと `X-Banto-Client` が必要。応答の `secret` は一度だけ受け取れる。
5. 警報サービスを停止したまま、管理者として `banto-alarm-server join-identity --aud alarm:00112233aabbccdd --username owner` を実行する。別 PC の Hub では[指紋の照合手順](../common-auth/common-auth-design.md#別-pc-から参加する)に従い、接続先、発行元 ID、2 つの指紋も指定する。宛先と管理者名は現場の値に替える。標準入力にアプリの秘密、Hub の管理者パスワードの順で渡す。引数や設定例に秘密を書かない。管理者の新規ログインを確認し、参加資格を保護されたデータフォルダの `identity.json` に保存する。パスワードは保存しない。
6. Hub で `GET /api/identity/apps/{aud}/permissions` を確認し、`PUT /api/identity/accounts/{id}/permissions` で対象利用者に `kind` が `alarm` の権限を割り当てる。本文には必要な `permissions` の全一覧と利用者の現在の `version` を含める。管理者にも必要な警報権限を明示する。
7. **共通認証への参加を確認する。** 新しいフォルダに `alarm-server.db` と `identity.json` があることと、再度の `check` で同じパスを確認する。登録先が新版であることを確かめてサービスを起動し、Hub の利用者で警報サーバーにログインして `GET /api/auth/identity` の本人と権限を確認する。起動や死活確認だけでは参加の成功は分からない。資格と DB の記録が一致しないときは利用者のログインが停止する。LAN からは TLS で接続する。
8. **監視を再構成する。** 個人ログインの成功は参加の確認まで。新しい DB には旧定義と API キーがない。運用へ切り替える前に次のすべてを確認する。

   - 設定の `hub_id`、Hub の接続先・読み取り資格・必要な TLS の指紋を照合する。`alarm.define` を持つ利用者のセッションで、対象 Project の承認済み定義を `PUT /api/v1/definitions/{hubId}` で適用し直す（初回は `If-None-Match: *`）。適用した Project、revision、hash を照合する。
   - 管理者が連携先ごとに新しいキーを発行し、読み取り専用には `alarm.read` だけを付ける。ACK を中継する scada-server は §6「#1527 で決めたこと」の端末・権限の検査を確認した上で、1 台ごとに `alarm.read` と `alarm.ack` のキーを配備する。端末やブラウザには渡さない。各端末の登録と利用者の権限も確認する。
   - `GET /api/v1/status/detail` で意図した Hub への接続と判定状態を確認する。試験用の入力で、対象タグの購読、発報、`GET /api/v1/alarms/snapshot` と端末の一覧・変化の配信、許可された ACK、復帰を順に確かめる。`GET /api/v1/alarms/history` で同じ発報回の ACK と確認元・利用者・端末を照合する。読み取り専用キーでの ACK は 403 となり、確認状態が変わらないことも確かめる。
   - 未確認の項目があれば監視再開済みと扱わない。切替中の監視と、旧 DB にだけある未確認警報の引き継ぎを別途確保する。

9. 戻す場合はサービスを停止し、新しいデータを別に保管した上で旧版の実行ファイル・旧設定・旧データを一組で元の場所に戻す。登録先と設定が旧構成を指すことを確かめて再起動する。連携先も旧設定と旧資格に戻し、購読と表示を再確認する。新旧の DB と資格ファイルを組み替えない。

### P4a の認証と I3 の変更

- **組み方**: banto v13 の `JoinerRole` と `joiner_auth_status_router` を使う。警報側に利用者管理、パスワード変更、`create-admin` の口はない。
- **権限**（ロールとは別に Hub で利用者ごとに付ける）:

  | 権限           | 中身                                        | API キー                                                             |
  | -------------- | ------------------------------------------- | -------------------------------------------------------------------- |
  | `alarm.read`   | 一覧・履歴・status の詳細を読む（P4b・P4c） | スコープ `alarm.read` で可                                           |
  | `alarm.ack`    | ACK（P4c）                                  | スコープ `alarm.ack` で可（#1527、2026-12-11。押した人は本文の申告） |
  | `alarm.define` | 定義の適用（P5a）                           | **不可**（P5a で決定。適用はログインのセッションだけ）               |
  - 監査ログと API キーの管理は admin に限る。
  - セッションは発行元に定期的に照会する。発行元の停止中は新規ログインを受けず、既存セッションは期限まで最後に確認した権限で扱う。

- **API キー**: 共有 crate `banto-api-keys`、接頭辞 `al`（`al_…`）。発行・失効・削除は管理者のセッションだけ（`/api/api-keys*`）。キーは管理の口（`/api/auth/*` 以外の `/api/*`）を通らない（401）。ほかのアプリのキーの形（`bh_…`・`cg_…`）は 401。
- **status の公開範囲**: `GET /api/v1/status` は認証なしで `{"version", "engine": {"state"}}` だけ（SCADA がログインの前に「警報サーバーが動いているか・判定しているか」を出せるように）。`hub_id`・つないでいる Hub・評価不能の理由と数・`pending_reconcile`・`store_error`・履歴の id・session は `GET /api/v1/status/detail`（`alarm.read`）。認証の無い要求は 401、権限の無い要求は 403（`denied` を監査に残す）。Hub の `/api/v1/status` は全部が認証つきで、警報サーバーは死活の分だけ開けた。
- **口の守り方**（P4b・P4c の口も同じ）: `auth::protect(口, 権限, …)` で包む。外から、API キーの照合 → キーでなければ banto の `require_auth` → セッションだけ CSRF（`X-Banto-Client`）→ 主体（`Actor`）→ 口ごとの権限。
- **ACK の押した人**は検証済みセッションの利用者。本文の名前で上書きしない。
- **参加の手順**は上記「I3 での変更」を参照。
- **監査**: 利用者・権限の変更は Hub に残す。警報側ではログイン・ログアウト、API キーの操作、権限のない要求を監査する。
- **書き込みの待ち受け**: banto の `BoundServer::serve`（一番外の層 `detach_writes`、ADR-0035）で開く。書き込み（API キーの発行・失効など）は応答の future から切り離して最後まで走らせ、相手が途中で切断しても変更と監査の行を両方残す（`tests/auth.rs`）。止めるときは HTTP を閉じて切り離した書き込みが終わるのを待ってから、判定の task・DB を閉じる。
- **待ち受け**: 平文はループバックだけ。LAN では TLS を使う。

### P4b で決めたこと（snapshot と変化の配信、2026-12-09）

- **口**: `GET /api/v1/alarms/snapshot` と WebSocket の `GET /api/v1/alarms/stream`。どちらも `alarm.read`（`auth::protect` で包む。API キーかログインのセッション）。
- **snapshot の欄**: `generation`（session の世代）・`session_id`・`seq`（Engine の変更の連番。この snapshot に入っている最後の変化）・`history_id`・`history_seq`（履歴の位置。「#1659 で決めたこと」）・`hub_id`・`engine`（`GET /api/v1/status/detail` の `engine` と同じ形。「履歴に書けない」は `store_error`）・`applied`（適用中の定義の版。P5a で `{"project_id","revision","hash","applied_at_ms","applied_by","alarms":<判定している数>}` にした。未適用なら null）・`conditions`（警報の id の順。`id`・`display`〔`normal`・`pending`・`active_unacked`・`active_acked`・`returned_unacked`〕・`active`・`acked`・`occurrence`・`recurrence`・`delay`・`awaiting_reoccurrence`・`unavailable`・`order_key`・`occurred_at_ms`・`message`・`priority`）。表示の情報は P5a で temp-scada の定義の欄に揃えて `name`・`message`（無ければ `name`）・`severity`（`high`・`medium`・`low`）にした（前の仮の `priority` は取り下げた。判定には使わない）。
- **確定した状態だけ**: snapshot と配信は、判定の task が保存を確定した（`Engine::commit` した）後の状態だけから作る。保存できなかった入力の状態は出ず、`engine.store_error` だけが変わる（`status` の通知）。
- **通知**（WebSocket の text、`type` で見分ける）: つないだ直後に `snapshot`（REST と同じ欄）、続けて `change`（`generation`・`session_id`・`seq`・`engine`・変わった condition の確定した後の状態 `conditions`・終えた condition の id `removed`・この確定で書いたイベント `events`〔`seq` は履歴の通番、`event_id`・`kind`・`alarm_id`・`occurrence`・`recurrence`・`value`・`quality`・`actor`・`actor_account_id`（P4c-1 で足した）・`actor_account_uid`・`actor_source`・`actor_scada_id`・`actor_terminal`・`actor_api_key_id`・`actor_api_key_label`（#1527 の ACK の記録は下記参照）・`project_id`・`project_revision`（P5b で足した。§6「P5b で決めたこと」）・`labels`（#1620）・`detail`・時刻〕）と `status`（連番の進まない Engine の状態の変化。`seq` は今のまま、`engine` を置き換えるだけ）、取り直しの `resync`（`reason`）。
- **連番の振り方**: 1 つの保存の確定で画面へ知らせる変更があれば（`banto-alarm` の `Transition::changed`）`seq` がちょうど 1 進み、`change` を 1 つ送る。判定の task は、確定した状態で snapshot を作り直してから `change` を送る（同じ task の中で、確定の順）。
- **穴が無いこと**: WebSocket の口は、配信の受け手を作ってから snapshot を読み、その `seq`（N）より後の `change` だけを送る。受け手を作る前に送られた変化は snapshot に入っている（snapshot を先に作り直してから送るため）ので、N+1 から欠けない。送る直前に連番の飛びを見つけたら（ふつうは起きない）`resync`（`reason: "gap"`）を送って閉じる。REST の snapshot を別に取った受け手も、配信の最初の `snapshot` の `seq` と比べて当て直せる。
- **送信順の版（`version`）**: 同じ `seq` の中で `status` が何度も変わるので、snapshot・`change`・`status` に `version`（判定の task が snapshot を作り直すたび〔`change`・`status`・表示の情報の更新〕に 1 進む単調な数。起動ごとに 0 から、世代と組で意味を持つ）を付ける。`change`・`status` は、その時作り直した snapshot と同じ版を持つ。WebSocket の口は snapshot の `version` から始め、`status` は `version` が今持っている版以下なら捨て（snapshot か送り済みの通知に反映済み。受け手の待ち行列にあった古い status で、新しい snapshot の保存の異常を一時的に「復旧」に戻さない）、大きければ送って版を更新する。`change` は今までどおり `seq` の規則（今以下は捨てる・+1 なら送る・飛びは `resync`）で、送ったら版も追いつかせる。受け手（画面）は、同じ世代で `status` の `version` が自分の持つ版以下なら捨てる。
- **遅い受け手**: 判定の task は配信を待たない（tokio の broadcast、溜めは 256）。溜めを溢れた受け手には `{"type":"resync","reason":"lagged"}` を送って close 1013（Try Again Later）で閉じる。**連番を飛ばして送り続ける形は取らない**（飛びの後の `change` だけでは飛んだ間の condition が分からず、どのみち取り直すため）。1 つの送りが 10 秒を超えても閉じる。受け手はつなぎ直す（最初に `snapshot` が来る）。
- **配信の 1 通の大きさ**（2026-12-23、#1620）: 1 通は 15 MiB まで（受け手の tokio-tungstenite の既定の 1 フレームの上限 16 MiB に余裕を持たせた値）。`change` がこれを超えたら（一斉の発報・適用・Hub の切断など）送らず、`{"type":"resync","reason":"too_large"}` を送って close 1013 で閉じる。受け手はつなぎ直して `snapshot` を読み、イベントは追いつきの口（`GET /api/v1/alarms/events`）で埋める。snapshot は、定義の適用のときの検査で超えないようにする。
- **WebSocket の認証**: banto のトークン（API キー・セッション）はヘッダーで送り、cookie は使わない。機械の受け手は `Authorization: Bearer`（セッションならほかの口と同じく `X-Banto-Client` も）。ブラウザの WebSocket は独自のヘッダーを付けられないので、Hub の `/api/v1/stream` と同じく `new WebSocket(url, ["bearer", token])`（`Sec-WebSocket-Protocol: bearer, <トークン>`）を受け、`Authorization` の無い要求に限りこの口のパスだけでそれを `Authorization` に移して認証の層へ渡す。トークンを明示して送る形は勝手に付く資格が無く CSRF の脅威に乗らないので、この形には CSRF の印を足して通す（Hub はこの口を CSRF の層の外に置く。同じ扱い）。Origin は見ない（Hub と同じ）。URL の `?token=` はログ・履歴に残るので受けない。開いたままの配信は 15 秒ごとに、開いたときのトークンが今も有効で `alarm.read` を持つかを確かめ直し、無ければ close 1008 で閉じる（ログアウト・権限の取り外し・キーの失効）。30 秒ごとに ping。警報サーバーが止まるときは close 1001。
- **定義が無いとき**: snapshot は `engine.state = not_applied`・`applied = null`・`conditions` は空で、配信は最初の `snapshot` の後に何も来ない。
- **受入**（`tests/alarms.rs`）: 権限なしで 401／403・API キーとセッション（subprotocol の形も）で読める・止めると 1001、つないだ直後の snapshot の次から欠けずに 1 つずつ・変化の無い入力は連番を進めない・再起動で世代が上がり復元した状態が出る、保存できなかった入力の状態は snapshot にも配信にも出ず `status` だけ（`status` の `version` は snapshot と一致して進む）、同じ `seq` の古い `status` を捨てる単体試験（`alarms::tests`）、溢れた受け手は `lagged` で取り直す（ついていく受け手は飛びが無い）。資格の確かめ直し（15 秒）は時間に頼るので試験していない。

### P4c-1 で決めたこと（ACK の口、2026-12-09）

- **口**: `POST /api/v1/alarms/ack`。`alarm.ack` を持つ利用者のセッションか、同名のスコープを持つ API キーで受ける（§6「#1527 で決めたこと」）。API キー（`alarm.read` だけのもの）・`alarm.ack` の無い利用者・CSRF の印の無いセッションは 403、認証なしは 401（権限の無い要求は `denied` を監査に残す。P4a の土台のまま）。
- **本文**: `{"items": [{"id": <警報の id>, "occurrence": "…", "recurrence": <数>}, …]}`。名前は snapshot の condition の `id`・`occurrence`・`recurrence` と同じで、画面は見ている回をそのまま送る（「すべて ACK」も見ている回の列）。項目は 1〜**1000 件**（画面の一覧をまとめて送れる程度。1 件ずつ判定の task を通すので、1 回の要求の長さを抑える）。空・上限超え・形の誤り（知らない欄も断る）は **400** で、どの項目も当てない。2026-12-11 に、押した人・端末の欄 `actor`・`actorId`・`terminal` を足した（使い方と検証は §6「#1527 で決めたこと」）。
- **結果**: 全体は 200 で、送った順に `{"results": [{"id", "occurrence", "recurrence", "result"}, …]}`。`result` は `accepted`（受理）・`other_occurrence`（別の回。発生していない警報も）・`already_acknowledged`（確認済み）・`not_found`（無い）・`store_error`（履歴に書けない。状態は変わらない。保存できなかった通信の状態の境目が残っている間も）・`engine_stopped`（Engine 停止中: 定義が未適用か判定の task が止まっている）・`hub_mismatch`（別の Hub を検出している間。下の「Hub の切断中」）・`internal_error`（想定外。ふつうは起きない）。同じ回を 1 つの要求で 2 度送れば、前が `accepted`・後が `already_acknowledged`。
- **判定の task との受け渡し**: 1 件ずつ入力の口へ ACK を入れ、保存を確定した後の結果を oneshot で受ける（`InputSender::request`）。保存できなければ受理にせず `store_error`。受理した ACK は確定した後に snapshot を作り直すので、P4b の配信（`change`・`seq`・`version`）にそのまま乗る。Engine 単位の評価不能のうち同じ Hub の通信断（`disconnected`・`receiveLost`）の間は、見ている回が合えば受ける（ACK は値を判定しないため。別の Hub の間は下の「Hub の切断中」）。
- **押した人**: セッションで確認した利用者名を ACK のイベントの `actor` に残す。セッションの ACK では本文の `actor` は 400 で、ヘッダーの利用者名も使わない（キーの ACK は §6「#1527 で決めたこと」）。
- **押した人の識別**（I3）: 表示用の利用者名を `actor`、Hub が署名した証明の `sub` を `actor_account_uid` に保存する。
  - 警報 DB に利用者の数値 ID はない。互換用の `actor_account_id` は NULL。
  - 同名の別人を区別するため、集約には発行元と `actor_account_uid` を使う。
  - **前からある名前だけの行**: `actor_account_id`・`actor_account_uid` は NULL＝不明として扱い、同じ名前の今のアカウントと結び付けない。
- **Hub の切断中（2026-12-09 オーナーのレビュー）**: 同じ Hub の一時の切断（Engine 単位の評価不能の `disconnected`・`receiveLost`）の間は、既に発報した同じ回の確認として受ける。**別の Hub を検出している間（`hubMismatch`）は `hub_mismatch` で断る**（繋がっている先が設定の現場と違うと分かっている間は、画面と現場の対応が保証できないため）。判定は判定の task が Engine の今の状態で行う（保存できなかった通信の状態の境目が残っていれば先に `store_error`）。snapshot では「確認済み」（condition の `acked`）と「今の値を評価できない」（Engine の `engine.state`・`engine.reason`、condition の `unavailable`）は別の欄で、切断の間に受理した ACK は `acked` だけを変える。
- **一括の ACK の約束（2026-12-09 オーナーのレビュー）**: 項目は 1 件ずつ別に確定する（項目別のコミット。1 つの要求をまとめて 1 つのトランザクションにはしない）。応答を受け取れなかったときは一括の失敗と決めつけず、最新の snapshot を取ってから、**まだ確認していない同じ回**（送ったときと `occurrence`・`recurrence` が同じで `acked` が偽）だけを送り直す。受理済みの項目を送り直しても `already_acknowledged`、別の回になっていれば `other_occurrence` で、二重の確認や新しい回の確認にはならない。`ack.rs` の module doc にも同じことを書いた。
- **監査**: ACK の記録は警報サーバーのイベント（状態と同じトランザクション）を正本とし、banto の `audit_log` には書かない（§6「監査」の「警報サーバーのイベントとして残す」に合わせ、状態と別のトランザクションの写しで食い違いを作らないため。権限の無い ACK の `denied` だけは `audit_log` に残る）。
- **切断**: POST は banto の `detach_writes` が応答の future から切り離すので、相手が途中で切っても受けた ACK は最後まで当たり、状態とイベントが残る。
- **受入**（`tests/ack.rs`）: 見ている回だけ受理し別の回・別の再発報・無い id・確認済みを 1 つの要求で項目ごとに返す、ACK が配信の `change` に乗りイベントの `actor` が押した人、認証なし 401・`alarm.ack` の無い利用者（管理者も）・`alarm.ack` の無い API キー・CSRF の印の無いセッションは 403、本文の誤り（空・1001 件・知らない欄・欠け）は 400 で何も当てず 1000 件ちょうどは受ける、保存できないと `store_error` で状態も連番も変わらない、再起動の後も確認済みで戻る、定義が無いと `engine_stopped`、相手が途中で切っても ACK とイベントが残る。2026-12-09 のレビューで足した物: ACK のイベントに `actor_account_id` が残り、利用者を消して同じ名前で作り直すと 2 つの ACK の id が違う（`a_recreated_account_with_the_same_name_leaves_a_different_account_id_on_its_ack`）、別の Hub の間は `hub_mismatch` でイベントを残さず、同じ Hub の切断の間は受理して snapshot の `acked` が真・Engine は `unavailable`（`an_ack_while_another_hub_is_detected_is_refused_but_one_while_disconnected_is_accepted`）。

### #1527 で決めたこと（SCADA からのキーの ACK、2026-12-11）

[#1527](https://github.com/tyaro/banto-industrial/issues/1527)、2026-12-11 オーナー決定。A8・U1 を改めた。**警報サーバー側は 2026-12-12 に実装**。SCADA の認証と中継は temp-scada の I8 で行う。

履歴・追いつき・WebSocket の `change` で手動 ACK を表示するときは、まずイベントの `actor_source` を見る。同じ名前でも次のように区別する。

| `actor_source`                 | 警報サーバーが確認したもの | 利用者と端末の扱い                                                                                                                   |
| ------------------------------ | -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| `session`                      | 利用者のセッション         | `actor` は利用者名、`actor_account_uid` は発行元の利用者 ID。古い行で ID が不明なら名前から補わない。`actor_terminal` は任意の申告。 |
| `scada`、`actor_scada_id` あり | SCADA の API キー          | `actor`、`actor_scada_id`、`actor_terminal` は SCADA の申告。発行元で確認した本人の記録と分ける。                                    |
| `scada`、`actor_scada_id` なし | SCADA の API キー          | 端末の閲覧者など、個人 ID の申告がない ACK。名前だけで特定の人に結び付けない。                                                       |

キーで受けた ACK は `actor_api_key_id` と `actor_api_key_label` で送信元を追える。端末登録の照合や Guest の拒否を実装するまで、SCADA に ACK 用のキーを配備しない。既存の読み取りキーと個人セッションでの運用は継続できる。

- **なぜ**: 警報サーバーは SCADA（temp-scada）と組で使い、SCADA の一部として扱う。誰が ACK できるかは SCADA の利用者管理で決める（SCADA の管理者・閲覧者は ACK でき、ACK でブザーが止まる。Guest は ACK もブザー停止もできない）。ログイン無しの「閲覧者」は scada-server が有効な端末登録を確認できる場合に限る。IP アドレスだけで ACK を許可しない。運転員に警報サーバーへのログインを求めない。そこで scada-server が、SCADA の利用者名と端末名を付けて、API キーで ACK を送る（temp-scada#480 の P6b）。
- **スコープ**: API キーのスコープに `alarm.ack` を足す（`alarm.read` と別のスコープ）。SCADA 用のキーには両方を付ける。`alarm.ack` だけのキーも発行でき、読む口では 403。`alarm.define`（定義の適用）は今までどおりキーでは受けない。キーの照合の後の確かめ直し（WebSocket の購読中など）は今の `alarm.read` のまま。

**SCADA のキーで送る本文の例**

`items` に加え、要求ごとに 1 組の `actor`・`actorId`・`terminal` を最上位に指定する。ログインしている場合、`actorId` には発行元の証明の `sub` を使う。

```json
{
	"actor": "operator1",
	"actorId": "00112233445566778899aabbccddeeff",
	"terminal": "CR-PANEL-01",
	"items": [{ "id": "alarm-1", "occurrence": "0193…", "recurrence": 0 }]
}
```

| 欄         | キーの ACK | セッションの ACK | 中身                                                                                                                                             |
| ---------- | ---------- | ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `actor`    | **必須**   | **付けたら 400** | SCADA の利用者名（表示用）。セッションでは押した人をセッションのアカウントから取るので、本文では受けない                                         |
| `actorId`  | 任意       | 付けたら 400     | SCADA の利用者の変わらない id。名前だけでは、消して同じ名前で作り直した別人と区別できないため（P4c-1 の「押した人のアカウントの id」と同じ問題） |
| `terminal` | **必須**   | 任意             | 端末名。ログイン無しの閲覧者の ACK では、どこで押したかの唯一の手がかり。セッションで付けた値は確かめていない申告として残す                      |

- **検証**（どれかに外れたら 400 で、どの項目も当てない）:
  - `actor`・`terminal` は 1〜64 文字。文字は Unicode のスカラー値で数える（日本語の利用者名・端末名を通す）。前後の空白・空は 400。制御文字（C0・C1）、行区切り（U+2028・U+2029）、双方向の制御文字（U+061C・U+200E・U+200F・U+202A〜U+202E・U+2066〜U+2069）は 400。正規化はせず、受けたまま保存する。
  - `actorId` は 1〜64 文字の ASCII の印字できる文字（空白を除く）。
  - キーで `actor` か `terminal` が無ければ 400、セッションで `actor`・`actorId` があれば 400。任意の欄は不要なら省略する。明示した `null` は 400。
- **ログイン無しの閲覧者**: SCADA が決めた固定の名前（SCADA の組み込みの閲覧者の名前）を `actor` に入れ、`actorId` は付けない。警報サーバーはその名前を解釈しない。
- **1 つの要求に 1 組**: `actor`・`terminal` は要求ごとに 1 組なので、scada-server は別々の端末・別々の人の ACK を 1 つの要求にまとめない。
- **押した人の型**: `AckOperator` を「セッション」（今の形）と「SCADA のキー」（キーの id・名前）の 2 種類にする。本文を読むのは認証の後なので、口の中で種類ごとに本文の欄を確かめる。
- **保存の形**:
  - migration `0108`（`0104`〜`0107` は使用済み）で `events` に列を足す: `actor_source`（`session`／`scada`）・`actor_scada_id`（`actorId`）・`actor_terminal`・`actor_api_key_id`・`actor_api_key_label`。
  - `actor_source` は、警報サーバーが確かめた押した人（`session`）と SCADA の申告（`scada`）を見分ける。キーの ACK の行は「`actor` があって `actor_account_uid` が NULL」になり、前からある名前だけの行（NULL＝不明）と同じ形になるので、この列で分ける。警報サーバー自身の利用者名と同じ名前の SCADA の利用者も、この列で見分ける。`0108` の前の ACK の行は全部セッションの経路なので、`kind = 'acked'` の既存の行に `session` を入れる。ACK 以外の行は NULL。
  - キーの ACK では `actor` に SCADA の利用者名を入れ、`actor_account_id`・`actor_account_uid` は NULL（警報サーバーのアカウントではないので、同じ人として突き合わせない）。
  - `actor_api_key_label` は ACK の時点のキーの名前と prefix の写し（`banto-api-keys` の `actor_label()` の形。拒否の監査 `denied` の主体と揃える）。キーを失効・削除した後でも、どの SCADA から来たか分かる。
  - `crates/banto-alarm` の `Input::Ack`・`EventKind::Acked` に同じ欄を足す。どれも `Option` で `skip_serializing_if`（temp-scada の `scada-alarm` との差分を増やさない。P4c-1 の `account_id` と同じ扱い）。
  - 履歴・追いつきの口のイベントの欄と、WebSocket の `change` の ACK のイベントに、足した欄を載せる。
- **結果の形は変えない**: 項目ごとの `results`・`result` の値は今のまま。一括の ACK の約束（P4c-1）もそのまま: 送り直しは同じ `actor`・`terminal` で行い、先に確定した記録が残る（送り直した側は `already_acknowledged`）。2 つの端末が競ったときも負けた側は `already_acknowledged` で、誰が押したかは配信の ACK のイベントで見せる。
- **安全の境目**:
  - `alarm.ack` のキーを持つ者は、どの名前でも、全部の警報を ACK できる。記録の `actor`・`actorId`・`terminal` は SCADA の申告で、警報サーバーが確かめたのはキーだけ（履歴の欄の説明にも書く）。
  - 止める手段はキーの失効で、次の要求から 401。scada-server は 1 台に 1 つのキーにする（キーの名前は一意なので、発信元が分かり、台ごとに失効できる）。
  - LAN では TLS と指紋の固定（§6「P7b で決めたこと」）が前提。
  - セッションの ACK は、警報サーバーが押した人を確かめる経路として残す（管理者が直接操作するとき・試験）。
  - 権限の無い要求の `denied` の監査は今の層のまま。この層は本文を読まないので、`actor`・`terminal` は載らない（そのままでよい）。
- **受入**（実装の PR で）: `alarm.ack` のキーで `actor`・`terminal` を付けた ACK が通り、項目ごとの結果が今と同じ形で返る。履歴・追いつき・配信の ACK のイベントに `actor_source`・`actor`・`actor_scada_id`・`actor_terminal`・`actor_api_key_id`・`actor_api_key_label` が載る。`alarm.read` だけのキーは 403、失効したキーは 401、キーで `actor`・`terminal` が無い・上限を超える・使えない文字は 400、セッションで `actor` は 400。API の文書と契約の試験。
- **scada-server の契約**（権限の境目は scada-server。PR #1528 のオーナーのレビューで足した）: 警報サーバーはキーだけで許すので、画面でボタンを隠すだけでは境目にならない。scada-server が次を守る。
  - **ACK のできるキーは scada-server の中だけに置く**。端末・ブラウザへ渡さない。端末は scada-server の口を呼び、scada-server が警報サーバーへ中継する。
  - **ACK ごとに、要求した端末の接続とロールを scada-server が確かめる**。Guest・失効した端末の登録・知らない端末は、中継の前に断る（警報サーバーへの呼び出しを起こさない）。
  - **ログイン無しの閲覧者は「許可した端末」として扱う**: scada-server が接続時と ACK 時に照合する端末の登録が ACK の許可の単位。登録を外せばその端末からの ACK は止まる。
  - **`actor`・`actorId`・`terminal` は scada-server が自分の情報から決める**: ログインしたブラウザなら scada-server のセッションの利用者、ログイン無しの端末なら端末の登録の名前と組み込みの閲覧者の名前。端末・ブラウザが本文で名乗った値は使わない。
- **temp-scada への申し送り**: 上の scada-server の契約を守る。temp-scada の受入に「閲覧者（ログイン無しの許可した端末）と管理者は中継できる・Guest と登録の無い端末では警報サーバーへの呼び出しが起きない・端末が名乗った `actor` は記録に載らない」を足す。キーには `alarm.read` と `alarm.ack` の両方を付け、scada-server 1 台に 1 つ。`actor`・`terminal` の上限と文字の規則は送る前に SCADA 側でも確かめる。Guest の ACK を止めるのは scada-server の責任で、警報サーバーは止めない。401 はキーの失効として運用の警告に出す（ログインし直す処理は要らない）。別々の端末の ACK をまとめない。送り直しは一括の ACK の約束に従う。履歴の表示では `actor_source` で SCADA の申告を見分ける。

### #1620 で決めたこと（ワードのビット、2026-12-22）

- **形**: `source` は `{"kind":"bit","tag":"<ワードのタグ>","bit":n,"activeWhen":true}`。`bit` は任意の 0〜31 の整数（0 が最下位）で、`null`・小数・負は断る。16 ビットのワード 1 つに最大 16 件を割り当てられる。`bit` の無い定義の判定・評価に関わる内容の hash・定義の版の hash・イベントの形は変えない。`bit` が違う定義は評価に関わる内容が違う。
- **型と幅**: 対象は `i16`・`u16`（16 ビット）と `i32`・`u32`（32 ビット）。幅は catalog の型から決め、負の数は 2 の補数のビットで読む。
- **読めないときは評価不能**: 幅を超えるビット（`u16` のビット 16 など）・整数でない値・型の範囲の外の値・対象外の型は型不一致（NaN・無限大は非有限）。「発報していない」にはしない。
- **64 ビットは対象外**: 値は f64 で運ぶので、2^53 を超えると下のビットが正確でない。
- **判定の値はビット**: 判定に使う値は取り出したビットの bool。同じワードのほかのビットが変わっても、その condition の状態とイベントは変わらない。
- **0/1 の扱い**: 有効な定義どうしで、同じタグを `bit` のある定義と無い定義の両方で使う列は、適用の検査で断る（`bit` のある側の各定義に `source.bit` の `conflict`。何も当てない）。混ざると `bit` の無い側は 0/1 の整数を読めず、変えていない警報が黙って評価不能になるため。無効の定義は数えない。判定の側も、`bit` のある定義を持つタグは数のまま渡す（守りの二重化）。
- **スケールなしのタグを使う**: catalog にはスケールの情報が無く、値がスケール済みかを警報サーバーは見分けられない。ビットを使うタグはスケールを設定しない（設定すると、整数になった換算後の値のビットを読んでしまう）。
- **利用側のアプリへの移行の受入条件**:
  - 定義を作る側で、ビットを使うタグにスケールが無いことを照合するか、適用の手順で確認する。
  - 統括 PLC は、局の通信異常の間もその局の警報領域を 0 にせず、前の値を保つ（2026-12-22 オーナー決定）。統括との通信が正常で品質が good なら、0 は通常の復帰として記録されるため。警報サーバーに、設備の状態で評価を止める機能は足さない。この形では、断の間の警報は評価不能と示さず前の状態のまま見え、断の間の変化は戻った時刻の発報・復帰として記録する（「評価不能の間に変わった」の印は付かない）。局の断は別の警報で示す。統括 PLC のプログラムの変更と、断・復旧・PLC の起動し直しを含めた結合試験は、これから行う。

### #1620 で決めたこと（確認の要求 ID、2026-12-22）

[#1620](https://github.com/tyaro/banto-industrial/issues/1620) の 5。ACK の応答を失った利用側が送り直したとき、自分の前の要求で受理されたのか、ほかの人が確認したのかを区別できるようにする。

- **要求 ID**: ACK の本文の最上位に任意の `requestId`（items の全件に共通）。形は `actorId` と同じ 1〜64 バイトの ASCII の印字できる文字（空白を除く）。不正と `null` は 400 で 1 件も当てない。セッションと SCADA のキーの両方で受ける。
- **記録**: `Input::Ack`・`EventKind::Acked` の `request_id` と、migration `0109` の列 `events.request_id`。履歴・追いつき・配信の `change` のイベントに `request_id` を載せる（無ければ `null`。`detail` には指定があるときだけ入る）。
- **冪等キーではない**: 判定は今までどおり (`id`, `occurrence`, `recurrence`) だけ。
- **利用側の ID の作り方**: 新しい要求ごとに、利用側の別・インスタンス・再起動をまたいで重ならない ID（UUID など）を作る。連番は使わない。同じ要求を送り直すときだけ同じ ID を使う。サーバーは一意かどうかを確かめない。
- **一致の扱い**: `request_id` の一致は本人性の証明ではない（SCADA のキーでは `actor`・`actor_terminal` も申告）。一致しない・`acknowledgement` が `null` のときは、自分の要求の結果は不明のまま扱う（受理されたとも、されていないとも決めない）。
- **結果の `acknowledgement`**: 項目ごとに常に欄を出し、送った回（Hub・`id`・`occurrence`・`recurrence` が同じ）を確認したイベントの `event_id`・`seq`・`wall_time_ms`・`kind`（`acked`・`autoAcked`）・`actor`・`actor_source`・`actor_scada_id`・`actor_terminal`・`request_id` を返す。無ければ `null`。`accepted`・`already_acknowledged`・`other_occurrence`・`not_found` で引く（送り直すまでに別の回になった・定義が外れたときも、前の要求の受理が分かる）。`store_error`・`engine_stopped`・`hub_mismatch`・`internal_error` は `null`。
- **`null` の意味**: 確認されていないことの証明ではない（`ackMode` が `none`、古い控え、読みの失敗など）。読みに失敗しても受理は確定済みなので `result` は変えず、標準エラーに記録する。
- **引き方**: 判定の後に部分索引（`events (occurrence, recurrence)`、確認の 2 種類だけ）で読む。判定の task との受け渡しは変えない。
- **見える範囲（2026-12-22 オーナー決定）**: `alarm.ack` だけを持つキー・利用者（`alarm.read` なし）にも、送った回の確認者の名前・端末名・要求 ID が見える。回の `occurrence`（UUID v7）を知っている相手に限られ（定義を外した回・Project の引き継ぎ前の回も対象）、誰の要求で受理されたかを返すのがこの欄の目的なので許す。履歴の一覧は今までどおり `alarm.read` が要る。
- **ヒストリアン**: 取り込む出来事の欄は足さない（`detail` で payload に入る。欄を足すと復元後の同一内容の照合に影響しうる）。

### #1620 で決めたこと（分類キー、2026-12-22）

[#1620](https://github.com/tyaro/banto-industrial/issues/1620) の 2。利用側が工程や設備で警報を絞れるようにする。

- **名前**: 定義の欄は `labels`、絞り込みは `label.<キー>=<値>`。`tags` にしないのは、Hub のタグと紛れるため（2026-12-22 オーナー承認）。
- **形**: 文字列のキーと値のオブジェクト（例 `{"process":"pretreat","equipment":"A-01"}`）。省略と `{}` は同じ。`null`・オブジェクト以外は断る。
  - キー: 英字で始め、英数字・`_`・`-` で 32 文字まで。大文字と小文字は区別する。
  - 値: 1〜64 文字（Unicode のスカラー値で数える）。日本語も使える。制御文字と前後の空白は断る。
  - 1 つの定義に 16 個まで。
- **表示の情報**: 判定には使わない。`labels` だけを変えても回は終わらず、適用の結果の `display_changed` に入る。`labels` の無い定義の版の hash は変わらない。
- **イベントは書いた時点の値**: migration `0110` の列 `events.labels` に、そのとき判定していた定義の値を写す。後から定義を変えても書き換えない。このため、1 つの回の途中で `labels` を変えると、発報と復帰で値が違うことがある。適用で回を終える `ended` は適用の前の値（引き継ぎなら旧い Project の値）。
- **`null` と `{}`**: `{}` は分類キーの無い定義の警報。`null` は、警報でない出来事（未接続・適用など）、定義の表示の情報が無いもの、`0110` より前の行。前の行を今の定義で埋めない。
- **出る場所**: 履歴・追いつき・配信の `change` のイベントの `labels`（`detail` には入れない）と、snapshot・配信の condition の `labels`（今の定義の値）。
- **絞り込み**: 履歴の口と snapshot の口が `label.<キー>=<値>` を受ける。
  - 値は URL デコードの後の完全一致。同じキーを複数書くと OR、別のキーは AND。値にカンマを使えるよう、カンマ区切りにはしない。
  - キーの形が違う・値が空か 64 文字超・条件が合計 64 個超は 400。
  - `labels` が `null` の行と、そのキーの無い行は合わない。それらを引くのは `label_missing`（下の「#1659 で決めたこと」）。
  - snapshot で減るのは `conditions` だけで、`seq`・`version`・`engine`・`applied` は全体のまま。`label.` と `label_missing` 以外の欄は 400（打ち間違いを黙って全件にしないため）。
- **絞り込まない口**: 追いつき（`GET /api/v1/alarms/events`）と配信（WebSocket）。通番の欠けや飛びを見分けるため。
- **索引**: `class` だけ足した（下の「#1659 で決めたこと」）。ほかのキーには無く、既存の絞り込みと同じく通番の逆順に読むので、合う行が少ないと履歴の全部を読む。
- **ヒストリアン（2026-12-22 オーナー決定、長期の履歴にも残す）**: 警報の payload の `labels` に残る（照合の規則は[出来事の置き場の設計 §7.2](../historian/event-store-design.md#72-警報の引き取りh3)）。
  - この変更より前の版のヒストリアンが引き取った分には残らない。後から補わない。
  - **旧い版のヒストリアン（ChronoGazer）に、この版の警報サーバーから引き取らせない。** その分の `labels` は長期に残らない。更新はヒストリアンを先にし、同時の更新と切り戻しでは引き取りを止めておく（手順は[出来事の置き場の設計 §7.2](../historian/event-store-design.md#72-警報の引き取りh3)）。
  - 長期の履歴を `labels` で絞る口と画面は、まだ無い。

### #1659 で決めたこと（種別ごとの表、2026-12-25）

[#1659](https://github.com/tyaro/banto-industrial/issues/1659)。利用側が、警報の一覧を種別（重故障・保守・工程の出来事など）ごとの表に分ける。

- **種別のキー**: `labels` の `class`（A13）。値は利用側が決める。
- **キーが無い行の条件**: 履歴の口と snapshot の口が `label_missing=<キー>` を受ける。
  - そのキーの無い行と、`labels` が `null` の行に合う。`null` には警報でない出来事（未接続・適用など）も入るので、要らなければ `kind` で除く。
  - 同じキーの `label.<キー>=<値>` とは OR、別のキーとは AND。`label.class=A&label_missing=class` は「値が A、またはキーが無い」。
  - 条件の数（合計 64 個まで）に数える。
- **`class` の索引**: migration `0111` の `events_class`（式 `json_extract(labels, '$."class"')`）。値が複数のとき・`label_missing` と組むときは、値ごとに新しい順で件数の上限まで取って合わせる。
  - 計測（合成データ 100 万件・407 MB、開発 PC、OS のキャッシュに載った状態、101 件ずつ、製品の口は通さず SQL だけ）: まれな種別（0.1%）75 ms → 3 ms、最も古い所に 40 件だけの種別 約 0.8 秒 → 2 ms、合う行なし 約 1.1 秒 → 2 ms。索引は 16 MB、作成は約 4 秒。
  - 多い種別を、まれな警報の id や古い期間で絞ると 0.2〜0.5 秒かかる（索引が無いときの 0.3〜0.6 秒より遅くはならない）。
- **snapshot の履歴の位置**: snapshot（配信の最初の通知も）に `history_id` と `history_seq` を足した。`history_seq` は、この snapshot の状態を確定した保存までに振った履歴の最後の通番（1 件も無ければ 0）。Engine の `seq` とは別の番号。
- **履歴と配信のつなぎ方**（利用側の使い方）:
  1. 配信をつないで最初の `snapshot` を受け、その後の `change` の `events` をためておく。
  2. 履歴の口を読む。`history_id` が snapshot と同じことを確かめ、`events[].seq` で重複を除いてつなぐ。違うときはつなぎ直す。履歴の最初のページを snapshot の位置にそろえたい画面は、`before=<history_seq + 1>` から読む（配信の分と重ならない）。
  3. 切断・`resync` の後は、1 からやり直す。
- **抜けない根拠**: 判定の task は、保存 → snapshot の更新 → 配信の順で進める。配信の口は受け手を作ってから snapshot を読む。通番が `history_seq` 以下のイベントは履歴の口から読め（いまは履歴を消す処理が無いので全部。保持〔U11〕を足した後は残っている行だけで、`history_seq` は消しても戻らない）、その後の `change` の `events` の通番は `history_seq` + 1 から欠けずに続く。飛びがあれば欠けなので、つなぎ直す。
- **絞った履歴で通番が飛ぶのは正常**。配信の欠けは絞らない配信の通番で、消した行と履歴の作り直しは追いつきの口の `gap`・`reset` で見分ける。
- **短期の履歴の保持（U11）**: 履歴を消す処理はまだ無い。作るときに、種別ごとに分けるかも決める（工程の出来事が多いと、件数の上限で故障の履歴が早く消えるため）。

### P4c-2 で決めたこと（履歴と古い順の追いつき、2026-12-09）

- **口**: `GET /api/v1/alarms/history`（画面の履歴、新しい順）と `GET /api/v1/alarms/events`（記録計・ヒストリアンの追いつき、古い順）。どちらも `alarm.read`（`auth::protect`。API キーかログインのセッション）。`limit` はどちらも既定 100・最大 1000（0・上限超えは 400。切り詰めない）。
- **履歴の口のクエリ**: `from`・`to`（UNIX エポックのミリ秒。壁時計の時刻 `wall_time_ms` が `from` 以上 `to` 未満、`from > to` は 400）・`kind`（種類の名前をカンマで区切る。`events.kind` と同じ `occurred`・`reoccurred`・`returned`・`acked`・`autoAcked`・`unavailableStarted`・`unavailableEnded`・`engineUnavailableStarted`・`engineUnavailableEnded`・`ended`。知らない名前は 400。`autoAcked` は Codex の指摘で足した〔2026-12-09〕。許す名前の一覧 `store::EVENT_KINDS` が `banto_alarm::EventKind` の全種類と一致することは単体試験 `event_kinds_match_every_engine_event_kind` が確かめる〔種類を足すと網羅の match でコンパイルが落ちる〕。P5a で警報サーバーが書く種類 `definitionsApplied` を足した〔`store::HOST_EVENT_KINDS`。試験は Engine の種類と警報サーバーの種類の和と比べる〕）・`alarm`（警報の id）・`project`（イベントが属する Project の id。P5b で足した。所属なし・不明〔NULL〕の行は合わない。警報の id は Project の中でだけ一意なので、引き継ぎをまたぐ警報ごとの履歴は `alarm` と `project` で絞る）・`label.<キー>`（分類キー。§6「#1620 で決めたこと（分類キー）」）・`before`（この通番より古いもの）・`limit`。知らない欄は 400（綴りの誤りで絞り込みが黙って外れないため）。並びは通番の降順（確定の順。壁時計の時刻は後戻りしうるので並びに使わない）。
- **履歴の口の応答**: `{"history_id", "events": [...], "next_before": <通番> | null}`。`next_before` は絞り込みに合うもっと古いイベントがあるときだけ付き、そのまま `before` に渡す。
- **イベントの欄**（両方の口で同じ）: `events` の表の列の全部（`seq`・`event_id`・`wall_time_ms`・`observed_time_ms`・`source`・`hub_id`・`kind`・`alarm_id`・`occurrence`・`recurrence`・`value`〔JSON の値〕・`quality`・`actor`・`actor_account_id`〔I3 では NULL〕・`actor_account_uid`〔証明の `sub`。`0104`。長期の集約で操作者を同定する鍵〕・（#1527 の `0108` で `actor_source`・`actor_scada_id`・`actor_terminal`・`actor_api_key_id`・`actor_api_key_label` を追加。§6「#1527 で決めたこと」）・`project_id`・`project_revision`〔そのイベントが属する Project と、判定していた定義の revision。P5b の `0107`。`null` は所属なしか不明。§6「P5b で決めたこと」〕・`labels`〔書いた時点の分類キー。`0110`〕・`detail`〔`EventKind` の JSON〕）。ヒストリアンが取り込むのに足りるように、P4b の配信の `events` より `source`・`hub_id` が多い。
- **追いつきの口**: `after=<履歴の id>:<通番>`（無ければ今の履歴の最初から）と `limit`。応答は `{"history_id", "reset", "reset_reason", "gap", "events", "next", "more"}`。`events` は通番の昇順、`next` は次の `after`（返した最後の通番。返すものが無ければ欠けの終わりか渡した通番のまま）、`more` はすぐ次を読んでよいか。取り手はイベントの保存と `next` の保存を 1 つのトランザクションで確定する（§7.3 の a′ の契約）。形の違う `after`（`:` が無い・履歴の id が空・通番が 0 以上の整数でない）は 400。
- **欠けの判定**（`gap: {"from", "to"}`、両端を含む）: `events.seq` は `AUTOINCREMENT` で、書くのは判定の保存（`store::write_transition`）だけ、失敗はトランザクションごと戻る（`sqlite_sequence` も戻る）ので、振った番号は 1 から `sqlite_sequence` の値（今までに振った最大。行が無ければ 0）まで欠けずに並ぶ。だから「渡した通番 + 1」から「今ある次の行の通番 − 1」（次の行が無ければ振った最大）までが空いていればそれは消した番号で、`gap` にする。空の表・最初からの取得（振った最大が 0、または渡した通番の次の行がある）では出ない。消すときの目印の表は足さない（migration 不要。保持の処理を足しても判定は変わらない）。返す行の途中で通番が飛んだら（真ん中を消した）そこで止め（`more: true`）、次の呼び出しの先頭で `gap` として返す（1 つの応答の欠けは先頭の 1 つだけ）。行と振った最大は 1 つの読みのトランザクション（WAL のスナップショット）で読み、読んでいる間に足されたイベントを欠けと見誤らない。
- **作り直し**（`reset: true`）: `after` の履歴の id が今の履歴の id と違う（`reset_reason: "history_changed"`。DB の作り直し・置き換え）か、同じ履歴の id でまだ振っていない通番（`"cursor_ahead"`。DB を古い控えに戻したなど。そのまま続けると同じ通番に別のイベントが来るため）。このときイベントは**今の履歴の最初から**返す（空で返して取り直させる形より往復が 1 つ少ない）。`next` は今の履歴の id で付き、今の履歴で既に消えた先頭は `gap` に出る。取り手は前の履歴の取り込みを閉じて（その先を欠けとして記録し）、新しい履歴として続ける。`gap`（同じ履歴の中の連続の切れ目）と `reset`（履歴そのものの切れ目）は別の欄なので、取り手は区別できる。
- **末尾の欠けも `more` で示す**（2026-12-09 オーナー・Codex のレビュー）: `more` は「返した最後の通番（返すものが無ければ欠けの終わりか渡した通番）が、同じ読みの時点の振った最大に届いていない」とき `true`。振った最大 5 で残りが 1〜3 なら、最初のページは `events: 1〜3, next: H:3, more: true`、次のページが `gap: 4〜5, more: false`。上限・途中の欠けで止めたときもこの規則で `true` になる。取り手は `more` に従うだけで、先頭・途中・末尾の欠けを全部受け取れる。
- **履歴の口の SQL は渡された絞り込みだけを書く**（2026-12-09 Codex のレビュー）: `?n IS NULL OR seq < ?n` の形では SQLite が続きのカーソルを integer primary key の範囲検索に使えず表を全部なめる（`SCAN events`）。渡された欄だけを `WHERE` に並べ（値は全部バインド）、`before` は `seq < ?` を直接書く。`EXPLAIN QUERY PLAN` で `events USING INTEGER PRIMARY KEY (rowid<?)` になることを試験で確かめる（`store::tests::the_history_cursor_uses_the_primary_key_range`）。
- **復元は `restore` で、履歴の id を新しくする**（2026-12-09 オーナーのレビュー）: 同じ履歴 H の通番 80 の時点のバックアップを戻し、取り手は H:100 のまま、新しい履歴が 105 まで進むと、H:100 は「同じ履歴の振った範囲の中」に見え、101〜105 だけが返って戻した後に振り直した 81〜100 が `reset` も `gap` も無く抜ける。だから、ふつうの再起動では履歴の id を保ち、**サポートする復元の手順では配信を再開する前に履歴の id を新しくする**。取り手は `history_changed` を受けて新しい履歴の最初から取り、旧い履歴の取り込みは上書きせず、共通の部分（バックアップの時点まで）はイベントの id で重複を除く。
  - **手順**: `banto-alarm-server restore --from <バックアップのファイル> [--data-dir …] [--config …]`（`core::restore`）。データのフォルダの排他（二重起動の拒否と同じ `banto-instance-lock`）を取り、動いている間は断る。入れ替えは banto の `BackupService`（Hub・ChronoGazer と同じ予約と適用、ADR-0034 §9）をそのまま使う: ① 渡されたファイルを予約（整合性・必須の表・migration の履歴を確かめる。基準を `0101_alarm_init` にするので警報の表の無い DB は断る）→ ② **予約したファイル（今の DB ではない）の履歴の id を新しい UUID に付け替える** → ③ 適用（もう一度確かめ、今の DB を `backups/alarm-server.db/pre-restore-*` に写し、`-wal`・`-shm` を消して予約を rename）→ ④ 開いて migration を当て、履歴の id を確かめ、監査に `restore_applied` を残す。
  - **途中で失敗したとき**: 付け替えは入れ替えより前に予約の写しに対して行うので、「バックアップの中身と古い履歴の id」の組み合わせが DB の名前に置かれることはない。入れ替えの前に止まれば今の DB はそのまま（予約は取り消す。残っても警報サーバーの起動は予約を適用せず、次の `restore` が上書きする）。
  - 復元しても Hub の利用者は変わらない。警報側の参加資格は DB のバックアップに含めない。
  - **DB のファイルを手でコピーして戻すのはサポートしない**: 履歴の id が変わらないので、`cursor_ahead`（取り手のカーソルが振った最大より先）で一部しか検知できず、黙って欠けうる。
  - 受入: `tests/history.rs` の `a_restore_renews_the_history_id_so_the_catch_up_resets_instead_of_skipping`（オーナーの手順どおり 80 → 100 → restore → 105 で `history_changed`・新しい履歴の 1 から、ふつうの再起動は同じ id で続く、81〜100 は旧い履歴と別のイベントの id、1〜80 は同じ id）・`a_restore_is_refused_while_running_and_for_a_file_that_is_not_an_alarm_db`、host の `tests/exe.rs` の `restore_replaces_the_db_and_renews_the_history_id_each_time`・`restore_without_from_exits_with_2`。
- **保持（古いイベントを消す処理）は作っていない**: 期限・件数の上限は U11 で未決。欠けの判定と試験だけ先に作った（試験は DB の行を直接消して欠けを作る）。消す処理を足す段で、消し方（古い通番から消す）と上の判定がそのまま合うことを確かめる。分類キーは長期の履歴にも残す（§6「#1620 で決めたこと（分類キー）」、2026-12-22 オーナー決定）。
- **受入**（`tests/history.rs`）: 履歴が新しい順・種類（複数）・警報の id・期間で絞れ、`limit=2` でカーソルをたどると欠けも重なりも無い・上限ちょうどは受け 0・上限超え・知らない種類・知らない欄・負の `before`・`from > to` は 400、追いつきが古い順で `limit=3` でたどれ、全部取った後は空でカーソルのまま・ふつうの再起動の後も同じ履歴の id で再起動で増えた分だけ続く、空の表・最初からでは `gap` が出ず、先頭・途中・全部を消すと `gap` の範囲が正しく途中の欠けで止まる・`limit` で切れたのは欠けでない、別の履歴の id は `history_changed`・振っていない通番は `cursor_ahead` で今の履歴の最初から（先頭が消えていれば `gap` も）、認証なし 401・`alarm.read` の無い利用者（管理者も）403・API キーとセッションで読める、形の違う `after`・`limit` は 400、先頭・途中・末尾の欠けを `more` に従うループで全部受け取れる（`limit` 1・2・3・1000）、ACK のイベントに `actor_account_id`・`actor_account_uid` が出る、`kind=autoAcked`・`kind=acked,autoAcked` で自動の確認を絞れる（`the_history_filters_auto_acked_events_by_kind`）。

### P5a で決めたこと（定義の適用の口、2026-12-09）

- **口**: `GET /api/v1/definitions/{hubId}`（`alarm.read`。API キーでもよい）が今の適用済みの版と定義の列を `ETag` つきで返す（未適用なら 404 `not_applied`）。`PUT /api/v1/definitions/{hubId}`（`alarm.define`）が適用。`{hubId}` は設定の `hub_id` と同じときだけ受け、違えば・`hub_id` が無ければ 404 `unknown_hub`（この警報サーバーにその設備の定義の置き場が無い）。
- **API キーは断る**（PUT はセッションだけ、キーは 403）。適用者の利用者名と証明の `sub` をイベントと適用済みの写しに残す。数値の `actor_account_id`・`applied_by_account_id` は NULL。
- **本文**: `{"project_id", "revision", "hash", "definitions": [...]}`。包みの欄は警報サーバーの API に合わせて snake_case、`definitions` の各要素は temp-scada の Project の警報の定義（`AlarmDefinition`）そのまま。知らない欄は 400。`revision` は 0〜2^53−1、`project_id` は 1〜200 文字、定義は 4,096 件まで（利用側のアプリの見積もり 1,000〜4,000 件と通信異常の最大 32 件が収まる値。2026-12-23 オーナー決定、#1620）。本文は 8 MiB まで（`PUT` と引き継ぎの口。axum の既定の 2 MB では、文言の長い定義が件数の上限の前に断られるため。超えれば 400）。件数と本文が内側でも、当てた後の snapshot が配信の 1 通の上限（15 MiB）を超えうる定義は、`PUT` も引き継ぎも **400**（`delivery_too_large`、`estimated_bytes`・`limit_bytes`）で断り、何も適用しない（2026-12-23、#1620）。大きさは、判定する定義ごとに状態の欄を全部いちばん長くした condition を実際に直列化して見積もる。
- **定義の件数の計測（2026-12-23、#1620）**: `core/tests/scale.rs`（release、偽の Hub の購読、u16 のワード 1 つに 16 定義。Core Ultra 7 155H の開発機、各 3 回の中央値）。確定のたびに全件の snapshot を作り直していたのを、変わった condition の差し替えにし、起動の復元では全部戻してから 1 回だけ作るようにした。16,384 件は参考（上限を一時的に外した値）。直す前は手動 ACK、直した後は自動 ACK（`autoOnReturn`）の定義で測った。16,384 件の直す前は 1 回だけの値。

  | 項目                       | 1,000 件（前 → 後） | 4,000 件（前 → 後） | 16,384 件（前 → 後） |
  | -------------------------- | ------------------- | ------------------- | -------------------- |
  | 1 点の変化が受け手に届く   | 3 → 2 ms            | 6 → 2 ms            | 14 → 4 ms            |
  | 全件の一斉発報             | 0.15 → 0.15 秒      | 1.1 → 0.42 秒       | 14.7 → 2.4 秒        |
  | Hub の再接続後の判定し直し | 0.04 → 0.01 秒      | 0.57 → 0.10 秒      | 13.6 → 1.5 秒        |
  | 全件発報中の起動し直し     | 0.43 → 0.05 秒      | 7.9 → 0.22 秒       | 208 → 3.1 秒         |

  どの件数でも配信の `resync` は 0。実際の Hub の受信、画面の処理、現場の機械での速さは含まない。適用の `change` は 16,384 件では約 16.6 MB で、配信の 1 通の上限（15 MiB。上の「配信の 1 通の大きさ」）を超えるので送らず `resync` になる。4,096 件より上げるときは、この上限と snapshot の大きさ、本文の上限を合わせて見直す。

- **欄の名前は temp-scada に揃えた**（§4.3 の項目との対応）: 警報の id＝`id`、タグ＝`source.tag`、発報極性＝`source.activeWhen`（真偽値）、文言＝`message`（無ければ `name`。temp-scada の host と同じ）、優先度＝`severity`（`high`・`medium`・`low`）、遅延＝`onDelayMs`・`offDelayMs`（無ければ 0、上限 600000）、ACK の種類＝`ackMode`（無ければ `manual`）。ほかに `name`（必須）・`enabled`（必須。`false` は判定しないが写しには残す）・`source.kind`（`bit`）。snapshot・配信の condition の表示の情報も `name`・`message`・`severity` にした（P4b の仮の `priority` は取り下げ）。
- **上下限（`source.kind = "threshold"`）は今は断る**（`unsupported`）: 状態機械は持つが、temp-scada の上下限は 1 つの定義が限界ごとに複数の condition（`<id>:hh` など）に分かれ、限界ごとに文言・優先度を持つので、受入の範囲（U6=a）に入れる段で展開の規則と試験を足す。
- **hash（U8=a）**: `definitions`（JSON の配列そのもの）を RFC 8785（JSON Canonicalization Scheme）と同じ規則で正規化した UTF-8 のバイト列の SHA-256 を、小文字の 16 進 64 桁にしたもの。規則: 空白を入れない／配列の並びはそのまま（並べ替えると hash は変わる）／オブジェクトの鍵は UTF-16 の符号単位の順（ASCII の鍵ならバイトの順）／文字列は `"`・`\`・制御文字だけを逃がし（`\b`・`\f`・`\n`・`\r`・`\t`、ほかの U+0000〜U+001F は小文字の `\u00xx`）、`/` や日本語はそのまま／数は ECMAScript の `Number.prototype.toString`（`JSON.stringify` と同じ。`1.0` は `1`、`-0` は `0`、1e21 以上と 1e-6 未満だけ指数で `1e+21`・`1e-7`）で、±(2^53−1) を超える整数は断る。JavaScript では鍵を並べ替えて `JSON.stringify` すれば同じ列になる。見本: `[{"enabled":true,"id":"a1","name":"炉","onDelayMs":1000,"severity":"high","source":{"activeWhen":true,"kind":"bit","tag":"T1"}}]` の hash は `a49738f4fe953633a60d2ecf783e51a32b582c9897398070a71e9e2ae9affef7`（`definitions::tests`）。警報サーバーが計算し直し、本文の `hash` と違えば 400 `hash_mismatch`（計算した値を `computed` に返す）。適用済みの写しの本文は正規化した形で保存する。
- **版の前提**: `ETag` は**適用の世代**から作る強い entity tag（`"<履歴の id>-<適用の世代>-<hash の先頭 16 桁>"`）。適用の世代は `applied_definitions.apply_generation`（migration `0106`）で、写しが変わる適用のたびに 1 増え、同じ版を送り直した `unchanged` では変わらない。`GET`・`PUT` の本文の版にも `apply_generation` を出す。hash だけの `ETag` では、同じ定義で revision だけ進めた適用を挟んでも古い `ETag` が通り、前の版の内容に戻すと古い `ETag` がまた通るため（2026-12-09、PR #1490 のオーナーのレビュー）。内容の照合は本文の `hash` のまま。適用の世代は DB の中の数なので、DB の復元（`restore`）の後に同じ番号が別の適用に再び振られうる。そのため `ETag` の頭に今の履歴の id（`history.history_id`）を付ける。復元で履歴の id が新しくなるので `ETag` も変わり、復元の前に見た `ETag` の `If-Match` は通らない（ふつうの再起動では履歴の id は変わらず `ETag` も変わらない）。`PUT` は `If-Match: <今の ETag>`、最初の適用だけ `If-None-Match: *` を要する。どちらも無ければ 428 `precondition_required`、合わなければ 412 `precondition_failed`（今の `ETag` を `current_etag` に）。`If-Match: *` は 400（今の版を確かめずに上書きできるため）。版の前提の確かめは判定の task の中で行う（同時の 2 つの適用で後のものが前のものを黙って上書きしない）。
- **結果**: 200 は受理（`unchanged: false`）か同じ版（同じ Project・revision・hash。何も書かず `unchanged: true`）で、本文は版（`applied`）と `added`・`changed`・`removed`・`display_changed`・`ended`（回を終えた警報）、`ETag` は適用後の版。400 は形の誤り（`bad_request`）・`hash_mismatch`・検査の誤り（`invalid_definitions`。`problems` に `index`・`id`・`field`〔`source.tag` など〕・`code`〔`missing`・`invalid_type`・`empty`・`too_long`・`duplicate`・`unknown_field`・`invalid_value`・`out_of_range`・`unsupported`・`not_object`・`conflict`〕・`message` の列。1 つでもあれば何も当てない）。409 は別の Project（`other_project`、`current_project_id`。差し替えは P5b の引き継ぎの口）と、同じ revision で別の hash（`revision_reused`）。503 は保存できない（`store_error`）・判定の task が止まっている（`engine_stopped`）。誤りの本文は `{"kind", "message", …}`。順は 404 → 428 → 本文の形 → hash → 検査 → Project → 版の前提 → 同じ版。
- **適用は 1 トランザクション**: 判定の task が、ほかの入力と同じ順に当てる（入力の口に「定義の適用」を足した）。Engine の写しの上で、評価に関わる内容（タグ・発報極性・遅延・ACK の種類＝`ConditionSpec::evaluation_key`）が変わった・`enabled: false` にした condition を `definitionChanged`、列から消えた condition を `definitionDeleted` で終え（`Input::EndCondition`）、`Engine::replace_definitions` で置き換える。適用済みの写し（upsert）・最後の状態（終えた condition と定義に無い古い行は消し、足した・始め直した condition は初期の状態）・終えた回の `ended`・適用のイベント `definitionsApplied`（`detail` に版・前の版・`added`・`changed`・`removed`・`displayChanged`。`ended` の後に書く）を 1 つのトランザクションで書き、**書けたときだけ** Engine を差し替える。書けなければ Engine・適用中の版・表示の情報は前のまま（P3a の規則と同じ。503 を返し、status の `store_error` に出す）。保存に失敗して持っている通信の状態の境目があれば先に当て、当てられなければ適用しない（ACK と同じ）。
- **condition を終える規則（U9=a で実装。オーナーの確認待ち）**: 名前・文言・優先度だけの変更では回を終えない（表示だけ更新し、snapshot・配信に出る）。タグ・発報極性・遅延・ACK の種類の変更・無効化・削除は終える。`ended` のイベントは、終える時点（満了済みの待ちを確定した後）の condition が発報中か未確認のときだけ書き（`unacked` で未確認だったかが分かる。復帰して確認も済んだ警報は最後の回の識別子が残っていても書かない）、正常の condition の終わりは書かない。始め直した condition は初期値待ちから。
- **配信**: 1 つの適用は Engine の変更の連番をちょうど 1 進め、`change` を 1 つ送る（`conditions` は適用の前後の全 condition、`removed` は消えた condition、`events` は `ended` と `definitionsApplied`、`applied` に新しい版。適用でない `change` には `applied` の欄を出さない）。snapshot の `applied` も新しい版になる。
- **購読の差し替え（購読の世代、2026-12-09 PR #1490 のオーナーのレビュー）**: 判定の task は**購読の世代**（単調な数、起動のときは 0）を持ち、Hub の購読から来る値と通信の状態（`AlarmInput::Value`・`AlarmInput::Connection`）には送った購読の世代を付ける。**参照するタグの集まりを変える適用を確定する step で世代を切り替える**: 適用の Engine の写しの上で未接続（`disconnected`）を当て（前の購読の値で始まった待ちはここで消える。境目のイベントは適用と同じトランザクションで書き、適用のイベントの `detail` に `"resubscribed": true`）、書けたら世代を 1 進め、保存できずに持っていた値・通信の状態の境目を捨てる。判定の task は**今の世代と違う値・通信の状態を捨てる**（ログは書かない）。watch には（世代, 定義）を出し、Hub の購読の見張りは世代が変わったら前の橋と購読を閉じ、新しいタグで tagclient の購読と新しい世代の橋を作る（tagclient に購読するタグを差し替える口が無いため。作り直した橋は `hub_id` の照合から始めるので、照合と照合し直し〔`reconciling`〕の規則は新しいタグにもそのまま効く。作り直しの間は未接続になり、Engine 単位の評価不能の始まりと終わりが 1 組残る）。前の橋は別の task で、閉じ終えるまでに `Live` や値を送りうるが、前の世代なので新しい定義には届かず、判定は新しい購読の照合済みの初期値（新しい世代の `Live` と今の値）からだけ始まる。確定から見張りが動くまでの間も同じ（前の直し〔見張りが閉じる前後に未接続を当てる〕は別の task から送るので、その間に前の購読の値・`Live` を受け付ける区間が残った。世代の仕組みで要らなくなったので外した）。見張りは起動のときに最初の購読を作った世代を受け取り、動き出す前に適用が処理されて世代が進んでいれば最初に作り直す（PR #1490 の Codex の指摘。起動のときに未適用でも、すぐ後の適用で購読ができる）。**タグが同じ適用では世代を変えず**、今の橋が今の値を同じ世代で全部入れ直す（始め直した condition は、値が変わらないかぎり tagclient が値を配らないため）。保存できずに持っている値もそのまま入れ直す。足した・始め直した condition のタグは照合し直しの対象に入れる。参照するタグが無くなったら購読しない。
- **適用の `step` が確定する他の待ちの後始末（2026-12-09 PR #1490 のレビュー）**: `Engine::step` はどの入力でも先に Engine 全体の満了した待ちを確定するので、適用の `EndCondition`・未接続の `step` も、終える condition 以外の満了した遅延（発生・復帰・自動の ACK）を確定する。そのイベントは適用と同じトランザクションで保存し（印も付く）、`ended` を書くかは終える condition 自身のイベントだけで決める。確定の後の後始末（書けた最後の状態を覚える・保存の異常を消す・評価不能が明けたら印と照合し直しの対象を作り直す・「評価不能の間に変わった」の印を評価不能か待ちが残る condition だけに絞る）は、ふつうの入力と**同じ関数**を通す（タグの集まりが変わらない適用でも、待ちが確定した condition の印を外す）。適用に固有なのは定義の差し替え・終えた condition の印を外す・購読の世代・`ended` の判定だけ。
- **起動**: `hub_id` があれば `applied_definitions` のその `hub_id` の行から定義を読み（無ければ未適用）、未適用でも判定の task を動かして適用を待つ。未適用なら起動の直後の未接続のイベントは書かない（判定するものが無いため）。定義のある起動は今までどおり未接続から。`hub_id` が無い・違う設定では、ほかの `hub_id` の写しを使わない（未適用）。未適用の間の ACK は `engine_stopped`。
- **仮の定義のファイルの撤去**: 起動のときに読んでいたデータのフォルダの仮のファイルと、それに結んだ起動の誤り（定義があるのに `hub_id` が無い）を消した。試験は口から適用するか、止めた状態で DB に写しを書く `definitions::seed`（試験と手元の確かめ用。イベントは書かない）で用意する。
- **受入**（`tests/definitions.rs`）: 最初の適用（`If-None-Match: *`）・428・412・同じ版は何もしない・同じ revision で別の hash の 409・hash の照合の 400・検査の誤りの列・別の Project の 409・API キーと `alarm.define` の無い利用者の 403・再起動の後も同じ定義と回で判定が続く・発報極性の変更で発報中・未確認の回が終わり `ended`（`definitionChanged`、未確認）を書く・削除で `definitionDeleted`・文言・名前・優先度だけの変更では回が続き snapshot の表示が変わる・保存に失敗したら Engine も版も変わらず、書けるようになれば同じ要求が通る・タグを足したら購読を作り直して新しい警報を判定し、タグが同じ変更は作り直さず今の値で判定し直す・作り直しでは古い購読を閉じる前に Engine が未接続になって遅延中の待ちが消え、新しい購読の照合が済むまで発報しない（`rebuilding_the_subscription_first_makes_the_engine_disconnected_and_drops_the_old_delay`）・前の購読を閉じ終えられない間に前の橋が送る `Live` と発報する値を断り、既にあるタグに足した警報は新しい購読の照合済みの初期値から発報する（`the_old_subscription_cannot_feed_the_new_definitions_while_it_closes`）・見張りが動く前に処理した適用でも購読を作る（`an_apply_handled_before_the_supervisor_starts_still_builds_the_subscription`）・同じ定義で revision だけ進めた後の古い `ETag` は 412、前の版の内容に戻しても `ETag` は前のどれとも違う（`the_first_apply_needs_if_none_match_and_later_ones_the_current_etag`）・復元の後に適用の世代が同じ番号に戻っても `ETag` は変わり復元の前の `If-Match` は 412、ふつうの再起動では変わらない（`a_restore_changes_the_etag_even_when_the_apply_generation_is_reused`、`the_applied_definitions_are_judged_again_after_a_restart`）。単体の試験は hash の正規化（鍵の順・数の表記が違っても同じ hash、JavaScript と同じ数と文字列の形、見本の値）と検査の誤りの列（`definitions::tests`）、`EVENT_KINDS` の網羅（`definitionsApplied` を含む）。

### P5b で決めたこと（別の Project への引き継ぎ、2026-12-09）

§5 の「1 設備 1 Project」の差し替えを、権限つき・監査つきの明示の操作として足した。推奨の形で実装し、PR でオーナーに確かめる。

- **口**: `POST /api/v1/definitions/{hubId}/takeover`（`alarm.define`、ログインのセッションだけ。API キーは 403。`PUT` と同じ守り方で、押した人はセッションのアカウントからだけ取る）。本文は `PUT` の本文に**引き継ぐ元の `from_project_id`**（今の適用の Project の id）を足した `{"from_project_id", "project_id", "revision", "hash", "definitions"}`（知らない欄・欠けた欄は 400）。版の前提は `If-Match: <今の ETag>` だけ（無ければ 428、合わなければ 412、`If-None-Match: *` は 400）。本文の形・hash の照合（`hash_mismatch`）・定義の検査（`invalid_definitions`）は `PUT` と同じ関数。
- **断り方**（判定の task の中で、この順）: 未適用なら 409 `not_applied`（引き継ぐものが無い。最初は `PUT`）、`from_project_id` が今の Project と違えば 409 `from_project_mismatch`（`current_project_id`）、新しい `project_id` が今と同じなら 400 `same_project`（引き継ぎではない。版を進めるのは `PUT`）、その後に版の前提（412）。`unchanged`・`revision_reused` は無い（Project が変わるので revision は比べない。新しい Project の revision はどの値からでもよい）。結果の本文と `ETag` は `PUT` と同じ形（`removed` は前の Project の全警報、`added` は新しい Project の全警報、`changed`・`display_changed` は空）。適用の世代は続きの番号で 1 進む。
- **効果**: 別の Project の警報の id は同じ id でも別物とみなし、**今の condition を全部終える**。終わりの理由は `crates/banto-alarm` の `EndReason` に足した **`projectReplaced`**（`definitionDeleted` を使い回すと、同じ id が新しい Project にあるときに履歴から「定義を消した」と読めて紛らわしいため）。`ended` は P5a と同じ規則（終える時点で発報中か未確認の回だけ書く、`unacked` つき）。終えた condition は Engine の写しから外れるので、新しい Project の定義は同じ id・同じ評価の内容でも**全部初期値待ちから**始まる。
- **購読の世代**: 参照するタグの集まりが同じでも**必ず進める**（別の現場の定義なので、前の購読の値を新しい定義に渡さない）。P5a の作り直しと同じく、写しの上で未接続を当て（境目のイベントも同じトランザクション）、書けたら世代を 1 進め、保存できずに持っていた値・通信の状態の境目を捨てる。前の世代の値・`Live` は断る。Hub の購読の見張りは世代の変化で購読を作り直し、新しい購読の照合済みの初期値から判定する。
- **1 トランザクション**: 適用済みの写しの置き換え（project_id・revision・hash・本文・適用した人、適用の世代 +1）・最後の状態（前の行は消し、新しい condition は初期の状態）・`ended`・**引き継ぎのイベント `projectTakenOver`**（`actor`・`actor_account_id`・`actor_account_uid`、`detail` は `definitionsApplied` と同じ形で `previous` に前の Project の id・revision・hash、上の欄に新しいもの、`resubscribed: true`）を書く（P5a の `write_apply` にイベントの種類を渡す）。`EVENT_KINDS` と網羅の試験に足した。保存に失敗したら Engine・版・購読の世代・表示の情報は前のまま（503 `store_error`）。確定の後の後始末は P5a の共通の関数（`after_commit` など）をそのまま通し、配信の `change` も 1 つ（`applied` に新しい版）。
- **履歴の id は変えない**（同じ警報サーバーの履歴の続き。追いつきのカーソルもそのまま続く）。
- **イベントの所属**（PR #1491 のオーナーのレビュー、2026-12-09）: 同じ警報の id を引き継ぐと、`projectTakenOver` は `alarm_id` が無いので、警報の id・期間で絞った履歴やページングでは境目が返らず、前後の Project の発報が同じ履歴に混ざる。そこで**各イベントに、そのイベントが属する Project を持たせる**（`events.project_id` TEXT・`events.project_revision` INTEGER、migration `0107_event_project.sql`。どちらも NULL 可）。取り手は `(project_id, alarm_id)` で警報を区別する（境目のイベントが無くても、各イベントだけで判定できる）。
  - **所属の決め方**: ふつうの入力の遷移・ACK・自動の ACK・Hub の接続のイベントは、書く時点で適用されている版（未適用なら NULL）。適用（`definitionsApplied`）と引き継ぎ（`projectTakenOver`）のイベントは新しい版（`detail.previous` に前の版）。適用・引き継ぎで同じトランザクションに書くイベントのうち、**回を終える `step` のイベント**（`ended` と、その `step` が同時に確定した他の condition の満了した待ちのイベント）は適用の前の状態の中で起きたので**前の版**（引き継ぎなら旧い Project、ふつうの適用なら前の revision）。**購読の世代を切り替える未接続のイベント**は新しい購読の世代の始まり（この後の `engineUnavailableEnded` も新しい版で書かれ、始まりと終わりの所属がそろう）なので**新しい版**。満了した待ちの確定は適用の前に旧い版で済ませる（回を終える `step` の前に満了だけを確定する `step` を 1 回当て、そのイベントを前の版に入れる。終える警報が無い適用でも、購読の切り替えの `step` が満了を確定して新しい版に混ざらない）。最初の適用（未適用 → A）の未接続も A。
  - **`project_revision`**: そのイベントが起きたときに判定していた定義の revision。同じ Project の中では警報の id は revision をまたいで同じ警報なので区別の鍵ではないが、保持の削除（U11）で適用のイベントが消えた後も、どの版の定義で判定したかを各イベントだけで分かるよう一緒に持つ。
  - **この列を足す前の行は NULL のまま＝所属不明**。今の Project で埋めない（引き継ぎの前のイベントを今の Project のものと見誤らないため）。口でも `null` を返し、取り手は今の Project とみなしてはいけない。
  - **口**: 履歴の口（`GET /api/v1/alarms/history`）・追いつきの口（`GET /api/v1/alarms/events`）の各イベントと、P4b の配信の `change` の `events` の各イベントに `project_id`・`project_revision`（`null` あり）を付ける。履歴の口に絞り込み `project`（Project の id。NULL の行は合わない）を足した。
- **受入**（`tests/definitions.rs`）: 同じ定義・同じタグのまま別の Project として引き継いでも前の回が全部終わって `ended`（`projectReplaced`・未確認）を書き、全部初期値待ちから始まり、購読の世代が進んで前の世代の `Live` と値を断り、新しい世代の値で新しい回が始まる・履歴の id は変わらない・引き継ぎの後は新しい Project の `PUT` が通り前の Project の `PUT` は `other_project`・イベントに押した人と前後の版・再起動の後も新しい Project の定義と回で判定が続く（`a_takeover_ends_every_round_and_judges_the_new_project_from_initial_values`）。未適用の 409・API キーと権限の無い利用者の 403・428・`If-None-Match: *` の 400・412・`from_project_mismatch`・`same_project`・hash と検査と本文の形の 400 で何も変わらない（`a_takeover_is_refused_unless_it_names_the_current_project_and_etag`）。保存に失敗したら Engine・版・購読の世代が前のままで、書けるようになれば同じ要求が通る（`nothing_changes_when_the_takeover_cannot_be_saved`）。

### P6a で決めたこと（このリポジトリの一巡の試験、2026-12-09）

- **形**: `apps/banto-alarm-server/core/tests/e2e_plc_sim.rs`。模擬 PLC（`banto-plc-sim` の SLMP、ループバック・ポート 0）→ 本物の Hub（`banto_hub_core::rest::api_router` をプロセス内に立てる。立て方は `tests/hub_integration.rs` と `tests/common/` で共有。組み込みのドライバ・収集グループ 100ms・ビットのタグ 1 つ・製品と同じ `CollectionController` で収集を始める）→ 警報サーバー（本物の Hub に `banto-tagclient` でつなぐ）→ 試験の取り手（temp-scada の通常 Runtime の代わり）。取り手は公開の口だけを使う: 定義は `PUT /api/v1/definitions/{hubId}`（`alarm.define` のセッション）で 1 点、読みは `alarm.read` の API キーで WebSocket の配信（同じ世代・session で連番がちょうど 1 つずつ進むことを確かめる）・履歴・追いつき、ACK は `alarm.ack` のセッション。
- **PLC の値の置き方**: 筋書き（周期 100 秒・起点 0。ビット 1 つの出来事 2 つと `faults` の `hang` 1 つ）を一時のフォルダに書き、試験が**時刻を選んで `Runtime::tick(t)` を呼ぶ**（実時間の `serve_until_ctrl_c` は使わない）。同じ時刻からは同じ値になるので、ビットの立ち下がりと答えない区間を試験が決められ、実時間の周期に結果を頼らない。待ちはどれも上限つき（15 秒）で、固定の sleep を並べない。
- **受入の 4 本**（各 1 本・1 回の目安 1〜2 秒。4 本で約 2.3 秒）: a 発報（`change` と snapshot）→ 復帰 → 見ている回の ACK → 確認済み、履歴に発報・復帰・ACK が順に残る。b PLC が答えなくなる（`hang`）→ condition 単位の評価不能（Hub の品質が good でなくなる。手元では `stale`）、答えない間にビットが立っても発報しない、答えるようになったら最初の good の値で判定し直して発報し、続けて復帰も判定する。c 取り手が配信を閉じている間の発報・復帰を警報サーバーが判定して履歴に残し、つなぎ直した取り手が snapshot と追いつきの口（閉じる前のカーソル）で欠け・作り直し無しに受ける。d 警報サーバーの再起動の後も同じ未確認の回が残り（世代が 1 上がる）、その回を ACK でき、履歴が続く。
- **CI**: 4 本とも `#[ignore]` にせず CI に残す（1 本の時間は Hub の結合の試験 1 本と同じ程度。§10 の注「Hub の結合の試験は最小に」は、本数を受入の項目ごとの 4 本に留めることで守る）。依存は dev 限定で `banto-plc-sim`・`banto-drivers` を足した。
- **見つけたこと**:
  - **PLC の通信断の後の印**: 「評価不能の間に変わった」の印（`changedWhileUnavailable`）は、P6a の当初の実装では Engine 単位の評価不能（Hub との切断など）が明けた後だけに付き、Hub が品質（`stale`・`bad`）で知らせる condition 単位の評価不能（PLC の通信断）の後には付かなかった。**決定（2026-12-09 オーナー）: 付ける**（§3.2「condition 単位の評価不能の後も同じ印」）。`runtime.rs` の `entered_unavailable` が condition 単位で評価不能に入った確定のときに印を付け、外すのは Engine 単位と同じ `retain_marks`。試験 b は、断の間に立ったビットでの再開の後の発報に印が付き、その後の復帰には付かないことを確かめる。
  - **再起動でログインのセッションが切れる**: セッションは banto の `AuthState` のメモリにだけある（Hub と同じ）ので、警報サーバーを再起動すると前のトークンは 401 で、ACK する人はログインし直す。API キーの読みは続く。~~temp-scada の Runtime は 401 でログインし直す必要がある（P6b）~~。2026-12-11 から SCADA はキーで ACK する（§6「#1527 で決めたこと」）ので、再起動で ACK が止まらない。キーの 401 は失効として扱う。

### P7a で決めたこと（サービスの登録・保護された置き場・非表示の入力、2026-12-09）

- **分け方**: P7 を P7a（この段: サービスの登録と実行・既定の置き場と保護・`join-identity` の非表示の入力）、P7b（TLS と LAN での待ち受け）、P7c（インストーラと、サービスでの一巡の受入）に分けた。
- **サービス**: 名前 `BantoAlarmServer`、表示名「Banto 警報サーバー」、LocalSystem、起動種別は Hub・サイドカーと同じ**手動開始**、PRESHUTDOWN 30 秒。サブコマンドは Hub・サイドカーと同じ綴りの `install`・`uninstall`・`run-service`（SCM だけが呼ぶ）で、共有 crate `banto-service-control` の `run_service`・`install_service`・`uninstall_service` を使う（`host/src/service.rs`）。Hub が先に上がっている必要はあるが、SCM の依存関係には入れない（上がっていなければ Engine 単位の未接続で待つだけ。依存関係は停止の順も縛るので、Hub の再起動で警報サーバーまで止めない。サイドカーと同じ判断）。既に登録済みなら起動種別・実行ファイル・ACL は変えない。`uninstall` は置き場（設定・DB・ログ）を残す。
- **`grant-service-acl` は作らない**: サイドカーのそれは Hub のデスクトップシェルから `BantoHub Operators` に起動・停止させるためのもの。警報サーバーには画面もシェルも無く（U4）、操作者のグループの話も無い。起動・停止は管理者の `Start-Service`・`Stop-Service` だけ。
- **止め方**: STOP と PRESHUTDOWN のどちらでも、コンソールの Ctrl-C と同じ `RunningServer::shutdown` の順（HTTP を閉じて切り離した書き込みを待つ → Hub の購読 → 判定の task → DB → 排他）。停止の見込みは 60 秒（heartbeat の上限）。PRESHUTDOWN の 30 秒を超えたら OS が打ち切る（保存はトランザクションなので、途中で切れても DB は前の状態のまま）。Running を報告するのは起動（DB の migration・待ち受けを開く）が済んでから。
- **既定の置き場**: `%ProgramData%\BantoAlarmServer\`（ProgramData は既知のフォルダから取り、環境変数は見ない）。設定ファイル `banto-alarm-server.toml`（無ければ既定値）とデータ（DB・排他の診断ファイル）を同じ置き場に置き、設定の `data_dir` があればデータはそちら。サービスは常にこの置き場を読む（引数は `run-service` に固定）。コンソールも引数が無ければこの置き場（管理者の PowerShell で実行する）。
- **保護の規則**（`core/src/place.rs`。Hub のサイドカーの `config::place`〔#630〕と同じ順と規則）: 設定ファイルのフォルダを辿らずに開き、本当のパスが期待と同じか、記述子（所有者が SYSTEM・Administrators・TrustedInstaller 以外、それ以外への許可の ACE、null DACL、reparse point）を確かめる → そのハンドルを基準に設定ファイルを辿らずに開き、同じ確かめ（加えてハードリンク・フォルダ）→ 理由が 1 つでもあれば**中身を読まずに**理由を 1 行ずつ出して起動しない（読めた可能性があれば API キーの失効・再発行も案内）→ 通ったら確かめたハンドルで読んですぐ閉じる → データのフォルダが別なら同じ確かめ（無ければ断る。継承の ACL で作らない）。`join-identity`・`restore` も同じ確かめを通す（同じ DB を開くため）。非 Windows では確かめられないので起動しない。
- **機微な子も同じ規則（2026-12-09、#1493 の Codex P1・オーナー P2）**: 親のフォルダを確かめ・直しても、前からある子の所有者・DACL・ハードリンクは別に残る（`reset_acl` の `ObjectOnly` は継承を広げない。bypass-traverse の特権があれば一般の利用者も既知の子のパスに届く）。そこで確かめたフォルダ（設定ファイルのフォルダ・データのフォルダ）の中の、警報サーバーが開く**機微な子**も、握ったフォルダのハンドルを基準に辿らずに開き、**開いた同じハンドルで**設定ファイルと同じ規則（本当のパス・種類・所有者・他者の許可・null DACL・reparse point・ハードリンク。`place::handle_problems`）で確かめ、1 つでも外れれば DB を開かずに断る（`place::check_children`。`run`・サービス・`join-identity`・`restore` が `load_protected` で、サービスのログが `check_place` で通る）。無い子は飛ばす。確かめは属性と記述子だけを読む開き方（共有は読み書き）なので、動いているサービスの DB・ログと両立する。木は 4 段まで（深ければ断る）。

  | 子                            | 種類     | 開く物                                                                                              |
  | ----------------------------- | -------- | --------------------------------------------------------------------------------------------------- |
  | `alarm-server.db`             | ファイル | `store::open`（利用者・パスワードの hash・セッション・警報の履歴・監査）                            |
  | `alarm-server.db-wal`・`-shm` | ファイル | SQLite（WAL）                                                                                       |
  | `alarm-server.db-journal`     | ファイル | SQLite（ロールバックの journal。WAL でない開き方で残った物）                                        |
  | `alarm-server.lock`           | ファイル | 二重起動の診断ファイル（`banto-instance-lock` がパスで書く）                                        |
  | `backups\`（中のすべて）      | 木       | `restore`（`backups\alarm-server.db\` の予約 `restore-pending.sqlite3`・`pre-restore-*` の控え）    |
  | `logs\`（中のすべて）         | 木       | サービスのログ `logs\banto-alarm-server-service.log`                                                |
  | `tls\`（中のすべて）          | 木       | 待ち受けの TLS の鍵 `alarm-server.key` と証明書 `alarm-server.crt`（P7b-2。§6「P7b で決めたこと」） |

  **SQLite の `-wal`・`-shm`・`-journal`**: 開く前に在る物は上で確かめる。開いた後に SQLite が作る物は、確かめた（SYSTEM・Administrators だけの、継承する ACE の）フォルダの中にパスで作られるので継承の ACL で守られ、そこに名前を作れるのも SYSTEM・Administrators だけ（一般の利用者は先回りして名前を置けない）。次の起動でまた確かめる。新しく作った DB・ログが確かめを通ることは試験で確かめる（DB を開いたままでも通る）。

- **確かめたフォルダは使い終えるまで握る（2026-12-09、#1493 の Codex P1）**: 確かめた設定ファイルのフォルダとデータのフォルダのハンドル（共有に削除を含めない `pin_dir_read_only`）は閉じずに `place::load` から握り（`PlaceGuard`）として返し、実行ファイルは排他のファイルと DB を使い終えるまで持つ（コンソール・サービスは止まるまで、`join-identity` はパスワードを尋ねる前から書き終えるまで、`restore` は戻し終えるまで）。持っている間はそのフォルダと**祖先**の名前の変更・削除が断られる（NTFS は開いたハンドルのある木の名前の変更を断る。Windows の実物の試験 `a_held_place_and_its_ancestors_cannot_be_renamed_or_removed` で確かめた）。確かめた後に手放すと、一般の利用者が子を消せるフォルダの中の `--data-dir` は、その間（特に `join-identity` がパスワードを尋ねている間）に名前を差し替えられ、管理者のパスワードの hash を保護されていない DB に書かされうるため。排他のファイルと DB を開く直前には、握ったハンドルの今の本当のパスが開くパスと同じかを確かめ直し、違えば断る（`PlaceGuard::confirm_data_dir`）。設定ファイルそのものは読んだらすぐ閉じる（中身は読み終えている。持ち続けると管理者が編集できない）。Hub のサイドカーは設定ファイルを確かめたハンドルで読むだけで、後で置き場に機微な物を書かないので同じ問題は無い。
- **共有にしたもの・しなかったもの**: 判定の規則（`exposure`・`paths_match`・辿らずに開く部品）は共有 crate `banto-safe-root` のものをそのまま使う。サイドカーの `place` の組み立て（旧い置き場の案内・環境変数・サイドカーの `ConfigError` と約 1,000 行の試験に結びつく）は寄せず、同じ規則を写した（寄せるとサイドカーの振る舞いの確かめ直しが要る）。文言（`exposure_text`）はサイドカーと揃え、片方を直したらもう一方も直す。
- **置き場を作る・直す**: `install`（登録の前）と `prepare-place`（管理者）が `place::win::prepare_place` を呼ぶ。無ければ SYSTEM・Administrators だけの保護された DACL を作るのと同時に付けて作り、所有者を Administrators にする。あれば、今の所有者が SYSTEM・Administrators・TrustedInstaller・昇格した本人のときだけ保護された DACL と所有者 Administrators を書き直す（一般の利用者が先に作った置き場は乗っ取らずに断る。断ったら `install` は登録しない）。中の設定ファイルと機微な子（上の表。木は中のすべて）にも、同じ規則（`place::win::fix_refusal`）で同じ形（ファイル用・フォルダ用）を書く（管理者がメモ帳で編集すると所有者がその管理者になり、起動の確かめで断られるため。編集の後に `prepare-place` を実行する。サイドカーの `prepare-sink-config` と同じ）。書く前に全部を開いて確かめ、リンク（reparse point）・ハードリンク・種類の違う物・今の所有者が SYSTEM・Administrators・TrustedInstaller・昇格した本人以外の物（設定ファイルも同じ）が 1 つでもあれば、**置き場も子も何も書かずに**断る（中を確かめて取り除いてから実行し直す）。使用中（警報サーバーが動いている）の子も断る（止めてから）。書いた後はハンドルを閉じ、読む側と同じ確かめ（`place::check_place`）に通ってから「整えました」と言う（通らなければ「保護された」と報告しない）。データのフォルダを設定の `data_dir` で別にしたときは、そのフォルダは `prepare-place` の対象ではない（起動の確かめは同じ規則でかける）。
- **開発・試験での緩め方**: `--data-dir`・`--config`（絶対パスに限る）で指した場所にも同じ確かめをかける（サイドカーが環境変数で指したファイルにも同じ確かめをかけるのと同じ）。確かめを外すのは、コンソールで `--allow-unprotected-place` を付けたときだけ（`run`・`restore`。参加資格の保存には使えない。警告を 1 行出す。`--data-dir` か `--config` が要り、既定の置き場は外せない）。サービスは外せない。試験（`host/tests/exe.rs`）は一時のフォルダでこれを付け、付けないと断ることも確かめる。core の結合の試験は `Config` を直接組むので関わらない。
- **ログ**: サービスでは core の `eprintln!` を置き場の `logs\banto-alarm-server-service.log` へ向け直す（`SetStdHandle`。置き場と中の機微な子〔既存のログを含む〕の保護を確かめてから、置き場のハンドル基準で `logs` を作る・開き、**開いた同じハンドルで** `logs` の本当のパスと保護を確かめ、`logs` のハンドル基準でログを追記で開いて〔リンク・フォルダ・ハードリンクは断る〕、**追記する同じハンドルで**本当のパス・所有者・DACL を確かめる。LocalSystem が一般の利用者の作ったリンク・ハードリンクの先や、一般の利用者が読み書きできるログへ書かないため。`host/src/service.rs` の `open_service_log_in`）。どれかを確かめられなければログに何も書かず、起動もせず、SCM の終了コード 2 だけが残る（同じ理由は管理者の PowerShell で `banto-alarm-server run` を実行すると出る）。時刻は起動の行にだけ付ける（行ごとの時刻は ChronoGazer の `stdio_log` のようなパイプが要り、共有の crate にするときに）。終了コード: 1 = 起動・実行の失敗、2 = 置き場・設定。
- **参加の入力**は §6「I3 での変更」を参照。
- **手で確かめる手順**（サービスの実登録は試験でしない。管理者の PowerShell、実行ファイルのフォルダで）:
  1. `.\banto-alarm-server.exe install` → 置き場を作った行と登録の行が出る。`icacls $env:ProgramData\BantoAlarmServer` が SYSTEM・Administrators だけ（継承なし）。
  2. `sc.exe query BantoAlarmServer`（STOPPED）、`sc.exe qc BantoAlarmServer`（DEMAND_START・`run-service`・LocalSystem）。
  3. 管理者のメモ帳で `%ProgramData%\BantoAlarmServer\banto-alarm-server.toml` を作る（`hub_id`・`[hub]`）→ `.\banto-alarm-server.exe prepare-place` → `.\banto-alarm-server.exe prepare-place` → §6 の手順で Hub に参加する。
  4. `Start-Service BantoAlarmServer` → `sc.exe query` が RUNNING、`logs\banto-alarm-server-service.log` に起動の行、`curl http://127.0.0.1:8725/api/v1/status`。
  5. `Stop-Service BantoAlarmServer` → STOPPED、ログに停止の行。もう一度 `Start-Service` で同じ履歴の id・世代が 1 上がる（status/detail）。
  6. 置き場に Users の読み取りを足す（`icacls … /grant Users:R`）→ `Start-Service` が終了コード 2 で止まる → コンソールの `run` で理由の行 → `prepare-place` で直る。
  7. 止めた状態で、既存のログに Users の読み書きを足す（`icacls $env:ProgramData\BantoAlarmServer\logs\banto-alarm-server-service.log /grant Users:M`）→ `Start-Service` が終了コード 2 で止まり、ログの末尾が増えていない（追記していない）→ コンソールの `run` で「置き場の中の … が保護されていません」の行 → `prepare-place` で直り（「DB・ログ・バックアップなど N 個」の行）、`Start-Service` で起動の行が追記される。`logs` のフォルダにも同じ（`icacls …\logs /grant Users:M`）。
  8. 止めた状態で、DB に Users の読み書きを足す（`icacls …\alarm-server.db /grant Users:M`）→ `Start-Service` が終了コード 2、`run`・`join-identity` も DB を開かずに断る → `prepare-place` で直る。DB をハードリンクにした場合（`New-Item -ItemType HardLink` で置き場の外の名前を付ける）は、起動も `prepare-place` も断り、何も書き換えない（置き場の外の名前の ACL がそのまま）。
  9. 別の管理者のアカウントで設定ファイルを編集して所有者をその管理者にする → 自分の昇格した PowerShell で `prepare-place` が「所有者（…）が SYSTEM・Administrators・あなたではありません」の行で断り、置き場も子も何も書き換えない（2026-12-09 オーナー: 別の管理者が所有する設定ファイルは自動で直さない線引きを採る）。**直すのは警報サーバーを預かる管理者**で、設定ファイルの中身（`hub_id`・`[hub]` の `url`・`api_key`）が意図したものかを目で確かめてから、`icacls "$env:ProgramData\BantoAlarmServer\banto-alarm-server.toml" /setowner Administrators` で所有者を Administrators に移し、`prepare-place` を実行し直す（中身に覚えが無ければ所有者を移さず、ファイルを消して作り直し、`[hub]` の API キーを Hub で失効・再発行する）。
  10. `.\banto-alarm-server.exe uninstall` → 登録が消え、置き場は残る。
- **残り**: P7c（インストーラへの同梱・サービスで P6 と同じ一巡の受入・Windows の配布での非表示の入力の受入）。ログの行ごとの時刻、診断ファイルのホストの種別（サービスも `console` のまま）は後で。

### P7b で決めたこと（2026-12-09）

- **Hub への接続の規則（P7b-1、実装済み）**: 設定の `[hub]` の `url` が**ループバック**（`127.0.0.1`・`::1`・`localhost`・IPv4-mapped のループバックなど。判定は Hub のサイドカー `banto-hub-sink` の `is_loopback_host` と同じ）の平文 `http://` は、設定を読む段（起動の前）で断る。同じ PC の Hub へは Hub の TLS の口（127.0.0.1:8723）に `https://` と証明書の固定（`tls_pinned_certs` に Hub の証明書の PEM。Hub の `tls` の置き場のもの）でつなぐ。ループバックの `https://` で `tls_pinned_certs` が空なら断る（サイドカーと同じ）。**別の PC の Hub への `http://` は Hub の流儀（閉域 LAN 前提）どおり許す**。理由は、API キーを同じ PC の別利用者に平文で覗かせないことと、サイドカーと規則を 1 つにすること。
- **LAN の待ち受け（決定。P7b-2 で身元、P7b-3 で待ち受け）**: 待ち受けは TLS 必須にする。証明書は、管理者のサブコマンドが保護された置き場に自己署名を作って指紋を出し、SCADA はその指紋で固定する。管理者の用意した PEM も使える。TLS が無ければ、ループバック以外では起動しない。P7b を P7b-1（Hub への接続の規則）・P7b-2（TLS の身元を作る・確かめて読む）・P7b-3（TLS で待ち受ける・LAN への bind を許す・期限の扱い）に分けた。
- **TLS の身元（P7b-2、実装済み）**:
  - **置き場**: 置き場（設定ファイルのフォルダ。既定は `%ProgramData%\BantoAlarmServer\`、`--data-dir`・`--config` ならそのフォルダ）の `tls\` に、秘密鍵 `alarm-server.key`（PKCS#8 の PEM）と証明書 `alarm-server.crt`（PEM）。`tls\` は P7a の機微な子の表に木として加えた（起動・サービスのログ・`prepare-place` の確かめと直しが同じ規則で中まで見る）。鍵も証明書も SYSTEM・Administrators だけ（Hub と違い Users に証明書を読ませない。読むのは管理者の `tls-fingerprint` だけで、SCADA には指紋を渡す）。
  - **`prepare-tls [--dns <名前>]... [--ip <IPv4>]... [--replace]`（管理者）**: rcgen（Hub の `prepare-hub-tls` と同じ版・`ring`）で ECDSA P-256 の鍵と、自己署名の CA でない leaf（Basic Constraints CA:FALSE を明示・Key Usage digitalSignature・EKU serverAuth・CN `BantoAlarmServer`）を作る。SAN はコンピューター名（`GetComputerNameExW` の DNS のホスト名と、ドメインに入っていれば完全修飾の名前。環境変数は見ない。DNS 名に使えない形なら警告して飛ばす）と、`--dns`・`--ip` の繰り返しで足したもの（DNS 名は小文字にそろえ、ワイルドカードは不可。IP は IPv4 だけ、0.0.0.0・ブロードキャスト・マルチキャストは不可）に、**P7b-3 から**ループバックの `localhost`・`127.0.0.1` を必ず足す（重複は除く）。ループバックのほかに SAN が無ければ断る。期限は Hub と同じ暦の 10 年（notBefore は 1 時間前）。鍵か証明書が既にあれば何も変えずに断り、`--replace` で置き換える（古い指紋と新しい指紋を出し、SCADA の固定の更新と、再起動で新しい証明書を使うことを案内する）。
  - **書き方**: 置き場と中の機微な子を読む側と同じ規則で確かめてから（`place::check_place`）、置き場を辿らずに開き、`tls\` を置き場のハンドル基準で開く（無ければ保護された DACL を作るのと同時に付けて作り、所有者を Administrators に書き直す。あって保護されていなければ乗っ取らずに断り、`prepare-place` を案内する）。鍵を `alarm-server.key.new`、証明書を `alarm-server.crt.new` に、`tls\` のハンドル基準で置き換えずに、保護された DACL（SYSTEM・Administrators だけ・所有者 Administrators）を作るのと同時に付けて書き出し、古い証明書を消して付け替え → 古い鍵を消して付け替える（`ManagedDir` の辿らない・置き換えない付け替え）。途中で落ちても、読む側は鍵と証明書の対の確かめで断るので半端な対は使われず、次の `prepare-tls` が残った一時ファイルの対（一時の鍵と、一時の証明書か付け替え済みの証明書）が合えば付け替えを最後まで済ませ、合わなければ消す。実行全体は名前付き mutex `Global\BantoAlarmServer.prepare-tls` で直列にする（Hub と同じ）。最後にハンドルを閉じ、読む側と同じ確かめ（下）を通って期限内のときだけ、SHA-256 の指紋（DER 全体。コロン区切りの大文字 16 進と区切りなしの両方）・SAN・有効期間を出す。秘密鍵の中身は出さない。
  - **`tls-fingerprint`（管理者）**: 待ち受けに使う鍵と証明書（設定の `[tls]` があればそちら）を確かめて読み、指紋・SAN・有効期間・期限の状態を出すだけ。期限切れ・まだ有効でないなら終了コード 1。
  - **読む口**（`core/src/place/tls.rs` の `load_identity`。P7b-3 の待ち受けが使う）: 置き場なら置き場のフォルダと中の機微な子（`tls\` の木を含む）を確かめ、`tls\` と中の鍵・証明書を握ったハンドル基準で辿らずに開いて**開いた同じハンドルで**確かめてから、そのハンドルで読む（P7a と同じ規則。保護されていなければ中身を読まずに断り、読めた可能性があれば作り直しと SCADA の固定の更新を案内する）。中身の確かめ（`core/src/tls_identity.rs`）: PEM に節がちょうど 1 つずつ（証明書のファイルに秘密鍵・2 つ目の証明書・連鎖があれば断る、鍵のファイルは PKCS#8・PKCS#1・SEC1 の秘密鍵 1 つ）、鍵が rustls（`ring`）で使える種類で証明書の公開鍵と対になっている（rustls の `CertifiedKey::keys_match`）、CA:TRUE でない（Basic Constraints が無いのは leaf として通す）、EKU があれば serverAuth・Key Usage があれば digitalSignature、SAN に DNS 名か IP が 1 つ以上。返すのは rustls の `CertifiedKey`（`ServerConfig` に渡せる形）・証明書の DER・指紋・SAN・有効期間と、期限の状態（まだ有効でない・切れた・30 日以内・有効。断らずに返し、起動を断るか警告かは P7b-3 で決める）。自己署名の署名の検証はしない（管理者の PEM は CA の署名もあり、SCADA は指紋で固定する）。鍵のバイト列は `Zeroizing` に入れ、`Debug` に出さない。
  - **管理者の PEM**: 設定の `[tls]` の `cert`・`key`（どちらも絶対パス・`.`/`..` なし・別のファイル。未知のキーは断る）で指したときだけ読む。置き場の外でも、それぞれのファイルのフォルダと、そのハンドル基準で辿らずに開いたファイルに同じ保護の規則（SYSTEM・Administrators だけ・リンク・ハードリンクでない）と同じ中身の確かめをかける。鍵は RSA・ECDSA P-256/P-384・Ed25519 を受ける。
  - **開発・試験**: `--allow-unprotected-place`（`--data-dir`・`--config` が要る）では P7a と同じく保護を確かめず、普通のフォルダに作る・読む（`host/tests/exe.rs` が一時のフォルダで `prepare-tls` → `tls-fingerprint` が同じ指紋を出すことを確かめる）。保護された置き場に作って読む・鍵に一般の利用者の許可を足すと断る、は Windows の実物の試験（管理者だけ。CI）。
  - **片付けの読み取りエラーと mutex の範囲（オーナーのレビュー、2026-12-09）**: 前回の一時ファイルの片付けで、一時の鍵・証明書を**読めなかった**（エラー）ときは何も消さずに「片付けられません」で断る（古い鍵を消した後なら、一時の鍵が証明書と対になる唯一の鍵だから）。消すのは「読めたが対でない」ときだけ。直列化の mutex は `prepare-tls` が関数の先頭で取り（`--allow-unprotected-place` の経路も）、書いた後の読み直しと指紋の表示まで握り続ける（別の更新の指紋を自分の結果として出さない）。`tls-fingerprint` は読むだけなので握らない。
  - **共有にしたもの・しなかったもの**: 置き場の確かめの部品（`banto-safe-root` の辿らずに開く・作る・付け替える・`exposure`）と P7a の規則（`handle_problems`・`check_children`）はそのまま使う。Hub の `prepare-hub-tls` の鍵と証明書の作り方・確かめ（`generate_identity`・`inspect_identity`）は、loopback 専用の規則（SAN は 127.0.0.1 だけ・鍵は P-256 だけ・CA:FALSE 必須・自己署名の検証）で Hub のクライアントの pin の根でもあるため寄せず、同じ部品（rcgen・x509-cert・期限の決め方・指紋の書式）で別に書いた（寄せると Hub の確かめを緩めるか分岐させ、Hub の振る舞いの確かめ直しが要る）。新しい依存のパッケージは無い（rcgen・x509-cert・rustls・time・zeroize は Cargo.lock に既にある）。
- **TLS の待ち受け（P7b-3、実装済み）**:
  - **設定**: 平文の `listen`（既定 `127.0.0.1:8725`、ループバックだけ。非ループバックは今までどおり起動の前に断り、案内に `tls_listen` を出す）に加えて、TLS の待ち受け `tls_listen`（任意。例 `"0.0.0.0:8726"`・`"192.168.11.5:8726"`・同じ PC だけなら `"127.0.0.1:8726"`）。**IPv4 だけ**（IPv6 は当面対象外なので断る）。`listen` と同じポートは断る（`0.0.0.0` と `127.0.0.1` が重なるため）。既定のポートは 8726（ChronoGazer 8721・Hub 8722・Hub の TLS 8723・警報の平文 8725。8724 は空き）。`tls_listen` を書かなければ TLS では待ち受けない（既定で LAN に開かない）。Hub の 8722 平文＋8723 TLS と同じ考え方で、平文の口は残す（同じ PC の道具・試験用）。
  - **身元**: `tls_listen` があれば、起動の前に `place::tls::listen_identity`（P7b-2 の `load_identity` と同じ保護の確かめ。`--allow-unprotected-place` の扱いも P7a と同じ）で読む。無い・保護されていない・使えないなら起動しない（理由と `prepare-tls` の案内）。サービスは終了コード 2（置き場・設定と同じ「直すまで起動しない」）、コンソールは 1。
  - **期限（オーナー決定 2026-12-09）**: 期限切れ・まだ有効でない証明書では**起動を断る**（理由と、時計の確かめ・証明書の出どころに応じた更新の案内）。読んでから起動までの間に切れた物も、DB を開く前に確かめ直して断る。30 日以内に切れる物は起動して、起動の行（コンソール・サービスのログ）に警告を出し、`GET /api/v1/status/detail` の `tls.expires_soon` を真にする。動いている間に切れても待ち受けは止めない（要求のたびに `status/detail` の `expires_soon`・`expired` を決め直し、下の稼働中のログを残す。更新したら再起動する）。**案内は身元の出どころで分ける（オーナーのレビュー）**: 置き場の自己署名は `prepare-tls --replace`、設定の `[tls]` の管理者の PEM は発行元の手順で更新して `cert`・`key` の場所に置き直す（`prepare-tls` は `[tls]` があると断るので案内しない）。どちらも SCADA の固定の更新と警報サーバーの再起動を書き、起動を断る行・起動の警告・稼働中の警告の 3 か所が同じ文言の関数（`tls_identity::renewal_guidance`）を使う。 **動いている間（オーナーのレビュー）**: 起動のときの警告だけでは、動き続けている間に期限が近づいても伝わらず、切れると新しい TLS 接続ができない端末は status も読めない。そこで `tls_listen` があるときだけ、1 時間ごとの小さな task（`core/src/tls_watch.rs`。時計は差し替えられる。判定の本体は純関数 `step`）が、**30 日以内に入った時**と**期限に達した時**に、更新が要ると分かるログの行（証明書の出どころに応じた更新と SCADA の固定の更新を案内）を**それぞれ 1 回だけ**残す。起動の時点で既に 30 日以内なら起動の行がその 1 回にあたる（重ねて出さない）。警報の判定・記録・待ち受けは止めず、止めるときは停止の順の先頭で終わらせる。
  - **`status/detail` の `tls`**（`alarm.read`。無認証の `status` には出さない）: `listen`（実際に待ち受けているアドレス）・`fingerprint`（DER の SHA-256、大文字のコロン区切り。`prepare-tls`・`tls-fingerprint` と同じ書式）・`not_after_ms`（期限、UNIX エポックのミリ秒。ほかの口の時刻の書き方に合わせて案の `not_after` から変えた）・`expires_soon`（30 日以内か切れた）・`expired`。`tls_listen` が無ければ null。
  - **待ち受けの形**（`core/src/tls_listen.rs`）: 同じ router を `tokio-rustls`（Hub と同じ 0.26・`ring`）で包み、banto の `BoundServer::from_listener` で `serve` に通す（書き込みの切り離し・停止の門・`ConnectInfo<SocketAddr>` が平文と同じに掛かる。Hub の `tls_listener` の手本どおり）。平文と TLS は同じ `WriteLedger` に入れて書き込みの枠を共有する。TLS 1.2 と 1.3、クライアント証明書は求めない、ALPN は `http/1.1` だけ（WebSocket の upgrade が通る）、SNI に関わらず同じ証明書。handshake は 10 秒で打ち切り、同時の handshake は 32 まで。Windows では bind の前に `SO_EXCLUSIVEADDRUSE`（Hub の `bind_exclusive` と同じ。`0.0.0.0` で待ち受けるとき、別のプロセスが具体的なアドレスを後から取って先取りするのを断る）。証明書の更新・失効で待ち受けを作り直す仕組み（Hub の 8723 のもの）は持たない（替えたら再起動）。
  - **接続の上限（初期値）**: TLS の handshake の上限 10 秒・同時 32 は初期値とし、P7c で最大想定台数が一斉に再接続するときの復帰時間を測ってから決める（オーナーのコメント）。→ **この値のまま維持する（2026-12-24 オーナー決定）**。根拠はループバックの計測（[手順書 §10.2](../testing/real-machine-test-alarm-server-p7c3.md)）で、実 LAN では測っていない。
  - **止め方**: 平文と TLS の口を並べて止め（banto の `RunningServer::stop_all`。新しい書き込みは両方で 503）、切り離した書き込みを待ってから今の順（Hub の購読 → 判定の task → DB → 排他）。
  - **認証の確かめ（平文と TLS で同じに動くか）**: 警報サーバーの認証は、ループバックかどうかで振る舞いを変える所が無い。トークンはヘッダー（`Authorization`、WebSocket は `Sec-WebSocket-Protocol: bearer, <トークン>`）だけで受け、cookie を使わない（Secure の属性の話が無い）。CSRF の `X-Banto-Client` は平文・TLS とも同じ層（セッションの要求だけに求める）。banto の「この PC からの接続」の grant（`require_loopback_peer`）は持たない（`GrantRegistry` は空）。`ConnectInfo` の相手のアドレスを使うのはログインの締め出し（banto の `RateLimitPolicy`、IP と利用者名の鍵）だけで、TLS の口も `accept` の相手を渡すので LAN の相手ごとに数える（緩まない）。`tests/tls_listen.rs` で、TLS の口でも CSRF の無い管理の要求は 403・認証の無い `status/detail` は 401、片方の口で取ったトークン・キーがもう片方でも効くことを確かめた。
  - **`prepare-tls` の既定の SAN（オーナー決定 2026-12-09）**: `localhost` と `127.0.0.1` を必ず足す（同じ PC の SCADA もループバックの TLS で名前を確かめてつなげるように）。**P7b-2 で作った既存の身元には入っていない**ので、同じ PC の SCADA から `https://localhost:8726`・`https://127.0.0.1:8726` で名前の確かめをしてつなぐなら、管理者の PowerShell で `banto-alarm-server prepare-tls --replace` で作り直し、SCADA の固定を新しい指紋に更新する（指紋だけで固定し名前を見ないクライアントなら作り直しは要らない）。
  - **管理者の PEM の中間 CA（オーナー決定 2026-12-09）**: 今までどおり許さない（証明書のファイルに 1 つだけ）。SCADA は leaf の指紋で固定するので連鎖は要らない。
  - **手で確かめる手順**（別の PC から）: 指紋は証明書（DER 全体）の SHA-256 なので、`curl --pinnedpubkey`（公開鍵 SPKI の hash）は**使えない**。PowerShell では、`$c = [Net.Sockets.TcpClient]::new('192.168.11.5', 8726); $s = [Net.Security.SslStream]::new($c.GetStream(), $false, { $true }); $s.AuthenticateAsClient('alarm-pc'); [Security.Cryptography.X509Certificates.X509Certificate2]::new($s.RemoteCertificate).GetCertHashString('SHA256'); $s.Dispose(); $c.Dispose()` で出る値（区切りなしの大文字 16 進）を、警報サーバーの PC の `banto-alarm-server tls-fingerprint` の「区切りなし」と比べる（`{ $true }` は指紋を見るためだけに検証を外している。比べるまで信用しない）。`openssl` なら `openssl s_client -connect 192.168.11.5:8726 -servername alarm-pc </dev/null | openssl x509 -noout -fingerprint -sha256`（コロン区切り）。合っていれば、`curl.exe -k https://192.168.11.5:8726/api/v1/status`（`-k` は指紋を手で比べた後だけ）が版と `engine.state` を返す。

### P7c で決めたこと（2026-12-09）

P7c を P7c-1（同梱の手順の用意。このリポジトリ）・P7c-2（サービスの一巡の試験を CI へ）・P7c-3（実機の受入）に分ける。

- **オーナー決定（2026-12-09）**:
  - 警報サーバーは SCADA を使う人にだけ要るので、**Hub のインストーラには入れず、temp-scada（別リポジトリ）のインストーラに同梱する**。このリポジトリは exe と、インストーラが呼ぶ非対話の手順を出す。
  - インストーラは警報サーバーの TLS の証明書を**無ければ作る**（既にあれば触らない）。
- **このリポジトリが出す物（P7c-1、実装済み）**: `scripts/build-release.ps1` が `cargo build --release -p banto-alarm-server-host`（crt-static は `.cargo/config.toml` の既定）をして、`dist/<version>/banto-alarm-server-v<version>-windows-x86_64.exe` と設定の雛形 `banto-alarm-server.toml.example`（`apps/banto-alarm-server/host/assets/`）を置き、`SHA256SUMS.txt` に載せる。Hub のインストーラ（`-SkipInstaller` の対象）には入らない。**`prepare-tls --if-missing`**: 鍵と証明書が揃っていれば何も変えずに成功（終了コード 0）で、今の指紋・SAN・期限を `tls-fingerprint` と同じ行で出す（期限切れでも作り直さない。作り直しは管理者の `--replace`）。無ければ `--if-missing` なしと同じに作る（ただし SAN がループバックだけなら作らずに断る）。`--replace` と同時は終了コード 2。片方だけ・対でないなど壊れているときは、作らずに断る（`--replace` 無しと同じ）。前回の途中の一時ファイルの片付けは今と同じに通す。
- **更新のためのサブコマンド（P7c-1、2026-12-09 オーナーのレビューで足した）**: `check`（サービスを止めずに、この版で起動できるかと DB に migration を新しく当てるかを確かめる。何も変えない。`db-migration=` の行）と `backup`（止まっている DB の控えを migration を当てずに `backups\alarm-server.db\` に作る。`backup-file=` の行）。再レビュー（2026-12-09）で、`check` に比べるための `db-state=` の行と戻し方の判定 `--after-stop <db-state>`（`rollback=`・`rollback-determined=` の行）、DB を消さずに `backups\set-aside-<時刻>\` へ移す `set-aside-db`（`set-aside-dir=` の行。止まっているときだけ・データのフォルダの排他を取る・`alarm-server.db` と `-wal`・`-shm`・`-journal` を移し、DB 本体は最後・移す物が無ければ `set-aside-dir=none`。`backups\` は P7a の機微な子の木）を足した。中身は `apps/banto-alarm-server/core/src/update.rs`、使い方は下の「更新」。
- **temp-scada のインストーラが呼ぶ順（管理者で、非対話）**:
  - **新規**: ① exe を置く（登録後は動かさない。下の注） → ② `banto-alarm-server install`（置き場 `%ProgramData%\BantoAlarmServer\` を作って整え、サービス `BantoAlarmServer` を手動開始で登録する） → ③ `banto-alarm-server prepare-tls --if-missing`（LAN で使うなら `--dns`・`--ip` を足す。SAN にコンピューター名と `localhost`・`127.0.0.1` は自動で入る。ここで出る指紋は**置き場の `tls\` の証明書**のもの） → ④ 設定ファイル `banto-alarm-server.toml`（`hub_id`、`[hub]` の `url = "https://127.0.0.1:8723"`・Hub の証明書の PEM `tls_pinned_certs`〔Hub の `%ProgramData%\BantoHub\tls\hub-cert.pem`〕・API キー、LAN なら `tls_listen`）は **API キーが要るのでインストーラは書かない**。`.example` を置いて、管理者がメモ帳で作る手順を案内する（Hub のサイドカーの `banto-hub-sink.toml.example` と同じ考え方。各キーは雛形に日本語のコメントで書いた） → ⑤ 設定を書いたら `banto-alarm-server prepare-place`（メモ帳で保存すると所有者が編集した管理者になり、起動の確かめで断られるため） → ⑥ §6 の手順で Hub に参加する → ⑦ `Start-Service BantoAlarmServer` → ⑧ **SCADA に登録する指紋は、⑦ の後にサービスと同じ設定で `banto-alarm-server tls-fingerprint` を実行して取る**（既定の置き場なら引数なし。サービスと同じ `--config`・`--data-dir` を使う）。設定に `[tls]`（管理者の PEM）を書いたときは、待ち受けるのはその PEM で、③ の `prepare-tls` が出す指紋（置き場の `tls\` の証明書）とは違うため、③ の出力を登録に使わない（`tls-fingerprint` は `place::tls::load_identity` で設定の `[tls]` を先に見る。待ち受けの `listen_identity` と同じ読み方。2026-12-09 オーナーの再レビュー）。
  - **更新**（2026-12-09 オーナーのレビューで書き直した。止める前に確かめられる物は止める前に確かめ、旧い exe は成功を確かめるまで残し、止めた後の失敗は戻して運用者に知らせる。**成功扱いにしない**）:
    1. **止める前の確かめ**: 新しい exe を一時の場所（登録済みのパスとは別）に置き、`<新しい exe> prepare-tls --if-missing`（`tls_listen` を使うなら。揃っていれば何も変えない。動いているサービスと両立する: 置き場と `tls\` を辿らずに開くハンドルは共有の読み書きを許し、DACL を書く権限は共有の対象外で、揃っていれば書かない）→ `<新しい exe> check`。`check` は**サービスを止めずに**、設定と置き場の保護（属性と記述子だけを読む開き方。P7a と同じく動いているサービスの DB・ログと両立）・`tls_listen` があれば身元の期限（期限切れ・まだ有効でないは非ゼロ）・DB に migration を新しく当てるか（`_sqlx_migrations` を読み取り専用の接続で読む。WAL の読み手なので動いているサービスと両立し、DB を書き換えない）を確かめる。終了コードは 0＝この版で起動できる、1＝起動できない（TLS の期限・この版の知らない migration のある新しい DB）、2＝引数・置き場・設定。**非ゼロなら何も止めずに中止**し、`check` の行（理由と直し方）を運用者に出してインストーラを失敗で終える。
    2. `check` の `db-migration=` の行を控える: `none`（当てない＝exe だけを戻せる）・`new-db`（DB がまだ無い）・`apply`（当てる＝戻すには DB の控えが要る）・`unknown`（判定できない＝`apply` と同じに扱う）。**ここでの値は中止の判断と目安**で、控えを取るか・戻し方は 5 の止めた直後の値で決める（止めるまでの間に DB が変わりうるため）。
    3. 止める前にサービスが動いていたかを控える。
    4. `Stop-Service BantoAlarmServer`（上限時間つき）。止まらなければ置き換えずに中止し、動いていたなら `Start-Service` で戻して失敗で終える。
    5. **止めた直後（置き換える前）に `<新しい exe> check` をもう一度**実行し、`db-migration=` と `db-state=` の行を控える（**止めた直後の `db-state`**。これを正とする）。非ゼロ（`refused` など）なら置き換えずに、動いていたなら旧い版を起動し直して失敗で終える。`db-migration` が `apply`・`unknown` なら `<新しい exe> backup`（止まっていることを排他で確かめ、migration を当てずに DB を `VACUUM INTO` で `backups\alarm-server.db\banto-*.sqlite3` に写す。置き場の機微な子 `backups\` の中なので P7a の規則で守られる）。`backup-file=<パス>` の行を控える（`backup-file=none` は DB が無い）。失敗したら置き換えずに旧い版のまま起動し直して（動いていたなら）失敗で終える。
    6. 登録済みのパスの旧い exe を同じフォルダの別名（例 `banto-alarm-server.exe.previous`）へ移してから、新しい exe を**同じパスに**置く（旧い exe は成功を確かめるまで消さない）。1 の一時の場所の新しい exe も、成功するか戻し終えるまで消さない（失敗の後の `check`・`set-aside-db` は新しい exe で実行するため）。
    7. `install`（登録済みなら**起動種別・実行ファイル・ACL は変えず**、OS のシャットダウンの待ち時間〔PRESHUTDOWN〕だけ揃える。`service.rs` の `InstallKind::AlreadyRegistered` の分岐。置き場の整えは毎回通る）→ `prepare-tls --if-missing`（1 で済んでいれば何も変えない）。
    8. 止める前に動いていたなら `Start-Service BantoAlarmServer` し、上限時間（例 60 秒）の中で `http://127.0.0.1:8725/api/v1/status` を読み、`version` が新しい版で `engine` が返ることを確かめる（動いていなかったなら起動せず、7 までの成功で終える）。TLS の待ち受けの指紋が変わっていないかは `tls-fingerprint` で確かめる（新規の ⑧ と同じ。`[tls]` を使うなら管理者の PEM の指紋）。
    9. 成功したら旧い exe の控えと一時の場所の新しい exe を消す。DB の控え（5）は `backups\` に残す（`restore` の `pre-restore-*` と同じ置き場。消すのは管理者）。
  - **更新の途中で失敗したとき（6〜8。成功扱いにしない。2026-12-09 オーナーの再レビューで、DB に手が入ったかで戻し方を分けた）**:
    - サービスが動いていれば `Stop-Service` する。
    - **新しい exe で** `check --after-stop <5 で控えた db-state>` を実行し、`rollback=` と `rollback-determined=` の行を読む（判定は `update::rollback_for`。旧い exe は `check` を持たない版でありうるので、判定は新しい exe だけで行う。設定・置き場の失敗で判定まで行けないときも、安全側の `rollback=` を出す。`rollback=` の行が無い〔引数の誤り・新しい exe が動かない〕ときは、下の表の「判定できない」の行と同じに、**5 で控えた止めた直後の `db-state` だけで決める**: `none` は `exe-only`（既存の DB には触らない）、`new-db` だけ `set-aside`、`apply`・`unknown` は 5 の `backup-file=` が有効な控え〔`none` でなく、ファイルがある〕のときだけ `restore`。`set-aside` を実行する新しい exe が動かない、または `restore` に使える控えが無いときは、DB に触らず次の「戻せなかった」として扱う。どの場合も判定できなかったと運用者に出す。2026-12-09 オーナーの再レビュー: 控えの無い既存の本番 DB を退避して、旧い exe が空の DB で起動する道を残さないため）。
    - 旧い exe を同じパスへ戻す（6 の控えから。どの場合も）。そのうえで `rollback=` に従う:

      | 止めた直後の `db-state`       | 失敗の後の `check` の `db-state`              | `rollback=`                             | DB の扱い                                                                                                                                                                                                                                                        |
      | ----------------------------- | --------------------------------------------- | --------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
      | `none`                        | （何でも）                                    | `exe-only`                              | 触らない（この版は migration を当てないので、新しい版が書いたイベントも旧い版で読める。履歴の id は変わらない）                                                                                                                                                  |
      | `apply:<版>`・`new-db`        | 同じ値                                        | `exe-only`                              | 触らない（新しい exe は DB に手を入れていない。例 起動の前の失敗。履歴の id は変わらない）                                                                                                                                                                       |
      | `apply:<版>`                  | `none`・別の `apply:<版>`（一部だけ当たった） | `restore`                               | **旧い exe で** `restore --from <5 の backup-file>`（元からあった DB を戻す。履歴の id は新しくなり、古い順の追いつきの取り手は新しい履歴として取り込み直す。新しい版が動いた間に書いたイベントは戻した DB には無い。`restore` は旧い exe も持つ〔P4c-2 から〕） |
      | `new-db`                      | `none`・`apply:<版>`                          | `set-aside`                             | **新しい exe で** `set-aside-db`（更新の試みで作られた DB を消さずに `backups\set-aside-<時刻>\` へ移す。`set-aside-dir=` の行）。旧い exe の起動で新しい DB を作らせる（旧い版の知らない migration の当たった DB を残さない）                                   |
      | `apply:<版>`                  | `refused`・`unknown`・判定まで行けない        | `restore`（`rollback-determined=no`）   | 安全側: 控えがあるので戻す                                                                                                                                                                                                                                       |
      | `unknown`（5 で控えを取った） | （何でも）                                    | `restore`（`rollback-determined=no`）   | 安全側: 控えがあるので戻す                                                                                                                                                                                                                                       |
      | `new-db`                      | `refused`・`unknown`・判定まで行けない        | `set-aside`（`rollback-determined=no`） | 安全側: 控えが無いので退避する                                                                                                                                                                                                                                   |

      `db-state` は比べるための値で、`new-db`・`none`・`apply:<当てる版をカンマで>`・`refused`・`unknown`（`check` の `db-state=` の行。`update::MigrationPlan::state`）。`apply` は当てる版まで比べるので、いくつか当てて止まったときも「手が入った」になる。exe だけを戻して DB に知らない migration が残ると、旧い版は起動を断る。

    - **DB の戻し・退避が途中で失敗したとき**（`restore`・`set-aside-db` が非ゼロ、出力に `set-aside-dir=` が無い、または上の「戻せなかった」）: DB・`-wal`・`-shm` が分かれたままかもしれないので**起動しない**（止める前に動いていても `Start-Service` しない）。サービスは止めたまま、インストーラを失敗で終え、失敗したコマンドとその出力、残っている控え〔`backups\alarm-server.db\`〕・退避先〔`backups\set-aside-*\`〕の場所を運用者に出して、下の「手で直す手順」を案内する。
    - 止める前に動いていたなら（DB の戻し・退避が成功したとき、または触らなかったときだけ）`Start-Service` し、8 と同じに旧い版の `version` を確かめる。
    - どの場合も**インストーラを失敗で終え**、理由（失敗した段と、`check`・`backup`・`Start-Service` の出力）と「どこまで戻したか」（exe だけ／exe と DB の `restore`／exe と DB の退避〔`set-aside-dir`〕／戻せなかった）、`rollback-determined=no` ならそのことを運用者に出す。
    - 戻しても起動できなければ、**サービスは止めたまま**にし、手で直す手順を案内する: ログは `%ProgramData%\BantoAlarmServer\logs\banto-alarm-server-service.log`、管理者の PowerShell で `banto-alarm-server run` を実行するとコンソールに起動を断る理由が出る、DB の控えは `backups\alarm-server.db\`、退避した DB は `backups\set-aside-*\` にある。
  - **アンインストール**: `Stop-Service` → `uninstall`（実行中なら止めてから登録を解除する。**置き場・DB・鍵と証明書は残す**） → exe を消す。
  - 注: 登録済みの実行ファイルのパスは `install` では変わらない。置き場所を変えるなら一度 `uninstall` して `install` し直す。
- **受入の残り**:
  - P7c-2a（試験用の新しい版）: 更新の試験の「新しい版」は feature `update-test-fixture`（版 `<版>+update-test-fixture`・旧い版の知らない試験用の migration 9000001）で作る。既定で無効で、リリースでは有効にしない（2026-12-09）。migration の一覧は `store::migrator()` に 1 か所へ集めた。
  - P7c-2b（実装。`.github/workflows/alarm-server-service-acceptance.yml`、駆動は `apps/banto-alarm-server/installer-tests/`）: 使い捨ての Windows ランナーの実 SCM で、インストーラの代わりに Python の駆動 `alarm_update.py` が上の「新規」「更新」「更新の途中で失敗したとき」を設計のとおりの順で呼ぶ。旧い版は通常のビルド、新しい版は feature `update-test-fixture`。シナリオは S0 新規、S1 正常な更新、S2 止める前の `check` の失敗、S3 起動の前の失敗（exe だけ）、S4 `apply` で起動後の失敗（`restore`）、S5 `new-db` で起動後の失敗（`set-aside`）、S6 退避の失敗（戻せなかった・起動しない）、S7 `none` で判定用の exe が動かない（exe だけ・判定できず）、最後に `uninstall`。故障は本番の手順に無く、駆動の引数で注入する（登録済みのパスへ壊れた exe・8 の後の失敗・失敗後の判定の exe を壊す・`set-aside-db` の間 DB を共有の削除なしで掴む）。`new-db` の境界を作る「止める前に動いていなくても 8 で起動したとみなす」は**試験の口**で、本番のインストーラは動いていなければ起動しない。履歴の id は status に出ないので、DB の写しから読む。純粋な判定の部分は `test_alarm_update.py`（SCM に触らない）。追加（オーナーのレビュー）: S8 は 6 で旧い exe を `.previous` へ移した後に写しが失敗する場合で、新しい版は未起動なので DB に触れず、登録先の書きかけを消して旧い exe を同じパスへ戻し、旧い版で起動して失敗で終える（履歴の id・exe の SHA-256 が更新の前と同じ）。status の確認は設定の `listen` へ行い、待ち受けの PID（`netstat -ano`）をサービスの PID（`sc queryex`）と照合してから成功とする（別のプロセスの応答を成功にしない。更新の 8 と戻した後の両方。ポート・両 PID は証拠に残る）。S1 は `listen = "127.0.0.1:9000"` で回す。登録先の exe の SHA-256 は更新の前・後・戻した後を証拠に残す。試験用の exe は `--target-dir target/update-fixture` で別にビルドし、S0 で旧い版の DB の `_sqlx_migrations` に 9000001 が無いこと・version に `+update-test-fixture` が無いことを確かめる（配布用に試験の migration が入らない）。
  - P7c-2（CI）: サービスの一巡の試験を CI に載せる。更新の手順（上）も確かめる:
    - 正常な更新（止める → 置き換え → 起動 → `status` の `version` が新しい版）。
    - 置き換えた後に失敗させたとき（例 新しい版が起動を断る）、サービスが止まったまま**成功扱いにならない**（インストーラの手順が失敗で終わる）。
    - 戻すと旧い版で起動する。戻し方の境界の 3 つを確かめる（2026-12-09 オーナーの再レビュー）: ① 新しい版が起動する前の失敗（例 `install` の失敗）では exe だけを戻し、履歴の id が変わらない。② 止めた直後が `apply` で、新しい版が起動して migration を当てた後の失敗では、`restore` で DB も戻り（履歴の id が新しくなる）旧い版が起動する。③ 止めた直後が `new-db` で、新しい版が起動して DB を作った後の失敗では、`set-aside-db` で退避し、旧い版が新しい DB を作って起動する（退避した DB が `backups\set-aside-*\` に残る）。
  - P7c-3（実機。管理者の PowerShell）: 手順書は [real-machine-test-alarm-server-p7c3.md](../testing/real-machine-test-alarm-server-p7c3.md)。分担（2026-12-10）: このリポジトリでは警報サーバー単体と Hub との組み合わせ（exe を手で置きサブコマンドを手で実行する）を確かめる。インストーラによる新規・更新・戻し・アンインストールは tyaro/temp-scada#534、SCADA の端末の側（指紋の登録の画面・401 でのログインし直し・ACK のログインの小窓・別の PC の SCADA からの接続）は tyaro/temp-scada#480（P6b）。更新・戻しの境界は CI（#1499）で確かめ済みなので、実機では「正常な更新の後に SCM から新しい版が起動する」1 本だけにする。項目:
    - 実 SCM での登録・起動・停止。更新の後に SCM から新しい版が起動する（`status` の `version`）。
    - 通常の STOP の成功と、PRESHUTDOWN の 30 秒以内の停止を**別に**測る。
    - 同じ PC の Hub に、正しい PEM で REST の Hub ID の照合と WSS の購読が成り立ち、判定まで届く。
    - Hub の証明書の更新で、古い PEM なら未接続、正しい PEM に直すと戻る。
    - LAN のアドレス・`0.0.0.0` への bind と、別の PC からの指紋の照合。
    - Windows の配布で参加資格の入力と保存先の保護を確認する。
    - TLS の handshake の上限（10 秒・同時 32）を、一斉に再接続したときの復帰時間で決める。
    - P7b-2 の時点で作った身元は、`localhost`・`127.0.0.1` が SAN に無いので `prepare-tls --replace` で作り直す。
    - **結果（2026-12-10、オーナーの試験機）**: 上の項目は handshake の上限の計測（道具が無い）を除いて合格。PRESHUTDOWN は経路（ログの `OsPreshutdown`）を確かめ、30 秒の判定は未計測（ログの行に時刻が無く、この Windows では 7036 が記録されない）。Hub の証明書の更新は、同じ Hub を他のクライアントが pin しているので Hub は作り直さず、警報サーバーの pin を違う PEM に替えて確かめた（オーナー決定。Hub 側の作り直しの手順は未）。別の PC は Hyper-V の VM（Default Switch）で、ファイアウォールの規則が実 LAN で要るかは未（temp-scada#534 で決める）。更新は同じ版の置き換えで手順だけ確かめた（版が変わることの確認は次の版で）。詳細は手順書 §13。試験の後、警報サーバーは P6b のため入れ直したまま（待ち受けはループバックだけに戻した。残した物は手順書 §13.2）。
    - **追加確認（2026-12-20、#1439）**。[手順書](../testing/real-machine-test-alarm-server-p7c3.md) §6 のループバック結合試験で Hub 証明書の再生成と pin 更新による購読復帰を確認した。§10 の TLS と WSS の一斉再接続は計 720 接続成功。上限は 10 秒・同時 32 件を維持する。§8.2 でサービスの本体停止時間を記録できるようにした。実サービスでの証明書更新、実 LAN の計測、OS 再起動時の SCM への停止報告までの時間は未確認。

## 7. 確認の状態と履歴の置き場

### 7.1 警報サーバーの SQLite（案）

警報サーバーのデータの置き場に SQLite を 1 つ持つ（Hub・ChronoGazer と同じ流儀）。

| 表                     | 中身                                                                                                    |
| ---------------------- | ------------------------------------------------------------------------------------------------------- |
| 適用済みの定義         | `hub_id` ごとの版（Project の id・revision・hash）と定義の本文、適用した人と時刻                        |
| condition の最後の状態 | condition ごとの §4.1 の値。再起動の後はここから復元する（段階 3 §5.4）                                 |
| イベント               | 通番・重複を除ける id（UUID v7）・時刻（壁時計・観測の時刻）・発生元・種類・警報の id・回・値・品質・人 |
| session                | 起動ごとの session id と世代番号（単調に増える）。配信（§6 の snapshot・WebSocket）だけに使う           |
| 履歴の id              | 履歴（イベントの表）を作ったときに 1 度だけ決める id。再起動では変わらず、作り直し・置き換えで変わる    |

- **P2 の migration**（`apps/banto-alarm-server/core/migrations-sqlite/0001_init.sql`。P4a で `0101_alarm_init.sql` に改名）は上の 5 つの表の骨だけ。表の名前は `applied_definitions`・`condition_states`・`events`・`sessions`・`history`。時刻はどれも UNIX エポックからのミリ秒の整数。P2 で読み書きするのは履歴の id と session だけで、ほかの表の書き込みは P3（最後の状態・イベント）と P5（適用済みの定義）。イベントの通番は消した番号を使い回さない（`AUTOINCREMENT`）。
- 状態の確定は「イベントと最後の状態を同じトランザクションで書けたら次の状態にする」。書けなければ前の状態のまま（段階 3 §5.3）。
- **P3a で決めたこと（2026-12-09）**:
  - **トランザクションの境**: 1 つの入力（値・通信の状態・ACK・待ちの満了・復元）に対する `Engine::step` の結果を 1 トランザクション（`BEGIN IMMEDIATE`）にする。中身は、最後の状態が変わった condition の行（`condition_states` の upsert・終えた condition は削除）と、その入力で出たイベント全部。どれか 1 文でも失敗したら全部を戻し、`Engine::commit` しない（試験は SQLite の trigger で書き込みを断って確かめる）。保存の失敗は status の `engine.store_error` に出し、その入力は捨てる（Hub の次の値・次の待ちの満了で判定し直す。待ちの満了は 1 秒おいて試し直す）。
  - **保存の異常を消す条件**: `engine.store_error` を消すのは「実際に DB へ書けた」かつ「捨てた入力が残っていない」ときだけ。差分が無く DB に触れない入力（別の警報の変化なし・知らない condition への ACK）の成功では消さない。値・接続・ACK など試し直さない入力を捨てたら、P3a では消さない（その警報は未発報のまま見える）。待ちの満了の失敗だけなら、試し直しが書けたところで消える。P3b で、失敗した分に関わる最新の値を照合し直して保存し終えたときに消す。
  - **`condition_states.state` の形**: `banto_alarm::LastState` の serde の JSON（camelCase。`active`・`occurrence`・`recurrence`・`acked`・`unavailable`・`orderKey`・`occurredAtMs`）。待ちと判定に使った値は持たず、復元は初期値待ちから（`Input::Restore`）。最後の状態が書いてある行と同じなら書き直さない。
  - **`events.hub_id` の列を足す**（0001 を直した。配布前のため）: 警報の id は Project（＝`hub_id`）の中でだけ一意で、`condition_states` も (hub_id, alarm_id) で持つ。接続先の Hub が変わった後も前の Hub の履歴が同じ表に残り、警報の id の無い Engine 単位の出来事（未接続など）はこの列でしかどの Hub のものか分からない。§7.2 の「設置の id に `hub_id`」とも揃う。NULL は Hub に結びつかない警報サーバー自身の出来事のため（P3a では書かない）。ほかに `detail`（`EventKind` の JSON。鳴らし方・限界・理由など列に無い値）を足し、`source` は `alarmServer`（§7.2）、`kind` は `EventKind` の camelCase の名前、`value` は判定に使った値の JSON、`quality` は判定に使った値なら `good`・評価不能の始まりなら `stale`/`bad`。
  - **id の作り方**: イベントの id と occurrence の id は UUID v7（48 bit のミリ秒＋乱数）。`uuid` の crate は足さず、P2 の v4 と同じく `getrandom` で作る。同じミリ秒の中の並びは保証せず、並びは `events.seq` と順の鍵で持つ。
  - **仮の定義**（P5a で消した）: P3〜P4 はデータのフォルダの仮の定義のファイルを起動のときに読んでいた。P5a からは適用済みの写し（`applied_definitions`）から読み、適用は §6「P5a で決めたこと」の口だけ。
- **P3b で決めたこと（2026-12-09）**:
  - **購読の配線**（`core/src/hub.rs`）: 設定の `[hub]`（`url`・`api_key`・任意の `tls_pinned_certs`。`hub_id` も要る）の Hub を `banto-tagclient` で購読する。購読するのは定義が参照するタグだけ。tagclient の状態を橋の形（`Live`・`Unbound` → 値あり、`Rebinding` → 直前のまま、ほか → 未接続）に変え、値が変わったタグだけを入力の口へ入れる。型 `bit` の 0/1 は bool、0/1 の整数は使う定義が全部警報ビットのタグだけ bool、知らない品質は bad。API キーは Hub のサイドカーと同じく設定ファイルに平文で置き `Debug` に出さない。置き場の ACL は P7a で揃えた（§6「P7a で決めたこと」）。ループバックの平文 HTTP の Hub への接続は P7b-1 で断る（サイドカーと揃えた。§6「P7b で決めたこと」）。`[hub]` が無ければ購読せず、Engine は未接続のまま。
  - **`hub_id` の照合**: tagclient の世代ごと（再接続・結び直しのたび）に `GET /api/v1/status` を別の REST の口で読み、設定と同じときだけ値を入れる。違う・返さない（#1295 より前の Hub）ときは Engine 単位の評価不能「別の Hub」（`hubMismatch`。`banto-alarm` の `EngineUnavailable` に足した）。status を読めなければ未接続のまま 2 秒ごとに読み直す。status の `hub` に接続の状態・理由・つないだ Hub の `hub_id`・合っているかを出す。status と WebSocket は別の接続なので、その間の Hub の入れ替わりは次の再接続で確かめ直す。
  - **再接続の照合**: 照合が済んだら通信の状態を Live にし（全 condition が初期値待ちに戻る）、その世代のスナップショットの値を全部入れ直す。Engine 単位の評価不能が明けた後、condition の最初に判定できた値での発生・再発報・復帰のイベントの `detail` に `"changedWhileUnavailable": true` を付ける（§3.2 の「印」）。印は condition 単位の評価不能（初期値待ちだけでなく、再接続の直後の Bad・stale・値なし・未解決なども）の間ずっと保ち、最初に判定できた値で外す。その値で発生待ち・復帰待ち（on/off delay）が始まったら、待ちが成立する（そのイベントに印が付く）か取り消されるまで引き継ぐ（PR #1484 のレビュー）。照合（status の応答）を待つ間に購読が切れた・次の世代になったときは、照合した世代の値を入れない。応答の後に購読の様子を読み直し、同じ世代がまだ有効なときだけその世代の最新の値で Live と値を入れ、そうでなければ最新の様子（未接続、または次の世代の照合）を当てる（捨てられた購読の値で発報・復帰を保存しないため、同）。tagclient の状態は watch なので短い切断を見落とすことがあり、そのときは結び直しと同じ扱いにする。次の世代が見えたら照合（status の応答）を待つ前に未接続を入れて前の世代の待ちを消し（全 condition を初期値待ちに戻す）、照合が済んだら Live と今の値を全部入れ直す。Live のままだと照合の間に前の世代の on/off delay が満了し、新しいスナップショットと食い違う発生・復帰を保存しうるため（PR #1484 の Codex の指摘。`banto-alarm` の口は足さず、通信の状態の入力で表す）。tagclient は ping の途絶も普通の切断として返すので、`receiveLost` は今は使わない。
  - **保存に失敗した入力を捨てない**（P3a のレビューの残り）: 値はタグごとに最新の 1 つ、通信の状態はまだ当たっていない並びを持ち、次の入力の前と 1 秒ごとに入れ直す。通信の状態は最後の 1 つで置き換えない。保存できなかった切断（評価不能）の境目は捨てずに保ち、後から来た Live はその後ろに並べ、切断を、それが届いた時刻で当ててから当てる（Engine が Live のまま Live だけを当てると前の接続の待ちが消えず、通信断をまたいで満了して早すぎる・偽の発生・復帰を生み、印も付かないため。PR #1484 の Codex の指摘、2026-12-09）。境目が残る間は値・待ちの満了・ACK を当てず、`store_error` も消さない。並びは `[評価不能]`・`[評価不能, Live]`・`[Live]` にまとめる（評価不能が続いたら時刻は最初、種類は最後のもの）。`hub.rs` の次の世代の前の合成の切断も同じ口を通る。通信の状態が変わったらそれより前の値は捨てる（つながったら今の値をまとめて入れ直すため）。P3a の「保存の異常を消す条件」に重ねて、`store_error` を消すのは「捨てた入力が無い」かつ「持っている入力が残っていない」かつ「実際に書けた、または持っていた入力（かそれを置き換えた同じタグの新しい値・新しい通信の状態）を照合し直し終えた」ときだけ。照合し直しは書くものが無くても終えたとみなす（値が変わらなくても復旧の後に判定し直してから消す）。入力の口（`apply`）の値・通信の状態は持つので「捨てた入力」に数えない。ACK は持たず呼んだ人に失敗を返し、condition は未確認のまま見えるので、これも数えない（数えると下ろす機会が無い）。`process` を直接呼んで失敗した入力だけが P3a のまま「捨てた入力」になる。
  - **起動の直後は未接続から**（P3a のレビューの残り）: 定義があれば、起動の直後（Hub につながる前）は Engine 単位の未接続にする。理由: 復元した condition はどれも初期値待ちで判定できないのに、status が「動作中」と出ると、Hub に一度もつながらない設定の誤りに気づけない。履歴にも「起動から Hub につながるまで判定していない」区間が残る。代わりに起動ごとに 2 件（未接続の始まりと終わり）イベントが増えるが、起動は稀で session の行も起動ごとに増えるので受け入れる。つながった最初の値での発生・復帰には上の印が付く（警報サーバーが止まっていた間に変わったもの）。
  - **照合し直し（`reconciling`）**（PR #1484 のオーナーの再レビュー、2026-12-09）: 起動の直後と、Engine 単位の評価不能が明けたとき（Live を保存したとき。再接続・次の世代のたび、起動の後の最初の接続も同じ）に、定義が参照するタグを全部「照合し直しの対象」にする。タグは、その値の入力を判定して保存し終えたときに外れる。保存に失敗して持っている値は、入れ直して保存し終えるまで外れない。対象が残る間は `reconciling`（`pending_reconcile` が残りの数）、無くなったら `running`。Engine 単位の評価不能の間は `unavailable` で、`pending_reconcile` は出さない。Bad・未解決などで評価できない点も、その値を判定して保存したら照合し終えたとし、`unavailable_conditions` の数に出す（接続の状態と混ぜない）。
- **再起動を挟んでも、Hub の値と照合し終えるまで復旧済みにしない**（オーナーの受入、2026-12-09）: 起動の直後は Engine 単位の未接続（上）で、復元した condition はどれも初期値待ち。`hub_id` を照合し終えて Live を保存したところで Engine 単位の未接続が明け、続けてその世代のスナップショットの値を入れ直す。各 condition は、その値を判定して保存し終えるまで初期値待ち（判定しない）のまま。保存に失敗した値は持って入れ直し、照合し直して保存し終えるまで `store_error` を消さない（上の「保存に失敗した入力を捨てない」）。照合し直しの間は status の `engine.state` を `reconciling` にして、終わった状態（`running`）と見分ける（PR #1484 のオーナーの再レビュー。前の版では Live の保存の時点で「動作中」になり、外から見分けられなかった。この直しで解消）。
  - **既知の制約: 障害の間に起きて終わった短い発報は戻せない**（オーナーの受入、2026-12-09）: 未接続・保存の失敗の間に発報して復帰まで終わったものは、つながり直した・書けるようになった後に最新の値で判定し直しても現れない（最新の値しか届かないため）。§3.3 の「取りこぼしの限界」と同じ型で、§11 の U5（短い発報の取りこぼし。第 1 段階は受け入れ、第 2 段階のリングで補う）につながる。
- **保持**: 短い期間だけ（案: 90 日。件数の上限も付ける）。長く残すのはヒストリアン（を組み込んだホスト、A5）。SCADA Host ができるまで、SCADA の現場の履歴はこの短期の保持が上限になる。値は U11。

### 7.2 発生元の値（A6）

- 警報サーバーの出来事: 発生元 `alarmServer`、設置の id に `hub_id`。
- 記録計の上下限の印: `recorder`（記録計の側）。
- 種類（発報・復帰・ACK・評価不能の始まりと終わり・定義の適用など）の値の一覧は、#1306 §10 の出来事の形を固めるときに合わせて決める。

### 7.3 長期の履歴（ヒストリアンの出来事の Parquet）

方針（#725 の 8）は「日を締めたら共通の書き出しを通して出す」。誰が書くかは 2 通りあり、**U12 は a′ に決定（2026-12-09 オーナー）**。a′ は旧案 a の「ChronoGazer」を「ヒストリアンの部品（を組み込んだホスト）」に読み替えたもの。

| 案                                                 | 内容                                                                                                                                                                 | 長所                                                                              | 短所                                                                                                                  |
| -------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| a′. ヒストリアンの部品が引き取って書く（**決定**） | ヒストリアンの部品（を組み込んだホスト。今は ChronoGazer、後で SCADA Host）が警報サーバーの古い順の口をカーソルで読み、出来事の正本に入れ、締めた日を Parquet にする | 記録の持ち主が 1 つ（ヒストリアン）。別の PC でも動く。警報サーバーが重くならない | ホストが止まっている間は警報サーバーの保持が頼り。SCADA Host ができるまで、SCADA の現場の履歴は短期の保持が上限になる |
| b. 警報サーバーが自分で書く                        | 警報サーバーが `banto-tarchive` で同じ形の Parquet を自分のフォルダへ書く                                                                                            | ヒストリアンのホストが無くても残る                                                | 長期の置き場が 2 つになる。警報サーバーに書き出しの重さが入る                                                         |

- どちらでも、イベントの重複を除ける id で二重取り込みを防ぐ。**長期の保存と出来事の置き場は、警報サーバーの第 1 段階では作らない**（ヒストリアンの H2・H3 で作る。第 1 段階は短期の履歴だけで受入できる）。
- **a′ の追いつき方の契約**（#1479 のオーナーのレビュー、2026-12-09）: 引き取る側（ヒストリアンのホスト）は、最後に保存した通番より後を `GET /api/v1/alarms/events?after=` で**古い順**に取り、**取り込んだイベントの保存とカーソル（履歴の id と最後の通番）の更新を 1 つのトランザクションで確定**する。カーソルは配信の session id に結び付けない（警報サーバーのふつうの再起動では同じ履歴の id のまま続きを取る）。保持期限・件数の上限を超えて未取得の分が消えた（通番の範囲の欠け）、または警報サーバーの履歴が作り直された・置き換えられた（履歴の id が違う。そこから先は新しい履歴の最初から取る）ときは、両者を区別してヒストリアンの出来事に**欠け（範囲と理由）を明示**し、その期間を「全部取得済み」にしない。重複を id で除くだけでは欠けが見えないため。**サポートする復元（`restore`）では履歴の id が変わる**（同じ履歴の id のまま古い控えに戻すと、取り手のカーソルの後に振り直した通番が黙って抜けるため。§6「P4c-2 で決めたこと」）。取り手は旧い履歴を上書きせず、新しい履歴として最初から取り、共通の部分はイベントの id で重複を除く。画面用の「新しい順」の履歴の口とは別の口にする（P4c-2 で作った。欠けと作り直しの返し方は §6「P4c-2 で決めたこと」）。長期の保存そのものは第 1 段階の実装の外。

### 7.4 帳票 #1232 段 4 との関係（出来事の置き場の整理）

[report-design.md](../chronogazer/report-design.md) の段 4 は、完成版の「元が変わった」印と「7 日たっても完成できない」の知らせを出来事として出す。出来事の持ち主を次のように分ける（案、U14）。

| 出来事                                     | 書き手と正本                                           | 発生元         |
| ------------------------------------------ | ------------------------------------------------------ | -------------- |
| 運転の警報（発報・復帰・ACK など）         | 警報サーバー（短期の正本）→ ヒストリアン（長期、§7.3） | `alarmServer`  |
| 記録計の上下限の印                         | 記録計（ヒストリアンの出来事の置き場へ）               | `recorder`     |
| 帳票の印・知らせ、接続・収集の出来事、メモ | ヒストリアン（#1306 §10 の出来事の正本）               | 記録計の側の値 |

- 帳票の知らせは確認（ack）の要る警報にしない。警報サーバーは帳票を知らない。
- 帳票の知らせをメールで送りたくなったら、警報サーバーの外部への知らせの段で考える（第 1 段階の外）。

## 8. 暫定 Engine（temp-scada）からの切替（#725 の 9）

承認された原則: **状態は引き継がない・旧い DB は読むだけで残す・設置の id ごとに運転の正本は 1 つ・切替の前に未確認を残さない**。

- **表示の切替と、判定の正本の切替を分ける**（#1479 のオーナーのレビュー、2026-12-09）。端末の設定で旧い Engine を止めてから新しい側へ適用する順だと、適用に失敗すると判定が止まったままになり、別の端末の旧い Engine が残れば二重の判定になる。未確認 0 を見た直後に旧い側で発報する余地もある。
- **手順の案**（`hub_id` ごと）:
  1. **事前の検証**: 警報サーバーへ定義を渡して検証だけ行う（`PUT /api/v1/definitions/{hubId}?validate=only` の案）。版・hash・タグの照合が通っても**有効にしない**。失敗したらここで止め、旧い側はそのまま動く。
  2. **旧い側の停止の確定**: `hub_id` に属する全部の端末の暫定 Engine を止め、止めた後に未確認が 0 であることを確かめる（止めた後なので、確かめた直後の新しい発報は起きない）。未確認が残れば旧い側を再開して切替を断る。全部の端末が止まったことを確かめる手段（各端末の応答・`hub_id` の登録）は temp-scada の設計と合わせる（推測）。
  3. **新しい側の開始**: 検証済みの定義を有効にし、初期値待ちから判定を始める（今発報中のビットは新しい回として発報する）。
  4. **表示の切替**: 端末の一覧・ACK を警報サーバーへ向ける。
- **途中で失敗したときの戻り先**: 1 で失敗 → 何も変えない。2 で失敗（止められない端末がある・未確認が残る）→ 止めた端末の暫定 Engine を再開し、新しい側は有効にしない。3 で失敗 → **新しい側が無効だと確かめられたときだけ**旧い側を再開する。有効にする要求の応答が失われた・時間切れなど、新しい側の状態が分からないときは旧い側を再開せず、切替を「保留」にして、同じ切替の操作（同じ操作の id）を問い合わせ直して結果を確かめる（有効なら 4 へ進む、無効なら旧い側を再開する）。保留の間は判定が止まることを画面に出す。4 で失敗 → 判定は新しい側で続け、表示だけを直す（旧い側は再開しない。二重の判定を避ける）。
- **二重の正本を避ける条件（案）**: temp-scada の端末は、同じ `hub_id` に警報サーバーの**有効な**適用済みの版があれば暫定 Engine を起動しない（`GET /api/v1/definitions/{hubId}` で確かめる）。警報サーバーの側からは暫定 Engine の存在が見えないので、確かめるのは temp-scada の側（推測。temp-scada の設計と合わせる）。
- **戻し方（案）**: 警報サーバーの適用を外す（`DELETE /api/v1/definitions/{hubId}`、condition を「適用の解除で終了」として閉じる）→ temp-scada の暫定 Engine を起動し直す。警報サーバーの履歴は読むだけで残す。
- **旧い履歴の参照**: temp-scada の旧い警報 DB は temp-scada の画面で読むだけ。警報サーバーへ移さない。
- **受入**: 未確認が残っていると切替を断る、切替の後に同じ発報が 2 つの一覧に出ない、戻した後に暫定 Engine が初期値待ちから判定する。**2 つの端末で**、切替の直前の発報と、適用の誤り（3 の失敗）をそれぞれ起こし、旧い側の未確認が消えず、二重の判定も起きないこと。加えて (a) 新しい側を有効にした直後に応答が失われる（実際は有効になっている）→ 旧い側を再開せず保留になり、問い合わせ直して 4 へ進むこと、(b) 切替の途中で、止めた旧い端末が再起動する → 有効な適用済みの版を見て暫定 Engine を起動しないこと（2 の後・3 の前に再起動したときは、切替が終わるまで起動を待たせる手段も要る。temp-scada の設計と合わせる）。
- 未決: 切替の操作をどちらの画面に置くか、戻した後の警報サーバーの適用済みの写しを残すか消すか（U13）。

## 9. 第 2 段階 PLC イベントリング（要点と未決だけ）

- **流れ**: Hub が既設の SLMP/TCP でリングの領域を定周期で読み、**同じ読み取りのブロック**を品質・読み取りの時刻と一緒に警報サーバーへ渡す。警報サーバーは PLC で確定した発報・復帰・一般のイベントをそのまま取り込む。UDP の待ち受けは前提にしない。
- **重複の除き方**: (Hub の設置・PLC の接続・局・警報・セッション・連番) を鍵にする。イベントと読み取りの位置を同じトランザクションで保存する。
- **補い**: 再接続・警報サーバーの再起動の後、保存した位置から読み直して補う。リングが上書きされて回収できない区間は「欠け」として明示する。PLC の発生時刻と受信の時刻を分けて持つ。
- **警報点ごとに入力の方式を 1 つ**（ビットかリング）。一覧・履歴・ACK は同じ形（temp-scada#480）。
- **未決（第 2 段階に入る前に）**: リングの形（ヘッダ・1 件の並び・セッションの印）を誰が決めるか（標準の形を出すか案件ごとか）、Hub がブロックを「1 回の読み取りのまま」渡す口（今の Hub の購読はタグごとの値なので新しい口が要る。Hub の役目「値を配るだけ」の中に収まるかの確認）、状態機械に「PLC で確定した発報・復帰」を入れる入力の足し方。

## 10. 段取り（第 1 段階）

各段は小さな PR にする。受入は Rust の試験（仮想 PLC と Hub を使うものは結合の試験）で確かめる。

| 段  | 中身                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | 受入                                                                                                                                                                                                                        |
| --- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| P0  | この設計書                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | §11 の先頭の未決（U1〜U4）にオーナーの答え                                                                                                                                                                                  |
| P1  | `crates/banto-alarm`（`scada-alarm` を写して名前を改める、fixture も）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `alarm-cases.json` の全例が通る。入出力に依存しない                                                                                                                                                                         |
| P2  | 警報サーバーの骨組み（`core`・`host`、設定・データの置き場・SQLite の migration・起動と終了・`/api/v1/status`）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | 起動して止まる。二重起動を断る（`banto-instance-lock`）                                                                                                                                                                     |
| P3a | 判定を回す部分と保存（差し替えのきく入力の口 → 状態機械 → イベントと最後の状態を同じトランザクションで保存 → 書けたら確定）。起動のときに最後の状態から復元。定義は仮のファイル（P5a で消した）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | 発報・復帰・遅延・初期値待ち・stale/bad の評価不能・通信断で直前の状態を保持・DB に書けなければ確定しない・再起動の後に最後の状態から復元（再発報と ACK の回を混同しない）                                                  |
| P3b | Hub の購読の配線（tagclient の購読 → P3a の入力の口）、`hub_id` の照合、通信断・再接続のときの照合、保存に失敗した入力の入れ直し、起動の直後は未接続（§7.1「P3b で決めたこと」）。実装済み〔2026-12-09〕                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | 再接続で照合・`hub_id` が違えば判定しない・保存の失敗の後に入れ直して判定する・tagclient の口を差し替える試験（`tests/hub.rs`）と Hub を立てる結合の試験 1 本（`tests/hub_integration.rs`。PLC は無く `hub_id` の照合だけ） |
| P4a | 認証・権限・API キー・監査。2026-12-12 に共通認証 I3（U1 の b）へ切り替えた。§6 参照                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | 詳細は未認証なら 401、権限なしなら 403。Hub の権限付与後にログインして読める。発行元の停止中も API キーで読める。ACK の本人はセッションの証明から取る（`tests/auth.rs`）                                                    |
| P4b | snapshot と変化の配信（WebSocket）（§6「P4b で決めたこと」）。実装済み〔2026-12-09〕                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | 連番の飛びで取り直す                                                                                                                                                                                                        |
| P4c | ACK・履歴の API、古い順の追いつきの口 `GET /api/v1/alarms/events?after=<履歴の id>:<通番>`（§6・§7.3）。P4c-1（ACK の口）実装済み〔2026-12-09〕（§6「P4c-1 で決めたこと」）。P4c-2（履歴・追いつきの口）実装済み〔2026-12-09〕（§6「P4c-2 で決めたこと」。保持の削除は U11 を決めてから）                                                                                                                                                                                                                                                                                                                                                                                                 | 見ている回だけ ACK（別の回は断る）、権限の無い ACK を断る、履歴のカーソル、古い順の追いつき（履歴の id ＋通番。通番の欠けと履歴の作り直しを区別して返す）                                                                   |
| P5  | 定義の適用の API（§5）。P3 の仮の読み込みを消す。P5a（適用の口・版と hash の照合・condition の終わり・購読の差し替え・仮のファイルの撤去）実装済み〔2026-12-09〕（§6「P5a で決めたこと」）。P5b（別の Project への引き継ぎの口）実装済み〔2026-12-09〕（§6「P5b で決めたこと」）                                                                                                                                                                                                                                                                                                                                                                                                          | 版と hash の照合、別の Project を断る、定義の変更で condition を終える                                                                                                                                                      |
| P6  | 一巡の受入: Rust 仮想 PLC（`banto-plc-sim`）→ Hub → 警報サーバー → temp-scada の通常 Runtime（temp-scada#480 の側の実装と合わせる）。**P6a（このリポジトリの一巡の試験 `tests/e2e_plc_sim.rs`、試験の取り手が Runtime の代わり）実装済み〔2026-12-09〕**（§6「P6a で決めたこと」）。残りは **P6b**（temp-scada の通常 Runtime、temp-scada#480 の第 1 段階）                                                                                                                                                                                                                                                                                                                               | 1 警報点で発報・復帰・ACK、通信断（`banto-plc-sim` の `faults`）と再接続、Runtime を閉じている間の判定と履歴、警報サーバーの再起動の後の履歴                                                                                |
| P7  | サービス化（Windows サービスの登録・インストーラ）。**P7a（サービスの登録と実行 `install`・`uninstall`・`run-service`、保護された既定の置き場 `%ProgramData%\BantoAlarmServer\` と `prepare-place`、`join-identity` の非表示の入力）実装済み〔2026-12-09〕**（§6「P7a で決めたこと」）。**P7b-1（Hub への接続の規則）・P7b-2（TLS の身元 `prepare-tls`・`tls-fingerprint`・設定の `[tls]`）・P7b-3（TLS の待ち受け `tls_listen`・LAN への bind・期限）実装済み〔2026-12-09〕**（§6「P7b で決めたこと」）。**P7c-1（temp-scada のインストーラへの同梱の手順）実装済み〔2026-12-09〕**（§6「P7c で決めたこと」）。残りは **P7c-2**（サービスの一巡の試験を CI へ）・**P7c-3**（実機の受入） | サービスで P6 と同じ一巡。Windows の配布では平文の入力ファイルを残さずに済む非表示の入力も受入に含める（2026-12-09 オーナーのレビュー）                                                                                     |

- P3〜P5 の試験は、Hub を立てずに tagclient の口を差し替える形と、Hub を立てる結合の試験の両方を持つ（推測: Hub の結合の試験は時間がかかるので最小に）。
- **上流の対応**: banto v13.0.0 で参加に必要な部品が揃った。
- **temp-scada の側**（temp-scada#480）: Project の定義の編集の欄（警報の id・タグ・発報極性・文言・優先度・遅延）、通常 Runtime の一覧・履歴を警報サーバーへ、ACK を警報サーバーへ、ブザーは端末で。

## 11. 未決（オーナーに聞く）

最初の実装（P1〜P3）の前に決めないと進めないものを先頭に置いた。

| #   | 決めること                                       | 選択肢                                                                                                                               | 案（推奨）                                                                                                                                                                                                                                                                                 |
| --- | ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| U1  | ACK の本人確認                                   | a. 自前の利用者 / b. 共通の発行元の署名を検証 / c. キーと申告                                                                        | **I3 で a から b に切替（2026-12-12）**。#1527 のキーと申告の経路は警報サーバー側で実装済み。                                                                                                                                                                                              |
| U2  | `banto-alarm` を #1209 より先に移すか（P1 の前） | a. 芯だけ先に移す / b. #1209 の着手まで待つ                                                                                          | **決定（2026-12-09 オーナー）: a**。警報サーバーが先に要る。SCADA 本体の着手とは独立                                                                                                                                                                                                       |
| U3  | アプリと crate の名前（P2 の前）                 | `banto-alarm-server`・`alarm-server`・ほか                                                                                           | **決定（2026-12-09 オーナー）**: `apps/banto-alarm-server`（実行ファイルも `banto-alarm-server`）、芯は `crates/banto-alarm`                                                                                                                                                               |
| U4  | 最初の形（P2 の前）                              | a. 画面の無い常駐（コンソール／サービス）/ b. Hub と同じくデスクトップ版（Tauri）も最初から                                          | **決定（2026-12-09 オーナー）: a**。コンソールで動かし、Windows サービスの登録は P7。Tauri は作らない。設定と状態は API と temp-scada の画面から                                                                                                                                           |
| U5  | 取りこぼしをどこまで受け入れるか（P3 の前）      | a. 第 1 段階は受け入れ（ビットは PLC が保持する前提を案内）/ b. tagclient・Hub に配信の通番つきの変化の流れを足す                    | **a**。短い発報の取りこぼしは第 2 段階のリングで補う。b は別の Issue                                                                                                                                                                                                                       |
| U6  | 第 1 段階の判定の種類                            | a. 警報ビットだけ / b. 上下限も（状態機械は持っている）                                                                              | **a を受入の範囲に**。上下限は受けられる形を残すだけ（P5a は a で実装。上下限は `unsupported` で断る）                                                                                                                                                                                     |
| U7  | 転送の方式                                       | a. REST＋WebSocket（Hub と同じ）/ b. gRPC / c. ほか                                                                                  | **a**。Hub・tagclient の作りを流用できる                                                                                                                                                                                                                                                   |
| U8  | 定義の hash の正規化                             | a. 定義の列を正規化した JSON（鍵の順・数の表記を固定）の SHA-256 / b. Project の側の hash をそのまま信じる                           | **a**。両方が同じ規則で計算して照合する（P5a はこの案で実装: RFC 8785 と同じ正規化。§6「P5a で決めたこと」。オーナーの確認待ち）                                                                                                                                                           |
| U9  | 文言・優先度だけの変更で回を終えるか             | a. 終えない（表示だけ更新）/ b. 終える                                                                                               | **a**。タグ・発報極性・遅延の変更は終える（P5a はこの案で実装。オーナーの確認待ち）                                                                                                                                                                                                        |
| U10 | scada-design §11.6 の host の注記                | a. この設計の PR で注記を足す / b. #1209 のときに直す                                                                                | **a**（1 行の注記で矛盾を残さない）                                                                                                                                                                                                                                                        |
| U11 | 短期の履歴の保持                                 | 日数・件数                                                                                                                           | **90 日・100 万件**（推測の値。実案件の件数で見直す。種別ごとに分けるかも決める〔#1659〕）                                                                                                                                                                                                 |
| U12 | 長期の履歴を誰が書くか（§7.3）                   | a′. ヒストリアンの部品（を組み込んだホスト）が警報サーバーの古い順の口から引き取る / b. 警報サーバーが書く                           | **決定（2026-12-09 オーナー）: a′**。承認の文言は「警報サーバーが出す」なので記録し直す（#725 にコメント）。SCADA Host ができるまで、SCADA の現場の履歴は警報サーバーの短期の保持（案 90 日・件数の上限）が上限。追いつき方の契約（古い順・保存とカーソルを一緒に確定・欠けの明示）は §7.3 |
| U13 | 切替の操作の置き場と戻した後の写し（§8）         | 切替: temp-scada の画面 / 警報サーバーの API。写し: 残す / 消す                                                                      | **temp-scada の画面から API を呼ぶ。戻したら写しは消す**（残すと「正本が 2 つ」に見える）                                                                                                                                                                                                  |
| U14 | 帳票 #1232 段 4 の知らせとの関係（§7.4）         | 段 4 の「元が変わった」印と「7 日たっても完成できない」の知らせを、a. ヒストリアンの出来事にだけ書く / b. 警報サーバーの警報にもする | **a**。出来事の正本はヒストリアンの出来事の置き場（#1306 §10）。発生元の値（`recorder` を使うか帳票用の値を足すか）は #1306 §10 の形を固めるときに決める                                                                                                                                   |
