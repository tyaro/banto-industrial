//! 出来事・欠け・外の書き手の履歴の型と、誤り。

use banto_instance_lock::OwnerInfo;
use banto_tstore::LocalDate;
use thiserror::Error;

/// 受ける時刻の範囲（0001-01-02 から 9999-12-31 の UTC の 0 時まで）。どの時差でも日付が
/// 4 桁の年の `YYYYMMDD` に収まる。
pub(super) const TIME_RANGE_MS: std::ops::RangeInclusive<i64> =
    -62_135_510_400_000..=253_402_214_400_000;

pub(super) fn check_time(what: &str, ms: i64) -> Result<(), String> {
    if TIME_RANGE_MS.contains(&ms) {
        Ok(())
    } else {
        Err(format!("{what} が扱える範囲の外です: {ms}"))
    }
}

/// 出来事の大きな分類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventCategory {
    /// 収集の開始と停止・接続の切断と復帰。
    Collection,
    /// 上下限の超過と復帰。
    Threshold,
    /// 人のメモ。
    Note,
    /// 警報サーバーの警報。
    Alarm,
    /// 帳票の知らせ。
    Report,
    /// 置き場そのもの（締める処理・異常終了）。
    Store,
}

impl EventCategory {
    pub(super) const ALL: [Self; 6] = [
        Self::Collection,
        Self::Threshold,
        Self::Note,
        Self::Alarm,
        Self::Report,
        Self::Store,
    ];

    /// DB に書く名前。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Collection => "collection",
            Self::Threshold => "threshold",
            Self::Note => "note",
            Self::Alarm => "alarm",
            Self::Report => "report",
            Self::Store => "store",
        }
    }

    pub(super) fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == s)
    }
}

/// 出来事の中身（1 つの版の分）。[`EventBody::new`] で作り、要る欄だけ入れる。
#[derive(Debug, Clone, PartialEq)]
pub struct EventBody {
    pub category: EventCategory,
    /// 細かい種類（書き手が決める。空は断る）。
    pub kind: String,
    /// 起きた時刻（UTC の epoch ミリ秒）。
    pub time_ms: i64,
    /// 期間があるときの終わり。時計が戻ることがあるので、`time_ms` より前でも受ける。
    pub end_ms: Option<i64>,
    pub tag_key: Option<String>,
    /// その時の名前（後で改名されても変えない）。
    pub tag_name: Option<String>,
    pub connection_key: Option<String>,
    pub connection_name: Option<String>,
    pub level: Option<String>,
    /// 有限でない値（NaN・±∞）は値なしとして書く。
    pub value: Option<f64>,
    /// 有限でない値は値なしとして書く。
    pub limit_value: Option<f64>,
    pub unit: Option<String>,
    /// 人が読む文。
    pub text: Option<String>,
    pub actor_uid: Option<String>,
    pub actor_name: Option<String>,
    /// 書き手ごとの細かい項目。
    pub payload: Option<serde_json::Value>,
    /// 内部の詳しい理由。画面・API・Parquet のどれにも出さない。
    pub internal_detail: Option<String>,
}

impl EventBody {
    /// 必須の欄だけの中身。
    pub fn new(category: EventCategory, kind: impl Into<String>, time_ms: i64) -> Self {
        Self {
            category,
            kind: kind.into(),
            time_ms,
            end_ms: None,
            tag_key: None,
            tag_name: None,
            connection_key: None,
            connection_name: None,
            level: None,
            value: None,
            limit_value: None,
            unit: None,
            text: None,
            actor_uid: None,
            actor_name: None,
            payload: None,
            internal_detail: None,
        }
    }

    fn check(&self) -> Result<(), String> {
        if self.kind.is_empty() {
            return Err("kind が空です".into());
        }
        check_time("time_ms", self.time_ms)?;
        self.end_ms.map_or(Ok(()), |ms| check_time("end_ms", ms))
    }
}

