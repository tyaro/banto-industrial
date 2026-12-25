//! 履歴の口と古い順の追いつきの口（P4c-2、設計 §6「P4c-2 で決めたこと」・§7.3）。
//!
//! | 口 | 認証 | 中身 |
//! | --- | --- | --- |
//! | `GET /api/v1/alarms/history` | `alarm.read`（API キーかログインのセッション） | 画面の履歴。絞り込んで**新しい順** |
//! | `GET /api/v1/alarms/events` | `alarm.read` | 記録計（ヒストリアン）の追いつき。**古い順**、欠けと作り直しを区別して返す |
//!
//! ## 履歴（新しい順）
//!
//! クエリ: `from`・`to`（UNIX エポックのミリ秒。壁時計の時刻 `wall_time_ms` が `from` 以上
//! `to` 未満）・`kind`（種類の名前をカンマで区切る。[`store::EVENT_KINDS`] のどれか）・
//! `alarm`（警報の id）・`project`（イベントが属する Project の id。所属なし・不明〔`null`〕の
//! 行は合わない）・`label.<キー>`・`label_missing`（分類キー。下の「分類キー」）・`before`（この通番より古いもの。続きのカーソル）・`limit`（既定
//! [`DEFAULT_LIMIT`]・最大 [`MAX_LIMIT`]）。並びは通番の降順（確定の順）。
//!
//! 応答: `{"history_id", "events": [...], "next_before": <通番> | null}`。`next_before` は
//! 絞り込みに合うもっと古いイベントがあるときだけ付き、そのまま `before` に渡す。
//!
//! ## イベントの所属（P5b、設計 §6「P5b で決めたこと」）
//!
//! 両方の口の各イベントに `project_id`・`project_revision`（そのイベントが起きたときに判定して
//! いた定義の Project と revision。[`store::EventProject`]）が付く。警報の id は Project の中で
//! だけ一意で、別の Project への引き継ぎ（`projectTakenOver`）の後は同じ id でも別の警報なので、
//! 取り手は `(project_id, alarm_id)` で警報を区別する。絞り込み・期間・ページングで引き継ぎの
//! イベントが外れても、各イベントだけで判定できる。`null` は所属なし（未適用の間）か不明
//! （この欄を足す前の行）で、今の Project のものとみなしてはいけない。
//!
//! ## 分類キー（#1620・#1659）
//!
//! `label.<キー>=<値>` は、イベントの `labels`（書いた時点の定義の値）で絞る。値は URL
//! デコードの後の完全一致。`label_missing=<キー>` はそのキーの無い行（`labels` が `null` の
//! 行も）に合う。同じキーの指定（値どうし・値と `label_missing`）は OR、別のキーは AND
//! （カンマ区切りにはしない: 値にカンマを使えるため）。`label_missing` が無ければ、`labels` が
//! `null` の行と、そのキーの無い行は合わない。キーや値の形が違う・条件（`label_missing` も
//! 数える）が合計 [`MAX_LABEL_CONDITIONS`] 個を超えるときは 400。キー `class` は索引で引く
//! （[`store::read_history`]）。追いつきの口は絞らない（通番の欠けを見分けるため）。
//!
//! ## 追いつき（古い順）
//!
//! クエリ: `after=<履歴の id>:<通番>`（無ければ今の履歴の最初から）・`limit`（同じ上限）。
//!
//! 応答: `{"history_id", "reset", "reset_reason", "gap", "events": [...], "next", "more"}`。
//!
//! - `events`: 通番の昇順。列は `events` の表の全部（[`store::HistoryEvent`]）。
//! - `next`: 次の `after`（`<履歴の id>:<通番>`）。取り手はイベントの保存とこのカーソルの
//!   更新を 1 つのトランザクションで確定する（§7.3 a′ の契約）。
//! - `more`: まだ続きがある（すぐ次を読んでよい）。`next` の通番が同じ読みの時点の振った
//!   最大に届いていなければ `true`（行が尽きても末尾が消えていれば `true` で、次の呼び出しが
//!   末尾の `gap` を返す）。取り手は `more` に従うだけで先頭・途中・末尾の欠けを全部受け取る。
//! - `gap`: `{"from", "to"}`。カーソルの次から最初に返すイベントの前までの通番が消えて
//!   いた（保持・件数の上限で消した）。取り手はこの範囲を欠けとして記録する。欠けの
//!   判定は [`store::read_events_after`]（`sqlite_sequence` の振った最大と、通番が 1 から
//!   欠けずに振られること）。
//! - `reset`: `true` なら続けられない。`reset_reason` は `history_changed`（カーソルの
//!   履歴の id が今と違う: DB の作り直し・置き換え・`restore` での復元〔[`crate::restore`]
//!   が履歴の id を新しくする〕）か `cursor_ahead`（同じ履歴の id でまだ振っていない通番:
//!   サポートしない手のコピーで古い控えに戻したなど。一部しか検知できない）。このとき `events` は**今の履歴の
//!   最初から**返し（今の履歴で既に消えた分は `gap`）、`next` は今の履歴の id で付く。
//!   取り手は前の履歴の取り込みを閉じ（その先を欠けとして記録し）、新しい履歴として
//!   取り込みを続ける。
//!
//! 欠けは同じ履歴の中の連続の切れ目、作り直しは履歴そのものの切れ目で、`gap` と `reset` は
//! 別の欄なので取り手は区別できる。
//!
//! 不正なクエリ（形の違う `after`・数字でない通番・負の数・上限を超える `limit`・知らない
//! 種類・知らない欄）は 400。

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use banto_core::ErrorBody;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::auth::{self, AlarmPermission, Auth};
use crate::definitions;
use crate::store::{self, Gap, HistoryEvent, HistoryFilter, LabelConditions, ResetReason};

