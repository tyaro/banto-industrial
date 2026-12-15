# banto-hub MCP リファレンス（MES / ゲートウェイ実装者向け）

> 2026-10-25 追記: R2b-7b #828 でドライバの接続の項目エラーは `settings.<key>`（スキーマの snake_case）になった。`push` の入れ子はその場所を返す。ホスト提供の `postgres` の旧検証は R2b-8 まで残る。R2b-7 の形による実機確認は未実施。

作成日: 2026-09-05
最終更新: 2026-11-12（接続名・グループ名の `.` の禁止を §2 に追記）。2026-10-25（R2b-7e の実装結果を追記）
状態: **現行**。2026-12-14 API キーの新旧方式と新規発行を §2・§6 に反映。2026-10-24（R2b-6、v0.2.0-alpha.39、[banto-hub-driver-ui-design.md](driver/banto-hub-driver-ui-design.md)）: REST の接続と設定パッケージが `settings` の形になった。2026-10-24（R2b-7a、[banto-hub-driver-r2b7-design.md](driver/banto-hub-driver-r2b7-design.md) §3）: MCP の接続ツール（`list_connections` / `create_connection` / `update_connection` / `test_connection`）も REST と同じ `{ name, protocol, enabled, simulation, settings }` の形になり、`list_drivers` を足した（破壊的。§5）。2026-10-22（R2b-2e、v0.2.0-alpha.35、[banto-hub-driver-address-design.md](driver/banto-hub-driver-address-design.md)）: §6 に「タグのアドレスの正規形と保存時の検証」を足した（`create_tag` / `update_tag` の応答の `address` は正規形、全タグを接続のドライバで検証、プロトコルの変更・グループの移動での解析し直し）。2026-10-21（[banto-hub-ingest-design.md](banto-hub-ingest-design.md) §3.1）: `create_connection` / `update_connection` の `protocol` に `push`（取り込み口）を足し、`settings`（push 専用、`stale_timeout_ms` と DB ブリッジの `bridge`）を受け渡せるようにした（§6。REST の `PlcConnectionPayload` と同じ規則で、当時は `update_connection` の省略・`null` は保存済みを保ち、`{}` でブリッジを外した。R2b-7a で丸ごと置き換えに変わった。`list_connections` の各行にも `settings`）。2026-10-21（R2a-2b、[banto-hub-ingest-design.md](banto-hub-ingest-design.md) §5）: §2 にスコープ `ingest:#{接続 id}`（`push` 接続へ値を送る。read / write / admin と直交）を足し、`create_api_key` で発行でき、`list_api_keys` の各行に `ingestTargets`（今の接続名・削除済み）を足した（§6）。送信口は R2a-2c / R2a-2d で、まだ無い。2026-10-19: §2 の「グループ名は全体で一意」を「接続内で一意」に直した（banto-tags migration 0022、オーナー決定。`create_group`/`update_group` の重複は `name` の項目エラー「この接続内では既に使用されています」）。2026-10-14（#605）: 接続ツールに `cpuType`（`Q` / `R`、省略時の作成は R、`update_connection` の省略は既存を保つ）。T19 S5（UX-41）で実装、T20 で `read_tag_now` / `write_recipe` を追加。
2026-10-09 に #533 で `create_tag` / `update_tag` からしきい値（`thresholdH`〜`thresholdLl`）を外した（§6。値付きで送ると入力エラー、`update_tag` の必須項目からも外した）。
2026-09-05 に実機 R08ENCPU（SLMP）でデータ面 6 ツールを検証済み、2026-09-06 に T21
管理面を含む 31 ツール全数を実機で end-to-end 検証済み（結果は §9）。2026-09-06 に外部 DB 連携（[banto-hub-external-db-design.md](banto-hub-external-db-design.md) §5.2）で `test_saved_connection`（32 ツール目）・接続の `database`/`username`/`password`・グループの `querySql`・`db` tag_kind を同期。S4 で Sink グループ管理の 5 ツール追加で 37 ツール、2026-09-15 の `check_expression`（#342 段階A）で **38 ツール**となる。構成補助（管理面）ツールは §6。
2026-09-08 に issue #325 で `data_type` に 64bit 型 `i64`/`u64`/`f64` を追加（§7）。Modbus 接続配下のタグのみ登録可（`create_tag`/`update_tag` は §6）。2026-09-14 に issue #340（v0.2.0-alpha.8）で §3「write-control」の記述を、write_enabled が既定で有効・収集操作で変わらない新挙動に更新。同日 issue #341（v0.2.0-alpha.9）で §6 の pending queue 注記を「ロックダウン済みのときのみ」に更新。2026-09-15 に issue #363（v0.2.0-alpha.11）で §3 に「シミュレーション中の書き込みは拒否されずシミュレータへ反映される」を追記。
関連: [tag-server-design.md](tag-server-design.md)（タグ空間・書き込み安全の一次ソース）、
[banto-hub-t20-design.md](banto-hub-t20-design.md)（文字列・レシピ・ビットの設計）、
[banto-hub-operations.md](banto-hub-operations.md)（起動・ポート・運用）。

