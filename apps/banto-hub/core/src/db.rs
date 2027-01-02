//! Database bootstrap for banto-hub (docs/hub/tag-server-design.md §3.2 table
//! "タグ定義・CRUD | banto-tags | サーバー自身の SQLite に同居"): connect,
//! refuse a database in the pre-2026-10-02 format, then apply this app's own
//! migrations (`migrations-sqlite/`), then `banto_tags::migrate` (I1's PLC
//! connection/collection group/tag registry tables), then
//! `banto_collect::migrate` (I3b's `collect_events` table) - all three against
//! the SAME pool. banto-hub shares one SQLite database across its own tables
//! and every I-series crate's tables, exactly like ChronoGazer
//! (`apps/chronogazer/core/src/db.rs`) - this is the one place that
//! bootstraps the whole schema.
//!
//! ## スキーマの出所（DB スキーマの整理、2026-10-02 オーナー決定）
//!
//! `migrations-sqlite/` は 2 種類:
//!
//! - `0002`〜`0005`・`0007`・`0008`・`0010`・`0012`〜`0015`・`0017`・`0022`〜`0024` の 15 本は、当面
//!   `banto apps/admin-template/core/migrations-sqlite/<同じファイル名>`
//!   を **byte 等価**でコピーしたもの（`0002`〜`0007` は v2.1.1、`0008` は
//!   v6.5.0 = 監査の保留の `audit_log.pending_id`、banto ADR-0019・#437、
//!   `0012` は v7.4.0 = users の楽観ロック `users.version`、banto#651。
//!   `0013` は v7.7.0 = ユーザーごとの権限の表 `user_permissions`（banto#697。上流の
//!   `UsersService` の一覧・更新がこの表を読むので写す）。
//!   `0022`〜`0024` は v16.0.0 = アカウントの無効化・最終ログイン・パスワード変更の強制の列
//!   （banto#1351。上流の `UsersService` の一覧・ログインが読むので写す。テスト
//!   `an_existing_db_without_0022_to_0024_gets_them_on_the_next_startup`）。
//!   上流の `0009`・`0011`（items の索引・version）はこの app が items を使わない
//!   ので写さない。`0010` = 監査の記録単位の生成列（上流の監査一覧が recordResource/recordId で
//!   絞れる列。無いとその指定で SQL エラーになるので写す）。
//!   banto 側には手を入れない。番号の飛び - `0001_items`・`0006_attachments` が無い - は上流の番号をそのまま残しているため）。中身を書き換えないこと:
//!   上流と食い違うと「banto に寄せる」土台にならず、`sqlx` の checksum も
//!   変わる。上流を上げるときは同じ名前でコピーし直す。ChronoGazer と同じ 15 本。
//!   `0008` は `0101`〜`0106` を適用済みの既存 DB には「若い番号が後から来る」
//!   形になるが、`sqlx` 0.9 の `Migrator::run` は適用済みに無い版を流すだけで
//!   順序の逆転を拒まない（テスト
//!   `an_existing_db_without_0008_gets_it_on_the_next_startup`）。
//! - `0101_*` 以降は banto-hub 固有のテーブル（api_keys・write_control_state
//!   と seed・hub_write_audit・hub_retained_values・pending_changes・
//!   hub_sink_groups/hub_sink_group_tags）。スキーマの整理（2026-10-02）で、それまでの冪等 DDL と後追いの
//!   `ADD COLUMN`（`api_keys.tripped_at`/`expires_at`・
//!   `hub_write_audit.value_requested_text`・`pending_changes.base_fingerprint`）
//!   を反映した**最終形**で書き直した。列の意味は各ファイルの先頭コメントと、
//!   それぞれを扱うモジュールの doc 参照。上流の番号と重ならないよう 0101 から
//!   始める。今後の列追加は新しい番号のファイルで足す（既存のファイルは
//!   書き換えない）。
//! - `0107_hub_write_audit_uncertain.sql`（#898、2026-10-28）は、その規則で
//!   `hub_write_audit.result` の CHECK に `uncertain` を足したもの。SQLite は
//!   CHECK を ALTER で変えられないので、表を作り直して行を写す（テスト
//!   `an_existing_audit_row_survives_the_0107_rebuild`）。
//! - `0108_hub_write_audit_key_prefix.sql`（#713、2026-10-29）は、失効した
//!   API キーの削除の後も書込み監査から読めるよう、`hub_write_audit` に
//!   `api_key_prefix_snapshot` を足したもの（`ADD COLUMN`）。
//! - `0109_hub_write_audit_rejected.sql`（#711、2026-10-29）は、定義上の拒否を
//!   残すため `hub_write_audit.result` の CHECK に `rejected` を足したもの。
//!   0107 と同じ作り直しで、0108 の `api_key_prefix_snapshot` も写す（テスト
//!   `an_existing_audit_row_and_key_prefix_survive_the_0109_rebuild`）。
//! - `0110_hub_clock_sync.sql`（H2、tyaro/banto-industrial#1053、2026-11-07）は、
//!   PLC の時計合わせの接続ごとの設定（`enabled`・時刻表）の表 `hub_clock_sync`
//!   を足したもの（新しい表だけ。既存の表は変えない。`crate::clock_sync`）。
//! - `0111_hub_write_audit_correlation.sql`（#1201、2026-11-18）は、`hub_write_audit` に
//!   `correlation_id`・`operator_claim` を足したもの（`ADD COLUMN`。CHECK を変えない
//!   ので表は作り直さない。テスト `an_existing_audit_row_survives_the_0111_columns`）。
//! - `0112_hub_write_audit_change_seq.sql`（#1253、2026-11-21）は、下のログのパネル
//!   （`GET /api/log-feed`）の続きの位置にする変更の番号 `hub_write_audit.change_seq` を
//!   足し（既存の行は `id` で埋める）、挿入と `result`・`detail` の更新で番号を進める
//!   トリガと、受け入れの切断だけを引く `audit_log` の部分索引を足したもの。**今後
//!   `hub_write_audit` を作り直す migration は、`change_seq` を写してトリガと索引を
//!   作り直すこと**（テスト `an_existing_audit_row_gets_a_change_seq_from_0112`・
//!   `the_change_seq_triggers_survive_on_the_latest_schema`）。
//! - `0113_hub_write_audit_channel_actor.sql`（#1280、2026-12-02）は、`hub_write_audit` に
//!   書き込みの口 `channel` と管理 UI の操作者の列（`actor_username`・`actor_id`・
//!   `actor_kind`）を足し、`api_key_id` を NULL 可にしたもの（主体は API キーか管理 UI の
//!   セッションのどちらか。CHECK を変えるので 0107・0109 と同じ作り直し。既存の行の
//!   `channel` は `api`）。0112 の `change_seq` を写し、トリガと索引を作り直す（テスト
//!   `existing_audit_rows_become_api_rows_in_the_0113_rebuild`）。
//! - `0114_hub_clock_sync_hold.sql`（#1507 レビュー、2026-12-10）は、`hub_clock_sync` に
//!   時計合わせの保留の印 `held_reason`・`held_at` と向け先の版 `target_version` を足したもの（`ADD COLUMN`。接続の
//!   向け先が変わると立ち、時計合わせの設定の保存で解く。`crate::clock_sync`）。
//! - `0115_hub_write_audit_heartbeat.sql`（#1502 段 1a、2026-12-11）は、生存信号の書込みの行
//!   のため `hub_write_audit.action` の CHECK に `heartbeat` を足したもの（0113 と同じ表の
//!   作り直し。列・索引・トリガは全部写す。試験
//!   `existing_audit_rows_survive_the_0115_rebuild_and_heartbeat_is_accepted`）。
//!   タグ側の `tags.write_kind` は共有 crate の `banto-tags` の 0030。
//! - `0116_identity_apps.sql`（共通の認証 I2a）は、発行元が持つ参加アプリの登録と
//!   権限の一覧。上流の `banto_admin_services::identity::SQLITE_SCHEMA` をそのまま写す。
//! - `0117_identity_lockdown.sql` は、参加アプリがあればロックダウンを必須にする（D9）。
//! - `0118_hub_write_audit_actor_uid.sql` は、以後の書き込みに認可時の利用者の UID を残す（I5）。
//! - `0119_hub_group_publication.sql` はグループごとの公開停止を保持する。
//! - `0120_hub_mqtt_retained_topics.sql` は MQTT の保持値と削除待ちを記録する。
//! - `0121_hub_api_key_mode.sql` は既存 API キーを旧方式のまま保持する。
//! - `0122_db_resources.sql` は外部 DB の定義・専用キー・監査を追加する。
//! - `0123_dataset_audit.sql` は照会監査と区分別の保持を追加する。
//! - `0124_db_commands.sql` は DB 登録の受付・調査記録と監査保持を追加する。
//! - `0125_word_blocks.sql` はワード列の定義と未完了の範囲書込みの印を追加する。
//! - `0126_config_bundle_owners.sql` は束が作成した行とその定義の指紋を記録する。
//! - `0127_config_bundle_recovery.sql` は反映待ちの保存版と是正前の保全情報を記録する。
//! - `0128_config_bundle_version.sql` は再反映・是正に必要な Hub の版を記録する。
//! - `0129_db_command_content.sql` は DB 登録の重複の中身の区分を監査に足す。
//! - `0130_db_command_auto_resume.sql` は無人の送り直しの監査の印と、受付を自動で戻す印を足す。
//! - `0131_opcua_denied_certificates.sql` は管理者が断った OPC UA の相手の証明書を記録する。
//!
//! ## なぜ `sqlx::migrate!` に戻せたか
//!
//! 以前はこの app の分を手書きの冪等 DDL で作っていた。`sqlx` 0.8 の
//! migration 記録テーブル（`_sqlx_migrations`）は DB に 1 つで名前を変えられず、
//! 同じ pool で `banto_tags::migrate` の `sqlx::migrate!` と番号が衝突する
//! （`MigrateError::VersionMismatch`、docs/archive/r1a-readme-gaps.md）ため。
//! `sqlx` 0.9 には `Migrator::dangerous_set_table_name` があるので、記録
//! テーブルを migrator ごとに分けて衝突を無くした:
//!
//! - この app: [`MIGRATIONS_TABLE`]（`_sqlx_migrations_banto_hub`）
//! - `banto_tags::migrate`: `_sqlx_migrations_banto_tags`
//! - `banto_collect::migrate`: 記録テーブルを使わない（冪等 DDL のまま）
//!
//! `dangerous_` が警告しているのは「既存 DB の記録を見失い、適用済みの
//! migration を流し直そうとする」こと。**既存の DB は壊してよい**（アルファ版。
//! 2026-10-02 オーナー決定）ので受け入れた。その代わり、古い形式の DB は
//! 黙って流さずに起動を拒否する（次節）。
//!
//! ## 旧形式の DB の拒否
//!
//! [`init_db`] は接続直後・migrate の前に、「この app の記録テーブル
//! （[`MIGRATIONS_TABLE`]）が無いのに `users` または `settings` がある」DB を
//! 旧形式とみなし、[`InitDbError::Legacy`] を返す（自動移行はしない）。
//! そのまま流すと `CREATE TABLE users` が「既にある」で落ち、何が起きたか
//! 分からないため。新規の空ファイルと新しい形式の DB は通る。
//! `crate::runtime::HubRuntime::start` はこれを `HubStartError::LegacyDatabase`
//! にして既存の起動失敗のログ経路（コンソールの stderr・サービスのログ）に
//! 乗せる。作り直しの操作は作らず、手順を docs/hub/banto-hub-operations.md に
//! 書くだけにした（2026-10-02 オーナー決定）。

