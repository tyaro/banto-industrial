//! #1583: 通常タグの値・周期収集を経由しない SLMP ワード列の範囲指定。
mod write;
use super::{
    forbidden_response, tag_space::read_now_rejection_response, ApiKeyContext, CollectorManager,
    TagSpaceState,
};
use crate::{
    api_keys::HubScopeChecks,
    controller::{CollectionState, RunMode},
    stream::{ApiKeyStreamCredential, RecheckVerdict, SessionStreamCredential, StreamCredential},
    word_blocks::{self, Resolved},
};
use axum::{
    extract::{Query, Request},
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
    Extension, Json,
};
use banto_broker::{WordFailure, WordLimits, WriteExpectation};
use banto_driver_api::{DataType, TagKind, TagSpec};
use banto_plc::{slmp::address, Address};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::oneshot, time::Instant};
use utoipa::ToSchema;
pub(super) use write::{write, WordResult, WordWrite};

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum PauseConfirmation {
    BeforeSave,
    AfterSave,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Words {
    tag: String,
    offset: u32,
    word_count: u32,
    values: Vec<u16>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Range {
    offset: u32,
    word_count: u32,
    #[serde(default)]
    wait_ms: u32,
}

pub(super) fn has_range(uri: &Uri) -> bool {
    Query::<Vec<(String, String)>>::try_from_uri(uri).map_or(true, |fields| {
        fields
            .iter()
            .any(|(name, _)| matches!(name.as_str(), "offset" | "wordCount" | "values" | "waitMs"))
    })
}

pub(super) fn invalid() -> Response {
    failure(WordFailure::Invalid)
}

fn rejection(reason: WordFailure) -> (StatusCode, &'static str) {
    use WordFailure::*;
    match reason {
        Invalid => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_word_range"),
        Busy => (StatusCode::SERVICE_UNAVAILABLE, "word_block_busy"),
        Timeout => (StatusCode::GATEWAY_TIMEOUT, "word_block_timeout"),
        Cancelled => (StatusCode::SERVICE_UNAVAILABLE, "client_disconnected"),
        Changed => (StatusCode::CONFLICT, "word_block_changed"),
        Disconnected | Rejected => (StatusCode::BAD_GATEWAY, "word_read_failed"),
        Hook => (StatusCode::SERVICE_UNAVAILABLE, "word_block_unavailable"),
    }
}
fn failure(reason: WordFailure) -> Response {
    let (status, error) = rejection(reason);
    (status, Json(json!({"error":error}))).into_response()
}

// 割付全体を展開しない。送る範囲を確定してから、登録済みのドライバで各語を解決する。
fn specs(
    manager: &CollectorManager,
    block: &Resolved,
    range: &Range,
) -> Result<Vec<TagSpec>, WordFailure> {
    use WordFailure::Invalid;
    if !(1..=8192).contains(&range.word_count)
        || range
            .offset
            .checked_add(range.word_count)
            .is_none_or(|end| end > block.block.word_count)
    {
        return Err(Invalid);
    }
    let Some((device, base, None)) = Address::parse_slmp(&block.block.address)
        .ok()
        .and_then(|a| a.as_slmp())
    else {
        return Err(Invalid);
    };
    let first = base.checked_add(range.offset).ok_or(Invalid)?;
    address::check_word_span(device, first, range.word_count).map_err(|_| Invalid)?;
    let driver = manager.registry().get("slmp").ok_or(WordFailure::Hook)?;
    let kind = TagKind::numeric(DataType::U16);
    (0..range.word_count)
        .map(|i| {
            let text = address::format(device, first + i, None);
            let parsed = driver
                .base()
                .parse_address(&text, &kind)
                .map_err(|_| Invalid)?;
            Ok(TagSpec::new(parsed, kind.clone()))
        })
        .collect()
}

fn step(block: &Resolved) -> Duration {
    block
        .block
        .timing
        .as_ref()
        .map_or(Duration::from_secs(60), |t| {
            Duration::from_millis(u64::from(t.step_ms))
        })
}

struct CancelOnDrop(Option<oneshot::Sender<()>>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

pub(super) async fn read(
    state: TagSpaceState,
    tag: String,
    ctx: Option<Extension<ApiKeyContext>>,
    request: Request,
) -> Response {
    let started = Instant::now();
    let (mut parts, _) = request.into_parts();
    let manager = state.manager;
    let pool = manager.pool();
    let block = match word_blocks::lookup(&pool, &tag).await {
        Ok(Some(block)) => block,
        Ok(None) => {
            return read_now_rejection_response(tag, crate::read_path::ReadNowRejection::NotFound)
        }
        Err(_) => return failure(WordFailure::Hook),
    };
    let credential: Arc<dyn StreamCredential> = if let Some(Extension(ctx)) = ctx {
        if !ctx.can_read_value(&tag) {
            return forbidden_response();
        }
        let Some(key) = parts.extensions.remove::<ApiKeyStreamCredential>() else {
            return forbidden_response();
        };
        Arc::new(key)
    } else {
        let Some(session) = parts.extensions.remove::<SessionStreamCredential>() else {
            return forbidden_response();
        };
        Arc::new(session)
    };
    let Ok(Query(range)) = Query::<Range>::try_from_uri(&parts.uri) else {
        return invalid();
    };
    if range.wait_ms > 2000 {
        return invalid();
    }
    let wait_until = started + Duration::from_millis(u64::from(range.wait_ms));
    if !super::word_block_admin::native_slmp(&manager) {
        return failure(WordFailure::Hook);
    }
    let specs = match specs(&manager, &block, &range) {
        Ok(specs) => specs,
        Err(e) => return failure(e),
    };
    let status = state.controller.status();
    if status.state != CollectionState::Running || status.mode != RunMode::Configured {
        return failure(WordFailure::Busy);
    }
    let generation = manager.word_block_generation();
    let id = block.connection_id;
    let Ok(conn) = manager.plc_connections().get(id).await else {
        return failure(WordFailure::Changed);
    };
    let target = crate::write_target::connection_fingerprint(&conn, None);
    let Some(audit) = parts.extensions.remove::<super::WriteAuditService>() else {
        return failure(WordFailure::Hook);
    };
    let reservation = match word_blocks::reserve_until(
        &manager,
        Some(&state.controller),
        &audit,
        &block,
        range.word_count.div_ceil(480),
        wait_until,
    )
    .await
    {
        Ok(r) => r,
        Err(word_blocks::Error::Conflict) => return failure(WordFailure::Changed),
        Err(_) => return failure(WordFailure::Busy),
    };
    let Some(handle) = manager.write_broker_handle_peek(id) else {
        return failure(WordFailure::Busy);
    };
    let (tx, cancelled) = oneshot::channel();
    let _cancel = CancelOnDrop(Some(tx));
    let limits = WordLimits {
        connected: None,
        expected: WriteExpectation {
            target,
            generation: Some(generation),
        },
        start_by: wait_until.min(Instant::now()) + Duration::from_millis(100),
        deadline: reservation.deadline(),
        step: step(&block),
        cancelled,
    };
    let refusal = Arc::new(Mutex::new(None));
    let hook_refusal = refusal.clone();
    let result = handle
        .read_word_block(specs, limits, move |chunk| {
            let reservation = reservation.clone();
            let controller = state.controller.clone();
            let credential = credential.clone();
            let refusal = hook_refusal.clone();
            async move {
                let reason = match credential.recheck().await {
                    RecheckVerdict::Revoked { .. } => Some(StatusCode::FORBIDDEN),
                    RecheckVerdict::Unknown => Some(StatusCode::SERVICE_UNAVAILABLE),
                    RecheckVerdict::Valid => match reservation
                        .check((range.word_count - chunk.offset as u32).div_ceil(480))
                        .await
                    {
                        Err(word_blocks::Error::Conflict) => Some(StatusCode::CONFLICT),
                        Err(_) => Some(StatusCode::SERVICE_UNAVAILABLE),
                        Ok(()) => None,
                    },
                };
                let current = controller.status();
                let changed = current.state != CollectionState::Running
                    || current.run_id != status.run_id
                    || current.mode != RunMode::Configured;
                let reason = reason.or(changed.then_some(StatusCode::CONFLICT));
                *refusal.lock().expect("word read gate poisoned") = reason;
                reason.is_none()
            }
        })
        .await;
    match result {
        Ok(values) if values.len() == range.word_count as usize => Json(Words {
            tag,
            offset: range.offset,
            word_count: range.word_count,
            values,
        })
        .into_response(),
        Ok(_) => failure(WordFailure::Rejected),
        Err(WordFailure::Hook) => match *refusal.lock().expect("word read gate poisoned") {
            Some(StatusCode::FORBIDDEN) => forbidden_response(),
            Some(StatusCode::CONFLICT) => failure(WordFailure::Changed),
            _ => failure(WordFailure::Busy),
        },
        Err(reason) => failure(reason),
    }
}
