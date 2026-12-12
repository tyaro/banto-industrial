//! T17-2 スライス2（docs/hub/banto-hub-t17-design.md §3「T17-2」・P3、
//! docs/hub/banto-hub-desktop-plan.md §8.3）: UAC 昇格ヘルパー
//! `banto-hub-elev.exe`（`banto-hub-host` の `src/bin/banto-hub-elev.rs`）が呼ぶ実装本体。
//!
//! [`crate::service_operators`]（slice 1）はローカルグループ
//! `BantoHub Operators`への**メンバーシップ判定**だけを行い、グループ自体の
//! 作成・サービス ACL 付与は「次スライスへ引き継ぐ」としていた。このモジュール
//! がその引き継ぎ分を実装する。
//!
//! ## 固定アクション（[`ElevatedAction`]）
//!
//! `banto-hub-elev.exe <action> [args...]`が受け付けるのは次の15種類のみ -
//! フリーフォームのコマンド文字列は一切受け付けない（UAC 昇格した管理者
//! プロセスに任意コマンドを渡させないためのセキュリティ境界、実装指示の
//! 「固定アクション」要求そのもの）。**2026-08-31 追加の2種類
//! （`reset-password`/`revert-to-local-admin`）も同じ境界を維持したまま
//! 追加した** - 引数は個数・意味を固定した位置引数のみで、パスワード本体は
//! 引数に一切含めない（下記「ロックダウン回復アクション」節参照）。
//!
//! | action                      | 処理内容                                                              |
//! |------------------------------|------------------------------------------------------------------------|
//! | `setup-operators`            | ローカルグループ`BantoHub Operators`を（無ければ）作成し、指定ユーザー（省略時は現在の対話ユーザー）をメンバーに追加する。冪等 |
//! | `grant-service-acl`          | `[service-name]`（省略時は`BantoHub`）のサービス DACL に`BantoHub Operators`への限定 ACE を追加する（下記「SDDL」節・下部「S6 申し送りの follow-up」節） |
//! | `grant-profile-acl`          | profile ディレクトリ（`[username] [profile-id]`、両方省略時は現在の対話ユーザー・既定 profile）へ owner 用 DACL を付与する（[`crate::profile_acl`]、下記「profile ACL」節） |
//! | `service-install`            | [`crate::service_install::install`]（`banto-hub.exe`本体を対象）→`setup-operators`→`grant-service-acl`→`grant-profile-acl`（既定ユーザー・既定 profile）の順で実行 |
//! | `service-uninstall`          | [`crate::service_install::uninstall`]をそのまま呼ぶ                    |
//! | `autostart-enable`           | `WindowsServiceManager::set_auto_start(true)`                          |
//! | `autostart-disable`          | `WindowsServiceManager::set_auto_start(false)`                         |
//! | `reset-password`             | `<username> [profile-id]` - 対象 profile の DB を開き、指定ユーザーのパスワードを標準入力から読んだ新パスワードへ再設定する（下記「ロックダウン回復アクション」節） |
//! | `revert-to-local-admin`    | `[profile-id]` - 対象 profile をロックダウン済み→ローカル管理モードへ戻す（[`crate::local_admin::revert_to_local_admin`]、下記「ロックダウン回復アクション」節） |
//! | `prepare-sink-config`        | 引数なし - banto-hub-sink の設定ファイルの置き場 `%ProgramData%\BantoHub\sink\` を確かめ終えてから SYSTEM・Administrators だけに整え、中の設定ファイルの所有者・ACL を整え直し、`.example` を差し替える（[`crate::sink_config_prepare`]、#630 PR-2） |
//! | `prepare-hub-tls`            | `[--renew]` - Hub の loopback TLS の鍵と証明書を `%ProgramData%\BantoHub\tls\` に、作るのと同時に保護された DACL を付けて作る。既にあれば確かめて保つ（壊れている・期限切れ・片方だけ・露出していれば断る）。`--renew` で作り直す（[`crate::hub_tls_prepare`]、#644 PR1a） |
//! | prepare-lan-tls | --dns 名前・--ip IPv4（繰り返し可）と任意の --replace。LAN 専用の自己署名証明書を準備 |
//! | lan-tls-fingerprint | 引数なし。LAN 専用の証明書の指紋を表示 |
//! | `prepare-identity`           | `[--replace]` - 共通認証の発行元の鍵を準備する。作り直す場合だけ `--replace` を付ける |
//! | `identity-fingerprint`       | 引数なし。発行元の公開鍵の指紋を表示する |
//!
//! ## ロックダウン回復アクション（`reset-password`/`revert-to-local-admin`、
//! 2026-08-31 オーナー決定・docs/hub/tag-server-design.md §5.6 制約3/4）
//!
//! **背景**: §5.6 の「ロックダウンは UI・REST からは後戻りできない」設計は、
//! 裏を返すと「管理者パスワードを紛失した」「ロックダウンしたまま改造・
//! 再設定が必要になった」場面で詰む経路が必要ということでもある。
//! この2アクションは、その回復経路を「ローカルの管理者権限を持つ人
//! （＝機械の前に立てる人）」に限定して提供する（UAC 昇格必須 = ネットワーク
//! 越しには実行できない、既存7種類と同じ前提）。
//!
//! **パスワードの受け渡し方法（コマンドライン引数にしない理由）**:
//! `reset-password`はコマンドライン引数として新パスワードを受け取らない -
//! Windows では他ユーザーも`tasklist /v`・`Get-Process -IncludeUserName`・
//! WMI 等でプロセスの起動コマンドラインを読める場合があり、また
//! シェルの入力履歴（PowerShell の `Get-History`/`ConsoleHost_history.txt`
//! 等）にも残ってしまう。代わりに**標準入力から対話的に読む**
//! （[`windows_impl::read_password`]、コンソールのエコーを一時的に止めて
//! 画面にも極力残さない・確認のため2回入力させ不一致ならエラー）ことで、
//! プロセス一覧・シェル履歴のどちらにも新パスワードの平文が残らない。
//! ユーザー名（`username`）は秘密ではないため、他アクション同様に通常の
//! 位置引数で受け取る。
//!
//! **`revert_to_local_admin`を elev 限定にする理由**: 認証を一切要求しない
//! 状態へ戻す操作であり、UI・REST から実行できてしまうと「ロックダウンは
//! 後戻りできない」という§5.6の安全設計そのものが崩れる。UAC 昇格
//! （ローカル管理者トークンの同意）を要求する`banto-hub-elev.exe`だけに
//! 経路を閉じることで、「ネットワーク越しにローカル管理モードへ戻される」
//! 攻撃を構造的に排除する。[`crate::local_admin::revert_to_local_admin`]
//! （実行中の Hub プロセスを持たない呼び出し元向けの自由関数版 - doc comment
//! 参照）を、対象 profile の DB パスへ直接開いた `SqlitePool` で呼ぶ。
//!
//! **監査ログ**（§5.6 制約4「ローカル管理モードへの復帰は監査ログに記録する」）:
//! [`revert_to_local_admin_with_audit`]が、復帰の実行直後に
//! `crate::audit::AuditLogService`へ1行書き込む -
//! `actor_username`には**ローカル OS ユーザー名**
//! （[`windows_impl::current_user_name`]、UAC 昇格前後で実行アカウントは
//! 変わらない）を記録する。banto-hub のログインユーザー名ではない - この
//! 操作自体が「ログインを要求しない状態へ戻す」ものなので、アプリ側の
//! ログインアカウントという概念に頼れない（既存の`SYNTHETIC_ACTOR_ID`の
//! ような合成値でもなく、実際に操作した Windows アカウントを残すことに
//! 意味がある）。`origin`は既存の`"rest"`固定ではなく`"elev"`とした - REST
//! 経由ではない別プロセス・別経路からの操作であることが監査ログ上で
//! 区別できるようにするため（`crate::audit`モジュール doc の「origin は
//! transport-agnostic な`&str`」という設計に沿った拡張）。
//!
//! **確認プロンプト**: 既存7種類は非対話（確認なしで即実行）だが、この
//! 2アクションは実行前に何が起きるかを表示し、y/N の確認を求める
//! （[`windows_impl::confirm`]）- 既存の慣習からは外れるが、「パスワード
//! 再設定」「認証を外す」という取り返しにくい操作の性質上、実装指示が
//! 明示的に要求している。`revert-to-local-admin`はさらに「復帰後は
//! loopback バインドでないと次回起動できなくなる」（制約1が再び効く）
//! ことも確認プロンプトの前に警告表示する。
//!
//! **profile-id の扱い**: 両アクションとも末尾に任意の`[profile-id]`引数を
//! 取り、省略時は`grant-profile-acl`と同じく
//! [`crate::profile_paths::DEFAULT_PROFILE_ID`]を使う - 複数 profile
//! （desktop-plan §11の複数ライン運用）のどれを対象にするか明示できるよう
//! 既存の流儀を踏襲した。DB パスは
//! [`crate::profile_paths::resolve_profile_paths`]で解決し、DB ファイルが
//! 実在しない場合は「サイレントに新規空 DB を作ってしまう」
//! （`banto_storage::connect_sqlite`が`create_if_missing(true)`のため）事故を
//! 避けるために、開く前に存在確認する（[`ElevatedError::ProfileDbNotFound`]）。
//!
//! **中核処理の分離**: [`reset_user_password`]・
//! [`revert_to_local_admin_with_audit`]は`SqlitePool`を直接受け取る
//! 純粋な非同期関数で、`#[cfg(windows)]`を掛けていない -
//! Win32 コンソール入出力（パスワード入力・確認プロンプト）を一切含まない
//! ため、`crate::db::migrate_memory`を使って非 Windows でも
//! `cargo test`で検証できる（このモジュール doc「非 Windows ビルド」節と
//! 同じ考え方）。対話的な入出力・DB パス解決・UAC 前提の部分だけを
//! [`windows_impl`]・`run`の`#[cfg(windows)]`側に残した。
//!
//! ## profile ACL（`grant-profile-acl`が付与する権限）
//!
//! desktop-plan §11「データプロファイルと移行」の権限方針そのもの -
//! ACL 変更自体が UAC を要求するため、この固定アクションを新設した
//! （P3 に「グループ変更、profile owner 追加、ACL 変更は UAC を必要と
//! する」と明記済み）。実際の DACL 組み立ては[`crate::profile_acl`]が行う。
//! このモジュールが担うのは「`[username] [profile-id]`引数の省略時
//! デフォルト解決（現在の対話ユーザー／
//! [`crate::profile_paths::DEFAULT_PROFILE_ID`]）→ root 解決
//! （[`crate::profile_paths::resolve_hub_root`]、env
//! `BANTO_HUB_ROOT`/`ProgramData`/`XDG_DATA_HOME`/`HOME`）→
//! [`crate::profile_paths::resolve_profile_paths`]で`profile_dir`を得る」
//! までの配線だけである（[`windows_impl::grant_profile_acl`]参照）。
//!
//! ## SDDL（`grant-service-acl`が付与する権限）
//!
//! `BantoHub`サービスオブジェクトの**既存 DACL に追記する形**（丸ごと置換
//! しない - `QueryServiceObjectSecurity`→`GetSecurityDescriptorDacl`→
//! `SetEntriesInAclW`でマージ→`SetServiceObjectSecurity`、
//! [`banto_service_elev::grant_service_operators`]参照）で、`BantoHub Operators`グループの
//! SID に対して次の ACE のみを追加する:
//!
//! ```text
//! (A;;CCLCRPWP;;;<BantoHub-Operators-SID>)
//! ```
//!
//! - `CC` = `SERVICE_QUERY_CONFIG`
//! - `LC` = `SERVICE_QUERY_STATUS`
//! - `RP` = `SERVICE_START`
//! - `WP` = `SERVICE_STOP`
//!
//! （[`OPERATORS_SERVICE_ACL_SDDL_RIGHTS`]・[`OPERATORS_SERVICE_ACCESS_MASK`]
//! 参照）。**意図的に含めないもの**: `DC`(`SERVICE_CHANGE_CONFIG`)・
//! `SD`(`DELETE`)・`WD`(`WRITE_DAC`)・`WO`(`WRITE_OWNER`) - Operators は
//! サービスの起動/停止/状態照会のみを委任され、設定変更・削除・ACL 自体の
//! 変更・所有権変更はできない（実装指示の要求そのもの）。
//!
//! `SC_MANAGER_CONNECT`は SCM オブジェクト自体への接続権であり、個々の
//! サービスオブジェクトの DACL に含める性質のものではない（認証済み
//! ユーザーには既定で許可されている - `windows-service`クレートも
//! `ServiceManagerAccess::CONNECT`を無条件に要求できるのはこのため）ため、
//! このモジュールではサービス DACL への追加対象にしない。
//!
//! ## エラーハンドリング
//!
//! Win32 API 呼び出しの失敗は[`ElevatedError`]（thiserror、日本語メッセージ）
//! にマッピングする（共有 crate `banto-service-elev`のエラーは
//! [`map_elev_error`]で移す前と同じ文言の変種へ写す - 下の「#392 B3-3a」節）。[`crate::service_operators::OperatorsError`]・
//! [`crate::service_manager::ServiceManagerError`]は`#[from]`で包む
//! （前者は透過、後者の文言は`describe_service_error`で banto-hub の文言に
//! する。B2-4a）。
//!
//! ## 非 Windows ビルド
//!
//! banto-hub は Windows 専用製品だが、このワークスペース自体は非 Windows
//! でも`cargo check --workspace`が通る必要がある（`service_operators.rs`等と
//! 同じ事情）。[`ElevatedAction`]の enum・parse・[`ElevatedError`]は
//! プラットフォーム非依存だが、実際に Win32 API を呼ぶ関数
//! （[`setup_operators`]・[`grant_service_acl`]・[`run`]等）は
//! `#[cfg(windows)]`のみで提供する - 呼び出し元は`bin/banto-hub-elev.rs`の
//! `#[cfg(windows)] fn main()`のみで、非 Windows 側の`main`はそもそも
//! これらを呼ばない。
//!
//! ## S6 申し送りの follow-up（docs/hub/banto-hub-external-db-design.md §5.5・
//! §7 row S6、PR #313 レビュー指摘）: `grant-service-acl`のサービス名
//! パラメータ化
//!
//! S6（`service_manager.rs`の`WindowsServiceManager::for_service`汎化）で
//! デスクトップシェルが`BantoHubSink`の起動・停止を扱えるようになったが、
//! `grant-service-acl`（このモジュール）は`BantoHub`固定のままだった -
//! `BantoHubSink`の SCM オブジェクトには`BantoHub Operators`への ACE が
//! 一切付与されず、Operators（管理者ではない一般ユーザー）がシェルから
//! サイドカーを起動・停止しようとすると Win32 の`ERROR_ACCESS_DENIED`に
//! なっていた（`service_manager.rs`のモジュール doc「既知の制限」節に
//! 記載されていた gap）。
//!
//! この follow-up は[`grant_service_acl`]の実装本体を
//! [`grant_service_acl_for`]（サービス名を引数に取る）へ一般化し、
//! [`grant_service_acl`]自体は`grant_service_acl_for(crate::service_manager::
//! SERVICE_NAME)`の薄いラッパーにした - `BantoHub`向けの SDDL/ACE 組み立て
//! （[`OPERATORS_SERVICE_ACCESS_MASK`]・`SetEntriesInAclW`によるマージ等、
//! 上記「SDDL」節）は1バイトも変えていない。`ElevatedAction::GrantServiceAcl`
//! の CLI 引数も`[service-name]`（省略時は`BantoHub`）を受け付けるように
//! 拡張した（`run`の dispatch・`resolve_service_acl_target`参照）。
//!
//! **`apps/banto-hub-sink`はこの関数を直接呼ばない** -
//! `banto-hub-sink`はリリースバイナリを小さく保つ設計
//! （docs/hub/banto-hub-external-db-design.md §5.6「新規依存なし」）のため、
//! `banto-hub-core`（tonic/grpc・sqlx の postgres+sqlite・axum 等を抱える
//! 大きな crate）を本番依存に加えたくない。代わりに
//! `banto-hub-sink.exe grant-service-acl`サブコマンド
//! （`apps/banto-hub-sink/src/service.rs::grant_service_acl`）が、同じ MSI で
//! 隣にインストールされる`banto-hub-elev.exe`を子プロセスとして
//! `grant-service-acl BantoHubSink`引数付きで起動するだけ - Win32 の
//! SDDL/ACE コードはこのモジュールの実装1箇所のままで、サイドカー側は
//! 一切複製しない。
//!
//! ## #392 B3-3a: Win32 の部分を共有 crate `banto-service-elev`へ
//!
//! ChronoGazer の昇格ヘルパー（`chronogazer-elev.exe`、B3-3b）と同じ Win32 の
//! 呼び出しを使うため、次をこのモジュール（と[`crate::service_operators`]）
//! から共有 crate へ移した（2026-10-16 オーナー決定: 昇格する exe は製品ごと、
//! 共有するのは Win32 の部品だけ）:
//!
//! - ローカルグループの作成（`NetLocalGroupAdd`）→
//!   [`banto_service_elev::ensure_local_group`]
//! - 名前でのメンバーの追加（`NetLocalGroupAddMembers` level 3）→
//!   [`banto_service_elev::add_member_name`]
//! - サービス DACL への Operators の ACE（`QueryServiceObjectSecurity`→
//!   `SetEntriesInAclW`（`SET_ACCESS`）→`SetServiceObjectSecurity`）→
//!   [`banto_service_elev::grant_service_operators`]
//! - アクセス権の数値・SDDL の権利の文字列 →
//!   [`banto_service_elev::OPERATORS_SERVICE_ACCESS_MASK`]・
//!   [`banto_service_elev::OPERATORS_SERVICE_SDDL_RIGHTS`]
//!
//! **このモジュールに残したもの**（昇格の境界）: 固定アクション（#630 PR-2 で 10 個）
//! （[`ElevatedAction`]）、アクションごとの引数の検証（`run`）、手順の順序
//! （`service-install`の install → setup-operators → grant-service-acl →
//! grant-profile-acl）、グループ名と説明文（[`crate::service_operators::OPERATORS_GROUP`]）、
//! 既定のサービス名、利用者に見える文言（[`ElevatedError`]）、`GetUserNameW`・
//! コンソールの入出力、profile ACL（[`crate::profile_acl`]）。exe と
//! マニフェスト（`bin/banto-hub-elev.rs`・`banto-hub-elev.manifest`）も変えて
//! いない。挙動は不変: Win32 の呼び出しの順序・引数・「既に存在する」とみなす
//! 戻り値は移す前のまま、標準エラー出力の文言は[`map_elev_error`]で移す前と
//! 1 バイトも変えない（golden テスト`elev_error_wording_is_unchanged`）。
//! `banto-hub-sink`は従来どおり`banto-hub-elev.exe grant-service-acl BantoHubSink`
//! を子プロセスで呼ぶ（変更なし）。