use banto_core::BantoError;
use sqlx::SqlitePool;
use std::fmt;
use std::path::{Path, PathBuf};

/// banto のサービス（`banto_admin_services` の users/settings/audit。I3' で
/// 自前のコピーから置き換えた）が受け取る、バックエンドを問わない接続
/// ハンドル。banto-hub は SQLite 固定なので、いつも `Db::Sqlite(pool.clone())`
/// で組む（`sqlx` の pool は `Arc` なので、同じ pool を共有する）。
/// `banto_hub_core::db::Db` として引けるよう re-export する（ChronoGazer の
/// `db.rs` と同じ）。
pub use banto_storage::Db;

/// この app の migration 記録テーブルの名前（モジュール doc「なぜ
/// `sqlx::migrate!` に戻せたか」）。旧形式の判定にも使う。
pub const MIGRATIONS_TABLE: &str = "_sqlx_migrations_banto_hub";

/// 旧形式（2026-10-02 のスキーマ整理より前）の DB を開こうとした（モジュール doc「旧形式の DB の
/// 拒否」）。`Display` がそのまま利用者向けの説明になる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyDatabase {
    /// 拒否した DB ファイルのパス。
    pub path: PathBuf,
    /// どの旧い形式か（利用者向けの説明を分ける）。
    pub kind: LegacyKind,
}

/// [`LegacyDatabase`] の種類。どちらも自動の移行は無く、DB を作り直す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyKind {
    /// 2026-10-02 のスキーマ整理より前（この app の記録テーブルが無いのに
    /// `users` か `settings` がある）。
    BeforeSchemaReset,
    /// banto v8.0.0 より前の版で作った DB（ADR-0034 §9・
    /// docs/banto-v8-upgrade-plan.md §2 の 1）。この app の記録テーブルに、banto v7 の
    /// `0003_users.sql` の checksum（[`PRE_V8_USERS_CHECKSUM`]）が残っている。
    BeforeBantoV8,
}

/// banto v8.0.0 が書き換えた migration のうち、版の順で最初のもの（`0003_users.sql`）。
const PRE_V8_USERS_MIGRATION_VERSION: i64 = 3;

/// banto v7.x（v7.9.0〜v7.11.0 で同じ本文）の `0003_users.sql` の checksum（sqlx: ファイルの
/// SHA-384、小文字の 16 進）。上流 `apps/admin-template/core/src/db.rs` の
/// `V7_USERS_CHECKSUM_SQLITE` と同じ値。この app の記録テーブルの版 3 にこれが残っている DB は、
/// v8 より前の版で作った DB と確定できる（それ以外の食い違いは「判別できない」で、
/// sqlx の `VersionMismatch` のまま止まる。DB は変わらない）。
pub const PRE_V8_USERS_CHECKSUM: &str =
    "25f4a5973321cc81959ce2f2e211df45acdfa0d0e9db30db155dd3ac62a36b00b82edbf393ac250b4867e2a30e1b1240";

impl fmt::Display for LegacyDatabase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            LegacyKind::BeforeSchemaReset => {
                write!(
                    f,
                    "この DB は旧形式です。{} を削除または退避して起動し直してください\
                     （アルファ版のため自動移行はありません。手順は docs/hub/banto-hub-operations.md）",
                    self.path.display()
                )
            }
            LegacyKind::BeforeBantoV8 => write!(
                f,
                "この DB は v8.0.0 より前の版のものです。読めません。DB を作り直してください。\
                 {} を削除または退避して起動し直してください（データの移行はありません）",
                self.path.display()
            ),
        }
    }
}

impl std::error::Error for LegacyDatabase {}

