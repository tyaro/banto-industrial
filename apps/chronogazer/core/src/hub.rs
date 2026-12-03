//! Hub 接続（#332 chronogazer 分）: `banto-hub-bootstrap` をこのアプリの
//! 設定ストア・OS キーリングに配線するサービス層。
//!
//! chronogazer はこれまで banto-hub に接続するコードを一切持っていなかった
//! （PLC 直結の独立アプリで、設定画面の「接続」は自アプリの LAN 公開設定）。
//! したがってここは「既存接続の認証自動化」ではなく **Hub 接続機能の新規
//! 実装**にあたる。
//!
//! # 役割分担
//!
//! * 発行規則・6 状態・スコープのホワイトリストは
//!   [`banto_hub_bootstrap`] 側にある（アプリ非依存）。このモジュールは
//!   「どこに保存するか」だけを与える。
//! * 平文の API キーは **KeyStore だけ**に入る（[`KeyStore`]。デスクトップと
//!   `chronogazer-server` は `<root>\secrets\hub-keys\` の DPAPI のファイル
//!   （`crate::key_store`、#392 B2-4b。それまでのデスクトップは OS キーリング））。設定 KV
//!   には [`HubRecord`] の JSON（接続先・キー ID・キー名・キーリングの
//!   アカウント名・選択タグ）しか書かない - この型にキー欄が無いことが、
//!   「設定 DB に平文が無い」ことの根拠になる。
//! * **購読（`TagClientHandle`/`start`）はこちらの仕事**（#383 段階1）。
//!   bootstrapper は [`Bootstrapper::rest_client`] で認証済みクライアントを
//!   渡すだけで、世代は所有しない。
//!
//! # 購読の世代（#383 段階1）
//!
//! **1 接続 = 1 世代**。世代の同一性は「接続先 + 購読するタグ集合（external
//! name のソート済み集合）」（[`Generation::fingerprint`]）で決める。これが一致し、
//! かつ資格情報が変わっていない限り [`HubService::reconcile`] は**何もしない**。
//! 設定画面が [`HubService::status`] をポーリングするたびに WS を張り直すのを
//! 防ぐ、この節で一番大事な不変条件。
//!
//! そのほかの規律:
//!
//! * 購読要求にはプロトコルで表せる名前をすべて渡す。SDK が現世代の catalog
//!   に無い名前を部分解決し、アプリは同じスナップショットから `unresolved` と
//!   値を出す。カンマ入り・空白だけの名前は `unsupported` として先に外す。
//!   全件未解決でも SDK の `Unbound` を保ち、次の構成変更で再解決を待つ。
//! * **購読の失敗で [`HubStatus`] の 6 状態を変えない**。接続設定の状態と
//!   購読の状態は別物で、購読が張れない理由は
//!   [`HubSubscriptionView::reason`] に出す。
//! * `banto-serve`（[`UnavailableKeyStore`]）は keyring を持てないので
//!   [`Bootstrapper::rest_client`] が `None` を返し、購読を張れない。
//!   これはエラーではなく、理由付きの「停止」として表示する。
//! * **値が二度と流れない状態を作らない**: 1 本の常駐タスク（supervisor）が
//!   30 秒ごとに「自力では復帰しない世代」だけを拾って張り直す - 世代が無い
//!   ／`Unauthorized`／エラーで終了した `Stopped`／メタデータ不一致で
//!   backoff まで進んだ `Reconnecting`。タグの解決は SDK が担う。
//!   詳しくは [`HubService::spawn_supervisor`]。
//! * **Hub がキーを使えないと言って閉じた理由を落とさない**（#446）:
//!   `banto-tagclient` は close 1008 の理由（失効・期限切れ・トリップ・
//!   存在しない・未知）を `Unauthorized` + `last_error` で出す。こちらは
//!   それを [`Subscription::credential_rejection`] に覚え、世代を止めた後も
//!   `last_error` に出し続ける（画面の案内が理由ごとに変わる）。見張りは
//!   トリップ（と未知の理由）だけをゆっくり再試行し、失効・期限切れ・
//!   存在しないは再試行しない - キーの入れ直し（`connect` /
//!   `adopt_manual_key`）を待つ（[`retry_pace`]）。
//!
//! # 収集への供給（#383 段階3 P3、2026-10-10 オーナー決定 H2〜H4）
//!
//! Hub 経由のタグ（`plc_connections.protocol = hub` の接続の下のタグ）は
//! `banto-collect` が PLC のタグと同じ tstore・同じ書き手・同じイベントで
//! 収集する。ここはそのための**値の出口**だけを持つ:
//!
//! * **購読するタグ集合 = 登録済みの hub タグ ∪ 収集の需要**（#383 段階3 P4、
//!   2026-10-11 オーナー決定。[`wanted_tags`]）。登録済みのタグは
//!   レジストリの**有効な** hub 接続の下のすべてのタグの `address` = 外部名
//!   （Hub 接続を無効にすると購読から外れる。2026-10-11 オーナー決定）
//!   （[`Subscription::registered`]、H3 の同一性）で、**収集を止めていても
//!   Hub の接続が設定されている限り購読する**（設定画面が登録済みのタグの
//!   現在値を出せるように）。需要（[`Subscription::collect_demand`]）は収集の
//!   開始のたびにレジストリの有効なタグから作り（[`HubService::prepare_collect`]）、
//!   開始時の突き合わせの後の計画に絞る（[`HubService::narrow_collect`]）。
//!   需要は登録済みの部分集合なので、**収集の開始・停止では購読の集合が
//!   変わらず、張り直さない**。変わるのは登録を変えたときだけ
//!   （[`HubService::registry_changed`]。そのときは 1 回張り直す - 下の
//!   「登録の反映」）。どちらも**設定 KV には書かない**（正はレジストリ）。
//! * **画面の選択（`hub.record.selected_tags`）は P4 で購読から外した**。
//!   P3 までは選択 ∪ 需要を購読しており、収集中に選択を変えるたびに張り直して
//!   数周期の切断と Bad が出ていた。選択は読み取りだけ残す（「Hub から追加」の
//!   ダイアログが 1 度だけ事前にチェックする移行用。
//!   [`HubService::catalog_for_registration`] / [`HubService::clear_legacy_selection`]）。
//! * **登録の反映**: 登録済みの集合はレジストリを読み直して作る
//!   （[`HubService::refresh_registered`]）。読み直すのは突き合わせの頭・
//!   見張りの各周期・レジストリを変えた REST / Tauri の後
//!   （[`HubService::registry_changed`]）の 3 か所で、集合が変わったときだけ
//!   張り直しを 1 本予約する。`banto-tagclient` は購読の追加・削除を接続を
//!   保ったまま行う口を持たない（`RestClient::start(requests)` の要求は世代の
//!   間固定）ので、**収集中に hub タグを追加・削除すると、張り直しの間（数周期）
//!   Hub 経由のタグは Bad になり、Hub の接続キーで切断・再接続のイベントが出る**。
//!   登録を変えたときだけなので許容する（同オーナー決定）。
//! * **収集が読むのは `watch` の写しだけ**（[`HubFeed`] / [`HubSampler`]）。
//!   世代を張ったときに `TagClientHandle::state_watch()` を差し込み、止めた
//!   ときに外す。収集の周期は `std::sync::RwLock` の読み取り 1 回 +
//!   `watch::borrow` 1 回で、**購読ロック（非同期）も操作ロックも取らない**
//!   ので、Hub への往復中の操作に収集の周期を待たせない。ロック順序は
//!   操作 → 購読 → [`HubFeed`]（葉）で、葉から上へは取りに行かない。
//! * **需要の変化を取りこぼさない**: 需要を変えたら
//!   [`Subscription::demand_pending`] を立て、突き合わせ
//!   （[`HubService::reconcile_generation`]）が今の需要で判断した時点で降ろす
//!   （世代を持てない分岐でも降ろす - その後の再試行は通常の見張りの規則が
//!   決め、張るときは必ずその時点の需要で計画する）。見張りは立っている間
//!   だけ追加で張り直しに行く（立っていなければ叩かない）。
//!   収集の開始は待てるだけ待つが（[`HUB_COLLECT_PREPARE_TIMEOUT`]）、
//!   打ち切っても需要と旗は残るので、見張りが後から反映する。打ち切った側の
//!   処理は止めずに走り切らせる（`tokio::time::timeout` で途中を落とさない -
//!   突き合わせの途中で落とすと世代の後始末が半端になる）。走り切った処理は
//!   **その時点の**需要で計画するので、後から来た停止（需要の取り下げ）を
//!   巻き戻さない。
//!
//! # 同期 trait と非同期設定ストアの橋渡し
//!
//! [`BootstrapState`] は意図的に同期 trait（crate 側の設計、`KeyStore` が
//! 元々ブロッキングな OS 呼び出しであることに合わせている）だが、
//! [`SettingsService`] は sqlx で非同期。そこで [`SettingsMirror`] という
//! 小さなインメモリの写しを置き、[`HubService`] が bootstrapper を呼ぶ
//! **前に設定から hydrate し、後に変更があれば flush する**。
//! `block_on`/`block_in_place` は使わない（tauri のコマンドは既に非同期
//! ランタイム上で走っているため、同じランタイムで待つと panic する）。

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use banto_collect::{
    ExternalQuality, ExternalReading, ExternalSnapshot, ExternalSource, HubCatalog,
};
use banto_core::BantoError;
use banto_hub_bootstrap::{
    error::{Error as BootstrapError, ErrorKind as BootstrapErrorKind},
    BootstrapState, Bootstrapper, CredentialIdentity, HubConnection, HubRecord, HubStatus,
    HubTlsSource, KeyStore, UnreachableCause,
};
use banto_tagclient::{
    BindingRequest, CatalogTag, Endpoint, ErrorKind as TagErrorKind, TagClientConnectionState,
    TagClientHandle, TagClientState, ValueQuality, ValuesSnapshot,
};
use serde::Serialize;
use tokio::sync::{watch, Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};

use crate::hub_tls::HubTlsPolicy;
use crate::settings::SettingsService;

/// `banto-hub` が発行するキー名の先頭に付くアプリ識別子。
pub const APP_ID: &str = "chronogazer";

/// 設定 KV のキー。`hub.record` は [`HubRecord`] の JSON、
/// `hub.installation_id` はこのインストールの一意 ID。
const KEY_HUB_RECORD: &str = "hub.record";
const KEY_HUB_INSTALLATION_ID: &str = "hub.installation_id";

/// 画面に出す 1 タグ分（`GET /api/v1/tags` の catalog 行のうち、選択 UI に
/// 必要な列だけ）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubTagView {
    pub external_name: String,
    /// Hub 側の接続先名（タグ選択のツリーの階層。#1179 PR6b）。
    pub connection: String,
    /// Hub 側の収集グループ名（同上）。
    pub group: String,
    pub name: String,
    pub data_type: String,
    pub unit: Option<String>,
    /// Hub 側のタグの小数桁（#383 段階3 P4: 「Hub から追加」で登録する
    /// タグの小数桁の初期値に複製する）。
    pub decimals: i64,
    pub tag_kind: String,
}

impl From<&CatalogTag> for HubTagView {
    fn from(tag: &CatalogTag) -> Self {
        Self {
            external_name: tag.external_name.clone(),
            connection: tag.connection.clone(),
            group: tag.group.clone(),
            name: tag.name.clone(),
            data_type: tag.data_type.clone(),
            unit: tag.unit.clone(),
            decimals: tag.decimals,
            tag_kind: tag.tag_kind.clone(),
        }
    }
}

/// 「Hub から追加」（#383 段階3 P4）のダイアログが 1 回の往復で必要と
/// するもの。**editor が読める**ので、[`HubView`] の接続先・キー名は
/// 載せない（`admin` 限定の設定画面だけが見る情報）。
///
/// * `tags` は [`HubView::tags`] と同じく、catalog を**読めたときだけ**
///   `Some`（`[]` は「読めて 0 件」）。
/// * `registered` はレジストリに登録済みの外部名（hub 接続の下のタグの
///   `address`）。ダイアログは「登録済み」として選べなくする。
/// * `legacy_selection` は P4 より前の設定画面で選んでいたタグ
///   （`hub.record.selected_tags`）。**自動ではタグにしない**（グループと
///   周期を持たないため）。ダイアログが 1 度だけ事前にチェックして注記を
///   出し、最初の登録が成功したとき（または明示的に「使わない」を選んだ
///   とき）に消す（[`HubService::clear_legacy_selection`]）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubCatalogView {
    pub status: HubStatus,
    pub tags: Option<Vec<HubTagView>>,
    pub registered: Vec<String>,
    pub legacy_selection: Vec<String>,
}

/// Hub 接続画面が 1 回の往復で必要とするものすべて。`status` は
/// `banto-hub-bootstrap` の 6 状態の判別共用体をそのまま載せる
/// （`{"state":"connected","tagCount":0}` 等）。
///
/// `tags` は catalog を**実際に読めたときだけ** `Some`。読めなかったときに
/// 空配列を返すと「タグ 0 件で接続済み」と区別が付かなくなるため、
/// `null` と空配列を意図的に別物にしている（受入条件）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubView {
    pub status: HubStatus,
    pub endpoint: Option<String>,
    pub key_name: Option<String>,
    /// P4 より前の設定画面で選んでいたタグ（後方互換で読むだけ。**購読の
    /// 対象ではない** - モジュール doc「収集への供給」）。
    pub selected_tags: Vec<String>,
    pub tags: Option<Vec<HubTagView>>,
    /// 購読の状態（#383 段階1）。`status` の 6 状態とは**別軸**で、購読が
    /// 張れなくても 6 状態は汚れない。
    pub subscription: HubSubscriptionView,
    /// 保存済みの接続先を TLS の決まり（[`HubTlsPolicy`]、#644）で使わなかった理由と
    /// 次の一手。このとき `status` は `Unreachable { cause: hub_tls }` で、何も送って
    /// いない。それ以外は `None`。
    pub endpoint_problem: Option<String>,
    /// 同じ PC の Hub の証明書の置き場についての警告（#1121 PR4a、
    /// [`HubTlsPolicy::warnings_for`]）: 片方の置き場が確かめに通らない・失効した、失効の
    /// 記録が消された・直された、確かめが終わらない。**接続できている間も**出る（片方が
    /// 良いとき、もう片方の問題が誰にも見えなくなるのを防ぐ）。無ければ空。
    pub tls_warnings: Vec<String>,
}

impl HubView {
    fn new(
        status: HubStatus,
        record: Option<&HubRecord>,
        tags: Option<Vec<HubTagView>>,
        subscription: HubSubscriptionView,
        endpoint_problem: Option<String>,
        tls_warnings: Vec<String>,
    ) -> Self {
        Self {
            status,
            endpoint: record.map(|record| record.endpoint.clone()),
            key_name: record.and_then(|record| record.key_name.clone()),
            selected_tags: record
                .map(|record| record.selected_tags.clone())
                .unwrap_or_default(),
            tags,
            subscription,
            endpoint_problem,
            tls_warnings,
        }
    }
}

/// 画面に出す 1 値分（`TagClientState::current()` の `ValuesSnapshot` の
/// 1 行）。`v` が `null` なのは「値がまだ無い」であって 0 ではない。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubValueView {
    pub tag: String,
    pub v: Option<f64>,
    /// `good|stale|bad`、または Hub が送ってきた未知のラベルそのまま
    /// （`banto-tagclient` が `Unknown(raw)` を保つのと同じで、知らない品質を
    /// `good` に丸めない）。
    pub q: String,
    pub t: i64,
    /// `real|simulation|computed|...`、または未知のラベルそのまま。
    pub value_source: String,
}

/// 購読の状態（#383 段階1）。**ネットワークを叩かずに**組み立てられる
/// （`watch::Receiver` を読むだけ）ので、設定画面のポーリングはこれを見る。
///
/// `values` が入るのは `state == "live"` のときだけ:
/// [`TagClientState::current`] は Live 以外で `None` を返す仕様なので、
/// その性質にそのまま乗る（**Live でないのに古い値を出さない**）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubSubscriptionView {
    /// `stopped|connecting|handshaking|live|rebinding|unbound|reconnecting|unauthorized`
    /// （[`TagClientConnectionState`] の `Display` と同じ綴り）。
    pub state: &'static str,
    /// 停止している理由（タグ未選択 / キーリング不可 / 未接続など）。
    /// 世代を持っているときは `None`。
    pub reason: Option<String>,
    /// SDK が確定した購読対象の件数。スナップショットが無い間は要求件数。
    pub subscribed_count: usize,
    /// 購読の対象として登録されている外部名（#383 段階3 P4: レジストリの
    /// **有効な** hub 接続の下のタグ。収集の有無に関わらず購読する。Hub 接続を
    /// 無効にすると外れる - 2026-10-11 オーナー決定）。ソート済み。
    /// 設定画面はこれを「登録済みの Hub タグ」として読み取り専用で出す。
    pub registered: Vec<String>,
    /// 登録したのに catalog に無かった external name（Hub から消えた／権限で
    /// 見えない）。**空表示に潰さない**。
    pub unresolved: Vec<String>,
    /// そのままでは購読要求に載せられなかった external name（名前にカンマを
    /// 含む・空白だけ）。
    /// `unresolved` とは**理由が違う**ので混ぜない。
    pub unsupported: Vec<String>,
    /// [`TagClientState::last_error`] の分類名（`ErrorKind::as_str`）。
    ///
    /// 世代が無いとき（`state == "stopped"` + `reason`）も、Hub が close
    /// 1008 で「このキーはもう使えない」と言った理由（`key_revoked` /
    /// `key_expired` / `key_tripped` / `key_not_found` /
    /// `credential_rejected`、#446）は**ここに残す** - 世代を止めた瞬間に
    /// 消すと、画面が理由ごとの案内を出せなくなる
    /// （[`Subscription::credential_rejection`]）。
    pub last_error: Option<String>,
    /// 最後に観測した [`ValuesSnapshot::t`]。**`Live` を離れても消えない**
    /// （`banto-tagclient` の `current()` と違い、こちらで覚えている）。
    /// 更新の粒度は最大 30 秒 - 理由は `Subscription::observe`。
    pub last_value_at: Option<i64>,
    pub values: Vec<HubValueView>,
    /// [`HubView::tls_warnings`] と同じ値（#1121 PR4b）。画面は操作のとき以外
    /// 2 秒ごとにこの購読の状態だけをポーリングするので、**接続できている間に
    /// 見張りの結果で変わる警告**をポーリングで更新するために載せる。
    /// [`Hub::subscription`] が埋める（キャッシュした状態を clone するだけで、
    /// ネットワークは叩かない）。保存済みの接続先が無ければ空。
    pub tls_warnings: Vec<String>,
}

impl HubSubscriptionView {
    /// 世代を持っていないときの形。`unsupported` は理由と独立に出し、
    /// 止まるまでに値を受けた時刻も残す。
    fn stopped(
        reason: Option<String>,
        registered: Vec<String>,
        unsupported: Vec<String>,
        last_error: Option<TagErrorKind>,
        last_value_at: Option<i64>,
    ) -> Self {
        Self {
            state: "stopped",
            reason,
            subscribed_count: 0,
            registered,
            unresolved: Vec::new(),
            unsupported,
            last_error: last_error.map(|kind| kind.as_str().to_owned()),
            last_value_at,
            values: Vec::new(),
            tls_warnings: Vec::new(),
        }
    }
}

/// [`BootstrapState`] のインメモリ実装。[`HubService`] が設定ストアとの
/// 間を往復させる（モジュール doc の「橋渡し」節）。
#[derive(Debug, Default)]
struct SettingsMirror {
    inner: Mutex<MirrorInner>,
}

#[derive(Debug, Default)]
struct MirrorInner {
    record: Option<HubRecord>,
    dirty: bool,
    /// 写しが変わるたびに 1 増える版番号。[`SettingsMirror::mark_flushed`] が
    /// 「今書き終えたのは本当に最新の版か」を判断するのに使う（`HubRecord`
    /// は `PartialEq` を持たないので、値の比較ではなく版で見る）。
    revision: u64,
}

impl SettingsMirror {
    /// 設定から読んだ値で写しを置き換える（dirty はここでクリアする）。
    fn reset(&self, record: Option<HubRecord>) {
        let mut inner = self.inner.lock().expect("hub mirror poisoned");
        inner.record = record;
        inner.dirty = false;
        inner.revision = inner.revision.wrapping_add(1);
    }

    /// 変更があれば「書き戻すべき値」と、その値の版番号を返す
    /// （`Some((rev, None))` = 消去）。**dirty はここでは落とさない**
    /// （[`SettingsMirror::mark_flushed`] の doc 参照）。
    fn pending(&self) -> Option<(u64, Option<HubRecord>)> {
        let inner = self.inner.lock().expect("hub mirror poisoned");
        if !inner.dirty {
            return None;
        }
        Some((inner.revision, inner.record.clone()))
    }

    /// 設定ストアへの書き込みが**成功した**ことを伝え、dirty を落とす。
    ///
    /// **なぜ「取ってから書く」をやめたか**（#394 のレビュー P1-2）: 以前の
    /// `take_dirty()` は書き込みの**前に** dirty を落としていたため、
    /// `SettingsService::set` が失敗すると「変更はどこにも書かれていないのに
    /// 写しは綺麗（dirty=false）」という状態が残った。後続の `flush()` は
    /// 何も書かず、次の [`HubService::hydrate`] が写しを DB の値（＝古い、
    /// あるいはレコード無し）で上書きするので、**発行済みの API キーの記録が
    /// メモリからも消える**。Hub 側にはキーが残っているのに、こちらは
    /// 「前のキー」を知らないので失効させられず、接続し直すたびに 1 本ずつ
    /// 増えていく。成功してから落とせば、失敗は次の `flush()` で再試行される。
    ///
    /// 書き込んでいる間に写しがさらに変わっていたら（版が進んでいたら）
    /// dirty は落とさない - 落とすと**新しい方の変更**が書かれないまま
    /// 消えるため。
    fn mark_flushed(&self, revision: u64) {
        let mut inner = self.inner.lock().expect("hub mirror poisoned");
        if inner.revision == revision {
            inner.dirty = false;
        }
    }

    fn current(&self) -> Option<HubRecord> {
        self.inner
            .lock()
            .expect("hub mirror poisoned")
            .record
            .clone()
    }
}

impl BootstrapState for SettingsMirror {
    fn load(&self) -> Result<Option<HubRecord>, BootstrapError> {
        Ok(self.current())
    }

    fn save(&self, record: &HubRecord) -> Result<(), BootstrapError> {
        let mut inner = self.inner.lock().expect("hub mirror poisoned");
        inner.record = Some(record.clone());
        inner.dirty = true;
        inner.revision = inner.revision.wrapping_add(1);
        Ok(())
    }

    fn clear(&self) -> Result<(), BootstrapError> {
        let mut inner = self.inner.lock().expect("hub mirror poisoned");
        inner.record = None;
        inner.dirty = true;
        inner.revision = inner.revision.wrapping_add(1);
        Ok(())
    }
}

/// OS キーリングが無い実行形態（`banto-serve`: Tauri 非依存の開発・E2E
/// 用サーバー）向けの [`KeyStore`]。
///
/// 読み出しは「エントリ無し」を返し、書き込みは**失敗する** - 平文の API
/// キーを設定 DB やファイルに落とす代替経路を作らないため。この実行形態
/// でも「到達不能な Hub へ接続を試みて `Unreachable` になる」「ロック
/// ダウン済みで `NeedsPairing` になる」といった、キーを保存しない範囲の
/// 動作はそのまま確認できる。
#[derive(Debug, Default)]
pub struct UnavailableKeyStore;

impl KeyStore for UnavailableKeyStore {
    fn get(&self, _account: &str) -> Result<Option<String>, BootstrapError> {
        Ok(None)
    }

    fn set(&self, _account: &str, _secret: &str) -> Result<(), BootstrapError> {
        Err(BootstrapError::with_detail(
            BootstrapErrorKind::KeyStore,
            "この実行形態では OS キーリングを利用できません（デスクトップアプリから設定してください）",
        ))
    }

    fn delete(&self, _account: &str) -> Result<(), BootstrapError> {
        Ok(())
    }
}

/// `banto-hub-bootstrap` のエラーを、このアプリの境界型へ。
///
/// `detail` は crate 側で「鍵・エンドポイントのパスを含めない」と規定されて
/// いるものだけが入る（[`KeyStore`] 実装が返す「キーリングが使えない理由」
/// など）ので、そのまま画面に出してよい。
fn to_banto_error(error: BootstrapError) -> BantoError {
    let detail = error.detail().unwrap_or_default().to_string();
    match error.kind() {
        BootstrapErrorKind::InvalidEndpoint => BantoError::Validation {
            field_errors: vec![banto_core::FieldError {
                field: "endpoint".to_string(),
                message: format!(
                    "接続先は http://ホスト:ポート の形式で入力してください（同じ PC の Hub は {}）",
                    crate::hub_tls::LOOPBACK_HUB_ENDPOINT
                ),
            }],
        },
        // #644: TLS の決まりで断った（loopback の http・証明書を読めない）。理由は
        // `crate::hub_tls` が画面向けに書いたもので、キーや秘密を含まない。
        BootstrapErrorKind::HubTls => BantoError::Validation {
            field_errors: vec![banto_core::FieldError {
                field: "endpoint".to_string(),
                message: if detail.is_empty() {
                    "Hub の TLS の設定のため、この接続先には接続しません".to_string()
                } else {
                    detail
                },
            }],
        },
        BootstrapErrorKind::InvalidKey => BantoError::Validation {
            field_errors: vec![banto_core::FieldError {
                field: "key".to_string(),
                message: "APIキーの形式が正しくありません".to_string(),
            }],
        },
        BootstrapErrorKind::ForbiddenScope => BantoError::Other(format!(
            "このスコープの自動発行は許可されていません: {detail}"
        )),
        BootstrapErrorKind::KeyStore => BantoError::Other(if detail.is_empty() {
            "Hub の API キーの保存先を利用できません".to_string()
        } else {
            detail
        }),
        BootstrapErrorKind::State => {
            BantoError::Storage(format!("Hub接続設定の保存に失敗しました: {detail}"))
        }
        BootstrapErrorKind::NotConfigured => {
            BantoError::Other("Hubへの接続がまだ設定されていません".to_string())
        }
        // `ErrorKind` は `#[non_exhaustive]`。将来 crate 側に分類が増えた
        // ときも、既知の分類の文言を取り違えるより「不明」として出す。
        _ => BantoError::Other(format!("Hubへの接続に失敗しました: {error}")),
    }
}

// --- #383 段階1: 購読の世代 --------------------------------------------------

/// 購読を張らない理由（[`HubSubscriptionView::reason`]）。接続の 6 状態と
/// 混ざらないよう、購読側だけの語彙にしている。
const REASON_NOT_STARTED: &str = "購読の状態をまだ確認していません。";
const REASON_NOT_CONFIGURED: &str = "Hubへの接続が設定されていません。";
const REASON_NOT_CONNECTED: &str = "Hubに接続できていないため購読していません。";
const REASON_NO_TAGS: &str =
    "Hub 経由のタグが登録されていないため購読していません（「記録」の「Hub から追加」で登録します）。";
const REASON_ALL_UNSUPPORTED: &str =
    "登録したタグの名前が購読プロトコルの制約に合わないため、購読できるタグがありません。";
const REASON_NO_KEY: &str =
    "保存済みのAPIキーを取り出せないため購読できません（デスクトップアプリから接続し直してください）。";
/// キーは取り出せたが Hub に拒否された。[`REASON_NO_KEY`] とは原因も次の
/// 一手も違うので混ぜない（こちらは再接続か手動キーの採用で直る）。
const REASON_KEY_REJECTED: &str =
    "保存済みのAPIキーがHubに拒否されたため購読できません（「接続」で再発行するか、APIキーを採用してください）。";
/// 保存済みのキーが Hub でトリップしている（`HubStatus::KeyTripped`、#446）。
/// [`REASON_KEY_REJECTED`] と違い**キーは捨てない**（管理者が解除すれば同じ
/// キーで戻る）。次の一手（管理者に解除を依頼）は画面が `lastError` の
/// `key_tripped` から案内するので、ここでは事実だけを書く。
const REASON_KEY_TRIPPED: &str =
    "保存済みのAPIキーがHubでトリップ（一時停止）しているため購読できません。";
/// アプリを終了している最中（[`HubService::shutdown`]）。**この理由になった
/// 世代は二度と張り直されない** - 見張りは停止済みで、`resume()` も
/// 起こし直さない。ほかの停止理由（環境が直れば復帰する）と混ぜないために
/// 独立した語彙にする。
const REASON_SHUTTING_DOWN: &str = "アプリを終了しているため購読を停止しました。";

/// 購読プロトコル（`banto-tagclient` の `stream_core::validate_tag_selection`）
/// が受け付けない external name か。
///
/// 購読要求はタグ名をカンマ区切りで並べるため、**名前自体にカンマを含める
/// ことができない**。空白だけの名前も同様に拒否される。`RestClient::start`
/// はこの検査をしない（重複と空だけを見る）ので、1 件混ざると**ワーカーが
/// 毎回 `InvalidTagSelection` で失敗し、購読全体が死ぬ**（retryable でも
/// rebindable でもない）。したがってアプリ側で先に落とし、**残りのタグは
/// 購読する**。
///
/// 名前の綴りだけを見る（catalog は引かない）。
fn is_unsupported_tag_name(name: &str) -> bool {
    name.trim().is_empty() || name.contains(',')
}

/// 選択された外部名のうち、購読プロトコルに載せられない名前だけを分ける。
/// SDK には対応する名前をすべて渡し、catalog との突き合わせを任せる。
struct BindingPlan {
    requests: Vec<BindingRequest>,
    unsupported: Vec<String>,
}

fn plan_bindings(selected: &[String]) -> BindingPlan {
    let mut seen: HashSet<&str> = HashSet::with_capacity(selected.len());
    let mut requests = Vec::with_capacity(selected.len());
    let mut unsupported = Vec::new();
    for name in selected {
        if !seen.insert(name.as_str()) {
            continue;
        }
        if is_unsupported_tag_name(name) {
            unsupported.push(name.clone());
        } else {
            requests.push(BindingRequest {
                binding_key: name.clone(),
                external_name: name.clone(),
            });
        }
    }
    BindingPlan {
        requests,
        unsupported,
    }
}

/// 世代の同一性。**接続先（正規化済み）+ 購読するタグ集合**で、これが一致
/// するなら張り直さない。
///
/// タグ集合は **external name のソート済み集合**。SDK は購読も再バインドも
/// 名前で行う（2026-09-30 オーナー決定、docs/scada/scada-design.md §9.6）ので、Hub
/// 側でタグを消して同じ名前で作り直して `StableTagId` が変わっても、SDK が次の
/// 再バインドで名前から解決し直す。したがって fingerprint に ID を含めなくても
/// 「古い ID に固定されて unresolved のまま復帰しない」（Copilot F4）は起きない。
type Fingerprint = (String, Vec<String>);

/// [`Subscription::last_value_at`] が「どの購読についての事実か」を表す
/// **粗い**同一性: 正規化した接続先 + 選択タグ（ソート済み）。
///
/// [`Fingerprint`] と違って選択タグ全部（購読できなかった名前も含む）から作り、
/// catalog を要らない。catalog を読めていないとき（切断中・認証エラー中）にも
/// 計算できる必要があるため - 「同じ購読が止まっているだけ」かどうかは、まさに
/// catalog を読めない場面で判断したい。
type SubscriptionIdentity = (String, Vec<String>);

fn subscription_identity(
    record: Option<&HubRecord>,
    registered: &[String],
    collect_demand: &[String],
) -> Option<SubscriptionIdentity> {
    let record = record?;
    Some((
        fingerprint_endpoint(&record.endpoint),
        wanted_set(registered, collect_demand),
    ))
}

/// 購読するタグ集合（#383 段階3 P4、2026-10-11 オーナー決定）: レジストリに
/// **登録済みの** hub タグの外部名の後ろに、収集の需要を並べたもの。重複は
/// [`plan_bindings`] が畳むのでここでは残してよい。
///
/// P3 までは画面の選択（`hub.record.selected_tags`）∪ 需要だった。選択を
/// 収集中に変えるたびに購読を張り直し、数周期の切断と Bad が出たため、P4 で
/// 選択を購読から外した（選択は読み取りだけ残す - 移行の事前チェック用）。
/// 需要は収集の対象（有効なタグ）で、登録済みの部分集合なので、収集の開始・
/// 停止では集合が変わらない（張り直さない）。変わるのは登録が変わったときだけ。
fn wanted_tags(registered: &[String], collect_demand: &[String]) -> Vec<String> {
    registered.iter().chain(collect_demand).cloned().collect()
}

/// [`wanted_tags`] のソート済み・重複なしの集合（同一性の比較用）。
fn wanted_set(registered: &[String], collect_demand: &[String]) -> Vec<String> {
    let mut tags = wanted_tags(registered, collect_demand);
    tags.sort();
    tags.dedup();
    tags
}

/// 外部名の並びを比較用に正規化する（前後の空白を落とし、空を捨て、ソートして
/// 重複を畳む）。レジストリ・収集の需要のどちらにも使う。
fn normalized_names(names: Vec<String>) -> Vec<String> {
    let mut names: Vec<String> = names
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// 覚えている「最後に値を受けた時刻」を、これからの購読でも出してよいか。
///
/// * **残す** = 同じ購読が止まっているだけ（終端エラー・再試行待ち・
///   `Unauthorized` / `Rebinding`）。**いつまでデータが来ていたかは記録計の
///   診断に効く**ので、止まった瞬間に消してはいけない。
/// * **消す** = その購読がもう無い（切断・未設定）か、別物になった（接続先が
///   変わった・選択タグが変わった）。**別の Hub・別のタグ集合の時刻を出すと
///   嘘になる。**
fn keeps_last_value_at(
    recorded: Option<&SubscriptionIdentity>,
    next: Option<&SubscriptionIdentity>,
) -> bool {
    match (recorded, next) {
        (Some(recorded), Some(next)) => recorded == next,
        _ => false,
    }
}

/// [`plan_bindings`] の要求から [`Fingerprint`] のタグ部分を作る（名前で
/// ソートして、選択の並び替えだけで世代が入れ替わらないようにする）。
fn fingerprint_tags(requests: &[BindingRequest]) -> Vec<String> {
    let mut tags: Vec<String> = requests
        .iter()
        .map(|request| request.external_name.clone())
        .collect();
    tags.sort();
    tags
}

/// 接続先を比較可能な形に正規化する。
///
/// `banto_tagclient::Endpoint` が `banto-hub-bootstrap` と同じ正規化
/// （末尾スラッシュの吸収など）を行うので、そこから導いた不変の URL を鍵に
/// する。`Endpoint` は正規化後の文字列そのものを公開していないため、
/// 決定的に導ける `tags_url()` を使う（値そのものに意味は無く、同じ接続先が
/// 同じ文字列になることだけが要件）。解釈できない綴りのときは入力をそのまま
/// 使う - 「同じなら同じ、違うなら違う」が保てればよい。
fn fingerprint_endpoint(endpoint: &str) -> String {
    Endpoint::new(endpoint)
        .map(|parsed| parsed.tags_url().to_string())
        .unwrap_or_else(|_| endpoint.trim().to_owned())
}

/// 世代の同一性（[`Fingerprint`]）の接続先の部分: 正規化した接続先と、pin した https
/// なら証明書の目印（#644）。
fn fingerprint_endpoint_pinned(endpoint: &str, pin_marker: Option<u64>) -> String {
    let endpoint = fingerprint_endpoint(endpoint);
    match pin_marker {
        Some(marker) => format!("{endpoint}#pin={marker:016x}"),
        None => endpoint,
    }
}

/// 1 つの購読世代。`TagClientHandle` を所有し、その `watch` を読むだけで
/// 状態を出せる。
struct Generation {
    handle: TagClientHandle,
    states: watch::Receiver<TagClientState>,
    fingerprint: Fingerprint,
    started_at: i64,
    /// このサービスが何本目に張った世代か（1 始まり）。ログと、テストが
    /// 「張り直したか／据え置いたか」を見るための観測点。`fingerprint` は
    /// 同じでも張り直すことがある（資格情報の変更・終端状態）ので、同一性の
    /// 比較ではこれを使わない。
    sequence: usize,
    /// この世代を張ったときに保存されていた資格情報（#446）。この世代が
    /// close 1008 で止まったら、その理由はこのキーについての話として覚える
    /// （[`RememberedRejection`]）。
    credential: Option<CredentialIdentity>,
    /// この世代を張ったときの pin の目印（#644、[`HubTlsPolicy::marker_for`]）。pin を
    /// 使わない接続先なら `None`。`fingerprint` にも混ぜてあるが、見張りが再接続中の
    /// 世代の証明書の作り直しを確かめる（[`Subscription::pin_to_recheck`]）ために値でも持つ。
    pin_marker: Option<u64>,
}

/// 現世代の [`TagClientState`] のうち、張り直しの判断に使う部分だけ。
/// 判断を純関数に保つための小さな写し。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GenerationHealth {
    state: TagClientConnectionState,
    /// 直近の失敗の分類。
    last_error: Option<TagErrorKind>,
}

impl GenerationHealth {
    /// 何らかの失敗を経験しているか。
    fn failed(self) -> bool {
        self.last_error.is_some()
    }
}