use thiserror::Error;

/// `banto-hub-elev.exe <action>`が受け付ける固定アクション。
///
/// フリーフォームの文字列は受け付けない（[`ElevatedAction::parse`]は既知の
/// 15種類以外`None`を返す）- モジュール doc の「固定アクション」節参照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevatedAction {
    SetupOperators,
    GrantServiceAcl,
    GrantProfileAcl,
    ServiceInstall,
    ServiceUninstall,
    AutostartEnable,
    AutostartDisable,
    /// 2026-08-31 追加（モジュール doc「ロックダウン回復アクション」節）。
    ResetPassword,
    /// 2026-08-31 追加（同上）。
    RevertToLocalAdmin,
    /// #630 PR-2（2026-10-17）: banto-hub-sink の設定ファイルの置き場を整える
    /// （[`crate::sink_config_prepare`]）。引数なし。
    PrepareSinkConfig,
    /// #644 PR1a（2026-11-13）: Hub の loopback TLS の鍵と証明書を作る・確かめる
    /// （[`crate::hub_tls_prepare`]）。引数は無しか`--renew`だけ。
    PrepareHubTls,
    /// LAN 用の独立した TLS 身元を作成する。
    PrepareLanTls,
    /// LAN 用の証明書の指紋を確認する。
    LanTlsFingerprint,
    /// 共通認証の発行元の鍵を準備する。引数は無しか `--replace`。
    PrepareIdentity,
    /// 共通認証の発行元の公開鍵の指紋を表示する。引数なし。
    IdentityFingerprint,
}

impl ElevatedAction {
    pub const SETUP_OPERATORS: &'static str = "setup-operators";
    pub const GRANT_SERVICE_ACL: &'static str = "grant-service-acl";
    pub const GRANT_PROFILE_ACL: &'static str = "grant-profile-acl";
    pub const SERVICE_INSTALL: &'static str = "service-install";
    pub const SERVICE_UNINSTALL: &'static str = "service-uninstall";
    pub const AUTOSTART_ENABLE: &'static str = "autostart-enable";
    pub const AUTOSTART_DISABLE: &'static str = "autostart-disable";
    pub const RESET_PASSWORD: &'static str = "reset-password";
    pub const REVERT_TO_LOCAL_ADMIN: &'static str = "revert-to-local-admin";
    pub const PREPARE_SINK_CONFIG: &'static str = "prepare-sink-config";
    pub const PREPARE_HUB_TLS: &'static str = "prepare-hub-tls";
    pub const PREPARE_LAN_TLS: &'static str = "prepare-lan-tls";
    pub const LAN_TLS_FINGERPRINT: &'static str = "lan-tls-fingerprint";
    pub const PREPARE_IDENTITY: &'static str = "prepare-identity";
    pub const IDENTITY_FINGERPRINT: &'static str = "identity-fingerprint";

    /// [`ElevatedAction::as_str`]が返しうる全文字列 - CLI のヘルプ表示・
    /// エラーメッセージ用（`bin/banto-hub-elev.rs`参照）。
    pub const ALL_NAMES: [&'static str; 15] = [
        Self::SETUP_OPERATORS,
        Self::GRANT_SERVICE_ACL,
        Self::GRANT_PROFILE_ACL,
        Self::SERVICE_INSTALL,
        Self::SERVICE_UNINSTALL,
        Self::AUTOSTART_ENABLE,
        Self::AUTOSTART_DISABLE,
        Self::RESET_PASSWORD,
        Self::REVERT_TO_LOCAL_ADMIN,
        Self::PREPARE_SINK_CONFIG,
        Self::PREPARE_HUB_TLS,
        Self::PREPARE_LAN_TLS,
        Self::LAN_TLS_FINGERPRINT,
        Self::PREPARE_IDENTITY,
        Self::IDENTITY_FINGERPRINT,
    ];

    /// 大文字小文字を区別する完全一致のみ受け付ける（セキュリティ境界 -
    /// 曖昧な正規化をすると「一見それらしい別文字列」を誤って受理しかねない）。
    /// 一致しない場合は`None`（呼び出し元は「不明な action」として拒否する）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            Self::SETUP_OPERATORS => Some(Self::SetupOperators),
            Self::GRANT_SERVICE_ACL => Some(Self::GrantServiceAcl),
            Self::GRANT_PROFILE_ACL => Some(Self::GrantProfileAcl),
            Self::SERVICE_INSTALL => Some(Self::ServiceInstall),
            Self::SERVICE_UNINSTALL => Some(Self::ServiceUninstall),
            Self::AUTOSTART_ENABLE => Some(Self::AutostartEnable),
            Self::AUTOSTART_DISABLE => Some(Self::AutostartDisable),
            Self::RESET_PASSWORD => Some(Self::ResetPassword),
            Self::REVERT_TO_LOCAL_ADMIN => Some(Self::RevertToLocalAdmin),
            Self::PREPARE_SINK_CONFIG => Some(Self::PrepareSinkConfig),
            Self::PREPARE_HUB_TLS => Some(Self::PrepareHubTls),
            Self::PREPARE_LAN_TLS => Some(Self::PrepareLanTls),
            Self::LAN_TLS_FINGERPRINT => Some(Self::LanTlsFingerprint),
            Self::PREPARE_IDENTITY => Some(Self::PrepareIdentity),
            Self::IDENTITY_FINGERPRINT => Some(Self::IdentityFingerprint),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SetupOperators => Self::SETUP_OPERATORS,
            Self::GrantServiceAcl => Self::GRANT_SERVICE_ACL,
            Self::GrantProfileAcl => Self::GRANT_PROFILE_ACL,
            Self::ServiceInstall => Self::SERVICE_INSTALL,
            Self::ServiceUninstall => Self::SERVICE_UNINSTALL,
            Self::AutostartEnable => Self::AUTOSTART_ENABLE,
            Self::AutostartDisable => Self::AUTOSTART_DISABLE,
            Self::ResetPassword => Self::RESET_PASSWORD,
            Self::RevertToLocalAdmin => Self::REVERT_TO_LOCAL_ADMIN,
            Self::PrepareSinkConfig => Self::PREPARE_SINK_CONFIG,
            Self::PrepareHubTls => Self::PREPARE_HUB_TLS,
            Self::PrepareLanTls => Self::PREPARE_LAN_TLS,
            Self::LanTlsFingerprint => Self::LAN_TLS_FINGERPRINT,
            Self::PrepareIdentity => Self::PREPARE_IDENTITY,
            Self::IdentityFingerprint => Self::IDENTITY_FINGERPRINT,
        }
    }
}

impl std::fmt::Display for ElevatedAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// [`ElevatedAction::GrantServiceAcl`]が付与する Win32 サービスアクセス権の
/// ビットマスク（`SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS |
/// SERVICE_START | SERVICE_STOP`の数値そのもの、モジュール doc「SDDL」節
/// 参照）。#392 B3-3a から共有 crate の
/// [`banto_service_elev::OPERATORS_SERVICE_ACCESS_MASK`]（同じ数値）を指す -
/// windows-sys の定数と一致することはその crate の
/// `numeric_constants_match_windows_sys`（`#[cfg(windows)]`）が固定する。
pub const OPERATORS_SERVICE_ACCESS_MASK: u32 = banto_service_elev::OPERATORS_SERVICE_ACCESS_MASK;

/// 上記アクセス権を SDDL のサービス用アクセス権文字列で表したもの
/// （モジュール doc「SDDL」節参照、`CC`+`LC`+`RP`+`WP`）。
pub const OPERATORS_SERVICE_ACL_SDDL_RIGHTS: &str =
    banto_service_elev::OPERATORS_SERVICE_SDDL_RIGHTS;

/// [`ElevatedAction::GrantServiceAcl`]が実際に追加する ACE を表す SDDL
/// テンプレート - `{sid}`の部分は実行時に解決した`BantoHub Operators`の
/// SID（`S-1-5-21-...`形式）に置き換わる。**このモジュールは実際には
/// `ConvertStringSecurityDescriptorToSecurityDescriptorW`でこの文字列を
/// パースするのではなく**、[`banto_service_elev::grant_service_operators`]が
/// `EXPLICIT_ACCESS_W`+`SetEntriesInAclW`で同じ内容の ACE を直接組み立てる
/// （SID は実行時解決が必要なため、静的な SDDL 文字列に埋め込めない -
/// モジュール doc参照）。この定数はドキュメント・監査用の表現。
pub const OPERATORS_SERVICE_ACL_SDDL_TEMPLATE: &str = "(A;;CCLCRPWP;;;{sid})";

