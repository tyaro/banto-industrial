# banto-tagclient 設計

作成日: 2026-08-29
状態: **2026-12-26: 離れた番地の複数のタグを PLC への 1 回の要求で書く `RestClient::write_together` を足した（§4.9、#1668）。2026-12-26: 複数のタグを PLC への 1 回の要求で読む `RestClient::read_tags_now` を足した（§4.8、#1670）。2026-12-25: 要求の順に書き、失敗したら止める `RestClient::write_sequence` を足した（§4.7、#1669）。PLC からその場で読む `RestClient::read_tag_now` を足し、書込みとの順序の契約を書いた（§4.6、#1670）。2026-12-05: ChronoGazer は #1324 段 5 で banto-tagclient の利用者ではなくなった（Hub 経由のつなぎを消し、OPC UA に替えた）。以下の ChronoGazer の記述は alpha.6 までの記録。利用者は Hub のシェルの health probe・Sink・SCADA の設計。2026-11-26: Live・Unbound の間はアプリ層の `ping` で接続の生存を見張り、期限までに何も受信が無ければ切って再接続に乗せる（`RestClient::with_liveness`、既定 10 秒・5 秒、#1294）。2026-11-26: 書込みの `Err` から Hub の理由の code・`audit_id`・`correlation_id` を読めるようにし（`WriteErrorDetail`、`Error` は `Copy` でなくなった）、502 `write_failed` を新設の `ErrorKind::WriteFailed` に分けた（#1293）。2026-11-19: §4.4 の書込みを SCADA 向けの契約に合わせて実装した（#1202）。2026-11-18: §4.4 の書込みに SCADA 向けの変更（#1177、2026-11-18 オーナー決定、tag-server-design.md §6.6）を足した。#682（2026-10-31〜11-01、PR-1〜PR-3 で実装。§3.1・§4・§5 は反映済み）: 部分 Binding 解決（未解決名があっても解決できた名前だけで購読し、未解決は個別診断）と、同一世代の catalog / 解決結果 / current を 1 つの snapshot で公開する契約拡張は [banto-tagclient-partial-binding-design.md](banto-tagclient-partial-binding-design.md) が正。本書と食い違う所があれば同書を正とする。**
**2026-09-30 オーナー決定（docs/scada/scada-design.md §9.6）で、bindingと書き込みの同一性を
Hub内部の数値ID（`StableTagId`）から外部名（`external_name`）に変更した（§3.1・§4.4。
SDKと呼び出し側は追従済み）。改名でbindingがunresolvedになるのは仕様。**
**S4統合ゲート完了（2026-09-02）。S4a・W1完了（2026-09-01）**。
S4統合ゲートの5項目（本書§7冒頭）はすべて済んだ。依存グラフ・license/保守状況・
Windows配布バイナリ増分・workspace feature整合の実測は§7.1、**5（Hubのrelease tag
への固定）は 2026-09-02 オーナー決定で `v0.1.0` に固定**した（§7.2）。
LAN越しの接続確認は 2026-09-02 に完了（PR #225）した。**private appへの固定は、SDKを利用する非公開アプリがまだ存在しないため「利用アプリが出た時点で組み込み確認のissueを別途起票する」に読み替え、Issue #123 は 2026-09-06 オーナー決定でクローズした。**実機で判明したHubの挙動（on-change配信・書き込み直後の旧値）は§4.5に記録した（2026-09-06）。S1bのREST catalog/values transport、S2aの
Hub WS wire純粋解析・bounded pending map・latest-wins publish gate・非LIVE current抑止に加え、
S2b-1の認証付きWebSocket handshake、S2b-2aのon_change subscribe送信と1フレーム受信、
S2b-2bのcrate-private単一世代worker・tokio watchによるlatest snapshot配信・atomic publishを
実装した。S3aでは公開Handle、worker所有権、明示shutdown、Drop時の非同期処理なしabortを
実装した。S3b-1ではcatalog起点の逐次再接続、指数backoff、停止割り込みを実装し、S3b-2ではconfig_changed再bind、revision/runtime metadataの再解決、coalesceを実装した（2026-08-31）。
S4aでは、資格情報を複製せず旧世代を停止・joinしてから置換RestClientで再開始する、消費型の公開`restart`を実装した（2026-09-01）。
S4b-1互換候補では、`origin/main` 509bf0e（Banto v1.4.0）との統合検証で
`tokio-tungstenite`を0.29系へ一本化できることをローカルに確認した。Issue #199の
解消は未push・未mergeの候補上の確認であり、Issue自体は完了扱いにしない。
**実Hub接続は2026-09-01に検証済み**（`docs/testing/real-machine-test-2026-09.md`、6項目すべて合格。
403/503の区別を含む）、**配布サイズは§7.1、release tagは§7.2で確定**した。
**private appへの固定は利用アプリの出現待ち**（上記）で、RTSPの別worktree/別履歴も含めない。
**#446（2026-09-25）**: banto-hub がストリームを close 1008 と理由文（#430 / #439）で閉じたとき、
close コードと理由文を捨てずに分類し（`close::classify_close`）、`unauthorized` + 理由ごとの
`last_error`（`key_revoked` / `key_expired` / `key_tripped` / `key_not_found` /
`credential_rejected`）で止まって**再接続しない**ようにした（§4 の分類表・§5 の状態機械）。
**#589（2026-10-15）**: 1回のREST呼び出し（catalog・値snapshot・書き込み。workerの再接続時の取得を含む）の上限を、opt-inの`RestClient::with_request_timeout`で足した（時間切れは`transport`）。既定の`new`は上限なしのままにする。既定に上限を入れると、外側に自分の期限を持つ利用側（ChronoGazerのHub操作の15秒）がSDKの`transport`で先に失敗し、期限切れの理由を失うため。使うのはbanto-hub-sink（10秒）だけ。
**W1（2026-09-01）**では、Issue #123の残スコープだった単一タグ書き込み
（`RestClient::write_tag`）を実装した。`POST /api/v1/values/{tag}`を1回送るだけで、
`worker.rs`の再接続・backoff機構には一切乗せない（自動再送をしない、§4.4のオーナー決定）。
当初はstable IDから外部名を都度re解決していたが、2026-09-30に外部名を直接受け取る形へ
変更した（catalogは取得しない、§4.4）。バッチ・レシピ書き込みは
実装していない（同§のオーナー決定）。
**2026-09-14/15追記（#335）**: `ValueSource`に`Computed`（`"computed"`）・`Db`（`"db"`、
既存ギャップ対応）を追加（§4.4付近の型定義）。Hub側は2026-09-15オーナー決定で外部への
読み取り出力をシミュレーションでゲートしなくなったため、`derived_simulation`は抑止
フラグではなく情報ラベルとして扱うこと（`docs/hub/tag-server-design.md` §4.2参照）。
設計時参照baseline: `b9552627a86015b354b3c5651184fb108ba89e44`
実API確認日: 2026-08-30（`apps/banto-hub/core/src/rest.rs` / `stream.rs`）、
書き込み経路は2026-09-01に`apps/banto-hub/core/src/rest.rs`の`v1_write_value`・
`apps/banto-hub/core/src/write_path.rs`の`execute_write`/`WriteRejection`で再確認

---

## 0. 目的と非スコープ

`banto-tagclient` は、アプリケーションが banto-hub のcatalogから安定IDでタグを
解決し、現在値を取得・購読・（単一タグに限り）書き込みするための Rust crate である。
PLC、Modbus、SLMPへは直接接続しない。タグ定義と品質判定の一次ソースは常に banto-hub
とする。

初版の対象は次に限る。

- RESTによるcatalogと明示タグの初期snapshot取得
- WebSocketによる`on_change`購読と`config_changed`検知
- 外部名（`external_name`）を用いたbindingの解決・再解決
- 最新値優先のアプリ内状態配信と停止可能な接続ライフサイクル
- **W1（2026-09-01）**: 外部名を指定した単一タグのREST書き込み
  （`RestClient::write_tag`）。詳細・オーナー決定は§4.4。

次は初版の非スコープである。

- **バッチ・レシピ書き込み**（複数タグをまとめて1回で書く操作）: §4.4の
  オーナー決定（2026-09-01）により、実要件が出るまで見送る
- PLC直接接続、タグ設定の変更
- MQTT、gRPC、履歴照会、認可方式の変更
- OS keyring、Tauri command、画面、案件固有のタグ名・ID・接続設定
- 実機値が失われた場合のdemo値への自動フォールバック

## 1. 位置づけと境界

```mermaid
flowchart LR
	A[private Tauri adapter\nkeyring / UI] -->|endpoint + API key| B[banto-tagclient]
	B -->|REST catalog / snapshot| C[banto-hub]
	B -->|WebSocket on_change / config_changed| C
	C --> D[PLC / field devices]
```

- `banto-tagclient` はTauri、Svelte、OS keyring、案件設定を知らない。
- private側adapterがkeyringからAPI keyを取得し、SDKへ渡す。SDKはkeyringを所有しない。
- API keyは `Authorization: Bearer <token>` ヘッダだけで送る。URL queryへ入れない。
- S1b RESTは自動system/environment proxyを無効化し、設定endpointへ直接接続する。redirectも追従しない。
- endpointは初版では`http`/`ws`のみとする（`https`/`wss`は別設計）。URLは
  userinfo、query、fragmentを必ず拒否し、HTTP redirectも追従しない。hostは空でない
  DNS名またはIP、portは省略または1..=65535、pathはorigin-formの絶対path（必要なら
  `/api/v1`等の固定prefix）だけを許可し、pathに資格情報を置かない。SDKは接続先の
  scheme/host/port/pathをこの境界内で固定してREST/WSを組み立てる。
- SDKから返す接続状態、値、未解決状態は、UIが現在値と誤認しないよう区別する。

## 2. transport選定

初版はREST + WebSocketを採用する。