/// 世代が**終端している**（自力では二度と復帰しない）状態か。
///
/// `banto-tagclient` のワーカーは 2 通りの終わり方をする:
///
/// * `Unauthorized` … 401/403。単発の終端失敗で、再試行しない。
/// * `Stopped` + `last_error` あり … retryable でも rebindable でもない
///   分類（`InvalidTagSelection` など）でワーカーが**終了した**形。
///   **世代（と `TagClientHandle`）は残ったまま**なので、「世代が無い」条件
///   では拾えない。
///
/// どちらもこちらが張り直さない限り値は二度と流れない。
///
/// `last_error` の有無まで見るのは、**起動直後の一瞬も `Stopped`** だから:
/// `start()` した世代は最初の状態が `Stopped`（`last_error` 無し）で、
/// すぐに `Connecting` へ移る。ここを終端扱いにすると、その瞬間に
/// `status()` が走っただけで張り直してしまい、「`status()` のたびに WS を
/// 張り直さない」という一番大事な不変条件が壊れる。正常停止
/// （`shutdown()`）も `last_error` 無しの `Stopped` なので、同じ判定で
/// 区別できる。
fn is_terminal(health: GenerationHealth) -> bool {
    match health.state {
        TagClientConnectionState::Unauthorized => true,
        TagClientConnectionState::Stopped => health.failed(),
        _ => false,
    }
}

/// SDK の再バインドを使い切って backoff に入ったメタデータ不一致か。
/// 通信の backoff や未解決の Binding は SDK に任せる。
fn waits_on_metadata_mismatch(health: GenerationHealth) -> bool {
    health.state == TagClientConnectionState::Reconnecting
        && matches!(
            health.last_error,
            Some(TagErrorKind::RevisionMismatch | TagErrorKind::RuntimeMetadataMismatch)
        )
}

/// 見張りが起こす条件と、同じ fingerprint でも張り直す条件を揃える。
fn needs_rebuild(health: GenerationHealth) -> bool {
    is_terminal(health) || waits_on_metadata_mismatch(health)
}

/// 資格情報が変わったか、現世代が再作成を要するときだけ、同じ要求でも張り直す。
fn must_restart_despite_same_fingerprint(
    trigger: Trigger,
    health: Option<GenerationHealth>,
) -> bool {
    trigger == Trigger::CredentialsChanged || health.is_some_and(needs_rebuild)
}

/// タグ未登録か、全件が購読プロトコル非対応なら、Hub 側が変わっても
/// 購読できない。登録の変更は明示操作と見張りが別に拾う。
fn is_settled_without_a_generation(reason: Option<&str>) -> bool {
    reason.is_some_and(|reason| reason == REASON_NO_TAGS || reason == REASON_ALL_UNSUPPORTED)
}

/// 見張り（[`HubService::spawn_supervisor`]）の 1 周期で再試行すべきか。
/// 判断表はそちらの doc comment にある。純関数なのでテストで固定できる。
fn needs_retry(health: Option<GenerationHealth>, reason: Option<&str>) -> bool {
    match health {
        // 世代が無い: まだ／もう張れていない。ただし catalog を取り直しても
        // 変わらない理由なら撃たない。
        None => !is_settled_without_a_generation(reason),
        Some(health) => needs_rebuild(health),
    }
}

/// 見張りがどの頻度で再試行するか（#446）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetryPace {
    /// 再試行しない（放置してよい、または明示操作を待つ）。
    Idle,
    /// 毎周期（[`SUPERVISOR_INTERVAL`]）。
    EveryTick,
    /// [`SLOW_RETRY_EVERY_TICKS`] 周期に 1 回。
    Slowly,
}

/// トリップ（と未知の理由の 1008）の再試行を何周期に 1 回にするか（#446）。
///
/// 4 周期 = 2 分。トリップは管理者が解除すれば同じキーで戻るので、**解除に
/// 気づける**よう再試行は続ける。ただし解除されるまでは同じ拒否が返るだけ
/// なので、毎周期（30 秒）は撃たない。1 回の再試行は `GET /api/v1/tags` と、
/// 403 を見分けるステータス確認の計 2 往復（読み取りだけで、トリップを
/// 延ばしも増やしもしない）。**Hub 接続の設定画面を開けば**（`status()`）
/// その場で catalog を読み直して張り直すので、解除直後に待たせたくない
/// 利用者には画面側の導線がある。
const SLOW_RETRY_EVERY_TICKS: u32 = 4;

/// close 1008 の理由ごとの再試行の頻度（#446）。`kind` が 1008 の分類で
/// なければ `None`（従来の判断 [`needs_retry`] に任せる）。
///
/// | 分類 | 頻度 | 理由 |
/// | --- | --- | --- |
/// | `KeyTripped` | ゆっくり | 管理者が解除すれば**同じキーで戻る**。解除に気づけるよう続ける |
/// | `CredentialRejected`（未知の理由） | ゆっくり | 新しい Hub の理由かもしれず、戻るかどうか分からない。止め切らず、叩きすぎない |
/// | `KeyRevoked` / `KeyExpired` / `KeyNotFound` | しない | **同じキーでは二度と戻らない**。キーの入れ直し（`connect` / `adopt_manual_key` = [`Trigger::CredentialsChanged`]）が張り直す |
fn credential_rejection_pace(kind: TagErrorKind) -> Option<RetryPace> {
    match kind {
        TagErrorKind::KeyTripped | TagErrorKind::CredentialRejected => Some(RetryPace::Slowly),
        TagErrorKind::KeyRevoked | TagErrorKind::KeyExpired | TagErrorKind::KeyNotFound => {
            Some(RetryPace::Idle)
        }
        _ => None,
    }
}

/// 見張りの 1 周期で再試行するか・どの頻度でか（#446、純関数）。
///
/// **checklist §5「見張りの『放置してよい状態』を状態名だけで決めない」**:
/// `Unauthorized` という同じ状態名に、`banto-tagclient` は「401/403（理由
/// 無し）」と「close 1008 + 理由」の両方を載せる。前者は従来どおり毎周期
/// （キーが差し替わっていれば直る）、後者は**分類ごと**に決める。
///
/// * 世代がある: その世代の `last_error` が 1008 の分類ならそれで決める。
///   それ以外は従来の [`needs_retry`]。**覚えている分類は見ない** - 新しい
///   世代が張れて進行中なら、古い拒否の記憶で割り込まない。
/// * 世代が無い: 覚えている分類（`remembered`、
///   [`Subscription::credential_rejection`]）があればそれで決める。世代を
///   止めた後（`status()` が catalog の 401/403 で止めた場合など）も、理由を
///   忘れて 30 秒ごとに撃ち直す形に戻らないため。無ければ従来の判断。
fn retry_pace(
    health: Option<GenerationHealth>,
    reason: Option<&str>,
    remembered: Option<TagErrorKind>,
) -> RetryPace {
    let rejection = match health {
        // `banto-tagclient` は 1008 の分類を `Unauthorized`（終端）にしか載せ
        // ない。ほかの状態に載っていても（あり得ないが）分類では決めない -
        // 「起こすなら張り直す」（`Unauthorized` は [`is_terminal`]）を保つため。
        Some(health) => health
            .last_error
            .filter(|_| health.state == TagClientConnectionState::Unauthorized),
        // 落ち着いた停止（タグ未選択・全部購読不可）はキーの状態に関係なく
        // 撃っても変わらない（張る要求が無い）。覚えている理由より優先する。
        None if is_settled_without_a_generation(reason) => return RetryPace::Idle,
        None => remembered,
    };
    if let Some(pace) = rejection.and_then(credential_rejection_pace) {
        return pace;
    }
    if needs_retry(health, reason) {
        RetryPace::EveryTick
    } else {
        RetryPace::Idle
    }
}

/// この周期で実際に再試行するか（純関数）。`waited` は「ゆっくり」の
/// 待ち周期のカウンタで、呼び出し側（[`Subscription::slow_retry_ticks`]）が
/// 持つ。`Slowly` 以外になったら数え直す。
fn takes_this_tick(pace: RetryPace, waited: &mut u32) -> bool {
    match pace {
        RetryPace::Idle => {
            *waited = 0;
            false
        }
        RetryPace::EveryTick => {
            *waited = 0;
            true
        }
        RetryPace::Slowly => {
            *waited = waited.saturating_add(1);
            if *waited >= SLOW_RETRY_EVERY_TICKS {
                *waited = 0;
                true
            } else {
                false
            }
        }
    }
}

/// 覚えている「Hub がこのキーは使えないと言った理由」と、**それがどのキーに
/// ついての話か**（#446）。
///
/// 理由だけを覚えると、別のキー・別の時点についての判定が混ざる（#449 の
/// オーナーレビュー P2 3 件はすべてこの型）: 採用しなかった候補キーの判定で
/// 保存中のキーの理由を上書きする、新しいキーを保存したのに古いキーの理由で
/// 再試行を止め続ける、など。そこで理由には**判定の対象になった資格情報**
/// （[`CredentialIdentity`]、接続先 + キーのプロセス内の識別子）を添え、
/// 今保存している資格情報と一致するときだけ使う。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RememberedRejection {
    kind: TagErrorKind,
    /// 理由の対象の資格情報。世代の close 1008 なら、その世代を張ったキー。
    /// `None` は「どのキーか確かめられなかった」（keyring が読めなかった等）。
    credential: Option<CredentialIdentity>,
}

/// 覚えている close 1008 の分類を、世代の観測で進める（#446、純関数）。
///
/// * 世代が 1008 の分類で止まっている → それを覚える（新しい理由で上書き）。
///   対象の資格情報は**その世代を張ったキー**。
/// * 世代が `Live` / `Unbound` → 忘れる（このキーは今は使えている）。
/// * それ以外（進行中・通信系の再試行中など）→ そのまま。
fn advance_credential_rejection(
    remembered: Option<RememberedRejection>,
    state: TagClientConnectionState,
    last_error: Option<TagErrorKind>,
    generation_credential: Option<CredentialIdentity>,
) -> Option<RememberedRejection> {
    match last_error {
        Some(kind) if kind.is_credential_rejection() => Some(RememberedRejection {
            kind,
            credential: generation_credential,
        }),
        _ if matches!(
            state,
            TagClientConnectionState::Live | TagClientConnectionState::Unbound
        ) =>
        {
            None
        }
        _ => remembered,
    }
}

/// 覚えている理由を、**今保存している資格情報**と、この往復の REST の判定で
/// 直す（#446 / #449 レビュー、純関数）。
///
/// 1. 覚えている理由の対象が今保存している資格情報でなければ捨てる -
///    キーが入れ替わった（`connect` の再発行・手動キーの採用。最後の検証が
///    失敗していても、保存は済んでいる）か、無くなった（切断）。
/// 2. REST の判定（`verdict`）は、**その判定の対象が今保存している資格情報で
///    あるときだけ**使う（[`credential_rejection_after_status`]）。採用しな
///    かった候補キーの判定は、保存中のキーについて何も言っていない。
/// 3. それ以外はそのまま。
fn settle_credential_rejection(
    remembered: Option<RememberedRejection>,
    verdict: Option<(&HubStatus, CredentialIdentity)>,
    stored: Option<CredentialIdentity>,
) -> Option<RememberedRejection> {
    let remembered = remembered.filter(|memory| memory.credential == stored);
    match (verdict, stored) {
        (Some((status, judged)), Some(stored)) if judged == stored => {
            credential_rejection_after_status(remembered.map(|memory| memory.kind), status).map(
                |kind| RememberedRejection {
                    kind,
                    credential: Some(stored),
                },
            )
        }
        _ => remembered,
    }
}

/// 覚えている close 1008 の理由を、REST の答え（[`HubStatus`]）で直す
/// （#446、純関数）。REST は今のキーについての**最新の**判定なので、それと
/// 矛盾する記憶は捨てる - 画面が「キーを捨てるな」（トリップ）と「新しい
/// キーを」（失効など）を同時に出さないため。
///
/// | REST の答え | 覚えている理由 |
/// | --- | --- |
/// | `KeyTripped`（403 `key_tripped`） | `KeyTripped` にする（1008 を受けていなくても、案内と見張りの頻度をトリップにそろえる） |
/// | `AuthFailed`（401 = 失効・期限切れ・存在しない・キー無し） | `KeyTripped` なら捨てる（もうトリップではない）。失効などはそのまま（REST の 401 は理由を区別しないので、1008 の理由の方が詳しい） |
/// | `Forbidden`（トリップ以外の 403 = キーは通るが読み取り権限が無い） | 失効・期限切れ・存在しない・トリップは捨てる（キーは認証できている）。理由不明はそのまま |
/// | `Connected`（catalog を読めた） | 捨てる（このキーは今は使えている） |
/// | それ以外 | そのまま |
///
/// **判定の対象が保存中の資格情報であることは、呼び出し側
/// （[`settle_credential_rejection`]）が確かめる**。
fn credential_rejection_after_status(
    remembered: Option<TagErrorKind>,
    status: &HubStatus,
) -> Option<TagErrorKind> {
    match (status, remembered) {
        (HubStatus::KeyTripped, _) => Some(TagErrorKind::KeyTripped),
        (HubStatus::Connected { .. }, _) => None,
        (HubStatus::AuthFailed, Some(TagErrorKind::KeyTripped)) => None,
        (
            HubStatus::Forbidden,
            Some(
                TagErrorKind::KeyTripped
                | TagErrorKind::KeyRevoked
                | TagErrorKind::KeyExpired
                | TagErrorKind::KeyNotFound,
            ),
        ) => None,
        (_, remembered) => remembered,
    }
}

/// [`HubService`] が持つ購読スロット。
///
/// 未解決の結果は SDK の現世代から、非対応の名前はアプリの要求から出す。
struct Subscription {
    generation: Option<Generation>,
    /// 世代を持っていない理由。持っているときは `None`。
    reason: Option<String>,
    /// 直近の突き合わせで購読プロトコルに弾かれた名前。
    unsupported: Vec<String>,
    /// 最後に観測した [`ValuesSnapshot::t`]（「いつまで値を受けていたか」）。
    ///
    /// **ここに覚えておく必要がある**: `banto-tagclient` は `Live` を離れると
    /// `current()` を捨てるので、そこから導くと再接続・再バインドに入った
    /// 瞬間に消えてしまう。まさに「最後に受けた時刻」を知りたい場面で消える
    /// ということなので、観測したら保持する。**止まっただけなら残し、購読が
    /// 別物になった／無くなったら消す**（[`keeps_last_value_at`]）。
    last_value_at: Option<i64>,
    /// [`Self::last_value_at`] がどの購読についての事実か。世代が止まっても
    /// 残す値なので、世代とは別に覚える。
    last_value_from: Option<SubscriptionIdentity>,
    /// Hub が close 1008 で「このキーはもう使えない」と言った理由（#446）。
    ///
    /// **世代より長く覚える**: 世代は `status()` の突き合わせ（catalog が
    /// 401/403 → `AuthFailed` / `Forbidden`）や見張りの再試行で止まるが、
    /// そこで理由を捨てると、画面は「失効・期限切れ・トリップ」を出し分け
    /// られず、見張りも理由を忘れて 30 秒ごとに撃ち直す形に戻る。
    ///
    /// * 覚える: 世代を観測したとき・止めるとき
    ///   （[`advance_credential_rejection`]）、保存中のキーについての REST の
    ///   判定がトリップだったとき（[`settle_credential_rejection`]）。
    /// * 忘れる: 世代が `Live` / `Unbound` になった／保存中の資格情報が入れ替わった・
    ///   無くなった（最後の検証の成否に関わらない）／保存中のキーについての
    ///   REST の判定が矛盾した。
    /// * **どのキーの話かを必ず添える**（[`RememberedRejection`]）。
    credential_rejection: Option<RememberedRejection>,
    /// [`RetryPace::Slowly`] の待ち周期のカウンタ（[`takes_this_tick`]）。
    slow_retry_ticks: u32,
    /// レジストリに登録済みの hub タグの外部名（#383 段階3 P4、
    /// [`HubService::refresh_registered`]）。正規化済み（[`normalized_names`]）。
    /// 収集の有無に関わらず購読する（[`wanted_tags`]）。
    registered: Vec<String>,
    /// 収集が要る外部名（#383 段階3 P3、[`HubService::prepare_collect`]）。
    /// 登録済みのタグと合わせて購読する（[`wanted_tags`]）。収集が止まると
    /// 空に戻す（[`HubService::release_collect`]）。正規化済み。
    collect_demand: Vec<String>,
    /// 需要が変わったのに、まだ突き合わせ（[`HubService::reconcile_generation`]）
    /// が今の需要で判断していない。見張りはこれが立っている間だけ追加で
    /// 張り直しに行く（モジュール doc「需要の変化を取りこぼさない」）。
    demand_pending: bool,
    /// 収集が読む現世代の `watch`（[`HubFeed`]）。世代と**同じ場所**で
    /// 差し込み・外す（[`Self::stop`] / [`HubService::reconcile_generation`]）
    /// ので、世代と食い違わない。
    feed: HubFeed,
}

/// 起動直後（まだ一度も突き合わせていない）も「理由付きの停止」で表現する。
/// `reason` の無い停止は「理由を出し忘れている」ことにしたいので、初期値
/// にも理由を入れておく。
impl Default for Subscription {
    fn default() -> Self {
        Self {
            generation: None,
            reason: Some(REASON_NOT_STARTED.to_owned()),
            unsupported: Vec::new(),
            last_value_at: None,
            last_value_from: None,
            credential_rejection: None,
            slow_retry_ticks: 0,
            registered: Vec::new(),
            collect_demand: Vec::new(),
            demand_pending: false,
            feed: HubFeed::default(),
        }
    }
}

impl Subscription {
    /// 登録済みの外部名を差し替える（#383 段階3 P4）。**購読するタグ集合
    /// （[`wanted_set`]）が実際に変わったときだけ** [`Self::demand_pending`] を
    /// 立て、その真偽を返す - 変わらない差し替えで Hub を叩かない（無駄撃ちの
    /// 抑制、checklist §5）。
    fn set_registered(&mut self, names: Vec<String>) -> bool {
        let names = normalized_names(names);
        if names == self.registered {
            return false;
        }
        let before = wanted_set(&self.registered, &self.collect_demand);
        self.registered = names;
        self.mark_pending_if_changed(before)
    }

    /// レジストリから読み直した購読の対象（有効な Hub 接続の下の登録済みのタグ）を
    /// 入れ、**収集の需要もその中に絞る**（2026-10-11 オーナーレビュー P2）。
    ///
    /// 需要は収集の開始の時点の計画なので、収集中に Hub 接続を無効にした・タグを
    /// 消したときに需要だけが古い名前を持ち続けると、和集合（[`wanted_set`]）が
    /// 変わらず購読が続いてしまう（「無効なら購読しない」に反する）。需要は常に
    /// 購読の対象の部分集合に保つ。外した名前は収集の側では「購読していない」＝
    /// Bad + null として記録され（`banto_collect::external` の表の「name absent」）、
    /// 「収集を再起動」で計画から外れる。集合が変われば旗を立てる（1 回の張り直し）。
    ///
    /// レジストリを差し込んだ実行形態（[`HubService::refresh_registered`]）だけが
    /// 呼ぶ。レジストリの無いテスト・実機確認の example は [`Self::set_registered`]。
    fn set_registered_from_registry(&mut self, names: Vec<String>) -> bool {
        let names = normalized_names(names);
        let before = wanted_set(&self.registered, &self.collect_demand);
        self.collect_demand
            .retain(|name| names.binary_search(name).is_ok());
        self.registered = names;
        self.mark_pending_if_changed(before)
    }

    /// 収集の需要を差し替える。立て方は [`Self::set_registered`] と同じ
    /// （集合が変わったときだけ）。
    fn set_demand(&mut self, names: Vec<String>) -> bool {
        let names = normalized_names(names);
        if names == self.collect_demand {
            return false;
        }
        let before = wanted_set(&self.registered, &self.collect_demand);
        self.collect_demand = names;
        self.mark_pending_if_changed(before)
    }

    fn mark_pending_if_changed(&mut self, before: Vec<String>) -> bool {
        let changed = wanted_set(&self.registered, &self.collect_demand) != before;
        if changed {
            self.demand_pending = true;
        }
        changed
    }

    /// 既存の世代を止める。エラーは best effort でログのみ - 購読の後始末で
    /// 接続の状態を壊さない。
    ///
    /// 止める**前に**観測する（[`Self::observe`]）: 世代が close 1008 で
    /// 止まっていたなら、その理由を落とさない（#446）。
    async fn stop(&mut self, reason: Option<String>) {
        self.observe();
        // 収集から先に外す: 止める世代の `watch` を、止めた後まで Live と
        // 読ませない。
        self.feed.publish(None);
        if let Some(generation) = self.generation.take() {
            let (sequence, started_at) = (generation.sequence, generation.started_at);
            if let Err(err) = generation.handle.shutdown().await {
                eprintln!(
                    "banto: Hubの購読の停止に失敗しました（第{sequence}世代 / started_at={started_at}）: {}",
                    err.kind().as_str()
                );
            }
        }
        self.reason = reason;
    }

    /// 現世代の `watch` を覗き、live なスナップショットがあれば
    /// [`Self::last_value_at`] を進める。
    ///
    /// `banto-tagclient` は `Live` のときだけ `current()` を返すので、
    /// **見えているうちに記録しておく**しかない。世代ごとに `watch` を
    /// 購読する専用タスクを立てれば取りこぼしは無くなるが、タスクを増やさず
    /// にこの表示要件は満たせる: 呼ぶのは (1) 画面を開いている間の 2 秒
    /// ポーリング（[`Self::view`]）と (2) 見張りの各周期（30 秒）なので、
    /// **更新の粒度は最大 30 秒**。「最後に値を受けたのはいつか」という
    /// 用途にはその精度で足りる。
    ///
    /// 同じ観測で、close 1008 の理由（[`Self::credential_rejection`]）も
    /// 進める（#446）。
    fn observe(&mut self) {
        let Some(generation) = self.generation.as_ref() else {
            return;
        };
        let state = generation.states.borrow();
        let observed = state.current().map(|s| s.t);
        self.last_value_at = advance_last_value_at(self.last_value_at, observed);
        self.credential_rejection = advance_credential_rejection(
            self.credential_rejection,
            state.connection_state(),
            state.last_error(),
            generation.credential,
        );
    }

    /// 見張りのこの周期で再試行するか（#446）。頻度の判断は [`retry_pace`]、
    /// 「ゆっくり」の間引きは [`takes_this_tick`]。
    fn takes_supervisor_tick(&mut self) -> bool {
        let pace = retry_pace(
            self.health(),
            self.reason.as_deref(),
            self.credential_rejection.map(|memory| memory.kind),
        );
        takes_this_tick(pace, &mut self.slow_retry_ticks)
    }

    /// 見張りが pin を確かめ直すべき世代なら、その世代の pin の目印（#644・#1121 PR4a）。
    /// pin した https の世代なら、**`Live` でも毎周期**確かめる: 証明書の作り直しだけでなく、
    /// 置き場が確かめに通らなくなった（ACL だけが変わった）・失効の記録に拇印が足された
    /// ときも、その証明書を pin から外して張り直す必要があり、それは繋がったままの世代でも
    /// 起きる（docs/hub/hub-desktop-tls-design.md §4.4「毎周期、確かめ直す」）。pin を使わない
    /// 世代では置き場を読まない。
    fn pin_to_recheck(&self) -> Option<u64> {
        self.generation.as_ref()?.pin_marker
    }

    /// これからの購読の同一性を渡し、覚えている最終受信時刻を残すか捨てるかを
    /// 決める。**突き合わせのたびに（世代を張る前に）通す。**
    fn retain_last_value_for(&mut self, next: Option<&SubscriptionIdentity>) {
        if !keeps_last_value_at(self.last_value_from.as_ref(), next) {
            self.last_value_at = None;
            self.last_value_from = None;
        }
    }

    fn view(&mut self) -> HubSubscriptionView {
        self.observe();
        let last_value_at = self.last_value_at;
        let Some(generation) = self.generation.as_ref() else {
            return HubSubscriptionView::stopped(
                self.reason.clone(),
                self.registered.clone(),
                self.unsupported.clone(),
                self.credential_rejection.map(|memory| memory.kind),
                last_value_at,
            );
        };
        let state = generation.states.borrow();
        let snapshot = state.snapshot();
        HubSubscriptionView {
            state: connection_state_str(state.connection_state()),
            reason: None,
            subscribed_count: snapshot.map_or(generation.fingerprint.1.len(), |snapshot| {
                snapshot.resolution.resolved.len()
            }),
            registered: self.registered.clone(),
            unresolved: snapshot
                .map(|snapshot| {
                    snapshot
                        .resolution
                        .unresolved
                        .iter()
                        .map(|binding| binding.external_name.clone())
                        .collect()
                })
                .unwrap_or_default(),
            unsupported: self.unsupported.clone(),
            last_error: state.last_error().map(|kind| kind.as_str().to_owned()),
            last_value_at,
            values: snapshot
                .and_then(|snapshot| snapshot.values.as_deref())
                .map(value_views)
                .unwrap_or_default(),
            tls_warnings: Vec::new(),
        }
    }

    /// 現世代の健康状態（世代が無ければ `None`）。
    fn health(&self) -> Option<GenerationHealth> {
        self.generation.as_ref().map(|generation| {
            let state = generation.states.borrow();
            GenerationHealth {
                state: state.connection_state(),
                last_error: state.last_error(),
            }
        })
    }
}

/// 収集が読む現世代の `watch`（#383 段階3 P3、モジュール doc「収集への供給」）。
///
/// **葉のロック**: 書くのは購読ロックを持った側（世代を張る・止める）だけで、
/// 読むのは収集の周期（[`HubSampler::snapshot`]）。読み手は非同期のロックを
/// 一切取らないので、Hub への往復中も収集の周期は待たされない。
#[derive(Clone, Default)]
struct HubFeed(Arc<std::sync::RwLock<Option<watch::Receiver<TagClientState>>>>);

impl HubFeed {
    fn publish(&self, states: Option<watch::Receiver<TagClientState>>) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = states;
    }
}

/// [`ExternalSource`] の実装（#383 段階3 P3）。[`HubService::collect_source`]
/// が返し、`banto-collect` の Hub 接続のタスクが周期ごとに呼ぶ。
///
/// 返すのは**今の世代が保持している最新値**（sample and hold）。購読は
/// on-change なので、変わらない値は再送されないが、`current()` には残り
/// 続ける - それを周期ごとにそのまま渡す（H4: Hub の `t` で鮮度を判定
/// しない）。世代が無い・Live でないときは [`ExternalSnapshot::down`]。
pub struct HubSampler {
    feed: HubFeed,
}

impl ExternalSource for HubSampler {
    /// `connection_key` は使わない: hub 接続は高々 1 つ（migration 0019 の
    /// 部分一意索引）で、源も 1 つの購読だけなので、どの接続から呼ばれても
    /// 同じ状態を返す。
    fn snapshot(&self, _connection_key: &str) -> ExternalSnapshot {
        let feed = self
            .feed
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(states) = feed.as_ref() else {
            return ExternalSnapshot::down(Some(DETAIL_NO_SUBSCRIPTION.to_owned()));
        };
        let state = states.borrow();
        external_snapshot(state.connection_state(), state.current())
    }
}

/// 収集の `plc_disconnected` に載せる理由（世代が無いとき）。資格情報・
/// 接続先は含めない。
const DETAIL_NO_SUBSCRIPTION: &str = "Hubの購読がありません（未接続・停止中）";

/// 世代の状態から収集に渡す形を作る**純関数**（#383 段階3 P3）。値を渡すのは
/// `Live` かつスナップショットがあるときだけ（`banto-tagclient` は Live 以外で
/// `current()` を返さない - その性質にそのまま乗る）。
fn external_snapshot(
    state: TagClientConnectionState,
    current: Option<&ValuesSnapshot>,
) -> ExternalSnapshot {
    match (state, current) {
        (TagClientConnectionState::Live, Some(snapshot)) => ExternalSnapshot::live(
            snapshot
                .values
                .iter()
                .map(|entry| {
                    (
                        entry.tag.clone(),
                        ExternalReading {
                            value: entry.v,
                            quality: external_quality(&entry.q),
                        },
                    )
                })
                .collect(),
        ),
        (state, _) => ExternalSnapshot::down(Some(format!(
            "Hubの購読が {} の状態です",
            connection_state_str(state)
        ))),
    }
}

/// Hub の品質ラベル → 収集の品質（H4: 未知のラベルは good に丸めない）。
fn external_quality(quality: &ValueQuality) -> ExternalQuality {
    match quality {
        ValueQuality::Good => ExternalQuality::Good,
        ValueQuality::Stale => ExternalQuality::Stale,
        ValueQuality::Bad => ExternalQuality::Bad,
        ValueQuality::Unknown(_) => ExternalQuality::Unknown,
    }
}

/// 収集の開始に答えるもの（[`HubService::prepare_collect`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubCollectReadiness {
    /// Hub への接続が設定されていない（`hub.record` が無い）。Hub 接続は
    /// `hubNotConfigured` で外す。
    NotConfigured,
    /// 設定されている。`catalog` は開始の時点で読めた Hub のタグ一覧
    /// （外部名 → データ型）で、読めなかったら `None`（突き合わせない）。
    Ready { catalog: Option<HubCatalog> },
}

/// [`HubService::prepare_collect`] が Hub の答えを待つ上限。収集の開始全体の
/// 上限（`crate::collect::COLLECT_OPERATION_TIMEOUT` = 30 秒）の内側に収め、
/// Hub の 1 往復の上限（[`HUB_OPERATION_TIMEOUT`]）より少し長く取る
/// （操作ロックを待つ分）。打ち切っても需要は反映される（見張りが拾う）。
pub const HUB_COLLECT_PREPARE_TIMEOUT: Duration = Duration::from_secs(20);

/// 「最後に値を受けた時刻」を観測結果で進める（純関数）。
///
/// `observed` が `None` なのは「今は live なスナップショットが無い」＝
/// **`Live` を離れた**という意味で、そのときは**覚えている値をそのまま残す**
/// （`banto-tagclient` の `current()` をそのまま出すと、まさに知りたい場面で
/// `null` になってしまう）。進めるときは単調に - 巻き戻る `t` を受けても
/// 「最後に受けた時刻」を過去に戻さない。
fn advance_last_value_at(current: Option<i64>, observed: Option<i64>) -> Option<i64> {
    match (current, observed) {
        (last, None) => last,
        (None, Some(t)) => Some(t),
        (Some(last), Some(t)) => Some(last.max(t)),
    }
}

fn connection_state_str(state: TagClientConnectionState) -> &'static str {
    match state {
        TagClientConnectionState::Stopped => "stopped",
        TagClientConnectionState::Connecting => "connecting",
        TagClientConnectionState::Handshaking => "handshaking",
        TagClientConnectionState::Live => "live",
        TagClientConnectionState::Unbound => "unbound",
        TagClientConnectionState::Rebinding => "rebinding",
        TagClientConnectionState::Reconnecting => "reconnecting",
        TagClientConnectionState::Unauthorized => "unauthorized",
    }
}

fn value_views(snapshot: &ValuesSnapshot) -> Vec<HubValueView> {
    snapshot
        .values
        .iter()
        .map(|entry| HubValueView {
            tag: entry.tag.clone(),
            v: entry.v,
            q: entry.q.as_str().to_owned(),
            t: entry.t,
            value_source: entry.value_source.as_str().to_owned(),
        })
        .collect()
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

/// 突き合わせ（[`HubService::reconcile`]）を呼んだ理由。
///
/// **資格情報が変わったかもしれない経路**を区別するために要る:
/// `unauthorized` で止まった世代は接続先もタグ集合も変わらないので、
/// [`Fingerprint`] の比較だけでは「同じだから何もしない」になってしまい、
/// 新しいキーで張り直されない（Copilot F3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// 表示・定期の突き合わせ。同一性が一致するなら何もしない。
    Observe,
    /// キーが増えた／差し替わった可能性のある操作（`connect` /
    /// `adopt_manual_key`）。同一性が一致していても**必ず張り直す**。
    CredentialsChanged,
}

/// 購読の見張り（supervisor）の周期。
///
/// 30 秒: 「Hub を後から起動した」「消したタグを作り直した」といった人の
/// 操作に対して十分速く、かつ復旧しない状態（keyring 不可など）で
/// `GET /api/v1/tags` を叩き続けても Hub の負荷にならない粒度。画面を
/// 開いているときの 2 秒ポーリングは**メモリしか読まない**別物なので、
/// こちらだけが実際のネットワーク再試行の頻度になる。
pub(crate) const SUPERVISOR_INTERVAL: Duration = Duration::from_secs(30);

/// Hub への 1 往復（ネットワークを伴う bootstrapper 呼び出し）に許す最大
/// 時間（#394 のレビュー P1-1）。
///
/// **なぜ要るか**: `banto-hub-bootstrap` の `AdminClient` も
/// `banto-tagclient` の `RestClient` も reqwest の既定（**タイムアウト無し**）
/// で組み立てられている。TCP は繋がるが応答を返さない相手（accept だけして
/// 黙るリスナ、フリーズした Hub、経路の途中で落ちた NAT）に当たると
/// **永久に待つ**。しかもその await は [`HubService::begin_operation`] の
/// 操作ロックを握ったまま行われるので、1 回の無応答で `status` / `connect` /
/// `disconnect` / 選択の保存 / 見張りの 1 周期まで**すべて止まり、復旧は
/// アプリの再起動しか無くなる**。共有 crate（他アプリと共用、変更しない
/// 方針）ではなく、このアプリ側で上限を持つ。
///
/// **なぜ 15 秒か**: Hub は同一 PC ないし同じ LAN にいる前提で、catalog は
/// v1 目標の 256 タグ - 通常の応答は 1 秒に満たない。15 秒は「遅い」では
/// なく「明らかに応答していない」と言い切れる十分に緩い上限で、Wi-Fi の
/// 一時的なもたつきや起動直後の Hub の重さを誤って切らない。遅い LAN や
/// 大きな catalog が現実になったら設定値に出す余地はある（上限がこの定数
/// 1 箇所に閉じているので、設定から与える形にしても呼び出し側は変わらない）。
///
/// **ロックが残らない理由**: [`tokio::time::timeout`] は期限が来ると内側の
/// future を **drop する**ので、こちらの待機は必ず終わり、呼び出し元の `?` が
/// 操作ラックのガードを落とす。タイムアウトしたままロックが握られ続けることは
/// ない。
///
/// **ただしこれは「こちらが待つのをやめる」だけ**（#395 のレビュー B）。
/// drop できるのはローカルの future であって、**Hub が既に受け取って処理した
/// 要求は取り消せない**。したがってこの上限は
/// **Hub 側に副作用を残さない往復に**使う - `status` / `refresh_catalog` /
/// `resume_locked` はどれも `GET` の読み取り
/// だけ。`adopt_manual_key` も同じ側で、ネットワークに出るのは
/// `verify()`（`GET /api/v1/tags`）だけ、成功後の保存は OS キーリングと
/// 設定という**ローカル 2 つ**に閉じている（#395 のレビュー P2 で crate の
/// 実装を確認: `previous_for` は保存済みの記録を**読むだけ**で、Hub 側の
/// 発行も失効も行わない）。打ち切っても Hub には何も残らないので、
/// 短い上限で切ってよい。**Hub 側にキーを作る** `connect` だけが
/// [`HUB_MUTATING_TIMEOUT`] を使う。
const HUB_OPERATION_TIMEOUT: Duration = Duration::from_secs(15);

/// **Hub 側に副作用を残す**往復（`connect` だけ）に許す最大時間
/// （#395 のレビュー B）。
///
/// 対象は `connect` **のみ**: Hub にキーを発行させるのはこの経路だけで、
/// `adopt_manual_key` は利用者が貼ったキーを検証して**ローカルに保存する
/// だけ**なので読み取り側（[`HUB_OPERATION_TIMEOUT`]）に置く
/// （#395 のレビュー P2）。
///
/// **なぜ別にするか**: `Bootstrapper::connect()` は 1 回の呼び出しの中で
/// 「旧キーの revoke → 新キーの issue → keyring 保存 → 記録の保存 → verify」
/// と進む。`tokio::time::timeout` は**cancellation-safe ではない**:
/// `POST /api/api-keys` が Hub 側で成立した直後に応答が遅れて打ち切ると、
/// **こちらは発行結果を知らないまま Hub にキーが残る**（防ごうとしている
/// 孤児キーを、別の経路で自分で作ってしまう）。読み取りと同じ 15 秒で切ると
/// この窓が現実的な確率で開くので、**正常な Hub なら到達しない余裕**を取る。
///
/// **なぜ 60 秒か**: キー発行は revoke + issue + verify の 3 往復ぶんで、
/// 遅い Hub（起動直後、ディスクの詰まった Windows）でも合計数秒に収まる。
/// 60 秒は「もう応答は来ない」と言い切れる側に倒した値で、P1-1 の目的
/// （**永久に固まらない**）だけを満たす。
///
/// **残留リスク**: それでも打ち切りが副作用を取り消さないことは変わらない。
/// 根本的に無くすには、crate 側に idempotency key（同じ要求を 2 回投げても
/// 1 本しか発行されない）か「発行済みか問い合わせる」口が要る - 共有 crate
/// の変更になるため別途判断。打ち切ったときは利用者に
/// [`hub_mutating_timeout_reason`] で「Hub 側にキーが残っている可能性」と
/// 探し方を伝えるところまでをこの PR の範囲とする。
const HUB_MUTATING_TIMEOUT: Duration = Duration::from_secs(60);