> この文書は MCP 経由でタグを読み書きする外部クライアント（MES、ゲートウェイ、
> 保全ツール、AI エージェント）の実装者向けの索引。タグ空間モデルや書き込み安全
> ゲートの**正**は tag-server-design.md 側にある。

## 1. エンドポイントと認証

- **エンドポイント**: `POST /mcp`
- **プロトコル**: JSON-RPC 2.0 over Streamable HTTP（手書き実装）。`initialize` /
  `tools/list` / `tools/call` に対応。
- **認証**: API キー（`bh_...`）を `Authorization: Bearer bh_...` ヘッダで渡す。
  管理者 UI / 管理 REST の Bearer トークンとは別物（API キーは機械クライアント専用）。
- **応答本文**: `tools/call` は MCP 標準の `result.content[0].text` に **JSON 文字列**を
  入れて返す（クライアントは `text` を再パースする）。

最小の呼び出し例:

```bash
curl -X POST http://<hub>/mcp \
  -H "Authorization: Bearer bh_xxxxxxxx" \
  -H "Content-Type: application/json" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
```

## 2. スコープ（API キー）

新しく発行したキー（`published`）は MCP に公開したグループの値を読み、公開された `writable` タグへ書き込める。書込みには受付・書込み先照合などの条件がある。`create_api_key` は通常 `scopes: []` を使う。`admin` と `ingest:#{id}` は追加権限として指定できる。旧方式のキー（`legacy`）は下表のスコープと公開設定に従う。

| スコープ                           | 意味                                                       |
| ---------------------------------- | ---------------------------------------------------------- |
| `read`                             | 全タグの読み取り                                           |
| `read:{connection}.{group}.{tag}`  | 単一タグの読み取り（完全一致）                             |
| `read:{connection}.{group}.*`      | グループ単位の読み取り                                     |
| `write:{connection}.{group}.{tag}` | 単一タグの書き込み（**ワイルドカード不可・明示列挙のみ**） |
| `admin`                            | 構成補助ツール（§6）                                       |
| `ingest:#{id}`                     | `push` 接続 `{id}` へ値を送る（取り込み、R2a-2b）          |

- 外部名は常に `{connection}.{group}.{tag}` の3セグメント。接続名は全体で一意、**グループ名は接続内で一意**
  （2026-10-19 オーナー決定。別の接続には同じ名前のグループを置ける）、タグ名はグループ内で一意なので、
  外部名は全体で一意。2026-11-12（オーナー決定）から接続名・グループ名に `.` は使えない
  （`create_connection`・`update_connection`・`create_group`・`update_group`
  は `name` の入力エラーで断る。名前を変えない更新は、それより前に作った `.` を含む名前でも通る）。
  タグ名の `.` は使えるので、外部名は最初の 2 つの `.` で分けられる。