/// このモジュールの操作の失敗モード。
#[derive(Debug, Error)]
pub enum ElevatedError {
    /// CLI 引数の個数・組み合わせが不正（`bin/banto-hub-elev.rs`からの
    /// 呼び出しで発生しうる - `run`が action ごとの引数個数を検証する）。
    #[error("banto-hub-elev: 引数が不正です: {0}")]
    InvalidArgs(String),
    /// `std::env::current_exe()`（自身の実行ファイルパス取得）の失敗。
    #[error("banto-hub-elev: 自身の実行ファイルパスの取得に失敗しました: {0}")]
    CurrentExePathFailed(String),
    /// 登録する`banto-hub.exe`が Program Files（x86 を含む）の外にある（#973）。LocalSystem の
    /// サービスとして一般の利用者が書き換えられる場所の exe を登録すると、その場所に書ける
    /// 誰もが SYSTEM の権限を得るため、登録の前に止める。Program Files の場所が分からない
    /// ときも止める。
    #[error(
        "banto-hub-elev: {0} は Program Files の外にあります。一般の利用者が書き換えられる場所の exe を LocalSystem のサービスとして使うと権限の昇格に使われるため、止めます（C:\\Program Files\\BantoHub\\ に置いた banto-hub-elev.exe を実行してください）"
    )]
    ExeOutsideProgramFiles(String),
    /// Program Files の場所が 1 つも確かめられない（正規化後に空）ため止める（#973）。
    #[error("banto-hub-elev: Program Files の場所を確かめられないため、サービスの登録を止めます")]
    ProgramFilesUnavailable,
    /// 隣の`banto-hub.exe`が無い・読めない（正規化の失敗、#973）。
    #[error("banto-hub-elev: 隣の banto-hub.exe が見つからないか読めません（{0}）。インストール先の banto-hub-elev.exe を実行してください")]
    SiblingExeUnavailable(String),
    /// `GetUserNameW`（現在の対話ユーザー名取得）の失敗。
    #[error(
        "banto-hub-elev: 現在の対話ユーザー名の取得に失敗しました (GetUserNameW, os error {0})"
    )]
    CurrentUserLookupFailed(u32),
    /// `NetLocalGroupAdd`が`NERR_GroupExists`(2223)・`ERROR_ALIAS_EXISTS`
    /// (1379)以外の理由で失敗した - どちらも「グループが既に存在する」を
    /// 意味する Win32 の戻り値だが、実機検証で環境によって後者が返る
    /// ケースを確認したため両方を成功として扱う
    /// （`create_group_if_missing`・`banto_service_elev::classify_group_add_status`参照）。
    #[error(
        "banto-hub-elev: ローカルグループ '{group}' の作成に失敗しました (NetLocalGroupAdd, status {status})"
    )]
    CreateGroupFailed { group: String, status: u32 },
    /// `NetLocalGroupAddMembers`が`NERR_UserInGroup`(2236)・
    /// `ERROR_MEMBER_IN_ALIAS`(1378)以外の理由で失敗した（典型例: 指定
    /// ユーザーが存在しない = `NERR_UserNotFound`）。どちらも「既に
    /// メンバーである」を意味する Win32 の戻り値 -
    /// `add_member_if_missing`・`banto_service_elev::classify_member_add_status`参照。
    #[error(
        "banto-hub-elev: ユーザー '{user}' をグループ '{group}' に追加できませんでした (NetLocalGroupAddMembers, status {status})"
    )]
    AddMemberFailed {
        user: String,
        group: String,
        status: u32,
    },
    /// `grant-service-acl`実行時点で`BantoHub Operators`グループが未作成
    /// （`setup-operators`を先に実行する必要がある）。
    #[error(
        "banto-hub-elev: グループ '{0}' がまだ作成されていません。先に setup-operators を実行してください"
    )]
    OperatorsGroupNotFound(String),
    /// `OpenSCManagerW`の失敗。
    #[error("banto-hub-elev: Service Control Manager への接続に失敗しました (os error {0})")]
    OpenScmFailed(u32),
    /// `OpenServiceW`の失敗。
    #[error("banto-hub-elev: サービス '{service}' のオープンに失敗しました (os error {os_error})")]
    OpenServiceFailed { service: String, os_error: u32 },
    /// `QueryServiceObjectSecurity`の失敗。
    #[error(
        "banto-hub-elev: サービス '{service}' のセキュリティ記述子取得に失敗しました (QueryServiceObjectSecurity, os error {os_error})"
    )]
    QuerySecurityFailed { service: String, os_error: u32 },
    /// `GetSecurityDescriptorDacl`の失敗。
    #[error(
        "banto-hub-elev: 既存 DACL の取得に失敗しました (GetSecurityDescriptorDacl, os error {0})"
    )]
    GetDaclFailed(u32),
    /// `SetEntriesInAclW`の失敗（戻り値そのものが`WIN32_ERROR`）。
    #[error("banto-hub-elev: ACL への ACE 追加に失敗しました (SetEntriesInAclW, status {0})")]
    SetEntriesInAclFailed(u32),
    /// `InitializeSecurityDescriptor`の失敗。
    #[error(
        "banto-hub-elev: セキュリティ記述子の初期化に失敗しました (InitializeSecurityDescriptor, os error {0})"
    )]
    InitializeSecurityDescriptorFailed(u32),
    /// `SetSecurityDescriptorDacl`の失敗。
    #[error("banto-hub-elev: DACL の設定に失敗しました (SetSecurityDescriptorDacl, os error {0})")]
    SetSecurityDescriptorDaclFailed(u32),
    /// `SetServiceObjectSecurity`の失敗。
    #[error(
        "banto-hub-elev: サービス '{service}' へのセキュリティ記述子適用に失敗しました (SetServiceObjectSecurity, os error {os_error})"
    )]
    SetServiceSecurityFailed { service: String, os_error: u32 },
    /// [`crate::service_operators`]側のエラーをそのまま透過する
    /// （`lookup_account_sid`の再利用元、モジュール doc参照）。
    #[error(transparent)]
    Operators(#[from] crate::service_operators::OperatorsError),
    /// [`crate::service_manager`]側のエラーを包む
    /// （`autostart-enable`/`autostart-disable`が使う）。文言は
    /// [`crate::service_manager::describe_service_error`]で banto-hub の
    /// 従来の文言にする（#392 B2-4a で共有 crate の`Display`が中立になった
    /// ため、以前の`#[error(transparent)]`のままでは文言が変わる）。
    #[error("{}", crate::service_manager::describe_service_error(.0))]
    ServiceManager(#[from] crate::service_manager::ServiceManagerError),
    /// profile-id が不正（[`crate::profile_paths::validate_profile_id`]が拒否する文字列）。
    #[error(transparent)]
    ProfileId(#[from] crate::profile_paths::ProfileIdError),
    /// `grant-profile-acl`（と`service-install`の最後の手順）が確かめで断った・書き直せ
    /// なかった（#626。理由の行は[`crate::profile_grant`]が先に出している）。
    #[error("banto-hub-elev: '{0}' を中止しました（理由は上の行）")]
    ProfileAclRefused(&'static str),
    /// `prepare-sink-config` が確かめで断った・書けなかった（#630 PR-2。理由の行は
    /// [`crate::sink_config_prepare`] が先に出している）。
    #[error(
        "banto-hub-elev: '{}' を中止しました（理由は上の行）",
        ElevatedAction::PREPARE_SINK_CONFIG
    )]
    SinkConfigRefused,
    /// `prepare-hub-tls` が確かめで断った・書けなかった（#644 PR1a。理由の行は
    /// [`crate::hub_tls_prepare`] が先に出している）。
    #[error(
        "banto-hub-elev: '{}' を中止しました（理由は上の行）",
        ElevatedAction::PREPARE_HUB_TLS
    )]
    HubTlsRefused,
    /// LAN の証明書の読み込み・準備に失敗した。
    #[error("banto-hub-elev: LAN TLS: {0}")]
    LanTls(String),
    /// `reset-password`・`revert-to-local-admin`の対象の profile を決められない
    /// （profile-id の許可リスト・マシンの環境のルート。#626 の論点 8）。
    #[error(transparent)]
    ProfileTarget(#[from] crate::profile_grant::TargetError),
    /// 対象の profile の DB の手前（`config`など）がジャンクション・ハードリンク・本当の
    /// パスの不一致などで使えない（#626 PR-B の監査 B-5。DB を開かない）。
    #[error("banto-hub-elev: {0}")]
    ProfileTargetUnsafe(String),
    /// `reset-password`・`revert-to-local-admin`の対象の profile が使用中（Hub のサービスか
    /// アプリが profile の mutex を持っている。#661 661-3。稼働中の DB を開かない）。文言は
    /// `grant-profile-acl`の使用中と同じ形。
    #[error(
        "banto-hub-elev: profile '{id}' は使用中です（Hub のサービスかアプリが開いています - {mutex}）。サービスとアプリを止めてから、もう一度実行してください。何も変えていません",
        mutex = crate::profile_paths::mutex_name(.id)
    )]
    ProfileInUse { id: String },
    /// `reset-password`/`revert-to-local-admin`対象 profile の DB
    /// （`crate::db::init_db`）・アプリ層サービス（`UsersService`/
    /// `LocalAdminService`/`AuditLogService`）から返るエラーをそのまま
    /// 透過する（モジュール doc「ロックダウン回復アクション」節参照）。
    #[error(transparent)]
    Db(#[from] banto_core::BantoError),
    /// 対象 profile の DB を`crate::db::init_db`で開けなかった。旧形式
    /// （2026-10-02 のスキーマ整理より前）の DB は`crate::db::InitDbError::Legacy`で、メッセージに
    /// DB のパスと対処（削除または退避）を含む（`crate::db`のモジュール doc
    /// 「旧形式の DB の拒否」）。
    #[error(transparent)]
    InitDb(#[from] crate::db::InitDbError),
    /// `reset-password`の対象ユーザーが`users`テーブルに存在しない
    /// （[`crate::users::UsersService::get_by_username`]が`None`を返した）。
    /// パスワードを紛失した状況での操作なので、「どのユーザー名を
    /// 打ち間違えたか」がすぐ分かるよう明確なエラーにする。
    #[error("banto-hub-elev: ユーザー '{0}' は存在しません")]
    UserNotFound(String),
    /// 対象 profile の DB ファイルが存在しない
    /// （[`crate::profile_paths::resolve_profile_paths`]が返す`db_path`）。
    /// `banto_storage::connect_sqlite`は`create_if_missing(true)`なので、
    /// 存在確認せずに開くと「間違った profile-id を指定したのに気づかず
    /// 空の新規 DB を作ってしまい、直後の 'ユーザーが存在しない' エラーで
    /// 原因を誤解する」事故になりうる - それを避けるための事前チェック
    /// （モジュール doc「profile-id の扱い」節参照）。
    #[error(
        "banto-hub-elev: profile のデータベースが見つかりません: {0} \
         （profile-id の指定が正しいか確認してください）"
    )]
    ProfileDbNotFound(std::path::PathBuf),
    /// 確認プロンプト（[`windows_impl::confirm`]）でユーザーが承諾しなかった
    /// （`y`/`yes`以外を入力した）- パスワード再設定・ローカル管理モード復帰は
    /// 取り返しにくい操作のため、実装指示により確認必須にしている
    /// （モジュール doc「確認プロンプト」節参照）。
    #[error("banto-hub-elev: 確認が得られなかったため中止しました")]
    ConfirmationDeclined,
    /// `reset-password`で2回入力した新パスワードが一致しなかった
    /// （[`windows_impl::read_password`]でエコーを止めて読むため、
    /// 誤入力に気づけるよう2回入力させて突き合わせている）。
    #[error("banto-hub-elev: 入力した新しいパスワードが一致しません")]
    PasswordMismatch,
    /// 標準入力からのパスワード読み取り（コンソールのエコー抑止含む）に
    /// 失敗した - パイプ経由の自動化等、対話コンソールでない標準入力を
    /// 想定していないため、失敗時は素直にエラーにする
    /// （モジュール doc「パスワードの受け渡し方法」節参照）。
    #[error("banto-hub-elev: 標準入力からの読み取りに失敗しました: {0}")]
    ConsoleIoFailed(String),
    /// DB 操作用の tokio ランタイム起動（`tokio::runtime::Runtime::new`、
    /// `bin/banto-hub.rs`と同じパターン）に失敗した。
    #[error("banto-hub-elev: 非同期ランタイムの起動に失敗しました: {0}")]
    RuntimeStartFailed(String),
    /// 共有 crate（`banto-service-elev`）のエラーのうち、banto-hub の経路からは
    /// 返らないもの（SID で渡すメンバーの追加の`InvalidSid`・`ConvertSid`）。
    /// [`map_elev_error`]の写しを網羅にするための変種（#392 B3-3a）。
    #[error("banto-hub-elev: {0}")]
    Elev(banto_service_elev::ElevError),
}

/// `banto-hub-elev`の出力の頭（`banto-hub-elev: `）。
const ELEV_PREFIX: &str = "banto-hub-elev: ";

/// 失敗したときに`banto-hub-elev`が標準エラー出力へ出す最後の 1 行（純関数。#642、#641 の
/// 実機確認の Nit 6）。[`ElevatedError`] のほとんどの文言は既に`banto-hub-elev: `で始まる
/// ので、そのときはそのまま出す（以前は bin が`banto-hub-elev: {err}`で出していて、頭が
/// 二重になっていた - `banto-hub-elev: banto-hub-elev: 'grant-profile-acl' を中止しました…`）。
/// 頭の無い文言（`#[error(transparent)]`で包んだ`ProfileIdError`・DB のエラーなど）にだけ
/// 付ける。
pub fn failure_line(err: &ElevatedError) -> String {
    let text = err.to_string();
    if text.starts_with(ELEV_PREFIX) {
        text
    } else {
        format!("{ELEV_PREFIX}{text}")
    }
}

/// 共有 crate `banto-service-elev` のエラー（中立な文言）を、移す前と同じ
/// 文言の[`ElevatedError`]へ写す（#392 B3-3a）。`banto-hub-elev`の標準エラー
/// 出力（[`failure_line`]）の文言は移す前と 1 バイトも変わらない
/// （`elev_error_wording_is_unchanged`の golden テスト）。
/// 呼ぶのは Windows だけの経路とテストなので、それ以外では作らない（Linux の
/// clippy の `dead_code`）。
#[cfg(any(windows, test))]
pub(crate) fn map_elev_error(err: banto_service_elev::ElevError) -> ElevatedError {
    use banto_service_elev::ElevError as E;
    match err {
        E::LookupAccountName { .. } | E::CheckTokenMembership { .. } => {
            ElevatedError::Operators(crate::service_operators::OperatorsError::from_elev(err))
        }
        E::CreateGroup { group, status } => ElevatedError::CreateGroupFailed { group, status },
        E::AddMember {
            member,
            group,
            status,
        } => ElevatedError::AddMemberFailed {
            user: member,
            group,
            status,
        },
        E::GroupNotFound(group) => ElevatedError::OperatorsGroupNotFound(group),
        E::OpenScm(os_error) => ElevatedError::OpenScmFailed(os_error),
        E::OpenService { service, os_error } => {
            ElevatedError::OpenServiceFailed { service, os_error }
        }
        E::QuerySecurity { service, os_error } => {
            ElevatedError::QuerySecurityFailed { service, os_error }
        }
        E::GetDacl(os_error) => ElevatedError::GetDaclFailed(os_error),
        E::SetEntriesInAcl(status) => ElevatedError::SetEntriesInAclFailed(status),
        E::InitializeSecurityDescriptor(os_error) => {
            ElevatedError::InitializeSecurityDescriptorFailed(os_error)
        }
        E::SetSecurityDescriptorDacl(os_error) => {
            ElevatedError::SetSecurityDescriptorDaclFailed(os_error)
        }
        E::SetServiceSecurity { service, os_error } => {
            ElevatedError::SetServiceSecurityFailed { service, os_error }
        }
        other @ (E::InvalidSid(_) | E::ConvertSid { .. }) => ElevatedError::Elev(other),
    }
}

/// [`ElevatedAction::SetupOperators`]の本体（`user`省略時は現在の対話
/// ユーザー、[`windows_impl::current_user_name`]参照）。冪等 - グループ・
/// メンバーシップが既に存在していてもエラーにしない。
#[cfg(windows)]
pub fn setup_operators(user: Option<&str>) -> Result<(), ElevatedError> {
    windows_impl::setup_operators(user)
}

