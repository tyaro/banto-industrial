# Hub の管理画面からの手動書き込みの設計（#1280・段階 2）

作成日: 2026-12-02
状態: **設計（オーナー判断待ち）**。§8 の判断を受けてから実装する。

関連する決定・仕様:

- 決定の正本: [HUB 画面改善案](banto-hub-ui-improvement-proposal.md) §タグモニタからの手動書き込み（2026-11-21 オーナー決定）。
- 書き込みの経路と関門: [タグサーバー設計](tag-server-design.md) §6。実装は `apps/banto-hub/core/src/write_path.rs`。
- 組み込みの `admin`: tyaro/banto#778（banto v8 で入った、ADR-0034）。

## 1. 目的と範囲

`/tags` で選んだ書き込み可能なタグ 1 つに、管理画面から値を送れるようにする。

- 送る前に、対象と新しい値を確認する。
- 結果は 4 つ（`ok`・`rejected`・`failed`・`uncertain`）をそのまま示す。
- 監査の行には「管理画面から」と、操作した利用者が残る。

範囲に含めないもの:

- 多数のタグへの一括書き込み。
- 見張りの窓（#1254）からの書き込み。
- API キー・MCP・gRPC の書き込みの規則の変更。外部の口の扱いは今のまま。

## 2. 2026-11-21 の決定のまとめ

| 項目           | 決定                                                                                                 |
| -------------- | ---------------------------------------------------------------------------------------------------- |
| 経路           | 管理 UI は「外部」と見なさない。外部の受付経路（REST・gRPC）の決まりは変えずに、管理 UI 用の口を足す |
| 権限           | タグの定義を編集できる人は、そのまま実機へ値を送ってよい                                             |
| ロックダウン後 | 画面からの書き込みを許す（MCP が推奨だけを返すのとは違う）                                           |
| 監査の操作者   | ログインした利用者。ログインなしは組み込みの `admin`                                                 |
| 監査の口・方式 | 口は「管理 UI」として REST・gRPC・MCP と分ける。認証の方式（grant かログインか）も区別する           |
| 関門           | `execute_write` と同じ関門と監査を通す。ブラウザへ書き込み用の API キーを渡さない                    |
| 結果不明       | 自動で送り直さない                                                                                   |
| 履歴           | 既存の監査画面（`/write-audit`）を使う。右ペインからそのタグで絞った監査画面へ移る                   |

## 3. 今の実装（2026-12-02 時点）

書き込み:

- `execute_write(deps, ctx: &ApiKeyContext, tag, requested, meta)` は、呼び手を **API キーとしてだけ** 受け取る。
- 関門の順は次のとおり。
  1. 収集が Running でなければ `CollectionNotRunning`。
  2. タグがカタログに無い・`writable` でない（DB タグも）・無効・プロトコルが書き込みに対応しない・値の型が無い、のどれかで断る。
  3. `write_enabled` が切れていれば、`suppressed_disabled` の行を残して `WritesDisabled`。
  4. レート制限（`would_exceed`）。超えたら API キーを止め（`api_keys.trip`）、`rate_limit_tripped` と `suppressed_rate_limited` の行を残して `RateLimited`。
  5. 値の変換（`convert_value`）。
  6. 監査の行を先に入れて（`insert_pending`）、送る。結果を `set_result` で確定する。
- シミュレーションの接続は断らない。監査の `detail` に `{"target":"simulator"}` と残す（#363）。

レート制限:

- 鍵はタグ（既定 10 回/60 秒）と全体（30 回/60 秒）。API キーごとではない。
- 超えたときに止める相手が API キー。

監査の表 `hub_write_audit`:

- 主体の列は `api_key_id`（NOT NULL）・`api_key_name_snapshot`・`api_key_prefix_snapshot`。
- `operator_claim` は自己申告で、認証された事実ではない。
- 口（REST・gRPC・MCP）を表す列は無く、どこから来た書き込みかは行から分からない。