| 用途                          | transport                  | 理由                                                                                                             |
| ----------------------------- | -------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| catalog取得、明示タグの初期値 | REST                       | 再接続時も含め、要求と応答を明確に対応できる。                                                                   |
| 値の継続受信                  | WebSocket `on_change`      | 最新値を低遅延で更新できる。                                                                                     |
| binding再解決の契機           | WebSocket `config_changed` | bindingのrevision変更をHub変更なしで即時検知できる。                                                             |
| gRPC                          | 初版不採用                 | Hub側`ValueBatch`にrevision / `config_changed`相当がない。catalog pollingかproto拡張の設計が固まるまで保留する。 |

RESTだけの定期pollingは、rename・rebind・削除を検知するまでの遅延を作る。WebSocketの
`config_changed`を利用し、構成変更時だけcatalogを取り直すことで、この遅延を持ち込まない。

## 3. データ契約

### 3.1 binding

アプリは、Hubの外部名（`external_name` = `{connection}.{group}.{tag}`）とアプリ内の
binding keyを保存する。bindingの同一性は外部名であり、Hub内部の数値ID（`StableTagId`）は
bindingにも書き込みにも使わない。

```rust
pub struct BindingRequest {
	pub binding_key: String,
	pub external_name: String,
}

// Hubのwire形式（`CatalogTag.ids`）。bindingには使わない。
pub struct StableTagId {
	pub connection_id: i64,
	pub group_id: i64,
	pub tag_id: i64,
}
```

**2026-09-30 オーナー決定（docs/scada/scada-design.md §9.6）**: 従来の「アプリは案件固有の外部名ではなく
stable IDを保存する」を撤回し、SCADA・ChronoGazer・Sinkなど全クライアントのBindingは購読も
書き込みも`external_name`で行う。根拠は、IDは削除→同名再作成やCSV再取り込みで変わり環境をまたいで
持ち越せないこと、Hubの公開契約（WS subscribe、`POST /api/v1/values/{tag}`、write scope、MQTT）は
すべて名前であること。**改名でbindingがunresolvedになるのは仕様**であり
（tag-server-design.md §4.1「リネームは破壊的変更」）、その名前は`resolution.unresolved`に載って値をcurrent扱い
せず（ほかの名前は購読を続ける。全件が未解決なら`unbound`。#682）、アプリが新しい名前を設定し直すまで復帰しない。削除→同名再作成は名前が同じなので、次の
再bindで自動的に解決される。`StableTagId`型と`CatalogTag.ids`はHubのwire形式なのでそのまま
残す（DB行の識別子など、bindingと無関係な用途に使ってよい）。public文書・fixtureに案件固有の
tag名、tag ID、接続情報を入れない。

要求`BindingRequest`の`binding_key`重複、要求`external_name`の重複、catalog内の`external_name`
重複は全てfail-closedとする。部分的にbindingを作らず、安定分類
`duplicate_binding_key` / `duplicate_requested_external_name` / `duplicate_catalog_external_name`
（実装では`invalid_bindings`または`invalid_catalog`の下位理由としてもよい）で返す。
catalogに無い外部名はfail-closedではなく、その要求だけが`unresolved`になる（§3.2）。

### 3.2 値と未解決

```rust
pub enum ValueQuality {
	Good,
	Stale,
	Bad,
}

pub struct TagValueSnapshot {
	pub binding_key: String,
	pub numeric_value: Option<f64>,
	pub quality: ValueQuality,
	pub source_timestamp_ms: Option<i64>,
	pub received_at_ms: i64,
	pub catalog_revision: u64,
	pub run_id: Option<u64>,
	pub collection_mode: CollectionMode,
	pub value_source: ValueSource,
	pub unresolved: Option<UnresolvedReason>,
}
```

`numeric_value: None`、品質、時刻、未解決理由を混同しない。`received_at_ms`はSDKが受信した
時刻、`source_timestamp_ms`はHubから来た値の時刻である。再bindingに失敗した既存値は
保持してよいが、`unresolved`を設定してcurrent値として扱わない。

REST catalog DTOはHubの`revision`, `run_id`, `collection_mode`と各tagの`value_source`を
保持する。REST values/snapshot DTOも応答の`revision`, `run_id`, `collection_mode`と
各値の`value_source`を保持する（Hub実装のwire名はsnake_case）。値側entryの
`value_source`をauthoritativeな値源情報として保持し、catalog側の表示情報で上書きしない。

```rust
pub enum CollectionMode { Configured, AllSimulation, Unknown(String) }
pub enum ValueSource {
	Real,
	Simulation,
	Computed,
	DerivedSimulation,
	Internal,
	Db,
	Unknown(String),
}
```

`value_source`の既知値は`real` / `simulation` / `computed` / `derived_simulation` /
`internal` / `db`（`computed`・`db`は2026-09-14/15、#335で追加 - `computed`は演算タグの
既定ラベル、`db`は外部DB連携(2026-09-06決定)由来のタグの既存ギャップ対応。
`derived_simulation`は「全PLCシミュレーション運転中、または演算タグの入力が実際に
シミュレーション中」だけの情報ラベルで、値の抑止は意味しない - 2026-09-15オーナー決定で
外部への読み取り出力はシミュレーションで一切ゲートされなくなった、
`docs/hub/tag-server-design.md` §4.2参照）。
未知値はraw値を保持した`Unknown(String)`として扱い、`Real`や実機のcurrentへ昇格させない。
`collection_mode`も未知値を`Unknown(String)`として保持するが、Unknownまたはcatalogと
valuesで異なる場合はcurrentを公開しない。catalogとvaluesは`revision`だけでなく
`run_id`（Optionの有無と値）と`collection_mode`も同一generationで一致しなければならない。
WS `data`にはrevision/source/run metadataがないため、最後に確定したREST snapshotの
metadataと、値側entryのauthoritativeな`value_source`をその接続世代へ固定する。
切断・再bindingでは必ずこのsnapshotを再取得し、旧世代のWS値を再利用しない。

## 4. 公開APIとエラー契約

S1bで確定した公開APIは次のとおりである。REST clientは自動system/environment proxyを無効化し、
設定endpointへ直接接続する（redirectも追従しない）。

```rust
pub struct RestClient { /* Endpoint + opaque SecretApiKey + reqwest Client */ }

impl RestClient {
	pub fn new(endpoint: Endpoint, secret: SecretApiKey) -> Result<Self>;
	// #589（2026-10-15）: 1回のREST呼び出しの上限はopt-in。`new`は上限なしのまま。
	pub fn with_request_timeout(endpoint: Endpoint, secret: SecretApiKey, timeout: Duration) -> Result<Self>;
	pub async fn fetch_catalog(&self) -> Result<CatalogSnapshot>;
	pub async fn fetch_values(&self, tags: &[&str]) -> Result<ValuesSnapshot>;
	// W1（2026-09-01、Issue #123）: 単一タグ書き込み。§4.4参照。
	// 2026-09-30: 外部名で書く（catalogは取得しない）。
	pub async fn write_tag(&self, external_name: &str, value: RequestedValue) -> Result<()>;
	// #1670: 収集を待たず PLC から読む。§4.6参照。
	pub async fn read_tag_now(&self, external_name: &str) -> Result<ReadNowValue>;
	// #1669: 要求の順に書き、失敗したら止める。§4.7参照。
	pub async fn write_sequence(&self, sequence: &WriteSequence, options: WriteOptions) -> Result<SequenceReport>;
	pub fn start(self, requests: Vec<BindingRequest>) -> Result<TagClientHandle>;
}

// `write`モジュール（W1）。
pub enum RequestedValue {
	Num(f64),
	Bool(bool),
}

pub struct TagClientHandle { /* private stop/state/task ownership */ }

pub struct TagClientState { /* state, optional current, optional last_error */ }

impl TagClientHandle {
	pub fn state(&self) -> TagClientState;
	pub fn state_watch(&self) -> tokio::sync::watch::Receiver<TagClientState>;
	pub async fn shutdown(self) -> Result<()>;
	pub async fn restart(self, replacement: RestClient) -> Result<TagClientHandle>;
}
```

`fetch_values`は外部タグ名を単一の`tags=name1,name2` queryへエンコードし、空リストでも
`tags=`を送る。タグ名にカンマが含まれる場合は通信前に`invalid_tag_selection`でfail-closed
する。S3aの`start`は要求をspawn・通信前に検証し、現在のTokio runtime上で単一世代workerを所有する
`TagClientHandle`を返す。handleはclone不可で、`state`/`state_watch`だけを公開し、明示的な
`shutdown().await`で停止通知・WebSocket close・worker joinを行う。DropはblockせずStoppedを
通知してbest-effort abortする。worker失敗時は`TagClientState::last_error()`へ安定分類を残し、
shutdownはそのエラーを返す。公開Handleによるcatalog起点の再接続・retry、rebinding、retry拡張はS3bで扱う。
`restart(replacement)`はhandleとreplacement clientを消費し、旧workerの停止・WebSocket close・join完了後に
同じbinding要求で新世代を起動する。旧`state_watch`はcleanな`stopped`で終わり、返却された新Handleの
`state_watch`を購読する。restart futureのキャンセル時は旧handleのDropが残存workerをabortし、replacementも
通常のDropで破棄される。旧taskの`JoinError`/panicは`transport`として返し、新世代を起動しない。

`SecretApiKey`は明示的なopaque wrapperとする。crate-private APIは
`SecretApiKey::new(String) -> Result<SecretApiKey, SecretError>`と、SDK内部だけが使う
`apply_authorization(request)`（Authorization bearer headerを設定する）であり、raw値を
返す`as_str`/`to_string`は提供しない。`Clone`, `Debug`, `Display`, `Serialize`,
`Deserialize`は実装せず、`TagClientConfig`やエラー、ログ、URLにも値を出さない。再利用が
必要なworker所有権は内部で限定的に管理し、呼出側へ複製可能なsecretを返さない。

