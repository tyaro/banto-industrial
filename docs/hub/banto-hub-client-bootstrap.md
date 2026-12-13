# Banto クライアントの Hub 自動接続（#332）

状態: **2026-12-05（#1324 段 5、#1407・#1408・#1410）: ChronoGazer は Hub のクライアントではなくなった（Hub 経由のつなぎを消し、OPC UA で Hub につなぐ）。この文書の ChronoGazer 側（§6・§6.1・§10 の chronogazer の記述、`hub.rs`・`hub_tls.rs`・`key_store.rs`・`hubAdmin.ts`）は alpha.6 までの記録で、コードはもう無い。bootstrap の crate は temp-scada が使うので残る。2026-12-03 試運転モード→ローカル管理モードの改名を反映（#1389）。2026-11-16（#1121 PR4a・PR4b、docs は PR5）: ChronoGazer のデスクトップ版は loopback の https で、サービスの置き場と利用者の置き場（Hub のデスクトップ版）の 2 枚の証明書を pin にする（chronogazer-server はサービスの置き場だけ）。「無い」と「あるが通らない」を分け、後者は警告（`tlsWarnings`）を出す。実機確認は未完了（§6.1）。2026-11-13（#644 PR3b）: ChronoGazer は同じ PC の Hub（loopback）へは、Hub のサービスの証明書を pin した https（`https://127.0.0.1:8723`）でだけ接続し、loopback の http は断る。保存済みの http は書き換えず案内を出す。LAN の http は今までどおり（§6.1）。実機未確認。2026-11-03（#682 PR-4）: ChronoGazer は SDK の部分 Binding 解決と同一世代 snapshot を使う（§10）。2026-10-11: #383 段階3 の P5 で、Hub の `value_source` を解釈しないことにした（simulation 系・未知の出所も品質が Good なら記録。§10）。同日: P4 で、購読するタグが「登録済みの hub タグ ∪ 収集の需要」になり、設定画面の選択は購読から外した（§10。選択の保存の口は無くなり、読むだけ残る）。同日: P3 で、購読するタグが「選択 ∪ 収集の需要」になり、購読の最新値を収集が読む口ができた（§10）。2026-10-10: 「SLMP / Modbus TCP 直結は未実装」の記述を実装済みに直し、段階3 の方針決定を反映（§8・§10）。2026-10-04: banto v3.0.0（ADR-0017）追従で、自己発行は「status → ローカル管理の grant → grant の bearer で発行 → logout」の 4 手順になった（§1・§3・§4・§8）。banto-hub 側は `POST /api/auth/grant/localAdmin` が増え、ローカル管理中の `POST /api/api-keys` に bearer が要るようになった（実機未確認、Rust の単体・統合テストで固定）。** chronogazer 分のみ実装済み・実機確認済み（2026-09-17、§11）（共有 crate `crates/banto-hub-bootstrap` + chronogazer の
設定カテゴリ「Hub 接続」）。**選んだタグの購読（#383 段階1）まで実装済み** — §10 参照（2026-09-30: 購読の鍵は stable ID から external name に変わった、§10.1）。
**Hub がキーを使えないと言って購読を打ち切ったときの理由ごとの案内（#446）まで実装済み** — §10.6 参照。
**relay-wright への配線は保留**（relay-wright 自体を 2026-09-17 の
オーナー決定で凍結、2026-09-24 に main から外してタグ
`archive/relay-wright-2026-09-24` に退避、plan.md §4b）。
**banto-hub 側の前提は `apps/banto-hub/core/tests/client_bootstrap.rs` が回帰固定**（2026-10-04 までは「変更ゼロ」だったが、grant 化で Hub 側にも発行口が増えた）。
最終更新: 2026-11-19（§8 の購読の項の「値の保存とトレンド・計器表示は Hub 経由のタグについては未実装」を実装済みに直した）。2026-11-13（§6.1 を足した: #644 PR3b の TLS とピン）。2026-10-11（§10 の冒頭に #383 段階3 の P5 を追記）。同日（§10 の冒頭に #383 段階3 の P4 を追記し、§9 の配線表から選択の保存の口を外した）。同日（§10 の冒頭に #383 段階3 の P3 を追記）。2026-10-10（§8・§10 の直結「未実装」を訂正、段階3 の決定を反映）。2026-09-26（#449 のオーナーレビュー: 判定の対象のキーを名指しし、別のキー・別の時点の判定を混ぜない。再レビュー: 画面の接続の状態を観測時点と対で持ち、確認し直しの失敗を画面に出す。3 回目: 往復は成功したが中身は失敗、でも再取得の導線を残す。§10.6）
2026-09-25（#446: close 1008 の理由の保持・見張りの再試行の頻度・画面の案内を §10.5 / §10.6 に追加。接続の状態に `keyTripped` を足した（§5、wire 追加））
2026-09-24（relay-wright の main からの退避を反映。本文の実装状況に変更なし）

---

## 1. 目的

Banto アプリ（temp-scada など。chronogazer は alpha.6 まで、2026-12-05 の段 5 で OPC UA に替えて外れた）が banto-hub のタグを読むには API キーが要る。従来は
運用者が Hub の管理画面でキーを発行し、アプリ側へコピー＆ペーストする必要があった。#332 は
この手作業を、**ローカル管理（local-admin）中に限りアプリが自分用のキーを自己発行する**ことで
なくす。

```text
アプリ                                        banto-hub
  │  GET /api/local-admin/status        ──▶  未認証で読める（設計 §5.6）
  │  ◀── { "lockedDown": false }
  │  POST /api/auth/grant/localAdmin   ──▶  ローカル管理中・loopback の接続元にだけ
  │  ◀── { "success": true, "token" }          合成 admin の grant（banto v3.0.0 ADR-0017）
  │  POST /api/api-keys  (Bearer <grant>) ──▶  grant の bearer で発行
  │      { name, scopes: ["read"] }
  │  ◀── { id, name, prefix, scopes, key }     平文 key はこの応答限り
  │  POST /api/auth/logout (Bearer <grant>) ─▶ grant を捨てる（best effort、必ず送る）
  │  KeyStore::set                             → OS キーリング
  │  GET /api/v1/tags（banto-tagclient） ────▶ API キー認証（従来どおり）
  │  ◀── 200 { "tags": [...] }                 タグ 0 件でも 200 + []
```

2026-10-04 まではローカル管理中の `POST /api/api-keys` に bearer が要らなかった（Hub が未ロック
ダウン中の管理 REST を無認証で通していた）。banto v3.0.0 追従でその迂回は無くなり、
代わりにローカル管理の grant を先に取る。grant の 403（ロックダウン済み・loopback でない・
Hub に無い = 404）は `NeedsPairing`。

## 2. issue の採用方針との対応

issue #332 本文冒頭の「採用方針（2026-09-14）」＋2026-09-08 のコード検証コメントが現行方針。
そこで決まった 3 点を、この実装は次のように満たしている。

| issue の決定事項                                       | 実装                                                                                                                                                        |
| ------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| キー名の重複と再ブートストラップ                       | 名前を `{app_id}-{installation_id}-{発行時刻(unix秒)}` にする。keyring 喪失後の再発行でも `api_keys.name` の UNIQUE 制約に当たらない。                      |
| `admin` は「原則」ではなく **絶対に**自動発行しない    | crate 内にホワイトリスト（`ISSUABLE_SCOPES = ["read"]`）を置き、`admin` と `write:` を含む要求をネットワーク呼び出し前に `Err` で拒否（ユニットテスト有）。 |
| AC「同一 PC の任意プロセスが偽装できない」は満たせない | 満たすと主張しない。代わりに §7 の「同一 PC 限定である理由」を明記し、ロックダウン後に権限が増えないことを実装で担保する。                                  |

## 3. crate の責務と trait 境界（`crates/banto-hub-bootstrap`）

`banto-tagclient` と同じ方針で、**OS と DB はこの crate の外**に置く。

```rust
pub trait KeyStore {                       // 平文の API キーの置き場（OS キーリング）
    fn get(&self, account: &str) -> Result<Option<String>>;
    fn set(&self, account: &str, secret: &str) -> Result<()>;
    fn delete(&self, account: &str) -> Result<()>;
}

pub trait BootstrapState {                 // 非機密の接続記録の置き場（アプリの設定ストア）
    fn load(&self) -> Result<Option<HubRecord>>;
    fn save(&self, record: &HubRecord) -> Result<()>;
    fn clear(&self) -> Result<()>;
}

pub struct HubRecord {                     // ← キー欄が無いことが「設定 DB に平文が無い」根拠
    pub endpoint: String,
    pub installation_id: String,
    pub key_id: Option<i64>,               // 失効に使う唯一のハンドル
    pub key_name: Option<String>,          // 表示・監査用。失効の検索には使わない
    pub keyring_account: String,           // hub:{host}:{port}{path}:{installation_id}
    pub selected_tags: Vec<String>,
}
```

両 trait は**同期**。keyring 呼び出しは元々ブロッキングであり、dyn 互換にもなる。設定ストアが
非同期なアプリ（chronogazer の `SettingsService` は sqlx）は、bootstrapper を呼ぶ前後で
インメモリの写しを hydrate / flush する（`chronogazer_core::hub::SettingsMirror`）。
`block_on` は使わない（Tauri コマンドは既に同じランタイム上で走るため）。

公開 API:

2026-12-14 の [Hub API キー段 3a](hub-access-simplification-design.md) から、発行リクエストは `scopes: []` を送る。新しいキーは Hub の公開設定に従い、公開された `writable` タグへの書込みにも使える。`connect` は保存済みの無効なキーや keyring から消えたキーを再発行しない。利用者が接続設定をやり直す操作でだけ `reconnect` を呼ぶ。有効なキーを持っている場合はどちらも再利用する。以下の `scopes: ["read"]` による発行と `connect` による再発行の記録は段 3a より前の版が対象。