/// [`ElevatedAction::GrantServiceAcl`]の本体（`BantoHub`固定）。モジュール
/// doc「SDDL」節参照 - [`grant_service_acl_for`]の薄いラッパー（モジュール
/// doc「S6 申し送りの follow-up」節参照）。`banto-hub-elev.exe
/// grant-service-acl`（引数無し）はこの関数を呼ぶ。付ける ACE は S6 以前と同じ。
/// 結果（足した・既にある など）を返し、呼び出し側が 1 行出す（#658）。
#[cfg(windows)]
pub fn grant_service_acl() -> Result<banto_service_elev::ServiceAclOutcome, ElevatedError> {
    grant_service_acl_for(crate::service_manager::SERVICE_NAME)
}

/// [`ElevatedAction::GrantServiceAcl`]の一般化版本体（モジュール doc「S6
/// 申し送りの follow-up」節参照）。`service_name`で指定した任意のサービス
/// （`BantoHub`・`BantoHubSink`等）へ、[`grant_service_acl`]と全く同じ
/// SDDL/ACE（[`OPERATORS_SERVICE_ACCESS_MASK`]・
/// [`OPERATORS_SERVICE_ACL_SDDL_TEMPLATE`]）を付与する - 対象サービスが
/// 異なるだけで、ACE の中身（`BantoHub Operators`への
/// query-config/query-status/start/stop のみ許可）は完全に同一。
#[cfg(windows)]
pub fn grant_service_acl_for(
    service_name: &str,
) -> Result<banto_service_elev::ServiceAclOutcome, ElevatedError> {
    windows_impl::grant_service_acl_for(service_name)
}

/// [`ElevatedAction::GrantProfileAcl`]の本体（`user`/`profile_id`省略時は
/// それぞれこのプロセスのトークンの利用者／[`crate::profile_paths::DEFAULT_PROFILE_ID`]、
/// モジュール doc「profile ACL」節参照）。確かめ（[`crate::profile_grant::preflight`]）を
/// 全部通してから書き直す（[`crate::profile_grant::grant_profile_acl`]）。
#[cfg(windows)]
pub fn grant_profile_acl(
    user: Option<&str>,
    profile_id: Option<&str>,
) -> Result<(), ElevatedError> {
    use crate::profile_grant::{self, win::WindowsHubElevOps};
    let ops = WindowsHubElevOps;
    let mut out = print_line;
    profile_grant::preflight(&ops, user, profile_id, &mut out)
        .and_then(|pre| profile_grant::grant_profile_acl(&ops, &pre, &mut out))
        .map_err(|_| ElevatedError::ProfileAclRefused(ElevatedAction::GRANT_PROFILE_ACL))
}

/// `grant-service-acl`の結果を利用者に出す 1 行にする（純関数。#658）。「足しました」は
/// 実際に足したときだけ。2 回目以降（ACE が既にある）は「既にあります」、別の権利の ACE を
/// 置き換えたときは「置き換えました」、ACE は既にあるが DACL の並びが正規でなかったときは
/// 「整え直しました」と出し分ける。
pub fn grant_service_acl_line(
    service_name: &str,
    outcome: banto_service_elev::ServiceAclOutcome,
) -> banto_service_control::ConsoleLine {
    let group = crate::service_operators::OPERATORS_GROUP.name;
    let body = banto_service_elev::grant_service_acl_message(outcome, service_name, group);
    let text = format!("banto-hub-elev: {body}");
    banto_service_control::ConsoleLine::Stdout(text)
}

/// 行を標準出力・標準エラー出力へすぐ出す。
#[cfg(windows)]
fn print_line(line: banto_service_control::ConsoleLine) {
    match line {
        banto_service_control::ConsoleLine::Stdout(text) => println!("{text}"),
        banto_service_control::ConsoleLine::Stderr(text) => eprintln!("{text}"),
    }
}

// --- ロックダウン回復アクションの中核処理（Win32 非依存・非 Windows でも
// `cargo test`可能、モジュール doc「中核処理の分離」節参照） -------------

/// [`ElevatedAction::ResetPassword`]の中核処理。対象 profile の`users`
/// テーブルから`username`を引き、[`crate::users::UsersService::reset_password`]
/// （既存の`hash_password`をそのまま使う - 独自実装はしない）でパスワードを
/// 更新する。ユーザーが存在しなければ[`ElevatedError::UserNotFound`]。
///
/// コンソール入出力（パスワードの対話入力・確認プロンプト）を一切含まない
/// 薄いラッパーなので`#[cfg(windows)]`を掛けていない - `pool`は呼び出し元
/// （実プロセスでは[`reset_password_action`]、テストでは
/// `crate::db::migrate_memory`）が用意する。
pub async fn reset_user_password(
    pool: &sqlx::SqlitePool,
    username: &str,
    new_password: &str,
) -> Result<(), ElevatedError> {
    let users = crate::users::UsersService::new(crate::db::Db::Sqlite(pool.clone()));
    let target = users
        .get_by_username(username)
        .await?
        .ok_or_else(|| ElevatedError::UserNotFound(username.to_string()))?;
    users.reset_password(target.id, new_password).await?;
    Ok(())
}

/// [`ElevatedAction::RevertToLocalAdmin`]の中核処理。
/// [`crate::local_admin::revert_to_local_admin`]（実行中の Hub
/// プロセスを持たない呼び出し元向けの自由関数版、`local_admin.rs`の
/// doc comment参照）を呼んだ直後に、監査ログへ1行記録する（§5.6 制約4
/// 「ローカル管理モードへの復帰は監査ログに記録する」・モジュール doc
/// 「監査ログ」節）。
///
/// `actor`には呼び出し元が解決した**ローカル OS ユーザー名**を渡す
/// （banto-hub のログインユーザー名ではない - モジュール doc「監査ログ」
/// 節参照）。監査ログの書き込みが失敗した場合はこの関数自体もエラーを
/// 返す（`crate::audit::AuditLogService::record`の「失敗しても呼び出し元の
/// 操作は失敗させない」fire-and-forget方針ではなく`try_record`を使う） -
/// 「必ず記録する」という制約4の要求に対しては、書き込み失敗を握り潰して
/// 記録漏れに気づけなくなる方が、操作自体がエラーで止まるより危険だと
/// 判断したため。
///
/// コンソール入出力を含まないため`#[cfg(windows)]`を掛けていない -
/// [`reset_user_password`]と同じ理由（モジュール doc「中核処理の分離」節）。
pub async fn revert_to_local_admin_with_audit(
    pool: &sqlx::SqlitePool,
    actor: &str,
) -> Result<(), ElevatedError> {
    crate::local_admin::revert_to_local_admin(pool).await?;

    let audit = crate::audit::AuditLogService::new(crate::db::Db::Sqlite(pool.clone()));
    audit
        .try_record(crate::audit::AuditEntry {
            actor_username: Some(actor),
            actor_id: None,
            actor_uid: None,
            actor_kind: Some(crate::audit::ACTOR_KIND_CLI),
            // アプリ側のロール概念に対応する値が無い（ログインを要求しない
            // 状態へ戻す操作そのものなので、ロールを引けるログイン
            // セッションが存在しない） - `None`のままにする
            // （`crate::audit`は`actor_role: None`を「未認証イベント」で
            // 許容済み、`login_failed`の既存例と同じ扱い）。
            actor_role: None,
            action: "local_admin_revert",
            resource: "local_admin",
            entity_id: None,
            detail: Some(serde_json::json!({
                "via": "banto-hub-elev.exe",
                "note": "ロックダウン済み→ローカル管理モードへ復帰（要 loopback バインド）",
            })),
            // REST 経由の操作は`crate::rest`が一律`"rest"`を使うが、これは
            // 別プロセス・UAC 昇格経由の操作なので区別できる値にする
            // （モジュール doc「監査ログ」節）。
            origin: "elev",
            result: "ok",
        })
        .await?;
    Ok(())
}

/// `banto-hub-elev.exe`と同じディレクトリにあるはずの`banto-hub.exe`の
/// パスを組み立てる（`service-install`/`autostart-enable`/
/// `autostart-disable`が「登録対象の実行ファイル」として使う - 両バイナリは
/// 同じ`cargo build`出力先ディレクトリにインストールされる前提。
/// `service_install.rs`のモジュール doc・`service_manager.rs`の
/// `WindowsServiceManager`構造体 doc「`set_auto_start`の制約」参照）。
///
/// **Program Files（x86 を含む）の外なら [`ElevatedError::ExeOutsideProgramFiles`] で止める**
/// （#973。ChronoGazer の elev の`is_inside_program_files`と同じ考え方）。比べる前に、
/// `banto-hub.exe`と Program Files の各パスを [`normalize_existing`] でそろえる（`current_exe()`
/// は読み込みに使われた表記を返すので、8.3 の短い名前・`\\?\`付きで起動しても、正しい配置を
/// 断らない。ジャンクションで外へ向けた配置は、解決した先が外なので断る）。**SCM に登録する
/// のも正規化した後のパス**（確かめたパスと登録するパスを同じにし、`\\?\`を ImagePath に
/// 入れない）。`banto-hub.exe`が無い・正規化できないときは止める。
#[cfg(windows)]
fn sibling_banto_hub_exe_path() -> Result<std::path::PathBuf, ElevatedError> {
    let current_exe = std::env::current_exe()
        .map_err(|err| ElevatedError::CurrentExePathFailed(err.to_string()))?;
    let dir = current_exe.parent().ok_or_else(|| {
        ElevatedError::CurrentExePathFailed(
            "実行ファイルの親ディレクトリを取得できませんでした".to_string(),
        )
    })?;
    let exe = dir.join("banto-hub.exe");
    let exe = normalize_existing(&exe)
        .map_err(|err| ElevatedError::SiblingExeUnavailable(format!("{}: {err}", exe.display())))?;
    // 正規化できなかった Program Files の場所は候補から外す（全部外れたら空 = 止める側）。
    let dirs: Vec<std::path::PathBuf> = banto_safe_root::guard::win::program_files_dirs()
        .iter()
        .filter_map(|dir| normalize_existing(dir).ok())
        .collect();
    ensure_inside_program_files(&exe, &dirs)?;
    Ok(exe)
}

/// 実在するパスを`std::fs::canonicalize`（長い名前・ジャンクション等の解決）で正規化し、
/// 先頭の`\\?\`（UNC は`\\?\UNC\`→`\\`）を外す。`exe`側と Program Files 側を同じ関数に
/// 通して表記をそろえる。
#[cfg(windows)]
fn normalize_existing(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    std::fs::canonicalize(path).map(|p| strip_verbatim_prefix(&p))
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: &std::path::Path) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        std::path::PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        std::path::PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// `exe` が Program Files（`program_files_dirs`のどれか。x86 を含む）の**中**にあるか
/// （純関数。表記の比較だけ - 呼び出し側で正規化済みであること。要素の境界で比べ、
/// 大文字小文字は無視。Program Files そのものは外）。場所が 1 つも分からなければ`false`
/// （止める側）。
#[cfg(windows)]
fn is_inside_program_files(
    exe: &std::path::Path,
    program_files_dirs: &[std::path::PathBuf],
) -> bool {
    use banto_safe_root::guard;
    program_files_dirs
        .iter()
        .any(|dir| guard::is_same_or_inside(exe, dir) && !guard::paths_match(exe, dir))
}

/// [`is_inside_program_files`]が`false`なら [`ElevatedError::ExeOutsideProgramFiles`]。
#[cfg(windows)]
fn ensure_inside_program_files(
    exe: &std::path::Path,
    program_files_dirs: &[std::path::PathBuf],
) -> Result<(), ElevatedError> {
    if program_files_dirs.is_empty() {
        Err(ElevatedError::ProgramFilesUnavailable)
    } else if is_inside_program_files(exe, program_files_dirs) {
        Ok(())
    } else {
        Err(ElevatedError::ExeOutsideProgramFiles(
            exe.display().to_string(),
        ))
    }
}

/// [`ElevatedAction::ServiceInstall`]の本体 - **登録の前に**`grant-profile-acl`の
/// 純粋な確かめ（既定ユーザー・既定 profile・マシンの環境のルート、
/// [`crate::profile_grant::preflight`]）を済ませ、通らなければ何も登録しない（#626。
/// ChronoGazer の B4 と同じ）。その後`banto-hub.exe`を対象に
/// [`crate::service_install::install`]を呼び、`setup-operators`→
/// `grant-service-acl`→`grant-profile-acl`（同じ確かめた値）を続けて実行する
/// （[`crate::profile_grant::service_install`]）。`grant-profile-acl`を新規
/// インストール時点で流しておくことで、初回起動が Desktop/Service
/// どちらであっても「LocalSystem 作成 profile が readonly になる」実機
/// バグ（docs/hub/banto-hub-t16-design.md §3 実機メモ）を未然に防ぐ。上書きインストール
/// でも既存の profile を保護された DACL へ書き直す（足していく意味は保つ - 論点 4）。
///
/// `service_install::install`自体は失敗時に`eprintln!`案内の上で
/// `std::process::exit(1)`する（`service_install.rs`のモジュール doc
/// 「挙動は一切変えていない」参照）- そのため、このファイルの`Result`は
/// 実質的に「登録の前の確かめ・install 成功後の setup-operators/grant-service-acl/
/// grant-profile-acl の失敗」だけを表す。
#[cfg(windows)]
fn service_install_and_delegate() -> Result<(), ElevatedError> {
    use crate::profile_grant::{self, win::WindowsHubElevOps, ServiceInstallError};
    let exe_path = sibling_banto_hub_exe_path()?;
    let mut out = print_line;
    profile_grant::service_install(
        &WindowsHubElevOps,
        || {
            crate::service_install::install(Some(&exe_path));
            setup_operators(None)?;
            let outcome = grant_service_acl()?;
            print_line(grant_service_acl_line(
                crate::service_manager::SERVICE_NAME,
                outcome,
            ));
            Ok(())
        },
        &mut out,
    )
    .map_err(|error| match error {
        ServiceInstallError::Refused => {
            ElevatedError::ProfileAclRefused(ElevatedAction::SERVICE_INSTALL)
        }
        ServiceInstallError::Register(error) => error,
    })
}

/// [`ElevatedAction::ServiceUninstall`]の本体 -
/// [`crate::service_install::uninstall`]への単純な委譲
/// （`BantoHub Operators`グループ自体・サービス以外の ACL 変更は
/// このスライスのスコープ外 - 実装指示「service-uninstall — reuse
/// win_service::uninstall」のとおり）。
#[cfg(windows)]
fn service_uninstall_delegate() -> Result<(), ElevatedError> {
    crate::service_install::uninstall();
    Ok(())
}