- 旧方式では `write:` をタグの完全一致で判定する。新規発行時の `read`・`read:...`・`write:...` は入力エラーになる。
- `ingest:#{id}`（2026-10-21 オーナー決定、[banto-hub-ingest-design.md](banto-hub-ingest-design.md) §5）は
  接続の**名前ではなく id**（`list_connections` の `id`）で指す。`{id}` は 10 進の正規形だけ
  （`[1-9][0-9]*`・`i64` の範囲。`ingest:#012`・`ingest:#0`・`ingest:#-1`・`ingest:#*`・
  `ingest:Bridge1`（名前）は発行で断る）。接続を改名してもキーは使え、削除した接続の id は
  再利用されない。発行時に接続の存在は確かめない。
- 取り込みは REST・WebSocket の `/api/v1/ingest/{id}/…` で `ingest:#{id}` を照合する。構成補助ツールには別に `admin` が要る。旧方式で `admin` または `ingest:` だけを持つキーのタグ値の権限は、更新後も従来のスコープで判定する。

## 3. ロックダウンと書き込み受付（安全ゲート）

MCP は REST/gRPC と**同じ `execute_write` / `execute_write_batch` を通り、抜け道を作らない**
（tag-server-design.md §5.6、banto-hub-t20-design.md §3.7）。書き込みが実機へ届くには次を満たす:

1. **ローカル管理モード（local-admin）**: 書き込みツールは実際に `execute_write(_batch)` を呼ぶ。
2. **ロックダウン後**: 書き込みツール（`write_tag_value` / `write_recipe`）は
   **アドバイザリのみ**（`execute_write` を呼ばず、推奨だけ返す）。読み取りツールは通常どおり。
   推奨の文言の「管理 UI から人が行う」は、`/tags` の右ペインの「値を書き込む」（#1280、
   1 タグずつ。管理 UI に一括の書き込みは無いので、`write_recipe` の推奨も 1 件ずつ書く）。
   `get_server_status` の `lockedDown` で現在の状態が分かる。
3. **write-control**: `write_enabled` は既定で有効。プロセス再起動や収集の
   開始/停止・モード変更では変わらない（2026-09-09 オーナー決定 #340 -
   旧記述「収集開始は write_enabled をリセットする」は撤回）。無効なら
   `set_write_control {enabled:true}` または `POST /api/write-control/enable`
   で有効化する。
4. 各書き込みは per-tag の `writable` フラグ、write スコープ、プロトコル、
   値変換（型対称性・レンジ）を通る（通常の書込みに頻度の上限は無い。生存信号のタグだけ API キーの単発に 1 秒 2 回の上限がある）。詳細は tag-server-design.md §6。
5. **シミュレーション中の書き込みは拒否されない**（2026-09-15 オーナー決定
   #363、v0.2.0-alpha.11 - 旧挙動「シミュレーション接続配下・全 PLC
   シミュレーション運転中のタグへの書き込みを拒否する」は撤回）。値は PC 上の
   内蔵シミュレータへ反映され、実機には出ない。書いた番地はシミュレータの
   ランプ生成から外れて保持されるので、`read_tag_now` や通常の読み取りで
   そのまま読み戻せる。上記の護り（1〜4）はシミュレーション書き込みにも
   そのまま適用される。詳細は tag-server-design.md §6.5。

## 4. 読み取りツール

### `list_tags`

入力: `{}`（引数なし）。応答: 登録タグの一覧。

```json
{
	"tags": [
		{
			"connection": "line1",
			"group": "g1",
			"name": "line1.g1.temp",
			"dataType": "f32",
			"tagKind": "plc",
			"unit": "℃",
			"enabled": true,
			"writable": true
		}
	]
}
```

### `read_tag_values`