/// [`init_db`] の失敗。旧形式の DB（[`InitDbError::Legacy`]）と、それ以外の
/// 接続・migration の失敗（[`InitDbError::Storage`]）を呼び出し側で分けられる
/// ようにする。
#[derive(Debug, thiserror::Error)]
pub enum InitDbError {
    /// 旧形式の DB。起動を拒否する。
    #[error(transparent)]
    Legacy(#[from] LegacyDatabase),
    /// R2b-1d: 戻せない移行（`banto-tags` の 0025）の前後処理が起動を止めた
    /// （`crate::upgrade`。予行の preflight が断った・残り物を消せない・バックアップを
    /// 作れない・レジストリを持たない入口で未移行の DB を開いた）。DB は変わっていない。
    #[error(transparent)]
    Upgrade(#[from] crate::upgrade::UpgradeError),
    /// 接続または migration の失敗。
    #[error(transparent)]
    Storage(#[from] BantoError),
}

/// `BantoError` で受ける呼び出し側（`crate::service_elevated` 等）のため。
/// 旧形式は説明文ごと `BantoError::Other` に入れる。
impl From<InitDbError> for BantoError {
    fn from(err: InitDbError) -> Self {
        match err {
            InitDbError::Legacy(legacy) => BantoError::Other(legacy.to_string()),
            InitDbError::Upgrade(err) => BantoError::Other(err.to_string()),
            InitDbError::Storage(err) => err,
        }
    }
}

/// Connect to the SQLite database at `path`, refuse it if it is in the
/// pre-2026-10-02 format, and apply the full schema (this app's own, then
/// `banto_tags`, then `banto_collect`).
///
/// R2b-1d: **without a driver registry**, so it cannot run the migration preflight
/// of `banto-tags`' irreversible `0025` (docs/hub/banto-hub-connection-settings-design.md
/// §6.1・§6.3). A populated database that still needs `0025` is refused with
/// [`crate::upgrade::UpgradeError::NeedsHubStartup`] (nothing is migrated) - the Hub's own
/// start goes through [`init_db_with_registry`]. New databases and already-migrated ones
/// pass as before. Used by the elevated helper (`crate::service_elevated`) and tests.
pub async fn init_db(path: impl AsRef<Path>) -> Result<SqlitePool, InitDbError> {
    init_db_inner(path.as_ref(), None).await
}

/// [`init_db`] for the Hub's start (`crate::runtime::HubRuntime::start`), with the Hub's
/// driver registry (`HubConfig.drivers.registry`): design §6.1's 2-a → 2-b → 2-c.
///
/// 1. (2-a) connect, refuse the old format and incompatible pending bundles, this app's own migrator;
/// 2. (2-b) [`crate::upgrade::remove_leftovers`] (every start: the dry-run copies and
///    unfinished backups a crash may have left - they can hold plaintext passwords; a
///    file that cannot be deleted stops the start), then, only while `0025` is
///    unapplied, [`crate::upgrade::prepare_0025`]: dry run + preflight on a copy (a
///    refusal stops the start with the database untouched), the password-free backup
///    and the "VACUUM pending" mark;
/// 3. (2-c) `banto_tags::migrate` (`0025` included), `banto_collect::migrate`.
///
/// On any 2-b failure the pool is closed before returning (the database file is not
/// held open).
pub async fn init_db_with_registry(
    path: impl AsRef<Path>,
    registry: &std::sync::Arc<banto_driver_api::DriverRegistry>,
) -> Result<SqlitePool, InitDbError> {
    init_db_inner(path.as_ref(), Some(registry)).await
}

/// [`init_db_with_registry`] の、握った組（[`banto_safe_root::sqlite::PinnedSqlite`]）で開く版
/// （#623 PR2a。サービスが握った profile の `config\banto-hub.sqlite3`）。開き方は
/// `banto_storage::connect_sqlite` と同じ設定に、握っているときは接続ごとの
/// `SQLITE_FCNTL_PERSIST_WAL` を足したもの（`PinnedSqlite::connect`）。手順と失敗は
/// [`init_db_with_registry`] と同じ。`pinned` は返った pool を閉じ終えるまで生かすこと
/// （呼ぶ側の責任）。`Err` のときは開いた接続をすべて閉じ終えてから返す（`connect` の
/// 失敗は pool を返さず、その probe の接続は `PinnedSqlite::connect` が閉じる。`init_db_on`
/// の失敗は pool を閉じてから返る）ので、`pinned` はすぐ離してよい。
///
/// `dir` は `pinned` を握ったフォルダ（profile の `config`）、`expected` はその運用モードの形
/// （`ProfileDirs::checked_access`）。0025 の前の残り物の掃除・予行の写し・作りかけの
/// バックアップは、パスで開かずに `dir` のハンドル基準で扱う（`banto_tags::upgrade::Place::Managed`、
/// #623 PR3b。`expected` が `Some` なら `_checked` 版）。
pub async fn init_db_pinned(
    pinned: &banto_safe_root::sqlite::PinnedSqlite,
    dir: &banto_safe_root::ManagedDir,
    expected: Option<&banto_safe_root::DirAccess>,
    registry: &std::sync::Arc<banto_driver_api::DriverRegistry>,
) -> Result<SqlitePool, InitDbError> {
    let db_name = pinned
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            BantoError::Storage(format!(
                "設定 DB のファイル名を読めません: {}",
                pinned.path().display()
            ))
        })?;
    let pool = pinned
        .connect()
        .await
        .map_err(banto_storage::storage_error)?;
    let place = banto_tags::upgrade::Place::managed(dir, db_name, expected);
    init_db_on(pool, place, Some(registry)).await
}

async fn init_db_inner(
    path: &Path,
    registry: Option<&std::sync::Arc<banto_driver_api::DriverRegistry>>,
) -> Result<SqlitePool, InitDbError> {
    let pool = banto_storage::connect_sqlite(path).await?;
    init_db_on(pool, banto_tags::upgrade::Place::Path(path), registry).await
}

/// 開いた pool で 2-a〜2-c を行う（[`init_db_with_registry`] の doc の手順）。
///
/// #623 PR2a のレビュー（P2）: どの失敗も pool を閉じ終えてから返す（旧形式の判定の
/// 失敗を含む）。[`init_db_pinned`] の呼ぶ側は、`Err` を受けたらすぐ握りを離してよい。
async fn init_db_on(
    pool: SqlitePool,
    place: banto_tags::upgrade::Place<'_>,
    registry: Option<&std::sync::Arc<banto_driver_api::DriverRegistry>>,
) -> Result<SqlitePool, InitDbError> {
    let legacy = match is_legacy_schema(&pool).await {
        Ok(legacy) => legacy,
        Err(err) => {
            pool.close().await;
            return Err(err.into());
        }
    };
    if let Some(kind) = legacy {
        pool.close().await;
        return Err(InitDbError::Legacy(LegacyDatabase {
            path: place.db_path(),
            kind,
        }));
    }
    // #1584 新版の migration を一つでも適用すると旧版で復旧できなくなる。
    if let Err(err) = crate::upgrade::check_pending_bundle(&pool, registry).await {
        pool.close().await;
        return Err(InitDbError::Upgrade(err));
    }
    if let Err(err) = run_hub_migrations(&pool).await {
        pool.close().await;
        return Err(err.into());
    }
    // 2-b の 1（残り物の掃除）は DB を開く前でもよいが、設計 §6.1 の順（2-a の後）に合わせる。
    let prepared = match crate::upgrade::remove_leftovers(place) {
        Ok(removed) => {
            for leftover in removed {
                crate::hub_log::log_line(&format!(
                    "banto-hub: 前回の起動で残った移行の一時ファイルを消しました: {}",
                    leftover.display()
                ));
            }
            crate::upgrade::prepare_0025(&pool, place, registry).await
        }
        Err(err) => Err(err),
    };
    if let Err(err) = prepared {
        pool.close().await;
        return Err(InitDbError::Upgrade(err));
    }
    if let Err(err) = run_shared_migrations(&pool, registry.map(|r| &**r)).await {
        pool.close().await;
        return Err(err.into());
    }
    Ok(pool)
}

/// Same as [`init_db`] but against a private in-memory database. Used by
/// unit tests so each test gets an isolated, fully-migrated database (always
/// empty, so the old-format check is not needed).
///
/// NOTE: `banto-collect`'s own registry/config-build tests require a
/// *file-backed* database (its pool hands out multiple connections and each
/// `:memory:` connection is a separate empty database - see
/// `crates/banto-collect/tests/integration.rs`'s module doc). This function
/// is fine for this crate's own unit tests (services layer only, single
/// connection at a time via `sqlx::SqlitePool`'s default pooling behavior
/// against `:memory:` - `banto_storage::connect_sqlite_memory` pins this to
/// one connection internally), but the T0-1 E2E integration test
/// (`apps/banto-hub/host/tests/integration.rs`) uses [`init_db`] against a real temp file
/// instead, exactly like `banto-collect`'s own integration tests.
pub async fn init_db_memory() -> Result<SqlitePool, BantoError> {
    let pool = banto_storage::connect_sqlite_memory().await?;
    run_migrations(&pool).await?;
    Ok(pool)
}

/// Same as [`init_db_memory`], `pub(crate)` for `rest.rs`'s test module -
/// mirrors chronogazer's `migrate_memory` naming.
#[cfg(test)]
pub(crate) async fn migrate_memory() -> Result<SqlitePool, BantoError> {
    let pool = banto_storage::connect_sqlite_memory().await?;
    run_migrations(&pool).await?;
    Ok(pool)
}

/// 「この app の記録テーブルが無いのに `users` か `settings` がある」か
/// （モジュール doc「旧形式の DB の拒否」）。
pub(crate) async fn is_legacy_schema(pool: &SqlitePool) -> Result<Option<LegacyKind>, BantoError> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN (?, 'users', 'settings')",
    )
    .bind(MIGRATIONS_TABLE)
    .fetch_all(pool)
    .await
    .map_err(banto_storage::storage_error)?;
    let has_record = tables.iter().any(|name| name == MIGRATIONS_TABLE);
    if !has_record {
        return Ok((!tables.is_empty()).then_some(LegacyKind::BeforeSchemaReset));
    }
    // banto v8（ADR-0034 §9）: 新しい migration を当てる前に、v8 より前の版の DB を
    // 名前の付いた理由で断る（sqlx の `VersionMismatch` の文言では分からないため）。
    // 表の名前は定数なので、`format!` に外の値は入らない。
    let checksum: Option<Vec<u8>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT checksum FROM {MIGRATIONS_TABLE} WHERE version = ?"
    )))
    .bind(PRE_V8_USERS_MIGRATION_VERSION)
    .fetch_optional(pool)
    .await
    .map_err(banto_storage::storage_error)?;
    let hex = checksum.map(|bytes| {
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    });
    Ok((hex.as_deref() == Some(PRE_V8_USERS_CHECKSUM)).then_some(LegacyKind::BeforeBantoV8))
}

async fn run_migrations(pool: &SqlitePool) -> Result<(), BantoError> {
    run_hub_migrations(pool).await?;
    run_shared_migrations(pool, None).await
}