| API                                     | 役割                                                                                                 |
| --------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| `connect(endpoint)`                     | 保存済みキーを再利用、無ければ状態確認 → 発行 → 保存 → catalog で確認                                |
| `connect_with_scopes(endpoint, scopes)` | 同上（スコープ明示。ホワイトリストを必ず通る唯一の発行経路）                                         |
| `status()`                              | 保存済み設定で状態確認のみ。**発行しない**                                                           |
| `refresh_catalog()`                     | 保存済み設定でタグ一覧を再取得                                                                       |
| `set_selected_tags(tags)`               | 選択タグの保存（空も可）                                                                             |
| `adopt_manual_key(endpoint, key)`       | ロックダウン後の手動連携。平文は keyring、設定には参照だけ                                           |
| `disconnect()`                          | ローカルの設定と keyring を消す。**Hub 側のキーは失効させない**                                      |
| `record()`                              | 保存済み `HubRecord` の読み出し                                                                      |
| `rest_client()`                         | 認証済み `RestClient` を 1 つ作る（#383 段階1、購読用）。未設定／keyring にエントリ無しは `Ok(None)` |

HTTP の内訳:

- 管理 API（`/api/local-admin/status`、`/api/auth/grant/localAdmin`、
  `/api/api-keys[/{id}/revoke]`、`/api/auth/logout`）だけを crate 内の薄い `reqwest` 層で
  叩く。どれにも `X-Banto-Client: banto` を付ける（管理ルーター全体に掛かる CSRF マーカー。
  `/api/v1/*` には付けない）。grant のトークンは `issue`/`revoke`/`logout` に `Authorization`
  として付け、`Zeroizing` に包んで logout の直後に捨てる。
- **catalog は `banto_tagclient::RestClient::fetch_catalog()` を使う**。この crate は catalog の
  ボディを自前で解釈しない。
- 例外が 1 つだけある: `fetch_catalog` は 401 と 403 を `ErrorKind::Unauthorized` 1 つに畳むため、
  §5 の「認証に失敗」と「権限が不足」を分けられない。`banto-tagclient` は変更しない方針なので、
  **`Unauthorized` を受けたときに限り** `GET /api/v1/tags` へステータスだけを読む 1 回の追加
  リクエスト（`AdminClient::probe_tags_status`）を出して 401/403 を分ける。正常系では出さない。

## 4. 発行の規則

| 規則                 | 内容                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| スコープ             | `["read"]` 固定。`ISSUABLE_SCOPES` のホワイトリストに無いものはネットワーク呼び出し前に `Err`。`admin` / `write:*` は将来も追加しない（`admin` キーは MCP 経由でロックダウンを恒久的に迂回できるため）。                                                                                                                                                                                                                                                                                                                                          |
| 再利用               | `connect` はまず keyring を見る。使えるキーがあれば `POST /api/api-keys` を一切呼ばない（起動ごとの発行をしない）。                                                                                                                                                                                                                                                                                                                                                                                                                               |
| 発行の条件           | キーが無い（または無効）かつ `lockedDown: false` かつローカル管理の grant が取れた（`POST /api/auth/grant/localAdmin` が 200）ときだけ。`lockedDown: true`・grant が 403/404 なら発行せず `NeedsPairing`。状態が取れないとき（通信障害）も発行しない。                                                                                                                                                                                                                                                                                            |
| grant の後始末       | 発行（と旧キーの失効、keyring 失敗時の失効）が終わったら、成否に関わらず `POST /api/auth/logout` で grant を捨てる（best effort）。admin 相当のトークンを bootstrap の数要求より長く持たない。                                                                                                                                                                                                                                                                                                                                                    |
| キー名               | `{app_id}-{installation_id}-{発行時刻(unix秒)}`。時刻を含むので keyring 喪失後の再発行で同名衝突しない。                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| 名前重複             | Hub は 409 ではなく `Validation { field: "name" }` を返す。時刻を 1 秒進めて **1 回だけ**再試行する。                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| 旧キーの失効         | 設定に前回の `key_id` があり、未ロックダウン（grant が取れた）なら `POST /api/api-keys/{id}/revoke` を grant の bearer で best effort で呼ぶ。失敗しても続行。                                                                                                                                                                                                                                                                                                                                                                                    |
| 失効の対象           | **自分が発行した id だけ**、しかも**同じ接続先に対して発行したものだけ**。`GET /api/api-keys` で名前から探して失効することは絶対にしない（他インストールのキーを巻き込まないため）。                                                                                                                                                                                                                                                                                                                                                              |
| 接続先の切り替え     | `key_id` / `key_name` / `keyring_account` は接続先に従属する（`api_keys.id` は Hub ごとの行 ID なので、別 Hub で同じ数字が別のキーを指す）。保存済みレコードと**正規化して比較**した接続先が違うときは、前のレコードの `key_id`/`key_name`/選択タグを一切持ち越さず、失効もしない。                                                                                                                                                                                                                                                               |
| keyring のアカウント | `hub:{host}:{port}{path}:{installation_id}`。`path` は正規化後の値なので必ず `/` で始まり `/` で終わる（ルートは `/`、接頭辞付きは `/hub/`）。**パス接頭辞まで含める**のは、リバースプロキシ配下で `host:port` が同じでも接頭辞だけ違う 2 つの Hub があり得るため（含めないと keyring のエントリを共有して上書きし合う）。`/` はエスケープしない（keyring のアカウントはどのバックエンドでも不透明な文字列で、この値を解析し直すこともない）。保存済みレコードの `keyring_account` は**そのまま使う**ので、古い綴りで保存されたエントリも読める。 |
| keyring 書き込み失敗 | 発行直後に `KeyStore::set` が失敗したら、発行したキーを best effort で失効させてから `Err`。誰も持っていないキーを Hub に残さない。                                                                                                                                                                                                                                                                                                                                                                                                               |
| 確認                 | 発行後に `fetch_catalog()` で**認証確認**する。到達確認だけで「認証済み」にしない。                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| 切断                 | `disconnect()` は設定と keyring だけを消す。Hub 側のキーは残る（共有サーバー上のキーを失効させるかは管理者の判断であり、ローカル設定の削除はその判断ではない）。                                                                                                                                                                                                                                                                                                                                                                                  |

## 5. 6 状態（+ `keyTripped`、#446）

> **2026-09-25（#446）で 7 つ目の `keyTripped` を足した**（wire: `{"state":"keyTripped"}`）。
> トリップしたキーは REST で `403 {"error":"key_tripped"}`（#435）を返すが、それまでは他の 403 と
> 同じ `forbidden`（「読み取り権限のあるキーを発行し、採用してください」）になり、購読の案内
> 「管理者に解除を依頼、同じキーのまま再開」と**逆のことを同時に言っていた**。403 のときだけ
> 状態確認の要求の本文を読み、banto-hub の固定のエラーコード `key_tripped` と一致するかだけを見る
> （本文はログにも保存にも出さない）。`connect()` は `keyTripped` のキーを**失効も再発行もしない**
> （`unreachable` と同じく、そこで止まる）。失効・期限切れ・存在しないキーは REST ではどれも同じ
> 401 なので、`authFailed` 1 つのまま（理由はストリームの close 1008 からしか分からない、§10.6）。

| 状態                     | 意味                                                                           | 画面での次の一手                                             |
| ------------------------ | ------------------------------------------------------------------------------ | ------------------------------------------------------------ |
| `notConfigured`          | 接続先が未設定                                                                 | URL を入れて「接続」                                         |
| `connected { tagCount }` | 認証済みで catalog を読めた。**`tagCount: 0` も正常**                          | タグを選んで保存（0 件なら「接続済み・利用可能なタグなし」） |
| `authFailed`             | 保存済みキーが無効（HTTP 401）                                                 | 「接続」で再発行（ロックダウン済みなら連携が必要）           |
| `forbidden`              | 認証は通るが read スコープが無い（HTTP 403、`key_tripped` 以外）               | 管理者発行のキーを手入力して採用                             |
| `keyTripped`             | 保存済みキーがトリップしている（HTTP 403 `{"error":"key_tripped"}`、#446）     | 管理者に解除を依頼。**キーは捨てない**（同じキーで戻る）     |
| `unreachable { cause }`  | 通信障害・応答不正（`transport`/`protocol`/`server_error`/`invalid_endpoint`） | URL と Hub の稼働を確認                                      |
| `needsPairing`           | ロックダウン済み かつ 使えるキーが無い                                         | 管理者発行のキーを手入力して採用                             |

> **v1 はレコードを 1 件しか持たない**ので、接続先を切り替えると前の接続先の `key_id` は忘れる。
> 前のキーは Hub と OS キーリング（接続先ごとに別アカウント）に残り、そちらへ戻ったときは
> キーリングのエントリが使えればそのまま再利用され、使えなければ**新しい名前で**発行し直す
> （古いキーは Hub 側に残るので、不要なら管理画面で失効させる）。放置するのは「他インストールの
> キーを触らない」と同じ原則による。

**エラーを空のタグ一覧に置き換えない**のがこの分類の要点。`HubConnection.catalog` は
`Connected` のときだけ `Some` で、失敗時は `None`（空の snapshot ではない）。UI 側の
`HubView.tags` も同じ規約で `null` と `[]` を区別する。

## 6. chronogazer 側の配線