/// 履歴の口のパス。
pub const HISTORY_PATH: &str = "/api/v1/alarms/history";
/// 追いつきの口のパス。
pub const EVENTS_PATH: &str = "/api/v1/alarms/events";
/// `limit` の既定。
pub const DEFAULT_LIMIT: u32 = 100;
/// `limit` の最大。
pub const MAX_LIMIT: u32 = 1000;
/// 分類キーの条件（`label.<キー>=<値>`・`label_missing=<キー>`）の数の上限。
pub const MAX_LABEL_CONDITIONS: usize = 64;

/// クエリから分類キーの条件を分ける。返すのは (キーごとの条件、ほかの欄の生の区切り)。
/// snapshot の口（[`crate::alarms`]）も使う。
pub(crate) fn split_label_query(uri: &Uri) -> Result<(LabelConditions, Vec<&str>), String> {
    let Query(pairs) = Query::<Vec<(String, String)>>::try_from_uri(uri)
        .map_err(|rejection| rejection.body_text())?;
    // デコードの結果は、空でない区切りと 1 つずつ対応する。
    let segments = uri.query().unwrap_or_default().split('&');
    let mut labels = LabelConditions::new();
    let mut rest = Vec::new();
    let mut conditions = 0;
    for ((name, value), segment) in pairs.into_iter().zip(segments.filter(|s| !s.is_empty())) {
        if name == "label_missing" {
            if !definitions::is_label_key(&value) {
                return Err("label_missing のキーの形が違います".to_owned());
            }
            labels.entry(value).or_default().missing = true;
        } else if let Some(key) = name.strip_prefix("label.") {
            if !definitions::is_label_key(key) {
                return Err("label. のキーの形が違います".to_owned());
            }
            if value.is_empty() || value.chars().count() > definitions::MAX_LABEL_VALUE_CHARS {
                return Err(format!(
                    "label.{key} の値は 1〜{} 文字です",
                    definitions::MAX_LABEL_VALUE_CHARS
                ));
            }
            let values = &mut labels.entry(key.to_owned()).or_default().values;
            if !values.contains(&value) {
                values.push(value);
            }
        } else {
            rest.push(segment);
            continue;
        }
        conditions += 1;
        if conditions > MAX_LABEL_CONDITIONS {
            return Err(format!("label の条件は {MAX_LABEL_CONDITIONS} 個までです"));
        }
    }
    Ok((labels, rest))
}

/// 履歴の口の状態。
#[derive(Clone)]
pub struct HistoryState {
    pub pool: SqlitePool,
}

/// 履歴の口のクエリ。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery {
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub kind: Option<String>,
    pub alarm: Option<String>,
    pub project: Option<String>,
    pub before: Option<i64>,
    pub limit: Option<u32>,
}

/// 履歴の口の応答。
#[derive(Debug, Serialize)]
pub struct HistoryResponse {
    pub history_id: String,
    pub events: Vec<HistoryEvent>,
    pub next_before: Option<i64>,
}

/// 追いつきの口のクエリ。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsQuery {
    pub after: Option<String>,
    pub limit: Option<u32>,
}

/// 追いつきの口の応答（モジュール doc「追いつき」）。
#[derive(Debug, Serialize)]
pub struct EventsResponse {
    pub history_id: String,
    pub reset: bool,
    pub reset_reason: Option<ResetReason>,
    pub gap: Option<Gap>,
    pub events: Vec<HistoryEvent>,
    pub next: String,
    pub more: bool,
}