収集キャッシュ（current_values）からの読み取り。**数値専用**（高速・ポーリング値）。
入力: `{"tags":["line1.g1.temp", ...]}`（省略時は全タグ）。

```json
{
	"values": [
		{ "tag": "line1.g1.temp", "value": 25.4, "quality": "good", "timestamp": 1788593514267 }
	]
}
```

- **文字列タグはキャッシュに載らない**（current_values は数値専用）。文字列は
  `quality:"bad"` / `value:null` になる — 文字列は必ず `read_tag_now` を使う。

### `read_tag_now`（T20 ①b）

PLC からの**その場読み**（キャッシュ非経由）。文字列タグの読み取りはこれを使う。
数値・bit タグにも使える（収集が持たない最新値を直接取得）。入力: `{"tag":"line1.g1.recipe_name"}`。

```json
{ "tag": "line1.g1.recipe_name", "value": "工程A" }
```

- 文字列はタグの `stringEncoding`（UTF-8 / Shift-JIS）に従ってデコードされる。

### `get_server_status`

サーバー状態（収集・接続・ロックダウン・CPU/メモリ = UX-46）。入力: `{}`。

```json
{
	"collection_state": "running",
	"collection_mode": "configured",
	"write_enabled": true,
	"lockedDown": false,
	"run_id": 1,
	"version": "0.1.0",
	"connections": [{ "id": 3, "name": "line1", "status": "connected", "simulation": false }],
	"system": {
		"cpu_percent": 0.72,
		"host_memory_total_bytes": 34038706176,
		"host_memory_used_bytes": 29188083712,
		"process_memory_bytes": 28868608
	}
}
```

## 5. 書き込みツール

### `write_tag_value`

単一タグへの書き込み。入力: `{"tag":"line1.g1.sp","value":<工学値>}`。
値の型は data_type に対応させる — 数値タグは数値、**bit タグは真偽値**（`true`/`false`）、
string タグは文字列。

```json
// 成功（audit_id = 書込み監査の行の id。correlation_id は入力で渡したときだけ）
{ "result": "ok", "tag": "line1.g1.sp", "audit_id": 123 }
```

- 任意の入力（#1201）: `correlation_id`（1〜64 文字、英数字と `. _ : -`）は呼び出し側の突き合わせ用の ID
  で、監査の行に残り結果に返る。`on_behalf_of`（1〜128 文字、制御文字不可）は名乗る操作者で、
  **自己申告**として監査の `operator_claim` に残る（認証された主体は API キー）。形が合わなければ
  `invalid_correlation_id` / `invalid_on_behalf_of` のエラーで、監査に残さず書かない。
  PLC へ送った後の失敗（`write_failed`、結果不明は `write_uncertain`）のエラー本文には `audit_id` が付く。

- **ワードデバイスのビット**（T20 ④）: bit タグのアドレスは `D100.0`〜`D100.F`
  （**16進**、SLMP の慣習）。書き込みは read-modify-write で、同じワード内の他ビットを保持する。

### `write_recipe`（T20 ③b）

複数タグへの一括書き込み（レシピ）。入力:

```json
{
	"writes": [
		{ "tag": "line1.g1.sp_a", "value": 111 },
		{ "tag": "line1.g1.sp_b", "value": 222 },
		{ "tag": "line1.g1.name", "value": "工程A" }
	]
}
```

応答は per-entry 封筒＋適用件数:

```json
{
	"applied": 3,
	"writes": [
		{ "ok": true, "tag": "line1.g1.sp_a" },
		{ "ok": true, "tag": "line1.g1.sp_b" },
		{ "ok": true, "tag": "line1.g1.name" }
	]
}
```

**原子性（重要・banto-hub-t20-design.md §3.3、オーナー承認 2026-09-04）**:

- **事前ゲートは all-or-nothing**。全エントリを「解決（catalog/writable/enabled/protocol）
  → 値変換（型対称性・**レンジ**）」で事前検証し、**1件でも NG なら1件も書かない**
  （監査行も残さない）。例えばレシピ中の1値がレジスタ型のレンジ外なら、レシピ全体が
  拒否され、有効な値も適用されない。拒否時は NG エントリが理由付きのエラー、他エントリは
  `batch_aborted`。