REST:

- `POST /api/v1/values/{tag}` は API キー（`bh_`）だけを受ける。セッションのトークンは 403 `session_token_cannot_write`。
- 失敗の応答は HTTP の状態とエラーコードで分かれる。`write_failed` と `write_uncertain` はどちらも 502。

管理画面の認証:

- `require_session` が `AuditActor`（`username`・`id`・`role`・`kind`）を要求に載せる。
- `kind` は、ログインなら `account`、grant（同じ PC の試運転）なら `grant:commissioning`。**これが認証の方式の区別になる**。
- Hub の grant は `audit_as_builtin_admin` を立てていない。そのため今のログインなしの操作は、banto の `audit_log` に `actor_username='commissioning'`・`actor_id=NULL` で残る。組み込みの `admin` には結びついていない。
- タグの定義の編集は `require_editor`（Editor 以上）。
- ロックダウンで grant は使えなくなり、ログインが要る。

## 4. 書き込みの口

### 4.1 新しい経路

`POST /api/tags/{id}/write`（管理 UI 用。セッションだけを受ける）

- 本文: `{ "v": <値>, "correlationId"?: string }`
  - `v` の形は `POST /api/v1/values/{tag}` と同じ。
  - `on_behalf_of` は受けない。操作者は認証されたセッションそのもので、自己申告の欄は要らない。
- 認可:
  - `require_session` と `require_editor`。Editor・Admin が書ける。
  - API キーで呼ばれたら 403（この口はセッション専用。外部の口と混ぜない）。
- タグはパスの `id`（内部 ID）で選ぶ。画面はタグの ID を持っているので、外部名の符号化を避けられる。
- 成功の応答: `{ "tagId", "tag", "result": "ok", "auditId", "correlationId"?, "target": "plc" | "simulator" }`
- 失敗の応答: エラーコードと HTTP の状態は `POST /api/v1/values/{tag}` と同じ表を使う（§3）。監査の行ができた後の失敗には `auditId` を付ける。

外部の口 `POST /api/v1/values/{tag}` は変えない（セッションのトークンは今までどおり 403）。

### 4.2 `execute_write` の呼び手の形

`ctx: &ApiKeyContext` を、呼び手の種類を表す型に替える。

```rust
pub enum WritePrincipal<'a> {
    /// 外部の口（REST・gRPC・MCP）。今までの ApiKeyContext。
    ApiKey { ctx: &'a ApiKeyContext, channel: ExternalChannel },
    /// 管理 UI（#1280）。認証されたセッションの AuditActor。
    AdminUi { actor: &'a AuditActor },
}
pub enum ExternalChannel { Rest, Grpc, Mcp }
```

- 関門 1〜3・5・6 は呼び手で変わらない。
- 違うのはレート制限（§6）と監査の列（§5）だけ。
- `write:{tag}` のスコープの確かめは今のまま口の側（REST・gRPC・MCP）に置き、`AdminUi` には無い（権限は `require_editor` で見る）。

## 5. 監査の列

`hub_write_audit` に migration（0113）で列を足し、主体を API キーかセッションのどちらかにする。表は作り直す（CHECK を変えるため。0107・0109 と同じやり方）。

| 列               | 内容                                                 |
| ---------------- | ---------------------------------------------------- |
| `channel`        | `rest` / `grpc` / `mcp` / `admin_ui`。NOT NULL       |
| `api_key_id`     | NULL を許す。`channel <> 'admin_ui'` のときだけ入る  |
| `actor_username` | 管理 UI の操作者。ログインなしは `admin`（§5.1）     |
| `actor_id`       | `users.id`。組み込みの `admin` もその行の ID         |
| `actor_kind`     | `account` か `grant:commissioning`。認証の方式の区別 |

