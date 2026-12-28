use super::{input::identifier, outcome, Command, CommandError, Content, Outcome};
use crate::{
    db_resources::{audit, Error},
    hub::CollectorManager,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::sync::Notify;
use utoipa::ToSchema;

#[derive(Default)]
pub(crate) struct CommandState {
    pub(super) enabled: bool,
    pub(super) epoch: u64,
    pub(super) in_flight: usize,
    /// 自動で戻してよいかの印（#1710）。受付と同じくメモリの値を正とする。
    pub(super) auto_resume: bool,
    /// 人の確認が要る停止を、まだ DB に保存できていない。
    pub(super) stop_unsaved: bool,
    pub(super) audit_failed: bool,
    /// 監査の障害の直前は受付中だったので、直ったら戻す（`auto_resume` があるときだけ）。
    pub(super) resume_after_failure: bool,
    /// 復帰の常駐の処理を起こす。1 回分の合図が残るので、待っていない間の分も失われない。
    pub(super) wake: Arc<Notify>,
    last_audit_failure_at: Option<String>,
    // DB 障害後に再試行するのは監査の UPDATE のみ。要求の業務値は保持しない。
    pub(super) retry: Vec<Completion>,
}

impl CommandState {
    fn stop(&mut self) {
        self.enabled = false;
        self.epoch += 1;
    }
    /// 人の確認が要る停止。要求が途中で捨てられても止まったままになるよう、
    /// 最初の DB の await の前に呼び、保存できたら [`Self::stop_saved`] を呼ぶ。
    pub(super) fn stop_for_review(&mut self) {
        self.stop();
        self.auto_resume = false;
        self.resume_after_failure = false;
        self.stop_unsaved = true;
        self.wake.notify_one();
    }
    pub(super) fn stop_saved(&mut self) {
        self.stop_unsaved = false;
    }
    /// 監査の障害による停止。人の確認が要る停止ではないので、自動で戻す印は変えない。
    fn failure(&mut self) {
        self.resume_after_failure |= self.enabled;
        self.stop();
        self.audit_failed = true;
        self.note_failure_time();
        self.wake.notify_one();
        crate::hub_log::log_err_line(
            "banto-hub: DB 登録の監査に失敗しました。登録受付を停止します",
        );
    }
    pub(super) fn note_failure_time(&mut self) {
        self.last_audit_failure_at =
            Some(chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string());
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AcceptanceInput {
    pub enabled: bool,
    #[serde(default)]
    pub transactions_ended: bool,
    #[serde(default)]
    pub replay_prevented: bool,
    /// Hub の再起動の後と、監査の障害が直った後に、受付を自動で戻す（#1710）。
    /// `enabled: true` のときだけ指定でき、省略は false（どちらも停止のまま）。
    #[serde(default)]
    pub auto_resume: bool,
}
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct InvestigationInput {
    pub correlation_id: String,
    pub source_id: String,
    pub request_id: Option<i64>,
}
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ResolutionInput {
    pub transactions_ended: bool,
    pub resolution: String,
    pub comparison: String,
    pub evidence: String,
}

pub(super) struct Receipt {
    id: i64,
    pub epoch: u64,
    automatic: bool,
}

pub(crate) async fn recover_commands(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("UPDATE hub_db_command_control SET enabled=0")
        .execute(&mut *tx)
        .await?;
    // #1710: 受け付けたときに無人の送り直しを認めていた登録は、印だけを残して調査を起こさない。
    sqlx::query(
        "UPDATE hub_db_audit SET result='unknown',reason='restart',unknown_reply=1
        WHERE category='command' AND result='pending' AND resend='automatic'",
    )
    .execute(&mut *tx)
    .await?;
    // 残り（更新の前の行を含む）は人が調べるまで受付を戻さない。
    sqlx::query(
        "UPDATE hub_db_command_control SET auto_resume=0
        WHERE EXISTS(SELECT 1 FROM hub_db_audit WHERE category='command' AND result='pending')",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO hub_db_investigations(audit_id,request_id,correlation_id,opened_by)
        SELECT id,id,coalesce(correlation_id,'request-'||id),'restart' FROM hub_db_audit WHERE category='command' AND result='pending'")
        .execute(&mut *tx).await?;
    sqlx::query("UPDATE hub_db_audit SET result='unknown',reason='restart',held=1 WHERE category='command' AND result='pending'")
        .execute(&mut *tx).await?;
    tx.commit().await
}

/// 起動時の判定（#1710）。製品の起動の手順が、待受を開く前に 1 回だけ呼ぶ。
/// 印「自動で戻す」が無ければ `Ok(false)`、受付を戻したら `Ok(true)`。
/// 失敗したら停止のままで、起動は続ける。障害の直前が受付中だったわけではないので、監査が
/// 直っても自動では戻さない（[`super::recovery`] は `auditFailed` を晴らすだけ）。
/// 調査中などがあれば、調査を閉じて再起動しただけで戻らないように、停止のまま印も
/// 外して保存する（`Err(Conflict)`）。保存できなければ `stopUnsaved` が立ったままになる。
pub(crate) async fn resume_commands_at_startup(manager: &CollectorManager) -> Result<bool, Error> {
    let mut state = manager.command_state.lock().await;
    let result = async {
        let mut tx = manager.pool().begin_with("BEGIN IMMEDIATE").await?;
        state.auto_resume = sqlx::query_scalar("SELECT auto_resume FROM hub_db_command_control")
            .fetch_one(&mut *tx)
            .await?;
        if !state.auto_resume {
            return Ok(false);
        }
        if unfinished(&mut tx).await? != (0, 0) {
            state.stop_for_review();
            sqlx::query("UPDATE hub_db_command_control SET enabled=0,auto_resume=0")
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            state.stop_saved();
            return Err(Error::Conflict);
        }
        sqlx::query("UPDATE hub_db_command_control SET enabled=1")
            .execute(&mut *tx)
            .await?;
        audit(&mut tx, "hub", "command_resume", None, None, None, None).await?;
        tx.commit().await?;
        Ok(true)
    }
    .await;
    match result {
        Ok(resumed) => state.enabled = resumed,
        Err(Error::Storage) => state.failure(),
        Err(_) => {}
    }
    result
}

pub(super) async fn begin(
    manager: &CollectorManager,
    c: &Command,
    correlation: &str,
) -> Result<Receipt, CommandError> {
    let mut state = manager.command_state.lock().await;
    let pool = manager.pool();
    if !state.enabled || manager.command_halted.load(Ordering::SeqCst) {
        drop(state);
        let _ = super::command_rejected(&pool, "execute", "registration_stopped").await;
        return Err(CommandError::Stopped);
    }
    let automatic = c.definition.resend_automatic();
    // 定義は後から変わる・消えるので、受け付けたときの resend を残す。
    let id=sqlx::query("INSERT INTO hub_db_audit(category,actor,action,resource_id,key_id,contract_version,correlation_id,result,resend)
        VALUES ('command','db_key','execute',?,?,?,?,'pending',?)")
        .bind(c.id).bind(c.key_id).bind(&c.version).bind(correlation)
        .bind(if automatic { "automatic" } else { "manual" })
        .execute(&pool).await.map_err(|_|{state.failure();CommandError::Storage})?.last_insert_rowid();
    state.in_flight += 1;
    Ok(Receipt {
        id,
        epoch: state.epoch,
        automatic,
    })
}

pub(super) struct Completion {
    id: i64,
    result: Outcome,
    elapsed: i64,
    investigate: bool,
    /// automatic の定義で、応答は結果不明。`investigate` と両方は立たない。
    unknown_reply: bool,
}

impl Completion {
    pub(super) async fn save(&self, db: &mut SqliteConnection) -> Result<(), sqlx::Error> {
        let changed = sqlx::query(
            "UPDATE hub_db_audit SET result=?,reason=?,held=?,elapsed_ms=?,row_count=?,content=?,unknown_reply=?
            WHERE id=? AND category='command' AND result='pending'",
        )
        .bind(outcome(self.result))
        .bind(self.result.err().map(CommandError::code))
        .bind(self.investigate)
        .bind(self.elapsed)
        .bind(i64::from(self.result.is_ok()))
        .bind(match self.result {
            Err(CommandError::Duplicate(content)) => content.map(Content::as_str),
            _ => None,
        })
        .bind(self.unknown_reply)
        .bind(self.id)
        .execute(&mut *db)
        .await?
        .rows_affected();
        if changed == 0 {
            // 監査側の COMMIT 応答だけが失われた場合も同じ結果なら完了済み。
            sqlx::query(
                "SELECT id FROM hub_db_audit WHERE id=? AND category='command' AND result=?",
            )
            .bind(self.id)
            .bind(outcome(self.result))
            .fetch_one(db)
            .await?;
            return Ok(());
        }
        if self.investigate {
            sqlx::query(
                "INSERT INTO hub_db_investigations(audit_id,request_id,correlation_id,opened_by)
                SELECT id,id,correlation_id,'hub' FROM hub_db_audit WHERE id=?",
            )
            .bind(self.id)
            .execute(&mut *db)
            .await?;
            sqlx::query("UPDATE hub_db_command_control SET enabled=0,auto_resume=0")
                .execute(db)
                .await?;
        }
        Ok(())
    }
}

pub(super) async fn finish(
    manager: &CollectorManager,
    receipt: Receipt,
    result: Outcome,
    elapsed: Duration,
    unknown_reply: bool,
) {
    let investigate = unknown_reply && !receipt.automatic;
    let mut state = manager.command_state.lock().await;
    if investigate {
        state.stop_for_review()
    }
    let event = Completion {
        id: receipt.id,
        result,
        elapsed: elapsed.as_millis() as i64,
        investigate,
        unknown_reply: unknown_reply && receipt.automatic,
    };
    let saved = async {
        let mut tx = manager.pool().begin_with("BEGIN IMMEDIATE").await?;
        event.save(&mut tx).await?;
        tx.commit().await
    }
    .await;
    if saved.is_err() {
        state.failure();
        state.retry.push(event);
    } else if investigate {
        state.stop_saved()
    }
    state.in_flight -= 1;
}

pub(super) async fn unfinished(db: &mut SqliteConnection) -> Result<(i64, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM hub_db_audit WHERE category='command' AND result='pending'),
        (SELECT count(*) FROM hub_db_investigations WHERE closed_at IS NULL)",
    )
    .fetch_one(db)
    .await
}

pub(crate) async fn set_command_acceptance(
    manager: &CollectorManager,
    actor: &str,
    input: AcceptanceInput,
) -> Result<Value, Error> {
    if input.auto_resume && !input.enabled {
        return Err(Error::Invalid(
            "再起動の後も受付を続ける指定は、受付の再開にだけ使えます".into(),
        ));
    }
    let mut state = manager.command_state.lock().await;
    if input.enabled {
        if !input.transactions_ended || !input.replay_prevented {
            return Err(Error::Invalid(
                "外部取引の終了と再実行の防止を確認してください".into(),
            ));
        }
        if state.enabled || state.in_flight != 0 || state.audit_failed {
            return Err(Error::Conflict);
        }
    } else {
        state.stop_for_review()
    }
    let result = async {
        let mut tx = manager.pool().begin_with("BEGIN IMMEDIATE").await?;
        if input.enabled && unfinished(&mut tx).await? != (0, 0) {
            return Err(Error::Conflict);
        }
        for event in &state.retry {
            event.save(&mut tx).await?
        }
        sqlx::query("UPDATE hub_db_command_control SET enabled=?,auto_resume=?")
            .bind(input.enabled)
            .bind(input.auto_resume)
            .execute(&mut *tx)
            .await?;
        audit(
            &mut tx,
            actor,
            if input.enabled {
                "command_resume"
            } else {
                "command_stop"
            },
            None,
            None,
            None,
            None,
        )
        .await?;
        tx.commit().await?;
        Ok::<(), Error>(())
    }
    .await;
    if let Err(e) = result {
        if e == Error::Storage {
            // 再開の失敗では、DB に「自動で戻す」の印が残りうる（古い印が残っている、または
            // COMMIT だけが成功している）。人には失敗と見せるので、今回の指定に関わらず、
            // 再起動で戻らないように 0 を書き直させる。停止は先に `stop_for_review` 済み。
            if input.enabled {
                state.stop_for_review()
            }
            state.failure()
        }
        return Err(e);
    }
    state.retry.clear();
    state.audit_failed = false;
    state.enabled = input.enabled;
    state.auto_resume = input.auto_resume;
    state.resume_after_failure = false;
    state.stop_saved();
    if input.enabled {
        manager.command_halted.store(false, Ordering::SeqCst)
    }
    drop(state);
    command_status(manager).await
}

#[derive(sqlx::FromRow)]
struct ExistingCase {
    id: i64,
    audit_id: i64,
    source_id: Option<String>,
    correlation_id: String,
    request_id: Option<i64>,
    closed: bool,
}

// 新規報告で保持期限を過ぎた元監査は仮監査を作って扱う。後付けの紐付けには実在が必須。
async fn hold_original(
    db: &mut SqliteConnection,
    request: i64,
    correlation: &str,
) -> Result<Option<i64>, Error> {
    let held=sqlx::query("UPDATE hub_db_audit SET held=1 WHERE id=? AND category='command'
        AND action='execute' AND correlation_id=? AND result<>'pending' AND held=0 AND closed_at IS NULL")
        .bind(request).bind(correlation).execute(&mut *db).await?;
    if held.rows_affected() == 1 {
        return Ok(Some(request));
    }
    if sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM hub_db_audit WHERE id=?)")
        .bind(request)
        .fetch_one(db)
        .await?
    {
        return Err(Error::Conflict);
    }
    Ok(None)
}

// 送信元の仮調査が先に作られ、同じ要求が後から結果不明になった場合に限る。
// 保持中の元監査は残し、明示された要求 ID の自動調査だけを参照の付替え前に外す。
async fn take_automatic_case(
    db: &mut SqliteConnection,
    automatic: &ExistingCase,
    request: i64,
    correlation: &str,
) -> Result<i64, Error> {
    sqlx::query_scalar(
        "DELETE FROM hub_db_investigations
         WHERE id=? AND request_id=? AND audit_id=request_id AND correlation_id=?
           AND closed_at IS NULL AND source_id IS NULL AND opened_by IN ('hub','restart')
           AND EXISTS(SELECT 1 FROM hub_db_audit a WHERE a.id=hub_db_investigations.audit_id
               AND a.category='command' AND a.action='execute' AND a.correlation_id=?
               AND a.held=1 AND a.result<>'pending' AND a.closed_at IS NULL)
         RETURNING audit_id",
    )
    .bind(automatic.id)
    .bind(request)
    .bind(correlation)
    .bind(correlation)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Conflict)
}

pub(crate) async fn open_investigation(
    manager: &CollectorManager,
    actor: &str,
    input: InvestigationInput,
) -> Result<Value, Error> {
    if !identifier(&input.source_id)
        || !identifier(&input.correlation_id)
        || input.request_id.is_some_and(|v| v <= 0)
    {
        return Err(Error::Invalid(
            "送信元と相関 ID、要求 ID を確認してください".into(),
        ));
    }
    let mut state = manager.command_state.lock().await;
    let before = (
        state.enabled,
        state.epoch,
        state.auto_resume,
        state.resume_after_failure,
        state.stop_unsaved,
    );
    state.stop_for_review();
    match record_investigation(manager, actor, input).await {
        Ok(()) => state.stop_saved(),
        // DB の異常では、保存されたか分からないので止めたままにする。
        Err(Error::Storage) => return Err(Error::Storage),
        // 入力の誤り・矛盾では何も変えていない。ロックを保持しているので、
        // 途中の停止はほかの要求から見えない。
        Err(e) => {
            (
                state.enabled,
                state.epoch,
                state.auto_resume,
                state.resume_after_failure,
                state.stop_unsaved,
            ) = before;
            return Err(e);
        }
    }
    drop(state);
    command_status(manager).await
}

async fn record_investigation(
    manager: &CollectorManager,
    actor: &str,
    input: InvestigationInput,
) -> Result<(), Error> {
    let mut tx = manager.pool().begin_with("BEGIN IMMEDIATE").await?;
    let last: i64 = sqlx::query_scalar(
        "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name='hub_db_audit'),0)",
    )
    .fetch_one(&mut *tx)
    .await?;
    if input.request_id.is_some_and(|id| id > last) {
        return Err(Error::Invalid("未発行の要求 ID は指定できません".into()));
    }
    sqlx::query("UPDATE hub_db_command_control SET enabled=0,auto_resume=0")
        .execute(&mut *tx)
        .await?;
    // 一意制約で最大 2 件。2 件なら、送信元が起票した未紐付けの調査を先にする。
    let existing = sqlx::query_as::<_, ExistingCase>(
        "SELECT id,audit_id,source_id,correlation_id,request_id,closed_at IS NOT NULL AS closed
         FROM hub_db_investigations WHERE request_id=? OR (source_id=? AND correlation_id=?)
         ORDER BY request_id IS NOT NULL",
    )
    .bind(input.request_id)
    .bind(&input.source_id)
    .bind(&input.correlation_id)
    .fetch_all(&mut *tx)
    .await?;
    if let Some((case, others)) = existing.split_first() {
        if (!others.is_empty() && case.request_id.is_some())
            || case.closed
            || case.correlation_id != input.correlation_id
            || case
                .source_id
                .as_ref()
                .is_some_and(|s| *s != input.source_id)
            || case
                .request_id
                .zip(input.request_id)
                .is_some_and(|(a, b)| a != b)
        {
            return Err(Error::Conflict);
        }
        if let (None, Some(request)) = (case.request_id, input.request_id) {
            // SCADA の報告に元監査を追記する。案件の起票者・起票日時・調査 ID は変えない。
            let original = match others {
                [] => hold_original(&mut tx, request, &input.correlation_id)
                    .await?
                    .ok_or(Error::Conflict)?,
                [automatic] => {
                    take_automatic_case(&mut tx, automatic, request, &input.correlation_id).await?
                }
                _ => return Err(Error::Conflict),
            };
            let linked=sqlx::query("UPDATE hub_db_investigations SET audit_id=?,request_id=?
                WHERE id=? AND request_id IS NULL AND closed_at IS NULL AND source_id=? AND correlation_id=?")
                .bind(original).bind(request).bind(case.id).bind(&input.source_id).bind(&input.correlation_id)
                .execute(&mut *tx).await?;
            if linked.rows_affected() != 1 {
                return Err(Error::Conflict);
            }
            // 参照を移してから仮監査だけを除く。held=1 のままなので保持枠に加算されない。
            let removed = sqlx::query(
                "DELETE FROM hub_db_audit WHERE id=? AND category='command'
                AND action='external_report' AND held=1 AND result='unknown' AND correlation_id=?",
            )
            .bind(case.audit_id)
            .bind(&input.correlation_id)
            .execute(&mut *tx)
            .await?;
            if removed.rows_affected() != 1 {
                return Err(Error::Conflict);
            }
        } else if case.source_id.is_none() {
            sqlx::query("UPDATE hub_db_investigations SET source_id=? WHERE id=?")
                .bind(&input.source_id)
                .bind(case.id)
                .execute(&mut *tx)
                .await?;
        }
    } else {
        let original = match input.request_id {
            Some(request) => hold_original(&mut tx, request, &input.correlation_id).await?,
            None => None,
        };
        let audit_id = if let Some(id) = original {
            id
        } else {
            sqlx::query(
                "INSERT INTO hub_db_audit(category,action,actor,correlation_id,result,held)
                VALUES('command','external_report',?,?,'unknown',1)",
            )
            .bind(actor)
            .bind(&input.correlation_id)
            .execute(&mut *tx)
            .await?
            .last_insert_rowid()
        };
        sqlx::query("INSERT INTO hub_db_investigations(audit_id,request_id,source_id,correlation_id,opened_by) VALUES(?,?,?,?,?)")
            .bind(audit_id).bind(input.request_id).bind(input.source_id).bind(input.correlation_id).bind(actor).execute(&mut *tx).await?;
    }
    audit(&mut tx, actor, "investigation_open", None, None, None, None).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn close_investigation(
    manager: &CollectorManager,
    actor: &str,
    id: i64,
    input: ResolutionInput,
) -> Result<Value, Error> {
    let mut state = manager.command_state.lock().await;
    if state.enabled || state.in_flight != 0 || !input.transactions_ended {
        return Err(Error::Conflict);
    }
    let mut tx = manager.pool().begin_with("BEGIN IMMEDIATE").await?;
    let (audit_id, result) = sqlx::query_as::<_, (i64, String)>(
        "SELECT a.id,a.result FROM hub_db_investigations i JOIN hub_db_audit a ON a.id=i.audit_id
        WHERE i.id=? AND i.closed_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::NotFound)?;
    let valid = matches!(
        input.comparison.as_str(),
        "match" | "mismatch" | "missing" | "unavailable"
    ) && matches!(
        input.evidence.as_str(),
        "audit" | "database" | "external" | "none"
    ) && match input.resolution.as_str() {
        "stored" => input.evidence == "audit" && result == "success" && input.comparison == "match",
        "not_stored" => {
            result != "success"
                && matches!(input.comparison.as_str(), "missing" | "mismatch")
                && matches!(input.evidence.as_str(), "database" | "external")
        }
        "unprovable" => true,
        _ => false,
    };
    if !valid {
        return Err(Error::Invalid(
            "保存判定と照合区分、根拠を確認してください".into(),
        ));
    }
    // 復旧や起動時の判定が調査を見る前に閉じると、印が残って再起動で受付が戻るので、
    // ここでも外す。
    state.stop_for_review();
    sqlx::query("UPDATE hub_db_command_control SET enabled=0,auto_resume=0")
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE hub_db_investigations SET closed_at=datetime('now'),closed_by=?,resolution=?,comparison=?,evidence=? WHERE id=?")
        .bind(actor).bind(input.resolution).bind(input.comparison).bind(input.evidence).bind(id).execute(&mut *tx).await?;
    sqlx::query("UPDATE hub_db_audit SET held=0,closed_at=datetime('now') WHERE id=?")
        .bind(audit_id)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        actor,
        "investigation_close",
        None,
        None,
        None,
        None,
    )
    .await?;
    tx.commit().await?;
    state.stop_saved();
    drop(state);
    command_status(manager).await
}

pub(crate) async fn command_status(manager: &CollectorManager) -> Result<Value, Error> {
    let state = manager.command_state.lock().await;
    let mut tx = manager.pool().begin().await?;
    let (pending, unresolved) = unfinished(&mut tx).await?;
    let investigations:Vec<_>=sqlx::query("SELECT i.id,i.request_id,i.source_id,i.correlation_id,i.opened_at,a.result,a.content
        FROM hub_db_investigations i JOIN hub_db_audit a ON a.id=i.audit_id WHERE i.closed_at IS NULL ORDER BY i.id")
        .fetch_all(&mut *tx).await?.iter().map(|r|json!({
        "id":r.get::<i64,_>(0),"requestId":r.get::<Option<i64>,_>(1),"sourceId":r.get::<Option<String>,_>(2),
        "correlationId":r.get::<String,_>(3),"openedAt":r.get::<String,_>(4),"result":r.get::<String,_>(5),
        "content":r.get::<Option<String>,_>(6)
    })).collect();
    let recent:Vec<_>=sqlx::query("SELECT id,at,correlation_id,result,reason,resource_id,contract_version,content,unknown_reply FROM hub_db_audit
        WHERE action='execute' AND category='command' AND correlation_id IS NOT NULL
        AND resource_id IS NOT NULL AND contract_version IS NOT NULL ORDER BY id DESC LIMIT 100")
        .fetch_all(&mut *tx).await?.iter().map(|r|json!({
        "id":r.get::<i64,_>(0),"at":r.get::<String,_>(1),"correlationId":r.get::<String,_>(2),"result":r.get::<String,_>(3),
        "reason":r.get::<Option<String>,_>(4),"resourceId":r.get::<i64,_>(5),"contractVersion":r.get::<String,_>(6),
        "content":r.get::<Option<String>,_>(7),"unknownReply":r.get::<bool,_>(8)
    })).collect();
    let unknown_replies:Vec<_>=sqlx::query("SELECT resource_id,count(*),max(at) FROM hub_db_audit
        WHERE unknown_reply=1 AND resource_id IS NOT NULL GROUP BY resource_id ORDER BY resource_id")
        .fetch_all(&mut *tx).await?.iter().map(|r|json!({
        "resourceId":r.get::<i64,_>(0),"count":r.get::<i64,_>(1),"lastAt":r.get::<String,_>(2)
    })).collect();
    let retention:Vec<_>=sqlx::query("SELECT category,retained,(SELECT coalesce(a.closed_at,a.at) FROM hub_db_audit a
        WHERE a.category=l.category AND a.held=0 AND a.result<>'pending' ORDER BY coalesce(a.closed_at,a.at),a.id LIMIT 1)
        FROM hub_db_audit_limits l ORDER BY category")
        .fetch_all(&mut *tx).await?.iter().map(|r|json!({
        "category":r.get::<String,_>(0),"count":r.get::<i64,_>(1),"oldestAt":r.get::<Option<String>,_>(2)
    })).collect();
    // manual の結果不明は、完了の処理より先に `command_halted` で止まる。
    let halted = manager.command_halted.load(Ordering::SeqCst);
    Ok(
        json!({"enabled":state.enabled&&!halted,"autoResume":state.auto_resume&&!halted,"stopUnsaved":state.stop_unsaved,
        "resumesAfterRecovery":state.resume_after_failure&&state.auto_resume&&!halted,"inFlight":state.in_flight,"pending":pending,"unresolved":unresolved,
        "auditFailed":state.audit_failed,"lastAuditFailureAt":state.last_audit_failure_at,
        "slots":crate::db_resources::postgres::slot_status(),
        "investigations":investigations,"recent":recent,"unknownReplies":unknown_replies,"retention":retention}),
    )
}
