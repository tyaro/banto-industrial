//! トレンドの付箋（#1323）。作成者の識別子は初版から引き継ぎ、各版には実際の操作者を記録する。
//! 共有範囲は表示グループではなくタグ単位。正本が使えないときは空の一覧と区別する。

use crate::collect::{CollectorEvents, CollectorService};
use crate::free_trends::FreeTrendActor;
use crate::users::Role;
use banto_core::{BantoError, FieldError};
use banto_historian::events::{
    EventBody, EventCategory, EventFilter, EventOrder, EventPeriod, EventRecord, EventRejection,
    EventRevision, EventStore, EventStoreError, EventVoid, NewEvent, LOCAL_PRODUCER, MAX_PAGE,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqlitePool;
use std::{collections::BTreeSet, sync::Arc};

const KIND: &str = "trend_note";
const MAX_OUTPUT: usize = 5_000;
#[cfg(test)]
mod tests;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoteQuery {
    pub from_ms: i64,
    pub to_ms: i64,
    pub tag_ids: Vec<i64>,
    #[serde(default)]
    pub include_voided: bool,
    /// 印刷・ファイル出力用。取消済みを除いて続きも読む。
    #[serde(default)]
    pub for_output: bool,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoteCreate {
    pub request_id: String,
    pub tag_id: i64,
    pub time_ms: i64,
    pub end_ms: Option<i64>,
    pub value: Option<f64>,
    pub text: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoteEdit {
    pub request_id: String,
    pub base_revision: i64,
    pub text: String,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoteVoid {
    pub request_id: String,
    pub base_revision: i64,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrendNote {
    pub id: String,
    pub revision: i64,
    pub tag_id: i64,
    pub tag_name: String,
    pub time_ms: i64,
    pub end_ms: Option<i64>,
    pub value: Option<f64>,
    pub text: String,
    /// 初版の作成者名。作成者名を保存していない旧形式の訂正・取消は不明。
    pub creator: Option<String>,
    pub author: String,
    pub recorded_at_ms: i64,
    pub voided: bool,
    pub can_edit: bool,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteList {
    pub notes: Vec<TrendNote>,
    pub more: bool,
    pub can_create: bool,
}

struct Writer {
    uid: String,
    name: String,
    editor: bool,
}

async fn writer(pool: &SqlitePool, actor: &FreeTrendActor) -> Result<Option<Writer>, BantoError> {
    if !actor.can_create() {
        return Ok(None);
    }
    let (uid, name, role) = match actor {
        FreeTrendActor::Account {
            user_id,
            username,
            role,
        } => {
            // 数値 ID や表示名は DB の復元後に再利用され得る。認証済みの ID から
            // アカウント固有の UID を引き、削除済みなら閲覧だけにする。
            let Some(uid) = sqlx::query_scalar::<_, String>(
                "SELECT account_uid FROM users WHERE id=? AND account_uid IS NOT NULL",
            )
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .map_err(|_| unavailable())?
            else {
                return Ok(None);
            };
            (format!("account:{uid}"), username.clone(), role)
        }
        FreeTrendActor::Subject {
            sub,
            username,
            role,
        } => (format!("subject:{sub}"), username.clone(), role),
        FreeTrendActor::LocalDesktop { role } => ("localDesktop".into(), "この PC".into(), role),
        FreeTrendActor::ReadOnly => return Ok(None),
    };
    Ok(Some(Writer {
        uid,
        name,
        editor: role.at_least(Role::Editor),
    }))
}

fn invalid(field: &str, message: &str) -> BantoError {
    BantoError::Validation {
        field_errors: vec![FieldError {
            field: field.into(),
            message: message.into(),
        }],
    }
}
fn unavailable() -> BantoError {
    BantoError::Storage("メモの記録を読み書きできません".into())
}
fn missing(id: &str) -> BantoError {
    BantoError::NotFound {
        resource: "trend_notes".into(),
        id: id.into(),
    }
}
fn conflict() -> BantoError {
    crate::revision::revision_conflict_error("メモが更新されています。読み直してください。")
}
fn map_error(e: EventStoreError) -> BantoError {
    match e {
        EventStoreError::Stale { .. }
        | EventStoreError::Voided
        | EventStoreError::Rejected(EventRejection::Conflict { .. }) => conflict(),
        EventStoreError::NotFound(id) => missing(&id),
        EventStoreError::InvalidInput(_)
        | EventStoreError::Rejected(EventRejection::Invalid(_)) => {
            invalid("timeMs", "日時または期間が正しくありません")
        }
        _ => unavailable(),
    }
}
fn content(text: &str) -> Result<String, BantoError> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 1000 || text.contains('\0') {
        return Err(invalid("text", "メモは 1〜1000 文字で入力してください"));
    }
    Ok(text.to_owned())
}
fn key(id: &str) -> Result<String, BantoError> {
    if id.len() != 36
        || !id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
    {
        return Err(invalid("requestId", "操作の ID は UUID で指定してください"));
    }
    Ok(format!("note:{}", id.to_ascii_lowercase()))
}

fn owner(row: &EventRecord) -> Result<&str, BantoError> {
    if row.producer != LOCAL_PRODUCER || row.category != EventCategory::Note || row.kind != KIND {
        return Err(missing(&row.event_id));
    }
    row.payload
        .as_ref()
        .and_then(|p| p["owner"].as_str())
        .ok_or_else(unavailable)
}
fn view(row: EventRecord, actor: Option<&Writer>) -> Result<TrendNote, BantoError> {
    let uid = owner(&row)?;
    let can_edit = !row.voided && actor.is_some_and(|a| a.editor || a.uid == uid);
    let tag_id = row
        .tag_key
        .as_deref()
        .and_then(|key| key.strip_prefix("tag:"))
        .and_then(|id| id.parse().ok())
        .ok_or_else(unavailable)?;
    let creator = row
        .payload
        .as_ref()
        .and_then(|p| p["creator"].as_str())
        .map(str::to_owned)
        .or_else(|| {
            if row.revision == 1 {
                row.actor_name.clone()
            } else {
                None
            }
        });
    Ok(TrendNote {
        id: row.event_id,
        revision: row.revision,
        tag_id,
        tag_name: row.tag_name.ok_or_else(unavailable)?,
        time_ms: row.time_ms,
        end_ms: row.end_ms,
        value: row.value,
        text: row.text.ok_or_else(unavailable)?,
        creator,
        author: row.actor_name.ok_or_else(unavailable)?,
        recorded_at_ms: row.recorded_at_ms,
        voided: row.voided,
        can_edit,
    })
}

#[derive(Clone)]
pub struct TrendNoteService {
    pool: SqlitePool,
    store: Option<Arc<EventStore>>,
}
impl TrendNoteService {
    pub fn new(collect: CollectorService) -> Self {
        let store = match collect.event_history() {
            CollectorEvents::Historian(writer) => Some(writer.store().clone()),
            _ => None,
        };
        Self {
            pool: collect.note_pool().clone(),
            store,
        }
    }
    fn store(&self) -> Result<&EventStore, BantoError> {
        self.store.as_deref().ok_or_else(unavailable)
    }
    async fn require_writer(&self, actor: &FreeTrendActor) -> Result<Writer, BantoError> {
        writer(&self.pool, actor)
            .await?
            .ok_or(BantoError::Forbidden)
    }
    pub async fn list(
        &self,
        actor: &FreeTrendActor,
        q: &NoteQuery,
    ) -> Result<NoteList, BantoError> {
        tokio::time::timeout(std::time::Duration::from_secs(5), self.read_list(actor, q))
            .await
            .map_err(|_| unavailable())?
    }
    async fn read_list(
        &self,
        actor: &FreeTrendActor,
        q: &NoteQuery,
    ) -> Result<NoteList, BantoError> {
        if q.tag_ids.is_empty()
            || q.tag_ids.len() > crate::display_groups::MAX_PENS_PER_GROUP
            || q.tag_ids.iter().any(|t| *t <= 0)
        {
            return Err(invalid("tagIds", "タグを 1〜16 個指定してください"));
        }
        let store = self.store()?;
        let writer = writer(&self.pool, actor).await?;
        let mut rows = Vec::new();
        let mut more = false;
        for tag in q.tag_ids.iter().collect::<BTreeSet<_>>() {
            let filter = EventFilter {
                categories: vec![EventCategory::Note],
                kinds: vec![KIND.into()],
                producer: Some(LOCAL_PRODUCER.into()),
                period: EventPeriod {
                    from_ms: Some(q.from_ms),
                    to_ms: Some(q.to_ms),
                },
                tag_key: Some(format!("tag:{tag}")),
                include_voided: q.include_voided && !q.for_output,
                ..Default::default()
            };
            let mut cursor = None;
            loop {
                let page = store
                    .read_events(&filter, EventOrder::NewestFirst, MAX_PAGE, cursor)
                    .await
                    .map_err(map_error)?;
                if !q.for_output {
                    // 各タグの先頭 500 件で全体の先頭 500 件が決まる。
                    rows.extend(page.events);
                    rows.sort_unstable_by_key(|r| std::cmp::Reverse((r.time_ms, r.seq)));
                    more |= page.next.is_some() || rows.len() > MAX_PAGE as usize;
                    rows.truncate(MAX_PAGE as usize);
                    break;
                }
                // 出力では同時刻のメモも漏らさないよう、タグごとに読み始めた時点の続きから読む。
                let count = rows.len() + page.events.len();
                if count > MAX_OUTPUT || (count == MAX_OUTPUT && page.next.is_some()) {
                    // 上限超過は部分的な出力を避けるため、一覧を渡さず more で知らせる。
                    return Ok(NoteList {
                        notes: vec![],
                        more: true,
                        can_create: writer.is_some(),
                    });
                }
                rows.extend(page.events);
                cursor = page.next;
                if cursor.is_none() {
                    break;
                }
            }
        }
        if q.for_output {
            rows.sort_unstable_by_key(|r| std::cmp::Reverse((r.time_ms, r.seq)));
        }
        let notes = rows
            .into_iter()
            .map(|row| view(row, writer.as_ref()))
            .collect::<Result<_, _>>()?;
        Ok(NoteList {
            notes,
            more,
            can_create: writer.is_some(),
        })
    }
    pub async fn history(
        &self,
        actor: &FreeTrendActor,
        id: &str,
    ) -> Result<Vec<TrendNote>, BantoError> {
        let writer = writer(&self.pool, actor).await?;
        let mut history = Vec::new();
        loop {
            let rows = self
                .store()?
                .event_history(id, history.len() as i64, MAX_PAGE)
                .await
                .map_err(map_error)?;
            if history.len() + rows.len() > 10_000 {
                return Err(invalid("id", "履歴が 1 万件を超えています"));
            }
            let done = rows.len() < MAX_PAGE as usize;
            for row in rows {
                history.push(view(row, writer.as_ref())?);
            }
            if done {
                return Ok(history);
            }
        }
    }
    async fn version(&self, id: &str, revision: i64) -> Result<EventRecord, BantoError> {
        if revision < 1 {
            return Err(invalid("baseRevision", "版が正しくありません"));
        }
        self.store()?
            .event_history(id, revision - 1, 1)
            .await
            .map_err(map_error)?
            .pop()
            .ok_or_else(conflict)
    }
    pub async fn create(
        &self,
        actor: &FreeTrendActor,
        input: &NoteCreate,
    ) -> Result<TrendNote, BantoError> {
        let user = self.require_writer(actor).await?;
        let store = self.store()?;
        if input.end_ms.is_some_and(|end| end < input.time_ms) {
            return Err(invalid("endMs", "終了時刻は開始時刻以降にしてください"));
        }
        if input.value.is_some_and(|v| !v.is_finite()) {
            return Err(invalid("value", "値が正しくありません"));
        }
        let mut body = EventBody::new(EventCategory::Note, KIND, input.time_ms);
        body.text = Some(content(&input.text)?);
        body.end_ms = input.end_ms;
        body.value = input.value;
        body.actor_name = Some(user.name.clone());
        body.actor_uid = Some(user.uid.clone());
        // 訂正と取消はこの payload を保ち、各版の操作者は actor_name に残す。
        body.payload = Some(json!({"owner":user.uid, "creator":user.name}));
        body.tag_key = Some(format!("tag:{}", input.tag_id));
        body.tag_name = Some(
            sqlx::query_scalar::<_, String>("SELECT name FROM tags WHERE id=?")
                .bind(input.tag_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|_| unavailable())?
                .ok_or_else(|| invalid("tagId", "タグが存在しません"))?,
        );
        let item = NewEvent {
            producer: LOCAL_PRODUCER.into(),
            producer_event_id: key(&input.request_id)?,
            body,
        };
        let saved = store
            .append(&[item])
            .await
            .map_err(map_error)?
            .pop()
            .ok_or_else(unavailable)?
            .map_err(|e| map_error(e.into()))?;
        view(
            self.version(&saved.event_id, saved.revision).await?,
            Some(&user),
        )
    }
    async fn base(
        &self,
        actor: &FreeTrendActor,
        id: &str,
        revision: i64,
    ) -> Result<(Writer, EventRecord), BantoError> {
        let user = self.require_writer(actor).await?;
        let row = self.version(id, revision).await?;
        if owner(&row)? != user.uid && !user.editor {
            return Err(BantoError::Forbidden);
        }
        Ok((user, row))
    }
    pub async fn edit(
        &self,
        actor: &FreeTrendActor,
        id: &str,
        input: &NoteEdit,
    ) -> Result<TrendNote, BantoError> {
        let (user, row) = self.base(actor, id, input.base_revision).await?;
        let mut body = EventBody::new(EventCategory::Note, KIND, row.time_ms);
        body.end_ms = row.end_ms;
        body.value = row.value;
        body.tag_name = row.tag_name;
        body.tag_key = row.tag_key;
        body.payload = row.payload;
        body.text = Some(content(&input.text)?);
        body.actor_name = Some(user.name.clone());
        body.actor_uid = Some(user.uid.clone());
        let saved = self
            .store()?
            .revise(&EventRevision {
                event_id: id.into(),
                base_revision: input.base_revision,
                producer_event_id: key(&input.request_id)?,
                body,
            })
            .await
            .map_err(map_error)?;
        view(self.version(id, saved.revision).await?, Some(&user))
    }
    pub async fn void(
        &self,
        actor: &FreeTrendActor,
        id: &str,
        input: &NoteVoid,
    ) -> Result<TrendNote, BantoError> {
        let (user, _) = self.base(actor, id, input.base_revision).await?;
        let saved = self
            .store()?
            .void(&EventVoid {
                event_id: id.into(),
                base_revision: input.base_revision,
                producer_event_id: key(&input.request_id)?,
                actor_uid: Some(user.uid.clone()),
                actor_name: Some(user.name.clone()),
            })
            .await
            .map_err(map_error)?;
        view(self.version(id, saved.revision).await?, Some(&user))
    }
}