- 事前検証を全件通過した後の**実書き込みは per-entry 結果**を返す（同一接続はブローカーの
  1ジョブにまとめる）。ここでの失敗（PLC 通信エラー等）は per-entry に現れ、`applied` は
  実際に書けた件数になる。
- 重複タグ（同じ外部名が2回以上）はレシピ全体を拒否する。
- レシピは**書き込みプリミティブ**であり、名前付きレシピの保存は Hub 側では行わない
  （値セットはクライアントが保持してまとめて送る）。

> レンジ外による部分適用は 2026-09-05 の実機検証で検出し、`prepare_batch_entry`
> （事前ゲート）にレンジ検査を組み込んで是正した。単票 `execute_write` のゲート順
> （write_control の 503 が値エラーの 422 より優先）は変更していない。

## 6. 構成補助ツール（管理面・T21）

MCP から banto-hub を**構成**するツール群（T21、docs/hub/banto-hub-t21-design.md）。
上位 SCADA/MES や AI エージェントが、接続作成 → タグ登録 → 設定 → 収集開始 →
書き込み有効化 → API キー発行 → ロックダウンまで **MCP だけで完結**できる。

**共通の約束**:

- すべて **`admin` スコープ必須**（read/write とは直交＝admin だけのキーはタグ値を
  読み書きできない）。**ロックダウン後も admin スコープで利用可**（設計 §3.2。write 系
  データツールは §3 のとおりアドバイザリ化するが、構成ツールは影響を受けない）。
- **全操作を `audit_log` に記録**（`origin:"mcp"`、actor=`API キー名（プレフィックス）`。失効キーの削除後は同じ名前を
  再発行できるので、プレフィックスで旧いキーと区別する。pending queue へ入った場合も記録、
  依頼者も同じ表記）。
- **不可逆操作は `confirm:true` 必須**（`delete_*`・`revoke_api_key`・`lock_down`）。
- 接続/グループ/タグの変更は、**ロックダウン済みで収集中のときだけ** pending queue に
  投入される（REST と同じ）。**ローカル管理中（未ロックダウン）は収集中でもその場で
  commit され、収集を止めずに実行構成へ反映される**（2026-09-09 オーナー決定・#341、
  2026-09-14 実装。[tag-server-design.md](tag-server-design.md) §4.3）。収集停止中は
  どちらの状態でも即時 commit。既存 REST の検証・commit・監査経路を共有し、抜け道を
  作らない。
- **更新（`update_*`）は全項目指定（PUT 置換）**。省略項目が既定値で黙って上書き
  されるのを防ぐため、サーバー側でも全キーの存在を検証する（欠落は `missing_fields`）。
  `update_connection` も例外なし（R2b-7a）: `settings` も必須で丸ごと置き換え（省いたキーはスキーマの既定値）。省略が「保つ」になるのは `settings` の中の秘密のキー（`postgres` の `password`）だけ（`null`・空文字 = 消す、文字列 = 置き換え）。
  `update_tag` は `expectedRevision` を付けると楽観ロック（他者更新時は `revision_conflict`）。
- **接続の入力は REST と同じ `settings` の形**（R2b-7a）: `{ name, protocol, enabled, simulation, settings }`（`update_connection` は加えて `id`）。`host`・`port`・`unitId` などを直下に置いた入力は断る。`protocol` は `list_drivers` で得られるドライバの id、または `postgres` / `push`。`settings` のキーはドライバのスキーマ（snake_case: `host`・`port`・`unit_id`・`word_order`・`cpu_type` …）。応答と `list_connections` は REST の `PlcConnectionResponse` と同じで、秘密のキーは `{"$secret": "set" | "unreadable"}`（`passwordSet` / `passwordState` は無い）。`test_connection` は `{ protocol, simulation, settings, connectionId? }`。未適用キューにも同じ形（秘密は封印した値）を積む。