エラーは文字列だけで判定しない。少なくとも次の安定分類を持たせる。

| 分類                                | 意味                                                                                                              | 再試行                                                                                   |
| ----------------------------------- | ----------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| `unauthorized`                      | 401/403または資格情報の拒否                                                                                       | 無限高速再試行しない。呼出側が資格情報を更新して再開始する。                             |
| `transport`                         | 接続、timeout、切断                                                                                               | bounded exponential backoffで再接続する。                                                |
| `protocol_error`                    | 不正JSON、期待外メッセージ、契約違反                                                                              | 接続を閉じ、backoff後にcatalogから再開する。                                             |
| `catalog_unavailable`               | catalog取得不能                                                                                                   | backoff後にcatalogから再開する。                                                         |
| `binding_unresolved`                | 購読名をHubが`unknown_tag`で拒否。catalogに無い名前は`unresolved`（全件なら`unbound`、#682）                      | rebindして再解決。対象値をcurrent扱いしない。                                            |
| `revision_mismatch`                 | catalogとvalues/snapshotのrevision不一致                                                                          | bounded retry。整合するまでcurrentを公開しない。                                         |
| `runtime_metadata_mismatch`         | revision/run_id/collection_mode不一致、または未知collection_mode                                                  | bounded retry。整合するまでcurrentを公開しない。                                         |
| `duplicate_binding_key`             | 要求`binding_key`重複                                                                                             | fail-closed。部分bindingを公開しない。                                                   |
| `duplicate_requested_external_name` | 要求外部名重複                                                                                                    | fail-closed。部分bindingを公開しない。                                                   |
| `duplicate_catalog_external_name`   | catalog内外部名重複                                                                                               | fail-closed。部分bindingを公開しない。                                                   |
| `invalid_endpoint`                  | 禁止scheme/URL部品、redirect応答                                                                                  | 再試行せず設定を修正する。                                                               |
| `invalid_tag_selection`             | カンマを含む外部タグ名（Hubの単一queryで曖昧になるため拒否）。`write_tag`は空・空白のみの名前も同様に通信前に拒否 | 入力を修正する。                                                                         |
| `stopped`                           | 呼出側の停止または正常shutdown                                                                                    | 再接続しない。                                                                           |
| `write_forbidden`                   | 書き込みHTTP 403（`not_writable`/`missing_write_scope`/`session_token_cannot_write`/`key_tripped`、W1）           | 設定・権限の問題。SDKは再試行しない。呼出側がタグ設定/APIキーscopeを直してから再度呼ぶ。 |
| `write_unavailable`                 | 書き込みHTTP 503（`writes_disabled`/`collection_not_running`、W1）                                                | 一時的なサーバー状態。SDKは再試行しない。呼出側の判断で後で再試行してよい。              |
| `write_rejected`                    | 書き込みのその他の拒否（404/409/422/429/501/502、W1）                                                             | リクエストの内容（タグ・値・timing）を直さない限り再試行しても成功しない。               |
| `key_revoked`                       | Hubがストリームをclose 1008 `api_key_revoked`で閉じた（#446）                                                     | 再接続しない（`unauthorized`で停止）。呼出側が新しいキーで再開始する。                   |
| `key_expired`                       | close 1008 `api_key_expired`（#446）                                                                              | 同上。                                                                                   |
| `key_not_found`                     | close 1008 `api_key_not_found`（#446）                                                                            | 同上。                                                                                   |
| `key_tripped`                       | close 1008 `api_key_tripped`（#446、管理者が解除すれば同じキーで戻る）                                            | 再接続しない（`unauthorized`で停止）。解除後の再開始は呼出側が決める。                   |
| `credential_rejected`               | close 1008 で理由文が上記以外（未知の理由、#446）                                                                 | 再接続しない（`unauthorized`で停止）。                                                   |

`Debug`/`Display`、エラー、ログにtokenを含めない。endpointについてもhost以外のpathや
資格情報を露出しない。secret wrapperは値を常にredactする。

### 4.4 書き込み（W1、Issue #123、2026-09-01）

`RestClient::write_tag(external_name, value, options) -> Result<WriteReceipt>`は
`POST /api/v1/values/{tag}`（tag-server-design.md §6「書き込み経路の安全設計」）を1回叩くだけの
単一タグ書き込みである（2026-11-19、#1202で`options`と戻り値を足した。下の「SCADA向けの契約」）。**catalogは取得しない**。外部名はHubの書き込み契約（パス、write scope）そのものの鍵
なので、呼び出し側が渡した名前をそのまま送る。空・空白のみ・カンマを含む名前は
`fetch_values`と同じ規則で送信前に`invalid_tag_selection`として拒否する。

**2026-09-30 オーナー決定（docs/scada/scada-design.md §9.6）**: 当初（W1、2026-09-01）は
`write_tag(stable_id, value)`とし、呼び出しの都度`GET /api/v1/tags`を取得して`stable_id`から
外部名を解決していた（キャッシュした名前を書き込みに使うと「解決した時点では正しかったが、
書く時点では別タグを指す」レースを埋め込むため）。これを撤回し、bindingと同様に外部名で書く。
根拠は§3.1のとおり（IDは削除→同名再作成やCSV再取り込みで変わる、Hubの公開契約はすべて名前）。
改名直後は旧名がHubに存在しないので**Hubが404を返し（`write_rejected`）、誤書き込みには
ならない**。

名前で区別できない唯一の場合は「改名の後に、旧名で別のタグが登録された」ときで、書き込みは
その別タグに届く。これは**SDKでは塞がず、方針として受容する**（2026-09-30 オーナー判断、
docs/scada/scada-design.md §9.6）。名前を契約にした以上、この状況は意図的な「削除→同名再作成」と
区別できず、区別すべきでもない。守りはHub側の既存機構に置く: タグごとの`writable` opt-in
（新規タグは既定で書けない）、呼び出し側のcatalogに対する型・writable照合、Hubの改名時の警告、
write監査。writeリクエストに期待catalog revisionを付ける拡張は**採らない**。旧設計が都度
catalogを取って塞ごうとしていたレースも同じ理由で受容し、SDK側でcatalogを取り直す方式には
戻さない。SDKは書き込みを再試行しない（下のオーナー決定2）。

**オーナー決定1: バッチ・レシピ書き込みは実装しない（2026-09-01）**。産業用途では
設定値一式をまとめて流すレシピ書き込みの実需要があるが、サーバー側の
「1書き込み = 1リクエスト = 1監査行」という設計の要（tag-server-design.md §6
log-before-write）と衝突する。監査行をバッチ単位でまとめるか値ごとに分けるか、
途中失敗時にどこまで書けたかをどう呼出側へ返すか、といった設計判断が必要であり、
実要件を見ずに決めると作り直しになる。よって単一タグ書き込みのみとし、需要が出てから
着手する。**2026-12-25（#1669）: 順番書き（§4.7）だけを足した。** Hubが件ごとに監査の行と結果を
返すので、上の2点が決まった。順不同の`/batch`は引き続き出さない。

**オーナー決定2: 書き込みは自動リトライしない（2026-09-01）**。読取・購読は
`worker.rs`の指数backoffで再接続するが、書き込みを勝手に再送するとPLCへの二重書き込み
になりうる（例: 「ONにする」書き込みの応答が失われた場合に再送すると、物理的に
二重動作しうる）。`write_tag`は`worker.rs`の再接続・backoff機構に一切乗らず、
`TagClientHandle`もworker taskも介さない - `RestClient`に対する1回の非同期呼び出しで
完結し、失敗は即座に呼出側へ返る。再試行するかどうかの判断は、この crate が持たない
情報（物理的な動作が実際に観測されたか等）を要するため、呼出側に委ねる。

**403と503の区別（オーナー指示）**: HTTP 403（`not_writable`/`missing_write_scope`/
`session_token_cannot_write`/`key_tripped`）は設定・権限の問題で、リトライしても解決
しない。HTTP 503（`writes_disabled`/`collection_not_running`）は一時的な
サーバー状態で、時間を置けば解消しうる（`simulation_write_rejected` は
2026-09-15 オーナー決定 #363 で撤去 — シミュレーションデバイスへの書き込みは
拒否されずシミュレータへ反映されるようになった）。この2つ
は意味も呼出側の対処も異なるため、`ErrorKind::WriteForbidden`（403）と
`ErrorKind::WriteUnavailable`（503）として区別する。それ以外の書き込み時拒否
（404/409/422/429/501。送る前に断られた物）は`ErrorKind::WriteRejected`へ集約する - リクエストの
組み立て自体を直さない限り再試行しても成功しない、という共通の性質でまとめている。
分類はHTTPステータスと、応答bodyの`error`コード（Hubが決めた固定の語彙）のみで行い、
`detail`文字列は使わない・ログにも出さない（`detail`はリクエスト由来の文字列を含みうる
ため、この crate の公開エラー面へ任意のサーバー文字列を持ち込まない）。bodyは16 KiBまでしか
読まず、読めない・大きすぎる・知らないコードは下の表の「既定」に落とす。

**誤りの詳細（#1293）**: HTTP の誤りの応答を受けたときだけ、`Error::write_detail()` が
`WriteErrorDetail`（`code()`・`audit_id()`・`correlation_id()`）を返す。機密を持たない約束は保つ:
`code` は `[a-z0-9_]` の 1〜64 文字のときだけ採り（逆プロキシの自由文は捨てる）、
`correlation_id` は応答の値がこちらが送った値と一致するときだけ採り、`detail` 欄は読まない。
送る前の失敗・送信の失敗（transport・タイムアウト）には付かない。`Error` は `Box` を持つため
`Copy` ではなく `Clone`（`kind()` は `&self`）。