/// 新しい出来事（版 1）。
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    /// 書き手（[`super::LOCAL_PRODUCER`] か、[`super::EventStore::register_producer`] で足したもの）。
    pub producer: String,
    /// 書き手の側の id。同じ出来事を送り直すときは同じにする。
    pub producer_event_id: String,
    pub body: EventBody,
}

impl NewEvent {
    /// 中身だけで分かる誤り（空の id・扱えない時刻）。書くときにも同じ確かめをする。外の書き手の
    /// 引き取りは、先にこれを見て、書けない分を同じ [`FeedCommit`] の `gaps` に入れられる。
    pub fn check(&self) -> Result<(), EventRejection> {
        if self.producer_event_id.is_empty() {
            return Err(EventRejection::Invalid("producer_event_id が空です".into()));
        }
        self.body.check().map_err(EventRejection::Invalid)
    }
}

/// 出来事を直す（次の版を足す）。
#[derive(Debug, Clone, PartialEq)]
pub struct EventRevision {
    pub event_id: String,
    /// 呼ぶ側が見ていた版。今の最新でなければ断る。
    pub base_revision: i64,
    /// この操作の id。送り直しの見分けに使う。前の版と同じでも、操作ごとに新しくしてもよい。
    pub producer_event_id: String,
    /// 新しい版の中身の全部。`time_ms`・`end_ms`・`category` が前の版と違えば断る。
    pub body: EventBody,
}

/// 出来事を取り消す（取り消しの版を足す。中身は前の版を写し、人だけを入れ替える）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventVoid {
    pub event_id: String,
    /// 呼ぶ側が見ていた版。今の最新でなければ断る。
    pub base_revision: i64,
    /// この操作の id（[`EventRevision::producer_event_id`] と同じ）。
    pub producer_event_id: String,
    pub actor_uid: Option<String>,
    pub actor_name: Option<String>,
}

/// 置き場に在る版。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appended {
    pub event_id: String,
    pub revision: i64,
    pub seq: i64,
    pub day: LocalDate,
    /// 同じ鍵・同じ中身が既に在り、何も書かなかった。
    pub duplicate: bool,
}

/// 出来事 1 件を断った理由。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EventRejection {
    #[error("同じ鍵の出来事が違う中身で既にあります（{event_id} の版 {revision}）")]
    Conflict { event_id: String, revision: i64 },
    #[error("登録されていない書き手です: {0}")]
    UnknownProducer(String),
    #[error("出来事の中身が正しくありません: {0}")]
    Invalid(String),
}

/// 欠けの理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapReason {
    /// 書くのが間に合わず捨てた。
    Dropped,
    /// 異常終了で、残っていない出来事があるか分からない。
    Unobserved,
    /// 相手の保持を過ぎていた。
    RetentionExpired,
    /// 相手の履歴が作り直された。
    HistoryRecreated,
    /// 引き取りで出来事が断られた（1 件ごと。id と理由は DB に残る）。
    Rejected,
}

impl GapReason {
    const ALL: [Self; 5] = [
        Self::Dropped,
        Self::Unobserved,
        Self::RetentionExpired,
        Self::HistoryRecreated,
        Self::Rejected,
    ];

    /// DB に書く名前。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dropped => "dropped",
            Self::Unobserved => "unobserved",
            Self::RetentionExpired => "retention_expired",
            Self::HistoryRecreated => "history_recreated",
            Self::Rejected => "rejected",
        }
    }

    pub(super) fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == s)
    }
}

/// 欠けの範囲（両端を含む）。順が逆なら、早い方から遅い方までとして書く。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapRange {
    /// 時刻が分かる。日の範囲は書いた時点の時差で決める。
    Time { from_ms: i64, to_ms: i64 },
    /// 通番しか分からない。日の範囲は呼ぶ側が前後の出来事で挟む（event-store-design §3.2）。
    Days {
        first_day: LocalDate,
        last_day: LocalDate,
        seq: Option<(i64, i64)>,
    },
}