/// 履歴と追いつきの口のルーター（`alarm.read` で守る）。
pub fn router(state: HistoryState, auth: &Auth) -> Router {
    auth::protect(
        Router::new()
            .route(HISTORY_PATH, get(history))
            .route(EVENTS_PATH, get(events))
            .with_state(state),
        AlarmPermission::Read,
        auth,
    )
}

pub(crate) fn bad_request(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(ErrorBody::BadRequest {
            message: message.into(),
        }),
    )
        .into_response()
}

fn store_failed(err: &store::StoreError) -> Response {
    eprintln!("banto-alarm-server: 履歴を読めません: {err}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorBody::Other {
            message: "履歴を読めません".to_owned(),
        }),
    )
        .into_response()
}

fn limit(limit: Option<u32>) -> Result<u32, String> {
    match limit.unwrap_or(DEFAULT_LIMIT) {
        limit @ 1..=MAX_LIMIT => Ok(limit),
        _ => Err(format!("limit は 1〜{MAX_LIMIT} です")),
    }
}

fn kinds(kind: Option<&str>) -> Result<Vec<String>, String> {
    let Some(kind) = kind else {
        return Ok(Vec::new());
    };
    kind.split(',')
        .map(|name| {
            if store::EVENT_KINDS.contains(&name) {
                Ok(name.to_owned())
            } else {
                Err(format!("知らない種類です: {name:?}"))
            }
        })
        .collect()
}

async fn history(State(state): State<HistoryState>, uri: Uri) -> Response {
    let (labels, rest) = match split_label_query(&uri) {
        Ok(split) => split,
        Err(message) => return bad_request(message),
    };
    // `label.` 以外の欄は、知らない欄・重複を断る型でそのまま読む。
    let rest: Uri = match format!("/?{}", rest.join("&")).parse() {
        Ok(rest) => rest,
        Err(_) => return bad_request("クエリを読めません"),
    };
    let query = match Query::<HistoryQuery>::try_from_uri(&rest) {
        Ok(Query(query)) => query,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    let limit = match limit(query.limit) {
        Ok(limit) => limit,
        Err(message) => return bad_request(message),
    };
    let kinds = match kinds(query.kind.as_deref()) {
        Ok(kinds) => kinds,
        Err(message) => return bad_request(message),
    };
    if query.before.is_some_and(|before| before < 0) {
        return bad_request("before は 0 以上です");
    }
    if let (Some(from), Some(to)) = (query.from, query.to) {
        if from > to {
            return bad_request("from が to より後です");
        }
    }
    let filter = HistoryFilter {
        from_ms: query.from,
        to_ms: query.to,
        kinds,
        alarm_id: query.alarm,
        project_id: query.project,
        labels,
        before: query.before,
    };
    match store::read_history(&state.pool, &filter, limit).await {
        Ok(page) => Json(HistoryResponse {
            next_before: page
                .more
                .then(|| page.events.last().map(|last| last.seq))
                .flatten(),
            history_id: page.history_id,
            events: page.events,
        })
        .into_response(),
        Err(err) => store_failed(&err),
    }
}

/// `<履歴の id>:<通番>` を分ける。
fn parse_after(after: &str) -> Option<(&str, i64)> {
    let (id, seq) = after.rsplit_once(':')?;
    if id.is_empty() || seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((id, seq.parse().ok()?))
}

async fn events(
    State(state): State<HistoryState>,
    query: Result<Query<EventsQuery>, QueryRejection>,
) -> Response {
    let query = match query {
        Ok(Query(query)) => query,
        Err(rejection) => return bad_request(rejection.body_text()),
    };
    let limit = match limit(query.limit) {
        Ok(limit) => limit,
        Err(message) => return bad_request(message),
    };
    let after = match query.after.as_deref().map(parse_after) {
        None => None,
        Some(Some(after)) => Some(after),
        Some(None) => return bad_request("after は <履歴の id>:<通番> です"),
    };
    match store::read_events_after(&state.pool, after, limit).await {
        Ok(catch_up) => Json(EventsResponse {
            next: format!("{}:{}", catch_up.history_id, catch_up.next_seq),
            history_id: catch_up.history_id,
            reset: catch_up.reset.is_some(),
            reset_reason: catch_up.reset,
            gap: catch_up.gap,
            events: catch_up.events,
            more: catch_up.more,
        })
        .into_response(),
        Err(err) => store_failed(&err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_is_the_history_id_and_a_sequence_number() {
        assert_eq!(parse_after("abc:12"), Some(("abc", 12)));
        assert_eq!(parse_after("a:b:0"), Some(("a:b", 0)));
        for bad in [
            "",
            "abc",
            "abc:",
            ":12",
            "abc:-1",
            "abc:+1",
            "abc:1x",
            "abc:99999999999999999999",
        ] {
            assert_eq!(parse_after(bad), None, "{bad:?}");
        }
    }
}