**`WriteFailed` の意味（#1293 のレビュー、2026-11-26）**: 502 `write_failed` は「書込みは成立しなかった
（確定）」だけを表し、**機器へ送ったかどうかはこのコードでは区別しない**。Hub は PLC のセッションが無いとき
（収集の停止との競合）やドライバが送る前に断ったときも、何も送らずに 502 `write_failed` を返す
（`apps/banto-hub/core/src/write_path.rs` の `no_session_rejection`）。監査の行は送る前に作るので、
`audit_id` の有無でも区別できない。送る前と後を分ける要件は、Hub に明示の応答を設けてから契約にする。

**`ErrorKind`への3variant追加が既存の再試行判断に与える影響（確認済み、2026-09-01）**:
#212で`ErrorKind`の細分化を見送った理由は、`worker.rs`の`is_rebindable`/`is_retryable`
がその時点の値一覧を前提に再試行を判断しており、分割すると挙動が変わりうることだった。
今回追加した`WriteForbidden`/`WriteUnavailable`/`WriteRejected`はいずれも`matches!`の
明示列挙に含めていないため、`is_rebindable`（`RevisionMismatch`/
`RuntimeMetadataMismatch`/`BindingUnresolved`のみ真）にも`is_retryable`
（`Transport`/`ProtocolError`/`CatalogUnavailable`のみ真）にも該当せず、
両関数の戻り値は不変である。加えて書き込みは`worker.rs`のsupervisorループを一切
通らない独立経路なので、そもそも呼ばれる機会がない。`ErrorKind`が`#[non_exhaustive]`
であることも確認済みで、variant追加はコンパイル互換である。2026-11-19（#1202）に足した
`WriteUncertain`/`InvalidWriteOptions`も同じ理由で両関数に入らない（`KeyTripped`は#446で
既存。購読の1008 closeで使う`is_credential_rejection`の対象だが、書き込みの失敗はworkerを
通らないので影響しない）。

**SCADA向けの契約（#1177、2026-11-18 オーナー決定、tag-server-design.md §6.6。2026-11-19 #1202で実装済み）**:

- 署名は`write_tag(external_name, value: RequestedValue, options: WriteOptions) -> Result<WriteReceipt>`。
  `RequestedValue`に`Text(String)`を足した（Hubの文字列タグ向け。`Copy`は外れた）。互換は
  保っていない（オーナー方針: 破壊的変更してよい）。
- `WriteOptions`（`#[non_exhaustive]`、`Default`）は`with_correlation_id`（1〜64文字の
  `[A-Za-z0-9._:-]`）と`with_on_behalf_of`（1〜128文字、制御文字不可）を持つ。Hubと同じ規則で
  送信前に検証し、合わなければ`ErrorKind::InvalidWriteOptions`を返して何も送らない。値はログに
  出さない。指定しなければ要求のbodyに乗らない。
- `WriteReceipt`（`#[non_exhaustive]`）は`audit_id() -> Option<i64>`と`correlation_id()`を持つ。
  200は書き込み成功なので、bodyが読めない・形が違っても`Ok`（`audit_id`は`None`）にし、warnログだけ出す。
- 分類（失敗のbodyの`error`コード。「既定」はコードが読めない・知らないとき）。基準は「送っていないと保証できるか」で、保証できないサーバーエラーは結果不明（`WriteUncertain`）:

| ステータス               | コード                                                                                  | `ErrorKind`        |
| ------------------------ | --------------------------------------------------------------------------------------- | ------------------ |
| 401                      | -                                                                                       | `Unauthorized`     |
| 403                      | `key_tripped`                                                                           | `KeyTripped`       |
| 403                      | 上記以外・読めない（`not_writable`/`missing_write_scope`/`session_token_cannot_write`） | `WriteForbidden`   |
| 404/409/422/429/501      | -                                                                                       | `WriteRejected`    |
| 502                      | `write_failed`（成立しなかったと確定。送ったかは区別しない）                            | `WriteFailed`      |
| 502                      | `write_uncertain`・既定（リバースプロキシの502など。届いたか不明なので安全側）          | `WriteUncertain`   |
| 500                      | `audit_write_failed`（送っていない）                                                    | `Transport`        |
| 500                      | `internal`・既定（送ったか保証できない）                                                | `WriteUncertain`   |
| 503                      | `writes_disabled`/`collection_not_running`/`shutting_down`（Hubのコード。送っていない） | `WriteUnavailable` |
| 503                      | 上記以外・読めない（プロキシの503など。送ったか保証できない）                           | `WriteUncertain`   |
| 504・上に無いその他の5xx | -（プロキシが転送した後のタイムアウトなど。送ったか保証できない）                       | `WriteUncertain`   |
| リダイレクト             | -                                                                                       | `InvalidEndpoint`  |

- 送信の失敗（`reqwest::Error`）: `is_connect()`・`is_builder()`（要求を組み立てられず）は送っていないので`Transport`。それ以外
  （送信後のタイムアウト、応答の途中の切断）は要求を送り始めた後なので`WriteUncertain`。
  判定に使った性質（timeout/connect）は今までどおりwarnログに出す。
- 自動の再試行はしない（オーナー決定2のまま）。`WriteUncertain`を受けたら、再送の前に呼出側が
  物理的な状態を確かめる。

### 4.5 利用上の注意: 実Hubで確認したHubの挙動（2026-09-01 実機検証、2026-09-06 反映）

いずれも Hub の設計どおりで SDK の不具合ではないが、**SDK 利用者が最初に踏む**
ものなので、実機検証（`docs/testing/real-machine-test-2026-09.md` §9、Issue #123）で
判明した時点の申し送りを本節に記録する。

- **購読は on-change 配信である。** Hub 側の購読は
  `apps/banto-hub/core/src/subscribe_core.rs` の `Mode::OnChange` で、値も
  quality も変化しなければ WS フレームは **1つも来ない**。「購読したのに何も
  届かない」は静止した環境では正常であり、Live 到達後の初期値は REST snapshot
  （§5 の publish gate）で得る。購読が機能しているかを確かめるには、**別クライアント
  から値を変える**必要がある。
- **書き込み直後の読み取りは旧値を返しうる。** `RestClient::write_tag` は PLC への
  書き込み完了で成功を返すが、Hub の current 値は**次回ポーリングで更新される**。
  収集周期が 1000ms なら最大1周期ぶん遅れるため、書き込み → 即読み戻しで一致を
  期待する検証は失敗する。読み戻しは収集周期を跨いで行う（`real_hub_smoke` は
  この前提で待ち時間を入れている）。収集周期を待たずに PLC の値を読むには
  `read_tag_now`（§4.6）を使う。
- **書き込みは自動リトライしない**（§4.4）。PLC の観点から書き込みは冪等でなく、
  再送は二重書き込みになる。タイムアウト等で結果が不明なときの再試行判断は
  利用側が値を読み戻して行う。読み戻しには上記の周期遅れが効く。