/// [`ElevatedAction::AutostartEnable`]/[`ElevatedAction::AutostartDisable`]の
/// 本体。`WindowsServiceManager::set_auto_start`（`service_manager.rs`）を
/// 呼ぶだけの薄いラッパー - 再登録に使う実行ファイルパスは
/// [`sibling_banto_hub_exe_path`]で組み立てる。
#[cfg(windows)]
fn set_autostart(enabled: bool) -> Result<(), ElevatedError> {
    use crate::service_manager::ServiceManager as _;
    let exe_path = sibling_banto_hub_exe_path()?;
    let manager = crate::service_manager::hub_service_manager(exe_path);
    manager.set_auto_start(enabled)?;
    Ok(())
}

/// `[profile-id]`（省略時は既定 profile）から対象 profile の
/// [`crate::profile_paths::ProfilePaths`]を解決する（`reset-password`/
/// `revert-to-local-admin`共通。#626 の論点 8: `grant-profile-acl`と同じく、
/// profile-id は許可リスト、ルートは**マシンの環境だけ**で、このプロセスの環境変数は
/// 読まない。判断は [`crate::profile_grant::resolve_target_profile`]）。
///
/// DB を開く**前に**、ルート → `profiles\` → profile → `config\` と DB のファイルを辿らずに
/// 開いて確かめ（本当のパス・reparse point・ハードリンク）、返したものを DB を閉じるまで
/// 持つ（#626 PR-B の監査 B-5、[`crate::profile_grant::open_target_profile`]）。その前に
/// profile の mutex（Hub と同じもの）を取って同じく持ち、取れなければ
/// [`ElevatedError::ProfileInUse`] で何も開かない（#661 661-3）。DB ファイルが
/// 実在しない場合は [`ElevatedError::ProfileDbNotFound`]で早期に拒否する。
#[cfg(windows)]
fn resolve_target_profile_paths(
    profile_id: Option<&str>,
) -> Result<
    crate::profile_grant::OpenedTarget<crate::profile_grant::win::WindowsHubElevOps>,
    ElevatedError,
> {
    use crate::profile_grant::{open_target_profile, win::WindowsHubElevOps, OpenTargetError};
    open_target_profile(&WindowsHubElevOps, profile_id).map_err(|error| match error {
        OpenTargetError::Target(error) => ElevatedError::ProfileTarget(error),
        OpenTargetError::DbNotFound(path) => ElevatedError::ProfileDbNotFound(path),
        OpenTargetError::Unsafe(reason) => ElevatedError::ProfileTargetUnsafe(reason),
        OpenTargetError::InUse(id) => ElevatedError::ProfileInUse { id },
    })
}

/// DB を触る2アクション共通: 新しい`tokio::runtime::Runtime`を1回だけ立てて
/// `body`を`block_on`する（`bin/banto-hub.rs`の`main`と同じパターン -
/// このバイナリ自体は同期`fn main`のままで、DB 操作の瞬間だけランタイムを
/// 借りる）。
#[cfg(windows)]
fn block_on_db<F, T>(body: F) -> Result<T, ElevatedError>
where
    F: std::future::Future<Output = Result<T, ElevatedError>>,
{
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|err| ElevatedError::RuntimeStartFailed(err.to_string()))?;
    runtime.block_on(body)
}

/// [`ElevatedAction::ResetPassword`]の本体。実行前に対象（profile・
/// ユーザー名）を表示して確認を求め、承諾されたら標準入力から新パスワードを
/// 2回読んで一致を確かめた上で[`reset_user_password`]を呼ぶ（モジュール doc
/// 「ロックダウン回復アクション」節参照）。
#[cfg(windows)]
fn reset_password_action(username: &str, profile_id: Option<&str>) -> Result<(), ElevatedError> {
    // `_held`は DB を閉じるまで（この関数の終わりまで）持つ。
    let (paths, _held) = resolve_target_profile_paths(profile_id)?;

    println!(
        "banto-hub-elev: profile '{}' のユーザー '{username}' のパスワードを再設定します。",
        paths.profile_id
    );
    if !windows_impl::confirm("続行しますか？")? {
        return Err(ElevatedError::ConfirmationDeclined);
    }

    let password = windows_impl::read_password("新しいパスワード: ")?;
    let password_confirm = windows_impl::read_password("新しいパスワード（確認）: ")?;
    if password != password_confirm {
        return Err(ElevatedError::PasswordMismatch);
    }

    block_on_db(async move {
        let pool = crate::db::init_db(&paths.db_path).await?;
        reset_user_password(&pool, username, &password).await
    })
}

/// [`ElevatedAction::RevertToLocalAdmin`]の本体。実行前に「認証が不要に
/// なる」「loopback バインドでないと次回起動できなくなる」（§5.6 制約1が
/// 再び効く）ことを警告表示して確認を求め、承諾されたら
/// [`revert_to_local_admin_with_audit`]を呼ぶ（`actor`は
/// [`windows_impl::current_user_name`]で解決したローカル OS ユーザー名 -
/// モジュール doc「監査ログ」節参照）。
#[cfg(windows)]
fn revert_to_local_admin_action(profile_id: Option<&str>) -> Result<(), ElevatedError> {
    // `_held`は DB を閉じるまで（この関数の終わりまで）持つ。
    let (paths, _held) = resolve_target_profile_paths(profile_id)?;

    println!(
        "banto-hub-elev: profile '{}' をローカル管理モード（未ロックダウン・認証なし）へ戻します。",
        paths.profile_id
    );
    println!(
        "banto-hub-elev: 警告: 復帰後は管理 UI / 管理 REST のログインが不要になります。\
         改造・再設定以外の目的では実行しないでください。"
    );
    println!(
        "banto-hub-elev: 警告: 復帰後も server.bind / BANTO_BIND が loopback（127.0.0.1 等）\
         でないままだと、次回起動時に banto-hub は起動を拒否します\
         （docs/hub/tag-server-design.md §5.6 制約1）。先に loopback へ変更するか、\
         復帰直後に変更してください。"
    );
    if !windows_impl::confirm("本当にローカル管理モードへ戻しますか？")? {
        return Err(ElevatedError::ConfirmationDeclined);
    }

    let actor = windows_impl::current_user_name()?;

    block_on_db(async move {
        let pool = crate::db::init_db(&paths.db_path).await?;
        revert_to_local_admin_with_audit(&pool, &actor).await
    })
}

/// `bin/banto-hub-elev.rs`から呼ばれる唯一のエントリポイント - パース済みの
/// [`ElevatedAction`]と残りの CLI 引数を受け取り、action ごとの引数個数を
/// 検証した上でディスパッチする。
///
/// `args`は action 自体を除いた残りの引数（`setup-operators`は0〜1個の
/// ユーザー名、`grant-profile-acl`は0〜2個の`[username] [profile-id]`
/// （位置引数、`profile-id`だけを指定して`username`を省略することは
/// できない）、`reset-password`は1〜2個の`<username> [profile-id]`
/// （`username`は省略不可 - モジュール doc「ロックダウン回復アクション」
/// 節参照。新パスワードは引数ではなく標準入力から読む）、
/// `revert-to-local-admin`は0〜1個の`[profile-id]`、`prepare-hub-tls`は無しか
/// `--renew`だけ、`prepare-identity` は無しか `--replace` だけ、prepare-lan-tls は DNS/IP と任意の --replace を受け付け、他のアクションは
/// 追加引数を受け付けない - モジュール doc の action 表参照）。
#[cfg(windows)]
pub fn run(action: ElevatedAction, args: &[String]) -> Result<(), ElevatedError> {
    match action {
        ElevatedAction::SetupOperators => {
            if args.len() > 1 {
                return Err(too_many_args(action, args.len(), "0〜1"));
            }
            setup_operators(args.first().map(String::as_str))
        }
        ElevatedAction::GrantServiceAcl => {
            if args.len() > 1 {
                return Err(too_many_args(action, args.len(), "0〜1"));
            }
            let service_name = resolve_service_acl_target(args);
            let outcome = grant_service_acl_for(service_name)?;
            print_line(grant_service_acl_line(service_name, outcome));
            Ok(())
        }
        ElevatedAction::GrantProfileAcl => {
            if args.len() > 2 {
                return Err(too_many_args(action, args.len(), "0〜2"));
            }
            let user = args.first().map(String::as_str);
            let profile_id = args.get(1).map(String::as_str);
            grant_profile_acl(user, profile_id)
        }
        ElevatedAction::ServiceInstall => {
            reject_extra_args(action, args)?;
            service_install_and_delegate()
        }
        ElevatedAction::ServiceUninstall => {
            reject_extra_args(action, args)?;
            service_uninstall_delegate()
        }
        ElevatedAction::AutostartEnable => {
            reject_extra_args(action, args)?;
            set_autostart(true)
        }
        ElevatedAction::AutostartDisable => {
            reject_extra_args(action, args)?;
            set_autostart(false)
        }
        ElevatedAction::ResetPassword => {
            if args.is_empty() || args.len() > 2 {
                return Err(ElevatedError::InvalidArgs(format!(
                    "'{action}' の引数は<username> [profile-id]（1〜2個）ですが{}個受け取りました",
                    args.len()
                )));
            }
            let username = args[0].as_str();
            let profile_id = args.get(1).map(String::as_str);
            reset_password_action(username, profile_id)
        }
        ElevatedAction::RevertToLocalAdmin => {
            if args.len() > 1 {
                return Err(too_many_args(action, args.len(), "0〜1"));
            }
            let profile_id = args.first().map(String::as_str);
            revert_to_local_admin_action(profile_id)
        }
        ElevatedAction::PrepareSinkConfig => {
            reject_extra_args(action, args)?;
            prepare_sink_config()
        }
        ElevatedAction::PrepareHubTls => {
            let renew =
                crate::hub_tls_prepare::parse_args(args).map_err(ElevatedError::InvalidArgs)?;
            prepare_hub_tls(renew)
        }
        ElevatedAction::PrepareLanTls => {
            let options = crate::lan_tls::parse_args(args).map_err(ElevatedError::InvalidArgs)?;
            crate::lan_tls::prepare(options).map_err(ElevatedError::LanTls)
        }
        ElevatedAction::LanTlsFingerprint => {
            if !args.is_empty() {
                return Err(ElevatedError::InvalidArgs(
                    "lan-tls-fingerprint は引数を受け付けません".into(),
                ));
            }
            let id = crate::lan_tls::load().map_err(ElevatedError::LanTls)?;
            println!("{}", crate::lan_tls::identity_lines(&id).join("\n"));
            Ok(())
        }
        ElevatedAction::PrepareIdentity | ElevatedAction::IdentityFingerprint => {
            let output = identity_output(
                action,
                args,
                crate::identity_store::prepare_identity,
                crate::identity_store::identity_fingerprint,
            )?;
            println!("{output}");
            Ok(())
        }
    }
}

/// 引数をすべて確かめるまでは置き場に触れない。表示に使うのは成功時の公開情報だけ。
#[cfg(any(windows, test))]
fn identity_output(
    action: ElevatedAction,
    args: &[String],
    prepare: impl FnOnce(bool) -> Result<String, banto_core::BantoError>,
    fingerprint: impl FnOnce() -> Result<String, banto_core::BantoError>,
) -> Result<String, ElevatedError> {
    match (action, args) {
        (ElevatedAction::PrepareIdentity, []) => Ok(prepare(false)?),
        (ElevatedAction::PrepareIdentity, [flag]) if flag == "--replace" => Ok(prepare(true)?),
        (ElevatedAction::IdentityFingerprint, []) => Ok(fingerprint()?),
        (ElevatedAction::PrepareIdentity, _) => Err(ElevatedError::InvalidArgs(
            "prepare-identity は引数なしか --replace だけを指定してください".into(),
        )),
        _ => Err(ElevatedError::InvalidArgs(format!(
            "'{action}' は引数を受け付けません"
        ))),
    }
}

/// [`ElevatedAction::PrepareHubTls`]の本体（#644 PR1a）。確かめ終えてから Hub の loopback TLS の
/// 鍵と証明書を作る・保つ・（`renew`なら）作り直す（[`crate::hub_tls_prepare::prepare_hub_tls`]）。
#[cfg(windows)]
pub fn prepare_hub_tls(renew: bool) -> Result<(), ElevatedError> {
    use crate::hub_tls_prepare::{self, win::WindowsHubTlsOps};
    let mut out = print_line;
    hub_tls_prepare::prepare_hub_tls(&WindowsHubTlsOps, renew, &mut out)
        .map_err(|_| ElevatedError::HubTlsRefused)
}

/// [`ElevatedAction::PrepareSinkConfig`]の本体（#630 PR-2）。確かめ終えてから置き場・設定
/// ファイル・雛形を整える（[`crate::sink_config_prepare::prepare_sink_config`]）。
#[cfg(windows)]
pub fn prepare_sink_config() -> Result<(), ElevatedError> {
    use crate::sink_config_prepare::{self, win::WindowsSinkConfigOps};
    let mut out = print_line;
    sink_config_prepare::prepare_sink_config(&WindowsSinkConfigOps, &mut out)
        .map_err(|_| ElevatedError::SinkConfigRefused)
}

#[cfg(windows)]
fn reject_extra_args(action: ElevatedAction, args: &[String]) -> Result<(), ElevatedError> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(too_many_args(action, args.len(), "0"))
    }
}

#[cfg(windows)]
fn too_many_args(action: ElevatedAction, got: usize, expected: &str) -> ElevatedError {
    ElevatedError::InvalidArgs(format!(
        "'{action}' の引数は{expected}個ですが{got}個受け取りました"
    ))
}

/// [`ElevatedAction::GrantServiceAcl`]の`[service-name]`引数（省略可・0〜1
/// 個、`run`の`args.len() > 1`検証を通過済みの前提）から対象サービス名を
/// 解決する（モジュール doc「S6 申し送りの follow-up」節参照）。省略時は
/// `crate::service_manager::SERVICE_NAME`（`"BantoHub"`）- 既存の
/// `banto-hub-elev.exe grant-service-acl`（引数無し）呼び出しが今までどおり
/// `BantoHub`を対象にする（挙動不変）ことを保証する。
///
/// Win32 API を一切呼ばない純粋な文字列解決なので`#[cfg(windows)]`を
/// 掛けていない - 非 Windows でもこのロジック自体は単体テストできる
/// （`service_operators.rs`等の「Win32 非依存部分だけは cfg 無しでテスト
/// する」既存方針と同じ）。本番で呼ぶのは Windows だけの [`run`] なので、
/// `cfg(any(windows, test))` で包む（Windows 以外の lib のビルドで
/// `dead_code` になり、Linux の `cargo clippy --lib -- -D warnings` が落ちて
/// いた。#392 B3-3b で修正）。
#[cfg(any(windows, test))]
fn resolve_service_acl_target(args: &[String]) -> &str {
    args.first()
        .map(String::as_str)
        .unwrap_or(crate::service_manager::SERVICE_NAME)
}

