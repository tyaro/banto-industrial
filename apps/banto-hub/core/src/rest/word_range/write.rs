//! 一要求一行の監査。送信の直前に未確認語数を保存し、応答を確定してから次へ進む。
use super::{rejection, specs, step, Range};
use crate::{
    api_keys::HubScopeChecks,
    controller::{CollectionController, CollectionState, RunMode},
    rest::{word_block_admin, ApiKeyContext, WriteState},
    runtime::connections::Connections,
    stream::{ApiKeyStreamCredential, RecheckVerdict, StreamCredential},
    word_blocks::{self, Audit, Reservation, Resolved},
    write_path::WriteMeta,
};
use axum::{
    extract::ConnectInfo,
    http::{Extensions, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json,
};
use banto_broker::{WordFailure, WordLimits, WordProgress, WordStep, WriteExpectation};
use banto_driver_api::{Value, WriteItem};
use serde::{Deserialize, Serialize};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{oneshot, watch},
    time::Instant,
};
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(in crate::rest) struct WordWrite {
    /// 登録したワード列の先頭から数えた語位置。先頭は 0。
    offset: u32,
    /// 番地順の符号なし 16 ビット整数（0〜65535）。
    // 不正な値でも範囲が特定できる場合は拒否監査に残す。
    #[schema(value_type=Vec<u16>,min_items=1,max_items=8192)]
    values: Vec<serde_json::Value>,
    correlation_id: Option<String>,
    on_behalf_of: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::rest) struct WordResult {
    tag: String,
    offset: u32,
    word_count: u32,
    confirmed_words: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    rejected_words: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unknown_words: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unsent_words: Option<u32>,
    /// success / partial / unknown / failed。応答不明の語があれば unknown を優先。
    result: &'static str,
    #[serde(rename = "correlation_id", skip_serializing_if = "Option::is_none")]
    correlation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}