- **生存信号（ハートビート）も `write_tag` で書く。** 専用の口は無く、Hub のタグの設定だけで
  決まる。周期・失敗したときの扱い・まとめ書きに混ぜない理由は
  [hub-heartbeat-write-design.md §11](../hub/hub-heartbeat-write-design.md#11-利用側のアプリへの説明段-32026-12-17)。

### 4.6 その場読み `read_tag_now`（#1670、2026-12-25）

`GET /api/v1/values/{external_name}/read-now` を呼び、Hub の収集キャッシュを使わず PLC から読む。
1 回の呼び出しは 1 要求で、自動の再試行はしない。worker の再接続とは別の経路。
複数タグを 1 回で読むのは §4.8。ワード列の範囲読みは無い。

```rust
pub async fn read_tag_now(&self, external_name: &str) -> Result<ReadNowValue>;

pub struct ReadNowValue { /* value() -> &ReadValue, t() -> i64 */ } // non_exhaustive
pub enum ReadValue { Num(f64), Bool(bool), Text(String) }           // non_exhaustive
```

- 名前の検査は `write_tag` と同じ。空・空白だけ・カンマ入りは、送る前に `InvalidTagSelection`。
- 待ち時間の上限は `with_request_timeout` を使ったときだけ付く。
- 200 の本文は 1 MiB まで読む。`tag` が要求と違う、`v` が数値・真偽・文字列以外、`q` が `good` 以外、
  `t` が無い、JSON でない、上限を超える場合は `ProtocolError`。本文の途中の切断と時間切れは `Transport`。
  値はログに出さない。

失敗の分類（コードは失敗の本文の `error`。404 だけは `kind` も見る。Hub は無いタグを
`{"kind":"not_found",...}` で返すため）:

| ステータス              | コード                                                      | `ErrorKind`        |
| ----------------------- | ----------------------------------------------------------- | ------------------ |
| 401                     | -                                                           | `Unauthorized`     |
| 403                     | `key_tripped`                                               | `KeyTripped`       |
| 403                     | 上記以外・読めない                                          | `ReadForbidden`    |
| 404                     | `not_found`                                                 | `ReadNotFound`     |
| 404                     | 上記以外・読めない（経路の無い古い Hub、プロキシ）          | `ProtocolError`    |
| 422                     | `not_plc_backed` / `invalid_address` / `invalid_word_range` | `ReadNotSupported` |
| 501                     | `read_unsupported_protocol`                                 | `ReadNotSupported` |
| 422 / 501               | 上記以外・読めない                                          | `ProtocolError`    |
| 503                     | `no_session`                                                | `ReadUnavailable`  |
| 503                     | 上記以外・読めない                                          | `Transport`        |
| 502                     | `read_failed`                                               | `ReadFailed`       |
| 502                     | 上記以外・読めない                                          | `Transport`        |
| 429・500・504・他の 5xx | -                                                           | `Transport`        |
| リダイレクト            | -                                                           | `InvalidEndpoint`  |
| 上記以外                | -                                                           | `ProtocolError`    |

ワード列は範囲なしで読めないので、`invalid_word_range` で `ReadNotSupported` になる。

**書込みとの順序の契約**:

**書込みの成功（200、`write_tag` が `Ok`）を受け取ってから出した read-now は、その書込みより後に
PLC から読んだ値を返す。書いたタグと読むタグが、同じ Hub の同じ接続にある場合に限る。**
根拠: Hub の broker は接続ごとに 1 タスクで、ジョブを到着順に 1 件ずつ、応答まで待って処理する。
read-now は収集のキャッシュを使わず、OPC UA の購読方式の接続でも直接 Read（maxAge 0）する。

約束しないこと:

1. 書いた値と同じ値が返ること（PLC のプログラムや別の書き手が間に変えることがある）。
2. PLC のプログラムが書込みに反応し終えていること。指示の bit を書いた直後の状態の bit は、
   次のスキャンの前なら古いまま。時間をおいて読み直すのは呼出側。
3. `WriteUncertain` の後の順序（遅れて届いた書込みが、read-now の後に効くことがある）。
4. 書込みと並行に出した read-now、別の接続・別の Hub を通る書込み。
5. 間に Hub の設定（タグの接続・アドレス）が変わったとき。同じ名前でも別の場所を読むことがある。

`t` は Hub が読み終えて応答を作った時刻（Hub の時計、ミリ秒 epoch）で、PLC が値を採った時刻では
ない。購読の値の `t`（採取時刻）とは意味が違う。1 件ずつの読取りなので、2 つのタグの read-now は
同じ瞬間の値ではない。モードの複数の bit を 1 件ずつ読んで食い違ったら、反映の成功と判断しない。

### 4.7 要求の順の書込み `write_sequence`（#1669、2026-12-25）

`POST /api/v1/values/sequence` を 1 回呼び、同じ接続のタグを要求の順に 1 件ずつ書かせる。1 件が失敗か
結果不明になったら、Hub は残りを送らない。口の契約と約束しないことの正は
[write-sequence-design.md](../hub/write-sequence-design.md)。

```rust
let sequence = WriteSequence::new()
	.then("plc1.fic101.MODEIN", RequestedValue::Num(3.0))
	.then("plc1.fic101.E_", RequestedValue::Bool(true))
	.only_if("plc1.fic101.E_", RequestedValue::Bool(false)); // 省ける
let report = client.write_sequence(&sequence, WriteOptions::default()).await?;
if !report.is_completed() { /* report.outcome() と report.writes() の state を見る */ }
```

- **先に `HubStatus::supports_write_sequence()`（`write_sequence_v1`）を確かめる。** 無い Hub は何も書かずに断る。
- **`Ok` は、全部書けたという意味ではない。** 途中で止まった・条件が合わない・断られた場合も `Ok` で返る。
- 自動の再試行はしない。
- 送る前に断る（`InvalidTagSelection`）: 0 件、同じタグが 2 回、`write_tag` が断る名前。件数の上限・条件の型・
  同じ接続かどうかは Hub が決める（`WriteRejected`、または `Rejected` の報告）。
- 200 の本文は厳密に確かめる。読めない、件数・順番・タグ名が要求と違う、知らない `outcome`・`state`、組合せの
  矛盾（条件を付けていないのに条件の `outcome` が来た、`current` の種類が条件と違う、など）は `WriteUncertain`。200 以外の 2xx も同じ。単票の書込み（200 なら本文が読めなくても成功）とは違う。
- 200 以外の分類は §4.4 の表と同じ。
- **結果不明の後に読み戻した値が前のままでも、「書かれていない」とは決められない。** `WriteUncertain`（時間切れを
  含む）の後も Hub は最後まで書くことがあり、合図の bit が後から立つことがある（§4.6 の約束しないこと 3 と同じ）。
  その要求に固有の PLC の応答や Hub の監査の行で確かめるまで、結果不明のまま扱う（監査の行は、確定するまで仮の `failed`。理由の無い `failed` は根拠にしない）。間に設定が変わると、同じ名前が
  別の場所を指すこともある。
- `with_request_timeout` は、Hub の 1 件ごとの上限の合計より長くする。
- Hub の `detail` の文は持たない（コードだけ。§4.4 と同じ）。

### 4.8 複数タグのその場読み `read_tags_now`（#1670、2026-12-26）

`POST /api/v1/values/read-now` を 1 回呼び、同じ接続のタグを、PLC への 1 回の要求と応答で読ませる。口の契約と
約束しないことの正は [read-now-together-design.md](../hub/read-now-together-design.md)。

```rust
pub async fn read_tags_now(&self, external_names: &[&str]) -> Result<ReadTogetherValues>;

pub struct ReadTogetherValues { /* values() -> &[ReadValue], t() -> i64 */ } // non_exhaustive
```

- **先に `HubStatus::supports_read_together()`（`read_now_together_v1`）を確かめる。** 無い Hub は断る。
- **全件が 1 回の要求で読めたときだけ値が返る。** `values()` は要求の順で、必ず全件。同じスキャンの値であることは
  約束しない。`t` は Hub が応答を作った時刻。書込みとの順序の契約は §4.6 と同じ。
- 1 件でも読めなければ全体が失敗で、どのタグが原因かは返さない。自動の再試行はしない。
- 送る前に断る（`InvalidTagSelection`）: 0 件、同じ名前が 2 回、`write_tag` が断る名前。件数の上限 64 は Hub が
  決める（422 `invalid_read_tags` → `InvalidTagSelection`）。
- 200 の本文は 1 MiB まで読む。`t` が整数でない、件数・順番・タグ名が要求と違う、`v` が数値・真偽・文字列以外、
  JSON でない、上限を超える場合は `ProtocolError` で、一部の値も返さない。知らない欄は無視する。本文の途中の切断と
  時間切れは `Transport`。値とタグ名はログに出さない。Hub の `detail` と `tag` は持たない。

失敗の分類は §4.6 の表に次を足したもの（単票の分類は変えない）:

| ステータス | コード                                      | `ErrorKind`           |
| ---------- | ------------------------------------------- | --------------------- |
| 409        | `read_target_changed`                       | `ReadTargetChanged`   |
| 422        | `not_one_request` / `different_connections` | `ReadNotOneRequest`   |
| 422        | `invalid_read_tags`                         | `InvalidTagSelection` |
| 501        | `read_together_unsupported`                 | `ReadNotSupported`    |

- `ReadNotOneRequest` は何も読んでいない。
- `ReadTargetChanged` は、適用していない設定の変更があるか、読む間に設定か運転が変わった。値は返らない。
- 口の無い古い Hub は、コードの無い（または別のコードの）422 を返すので `ProtocolError`。

### 4.9 複数タグの 1 回の書込み `write_together`（#1668、2026-12-26）

`POST /api/v1/values/write-together` を 1 回呼び、同じ接続のタグを、PLC への 1 回の書込み要求で書けるときだけ
書かせる。口の契約と約束しないことの正は [write-together-design.md](../hub/write-together-design.md)。

```rust
pub async fn write_together(&self, writes: &[(&str, RequestedValue)], options: WriteOptions) -> Result<TogetherReport>;

pub enum TogetherOutcome { Completed, Rejected, Uncertain } // non_exhaustive
// TogetherReport: outcome(), is_completed(), code(), writes() -> &[TogetherEntry]
// TogetherEntry: tag(), code(), audit_id()
```

使う順:

1. `HubStatus::supports_write_together()`（`write_together_v1`）。
2. 書くタグの `CatalogTag::write_together`（欄の無い古い Hub では `false`）。接続の種類の対応だけを表し、
   書込みの可否・権限は表さない。`true` でも、組がまとまらなければ断られる。
3. `write_together` を呼ぶ。
4. `is_completed()` を見る。**`Ok` は、書けたという意味ではない。**

- 自動の再試行はしない。`Uncertain` と `Err(WriteUncertain)`（時間切れを含む）では自動で再送しない。古い値が
  読めても、書かれなかった証拠にはならない（§4.7 と同じ）。
- `Rejected` は書込みの要求を送っていない。`Uncertain` は送ったが成功と言えず、一部を含めて書かれたかもしれない。
- 送る前に断る（`InvalidTagSelection`）: 0 件、同じ名前が 2 回、`write_tag` が断る名前。件数の上限 64・同じ接続か
  どうか・1 回にまとまるかは Hub が決める（`WriteRejected`、または `Rejected` の報告）。
- 200 の本文は 1 MiB まで読み、厳密に確かめる。JSON でない、上限を超える、切れた、件数・順番・タグ名が要求と違う、
  知らない `outcome`、`outcome` と中身の矛盾は `WriteUncertain`。矛盾は、`completed` なのに全体か件に `error` が
  ある、`uncertain` なのに全体の `error` が無い、`completed`・`uncertain` なのに `audit_id` の無い件がある、
  `rejected` なのに全体にも件にも `error` が無い、`rejected` なのに、送った後の結果不明を示すコード
  （`plc_error`・`verification_failed`・`write_uncertain`）が全体か件にある、の 5 つ。200 以外の 2xx も `WriteUncertain`。
- 200 以外の分類は §4.4 の表と同じ。
- 口の無い古い Hub では単票の口（`/values/{tag}`）に当たり、本文の形が合わず 422（`WriteRejected`）。何も書かれない。
- Hub の `detail` は持たない（コードだけ）。`plc_error` の終了コードは Hub の監査で見る。
- 模擬の接続は書く範囲の重なりと 1402 の上限を調べないので、`completed` でも、実機の接続で 1 回にまとまる保証には
  ならない。

## 5. 状態機械と再接続

```mermaid
stateDiagram-v2
	[*] --> stopped
	stopped --> connecting: start
	connecting --> live: catalog → resolve → WS subscribe → matching snapshot → publish gate
	connecting --> unauthorized: 401 / 403
	connecting --> reconnecting: transport / protocol error
	live --> reconnecting: disconnect
	live --> unauthorized: close 1008 + 理由文（#446、再接続しない）
	live --> rebinding: config_changed
	connecting --> unbound: resolved 0 件 → WS connect → ping/pong → catalog 取り直しで一致（subscribe しない、#682）
	rebinding --> unbound: 同上
	unbound --> rebinding: config_changed
	unbound --> reconnecting: disconnect / transport / protocol error
	unbound --> unauthorized: close 1008 + 理由文（#446）
	unbound --> stopped: shutdown
	rebinding --> rebinding: coalesce further config_changed
	rebinding --> live: catalog → resolve → WS subscribe → matching snapshot → publish gate
	rebinding --> reconnecting: bounded retry exhausted / transport error
	reconnecting --> connecting: backoff elapsed
	unauthorized --> stopped: shutdown / caller action
	connecting --> stopped: shutdown
	live --> stopped: shutdown
	rebinding --> stopped: shutdown
	reconnecting --> stopped: shutdown
```

接続開始・再接続・rebinding後の新世代確立は、同じrace-free publish gateを通る。catalogを
取得して外部名をresolveした後、先にWS接続とsubscribeを成立させる。WSの初期dataと
以後のdataは、無制限queueではなくbinding/tagごとに最新1件だけを保持するbounded pending
mapへcoalesceし、この時点ではcurrentへ公開しない。その後REST snapshot
を取得し、catalogとvaluesの`revision`、`run_id`、`collection_mode`が全て一致し、
collection_modeが既知で、要求したgeneration中に`config_changed`も`unknown_tag`も受信
していないことを確認して初めてsnapshotとpending WS dataを一括公開する。ただし公開時は
各値のsource timestamp `t`を比較し、同値時は受信順sequenceを使う安定規則でsnapshotより
古いpending値を破棄する。snapshotより新しいpendingだけをsnapshotへ重ね、単一snapshot
としてatomicに公開する。gate確認中に通知を
受信した場合、または不一致ならWS世代を破棄し、catalog取得からbounded retryする。これに
より「snapshot取得後からWS成立まで」に通知を取り逃がして旧bindingを公開する経路を持たない。

要求が全件catalogに無い（resolvedが0件）試行は、subscribeせず`unbound`に入る。WS接続後に
`{"op":"ping"}`を送って`pong`を待ち（Hubの`revision_rx`登録との同期）、catalogを取り直して
`revision`・`run_id`の一致と再解決で0件のままであることを確かめてから公開する（値は持たない）。
詳細はdocs/crates/banto-tagclient-partial-binding-design.md §5.1・§7。

```mermaid
sequenceDiagram
	participant A as App
	participant C as banto-tagclient
	participant H as banto-hub
	A->>C: start(bindings)
	C->>H: GET catalog
	H-->>C: catalog + revision + run_id + collection_mode + value_source
	C->>C: 外部名 resolve
	C->>H: WS connect / subscribe(on_change)
	H-->>C: initial data (buffer; do not publish)
	C->>H: GET explicit tag snapshot
	H-->>C: values + revision + run_id + collection_mode + value_source
	C->>C: require matching revision + run metadata + known mode
	C->>C: require no config_changed/unknown_tag during generation
	C->>C: compare (t, receive_seq); discard old pending; overlay newer pending
	C->>C: atomic publish one snapshot (snapshot + newer pending only)
	H-->>C: config_changed
	C->>C: invalidate current; enter rebinding and coalesce
	C->>H: GET catalog (bounded retry, from catalog each attempt)
	C->>C: re-resolve / WS subscribe (data buffered)
	C->>H: GET snapshot
	C->>C: require matching metadata / publish gate
```

`config_changed`受信時は直ちに`rebinding`へ遷移し、旧値をcurrent扱いしない。rebinding中に
同じまたは別revisionの通知が連打されても、通知をキューへ無制限に積まず「再解決が必要」
という一つのpending状態へcoalesceする。1回の試行は必ずcatalog取得から始め、外部名を
再解決し（改名された名前は新しいcatalogに無いので`unresolved`に移り（全件なら`unbound`）、値をcurrent扱いしない。
削除→同名再作成は名前が同じなので自動的に解決される）、値snapshotのrevision、run_id、collection_modeがcatalogと一致した場合だけ新しい
購読・currentを公開する。publish gate中のWS値はbinding/tagごとの最新1件だけを保持し、
各値の`(source timestamp t, receive sequence)`を比較する。REST snapshotより古い、または
同値で安定規則上古いpendingは破棄し、新しいpendingだけをsnapshotへ重ねて一つのsnapshot
としてatomicに公開する。これによりWS初期dataがREST snapshotより古い場合に値を巻き戻さない。
`value_source`はvalues側entryをauthoritativeとして採用する。
不一致ならbounded retry（回数・待ち時間上限あり）し、上限到達時は`revision_mismatch`または
`runtime_metadata_mismatch`
または`reconnecting`としてcurrentを公開しない。対象が消えた場合は
`unresolved`に移り、値をcurrentにはしない。切断後もWebSocketだけを
張り直さず、必ずcatalogとsnapshotからやり直す。

### 5.1 生存の見張り（#1294）

変化があったときだけ届く購読は、途中の経路が close を届けずに切れても静かなままで、無言の停止を見分けられない。そこで `Live`（と `Unbound` の待ち）の間、最後の受信から `ping_interval`（既定 10 秒）たつと `{"op":"ping"}` を送り、そこから `pong_timeout`（既定 5 秒）の間に何も受信が無ければ接続を切り、`Transport` の誤りとして今までの再接続（backoff）に乗せる。`pong` に限らずどのテキストの受信も生存とみなす。`RestClient::with_liveness(ping_interval, pong_timeout)` で変えられ、どちらも 100ms〜1 時間に収める。`pong_timeout` の期限は `ping` の送信にも掛かり（送信が詰まっても見張りは止まらない）、切るときの close も 1 秒を上限にする。分かるのは接続の生存だけで、配信の抜けは見分けない。`Unbound` の最初の `ping`→`pong` の待ち（§5.1）は別の期限のまま。

## 6. バックプレッシャと所有権

- 値は最新値優先とする。内部状態はwatch相当のbounded latest snapshotで配る。
- publish gate中のWS dataは無制限queueにせず、binding/tagをキーとするbounded pending mapに
  最新1件だけを保持する。各entryはsource timestamp `t`と単調な受信sequenceを持ち、REST
  snapshotより古いpendingは公開前に破棄する。
- 遅いconsumerのための無制限queueは作らない。古い中間値は破棄可能である。
- `TagClientHandle`がworker task、socket、channelの所有者である。
- `shutdown().await`は停止通知、socket close、task joinを行う。明示shutdownを推奨し、
  Dropは同期的なStopped通知、停止通知、best-effort abortだけを行いblockしない。
- `restart(replacement).await`も旧task、socket、channelの停止・join後に新世代を開始する。旧watchは再利用せず、
  返却handleの新しいwatchを購読する。restart futureのキャンセルでもDropが旧taskをabortする。
- `shutdown`後、restart後、およびDrop後に再接続taskやsocketが残らないことをテストする。

## 7. 依存と実装ゲート

S1aでレビュー済みの依存は、workspaceの`serde`/`serde_json`、`reqwest 0.13.4`
（`default-features = false`、URL型のみのため`json` featureなし）、
`zeroize 1.9.0`（derive featureなし）である。Cargo.lockにはこれらの既存package系列を
再利用し、S1a追加による新規package系列は増えていない。REST clientは手書きHTTP parserを避け、
S1bでreqwestを使う。手書きparserは
HTTP framing、redirect、timeout、header処理、認証の誤実装リスクを増やすため採用しない。

crate追加前に、次をレビューゲートとする。

1. `Cargo.lock`増分と依存グラフ
2. 各依存のlicenseと保守状況
3. Windows配布バイナリの増分
4. 既存workspace featureとの整合
5. Hubのrelease tagまたは互換commitへの固定方法

S2b-1では`tokio-tungstenite 0.30`（MIT）と`tungstenite 0.30`（MIT OR Apache-2.0）を
承認済みworkspace依存として利用する。TLS featureは有効化せず、Cargo.lockは既存系列のみを
再利用する。WebSocket transportのbinary size実測はS4で行う。Issue #199の既存version/comment
不整合はS4統合ゲートで追跡する。設計時点でtarget Hubのrelease tagは未定である。参照baselineは
本書冒頭のcommitとし、
リリース互換commit/tagはSDK実装完了時に決める。

S2b-2aでは`futures-util 0.3`をcrateの直接workspace依存として追加した。`SinkExt`/`StreamExt`
によるboundedな1フレーム送受信とPing時flushに使用し、licenseはMIT OR Apache-2.0、既存の
workspace/lock系列を再利用してpackage/version blockは追加していない。追加featureは`sink`のみである。

S2b-2bでは既存workspaceの`tokio`に`sync`と`macros` featureを有効化し、`watch`によるboundedな
latest state配信と`select!`によるWS優先処理に使用した。S3aでは同じ既存workspace依存の`rt`
featureを有効化し、公開Handleだけがworkerをspawnする。新規package/version blockは追加していない。

W1（書き込み）は新規依存を追加していない。POST bodyは既存の`serde_json`で手組みし
（`reqwest`の`json` featureは有効化していない - `default-features = false`のまま）、
既存の`reqwest::Client`/`Endpoint`/`SecretApiKey`を再利用する。`Cargo.lock`に増分はない。

### 7.1 S4統合ゲート 1〜4 の実測結果（2026-09-02）

Issue #123 S4のレビューゲート（本節冒頭の5項目）のうち、1〜4を実測した。
5（Hubのrelease tagまたは互換commitへの固定方法）はオーナー決定待ちで本節では扱わない。

計測条件: `main`（`41352d9`）から作業ブランチを切った状態、`cargo build --release`
（workspace既定プロファイル、`opt-level`等の上書きなし）、Windows/MSVCターゲット。
`banto-tagclient`を依存に持つアプリは本計測時点で存在しない（`cargo tree -i banto-tagclient`
で確認済み）。

#### 1. `Cargo.lock`増分と依存グラフ

`cargo tree -p banto-tagclient -e normal --prefix none`で列挙した全依存（`banto-tagclient`
自身を含め106パッケージ、重複除去後）と、workspaceの他の全メンバー
（`banto-tags`/`banto-plc`/`banto-plc-write`/`banto-tstore`/`banto-collect`/
`banto-tsquery`/`banto-broker`/`banto-expr`/`banto-rtsp`/`chronogazer-core`/`chronogazer`/
`relay-wright-core`/`relay-wright`/`banto-hub-core`/`banto-hub-shell`）それぞれの
`cargo tree -p <member> -e normal --prefix none`の和集合（362パッケージ）を比較した。

`banto-tagclient`にのみ現れ、他のどのworkspaceメンバーの依存グラフにも現れない
パッケージ（＝真の追加コスト）は次の3つだけだった。

- `reqwest v0.13.4`
- `tower-http v0.6.11`（`reqwest`の依存）
- `ipnet v2.12.0`（`reqwest`が`hyper-util`に要求するfeature経由）

一方、`tokio-tungstenite v0.29.0`・`tungstenite v0.29.0`・`futures-util v0.3.32`は
`cargo tree -e normal -i <pkg> --workspace`で確認した結果、**既にworkspaceに存在する**
（`axum`の`ws` feature経由で`banto-hub-core`/`banto-server`が、`banto-server`経由で
`chronogazer-core`/`relay-wright-core`が間接的に依存グラフに持っている）。設計時点
（S2b-1/S2b-2a、本書§7上部）で「既存package系列を再利用し新規package/version blockは
増えない」としていた記述は、この実測で裏付けられた。`reqwest`のtransitive依存の大半
（`bytes`/`http`/`http-body`/`hyper`/`hyper-util`/`tower`/`url`/`idna`/`icu_*`等）も、
既に`axum`/`tonic`経由でworkspaceに存在するため増分ゼロであり、`reqwest`本体の追加で
新規に増えるのは実質`tower-http`と`ipnet`の2パッケージのみである。

#### 2. licenseと保守状況

SDK固有の3パッケージのlicense（`Cargo.toml`の`license`フィールドをローカルregistry
キャッシュで直接確認）。

| パッケージ   | license           | 手元の解決バージョン | crates.io最新  | 最新の公開日 |
| ------------ | ----------------- | -------------------- | -------------- | ------------ |
| `reqwest`    | MIT OR Apache-2.0 | 0.13.4               | 0.13.4（最新） | 2026-05-25   |
| `tower-http` | MIT               | 0.6.11               | 0.7.1          | 2026-08-31   |
| `ipnet`      | MIT OR Apache-2.0 | 2.12.0               | 2.12.1         | 2026-08-02   |

コピーレフトlicense（GPL/AGPL等）は無い。`cargo deny check licenses`はローカルでも
`licenses ok`で通過した（CIのゲートと一致）。3パッケージとも直近数ヶ月以内に新版が
出ており、保守停止の兆候はない。`reqwest`は手元の解決バージョンがそのまま最新版で
追随済み。`tower-http`/`ipnet`は最新から1マイナー/パッチ差だが、workspaceの他依存
（`axum`/`tonic`側が要求するバージョン境界）との整合を優先しているためで、既存の
バージョン管理方針（本書冒頭・§7上部のS2b系記述と同様、無条件追随はしない）と矛盾しない。

#### 3-a. 単独消費者（`real_hub_smoke` example）のバイナリサイズ

`cargo build --release --example real_hub_smoke -p banto-tagclient`と、比較用に
一時的に追加した`tokio`ランタイムのみを使うexample（`banto-tagclient`のコードは一切
参照しない、計測後に削除済み）を同じprofileでビルドして比較した。

| バイナリ                                         | サイズ                        |
| ------------------------------------------------ | ----------------------------- |
| tokio-onlyの一時example（`tokio_baseline.rs`）   | 267,776 bytes（約261 KiB）    |
| `real_hub_smoke`（catalog/読取/購読/書込を使用） | 2,549,248 bytes（約2.43 MiB） |
| 差分                                             | 2,281,472 bytes（約2.18 MiB） |

この差分が「SDK本体＋SDK固有依存（`reqwest`/`tower-http`/`ipnet`＋SDK自身のコード）を
実際に使った場合」のおおよそのコストである。tokio-only exampleは`banto-tagclient`
クレート内に置いた（実装指示どおり一時exampleとして作成・削除）が、`banto_tagclient`の
シンボルを一切参照しないため、リンカのdead code eliminationにより`reqwest`等の
未使用コードはリンクされず、純粋なtokioランタイム起動コストのみが計上されている
（3-bの結果と合わせて後述のとおり裏付けられる）。

#### 3-b. 既存アプリへの限界コスト（本命）

`apps/banto-hub`・`apps/relay-wright`・`apps/chronogazer`のうち、`reqwest`または
`tokio-tungstenite`を**既に**依存グラフに持つものを`cargo tree -p <pkg> -e normal -i <dep>`
で調べた。

| アプリ                             | `reqwest` | `tokio-tungstenite`                  |
| ---------------------------------- | --------- | ------------------------------------ |
| `banto-hub-core`/`banto-hub-shell` | 無し      | **有り**（`axum`の`ws` feature経由） |
| `chronogazer-core`/`chronogazer`   | 無し      | 無し                                 |
| `relay-wright-core`/`relay-wright` | 無し      | 無し                                 |

想定と異なり、**workspace内のどのアプリも`reqwest`をまだ持っていない**。`reqwest`が
本当にゼロ追加になる既存消費者は現時点で存在しない。`tokio-tungstenite`（および
`tungstenite`/`futures-util`/`tokio`本体）を既に持つのは`banto-hub-core`/`banto-hub-shell`
のみで、これは`axum`のWebSocket**サーバー**機能（`/api/v1/stream`）経由であり、
WSクライアントとしての実利用ではない。

`banto-hub-core`の`[[bin]] name = "banto-hub"`（headless server本体、`embed-ui`
feature不使用、既定features）を対象に、一時的に`banto-tagclient`を依存へ1行追加
（コード側からは一切呼び出さない - 実装指示どおり`Cargo.toml`の追加のみ）して比較した。
**既存のE2Eが依存する`target/release/banto-hub.exe`を壊さないため、計測前に同ファイルを
別途バックアップし、計測後にバックアップから復元した**（`cargo test --workspace`は
実行していない）。

| ビルド対象                                           | サイズ                          |
| ---------------------------------------------------- | ------------------------------- |
| `banto-hub`（現状、`banto-tagclient`依存なし）       | 27,435,008 bytes（約26.16 MiB） |
| `banto-hub`（`banto-tagclient`を依存に追加、未使用） | 27,436,544 bytes（約26.17 MiB） |
| 差分                                                 | 1,536 bytes                     |

差分は実測でわずか1.5 KBだった。これは実装指示にある「`Cargo.toml`に1行」だけの追加で
`banto-tagclient`のAPIを一切呼び出していないため、リンカのdead code eliminationにより
`reqwest`/`banto-tagclient`本体のコードがほぼ丸ごと最終バイナリから除去された結果である
（3-aのtokio-only exampleが示した同じ挙動）。**実際にアプリが`banto-tagclient`のAPIを
呼び出すようになった場合の現実的なコスト見積もりは、この1.5 KBではなく3-aの差分
（約2.18 MiB、SDK本体・`reqwest`・`tower-http`・`ipnet`を実際に使った場合の増分）に近い**
と考えるべきである。3-bの1.5 KBという数字は「依存を宣言しただけでは実行コードは
増えない」というdead code eliminationの効果を裏付ける参考値であり、本番導入時の
見積もりとしては3-aを採用する。

一時変更は完全にrevertした。`git checkout -- apps/banto-hub/core/Cargo.toml Cargo.lock`後、
`git status`はclean（差分なし）である。

#### 4. 既存workspace featureとの整合

`banto-tagclient`が有効化するfeatureは`futures-util`の`sink`、`tokio`の
`net`/`time`/`sync`/`macros`/`rt`、`reqwest`（既定feature、`default-features = false`
指定なし）である。これらが他のworkspaceメンバーの要求と**機能的に衝突する例は無かった**
（同一featureの有効/無効が矛盾する状況は発生していない - Cargoのfeature unificationは
「和集合」であり「排他」を扱わないため、原理的に矛盾は起きない）。

ただし、3-bの計測で**feature unificationによる副作用**を1件確認した。
`banto-hub-core`単体（`banto-tagclient`なし）を`cargo build -p banto-hub-core`する場合、
`hyper-util`は`axum`/`tonic`が要求するfeatureだけでビルドされ、`ipnet`は必要ない
（`cargo tree -p banto-hub-core -e normal -i ipnet`は空）。しかし`banto-tagclient`
（`reqwest`経由で`hyper-util`にclient向けfeatureを要求する）を同じビルド単位に加えると、
**同一の`hyper-util v0.1.20`パッケージがビルド全体で1回だけ、両者の要求featureの和集合で
コンパイルされる**ため、`banto-hub-core`だけを見ても`ipnet`が依存グラフに現れるように
なる（`cargo tree -p banto-hub-core -e normal -i ipnet`で確認済み、`hyper-util`の
親に`axum`経由と`reqwest`経由の両方が並ぶ）。これはCargoのfeature resolver v2の
既知の仕様どおりの挙動であり、機能的な衝突・ビルド失敗ではない。バイナリサイズへの
実害も3-bのとおり実測1.5 KB相当と無視できる範囲である。

#### まとめ

- SDK固有の新規追加パッケージ: `reqwest`・`tower-http`・`ipnet`の3つのみ。
  `tokio-tungstenite`/`tungstenite`/`futures-util`は既にworkspaceに存在する
  （S2b-1/S2b-2a時点の記述どおり）。
- 3-a（単独消費者、実際にSDKを使用）: 約261 KiB → 約2.43 MiB、差分約2.18 MiB。
- 3-b（`banto-hub`に依存追加のみ、未使用）: 約26.16 MiB → 約26.17 MiB、差分1.5 KB
  （dead code eliminationにより未使用コードはリンクされないため。実利用時の見積もりは
  3-aの約2.18 MiBを参照）。
- feature衝突: 無し。ただしfeature unificationにより`hyper-util`が`ipnet`を要求する
  ようになる副作用を確認（バイナリサイズ・機能への実害は無視できる）。
- license: 3パッケージともMIT系（コピーレフト無し）、`cargo deny check licenses`が
  ローカルでも`licenses ok`。
- 推測で埋めた箇所: 無し。すべて`cargo tree`/`cargo build`の実測、または
  crates.io APIから取得した公開日である。ただし「`banto-hub`以外のアプリで
  同様の限界コストを実測した場合の値」は本計測の対象外であり、`reqwest`非依存の
  `chronogazer`/`relay-wright`は3-aの単独消費者コスト（約2.18 MiB）がそのまま
  上限見積もりになると考えられるが、実測はしていない。

### 7.2 S4統合ゲート 5: 互換性の固定先（2026-09-02 オーナー決定）

**Hubの `v0.1.0` に固定する。** 本リポジトリにはこれまでrelease tagが1つも
存在しなかったため、2026-09-02にオーナー決定で**最初のrelease tag `v0.1.0`**を
`41352d9` に対して作成した。

固定先を互換commitではなくtagにしたのは、SDKを外部に配る前提では
**「どのHubと組み合わせて検証済みか」を人が読める形で示せること**の価値が
大きいためである。commitハッシュは正確だが、利用者が意味を読み取れない。

`v0.1.0` の時点で揃っているもの:

- brokerの読み書き経路のプロトコル抽象化（Issue #130）
- Modbus書き込み FC5/6/15/16 と brokerへの配線（Issue #131）
- 本crateの catalog/読取/購読/書込（Issue #123 の機能スコープ）
- **実機検証済み**: SLMP実機（R08ENCPU）で回帰なし、Modbus実スレーブ、
  SDKの403/503区別（`docs/testing/real-machine-test-2026-09.md`）

以後、Hub側のwire互換に影響する変更を入れるときは、このtagを基準に
互換性を判断する。SDKが動作を確認したHubのバージョンは本節を正とする。

## 8. テスト計画

| テスト                       | 確認する契約                                                                                      |
| ---------------------------- | ------------------------------------------------------------------------------------------------- |
| catalog resolve              | 外部名でcatalogを引き、購読対象を解決できる。                                                     |
| unknown external name        | `resolution.unresolved`に載り、値をcurrent扱いしない（全件未解決なら`unbound`。#682）。           |
| initial snapshot             | REST snapshotとWS初期dataでlatestが更新される。                                                   |
| race-free publish gate       | WSを先に成立させ、snapshot後の通知取り逃しを防ぎ、gate確認前のdataを公開しない。                  |
| handshake buffer latest-wins | pending mapはbinding/tagごとに最新1件だけを保持し、snapshotより古いWS frameは上書きせず破棄する。 |
| config_changed rename/rebind | rebinding中は旧値を無効化し、通知連打をcoalesceして一度だけ再解決する。                           |
| revision一致ゲート           | catalogとvalues/snapshotのrevision不一致を公開せず、catalogからbounded retryする。                |
| runtime metadata一致         | revision/run_id/collection_modeを同一generationとして検証し、未知mode・不一致をfail-safeにする。  |
| value_source未知値           | `Unknown(raw)`で保持し、実機値/`Real`と誤認しない。                                               |
| duplicate拒否                | binding_key、要求外部名、catalog外部名の重複をfail-closedにする。                                 |
| endpoint boundary            | userinfo/query/fragment、禁止scheme、redirectを拒否する。                                         |
| disconnect/reconnect         | bounded backoff後、catalog/snapshotから接続を再構築する。                                         |
| 401/403                      | `unauthorized`になり、高速無限再試行しない。                                                      |
| close 1008（#446）           | 理由文ごとの分類で`unauthorized`になり、再接続しない。1008以外のcloseは従来どおり再接続する。     |
| malformed JSON               | `protocol_error`に分類し、secretを出さず回復経路へ入る。                                          |
| invalid tag selection        | カンマを含む外部タグ名を通信前に`invalid_tag_selection`として拒否する。                           |
| backpressure/latest-wins     | 遅いconsumerでもqueueが無制限に増えず、最新値を観測できる。                                       |
| shutdown                     | task、socket、channelが残留しない。                                                               |
| secret redaction             | Debug/Display/エラー/ログへtokenやendpoint pathを出さない。                                       |
| write成功（W1）              | 渡した外部名へ`GET /api/v1/tags`なしで`POST /api/v1/values/{tag}`が1回だけ送られ、成功する。      |
| write 403/503区別（W1）      | HTTP 403は`write_forbidden`、503は`write_unavailable`として区別して返る。                         |
| writeその他拒否（W1）        | 404/409/422/429/501/502が`write_rejected`へ集約される。                                           |
| write不再試行（W1）          | 送信失敗後に2回目の接続が発生せず、backoffなしで即座にエラーが返る。                              |
| write入力検査（W1）          | 空・空白のみ・カンマを含む外部名は通信前に`invalid_tag_selection`で拒否し、何も送らない。         |
| write診断redaction（W1）     | 書き込み失敗の診断ログにsecretとendpoint pathが出ない。                                           |

## 9. 実装sliceと完了条件

| slice  | 内容                                                       | 完了条件                                                                                                                                                                                                     |
| ------ | ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| S1a    | crate骨格、共通DTO、SecretApiKey、Endpoint、外部名resolver | URL境界・redaction・metadata保持・unknown値保持・重複fail-closed・外部名によるcatalog resolveテストが通る。REST送信、Authorization、redirect処理は含めない。                                                 |
| S1b    | REST catalog/values transport、Authorization、redirect拒否 | reqwestによる読み取り専用GET、認証ヘッダ、redirectを追従しない設定、HTTPエラー分類のテストが通る。                                                                                                           |
| S2a    | WS wire解析、publish gate、latest snapshot、状態DTO        | malformed/unknown/id・tag拒否、bounded pending、handshake latest-wins、RESTとのtimestamp/sequence統合、metadata一致、非LIVE current抑止の純粋coreテストが通る。                                              |
| S2b-1  | 認証付きWebSocket handshake transport                      | prefix保持URL、Authorization、redirect非追従、HTTP/timeout分類、1MiB制限、秘密redactionのテストが通る。                                                                                                      |
| S2b-2a | on_change subscribe送信、1フレーム受信                     | 厳密なsubscribe JSON、共通tag validation、native Ping/Pong、Text受信、Binary/Close/EOF/容量分類のテストが通る。                                                                                              |
| S2b-2b | 単一世代worker、watch latest snapshot配信、atomic publish  | catalog→WS subscribe→初回data→REST gateの順序、完全snapshotのatomic publish、live更新のlatest-wins、失敗時current消去のテストが通る。                                                                        |
| S2     | WS購読、latest snapshot、状態機械                          | S2a/S2b-1/S2b-2a/S2b-2bの完了条件を満たし、WS先行接続から単一世代のatomic publishまでの全テストが通る。公開Handle、再接続、rebinding、shutdownはS3a/S3bで扱う。                                              |
| S3a    | 公開Handle、worker所有権、明示shutdown、Drop abort         | runtime外startのfail-closed、state/state_watch、Live後のgraceful close/join、in-flight stop、失敗error保持、Drop後のcurrent消去テストが通る。                                                                |
| S3b-1  | catalog起点の再接続、backoff、停止割り込み                 | Transport/ProtocolError/CatalogUnavailableを逐次retryし、Unauthorized等をterminal扱いにする。Live後のbackoff reset、Reconnecting中のcurrent消去、停止割り込みテストが通る。                                  |
| S3b-2  | config_changed、rebinding/coalesce、再解決、retry拡張      | revision/runtime metadata不一致の再解決、coalesced rebind、旧値無効化、停止可能なrebind retryを実装し、テストが通る。                                                                                        |
| S4a    | 公開restart、credential置換、旧世代join                    | terminal/Live世代の置換、旧watchのclean停止、旧join前の新接続抑止、restart cancellation、JoinError fail-closedのテストが通る。                                                                               |
| S4     | workspace統合と互換性固定                                  | S4互換tag固定、実Hub/LAN統合検証、依存レビューと最終互換性確認を完了する。                                                                                                                                   |
| W1     | 単一タグ書き込み（Issue #123残スコープ）                   | 外部名指定（2026-09-30）・catalog取得なしの単一POST・403/503/その他拒否の分類・自動再試行なし・診断redactionのテストが通る。バッチ/レシピ書き込みは実装しない（本書§4.4オーナー決定1、需要が出るまで保留）。 |

初版のDefinition of Doneは、全テスト表を自動化し、PLC直結が存在せず、
demoへの自動fallbackがなく、認証情報が全観測可能面からredactされ、停止後にworkerが
残らないこととする。Hub本体・既存app/crate実装は変更せず、manifest/lockfileは承認済み追加のみとし、
新規依存は別レビューで承認されるまで追加しない。**W1（2026-09-01）**で単一タグ書き込みが
入ったため、「書き込みが存在しない」は初版のDoDから外れた - 書き込み固有のDoDは
バッチ/レシピを実装しないこと（§4.4オーナー決定1）と、自動リトライを一切行わないこと
（§4.4オーナー決定2）である。