/// [`HUB_OPERATION_TIMEOUT`] を使い切ったときに載せる購読の停止理由。
///
/// 上限そのものを文言に入れるのは、**もう待っていない**ことが利用者に
/// 伝わるようにするため。定数から作るので、上限を変えても文言とずれない。
fn hub_timeout_reason() -> String {
    format!(
        "Hubが{}秒以内に応答しませんでした。接続先とHubの状態を確認してください。",
        HUB_OPERATION_TIMEOUT.as_secs()
    )
}

/// Hub 側に副作用を残す往復（`connect` のみ。[`HUB_MUTATING_TIMEOUT`]）を
/// 打ち切ったときの理由。
///
/// 読み取り側（[`hub_timeout_reason`]）と違い、**Hub 側に APIキーが残って
/// いるかもしれない**ことと、その探し方（キー名の接頭辞）まで伝える -
/// こちらからは失効させられない（`key_id` を受け取れていない）ので、
/// 運用者が Hub のキー一覧で見つけて消せるようにするため。接頭辞は
/// `Bootstrapper` の `key_name`（`{app_id}-{installation_id}-{issued_at}`）と
/// 同じ組み立てで、**このインストールの実際の値**を埋める。
fn hub_mutating_timeout_reason(installation_id: &str) -> String {
    format!(
        "Hubが{}秒以内に応答しませんでした。Hub側にAPIキーが作成されている可能性があります（キー名の接頭辞 {}-{}-）。Hubのキー一覧を確認してください。",
        HUB_MUTATING_TIMEOUT.as_secs(),
        APP_ID,
        installation_id
    )
}

/// Hub への 1 往復の結果（[`with_hub_timeout`] の戻り）。
///
/// `reason_override` は、この往復が**タイムアウトで打ち切られた**ことを
/// 購読の [`HubSubscriptionView::reason`] に伝えるためだけのもの。`None` なら
/// [`HubService::reconcile_with_reason`] が通常どおり状態から理由を決める。
struct HubCall {
    connection: HubConnection,
    reason_override: Option<String>,
    /// [`HubView::endpoint_problem`]。保存済みの接続先を TLS の決まりで断ったときだけ。
    endpoint_problem: Option<String>,
}

/// bootstrapper の**ネットワークを伴う**呼び出しは、操作ロックを持ったまま
/// await するので、必ず上限を付ける - 包み忘れが 1 箇所でもあると、そこだけで
/// 全体が固まる。**Hub 側に副作用を残さない経路（読み取り、および保存先が
/// ローカルだけの `adopt_manual_key`）はこれで包む**。Hub にキーを発行させる
/// `connect` だけは [`with_timeout`] + [`HUB_MUTATING_TIMEOUT`] を使う
/// （どちらを使うかの根拠は [`HUB_OPERATION_TIMEOUT`] の doc 参照）。
///
/// **タイムアウトはエラーではなく 6 状態の
/// [`HubStatus::Unreachable`]（`UnreachableCause::Transport`）として返す**
/// （#395 のレビュー対応）。エラーで返すと画面には消えるトーストが出るだけで
/// **状態表示は「接続済み」のまま残り**、購読も `live` のまま据え置かれる -
/// 「ポーリングが恒久的に失敗しても『受信中』と最後の値を出し続ける」という、
/// この PR が直しているのと同じ「実態より良く見える」欠陥を新しく作ってしまう。
/// `Ok(Unreachable)` なら状態表示が実態と一致し、[`HubService::reconcile`] が
/// 走るので購読も止まる。`banto-hub-bootstrap` 自身、`UnreachableCause::Transport`
/// の doc で timeout をこの分類に入れているので、**新しい状態も語彙も増えない**。
///
/// 打ち切った上限を文言に残す（「15 秒で切った」という具体性）ため、理由は
/// `reason` で受け取る（自由文の購読理由に載る）。
async fn with_timeout<F>(
    budget: Duration,
    reason: impl FnOnce() -> String,
    future: F,
) -> Result<HubCall, BantoError>
where
    F: std::future::Future<Output = Result<HubConnection, BootstrapError>>,
{
    match tokio::time::timeout(budget, future).await {
        Ok(result) => result.map(HubCall::answered).map_err(to_banto_error),
        Err(_elapsed) => Ok(HubCall::timed_out(reason())),
    }
}

/// **冪等な（読み取りだけの）**往復用。打ち切っても Hub には何も残らない
/// ので、[`HUB_OPERATION_TIMEOUT`] の短い上限で切ってよい。
async fn with_hub_timeout<F>(future: F) -> Result<HubCall, BantoError>
where
    F: std::future::Future<Output = Result<HubConnection, BootstrapError>>,
{
    with_timeout(HUB_OPERATION_TIMEOUT, hub_timeout_reason, future).await
}

/// **保存済みの接続先**を読むだけの往復（`status`・`refresh_catalog`・見張り）用の
/// [`with_hub_timeout`]。違いは 1 つ: TLS の決まりで断った
/// （[`BootstrapErrorKind::HubTls`]、#644）ときはエラーにせず
/// [`HubCall::refused_by_tls`] にする - エラーにすると画面は保存済みの接続先ごと
/// 見えなくなり、購読の停止理由も更新されない。入力された接続先を使う `connect`・
/// `adopt_manual_key` はエラーのまま（入力欄の横に理由を出す）。
async fn with_saved_hub_timeout<F>(future: F) -> Result<HubCall, BantoError>
where
    F: std::future::Future<Output = Result<HubConnection, BootstrapError>>,
{
    match tokio::time::timeout(HUB_OPERATION_TIMEOUT, future).await {
        Ok(Err(error)) if error.kind() == BootstrapErrorKind::HubTls => {
            Ok(HubCall::refused_by_tls(&error))
        }
        Ok(result) => result.map(HubCall::answered).map_err(to_banto_error),
        Err(_elapsed) => Ok(HubCall::timed_out(hub_timeout_reason())),
    }
}

impl HubCall {
    fn answered(connection: HubConnection) -> Self {
        Self {
            connection,
            reason_override: None,
            endpoint_problem: None,
        }
    }

    /// 保存済みの接続先を TLS の決まり（[`HubTlsPolicy`]、#644）で断った往復。何も
    /// 送っていないので、どのキーについても判定していない（`judged: None`）。記録は
    /// 書き換えず、キーも発行しない（オーナー決定 2026-11-13）。理由は購読の停止理由と
    /// [`HubView::endpoint_problem`] の両方に出す。
    fn refused_by_tls(error: &BootstrapError) -> Self {
        let reason = error
            .detail()
            .unwrap_or("Hub の TLS の設定のため、保存済みの接続先には接続しません")
            .to_owned();
        Self {
            connection: HubConnection::failed(HubStatus::Unreachable {
                cause: UnreachableCause::HubTls,
            }),
            reason_override: Some(reason.clone()),
            endpoint_problem: Some(reason),
        }
    }

    /// 打ち切った往復。`catalog` は `None` - 読めていないものを空の
    /// スナップショットで表さないのは crate 側の `HubConnection` と同じ規律。
    fn timed_out(reason: String) -> Self {
        Self {
            // どのキーについても判定していない（`judged: None`）。
            connection: HubConnection::failed(HubStatus::Unreachable {
                cause: banto_hub_bootstrap::UnreachableCause::Transport,
            }),
            reason_override: Some(reason),
            endpoint_problem: None,
        }
    }

    #[cfg(test)]
    fn timed_out_flag(&self) -> bool {
        self.reason_override.is_some()
    }
}

/// [`HubService`] の実体。`HubService` はこれへの `Arc` 1 本だけを持つので、
/// supervisor タスクは [`Weak`] を持てる（= 全 clone が落ちたらタスクも
/// 終わる。ぶら下がったタスクがテストや `banto-serve` の終了を妨げない）。
struct HubInner {
    settings: SettingsService,
    mirror: Arc<SettingsMirror>,
    bootstrapper: Arc<Bootstrapper>,
    /// bootstrapper に差した TLS の決まり（#644）。購読の世代の同一性に pin の目印を
    /// 混ぜるために持つ（[`HubTlsPolicy::marker_for`]）。
    tls: HubTlsPolicy,
    /// このインストールの ID。発行されるキー名の接頭辞
    /// （`{APP_ID}-{installation_id}-`）を利用者に案内するために持つ
    /// （[`hub_mutating_timeout_reason`]）。`Bootstrapper` にも同じ値を
    /// 渡してあるが、あちらは記録が無いと外へ出せないので、**まだ何も
    /// 保存されていない打ち切り**でも案内できるようにこちらでも保持する。
    installation_id: String,
    /// 「設定を読む → bootstrapper を呼ぶ → 書き戻す → 購読を突き合わせる」
    /// を 1 つの操作として**直列化する**ロック。
    ///
    /// **なぜ要るか**: [`SettingsMirror`] は設定ストアの写しで、
    /// [`HubService::hydrate`] が `reset()`（= `dirty` を落として DB の値で
    /// 置き換える）、[`HubService::flush`] が変更分だけを書き戻す。ここに
    /// 見張り（30 秒ごとに `resume_inner()` → `hydrate()`）が割り込むと、
    /// 次の順序で**ユーザーの変更が黙って消える**:
    ///
    /// 1. 設定を変える操作（当時は選択の保存）が写しを更新（`dirty = true`）。
    /// 2. `flush()` の前に見張りのティックが `hydrate()` を呼ぶ → 写しが
    ///    **古い DB の値**で置き換わり、`dirty` も落ちる。
    /// 3. その操作の `flush()` は「変更なし」と見て何も書かず
    ///    **成功を返す**。選択は保存されていないのに保存されたと見える。
    ///
    /// **ロック順序は一方向に固定**: この操作ロック（外）→ [`Self::subscription`]
    /// （内）。`reconcile*` はこのロックを**取らない**前提で書いてあるので
    /// （呼び出し元が既に持っている）、逆順で取る経路を作らないこと。
    /// ポーリング経路（[`HubService::subscription`]）はこのロックを取らず
    /// 購読ロックだけを取る - 2 秒ごとの読み取りが Hub 往復のある操作を
    /// 待たされないように。
    operation: AsyncMutex<()>,
    /// 購読世代（#383 段階1）。`Clone` したハンドル同士が**同じ世代**を
    /// 共有する（LAN ブラウザとデスクトップで WS が 2 本張られない）。
    subscription: AsyncMutex<Subscription>,
    /// [`Subscription::feed`] と同じもの（#383 段階3 P3）。収集の側は
    /// 購読ロックを取らずにこれだけを持つ（[`HubService::collect_source`]）。
    feed: HubFeed,
    /// spawn した supervisor タスクの本数。0 → 1 の
    /// `compare_exchange` に勝った 1 本だけが走る（`resume()` を何度呼んでも
    /// 増えない）。
    supervisor_spawns: AtomicUsize,
    /// **終了の合図**（[`HubService::shutdown`]）。`true` になったら、
    /// 見張りは次の周期を待たずに抜け、`resume()` は起こし直さず、
    /// [`HubService::reconcile_with_reason`] は新しい世代を張らない。
    ///
    /// `AtomicBool` ではなく `watch` にしてあるのは、**見張りの
    /// [`SUPERVISOR_INTERVAL`] の sleep を打ち切る**ため。フラグだけだと
    /// 「次の周期の頭で抜ける」＝最大 30 秒タスクが残り、終了処理が
    /// それを待てなくなる（待たなければ終了は固まらないが、`Weak` が
    /// 切れるまで回っていた従来と大差なくなる）。読み取りは
    /// [`HubService::is_shutting_down`]。
    ///
    /// 送信側しか持たないので、送るときは `send`（受信者ゼロで失敗する）
    /// ではなく `send_replace` を使う。
    shutdown: watch::Sender<bool>,
    /// これまでに張った購読世代の本数（[`Generation::sequence`] の採番元）。
    generations_started: AtomicUsize,
    /// **テスト専用**: 入っていれば [`HubService::prepare_collect`] は需要を
    /// 入れた後、Hub に問い合わせずにこの答えを返す（収集側のテストが Hub の
    /// 答えを決め打ちするため。製品ビルドにはフィールドごと無い）。
    #[cfg(test)]
    prepare_answer_for_test: Mutex<Option<HubCollectReadiness>>,
    /// 登録済みの hub タグを読むレジストリ（#383 段階3 P4、
    /// [`HubService::attach_registry`]）。無ければ登録済みの集合は
    /// [`HubService::set_registered_tags`] で与えたものだけ（テスト・実機確認の
    /// example）。
    registry: std::sync::OnceLock<sqlx::SqlitePool>,
    /// [`HubService::registry_changed`] が張り直しのタスクを既に予約している
    /// （二重起動の防止。予約したタスクが操作ロックを取った時点で降ろす -
    /// それより後の変更は、そのタスクの突き合わせが読み直すレジストリに
    /// 含まれる）。
    registry_resync_queued: std::sync::atomic::AtomicBool,
    /// 移行前の選択の消去を予約した（[`HubService::schedule_legacy_selection_clear`]）
    /// が、まだ消せていない。立っている間は、ダイアログ用の catalog
    /// （[`HubService::catalog_for_registration`]）が移行前の選択を**空として**返す
    /// （消去が操作ロックを待っている間に事前チェックが出直さないように）。
    /// 消せたら降ろす。失敗したら立てたまま（このプロセスの間は出さない。設定には
    /// 残っているので、次の予約で消しに行く）。
    legacy_clear_pending: std::sync::atomic::AtomicBool,
    /// 消去のタスクが走っている（単発の保証。走っている間の予約は旗を立てるだけ）。
    legacy_clear_running: std::sync::atomic::AtomicBool,
}

/// Hub 接続のサービス層。`src-tauri` の `hub_*` コマンドと
/// `crate::rest` の `/api/hub/*` ルーターが共有する（他のサービスと同じ
/// 「service 層は tauri も axum も知らない」規約）。
#[derive(Clone)]
pub struct HubService {
    inner: Arc<HubInner>,
}

impl HubService {
    /// このインストールの `installation_id` を設定から読み（無ければ生成
    /// して保存し）、bootstrapper を組み立てる。
    ///
    /// `keys` は実行形態ごとに差し替える: デスクトップ（`src-tauri`）と
    /// `chronogazer-server` は DPAPI のファイル（`crate::key_store`、#392 B2-4b）、
    /// `banto-serve` は [`UnavailableKeyStore`]。
    ///
    /// `tls` は Hub と話すときの TLS の決まり（#644、[`crate::hub_tls`]）。製品の host は
    /// [`HubTlsPolicy::production`]（loopback は pin した https だけ）を渡す。
    pub async fn new(
        settings: SettingsService,
        keys: Arc<dyn KeyStore>,
        tls: HubTlsPolicy,
    ) -> Result<Self, BantoError> {
        let installation_id = match settings.get(KEY_HUB_INSTALLATION_ID).await? {
            Some(value) if !value.trim().is_empty() => value,
            _ => {
                let generated = generate_installation_id();
                settings.set(KEY_HUB_INSTALLATION_ID, &generated).await?;
                generated
            }
        };
        let mirror = Arc::new(SettingsMirror::default());
        let bootstrapper = Arc::new(
            Bootstrapper::new(
                APP_ID,
                installation_id.clone(),
                keys,
                Arc::clone(&mirror) as Arc<dyn BootstrapState>,
            )
            .with_hub_tls_source(Arc::new(tls.clone()) as Arc<dyn HubTlsSource>),
        );
        let subscription = Subscription::default();
        let feed = subscription.feed.clone();
        Ok(Self {
            inner: Arc::new(HubInner {
                settings,
                mirror,
                bootstrapper,
                tls,
                installation_id,
                operation: AsyncMutex::new(()),
                subscription: AsyncMutex::new(subscription),
                feed,
                supervisor_spawns: AtomicUsize::new(0),
                shutdown: watch::channel(false).0,
                generations_started: AtomicUsize::new(0),
                #[cfg(test)]
                prepare_answer_for_test: Mutex::new(None),
                registry: std::sync::OnceLock::new(),
                registry_resync_queued: std::sync::atomic::AtomicBool::new(false),
                legacy_clear_pending: std::sync::atomic::AtomicBool::new(false),
                legacy_clear_running: std::sync::atomic::AtomicBool::new(false),
            }),
        })
    }

    /// 保存済みの設定で現在の状態を返す。**発行は絶対に行わない**
    /// （設定画面を開いただけでキーが増えないように）。
    ///
    /// catalog を毎回読み直すので**ポーリングには使わない**。購読状態だけ
    /// なら [`Self::subscription`] を見る（ネットワークを叩かない）。
    pub async fn status(&self) -> Result<HubView, BantoError> {
        let _operation = self.begin_operation().await?;
        let record = self.inner.mirror.current();
        if record.is_none() {
            return Ok(self.not_configured_view().await);
        }
        let call = with_saved_hub_timeout(self.inner.bootstrapper.refresh_catalog()).await?;
        let saved = self.flush().await;
        self.finish(saved, call, Trigger::Observe).await
    }

    /// 購読の状態だけを返す（ポーリング用）。**メモリ上の `watch` を読む
    /// だけ**で、Hub へのリクエストは 1 本も出さない。
    pub async fn subscription(&self) -> HubSubscriptionView {
        let mut view = self.inner.subscription.lock().await.view();
        // `fn view` と同じ考え方: 保存済みの接続先の置き場の警告（キャッシュを読むだけ）。
        view.tls_warnings = self
            .inner
            .mirror
            .current()
            .map(|record| self.inner.tls.warnings_for(&record.endpoint))
            .unwrap_or_default();
        view
    }

    /// 収集が Hub 経由の接続の値を読む口（#383 段階3 P3）。何度呼んでも同じ
    /// [`HubFeed`] を指すので、世代が張り直されても収集は作り直さなくてよい。
    pub fn collect_source(&self) -> Arc<dyn ExternalSource> {
        Arc::new(HubSampler {
            feed: self.inner.feed.clone(),
        })
    }

    /// 収集の開始（#383 段階3 P3）: 収集が要る外部名 `names` を購読の需要に
    /// し（[`Subscription::collect_demand`]）、catalog を読み直して購読を
    /// 突き合わせ、**開始の時点の** catalog を返す（H3: 消えた・型が変わった
    /// タグを外すため）。
    ///
    /// * 需要は**待つ前に**入れる。Hub が答えなくても需要と
    ///   [`Subscription::demand_pending`] は残り、見張りが後で反映する。
    /// * Hub への往復は別タスクで走らせ、[`HUB_COLLECT_PREPARE_TIMEOUT`] だけ
    ///   待つ。打ち切っても処理は止めない（モジュール doc「需要の変化を
    ///   取りこぼさない」）。打ち切ったら catalog は `None`。
    /// * 設定されていなければ [`HubCollectReadiness::NotConfigured`]。
    pub async fn prepare_collect(&self, names: Vec<String>) -> HubCollectReadiness {
        {
            let mut slot = self.inner.subscription.lock().await;
            slot.set_demand(names);
            // 開始は catalog を読み直して突き合わせる（下）。打ち切っても見張りが
            // 反映できるよう、集合が変わらなくても旗は立てる。
            slot.demand_pending = true;
        }
        #[cfg(test)]
        if let Some(answer) = self
            .inner
            .prepare_answer_for_test
            .lock()
            .expect("prepare_answer_for_test")
            .clone()
        {
            return answer;
        }
        let (reply, answer) = tokio::sync::oneshot::channel();
        let service = self.clone();
        tokio::spawn(async move {
            let _ = reply.send(service.refresh_for_collect().await);
        });
        match tokio::time::timeout(HUB_COLLECT_PREPARE_TIMEOUT, answer).await {
            Ok(Ok(readiness)) => readiness,
            // 打ち切り（またはタスクが答えずに終わった）。設定の有無だけは
            // ローカルで確かめる - 写しがまだ hydrate されていない起動直後も
            // あるので、設定 KV も見る。
            _ => {
                if self.is_configured_locally().await {
                    HubCollectReadiness::Ready { catalog: None }
                } else {
                    HubCollectReadiness::NotConfigured
                }
            }
        }
    }

    /// 収集の停止（#383 段階3 P3）: 需要を取り下げる。**Hub は叩かない** -
    /// 取り下げた分の購読は、見張りが次の周期で計画し直すときに外れる
    /// （すぐ開始し直す再起動では、同じ需要が戻ってきて張り直しが起きない）。
    pub async fn release_collect(&self) {
        // 需要は登録済みの部分集合なので、たいてい購読する集合は変わらず、
        // そのときは旗も立たない（見張りが Hub を叩きに行かない）。
        self.inner.subscription.lock().await.set_demand(Vec::new());
    }

    /// 収集の需要を、開始時の突き合わせの**後の**計画に絞る（#383 段階3 P4、
    /// P3 の持ち越し）。`hubTagNotFound` / `hubTagTypeChanged` で外したタグを
    /// 需要に残さない。**Hub は叩かない**（開始時に読んだ catalog で既に
    /// 判断済み）。需要は登録済みの部分集合なので、購読する集合はたいてい
    /// 変わらず、張り直しも起きない（[`Subscription::set_demand`]）。
    pub async fn narrow_collect(&self, names: Vec<String>) {
        self.inner.subscription.lock().await.set_demand(names);
    }

    /// 登録済みの hub タグを読むレジストリを差し込む（#383 段階3 P4）。
    /// 実行形態の組み立て（`src-tauri` と、`banto-serve` が使う
    /// [`crate::engine::EngineRuntime`]）が 1 回だけ呼ぶ。
    /// 2 回目以降は無視する（最初のプールを使い続ける）。
    pub fn attach_registry(&self, pool: sqlx::SqlitePool) {
        let _ = self.inner.registry.set(pool);
    }

    /// レジストリを読み直して登録済みの集合を更新し、**購読するタグ集合が
    /// 変わったか**を返す（#383 段階3 P4）。レジストリが無ければ何もしない
    /// （`false`）。読めなければ前の集合を保つ（読めなかったことを「登録 0 件」
    /// に潰さない - 潰すと購読が全部止まる）。
    ///
    /// 呼ぶ場所: 突き合わせの頭（[`Self::reconcile_generation`]。どの操作も
    /// 最新の登録で計画する）、見張りの各周期（[`Self::supervise_once`]。
    /// 登録の変更を知らせ損ねた経路も 30 秒以内に拾う）、
    /// [`Self::registry_changed`]。
    async fn refresh_registered(&self) -> bool {
        let Some(pool) = self.inner.registry.get() else {
            return false;
        };
        match crate::hub_tags::subscribed_external_names(pool).await {
            Ok(names) => self
                .inner
                .subscription
                .lock()
                .await
                .set_registered_from_registry(names),
            Err(err) => {
                eprintln!(
                    "banto: 登録済みのHub経由のタグを読めませんでした（前の内容で購読を続けます）: {err}"
                );
                false
            }
        }
    }

    /// レジストリ（接続・収集グループ・タグ）を変えた後に呼ぶ（#383 段階3
    /// P4）。登録済みの hub タグの集合が変わっていれば、張り直しのタスクを
    /// **1 本だけ**予約して、すぐ返る（REST・Tauri の保存を Hub の往復で
    /// 待たせない）。変わっていなければ何もしない。
    ///
    /// **購読の張り直しは収集にも効く**: 収集中に hub タグを追加・削除すると、
    /// 購読を 1 回張り直す間（数周期）Hub 経由のタグは Bad になり、Hub の接続
    /// キーで切断・再接続のイベントが出る（`banto-tagclient` は購読の追加・
    /// 削除を接続を保ったまま行う口を持たない - `start(requests)` の要求は
    /// 固定）。登録を変えたときだけなので許容する（2026-10-11 オーナー決定）。
    /// 予約したタスクは突き合わせの頭でレジストリを読み直すので、予約中に
    /// 重なった変更も同じ 1 回で反映される。
    pub async fn registry_changed(&self) {
        if !self.refresh_registered().await || self.is_shutting_down() {
            return;
        }
        if self
            .inner
            .registry_resync_queued
            .swap(true, Ordering::SeqCst)
        {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move {
            let operation = service.begin_operation().await;
            service
                .inner
                .registry_resync_queued
                .store(false, Ordering::SeqCst);
            let Ok(_operation) = operation else {
                return;
            };
            if let Err(err) = service.resume_locked().await {
                eprintln!(
                    "banto: 登録の変更をHubの購読に反映できませんでした（見張りが再試行します）: {err}"
                );
            }
        });
    }

    /// 登録済みの外部名を直接与えて、購読をすぐ突き合わせる（#383 段階3 P4）。
    /// レジストリを差し込んでいない実行形態（実機確認の example
    /// `hub_real_smoke`）のための口で、**レジストリを差し込んでいれば次の
    /// 突き合わせでレジストリの内容に戻る**（正はレジストリ）。Hub に
    /// 接続していなければ集合を覚えるだけ。
    pub async fn set_registered_tags(&self, names: Vec<String>) -> Result<(), BantoError> {
        self.inner.subscription.lock().await.set_registered(names);
        self.resume_inner().await
    }

    /// 「Hub から追加」のダイアログ用（#383 段階3 P4）: catalog・登録済みの
    /// 外部名・移行前の選択を 1 回で返す。[`Self::status`] と同じく catalog を
    /// 読み直す（ダイアログを開いたとき・「一覧を更新」のときだけ呼ぶ。
    /// ポーリングには使わない）。**発行は行わない**。
    pub async fn catalog_for_registration(&self) -> Result<HubCatalogView, BantoError> {
        let view = self.status().await?;
        // 「登録済み」は購読の対象（有効な Hub 接続の下だけ）ではなく、レジストリの
        // すべての hub タグ（無効にした Hub 接続の下のものも 2 本目として登録させない）。
        let registered = match self.inner.registry.get() {
            Some(pool) => crate::hub_tags::registered_external_names(pool).await?,
            None => view.subscription.registered.clone(),
        };
        // 消去を予約済み（まだ操作ロックを待っている）なら、消えたものとして返す。
        let legacy_selection = if self.inner.legacy_clear_pending.load(Ordering::SeqCst) {
            Vec::new()
        } else {
            self.inner
                .mirror
                .current()
                .map(|record| record.selected_tags)
                .unwrap_or_default()
        };
        Ok(HubCatalogView {
            status: view.status,
            tags: view.tags,
            registered,
            legacy_selection,
        })
    }

    /// 「Hub から追加」の登録が成功した後に、移行前の選択の消去を**予約する**
    /// （#383 段階3 P4）。**待たない**: 消去は操作ロックを取るので、`connect`
    /// （最大 60 秒）が走っていると待たされる - それで登録の応答を遅らせない。
    ///
    /// * 予約した時点で [`HubInner::legacy_clear_pending`] を立てるので、消える
    ///   前に開き直したダイアログにも事前チェックは出ない。
    /// * 消去のタスクは**単発**（[`HubInner::legacy_clear_running`]）。走っている
    ///   間の予約は旗だけ立てる（そのタスクが操作ロックの後で最新の記録を消すので
    ///   足りる）。消去は冪等（消すものが無ければ何もしない）。
    /// * 失敗はログに残し、旗は立てたまま（このプロセスの間は出さない。次の予約で
    ///   また消しに行く）。
    ///
    /// 戻り値は「消すべき移行前の選択があったので予約した」か（写しを読むだけ。
    /// 写しが未読込なら `false` でも予約はする）。
    pub fn schedule_legacy_selection_clear(&self) -> bool {
        let had_selection = self
            .inner
            .mirror
            .current()
            .is_some_and(|record| !record.selected_tags.is_empty());
        if self.is_shutting_down() {
            return had_selection;
        }
        self.inner
            .legacy_clear_pending
            .store(true, Ordering::SeqCst);
        if self.inner.legacy_clear_running.swap(true, Ordering::SeqCst) {
            return had_selection;
        }
        let service = self.clone();
        tokio::spawn(async move {
            // 消去は冪等で、操作ロックを取ってから最新の記録を読み直して消すので、
            // 走っている間に重なった予約も同じ 1 回で満たされる（P4 から選択を
            // 書き込む口は無く、新しい選択が後から現れることも無い）。
            match service.clear_legacy_selection().await {
                Ok(_) => service
                    .inner
                    .legacy_clear_pending
                    .store(false, Ordering::SeqCst),
                Err(err) => eprintln!(
                    "banto: Hub から追加した後、以前の画面で選んでいたタグを消せませんでした（登録は完了しています。次の登録・「以前の選択を使わない」で再試行します）: {err}"
                ),
            }
            service
                .inner
                .legacy_clear_running
                .store(false, Ordering::SeqCst);
        });
        had_selection
    }

    /// テスト用: 移行前の選択の消去を予約済みで、まだ消せていないか。
    #[cfg(test)]
    pub(crate) fn legacy_clear_pending_for_test(&self) -> bool {
        self.inner.legacy_clear_pending.load(Ordering::SeqCst)
    }