/// 起動前の照合と設計 §6.1 の 2-a の適用に共通の定義を使う。
pub(crate) fn hub_migrator() -> sqlx::migrate::Migrator {
    // この app 自身の分（admin-template のコピー + 0101 以降の Hub 固有）。
    // 記録テーブルを分ける理由はモジュール doc 参照。
    let mut migrator = sqlx::migrate!("./migrations-sqlite");
    migrator.dangerous_set_table_name(MIGRATIONS_TABLE);
    migrator
}

async fn run_hub_migrations(pool: &SqlitePool) -> Result<(), BantoError> {
    hub_migrator()
        .run(pool)
        .await
        .map_err(|err| BantoError::Storage(err.to_string()))
}

/// 設計 §6.1 の 2-c: 共有 crate の migrator（`banto_tags`・`banto_collect`）。
async fn run_shared_migrations(
    pool: &SqlitePool,
    registry: Option<&banto_driver_api::DriverRegistry>,
) -> Result<(), BantoError> {
    // I1: banto-tags owns its own migrations/ directory and is applied here,
    // right after this app's own schema. It records into its own
    // `_sqlx_migrations_banto_tags`, so it no longer collides with this
    // app's migrator.
    banto_tags::migrate(pool).await?;
    install_recovery_guards(pool)
        .await
        .map_err(banto_storage::storage_error)?;
    // 上の監視は、一括適用の再反映待ちの間のグループの更新を止める。移行の前の DB に再反映待ちは
    // 残っていない（`check_pending_bundle` が版の違う再反映待ちを先に断る）。もし残っていれば、
    // ここで失敗して起動を止める。
    crate::write_permission::migration::run(pool, registry)
        .await
        .map_err(banto_storage::storage_error)?;
    // 共有テーブルの作成後に登録。手動削除・親からの連鎖削除でも所有権を残さない。
    sqlx::raw_sql(
        "CREATE TRIGGER IF NOT EXISTS hub_bundle_drop_connection AFTER DELETE ON plc_connections
         BEGIN DELETE FROM hub_config_bundle_owners WHERE kind='connection' AND resource_id=OLD.id; END;
         CREATE TRIGGER IF NOT EXISTS hub_bundle_drop_group AFTER DELETE ON collection_groups
         BEGIN DELETE FROM hub_config_bundle_owners WHERE kind='group' AND resource_id=OLD.id; END;
         CREATE TRIGGER IF NOT EXISTS hub_bundle_drop_tag AFTER DELETE ON tags
         BEGIN DELETE FROM hub_config_bundle_owners WHERE kind='tag' AND resource_id=OLD.id; END;
         CREATE TRIGGER IF NOT EXISTS hub_bundle_drop_block AFTER DELETE ON hub_word_blocks
         BEGIN DELETE FROM hub_config_bundle_owners WHERE kind='wordBlock' AND resource_id=OLD.id; END;"
    ).execute(pool).await.map_err(banto_storage::storage_error)?;
    crate::word_blocks::initialize(pool)
        .await
        .map_err(banto_storage::storage_error)?;
    crate::db_resources::install_guards(pool)
        .await
        .map_err(banto_storage::storage_error)?;
    crate::db_resources::recover_commands(pool)
        .await
        .map_err(banto_storage::storage_error)?;
    // 読取専用の照会は再起動時に再実行しない。登録の結果不明とは区別する。
    sqlx::query(
        "UPDATE hub_db_audit SET result='interrupted',reason='restart'
        WHERE category='dataset' AND result='pending'",
    )
    .execute(pool)
    .await
    .map_err(banto_storage::storage_error)?;
    // 0119: Hub の migration 時点では collection_groups がまだ無い場合がある。
    // 共有テーブルの作り直しにも備え、共有 migration 後に Hub だけで用意する。
    // 保留からの適用・接続の一括削除も、グループを消す同じ transaction で掃除する。
    sqlx::query(
        "CREATE TRIGGER IF NOT EXISTS hub_group_publication_cleanup
         AFTER DELETE ON collection_groups BEGIN
           DELETE FROM hub_group_publication WHERE group_id = OLD.id;
         END",
    )
    .execute(pool)
    .await
    .map_err(banto_storage::storage_error)?;
    // I3b: banto-collect's one table (`collect_events`), applied via its own
    // idempotent `CREATE TABLE IF NOT EXISTS` (no bookkeeping table - see
    // banto-collect's `lib.rs` doc comment).
    banto_collect::migrate(pool)
        .await
        .map_err(|err| BantoError::Storage(err.to_string()))?;
    Ok(())
}

