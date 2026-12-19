# banto-hub 外部 DB 連携 設計: DB Source（#228）と DB Sink（#229）

作成日: 2026-09-06
状態: 2026-12-19 に §10（Dataset・DB Command の設計、一覧のページ取得まで実装）を追加。**オーナー決定済み（2026-09-06、§6 の 17 項目）・S0〜S6 は完了、S7 は留保を維持してオーナー受け入れ完了（2026-11-05。範囲と留保は実機記録 R-7〜R-9、#229 は留保を維持してオーナー承認でクローズ済み）**。2026-11-03: Sink は #682 の部分解決に追従し、同一世代の SDK snapshot から値と未解決タグを取得する（§5.1）。2026-11-03: S7 の実機行照合で §5.6 の同じ書き先への引き継ぎと、書き先変更時の flush・破棄を確認し、D-5 を合格と判定（オーナー決定、[D-5 の最終判定](../testing/s7-d5-retest-plan.md#d-5-の最終判定)）。2026-11-03: §5.6 に通常停止時も未送信行数を記録する変更を反映（#1013、オーナー決定）。2026-11-03: §4.4 に PostgreSQL の DB Source タグの f64 許可を追記（#1011、オーナー決定）。2026-11-03: §4.6 に保存済みパスワードの保持条件とバージョン表示の扱いを追記（#1025）。2026-11-03: §4.6 の保存前テストは保存済み秘密値を継承しないことを明記（#1025 P1 修正）。2026-11-02: §4.6 に PostgreSQL 接続の保存前テストを追加（#1010、オーナー決定・実装）。2026-11-02: §5.6 に設定変更のときのキューの扱い（書き先が同じなら引き継ぐ・変わるなら上限つきで flush してから捨てる）を追記（実装済み、手元の PostgreSQL の統合テストで確認。書き先が同じ場合は S7 の S-4 の実機で 2026-11-02 に引き継ぎログと `dropped` 0 を確認したが、行単位の保存結果は確定できない。書き先が変わる場合の flush と破棄は統合テストのみで、実機では未確認。結果は [real-machine-test-2026-11-s7.md](../testing/real-machine-test-2026-11-s7.md) §2）。2026-10-27: §5.4 に Sink の 30 秒期限と結果不明時の再送・重複可能性を追記（実装済み、実 DB 未検証）。2026-10-22: §2.2 に、パスワードの平文保管が R2b-1（DPAPI の封印・非 Windows は plain-v1）で置き換わったことを追記。2026-10-21: §4.2 に接続ごとのサーバー側の `statement_timeout`（30 秒、Hub 内の Source と DB ブリッジの両方）を追記（実装済み）。2026-10-21: §9.5 に実装状況（R2a）を追記（R2a-1〜R2a-3b は実装済み、R2a-3c で完了条件の突き合わせのテスト（ingest-design §10.4 の 11 場面）を実装。実機の確かめ external-db-test の B-16〜B-28 はオーナー同席で未実施。`db_source` 等を外すのは R2b-8）。2026-10-19: §9 に対応 DB を増やすときの構成の選択肢（汎用の値の取り込み口 + サイドカー、ODBC。未決定）と、サイドカーを分けない理由（CI 実測）を追記。同日、**§9.5 で案 A の採用と、破壊的変更を許す場合の形（取り込み口を `push` ドライバとして収集に通す・設定の正は Hub・併用してから移行）をオーナー決定**（着手時期は未定）。2026-10-18: §5.6 に #630 の実機確認の結果（手順 1〜7 すべて期待どおり）を追記。2026-10-17: §5.6 の設定ファイルの置き場を #630 の形（`%ProgramData%\BantoHub\sink\` だけ・保護されていなければ起動しない）に更新し、§5.3・§6-7 の DB ユーザーの権限を「INSERT と SELECT」に訂正した（#616）。2026-10-15: §5.6 に、応答しない Hub と DB でも停止予算の中で停止まで進むことを追記。2026-10-14: §5.6 に OS シャットダウン（#589）の停止予算を追記。（S1 = #299 / #300、S2 = #301、S2b = #303、S3 = #310、S4 = #305、S5 = #306、S6 = #313、docs #302 / #304 / #307 / #308 / #312）。**S7 は D-1〜D-5 合格（D-5 は 2026-11-03 の行照合後にオーナー決定）。#1019 は追加の隔離環境の行保全検証を経て 2026-11-05 にオーナーがクローズ。11-02 の重複・空き候補、差126、環境障害区間の収支は原因未確定のまま（実機記録 R-9）。D-6 は #726 未完で対象外、C-1〜C-14 は S7 の対象外、#229 は2026-11-05に留保を維持してオーナー承認でクローズ済み。#682 追従後の再確認結果を [S7 実機記録](../testing/real-machine-test-2026-11-s7.md) R-7・R-8 に記録済み。B-16・B-17 の新規作成・発行は未再実施で、既存設定・キーで確認（初回合格と更新後の動作確認で代えることをオーナー承認、R-9）、B-18 はメモと B-28 開始記録で確認、B-19〜B-27 は再試験、B-28 は環境不安定区間を補った延長条件で合格（今回の延長条件は [S7 実機記録](../testing/real-machine-test-2026-11-s7.md) R-7、一般手順は [external-db-test-2026-09.md](../testing/external-db-test-2026-09.md)）**。S6 の申し送り: `BantoHubSink` への Operators 向けサービス ACL 付与は #316 で対応済み（`banto-hub-sink grant-service-acl` が同梱の `banto-hub-elev` を呼ぶ）、シェルからの start / stop は S7 で実サービス確認済み。Sink は別プロセスのサイドカー `apps/banto-hub-sink`（§5、2026-09-06 決定）。**2026-09-30: Sink の購読は安定 ID ではなく `external_name` で行う（安定 ID は DB 行用。オーナー決定、scada-design.md §9.6、§5.2）。**コード調査（§3）は 2026-09-06 の main（`9c26b3a`、toolchain 1.98.1）に対して実施済み。
対象: Issue [#228](https://github.com/tyaro/banto-industrial/issues/228)（外部 RDB の値をタグ空間へ取り込む Source）と [#229](https://github.com/tyaro/banto-industrial/issues/229)（タグ値を外部 RDB へ保存する Sink / Logger）。**2 件はペアで 1 設計**とし、DB 接続エンティティを共有する。

関連: [tag-server-design.md](tag-server-design.md)（タグ空間・書き込み安全の一次ソース。§2 非スコープの「ロガー作らない」決定を本書 §2.1 で扱う）、[banto-hub-t20-design.md](banto-hub-t20-design.md)（値表現と read-on-demand の先例）、[banto-hub-t21-design.md](banto-hub-t21-design.md)（構成操作の MCP と監査の型）、[plan.md](../plan.md) §1（「外部時系列DB読み出し・保存」は 3〜4 案件で再利用される共通資産）。

---

## 1. 背景と狙い

工場案件では、PLC だけでなく MES・生産管理・既設 SCADA が持つ RDB の値を同じタグ空間に載せたい（#228）、逆にタグ値を顧客指定の RDB に定周期・変化時で記録したい（#229）という要求が繰り返し出る。plan.md §1 でもこの 2 つは「3〜4 本の案件で再利用される共通資産」に数えられている。

狙いは次の 2 点に絞る。

- **Source**: 「1 Query Group = 1 SELECT = N タグ」の形で RDB の値を現在値として公開し、REST / WS / MQTT / gRPC の利用者からは PLC タグと区別なく見えるようにする。
- **Sink**: タグ空間を購読して外部 RDB へバッチ INSERT する汎用ロガー。ChronoGazer の時系列ストレージ・トレンド表示は置換しない。

## 2. 既存決定との関係（オーナー確認が要る点）

### 2.1 「ロガー・帳票は作らない」決定（2026-08-04）と #229

[tag-server-design.md](tag-server-design.md) §2 非スコープに「**ロガー・日報・帳票機能: 作らない（2026-08-04 オーナー決定）。記録は ChronoGazer の商品価値**」がある。#229 の Sink は「タグ値を外部 DB へ保存する」機能であり、この決定と正面から重なる。

本書は #229 を **「ChronoGazer の記録機能の代替ではなく、顧客が既に持つ RDB へ値を流し込むための出口（MQTT 発行と同じ位置づけの外部インタフェース）」** と位置づけ、次を非スコープに固定することで線を引く提案とする。

- Hub 自身は履歴を保持しない（保存先は常に外部 DB、Hub 内 SQLite には書かない）
- 保存した履歴を Hub が読み返す API・トレンド表示・帳票は作らない
- 保持期間管理・間引き・バックフィルは作らない（ChronoGazer / tstore の領分）

**2026-09-06 オーナー決定: 上記の線引きで部分的に覆す。** 理由は次の 2 点。(1) 24/365 で動くエンジンには起動停止と運転状態を見る UI が必ず要り、その基盤（トレイ・SCM サービス・状態画面・pending queue・ローカル管理モード）は T16〜T19 で Hub にだけ作り込まれている。別製品として作れば同じ投資を繰り返し、Tauri アプリにすれば ChronoGazer と同じ「寿命が UI と同じ」問題に戻る。(2) ただし Sink のエンジン自体は、キューと遅い SQL を持つ唯一の重い消費者であり、メモリ枯渇やランタイム閉塞といった物理的な巻き込みは同一プロセスでは防げないため、**別プロセスのサイドカー**とする（§5.1）。設定・UI・監視は Hub が持つ。tag-server-design.md §2 の該当行に同日付で追記済み（T20 が banto-tagclient-design.md §4.4 の旧決定を覆したときと同じ扱い）。

### 2.2 資格情報の保管（v1 平文・閉域 LAN 前提）

Hub には暗号化保管や OS keyring の機構が存在しない。MQTT のパスワードは `settings` テーブルに平文で保存され、その根拠は tag-server-design.md §5.6「v1 では平文 + 閉域 LAN 前提」である（`apps/banto-hub/core/src/settings.rs`）。DB の接続パスワードも同じ前提に乗せるか、ここで初めて暗号化機構を入れるかは §6-3 の決定。本書の推奨は **v1 は MQTT と同じ平文**（新機構は別 issue）。ただし config パッケージのエクスポートからは既存の除外リスト（`CONFIG_PACKAGE_EXCLUDED_SECRETS`）に倣って必ず除外する。

> **2026-10-22 追記（R2b-1 で置き換わった）**: 上の「v1 は平文」は、postgres 接続のパスワードについては R2b-1（2026-10-21〜22、v0.2.0-alpha.34）で置き換わった。Windows の Hub は DPAPI（マシンスコープ）で封印した blob を `plc_connection_secrets` に置き、`plc_connections.password` 列は無くなった。非 Windows は封印の方式 `plain-v1`（平文）のままで、起動ログと状態の画面に警告を出す。未適用キューのペイロード・DB のバックアップ・履歴の行にも平文を残さない。経緯と詳細は [banto-hub-connection-settings-design.md](banto-hub-connection-settings-design.md) §5。MQTT のパスワード（`settings` テーブル）は対象外で、tag-server-design §5.6 のまま。`GET /api/sink/config` がパスワードを平文で返す点（サイドカーはループバック前提）は変わらない。

## 3. コード調査の結果（2026-09-06）

設計の前提となる現状。番号は後続の節から参照する。

1. **接続の protocol は Rust の enum ではなく `TEXT + CHECK`**。`crates/banto-tags/src/plc_connection.rs` の `ALLOWED_PROTOCOLS = ["modbus-tcp", "slmp", "virtual"]` が SQL の CHECK と鏡写しで、追加は「型変更ではなくマイグレーション」という明示設計。SQLite は CHECK を ALTER できないため、protocol を増やすにはテーブル再構築マイグレーションが要る（`0004` / `0007` に手順の先例）。
2. **タグ種別は `tags.tag_kind`（`plc` / `computed` / `internal`）**。`computed` は予約仮想接続 `calc`、`internal` は `mem` の配下にしか置けない（`validate_tag_kind_placement`）。
3. **PLC 以外の値は `ServerTagStore` に書く**（`apps/banto-hub/core/src/computed.rs`）。`set(tag_key, Option<f64>, Quality, ptime_ms)` は公開 API で、演算タグと内部タグが使う。読み出しの統一点 `read_current`（`apps/banto-hub/core/src/hub.rs`）は「`tag_kind == plc` なら収集キャッシュ、それ以外は `ServerTagStore`」と分岐しているため、**新しい tag_kind を足しても `read_current` は無改造で `ServerTagStore` を読む**。
4. **購読者への通知は push ではなく 250ms の poll**（`subscribe_core.rs` の `EVAL_TICK_MS`）。WS / gRPC / MQTT すべてが `read_current` を定期評価するので、`ServerTagStore` に書けば**配線ゼロで全購読者に見える**。
5. **`ServerTagStore` の値は `Option<f64>` のみ**。文字列は T20 で「分離経路（write = write_path、read = read-on-demand）」を採り、現在値キャッシュは f64 のまま温存している。
6. **サーバー側ストアの値には stale 導出が無い**。`effective_sample` は保存された quality をそのまま返す（収集キャッシュ側は `STALE_PERIOD_FACTOR = 2.5` で読み出し時に導出）。Source は失敗・切断時に自分で Bad / Stale を書く必要がある。
7. **PLC 収集パイプライン（`banto-collect` / `banto-broker`）はレジスタ一括読みの形**。`ClientFactory` / `BrokerSession` は「1 ソケット・アドレス範囲の read_batch」を前提にしており、「SELECT 1 本 → N 列 → N タグ」には合わない。演算タグの評価ループ（`runtime.rs` で `tokio::spawn`）が非 PLC ソースの先例。
8. **グループの周期は `period_ms` の CHECK で固定集合**（100 / 200 / 500 / 1000 / 2000 / 5000 / 10000 / 60000 ms）。DB のポーリングで 1 分超（5 分・1 時間）が要るなら CHECK の拡張＝テーブル再構築が要る。
9. **構成変更は既存の 1 経路に集約されている**。`*_tx` サービス → `preflight_transaction` → commit → `commit_catalog_and_notify`。REST と T21 MCP が同じ関数を使うため、既存エンティティに載せれば pending queue・監査・MCP は自動で効く。
10. **sqlx は `sqlite` feature のみ**。PostgreSQL は sqlx の `postgres` feature（+ TLS feature）で足りるが、**SQL Server は sqlx にドライバが無く `tiberius` 等の別クレートが要る**（依存増・非同期ランタイム統合の確認が要る）。
11. **config パッケージは TS 側の機能**（`apps/banto-hub/src/lib/banto/configPackage.ts`）。新エンティティは `plcConnections` / `mqtt` と同様に往復対象へミラーし、資格情報は除外リストへ足す。適用は非トランザクション（T19 の既知の隙間）。
12. **監査は log-before-write の 2 段**（`write_audit.rs` の `insert_pending` → 結果 `UPDATE`）。Sink の INSERT 試行を監査したい場合の型。
13. **CSV はヘッダ厳密検証**（列を足すと旧 CSV が import 不可＝非後方互換。#264 の教訓）。タグに新しい列を増やす設計は避けたい。

### 3.1 S0 実測: PostgreSQL ドライバの依存コスト（2026-09-06）

`banto-hub-core` の `--bin banto-hub --release`（`embed-ui` 無し、両側同条件）で実測した。

| 項目                                                           | 基準      | + `postgres` + `tls-rustls-ring-native-roots` | 増分                   |
| -------------------------------------------------------------- | --------- | --------------------------------------------- | ---------------------- |
| `cargo tree -p banto-hub-core --edges normal` の外部クレート数 | 224       | 250                                           | **+26**                |
| `banto-hub.exe`                                                | 28.20 MiB | 28.51 MiB                                     | **+317 KiB（+1.1%）**  |
| `cargo deny check advisories`                                  | ok        | ok（既存の yanked 警告 2 件のみ、変化なし）   |                        |
| `cargo deny check licenses bans sources`                       | ok        | ok（重複版数の警告 47 件は既存と同一集合）    | **deny.toml 変更不要** |

**TLS feature の選定**: ワークスペースには TLS スタックが 1 つも無かった（`Cargo.lock` に rustls / ring / aws-lc-rs / native-tls / openssl のいずれも無し）ので、ここで入れるものが最初の 1 つになる。

- `tls-native-tls`: Linux CI で OpenSSL（`openssl-sys`）を引き込むため不採用。
- `tls-rustls-aws-lc-rs`: Windows で cmake / NASM が要るため不採用。
- `tls-rustls`（= `tls-rustls-ring-webpki`）: 1 クレート少ないが `webpki-roots` の license **CDLA-Permissive-2.0 が deny.toml の allow に無く `cargo deny check licenses` が赤**になる。
- **採用: `tls-rustls-ring-native-roots`**。OS の証明書ストア（Windows は schannel 経由）を使うので顧客 CA の追加にも自然に対応し、deny.toml 無変更で通る。

追加される主なクレート: `sqlx-postgres`、`rustls 0.23`、`ring 0.17`、`rustls-native-certs`、`schannel`、`hkdf` / `hmac` / `md-5` / `stringprep`（SCRAM 認証）、`whoami`、`zeroize` ほか。

**SQL Server（`tiberius`）の調査結果（第 2 段の材料）**: 最新版 0.12.3 は **2024-07-19 公開で以後更新なし**。`default-features = false` にしないと `native-tls` と `rustls` の両方を引き込む（TLS 二重化）。rustls 指定でも **rustls 0.21 に固定**され、sqlx-postgres の 0.23 と**メジャーが 2 つ違う 2 系列並存**になる。単独では 58 クレート・ビルド可。§6-2（v1 は PostgreSQL のみ、SQL Server は後回し）の判断を裏付ける結果で、採用するなら保守状況の再確認と rustls の版数一致が条件になる。

## 4. DB Source（#228）の設計

### 4.1 エンティティの配置（推奨: 案 A・既存 3 階層の流用）

| 案                                                               | 内容                                                                                                                                                                                                                             | 得るもの                                                                                                                                         | 失うもの / 代償                                                                                                                                                    |
| ---------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **A. 接続 → グループ → タグの既存 3 階層をそのまま使う**         | 接続: `protocol = "postgres"`（将来 `"mssql"`）に DB 名・ユーザー・パスワードを持たせる。グループ: `period_ms` に加えて `query_sql` を持たせ「1 グループ = 1 SELECT」。タグ: `tag_kind = "db"`、`address` に**結果列名**を入れる | 管理 UI（Drawer・ツリー）・CSV・config パッケージ・pending queue・監査・T21 MCP の 31 ツールが**ほぼ無改造で効く**（§3-9）。catalog に自然に載る | protocol の CHECK 拡張＝テーブル再構築（§3-1）。グループに列追加。`address` の意味が kind で変わる（`db` のときは識別子として検証）。CSV の列は増やさない（§3-13） |
| B. `db_connections` / `db_queries` / `db_columns` の新テーブル群 | DB 専用のスキーマを新設し、タグは `tag_kind = "db"` で `db_columns` を参照                                                                                                                                                       | DB の概念（接続プール・クエリ・列）を PLC の語彙に押し込めない                                                                                   | UI・CSV・config パッケージ・MCP・pending queue を**すべて二重化**する。T21 の 31 ツールに DB 版を足すことになる。実装量は A の 2〜3 倍                             |

**推奨は A。** 理由は §3-9 と §3-11 のとおり、構成操作の経路が 1 本に集約されているので、その経路に乗る形が最も実装量が少なく、運用面（稼働中変更のキュー化・監査・MCP）が初日から揃う。DB 固有の概念は「接続 = DB 接続（プール 1 つ）」「グループ = クエリ 1 本と周期」「タグ = 結果列」に素直に写像でき、無理がない。

スキーマ変更（案 A）:

- `plc_connections`: `protocol` CHECK に `postgres` を追加（テーブル再構築）。列追加 `database TEXT`、`username TEXT`、`password TEXT`（平文、§2.2）。`host` / `port` は流用。`unit_id` / `word_order` / `simulation` は DB では無視。
- `collection_groups`: 列追加 `query_sql TEXT`（`db` 接続配下のグループでは必須、PLC 配下では NULL）。`period_ms` は流用。CHECK の拡張（5 分・1 時間）は §6-9 の決定。
- `tags`: `tag_kind` に `db` を追加。`address` は結果列名（識別子の正規表現で検証、大文字小文字は DB 側の規則に委ねず**そのまま比較**）。`writable` は `db` では常に false（v1 は読み取り専用、§6-10）。`data_type` は数値系と bool のみ（§4.4）。
- 配置制約: `db` タグは `protocol = "postgres"` の接続配下にしか置けない。`plc` タグは DB 接続配下に置けない（`validate_tag_kind_placement` の拡張）。

### 4.2 実行モデル

- DB 接続 1 つにつき tokio task 1 本（演算タグの評価ループと同じ `runtime.rs` の spawn 位置、§3-7）。task は接続プール（sqlx `PgPool`、最大接続数は小さく固定、例 2）を持ち、配下の有効グループを各 `period_ms` で回す最小デッドライン方式（`banto-collect` の task と同じ考え方だが実装は共有しない）。
- **1 周期 = 1 グループ = 1 SELECT**。結果は**先頭 1 行**を採用する。0 行はグループ全タグ Bad、2 行以上は先頭行を採用し `warn` を 1 回だけ出す（§6-8 の決定）。
- 列 → タグの対応は**列名**で行う（位置ではない）。SELECT に無い列名を持つタグは Bad。
- SQL は**固定文・パラメータ無し**を v1 とする。bind parameter を使う「動的値」は要件が出てから（例: `WHERE machine_id = ?` の値をタグや設定から供給する）。
- 文の検証はベストエフォート: 先頭が `SELECT` / `WITH`、単文（`;` を含まない）のみ受理。**本当の防御は DB 側の read-only ユーザー**とし、UI と docs に明記する。
- タイムアウト: `statement_timeout` 相当をクエリ周期未満に固定（例 `min(period_ms * 0.8, 30s)`）。1 本の遅いクエリが接続全体の周期を崩さないよう、グループごとに独立して待つ。**2026-10-21 追記**: 周期ごとの上限はクライアント側（`tokio::time::timeout`）で持ち、それとは別に接続ごとにサーバー側の `statement_timeout` を上の式の頭打ちと同じ **30 秒**に固定する（`banto_db_source::pg_connect_options` が起動パケットで渡す。時間切れ・停止で future を捨てたあとも DB 側で走り続ける文の上限。`describe` とロック待ちにも効くので `lock_timeout` は設けない）。理由とトレードオフは [banto-hub-ingest-design.md](banto-hub-ingest-design.md) §10.3 の実装の注 (12)。
- 再接続: 接続失敗・クエリのトランスポートエラーは指数バックオフ（1s → 30s 上限、`banto-broker` の `backoff_delay` と同じ定数）で再試行し、その間は配下の全タグを Bad にする。DB 停止で Hub 本体を止めない（受け入れ条件）。

### 4.3 Quality の変換

`ServerTagStore` には stale 導出が無い（§3-6）ため、Source が書く。

| 事象                       | 値       | quality | 備考                                                |
| -------------------------- | -------- | ------- | --------------------------------------------------- |
| 正常に列が取れた           | 変換値   | Good    | `ptime_ms` はクエリ完了時刻                         |
| 列が NULL                  | None     | Bad     | タグ単位                                            |
| 列が無い / 型変換不能      | None     | Bad     | タグ単位（起動時と設定変更時に `warn`）             |
| 0 行                       | None     | Bad     | グループ単位                                        |
| クエリエラー・タイムアウト | 直前値   | Stale   | グループ単位。2 周期連続で失敗したら Bad に落とす   |
| 接続断（バックオフ中）     | None     | Bad     | 接続単位                                            |
| グループ / 接続が無効      | 既存規則 | Bad     | `effective_sample` の `!enabled` 規則がそのまま効く |

「Stale → 2 周期で Bad」は収集キャッシュの `STALE_PERIOD_FACTOR = 2.5` に合わせた運用感（1 回の失敗で値を捨てない）。

### 4.4 値の型（v1 は数値・bool のみ）

`ServerTagStore` が `Option<f64>` である（§3-5）ため、v1 で受ける列型は **整数・浮動小数・numeric/decimal（f64 へ変換）・bool（0/1）・timestamp（epoch ms）**とする。`text` 列は**v1 非対応**とし、`data_type = 'string'` の `db` タグは登録時に拒否する。

2026-11-03 オーナー決定（#1011）: `postgres` 接続配下の `db` タグで `data_type = 'f64'` を画面から選べるようにする。DB Source の数値は `f64` に変換して保持しているため。`i64`・`u64` は大きな整数の精度を別途決めるまで画面の候補には出さない。変更前の Hub API では両型を登録できたため、CSV/API 経由の登録・更新互換性は保つ（2^53 超の整数は精度が落ちる）。Modbus の 4 ワード・ワード順の表示はこのタグには適用しない。

文字列（品名・ロット番号）は Source の実需として大きいので第 2 段で扱う。候補は 2 つ: (a) `ServerTagStore` の値を T20 で見送った「数値または文字列」の enum へ広げる（影響は WS / MQTT / gRPC の DTO まで及ぶ）、(b) T20 の read-on-demand と同型で「`db` タグの文字列は on-demand に SELECT を再実行して返す」。**どちらを採るかは要件が出てから決める（§6-5）。**

### 4.5 稼働中の設定変更・監査・MCP

案 A なら既存経路（§3-9）に自動で乗る。稼働中は pending queue にキューされ、apply 時に `commit_catalog_and_notify` が走る。Source の task は `commit_catalog` の完了を受けて配下のグループ集合を再読込する（演算タグの `ComputedEngine::commit` と同じタイミング）。監査は既存の構成監査（T21 §3.3）がそのまま記録し、**SQL 文の変更も監査行に残る**。MCP は `create_connection` 等が `protocol` と追加項目を受けるだけの拡張で済む。

### 4.6 接続テスト

**2026-11-02 オーナー決定（#1010、案 B）**: PostgreSQL の新規作成ウィザードでも、保存前に現在の入力で接続テストできるようにする。テストのための自動保存は行わない。

- 保存前: 既存の `POST /api/plc-connections/test` に `protocol: "postgres"` と `settings`（`host` / `port` / `database` / `username` / 任意の `password`）を送る。保存時と同じ型・必須・範囲の検証を通し、`SELECT version()` を 1 回実行する。接続・問い合わせ・切断を合わせて 5 秒が上限。接続行・秘密値・未適用キューを書かず、設定変更の監査も起こさない（認可の拒否の記録は従来どおり）。応答は汎用の `{ok, elapsedMs, error}` のまま。ウィザードは成功・失敗を表示し、「戻る」で結果を消してから入力を変えられる。試験中は戻る・作成・閉じるを止める。
- 保存済み: `POST /api/plc-connections/{id}/test` は従来どおり、保存した行と封印済みのパスワードを読み、同じ 5 秒の `SELECT version()` を実行する。成功時は `serverVersion` を返す。編集 Drawer は引き続きこの口を使い、パスワードを画面へ戻さない。
- PostgreSQL の汎用の口は `connectionId` を保存済み接続の参照には使わず、保存済みの行・秘密値を読まない。`connectionId` を指定した場合だけ `password` の明示文字列が必須で、省略・`null` は接続前に拒否する。`connectionId` 無しの省略・`null` と、明示した空文字列はパスワード無しで試す。渡した値は保存しない。保存済みのパスワードを使う場合は専用の `POST /api/plc-connections/{id}/test` を使う。新規作成ウィザードは `connectionId` を送らない。
- 保存済みのパスワードがある PostgreSQL 接続で、ホスト・ポート・DB 名・ユーザー名のいずれかを変える場合は、更新時にパスワードを入力するか明示的に消去する。REST・MCP の即時更新と、未適用キューへの投入時・適用時に同じ規則を使う。保存済み接続のテストでは、サーバーのバージョン文字列にパスワードが含まれる場合、応答の `serverVersion` を省略する。
- 認可は既存の editor 以上・CSRF ヘッダ必須のまま。エラーは接続文字列を返さず、渡したパスワードが相手のエラーに含まれても伏せる。列名・型の候補取得は、この疎通確認とは別のグループの describe 操作が担当する。

### 4.7 API 面での見え方

REST / WS / MQTT / gRPC からは PLC タグと区別しない（受け入れ条件「Source 差異を外部 API に漏らさない」）。`value_source` の表示ラベル（`real` / `simulation` / `internal`）に `db` を足すかは §6-11。

### 4.8 収集 Running との連動と task の監督（2026-09-06 オーナー決定、S2b）

S2 の初版（PR #301）は演算タグと同じく **Hub 起動中は常時ポーリング**し、収集の「開始 / 停止」とは連動していなかった。運用者の期待は「収集停止 = 外部通信をすべて止める」であるため、次を決定した。

- **DB Source は収集が Running のときだけ動く。** 「収集開始」で PLC 収集と DB Source の task が起動し、「収集停止」で両方止まる。停止中は DB へ接続せず、`db` タグは Bad（`effective_sample` の既存規則で表示）。
- **片方が落ちても Running 状態は変わらない。** PLC 接続は broker の世代管理で、DB 接続は接続ごとの task が独立に再接続（1s → 30s バックオフ）する。DB 停止で PLC 収集は影響を受けず、DB 復帰で自動的に Good へ戻る。再開のために両方を止めて起動し直す必要はない。人が関わるのは設定変更が要る場合（パスワード変更など）だけで、稼働中なら pending queue → apply でその接続の task だけが再起動する。
- **task の異常終了は supervisor が再生成する。** S2 初版では DB task が panic するとその接続は次の設定変更まで停止したままになる。PLC 側の broker と同様に、`JoinHandle` の異常終了（panic）を検知してバックオフ付きで再 spawn し、状態 API に `restarts` 回数と最後の理由を出す。abort による正常停止（停止・plan 差し替え）は再生成しない。

## 5. DB Sink（#229）の設計（2026-09-06 決定: サイドカー方式）

### 5.1 位置づけとプロセス配置

- **Hub とは別プロセスのサイドカー** `banto-hub-sink`（仮称。`apps/banto-hub-sink`、UI を持たない Rust バイナリ。Windows サービスとして Hub と同じ MSI で登録し、Hub の後に起動する）。
- 原則は「**タグ空間を定義する側は Hub の中、消費するだけの側は外**」。Source は演算タグと同じくタグ値を定義するので Hub 内（§4）、Sink は消費者なので外。機能ごとの全面分割は SCM 登録・UAC・設定同期・版数ズレ・ログ場所の運用コストを機能数倍にするので採らない（2026-09-06 オーナー議論）。
- Hub からの値の取得は **banto-tagclient SDK**（REST snapshot + WS `on_change` 購読、再接続バックオフ込み）。SDK の最初の本番利用者になり、#123 で「利用アプリが出た時点で」と保留した組み込み確認を兼ねる。#682 の追従後は、購読可能な外部名をすべて SDK に渡し、同一世代の snapshot から解決済みの値と未解決名を読む。一部未解決なら残りのタグを記録し、全件未解決の `Unbound` では新しい行を作らず、Hub の構成変更を待つ。設定で要求するタグ集合が変わったときは購読ハンドルを入れ替える。
- **サイドカーは状態を持たない**。起動時に Hub から設定を取得 → 購読 → INSERT の繰り返しで、落ちれば SCM が再起動して設定を取り直す。Hub が未起動なら SDK のバックオフで待つ。
- MQTT / gRPC は当面 Hub 内のまま。72 h soak（#210）の結果で必要なら同じ型（設定は Hub、エンジンは外）で外へ出す。

### 5.2 エンティティと Hub 側 API（設定・監視は Hub が持つ）

DB 接続は **#228 と同じ `plc_connections`（`protocol = "postgres"`）を共有**する（接続の登録・接続テスト・資格情報の扱いが 1 つで済む）。Sink 固有に `logger_groups` を Hub の SQLite に新設する。

| 列                  | 内容                                                                       |
| ------------------- | -------------------------------------------------------------------------- |
| `name`              | 一意                                                                       |
| `db_connection_id`  | `plc_connections.id`（`protocol = "postgres"` のみ許可）                   |
| `mode`              | `interval` / `on_change`（MQTT と同じ語彙）                                |
| `interval_ms`       | `interval` の周期。`on_change` では最短発行間隔（スロットル）              |
| `table_name`        | 保存先テーブル（識別子として厳格検証。スキーマ修飾 `schema.table` を許可） |
| `store_bad`         | Bad / Stale の行も保存するか（既定 false = Good のみ）                     |
| `enabled`           |                                                                            |
| `logger_group_tags` | 別テーブル。`logger_group_id` × `tag_id`（タグの削除で行も消える）         |

タグ選択は「グループ単位」だけを v1 とし、「接続配下のすべて」「名前のワイルドカード」は入れない（購読は `external_name` で行い、rename すると新しい名前が設定に載るまで unresolved になる。2026-09-30 オーナー決定、[scada-design.md](../scada/scada-design.md) §9.6）。

Hub 側に足す API（`admin` スコープ、T21 §3.1。**サイドカー用 API キーには `admin` に加えて `read` スコープも必要**: `admin` は `api_keys.rs` で読み取りと直交しており、admin だけのキーは `/api/v1/*` の購読で 403 になる。S5 実装時に判明、2026-09-06）:

- `GET /api/sink/config`: 有効な `logger_groups`・対象タグの `external_name` と安定 ID（購読は `external_name` で行い、安定 ID は DB 行用。2026-09-30）・DB 接続情報（**パスワードを含む**）を返す。サイドカー専用に発行した admin キーで呼ぶ。パスワードが平文で HTTP を流れるため、**サイドカーは Hub と同一マシンでループバック接続する運用を前提**とし、docs と UI に明記する（§2.2 の閉域 LAN 前提の延長）。
- `PUT /api/sink/status`: サイドカーが 5 秒ごとに `state` / `queued` / `dropped` / `last_flush_at` / `last_error` をグループ単位で push する。Hub はメモリに保持し、`GET /api/status` の sink 節と状態画面に出す。15 秒以上 push が無ければ `unknown`（サービス停止の疑い）と表示する。
- `logger_groups` の CRUD は既存の REST / MCP の型（`*_tx` → commit → SSE `ResourceChanged`）に載せる。**pending queue には載せない**（§6-13）。サイドカーは SSE か定期ポーリングで変更を検知して設定を取り直す。

### 5.3 保存スキーマ（v1 は long 固定、DDL は発行しない）

```text
ts (timestamptz) | tag_id (bigint) | external_name (text) | value (double precision) | quality (text)
```

- **long / narrow を v1 とする。** タグ追加でスキーマが変わらない・グループ間でテーブルを共有できる・実装が 1 種類で済む。wide（列 = タグ）はグループごとの DDL 管理と rename 追従が要るので第 2 段（§6-6）。
- **CREATE TABLE は発行しない。** テーブルは利用者（DBA）が用意し、サイドカーは起動時と設定変更時に `SELECT ... LIMIT 0` で列の存在と型を検査して、合わなければそのグループを `error` にして止める（他グループには影響しない）。DB ユーザーには保存先のテーブルへの **INSERT と SELECT** が要る（検査の `SELECT ... LIMIT 0` に SELECT が要る。2026-10-17 訂正、#616。以前は「INSERT 権限だけで済む」と書いていたが、INSERT だけでは検査が「アクセスが拒否されました」で通らず行が書かれない）。Hub の UI には推奨 DDL を**表示**する（§6-7）。
- `external_name` を毎行に持たせるのは、DB 側だけで人が読めるようにするため。rename 後の行は新しい名前になる（履歴の名前は書き換えない）。

### 5.4 バッチとバックプレッシャ

- グループごとに **bounded queue**（既定 10,000 行、設定可）を持ち、`flush_interval_ms`（既定 1,000）または `batch_size`（既定 500）で 1 回の multi-row INSERT にまとめる。
- DB 停止・INSERT 失敗は指数バックオフ（Source と同じ定数）。**キューが満杯なら最も古い行を捨てて `dropped` を増やす**（メモリを無制限に使わない。§6-8）。ディスクスプールは将来。
- 1 回の INSERT はトランザクション 1 つ。成功応答を確認したバッチの行だけをキューから外す。失敗・タイムアウト・結果不明の行は再送する（at-least-once）。COMMIT が成功して応答だけ失われると重複し得る。interval 記録は同じ `ptime` を持ち得るため、単純な `(ts, tag_id)` の一意制約は勧めない。この段階で UPDATE・UPSERT・重複消去 DELETE・一意制約は追加しない。
- テーブル検査 1 回とバッチ 1 回（プール取得→BEGIN→INSERT→COMMIT）を、それぞれクライアント側で最大 30 秒に制限する。プール取得の既存 5 秒は維持する。Sink の PostgreSQL 接続には起動パケットの `options` で `statement_timeout=30000ms` を課す（Source と同じ方式）。DB 全体・他アプリの設定は変えない。プーラーが `options` を捨てる場合はサーバー側の制限が届かないため、接続先で `SHOW statement_timeout` を確認する。
- クライアント側の期限切れでは接続をプールから切り離して破棄し、そのグループを `error` として既存の再検査間隔で試す。ほかのグループは同じ周回で続ける。接続障害は従来どおり接続単位のバックオフにする。期限切れや停止時の中断は COMMIT の成否を証明しない。
- キューが膨らんでもサイドカーのプロセス内で閉じ、Hub の収集・購読配信には波及しない（これがサイドカー方式の目的）。

### 5.5 可観測性と統合監視

- **状態画面**（T19 の `GET /api/status`）に sink 節を足し、§5.2 の push 内容を表示する。
- **デスクトップシェル（T16）に「サービス」一覧を足す**。Hub と sink の SCM 状態（running / stopped）と起動停止をトレイから扱えるようにする。SCM の状態照会・起動停止は T17 の実装を流用する。新しい監視アプリは作らない。
- 行単位の INSERT は監査しない（§6-12）。`logger_groups` の設定変更は既存の構成監査に載る。
- ログは `warn` を初回とバックオフ段階の変化時のみ（MQTT と同じ抑制）。

### 5.6 ライフサイクル

- DB 操作の 30 秒制限は運転中の上限で、停止予算を延長しない。通常停止は既存の drain 最大 5 秒と flusher ごとの join/close 最大 2 秒を維持し、OS PRESHUTDOWN は全体 27 秒で頭打ちにする。drain 中に再検査待ちでキューが減らない場合は短く待機して停止通知を受け付け、成功したバッチは待機せず続けて送る。停止で打ち切った COMMIT も結果不明として扱い、二重書き込みが起きないとは断言しない。
- サービス起動順は Hub → sink。sink は Hub 未起動なら SDK のバックオフで待ち、Hub の再起動（`config_changed` / 切断）にも SDK の再解決・再購読で追従する。
- 停止時は残キューを最大 5 秒だけ flush して諦める（残りは `dropped` に計上して `warn`）。通常の停止（Ctrl-C と SCM の STOP）はこの上限のままで、全体の打ち切りはしない。2026-11-03 オーナー決定（#1013）: 通常停止でも未送信行数を毎回記録する。0 行なら「停止時に送信できなかった行: 0」、残りがあれば従来の warn に件数を出す。件数は停止時に送信確認が取れずキューに残った行で、DB 側の COMMIT の成否までは示さない。OS のシャットダウン（#589、2026-10-14）ではサービスが PRESHUTDOWN を受け、待ち時間 30 秒のうち作業に使うのは 27 秒まで。flush・flusher ごとの停止（最大 2 秒）・最後の状態 push（最大 5 秒）をその残り時間で頭打ちにし、完了と打ち切りを終了前のログで区別する。書けなかった行は従来どおり `dropped` と warn。Hub の収集停止は同じ待ち時間の中で打ち切らない（超えたら警告だけ）。コンソール起動は OS のシャットダウン通知を受けない。2026-10-15: 運転中の設定取得・状態 push・catalog 取得も停止合図で打ち切る（応答しない Hub に捕まって 27 秒の作業予算を超えない。catalog の HTTP には Sink が opt-in で付ける 10 秒の上限もある。SDK の既定には上限を入れない - 外側に自分の期限を持つ ChronoGazer の契約を変えないため）。flusher 停止の期限にはプールを閉じる時間も含め、DB が応答しなくても送れなかった行をログに残して「停止しました」まで進む。実機の確認は [external-db-test-2026-09.md](../testing/external-db-test-2026-09.md) の B-14・B-15 と [banto-hub-operations.md](banto-hub-operations.md) §11。
- **設定変更とキュー（2026-11-02 オーナー決定、S7 の S-4 で「設定が変わったため、未送信の 5 行を破棄しました」が出た件）**: 変わったグループの未送信の行は捨てない。(1) **書き先が同じなら引き継ぐ**: 新しい設定に同じ id のグループがあり、`db_connection_id` と `table_name` が同じで、その接続の flusher が止められず（接続の設定が変わっていない）、新しい世代を作れる（タグが 1 つ以上ある等）なら、新しい世代は旧世代の**キューそのもの**（`Arc<Mutex<RowQueue>>`）を共有する。行を写すのではなく同じキューを指すので、flusher が旧世代で INSERT 中でも commit は行の ID で同じキューに効き、同じ行を二重に送らない。`dropped` もそのまま続く。待たない（DB が落ちていても失わない）。消えたタグの行が残っていてもその時点で対象だった値なので書く。rename などで作り直すときも同じ。(2) **書き先が変わるときは上限つきで flush する**: グループの削除・テーブルの変更・接続の変更や削除・新しい世代を作れない（タグ 0 件など）ときは、プロデューサを止めた後、古い接続の flusher が生きている間に `shutdown_flush_secs`（既定 5 秒）を**全グループ合計の上限**として `queued` が 0 になるのを待つ。`running` でない（backoff・error）か flusher が無いグループは待たない（DB 停止中に 5 秒止めない）。残った行だけを `dropped` に計上して warn する。この待ちは設定取得のループを止めるが、プロデューサ・flusher・購読は別タスクで動き続け、状態 push は最大でその上限ぶん遅れるだけ（Hub の 15 秒の `unknown` 判定には届かない）。通常の停止（`shutdown`）と購読の扱いは変えない。実装は `apps/banto-hub-sink/src/run.rs` の `queue_carries_over`・`apply_plan`、`group.rs` の `QueueOrigin`。
- 設定は `banto-hub-sink.toml`（Hub の URL と `admin` + `read` の API キー）。**置き場は `%ProgramData%\BantoHub\sink\banto-hub-sink.toml` だけ**（#630、2026-10-17 オーナー決定。SYSTEM・Administrators だけの保護された置き場で、`banto-hub-elev prepare-sink-config` が整える。置き場とファイルが保護されていなければ起動せず、旧い置き場（ルート直下・exe の隣）にファイルがあっても起動しない。LocalSystem のサービスは環境変数 `BANTO_HUB_SINK_CONFIG` を見ず、コンソールの `run` だけが見て同じ確かめをかける。当初の「exe 隣、hanger-finder と同じ置き方」は I2 で ProgramData 直下へ、#630 でこの形へ変えた - 運用は docs/hub/banto-hub-operations.md §12）。任意項目と既定値（S5 実装、2026-09-06）: `config_refresh_secs` 30（5〜3600）、`status_push_secs` 5（1〜**14**。Hub 側の 15 秒 `unknown` 判定より必ず短くする）、`queue_max_rows` 10,000、`flush_interval_ms` 1,000、`batch_size` 500、`shutdown_flush_secs` 5。未知のキーは拒否。それ以外の設定はすべて Hub 側。
- **#630 の実機確認（2026-10-18、Windows 11 26300、main=f6f0758d のリリースビルドの sink と elev、オーナーの管理者 pwsh）**: 手順 1〜7（3b を含む 8 段。番号は確かめのスクリプトの見出し）すべて期待どおり。(1) ルート直下に旧い toml があると、sink は案内（移し方・キーの失効と再発行・旧いファイルを消す）を出して起動せず（サービスの終了コード 2）、`prepare-sink-config` は置き場を作って警告を出し、旧いファイルには触らない。作った `sink\` は `O:BA` `D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`、`.example` も SYSTEM・Administrators だけ。(2) toml が無いと案内を出して起動しない。(3) 管理者が置き場の中で `.example` をコピーした toml（継承で SYSTEM・Administrators だけ、所有者 Administrators）で起動する。(3b) メモ帳で編集した形（所有者が個人のアカウント）は「保護されていません」で、中身を読まずに断り、`prepare-sink-config` が所有者と ACL を整え直すと起動する。(4) 一般の利用者は `sink\` の toml を読めず（アクセス拒否）、`dir` は「ファイルが見つかりません」（列挙できない）、書き込みも拒否される。コンソールの `run` は「置き場を開けませんでした（アクセスが拒否されました）」で止まる。(5) toml を書き込みで開いたままだと、`prepare-sink-config`（終了コード 1）も sink も「別のプロセスで書き込みに開かれています」で止まる。(6) `prepare-sink-config` を 2 回続けても終了コード 0、`.example` は差し替わる。(7) 一般の利用者が先に `sink\` を作り toml を置いていると、`prepare-sink-config` は所有者を理由に何も変えずに止まり（終了コード 1、ACL もそのまま）、消してから実行し直すと作り直す。インストーラから通す確かめ（上書きインストールでの `prepare-sink-config`）は B3-4 のインストーラの実機確認で行う。
- **既知の制限（v1、2026-09-06）**: タグを rename すると、サイドカーが次に設定を取り直すまで（最大 `config_refresh_secs`）その タグの行が欠ける。購読の鍵が `external_name` だからで（2026-09-30 オーナー決定、[scada-design.md](../scada/scada-design.md) §9.6。旧名は catalog に無くなり unresolved、次の設定取得で新しい名前が来ると購読が張り直されて復帰する。タグの rename は破壊的変更、tag-server-design.md §4.1）、削除→同名再作成は名前が同じなので SDK が自動で解決する。**2026-09-30（PR #473 レビュー対応）**: SDK は 1 件でも unresolved があると世代全体を落とすため、Sink は catalog を引いて解決できる名前だけで購読する（ChronoGazer の `plan_bindings` と同じ）。rename されたタグ以外の記録は続き、unresolved の名前は周期的（既定 30 秒）に catalog を引き直して同名再作成・新名で復帰する。上の「その タグの行が欠ける」は rename されたタグ自身に限る。
- 実装は `apps/banto-hub-sink`（lib + bin、release 約 6.2 MiB、新規依存なし）。Windows サービス名 `BantoHubSink`（`install` / `uninstall` / `run-service` は banto-hub と同型）。

## 6. オーナー決定項目（2026-09-06 決定済み）

2026-09-06 に本節の 1〜13 は推奨どおり、14〜15 は同日のオーナー議論（サービス分割と統合監視）を受けて、16〜17 は S2 初版のレビュー議論（収集停止と片系障害の挙動）を受けて決定した。

| #   | 項目                                                     | 決定（2026-09-06）                                                                                       | 影響                                                            |
| --- | -------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------- |
| 1   | #229 が 2026-08-04「ロガー作らない」決定を覆すか（§2.1） | §2.1 の線引き（外部 DB への出口のみ、Hub は履歴を持たず読み返さない）で**覆す**                          | tag-server-design.md §2 に追記済み                              |
| 2   | v1 で対応する DB                                         | **PostgreSQL のみ**。SQL Server は `tiberius` の依存・保守状況を S0 で実測してから第 2 段                | MySQL / SQLite は需要待ち                                       |
| 3   | 資格情報の保管（§2.2）                                   | **MQTT と同じ v1 平文**。暗号化・keyring は別 issue                                                      | config パッケージの除外リストに追加                             |
| 4   | Source のエンティティ配置（§4.1）                        | **案 A**（既存 3 階層の流用）                                                                            | protocol CHECK の再構築マイグレーション 1 本                    |
| 5   | 文字列列の扱い（§4.4）                                   | **v1 は数値・bool・timestamp のみ**。文字列は要件が出た時点で (a)/(b) を選ぶ                             | `string` の `db` タグは登録拒否                                 |
| 6   | Sink の保存スキーマ（§5.3）                              | **long 固定**。wide は第 2 段                                                                            |                                                                 |
| 7   | Sink の DDL                                              | **発行しない**（起動時検査＋推奨 DDL の表示のみ）                                                        | DB ユーザーは INSERT と SELECT（検査用）が要る（#616 で訂正）   |
| 8   | キュー溢れ・複数行結果の扱い（§4.2 / §5.4）              | Source: 先頭行採用＋warn 1 回。Sink: **最古を捨てて `dropped` 計上**                                     |                                                                 |
| 9   | グループ周期の上限（§3-8）                               | v1 は既存集合（最大 60 s）のまま。5 分・1 時間は要望が出たら CHECK を拡張                                | 拡張はテーブル再構築                                            |
| 10  | Source タグの書き込み（UPDATE）                          | **v1 は読み取り専用**                                                                                    | `db` タグは `writable = false` 固定                             |
| 11  | `value_source` ラベルに `db` を足すか                    | **足す**                                                                                                 | SDK は未知ラベルを `Unknown(raw)` で保持するので互換            |
| 12  | Sink の INSERT 監査                                      | **v1 は入れない**（状態 push の `dropped` / `last_error` で足りる）                                      |                                                                 |
| 13  | Sink 設定変更の pending queue                            | **載せない**（収集に影響しないため即時適用）                                                             |                                                                 |
| 14  | Sink のプロセス配置（§5.1）                              | **別プロセスのサイドカー**。設定・UI・監視は Hub、エンジンは `banto-hub-sink`。MQTT / gRPC は当面 Hub 内 | SDK の本番利用。MSI に 2 つ目のサービス                         |
| 15  | サイドカーへの設定配布と監視（§5.2）                     | **admin スコープの専用 API キー + ループバック**で `GET /api/sink/config` / `PUT /api/sink/status`       | パスワードが平文で流れるためループバック運用を docs / UI に明記 |
| 16  | DB Source と収集 Running の連動（§4.8）                  | **連動する**。収集開始で起動・停止で停止。停止中は DB へ接続せず `db` タグは Bad                         | S2b で実装。片系障害では Running は変わらず自動復帰             |
| 17  | DB task の異常終了（§4.8）                               | **supervisor でバックオフ付き再生成**。状態 API に `restarts` と最後の理由を出す                         | S2b で実装。abort による正常停止は再生成しない                  |

## 7. スライス構成

| slice | 内容                                                                                                                                                                       | 完了条件                                                                                                       |
| ----- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| S0    | 依存の実測: sqlx `postgres` + TLS feature の依存増分・license（cargo-deny）・配布バイナリ増分。`tiberius` の同上（第 2 段の判断材料）                                      | 実測値を本書 §3 末尾に追記。cargo-deny 緑                                                                      |
| S1    | DB 接続エンティティ（Hub）: protocol `postgres` のマイグレーション（再構築）、`PlcConnection` の追加項目、接続テスト API、config パッケージ往復と除外、MCP の受け口        | 既存 PLC 接続の CRUD・CSV・E2E に回帰なし。接続テストが `SELECT 1` と列一覧を返す（完了 #299/#300）            |
| S2    | Source 本体（Hub）: `query_sql` 列、`db` tag_kind と配置制約、ポーリング task、Quality 変換、バックオフ、`commit_catalog` 連動                                             | ローカル PostgreSQL（Docker）に対する統合テスト: 正常・NULL・0 行・クエリエラー・接続断からの復帰（完了 #301） |
| S2b   | 収集 Running との連動と task supervisor（§4.8、2026-09-06 決定）: 収集開始/停止で DB task を起動/停止、panic 時のバックオフ付き再 spawn、状態 API の `restarts`            | 統合テスト: 停止中は接続しない・開始で復帰・task panic 注入で再生成される（完了 #303）                         |
| S3    | **完了（#310）** Source の UI / CSV / MCP: Drawer の DB フィールド、列名候補の提示、`db` タグの登録 UI、E2E                                                                | 手動 smoke 手順を docs に追加                                                                                  |
| S4    | **完了（#305）** Sink の Hub 側: `logger_groups` テーブルと CRUD（REST / MCP）、`GET /api/sink/config`、`PUT /api/sink/status`、状態 API の sink 節、config パッケージ往復 | （実装中）                                                                                                     |
| S5    | **完了（#306）** サイドカー本体 `apps/banto-hub-sink`: SDK 購読、long INSERT、bounded queue、バックオフ、テーブル検査、status push、exe 隣 toml、SCM サービス化と MSI 登録 | 統合テスト: interval / on_change・DB 停止中のキュー上限・復帰後の flush・停止時の flush・Hub 再起動への追従    |
| S6    | **完了（#313）** UI: logger group 画面、推奨 DDL 表示、状態画面の sink 節、デスクトップシェルのサービス一覧（Hub / sink の SCM 状態と起動停止）                            | E2E と Windows 実機での手動確認                                                                                |
| S7    | 実 DB 検証: 顧客相当の PostgreSQL（別マシン・LAN 越し）で Source / Sink を 24 h 連続動作。切断・再接続・DB 再起動・sink 単独の停止と再起動                                 | 実施結果整理済み（2026-11-05）。初回は実機記録 §2（R-1〜R-6）、再確認の範囲と留保は R-7〜R-9。D-6 は対象外     |

S0 / S1 / S4 は実機不要。S2 / S5 の統合テストは CI で PostgreSQL のサービスコンテナを使う（GitHub Actions の `services:`）。S6 のシェル部分は Windows 実機が要る。着手順は S0 → S1 → S2 → S2b → S4 → S5 → S3 → S6 → S7（Source の UI より先に Sink の骨格を通し、SDK の本番利用を早く始める）。

## 8. 更新対象ドキュメント

- [tag-server-design.md](tag-server-design.md) §2 非スコープ（§6-1 の決定、**2026-09-06 追記済み**）、§4.1 タグ種別の表に `db` を追加、§5 外部 IF に Sink を追加（S2 / S4 の PR で）
- [README.md](../README.md) の文書一覧に本書を追加（本 PR で実施）
- [banto-hub-remaining-plan.md](banto-hub-remaining-plan.md) の進捗追記
- [banto-hub-mcp-reference.md](banto-hub-mcp-reference.md) / [banto-hub-t21-design.md](banto-hub-t21-design.md)（MCP ツールの追加時）
- [banto-tagclient-design.md](../crates/banto-tagclient-design.md)（`value_source` に `db` を足す場合の互換性の注記）

## 9. 対応 DB を増やすときの構成の選択肢（2026-10-19 検討。案 A を §9.5 で採用）

PostgreSQL 以外（SQL Server・Oracle・MySQL 等）に広げるとき、Hub 本体への埋め込みを増やさずに済む方法の検討。**案 A は §9.5 で採用を決定**（2026-10-19 オーナー決定）。案 B（ODBC をブリッジ側で使うか）と §9.4 のサイドカーの置き場所は未決定。

### 9.1 今の状況

- **Sink（タグ → 外部 DB）は既に埋め込みではない**: サイドカー `banto-hub-sink` が `banto-tagclient` で Hub を購読して書く（§5）。対応 DB を増やしても Hub 本体には手が入らない。
- **Source（外部 DB → タグ）は Hub に埋め込み**: `db_source`（sqlx の postgres）。増やすたびに Hub のリリースが要る。
- SQL Server は sqlx にドライバが無く、`tiberius` は保守状況に難がある（§3.1）。

### 9.2 選択肢

| 案                                                        | 内容                                                                                                                                                                                                                                                                                   | 利点                                                                                                                   | 注意点                                                                                                                                                                                                                                                                                                                    |
| --------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **A. 汎用の値の取り込み口 + Source もサイドカー（推奨）** | Hub に「外部のプログラムがタグへ値を送り込む」接続種別と API を 1 つだけ足す（API キーの専用スコープ、接続ごとに束縛）。DB からの読み取りは Sink と同じくサイドカーが担う。取り込みの意味は #383 の `hub` 接続（`ExternalSource`）と同じ「受けた最新値を保持し、収集の周期で記録する」 | Hub の変更は 1 回だけで、以後 DB を増やすのはサイドカー側。DB 以外（CSV・クラウド・MES・スクリプト）にも同じ口が使える | タグ空間への新しい書き込み経路なので、専用スコープ・接続への束縛・監査が必須。サイドカーが止まったら Hub が一定時間後に Bad にする。v1 は読み取り専用（Hub から DB へは書かない）で足りる                                                                                                                                 |
| **B. ODBC**                                               | `odbc-api` 等で ODBC を 1 つ実装し、Windows に ODBC ドライバが入っている DB にまとめて対応する                                                                                                                                                                                         | 1 つの実装で SQL Server・Oracle・MySQL 等に対応でき、`tiberius` の保守状況の問題を避けられる                           | 現場ごとに ODBC ドライバのインストールが要る（32bit / 64bit の取り違えに注意）。ODBC ドライバはベンダーのネイティブコードなので、**LocalSystem の Hub の中で動かすと落ちたときに Hub ごと落ちる** → 動かすなら A のサイドカー側。Sink の一括 INSERT は方言の吸収が要る（Source は利用者が書く SELECT なので影響は小さい） |
| C. WASM プラグイン                                        | -                                                                                                                                                                                                                                                                                      | -                                                                                                                      | **不向き**。DB はドライバ・TLS・認証・セッションの状態を持ち、OPC UA クライアントと同じく WASM の対象外（[banto-hub-driver-plugin-design.md](driver/banto-hub-driver-plugin-design.md) §6.1、§12 の「セッション型」）                                                                                                     |

### 9.3 組み合わせた形（案 A + B）

```
外部 DB ──(ネイティブ postgres / ODBC)── DB ブリッジ（サイドカー）
                                          │ 読み: 取り込み口へ送る（Source）
                                          │ 書き: tagclient で購読して保存（Sink）
                                          ▼
                                       banto-hub（DB のドライバを持たない）
```

- Hub 側の変更は、取り込み口を作る 1 回だけ。
- `banto-hub-sink` を Source と Sink の両方を担う「DB ブリッジ」に広げれば、プロセスも 1 つで済む。
- 主力の PostgreSQL はネイティブのまま残し、それ以外を ODBC でまとめて受ける。
- 今 Hub の中にある PostgreSQL の Source は、そのまま残しても、後でサイドカーへ移してもよい（併用してから判断する考え方は banto-hub-driver-plugin-design.md §2.1 と同じ）。
- 取り込み口は、banto-hub-driver-plugin-design.md §12 の構成案では「外部から値を受け取るセッション型ドライバ」の 1 つとして収まる。

### 9.4 サイドカーを別リポジトリに分けるか（2026-10-19 の CI 実測）

分けても CI はほとんど短くならない。同日の cargo timings（main への push のフル CI 3 回）で、CI の長さを決める Windows の `rust` ジョブ（17〜25 分）の大半は nextest の実行で、`banto-hub-sink` 自体のビルドは CPU 時間で約 24 秒だった。sink のテストが重いのは、統合テスト（`tests/sidecar.rs`）が Hub をプロセス内に立てるための dev-dependency `banto-hub-core` による。分けると Hub の API（tagclient と取り込み口）を版付きの契約として扱う手間と、インストーラがサイドカーの成果物を取ってくる手間が増える。**サイドカーは本リポジトリに置いたまま**にするのが妥当と考える（本節の他と同じく未決定）。

### 9.5 案 A の採用と、破壊的変更を許す場合の形（2026-10-19 オーナー決定）

**決定**: 対応 DB を増やす構成は **案 A（汎用の値の取り込み口 + Source もサイドカー）を採用**する。形は [banto-hub-driver-plugin-design.md](driver/banto-hub-driver-plugin-design.md) §12（破壊的変更を許す構成）に収める前提で詰め、下の Q1〜Q4 はいずれも推奨案で決定した。着手時期は §12 と同じく未定。

**形**:

1. **取り込み口は「外部から値を受け取るセッション型ドライバ」`push` にする**。§12 の `DriverRegistry` に登録する 1 種類のドライバで、1 接続 = 送り手 1 つ（DB ブリッジの DB 接続 1 本など）。ChronoGazer の `hub` 接続（`banto-collect` の `ExternalSource`）も同じ種類で、違いは値を取りに行くか送り込まれるかだけ。
2. **値は収集（collector）を通す（Q1）**。今の `db_source` は収集を通らず `ServerTagStore` へ直接書き、停止時の Bad 化・監督（supervisor）を独自に持つ。`push` 接続は収集の外部ソースにし、Running / Stopped との連動・周期ごとの記録・品質の分類（`classify_external`）・接続 / 切断の事象（`LinkTracker`）を PLC と同じ扱いにする。
3. **タグは普通のドライバのタグにする**。`tag_kind="db"` は廃止。アドレスは送り手が決めるキー（文字列）。
4. **認証は接続に縛った専用の権限**: API キーの scope に `ingest:{接続}` を足し、そのキーはその接続のタグにしか値を送れない。PLC への書き込みではないので `write_path` の関門（`writable`・受付トグル等）は通さない。代わりに、接続単位の監査（接続・切断・認証失敗・未知のキーの拒否）と、1 回の量・頻度の上限を持つ。
5. **送り方**: ブリッジ向けに WebSocket の常時接続（つながっている間はリンク Live）、スクリプト等の簡単な送り手向けに REST の一括送信。中身は「キー・値・品質（Good / Stale / Bad）・任意で発生時刻」。v1 の値は数値と bool のみ。
6. **品質**: `classify_external` の分類をそのまま使う。WebSocket の切断から一定時間・REST の送り手の無通信が一定時間・収集の停止で Bad。
7. **DB の設定の正は Hub（Q2）**。今の Sink（`GET /api/sink/config`）と同じくブリッジが Hub から設定を取りに来る。ブリッジ固有の設定（接続先・SQL・列の対応）は `push` 接続の `settings`（JSON）の中のブリッジが定義する区画に置き、UI・監査・設定パッケージを Hub に一本化する。DB のパスワードは平文をやめて `banto-secret-store` に置く。
8. **書き込みの方向は v1 では持たない（Q4）**。`push` のタグへの書き込み（Hub → ブリッジ → DB）は作らない。

**壊れるものと移行（Q3: 併用してから消す）**:

- Hub から外すもの: `db_source` 一式、接続の種類 `postgres`、タグ種別 `db`、グループの `query_sql`。
- 既存の設定はマイグレーションで「`push` 接続 + タグ + ブリッジの設定」へ変換する。
- `banto-hub-sink` を Source と Sink の両方を担う **DB ブリッジ**に広げる。
- §12.3 と同じく、Hub 内の PostgreSQL Source とブリッジ版を**併用**し、ブリッジ版で使えると判断してから Hub 内の実装を消す。

**実装状況（R2a、2026-10-21）**: 詳細設計は [banto-hub-ingest-design.md](banto-hub-ingest-design.md)（R2a-1〜R2a-3、Q1〜Q20 は 2026-10-21 オーナー決定）。R2a は「足すだけ」の段で、上の「壊れるもの」（`db_source`・`postgres`・`db` タグ・`query_sql` を外す・マイグレーション）は R2b-8 で行う。**R2a の完了条件の突き合わせのテスト（ingest-design §10.4 の 11 場面）は R2a-3c で実装し、Hub 内の Source とブリッジが同じ値（`f64` のビット）・同じ品質を出すことを確かめた。実機の確かめ（[external-db-test-2026-09.md](../testing/external-db-test-2026-09.md) の B-16〜B-28）は S7 で実施済み。#682 追従後の再確認とクローズ可否は実機記録 R-7〜R-9。**

| 形   | 状況                                                                                                                                                                                                                                                                                                                                                              |
| ---- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1    | 接続の種類 `push` を足した（R2a-2a）。ただし R2a では Hub 側の `banto_collect::ExternalSource`（`IngestHub`）で、`DriverRegistry` への登録は R2b-1、セッション型にするかは R2b-3（ingest-design §0.1・§2、2026-10-21 オーナー決定）                                                                                                                               |
| 2    | 実装済み（R2a-1）。値は収集を通り、グループの周期ごとに記録される。収集の停止・開始と設定の変更は epoch で前の値を無効にする（ingest-design §4.5・§4.6）                                                                                                                                                                                                          |
| 3    | 実装済み（R2a-2a）。`push` のタグは普通の `plc` タグで、アドレスは送り手のキー。`tag_kind="db"` の廃止は R2b-8                                                                                                                                                                                                                                                    |
| 4    | 実装済み（R2a-2b・R2a-2c）。スコープは接続名ではなく**接続 id** の `ingest:#{id}`（Q9 = (b)）。接続ごとの監査（接続・切断・認証の失敗・未知のキー・上限の超過、間引きつき）と量・頻度の上限                                                                                                                                                                       |
| 5    | 実装済み。WebSocket `GET /api/v1/ingest/{id}/stream`（R2a-2d）と REST `POST /api/v1/ingest/{id}/values`（R2a-2c）。値は数値と bool                                                                                                                                                                                                                                |
| 6    | 実装済み（R2a-1c）。最後の通信から `stale_timeout_ms`（既定 10 秒）で Bad。WebSocket の切断ではすぐ Bad にしない                                                                                                                                                                                                                                                  |
| 7    | 設定の正は Hub（`GET /api/ingest/bridge-config`、R2a-3b）。ただし読み取り先は `push` の `settings` に写さず**既存の `postgres` 接続を id で参照**し、パスワードも今の列のまま（`banto-secret-store` と `settings` への写しは R2b-1・R2b-8。ingest-design §0.1）                                                                                                   |
| 8    | 書き込みの方向は持たない（`push` のタグは登録時と `is_broker_managed` の二重で書き込みを断る）                                                                                                                                                                                                                                                                    |
| 移行 | `banto-hub-sink` を DB ブリッジに広げた（R2a-3b、`src/source/`。値の変換・列の解決・品質の梯子・失敗の分類は共有 crate `banto-db-source`（R2a-3a）で Hub 内の Source と同じコード）。併用中で、Hub 内の Source を消すのは R2b-8（ブリッジ版で使えるとオーナーが判断してから）。運用の手順は [banto-hub-operations.md](banto-hub-operations.md) §12「DB ブリッジ」 |

## 10. Dataset と DB Command（#577・#1581・#1580）

2026-12-19 に定義管理と DB 操作専用キーを追加した。段 2 で型付き引数によるレシピ照会を追加した。段 3 でバッチ登録と受付停止・復旧を追加した。段 4 で一覧表示・CSV 作成に使うページ取得を追加した。[管理手順、権限、照会・登録の契約と受入条件](db-resources-design.md) を参照。§9 は DB ブリッジの検討と採用の記録として維持する。

- Dataset は表・ビューの公開列を読み、レシピ番号などを引数とする照会にも使う。DB Command はバッチ記録を既設表へ 1 件ずつ登録する。
- 初版は PostgreSQL。管理者が対象と列を登録し、Hub が SQL を組み立てる。操作にはタグ用キーとは別の DB 専用キーを使う。
- 既存の Source（現在値）・Sink（周期保存）・ブリッジ（取込）の契約は維持する。§2.2 の資格情報保管と §4.2 の接続条件は当時の記録であり、新しい DB 操作の接続条件は上記の設計を参照する。