> **2026-12-05（#1324 段 5）: この節以降の chronogazer 側の配線は、v0.3.0-alpha.6 までの記録です。** ChronoGazer の Hub 経由のつなぎ（`hub.rs`・`hub_tls.rs`・`key_store.rs`・REST `/api/hub*`・Tauri の Hub のコマンド）は消した。`banto-hub-bootstrap` は temp-scada が使うので残る。**alpha.6 の ChronoGazer が Hub に発行させたキーは、切断しても（上の「切断」の規則）Hub に残り、段 5 のあとも自動では失効しない。** 更新の前に管理者が接続先とキー ID を控え、OPC UA へ移った後に不要と確かめたキーだけを Hub の管理画面で失効する（共有のキー・手で採用したキーは失効しない。名前だけで突き合わせない。手順は [ChronoGazer の README](../../apps/chronogazer/README.md) の「alpha.6 から上げるとき」）。

| 層          | 実体                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| keyring     | `apps/chronogazer/src-tauri/src/keyring_store.rs` の `KeyringKeyStore`（alpha.6 までの当時のサービス名は `dev.tyaro.chronogazer`。Hub の配線を消した後の現行の自動ログイン用のサービス名は 2026-12-06 から `com.bantoworks.chronogazer` で、旧い名前の資格情報は引き継がない）。アカウントは `hub:{host}:{port}{path}:{installation_id}`。自動ログイン用の `set_password`/`get_password`/`delete_password` は薄いラッパとして互換維持） |
| 設定        | `apps/chronogazer/core/src/hub.rs`。設定 KV の `hub.record`（`HubRecord` の JSON）と `hub.installation_id`（UUID v4）                                                                                                                                                                                                                                                                                                                   |
| サービス    | 同 `HubService`（`status`/`connect`/`adopt_manual_key`/`refresh_catalog`/`disconnect`。#383 段階3 P4 で `set_selected_tags` を外し、`catalog_for_registration`/`clear_legacy_selection`/`registry_changed` を足した）                                                                                                                                                                                                                   |
| Tauri       | `hub_status` / `hub_connect` / `hub_refresh_catalog` / `hub_adopt_manual_key` / `hub_disconnect`（admin 限定）。P4: `hub_catalog` / `hub_dismiss_legacy_selection`（editor 以上）                                                                                                                                                                                                                                                       |
| REST（LAN） | `/api/hub`（GET/DELETE）・`/api/hub/connect`・`/api/hub/adopt-key`・`/api/hub/refresh`（admin 限定）。P4: `/api/hub/catalog`・`/api/hub/legacy-selection/dismiss`（editor 以上。`/api/hub/selected-tags` は外した）                                                                                                                                                                                                                     |
| 画面        | 設定カテゴリ `hub`（ラベル「Hub接続」、6 番目）。`HubSection.svelte` / `lib/banto/hubAdmin.ts`                                                                                                                                                                                                                                                                                                                                          |

`installation_id` は `uuid` クレートを足さず、既にワークスペース依存にある `getrandom` で
128 ビットを取り version 4 / variant 1 のビットを立てて生成する（Cargo.lock に新しいノードを
増やさない）。

**実行形態と keyring**: keyring は `src-tauri` だけの依存（ワークスペース `Cargo.toml` の注記どおり、
`chronogazer-core` は CI コンテナでもビルドできる必要がある）。そこで `KeyStore` の実装は呼び出し元が
渡す:

- デスクトップ（`src-tauri`）… `KeyringKeyStore`。LAN ブラウザ向けの組み込みサーバーにも**同じ実体**を
  渡すので、LAN 経由でも Hub 接続を設定できる。
- `banto-serve`（Tauri 非依存の開発・E2E 用サーバー）… `hub::UnavailableKeyStore`。読み出しは
  「エントリ無し」、書き込みは失敗する。平文キーを設定 DB やファイルに落とす代替経路を作らないため。
  到達確認・ロックダウン判定・未設定判定といった「キーを保存しない範囲」はそのまま動くので、
  E2E はこのサーバーで実施できる。

### 6.1 TLS とピン（#644 PR3b、2026-11-13 オーナー決定）

Hub が止まっている間に、その loopback のポートを別のプロセスが先に取ると、平文の http では
その相手にローカル管理の要求や API キーが届く。これを塞ぐため、ChronoGazer は**接続先が loopback の
ときは Hub の証明書を pin した https でだけ話す**（Hub のサービスと、同じ利用者の Hub のデスクトップ版の
証明書。#1121）。決まりは
`apps/chronogazer/core/src/hub_tls.rs` の `HubTlsPolicy`（`banto_hub_bootstrap::HubTlsSource` の実装）に
1 つだけある。