    /// テスト用: 操作ロックを外から握る（`connect` が走っている状態の再現）。
    #[cfg(test)]
    pub(crate) async fn hold_operation_lock_for_test(&self) -> AsyncMutexGuard<'_, ()> {
        self.inner.operation.lock().await
    }

    /// P4 より前の設定画面で選んでいたタグ（`hub.record.selected_tags`）を
    /// 消す（#383 段階3 P4 の移行）。消したら `true`、元から無ければ
    /// `false`。**購読には影響しない**（P4 から選択は購読の対象ではない）
    /// ので、Hub は叩かない。
    pub async fn clear_legacy_selection(&self) -> Result<bool, BantoError> {
        let _operation = self.begin_operation().await?;
        let had_selection = self
            .inner
            .mirror
            .current()
            .is_some_and(|record| !record.selected_tags.is_empty());
        if !had_selection {
            return Ok(false);
        }
        self.inner
            .bootstrapper
            .set_selected_tags(Vec::new())
            .map_err(to_banto_error)?;
        self.flush().await?;
        Ok(true)
    }

    /// テスト用: [`Self::prepare_collect`] の答えを決め打ちする
    /// （[`HubInner::prepare_answer_for_test`]）。
    #[cfg(test)]
    pub(crate) fn answer_prepare_for_test(&self, answer: HubCollectReadiness) {
        *self
            .inner
            .prepare_answer_for_test
            .lock()
            .expect("prepare_answer_for_test") = Some(answer);
    }

    /// テスト用: 今の収集の需要。
    #[cfg(test)]
    pub(crate) async fn collect_demand_for_test(&self) -> Vec<String> {
        self.inner.subscription.lock().await.collect_demand.clone()
    }

    /// [`Self::prepare_collect`] の Hub 側の本体。操作の 1 つとして直列化する。
    async fn refresh_for_collect(&self) -> HubCollectReadiness {
        let operation = self.begin_operation().await;
        let Ok(_operation) = operation else {
            // 終了中・設定 DB の読み取り失敗。突き合わせはできないが、設定の
            // 有無は答えられる範囲で答える。
            return if self.inner.mirror.current().is_some() {
                HubCollectReadiness::Ready { catalog: None }
            } else {
                HubCollectReadiness::NotConfigured
            };
        };
        if self.inner.mirror.current().is_none() {
            return HubCollectReadiness::NotConfigured;
        }
        let call = match with_saved_hub_timeout(self.inner.bootstrapper.refresh_catalog()).await {
            Ok(call) => call,
            Err(err) => {
                eprintln!("banto: 収集の開始時にHubのタグ一覧を読めませんでした: {err}");
                return HubCollectReadiness::Ready { catalog: None };
            }
        };
        if let Err(err) = self.flush().await {
            eprintln!("banto: Hub接続設定の書き戻しに失敗しました（収集の開始は続けます）: {err}");
        }
        self.reconcile(&call, Trigger::Observe).await;
        let catalog = match (&call.connection.status, &call.connection.catalog) {
            (HubStatus::Connected { .. }, Some(catalog)) => Some(
                catalog
                    .tags
                    .iter()
                    .map(|tag| (tag.external_name.clone(), tag.data_type.clone()))
                    .collect(),
            ),
            _ => None,
        };
        HubCollectReadiness::Ready { catalog }
    }

    /// 写し、無ければ設定 KV を見て「Hub の接続が保存されているか」だけを
    /// 答える（ネットワークも操作ロックも使わない）。
    async fn is_configured_locally(&self) -> bool {
        if self.inner.mirror.current().is_some() {
            return true;
        }
        matches!(
            self.inner.settings.get(KEY_HUB_RECORD).await,
            Ok(Some(raw)) if serde_json::from_str::<HubRecord>(&raw).is_ok()
        )
    }

    /// 起動時の再開（#383 段階1）。保存済みレコードがあれば catalog を
    /// 読み直して購読を張る - 設定画面を開かなくても値が流れる、というのが
    /// この PR の到達点。あわせて見張り（[`Self::spawn_supervisor`]）を
    /// 起動する。
    ///
    /// **失敗しても起動を止めない**。呼び出し元（`src-tauri` の `setup()`、
    /// `banto-serve` の起動）は spawn して投げっぱなしにしてよい。1 回目が
    /// 失敗しても見張りが拾うので、**Hub を後から起動しても値は流れ出す**。
    pub async fn resume(&self) {
        // **終了中は起こし直さない**（[`Self::shutdown`]）。見張りの再 spawn
        // だけでなく、その場の張り直し（`resume_inner`）も止める - 終了処理
        // が世代を落とした直後にここが走ると、閉じたはずの WS がもう 1 本
        // 立ったままプロセスが終わる。
        if self.is_shutting_down() {
            return;
        }
        self.spawn_supervisor();
        if let Err(err) = self.resume_inner().await {
            eprintln!("banto: 起動時のHub購読の再開に失敗しました: {err}");
        }
    }

    /// アプリ終了時の後始末（#383 R1-C の前提）。**購読世代を止め、見張りを
    /// 終わらせ、以後は誰が `resume()` を呼んでも起き上がらない**ようにする。
    ///
    /// 収集エンジンを同じ Tauri プロセスに置くというオーナー決定
    /// （2026-09-18、`docs/chronogazer/recorder-requirements.md` §4）の下では、プロセスの
    /// 終了が唯一の「止める場所」になる。managed state は Tauri が drop
    /// しないので、ここを呼ばない限り WS は close を送らずに切れる。
    ///
    /// # 待たないもの（ここが一番大事）
    ///
    /// **操作ロック（[`HubInner::operation`]）を無条件には待たない。**
    /// `connect` は [`HUB_MUTATING_TIMEOUT`]（60 秒）を持ったまま操作ロックを
    /// 握るので、素直に `lock().await` すると**終了が最大 60 秒固まる**。
    /// ウィンドウを閉じたのに 1 分プロセスが残る方が、購読の後始末を
    /// 取りこぼすより悪い（取りこぼしても、OS が TCP を畳む）。そこで
    /// `try_lock` で取れたときだけ握り、取れなければ**購読ロックだけで**
    /// 世代を止める。ロック順序（操作 → 購読）は変えていない。
    ///
    /// **待たない代わりに、後から始めさせない**（#396 のレビュー A）。待たない
    /// ということは「いま操作ロックを待っている誰か」が残るということで、その
    /// 誰かはロックが空いた瞬間に**終了処理の後から**動き出す。進行中の処理を
    /// 強制キャンセルする必要は無いが、**まだ始まっていない処理を始めさせては
    /// いけない** - そこで [`Self::begin_operation`] と [`Self::supervise_once`]
    /// は、**ロックを取った直後・DB や Hub に触る前に**合図を見直す。
    ///
    /// 見張りタスクの終了も**待たない**（`JoinHandle` を持たない）。合図は
    /// [`HubInner::shutdown`] で送ってあり、タスクは sleep を打ち切って抜ける。
    /// 待とうとすると、まさに今 60 秒の `connect` を握っているかもしれない
    /// 相手を待つことになる。
    ///
    /// # 上限
    ///
    /// この関数自身は上限を持たない（内側の await は `try_lock` の失敗で
    /// 早々に抜けるか、購読ロック + `TagClientHandle::shutdown` だけ）。
    /// **終了処理全体の上限は呼び出し側**（`src-tauri` の `RunEvent::Exit`）
    /// が 1 本で掛ける - LAN サーバーの graceful shutdown や DB プールの
    /// close も同じ予算の中で諦めさせたいため。
    pub async fn shutdown(&self) {
        // 1. 先に合図を上げる。これ以降に走る見張り・`resume()`・
        //    `reconcile_with_reason` は新しい世代を張らないので、2. で止めた
        //    ものが後から立ち上がり直すことがない。
        self.inner.shutdown.send_replace(true);
        // 2. 操作ロックは取れたら握る（取れなくても進む。doc 参照）。取れた
        //    ときは、他の操作と同じ順序で購読ロックへ進むことになる。
        let _operation = self.inner.operation.try_lock().ok();
        self.inner
            .subscription
            .lock()
            .await
            .stop(Some(REASON_SHUTTING_DOWN.to_owned()))
            .await;
    }

    /// 終了の合図が上がっているか（[`HubInner::shutdown`]）。
    pub(crate) fn is_shutting_down(&self) -> bool {
        *self.inner.shutdown.borrow()
    }

    /// 終了中に始まりかけた公開操作を断るエラー（#396 のレビュー A）。
    ///
    /// 新しい状態も新しい分類も増やさない: 6 状態（[`HubStatus`]）は
    /// **Hub との関係**を表すもので、「こちらが終了中」はその軸の話ではない。
    /// [`BantoError::Other`] の自由文にして、呼び出し側（コマンド／REST）が
    /// これまでどおり 1 つの失敗として扱えるようにする。実際にこの文言が
    /// 画面に出るのは、終了処理と操作が重なった一瞬だけ。
    fn shutting_down_error() -> BantoError {
        BantoError::Other("アプリを終了しているため、Hubの操作を受け付けられません".to_owned())
    }

    /// 購読の見張りを 1 本だけ起動する（#385 レビュー対応 F1/F2）。
    ///
    /// `resume()` は 1 回きりなので、起動時に Hub が落ちていても再試行する。
    /// 購読開始後の再バインドと部分解決は SDK が担当する。
    ///
    /// **動く条件**（[`SUPERVISOR_INTERVAL`] ごとに評価）: 保存済みレコード
    /// があり、かつ次のいずれか。
    ///
    /// | 現世代 | 動くか | 理由 |
    /// | --- | --- | --- |
    /// | 無い（理由が「タグ未選択」「全部購読不可」以外） | ○ | まだ／もう張れていない。再計画で直る可能性がある |
    /// | 無い（理由が「タグ未選択」「全部購読不可」） | × | catalog を取り直しても変わらない。次に変わるのはユーザーが選び直したときで、それは明示操作の突き合わせが拾う（[`is_settled_without_a_generation`]） |
    /// | `Unauthorized`（`last_error` が `Unauthorized` = 401/403） | ○ | 終端状態。キーが差し替わっていれば直る（放っておくと戻らない） |
    /// | `Unauthorized`（`last_error` が `KeyTripped` / `CredentialRejected`）、または世代が無く close 1008 のその理由を覚えている | ゆっくり（2 分に 1 回） | #446。トリップは管理者が解除すれば**同じキーで戻る**ので、解除に気づけるよう続ける。解除までは同じ拒否が返るだけなので毎周期は撃たない（[`SLOW_RETRY_EVERY_TICKS`]） |
    /// | `Unauthorized`（`last_error` が `KeyRevoked` / `KeyExpired` / `KeyNotFound`）、または世代が無くそれを覚えている | × | #446。**同じキーでは二度と戻らない**。キーの入れ直し（`connect` / `adopt_manual_key`）が [`Trigger::CredentialsChanged`] で張り直す。状態名だけで「`Unauthorized` は ○」と決めない（checklist §5） |
    /// | `Stopped` + `last_error` あり | ○ | ワーカーが retryable でも rebindable でもない分類（`InvalidTagSelection` など）で**終了した**形。世代は残るので「無い」では拾えず、拾わないと永久に止まったまま |
    /// | `Stopped` + `last_error` 無し | × | 張った直後の初期状態（すぐ `Connecting` へ移る）。終端扱いにすると張った直後の `status()` で張り直してしまう |
    /// | `Rebinding` / `Unbound` | × | SDK が catalog と再解決を管理する |
    /// | `Live` | × | 正常。触る理由が無い |
    /// | `Connecting` / `Handshaking` | × | 進行中。割り込むと無駄に張り直す |
    /// | `Reconnecting`（メタデータ不一致） | ○ | 再バインドの回数を使い切った世代を張り直す |
    /// | `Reconnecting`（それ以外） | × | **`banto-tagclient` 側の backoff の仕事**。ここで `stop → start` すると backoff と喧嘩し、再接続を遅らせるか Hub を叩く回数を増やすだけ |
    /// | pin した https の世代（`Live` を含む）で、pin の目印が世代のものと違う・使える証明書が無くなった | ○ | #644・#1121 PR4a。管理者が `prepare-hub-tls --renew` で証明書を作り直して Hub を再起動すると、古い pin のまま検証に失敗し続け、backoff では戻らない。繋がったままの世代も、pin にした証明書が失効した・置き場が確かめに通らなくなったら、その pin を外す。上の門とは別に、pin した世代は 1 周期に 1 回置き場を確かめ直す（[`Subscription::pin_to_recheck`]）。目印が同じなら起こさない |
    ///
    /// 起こす（[`needs_retry`]）と実際に張り直す
    /// （[`must_restart_despite_same_fingerprint`]）は同じ述語
    /// [`needs_rebuild`] を使うので食い違わない - 片方だけ真だと、catalog を
    /// 取り直しても同一性一致の早期 return に落ちて何もせず、壊れたワーカーが
    /// 残る。**世代があるかぎり「起こすなら必ず張り直す」**。世代が無いときの
    /// 再試行だけは張り直しの話にならない（張るものが無く、`reconcile_with`
    /// が新しく張る）。
    ///
    /// #446 で起こす判断は [`retry_pace`]（`Idle` 以外なら起こす）になったが、
    /// 不変条件は同じ **「起こすなら必ず張り直す」**: close 1008 の分類で
    /// 起こすのは `Unauthorized` の世代（[`is_terminal`] = 張り直す側）か
    /// 世代が無いときだけ。逆向き（張り直す側なのに起こさない）は、失効・
    /// 期限切れ・存在しないキーの `Unauthorized` で意図して作っている -
    /// 同じキーで張り直しても拒否されるだけなので、キーの入れ直しを待つ。
    ///
    /// タスクは [`Weak`] 越しに [`HubInner`] を掴むので、`HubService` の全
    /// clone が落ちれば次の周期で終わる。**`resume()` からしか起動しない**
    /// ので、`reconcile_with` を直接叩くユニットテストが勝手にネットワーク
    /// を叩くことはない。
    ///
    /// **止め方**（[`Self::shutdown`]）: `Weak` が切れるのを待つのではなく、
    /// [`HubInner::shutdown`] の合図で sleep を打ち切って抜ける。合図が
    /// 上がった後は spawn 自体を断るので、終了中に `resume()` が来ても
    /// 見張りは起き上がらない。
    fn spawn_supervisor(&self) {
        // **先に購読してから終了を確認する**（#396 のレビュー B）。順序が逆だと、
        // 確認と `subscribe()` の間に上がった合図が**新しい `Receiver` では
        // 既読扱い**になり、`changed()` が起きずに 30 秒の sleep 側まで残る
        // （「合図で sleep を打ち切る」という設計の意図から外れる）。この順序
        // なら、合図は必ず「確認で捕まる」か「未読として `changed()` を起こす」
        // かのどちらかになる。受信側だけを持つのは無害で、ここで return しても
        // 落ちるだけ。
        let mut stop = self.inner.shutdown.subscribe();
        // 終了中は起動しない（`resume()` 側でも見ているが、ここが最後の砦）。
        if self.is_shutting_down() {
            return;
        }
        if self
            .inner
            .supervisor_spawns
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        // `stop`（上で購読済み）の `watch::Receiver` は watch の内部状態を
        // 掴むだけで `HubInner` を延命しないので、`Weak` の設計は変わらない。
        let weak: Weak<HubInner> = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(SUPERVISOR_INTERVAL) => {}
                    // 合図（または送信側の消滅）。周期の途中でも即座に抜ける。
                    _ = stop.changed() => break,
                }
                // `service` はこのブロックの中だけで生きる - sleep を跨いで
                // 強参照を持つと `HubService` が解放されなくなる。
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let service = HubService { inner };
                // 周期の頭で合図を見る（`select!` が sleep 側を選んだ直後に
                // 合図が上がった場合の取りこぼしをここで拾う）。
                if service.is_shutting_down() {
                    break;
                }
                service.supervise_once().await;
            }
        });
    }

    /// 見張りの 1 周期分。上の表の「動く」ときだけ catalog を読み直す。
    async fn supervise_once(&self) {
        // 操作ロックは**待つ**。周期が 30 秒なのでユーザー操作 1 回分の待ちは
        // 短く、「取れなかったから次の周期まで何もしない」より素直（取れない
        // = ちょうど誰かが設定を触っている、という一番再計画したい瞬間でも
        // ある）。判定と再試行をこの 1 つの操作の中で続けるので、判定した
        // 状態のまま張り直せる。
        let _operation = self.inner.operation.lock().await;

        // **ロックを取った直後に終了を見直す**（#396 のレビュー A）。ここへ来る
        // までの待ち時間は上限が無い（`connect` なら 60 秒）ので、待ち始めた
        // 時点の判定はもう古い: [`Self::shutdown`] は待っている相手を起こさず
        // 先に完了するため、この再確認が無いと**終了処理が済んだ後で**設定 DB
        // の読み取りと Hub の catalog 再取得が始まる。次の周期は来ない
        // （合図でループごと抜ける）ので、ここは黙って return でよい。
        if self.is_shutting_down() {
            return;
        }

        // 画面を閉じていても最終受信時刻が進むように、何をするか決める**前**に
        // 無条件で 1 回観測する（`observe` の doc 参照）。close 1008 の理由も
        // ここで覚える（#446）。
        self.inner.subscription.lock().await.observe();

        // **レコードの有無を判断する前に hydrate する。** 写しが空なのは
        // 「本当に未設定」だけでなく「起動時の `hydrate()` が失敗した」
        // （設定 DB の一時的な読み取り失敗など）ときもあり得る。写しだけを
        // 見て諦めると、後者のときに毎周期ここで止まり**保存済みの購読が
        // 二度と再開されない**。設定 DB はローカルの SQLite で、読むのは
        // 30 秒に 1 回なので、毎周期 hydrate しても負担にならない。
        //
        // 明示操作と同じ `hydrate_keeping_pending` を通す（#395 のレビュー
        // A）: 見張りは 30 秒ごとに回るので、ここが素通しだと**未書き込みの
        // 変更を最初に潰すのはたいていこの経路**になる。逆に言えば、
        // 画面を触らなくても 30 秒ごとに書き戻しが再試行される。
        if let Err(err) = self.hydrate_keeping_pending().await {
            eprintln!(
                "banto: Hub接続設定の読み取りに失敗しました（次の周期で再試行します）: {err}"
            );
            return;
        }
        let Some(record) = self.inner.mirror.current() else {
            return;
        };
        // #1121 PR4a: 同じ PC の Hub が相手なら、毎周期、利用者の失効の記録を整え、露出を
        // 見た拇印を書き足す（[`HubTlsPolicy::refresh`]。記録のロックを待つので blocking の
        // スレッドで走る。相手が LAN・`chronogazer-server` の決まりなら何もしない）。結果は
        // 下の pin の確かめ（`pin_moved_from`）と、起こした先の往復が使う。
        self.inner.tls.refresh(&record.endpoint).await;
        // 保存中の資格情報（keyring を読むだけ）。`connect` が新しいキーを
        // 保存した後で打ち切られた／失敗した場合は突き合わせが走っていない
        // ので、古いキーの理由が残っている - ここで捨てないと、保存済みの
        // 新しいキーで再試行されない（#449 レビュー P2-1）。
        let stored = self.inner.bootstrapper.stored_credential();
        // #383 段階3 P4: 登録の変更を知らせ損ねた経路（設定パッケージの取り込み
        // など）も、ここで拾う。集合が変わっていれば `demand_pending` が立つ。
        self.refresh_registered().await;
        let pin_to_recheck = {
            let mut slot = self.inner.subscription.lock().await;
            if let Ok(stored) = stored {
                slot.credential_rejection =
                    settle_credential_rejection(slot.credential_rejection, None, stored);
            }
            // 頻度は close 1008 の理由まで見て決める（#446、[`retry_pace`]）。
            // 収集の需要が変わったまま計画し直していないとき（#383 段階3 P3）
            // も起こす - 起こした先の `resume_locked` が catalog を読み直して
            // `reconcile_generation` で計画し直すので、「起こす」と「実際に
            // やる」は食い違わない（checklist §5）。
            let tick = slot.takes_supervisor_tick();
            if tick || slot.demand_pending {
                None
            } else {
                // #644: 上の門は「再接続中」の世代を `banto-tagclient` の backoff に
                // 任せて起こさない。ところが pin した https の世代は、管理者が
                // `prepare-hub-tls --renew` で証明書を作り直して Hub を再起動すると、
                // 古い pin のまま検証に失敗し続け、自力では戻らない。#1121 PR4a: 繋がった
                // ままの世代も、pin にした証明書が失効した・置き場が確かめに通らなく
                // なったら、その pin を外して張り直す。そこで門とは別に、pin した世代
                // （[`Subscription::pin_to_recheck`]）は毎周期、置き場を確かめ直す。
                // 確かめるのは購読ロックを離してから（ファイルを読むため）。
                match slot.pin_to_recheck() {
                    Some(marker) => Some(marker),
                    None => return,
                }
            }
        };
        if let Some(marker) = pin_to_recheck {
            if !self.pin_moved_from(marker) {
                return;
            }
        }
        if let Err(err) = self.resume_locked().await {
            eprintln!("banto: Hub購読の再試行に失敗しました（次の周期で再試行します）: {err}");
        }
    }

    /// 保存済みの接続先に今使う pin の目印が、世代の目印 `marker` と違うか（#644）。
    /// 証明書は**この呼び出しで読む**（[`HubTlsPolicy::marker_for`]。覚えた値に頼らない）。
    ///
    /// 使える証明書が無くなった（どの置き場も確かめに通らない・失効した）ときは `true`
    /// （#1121 PR4a）。世代が pin にしている証明書は、露出を見た・失効したものかもしれない
    /// ので、古い pin のまま繋ぎ続けない: 起こした先の往復が TLS の決まりで断られ
    /// （`HubCall::refused_by_tls`）、突き合わせが世代を止めて理由を出す。置き場が直れば、
    /// 世代の無い周期の再試行が張り直す。
    fn pin_moved_from(&self, marker: u64) -> bool {
        let Some(record) = self.inner.mirror.current() else {
            return false;
        };
        match self.inner.tls.marker_for(&record.endpoint) {
            Ok(now) => now != Some(marker),
            Err(err) => {
                eprintln!(
                    "banto: Hubの証明書を使えなくなりました（購読を止めます。次の周期で確かめ直します）: {}",
                    err.detail().unwrap_or(err.kind().as_str())
                );
                true
            }
        }
    }

    async fn resume_inner(&self) -> Result<(), BantoError> {
        let _operation = self.begin_operation().await?;
        self.resume_locked().await
    }

    /// [`Self::resume_inner`] の本体。**操作ロックを呼び出し元が持っている
    /// 前提**（見張りは判定と再試行を 1 つの操作として続けたいので、ここを
    /// 直接呼ぶ）。`hydrate` は [`Self::begin_operation`] が済ませている。
    async fn resume_locked(&self) -> Result<(), BantoError> {
        if self.inner.mirror.current().is_none() {
            return Ok(());
        }
        let call = with_saved_hub_timeout(self.inner.bootstrapper.refresh_catalog()).await?;
        // 保存に失敗しても**突き合わせは必ず行う**（#394 のレビュー P1-2）。
        // 設定 DB が一時的に書けないことと、購読を張り直せるかどうかは別の
        // 話で、前者で後者を止めると値が流れないまま放置される。
        let saved = self.flush().await;
        self.reconcile(&call, Trigger::Observe).await;
        saved
    }

    /// 接続（保存済みキーがあれば再利用、無ければローカル管理中のみ自己発行）。
    ///
    /// キーが増えた／差し替わった可能性があるので、購読は
    /// [`Trigger::CredentialsChanged`] で**必ず張り直す**。
    pub async fn connect(&self, endpoint: &str) -> Result<HubView, BantoError> {
        let _operation = self.begin_operation().await?;
        // **Hub 側にキーを発行させる唯一の経路**なので上限は
        // [`HUB_MUTATING_TIMEOUT`]（#395 のレビュー B）。打ち切りは Hub 側の
        // 発行を取り消せないので、その可能性を理由に載せる。
        // #1121 PR4a: 入力された接続先についても、操作の入口の整える手順を先に済ませる
        // （`begin_operation` が見たのは保存済みの接続先）。
        self.inner.tls.ensure_started(endpoint).await;
        let call = with_timeout(
            HUB_MUTATING_TIMEOUT,
            || hub_mutating_timeout_reason(&self.inner.installation_id),
            self.inner.bootstrapper.connect(endpoint.trim()),
        )
        .await?;
        let saved = self.flush().await;
        self.finish(saved, call, Trigger::CredentialsChanged).await
    }

    /// ロックダウン済み Hub 向けの手動連携。平文はキーリングにだけ入る。
    ///
    /// キーが差し替わるので、購読は [`Trigger::CredentialsChanged`] で
    /// **必ず張り直す**。
    pub async fn adopt_manual_key(
        &self,
        endpoint: &str,
        key: String,
    ) -> Result<HubView, BantoError> {
        let _operation = self.begin_operation().await?;
        // **Hub 側に副作用は無い**ので読み取り側の上限（#395 のレビュー P2）。
        // この経路がネットワークに出るのは貼られたキーの検証
        // （`verify()` = `GET /api/v1/tags`）だけで、成功後に書くのは OS
        // キーリングと設定というローカル 2 つ。Hub 側のキーを発行も失効も
        // しない（`previous_for` は保存済みの記録を読むだけ）ので、`connect`
        // のような「打ち切ったら Hub にキーが残るかもしれない」窓が無い。
        self.inner.tls.ensure_started(endpoint).await;
        let call = with_hub_timeout(
            self.inner
                .bootstrapper
                .adopt_manual_key(endpoint.trim(), key),
        )
        .await?;
        let saved = self.flush().await;
        self.finish(saved, call, Trigger::CredentialsChanged).await
    }

    /// タグ一覧の再取得。
    pub async fn refresh_catalog(&self) -> Result<HubView, BantoError> {
        let _operation = self.begin_operation().await?;
        let call = with_saved_hub_timeout(self.inner.bootstrapper.refresh_catalog()).await?;
        let saved = self.flush().await;
        self.finish(saved, call, Trigger::Observe).await
    }

    /// 切断: ローカルの設定とキーリングだけを消す。Hub 側のキーは失効
    /// させない（他のインストールを巻き込まないため - crate 側の
    /// `disconnect` の doc comment参照）。
    pub async fn disconnect(&self) -> Result<HubView, BantoError> {
        let _operation = self.begin_operation().await?;
        self.inner
            .bootstrapper
            .disconnect()
            .map_err(to_banto_error)?;
        // ここも「保存の失敗より先に購読を整合させる」（#394 のレビュー
        // P1-2）。切断したのに購読だけ生きている、という形を作らない。
        let saved = self.flush().await;
        let view = self.not_configured_view().await;
        saved.map(|()| view)
    }

    /// 設定の保存結果と、突き合わせ済みの [`HubView`] を 1 つの答えにする。
    ///
    /// **`saved` を先に受け取る形にしてあるのが肝**（#394 のレビュー P1-2）:
    /// `flush()` の結果を `?` で即座に返していた頃は、保存に失敗すると
    /// [`Self::view`] に到達せず**購読の突き合わせが丸ごと飛んだ**。呼び出し
    /// 側が `self.flush().await` の戻り値をここへ渡す限り、突き合わせの前に
    /// 抜ける書き方はできない。
    async fn finish(
        &self,
        saved: Result<(), BantoError>,
        call: HubCall,
        trigger: Trigger,
    ) -> Result<HubView, BantoError> {
        let view = self.view(call, trigger).await;
        saved.map(|()| view)
    }

    /// 「未設定」の応答。記録が無い以上、購読も持てないので世代を落とす。
    async fn not_configured_view(&self) -> HubView {
        self.reconcile_with(&HubStatus::NotConfigured, Trigger::Observe)
            .await;
        HubView::new(
            HubStatus::NotConfigured,
            None,
            None,
            self.subscription().await,
            None,
            Vec::new(),
        )
    }

    /// 1 回の往復の答えを組み立てる。**すべての操作の最後**にここを通り、
    /// 購読の突き合わせ（[`Self::reconcile`]）もここで行う。
    async fn view(&self, call: HubCall, trigger: Trigger) -> HubView {
        self.reconcile(&call, trigger).await;
        let record = self.inner.mirror.current();
        let tags = call
            .connection
            .catalog
            .as_ref()
            .map(|catalog| catalog.tags.iter().map(HubTagView::from).collect());
        // 警告は、この操作の判定（上の往復と突き合わせ）が置き場を読んだ結果。
        let tls_warnings = record
            .as_ref()
            .map(|record| self.inner.tls.warnings_for(&record.endpoint))
            .unwrap_or_default();
        HubView::new(
            call.connection.status,
            record.as_ref(),
            tags,
            self.subscription().await,
            call.endpoint_problem,
            tls_warnings,
        )
    }

    /// 接続の結果と選択タグを突き合わせ、購読世代を「あるべき姿」に寄せる
    /// （#383 段階1）。
    ///
    /// | 状況                                                      | 世代                                            |
    /// | --------------------------------------------------------- | ----------------------------------------------- |
    /// | `Connected` 以外                                          | 落とす（理由を出す）                            |
    /// | `Connected` だが購読要求が空                              | 落とす（**異常ではない**。理由と購読不可の名前を出す） |
    /// | `Connected` で同一性が一致 かつ `Observe` かつ現世代が `Unauthorized` でない | **何もしない**                |
    /// | `Connected` で同一性が一致 だが [`Trigger::CredentialsChanged`] | 張り直す（新しいキーを使う）               |
    /// | `Connected` で同一性が一致 だが現世代が `Unauthorized`    | 張り直す（キーリングが更新されているかもしれない） |
    /// | `Connected` で同一性が違う / 世代無                       | 既存を止めてから新しく張る                      |
    /// | `rest_client()` が `None`（keyring 不可）                 | 持たない（理由を出す）                          |
    ///
    /// **[`HubStatus`] の 6 状態はここで一切変えない**。購読が張れないこと
    /// は接続設定の失敗ではないので、理由は
    /// [`HubSubscriptionView::reason`] にだけ出る。
    async fn reconcile(&self, call: &HubCall, trigger: Trigger) {
        self.reconcile_with_reason(
            &call.connection.status,
            trigger,
            call.reason_override.as_deref(),
            call.connection.judged,
        )
        .await;
    }

    /// [`Self::reconcile`] の本体。`HubConnection` を組み立てられない経路
    /// （未設定・切断直後）からも、接続状態だけで同じ判断を通せるようにする。
    async fn reconcile_with(&self, status: &HubStatus, trigger: Trigger) {
        self.reconcile_with_reason(status, trigger, None, None)
            .await;
    }

    /// [`Self::reconcile_with`] の本体。`reason_override` は「この往復は
    /// タイムアウトで打ち切った」のように、**状態だけでは言えない事情**を
    /// 購読の理由に載せるためのもの（#395 のレビュー対応）。状態からの通常の
    /// 分類（`NotConfigured` / `AuthFailed` / それ以外）より優先する -
    /// `Unreachable` に丸めた結果「Hubに接続できていないため購読していません」
    /// だけが出ると、**15 秒で打ち切ったという事実**が消えてしまうため。
    ///
    /// 世代を張れる（`Connected`）経路では使われない: そこは
    /// 購読が成立しているので、打ち切りの話はもう関係ない。
    ///
    /// `judged` はこの往復の判定の対象になった資格情報（#446、
    /// [`HubConnection::judged`]）。**今保存している資格情報と違うなら、この
    /// 往復は保存中のキーについて何も言っていない**（採用しなかった候補キー）:
    /// 世代・停止理由・覚えている理由のどれにも触らない。以前はここで候補の
    /// 判定を保存中のキーに当てはめ、打ち間違えた候補 1 つで**受信中の購読まで
    /// 止めていた**（#449 レビュー P2-3 の洗い出しで判明）。
    async fn reconcile_with_reason(
        &self,
        status: &HubStatus,
        trigger: Trigger,
        reason_override: Option<&str>,
        judged: Option<CredentialIdentity>,
    ) {
        // keyring を読むだけ（ネットワークは叩かない）。読めなかったら
        // 「どのキーか確かめられない」ので、覚えている理由は触らない。
        let stored = self.inner.bootstrapper.stored_credential();
        if let (Some(judged), Ok(stored)) = (judged, &stored) {
            if *stored != Some(judged) {
                return;
            }
        }
        self.reconcile_generation(status, trigger, reason_override)
            .await;
        // 世代の停止（`stop` は止める前に観測する）で覚えた理由も含めて、
        // 最後に「今保存している資格情報」と「この往復の判定」で直す。操作
        // ロックの内側なので、ここまでの間に資格情報が入れ替わることはない。
        if let Ok(stored) = stored {
            let mut slot = self.inner.subscription.lock().await;
            slot.credential_rejection = settle_credential_rejection(
                slot.credential_rejection,
                judged.map(|judged| (status, judged)),
                stored,
            );
        }
    }

    /// [`Self::reconcile_with_reason`] の本体（世代・停止理由・未解決の
    /// 突き合わせ）。覚えている close 1008 の理由は呼び出し側が最後に直す。
    async fn reconcile_generation(
        &self,
        status: &HubStatus,
        trigger: Trigger,
        reason_override: Option<&str>,
    ) {
        // #383 段階3 P4: どの操作も**最新の登録**で計画する（購読ロックを取る
        // 前に読む - 読み取りの間は購読ロックを握らない）。
        self.refresh_registered().await;
        let record = self.inner.mirror.current();
        let mut slot = self.inner.subscription.lock().await;
        let identity =
            subscription_identity(record.as_ref(), &slot.registered, &slot.collect_demand);
        // #383 段階3 P3: ここから先は**今の**需要で判断するので、需要の変化は
        // 突き合わせ済みになる。世代を持てない分岐（未接続・キーの拒否など）でも
        // 降ろす - その後いつ張り直しに行くかは通常の見張りの規則
        // （[`retry_pace`]）が決め、張るときは必ずその時点の需要で計画する。
        // 立てたままにすると、失効したキーのように「待っても直らない」状態でも
        // 30 秒ごとに Hub を叩き続ける（無駄撃ち）。
        slot.demand_pending = false;
        // 「同じ購読が止まっているだけ」なら最終受信時刻を残し、別物になった
        // ／無くなったなら捨てる。世代を張る前に決める。
        slot.retain_last_value_for(identity.as_ref());

        // 1. 接続を確認できていなければ世代は持たない。未解決の結果も
        //    SDK の世代と一緒に消え、停止理由を出す。
        let (Some(record), HubStatus::Connected { .. }) = (record, status) else {
            slot.unsupported.clear();
            let reason = match (reason_override, status) {
                (Some(reason), _) => reason.to_owned(),
                (None, HubStatus::NotConfigured) => REASON_NOT_CONFIGURED.to_owned(),
                // `AuthFailed` は「キーが無い」と「キーが拒否された」の両方で
                // 返る: `Bootstrapper::refresh_catalog()` はキーリングに
                // エントリが無いと `rest_client()` に到達する前にこれを返す。
                // 原因も次の一手も違うので、ここで分ける。`rest_client()` は
                // keyring を読むだけで**ネットワークを叩かない**ので、この
                // 確認で往復は増えない。
                (None, HubStatus::AuthFailed) => match self.inner.bootstrapper.rest_client() {
                    Ok(None) => REASON_NO_KEY.to_owned(),
                    _ => REASON_KEY_REJECTED.to_owned(),
                },
                (None, HubStatus::KeyTripped) => REASON_KEY_TRIPPED.to_owned(),
                (None, _) => REASON_NOT_CONNECTED.to_owned(),
            };
            // `stop` は止める前に観測するので、世代が close 1008 で止まって
            // いたならその理由はここで覚えられ、`last_error` に残る（#446）。
            // 保存中のキーとの突き合わせは呼び出し側が最後に行う。
            slot.stop(Some(reason)).await;
            return;
        };

        // 2. 購読するのは登録済みのタグと収集の需要の和集合（#383 段階3 P4）。
        //    プロトコルで表せる要求は未解決でも SDK に渡す。
        let plan = plan_bindings(&wanted_tags(&slot.registered, &slot.collect_demand));
        slot.unsupported = plan.unsupported;
        if plan.requests.is_empty() {
            let reason = if slot.unsupported.is_empty() {
                REASON_NO_TAGS
            } else {
                REASON_ALL_UNSUPPORTED
            };
            slot.stop(Some(reason.to_owned())).await;
            return;
        }

        // 3. 同じ接続先・同じタグ集合（external name）なら張り直さない
        //    （一番大事な不変条件。設定画面が `status()` を叩くたびに WS を
        //    再接続しない）。ただし**資格情報が変わったかもしれないとき**と
        //    **現世代が `Unauthorized` で終端しているとき**は、同一性が
        //    一致していても張り直す - そうしないと新しいキーが使われず、
        //    値が二度と流れない状態が残る。
        // #644: pin した https なら、証明書の目印も混ぜる - 管理者が
        // `prepare-hub-tls --renew` で作り直したら、古い pin のまま再接続し続ける世代を
        // 張り直す。目印はここで証明書を読んで得る（[`HubTlsPolicy::marker_for`]。前の
        // 呼び出しの結果を覚えて使わない）。読めなければ、下の `rest_client()` が TLS の
        // 決まりで断ったときと同じく、世代を止めて理由を出す。
        let pin_marker = match self.inner.tls.marker_for(&record.endpoint) {
            Ok(marker) => marker,
            Err(err) => {
                slot.stop(Some(
                    err.detail()
                        .unwrap_or("Hub の TLS の設定のため購読していません")
                        .to_owned(),
                ))
                .await;
                return;
            }
        };
        let fingerprint: Fingerprint = (
            fingerprint_endpoint_pinned(&record.endpoint, pin_marker),
            fingerprint_tags(&plan.requests),
        );
        let same_generation = slot
            .generation
            .as_ref()
            .is_some_and(|generation| generation.fingerprint == fingerprint);
        if same_generation && !must_restart_despite_same_fingerprint(trigger, slot.health()) {
            slot.reason = None;
            return;
        }

        // 4. 張り直し。`TagClientHandle::restart` は使わない - 消費する API
        //    で、しかも毎回 keyring から作り直した `RestClient` を渡すため、
        //    素直に stop -> start する方が所有関係が単純になる。
        slot.stop(None).await;
        // 終了中は**張り直さない**（[`Self::shutdown`]）。見張りの 1 周期が
        // Hub への往復の途中で終了処理と行き違ったときに、ここまで来てしまう
        // - そのまま `start()` すると、終了処理が閉じた直後に新しい WS が
        // 1 本立ったままプロセスが終わる。古い世代は上の `stop()` で既に
        // 落ちているので、理由だけ差し替えて抜ける。
        if self.is_shutting_down() {
            slot.reason = Some(REASON_SHUTTING_DOWN.to_owned());
            return;
        }
        // この世代を張るキー（#446）。`rest_client()` と同じ keyring を読む。
        // 操作ロックの内側なので、2 回の読み取りの間に入れ替わることはない。
        let credential = self.inner.bootstrapper.stored_credential().ok().flatten();
        let client = match self.inner.bootstrapper.rest_client() {
            Ok(Some(client)) => client,
            // keyring を持てない実行形態（`banto-serve`）やエントリ喪失。
            // エラーにして接続状態を壊さない。
            Ok(None) => {
                slot.reason = Some(REASON_NO_KEY.to_owned());
                return;
            }
            // #644: TLS の決まりで断った（証明書をこの間に読めなくなった等）なら、
            // その理由（画面向けの文）をそのまま出す。
            Err(err) if err.kind() == BootstrapErrorKind::HubTls => {
                slot.reason = Some(
                    err.detail()
                        .unwrap_or("Hub の TLS の設定のため購読していません")
                        .to_owned(),
                );
                return;
            }
            Err(err) => {
                slot.reason = Some(format!(
                    "購読用のクライアントを作れませんでした: {}",
                    err.kind().as_str()
                ));
                return;
            }
        };
        match client.start(plan.requests) {
            Ok(handle) => {
                // 最終受信時刻がどの購読のものかを記録する（残すか捨てるかは
                // 上の `retain_last_value_for` が既に決めている - 同じ接続先・
                // 同じ選択のまま張り直したときは残る）。
                slot.last_value_from = identity;
                // 収集に新しい世代の `watch` を渡す（#383 段階3 P3）。古い世代は
                // 上の `stop` が既に外している。
                slot.feed.publish(Some(handle.state_watch()));
                slot.generation = Some(Generation {
                    states: handle.state_watch(),
                    handle,
                    fingerprint,
                    started_at: unix_seconds(),
                    sequence: self
                        .inner
                        .generations_started
                        .fetch_add(1, Ordering::SeqCst)
                        + 1,
                    credential,
                    pin_marker,
                });
                slot.reason = None;
            }
            Err(err) => {
                slot.reason = Some(format!(
                    "購読を開始できませんでした: {}",
                    err.kind().as_str()
                ));
            }
        }
    }

    /// 1 操作分の直列化を開始し、設定ストアから写しを hydrate する。
    ///
    /// **設定に触る公開操作はすべてここから始める**。返したガードが生きて
    /// いる間だけ「hydrate → bootstrapper → flush → reconcile」が自分の
    /// ものになる（`HubInner::operation` の doc にある握り潰しのシナリオ）。
    /// ロック順序は 操作（外）→ 購読（内）で固定なので、ここから呼ぶ
    /// `reconcile*` は操作ロックを取らない。
    ///
    /// **このガードを持ったまま外部を待つ経路は、必ず上限を付けること**
    /// （#394 のレビュー P1-1）。共有 crate の HTTP クライアントには
    /// タイムアウトが無く、1 箇所でも包み忘れると無応答の相手 1 回で Hub
    /// 機能全体が固まる。上限は 2 本あり、**どちらを使うかは副作用の有無で
    /// 決める**（#395 のレビュー B / P2）: Hub 側に何も残らないなら
    /// [`with_hub_timeout`]（[`HUB_OPERATION_TIMEOUT`]。読み取りと、保存先が
    /// ローカルだけの `adopt_manual_key`）、Hub にキーを発行させる `connect`
    /// だけは [`with_timeout`] + [`HUB_MUTATING_TIMEOUT`]。打ち切りは
    /// **こちらが待つのをやめるだけ**で、Hub が既に処理した要求は取り消せない。
    async fn begin_operation(&self) -> Result<AsyncMutexGuard<'_, ()>, BantoError> {
        let guard = self.inner.operation.lock().await;
        // **ロックを取った直後に終了を見直す**（#396 のレビュー A）。
        // [`Self::shutdown`] は操作ロックを待たずに完了するので、ここで待たされ
        // ていた操作は**終了処理の後から**動き出す。ロックを取れたという事実は
        // 「まだ始めてよい」を意味しない - 判定はロックを待ち始めた時点の
        // ものだからで、`hydrate` の 1 行前が最後に引き返せる場所になる。
        // 断る（= まだ何も触っていないので副作用ゼロで返す）のであって、
        // 進行中の操作を途中で殺すわけではない。
        if self.is_shutting_down() {
            return Err(Self::shutting_down_error());
        }
        self.hydrate_keeping_pending().await?;
        // #1121 PR4a: 保存済みの接続先が同じ PC の Hub なら、Hub と話す前に、利用者の失効の
        // 記録を整える（[`HubTlsPolicy::ensure_started`]。見張りの周期の間に「整っている」と分かって
        // いれば何もしない）。整うまでは、利用者の置き場の証明書を pin に使い始めない。
        if let Some(record) = self.inner.mirror.current() {
            self.inner.tls.ensure_started(&record.endpoint).await;
        }
        Ok(guard)
    }

    /// 操作の入口の hydrate。**未書き込みの変更を先に書き切り、書けなければ
    /// hydrate しない**（#395 のレビュー A）。
    ///
    /// **なぜ要るか**: [`Self::hydrate`] は [`SettingsMirror::reset`] で
    /// `dirty` を落とす。したがって「[`Self::flush`] が失敗して写しに変更が
    /// 残っている」状態で次の操作（や見張りの周期）が素通しで hydrate すると、
    /// **DB の古い値（記録が書けていなければ『レコード無し』）で写しが
    /// 上書きされ、dirty も消える**。P1-2 で残したはずの「次の機会に書き直す」
    /// 経路がここで断ち切られ、発行済みキーの記録がメモリからも消えて
    /// しまう - 直そうとしていた孤児キーがそのまま残る。
    ///
    /// **規律**: `dirty` な写しを `hydrate()` が古い DB 値で上書きしない。
    /// 書き直せたときだけ DB を正とする。
    ///
    /// 書き戻しに失敗した回は**写しを保ったまま進む**（操作自体は失敗させ
    /// ない）。写しはメモリ上の最新であり、続く `flush()` が同じ変更を
    /// もう一度試して、そこで初めて呼び出し元に失敗が返る。
    async fn hydrate_keeping_pending(&self) -> Result<(), BantoError> {
        if self.inner.mirror.pending().is_some() {
            if let Err(err) = self.flush().await {
                eprintln!(
                    "banto: 未保存のHub接続設定を書き戻せませんでした（写しは保持し、この回は設定DBで上書きしません）: {err}"
                );
                return Ok(());
            }
        }
        self.hydrate().await
    }

    /// 設定ストア → インメモリの写し。
    async fn hydrate(&self) -> Result<(), BantoError> {
        let raw = self.inner.settings.get(KEY_HUB_RECORD).await?;
        let record = match raw {
            Some(value) if !value.trim().is_empty() => {
                match serde_json::from_str(&value) {
                    Ok(record) => Some(record),
                    Err(err) => {
                        // 壊れた行で起動不能にはしない - 未設定として扱い、
                        // 次の接続で上書きされる。
                        eprintln!("banto: Hub接続設定の読み取りに失敗しました（未設定として扱います）: {err}");
                        None
                    }
                }
            }
            _ => None,
        };
        self.inner.mirror.reset(record);
        Ok(())
    }

    /// インメモリの写し → 設定ストア（変更があったときだけ）。
    ///
    /// `SettingsService` に削除 API は無いので、消去は空文字列の upsert で
    /// 表す（[`Self::hydrate`] が空文字列を「未設定」として読む）。
    ///
    /// **書けてから dirty を落とす**（[`SettingsMirror::mark_flushed`] に
    /// 理由）。失敗しても写しは dirty のまま残るので、次の操作や見張りの
    /// `flush()` が同じ変更を書き直せる。
    ///
    /// 失敗の文言は**接続の失敗と混ぜない**: ここで失敗しているのは
    /// 「ローカルの設定 DB への保存」であって、Hub との通信ではない
    /// （Hub 側の処理は既に終わっている）。
    ///
    /// **残留リスク（完全には防げない）**: `connect` は「Hub にキーを発行
    /// させる → キーリングに保存 → 写しに保存」まで済ませてからここへ来る
    /// ので、ここで失敗したまま**アプリが落ちれば**（あるいは設定 DB が
    /// 壊れたままなら）、発行済みのキーが Hub 側に残り、こちらはその
    /// `key_id` を知らないので失効させられない。自動失効は入れない -
    /// まだ使うかもしれないキーを消す方が危険で、「自分が発行したものだけ・
    /// 確証があるときだけ失効させる」（#387 で確立した規律）にも反する。
    /// 運用側は Hub の APIキー一覧で名前の接頭辞
    /// `chronogazer-{installation_id}-`（`Bootstrapper` の `key_name`）から
    /// このインストールのキーを見つけて、不要な世代を手で失効できる。
    async fn flush(&self) -> Result<(), BantoError> {
        let Some((revision, change)) = self.inner.mirror.pending() else {
            return Ok(());
        };
        let value = match change {
            Some(record) => serde_json::to_string(&record).map_err(|err| {
                BantoError::Storage(format!("Hub接続設定のシリアライズに失敗しました: {err}"))
            })?,
            None => String::new(),
        };
        self.inner
            .settings
            .set(KEY_HUB_RECORD, &value)
            .await
            .map_err(|err| {
                BantoError::Storage(format!(
                    "Hub接続設定を保存できませんでした（Hubとの通信ではなくローカル設定の保存に失敗しています。次の操作で自動的に書き直します）: {err}"
                ))
            })?;
        self.inner.mirror.mark_flushed(revision);
        Ok(())
    }
}