/// Win32 API を直接叩く実装本体（`#[cfg(windows)]`）。上位の
/// [`setup_operators`]/[`grant_service_acl`]から薄く呼ばれるだけで、
/// 公開関数からは直接見えない実装詳細。
#[cfg(windows)]
mod windows_impl {
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_INSUFFICIENT_BUFFER, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, STD_INPUT_HANDLE,
    };
    use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;

    use super::{map_elev_error, ElevatedError};
    use crate::service_operators::OPERATORS_GROUP;

    /// 現在のプロセスの実行アカウント名を`GetUserNameW`で取得する。
    ///
    /// UAC 昇格後の管理者プロセスであっても、（「別のユーザーとして実行」
    /// ではなく通常の同意プロンプト経由で昇格した限り）実行アカウント自体は
    /// 昇格前と同じユーザーのまま（トークンの種類が変わるだけ）なので、
    /// `banto-hub-elev.exe`を起動した対話ユーザーの名前として扱える -
    /// `setup-operators`の`user`省略時のデフォルトに使う
    /// （モジュール doc・`setup_operators`関数 doc参照）。
    ///
    /// **既知の未検証事項**: 「別のユーザーとして実行」（RunAs 別ユーザー）
    /// 経由で起動された場合はこの前提が崩れる - Windows 実機での確認が
    /// 済んでいない（`service_operators.rs`の同種の注記と同じ位置づけ）。
    pub(super) fn current_user_name() -> Result<String, ElevatedError> {
        let mut buf = vec![0u16; 256];
        loop {
            let mut len = buf.len() as u32;
            // SAFETY: `buf`はちょうど`len`要素の有効なバッファ。失敗時
            // `len`にはヌル終端込みの必要サイズが書き戻される
            // （`GetUserNameW`の契約）。
            let ok = unsafe { GetUserNameW(buf.as_mut_ptr(), &mut len) };
            if ok != 0 {
                let end = (len.saturating_sub(1)) as usize;
                return Ok(String::from_utf16_lossy(&buf[..end.min(buf.len())]));
            }
            let os_error = unsafe { GetLastError() };
            if os_error == ERROR_INSUFFICIENT_BUFFER && (len as usize) > buf.len() {
                buf.resize(len as usize, 0);
                continue;
            }
            return Err(ElevatedError::CurrentUserLookupFailed(os_error));
        }
    }

    /// `reset-password`/`revert-to-local-admin`共通の確認プロンプト
    /// （モジュール doc「確認プロンプト」節参照）。`y`/`yes`（大文字小文字
    /// 不問）のみ承諾とみなし、それ以外の入力・空入力は全て拒否
    /// （既定 No - 取り返しにくい操作なので、曖昧な入力を承諾扱いにしない）。
    pub(super) fn confirm(prompt: &str) -> Result<bool, ElevatedError> {
        use std::io::Write;
        eprint!("banto-hub-elev: {prompt} [y/N]: ");
        std::io::stderr()
            .flush()
            .map_err(|err| ElevatedError::ConsoleIoFailed(err.to_string()))?;

        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map_err(|err| ElevatedError::ConsoleIoFailed(err.to_string()))?;

        let answer = line.trim().to_ascii_lowercase();
        Ok(answer == "y" || answer == "yes")
    }

    /// 標準入力から1行、コンソールのエコーを止めた状態で読む
    /// （`reset-password`の新パスワード入力専用 - モジュール doc
    /// 「パスワードの受け渡し方法」節参照）。パスワード自体はどの引数にも
    /// 含めない・ログにも残さない - この関数の戻り値は呼び出し元が
    /// `hash_password`に渡すだけで、それ以外の用途（表示・保存）に使っては
    /// ならない。
    ///
    /// エコー抑止に使うのは`SetConsoleMode`の`ENABLE_ECHO_INPUT`ビット
    /// クリアのみ（`ENABLE_LINE_INPUT`は残す - `std::io::Stdin::read_line`が
    /// 行バッファリングに依存しているため、これを外すと1文字ずつしか
    /// 読めなくなる）。標準入力が実コンソールでない（パイプ・リダイレクト）
    /// 場合は`GetConsoleMode`が失敗するので、その場合はエコー抑止を諦めて
    /// 警告を出した上でそのまま読む（`reset-password`は対話利用のみを
    /// 想定しているが、エコー抑止の失敗だけで操作全体を止めるほどの
    /// 重大度ではないと判断した - 「読めなくなる」より「画面に見えるが
    /// 読める」方を優先する）。
    pub(super) fn read_password(prompt: &str) -> Result<String, ElevatedError> {
        use std::io::Write;
        eprint!("banto-hub-elev: {prompt}");
        std::io::stderr()
            .flush()
            .map_err(|err| ElevatedError::ConsoleIoFailed(err.to_string()))?;

        // SAFETY: `STD_INPUT_HANDLE`は疑似ハンドル値であり、呼び出し自体に
        // 前提条件は無い（`GetStdHandle`の契約）。
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let mut original_mode: u32 = 0;
        // SAFETY: `handle`が`INVALID_HANDLE_VALUE`でないことを確認してから
        // 渡す。標準入力が実コンソールでない場合はここが失敗しうる
        // （関数 doc参照）。
        let echo_suppressed = handle != INVALID_HANDLE_VALUE
            && unsafe { GetConsoleMode(handle, &mut original_mode) } != 0
            && unsafe { SetConsoleMode(handle, original_mode & !ENABLE_ECHO_INPUT) } != 0;
        if !echo_suppressed {
            eprintln!(
                "\nbanto-hub-elev: 警告: コンソールのエコー抑止に失敗しました。\
                 入力したパスワードが画面に表示されます"
            );
        }

        let mut line = String::new();
        let read_result = std::io::stdin().read_line(&mut line);

        if echo_suppressed {
            // SAFETY: `handle`は上で`GetConsoleMode`が成功した同じ有効な
            // ハンドル。
            unsafe { SetConsoleMode(handle, original_mode) };
            // エコー抑止中は Enter を押しても改行が画面に出ないため、ここで
            // 手動で改行して以降の出力とずれないようにする。
            eprintln!();
        }

        read_result.map_err(|err| ElevatedError::ConsoleIoFailed(err.to_string()))?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }

    /// [`super::setup_operators`]の本体。
    pub(super) fn setup_operators(user: Option<&str>) -> Result<(), ElevatedError> {
        let user_owned;
        let user_name: &str = match user {
            Some(name) => name,
            None => {
                user_owned = current_user_name()?;
                &user_owned
            }
        };

        create_group_if_missing()?;
        add_member_if_missing(user_name)?;
        Ok(())
    }

    /// `BantoHub Operators`を無ければ作る（#392 B3-3a で Win32 の本体は
    /// [`banto_service_elev::ensure_local_group`]へ移した。`NERR_GroupExists`・
    /// `ERROR_ALIAS_EXISTS`を「既にある」とみなすのも移す前のまま - T17-2 の
    /// 実機で 2 回目に後者が返る環境を確かめた）。
    fn create_group_if_missing() -> Result<(), ElevatedError> {
        banto_service_elev::ensure_local_group(&OPERATORS_GROUP)
            .map(|_| ())
            .map_err(map_elev_error)
    }

    /// 利用者を名前で`BantoHub Operators`へ足す（既にメンバーなら何もしない。
    /// Win32 の本体は[`banto_service_elev::add_member_name`]、#392 B3-3a）。
    fn add_member_if_missing(user_name: &str) -> Result<(), ElevatedError> {
        banto_service_elev::add_member_name(&OPERATORS_GROUP, user_name)
            .map(|_| ())
            .map_err(map_elev_error)
    }

    /// [`super::grant_service_acl_for`]の本体（モジュール doc「SDDL」節・
    /// 「S6 申し送りの follow-up」節参照）。#392 B3-3a で Win32 の本体
    /// （グループの SID の解決 → SCM → 既存の DACL への`SET_ACCESS`のマージ →
    /// `SetServiceObjectSecurity`）は[`banto_service_elev::grant_service_operators`]
    /// へ移した。順序・付ける ACE は移す前のまま。
    pub(super) fn grant_service_acl_for(
        service_name: &str,
    ) -> Result<banto_service_elev::ServiceAclOutcome, ElevatedError> {
        banto_service_elev::grant_service_operators(service_name, &OPERATORS_GROUP)
            .map_err(map_elev_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `banto-hub-elev`の出力（[`failure_line`]）は B2-3 までと同じ
    /// 文言（B2-4a で共有 crate の`Display`が中立になった後も）。
    #[test]
    fn service_manager_error_keeps_the_hub_wording() {
        let err = ElevatedError::from(crate::service_manager::ServiceManagerError::AccessDenied);
        assert_eq!(
            err.to_string(),
            "banto-hub: サービス操作の権限がありません（管理者権限が必要です）"
        );
    }

    #[test]
    fn parse_accepts_all_documented_actions() {
        assert_eq!(
            ElevatedAction::parse("setup-operators"),
            Some(ElevatedAction::SetupOperators)
        );
        assert_eq!(
            ElevatedAction::parse("grant-service-acl"),
            Some(ElevatedAction::GrantServiceAcl)
        );
        assert_eq!(
            ElevatedAction::parse("grant-profile-acl"),
            Some(ElevatedAction::GrantProfileAcl)
        );
        assert_eq!(
            ElevatedAction::parse("service-install"),
            Some(ElevatedAction::ServiceInstall)
        );
        assert_eq!(
            ElevatedAction::parse("service-uninstall"),
            Some(ElevatedAction::ServiceUninstall)
        );
        assert_eq!(
            ElevatedAction::parse("autostart-enable"),
            Some(ElevatedAction::AutostartEnable)
        );
        assert_eq!(
            ElevatedAction::parse("autostart-disable"),
            Some(ElevatedAction::AutostartDisable)
        );
        assert_eq!(
            ElevatedAction::parse("reset-password"),
            Some(ElevatedAction::ResetPassword)
        );
        assert_eq!(
            ElevatedAction::parse("revert-to-local-admin"),
            Some(ElevatedAction::RevertToLocalAdmin)
        );
        assert_eq!(
            ElevatedAction::parse("prepare-sink-config"),
            Some(ElevatedAction::PrepareSinkConfig)
        );
        assert_eq!(
            ElevatedAction::parse("prepare-hub-tls"),
            Some(ElevatedAction::PrepareHubTls)
        );
        assert_eq!(
            ElevatedAction::parse("prepare-identity"),
            Some(ElevatedAction::PrepareIdentity)
        );
        assert_eq!(
            ElevatedAction::parse("identity-fingerprint"),
            Some(ElevatedAction::IdentityFingerprint)
        );
    }

    #[test]
    #[cfg(windows)]
    fn invalid_lan_arguments_are_refused_before_storage() {
        for action in [
            ElevatedAction::PrepareLanTls,
            ElevatedAction::LanTlsFingerprint,
        ] {
            assert!(matches!(
                run(action, &["--key".into(), "file".into()]),
                Err(ElevatedError::InvalidArgs(_))
            ));
        }
    }

    #[test]
    fn identity_actions_print_the_requested_public_information() {
        use ElevatedAction::{IdentityFingerprint, PrepareIdentity};
        for (action, args, expected) in [
            (PrepareIdentity, vec![], "準備済み"),
            (
                PrepareIdentity,
                vec!["--replace".to_owned()],
                "作り直しました",
            ),
            (IdentityFingerprint, vec![], "SHA-256 01:02:03"),
        ] {
            let output = identity_output(
                action,
                &args,
                |replace| {
                    Ok(if replace {
                        "作り直しました"
                    } else {
                        "準備済み"
                    }
                    .to_owned())
                },
                || Ok("SHA-256 01:02:03".to_owned()),
            )
            .unwrap();
            assert_eq!(output, expected);
        }
    }

    #[test]
    fn identity_actions_reject_invalid_args_before_accessing_the_store() {
        use ElevatedAction::{IdentityFingerprint, PrepareIdentity};
        for (action, args) in [
            (PrepareIdentity, vec!["--renew".into()]),
            (PrepareIdentity, vec!["--Replace".into()]),
            (
                PrepareIdentity,
                vec!["--replace".into(), "--replace".into()],
            ),
            (IdentityFingerprint, vec!["--replace".into()]),
            (IdentityFingerprint, vec!["path".into()]),
        ] {
            let err = identity_output(
                action,
                &args,
                |_| panic!("prepare"),
                || panic!("fingerprint"),
            )
            .unwrap_err();
            assert!(matches!(err, ElevatedError::InvalidArgs(_)));
            assert!(failure_line(&err).contains(action.as_str()));
        }
    }

    #[test]
    fn parse_rejects_unknown_and_free_form_strings() {
        assert_eq!(ElevatedAction::parse(""), None);
        assert_eq!(ElevatedAction::parse("install"), None);
        assert_eq!(ElevatedAction::parse("uninstall"), None);
        // 大文字小文字違いも拒否する（セキュリティ境界 - parse doc参照）。
        assert_eq!(ElevatedAction::parse("Setup-Operators"), None);
        assert_eq!(ElevatedAction::parse("SETUP-OPERATORS"), None);
        // シェル経由の危険な入力例も、単なる「知らない文字列」として
        // 一律拒否されることを確認する。
        assert_eq!(ElevatedAction::parse("setup-operators; rm -rf /"), None);
    }

    #[test]
    fn as_str_round_trips_through_parse() {
        for &name in ElevatedAction::ALL_NAMES.iter() {
            let action = ElevatedAction::parse(name).expect("ALL_NAMES entries must parse");
            assert_eq!(action.as_str(), name);
            assert_eq!(action.to_string(), name);
        }
    }

    #[test]
    fn all_names_has_no_duplicates_and_matches_action_count() {
        let mut names: Vec<&str> = ElevatedAction::ALL_NAMES.to_vec();
        let original_len = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), original_len, "ALL_NAMES に重複がある");
        assert_eq!(original_len, 15, "固定アクションは15種類のはず");
    }

    #[test]
    fn operators_service_access_mask_matches_documented_rights() {
        // SERVICE_QUERY_CONFIG(0x1) | SERVICE_QUERY_STATUS(0x4) |
        // SERVICE_START(0x10) | SERVICE_STOP(0x20) = 0x35。
        assert_eq!(OPERATORS_SERVICE_ACCESS_MASK, 0x35);
    }

    #[test]
    fn sddl_rights_string_matches_access_mask_letters() {
        // CC=QUERY_CONFIG, LC=QUERY_STATUS, RP=START, WP=STOP
        // （モジュール doc「SDDL」節参照）。
        assert_eq!(OPERATORS_SERVICE_ACL_SDDL_RIGHTS, "CCLCRPWP");
        assert!(OPERATORS_SERVICE_ACL_SDDL_TEMPLATE.contains(OPERATORS_SERVICE_ACL_SDDL_RIGHTS));
        assert!(OPERATORS_SERVICE_ACL_SDDL_TEMPLATE.contains("{sid}"));
    }

    #[test]
    fn sddl_template_intentionally_excludes_dangerous_rights() {
        // DC(SERVICE_CHANGE_CONFIG)/SD(DELETE)/WD(WRITE_DAC)/WO(WRITE_OWNER)
        // を含めないことを明示的に固定する（実装指示の要求そのもの、
        // モジュール doc「SDDL」節参照）。
        for forbidden in ["DC", "SD", "WD", "WO"] {
            assert!(
                !OPERATORS_SERVICE_ACL_SDDL_TEMPLATE.contains(forbidden),
                "SDDL テンプレートに禁止権限 '{forbidden}' が含まれている"
            );
        }
    }

    /// #658: `grant-service-acl`の結果の 4 通りを出し分ける（「足しました」は足したときだけ）。
    #[test]
    fn grant_service_acl_line_distinguishes_the_outcomes() {
        use banto_service_control::ConsoleLine;
        use banto_service_elev::ServiceAclOutcome as O;
        let line = |o| match grant_service_acl_line("BantoHub", o) {
            ConsoleLine::Stdout(text) => text,
            ConsoleLine::Stderr(text) => panic!("標準エラー出力になっている: {text}"),
        };
        assert_eq!(
            line(O::Added),
            "banto-hub-elev: サービス 'BantoHub' の DACL に 'BantoHub Operators' の ACE（CCLCRPWP: 照会・開始・停止）を足しました"
        );
        assert_eq!(
            line(O::Replaced),
            "banto-hub-elev: サービス 'BantoHub' の DACL の 'BantoHub Operators' の ACE を、既定の権利（CCLCRPWP: 照会・開始・停止）に置き換えました"
        );
        assert_eq!(
            line(O::Reordered),
            "banto-hub-elev: サービス 'BantoHub' の DACL には 'BantoHub Operators' の ACE（CCLCRPWP: 照会・開始・停止）が既にあります（DACL を正規の形に整え直しました）"
        );
        assert_eq!(
            line(O::AlreadyPresent),
            "banto-hub-elev: サービス 'BantoHub' の DACL には 'BantoHub Operators' の ACE（CCLCRPWP: 照会・開始・停止）が既にあります（変更していません）"
        );
    }

    /// [`resolve_service_acl_target`]（S6 申し送りの follow-up、モジュール
    /// doc参照）: 引数省略時は`BantoHub`固定 - 既存の`banto-hub-elev.exe
    /// grant-service-acl`（引数無し）呼び出しの挙動が変わっていないことを
    /// 保証する回帰テスト。Win32 API を呼ばない純粋関数なので
    /// `#[cfg(windows)]`を掛けていない。
    #[test]
    fn grant_service_acl_target_defaults_to_bantohub_when_omitted() {
        assert_eq!(
            resolve_service_acl_target(&[]),
            crate::service_manager::SERVICE_NAME
        );
        assert_eq!(resolve_service_acl_target(&[]), "BantoHub");
    }

    /// 引数を渡した場合はその値をそのまま使う - `BantoHubSink`はもちろん、
    /// 将来増えうる他サービスにも対応できることを確認する
    /// （実装指示「SDDL/ACE builder produces the same string for both
    /// service names except the name」に対応するテスト - このモジュールの
    /// ACE 組み立て自体はサービス名を含まない共有定数
    /// [`OPERATORS_SERVICE_ACCESS_MASK`]・[`OPERATORS_SERVICE_ACL_SDDL_TEMPLATE`]
    /// なので、対象サービス名が変わっても付与される ACE の中身は変わらない。
    /// その値そのものは`sddl_rights_string_matches_access_mask_letters`等が
    /// 既に固定している）。
    #[test]
    fn grant_service_acl_target_uses_given_service_name() {
        let args = vec!["BantoHubSink".to_string()];
        assert_eq!(resolve_service_acl_target(&args), "BantoHubSink");
    }

    /// 「既に存在する」とみなす Win32 の戻り値（`ERROR_ALIAS_EXISTS`(1379)・
    /// `ERROR_MEMBER_IN_ALIAS`(1378)を含む - T17-2 の実機で見つけた不具合の
    /// 回帰防止）とアクセス権の windows-sys の定数との一致は、#392 B3-3a で
    /// 本体と一緒に`banto-service-elev`のテスト（`classify_*`・
    /// `numeric_constants_match_windows_sys`）へ移した。ここでは banto-hub が
    /// その分類に従うことだけを固定する。
    #[test]
    fn group_and_member_exists_codes_are_treated_as_success() {
        use banto_service_elev::{
            classify_group_add_status, classify_member_add_status, GroupOutcome, MemberOutcome,
        };
        assert_eq!(classify_group_add_status(2223), Some(GroupOutcome::Existed));
        assert_eq!(classify_group_add_status(1379), Some(GroupOutcome::Existed));
        assert_eq!(
            classify_member_add_status(2236),
            Some(MemberOutcome::AlreadyMember)
        );
        assert_eq!(
            classify_member_add_status(1378),
            Some(MemberOutcome::AlreadyMember)
        );
    }

    /// `banto-hub-elev`がエラーで出す行（[`failure_line`]）の文言を、
    /// #392 B3-3a で Win32 の本体を共有 crate へ移す前と 1 バイトも変えない
    /// （golden。期待値は移す前の`#[error]`の書式から組み立てた文字列そのもの）。
    #[test]
    fn elev_error_wording_is_unchanged() {
        use banto_service_elev::ElevError as E;
        let cases: Vec<(E, &str)> = vec![
            (
                E::LookupAccountName {
                    name: "BantoHub Operators".into(),
                    os_error: 1332,
                },
                "banto-hub: ローカルグループ 'BantoHub Operators' の SID 解決に失敗しました (LookupAccountNameW, os error 1332)",
            ),
            (
                E::CheckTokenMembership { os_error: 5 },
                "banto-hub: プロセストークンのメンバーシップ確認に失敗しました (CheckTokenMembership, os error 5)",
            ),
            (
                E::CreateGroup {
                    group: "BantoHub Operators".into(),
                    status: 5,
                },
                "banto-hub-elev: ローカルグループ 'BantoHub Operators' の作成に失敗しました (NetLocalGroupAdd, status 5)",
            ),
            (
                E::AddMember {
                    member: "DESKTOP\\owner".into(),
                    group: "BantoHub Operators".into(),
                    status: 2221,
                },
                "banto-hub-elev: ユーザー 'DESKTOP\\owner' をグループ 'BantoHub Operators' に追加できませんでした (NetLocalGroupAddMembers, status 2221)",
            ),
            (
                E::GroupNotFound("BantoHub Operators".into()),
                "banto-hub-elev: グループ 'BantoHub Operators' がまだ作成されていません。先に setup-operators を実行してください",
            ),
            (
                E::OpenScm(5),
                "banto-hub-elev: Service Control Manager への接続に失敗しました (os error 5)",
            ),
            (
                E::OpenService {
                    service: "BantoHubSink".into(),
                    os_error: 1060,
                },
                "banto-hub-elev: サービス 'BantoHubSink' のオープンに失敗しました (os error 1060)",
            ),
            (
                E::QuerySecurity {
                    service: "BantoHub".into(),
                    os_error: 5,
                },
                "banto-hub-elev: サービス 'BantoHub' のセキュリティ記述子取得に失敗しました (QueryServiceObjectSecurity, os error 5)",
            ),
            (
                E::GetDacl(87),
                "banto-hub-elev: 既存 DACL の取得に失敗しました (GetSecurityDescriptorDacl, os error 87)",
            ),
            (
                E::SetEntriesInAcl(87),
                "banto-hub-elev: ACL への ACE 追加に失敗しました (SetEntriesInAclW, status 87)",
            ),
            (
                E::InitializeSecurityDescriptor(87),
                "banto-hub-elev: セキュリティ記述子の初期化に失敗しました (InitializeSecurityDescriptor, os error 87)",
            ),
            (
                E::SetSecurityDescriptorDacl(87),
                "banto-hub-elev: DACL の設定に失敗しました (SetSecurityDescriptorDacl, os error 87)",
            ),
            (
                E::SetServiceSecurity {
                    service: "BantoHub".into(),
                    os_error: 5,
                },
                "banto-hub-elev: サービス 'BantoHub' へのセキュリティ記述子適用に失敗しました (SetServiceObjectSecurity, os error 5)",
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(map_elev_error(err).to_string(), expected);
        }
    }

    /// banto-hub の経路からは返らない変種も、`banto-hub-elev: `を付けて出す
    /// （写しが網羅であることの確認）。
    #[test]
    fn elev_errors_outside_hub_paths_keep_the_prefix() {
        let err = map_elev_error(banto_service_elev::ElevError::InvalidSid("x".into()));
        assert!(matches!(err, ElevatedError::Elev(_)));
        assert!(err.to_string().starts_with("banto-hub-elev: "));
    }

    #[cfg(windows)]
    #[test]
    fn run_rejects_extra_args_for_no_arg_actions() {
        // `GrantServiceAcl`は S6 申し送りの follow-up でここから外れた -
        // `[service-name]`（0〜1個）を受け付けるようになったため、1個の
        // 追加引数はもはやエラーではない
        // （`run_rejects_too_many_args_for_grant_service_acl`参照）。
        let extra = vec!["unexpected".to_string()];
        for action in [
            ElevatedAction::AutostartEnable,
            ElevatedAction::AutostartDisable,
        ] {
            let err = run(action, &extra).expect_err("extra args should be rejected");
            assert!(matches!(err, ElevatedError::InvalidArgs(_)));
        }
    }

    /// `prepare-hub-tls`は無しか`--renew`だけ - それ以外は OS に触る前に弾く（#644 PR1a）。
    #[cfg(windows)]
    #[test]
    fn run_rejects_other_args_for_prepare_hub_tls() {
        for args in [
            vec!["--force".to_string()],
            vec!["--renew".to_string(), "--renew".to_string()],
            vec!["--RENEW".to_string()],
        ] {
            let err = run(ElevatedAction::PrepareHubTls, &args)
                .expect_err("prepare-hub-tls accepts only --renew");
            assert!(matches!(err, ElevatedError::InvalidArgs(_)), "{args:?}");
        }
    }

    /// `grant-service-acl`は`[service-name]`を0〜1個受け付ける（モジュール
    /// doc「S6 申し送りの follow-up」節参照）- 2個以上はエラー。実際に
    /// Win32 API を呼ぶところまでは到達しない前に弾かれることを確認する
    /// （`run_rejects_too_many_args_for_setup_operators`等と同じ形）。
    #[cfg(windows)]
    #[test]
    fn run_rejects_too_many_args_for_grant_service_acl() {
        let extra = vec!["BantoHub".to_string(), "unexpected-second".to_string()];
        let err = run(ElevatedAction::GrantServiceAcl, &extra)
            .expect_err("grant-service-acl only accepts 0-1 args");
        assert!(matches!(err, ElevatedError::InvalidArgs(_)));
    }

    #[cfg(windows)]
    #[test]
    fn run_rejects_too_many_args_for_setup_operators() {
        let extra = vec!["user-a".to_string(), "user-b".to_string()];
        let err = run(ElevatedAction::SetupOperators, &extra)
            .expect_err("setup-operators only accepts 0-1 args");
        assert!(matches!(err, ElevatedError::InvalidArgs(_)));
    }

    #[cfg(windows)]
    #[test]
    fn run_rejects_too_many_args_for_grant_profile_acl() {
        let extra = vec![
            "user-a".to_string(),
            "profile-a".to_string(),
            "unexpected-third".to_string(),
        ];
        let err = run(ElevatedAction::GrantProfileAcl, &extra)
            .expect_err("grant-profile-acl only accepts 0-2 args");
        assert!(matches!(err, ElevatedError::InvalidArgs(_)));
    }

    /// `reset-password`は`<username>`が必須 - 0個（省略）はエラー
    /// （引数バリデーションのみを検証するテストなので、標準入力の読み取り
    /// には到達しない前に弾かれることを確認する）。
    #[cfg(windows)]
    #[test]
    fn run_rejects_reset_password_without_username() {
        let err = run(ElevatedAction::ResetPassword, &[])
            .expect_err("reset-password requires a username");
        assert!(matches!(err, ElevatedError::InvalidArgs(_)));
    }

    #[cfg(windows)]
    #[test]
    fn run_rejects_too_many_args_for_reset_password() {
        let extra = vec![
            "user-a".to_string(),
            "profile-a".to_string(),
            "unexpected-third".to_string(),
        ];
        let err = run(ElevatedAction::ResetPassword, &extra)
            .expect_err("reset-password only accepts 1-2 args");
        assert!(matches!(err, ElevatedError::InvalidArgs(_)));
    }

    #[cfg(windows)]
    #[test]
    fn run_rejects_too_many_args_for_revert_to_local_admin() {
        let extra = vec!["profile-a".to_string(), "unexpected-second".to_string()];
        let err = run(ElevatedAction::RevertToLocalAdmin, &extra)
            .expect_err("revert-to-local-admin only accepts 0-1 args");
        assert!(matches!(err, ElevatedError::InvalidArgs(_)));
    }

    // --- reset_user_password / revert_to_local_admin_with_audit -------
    // Win32 コンソール入出力を含まない中核処理（このファイル冒頭「中核処理の
    // 分離」節参照）なので `#[cfg(windows)]` を掛けず、非 Windows でも
    // `cargo test` で検証できる。

    /// [`crate::users::UsersService::verify`]（内部で既存の
    /// `verify_password` を使う）が新パスワードでは通り、旧パスワードでは
    /// 通らなくなることを確認する - `verify_password`自体は`users.rs`内の
    /// 非`pub`関数のためここから直接は呼べない、`verify`を経由することで
    /// 実質的に同じ検証になる。
    #[tokio::test]
    async fn reset_user_password_lets_new_password_verify() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let users = crate::users::UsersService::new(crate::db::Db::Sqlite(pool.clone()));
        users
            .create_user(
                "owner",
                "old-password-1",
                "オーナー",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");

        reset_user_password(&pool, "owner", "new-password-1")
            .await
            .expect("reset_user_password should succeed for an existing user");

        assert!(
            users
                .verify("owner", "new-password-1")
                .await
                .expect("verify")
                .is_some(),
            "new password must verify"
        );
        assert!(
            users
                .verify("owner", "old-password-1")
                .await
                .expect("verify")
                .is_none(),
            "old password must no longer verify"
        );
    }

    #[tokio::test]
    async fn reset_user_password_errors_for_unknown_username() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");

        let err = reset_user_password(&pool, "no-such-user", "irrelevant123")
            .await
            .expect_err("unknown username should fail");
        assert!(matches!(err, ElevatedError::UserNotFound(username) if username == "no-such-user"));
    }

    #[tokio::test]
    async fn revert_to_local_admin_with_audit_flips_locked_down_state_back() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");
        let settings = crate::settings::SettingsService::new(crate::db::Db::Sqlite(pool.clone()));
        let users = crate::users::UsersService::new(crate::db::Db::Sqlite(pool.clone()));
        users
            .create_user(
                "owner",
                "password123",
                "オーナー",
                crate::users::Role::Admin,
            )
            .await
            .expect("setup_first_user");
        let auth = banto_server::AuthState::new(
            |_u: String, _p: String| Box::pin(async { None }),
            banto_server::SessionValidation::DisabledNoRevocation,
        );
        let local_admin =
            crate::local_admin::LocalAdminService::load(settings.clone(), users.clone(), auth)
                .await
                .expect("load");
        local_admin.lock_down().await.expect("lock_down");
        assert!(
            crate::local_admin::resolve_locked_down(&settings)
                .await
                .expect("resolve_locked_down"),
            "precondition: must be locked down before reverting"
        );

        revert_to_local_admin_with_audit(&pool, "DESKTOP\\owner")
            .await
            .expect("revert_to_local_admin_with_audit should succeed");

        assert!(
            !crate::local_admin::resolve_locked_down(&settings)
                .await
                .expect("resolve_locked_down"),
            "revert must flip the persisted flag back to local_admin mode"
        );
    }

    /// 設計 §5.6 制約4「ローカル管理モードへの復帰は監査ログに記録する」の
    /// 回帰テスト - `actor_username`にはローカル OS ユーザー名がそのまま
    /// 入り、`origin`は REST 経由の`"rest"`とは区別できる`"elev"`になる
    /// ことを確認する（モジュール doc「監査ログ」節参照）。
    #[tokio::test]
    async fn revert_to_local_admin_with_audit_records_an_audit_entry() {
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");

        revert_to_local_admin_with_audit(&pool, "DESKTOP\\owner")
            .await
            .expect("revert_to_local_admin_with_audit should succeed");

        let audit = crate::audit::AuditLogService::new(crate::db::Db::Sqlite(pool.clone()));
        let result = audit
            .list(banto_core::ListParams::default())
            .await
            .expect("list");
        assert_eq!(result.total_count, 1);
        let entry = &result.rows[0];
        assert_eq!(entry.action, "local_admin_revert");
        assert_eq!(entry.resource, "local_admin");
        assert_eq!(entry.actor_username.as_deref(), Some("DESKTOP\\owner"));
        assert_eq!(entry.origin, "elev");
        assert_eq!(entry.result, "ok");
    }

    #[tokio::test]
    async fn revert_to_local_admin_with_audit_works_even_when_already_local_admin() {
        // すでにローカル管理モード（未ロックダウン）の profile へ誤って
        // 実行しても、`LocalAdminService::revert_to_local_admin`と
        // 同じく冪等に成功する（settings への書き込み自体は無条件更新の
        // ため失敗しない）ことを確認する - 復帰操作は「何度実行しても
        // 安全側」であるべきという §5.6 の設計思想に沿う。
        let pool = crate::db::migrate_memory().await.expect("migrate_memory");

        revert_to_local_admin_with_audit(&pool, "DESKTOP\\owner")
            .await
            .expect("revert should be a harmless no-op when already local_admin");

        assert!(
            !crate::local_admin::resolve_locked_down(&crate::settings::SettingsService::new(
                crate::db::Db::Sqlite(pool.clone())
            ))
            .await
            .expect("resolve_locked_down")
        );
    }

    /// 実際に対話コンソールへ確認プロンプトとパスワード入力を要求し、
    /// 実プロファイルの DB を開く - 管理者権限・実プロファイル・対話
    /// コンソールが必要なため`#[ignore]`（他の実機専用テストと同じ位置づけ）。
    /// Windows 実機で `banto-hub-elev.exe reset-password <username>` を
    /// 手動実行して確認する。
    #[cfg(windows)]
    #[test]
    #[ignore = "管理者権限・実プロファイル DB・対話コンソールが必要 - Windows 実機で手動実行"]
    fn reset_password_action_runs_end_to_end() {
        reset_password_action("owner", None).expect("manual verification only");
    }

    /// 同上（`revert-to-local-admin`版）。
    #[cfg(windows)]
    #[test]
    #[ignore = "管理者権限・実プロファイル DB・対話コンソールが必要 - Windows 実機で手動実行"]
    fn revert_to_local_admin_action_runs_end_to_end() {
        revert_to_local_admin_action(None).expect("manual verification only");
    }

    /// 実際に`BantoHub Operators`グループを作成・メンバー追加する -
    /// 管理者権限が必要なため CI・通常の開発機では実行しない
    /// （`#[ignore]`）。Windows 実機で
    /// `cargo test -p banto-hub-core --lib service_elevated -- --ignored`
    /// を管理者権限のシェルから実行して確認する。
    ///
    /// 2回目の`setup_operators(None)`呼び出しが冪等な成功であることの
    /// 確認が、`create_group_if_missing`/`add_member_if_missing`の
    /// `ERROR_ALIAS_EXISTS`(1379)/`ERROR_MEMBER_IN_ALIAS`(1378)対応の
    /// 実質的な回帰テストになっている（T17-2 実機検証で発見した不具合 -
    /// `ElevatedError::CreateGroupFailed`doc参照）。
    #[cfg(windows)]
    #[test]
    #[ignore = "管理者権限と実マシンでのグループ作成が必要 - Windows 実機で手動実行"]
    fn setup_operators_creates_group_idempotently() {
        // 冪等性の確認がこのテストの本体。メンバーシップのトークン反映
        // （`is_current_process_operator`）はログオン後追加グループが
        // 既存トークンに載らない既知制約があるためここでは見ない
        // （`service_operators` モジュール doc・T17-2 実機検証メモ参照）。
        setup_operators(None).expect("first call should succeed");
        setup_operators(None).expect("second call should be a no-op success (idempotent)");
    }

    /// 実際に`BantoHub`サービスへ DACL を適用する - `BantoHub`サービスが
    /// 事前にインストール済みで、かつ管理者権限が必要なため`#[ignore]`。
    /// Windows 実機で`service-install`実行後に手動実行して確認する。
    #[cfg(windows)]
    #[test]
    #[ignore = "管理者権限・BantoHub サービスの事前インストールが必要 - Windows 実機で手動実行"]
    fn grant_service_acl_applies_without_error() {
        setup_operators(None).expect("setup-operators should succeed first");
        grant_service_acl().expect("grant-service-acl should succeed against an installed service");
    }

    /// S6 申し送りの follow-up: [`grant_service_acl_for`]が`BantoHub`以外の
    /// サービス名（`BantoHubSink`）にも同じ ACE を付与できることを実機で
    /// 確認する - `BantoHubSink`サービスの事前インストールが必要なため
    /// `#[ignore]`（このワークスペースの制約でこのタスク自体は実サービスを
    /// インストールしない - `apps/banto-hub-sink/src/service.rs::
    /// grant_service_acl`が`banto-hub-elev.exe grant-service-acl
    /// BantoHubSink`として実行するのと同じ経路）。実行後は
    /// `sc sdshow BantoHubSink`で`BantoHub Operators`の SID に対する
    /// `(A;;CCLCRPWP;;;<SID>)`の存在を確認する（PR 本文の手動確認手順）。
    #[cfg(windows)]
    #[test]
    #[ignore = "管理者権限・BantoHubSink サービスの事前インストールが必要 - Windows 実機で手動実行"]
    fn grant_service_acl_for_applies_to_sink_service() {
        setup_operators(None).expect("setup-operators should succeed first");
        grant_service_acl_for("BantoHubSink")
            .expect("grant-service-acl should succeed against an installed BantoHubSink service");
    }

    // `grant_profile_acl_applies_to_default_profile`（`#[ignore]`、本物の`%ProgramData%`を
    // 触る）は #626 で消した。手順・反証は`crate::profile_grant`のテスト（偽物の
    // `HubElevOps`と、一時フォルダのルートの実物）が受け持つ。

    /// #973: Program Files の中だけ通す（境界・大文字小文字・場所が分からないときは止める）。
    #[cfg(windows)]
    #[test]
    fn is_inside_program_files_checks_boundaries() {
        use std::path::{Path, PathBuf};
        let dirs = vec![
            PathBuf::from(r"C:\Program Files"),
            PathBuf::from(r"C:\Program Files (x86)"),
        ];
        let inside = |p: &str| is_inside_program_files(Path::new(p), &dirs);
        assert!(inside(r"C:\Program Files\BantoHub\banto-hub.exe"));
        assert!(inside(r"C:\Program Files (x86)\BantoHub\banto-hub.exe"));
        assert!(inside(r"c:\PROGRAM FILES\bantohub\banto-hub.exe"));
        assert!(!inside(r"C:\Program Files"));
        assert!(!inside(r"C:\Program FilesX\BantoHub\banto-hub.exe"));
        assert!(!inside(r"C:\Users\a\Program Files\banto-hub.exe"));
        assert!(!inside(r"D:\BantoHub\banto-hub.exe"));
        assert!(!is_inside_program_files(
            Path::new(r"C:\Program Files\BantoHub\banto-hub.exe"),
            &[]
        ));
    }

    /// #973: 外なら前提条件の誤りとして止める文言（頭は 1 回だけ）。
    #[cfg(windows)]
    #[test]
    fn ensure_inside_program_files_refuses_outside_with_a_clear_line() {
        use std::path::{Path, PathBuf};
        let dirs = vec![PathBuf::from(r"C:\Program Files")];
        assert!(ensure_inside_program_files(
            Path::new(r"C:\Program Files\BantoHub\banto-hub.exe"),
            &dirs
        )
        .is_ok());
        let err =
            ensure_inside_program_files(Path::new(r"C:\Temp\banto-hub.exe"), &dirs).unwrap_err();
        let line = failure_line(&err);
        assert!(line.starts_with(
            "banto-hub-elev: C:\\Temp\\banto-hub.exe は Program Files の外にあります"
        ));
        assert_eq!(line.matches("banto-hub-elev: ").count(), 1);
        let err =
            ensure_inside_program_files(Path::new(r"C:\Program Files\BantoHub\banto-hub.exe"), &[])
                .unwrap_err();
        let line = failure_line(&err);
        assert!(line.starts_with("banto-hub-elev: Program Files の場所を確かめられない"));
        assert_eq!(line.matches("banto-hub-elev: ").count(), 1);
    }

    /// #973: 正規化は実ファイルで、`\\?\`付き・付きでない・（取れれば）8.3 のどれからでも同じ
    /// パスになり、Program Files 側と同じ表記で比べられる。無いファイルは`Err`。
    #[cfg(windows)]
    #[test]
    fn normalize_existing_unifies_verbatim_and_short_names() {
        use std::path::PathBuf;
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("Program Files Long Name");
        std::fs::create_dir(&sub).unwrap();
        let exe = sub.join("banto-hub.exe");
        std::fs::write(&exe, b"x").unwrap();

        let plain = normalize_existing(&exe).unwrap();
        assert!(!plain.to_string_lossy().starts_with(r"\\?\"));
        let verbatim = PathBuf::from(format!(r"\\?\{}", plain.display()));
        let from_verbatim = normalize_existing(&verbatim).unwrap();
        assert_eq!(plain, from_verbatim);

        // 同じ関数に通した親と比べられる（表記がそろう）。
        let parent = normalize_existing(tmp.path()).unwrap();
        assert!(is_inside_program_files(&from_verbatim, &[parent]));

        // 8.3 は環境（ボリュームの設定）によって作られない。取れたときだけ確かめる。
        if let Some(short) = short_path(&exe) {
            if short.to_string_lossy().contains('~') {
                assert_eq!(normalize_existing(&short).unwrap(), plain);
            }
        }

        assert!(normalize_existing(&sub.join("missing.exe")).is_err());
    }

    #[cfg(windows)]
    fn short_path(path: &std::path::Path) -> Option<std::path::PathBuf> {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut buf = vec![0u16; 1024];
        // SAFETY: `wide`は NUL 終端、`buf`は`buf.len()`要素書ける。
        let n = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 || n as usize >= buf.len() {
            return None;
        }
        Some(std::path::PathBuf::from(std::ffi::OsString::from_wide(
            &buf[..n as usize],
        )))
    }

    /// `ProfileAclRefused`の文言（[`failure_line`]で出す最後の行）。
    #[test]
    fn profile_acl_refused_wording() {
        assert_eq!(
            ElevatedError::ProfileAclRefused(ElevatedAction::GRANT_PROFILE_ACL).to_string(),
            "banto-hub-elev: 'grant-profile-acl' を中止しました（理由は上の行）"
        );
    }

    /// #642（#641 の実機確認の Nit 6）: 断ったときの最後の行は、頭（`banto-hub-elev: `）が
    /// 1 回だけ（golden）。文言に頭があるものはそのまま、頭の無い文言（`transparent`で包んだ
    /// `ProfileIdError`・`banto-hub: `で始まるサービスの文言）には 1 回だけ付ける。
    #[test]
    fn failure_line_has_the_prefix_exactly_once() {
        let cases: Vec<(ElevatedError, &str)> = vec![
            (
                ElevatedError::ProfileAclRefused(ElevatedAction::GRANT_PROFILE_ACL),
                "banto-hub-elev: 'grant-profile-acl' を中止しました（理由は上の行）",
            ),
            (
                ElevatedError::ProfileAclRefused(ElevatedAction::SERVICE_INSTALL),
                "banto-hub-elev: 'service-install' を中止しました（理由は上の行）",
            ),
            (
                ElevatedError::InvalidArgs("x".to_string()),
                "banto-hub-elev: 引数が不正です: x",
            ),
            (
                ElevatedError::ProfileTargetUnsafe("y".to_string()),
                "banto-hub-elev: y",
            ),
            (
                ElevatedError::ProfileInUse {
                    id: "default".to_string(),
                },
                "banto-hub-elev: profile 'default' は使用中です（Hub のサービスかアプリが開いています - Global\\BantoHub.default）。サービスとアプリを止めてから、もう一度実行してください。何も変えていません",
            ),
            (
                ElevatedError::ProfileId(crate::profile_paths::ProfileIdError::Empty),
                "banto-hub-elev: profile id を空にすることはできません",
            ),
            (
                ElevatedError::from(crate::service_manager::ServiceManagerError::AccessDenied),
                "banto-hub-elev: banto-hub: サービス操作の権限がありません（管理者権限が必要です）",
            ),
        ];
        for (err, expected) in cases {
            let line = failure_line(&err);
            assert_eq!(line, expected, "{err:?}");
            assert_eq!(line.matches("banto-hub-elev: ").count(), 1, "{line}");
        }
    }
}