- CHECK: `(channel = 'admin_ui') = (api_key_id IS NULL)`。さらに `channel = 'admin_ui'` なら `actor_username` と `actor_kind` が NOT NULL。
- `api_key_name_snapshot` は NOT NULL を外す（管理 UI の行には無い）。
- 既存の行の `channel` は、REST・gRPC・MCP を区別できない。そのため、新しい値 `api`（0113 より前の API キーの書き込み）を入れる。**§8 の Q4**。
- 一覧の API（`POST /api/write-audit/list`）と下のログのパネル（`GET /api/log-feed`）は、新しい列を返す。
  - 監査画面には「口」と「操作者」の列を足す。
  - ログのパネルの書き込みの行は、管理 UI の書き込みなら操作者の名前を出す。

### 5.1 ログインなしを組み込みの `admin` に結びつける

Hub の grant（`commissioning_grant_spec`）に `audit_as_builtin_admin = true` を立てる。すると banto の `AuditActor::attribute` が、grant の操作を組み込みの `admin`（`actor_id` は組み込みの行の ID）として残す。認証の方式は `actor_kind = 'grant:commissioning'` のまま残るので、ログインした `admin`（`account`）と区別できる。

- これは手動書き込みだけでなく、**banto の `audit_log` に残る grant の操作全部**（タグの編集など）の操作者を `commissioning` から `admin` に変える。**§8 の Q1**。
- 手動書き込みの行の `actor_*` は、要求に載った `AuditActor` をそのまま写す。

## 6. レート制限

管理 UI の書き込みも、同じ `WriteRateLimiter`（タグごと・全体）に数える。PLC を守るための制限なので、どの口から来ても同じ機器に効く。

超えたとき:

- `AdminUi` の書き込み: `suppressed_rate_limited` の行を残して 429 `rate_limited` を返す。止める API キーが無いので、`api_keys.trip` は呼ばない。画面は「1 分あたりの上限に達した」と示し、次の書き込みはしばらく待つよう案内する。
- `rate_limit_tripped` の行は、API キーを止めたときだけ残す（今と同じ）。

人の書き込みで数が埋まった後に API キーの書き込みが来ると、その API キーが止まることがある。数を共有する以上、避けられない。**§8 の Q3**。

## 7. 画面

### 7.1 右ペインの「値を書き込む」

`/tags` の右（属性）ペインで、選んだ行が書き込み可能なタグのとき「値を書き込む」の欄を出す。

- 見せるもの: タグ名・接続先・現在値・品質・更新時刻・送り先（実機かシミュレータか。シミュレータなら帯で分ける）。
- 入力:
  - bit は「オン」「オフ」の 2 つのボタン。
  - 数値はデータ型と範囲に合う入力欄に単位を添える（範囲の外は送る前に画面で止める。最後の判断はサーバーの `convert_value`）。
  - 文字列は文字の欄。
- 行の選択・ダブルクリック・値の入力だけでは送らない。「書き込む…」で確認のモーダルを開く。
- 確認のモーダル: 対象タグ・接続先・送り先・現在値 → 新しい値。「書き込む」で送る。

書き込めないときは、欄の代わりに理由を出す（ボタンは出さない）。

- 書き込み不可のタグ。
- 演算タグ・DB タグ。
- プロトコルが書き込みに対応しない。
- `write_enabled` が切れている。
- 収集が止まっている。
- 権限が無い（Viewer）。

編集モード（タグの定義の編集）の間は、この欄を出さない。定義を直している最中の誤操作を避けるため。

### 7.2 結果

| 結果                                     | 画面                                                                       |
| ---------------------------------------- | -------------------------------------------------------------------------- |
| `ok`                                     | 「書き込みました」。現在値は次の受信値で更新する（送った値で上書きしない） |
| `rejected` 系（404・403・409・422 など） | 理由を示す。何も送っていない                                               |
| `failed`（502 `write_failed`）           | 「書き込めませんでした」。機器に効いていない                               |
| `uncertain`（502 `write_uncertain`）     | 「書けたか分かりません」。自動で送り直さない。現在値で確かめるよう案内する |
| 429・503                                 | 上限・書き込みの停止・収集の停止を示す                                     |