/// #1584 REST の入口を通過して SQLite の書込待ちになった個別編集も、
/// 保存版を変更できないようにする。是正だけは同一取引内で印を入れ替える。
async fn install_recovery_guards(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for table in [
        "plc_connections",
        "plc_connection_secrets",
        "collection_groups",
        "tags",
        "hub_group_publication",
        "hub_word_blocks",
        "hub_sink_groups",
        "hub_sink_group_tags",
        "hub_clock_sync",
        "hub_db_resources",
        "hub_db_resource_versions",
        "hub_db_command_connections",
        "pending_changes",
        "hub_config_bundle_owners",
    ] {
        for op in ["INSERT", "UPDATE", "DELETE"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE TRIGGER IF NOT EXISTS hub_pending_{table}_{op}
                 BEFORE {op} ON {table} WHEN EXISTS(SELECT 1 FROM hub_config_bundle_pending)
                 BEGIN SELECT RAISE(ABORT, 'hub_bundle: reflection pending'); END"
            )))
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End-to-end proof that `init_db_memory` applies this app's own schema
    /// AND `banto_tags`'s AND `banto_collect`'s against the same pool - the
    /// T0-1 integration point this module exists to wire up.
    #[tokio::test]
    async fn init_db_memory_applies_all_three_schemas() {
        let pool = init_db_memory()
            .await
            .expect("init_db_memory should succeed");
        for table in [
            "settings",
            "users",
            "audit_log",
            "plc_connections",
            "collection_groups",
            "tags",
            "collect_events",
            "api_keys",
            "write_control_state",
            "hub_write_audit",
            "hub_retained_values",
            "pending_changes",
            "hub_sink_groups",
            "hub_sink_group_tags",
            "identity_apps",
            "identity_app_permissions",
        ] {
            let exists: Option<String> = sqlx::query_scalar(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?",
            )
            .bind(table)
            .fetch_optional(&pool)
            .await
            .unwrap();
            assert!(exists.is_some(), "expected table '{table}' to exist");
        }
    }

    #[test]
    fn issuer_schema_matches_banto() {
        assert_eq!(
            include_str!("../migrations-sqlite/0116_identity_apps.sql"),
            banto_admin_services::identity::SQLITE_SCHEMA,
        );
    }

    /// 0115 の DB にも登録のない状態で 2 表を足し、以前の認証設定は変えない。
    #[tokio::test]
    async fn an_existing_hub_gets_empty_issuer_tables_without_changing_auth() {
        let pool = banto_storage::connect_sqlite_memory().await.unwrap();
        let mut migrator = sqlx::migrate!("./migrations-sqlite");
        migrator.dangerous_set_table_name(MIGRATIONS_TABLE);
        migrator.run_to(115, &pool).await.unwrap();
        sqlx::query("UPDATE settings SET value = 'false' WHERE key = 'auth.disabled'")
            .execute(&pool)
            .await
            .unwrap();

        migrator.run_to(117, &pool).await.unwrap();
        let (apps, permissions, disabled): (i64, i64, String) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM identity_apps), \
             (SELECT COUNT(*) FROM identity_app_permissions), \
             (SELECT value FROM settings WHERE key = 'auth.disabled')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((apps, permissions), (0, 0));
        assert_eq!(disabled, "false");
        assert!(
            !crate::local_admin::resolve_locked_down(&crate::settings::SettingsService::new(
                Db::Sqlite(pool)
            ))
            .await
            .unwrap()
        );
    }

    /// 旧行は同じ名前・数値 ID の利用者がいても補完しない。変更の番号も動かない。
    #[tokio::test]
    async fn migration_0118_keeps_existing_actors_without_guessing_their_uids() {
        let pool = banto_storage::connect_sqlite_memory().await.unwrap();
        let mut migrator = sqlx::migrate!("./migrations-sqlite");
        migrator.dangerous_set_table_name(MIGRATIONS_TABLE);
        migrator.run_to(117, &pool).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO users (username, password_hash, display_name, account_uid)
               VALUES ('operator', 'hash', 'Operator', 'current-uid');
             INSERT INTO hub_write_audit (channel, actor_username, actor_id, actor_kind,
                                          tag_id, external_name_snapshot, action, result)
               SELECT 'admin_ui', username, id, 'account', 1, 'test', 'write', 'ok'
                 FROM users WHERE username = 'operator';
             INSERT INTO hub_write_audit (channel, actor_username, actor_id, actor_kind,
                                          tag_id, external_name_snapshot, action, result)
               VALUES ('admin_ui', 'admin', 1, 'grant:localAdmin', 1, 'test', 'write', 'ok');
             INSERT INTO hub_write_audit (channel, api_key_id, tag_id, external_name_snapshot, action, result)
               VALUES ('rest', 1, 1, 'test', 'write', 'ok');",
        ).execute(&pool).await.unwrap();
        migrator.run_to(118, &pool).await.unwrap();
        let rows: Vec<(i64, i64, Option<String>)> =
            sqlx::query_as("SELECT id, change_seq, actor_uid FROM hub_write_audit ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows, vec![(1, 1, None), (2, 2, None), (3, 3, None)]);
        for id in [2_i64, 3] {
            assert!(
                sqlx::query("UPDATE hub_write_audit SET actor_uid = 'fake' WHERE id = ?")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .is_err()
            );
        }
    }

    /// 2 回流しても失敗しない（どの migrator も自分の記録テーブルで適用済みを
    /// 覚えている。`banto_collect` は冪等 DDL）。
    #[tokio::test]
    async fn schema_application_is_idempotent_across_two_runs_on_the_same_db() {
        let pool = banto_storage::connect_sqlite_memory().await.unwrap();
        run_migrations(&pool).await.unwrap();
        run_migrations(&pool).await.unwrap();
    }

    /// スキーマ整理（2026-10-02）: 記録テーブルは migrator ごとに分かれ、共有の `_sqlx_migrations`
    /// は作られない。この app の分は上流 admin-template の 15 本 + Hub 固有。
    #[tokio::test]
    async fn migrations_are_recorded_in_per_migrator_tables() {
        let pool = init_db_memory().await.unwrap();
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE '\\_sqlx%' \
             ESCAPE '\\' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            tables,
            vec![
                MIGRATIONS_TABLE.to_string(),
                "_sqlx_migrations_banto_tags".to_string(),
            ]
        );
        let versions: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT version FROM {MIGRATIONS_TABLE} ORDER BY version"
        )))
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            versions,
            vec![
                2, 3, 4, 5, 7, 8, 10, 12, 13, 14, 15, 17, 22, 23, 24, 101, 102, 103, 104, 105, 106,
                107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122,
                123, 124, 125, 126, 127, 128, 129, 130, 131, 132
            ]
        );
    }

    /// スキーマ整理（2026-10-02）: 以前は後追いの `ADD COLUMN` で足していた列が、新しい DB では
    /// 最初から（`CREATE TABLE` の最終形として）ある。
    #[tokio::test]
    async fn formerly_added_columns_are_part_of_the_final_shape() {
        let pool = init_db_memory().await.unwrap();
        for (table, column) in [
            ("users", "role"),
            ("users", "auth_epoch"),
            ("api_keys", "tripped_at"),
            ("api_keys", "expires_at"),
            ("api_keys", "mode"),
            ("hub_write_audit", "value_requested_text"),
            ("pending_changes", "base_fingerprint"),
        ] {
            let count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?")
                    .bind(table)
                    .bind(column)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(count, 1, "expected {table}.{column} to exist");
        }
    }

    /// T2-4 (§6-6)。2026-09-09 オーナー決定 (#340): `write_control_state` は
    /// id=1 の1行を seed し、`enabled_persisted = 1` (既定「書き込み可」) から
    /// 始まる - `crate::write_control::WriteControl` がこの値をそのまま
    /// ライブフラグへ復元する前提。
    #[tokio::test]
    async fn write_control_state_seeds_a_single_enabled_row() {
        let pool = init_db_memory().await.unwrap();
        let enabled: i64 =
            sqlx::query_scalar("SELECT enabled_persisted FROM write_control_state WHERE id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(enabled, 1);
    }

    /// 新規の空ファイルは通り、2 回目の起動（同じファイル）も migrate が
    /// 冪等で、1 回目に書いた行（運用者が止めた書き込み受付を含む）が残る -
    /// seed が二度流れて上書きしないこと。
    #[tokio::test]
    async fn a_new_file_passes_and_the_second_startup_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("registry.sqlite3");

        let pool = init_db(&db_path).await.expect("a new file must pass");
        sqlx::query(
            "UPDATE write_control_state SET enabled_persisted = 0, \
             last_changed_at = datetime('now'), last_changed_by = 'admin' WHERE id = 1",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("the new-format DB must pass on the second startup");
        let enabled: i64 =
            sqlx::query_scalar("SELECT enabled_persisted FROM write_control_state WHERE id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(enabled, 0, "the operator's choice must survive a restart");
        pool.close().await;
    }

    /// #437: banto v6.5.0 の `0008_audit_log_pending_id.sql`（監査の保留、
    /// banto ADR-0019）は、`0101`〜`0106` を適用済みの既存 DB にとって
    /// 「番号が若い後から来た migration」になる。`sqlx` 0.9 の `Migrator::run`
    /// は適用済みの集合に無い版を順に流すだけで、順序の逆転を拒まない
    /// （`ignore_missing` が効くのは「DB にあってソースに無い」側だけ）。
    /// 0008 と v12 の 0017 を除いた集合で作った DB を、今の集合で起動し直して確かめる。
    #[tokio::test]
    async fn an_existing_db_without_0008_gets_it_on_the_next_startup() {
        let dir = tempfile::tempdir().unwrap();
        let old_set = dir.path().join("migrations-before-0008");
        std::fs::create_dir(&old_set).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations-sqlite");
        for entry in std::fs::read_dir(&source).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let filename = name.to_string_lossy();
            if filename.starts_with("0008_") || filename.starts_with("0017_") {
                continue;
            }
            std::fs::copy(entry.path(), old_set.join(&name)).unwrap();
        }

        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO audit_log (action, resource, origin, result) \
             VALUES ('probe', 'test', 'rest', 'ok')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let before: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_table_info('audit_log') WHERE name = 'pending_id'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(before, 0, "the old set must not have 0008");
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("an existing DB must take 0008 and 0017 after 0101-0106");
        let versions: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT version FROM {MIGRATIONS_TABLE} ORDER BY version"
        )))
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            versions,
            vec![
                2, 3, 4, 5, 7, 8, 10, 12, 13, 14, 15, 17, 22, 23, 24, 101, 102, 103, 104, 105, 106,
                107, 108, 109, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 120, 121, 122,
                123, 124, 125, 126, 127, 128, 129, 130, 131, 132
            ]
        );
        let (pending_id, actor_uid): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT pending_id, actor_uid FROM audit_log WHERE action = 'probe'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(pending_id, None, "the earlier row is kept, with NULL");
        assert_eq!(actor_uid, None, "old rows have no account uid");
        let index: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master \
             WHERE type = 'index' AND name = 'idx_audit_log_pending_id'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(index, 1);
        pool.close().await;
    }

    /// banto v7.4.0 の `0012_users_version.sql`（users の楽観ロック、banto#651）は、
    /// 既存 DB には次の起動で入り、既存の行は version 1 から始まる。0010・0012 を除いた
    /// 集合で作った DB に users の行を入れ、今の集合で起動し直して確かめる。
    #[tokio::test]
    async fn an_existing_db_without_0010_and_0012_gets_them_on_the_next_startup() {
        let dir = tempfile::tempdir().unwrap();
        let old_set = dir.path().join("migrations-before-0010-0012");
        std::fs::create_dir(&old_set).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations-sqlite");
        for entry in std::fs::read_dir(&source).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("0010_")
                || name.to_string_lossy().starts_with("0012_")
            {
                continue;
            }
            std::fs::copy(entry.path(), old_set.join(&name)).unwrap();
        }

        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO users (username, password_hash, display_name, account_uid) \
             VALUES ('probe', 'x', 'Probe', 'probe-uid')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("an existing DB must take 0010 and 0012 on the next startup");
        let version: i64 = sqlx::query_scalar("SELECT version FROM users WHERE username = 'probe'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(version, 1, "an existing row starts at version 1");
        sqlx::query("SELECT record_resource, record_id FROM audit_log")
            .fetch_all(&pool)
            .await
            .expect("0010 must add the generated audit_log columns");
        pool.close().await;
    }

    /// banto v16.0.0 の 0022（無効化）・0023（最終ログイン）・0024（パスワード変更の強制）は、
    /// 0101 以降を適用済みの既存 DB にも次の起動で入る。利用者の行と設定を保ち、更新の後に
    /// `UsersService` の一覧とログインの確かめが通ることを見る。
    #[tokio::test]
    async fn an_existing_db_without_0022_to_0024_gets_them_on_the_next_startup() {
        use crate::users::{Role, UsersService};
        use banto_storage::Db;

        let dir = tempfile::tempdir().unwrap();
        let old_set = dir.path().join("migrations-before-0022");
        std::fs::create_dir(&old_set).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations-sqlite");
        for entry in std::fs::read_dir(&source).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let filename = name.to_string_lossy();
            if ["0022_", "0023_", "0024_"]
                .iter()
                .any(|number| filename.starts_with(number))
            {
                continue;
            }
            std::fs::copy(entry.path(), old_set.join(&name)).unwrap();
        }

        // 今の `create_user` は新しい列へ書くので、旧い DB には使えない。本物のハッシュだけを
        // 今の形のメモリの DB で作り、旧い列だけの行として写す。
        let scratch = init_db_memory().await.unwrap();
        UsersService::new(Db::Sqlite(scratch.clone()))
            .create_user("probe", "password123", "Probe", Role::Admin)
            .await
            .unwrap();
        let (hash, uid): (String, String) =
            sqlx::query_as("SELECT password_hash, account_uid FROM users WHERE username = 'probe'")
                .fetch_one(&scratch)
                .await
                .unwrap();

        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO users (username, password_hash, display_name, role, account_uid) \
             VALUES ('probe', ?, 'Probe', 'admin', ?)",
        )
        .bind(&hash)
        .bind(&uid)
        .execute(&pool)
        .await
        .unwrap();
        let added = "SELECT COUNT(*) FROM pragma_table_info('users') \
                     WHERE name IN ('disabled_at', 'last_login_at', 'must_change_password')";
        let before: i64 = sqlx::query_scalar(added).fetch_one(&pool).await.unwrap();
        assert_eq!(before, 0, "the old set must not have 0022-0024");
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("an existing DB must take 0022-0024 after 0101 and later");
        let row: (String, Option<String>, Option<String>, i64) = sqlx::query_as(
            "SELECT account_uid, disabled_at, last_login_at, must_change_password \
             FROM users WHERE username = 'probe'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row, (uid, None, None, 0));

        let users = UsersService::new(Db::Sqlite(pool.clone()));
        let listed = users.list_users().await.unwrap();
        let probe = listed.iter().find(|user| user.username == "probe").unwrap();
        assert_eq!(probe.role, Role::Admin);
        assert!(probe.disabled_at.is_none() && probe.last_login_at.is_none());
        assert!(!probe.must_change_password);
        let login = users.verify("probe", "password123").await.unwrap();
        assert_eq!(login.expect("the old password still works").id, probe.id);
        assert!(users
            .verify("probe", "wrong-password")
            .await
            .unwrap()
            .is_none());
        pool.close().await;
    }

    // 監査表の作り直しより後の列やトリガを先に導入すると、再構築でそれらを
    // 失っても適用済みの記録だけが残る。対象版より古い移行だけで旧 DB を作る。
    fn migrations_before(dir: &Path, version: i64) -> PathBuf {
        let old_set = dir.join(format!("migrations-before-{version:04}"));
        std::fs::create_dir(&old_set).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations-sqlite");
        for entry in std::fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let file = name.to_str().unwrap();
            if !file.ends_with(".sql") {
                continue;
            }
            let (number, _) = file.split_once('_').unwrap();
            if number.parse::<i64>().unwrap() < version {
                std::fs::copy(entry.path(), old_set.join(name)).unwrap();
            }
        }
        old_set
    }

    /// #898: `0107` は `hub_write_audit` を作り直して CHECK に `uncertain` を
    /// 足す。0106 までを適用済みの DB（＝今ある DB）が次の起動で 0107 を取り、
    /// 既存の行と AUTOINCREMENT の続き番号と索引が残ること、新しい CHECK が
    /// `uncertain` を受け、知らない値は今までどおり断ることを確かめる。
    #[tokio::test]
    async fn an_existing_audit_row_survives_the_0107_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let old_set = migrations_before(dir.path(), 107);

        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        let insert = "INSERT INTO hub_write_audit (api_key_id, api_key_name_snapshot, tag_id, \
             external_name_snapshot, value_requested, value_requested_text, action, result, \
             detail) VALUES (1, 'k', 10, 'line.t', 7.0, NULL, 'write', ?, 'd')";
        for result in ["ok", "failed"] {
            sqlx::query(insert)
                .bind(result)
                .execute(&pool)
                .await
                .unwrap();
        }
        assert!(
            sqlx::query(insert)
                .bind("uncertain")
                .execute(&pool)
                .await
                .is_err(),
            "0103's CHECK must not know 'uncertain' yet"
        );
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("an existing DB must take 0107 on the next startup");
        let rows: Vec<(i64, String, Option<f64>, Option<String>)> = sqlx::query_as(
            "SELECT id, result, value_requested, detail FROM hub_write_audit ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            vec![
                (1, "ok".to_string(), Some(7.0), Some("d".to_string())),
                (2, "failed".to_string(), Some(7.0), Some("d".to_string())),
            ]
        );
        // 0113 から `channel` が要る。
        let insert = "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, \
             tag_id, external_name_snapshot, value_requested, value_requested_text, action, \
             result, detail) VALUES ('rest', 1, 'k', 10, 'line.t', 7.0, NULL, 'write', ?, 'd')";
        sqlx::query(insert)
            .bind("uncertain")
            .execute(&pool)
            .await
            .expect("the rebuilt CHECK accepts 'uncertain'");
        let next: i64 = sqlx::query_scalar("SELECT MAX(id) FROM hub_write_audit")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(next, 3, "AUTOINCREMENT continues after the copied ids");
        assert!(
            sqlx::query(insert)
                .bind("maybe")
                .execute(&pool)
                .await
                .is_err(),
            "an unknown result is still refused"
        );
        let indexes: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index' \
             AND tbl_name = 'hub_write_audit' AND name LIKE 'idx_%' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        // 0112 の索引は作り直しの後に当たる（作り直しが消さない）。
        assert_eq!(
            indexes,
            vec![
                "idx_hub_write_audit_actor_uid",
                "idx_hub_write_audit_change_seq",
                "idx_hub_write_audit_tag",
                "idx_hub_write_audit_ts"
            ]
        );
        let leftover: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'hub_write_audit_new'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0);
        pool.close().await;
    }

    /// #711: `0109` は `hub_write_audit` を作り直して CHECK に `rejected` を
    /// 足す。0108 までを適用済みの DB が 0109 を取り、既存の行と 0108 の
    /// `api_key_prefix_snapshot` が写ること、`rejected` を受けることを確かめる。
    #[tokio::test]
    async fn an_existing_audit_row_and_key_prefix_survive_the_0109_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let old_set = migrations_before(dir.path(), 109);

        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        let insert = "INSERT INTO hub_write_audit (api_key_id, api_key_name_snapshot,              api_key_prefix_snapshot, tag_id, external_name_snapshot, value_requested, action,              result, detail) VALUES (1, 'k', 'bk_abc', 10, 'line.t', 7.0, 'write', ?, 'd')";
        sqlx::query(insert).bind("ok").execute(&pool).await.unwrap();
        assert!(
            sqlx::query(insert)
                .bind("rejected")
                .execute(&pool)
                .await
                .is_err(),
            "0107's CHECK must not know 'rejected' yet"
        );
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("an existing DB must take 0109 on the next startup");
        let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT id, result, api_key_prefix_snapshot FROM hub_write_audit ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            vec![(1, "ok".to_string(), Some("bk_abc".to_string()))]
        );
        // 0113 から `channel` が要る。
        let insert = "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, \
             api_key_prefix_snapshot, tag_id, external_name_snapshot, value_requested, action, \
             result, detail) VALUES ('rest', 1, 'k', 'bk_abc', 10, 'line.t', 7.0, 'write', ?, 'd')";
        sqlx::query(insert)
            .bind("rejected")
            .execute(&pool)
            .await
            .expect("the rebuilt CHECK accepts 'rejected'");
        assert!(sqlx::query(insert)
            .bind("maybe")
            .execute(&pool)
            .await
            .is_err());
        let indexes: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index'              AND tbl_name = 'hub_write_audit' AND name LIKE 'idx_%' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        // 0112 の索引は作り直しの後に当たる（作り直しが消さない）。
        assert_eq!(
            indexes,
            vec![
                "idx_hub_write_audit_actor_uid",
                "idx_hub_write_audit_change_seq",
                "idx_hub_write_audit_tag",
                "idx_hub_write_audit_ts"
            ]
        );
        pool.close().await;
    }

    /// #1201: `0111` は `hub_write_audit` に `correlation_id`・`operator_claim` を
    /// 足すだけ(`ADD COLUMN`)。0110 までを適用済みの DB が 0111 を取り、既存の行が
    /// 残って 2 列が `NULL` になること、新しい行には値が入ることを確かめる。
    #[tokio::test]
    async fn an_existing_audit_row_survives_the_0111_columns() {
        let dir = tempfile::tempdir().unwrap();
        let old_set = migrations_before(dir.path(), 111);

        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO hub_write_audit (api_key_id, api_key_name_snapshot, tag_id, \
             external_name_snapshot, action, result) VALUES (1, 'k', 10, 'line.t', 'write', 'ok')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("an existing DB must take 0111 on the next startup");
        let old_row: (i64, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT id, correlation_id, operator_claim FROM hub_write_audit WHERE id = 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(old_row, (1, None, None));
        sqlx::query(
            "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, tag_id, \
             external_name_snapshot, action, result, correlation_id, operator_claim) \
             VALUES ('rest', 1, 'k', 10, 'line.t', 'write', 'ok', 'c-1', '山田')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let new_row: (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT correlation_id, operator_claim FROM hub_write_audit WHERE id = 2",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(new_row, (Some("c-1".to_string()), Some("山田".to_string())));
        pool.close().await;
    }

    /// #1253: `0112` は `hub_write_audit` に `change_seq` を足し、既存の行を `id` で
    /// 埋める。0111 までを適用済みの DB が 0112 を取り、既存の行の番号が埋まり、次の
    /// 挿入と更新が既存の最大より大きい番号を取ることを確かめる。
    #[tokio::test]
    async fn an_existing_audit_row_gets_a_change_seq_from_0112() {
        let dir = tempfile::tempdir().unwrap();
        let old_set = migrations_before(dir.path(), 112);

        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        let insert = "INSERT INTO hub_write_audit (api_key_id, api_key_name_snapshot, tag_id, \
             external_name_snapshot, action, result) VALUES (1, 'k', 10, 'line.t', 'write', ?)";
        for result in ["ok", "failed", "ok"] {
            sqlx::query(insert)
                .bind(result)
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("an existing DB must take 0112 on the next startup");
        let select = "SELECT id, change_seq FROM hub_write_audit ORDER BY id";
        let rows: Vec<(i64, Option<i64>)> = sqlx::query_as(select).fetch_all(&pool).await.unwrap();
        assert_eq!(rows, vec![(1, Some(1)), (2, Some(2)), (3, Some(3))]);

        // 暫定の failed を確定させる更新で、番号が既存の最大の次へ進む。
        sqlx::query("UPDATE hub_write_audit SET result = 'ok' WHERE id = 2")
            .execute(&pool)
            .await
            .unwrap();
        // 0113 から `channel` が要る。
        let insert = "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, \
             tag_id, external_name_snapshot, action, result) \
             VALUES ('rest', 1, 'k', 10, 'line.t', 'write', ?)";
        sqlx::query(insert).bind("ok").execute(&pool).await.unwrap();
        let rows: Vec<(i64, Option<i64>)> = sqlx::query_as(select).fetch_all(&pool).await.unwrap();
        assert_eq!(
            rows,
            vec![(1, Some(1)), (2, Some(4)), (3, Some(3)), (4, Some(5))]
        );
        pool.close().await;
    }

    /// #1253: 最新の schema で `change_seq` のトリガが有り、挿入・`result`・`detail` の
    /// 更新で 1 つずつ進み、それ以外の列の更新では進まないこと（トリガが再帰して
    /// 回り続けないこと）を確かめる。将来 `hub_write_audit` を作り直す migration が
    /// トリガを作り直し忘れたら、ここで落ちる（0112 の header）。
    #[tokio::test]
    async fn the_change_seq_triggers_survive_on_the_latest_schema() {
        let pool = migrate_memory().await.unwrap();
        let triggers: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'trigger' \
             AND tbl_name = 'hub_write_audit' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            triggers,
            vec![
                "hub_word_preserve_pending",
                "trg_hub_write_audit_change_seq_insert",
                "trg_hub_write_audit_change_seq_update"
            ]
        );

        async fn seq(pool: &SqlitePool, id: i64) -> Option<i64> {
            sqlx::query_scalar("SELECT change_seq FROM hub_write_audit WHERE id = ?")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap()
        }
        let insert = "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, \
             tag_id, external_name_snapshot, action, result) \
             VALUES ('rest', 1, 'k', 10, 'line.t', 'write', 'failed') RETURNING id";
        let first: i64 = sqlx::query_scalar(insert).fetch_one(&pool).await.unwrap();
        let second: i64 = sqlx::query_scalar(insert).fetch_one(&pool).await.unwrap();
        assert_eq!(
            (seq(&pool, first).await, seq(&pool, second).await),
            (Some(1), Some(2))
        );

        sqlx::query("UPDATE hub_write_audit SET result = 'ok', detail = NULL WHERE id = ?")
            .bind(first)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(seq(&pool, first).await, Some(3), "one statement, one step");
        sqlx::query("UPDATE hub_write_audit SET detail = 'n=2' WHERE id = ?")
            .bind(second)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(seq(&pool, second).await, Some(4));
        // feed に関わらない列の更新では進まない。
        sqlx::query("UPDATE hub_write_audit SET operator_claim = 'x' WHERE id = ?")
            .bind(first)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(seq(&pool, first).await, Some(3));
        let max: i64 = sqlx::query_scalar("SELECT MAX(change_seq) FROM hub_write_audit")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(max, 4);
        pool.close().await;
    }

    /// 0113 より前まで当てた DB で 3 行入れ、`delete_sql` で消してから 0113 を当て、
    /// 1 行入れたときの `id` を返す（AUTOINCREMENT の上限の引き継ぎの試験用）。
    async fn next_audit_id_after_0113(delete_sql: &'static str) -> i64 {
        let dir = tempfile::tempdir().unwrap();
        let old_set = migrations_before(dir.path(), 113);
        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        for _ in 0..3 {
            sqlx::query(
                "INSERT INTO hub_write_audit (api_key_id, api_key_name_snapshot, tag_id,                  external_name_snapshot, action, result)                  VALUES (7, 'mes', 10, 'line.t', 'write', 'ok')",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(delete_sql).execute(&pool).await.unwrap();
        pool.close().await;

        let pool = init_db(&db_path).await.unwrap();
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, tag_id,              external_name_snapshot, action, result)              VALUES ('rest', 7, 'mes', 10, 'line.t', 'write', 'ok') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_sequence WHERE name LIKE 'hub_write_audit%'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(names, vec!["hub_write_audit".to_string()], "RENAME follows");
        pool.close().await;
        id
    }

    /// 最大 ID の行が消えた DB でも、0113 の作り直しの後に払い出し済みの ID を再利用しない。
    #[tokio::test]
    async fn the_0113_rebuild_keeps_the_autoincrement_floor_when_the_max_row_is_gone() {
        let id = next_audit_id_after_0113("DELETE FROM hub_write_audit WHERE id = 3").await;
        assert_eq!(id, 4);
    }

    /// 全部の行が消えた DB（写す行が 0 本）でも、旧い上限から続く。
    #[tokio::test]
    async fn the_0113_rebuild_keeps_the_autoincrement_floor_when_every_row_is_gone() {
        let id = next_audit_id_after_0113("DELETE FROM hub_write_audit").await;
        assert_eq!(id, 4);
    }

    /// #1280: `0113` は `hub_write_audit` を作り直して `channel` と `actor_*` を足す。
    /// 0112 までを適用済みの DB が 0113 を取り、既存の行が `channel = 'api'` で残り
    /// (`change_seq`・0111 の列も写る)、AUTOINCREMENT と `change_seq` が続き、新しい
    /// CHECK が効き(主体は API キーか管理 UI のどちらか)、トリガと索引が残ることを確かめる。
    #[tokio::test]
    async fn existing_audit_rows_become_api_rows_in_the_0113_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let old_set = migrations_before(dir.path(), 113);

        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO hub_write_audit (api_key_id, api_key_name_snapshot, \
             api_key_prefix_snapshot, tag_id, external_name_snapshot, action, result, \
             correlation_id, operator_claim) \
             VALUES (7, 'mes', 'bh_abc', 10, 'line.t', 'write', 'ok', 'c-1', 'yamada')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE hub_write_audit SET detail = 'd' WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("an existing DB must take 0113 on the next startup");
        type Old = (
            i64,
            String,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
        );
        let row: Old = sqlx::query_as(
            "SELECT id, channel, api_key_id, api_key_name_snapshot, api_key_prefix_snapshot, \
             correlation_id, change_seq, actor_username FROM hub_write_audit WHERE id = 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            row,
            (
                1,
                "api".to_string(),
                Some(7),
                Some("mes".to_string()),
                Some("bh_abc".to_string()),
                Some("c-1".to_string()),
                Some(2),
                None
            )
        );

        // 管理 UI の行: API キーの列は空、操作者は必須。
        let admin_ui = "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, \
             actor_username, actor_id, actor_kind, tag_id, external_name_snapshot, action, \
             result) VALUES ('admin_ui', ?, ?, ?, 1, ?, 10, 'line.t', 'write', 'failed') \
             RETURNING id";
        let id: i64 = sqlx::query_scalar(admin_ui)
            .bind(None::<i64>)
            .bind(None::<String>)
            .bind(Some("admin"))
            .bind(Some("grant:localAdmin"))
            .fetch_one(&pool)
            .await
            .expect("an admin_ui row without an API key is accepted");
        assert_eq!(id, 2, "AUTOINCREMENT continues after the copied ids");
        let seq: Option<i64> =
            sqlx::query_scalar("SELECT change_seq FROM hub_write_audit WHERE id = 2")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(seq, Some(3), "the insert trigger survives the rebuild");
        sqlx::query("UPDATE hub_write_audit SET result = 'ok' WHERE id = 2")
            .execute(&pool)
            .await
            .unwrap();
        let seq: Option<i64> =
            sqlx::query_scalar("SELECT change_seq FROM hub_write_audit WHERE id = 2")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(seq, Some(4), "the update trigger survives the rebuild");

        // CHECK: 管理 UI の行に API キー・操作者の欠け、API キーの行に API キーの欠け。
        for (key, username, kind) in [
            (Some(1_i64), Some("admin"), Some("account")),
            (None, None, Some("account")),
            (None, Some("admin"), None),
        ] {
            assert!(
                sqlx::query_scalar::<_, i64>(admin_ui)
                    .bind(key)
                    .bind(key.map(|_| "k"))
                    .bind(username)
                    .bind(kind)
                    .fetch_one(&pool)
                    .await
                    .is_err(),
                "admin_ui with key={key:?} username={username:?} kind={kind:?} must be refused"
            );
        }
        for (channel, key) in [("rest", None::<i64>), ("bogus", Some(1))] {
            assert!(
                sqlx::query(
                    "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, \
                     tag_id, external_name_snapshot, action, result) \
                     VALUES (?, ?, 'k', 10, 'line.t', 'write', 'ok')",
                )
                .bind(channel)
                .bind(key)
                .execute(&pool)
                .await
                .is_err(),
                "channel={channel} key={key:?} must be refused"
            );
        }
        assert!(
            sqlx::query(
                "INSERT INTO hub_write_audit (api_key_id, api_key_name_snapshot, tag_id, \
                 external_name_snapshot, action, result) VALUES (1, 'k', 10, 'line.t', 'write', 'ok')",
            )
            .execute(&pool)
            .await
            .is_err(),
            "channel is NOT NULL"
        );

        let indexes: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index' \
             AND tbl_name = 'hub_write_audit' AND name LIKE 'idx_%' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            indexes,
            vec![
                "idx_hub_write_audit_actor_uid",
                "idx_hub_write_audit_change_seq",
                "idx_hub_write_audit_tag",
                "idx_hub_write_audit_ts"
            ]
        );
        let leftover: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'hub_write_audit_new'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftover, 0);
        pool.close().await;
    }

    /// #1502 段 1a: `0115` は `hub_write_audit.action` の CHECK に `heartbeat` を足す
    /// 表の作り直し。0114 までを適用済みの DB が 0115 を取り、既存の行（0113 の列・
    /// `change_seq` まで）が残り、`heartbeat` の行が入り、知らない `action` は断られ、
    /// トリガ・索引・AUTOINCREMENT が続くことを確かめる。
    #[tokio::test]
    async fn existing_audit_rows_survive_the_0115_rebuild_and_heartbeat_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let old_set = migrations_before(dir.path(), 115);

        let db_path = dir.path().join("registry.sqlite3");
        let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
        let mut old = sqlx::migrate::Migrator::new(old_set.as_path())
            .await
            .unwrap();
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, \
             api_key_prefix_snapshot, tag_id, external_name_snapshot, action, result, \
             correlation_id, operator_claim) \
             VALUES ('rest', 7, 'mes', 'bh_abc', 10, 'line.t', 'write', 'ok', 'c-1', 'yamada')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO hub_write_audit (channel, actor_username, actor_id, actor_kind, \
             tag_id, external_name_snapshot, action, result) \
             VALUES ('admin_ui', 'admin', 1, 'account', 10, 'line.t', 'write', 'ok')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let pool = init_db(&db_path)
            .await
            .expect("an existing DB must take 0115 on the next startup");
        type Row = (
            i64,
            String,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id, channel, api_key_id, api_key_prefix_snapshot, correlation_id, \
             change_seq, actor_username FROM hub_write_audit ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    1,
                    "rest".to_string(),
                    Some(7),
                    Some("bh_abc".to_string()),
                    Some("c-1".to_string()),
                    Some(1),
                    None
                ),
                (
                    2,
                    "admin_ui".to_string(),
                    None,
                    None,
                    None,
                    Some(2),
                    Some("admin".to_string())
                ),
            ]
        );

        let heartbeat = "INSERT INTO hub_write_audit (channel, api_key_id, api_key_name_snapshot, \
             tag_id, external_name_snapshot, action, result) \
             VALUES ('rest', 7, 'mes', 10, 'line.t', ?, 'ok') RETURNING id";
        let id: i64 = sqlx::query_scalar(heartbeat)
            .bind("heartbeat")
            .fetch_one(&pool)
            .await
            .expect("action = 'heartbeat' is accepted from 0115");
        assert_eq!(id, 3, "AUTOINCREMENT continues after the copied ids");
        let seq: Option<i64> =
            sqlx::query_scalar("SELECT change_seq FROM hub_write_audit WHERE id = 3")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(seq, Some(3), "the insert trigger survives the rebuild");
        assert!(
            sqlx::query_scalar::<_, i64>(heartbeat)
                .bind("bogus")
                .fetch_one(&pool)
                .await
                .is_err(),
            "an unknown action is still refused"
        );
        // 0113 の CHECK（主体は API キーか管理 UI のどちらか）は残っている。
        assert!(
            sqlx::query(
                "INSERT INTO hub_write_audit (channel, api_key_id, tag_id, \
                 external_name_snapshot, action, result) \
                 VALUES ('admin_ui', 1, 10, 'line.t', 'heartbeat', 'ok')",
            )
            .execute(&pool)
            .await
            .is_err(),
            "the principal CHECK survives"
        );
        let indexes: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index' \
             AND tbl_name = 'hub_write_audit' AND name LIKE 'idx_%' ORDER BY name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            indexes,
            vec![
                "idx_hub_write_audit_actor_uid",
                "idx_hub_write_audit_change_seq",
                "idx_hub_write_audit_tag",
                "idx_hub_write_audit_ts"
            ]
        );
        pool.close().await;
    }

    /// 旧形式（記録テーブルが無いのに `users` か `settings` がある）は
    /// [`InitDbError::Legacy`] で拒否され、DB には何も足されない。
    #[tokio::test]
    async fn a_legacy_database_is_refused_without_being_touched() {
        for legacy_table in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY, username TEXT NOT NULL)",
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db_path = dir.path().join("registry.sqlite3");
            let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
            sqlx::query(legacy_table).execute(&pool).await.unwrap();
            pool.close().await;

            let err = init_db(&db_path)
                .await
                .expect_err("a legacy DB must be refused");
            match &err {
                InitDbError::Legacy(legacy) => assert_eq!(legacy.path, db_path),
                other => panic!("expected InitDbError::Legacy, got {other:?}"),
            }
            let message = err.to_string();
            assert!(message.contains("旧形式"), "{message}");
            assert!(
                message.contains(&db_path.display().to_string()),
                "{message}"
            );

            let pool = banto_storage::connect_sqlite(&db_path).await.unwrap();
            let tables: Vec<String> = sqlx::query_scalar(
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                 AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(tables.len(), 1, "nothing may be added: {tables:?}");
            pool.close().await;
        }
    }
    #[tokio::test]
    async fn publication_upgrades_existing_groups_without_creating_stop_rows() {
        let pool = banto_storage::connect_sqlite_memory().await.unwrap();
        let mut old = sqlx::migrate!("./migrations-sqlite");
        old.dangerous_set_table_name(MIGRATIONS_TABLE);
        old.run_to(118, &pool).await.unwrap();
        banto_tags::migrate(&pool).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO plc_connections (name, protocol) VALUES ('p', 'virtual');
             INSERT INTO collection_groups (name, plc_connection_id, period_ms) VALUES ('g', 1, 100);",
        ).execute(&pool).await.unwrap();

        run_migrations(&pool).await.unwrap();
        let count = || {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM hub_group_publication")
                .fetch_one(&pool)
        };
        assert_eq!(count().await.unwrap(), 0);
        assert!(
            sqlx::query("INSERT INTO hub_group_publication(group_id,route) VALUES(1,'ws')")
                .execute(&pool)
                .await
                .is_err()
        );
        sqlx::query("INSERT INTO hub_group_publication(group_id,route) VALUES(1,'rest')")
            .execute(&pool)
            .await
            .unwrap();
        run_migrations(&pool).await.unwrap();
        assert_eq!(count().await.unwrap(), 1);
        sqlx::query("DELETE FROM collection_groups WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(count().await.unwrap(), 0);
    }
}