| 接続先                                        | 扱い                                                                                                                                                                                                                                                                   |
| --------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| loopback（`127.0.0.0/8`・`localhost`）の http | 断る。何も送らず、「`https://127.0.0.1:8723` で接続し直す」と、動かし方ごとの案内を出す（Tauri は Hub のデスクトップ版を起動しておくか、Hub をサービスで動かし管理者で `prepare-hub-tls`。chronogazer-server は Hub をサービスで動かし管理者で `prepare-hub-tls`）     |
| loopback の https                             | 2 つの置き場（サービスの `%ProgramData%\BantoHub\tls\`、今の利用者の `%LOCALAPPDATA%\BantoHub\tls\`）の所有者・DACL を確かめてから `hub-cert.pem` だけを読み（`banto-hub-tls-trust`）、通った証明書（最大 2 枚）を pin する。chronogazer-server はサービスの置き場だけ |
| それ以外（LAN）の http                        | 今までどおり pin なし（#644 の範囲外）                                                                                                                                                                                                                                 |
| それ以外の https                              | 今までどおり断る（pin が無い）                                                                                                                                                                                                                                         |

- IPv6 の loopback（`::1`、IPv4-mapped の `::ffff:127.x.x.x`）も loopback として扱う（Hub は `::1` では待ち受けないので https は繋がらないだけ）。それ以外の IPv6 は LAN 扱い。
- 同じ PC のデスクトップ版の Hub（同じ利用者）とは、その利用者の置き場の証明書で繋がる。chronogazer-server は
  サービスの置き場だけを読むので、デスクトップ版の Hub とは繋がらない（設計 §4.6）。別の利用者のデスクトップ版の
  Hub とも繋がらない（その証明書を pin に持たないため）。
- **「無い」と「あるが通らない」を分ける**。デスクトップだけの PC ではサービスの置き場が無いのが普通なので、
  置き場が「無い」ことは黙って pin から外す。「あるが通らない」（所有者・露出の異常、期限切れなど）置き場は
  pin に入れず、**繋がっていても**警告を出す。警告は `HubView` と、2 秒ごとに読む購読のポーリングの応答
  `HubSubscriptionView` の `tlsWarnings` に載り、設定画面（Hub 接続）に出る（ログにも出る）。
  両方とも使えなければ上と同じ `HubTls` の誤りで断る。
- **露出を見た証明書は二度と使わない**。鍵が別のアカウントに読める状態だった証明書は、その拇印を失効の記録に
  書き足し（利用者の記録は A・B の 2 か所、サービスの記録は `%ProgramData%\BantoHub\tls-revocations\` で
  読むだけ）、アクセス許可を直しても pin に入れない。戻すのは、Hub 側で鍵と証明書を作り直したとき
  （サービスは管理者の `prepare-hub-tls --renew`、デスクトップ版はトレイの「TLS の証明書を作り直す」）。
  利用者の記録の整える手順は、見張りの周期ごと（30 秒）と、保存済みの接続先の操作・接続・手入力のキーの採用の
  入口で走らせる（利用者の記録が整っているときの入口の省き方は設計 §7 PR4a）。
- 証明書は**操作ごとに読み直す**（bootstrap は 1 回の操作で 1 回だけ聞き、その操作の管理の要求と
  catalog の読み取りは同じ pin を使う）。`prepare-hub-tls --renew` で作り直しても ChronoGazer の
  再起動は要らない。購読の世代は pin の目印（証明書のハッシュ）も同一性に含めるので、状態の確認・
  収集の開始など次の操作で新しい pin で張り直す。何も操作しない間も、見張り（§10.5）が pin した世代なら
  `Live` の間も含めて周期ごと（30 秒）に証明書を読み直し、置き場の確かめをやり直して、目印（置き場ごとの
  証明書のハッシュと失効の状態の組）を世代のものと比べる。違えば catalog を新しい pin で読み直して張り直し、
  使える証明書が無くなったら世代を止める（pin を使わない世代では読まない。一時的に読めないだけのときは
  購読が 1 回止まり、次の周期で張り直す）。
- **保存済みの loopback の http は書き換えない**。状態の確認・購読の再開・収集の開始は
  `{"state":"unreachable","cause":"hub_tls"}` と、`HubView.endpointProblem`・購読の停止理由に上の案内を
  出して止まる（記録・キーは触らない）。https は port も違うので keyring の口座が別になり、
  接続し直すと新しいキーが発行される。入力された loopback の http で「接続」すると、入力欄の横に
  同じ案内を出して断る（`banto_hub_bootstrap::ErrorKind::HubTls`）。
- 証明書を読めないとき（置き場が無い・露出している・壊れている）は理由と対処（サービスの置き場なら
  `prepare-hub-tls`・`--renew`・所有者と ACL の直し方、利用者の置き場なら Hub のデスクトップ版のトレイでの
  作り直し）を、動かし方ごとに同じ形で出す。非 Windows では「この OS では読めない」で断る。
- 製品の host（デスクトップ・`chronogazer-server`）はこの決まりを固定で使い、切り替える口は無い。
  loopback の http を受ける `HubTlsPolicy::plain_loopback_http_for_dev()` は、模擬 Hub を相手にする
  テスト・実機確認のハーネス（`examples/`）・開発用の `banto-serve` の `BANTO_HUB_LOOPBACK_HTTP=1`
  （E2E のモック Hub 用。配布しない）・`chronogazer-server` のデバッグビルドだけの同名の環境変数
  （結合テスト用。`cfg(debug_assertions)` でリリースビルドからはコードごと消える）だけが使う。

## 7. 同一 PC 限定である理由

banto-hub は**未ロックダウンのまま非 loopback バインドで起動することを拒否する**
（`local_admin::enforce_loopback_when_local_admin`、[tag-server-design.md](tag-server-design.md) §5.6 制約1）。
したがって自己発行の窓が開いている間、Hub はネットワークに露出していない。加えて
ローカル管理の grant は **loopback の接続元にしか発行されない**（banto v3.0.0 ADR-0017、
`require_loopback_peer`）。

- 利点: 「LAN 越しに第三者が勝手にキーを取る」は起動時点で構造的に不可能。
- 限界: **別 PC の Banto アプリはこの方式ではカバーされない**。別 PC からは、管理者が Hub の
  管理画面で発行したキーを `adopt_manual_key`（画面の「このキーを採用」）で渡す。

ロックダウンは**この機能のためにも、解除も無認証化もしない**。ロックダウン済み Hub に対しては
自己発行を試みることすらせず `NeedsPairing` を返す。

監査: ローカル管理中の発行は actor が synthetic の `localAdmin` として記録されるため、どのアプリが
発行したかは actor からは判別できない。キー名は監査 detail に入るので、`{app_id}-{installation_id}-{時刻}`
という命名がそのまま追跡手段になる。

## 7.1 #1389 をまたぐ版の組み合わせ

#1389 で Hub の管理 API の URL が変わった（`/api/commissioning/status` → `/api/local-admin/status`、
`POST /api/auth/grant/commissioning` → `POST /api/auth/grant/localAdmin`。別名は残していない）。
grant 方式そのものの導入は v0.2.0-alpha.28 で、URL の改名とは別の時期（導入の履歴は
[banto-hub-operations.md §3・§19](banto-hub-operations.md)）。`Bootstrapper::connect` は
**保存済みキーが有効ならそれを再利用して終わり**（`bootstrap.rs` の「1. Reuse」）で、
新規・キーが無効のときだけ status → grant → キーの自己発行へ進むため、影響は次のとおり。

| 場面                       | 旧 SDK × 新 Hub（`/api/commissioning/*` を呼ぶ）                             | 新 SDK × 旧 Hub（`/api/local-admin/*` を呼ぶ）                |
| -------------------------- | ---------------------------------------------------------------------------- | ------------------------------------------------------------- |
| 有効な保存済みキーの再利用 | 動く（status を呼ばない）                                                    | 動く（同左）                                                  |
| 初回接続（キーが無い）     | 止まる。status が 404 → `ServerError`（`unreachable`）で、自己発行に進まない | 止まる。同じく status が 404 → `ServerError`（`unreachable`） |
| 無効になったキーの再発行   | 止まる（同上）                                                               | 止まる（同上）                                                |

根拠: `crates/banto-hub-bootstrap/src/admin.rs` の `locked_down()` は 2xx 以外を
`UnreachableCause::ServerError` にする（404 を要ペアリングにしない）。`bootstrap.rs` は
`Err(cause)` を `HubStatus::unreachable(cause)` にして終える。`NeedsPairing` になるのは
status が通ったあとの grant の 403・404 と `lockedDown: true` のときだけ。
旧い SDK の例: temp-scada の scada-host が固定している banto-industrial の `99b0b9c3`。

- **推奨の更新の順**: Hub と、それにつなぐ SDK の利用側（ChronoGazer・temp-scada）を**合わせて**更新する。
  temp-scada は SDK の固定を #1389 以降へ上げてから配る。ChronoGazer のインストーラは Hub と別なので、
  同じ作業の中で両方を入れ替える。
- **混在中の回避**: キーを手で発行して入れる手順（Hub の管理画面または `POST /api/api-keys` で発行する:
  [banto-hub-operations.md §3「管理 REST」](banto-hub-operations.md)。クライアントへの入れ方は
  `adopt_manual_key`＝§3 の表）。`adopt_manual_key` は status を呼ばずカタログだけで確かめるので、
  URL の食い違いに影響されない。**ただし ChronoGazer の画面は、接続が `unreachable` のときは
  手動キーの入力欄を出さない**（`apps/chronogazer/src/lib/banto/hubAdmin.ts` の `needsManualKey` は
  `needsPairing`・`forbidden` だけ）ので、混在で自己発行が止まった端末では画面からは入れられない。
  混在の期間は有効なキーを持つ端末に任せ、キーが無い端末は先に更新する。
- **混在中は、接続できている ChronoGazer で［切断］を押さない**: ChronoGazer の［切断］は一時停止ではなく、
  保存済みの接続と端末側の API キーを消す（`bootstrap.rs` の `Bootstrapper::disconnect`。Hub 側のキーは
  失効しない）。続けて接続し直すと上の食い違いで `unreachable` になり、画面から手動キーを入れ直せない。
  temp-scada の同じ名前の操作は読み取りを止めるだけで保存情報を残すので、これは ChronoGazer だけの注意。
- **受入の確かめ方**: 既存キーの再利用は、切断せずに同じ接続先・同じ Windows ユーザーでアプリを再起動して
  確かめる。切断後・無効なキー・初回接続は、別の使い捨てのプロファイルで確かめる。

## 8. この PR に含まれないもの

- ~~**購読**（`banto_tagclient::RestClient::start` / `TagClientHandle`）~~ → **#383 段階1 で実装済み**
  （§10）。#332 の時点では `start()` を一度も呼んでいなかった（空の requests は
  `ErrorKind::InvalidTagSelection` で拒否される、という理由もあった）。**Hub 経由のタグの値の保存
  （tstore）とトレンド・計器表示も実装済み**（#383 段階3、2026-10-10 に方針決定: Hub を接続種別 `hub` として
  `banto-collect` が収集する、plan.md §5。P2〜P5 を 2026-10-11 に実装し、P6 の実機確認も同日。#383 は閉じた）。**SLMP / Modbus TCP 直結は実装済み**
  （段階2 = R1-B/R1-C、トレンド・計器表示も R1-D で直結のタグ分は実装済み）。
- **relay-wright への配線**（**保留**）。crate は app 非依存なので、`KeyStore`/`BootstrapState` の
  実装と設定カテゴリを足すだけで同じものが使える — が、relay-wright 自体が 2026-09-17 の
  オーナー決定で凍結（構想の練り直し、plan.md §4b）、2026-09-24 に main から外してタグ
  `archive/relay-wright-2026-09-24` に退避した。途中まで書いた配線はブランチ
  `archive/relay-wright-332-wip` に WIP として残してある（未 push・未完成）。
- Named Pipe / 実行ファイル署名検証 / mTLS / LAN pairing / 独自 Trusted Client 認証。
- **banto-hub 側の変更**（2026-10-04 までは変更ゼロ。banto v3.0.0 追従で Hub に
  `POST /api/auth/grant/localAdmin` が増えた）。前提は
  `apps/banto-hub/core/tests/client_bootstrap.rs` が固定している（ローカル管理中の status は未認証で
  読める / `X-Banto-Client` は必須 / ローカル管理中でも `POST /api/api-keys` は未認証なら 401 /
  grant は loopback にだけ 200、LAN・peer 不明は 403 / grant の bearer で `read` キーを発行できる /
  logout で grant は無効になる / タグ 0 件でも `/api/v1/tags` は 200 + `[]` / 重複名は
  `validation` の `name` エラー / ロックダウン後は grant が 403、以前の grant も 401）。

## 9. テスト

| 場所                                                    | 内容                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `crates/banto-hub-bootstrap`（28 本）                   | モック Hub 相手の再利用／自己発行／ロックダウン／401・403・通信障害／keyring 喪失後の revoke + 別名再発行／名前重複の 1 回再試行／スコープ拒否／切断／手動キー採用／`rest_client()` の 3 ケース                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `apps/chronogazer/core`（hub モジュールと REST）        | `installation_id` の生成と再利用、設定 KV に平文が無いこと、空選択の保存、切断、壊れた記録の扱い、購読要求の分岐（購読不可・重複・空）と SDK の解決結果（未解決・全件未解決からの復帰）、fingerprint が同名再作成（stable ID の変化）では変わらないこと、資格情報変更／終端状態での強制張り直し、起こすと張り直すが食い違わないこと、落ち着いた停止では catalog を撃たないこと、close 1008 の理由ごとの再試行の頻度（#446）、見張りが 1 本だけ起動すること・操作と直列化されること・レコード判定の前に hydrate すること、keyring 不可でも 6 状態が壊れないこと、`HubView` の JSON 形、`/api/hub/*` の admin 限定と未設定応答。**モック Hub（catalog → WS → REST values）で購読を実際に成立させ、値が画面の形まで届くこと・未知のラベルを丸めないことを固める 1 本**を含む |
| `apps/banto-hub/core/tests/client_bootstrap.rs`（3 本） | Hub 側の前提（§8）の回帰固定                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `apps/chronogazer` vitest（`hubAdmin.test.ts`）         | 6 状態 → 画面文言のマッピング（状態が互いに潰れない／タグ 0 件が失敗にならない）、購読 7 状態 → 文言（`stopped` は理由を必ず併記）、close 1008 の理由ごとの案内（#446）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `e2e/tests/user-settings-hub.spec.ts`                   | admin にカテゴリが出る／到達不能 URL で「Hubに到達できません」になり設定は保存されない／購読ブロックが「停止」を理由付きで出し値の表を出さない／非 admin では見えず直接遷移は弾かれる                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |

## 10. 購読（#383 段階1）

**選んだタグを実際に購読して値を受け取る**ところまで。SLMP / Modbus TCP 直結（段階2）は R1-C で実装済み。

**#383 段階3 の P3（2026-10-11）で足したこと**: 購読するタグ集合は **設定画面の選択（`hub.record.selected_tags`）∪
収集の需要**になった。需要は収集の開始のたびにレジストリの `protocol = hub` の接続の有効なタグの外部名から作り
（`HubService::prepare_collect`、設定 KV には書かない）、停止で取り下げる（`release_collect`、Hub は叩かない）。
同一性（§10.1）・未解決（§10.2）はこの和集合について判断する。収集は購読ロックを取らずに現世代の `watch` の
写し（`HubFeed`）を読む（`HubSampler`、`banto_collect::ExternalSource`）。需要が変わって突き合わせがまだのときは、
見張り（§10.5）が追加で 1 回張り直しに行く。保存（tstore）・品質の対応は `crates/banto-collect/src/external.rs`。
トレンド表示・しきい値の結合は P5（plan.md §5。2026-10-11 に実装、下）。

**#383 段階3 の P5（2026-10-11、オーナー決定）で替えたこと**: 購読が運ぶ値の出所（`value_source`）を**収集は解釈しない**。
`HubSampler` が `banto_collect::ExternalReading` に写すのは値と品質だけで（`ExternalValueSource` は廃止）、Hub が
`simulation`・`derived_simulation`・未知のラベルを付けた値も Good なら現在値に出て記録される（アプリごとに責務を分け、
シミュレーション値でも動作を確認できる方を優先する、という決定。ChronoGazer 自身の接続単位のシミュレーションは従来どおり
記録しない）。`banto-tagclient` の `ValueSource` は変えていない（設定画面の「登録済みのHubタグ」の表は従来どおり出所を持つ）。
Hub が Live でない間の Bad + null・`stale` の Stale + null・未知の品質の Bad は不変。外部接続の再接続は回数を数えず
（`attempt = 0`）、画面は「再接続中」とだけ出す。

**#383 段階3 の P4（2026-10-11）で替えたこと**: 購読するタグ集合は **登録済みの hub タグ ∪ 収集の需要**になった
（`wanted_tags`）。登録済みのタグはレジストリの**有効な** `protocol = hub` の接続の下のすべてのタグの外部名
（`HubService::refresh_registered` / `hub_tags::subscribed_external_names`。グループ・タグの有効フラグには依らない。Hub 接続を無効にすると外れる、2026-10-11 オーナー決定）で、**収集を止めていても購読する**（設定画面が現在値を
出すため）。需要は登録済みの部分集合なので収集の開始・停止では集合が変わらず張り直さない。集合が変わるのは
登録を変えたときだけで、レジストリを変えた REST・Tauri の後（`registry_changed`、張り直しのタスクを 1 本だけ
予約）・突き合わせの頭・見張りの各周期にレジストリを読み直す。`banto-tagclient` は購読を接続を保ったまま
足し引きする口を持たない（`RestClient::start(requests)` は世代の間固定）ので、登録を変えると 1 回張り直し、
収集中なら数周期のあいだ Hub 経由のタグが Bad になる（オーナー決定で許容）。**設定画面の選択
（`hub.record.selected_tags`）は購読から外した** - P3 までは選択を収集中に変えるたびに張り直していた。選択は
読むだけ残し、「タグ設定」の「Hub から追加」が 1 度だけ事前にチェックし、最初の登録か明示の破棄
（`clear_legacy_selection`）で消す。選択の保存の口（`set_selected_tags`・`PUT /api/hub/selected-tags`・
`hub_set_selected_tags`）は外した。以下の §10.1〜の「選択タグ」は、P4 からは「登録済みのタグ ∪ 需要」と読む。
開始時の突き合わせで外したタグは需要に残さない（`narrow_collect`）。

SDK が Hub の catalog と購読を同じ世代で管理する。選んだタグが一部無くても、解決できるタグの値は
記録できる。ChronoGazer は接続先、資格情報、要求するタグ集合を管理する。

### 10.1 世代の同一性 = 接続先 + 購読するタグ集合（external name）

**1 接続 = 1 世代**。`chronogazer_core::hub::HubService` が `TagClientHandle` を 1 つだけ所有し
（`banto-hub-bootstrap` は世代を所有しない — `rest_client()` で認証済みクライアントを渡すだけ）、
その同一性を **`(正規化した接続先, 名前でソートした external name の集合)`** で
判定する。

**stable ID は含めない**（2026-09-30 オーナー決定、[scada-design.md](../scada/scada-design.md) §9.6）:
`banto-tagclient` の Binding は購読も書き込みも `external_name` で行い、`StableTagId` は使わない。
Hub 側でタグを消して同じ名前で作り直すと `StableTagId` は変わるが、SDK が次の再バインドで**名前から**
解決し直すので、古い ID に固定されて unresolved のまま復帰することはない（以前はこれを避けるため
stable ID まで同一性に含めていた。Copilot F4）。**改名**は破壊的変更で（tag-server-design.md §4.1）、
旧名は catalog に無いので `unresolved` に出る。選択を新しい名前へ直す必要がある。

| 状況                                                                | 世代                                               |
| ------------------------------------------------------------------- | -------------------------------------------------- |
| `Connected` 以外                                                    | 落とす（理由を出す）                               |
| `Connected` だが購読要求が空                                        | 落とす（**異常ではない**。理由と購読不可を出す）   |
| `Connected` で同一性が一致（観測のための突き合わせ、現世代は正常）  | **何もしない**                                     |
| `Connected` で同一性が一致 だが `connect` / `adopt_manual_key` の後 | 張り直す（新しいキーを使う）                       |
| `Connected` で同一性が一致 だが現世代が `Unauthorized`              | 張り直す（キーリングが更新されているかもしれない） |
| `Connected` で同一性が違う／世代が無い                              | 既存を止めてから新しく張る                         |
| `rest_client()` が `None`（keyring 不可）                           | 世代を持たない（理由を出す）                       |

**`status()` を叩くたびに張り直さない**のがここで一番大事な不変条件。設定画面は 6 状態の表示の
ために `GET /api/hub` を呼ぶが、同じ接続先・同じタグ集合である限り WS は再接続されない。
`TagClientHandle::restart` は使わず素直に stop → start する（`restart` は自身を消費する API で、
こちらはどのみち keyring から `RestClient` を作り直すため、所有関係が単純になる方を採る）。

**資格情報が変わったら必ず張り直す**: `connect` / `adopt_manual_key` は突き合わせに
「資格情報が変わったかもしれない」という印（`Trigger::CredentialsChanged`）を付ける。これが無いと、
`unauthorized` で止まった後にキーを入れ直しても接続先とタグ集合は同じままなので、同一性の比較だけで
「同じだから何もしない」になり、**新しいキーがいつまでも使われない**。あわせて、現世代が
`Unauthorized`（`banto-tagclient` にとって終端状態）なら観測のための突き合わせでも張り直す。

### 10.2 未解決タグ・購読できない名前を潰さない

購読に使える external name を重複なくすべて SDK に渡す。`unsupported` は ChronoGazer が
要求を組み立てる段階で判定し、`unresolved` は SDK の現世代の解決結果から表示する。

- **`unsupported`（そのままでは購読要求に載せられない名前）**:
  - **名前の綴り**: 購読要求はタグ名を**カンマ区切り**で並べるため、名前自体にカンマを含められない
    （`stream_core::validate_tag_selection`。空白だけの名前も同様）。これらの名前を要求から除外し、
    残りを SDK に渡す。直し方は「名前を直す」。
  - なお、**別々の名前が同じ `StableTagId` を指す catalog**（Hub 側の不整合）でも、購読の鍵は名前なので
    どちらも購読できる（2026-09-30 以前は先勝ちで 1 つだけ購読していた）。`resolve_bindings` が
    fail closed するのは、catalog 内の `external_name` の重複（`DuplicateCatalogExternalName`）だけ
    （retryable でも rebindable でもないので終端）。**Hub の不整合はクライアント側では救えない** —
    ただし終端した世代は §10.5 の見張りが拾い続けるので、Hub 側が直れば自動で復帰する。
- **`unresolved`（catalog に無い名前）** は Hub から消えたか、権限で見えないタグを表す。SDK は解決できた
  タグを購読し、全件が未解決なら `unbound` で待つ。Hub に同名のタグが戻ると再解決する。
- 重複する名前は 1 つに畳む（`resolve_bindings`/`start` は重複 `binding_key` / 重複 `external_name` を
  エラーにするため、通す前に潰す）。
- 購読可能な要求が 0 件なら `start()` を呼ばず、「タグ未選択」または「全部購読不可」を表示する。
  `unbound` では解決数を 0 とし、未解決名を表示する。解決結果がまだ公開されていない間は、
  件数欄は要求数を示す。
- `binding_key` は external name をそのまま使う（画面の行と 1:1 に対応させるため）。

### 10.3 購読の失敗は接続の 6 状態を汚さない

購読の状態は §5 の 6 状態とは**別軸**（`HubView.subscription`）。購読が張れない理由
（タグ未選択／全部購読不可／keyring 不可／未接続）は `subscription.reason` にだけ出て、
`HubStatus` は変わらない。`values` が入るのは `state === "live"` のときだけ
（SDK の現世代の snapshot に値があるときだけ表示し、解決結果も同じ snapshot から読む）。

`banto-serve` は `UnavailableKeyStore` なので `rest_client()` が常に `None` を返し、**購読を
張れない**。これはエラーではなく理由付きの「停止」として表示する。なお `Bootstrapper::refresh_catalog()`
はキーリングにエントリが無いと `rest_client()` に到達する前に `AuthFailed` を返すので、購読側は
`AuthFailed` のときだけ `rest_client()` を確認して**「キーを取り出せない」と「キーが拒否された」を
分ける**（原因も次の一手も違う。前者はデスクトップアプリから接続し直す、後者は再接続か手動キーの
採用）。`rest_client()` は keyring を読むだけでネットワークを叩かないので、この確認で往復は増えない。

**ただし UI では認証エラーを合流させる**: catalog は読めていて WS のハンドシェイクだけが 401/403 だと、
接続状態は `connected` のまま購読だけ `unauthorized` になる。バックエンドで 2 つを別軸に保つのは
正しいが、画面で合流させないと**ユーザーに直す手段が無くなる**（手動キーの入力欄が接続側の状態でしか
出ないため）。そこで手動キーの導線は「接続側が `needsPairing`/`forbidden`」**または**「購読が
`unauthorized`」で出し、文言も接続側の認証エラーと同じ導線（再接続で再発行 / 管理者発行のキーを採用）
へ誘導する。ユーザーにとって両者は同じ「認証が通っていない」なので、「接続設定の状態とは別」と
言い切らない（別軸なのは内部の話）。

### 10.4 ポーリング口と起動時 resume

- **`hub_subscription` / `GET /api/hub/subscription`**（admin 限定）はメモリ上の `watch` を読むだけで
  **ネットワークを叩かない**。設定画面は Hub 設定ページを開いている間だけ 2 秒間隔でこれを読み、
  タブが隠れたら止める。catalog を毎回取り直す `GET /api/hub` はポーリングに使わない。
  画面側は**完了してから次を予約する自己再帰**で回す（一定間隔で投げると、遅れた古い応答が新しい
  応答のあとに着いて表示を巻き戻せる）。明示操作（接続・切断・一覧更新）との競合も同じ形で潰す:
  明示操作の結果を反映するたびに進める番号を送信前に覚えておき、**着いたときに番号が変わっていたら
  そのポーリング応答は捨てる**。停止・再開との競合も同様に世代番号で潰す - タブを隠した瞬間に飛んで
  いた要求が再表示後に解決したときに次のタイマを張ると、再開後のループと**二重に回り続ける**ので、
  **応答の適用も次回の予約も**送信時の世代が現役のときだけ行う。
  **view を返さない操作（選択の保存、204）も明示操作として番号を進める**こと - 進めないと保存中に
  飛んでいた応答が保存後に受け入れられ、止めたはずの古い購読を「受信中」として表示してしまう。
  保存のあとは購読状態を取り直して即座に反映する（次のポーリングを待たない）。
- **設定を触る操作は 1 本のロックで直列化する**（`status` / `connect` / `adopt_manual_key` /
  `refresh_catalog` / `set_selected_tags` / `disconnect` と、見張りの再試行）。設定ストアの写しは
  「読む（`hydrate`、`dirty` を落とす）→ 触る → 書き戻す（`flush`、変更分だけ）」で使うので、
  ここに見張りのティックが割り込むと**ユーザーの変更が黙って消える**: 選択を写しに書いた直後
  （`dirty`）にティックの `hydrate` が古い DB の値で写しを置き換えて `dirty` を落とすと、続く
  `flush` は「変更なし」と見て何も書かずに成功を返す。ロック順序は**操作（外）→ 購読（内）**で
  固定し、突き合わせ（`reconcile*`）は操作ロックを取らない前提にする。**ポーリング経路は操作ロックを
  取らない**（購読ロックだけ）ので、2 秒ごとの読み取りが Hub 往復のある操作を待たされない。見張りが
  操作ロックを取れないときは**待つ**（周期が 30 秒なので待ちは短く、次の周期を落とすより素直）。
- **最終受信時刻は `banto-tagclient` から導かず、こちらで覚える**。`current()` は `Live` を離れると
  捨てられるので、そこから出すと再接続・再バインドに入った瞬間に消える — まさに「最後にいつ受けたか」
  を知りたい場面で消えることになる。live なスナップショットを見たときに記録する。観測するのは画面の
  ポーリングと見張りの各周期なので、**更新の粒度は最大 30 秒**。世代ごとに `watch` を購読する専用
  タスクは立てない（タスクを増やさずこの精度で足りる）。
- **残すか捨てるかは「同じ購読についての事実であり続けるか」で決める**。一律で捨てないのは、
  **いつまでデータが来ていたかが記録計の診断に一番効く**から。一律で残さないのは、**別の Hub・
  別のタグ集合の時刻を出すと嘘になる**から。判定は（正規化した接続先, ソート済みの選択タグ）という
  粗い同一性で、[`Fingerprint`](../§10.1) が購読可能な要求だけを使う一方、こちらは選択タグ全部から作る — catalog を読めない場面
  （切断中・認証エラー中）こそ「同じ購読が止まっているだけか」を判断したいため。

  | 状況                                                         | 最終受信時刻                                           |
  | ------------------------------------------------------------ | ------------------------------------------------------ |
  | 終端エラーで停止 / 再試行待ち / `Unauthorized` / `Rebinding` | **残す**（同じ接続先・同じ選択のまま止まっているだけ） |
  | 同じ接続先・同じ選択のまま張り直し                           | **残す**                                               |
  | 接続先が変わった / 選択タグが変わった                        | **捨てる**（別の購読になった）                         |
  | 切断（`disconnect`）/ レコードが無くなった                   | **捨てる**（その購読がもう無い）                       |

  画面は `live` でないときに「（購読は停止しています）」等を同じ行へ添える - 時刻だけを出すと、
  止まっているのに受信し続けているように読めてしまうため。

- 画面の文言で「購読しています」と言い切るのは `live` のときだけ。`connecting`/`handshaking`/
  `rebinding`/`reconnecting` は受信前、`unbound` は Hub 側でタグが見つかるまで待つ状態として表示する。
- `set_selected_tags` / `connect` / `refresh_catalog` / `adopt_manual_key` / `disconnect` の
  **ワイヤ形は #332 のまま**。内部で世代を突き合わせるだけ（`set_selected_tags` だけは保存後に
  catalog を 1 回読み直してから突き合わせる。ユーザー操作なので 1 往復追加は許容する。読み直しに
  失敗しても保存は成功のまま返す）。
  ただし読み直しに失敗したときは**古い世代を止める**: ユーザーが選び直した以上、古い選択のタグの値は
  もう誤情報であり、**一時的に何も出ない方が古い選択の値を流し続けるよりまし**。世代が無くなれば
  §10.5 の見張りが次の周期で拾って張り直す（生かしたままだと `Live` のまま据え置かれ、見張りも
  動かないので、誰かが明示操作するまで古い値が流れ続ける）。このとき `unresolved`/`unsupported` も
  伏せる — **直前の選択**を catalog と突き合わせた結果であり、選択が変わった今はもう何も語らないため。
- 画面の文言は**状態と説明を食い違わせない**: ワーカーが終端エラーで止まると世代は残ったまま
  （`subscribedCount > 0`）`stopped` + `lastError` になるので、`stopped` のうちは件数を根拠に
  「購読しています」と言わず、停止していることとエラーの型名を述べる。
- **起動時 resume**: `HubService::resume()` を `src-tauri` の `setup()` と `banto-serve` の起動で
  spawn する。保存済みレコードがあれば catalog を読み直して購読を張る＝**設定画面を開かなくても
  値が流れる**。**失敗しても起動は止めない**（`resume` 自身が失敗を飲んでログに出す）。

### 10.5 購読の見張り（supervisor）

起動時に Hub に接続できず世代を作れなかった場合は、見張りが購読の開始を再試行する。
世代を作った後は、Hub のタグ変更と部分解決を SDK が扱う。`Unbound` と `Rebinding` は SDK 内の
遷移なので、見張りはこれらの状態だけで購読を張り直さない。

そこで `HubService` は**常駐タスクを 1 本だけ**持つ。

- `resume()` が起動する。`AtomicUsize` の `0 → 1` の `compare_exchange` に勝った 1 本だけが走るので、
  `resume()` を何度呼んでも（clone 越しでも）増えない。**`resume()` からしか起動しない**ので、
  突き合わせを直接呼ぶユニットテストが勝手にネットワークを叩くことはない。
- 周期は **30 秒**。「Hub を後から起動した」「消したタグを作り直した」といった人の操作に対して十分
  速く、かつ復旧しない状態（keyring 不可など）で `GET /api/v1/tags` を叩き続けても Hub の負荷に
  ならない粒度。画面を開いているときの 2 秒ポーリングは**メモリしか読まない**別物なので、
  実際のネットワーク再試行の頻度はこちらだけ。
- タスクは `Weak` 越しに実体を掴むので、`HubService` の全 clone が落ちれば次の周期で終わる
  （ぶら下がったタスクがテストや `banto-serve` の終了を妨げない）。`banto-serve` でも同じ経路を
  通す（keyring 不可なのでほぼ no-op だが、経路を揃えておく）。

**動く条件**（保存済みレコードがあることが前提。ただし**レコードの有無を判断する前に毎周期
設定を読み直す** — 写しが空なのは「未設定」だけでなく「起動時の読み取りが失敗した」ときもあり、
写しだけを見て諦めると保存済みの購読が二度と再開されない。設定はローカルの SQLite で読むのは
30 秒に 1 回なので負担にならない）:

| 現世代                                                                                           | 動くか        | 理由                                                                                                                                                                                                                                               |
| ------------------------------------------------------------------------------------------------ | ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 無い（理由が「タグ未選択」「全部購読不可」以外）                                                 | ○             | まだ／もう張れていない。接続を確認して購読を開始できる可能性がある（Hub が後から起動した場合など）                                                                                                                                                 |
| 無い（理由が「タグ未選択」「全部購読不可」）                                                     | ×             | catalog を取り直しても変わらない安定状態。次に変わるのは**ユーザーが選び直したとき**で、それは明示操作の突き合わせが拾う。ここを撃つと 30 秒ごとに `GET /api/v1/tags` を投げ続けるだけになる                                                       |
| `Unauthorized` + `last_error` が `Unauthorized`（401/403、理由無し）                             | ○             | `banto-tagclient` にとって終端状態。放っておくと戻らないが、キーが差し替わっていれば直る                                                                                                                                                           |
| `Unauthorized` + `last_error` が `KeyTripped` / `CredentialRejected`（close 1008、#446）         | ゆっくり      | **2 分に 1 回**（4 周期に 1 回）。トリップは管理者が解除すれば**同じキーで戻る**ので、解除に気づけるよう続ける。解除までは同じ拒否が返るだけなので毎周期は撃たない。理由を判別できない 1008 も、戻るか分からないので止め切らない。§10.6            |
| `Unauthorized` + `last_error` が `KeyRevoked` / `KeyExpired` / `KeyNotFound`（close 1008、#446） | ×             | **同じキーでは二度と戻らない**。キーの入れ直し（`connect` / `adopt_manual_key`）が資格情報の変更として張り直す。**`Unauthorized` を状態名だけで「○」と決めない**（checklist §5）。§10.6                                                            |
| 無い + close 1008 の理由を覚えている（#446）                                                     | 上 2 行と同じ | 世代を止めた後（設定画面の `status()` が catalog の 401/403 で止めた場合など）も、覚えている理由で同じ頻度にする。理由を忘れると 30 秒ごとに撃ち直す形に戻る。ただし「タグ未選択」「全部購読不可」の停止は理由に関係なく撃たない（張る要求が無い） |
| `Stopped` + `last_error` あり                                                                    | ○             | retryable でも rebindable でもない分類（`InvalidTagSelection` など）でワーカーが**終了した**形。**世代は残る**ので「無い」では拾えず、拾わないと永久に止まったまま                                                                                 |
| `Rebinding` / `Unbound`                                                                          | ×             | SDK が catalog の再取得やタグの出現待ちを行う                                                                                                                                                                                                      |
| `Reconnecting` + `last_error` が `RevisionMismatch` / `RuntimeMetadataMismatch`                  | ○             | メタデータ不一致からの復旧を試みる既存の張り直し条件                                                                                                                                                                                               |
| `Stopped` + `last_error` 無し                                                                    | ×             | 張った直後の初期状態（すぐ `Connecting` へ移る）。ここを終端扱いにすると、張った直後の `status()` で張り直してしまい §10.1 の不変条件が壊れる                                                                                                      |
| `Live`                                                                                           | ×             | 正常。触る理由が無い                                                                                                                                                                                                                               |
| `Connecting` / `Handshaking`                                                                     | ×             | 進行中。割り込むと無駄に張り直す                                                                                                                                                                                                                   |
| `Reconnecting` + `last_error` が通信系（`Transport` / `ProtocolError` / `CatalogUnavailable`）   | ×             | **`banto-tagclient` 側の backoff の仕事**。ここで stop → start すると backoff と喧嘩し、再接続を遅らせるか Hub を叩く回数を増やすだけ                                                                                                              |

> **2026-09-17 の実機での観測**: 以前は購読中のタグを 1 つ削除すると、残りのタグまで
> 流れなくなることがあった。#682 の SDK 追従で、同じ要求集合を保ったまま解決できるタグだけを
> 購読し、削除したタグが同名で戻れば再解決する。

見張りの再試行判定と、同じ接続先・要求集合でも張り直す判定は同じ述語を使う。
`RevisionMismatch` / `RuntimeMetadataMismatch` で `Reconnecting` になった場合の復旧と、
終端状態の再試行はこの経路に残す。

### 10.6 Hub がキーを使えないと言って購読を打ち切ったとき（#446）

banto-hub は開いているストリームのキーを 15 秒ごとに照合し直し（#430）、使えないと**確認できたら**
close コード `1008` と理由文（`api_key_revoked` / `api_key_expired` / `api_key_tripped` /
`api_key_not_found`、#439）で閉じる。#446 までは `banto-tagclient` がこれを通常の切断として扱い、
1 回余計に再接続して catalog の 401/403 で `Unauthorized` として止まっていた（理由が消える）。

- **`banto-tagclient`**: close コードと理由文を分類し（`close::classify_close`、純関数・表でテスト）、
  `1008` なら `Unauthorized` + 理由ごとの `last_error`（`key_revoked` / `key_expired` /
  `key_tripped` / `key_not_found`、未知の理由は `credential_rejected`）で止まり、**再接続しない**。
  `1008` 以外（`1000` / banto-hub の backpressure の `1013` など）は従来どおり再接続する。理由文は
  banto-hub の `stream.rs` と二重に書いているので、`banto-tagclient` のテストが Hub のソースを読んで
  綴りと close コードの一致を固定する。
- **chronogazer**: 理由を `Subscription::credential_rejection` に覚え、**世代を止めた後も
  `subscription.lastError` に出し続ける**（設定画面を開くと `status()` が catalog の 401/403 で世代を
  止めるが、そこで理由を捨てると画面が出し分けられない）。理由には**どのキーの話か**を添え、
  今保存しているキーの話のときだけ使う（下の「別のキー・別の時点の判定を混ぜない」）。REST（`GET /api/hub/subscription` ほか）と Tauri
  （`hub_subscription` ほか）は同じ `HubSubscriptionView` を返すので、どちらの経路でも同じに見える。
- **見張り**: §10.5 の表の #446 の行。

| `lastError`           | 画面の案内（`hubCredentialGuidance`）                                                                                    | 戻り方                                                                                     |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------ |
| `key_tripped`         | Hub の管理者に解除を依頼してください（同じキーのまま、数分以内に自動で再開）                                             | 管理者が解除 → 見張りが 2 分以内に張り直す。設定画面を開けば `status()` がその場で張り直す |
| `key_revoked`         | 新しい API キーを設定してください（「接続」で再発行 / Hub の管理画面で発行したキーを採用）。同じキーでは自動で再開しない | キーの入れ直し（`connect` / `adopt_manual_key`）で張り直す                                 |
| `key_expired`         | 同上（有効期限切れ）                                                                                                     | 同上                                                                                       |
| `key_not_found`       | 同上（Hub にキーが見つからない）                                                                                         | 同上                                                                                       |
| `credential_rejected` | Hub の管理者に確認してください（理由を判別できない）                                                                     | 見張りが 2 分に 1 回確かめる                                                               |

`unauthorized` のときは説明文そのものが案内になり、世代を止めた後（`stopped` + 停止の理由）は
停止の理由の下に案内を別の行で出す。失効・期限切れ・存在しないは、止めた後も手動キーの入力欄を
出す（案内だけ出して入力欄が無い、という形にしない）。

**接続の状態と購読の案内を食い違わせない**（#446 の監査で追加）。接続の状態（REST の答え）は
今のキーについての最新の判定なので、食い違うときはそちらに合わせる。バックエンド
（`credential_rejection_after_status`、覚えている理由を直す）と画面（`effectiveCredentialGuidance`）の
両方で同じ向きにそろえ、vitest が「接続の状態 × 購読の状態 × `lastError`」の全組み合わせで
「解除を依頼（キーを捨てるな）」と「キーの採用・再発行・入力欄（キーを替えよ）」が同時に出ない
ことを固定する。

| 接続の状態                                    | 覚えている理由・画面の案内                                                                                      | 入力欄                     |
| --------------------------------------------- | --------------------------------------------------------------------------------------------------------------- | -------------------------- |
| `keyTripped`                                  | 理由を `key_tripped` にする（1008 を受けていなくても）。案内は接続の状態の説明が兼ねる。見張りはゆっくり        | 出さない                   |
| `authFailed`（401）                           | `key_tripped` の記憶は捨てる（もうトリップではない）。失効・期限切れ・存在しないはそのまま（1008 の方が詳しい） | 失効などなら出す           |
| `forbidden`（`key_tripped` 以外の 403）       | 失効・期限切れ・存在しない・トリップの記憶は捨てる（キーは認証できている）                                      | 出す（従来どおり）         |
| `needsPairing`                                | トリップの案内は出さない                                                                                        | 出す（従来どおり）         |
| `connected` / `unreachable` / `notConfigured` | 購読の理由の案内のまま（トリップの購読だけが止まっている場合は入力欄を出さない）                                | トリップ以外の拒否なら出す |

**別のキー・別の時点の判定を混ぜない**（2026-09-26、#449 のオーナーレビュー P2 3 件）。3 件とも
「別のキー・別の時点についての判定を、今保存しているキーの記憶に混ぜる」という同じ型だった:
新しいキーを保存したのに最後の検証だけが失敗すると古いキーの失効の理由で再試行を止め続ける
（P2-1）、採用しなかった候補キーの判定で保存中のキーの理由を上書きする（P2-3）、画面が持つ古い
接続の状態で新しい失効の理由を抑える（P2-2）。

- **判定の対象を名指しする**: `banto-hub-bootstrap` の `HubConnection::judged` は、その往復で実際に
  catalog に当てたキー（接続先 + キー）のプロセス内の識別子 `CredentialIdentity`（プロセスごとに
  乱数の種を持つ鍵付きハッシュ。保存しない・ログに出さない・キーには戻せない）。
  `Bootstrapper::stored_credential()` は**今保存している**キーの識別子（設定と keyring を読むだけ）。
- **覚えている理由にも対象のキーを添える**（`RememberedRejection`）。close 1008 の理由は、その世代を
  張ったキーの話として覚える。
- **記憶を書き換える経路**（chronogazer の `hub.rs`）:

  | 経路                                                                                                            | 書き換え                                                                                                                                                              |
  | --------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
  | 世代の観測（画面のポーリング・見張りの各周期・世代の停止）                                                      | 世代の close 1008 の理由を、**その世代のキー**の話として覚える。`Live` なら忘れる                                                                                     |
  | 突き合わせの最後（`status` / `refresh_catalog` / `connect` / `adopt_manual_key` / 選択の保存 / 見張りの再試行） | 覚えている理由の対象が今保存しているキーでなければ捨てる（入れ替わった・切断した）。REST の判定は、**判定の対象が今保存しているキーのときだけ**表（上）どおりに当てる |
  | 採用しなかった候補キーの `adopt_manual_key`（判定の対象 ≠ 保存中のキー）                                        | **何も触らない**（世代・停止理由・覚えている理由のどれも）。以前は候補の判定で**受信中の購読まで止めていた**                                                          |
  | 見張りの各周期（突き合わせの前）                                                                                | 覚えている理由の対象が今保存しているキーでなければ捨てる。`connect` が新しいキーを保存した後で打ち切られた・失敗した場合もここで拾う                                  |
  | 打ち切った往復（`HubConnection::failed`、`judged: None`）                                                       | REST の判定としては使わない（キーが入れ替わっていれば、上の 2 つが捨てる）                                                                                            |

- **画面**: 接続の状態は画面を開いたとき・明示操作のときにしか取り直さない（`status()` は Hub へ往復
  するのでポーリングしない）。そこで接続の状態を取ったときに一緒に届いた購読の状態を覚えておき、
  購読のキーに関わる部分（close 1008 の理由・理由の無い拒否・受信中）が変わったら、キーについて
  言っている接続の状態（`keyTripped` / `authFailed` / `forbidden` / `needsPairing`）は**古い**として
  「確認し直しています」を出し、案内と入力欄の判断に使わず、1 回だけ取り直す（`hubStatusDisplay`）。
  採用しなかった候補キーの応答は、接続の状態を前のまま残し、採用できなかった理由として別に出す
  （`adoptionResult`）。
- **画面の状態を書き換える経路**（2026-09-26、#449 の再レビュー P2 ×2）。接続の状態・その観測時点・
  確認し直しの段階は 1 つの組（`HubStatusSnapshot`）で、必ず一緒に書き換える。片方だけ新しくすると、
  古い接続の状態を新しい購読と一緒に観測したことになり、古さを見落とす。

  | 経路                                                                               | 観測するもの                                   | 更新するもの                                                                                                   |
  | ---------------------------------------------------------------------------------- | ---------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
  | 画面を開いたとき・接続・一覧の更新・切断・確認し直し・打ち切り後の読み直し（成功） | 保存しているキーについての `status()` 系の応答 | 組ごと（`snapshotFromStoredView`）と購読                                                                       |
  | 手動キーの採用（採用できた）                                                       | 同上（保存したキー）                           | 組ごとと購読                                                                                                   |
  | 手動キーの採用（採用できなかった）                                                 | 候補キーの判定（保存中のキーの話ではない）     | **組は変えない**（観測時点も、確認し直しの失敗も残す）。購読と「採用できませんでした」だけ                     |
  | 購読のポーリング・選択の保存後の読み直し                                           | 購読だけ                                       | 購読だけ（組は変えない。古くなったかは組の観測時点と比べて決める）                                             |
  | 確認し直し（`runStaleRecheck`）の開始                                              | 古くなった（購読のキーに関わる部分が変わった） | 段階を `pending`。`busy`                                                                                       |
  | 確認し直しの失敗・打ち切り・reject                                                 | 取り直せなかった                               | 段階を `failed`（「接続の状態を確認できませんでした」と読み取り専用の「状態を再取得」を出す）。`busy` を降ろす |
  | 確認し直しの自動の再試行                                                           | 購読が届くたびに評価                           | 失敗から 30 秒経つか、購読のキーに関わる部分が変わったときだけ `pending`（連続では撃たない）                   |
  | 明示操作・読み直しの失敗                                                           | -                                              | 組は変えない（従来どおりエラーの表示・`statusUnconfirmed`）                                                    |

**往復は成功したが中身は失敗（2026-09-26、#449 の 3 回目のレビュー）**。`Bootstrapper::verify` は catalog の
503 や通信障害を `Ok(HubConnection{ status: Unreachable })` で返すので、画面→アプリの往復が成功しても、
Hub に届いたとは限らない。確認し直しがこれを「済んだ」と扱うと、到達不能のまま再試行も「状態を再取得」も
消えた。

- 確認し直しの答えが「接続済み」でなければ、答えは接続の状態として出す（組ごと新しくする）が、段階は
  `failed`（`answered: true`）にして、間隔（30 秒）を守った再試行と「状態を再取得」を残す。
- **購読が受信しているのに接続の状態が「接続済み」でない**のは、どの状態でも古い（`isHubStatusStale`）。
  購読の受信が、Hub が戻ったことを画面が知る唯一のきっかけ（`status()` はポーリングしない）。
- 「状態を再取得」は、確認し直しに失敗しているとき、または接続の状態が「Hub に到達できない」で保存済みの
  接続先があるときに出す（`showStatusRecheckButton`）。古くなくても取り直せる。

| 往復は成功した答え（`connected` 以外） | 画面を開いた・明示操作・読み直し                                                     | 確認し直し                                                                     | 手動キーの採用（候補）                   |
| -------------------------------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------ | ---------------------------------------- |
| `unreachable`                          | 表示する。「状態を再取得」（保存済みの接続先があれば）。購読が受信したら取り直す     | 表示し `failed`（答えあり）。30 秒ごと・購読の変化・「状態を再取得」で取り直す | 組は変えない（「採用できませんでした」） |
| `authFailed`                           | 表示する。「接続」で再発行・キーの入力欄（失効などの案内）。購読が受信したら取り直す | 同上                                                                           | 同上                                     |
| `forbidden` / `needsPairing`           | 表示する。キーの入力欄。購読が受信したら取り直す                                     | 同上                                                                           | 同上                                     |
| `keyTripped`                           | 表示する（管理者に解除を依頼）。見張りがゆっくり張り直し、購読が受信したら取り直す   | 同上                                                                           | 同上                                     |
| `notConfigured`                        | 表示する（接続先を入れて「接続」）                                                   | 同上                                                                           | -                                        |

## 11. 実機確認（2026-09-17）

**構成**: 使い捨ての banto-hub（`127.0.0.1:8722`、ローカル管理モード = 未ロックダウン、loopback バインド）＋
実機 PLC **R08ENCPU**（`192.168.11.200:5200`、SLMP、安全番地 D3000-4999 / M1000-2000）。
chronogazer 側は **Tauri のウィンドウを自動操作できない**ため、同じサービス層
（[`HubService`](../../apps/chronogazer/core/src/hub.rs)）を直接叩く
`apps/chronogazer/core/examples/hub_real_smoke.rs` で確認した（GUI そのものは未確認）。

| 確認したこと                                                  | 結果                                                                                             |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| ローカル管理中の Hub へ `read` キーを自己発行（手入力なし）   | OK                                                                                               |
| **タグ 0 件の Hub でも接続設定を完了できる**（#332 受入条件） | OK（`connected` / `tag_count: 0`）                                                               |
| 実 PLC 値の購読                                               | OK（`q: good` / `value_source: real`、live 到達 1.0 秒）                                         |
| 値の変化への追従                                              | OK（**変化したタグの `t` だけ進む** = 変化駆動の配信）                                           |
| アプリ再起動でキーを再発行しない                              | OK（key_name・keyring account・平文キーとも同一、1.0 秒で復帰）                                  |
| 選択タグの 1 つが Hub から消えても残りが流れる                | OK（**§10.5 の修正後**。15〜22 秒で再計画し `unresolved` に出す）                                |
| Hub 停止 → 再開で自力復帰                                     | OK（**§10.5 の修正後**。`lastError=transport` のまま backoff に委ね、再開の約 12 秒後に `live`） |
| Hub の書き込みレート制限ブレーカ                              | 設計どおり作動（連続書き込みで `key_tripped`）                                                   |
| プロファイル排他ロック（二重起動防止、T17-1）                 | 設計どおり作動                                                                                   |

### 実機でしか出なかった欠陥（#388）

**モック相手のテストは全て緑で、Copilot レビュー 11 往復も通過していた**が、実機で 2 件出た。

1. **タグが 1 つ消えると購読が二度と戻らない**。`banto-tagclient` は再バインドの試行回数を使い切ると
   `Reconnecting` + `last_error = BindingUnresolved` に落ち、**古い要求セットのまま**再試行し続ける
   （`worker.rs` の `plan_failure` → `FailurePlan::Backoff`）。見張りは `Reconnecting` を状態名だけで
   「transport の backoff の担当」として一律に除外していたため、再計画が永久に起きなかった。
   実機では削除後 60 秒以上復帰せず、Hub を再起動しても戻らなかった。
2. **メタデータ不一致では張り直せない**。`RevisionMismatch` / `RuntimeMetadataMismatch` はタグ集合が
   変わらないので同一性も変わらず、見張りが起きても早期 return で何もしなかった（1 の修正直後に
   レビューで発見）。

いずれも「**起こす条件**と**実際にやる条件**が別々に列挙されていた」ことが原因で、§10.5 で 1 つの
述語に統合し、「起こすなら必ず張り直す」を全状態の表でテスト固定した。

### 未確認

- **設定画面（Tauri の GUI）そのもの**。上記はサービス層までの確認で、画面の操作性・表示は含まない。
- **`NeedsPairing`**（ロックダウン済み Hub での手動キー連携）。ロックダウンには管理者アカウントの
  作成が必要で、アカウント作成とパスワード入力は Claude が行わない運用のため。状態自体は
  `banto-hub-bootstrap` のモック付きテストで固定済み。