type Problem = (StatusCode, &'static str);
const AUDIT: Problem = (StatusCode::SERVICE_UNAVAILABLE, "word_audit_unavailable");
const DISCONNECTED: Problem = (StatusCode::SERVICE_UNAVAILABLE, "client_disconnected");
const DISABLED: Problem = (StatusCode::SERVICE_UNAVAILABLE, "writes_disabled");
const DENIED: Problem = (StatusCode::FORBIDDEN, "missing_write_scope");
const CHANGED: Problem = (StatusCode::CONFLICT, "word_block_changed");

fn unavailable(err: word_blocks::Error) -> Problem {
    match err {
        word_blocks::Error::Conflict => CHANGED,
        _ => rejection(WordFailure::Busy),
    }
}

struct Gate {
    audit: Audit,
    reservation: Reservation,
    disconnect: watch::Receiver<()>,
    caller: watch::Receiver<()>,
    key: ApiKeyStreamCredential,
    state: WriteState,
    controller: Arc<CollectionController>,
    run_id: Option<u64>,
    count: u32,
    failure: Mutex<Option<Problem>>,
    confirming: Mutex<Option<WordStep>>,
    #[cfg(test)]
    pause: Option<super::PauseConfirmation>,
}

impl Gate {
    // Broker が正常応答を受け取った直後に監査保存だけが期限切れになった場合、
    // その一分割を監査上で確定する。PLC には再送しない。
    async fn reconcile(&self, progress: &WordProgress) -> Result<(), Problem> {
        let chunk = *self.confirming.lock().expect("word gate poisoned");
        if let Some(chunk) = chunk {
            if chunk.offset + chunk.words != progress.confirmed
                || progress.unknown != 0
                || progress.rejected != 0
            {
                return Err(AUDIT);
            }
            self.audit
                .confirmed(chunk.offset as u32, chunk.words as u32)
                .await
                .map_err(|_| AUDIT)?;
        }
        Ok(())
    }

    async fn check(&self, chunk: WordStep) -> Result<(), Problem> {
        let n = chunk.words as u32;
        if chunk.confirmed {
            *self.confirming.lock().expect("word gate poisoned") = Some(chunk);
            #[cfg(test)]
            if matches!(self.pause, Some(super::PauseConfirmation::BeforeSave)) {
                std::future::pending::<()>().await;
            }
            self.audit
                .confirmed(chunk.offset as u32, n)
                .await
                .map_err(|_| AUDIT)?;
            #[cfg(test)]
            if matches!(self.pause, Some(super::PauseConfirmation::AfterSave)) {
                std::future::pending::<()>().await;
            }
            *self.confirming.lock().expect("word gate poisoned") = None;
            return Ok(());
        }
        if self.disconnect.has_changed().is_err() || self.caller.has_changed().is_err() {
            return Err(DISCONNECTED);
        }
        match self.key.recheck().await {
            RecheckVerdict::Valid => (),
            RecheckVerdict::Revoked {
                reason: crate::stream::RevokedReason::ApiKeyTripped,
            } => return Err((StatusCode::FORBIDDEN, "key_tripped")),
            RecheckVerdict::Revoked { .. } => return Err((StatusCode::FORBIDDEN, "key_invalid")),
            RecheckVerdict::Unknown => {
                return Err((StatusCode::SERVICE_UNAVAILABLE, "key_unavailable"))
            }
        }

        self.audit.sending(n).await.map_err(|_| AUDIT)?;
        self.reservation
            .check((self.count - chunk.offset as u32).div_ceil(960))
            .await
            .map_err(unavailable)?;
        let current = self.controller.status();
        if current.state != CollectionState::Running
            || current.mode != RunMode::Configured
            || current.run_id != self.run_id
        {
            return Err(CHANGED);
        }
        if !self.state.write_control.is_enabled() {
            return Err(DISABLED);
        }
        if self.disconnect.has_changed().is_err() || self.caller.has_changed().is_err() {
            return Err(DISCONNECTED);
        }
        Ok(())
    }
}

async fn dispatch(
    state: WriteState,
    mut extensions: Extensions,
    block: Resolved,
    range: &Range,
    values: Vec<serde_json::Value>,
    audit: Audit,
    started: Instant,
) -> Result<(WordProgress, Option<Problem>, Arc<Gate>), Problem> {
    if !block.block.writable {
        return Err((StatusCode::FORBIDDEN, "not_writable"));
    }
    let manager = &state.manager;
    if !word_block_admin::native_slmp(manager) {
        return Err(rejection(WordFailure::Hook));
    }
    let specs = specs(manager, &block, range).map_err(rejection)?;
    let items = specs
        .into_iter()
        .zip(values)
        .map(|(spec, v)| {
            let word = v
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| rejection(WordFailure::Invalid))?;
            Ok(WriteItem::new(spec, Value::F64(f64::from(word))))
        })
        .collect::<Result<Vec<_>, Problem>>()?;
    if !state.write_control.is_enabled() {
        return Err(DISABLED);
    }
    let controller = extensions
        .remove::<Arc<CollectionController>>()
        .ok_or(CHANGED)?;
    let current = controller.status();
    if current.state != CollectionState::Running || current.mode != RunMode::Configured {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "collection_not_running"));
    }
    let key = extensions
        .remove::<ApiKeyStreamCredential>()
        .ok_or(DENIED)?;
    let disconnect = extensions
        .get::<Connections>()
        .zip(extensions.get::<ConnectInfo<SocketAddr>>())
        .and_then(|(c, p)| c.subscribe(p.0))
        .ok_or(DISCONNECTED)?;
    let caller = extensions.remove::<Caller>().ok_or(DISCONNECTED)?.0;
    let generation = manager.word_block_generation();
    let id = block.connection_id;
    let conn = manager
        .plc_connections()
        .get(id)
        .await
        .map_err(|_| CHANGED)?;
    let reservation = word_blocks::reserve(
        manager,
        Some(&controller),
        &state.write_audit,
        &block,
        range.word_count.div_ceil(960),
    )
    .await
    .map_err(unavailable)?;
    let handle = manager
        .write_broker_handle_peek(id)
        .ok_or_else(|| rejection(WordFailure::Busy))?;
    // 送信済みの応答・監査は切断後も待つ。次の送信だけを hook で止める。
    let (_tx, cancelled) = oneshot::channel();
    let alive = (
        disconnect.clone(),
        caller.clone(),
        state.write_control.clone(),
    );
    let limits = WordLimits {
        connected: Some(Box::new(move || {
            alive.0.has_changed().is_ok() && alive.1.has_changed().is_ok() && alive.2.is_enabled()
        })),
        expected: WriteExpectation {
            target: crate::write_target::connection_fingerprint(&conn, None),
            generation: Some(generation),
        },
        start_by: started + Duration::from_millis(100),
        deadline: reservation.deadline(),
        step: step(&block),
        cancelled,
    };
    let gate = Arc::new(Gate {
        audit,
        reservation,
        disconnect,
        caller,
        key,
        state,
        controller,
        run_id: current.run_id,
        count: range.word_count,
        failure: Mutex::new(None),
        confirming: Mutex::new(None),
        #[cfg(test)]
        pause: extensions.remove::<super::PauseConfirmation>(),
    });
    let checks = gate.clone();
    let progress = handle
        .write_word_block(items, limits, move |chunk| {
            let gate = checks.clone();
            async move {
                if let Err(err) = gate.check(chunk).await {
                    *gate.failure.lock().expect("word gate poisoned") = Some(err);
                    return false;
                }
                true
            }
        })
        .await;
    let mut problem = (*gate.failure.lock().expect("word gate poisoned")).or_else(|| {
        progress.failure.map(|reason| match reason {
            WordFailure::Disconnected | WordFailure::Rejected => {
                (StatusCode::BAD_GATEWAY, "word_write_failed")
            }
            other => rejection(other),
        })
    });
    if problem.is_some() && problem != Some(AUDIT) && gate.reconcile(&progress).await.is_err() {
        problem = Some(AUDIT);
    }
    Ok((progress, problem, gate))
}