| ツール                                                                                                                             | 種別                | 備考                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| ---------------------------------------------------------------------------------------------------------------------------------- | ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `list_drivers`                                                                                                                     | 接続                | 機器のドライバの一覧（REST の `GET /api/drivers` と同じ中身。`settingsSchema` で `settings` のキー・既定値・選択肢を知る。admin スコープ）。                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `list_connections` / `create_connection` / `update_connection` / `delete_connection` / `test_connection` / `test_saved_connection` | 接続                | delete は confirm。入力・応答は `settings` の形（上記）。test は保存前の疎通確認（副作用なし）。test_saved_connection は保存済み `postgres` 接続の疎通確認（admin スコープ、`SELECT version()`、S1a）。`postgres` 接続は `settings.database`/`settings.username` 必須・`settings.password` 任意で、応答は `{"$secret": ...}` のみ（update の `password` は省略=保持・null と ""=消去・文字列=置換）。SLMP の `cpu_type` は `Q` / `R`（作成の省略は R。`update_connection` で省くと R に戻る）。`push`（取り込み口、[banto-hub-ingest-design.md](banto-hub-ingest-design.md) §3）は `settings` に `stale_timeout_ms`（1000〜3600000、既定 10000）と DB ブリッジの `bridge`（`kind: "db"`・`db_connection_id` は `postgres` 接続の id・`queries`）を持つ。`settings` は `banto_tags::validate_push_settings` で検証し（未知のキー・範囲外・`postgres` でない参照先は `settings.*` の項目エラー）、push 以外で指定すると拒否。`update_connection` の `settings` は置換で、`{}` でブリッジを外す（既定に戻る）。`list_connections` と応答に `settings`（秘密値は持たない） |
| `list_groups` / `create_group` / `update_group` / `delete_group`                                                                   | グループ            | delete は cascade（配下タグごと）＋confirm。postgres 接続配下のグループは `querySql` 必須（S2）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `get_tag` / `create_tag` / `update_tag` / `delete_tag`                                                                             | タグ                | get_tag は全フィールド＋`revision`（update の RMW 用）。delete は confirm。`list_tags` は §4 の read ツール。`tagKind: "db"` は postgres 接続配下専用で `address` は SELECT の結果列名・読み取り専用（S2）。`dataType: "i64"/"u64"/"f64"`（2026-09-08、issue #325）は `modbus-tcp` 接続配下専用（§7）。しきい値は持たない（#533。`thresholdH` などを値付きで送ると入力エラー、`null` は通る）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `check_expression`                                                                                                                 | 演算タグ            | 式を**保存せずに検証だけ**する（#342 段階A、2026-09-15）。入力は `{ expression, externalName? }`。応答は結果型・参照タグ一覧（型/単位/種別）・現在値での試算値・エラー（`kind` と文字オフセット `pos`。`source_too_long` のみ `pos` なし）。`externalName` を渡すと「その名前で保存したら循環するか」も判定する（`kind: "cycle"`）。REST の `POST /api/tags/expression/check` と同じ関数を共有する                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `set_collection` / `set_write_control`                                                                                             | 運転制御            | start は `RunMode::Configured`。write_enabled は既定で有効・収集の開始/停止では変わらない（2026-09-09 オーナー決定 #340）。無効なら `set_write_control {enabled:true}`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `get_grpc_settings` / `set_grpc_settings` / `get_mqtt_settings` / `set_mqtt_settings` / `get_retention` / `set_retention`          | 設定                | set は REST と同じ validation＋即時 apply（retention は永続のみ）。MQTT パスワード等は応答でマスク                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `create_api_key` / `list_api_keys` / `revoke_api_key`                                                                              | API キー            | create は `scopes: []`、または `admin`・`ingest:#{id}` を指定。平文 `key` は発行時のみ。revoke は confirm。list は方式と `ingestTargets` を返す。切り替えは管理画面の管理者セッションで行う。                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `lock_down`                                                                                                                        | 運用                | **不可逆**・confirm 必須。以降 write 系データツールはアドバイザリのみ（構成ツールは admin で継続可）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `list_sink_groups` / `get_sink_group` / `create_sink_group` / `update_sink_group` / `delete_sink_group`                            | Sink / 外部 DB 連携 | delete は confirm。即時適用（pending queue に載らない）。`dbConnectionId` は `postgres` 接続のみ。`mode` = `interval` \| `on_change`。`intervalMs` は 100〜3600000。`tableName` は `schema.table` 形式で修飾可。`storeBad` で Bad/Stale 行も保存。`tagIds` は非空配列。update は全項目必須（PUT 置換）。詳細は [banto-hub-external-db-design.md](banto-hub-external-db-design.md) §5.2（2026-09-06 S4）                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |

`list_api_keys` の `ingestTargets`（R2a-2b）: 各キーの `ingest:#{id}` ごとに
`{scope, connectionId, connectionName, state, label}`。`scopes` の文字列は変えない。`state` は
`present`（今の名前。「取り込み: Bridge1（#12）」）・`deleted`（接続が無い。「取り込み: （削除済み #12）」で、
そのキーは二度と送れない）・`notPush`（接続が `push` でない）・`unknown`（接続の一覧を読めなかった。
削除済みとは言わない）。`ingest:` を持たないキーは空の配列。

**タグのアドレスの正規形と保存時の検証**（R2b-2、v0.2.0-alpha.35〜。
[banto-hub-driver-address-design.md](driver/banto-hub-driver-address-design.md)）:

- `create_tag` / `update_tag`（と REST・CSV・設定パッケージの取り込み）は、`plc` タグの
  `address` を**接続のドライバで解析し、正規形で保存する**。応答の `address` も正規形。
  Modbus は 6 桁（`40001` → `400001`、ビットは `400001.3`）、SLMP は大文字・先頭ゼロなし
  （`d100` → `D100`）。送った綴りは残らない。
- 検証は**すべてのタグ**にかかる（無効のタグ・`string` のタグも）。データ型との組み合わせ
  （ビット指定は `bit` だけ、領域とデータ型の不整合、SLMP の 64 bit、Modbus の `string` など）も
  保存の時点で入力エラーになる。収集を始めてから Bad になるのを待たない。
- `update_connection` で `protocol` を変えたとき、`update_group` でグループを別のドライバの
  接続へ移したときは、配下の**全タグを新しいドライバで解析し直す**。1 件でも通らなければ
  全体を断り、メッセージに最大 5 件（名前・保存済みのアドレス・理由）と「ほか N 件」を載せる。
  全部通れば `address` を新しい正規形に書き直す（`revision` が 1 上がる）。同じドライバの
  接続への移動では解析し直さない。
- **既存の行は書き換えない**。alpha.35 より前に保存した行は、保存し直す（`update_tag` や
  上の再解析）までは入力した綴りのまま。読み出し・収集は綴りのままでも動く。
- 画面と CSV の取り込みは、アドレスの正規形・領域の情報を `POST /api/tags/parse-addresses`
  （REST、viewer 以上、MCP のツールではない）で得る。`GET /api/tags/address-writable` は
  無くなった。

**セキュリティ姿勢（設計 §3・§8）**: `admin` スコープのキー1本が構成全権（任意 host への
接続作成・別 admin キー発行・設定変更・lock_down）を持つ。ガードは **admin スコープ・
全操作の監査・不可逆操作の confirm** の3点（有効化ガード/キー発行制限はオーナー決定で
不採用）。運用は **admin キーの配布を厳格に管理**することが前提。

## 7. データ型と値表現