- 監査の行がある結果には、監査の ID と「履歴を見る」（そのタグで絞った `/write-audit?tagId=<id>`）を添える。
- `/write-audit` は URL の `tagId` を読んで絞り込む（一覧の API は `tagId` で絞れる）。
- 監査画面は管理者だけが開ける（`+page.ts` が他の役割を `/status` へ送る）ので、「履歴を見る」は管理者にだけ出す。Editor には監査の ID だけを示す（**§8 の Q8**）。

### 7.3 デモ（GitHub Pages）

デモの模擬に `POST /api/tags/{id}/write` を足す。値を内蔵の模擬の現在値に反映し、`ok` を返す。demo-pages の E2E が、画面の読む API の足し忘れで落ちないようにする。

## 8. オーナーに決めてほしいこと

| #   | 問い                                                                                                                                              | 推奨                                                                                |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| Q1  | Hub の grant に `audit_as_builtin_admin` を立て、ログインなしの操作を、**banto の監査（`audit_log`）を含めて全部**組み込みの `admin` として残すか | 立てる。2026-11-21 の「ログインなしは `Admin`」に揃い、方式は `actor_kind` で分かる |
| Q2  | 書ける人を Editor 以上（タグの定義を編集できる人）とするか                                                                                        | Editor 以上。決定の文言どおり                                                       |
| Q3  | 管理 UI の書き込みも API キーと同じレート制限に数えるか（人の書き込みで API キーが止まることがある）                                              | 数える。機器を守る制限なので口で分けない                                            |
| Q4  | 既存の監査の行の `channel` を `api`（口は分からない）とするか。DB を作り直す前提なら、移行しないで捨てる案もある                                  | `api` を入れて残す                                                                  |
| Q5  | 収集が止まっているときは今の関門どおり断るか                                                                                                      | 断る（画面は理由を出す）                                                            |
| Q6  | ロックダウン後・収集中でも、手動書き込みは保留の変更（pending changes）に回さず、すぐ送るか                                                       | すぐ送る。定義の変更ではなく機器の操作なので                                        |
| Q7  | 編集モードの間は書き込みの欄を隠すか                                                                                                              | 隠す                                                                                |
| Q8  | Editor は書けるが監査画面を開けない。Editor にも自分の書き込みの履歴を見せるか                                                                    | この段では見せない（監査の ID だけ）。必要なら別に扱う                              |

## 9. 実装の分け方

1. **PR1（サーバー）**
   - migration 0113（`channel`・`actor_*`、表の作り直し）と `WritePrincipal`。
   - `POST /api/tags/{id}/write`。
   - grant の `audit_as_builtin_admin`。
   - 監査の一覧と log-feed の新しい列。
   - `routes.txt` のスナップショットの更新。
   - 試験:
     - 関門ごとの断り。
     - API キーで呼ぶと 403。
     - Viewer は 403。
     - grant の行は `admin`・`grant:commissioning`、ログインの行は `account`。
     - レート制限で API キーを止めない。
     - `uncertain` で送り直さない。
2. **PR2（画面）**
   - 右ペインの「値を書き込む」と確認のモーダル、結果の表示。
   - `/write-audit?tagId=`。
   - デモの模擬。
   - E2E: 内蔵シミュレータのタグに書いて `ok` と監査の行を見る。書き込み不可のタグには欄が出ない。
3. **PR3（文書）**
   - 改善案・タグサーバー設計 §6（口に「管理 UI」を足す）・MCP リファレンスの推奨の文言の確認。
   - 本書の状態を「実装済み」に。

## 10. 確かめていないこと

- 実機の PLC への書き込み（試験機 R08 の安全な番地 D3000〜4999・M1000〜2000 で、PR2 の後にする）。
- サービスの形・デスクトップの形のそれぞれで、grant とログインの両方の行が監査画面に正しく出ること。