/// 欠け 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGap {
    pub producer: String,
    pub reason: GapReason,
    pub range: GapRange,
    /// 欠けた件数（分かるとき）。
    pub count: Option<i64>,
}

/// 開いている、外の書き手の履歴。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedState {
    pub feed_id: i64,
    pub producer: String,
    /// 相手の履歴の id。
    pub history_id: String,
    /// 取り込み終えた通番。
    pub cursor: Option<i64>,
    pub started_at_ms: i64,
    pub complete_through_day: Option<LocalDate>,
}

/// 外の書き手から取った 1 回分。全部を 1 つのトランザクションで確定する。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FeedCommit {
    pub events: Vec<NewEvent>,
    /// 取り込み終えた通番（`None` は変えない）。今より前へは戻せない。
    pub cursor: Option<i64>,
    /// 取り終えた日（`None` は変えない）。今より前の日は無視し、今日以降は断る。
    /// 書き手の履歴に今日以降の日（時計が先へ飛んでいたときの誤り）が入っていれば、この日に直す。
    pub complete_through_day: Option<LocalDate>,
    pub gaps: Vec<NewGap>,
}

/// 出来事の置き場の誤り。
#[derive(Debug, Error)]
pub enum EventStoreError {
    /// ほかのプロセス（か、このプロセスの別の口）が同じ正本を開いている。
    #[error("出来事の置き場は既に使用中です（owner: {owner:?}）")]
    AlreadyOpen { owner: Option<OwnerInfo> },
    #[error("出来事の置き場の形式の版 {found} は扱えません（扱えるのは {supported}）")]
    UnsupportedVersion { found: i64, supported: i64 },
    /// 壊れている、または出来事の置き場ではない。作り直さない。
    #[error("出来事の置き場が壊れています: {0}")]
    Corrupt(String),
    #[error("出来事の置き場を読み書きできません: {0}")]
    Storage(String),
    #[error("出来事の置き場は閉じています")]
    Closed,
    #[error(transparent)]
    Rejected(#[from] EventRejection),
    #[error("出来事がありません: {0}")]
    NotFound(String),
    /// 呼ぶ側が見ていた版の後に、別の版が足されている。
    #[error("出来事が先に直されています（今の版は {latest}）")]
    Stale { latest: i64 },
    #[error("取り消された出来事は直せません")]
    Voided,
    #[error("出来事の時刻は変えられません")]
    TimeChanged,
    #[error("出来事の分類は変えられません")]
    CategoryChanged,
    /// 出来事のほか（欠け・履歴・書き手・時計）の値の誤り。
    #[error("渡された値が正しくありません: {0}")]
    InvalidInput(String),
    /// その履歴は無いか、閉じている。
    #[error("開いている履歴がありません: {0}")]
    FeedNotOpen(i64),
    /// その書き手の別の履歴が開いている。先に閉じる。
    #[error("別の履歴が開いています: {history_id}")]
    AnotherFeedOpen { feed_id: i64, history_id: String },
    #[error("カーソルは戻せません（今は {current}、渡されたのは {given}）")]
    CursorWentBack { current: i64, given: i64 },
}

impl From<sqlx::Error> for EventStoreError {
    fn from(err: sqlx::Error) -> Self {
        const SQLITE_CORRUPT: i64 = 11;
        const SQLITE_NOTADB: i64 = 26;
        match &err {
            sqlx::Error::PoolClosed => Self::Closed,
            sqlx::Error::ColumnDecode { .. } => Self::Corrupt(err.to_string()),
            // 拡張の番号の下 8 ビットが元の番号。
            sqlx::Error::Database(db)
                if db
                    .code()
                    .and_then(|code| code.parse::<i64>().ok())
                    .is_some_and(|code| matches!(code & 0xff, SQLITE_CORRUPT | SQLITE_NOTADB)) =>
            {
                Self::Corrupt(err.to_string())
            }
            _ => Self::Storage(err.to_string()),
        }
    }
}