| data_type                                   | 値の型            | 備考                                                                                                                                                                                                                                                                                                               |
| ------------------------------------------- | ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `i16`/`u16`/`i32`/`u32`                     | 数値（整数）      | レンジ外・非整数は 422 `value_out_of_range`                                                                                                                                                                                                                                                                        |
| `f32`                                       | 数値              | —                                                                                                                                                                                                                                                                                                                  |
| `i64`/`u64`/`f64`（2026-09-08、issue #325） | 数値（整数/実数） | **`modbus-tcp` 接続配下のタグのみ登録可**（SLMP/virtual/postgres 配下は `create_tag`/`update_tag` が 422 `field: "dataType"`）。4 レジスタ（64bit）占有。値は `f64` で運ばれるため `i64`/`u64` は 2^53（9,007,199,254,740,992）超で精度低下（既知の制限）。ワード順は接続の `wordOrder` に従う（4 ワードにも適用） |
| `bit`                                       | 真偽値            | アドレスは `Dxxx.0`〜`Dxxx.F`（16進）                                                                                                                                                                                                                                                                              |
| `string`                                    | 文字列            | `stringEncoding`（utf8/shift_jis）でエンコード。読みは `read_tag_now`                                                                                                                                                                                                                                              |

## 8. エラーコード（書き込み）

`write_tag_value` の失敗、および `write_recipe` の per-entry 失敗は `error` フィールドに
コードを持つ（REST/gRPC と共通）。主なもの:

- `value_out_of_range` — 値がレジスタ型のレンジ外／非整数（`detail` に範囲）
- `writes_disabled` — write-control が OFF
- `missing_write_scope` — API キーに当該タグの write スコープが無い
- `batch_aborted` — レシピの事前ゲート all-or-nothing で他エントリの NG により中止

## 9. 実機検証（2026-09-05、R08ENCPU / SLMP、MCP 経由のみ）

実 PLC（空プログラム・SLMP）に対し、MCP `POST /mcp`（`bh_` キー）だけで T20 の新機能を検証:

- **①文字列 R/W**: UTF-8 タグ・Shift-JIS タグそれぞれに日本語文字列を `write_tag_value`
  → `read_tag_now` で往復一致。`read_tag_values`（cache）では文字列が `bad` になり、
  `read_tag_now`（PLC 直読）で正しく取得＝設計どおり。
- **③ビット `.0`〜`.F`**: 同一ワードに `bit.0` / `bit.A` / `bit.F` を順に true →
  ワード値が `0x0001` → `0x0401` → `0x8401`。`.A`=0x400・`.F`=0x8000 で **16進アドレス**を
  実証。1ビット解除後もワード値は他ビットを保持（RMW）。
- **②レシピ**: 正常系は `applied` が全件。異常系（レンジ外を1件混入）は
  **all-or-nothing で全件中止**（§5 の是正後の挙動）。

（実機 IP・ポートは本文書には残さない。運用手順は banto-hub-operations.md、
実機接続の癖は運用メモを参照。）

**2026-09-06（T21 管理面を実機で総当たり）**: S4 追加前の 31 ツール（`test_saved_connection` 追加前）を実機
R08ENCPU/SLMP に対し全 MCP 経由で end-to-end 検証（接続 create/test〈実機疎通〉→
グループ/タグ CRUD → 収集開始 → write 有効化 → MCP で write 鍵発行 → 実機
write/read/recipe 往復 → update 全項目必須/欠落拒否/停止時 revision 競合 →
設定 get/set＋validation → API キー発行/一覧/失効〈confirm・失効後 401〉→
lock_down）。**実バグ0**。lock_down は管理者アカウント未作成時に安全に拒否
されることを確認（正しい挙動）。**2026-09-06 に外部 DB 連携 S4（Sink グループ管理）で 5 ツール追加、計 37 ツール。2026-09-15 に `check_expression` を追加して計 38 ツール（#342 段階A、実機未検証）**。実機 IP は本書に残さない。