/// UUID v4 形式のインストール ID。
///
/// `uuid` クレートはこのワークスペースの直接依存に無く、これ 1 箇所の
/// ために増やす理由も無いので、既にワークスペース依存にある `getrandom`
/// （`apps/banto-hub/core::api_keys` が API キーの生成に使っているのと同じ
/// もの。新しい依存ノードは増えない）で 128 ビットを取り、version 4 /
/// variant 1 のビットを立てて正規形に整形する。
fn generate_installation_id() -> String {
    let mut bytes = [0u8; 16];
    // getrandom の失敗（OS 側の乱数源が壊れている等）は復旧不能なので
    // `expect` で落とす - `apps/banto-hub/core::api_keys` と同じ扱い。
    getrandom::fill(&mut bytes).expect("システム乱数生成器の呼び出しに失敗しました");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

#[cfg(test)]
mod tests {
    use banto_tagclient::CatalogSnapshot;
    use banto_tagclient::{StableTagId, ValueEntry, ValueSource};

    use super::*;
    use crate::db::init_db_memory;

    async fn service() -> (SettingsService, HubService) {
        let (_pool, settings, hub) = service_with_pool().await;
        (settings, hub)
    }

    /// [`service`] と同じだが、設定 DB のプールも返す。**プールを閉じると
    /// 以後の書き込みが失敗する**ので、`flush()` の失敗経路を実際に踏ませる
    /// テスト（#394 のレビュー P1-2）に使う。
    async fn service_with_pool() -> (sqlx::SqlitePool, SettingsService, HubService) {
        let pool = init_db_memory().await.expect("init_db_memory");
        let settings = SettingsService::new(crate::db::Db::Sqlite(pool.clone()));
        let hub = HubService::new(
            settings.clone(),
            Arc::new(UnavailableKeyStore),
            HubTlsPolicy::plain_loopback_http_for_dev(),
        )
        .await
        .expect("HubService::new");
        (pool, settings, hub)
    }

    fn seed_record(selected: &[&str]) -> HubRecord {
        HubRecord {
            endpoint: "http://127.0.0.1:3100".to_owned(),
            installation_id: "inst".to_owned(),
            key_id: Some(3),
            key_name: Some("chronogazer-inst-1000".to_owned()),
            keyring_account: "hub:127.0.0.1:3100/:inst".to_owned(),
            selected_tags: selected.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    // --- #394 レビュー P1-1: 無応答の Hub で操作ロックを握り続けない -------

    /// 応答しない相手（`pending()` = 永久に解決しない future）でも
    /// [`HUB_OPERATION_TIMEOUT`] で必ず打ち切り、**エラーではなく 6 状態の
    /// `Unreachable`** として返す（#395 のレビュー対応）。`start_paused` なので
    /// **実時間は 1 秒も待たない**（時計はランタイムが進める）。
    #[tokio::test(start_paused = true)]
    async fn a_hub_call_that_never_answers_becomes_unreachable() {
        let started = tokio::time::Instant::now();
        let call =
            with_hub_timeout(std::future::pending::<Result<HubConnection, BootstrapError>>())
                .await
                .expect("打ち切りはエラーではなく状態で返す");
        assert!(
            started.elapsed() >= HUB_OPERATION_TIMEOUT,
            "上限までは待つ（短気に切らない）"
        );
        assert_eq!(
            call.connection.status,
            HubStatus::Unreachable {
                cause: banto_hub_bootstrap::UnreachableCause::Transport
            },
            "状態表示が実態と一致する（『接続済み』のまま残さない）"
        );
        assert!(
            call.connection.catalog.is_none(),
            "読めていない catalog を空のスナップショットで表さない"
        );
        let reason = call
            .reason_override
            .expect("打ち切ったという具体性を理由に載せる");
        assert!(
            reason.contains(&HUB_OPERATION_TIMEOUT.as_secs().to_string()),
            "もう待っていないことが分かるよう上限を出す: {reason}"
        );
    }

    /// 応答しないリスナ（TCP は繋がるが 1 バイトも返さない＝この PR が
    /// 直している「無応答」そのもの）を相手に、**実際の操作経路**で打ち切りが
    /// 起きることを確かめるための足場。
    ///
    /// **なぜ手で時計を進めるか**: `tokio::time::pause()` 中のランタイムは
    /// 「暇になった瞬間」に時計を一番近い期限まで飛ばす。sqlite の問い合わせは
    /// blocking スレッドへ出るので、`begin_operation()` の `hydrate()` の間
    /// ランタイムは暇になり、そこで時計が飛ぶと **sqlx のプール取得（既定
    /// 30 秒）が即タイムアウトする** - 実際に 5〜8% の頻度で
    /// `pool timed out while waiting for an open connection` として落ちた。
    /// そこで「常に実行可能なタスク」を 1 本置いてランタイムを暇にさせず、
    /// **Hub へ接続が届いた（= DB の仕事が終わり、打ち切りのタイマーも
    /// 仕掛かっている）のを確かめてから**自動進行を許す。実時間は待たない。
    async fn drive_until_the_hub_is_reached<F>(
        operation: F,
        reached: &mut tokio::sync::mpsc::UnboundedReceiver<()>,
    ) -> F::Output
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let spinner = tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        });
        let handle = tokio::spawn(operation);
        reached
            .recv()
            .await
            .expect("Hub への接続がリスナに届く（ここまでに DB の読み取りは終わっている）");
        // ここから先は誰も DB を触らないので、時計が飛んでよい。
        spinner.abort();
        handle.await.expect("join")
    }

    /// accept だけして**何も返さず**接続を握り続けるリスナ（drop すると
    /// 切断＝応答になってしまうので保持する）。接続が届くたびに通知する。
    async fn silent_hub() -> (
        String,
        tokio::task::JoinHandle<()>,
        tokio::sync::mpsc::UnboundedReceiver<()>,
    ) {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (reached_tx, reached_rx) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
                let _ = reached_tx.send(());
            }
        });
        (endpoint, server, reached_rx)
    }

    /// 打ち切りが**購読まで届く**こと: 状態は `Unreachable`、購読は理由付きで
    /// 停止、catalog は `null`（0 件ではない）。
    #[tokio::test]
    async fn a_hub_that_never_answers_stops_the_subscription_with_the_timeout_reason() {
        let (endpoint, silent, mut reached) = silent_hub().await;
        let (_settings, hub) = service_with_keyring(&endpoint, &["alpha"]).await;

        tokio::time::pause();
        let probe = hub.clone();
        let view =
            drive_until_the_hub_is_reached(async move { probe.status().await }, &mut reached)
                .await
                .expect("打ち切りはエラーにしない");

        assert_eq!(
            view.status.as_str(),
            "unreachable",
            "状態表示が実態と一致する"
        );
        assert!(view.tags.is_none(), "読めていない一覧を 0 件にしない");
        assert_eq!(
            view.subscription.state, "stopped",
            "接続できていないのに購読が live のまま残らない"
        );
        let reason = view.subscription.reason.expect("停止の理由を出す");
        assert!(
            reason.contains(&HUB_OPERATION_TIMEOUT.as_secs().to_string()),
            "『到達不能』に丸めず、打ち切った具体性を残す: {reason}"
        );

        silent.abort();
    }

    /// 打ち切りの上限と文言は**経路で変える**（#395 のレビュー P2）。
    ///
    /// * `adopt_manual_key` は Hub 側に副作用を持たない（ネットワークに出るのは
    ///   貼られたキーの検証だけで、保存先は keyring と設定というローカル 2 つ。
    ///   `previous_for` は保存済みの記録を読むだけ）。15 秒で切ってよく、
    ///   ここで「Hub 側にAPIキーが作成されている可能性」と出すのは**誤情報**。
    /// * `connect` は Hub にキーを発行させるので、打ち切ると本当に残り得る。
    ///   60 秒まで待ち、残留の可能性と探し方を伝える。
    #[tokio::test]
    async fn only_the_key_issuing_path_warns_about_a_key_left_on_the_hub() {
        const ORPHAN_WARNING: &str = "APIキーが作成されている可能性";

        let (endpoint, silent, mut reached) = silent_hub().await;
        let (_settings, hub) = service_with_keyring(&endpoint, &["alpha"]).await;

        tokio::time::pause();

        // 手動キーの採用: Hub 側には何も残らないので、孤児キーの案内は出さない。
        let adopting = hub.clone();
        let target = endpoint.clone();
        let adopted = drive_until_the_hub_is_reached(
            async move {
                adopting
                    .adopt_manual_key(&target, "bh_abcd1234_opaque-secret".to_owned())
                    .await
            },
            &mut reached,
        )
        .await
        .expect("打ち切りはエラーにしない");
        assert_eq!(adopted.status.as_str(), "unreachable");
        let reason = adopted.subscription.reason.expect("停止の理由を出す");
        assert!(
            reason.contains(&HUB_OPERATION_TIMEOUT.as_secs().to_string()),
            "読み取り側の上限で切る: {reason}"
        );
        assert!(
            !reason.contains(ORPHAN_WARNING),
            "Hub 側にキーを作らない経路で「残っているかも」と言わない: {reason}"
        );

        // キーの発行を伴う接続: こちらは残り得るので、探し方まで伝える。
        let connecting = hub.clone();
        let target = endpoint.clone();
        let connected = drive_until_the_hub_is_reached(
            async move { connecting.connect(&target).await },
            &mut reached,
        )
        .await
        .expect("打ち切りはエラーにしない");
        assert_eq!(connected.status.as_str(), "unreachable");
        let reason = connected.subscription.reason.expect("停止の理由を出す");
        assert!(
            reason.contains(ORPHAN_WARNING),
            "発行を伴う経路では残留の可能性を伝える: {reason}"
        );
        assert!(
            reason.contains(&HUB_MUTATING_TIMEOUT.as_secs().to_string()),
            "副作用側の上限で切る: {reason}"
        );
        assert!(
            reason.contains(&format!("{APP_ID}-{}-", hub.inner.installation_id)),
            "実際のキー名の接頭辞を出す（運用側が Hub の一覧で探せるように）: {reason}"
        );

        silent.abort();
    }

    /// 打ち切った**後に別の操作が進める**こと。これが直したかったもの:
    /// 以前は無応答 1 回で操作ロックが永久に握られ、`status`/`connect`/
    /// 見張りまで全部止まった（復旧はアプリ再起動のみ）。
    ///
    /// [`HubService::begin_operation`] と同じ形（操作ロックを持ったまま
    /// 外部を待つ）を、ネットワークを使わずに最小限で再現する。
    #[tokio::test(start_paused = true)]
    async fn the_operation_lock_is_released_after_a_timeout() {
        let operation = Arc::new(AsyncMutex::new(()));
        let holder = Arc::clone(&operation);
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel();
        let hung = tokio::spawn(async move {
            let _guard = holder.lock().await;
            acquired_tx.send(()).expect("receiver is alive");
            with_hub_timeout(std::future::pending::<Result<HubConnection, BootstrapError>>()).await
        });
        acquired_rx.await.expect("無応答の操作がロックを取った");

        // 上限の 4 倍を上限に待つ - 直す前はここで永久に待たされた。
        let next = tokio::time::timeout(HUB_OPERATION_TIMEOUT * 4, operation.lock()).await;
        assert!(next.is_ok(), "タイムアウトでガードが落ち、次の操作が進める");
        assert!(
            hung.await
                .expect("join")
                .expect("打ち切りはエラーにしない")
                .timed_out_flag(),
            "打ち切られた側は『打ち切った』と分かる形で返る"
        );
    }

    // --- #394 レビュー P1-2: 書けてから dirty を落とす ---------------------

    /// 書き込みが成功するまで変更を手放さない。以前は書く**前**に dirty を
    /// 落としていたため、`SettingsService::set` が失敗すると変更が二度と
    /// 書かれず、Hub 上の API キーが孤児になった。
    #[test]
    fn the_mirror_keeps_a_change_until_the_write_succeeds() {
        let mirror = SettingsMirror::default();
        assert!(mirror.pending().is_none(), "変更が無ければ何も書かない");

        mirror.save(&seed_record(&["a"])).unwrap();
        let (revision, change) = mirror.pending().expect("書き戻すべき変更がある");
        assert_eq!(change.expect("消去ではない").selected_tags, owned(&["a"]));
        // ここで書き込みが失敗したとする（= `mark_flushed` を呼ばない）。
        assert!(
            mirror.pending().is_some(),
            "失敗したら次の機会に書き直せること"
        );

        // 成功したときだけ落ちる。
        mirror.mark_flushed(revision);
        assert!(mirror.pending().is_none());
    }

    /// 書いている最中に写しがさらに変わったら、**古い版の成功で新しい変更を
    /// 消さない**（`hydrate` が上書きする前に書き直す機会を残す）。
    #[test]
    fn a_change_made_while_writing_is_not_dropped() {
        let mirror = SettingsMirror::default();
        mirror.save(&seed_record(&["a"])).unwrap();
        let (revision, _) = mirror.pending().expect("変更がある");

        mirror.save(&seed_record(&["b"])).unwrap();
        mirror.mark_flushed(revision);

        let (_, change) = mirror.pending().expect("新しい変更は残る");
        assert_eq!(change.expect("消去ではない").selected_tags, owned(&["b"]));
    }

    /// 消去（`clear`）も同じ規律で扱う（`Some(None)` = 空文字列の upsert）。
    #[test]
    fn clearing_the_mirror_is_a_pending_erase() {
        let mirror = SettingsMirror::default();
        mirror.save(&seed_record(&["a"])).unwrap();
        mirror.clear().unwrap();
        let (revision, change) = mirror.pending().expect("消去も書き戻す変更");
        assert!(change.is_none(), "`Some(None)` は消去");
        mirror.mark_flushed(revision);
        assert!(mirror.pending().is_none());
    }

    /// 設定 DB へ書けなくても、**購読の突き合わせには必ず到達する**
    /// （以前は `flush().await?` で早期 return し、購読が古いまま残った）。
    /// 失敗は「保存できなかった」として呼び出し元に返り、変更は写しに
    /// 残って次の機会に書き直せる。
    #[tokio::test]
    async fn a_failed_flush_still_reconciles_and_keeps_the_change() {
        let (pool, settings, hub) = service_with_pool().await;
        settings
            .set(
                KEY_HUB_RECORD,
                &serde_json::to_string(&seed_record(&["a"])).unwrap(),
            )
            .await
            .unwrap();
        hub.hydrate().await.unwrap();
        // 写しだけを変える（= flush が書くべき変更がある状態）。
        hub.inner.mirror.save(&seed_record(&["b"])).unwrap();
        // 以後、設定 DB への書き込みは必ず失敗する。
        pool.close().await;

        let err = hub
            .resume_locked()
            .await
            .expect_err("保存の失敗は呼び出し元に返る");
        assert!(
            matches!(err, BantoError::Storage(_)),
            "接続の失敗ではなく保存の失敗として返る: {err}"
        );
        assert!(
            err.to_string().contains("保存できませんでした"),
            "文言が接続の失敗と混ざらない: {err}"
        );

        // 突き合わせには到達している（理由付きで止まっている）。
        let view = hub.subscription().await;
        assert_eq!(view.state, "stopped");
        assert_eq!(
            view.reason.as_deref(),
            Some(REASON_NO_KEY),
            "購読は突き合わせ済みの理由を持つ"
        );
        // 変更は失われていない。
        let (_, change) = hub.inner.mirror.pending().expect("次の機会に書き直せる");
        assert_eq!(change.expect("消去ではない").selected_tags, owned(&["b"]));
    }

    // --- #395 レビュー A: dirty な写しを hydrate で潰さない -----------------

    /// 設定 DB への**書き込みだけ**を失敗させる（読み取りは通る）。
    ///
    /// プールを閉じる方法だと復旧できないので、「次の機会に書き直す」という
    /// P1-2 の本題を確かめられない。`INSERT`/`UPDATE` の両方を塞ぐのは、
    /// `SettingsService::set` が upsert（`ON CONFLICT DO UPDATE`）だから。
    async fn block_settings_writes(pool: &sqlx::SqlitePool) {
        for sql in [
            "CREATE TRIGGER settings_block_insert BEFORE INSERT ON settings \
             BEGIN SELECT RAISE(ABORT, 'simulated settings write failure'); END",
            "CREATE TRIGGER settings_block_update BEFORE UPDATE ON settings \
             BEGIN SELECT RAISE(ABORT, 'simulated settings write failure'); END",
        ] {
            sqlx::query(sql)
                .execute(pool)
                .await
                .expect("create trigger");
        }
    }

    async fn unblock_settings_writes(pool: &sqlx::SqlitePool) {
        for sql in [
            "DROP TRIGGER settings_block_insert",
            "DROP TRIGGER settings_block_update",
        ] {
            sqlx::query(sql).execute(pool).await.expect("drop trigger");
        }
    }

    /// 書き込みが失敗している状態の写しと DB を用意する（3 つのテストの共通
    /// 足場）。DB には `["a"]`、写しには未書き込みの `["b"]` が残る。
    async fn service_with_a_failed_write() -> (sqlx::SqlitePool, SettingsService, HubService) {
        let (pool, settings, hub) = service_with_pool().await;
        settings
            .set(
                KEY_HUB_RECORD,
                &serde_json::to_string(&seed_record(&["a"])).unwrap(),
            )
            .await
            .unwrap();
        hub.hydrate().await.unwrap();
        hub.inner.mirror.save(&seed_record(&["b"])).unwrap();

        block_settings_writes(&pool).await;
        let err = hub
            .resume_locked()
            .await
            .expect_err("書き込みを塞いでいるので保存は失敗する");
        assert!(matches!(err, BantoError::Storage(_)), "{err}");
        assert!(
            hub.inner.mirror.pending().is_some(),
            "失敗した変更は写しに残る"
        );
        (pool, settings, hub)
    }

    async fn stored_record(settings: &SettingsService) -> String {
        settings
            .get(KEY_HUB_RECORD)
            .await
            .unwrap()
            .expect("レコードの行がある")
    }

    /// 直したかった本丸: `flush()` が失敗したあと、**次の操作**が
    /// `hydrate()` で写しを古い DB 値に戻してしまうと、変更は二度と書かれない
    /// （発行済みキーの記録がメモリからも消える）。DB が復旧したら、次の操作の
    /// 入口で**実際に DB へ書かれる**ところまでを通しで固定する。
    #[tokio::test]
    async fn a_pending_change_is_written_by_the_next_operation_once_the_db_recovers() {
        let (pool, settings, hub) = service_with_a_failed_write().await;
        assert!(
            !stored_record(&settings).await.contains("\"b\""),
            "まだ DB には届いていない"
        );

        unblock_settings_writes(&pool).await;
        // `status()` は `begin_operation()` を通る = 明示操作の入口。
        hub.status().await.expect("読み取りだけの操作は成功する");

        assert!(
            hub.inner.mirror.pending().is_none(),
            "書き切れたので未書き込みは残らない"
        );
        let stored = stored_record(&settings).await;
        assert!(
            stored.contains("\"b\""),
            "写しの変更が DB に届いている: {stored}"
        );
    }

    /// 見張りの経路も同じ扱い。30 秒ごとに回るので、素通しだと**未書き込みを
    /// 最初に潰すのはたいていこちら**になる。逆に言えば、画面を触らなくても
    /// 書き戻しが再試行される。
    #[tokio::test]
    async fn the_supervisor_retries_a_pending_write_instead_of_dropping_it() {
        let (pool, settings, hub) = service_with_a_failed_write().await;

        unblock_settings_writes(&pool).await;
        hub.supervise_once().await;

        assert!(hub.inner.mirror.pending().is_none());
        let stored = stored_record(&settings).await;
        assert!(
            stored.contains("\"b\""),
            "見張りが未書き込みを書き戻す: {stored}"
        );
    }

    #[tokio::test]
    async fn installation_id_is_generated_once_and_reused() {
        let (settings, _hub) = service().await;
        let first = settings
            .get(KEY_HUB_INSTALLATION_ID)
            .await
            .unwrap()
            .expect("installation id must be persisted");
        assert_eq!(first.len(), 36, "canonical UUID form");
        assert_eq!(&first[14..15], "4", "version 4");

        let again = HubService::new(
            settings.clone(),
            Arc::new(UnavailableKeyStore),
            HubTlsPolicy::plain_loopback_http_for_dev(),
        )
        .await
        .unwrap();
        drop(again);
        assert_eq!(
            settings.get(KEY_HUB_INSTALLATION_ID).await.unwrap(),
            Some(first)
        );
    }

    #[tokio::test]
    async fn generated_ids_differ() {
        assert_ne!(generate_installation_id(), generate_installation_id());
    }

    #[tokio::test]
    async fn status_is_not_configured_before_any_connect() {
        let (settings, hub) = service().await;
        let view = hub.status().await.unwrap();
        assert_eq!(view.status, HubStatus::NotConfigured);
        assert!(view.endpoint.is_none());
        assert!(view.tags.is_none(), "an unread catalog is null, not empty");
        assert_eq!(settings.get(KEY_HUB_RECORD).await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_leaves_the_app_unconfigured() {
        // Bind then drop so the port is well-formed but closed.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);

        let (settings, hub) = service().await;
        let view = hub.connect(&endpoint).await.unwrap();
        assert_eq!(view.status.as_str(), "unreachable");
        assert!(view.tags.is_none());
        assert_eq!(
            settings.get(KEY_HUB_RECORD).await.unwrap(),
            None,
            "a failed connect must not persist a record"
        );
    }

    #[tokio::test]
    async fn an_invalid_endpoint_is_a_field_validation_error() {
        let (_settings, hub) = service().await;
        match hub.connect("https://example.test").await {
            Err(BantoError::Validation { field_errors }) => {
                assert_eq!(field_errors[0].field, "endpoint");
            }
            other => panic!("expected a validation error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_record_round_trips_through_the_settings_kv_without_a_key() {
        let (settings, hub) = service().await;
        // Seed a record the way a successful connect would have.
        let record = HubRecord {
            endpoint: "http://127.0.0.1:3100".to_owned(),
            installation_id: "inst".to_owned(),
            key_id: Some(3),
            key_name: Some("chronogazer-inst-1000".to_owned()),
            keyring_account: "hub:127.0.0.1:3100:inst".to_owned(),
            selected_tags: vec!["line1.fast.temp01".to_owned()],
        };
        settings
            .set(KEY_HUB_RECORD, &serde_json::to_string(&record).unwrap())
            .await
            .unwrap();

        // #383 段階3 P4: 移行前の選択は読めて（ダイアログの事前チェック用）、
        // 消すと記録の他の項目は保ったまま空になる。
        let catalog = hub.catalog_for_registration().await.unwrap();
        assert_eq!(
            catalog.legacy_selection,
            vec!["line1.fast.temp01".to_owned()]
        );
        assert!(hub.clear_legacy_selection().await.unwrap(), "消した");
        assert!(
            !hub.clear_legacy_selection().await.unwrap(),
            "2 回目は消すものが無い"
        );

        let stored = settings.get(KEY_HUB_RECORD).await.unwrap().unwrap();
        assert!(
            !stored.contains("\"key\""),
            "no plaintext key may be stored: {stored}"
        );
        let read_back: HubRecord = serde_json::from_str(&stored).unwrap();
        assert!(read_back.selected_tags.is_empty());
        assert_eq!(read_back.key_id, Some(3));
        assert_eq!(read_back.endpoint, "http://127.0.0.1:3100");
        assert!(hub
            .catalog_for_registration()
            .await
            .unwrap()
            .legacy_selection
            .is_empty());
    }

    /// #383 段階3 P4（監査の追補）: 登録の後の移行前の選択の消去は**予約するだけで
    /// 待たない**。操作ロックを握られていても（`connect` が最大 60 秒握る）すぐ戻り、
    /// 予約の間は catalog が移行前の選択を空で返す（事前チェックが出直さない）。
    /// ロックが空くと裏で消える。
    ///
    /// 反証: 予約を `clear_legacy_selection().await` に戻すと、ロックを握ったままの
    /// 呼び出しが戻らず（この関数は同期なので書けない - 戻したら REST の
    /// `tags_from_hub_does_not_wait_for_the_legacy_clear` が時間切れで落ちる）。
    /// 予約の旗を catalog で見なくすると、下の「消える前の catalog」で落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_scheduled_legacy_clear_returns_at_once_and_clears_after_the_lock() {
        let (settings, hub) = service().await;
        settings
            .set(
                KEY_HUB_RECORD,
                &serde_json::to_string(&seed_record(&["a"])).unwrap(),
            )
            .await
            .unwrap();
        hub.hydrate().await.unwrap();

        let held = hub.hold_operation_lock_for_test().await;
        assert!(hub.schedule_legacy_selection_clear(), "消すべき選択がある");
        // 2 回目の予約も待たずに戻る（タスクは単発で、旗を立てるだけ）。
        hub.schedule_legacy_selection_clear();
        assert!(hub.legacy_clear_pending_for_test());
        tokio::time::sleep(Duration::from_millis(50)).await;
        let still: HubRecord =
            serde_json::from_str(&settings.get(KEY_HUB_RECORD).await.unwrap().unwrap()).unwrap();
        assert_eq!(
            still.selected_tags,
            owned(&["a"]),
            "ロックを握られている間は消えない"
        );
        drop(held);

        // 消える前でも catalog は空で返す（予約の旗）- ここで操作ロックを取りに行く
        // ので、消去のタスクと順番に進む。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let stored: HubRecord =
                serde_json::from_str(&settings.get(KEY_HUB_RECORD).await.unwrap().unwrap())
                    .unwrap();
            if stored.selected_tags.is_empty() && !hub.legacy_clear_pending_for_test() {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "ロックが空いたら裏で消える"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(hub
            .catalog_for_registration()
            .await
            .unwrap()
            .legacy_selection
            .is_empty());
    }

    /// 予約の旗が立っている間（消去がまだ操作ロックを待っている）は、設定に選択が
    /// 残っていても catalog は移行前の選択を空で返す。
    #[tokio::test]
    async fn a_pending_legacy_clear_hides_the_selection_from_the_catalog() {
        let (settings, hub) = service().await;
        settings
            .set(
                KEY_HUB_RECORD,
                &serde_json::to_string(&seed_record(&["a"])).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            hub.catalog_for_registration()
                .await
                .unwrap()
                .legacy_selection,
            owned(&["a"])
        );
        hub.inner.legacy_clear_pending.store(true, Ordering::SeqCst);
        assert!(hub
            .catalog_for_registration()
            .await
            .unwrap()
            .legacy_selection
            .is_empty());
    }

    /// #383 段階3 P4: 未設定（記録が無い）なら消すものも無い（エラーにしない）。
    #[tokio::test]
    async fn clearing_the_legacy_selection_without_a_record_is_a_no_op() {
        let (_settings, hub) = service().await;
        assert!(!hub.clear_legacy_selection().await.unwrap());
    }

    #[tokio::test]
    async fn a_cleared_selection_is_saved_and_disconnect_clears_the_record() {
        let (settings, hub) = service().await;
        let record = HubRecord {
            endpoint: "http://127.0.0.1:3100".to_owned(),
            installation_id: "inst".to_owned(),
            key_id: Some(3),
            key_name: None,
            keyring_account: "hub:127.0.0.1:3100:inst".to_owned(),
            selected_tags: vec!["line1.fast.temp01".to_owned()],
        };
        settings
            .set(KEY_HUB_RECORD, &serde_json::to_string(&record).unwrap())
            .await
            .unwrap();

        hub.clear_legacy_selection().await.unwrap();
        let stored: HubRecord =
            serde_json::from_str(&settings.get(KEY_HUB_RECORD).await.unwrap().unwrap()).unwrap();
        assert!(stored.selected_tags.is_empty());

        let view = hub.disconnect().await.unwrap();
        assert_eq!(view.status, HubStatus::NotConfigured);
        assert_eq!(
            settings.get(KEY_HUB_RECORD).await.unwrap().as_deref(),
            Some(""),
            "clearing is an empty upsert (SettingsService has no delete)"
        );
        assert_eq!(hub.status().await.unwrap().status, HubStatus::NotConfigured);
    }

    #[tokio::test]
    async fn a_corrupt_record_reads_as_unconfigured_instead_of_failing() {
        let (settings, hub) = service().await;
        settings.set(KEY_HUB_RECORD, "{not json").await.unwrap();
        assert_eq!(hub.status().await.unwrap().status, HubStatus::NotConfigured);
    }

    // --- #383 段階1: 購読 ---------------------------------------------------

    fn catalog_tag(name: &str, ids: StableTagId) -> CatalogTag {
        CatalogTag {
            external_name: name.to_owned(),
            tag_key: format!("tag:{name}"),
            ids,
            connection: "line1".into(),
            group: "fast".into(),
            name: name.into(),
            address: "D100".into(),
            data_type: "f64".into(),
            unit: None,
            decimals: 0,
            period_ms: 100,
            enabled: true,
            writable: false,
            tag_kind: "plc".into(),
            expression: None,
            retain: false,
            simulation: false,
            configured_simulation: false,
            effective_simulation: false,
            value_source: banto_tagclient::ValueSource::Real,
        }
    }

    fn catalog(names: &[&str]) -> CatalogSnapshot {
        CatalogSnapshot {
            revision: 1,
            run_id: Some(1),
            collection_mode: banto_tagclient::CollectionMode::Configured,
            tags: names
                .iter()
                .enumerate()
                .map(|(index, name)| catalog_tag(name, StableTagId::new(1, 1, index as i64 + 1)))
                .collect(),
        }
    }

    fn owned(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// #1179 PR6b: 画面のタグ選択のツリーが使う、Hub 側の接続先名・収集グループ名を
    /// `HubTagView` が運ぶ（camelCase の `connection` / `group`）。
    #[test]
    fn hub_tag_view_carries_connection_and_group() {
        let snapshot = catalog(&["a"]);
        let view = HubTagView::from(&snapshot.tags[0]);
        assert_eq!(view.connection, "line1");
        assert_eq!(view.group, "fast");
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["connection"], "line1");
        assert_eq!(json["group"], "fast");
    }

    #[test]
    fn plan_bindings_passes_every_distinct_supported_name_to_the_sdk() {
        let plan = plan_bindings(&owned(&[
            "a", "a", "missing", "bad,name", "   ", "bad,name",
        ]));
        assert_eq!(
            plan.requests,
            [
                BindingRequest {
                    binding_key: "a".into(),
                    external_name: "a".into(),
                },
                BindingRequest {
                    binding_key: "missing".into(),
                    external_name: "missing".into(),
                },
            ],
        );
        assert_eq!(plan.unsupported, owned(&["bad,name", "   "]));
    }

    #[test]
    fn fingerprint_ignores_request_order() {
        let one = plan_bindings(&owned(&["b", "a"]));
        let other = plan_bindings(&owned(&["a", "b"]));
        assert_eq!(
            fingerprint_tags(&one.requests),
            fingerprint_tags(&other.requests)
        );
    }

    fn healthy(state: TagClientConnectionState) -> Option<GenerationHealth> {
        Some(GenerationHealth {
            state,
            last_error: None,
        })
    }

    /// 失敗を経験している世代。分類まで問わない場面では transport（待てば
    /// 直る側）を使う。
    fn failed(state: TagClientConnectionState) -> Option<GenerationHealth> {
        failing(state, TagErrorKind::Transport)
    }

    fn failing(state: TagClientConnectionState, kind: TagErrorKind) -> Option<GenerationHealth> {
        Some(GenerationHealth {
            state,
            last_error: Some(kind),
        })
    }

    /// 同一性が一致していても張り直すべき場合（資格情報の変更と終端状態）。
    #[test]
    fn a_matching_fingerprint_is_still_restarted_for_new_credentials_or_a_terminal_state() {
        use TagClientConnectionState as State;

        // 資格情報が変わったかもしれない経路は常に張り直す。
        for health in [None, healthy(State::Live), healthy(State::Reconnecting)] {
            assert!(must_restart_despite_same_fingerprint(
                Trigger::CredentialsChanged,
                health
            ));
        }
        // 終端した世代は、観測のための突き合わせでも張り直す。これが無いと
        // 見張りが再試行しても同一性一致で no-op になり、止まった世代が
        // 居座り続ける。
        assert!(must_restart_despite_same_fingerprint(
            Trigger::Observe,
            healthy(State::Unauthorized)
        ));
        assert!(
            must_restart_despite_same_fingerprint(Trigger::Observe, failed(State::Stopped)),
            "エラーで終了した世代は残っていても張り直す"
        );
        assert!(
            must_restart_despite_same_fingerprint(
                Trigger::Observe,
                failing(State::Reconnecting, TagErrorKind::RevisionMismatch)
            ),
            "メタデータ不一致はタグ集合が変わらないので、張り直さないと抜けられない"
        );
        // それ以外は据え置き - `status()` のたびに WS を張り直さない。
        // **起動直後の `Stopped`（`last_error` 無し）を含む**: ここを終端
        // 扱いにすると、張った直後に `status()` が走っただけで張り直す。
        for health in [
            None,
            healthy(State::Stopped),
            healthy(State::Live),
            healthy(State::Connecting),
            healthy(State::Handshaking),
            healthy(State::Rebinding),
            healthy(State::Unbound),
            healthy(State::Reconnecting),
        ] {
            assert!(!must_restart_despite_same_fingerprint(
                Trigger::Observe,
                health
            ));
        }
    }

    /// **世代があるかぎり「起こすなら必ず張り直す」**（#388 レビュー対応）。
    ///
    /// 片方だけ真だと、見張りが catalog を取り直しても同一性一致の早期 return
    /// に落ちて何もせず、壊れたワーカーが残る。この形のバグは #385 で
    /// `Rebinding`、#383 実機で `Reconnecting`（binding 系）、#388 で
    /// `Reconnecting`（メタデータ不一致）と 3 回出た。1 つの述語
    /// （`needs_rebuild`）を両方から使い、それを表で固定することで、
    /// **構造的に入らないようにする**。
    ///
    /// 世代が無いときだけは張り直しの話にならない（張るものが無く、
    /// `reconcile_with` が新しく張る）ので、この不変条件の対象外。
    #[test]
    fn waking_the_supervisor_always_implies_actually_restarting() {
        use TagClientConnectionState as State;

        for state in [
            State::Stopped,
            State::Connecting,
            State::Handshaking,
            State::Live,
            State::Rebinding,
            State::Unbound,
            State::Reconnecting,
            State::Unauthorized,
        ] {
            let mut cases = vec![healthy(state)];
            for kind in [
                TagErrorKind::Transport,
                TagErrorKind::ProtocolError,
                TagErrorKind::CatalogUnavailable,
                TagErrorKind::BindingUnresolved,
                TagErrorKind::RevisionMismatch,
                TagErrorKind::RuntimeMetadataMismatch,
                TagErrorKind::Unauthorized,
                TagErrorKind::InvalidTagSelection,
            ] {
                cases.push(failing(state, kind));
            }
            for health in cases {
                assert_eq!(
                    needs_retry(health, None),
                    must_restart_despite_same_fingerprint(Trigger::Observe, health),
                    "{state} ({health:?}): 起こすなら張り直す、が崩れている"
                );
                assert_eq!(
                    retry_pace(health, None, None) != RetryPace::Idle,
                    needs_retry(health, None),
                    "{state} ({health:?}): 1008 以外の分類で頻度の判断が従来とずれた"
                );
            }
            // #446: close 1008 の分類。**起こすなら張り直す**（片向き）は保つ。
            // 逆向き（張り直す側なのに起こさない）は、失効・期限切れ・存在
            // しないキーで意図して作っている。
            for kind in CREDENTIAL_REJECTIONS {
                let health = failing(state, kind);
                if retry_pace(health, None, None) != RetryPace::Idle {
                    assert!(
                        must_restart_despite_same_fingerprint(Trigger::Observe, health),
                        "{state} ({health:?}): 起こしたのに張り直さない"
                    );
                }
            }
        }
    }

    /// `banto-tagclient` の close 1008 の分類（#446）。
    const CREDENTIAL_REJECTIONS: [TagErrorKind; 5] = [
        TagErrorKind::KeyRevoked,
        TagErrorKind::KeyExpired,
        TagErrorKind::KeyTripped,
        TagErrorKind::KeyNotFound,
        TagErrorKind::CredentialRejected,
    ];

    /// **`Unauthorized` を状態名だけで決めない**（checklist §5、#446）。
    /// 同じ `Unauthorized` でも、401/403（理由無し）は従来どおり毎周期、
    /// close 1008 は理由ごと: トリップと未知の理由はゆっくり、失効・期限切れ・
    /// 存在しないは再試行しない（キーの入れ直しを待つ）。世代が無くても、
    /// 覚えている理由で同じ判断をする。
    #[test]
    fn the_supervisor_paces_retries_by_the_close_reason() {
        use TagClientConnectionState as State;

        // (分類, 期待する頻度)
        let table = [
            (TagErrorKind::KeyTripped, RetryPace::Slowly),
            (TagErrorKind::CredentialRejected, RetryPace::Slowly),
            (TagErrorKind::KeyRevoked, RetryPace::Idle),
            (TagErrorKind::KeyExpired, RetryPace::Idle),
            (TagErrorKind::KeyNotFound, RetryPace::Idle),
        ];
        assert_eq!(table.len(), CREDENTIAL_REJECTIONS.len());
        for (kind, pace) in table {
            // 世代が 1008 で止まっている。
            assert_eq!(
                retry_pace(failing(State::Unauthorized, kind), None, None),
                pace,
                "{}",
                kind.as_str()
            );
            // 世代を止めた後（`status()` が 401/403 で止めた等）。理由の文言
            // が何であっても、覚えている分類が勝つ。
            for reason in [
                None,
                Some(REASON_KEY_REJECTED),
                Some(REASON_NOT_CONNECTED),
                Some(REASON_NO_KEY),
            ] {
                assert_eq!(
                    retry_pace(None, reason, Some(kind)),
                    pace,
                    "{} / {reason:?}",
                    kind.as_str()
                );
            }
            // 新しい世代が進行中・受信中なら、古い記憶で割り込まない。
            for state in [State::Connecting, State::Handshaking, State::Live] {
                assert_eq!(
                    retry_pace(healthy(state), None, Some(kind)),
                    RetryPace::Idle,
                    "{state} / {}",
                    kind.as_str()
                );
            }
        }
        // 401/403（理由無し）の `Unauthorized` は従来どおり毎周期。
        assert_eq!(
            retry_pace(
                failing(State::Unauthorized, TagErrorKind::Unauthorized),
                None,
                None
            ),
            RetryPace::EveryTick
        );
        // 覚えている理由が無ければ従来の判断。
        assert_eq!(
            retry_pace(None, Some(REASON_KEY_REJECTED), None),
            RetryPace::EveryTick
        );
        assert_eq!(
            retry_pace(None, Some(REASON_NO_TAGS), None),
            RetryPace::Idle
        );
        // 落ち着いた停止（タグ未選択・全部購読不可）は、覚えている理由が
        // 何であれ撃たない（張る要求が無いので、撃っても変わらない）。
        for kind in CREDENTIAL_REJECTIONS {
            for reason in [REASON_NO_TAGS, REASON_ALL_UNSUPPORTED] {
                assert_eq!(
                    retry_pace(None, Some(reason), Some(kind)),
                    RetryPace::Idle,
                    "{} / {reason}",
                    kind.as_str()
                );
            }
        }
    }

    /// #446: REST の答えと覚えている 1008 の理由を食い違わせない（表）。
    /// トリップ（キーを捨てるな）と失効など（新しいキーを）が同時に残らない。
    #[test]
    fn the_rest_answer_corrects_the_remembered_close_reason() {
        use TagErrorKind as K;

        let not_connected = [
            HubStatus::NotConfigured,
            HubStatus::NeedsPairing,
            HubStatus::Unreachable {
                cause: banto_hub_bootstrap::UnreachableCause::Transport,
            },
        ];
        let remembered: Vec<Option<TagErrorKind>> = std::iter::once(None)
            .chain(CREDENTIAL_REJECTIONS.into_iter().map(Some))
            .collect();
        for memory in remembered {
            // トリップの答えは常にトリップ。
            assert_eq!(
                credential_rejection_after_status(memory, &HubStatus::KeyTripped),
                Some(K::KeyTripped),
                "{memory:?}"
            );
            // 401: トリップの記憶だけ捨てる。
            let expected = if memory == Some(K::KeyTripped) {
                None
            } else {
                memory
            };
            assert_eq!(
                credential_rejection_after_status(memory, &HubStatus::AuthFailed),
                expected,
                "{memory:?}"
            );
            // トリップ以外の 403: キーは認証できているので、失効などと
            // トリップの記憶は捨てる。理由不明だけ残す。
            let expected = if memory == Some(K::CredentialRejected) {
                memory
            } else {
                None
            };
            assert_eq!(
                credential_rejection_after_status(memory, &HubStatus::Forbidden),
                expected,
                "{memory:?}"
            );
            // catalog を読めた: このキーは今は使えている。
            assert_eq!(
                credential_rejection_after_status(memory, &HubStatus::Connected { tag_count: 1 }),
                None,
                "{memory:?}"
            );
            for status in &not_connected {
                assert_eq!(
                    credential_rejection_after_status(memory, status),
                    memory,
                    "{status:?} / {memory:?}"
                );
            }
        }
    }

    /// 同じ接続先に対する、別々の 2 本のキーの識別子（テスト用）。
    fn two_credentials() -> (CredentialIdentity, CredentialIdentity) {
        use banto_hub_bootstrap::state::memory::{MemoryKeyStore, MemoryState};

        let keys = Arc::new(MemoryKeyStore::new());
        let record = keyring_record("http://127.0.0.1:1", &[]);
        let state = Arc::new(MemoryState::seeded(record));
        let bootstrapper = Bootstrapper::new(
            "chronogazer",
            "inst",
            Arc::clone(&keys) as Arc<dyn KeyStore>,
            state,
        );
        keys.set(KEYRING_ACCOUNT, "bh_k1_opaque").unwrap();
        let first = bootstrapper.stored_credential().unwrap().unwrap();
        keys.set(KEYRING_ACCOUNT, "bh_k2_opaque").unwrap();
        let second = bootstrapper.stored_credential().unwrap().unwrap();
        assert_ne!(first, second);
        (first, second)
    }

    fn remembered(
        kind: TagErrorKind,
        credential: CredentialIdentity,
    ) -> Option<RememberedRejection> {
        Some(RememberedRejection {
            kind,
            credential: Some(credential),
        })
    }

    /// #449 レビュー: **別のキー・別の時点についての判定を、今保存している
    /// キーの記憶に混ぜない**（表）。
    #[test]
    fn verdicts_about_another_key_never_touch_the_remembered_reason() {
        use TagErrorKind as K;

        let (k1, k2) = two_credentials();
        let revoked = remembered(K::KeyRevoked, k1);

        // P2-3: 採用しなかった候補 K2 の判定（トリップ・通常の 403・401・
        // 接続できた）は、保存中の K1 の理由を変えない。
        for status in [
            HubStatus::KeyTripped,
            HubStatus::Forbidden,
            HubStatus::AuthFailed,
            HubStatus::Connected { tag_count: 1 },
        ] {
            assert_eq!(
                settle_credential_rejection(revoked, Some((&status, k2)), Some(k1)),
                revoked,
                "{status:?}"
            );
        }
        // P2-1: 保存中の資格情報が K2 に入れ替わったら、最後の検証の成否に
        // 関わらず K1 の理由は捨てる。
        for verdict in [
            None,
            Some((
                &HubStatus::Unreachable {
                    cause: banto_hub_bootstrap::UnreachableCause::ServerError,
                },
                k2,
            )),
        ] {
            assert_eq!(
                settle_credential_rejection(revoked, verdict, Some(k2)),
                None,
                "{verdict:?}"
            );
        }
        // 切断などで何も保存されていない。
        assert_eq!(settle_credential_rejection(revoked, None, None), None);
        // 保存中の K1 についての判定なら、表（`credential_rejection_after_status`）
        // どおりに直す。
        assert_eq!(
            settle_credential_rejection(revoked, Some((&HubStatus::KeyTripped, k1)), Some(k1)),
            remembered(K::KeyTripped, k1)
        );
        assert_eq!(
            settle_credential_rejection(revoked, Some((&HubStatus::AuthFailed, k1)), Some(k1)),
            revoked
        );
        assert_eq!(
            settle_credential_rejection(revoked, Some((&HubStatus::Forbidden, k1)), Some(k1)),
            None
        );
        // 判定が無ければ、保存中のキーの理由はそのまま。
        assert_eq!(
            settle_credential_rejection(revoked, None, Some(k1)),
            revoked
        );
        // 保存中のキーのトリップは、記憶が無くても覚える。
        assert_eq!(
            settle_credential_rejection(None, Some((&HubStatus::KeyTripped, k2)), Some(k2)),
            remembered(K::KeyTripped, k2)
        );
    }

    /// 「ゆっくり」は [`SLOW_RETRY_EVERY_TICKS`] 周期に 1 回。ほかの頻度に
    /// 変わったら数え直す。
    #[test]
    fn slow_retries_take_one_tick_in_every_few() {
        let mut waited = 0;
        for round in 0..3 {
            for _ in 1..SLOW_RETRY_EVERY_TICKS {
                assert!(!takes_this_tick(RetryPace::Slowly, &mut waited), "{round}");
            }
            assert!(takes_this_tick(RetryPace::Slowly, &mut waited), "{round}");
        }
        assert!(!takes_this_tick(RetryPace::Slowly, &mut waited));
        assert!(takes_this_tick(RetryPace::EveryTick, &mut waited));
        assert_eq!(waited, 0, "毎周期に変わったら数え直す");
        assert!(!takes_this_tick(RetryPace::Slowly, &mut waited));
        assert!(!takes_this_tick(RetryPace::Idle, &mut waited));
        assert_eq!(waited, 0, "放置に変わったら数え直す");
        assert!(!takes_this_tick(RetryPace::Idle, &mut waited));
        assert!(takes_this_tick(RetryPace::EveryTick, &mut waited));
    }

    /// 覚えている close 1008 の理由の進め方（#446）。理由には、その世代を
    /// 張ったキーを添える。
    #[test]
    fn the_remembered_close_reason_is_kept_until_the_key_works_again() {
        use TagClientConnectionState as State;

        let (k1, k2) = two_credentials();
        for kind in CREDENTIAL_REJECTIONS {
            // 1008 で止まったら、その世代のキーについての理由として覚える
            // （前の理由は上書き）。
            assert_eq!(
                advance_credential_rejection(None, State::Unauthorized, Some(kind), Some(k1)),
                remembered(kind, k1)
            );
            assert_eq!(
                advance_credential_rejection(
                    remembered(TagErrorKind::KeyTripped, k1),
                    State::Unauthorized,
                    Some(kind),
                    Some(k2)
                ),
                remembered(kind, k2)
            );
            // 有効なキーで新しい世代が確立したら忘れる。
            for state in [State::Live, State::Unbound] {
                assert_eq!(
                    advance_credential_rejection(remembered(kind, k1), state, None, Some(k1)),
                    None
                );
            }
            // 進行中・通信系の再試行中・理由無しの 401/403 では、覚えたまま。
            for (state, last_error) in [
                (State::Stopped, None),
                (State::Connecting, None),
                (State::Handshaking, None),
                (State::Reconnecting, Some(TagErrorKind::Transport)),
                (State::Unauthorized, Some(TagErrorKind::Unauthorized)),
            ] {
                assert_eq!(
                    advance_credential_rejection(remembered(kind, k1), state, last_error, Some(k2)),
                    remembered(kind, k1),
                    "{state} / {last_error:?}"
                );
            }
        }
        // 1008 以外の分類は覚えない。
        assert_eq!(
            advance_credential_rejection(
                None,
                State::Unauthorized,
                Some(TagErrorKind::Unauthorized),
                Some(k1)
            ),
            None
        );
    }

    // --- #383 段階3 P3: 収集への供給 ------------------------------------------

    fn collect_entry(tag: &str, v: Option<f64>, q: ValueQuality, s: ValueSource) -> ValueEntry {
        ValueEntry {
            tag: tag.to_owned(),
            v,
            q,
            t: 1,
            value_source: s,
        }
    }

    /// Hub のラベルを収集の分類へ写す表（H4）。品質だけを写し、`value_source`
    /// （`simulation`・`derived_simulation`・未知を含む）は解釈しない
    /// （2026-10-11 オーナー決定）。未知の品質は丸めない。
    #[test]
    fn the_collect_snapshot_maps_hub_labels_without_rounding() {
        let values = ValuesSnapshot {
            revision: 1,
            t: 1,
            run_id: Some(1),
            collection_mode: banto_tagclient::CollectionMode::Configured,
            values: vec![
                collect_entry("real", Some(1.0), ValueQuality::Good, ValueSource::Real),
                collect_entry("calc", Some(2.0), ValueQuality::Good, ValueSource::Computed),
                collect_entry("mem", Some(3.0), ValueQuality::Good, ValueSource::Internal),
                collect_entry("db", Some(4.0), ValueQuality::Good, ValueSource::Db),
                collect_entry(
                    "sim",
                    Some(5.0),
                    ValueQuality::Good,
                    ValueSource::Simulation,
                ),
                collect_entry(
                    "dsim",
                    Some(6.0),
                    ValueQuality::Good,
                    ValueSource::DerivedSimulation,
                ),
                collect_entry(
                    "future",
                    Some(7.0),
                    ValueQuality::Good,
                    ValueSource::Unknown("future_source".to_owned()),
                ),
                collect_entry("stale", Some(8.0), ValueQuality::Stale, ValueSource::Real),
                collect_entry("bad", None, ValueQuality::Bad, ValueSource::Real),
                collect_entry(
                    "odd",
                    Some(9.0),
                    ValueQuality::Unknown("future_quality".to_owned()),
                    ValueSource::Real,
                ),
            ],
        };
        let snapshot = external_snapshot(TagClientConnectionState::Live, Some(&values));
        assert!(snapshot.is_live());
        let read = |tag: &str| *snapshot.reading(tag).expect("held");
        use ExternalQuality as Q;
        for (tag, value, quality) in [
            ("real", Some(1.0), Q::Good),
            ("calc", Some(2.0), Q::Good),
            ("mem", Some(3.0), Q::Good),
            ("db", Some(4.0), Q::Good),
            // 出所が simulation・derived_simulation・未知でも品質だけで扱う。
            ("sim", Some(5.0), Q::Good),
            ("dsim", Some(6.0), Q::Good),
            ("future", Some(7.0), Q::Good),
            ("stale", Some(8.0), Q::Stale),
            ("bad", None, Q::Bad),
            ("odd", Some(9.0), Q::Unknown),
        ] {
            assert_eq!(read(tag), ExternalReading { value, quality }, "{tag}");
        }
    }

    /// Live でなければ値を渡さない（保持している値があっても）。理由は
    /// 状態名だけで、接続先やキーを含めない。
    #[test]
    fn a_collect_snapshot_outside_live_carries_no_values() {
        let values = ValuesSnapshot {
            revision: 1,
            t: 1,
            run_id: Some(1),
            collection_mode: banto_tagclient::CollectionMode::Configured,
            values: vec![collect_entry(
                "real",
                Some(1.0),
                ValueQuality::Good,
                ValueSource::Real,
            )],
        };
        for state in [
            TagClientConnectionState::Stopped,
            TagClientConnectionState::Connecting,
            TagClientConnectionState::Handshaking,
            TagClientConnectionState::Rebinding,
            TagClientConnectionState::Reconnecting,
            TagClientConnectionState::Unauthorized,
        ] {
            let snapshot = external_snapshot(state, Some(&values));
            assert!(!snapshot.is_live(), "{state}");
            assert_eq!(snapshot.reading("real"), None, "{state}");
            assert_eq!(
                snapshot.link,
                banto_collect::ExternalLink::Down {
                    detail: Some(format!("Hubの購読が {state} の状態です")),
                }
            );
        }
        // Live でもスナップショットがまだ無ければ渡さない。
        assert!(!external_snapshot(TagClientConnectionState::Live, None).is_live());
    }

    /// 世代が無い間、収集の口は Down を返す。未設定の Hub に需要を出すと
    /// `NotConfigured` で、需要は残り（見張りが後で拾う）、停止で取り下がる。
    #[tokio::test]
    async fn the_collect_side_without_a_subscription_reads_down_and_tracks_the_demand() {
        let (_settings, hub) = service().await;
        let source = hub.collect_source();
        assert_eq!(
            source.snapshot("conn:1"),
            ExternalSnapshot::down(Some(DETAIL_NO_SUBSCRIPTION.to_owned()))
        );

        assert_eq!(
            hub.prepare_collect(owned(&["a.b.c"])).await,
            HubCollectReadiness::NotConfigured
        );
        {
            let slot = hub.inner.subscription.lock().await;
            assert_eq!(slot.collect_demand, owned(&["a.b.c"]));
            assert!(slot.demand_pending, "突き合わせるまで旗は残る");
        }
        // 突き合わせは世代を持てない分岐でも旗を降ろす（待っても直らない
        // 状態で見張りに Hub を叩かせ続けない）。
        hub.reconcile_with(&HubStatus::NotConfigured, Trigger::Observe)
            .await;
        assert!(!hub.inner.subscription.lock().await.demand_pending);

        hub.release_collect().await;
        let slot = hub.inner.subscription.lock().await;
        assert!(slot.collect_demand.is_empty());
        assert!(slot.demand_pending);
    }

    /// Hub から受けた 1 スナップショットを画面の形へ写す。**未知のラベルを
    /// 丸めない**のが要点: `banto-tagclient` は知らない品質・値の出所を
    /// `Unknown(raw)` として保つので、こちらもそのまま出す（知らない品質を
    /// `good` に、知らない出所を `real` に見せない）。
    #[test]
    fn value_views_copy_a_snapshot_without_rounding_unknown_labels() {
        use banto_tagclient::{ValueEntry, ValueQuality, ValueSource};

        let snapshot = ValuesSnapshot {
            revision: 3,
            t: 1_722_758_400_123,
            run_id: Some(7),
            collection_mode: banto_tagclient::CollectionMode::Configured,
            values: vec![
                ValueEntry {
                    tag: "line1.fast.temp01".to_owned(),
                    v: Some(25.4),
                    q: ValueQuality::Good,
                    t: 1_722_758_400_100,
                    value_source: ValueSource::Real,
                },
                ValueEntry {
                    tag: "line1.fast.empty".to_owned(),
                    v: None,
                    q: ValueQuality::Unknown("future_quality".to_owned()),
                    t: 1_722_758_400_110,
                    value_source: ValueSource::Unknown("future_source".to_owned()),
                },
            ],
        };

        let views = value_views(&snapshot);
        assert_eq!(views.len(), 2);

        assert_eq!(views[0].tag, "line1.fast.temp01");
        assert_eq!(views[0].v, Some(25.4));
        assert_eq!(views[0].q, "good");
        assert_eq!(views[0].t, 1_722_758_400_100);
        assert_eq!(views[0].value_source, "real");

        // 値が無いことは 0 ではない。
        assert_eq!(views[1].v, None);
        assert_eq!(
            views[1].q, "future_quality",
            "知らない品質を good に丸めない"
        );
        assert_eq!(
            views[1].value_source, "future_source",
            "知らない出所を real に丸めない"
        );

        // 画面へ出る JSON は camelCase（`valueSource`）。
        let json = serde_json::to_value(&views[1]).unwrap();
        assert_eq!(json["valueSource"], serde_json::json!("future_source"));
        assert_eq!(json["v"], serde_json::json!(null));
    }

    /// `banto-tagclient` は `Live` を離れると `current()` を捨てるので、
    /// そこから導くと**再接続・再バインドに入った瞬間に最終受信時刻が消える**。
    /// 観測できないこと（`None`）を「受けていない」と読み替えない。
    #[test]
    fn the_last_value_time_survives_leaving_live() {
        // Live で t=5 を観測 → 覚える。
        assert_eq!(advance_last_value_at(None, Some(5)), Some(5));
        // Live を離れた（`current()` が `None`）→ 消さない。
        assert_eq!(advance_last_value_at(Some(5), None), Some(5));
        // まだ一度も受けていなければ `None` のまま（0 に潰さない）。
        assert_eq!(advance_last_value_at(None, None), None);
        // 進むときは単調 - 巻き戻る `t` で過去に戻さない。
        assert_eq!(advance_last_value_at(Some(5), Some(9)), Some(9));
        assert_eq!(advance_last_value_at(Some(5), Some(3)), Some(5));
    }

    /// 「最後に値を受けた時刻」を残す条件と消す条件（#385 レビュー第10巡）。
    ///
    /// 一律で残すと**別の Hub・別のタグ集合の時刻**を出して嘘になり、一律で
    /// 消すと**いつまでデータが来ていたか**という記録計にとって一番効く診断が
    /// 失われる。「同じ購読が止まっているだけか」で分ける。
    #[test]
    fn the_last_value_time_is_kept_only_while_it_describes_the_same_subscription() {
        let hub_a = (
            "http://127.0.0.1:3100/api/v1/tags".to_owned(),
            owned(&["alpha", "beta"]),
        );
        let hub_b = (
            "http://127.0.0.1:3101/api/v1/tags".to_owned(),
            owned(&["alpha", "beta"]),
        );
        let fewer_tags = (hub_a.0.clone(), owned(&["alpha"]));

        // 同じ購読が止まっているだけ（`Unauthorized` / `Rebinding` / 終端 /
        // 再試行待ち）: 接続先も選択も変わらないので残す。
        assert!(keeps_last_value_at(Some(&hub_a), Some(&hub_a)));
        // 接続先が変わった / 選択タグが変わった: 別の購読なので消す。
        assert!(!keeps_last_value_at(Some(&hub_a), Some(&hub_b)));
        assert!(!keeps_last_value_at(Some(&hub_a), Some(&fewer_tags)));
        // 購読そのものが無くなった（切断・未設定）。
        assert!(!keeps_last_value_at(Some(&hub_a), None));
        // まだ何も覚えていない。
        assert!(!keeps_last_value_at(None, Some(&hub_a)));
        assert!(!keeps_last_value_at(None, None));
    }

    /// 同一性は**接続先と購読するタグ集合（登録済み ∪ 需要）だけ**で、
    /// catalog を読めていなくても計算できる（「同じ購読が止まっているだけか」は
    /// まさに読めない場面で判断したい）。並び順や重複では変わらない。
    /// #383 段階3 P4: 移行前の選択（`selected_tags`）は同一性に入らない。
    #[test]
    fn the_subscription_identity_ignores_order_and_duplicates() {
        let base = keyring_record("http://127.0.0.1:3100", &[]);
        let slash_with_legacy = keyring_record("http://127.0.0.1:3100/", &["legacy"]);
        assert_eq!(
            subscription_identity(Some(&base), &owned(&["beta", "alpha"]), &[]),
            subscription_identity(
                Some(&slash_with_legacy),
                &owned(&["alpha", "beta", "alpha"]),
                &[]
            ),
            "並び・重複・移行前の選択では変わらない"
        );
        assert_eq!(subscription_identity(None, &[], &[]), None);
        let registered = owned(&["alpha", "beta"]);
        // 需要が登録済みの外にはみ出せば別の購読。
        assert_ne!(
            subscription_identity(Some(&base), &registered, &[]),
            subscription_identity(Some(&base), &registered, &owned(&["gamma"]))
        );
        // 需要が登録済みの部分集合なら集合は変わらない（収集の開始・停止で
        // 張り直さない）。
        assert_eq!(
            subscription_identity(Some(&base), &registered, &owned(&["alpha"])),
            subscription_identity(Some(&base), &registered, &[]),
            "登録済みと同じ名前の需要は集合を変えない"
        );
    }

    /// #383 段階3 P4: 登録・需要の差し替えは、**購読する集合が変わったとき
    /// だけ** `demand_pending` を立てる（変わらない差し替えで Hub を叩かない）。
    #[test]
    fn the_pending_flag_rises_only_when_the_wanted_set_changes() {
        let mut slot = Subscription::default();
        assert!(slot.set_registered(owned(&["b", "a"])), "空 → 2 件");
        assert_eq!(slot.registered, owned(&["a", "b"]), "正規化して持つ");
        slot.demand_pending = false;
        assert!(
            !slot.set_registered(owned(&["a", "b", "a", " "])),
            "同じ集合"
        );
        assert!(!slot.demand_pending);
        // 需要が登録済みの中に収まる間は集合が変わらない。
        assert!(!slot.set_demand(owned(&["a"])));
        assert!(!slot.set_demand(Vec::new()));
        assert!(!slot.demand_pending);
        // はみ出す需要（レジストリの読み直しが遅れた場合など）は変える。
        assert!(slot.set_demand(owned(&["c"])));
        assert!(slot.demand_pending);
        slot.demand_pending = false;
        // 登録を消すと（需要に残る c 以外が）集合から抜ける。
        assert!(slot.set_registered(Vec::new()));
        assert_eq!(
            wanted_set(&slot.registered, &slot.collect_demand),
            owned(&["c"])
        );
    }

    /// #383 段階3 P4: 移行前の選択（`selected_tags`）だけでは購読しない
    /// （選択を購読から外した - 収集中に選択を変えるたびの張り直しを無くす
    /// ため）。購読するのは登録済みのタグ。
    ///
    /// 反証: `wanted_tags` に選択を戻すと、1 回目の突き合わせで世代が立って
    /// 落ちる。
    #[tokio::test]
    async fn a_legacy_selection_alone_is_not_subscribed() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &[]).await;
        hub.inner
            .mirror
            .reset(Some(keyring_record(&closed_endpoint(), &["a"])));
        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;
        assert!(
            generation_sequence(&hub).await.is_none(),
            "選択だけでは張らない"
        );
        let view = hub.subscription().await;
        assert_eq!(view.reason.as_deref(), Some(REASON_NO_TAGS));
        assert!(view.registered.is_empty());

        register_for_test(&hub, &["a"]).await;
        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;
        assert!(generation_sequence(&hub).await.is_some(), "登録したら張る");
        let view = hub.subscription().await;
        assert_eq!(view.registered, owned(&["a"]));
        assert_eq!(view.subscribed_count, 1);
    }

    /// #383 段階3 P4: 登録済みの集合はレジストリ（hub 接続の下のタグの外部名）
    /// から作り、変わったときだけ旗を立てる。レジストリの変更は
    /// `registry_changed` で反映される。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registered_tags_follow_the_registry() {
        use banto_tags::{CollectionGroupService, PlcConnectionService, TagService};
        let pool = init_db_memory().await.expect("init_db_memory");
        let settings = SettingsService::new(crate::db::Db::Sqlite(pool.clone()));
        let hub = HubService::new(
            settings,
            Arc::new(UnavailableKeyStore),
            HubTlsPolicy::plain_loopback_http_for_dev(),
        )
        .await
        .expect("HubService::new");
        assert!(
            !hub.refresh_registered().await,
            "レジストリ未接続なら何もしない"
        );
        hub.attach_registry(pool.clone());
        assert!(!hub.refresh_registered().await, "登録 0 件のまま");

        let (connections, groups, tags) = (
            PlcConnectionService::with_registry(pool.clone(), crate::test_support::drivers())
                .accept_hub_connections(),
            CollectionGroupService::with_registry(pool.clone(), crate::test_support::drivers())
                .accept_hub_connections(),
            TagService::with_registry(pool.clone(), crate::test_support::drivers())
                .accept_hub_connections(),
        );
        let row = |external_name: &str, name: &str| crate::hub_tags::HubTagRow {
            external_name: external_name.to_owned(),
            name: name.to_owned(),
            data_type: "f32".to_owned(),
            unit: None,
            decimals: None,
        };
        let registered = crate::hub_tags::register_from_hub(
            &pool,
            &connections,
            &groups,
            &tags,
            crate::hub_tags::HubTagRegistration {
                collection_group_id: None,
                new_group: Some(crate::hub_tags::NewHubGroup {
                    name: "g".to_owned(),
                    period_ms: 1000,
                }),
                tags: vec![row("L.G.b", "b"), row("L.G.a", "a")],
            },
        )
        .await
        .unwrap();
        assert!(registered.ok);

        assert!(hub.refresh_registered().await, "登録が増えた");
        assert!(hub.inner.subscription.lock().await.demand_pending);
        assert_eq!(
            hub.subscription().await.registered,
            owned(&["L.G.a", "L.G.b"])
        );
        hub.inner.subscription.lock().await.demand_pending = false;
        assert!(
            !hub.refresh_registered().await,
            "変わらなければ旗を立てない"
        );

        // 削除は `registry_changed` で反映される（Hub 未設定なので張り直しの
        // タスクはすぐ終わる）。
        tags.delete(registered.tags[0].id).await.unwrap();
        hub.registry_changed().await;
        assert_eq!(hub.subscription().await.registered, owned(&["L.G.a"]));

        // 2026-10-11 オーナー決定: Hub 接続を無効にすると購読から外れ、有効に戻すと戻る。
        // 「登録済み」（ダイアログの判定）は無効でも変わらない。
        //
        // 反証: `subscribed_external_names` の `c.enabled = 1` を外すと、無効にした後も
        // 購読に残ってここで落ちる。
        let set_enabled = |enabled: bool| {
            let connections = connections.clone();
            let id = registered.connection_id.expect("hub connection");
            async move {
                let conn = connections.get(id).await.unwrap();
                connections
                    .update_settings(
                        id,
                        banto_tags::ConnectionSettingsInput {
                            name: conn.name,
                            protocol: conn.protocol,
                            enabled,
                            simulation: conn.simulation,
                            secrets: Default::default(),
                            settings: conn.settings,
                        },
                    )
                    .await
                    .unwrap();
            }
        };
        set_enabled(false).await;
        hub.registry_changed().await;
        assert!(
            hub.subscription().await.registered.is_empty(),
            "無効なら購読しない"
        );
        assert_eq!(
            crate::hub_tags::registered_external_names(&pool)
                .await
                .unwrap(),
            owned(&["L.G.a"]),
            "登録済みのまま"
        );
        set_enabled(true).await;
        hub.registry_changed().await;
        assert_eq!(hub.subscription().await.registered, owned(&["L.G.a"]));
    }

    /// 2026-10-11 オーナーレビュー P2: **収集中に** Hub 接続を無効にしたら購読から外れる。
    /// 収集の需要（開始時の計画）に名前が残っていると和集合が変わらず購読が続いて
    /// いたので、レジストリを読み直すときに需要も購読の対象の中に絞る。有効に戻すと
    /// 登録済みとして戻る（需要は次の開始で作り直す）。
    ///
    /// 反証: `set_registered_from_registry` の `retain` を外すと、無効にした後も
    /// 和集合に `L.G.a` が残って落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disabling_the_hub_connection_while_collecting_drops_the_subscription() {
        use banto_tags::{CollectionGroupService, PlcConnectionService, TagService};
        let pool = init_db_memory().await.expect("init_db_memory");
        let settings = SettingsService::new(crate::db::Db::Sqlite(pool.clone()));
        let hub = HubService::new(
            settings,
            Arc::new(UnavailableKeyStore),
            HubTlsPolicy::plain_loopback_http_for_dev(),
        )
        .await
        .expect("HubService::new");
        hub.attach_registry(pool.clone());
        let connections =
            PlcConnectionService::with_registry(pool.clone(), crate::test_support::drivers())
                .accept_hub_connections();
        let registered = crate::hub_tags::register_from_hub(
            &pool,
            &connections,
            &CollectionGroupService::with_registry(pool.clone(), crate::test_support::drivers())
                .accept_hub_connections(),
            &TagService::with_registry(pool.clone(), crate::test_support::drivers())
                .accept_hub_connections(),
            crate::hub_tags::HubTagRegistration {
                collection_group_id: None,
                new_group: Some(crate::hub_tags::NewHubGroup {
                    name: "g".to_owned(),
                    period_ms: 1000,
                }),
                tags: vec![crate::hub_tags::HubTagRow {
                    external_name: "L.G.a".to_owned(),
                    name: "a".to_owned(),
                    data_type: "f32".to_owned(),
                    unit: None,
                    decimals: None,
                }],
            },
        )
        .await
        .unwrap();
        assert!(registered.ok);
        assert!(hub.refresh_registered().await);

        // 収集の開始（需要 = 開始の時点の計画）。
        hub.answer_prepare_for_test(HubCollectReadiness::Ready { catalog: None });
        hub.prepare_collect(owned(&["L.G.a"])).await;
        let wanted = |slot: &Subscription| wanted_set(&slot.registered, &slot.collect_demand);
        {
            let mut slot = hub.inner.subscription.lock().await;
            assert_eq!(wanted(&slot), owned(&["L.G.a"]));
            slot.demand_pending = false;
        }

        let id = registered.connection_id.expect("hub connection");
        let set_enabled = |enabled: bool| {
            let connections = connections.clone();
            async move {
                let conn = connections.get(id).await.unwrap();
                connections
                    .update_settings(
                        id,
                        banto_tags::ConnectionSettingsInput {
                            name: conn.name,
                            protocol: conn.protocol,
                            enabled,
                            simulation: conn.simulation,
                            secrets: Default::default(),
                            settings: conn.settings,
                        },
                    )
                    .await
                    .unwrap();
            }
        };
        set_enabled(false).await;
        assert!(
            hub.refresh_registered().await,
            "購読する集合が変わった（張り直しを 1 回予約する）"
        );
        {
            let slot = hub.inner.subscription.lock().await;
            assert!(wanted(&slot).is_empty(), "収集中でも購読から外れる");
            assert!(slot.collect_demand.is_empty());
            assert!(slot.demand_pending);
        }

        set_enabled(true).await;
        assert!(hub.refresh_registered().await);
        let slot = hub.inner.subscription.lock().await;
        assert_eq!(wanted(&slot), owned(&["L.G.a"]), "有効に戻すと購読に戻る");
    }

    /// #383 段階3 P4（P3 の持ち越し）: 需要を開始時の計画に絞っても、需要が
    /// 登録済みの中に収まる限り購読する集合は変わらず、旗も立たない（Hub を
    /// 叩かない・張り直さない）。
    #[tokio::test]
    async fn narrowing_the_demand_within_the_registered_set_does_not_resubscribe() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &["a", "gone"]).await;
        {
            let mut slot = hub.inner.subscription.lock().await;
            slot.set_demand(owned(&["a", "gone"]));
            slot.demand_pending = false;
        }
        hub.narrow_collect(owned(&["a"])).await;
        let slot = hub.inner.subscription.lock().await;
        assert_eq!(slot.collect_demand, owned(&["a"]));
        assert!(!slot.demand_pending);
    }

    /// 切断すると、その Hub の受信時刻は残さない。
    #[tokio::test]
    async fn disconnecting_forgets_the_last_value_time() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &["alpha"]).await;
        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;
        hub.inner.subscription.lock().await.last_value_at = Some(1_234);
        assert_eq!(hub.subscription().await.last_value_at, Some(1_234));

        hub.disconnect().await.unwrap();

        assert_eq!(
            hub.subscription().await.last_value_at,
            None,
            "レコードごと消えたので前の Hub の受信時刻を残さない"
        );
    }

    /// 接続先や登録済みのタグ（#383 段階3 P4。P3 までは選択タグ）が変わったら、
    /// 前の購読の受信時刻は残さない。
    #[tokio::test]
    async fn a_different_endpoint_or_selection_forgets_the_last_value_time() {
        for (endpoint, registered) in [
            ("http://127.0.0.1:3101", ["alpha"]),
            ("http://127.0.0.1:3100", ["beta"]),
        ] {
            let changed = keyring_record(endpoint, &[]);
            let (_settings, hub) = service_with_keyring("http://127.0.0.1:3100", &["alpha"]).await;
            hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
                .await;
            hub.inner.subscription.lock().await.last_value_at = Some(1_234);

            hub.inner.mirror.reset(Some(changed));
            register_for_test(&hub, &registered).await;
            hub.reconcile_with(&HubStatus::AuthFailed, Trigger::Observe)
                .await;

            assert_eq!(
                hub.subscription().await.last_value_at,
                None,
                "別の購読の時刻を出すと嘘になる"
            );
        }
    }

    /// 世代が `Live` でなくても、覚えている最終受信時刻を view に出す
    /// （世代があるとき・無いときの両方）。
    #[tokio::test]
    async fn the_view_reports_the_remembered_last_value_time_outside_live() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &["a"]).await;
        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;

        // 到達不能な接続先なので世代は `Live` にならない＝`current()` は
        // `None`。Live の間に観測したことにして覚えさせる。
        {
            let mut slot = hub.inner.subscription.lock().await;
            assert!(slot.generation.is_some());
            slot.last_value_at = Some(1_234);
        }
        assert_eq!(
            hub.subscription().await.last_value_at,
            Some(1_234),
            "Live を離れても最終受信時刻は消えない"
        );

        // 世代を止めても「いつまで受けていたか」は残す。
        hub.reconcile_with(&HubStatus::AuthFailed, Trigger::Observe)
            .await;
        let view = hub.subscription().await;
        assert_eq!(view.state, "stopped");
        assert_eq!(view.last_value_at, Some(1_234));
    }

    /// 見張りが 1 周期で動く条件（`spawn_supervisor` の判断表）。
    ///
    /// エラーで終了した `Stopped` が要るのは、ワーカーが retryable でも
    /// rebindable でもない分類で終わったとき**世代が残る**から - 「世代が
    /// 無い」条件では拾えず、拾わないと永久に止まったままになる（UI の
    /// 「まもなく自動で再試行します」も嘘になる）。
    #[test]
    fn the_supervisor_retries_only_states_that_cannot_recover_on_their_own() {
        use TagClientConnectionState as State;

        assert!(needs_retry(None, None), "世代が無ければ張りに行く");
        assert!(needs_retry(healthy(State::Unauthorized), None));
        assert!(
            needs_retry(failed(State::Stopped), None),
            "エラーで終了した世代は自力で復帰しない"
        );
        for health in [
            healthy(State::Stopped),
            healthy(State::Live),
            healthy(State::Connecting),
            healthy(State::Handshaking),
            healthy(State::Rebinding),
            healthy(State::Unbound),
            healthy(State::Reconnecting),
        ] {
            assert!(
                !needs_retry(health, None),
                "進行中・正常・張った直後には割り込まない"
            );
        }
    }

    #[test]
    fn only_metadata_mismatch_backoff_is_rebuilt() {
        use TagClientConnectionState as State;

        for kind in [
            TagErrorKind::RevisionMismatch,
            TagErrorKind::RuntimeMetadataMismatch,
        ] {
            assert!(needs_retry(failing(State::Reconnecting, kind), None));
            assert!(!needs_retry(failing(State::Rebinding, kind), None));
        }
        for kind in [
            TagErrorKind::BindingUnresolved,
            TagErrorKind::Transport,
            TagErrorKind::ProtocolError,
            TagErrorKind::CatalogUnavailable,
        ] {
            assert!(!needs_retry(failing(State::Reconnecting, kind), None));
        }
    }

    /// 世代が無いときは**理由で分ける**。catalog を取り直しても変わらない
    /// 停止（タグ未選択 / 全部購読不可）で 30 秒ごとに `GET /api/v1/tags` を
    /// 撃ち続けない。
    #[test]
    fn the_supervisor_does_not_poll_the_catalog_for_a_settled_stop() {
        for reason in [REASON_NO_TAGS, REASON_ALL_UNSUPPORTED] {
            assert!(
                !needs_retry(None, Some(reason)),
                "ユーザーが選び直すまで変わらない: {reason}"
            );
        }
        for reason in [
            REASON_NO_KEY,
            REASON_NOT_CONNECTED,
            REASON_NOT_CONFIGURED,
            REASON_NOT_STARTED,
        ] {
            assert!(
                needs_retry(None, Some(reason)),
                "Hub 側や環境が変われば直る: {reason}"
            );
        }
        assert!(needs_retry(None, None), "理由が無ければ従来どおり再試行");
    }

    #[test]
    fn the_fingerprint_endpoint_ignores_spelling_differences_of_the_same_hub() {
        assert_eq!(
            fingerprint_endpoint("http://127.0.0.1:3100"),
            fingerprint_endpoint("http://127.0.0.1:3100/")
        );
        assert_ne!(
            fingerprint_endpoint("http://127.0.0.1:3100"),
            fingerprint_endpoint("http://127.0.0.1:3101")
        );
    }

    /// `banto-serve` の `UnavailableKeyStore` では keyring からキーを
    /// 取り出せないので世代を持てない。それは**接続の 6 状態を汚さない**
    /// 別軸の事実で、理由付きの「停止」として出る。
    #[tokio::test]
    async fn reconcile_without_a_keyring_keeps_the_six_states_intact() {
        let (settings, hub) = service().await;
        let record = HubRecord {
            endpoint: "http://127.0.0.1:3100".to_owned(),
            installation_id: "inst".to_owned(),
            key_id: None,
            key_name: None,
            keyring_account: "hub:127.0.0.1:3100/:inst".to_owned(),
            selected_tags: owned(&["a", "gone"]),
        };
        settings
            .set(KEY_HUB_RECORD, &serde_json::to_string(&record).unwrap())
            .await
            .unwrap();
        hub.hydrate().await.unwrap();
        register_for_test(&hub, &["a", "gone"]).await;

        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;

        let view = hub.subscription().await;
        assert_eq!(view.state, "stopped");
        assert_eq!(view.subscribed_count, 0);
        assert!(
            view.unresolved.is_empty(),
            "SDK の世代が無ければ判定は出さない"
        );
        assert!(view.reason.is_some(), "停止している理由を必ず出す");
        assert!(view.values.is_empty());
        // 接続状態は購読の失敗で変わらない（記録はそのまま残っている）。
        assert!(settings
            .get(KEY_HUB_RECORD)
            .await
            .unwrap()
            .is_some_and(|raw| !raw.is_empty()));
    }

    /// `AuthFailed` は「キーがそもそも無い」と「キーが拒否された」の両方で
    /// 返る（`Bootstrapper::refresh_catalog()` はキーリングにエントリが
    /// 無いと `rest_client()` に到達する前にこれを返す）。原因も次の一手も
    /// 違うので、購読の理由では分ける。`UnavailableKeyStore` は前者なので、
    /// 汎用の「接続できていない」ではなく「キーを取り出せない」が出る。
    #[tokio::test]
    async fn auth_failed_without_a_retrievable_key_says_the_key_is_missing() {
        let (_settings, hub) = service().await;
        hub.inner.mirror.reset(Some(HubRecord {
            endpoint: "http://127.0.0.1:3100".to_owned(),
            installation_id: "inst".to_owned(),
            key_id: None,
            key_name: None,
            keyring_account: "hub:127.0.0.1:3100/:inst".to_owned(),
            selected_tags: owned(&["a"]),
        }));
        register_for_test(&hub, &["a"]).await;

        hub.reconcile_with(&HubStatus::AuthFailed, Trigger::Observe)
            .await;

        let view = hub.subscription().await;
        assert_eq!(view.state, "stopped");
        assert_eq!(view.reason.as_deref(), Some(REASON_NO_KEY));
    }

    /// キーは取り出せたのに拒否された場合は、別の理由（再接続 / 手動キーの
    /// 採用で直る）を出す。
    #[tokio::test]
    async fn auth_failed_with_a_stored_key_says_the_key_was_rejected() {
        let (_settings, hub) = service_with_keyring("http://127.0.0.1:3100", &["a"]).await;

        hub.reconcile_with(&HubStatus::AuthFailed, Trigger::Observe)
            .await;

        let view = hub.subscription().await;
        assert_eq!(view.state, "stopped");
        assert_eq!(view.reason.as_deref(), Some(REASON_KEY_REJECTED));
    }

    /// 選んだタグが全部「購読できない名前」だったときは、未解決とは**別の**
    /// 理由を出す（次の一手が違う: 名前を直す vs Hub にタグを戻す）。
    #[tokio::test]
    async fn reconcile_with_only_unsupported_names_says_so_instead_of_blaming_the_catalog() {
        let (_settings, hub) = service().await;
        hub.inner.mirror.reset(Some(HubRecord {
            endpoint: "http://127.0.0.1:3100".to_owned(),
            installation_id: "inst".to_owned(),
            key_id: None,
            key_name: None,
            keyring_account: "hub:127.0.0.1:3100/:inst".to_owned(),
            selected_tags: owned(&["a,b"]),
        }));
        register_for_test(&hub, &["a,b"]).await;

        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;

        let view = hub.subscription().await;
        assert_eq!(view.state, "stopped");
        assert_eq!(view.unsupported, owned(&["a,b"]));
        assert!(view.unresolved.is_empty());
        assert_eq!(view.reason.as_deref(), Some(REASON_ALL_UNSUPPORTED));
    }

    // --- #383 段階1: 実際に値を受ける経路（モック Hub） ---------------------

    /// この節だけが `banto-tagclient` の内側まで含めて**実際に購読を成立
    /// させる**。閉じたポートを使う他のテストは「世代を張ったか」しか見ない
    /// ので、`state_watch` → `current()` → [`HubValueView`] の配線が壊れても
    /// 気付けない。足場（catalog / WS / REST values に応答するモック）は
    /// `crates/banto-tagclient` の `handle.rs` / `worker.rs` のテストと同じ
    /// 作法で、**固定 sleep を使わず** `state_watch` の変化を待つ。
    mod live_subscription {
        use std::sync::Mutex as StdMutex;
        use std::time::Duration;

        use banto_tagclient::{ValueEntry, ValueQuality, ValueSource};
        use futures_util::{SinkExt, StreamExt};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::{accept_async, tungstenite::Message};

        use super::*;

        /// `TagClientHandle` が使う購読 ID（`banto-tagclient` の
        /// `handle::SUBSCRIPTION_ID`）。data フレームの `id` がこれと一致して
        /// いないと `ProtocolError` で捨てられる。
        const SUBSCRIPTION_ID: i64 = 1;

        /// モック Hub が返すもの。テストの途中で差し替えられる（タグが Hub
        /// から消える場面を作るため）。
        struct MockHub {
            catalog: StdMutex<String>,
            values: StdMutex<String>,
            frame: StdMutex<String>,
            /// REST（`/api/v1/*`）の応答ステータスと、200 以外のときの本文
            /// （#446: キーの失効・トリップを REST 側でも再現する。トリップは
            /// banto-hub と同じ `403 {"error":"key_tripped"}`）。
            rest_status: StdMutex<(u16, String)>,
            /// `/api/v1/*` への次の応答を順に差し替える（空なら
            /// `rest_status`）。「最後の検証だけ 503」を作るため（#449）。
            rest_script: StdMutex<std::collections::VecDeque<(u16, String)>>,
            /// 開いている WS をこの close コードと理由文で閉じる合図（#446）。
            close: tokio::sync::watch::Sender<Option<(u16, String)>>,
            config_changed: tokio::sync::watch::Sender<u64>,
        }

        impl Default for MockHub {
            fn default() -> Self {
                Self {
                    catalog: StdMutex::default(),
                    values: StdMutex::default(),
                    frame: StdMutex::default(),
                    rest_status: StdMutex::new((200, String::new())),
                    rest_script: StdMutex::default(),
                    close: tokio::sync::watch::channel(None).0,
                    config_changed: tokio::sync::watch::channel(0).0,
                }
            }
        }

        impl MockHub {
            fn set(&self, catalog: &CatalogSnapshot, values: &ValuesSnapshot, frame: String) {
                *self.catalog.lock().unwrap() = serde_json::to_string(catalog).unwrap();
                *self.values.lock().unwrap() = serde_json::to_string(values).unwrap();
                *self.frame.lock().unwrap() = frame;
            }

            fn set_rest_status(&self, status: u16) {
                *self.rest_status.lock().unwrap() = (status, String::new());
            }

            fn script_rest(&self, replies: &[u16]) {
                *self.rest_script.lock().unwrap() = replies
                    .iter()
                    .map(|status| (*status, String::new()))
                    .collect();
            }

            /// banto-hub のトリップの応答（`key_tripped_response`、#435）。
            fn trip_rest(&self) {
                *self.rest_status.lock().unwrap() = (403, r#"{"error":"key_tripped"}"#.to_owned());
            }

            /// banto-hub の再検証（#430）が資格情報を使えないと確認したときと
            /// 同じ形で、開いている WS を閉じる。
            fn close_streams(&self, code: u16, reason: &str) {
                self.close.send_replace(Some((code, reason.to_owned())));
            }
        }

        async fn read_http_request(stream: &mut TcpStream) {
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                let count = stream.read(&mut buffer).await.unwrap_or(0);
                if count == 0 {
                    return;
                }
                request.extend_from_slice(&buffer[..count]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    return;
                }
            }
        }

        async fn write_response(stream: &mut TcpStream, body: String) {
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }

        /// 受け取ったリクエストの見出しだけを覗く（WS のアップグレードか、
        /// どの REST ルートかを判別するため。`accept_async` は生のストリームを
        /// 要求するので、消費せずに `peek` する）。
        async fn peek_head(stream: &TcpStream) -> String {
            let mut head = [0_u8; 1024];
            for _ in 0..50 {
                let count = stream.peek(&mut head).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&head[..count]).to_ascii_lowercase();
                if text.contains("\r\n\r\n") {
                    return text;
                }
                tokio::task::yield_now().await;
            }
            String::from_utf8_lossy(&head).to_ascii_lowercase()
        }

        /// 要求に応じて応答し続けるモック Hub。ワーカーは 1 世代につき
        /// catalog → WS（subscribe を待って data フレームを 1 つ）→ REST
        /// values の順に叩き（`worker::run_attempt`）、再バインドのたびに
        /// catalog を取り直す。何回来ても答えられるようにループにしてある。
        async fn serve_hub(listener: TcpListener, hub: Arc<MockHub>) {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let head = peek_head(&stream).await;
                if head.contains("upgrade: websocket") {
                    let frame = hub.frame.lock().unwrap().clone();
                    // 張った後の合図だけを拾う（前の世代に出した合図で、
                    // 新しい WS を閉じない）。
                    let mut close = hub.close.subscribe();
                    close.mark_unchanged();
                    let mut config_changed = hub.config_changed.subscribe();
                    config_changed.mark_unchanged();
                    tokio::spawn(async move {
                        let Ok(mut socket) = accept_async(stream).await else {
                            return;
                        };
                        // Unbound は subscribe を送らず、config_changed を待つ。
                        if !frame.is_empty() {
                            let subscribe =
                                tokio::time::timeout(Duration::from_secs(5), socket.next()).await;
                            if !matches!(subscribe, Ok(Some(Ok(Message::Text(_)))))
                                || socket.send(Message::Text(frame.into())).await.is_err()
                            {
                                return;
                            }
                        }
                        // 閉じるまで開けたままにし、close には close で返す
                        // （`shutdown()` が待たされないように）。
                        loop {
                            tokio::select! {
                                message = socket.next() => match message {
                                    Some(Ok(Message::Close(reply))) => {
                                        let _ = socket.send(Message::Close(reply)).await;
                                        break;
                                    }
                                    Some(Ok(Message::Text(text))) if text == r#"{"op":"ping"}"# => {
                                        if socket.send(Message::Text(r#"{"op":"pong"}"#.into())).await.is_err() {
                                            break;
                                        }
                                    }
                                    Some(Ok(_)) => {}
                                    _ => break,
                                },
                                changed = config_changed.changed() => {
                                    if changed.is_err() {
                                        break;
                                    }
                                    let revision = *config_changed.borrow_and_update();
                                    let frame = format!(
                                        r#"{{"op":"config_changed","revision":{revision}}}"#
                                    );
                                    if socket.send(Message::Text(frame.into())).await.is_err() {
                                        break;
                                    }
                                }
                                changed = close.changed() => {
                                    if changed.is_err() {
                                        break;
                                    }
                                    let Some((code, reason)) = close.borrow_and_update().clone()
                                    else {
                                        continue;
                                    };
                                    use tokio_tungstenite::tungstenite::protocol::{
                                        frame::coding::CloseCode, CloseFrame,
                                    };
                                    let _ = socket
                                        .send(Message::Close(Some(CloseFrame {
                                            code: CloseCode::from(code),
                                            reason: reason.as_str().into(),
                                        })))
                                        .await;
                                    let _ = tokio::time::timeout(
                                        Duration::from_secs(1),
                                        socket.next(),
                                    )
                                    .await;
                                    break;
                                }
                            }
                        }
                    });
                    continue;
                }
                // `connect` の再発行経路（ローカル管理中の Hub）。banto v3.0.0
                // （ADR-0017）から bootstrap は status → ローカル管理の grant →
                // grant の bearer で発行 → logout の 4 手順
                // （`crates/banto-hub-bootstrap`）。
                let admin_reply = if head.contains("/api/local-admin/status") {
                    Some(r#"{"lockedDown":false}"#.to_owned())
                } else if head.starts_with("post /api/auth/grant/localadmin") {
                    // head は小文字化されている
                    Some(r#"{"success":true,"token":"grant-token-for-test"}"#.to_owned())
                } else if head.starts_with("post /api/auth/logout") {
                    Some(r#"{"success":true}"#.to_owned())
                } else if head.starts_with("post /api/api-keys") {
                    Some(
                        r#"{"id":9,"name":"chronogazer-issued","key":"bh_issued00_new-opaque-secret"}"#
                            .to_owned(),
                    )
                } else {
                    None
                };
                if let Some(body) = admin_reply {
                    let mut stream = stream;
                    read_http_request(&mut stream).await;
                    write_response(&mut stream, body).await;
                    continue;
                }
                let body = if head.contains("/api/v1/values") {
                    hub.values.lock().unwrap().clone()
                } else {
                    hub.catalog.lock().unwrap().clone()
                };
                let scripted = hub.rest_script.lock().unwrap().pop_front();
                let (status, rejection) =
                    scripted.unwrap_or_else(|| hub.rest_status.lock().unwrap().clone());
                let mut stream = stream;
                read_http_request(&mut stream).await;
                if status == 200 {
                    write_response(&mut stream, body).await;
                } else {
                    let response = format!(
                        "HTTP/1.1 {status} Rejected\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rejection}",
                        rejection.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                }
            }
        }

        fn entry(tag: &str, v: f64, quality: ValueQuality, source: ValueSource) -> ValueEntry {
            ValueEntry {
                tag: tag.to_owned(),
                v: Some(v),
                q: quality,
                t: 1_000,
                value_source: source,
            }
        }

        fn values_of(catalog: &CatalogSnapshot, values: Vec<ValueEntry>) -> ValuesSnapshot {
            ValuesSnapshot {
                revision: catalog.revision,
                t: 1_000,
                run_id: catalog.run_id,
                collection_mode: catalog.collection_mode.clone(),
                values,
            }
        }

        /// `banto-tagclient` の WS は tag/v/q/t しか運ばない（`value_source` は
        /// REST 側にしか無い）。`t` を REST より新しくして、こちらが勝つこと
        /// を見られるようにする。
        fn data_frame(tag: &str, v: f64, quality: &str) -> String {
            format!(
                concat!(
                    r#"{{"op":"data","id":{},"t":2000,"#,
                    r#""values":[{{"tag":"{}","v":{},"q":"{}","t":2000}}]}}"#
                ),
                SUBSCRIPTION_ID, tag, v, quality
            )
        }

        /// 現世代が `Live` になるまで待つ（固定 sleep を使わない）。世代を
        /// 張り直すと `watch` も別物になるので、そのたびに取り直す。
        async fn wait_live(hub: &HubService) {
            let mut states = {
                let slot = hub.inner.subscription.lock().await;
                slot.generation.as_ref().expect("世代が立つ").states.clone()
            };
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if states.borrow().connection_state() == TagClientConnectionState::Live {
                        return;
                    }
                    states.changed().await.unwrap();
                }
            })
            .await
            .expect("Live になる");
        }

        async fn sorted_values(hub: &HubService) -> Vec<HubValueView> {
            let mut values = hub.subscription().await.values;
            values.sort_by(|left, right| left.tag.cmp(&right.tag));
            values
        }

        /// 購読が成立して値が画面の形まで届くこと。**未知の品質・出所ラベルを
        /// 丸めない**ことと、WS で受けた新しい値が REST のスナップショットを
        /// 上書きすることもここで固める。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_live_subscription_carries_values_into_the_view() {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let catalog = catalog(&["alpha", "beta"]);

            let mock = Arc::new(MockHub::default());
            mock.set(
                &catalog,
                &values_of(
                    &catalog,
                    vec![
                        entry("alpha", 1.0, ValueQuality::Good, ValueSource::Real),
                        // `value_source` は REST 側にしか無いので、未知の出所は
                        // こちらに混ぜる。
                        entry(
                            "beta",
                            2.0,
                            ValueQuality::Good,
                            ValueSource::Unknown("future_source".to_owned()),
                        ),
                    ],
                ),
                data_frame("alpha", 42.5, "future_quality"),
            );
            let server = tokio::spawn(serve_hub(listener, Arc::clone(&mock)));

            let (_settings, hub) = service_with_keyring(&endpoint, &["alpha", "beta"]).await;
            hub.reconcile_with(&HubStatus::Connected { tag_count: 2 }, Trigger::Observe)
                .await;
            wait_live(&hub).await;

            let view = hub.subscription().await;
            assert_eq!(view.state, "live");
            assert_eq!(view.subscribed_count, 2);
            assert_eq!(view.reason, None);
            assert_eq!(view.last_error, None);
            assert!(view.unresolved.is_empty());
            assert!(view.unsupported.is_empty());

            let received = sorted_values(&hub).await;
            assert_eq!(received.len(), 2);

            // WS で受けた新しい値が REST のスナップショットを上書きする。
            assert_eq!(received[0].tag, "alpha");
            assert_eq!(received[0].v, Some(42.5));
            assert_eq!(received[0].t, 2_000);
            assert_eq!(
                received[0].q, "future_quality",
                "知らない品質を good に丸めない"
            );
            assert_eq!(received[0].value_source, "real");

            // 触られていない側は REST の値のまま。
            assert_eq!(received[1].tag, "beta");
            assert_eq!(received[1].v, Some(2.0));
            assert_eq!(received[1].q, "good");
            assert_eq!(
                received[1].value_source, "future_source",
                "知らない出所を real に丸めない"
            );

            // 最終受信時刻はスナップショットの `t`（REST と WS の新しい方）。
            assert_eq!(view.last_value_at, Some(2_000));

            hub.inner.subscription.lock().await.stop(None).await;
            server.abort();
        }

        /// #383 段階3 P3: 収集の需要は**選択タグと一緒に**購読され（和集合）、
        /// 収集の口（[`HubService::collect_source`]）は購読ロックを取らずに
        /// その世代の最新値を読める。開始時の catalog（外部名 → データ型）が
        /// 返り、需要の旗は計画し直した時点で降りる。世代を止めると収集の口は
        /// Down に戻る。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn the_collect_demand_is_subscribed_with_the_selection_and_sampled() {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let catalog = catalog(&["alpha", "beta"]);
            let mock = Arc::new(MockHub::default());
            mock.set(
                &catalog,
                &values_of(
                    &catalog,
                    vec![
                        entry("alpha", 1.0, ValueQuality::Good, ValueSource::Real),
                        entry("beta", 2.0, ValueQuality::Good, ValueSource::Simulation),
                    ],
                ),
                data_frame("alpha", 10.0, "good"),
            );
            let server = tokio::spawn(serve_hub(listener, Arc::clone(&mock)));

            // 画面で選んだのは alpha だけ。beta は収集だけが要る。
            let (_settings, hub) = service_with_keyring(&endpoint, &["alpha"]).await;
            let readiness = hub.prepare_collect(owned(&["beta"])).await;
            assert_eq!(
                readiness,
                HubCollectReadiness::Ready {
                    catalog: Some(HubCatalog::from([
                        ("alpha".to_owned(), "f64".to_owned()),
                        ("beta".to_owned(), "f64".to_owned()),
                    ])),
                }
            );
            assert!(!hub.inner.subscription.lock().await.demand_pending);
            wait_live(&hub).await;
            assert_eq!(hub.subscription().await.subscribed_count, 2);

            let snapshot = hub.collect_source().snapshot("conn:1");
            assert!(snapshot.is_live());
            assert_eq!(snapshot.reading("alpha").map(|r| r.value), Some(Some(10.0)));
            assert_eq!(
                // `beta` は Hub 側で simulation のラベルだが、解釈しない
                // （2026-10-11）。値はそのまま渡る。
                snapshot.reading("beta").map(|r| r.value),
                Some(Some(2.0))
            );

            // 停止で需要は取り下がる（Hub は叩かない - 世代はそのまま）。
            hub.release_collect().await;
            {
                let slot = hub.inner.subscription.lock().await;
                assert!(slot.collect_demand.is_empty());
                assert!(slot.demand_pending);
            }
            assert!(hub.collect_source().snapshot("conn:1").is_live());

            hub.inner.subscription.lock().await.stop(None).await;
            assert!(!hub.collect_source().snapshot("conn:1").is_live());
            server.abort();
        }

        /// #682: SDK が config_changed から再解決し、同じハンドルで
        /// 部分解決・全件未解決・同名再作成を扱う。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn the_sdk_rebinds_partial_and_unbound_subscriptions_without_restarting_the_handle() {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let mock = Arc::new(MockHub::default());
            let initial_catalog = catalog(&["alpha", "beta"]);
            mock.set(
                &initial_catalog,
                &values_of(
                    &initial_catalog,
                    vec![
                        entry("alpha", 10.0, ValueQuality::Good, ValueSource::Real),
                        entry("beta", 20.0, ValueQuality::Good, ValueSource::Real),
                    ],
                ),
                data_frame("alpha", 10.0, "good"),
            );
            let server = tokio::spawn(serve_hub(listener, Arc::clone(&mock)));
            let (_settings, hub) =
                service_with_keyring(&endpoint, &["alpha", "beta", "bad,name"]).await;
            hub.reconcile_with(&HubStatus::Connected { tag_count: 2 }, Trigger::Observe)
                .await;
            wait_live(&hub).await;
            let first = generation_sequence(&hub).await;
            let mut states = {
                let slot = hub.inner.subscription.lock().await;
                slot.generation.as_ref().unwrap().states.clone()
            };
            assert_eq!(hub.subscription().await.subscribed_count, 2);
            let sampler = hub.collect_source();

            for (revision, names, expected_unresolved) in [
                (2, &["alpha"][..], &["beta"][..]),
                (3, &[][..], &["alpha", "beta"][..]),
                (4, &["alpha", "beta"][..], &[][..]),
            ] {
                // 再作成したタグは同名でも別 ID。購読は外部名で解決し直す。
                let next = CatalogSnapshot {
                    revision,
                    tags: names
                        .iter()
                        .enumerate()
                        .map(|(i, name)| {
                            catalog_tag(
                                name,
                                StableTagId::new(1, 1, revision as i64 * 10 + i as i64),
                            )
                        })
                        .collect(),
                    ..catalog(&[])
                };
                let values = names
                    .iter()
                    .map(|name| entry(name, 11.0, ValueQuality::Good, ValueSource::Real))
                    .collect();
                let frame = names
                    .first()
                    .map_or_else(String::new, |name| data_frame(name, 11.0, "good"));
                mock.set(&next, &values_of(&next, values), frame);
                mock.config_changed.send_replace(revision);
                tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        if states
                            .borrow_and_update()
                            .snapshot()
                            .is_some_and(|snapshot| snapshot.revision() == revision)
                        {
                            break;
                        }
                        states.changed().await.unwrap();
                    }
                })
                .await
                .expect("SDK が同じハンドルで次の世代を確立する");

                let view = hub.subscription().await;
                assert_eq!(
                    view.state,
                    if names.is_empty() { "unbound" } else { "live" }
                );
                assert_eq!(view.reason, None);
                assert_eq!(view.subscribed_count, names.len());
                assert_eq!(view.unresolved, owned(expected_unresolved));
                assert_eq!(view.unsupported, owned(&["bad,name"]));
                assert_eq!(generation_sequence(&hub).await, first);
                let mut value_names: Vec<_> =
                    view.values.into_iter().map(|entry| entry.tag).collect();
                value_names.sort();
                assert_eq!(value_names, owned(names));
                let sample = sampler.snapshot("conn:1");
                assert_eq!(sample.is_live(), !names.is_empty());
                for name in expected_unresolved {
                    assert!(sample.reading(name).is_none());
                }
            }

            hub.inner.subscription.lock().await.stop(None).await;
            server.abort();
        }

        // --- #446: close 1008 の理由 -----------------------------------------

        /// 現世代が `state` + `last_error` になるまで待つ。
        async fn wait_generation(
            hub: &HubService,
            state: TagClientConnectionState,
            last_error: Option<TagErrorKind>,
        ) {
            let mut states = {
                let slot = hub.inner.subscription.lock().await;
                slot.generation.as_ref().expect("世代が立つ").states.clone()
            };
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    {
                        let current = states.borrow();
                        if current.connection_state() == state && current.last_error() == last_error
                        {
                            return;
                        }
                    }
                    states.changed().await.unwrap();
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{state} / {last_error:?} にならない"));
        }

        async fn live_hub_for_alpha() -> (
            Arc<MockHub>,
            tokio::task::JoinHandle<()>,
            String,
            SettingsService,
            HubService,
        ) {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let catalog = catalog(&["alpha"]);
            let mock = Arc::new(MockHub::default());
            mock.set(
                &catalog,
                &values_of(
                    &catalog,
                    vec![entry("alpha", 1.0, ValueQuality::Good, ValueSource::Real)],
                ),
                data_frame("alpha", 5.0, "good"),
            );
            let server = tokio::spawn(serve_hub(listener, Arc::clone(&mock)));
            let (settings, hub) = service_with_keyring(&endpoint, &["alpha"]).await;
            hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
                .await;
            wait_live(&hub).await;
            (mock, server, endpoint, settings, hub)
        }

        async fn takes_tick(hub: &HubService) -> bool {
            hub.inner.subscription.lock().await.takes_supervisor_tick()
        }

        /// 失効（期限切れ・存在しないも同じ扱い）: 理由を画面まで運び、
        /// **世代を止めた後も落とさない**。見張りは再試行しない。キーを
        /// 入れ直したら購読が戻り、理由は消える。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_revoked_key_is_reported_not_retried_and_recovers_with_a_new_key() {
            let (mock, server, endpoint, _settings, hub) = live_hub_for_alpha().await;

            // Hub がキーを失効させた: REST は 401、開いている WS は 1008。
            mock.set_rest_status(401);
            mock.close_streams(1008, "api_key_revoked");
            wait_generation(
                &hub,
                TagClientConnectionState::Unauthorized,
                Some(TagErrorKind::KeyRevoked),
            )
            .await;
            let view = hub.subscription().await;
            assert_eq!(view.state, "unauthorized");
            assert_eq!(view.last_error.as_deref(), Some("key_revoked"));
            for _ in 0..(SLOW_RETRY_EVERY_TICKS * 2) {
                assert!(!takes_tick(&hub).await, "失効したキーでは撃たない");
            }

            // 設定画面を開く（`status()`）と catalog が 401 → 世代は止まる。
            // それでも理由は落とさない。
            let status = hub.status().await.unwrap();
            assert_eq!(status.status, HubStatus::AuthFailed);
            let view = hub.subscription().await;
            assert_eq!(view.state, "stopped");
            assert_eq!(view.reason.as_deref(), Some(REASON_KEY_REJECTED));
            assert_eq!(
                view.last_error.as_deref(),
                Some("key_revoked"),
                "世代を止めても理由を落とさない"
            );
            for _ in 0..(SLOW_RETRY_EVERY_TICKS * 2) {
                assert!(
                    !takes_tick(&hub).await,
                    "止めた後も理由を覚えていて、30 秒ごとに撃ち直さない"
                );
            }

            // 受け付けられなかったキーの採用は、理由を消さない（保存された
            // キーは失効したままなので）。
            let rejected = hub
                .adopt_manual_key(&endpoint, "bh_bad00000_still-rejected".to_owned())
                .await
                .unwrap();
            assert_eq!(rejected.status, HubStatus::AuthFailed);
            assert_eq!(
                hub.subscription().await.last_error.as_deref(),
                Some("key_revoked")
            );

            // 新しいキーを入れ直す（Hub がそのキーを受け付ける）。
            mock.set_rest_status(200);
            let adopted = hub
                .adopt_manual_key(&endpoint, "bh_efgh5678_new-opaque-secret".to_owned())
                .await
                .unwrap();
            assert!(matches!(adopted.status, HubStatus::Connected { .. }));
            wait_live(&hub).await;
            let view = hub.subscription().await;
            assert_eq!(view.state, "live", "キーを入れ直したら購読が戻る");
            assert_eq!(view.last_error, None, "前のキーの理由は消える");
            assert!(hub
                .inner
                .subscription
                .lock()
                .await
                .credential_rejection
                .is_none());

            hub.inner.subscription.lock().await.stop(None).await;
            server.abort();
        }

        /// 誰も観測していないうちに（画面のポーリングも見張りの周期も来る
        /// 前に）`status()` が世代を止めても、止める前に観測して理由を残す。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn stopping_an_unobserved_generation_keeps_the_close_reason() {
            let (mock, server, _endpoint, _settings, hub) = live_hub_for_alpha().await;
            mock.set_rest_status(401);
            mock.close_streams(1008, "api_key_expired");
            // `wait_generation` は `watch` の写しを読むだけで、`Subscription`
            // 側の観測（`observe`）は走らない。
            wait_generation(
                &hub,
                TagClientConnectionState::Unauthorized,
                Some(TagErrorKind::KeyExpired),
            )
            .await;
            assert!(hub
                .inner
                .subscription
                .lock()
                .await
                .credential_rejection
                .is_none());
            hub.status().await.unwrap();
            let view = hub.subscription().await;
            assert_eq!(view.state, "stopped");
            assert_eq!(view.last_error.as_deref(), Some("key_expired"));
            assert!(!takes_tick(&hub).await);
            server.abort();
        }

        /// #446: close 1008 を受ける前から（アプリの起動時など）キーが
        /// トリップしていても、REST の `403 key_tripped` から同じ扱いになる:
        /// 接続の状態は `KeyTripped`、購読の `lastError` は `key_tripped`、
        /// 見張りはゆっくり。解除されたら同じキーで戻る。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_key_already_tripped_at_startup_is_reported_as_tripped() {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let catalog = catalog(&["alpha"]);
            let mock = Arc::new(MockHub::default());
            mock.set(
                &catalog,
                &values_of(
                    &catalog,
                    vec![entry("alpha", 1.0, ValueQuality::Good, ValueSource::Real)],
                ),
                data_frame("alpha", 5.0, "good"),
            );
            mock.trip_rest();
            let server = tokio::spawn(serve_hub(listener, Arc::clone(&mock)));
            let (_settings, hub) = service_with_keyring(&endpoint, &["alpha"]).await;

            let status = hub.status().await.unwrap();
            assert_eq!(status.status, HubStatus::KeyTripped);
            let view = hub.subscription().await;
            assert_eq!(view.state, "stopped");
            assert_eq!(view.reason.as_deref(), Some(REASON_KEY_TRIPPED));
            assert_eq!(view.last_error.as_deref(), Some("key_tripped"));
            for _ in 1..SLOW_RETRY_EVERY_TICKS {
                assert!(!takes_tick(&hub).await, "トリップ中は毎周期は撃たない");
            }
            assert!(takes_tick(&hub).await);

            mock.set_rest_status(200);
            let status = hub.status().await.unwrap();
            assert!(matches!(status.status, HubStatus::Connected { .. }));
            wait_live(&hub).await;
            assert_eq!(hub.subscription().await.last_error, None);

            hub.inner.subscription.lock().await.stop(None).await;
            server.abort();
        }

        /// K1 を close 1008（失効）で止めて、`status()` で世代まで止めた状態を
        /// 作る。
        async fn revoke_k1(mock: &MockHub, hub: &HubService) {
            mock.set_rest_status(401);
            mock.close_streams(1008, "api_key_revoked");
            wait_generation(
                hub,
                TagClientConnectionState::Unauthorized,
                Some(TagErrorKind::KeyRevoked),
            )
            .await;
            assert_eq!(hub.status().await.unwrap().status, HubStatus::AuthFailed);
            let view = hub.subscription().await;
            assert_eq!(view.state, "stopped");
            assert_eq!(view.last_error.as_deref(), Some("key_revoked"));
        }

        /// #449 レビュー P2-1: K1 が失効 → 「接続」で K2 を発行・保存 →
        /// **最後の catalog 検証だけ 503** → 以後 200。K2 は保存されている
        /// ので、K1 の失効の理由で再試行を止め続けてはいけない。明示操作・
        /// 再発行なしに、見張りの 1 周期で K2 の購読が戻る。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_new_key_saved_before_a_failed_last_check_is_retried() {
            let (mock, server, endpoint, _settings, hub) = live_hub_for_alpha().await;
            revoke_k1(&mock, &hub).await;
            let k1 = hub.inner.bootstrapper.stored_credential().unwrap();
            assert!(!takes_tick(&hub).await, "失効した K1 では撃たない");

            // `connect`: K1 の検証（401）→ 状態確認（401）→ ローカル管理中なので
            // K2 を発行・保存 → K2 の検証だけ 503。
            mock.set_rest_status(200);
            mock.script_rest(&[401, 401, 503]);
            let connected = hub.connect(&endpoint).await.unwrap();
            assert!(
                matches!(connected.status, HubStatus::Unreachable { .. }),
                "{:?}",
                connected.status
            );
            let k2 = hub.inner.bootstrapper.stored_credential().unwrap();
            assert_ne!(k1, k2, "K2 は保存されている");
            let view = hub.subscription().await;
            assert_eq!(view.last_error, None, "K1 の理由は K2 には当てはめない");

            // 以後 200。見張りの 1 周期（明示操作なし）で K2 の購読が戻る。
            hub.supervise_once().await;
            wait_live(&hub).await;
            assert_eq!(hub.subscription().await.state, "live");
            assert_eq!(hub.inner.bootstrapper.stored_credential().unwrap(), k2);

            hub.inner.subscription.lock().await.stop(None).await;
            server.abort();
        }

        /// #449 レビュー P2-3: 採用しなかった候補 K2 の判定（通常の 403 /
        /// `403 key_tripped` / 401）で、保存中の K1 の理由を変えない。K1 の
        /// 失効の理由と「再試行しない」が保たれる。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_rejected_candidate_key_does_not_rewrite_the_stored_keys_reason() {
            let (mock, server, endpoint, _settings, hub) = live_hub_for_alpha().await;
            revoke_k1(&mock, &hub).await;
            let k1 = hub.inner.bootstrapper.stored_credential().unwrap();

            for (label, reply) in [
                ("403 key_tripped", (403, r#"{"error":"key_tripped"}"#)),
                ("403", (403, "")),
                ("401", (401, "")),
            ] {
                *mock.rest_status.lock().unwrap() = (reply.0, reply.1.to_owned());
                let rejected = hub
                    .adopt_manual_key(&endpoint, "bh_cand0000_candidate-secret".to_owned())
                    .await
                    .unwrap();
                assert!(!rejected.status.is_connected(), "{label}");
                assert_eq!(
                    hub.inner.bootstrapper.stored_credential().unwrap(),
                    k1,
                    "{label}: K1 は保存されたまま"
                );
                let view = hub.subscription().await;
                assert_eq!(
                    view.last_error.as_deref(),
                    Some("key_revoked"),
                    "{label}: K1 の理由を候補の判定で上書きしない"
                );
                for _ in 0..(SLOW_RETRY_EVERY_TICKS * 2) {
                    assert!(!takes_tick(&hub).await, "{label}: Idle のまま");
                }
            }
            server.abort();
        }

        /// #449 レビューの洗い出しで見つけた同じ型: 採用しなかった候補キーの
        /// 判定で、**保存中の K1 の受信中の購読を止めない**。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_rejected_candidate_key_leaves_a_live_subscription_alone() {
            let (mock, server, endpoint, _settings, hub) = live_hub_for_alpha().await;
            let first = generation_sequence(&hub).await.unwrap();
            mock.set_rest_status(401);
            let rejected = hub
                .adopt_manual_key(&endpoint, "bh_typo0000_mistyped-secret".to_owned())
                .await
                .unwrap();
            assert_eq!(rejected.status, HubStatus::AuthFailed);
            let view = hub.subscription().await;
            assert_eq!(view.state, "live", "打ち間違えた候補で購読を止めない");
            assert_eq!(generation_sequence(&hub).await.unwrap(), first);
            hub.inner.subscription.lock().await.stop(None).await;
            server.abort();
        }

        /// トリップ: 理由を画面まで運び、見張りは**ゆっくり**再試行する。
        /// 管理者が解除したら同じキーのまま戻る。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_tripped_key_is_retried_slowly_and_recovers_when_cleared() {
            let (mock, server, _endpoint, _settings, hub) = live_hub_for_alpha().await;
            let first = generation_sequence(&hub).await.unwrap();

            // トリップ: REST は 403 `key_tripped`、開いている WS は 1008。
            mock.trip_rest();
            mock.close_streams(1008, "api_key_tripped");
            wait_generation(
                &hub,
                TagClientConnectionState::Unauthorized,
                Some(TagErrorKind::KeyTripped),
            )
            .await;
            assert_eq!(
                hub.subscription().await.last_error.as_deref(),
                Some("key_tripped")
            );
            // ゆっくり: SLOW_RETRY_EVERY_TICKS 周期に 1 回だけ起きる。
            for round in 0..2 {
                for _ in 1..SLOW_RETRY_EVERY_TICKS {
                    assert!(!takes_tick(&hub).await, "round {round}: 毎周期は撃たない");
                }
                assert!(
                    takes_tick(&hub).await,
                    "round {round}: 解除に気づけるよう撃つ"
                );
            }

            // 解除前の再試行（見張りの 1 周期ぶんの本体）: 403 のまま → 世代は
            // 止まるが、理由は残り、引き続きゆっくり。
            hub.resume_locked().await.unwrap();
            let view = hub.subscription().await;
            assert_eq!(view.state, "stopped");
            assert_eq!(view.reason.as_deref(), Some(REASON_KEY_TRIPPED));
            assert_eq!(view.last_error.as_deref(), Some("key_tripped"));
            // 接続の状態も「トリップ」（「権限が不足」にしない）。
            assert_eq!(hub.status().await.unwrap().status, HubStatus::KeyTripped);
            assert_eq!(
                hub.subscription().await.last_error.as_deref(),
                Some("key_tripped")
            );
            for _ in 1..SLOW_RETRY_EVERY_TICKS {
                assert!(!takes_tick(&hub).await);
            }
            assert!(takes_tick(&hub).await, "世代を止めた後もゆっくり再試行する");

            // 管理者が解除した: 同じキーで戻る（キーは入れ直さない）。
            mock.set_rest_status(200);
            for _ in 0..SLOW_RETRY_EVERY_TICKS {
                hub.supervise_once().await;
            }
            wait_live(&hub).await;
            let view = hub.subscription().await;
            assert_eq!(view.state, "live", "解除されたら同じキーで戻る");
            assert_eq!(view.last_error, None);
            assert!(generation_sequence(&hub).await.unwrap() > first);
            assert!(!takes_tick(&hub).await, "戻ったら撃たない");

            // もう一度トリップし、今度は設定画面を開いた（`status()`）ことで
            // 解除に気づく経路。見張りの周期を待たずに戻る（画面の案内の
            // 「この画面を開き直すとすぐに確認します」の根拠）。
            mock.trip_rest();
            mock.close_streams(1008, "api_key_tripped");
            wait_generation(
                &hub,
                TagClientConnectionState::Unauthorized,
                Some(TagErrorKind::KeyTripped),
            )
            .await;
            mock.set_rest_status(200);
            let status = hub.status().await.unwrap();
            assert!(matches!(status.status, HubStatus::Connected { .. }));
            wait_live(&hub).await;
            assert_eq!(hub.subscription().await.last_error, None);

            hub.inner.subscription.lock().await.stop(None).await;
            server.abort();
        }

        /// 通常の切断（1008 以外）はこれまでどおり `banto-tagclient` の
        /// 再接続に任せ、理由を覚えない。
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn an_ordinary_close_is_left_to_the_client_reconnect() {
            let (mock, server, _endpoint, _settings, hub) = live_hub_for_alpha().await;
            let first = generation_sequence(&hub).await.unwrap();
            mock.close_streams(1000, "");
            // 同じ世代のまま Live に戻る（`banto-tagclient` が張り直す）。
            wait_generation(
                &hub,
                TagClientConnectionState::Reconnecting,
                Some(TagErrorKind::Transport),
            )
            .await;
            wait_live(&hub).await;
            assert_eq!(generation_sequence(&hub).await.unwrap(), first);
            let view = hub.subscription().await;
            assert_eq!(view.last_error, None);
            assert!(!takes_tick(&hub).await);

            hub.inner.subscription.lock().await.stop(None).await;
            server.abort();
        }
    }

    // --- #385 レビュー対応: 世代の張り直し ----------------------------------

    /// 待ち受けの無いポート。`start()` 自体は成功して世代が立ち、ワーカーは
    /// backoff に入る - 「世代を張ったか／据え置いたか」だけを見たいこの節に
    /// はそれで十分（実 Hub は要らない）。
    fn closed_endpoint() -> String {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        endpoint
    }

    const KEYRING_ACCOUNT: &str = "hub:127.0.0.1:0/:inst";

    fn keyring_record(endpoint: &str, selected: &[&str]) -> HubRecord {
        HubRecord {
            endpoint: endpoint.to_owned(),
            installation_id: "inst".to_owned(),
            key_id: None,
            key_name: None,
            keyring_account: KEYRING_ACCOUNT.to_owned(),
            selected_tags: owned(selected),
        }
    }

    /// keyring を持つ実行形態（デスクトップ）相当。`UnavailableKeyStore` では
    /// `rest_client()` が常に `None` を返して世代が立たないため、張り直しの
    /// 検証にはインメモリのキーストアを使う。
    ///
    /// レコードは設定 KV にも書く（`hydrate()` を通る経路のテストのため）。
    /// #383 段階3 P4: 購読の対象は登録済みのタグ（レジストリ）。テストでは
    /// レジストリを差し込まずに集合を直接与える（旗は立てない - 立てる
    /// 経路は `the_pending_flag_rises_only_when_the_wanted_set_changes`）。
    async fn register_for_test(hub: &HubService, names: &[&str]) {
        let mut slot = hub.inner.subscription.lock().await;
        slot.set_registered(owned(names));
        slot.demand_pending = false;
    }

    /// keyring 付きのサービス。`registered` は購読の対象として**登録済み**の
    /// 外部名（#383 段階3 P4。P3 までは記録の選択タグだった）。記録の選択は
    /// 空にする。
    async fn service_with_keyring(
        endpoint: &str,
        registered: &[&str],
    ) -> (SettingsService, HubService) {
        use banto_hub_bootstrap::state::memory::MemoryKeyStore;

        let pool = init_db_memory().await.expect("init_db_memory");
        let settings = SettingsService::new(crate::db::Db::Sqlite(pool));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(KEYRING_ACCOUNT, "bh_abcd1234_opaque-secret")
            .unwrap();
        let hub = HubService::new(
            settings.clone(),
            Arc::clone(&keys) as Arc<dyn KeyStore>,
            HubTlsPolicy::plain_loopback_http_for_dev(),
        )
        .await
        .expect("HubService::new");
        let record = keyring_record(endpoint, &[]);
        settings
            .set(KEY_HUB_RECORD, &serde_json::to_string(&record).unwrap())
            .await
            .unwrap();
        hub.inner.mirror.reset(Some(record));
        register_for_test(&hub, registered).await;
        (settings, hub)
    }

    /// 本番の決まりで、証明書は読まれてはいけない（loopback の http は読む前に断る）。
    struct CertMustNotBeRead;

    impl crate::hub_tls::HubCertReader for CertMustNotBeRead {
        fn read_cert_pem(&self) -> Result<Vec<u8>, String> {
            panic!("a loopback http endpoint must be refused before the certificate is read")
        }
    }

    /// #644 PR3b（オーナー決定 2026-11-13 の 2）: 以前の版で保存した loopback の http の
    /// 記録は、本番の決まりでは使わない。状態・購読・収集の開始は案内を出して止まり、
    /// 記録もキーも書き換えず、Hub へは何も送らない。入力された同じ接続先での「接続」も
    /// 入力欄の横に同じ案内を出して断る（キーを発行しない）。
    #[tokio::test]
    async fn a_saved_loopback_http_record_is_refused_with_the_guidance_and_nothing_is_sent() {
        use crate::hub_tls::LOOPBACK_HTTP_REFUSED;
        use banto_hub_bootstrap::state::memory::MemoryKeyStore;

        // 聞いているだけの相手。1 本でも繋がれば失敗にする。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());

        let pool = init_db_memory().await.expect("init_db_memory");
        let settings = SettingsService::new(crate::db::Db::Sqlite(pool));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(KEYRING_ACCOUNT, "bh_abcd1234_opaque-secret")
            .unwrap();
        let hub = HubService::new(
            settings.clone(),
            Arc::clone(&keys) as Arc<dyn KeyStore>,
            HubTlsPolicy::with_reader(Arc::new(CertMustNotBeRead)),
        )
        .await
        .expect("HubService::new");
        let record = keyring_record(&endpoint, &[]);
        settings
            .set(KEY_HUB_RECORD, &serde_json::to_string(&record).unwrap())
            .await
            .unwrap();
        hub.inner.mirror.reset(Some(record.clone()));
        register_for_test(&hub, &["a"]).await;

        // 状態: 保存済みの接続先は見せたまま、`hub_tls` と案内。
        let view = hub.status().await.expect("status answers with a view");
        assert_eq!(
            view.status,
            HubStatus::Unreachable {
                cause: UnreachableCause::HubTls
            }
        );
        assert_eq!(view.endpoint.as_deref(), Some(endpoint.as_str()));
        assert_eq!(
            view.endpoint_problem.as_deref(),
            Some(LOOPBACK_HTTP_REFUSED)
        );
        assert_eq!(view.subscription.state, "stopped");
        assert_eq!(
            view.subscription.reason.as_deref(),
            Some(LOOPBACK_HTTP_REFUSED)
        );
        assert_eq!(
            serde_json::to_value(&view.status).unwrap(),
            serde_json::json!({"state": "unreachable", "cause": "hub_tls"})
        );

        // 購読の再開・収集の開始も同じ理由で止まる。
        hub.resume().await;
        assert_eq!(
            hub.subscription().await.reason.as_deref(),
            Some(LOOPBACK_HTTP_REFUSED)
        );
        assert!(matches!(
            hub.prepare_collect(vec!["a".to_owned()]).await,
            HubCollectReadiness::Ready { catalog: None }
        ));
        assert_eq!(generation_sequence(&hub).await, None);

        // 同じ接続先で「接続」し直しても、入力欄の横に案内を出して断る。
        match hub.connect(&endpoint).await {
            Err(BantoError::Validation { field_errors }) => {
                assert_eq!(field_errors.len(), 1);
                assert_eq!(field_errors[0].field, "endpoint");
                assert_eq!(field_errors[0].message, LOOPBACK_HTTP_REFUSED);
            }
            other => panic!("connect must be refused: {other:?}"),
        }

        // 記録もキーもそのまま、Hub へは何も届いていない。
        assert_eq!(hub.inner.mirror.current(), Some(record));
        assert_eq!(
            keys.get(KEYRING_ACCOUNT).unwrap().as_deref(),
            Some("bh_abcd1234_opaque-secret")
        );
        assert_eq!(
            listener.accept().map(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "nothing may connect to the saved loopback http endpoint"
        );
    }

    /// #644: 証明書の目印が変われば世代の同一性も変わる（`--renew` の後に張り直す）。
    #[test]
    fn the_pin_marker_is_part_of_the_endpoint_fingerprint() {
        let endpoint = "https://127.0.0.1:8723";
        assert_eq!(
            fingerprint_endpoint_pinned(endpoint, None),
            fingerprint_endpoint(endpoint)
        );
        assert_ne!(
            fingerprint_endpoint_pinned(endpoint, Some(1)),
            fingerprint_endpoint_pinned(endpoint, Some(2))
        );
        assert_ne!(
            fingerprint_endpoint_pinned(endpoint, Some(1)),
            fingerprint_endpoint(endpoint)
        );
    }

    /// 差し替えられる証明書の読み口（#644）。読んだ回数を数える。
    struct SwappableCert {
        pem: std::sync::Mutex<String>,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl SwappableCert {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                pem: std::sync::Mutex::new(Self::fresh_pem()),
                reads: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        fn fresh_pem() -> String {
            rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()])
                .unwrap()
                .cert
                .pem()
        }

        /// `prepare-hub-tls --renew` に当たる。
        fn renew(&self) {
            *self.pem.lock().unwrap() = Self::fresh_pem();
        }

        fn reads(&self) -> usize {
            self.reads.load(Ordering::SeqCst)
        }
    }

    impl crate::hub_tls::HubCertReader for SwappableCert {
        fn read_cert_pem(&self) -> Result<Vec<u8>, String> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(self.pem.lock().unwrap().clone().into_bytes())
        }
    }

    /// pin した https（loopback、閉じたポート）で世代を張り、通信の失敗で再接続を
    /// 続けるところまで待つ。
    async fn pinned_generation_failing_on_transport(
    ) -> (SettingsService, HubService, Arc<SwappableCert>) {
        let cert = SwappableCert::new();
        let (settings, hub) = pinned_generation_failing_on_transport_with(
            HubTlsPolicy::with_reader(Arc::clone(&cert) as Arc<dyn crate::hub_tls::HubCertReader>),
        )
        .await;
        (settings, hub, cert)
    }

    /// [`pinned_generation_failing_on_transport`] の、TLS の決まりを渡す版。
    async fn pinned_generation_failing_on_transport_with(
        tls: HubTlsPolicy,
    ) -> (SettingsService, HubService) {
        use banto_hub_bootstrap::state::memory::MemoryKeyStore;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("https://{}", listener.local_addr().unwrap());
        drop(listener);

        let pool = init_db_memory().await.expect("init_db_memory");
        let settings = SettingsService::new(crate::db::Db::Sqlite(pool));
        let keys = Arc::new(MemoryKeyStore::new());
        keys.set(KEYRING_ACCOUNT, "bh_abcd1234_opaque-secret")
            .unwrap();
        let hub = HubService::new(
            settings.clone(),
            Arc::clone(&keys) as Arc<dyn KeyStore>,
            tls,
        )
        .await
        .expect("HubService::new");
        let record = keyring_record(&endpoint, &[]);
        settings
            .set(KEY_HUB_RECORD, &serde_json::to_string(&record).unwrap())
            .await
            .unwrap();
        hub.inner.mirror.reset(Some(record.clone()));
        register_for_test(&hub, &["a"]).await;
        // 製品では操作の入口（`begin_operation`）が済ませる、起動の初回の整える手順。
        hub.inner.tls.ensure_started(&record.endpoint).await;

        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;
        assert_eq!(
            generation_sequence(&hub).await,
            Some(1),
            "pin した https で張る"
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let failing = hub
                    .inner
                    .subscription
                    .lock()
                    .await
                    .health()
                    .is_some_and(fails_on_transport);
                if failing {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("閉じたポートなので Transport で再接続を続ける");
        (settings, hub)
    }

    /// #1121 PR4a: 見張りは毎周期、利用者の失効の記録を整える手順を走らせ、pin にした
    /// 証明書が使えなくなったら（失効の記録に拇印が足された。PEM も置き場も同じまま）、
    /// 古い pin の世代を止めて理由を出す。置き場が直れば（作り直し）、次の周期で張りに行く。
    ///
    /// 反証: `pin_moved_from` が「使える証明書が無い」を `false` にすると、失効した証明書を
    /// pin にした世代が残る。
    #[tokio::test]
    async fn the_supervisor_drops_a_generation_whose_only_pin_was_revoked() {
        use crate::hub_tls::fake::{thumbprint, usable, FakePlaces};

        let pem = SwappableCert::fresh_pem();
        let places = FakePlaces::new();
        places.set_user(usable(&pem));
        let (_settings, hub) =
            pinned_generation_failing_on_transport_with(places.desktop_policy()).await;
        assert_eq!(places.calls().reconcile, 1, "起動の初回");

        // 何も変わっていない周期: 整える手順は走るが、張り直さない。
        hub.supervise_once().await;
        assert_eq!(places.calls().reconcile, 2, "周期ごとに走らせる");
        assert_eq!(
            generation_sequence(&hub).await,
            Some(1),
            "同じ pin なら据え置く"
        );

        // Hub のデスクトップ版が露出を見て、失効の記録に書いた。
        places.revoke_in_user_record(thumbprint(&pem));
        hub.supervise_once().await;
        assert_eq!(
            generation_sequence(&hub).await,
            None,
            "失効した証明書を pin にした世代は残さない"
        );
        let reason = hub.subscription().await.reason.unwrap_or_default();
        assert!(reason.contains("失効している"), "{reason}");
        let view = hub.status().await.expect("status");
        assert_eq!(
            view.status,
            HubStatus::Unreachable {
                cause: UnreachableCause::HubTls
            }
        );
        assert!(
            view.tls_warnings.iter().any(|w| w.contains("失効している")),
            "{:?}",
            view.tls_warnings
        );
        assert_eq!(
            serde_json::to_value(&view).unwrap()["tlsWarnings"],
            serde_json::json!(view.tls_warnings)
        );
        // ポーリングの応答（ネットワークを叩かない `subscription()`）も同じ警告を持つ。
        let polled = hub.subscription().await;
        assert_eq!(polled.tls_warnings, view.tls_warnings);
        assert_eq!(
            serde_json::to_value(&polled).unwrap()["tlsWarnings"],
            serde_json::json!(view.tls_warnings)
        );

        // 作り直した証明書は記録に無い: 次の周期で、新しい pin で Hub へ掛けにいく（この
        // 試験の Hub は閉じたポートなので、理由は「未接続」になる）。
        places.set_user(usable(&SwappableCert::fresh_pem()));
        hub.supervise_once().await;
        assert_eq!(
            hub.subscription().await.reason.as_deref(),
            Some(REASON_NOT_CONNECTED)
        );
    }

    async fn generation_pin_marker(hub: &HubService) -> Option<u64> {
        hub.inner
            .subscription
            .lock()
            .await
            .generation
            .as_ref()
            .and_then(|generation| generation.pin_marker)
    }

    /// #644（Codex P1）: 収集中に管理者が `prepare-hub-tls --renew` で証明書を作り直すと、
    /// 古い pin の世代は `Transport` で再接続を続けるだけで自力では戻らない。見張りは
    /// 「再接続中」の世代を backoff に任せて起こさないが、pin の目印が変わっていれば、
    /// 操作なしの 1 周期で `resume_locked` へ進み（catalog を新しい pin で読み直して）
    /// 張り直しに行く。この試験の Hub は閉じたポートなので、進んだ先の catalog は
    /// 到達できず世代は止まる（Hub が戻っていれば `reconcile_generation` が新しい目印で
    /// 張り直す - `a_renewed_pin_rebuilds_the_generation_on_reconcile`）。
    ///
    /// 反証: 見張りの pin の確かめを外すと、証明書を作り直しても世代は残ったまま
    /// （catalog も読み直さない）。
    #[tokio::test]
    async fn the_supervisor_follows_a_renewed_pin_while_the_generation_reconnects() {
        let (_settings, hub, cert) = pinned_generation_failing_on_transport().await;

        // 目印が同じ: 証明書を 1 回読んで確かめるだけで、張り直さない（無駄に再購読しない）。
        let before = cert.reads();
        hub.supervise_once().await;
        assert_eq!(
            generation_sequence(&hub).await,
            Some(1),
            "同じ pin なら据え置く"
        );
        assert_eq!(
            cert.reads(),
            before + 1,
            "確かめに 1 回だけ読む（catalog は読まない）"
        );

        // 作り直す: 操作なしの見張りの 1 周期で catalog を読み直しに行く。
        cert.renew();
        let before = cert.reads();
        hub.supervise_once().await;
        assert!(
            cert.reads() >= before + 2,
            "確かめと catalog の読み直しで新しい証明書を読む"
        );
        assert_eq!(
            generation_sequence(&hub).await,
            None,
            "古い pin の世代は残さない（Hub が閉じているので止まる）"
        );
        assert_eq!(
            hub.subscription().await.reason.as_deref(),
            Some(REASON_NOT_CONNECTED)
        );
    }

    /// #644: 証明書が作り直されたら、同じ接続先・同じタグでも突き合わせで張り直し、
    /// 新しい世代は新しい目印を持つ。同じ証明書なら据え置く。
    #[tokio::test]
    async fn a_renewed_pin_rebuilds_the_generation_on_reconcile() {
        let (_settings, hub, cert) = pinned_generation_failing_on_transport().await;
        let first = generation_pin_marker(&hub).await;
        assert!(first.is_some());

        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;
        assert_eq!(
            generation_sequence(&hub).await,
            Some(1),
            "同じ pin なら据え置く"
        );

        cert.renew();
        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;
        assert_eq!(
            generation_sequence(&hub).await,
            Some(2),
            "新しい pin で張り直す"
        );
        let second = generation_pin_marker(&hub).await;
        assert!(second.is_some());
        assert_ne!(first, second);
    }

    /// 通信の失敗で再接続を続けている（`Live` でなく、直近の失敗が `Transport`）世代か。
    /// TLS の検証の失敗も `banto-tagclient` では `Transport` になる。試験が「閉じたポートへ
    /// 再接続を続けている」ところまで待つのに使う。
    fn fails_on_transport(health: GenerationHealth) -> bool {
        health.state != TagClientConnectionState::Live
            && health.last_error == Some(TagErrorKind::Transport)
    }

    async fn generation_sequence(hub: &HubService) -> Option<usize> {
        hub.inner
            .subscription
            .lock()
            .await
            .generation
            .as_ref()
            .map(|generation| generation.sequence)
    }

    /// 同じ接続先・同じ要求集合なら張り直さない。
    #[tokio::test]
    async fn identical_requests_keep_the_generation() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &["a"]).await;
        let connected = HubStatus::Connected { tag_count: 1 };

        hub.reconcile_with(&connected, Trigger::Observe).await;
        let first = generation_sequence(&hub).await.expect("世代が立つ");

        hub.reconcile_with(&connected, Trigger::Observe).await;
        assert_eq!(generation_sequence(&hub).await, Some(first));
    }

    /// `connect` / `adopt_manual_key` の後は、同一性が一致していても新しい
    /// キーで張り直す（Copilot F3）。
    #[tokio::test]
    async fn a_credentials_change_restarts_the_generation_despite_an_identical_fingerprint() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &["a"]).await;
        let connected = HubStatus::Connected { tag_count: 1 };

        hub.reconcile_with(&connected, Trigger::Observe).await;
        let first = generation_sequence(&hub).await.expect("世代が立つ");

        hub.reconcile_with(&connected, Trigger::CredentialsChanged)
            .await;
        assert_eq!(
            generation_sequence(&hub).await,
            Some(first + 1),
            "接続先もタグも同じでも、キーが変わったなら張り直す"
        );
    }

    /// 見張りのティックがユーザー操作に割り込んでも、**保存した変更が
    /// 黙って消えない**（#385 レビュー第5巡 A。#383 段階3 P4 で、当時の
    /// 「選択の保存」の代わりに移行前の選択の消去で確かめる）。
    ///
    /// 直列化が無いと次の順序で消える: 設定を変える操作が写しを更新
    /// （`dirty`）→ `flush()` の前に見張りの `hydrate()` が**古い DB の値**で
    /// 写しを置き換えて `dirty` を落とす → `flush()` は「変更なし」と見て
    /// 何も書かずに成功を返す。
    ///
    /// 接続先は解釈できない綴りにしてあるので、どちらの経路も
    /// `refresh_catalog()` が即 `Err` になりネットワークを触らない - 見たい
    /// のは設定の読み書きの競合だけ。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_supervisor_tick_never_swallows_a_saved_selection() {
        let (settings, hub) = service_with_keyring("https://example.test", &["a"]).await;

        for round in 0..5 {
            // 移行前の選択がある記録を設定 KV に置き直す（毎回消すため）。
            let seeded = keyring_record("https://example.test", &[&format!("tag{round}")]);
            settings
                .set(KEY_HUB_RECORD, &serde_json::to_string(&seeded).unwrap())
                .await
                .unwrap();
            let writer = hub.clone();
            let supervisor = hub.clone();
            // 見張りのティックと消去を本当に同時に走らせる。
            let (result, _) = tokio::join!(
                async move { writer.clear_legacy_selection().await },
                async move {
                    let _ = supervisor.resume_inner().await;
                }
            );
            result.expect("消去は成功する");

            let stored: HubRecord =
                serde_json::from_str(&settings.get(KEY_HUB_RECORD).await.unwrap().unwrap())
                    .unwrap();
            assert!(
                stored.selected_tags.is_empty(),
                "第{round}回: 見張りの hydrate が消去を上書きしてはいけない"
            );
        }
    }

    /// 直列化そのものを決定的に固定する: **ある操作が hydrate〜flush の
    /// 途中である間、見張りのティックは進めない**。
    ///
    /// 上のテストは「同時に走らせても結果が壊れない」という利用者から見た
    /// 保証だが、割り込みの窓が開くかどうかはタイミング次第で、失敗を必ず
    /// 捕まえられるとは限らない。こちらは操作ロックを外から握ることで
    /// 「操作の途中」を作り出し、見張りが待たされること自体を見る。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_operation_in_flight_blocks_the_supervisor_tick() {
        let (_settings, hub) = service_with_keyring("https://example.test", &["a"]).await;

        // 「誰かが hydrate〜flush の途中」の状態を作る。
        let held = hub.inner.operation.lock().await;
        let mut ticking = tokio::spawn({
            let hub = hub.clone();
            async move {
                let _ = hub.resume_inner().await;
            }
        });

        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut ticking)
                .await
                .is_err(),
            "操作の途中は見張りが hydrate まで進めない（ここで進めると保存が消える）"
        );

        drop(held);
        tokio::time::timeout(Duration::from_secs(2), ticking)
            .await
            .expect("操作が終われば見張りは進む")
            .unwrap();
    }

    /// 見張りは何度 `resume()` しても 1 本だけ（clone 越しでも増えない）。
    #[tokio::test]
    async fn resume_starts_at_most_one_supervisor_task() {
        let (_settings, hub) = service().await;
        hub.resume().await;
        hub.resume().await;
        assert_eq!(hub.inner.supervisor_spawns.load(Ordering::SeqCst), 1);

        // clone は同じ `HubInner` を共有するので、そちらから呼んでも増えない。
        hub.clone().resume().await;
        assert_eq!(hub.inner.supervisor_spawns.load(Ordering::SeqCst), 1);
    }

    /// 見張りは保存済みレコードが無ければ何もしない（ネットワークも叩かない）。
    #[tokio::test]
    async fn the_supervisor_does_nothing_without_a_record() {
        let (_settings, hub) = service().await;
        hub.supervise_once().await;
        assert_eq!(hub.subscription().await.state, "stopped");
    }

    /// **写しが空 = 未設定、とは限らない。** 起動時の `hydrate()` が失敗
    /// （設定 DB の一時的な読み取り失敗など）しても写しは空のままなので、
    /// 写しだけを見て諦めると毎周期ここで止まり、**保存済みの購読が二度と
    /// 再開されない**。レコードの有無を判断する前に hydrate する。
    #[tokio::test]
    async fn the_supervisor_hydrates_before_concluding_there_is_no_record() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &["a"]).await;
        // 設定 DB にはレコードがあるのに写しは空 = 起動時 hydrate が失敗した形。
        hub.inner.mirror.reset(None);
        assert_eq!(
            hub.subscription().await.reason.as_deref(),
            Some(REASON_NOT_STARTED),
            "まだ一度も突き合わせていない"
        );

        hub.supervise_once().await;

        assert!(
            hub.inner.mirror.current().is_some(),
            "写しを見て諦めず、hydrate してから判断する"
        );
        assert_eq!(
            hub.subscription().await.reason.as_deref(),
            Some(REASON_NOT_CONNECTED),
            "そのまま再開まで進む（接続先は到達不能なので未接続の理由になる）"
        );
    }

    #[tokio::test]
    async fn a_view_without_a_subscription_is_stopped_and_carries_no_key() {
        let (_settings, hub) = service().await;
        let view = hub.status().await.unwrap();
        assert_eq!(view.status, HubStatus::NotConfigured);
        assert_eq!(view.subscription.state, "stopped");
        assert_eq!(
            view.subscription.reason.as_deref(),
            Some(REASON_NOT_CONFIGURED)
        );
        assert!(view.subscription.values.is_empty());

        let json = serde_json::to_value(&view).unwrap();
        let subscription = json
            .get("subscription")
            .expect("HubView に subscription が入る");
        for field in [
            "state",
            "reason",
            "subscribedCount",
            "unresolved",
            "unsupported",
            "lastError",
            "lastValueAt",
            "values",
        ] {
            assert!(
                subscription.get(field).is_some(),
                "{field} が camelCase で出る"
            );
        }
        let raw = serde_json::to_string(&view).unwrap();
        assert!(!raw.contains("\"key\""), "平文キーの欄は存在しない: {raw}");
    }

    /// 起動時 resume は保存済みレコードが無ければ何もせず、失敗しても
    /// 呼び出し元へ伝播しない（起動を止めない）。
    #[tokio::test]
    async fn resume_is_a_no_op_without_a_record_and_never_propagates_failure() {
        let (_settings, hub) = service().await;
        hub.resume().await;
        assert_eq!(hub.subscription().await.state, "stopped");
    }

    // --- 終了時の後始末（R1-C の前提） --------------------------------------

    /// 世代を持った状態で [`HubService::shutdown`] すると、**世代が落ち**、
    /// 停止理由が「終了中」になる。
    #[tokio::test]
    async fn shutdown_drops_the_subscription_generation() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &["a"]).await;
        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;
        assert_eq!(
            generation_sequence(&hub).await,
            Some(1),
            "前提: 世代が 1 本立っている"
        );

        hub.shutdown().await;

        assert_eq!(generation_sequence(&hub).await, None, "世代が落ちる");
        let view = hub.subscription().await;
        assert_eq!(view.state, "stopped");
        assert_eq!(
            view.reason.as_deref(),
            Some(REASON_SHUTTING_DOWN),
            "終了中であることが理由に出る（環境が直れば戻る停止と混ぜない）"
        );
    }

    /// **操作ロックが他に握られていても、待たずに完了する**（#383 R1-C の
    /// 前提でいちばん大事な性質）。`connect` は 60 秒の上限を持ったまま操作
    /// ロックを握るので、ここで待つとウィンドウを閉じてから最大 1 分
    /// プロセスが残る。
    ///
    /// 時計は止めてある（`pause`）ので**実時間は待たない** - `shutdown()` が
    /// 誤って操作ロックを待つように退行すると、ランタイムが暇になって時計が
    /// 飛び、下の `timeout` が `Err` になって落ちる。DB を触るのは
    /// `service_with_keyring` までで、そこは pause の前に済ませてある
    /// （`drive_until_the_hub_is_reached` の doc にある sqlx プールの罠を
    /// 踏まないため）。
    #[tokio::test]
    async fn shutdown_does_not_wait_for_the_operation_lock() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &["a"]).await;
        hub.reconcile_with(&HubStatus::Connected { tag_count: 1 }, Trigger::Observe)
            .await;
        // 「いま `connect` が Hub の応答を待っている」状態を作る。
        let held = hub.inner.operation.lock().await;

        tokio::time::pause();
        tokio::time::timeout(HUB_MUTATING_TIMEOUT, hub.shutdown())
            .await
            .expect("操作ロックの解放を待たずに完了する");

        assert_eq!(
            generation_sequence(&hub).await,
            None,
            "操作ロックを取れなくても、購読ロックだけで世代は止める"
        );
        drop(held);
    }

    /// **競合そのものの固定**（#396 のレビュー A）: 操作ロックを待っていた
    /// 公開操作は、ロックが空いたとき**終了処理の後**に動き出す。そこで
    /// 新しく Hub を叩き始めないこと。
    ///
    /// 手順は指摘どおり: ①ロックを保持 →②公開操作をロック待ちにする →
    /// ③`shutdown()` →④ロックを解放 →⑤ Hub への往復が始まらないことを見る。
    /// 観測は「接続が来たら記録する」[`silent_hub`]（accept だけして黙る
    /// リスナ）で行う - 応答しない相手なので、もし始まってしまえば接続だけは
    /// 必ず届く。
    ///
    /// **写しは記録を持ったままにしてある**（ここで `reset(None)` すると、
    /// 守りが無くても `status()` が「未設定」で早期 return してしまい、
    /// Hub まで行かない ＝ テストが退行を検出できなくなる）。
    #[tokio::test]
    async fn an_operation_waiting_on_the_operation_lock_does_not_start_after_shutdown() {
        let (endpoint, silent, mut reached) = silent_hub().await;
        let (_settings, hub) = service_with_keyring(&endpoint, &["alpha"]).await;

        // ① 「`connect` が Hub の応答を 60 秒待っている」状態に相当。
        let held = hub.inner.operation.lock().await;
        // ② 公開操作をロック待ちにする。
        let waiting = tokio::spawn({
            let hub = hub.clone();
            async move { hub.status().await }
        });
        // ③ 終了処理。ロックの解放を待たずに完了する。
        hub.shutdown().await;
        // ④ ここで初めて、待っていた操作が動き出せるようになる。
        drop(held);

        let result = waiting.await.expect("join");

        // ⑤ 動き出した先で、新しい仕事を始めていないこと。
        let err = result.expect_err("終了中に始まる操作は断る");
        assert!(
            err.to_string().contains("終了"),
            "断った理由が「終了中」だと分かる: {err}"
        );
        assert!(
            reached.try_recv().is_err(),
            "shutdown の後に Hub への接続が始まらない"
        );
        silent.abort();
    }

    /// [`HubService::supervise_once`] 版の同じ競合（#396 のレビュー A）。
    /// 見張りは公開操作と違って**何も返さない**ので、退行は「やってしまった
    /// こと」の跡で見る:
    ///
    /// * **設定 DB**: 写しを空にしておくと、`hydrate` が走れば DB のレコードで
    ///   埋め直される。空のままなら読んでいない。
    /// * **Hub**: [`silent_hub`] に接続が届かないこと。
    #[tokio::test]
    async fn a_supervisor_tick_waiting_on_the_operation_lock_does_nothing_after_shutdown() {
        let (endpoint, silent, mut reached) = silent_hub().await;
        let (_settings, hub) = service_with_keyring(&endpoint, &["alpha"]).await;
        // 設定 DB にはレコードがあるが、写しは空 - `hydrate` が走れば埋まる。
        hub.inner.mirror.reset(None);

        let held = hub.inner.operation.lock().await;
        let tick = tokio::spawn({
            let hub = hub.clone();
            async move { hub.supervise_once().await }
        });
        hub.shutdown().await;
        drop(held);
        tick.await.expect("join");

        assert!(
            hub.inner.mirror.current().is_none(),
            "shutdown の後に設定DBを読み直さない"
        );
        assert!(
            reached.try_recv().is_err(),
            "shutdown の後に Hub への接続が始まらない"
        );
        assert_eq!(generation_sequence(&hub).await, None, "世代も張り直さない");
        silent.abort();
    }

    /// [`HubService::shutdown`] の後は `resume()` が**見張りを起こさない**
    /// （終了処理が閉じたものを、終了中に立て直さない）。
    #[tokio::test]
    async fn resume_after_shutdown_does_not_start_the_supervisor() {
        let (_settings, hub) = service_with_keyring(&closed_endpoint(), &["a"]).await;
        hub.shutdown().await;

        hub.resume().await;

        assert_eq!(
            hub.inner.supervisor_spawns.load(Ordering::SeqCst),
            0,
            "見張りは spawn されない"
        );
        assert_eq!(
            generation_sequence(&hub).await,
            None,
            "その場の張り直しも起きない"
        );
    }

    #[tokio::test]
    async fn the_unavailable_key_store_refuses_to_write_but_reads_as_empty() {
        let store = UnavailableKeyStore;
        assert_eq!(store.get("hub:x:1:y").unwrap(), None);
        assert_eq!(
            store.set("hub:x:1:y", "secret").unwrap_err().kind(),
            BootstrapErrorKind::KeyStore
        );
        store.delete("hub:x:1:y").unwrap();
    }

    mod squat_scenarios;
}