#[derive(Clone)]
struct Caller(watch::Receiver<()>);

pub(in crate::rest) async fn write(
    state: WriteState,
    tag: String,
    ctx: ApiKeyContext,
    input: WordWrite,
    mut extensions: Extensions,
    uri: &Uri,
) -> Response {
    // BoundServer の切断通知とは別に組込先でのハンドラ破棄も監視する。
    // 受付済みなら監査の確定まで manager の終了待ちに含める。
    let (_keep_alive, caller) = watch::channel(());
    extensions.insert(Caller(caller));
    let manager = state.manager.clone();
    let Some(task) = manager.detached().spawn(execute(
        state,
        tag,
        ctx,
        input,
        extensions,
        super::has_range(uri),
    )) else {
        return super::failure(WordFailure::Busy);
    };
    task.await
        .unwrap_or_else(|_| super::failure(WordFailure::Hook))
}

async fn execute(
    state: WriteState,
    tag: String,
    ctx: ApiKeyContext,
    input: WordWrite,
    extensions: Extensions,
    query_range: bool,
) -> Response {
    let started = Instant::now();
    let pool = state.manager.pool();
    let range = Range {
        offset: input.offset,
        word_count: input.values.len() as u32,
        wait_ms: 0,
    };
    let meta = WriteMeta::parse(input.correlation_id, input.on_behalf_of);
    let correlation = meta.as_ref().ok().and_then(WriteMeta::correlation_id);
    let operator = meta.as_ref().ok().and_then(WriteMeta::on_behalf_of);
    let block = word_blocks::lookup(&pool, &tag).await;
    let Ok(audit) = word_blocks::begin(
        &pool,
        ctx.id,
        &tag,
        block.as_ref().ok().and_then(Option::as_ref),
        range.offset,
        range.word_count,
        correlation,
        operator,
    )
    .await
    else {
        return super::failure(WordFailure::Hook);
    };
    let outcome = if meta.is_err() || query_range {
        Err(rejection(WordFailure::Invalid))
    } else if !ctx.has_write_scope(&tag) {
        Err(DENIED)
    } else {
        match block {
            Err(_) => Err(rejection(WordFailure::Hook)),
            Ok(None) if state.manager.rest_catalog(true).get(&tag).is_some() => {
                Err(rejection(WordFailure::Invalid))
            }
            Ok(None) => Err((StatusCode::NOT_FOUND, "not_found")),
            Ok(Some(block)) => {
                dispatch(
                    state,
                    extensions,
                    block,
                    &range,
                    input.values,
                    audit.clone(),
                    started,
                )
                .await
            }
        }
    };
    // 保持している予約は監査確定まで解放しない。
    let (progress, mut problem, _gate) = match outcome {
        Ok((progress, problem, gate)) => (progress, problem, Some(gate)),
        Err(e) => (WordProgress::default(), Some(e), None),
    };
    let confirmed = progress.confirmed as u32;
    let rejected = progress.rejected as u32;
    let unknown = progress.unknown as u32;
    let result = if unknown != 0 {
        "unknown"
    } else if problem.is_none() && confirmed == range.word_count && confirmed != 0 {
        "ok"
    } else if confirmed != 0 && confirmed < range.word_count {
        "partial"
    } else {
        "failed"
    };
    let reason = problem.map_or("ok", |(_, code)| code);
    if problem == Some(AUDIT)
        || audit
            .finish(result, reason, rejected, unknown, confirmed)
            .await
            .is_err()
    {
        problem = Some(AUDIT);
    }
    let (status, error) = problem.map_or((StatusCode::OK, None), |(status, code)| {
        (status, Some(code))
    });
    (
        status,
        Json(WordResult {
            tag,
            offset: range.offset,
            word_count: range.word_count,
            confirmed_words: confirmed,
            rejected_words: error.map(|_| rejected),
            unknown_words: error.map(|_| unknown),
            unsent_words: error.map(|_| range.word_count - confirmed - rejected - unknown),
            result: match (result, error) {
                ("ok", None) => "success",
                ("ok", Some(_)) => "failed",
                _ => result,
            },
            correlation_id: correlation.map(str::to_owned),
            error,
        }),
    )
        .into_response()
}
