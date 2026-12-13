//! gRPC タグ空間 API (T4、docs/hub/tag-server-design.md §5.4「gRPC（T4）」)。
//!
//! `proto/tagserver/v1/tagserver.proto`(リポジトリルート相対)を
//! `build.rs` が `tonic-prost-build` でビルド時コード生成し
//! (`OUT_DIR`、コミットしない)、この module がそれを
//! [`tagserver_v1`] としてラップする。ポートは REST と分離
//! (既定 50051、設計 §8・[`crate::settings::DEFAULT_GRPC_PORT`])。bind
//! アドレスは既定 `127.0.0.1`(2026-08-08 オーナー決定、
//! docs/improvement-plan.md H3・[`crate::settings::DEFAULT_GRPC_BIND`])
//! で、以前のように無条件で `0.0.0.0`(全インターフェース)へ bind する
//! ことはない([`GrpcServer::apply`] のdoc comment参照)。
//!
//! ## 意味論は REST/WS と完全に同一(設計 §5.4)
//!
//! - **catalog / 現在値**: `crate::hub::{CollectorManager, TagEntry,
//!   effective_sample}` を読むだけで完結する(REST の `v1_tags`/`v1_values`
//!   と同じ土台)。
//! - **購読(`StreamValues`)**: パターン解釈・resolve・on_change diff・
//!   interval クランプは `crate::subscribe_core` を経由し、`crate::stream`
//!   （WebSocket）と完全に共有する。250ms 評価・初期スナップショット必須・
//!   スロットルなしの規律もそこから来る。バックプレッシャは WS の
//!   `mpsc`満杯 → close frame と同じ発想で、送信チャネル（[`STREAM_QUEUE_CAPACITY`]）
//!   が満杯なら黙って送信タスクを終了させる(`try_send` の `Err` でループを
//!   抜ける - gRPC のストリームは「サーバー側が終了する」ことがそのまま
//!   「切断」に相当し、WS の明示的な close frame に相当するものは不要)。
//! - **`config_changed` 相当の通知は送らない**: proto にその専用メッセージを
//!   持たせていない(設計のメッセージスケッチが `TagValue`/`ValueBatch`
//!   中心であるため)。新規タグの出現は WS と同じ仕組み(250ms ごとに
//!   `crate::subscribe_core::resolve` が最新の `TagMap` へ再照合する)で
//!   暗黙に処理される - クライアントは「ワイルドカード購読に新しい
//!   `ValueBatch` が来る」ことでしか構成変更を検知できない点が WS との
//!   唯一の意味論差(WS は加えて `op: "config_changed"` の明示通知も送る)。
//! - **書き込み(`WriteValue`)**: ゲート1〜8の本体は `crate::write_path::execute_write`
//!   に**完全に**委譲する(REST の `POST /api/v1/values/{tag}` と1つの
//!   実装を共有 - 実装指示「二重実装は絶対に不可」)。このモジュールが
//!   独自に持つのは (a) 認証(後述)、(b) `write:{tag}` スコープの完全一致
//!   検査、(c) proto の `oneof num|bool` から
//!   `crate::write_path::RequestedValue` への正規化(型は潰さない - gate 7
//!   が data_type との対称性を検査するため)、
//!   (d) [`write_rejection_status`] による `tonic::Status` への変換、の4つ
//!   だけ。
//!
//! ## 認証(設計 §5.4「認証」)
//!
//! metadata `authorization: Bearer bh_...`(**API キーのみ** - セッション
//! token は gRPC では受けない、設計「機械クライアント専用 IF」)。
//!
//! **実装判断: interceptor ではなく各ハンドラ冒頭**(設計は「tonic の
//! interceptor または各ハンドラ冒頭で」のどちらも許容している)。tonic の
//! `Interceptor` はサービス全体(`TagServiceServer<T>`)に1枚被せる形の
//! ミドルウェアで、`WriteValue` だけスコープ要件が違う(`read` 不要・
//! `write:{tag}` は body(`tag` フィールド)を見ないと判定できない)ことを
//! interceptor 側で分岐するには、`tonic::Request<()>` から呼び出された
//! gRPC メソッド名を取り出す必要があり、REST の
//! `require_tag_space_auth`(パスで判定)より複雑になる。各ハンドラの
//! 冒頭で [`GrpcService::authenticate`] を呼ぶ方式は REST の
//! `v1_write_value`(認証ミドルウェア通過後にハンドラ自身がさらに
//! `write:{tag}` を検査する)と同じ構造で、認証ロジックの分岐点を1箇所
//! （[`GrpcService::authenticate`]）に保ったまま各ハンドラが要件
//! （`read` 必須か否か）だけを渡せる。
//!
//! `Revoked`/`Tripped`/未認証は REST と同じく `crate::audit::AuditLogService`
//! に `denied` を記録する(`origin: "grpc"`)。エラー写像は
//! [`GrpcService::authenticate`] の doc comment参照。
//!
//! ## ストリーミングの接続中の再検証（#442）
//!
//! ストリーミングの RPC は `StreamValues` と `StreamEvents` の 2 つ（ほかは単発）。
//! どちらも、開いた API キーを接続中も [`crate::stream::REVALIDATE_INTERVAL`]
//! （15 秒）ごとに照合し直す。仕組みは WebSocket（`crate::stream` の doc comment
//! 「接続中の再検証」）と同じ `Revalidator` と `ApiKeyStreamCredential`
//! （照合 1 回の上限 5 秒・次の期限は照合が終わってから・照合は配信と並行・
//! 照合できないときは続ける）で、gRPC 側が持つのは送信のループ
//! （`drive_stream`）と、終わり方の変換（[`revoked_stream_status`]）だけ:
//!
//! - 失効・期限切れ・存在しない → `UNAUTHENTICATED`、トリップ →
//!   `PERMISSION_DENIED`（`key_tripped`）。接続時の拒否（#435）と同じ分類・同じ
//!   文面。値のキューが満杯でもこのステータスが先に届く（`GuardedStream`）。
//! - 照合できない（DB エラー・タイムアウト）→ 続ける。
//! - クライアントが切断したら（応答のストリームが捨てられたら）すぐ止まる。
//!   以前の `StreamEvents` は次のイベントを送ろうとして初めて切断に気づいて
//!   いた。
//!
//! gRPC はセッション token を受けない（上の「認証」）ので、セッションで開く
//! ストリームは無い。
//!
//! ## H10 ③: per-tag read スコープ(Option B、
//! docs/archive/h10-3-read-scope-proposal.md §5・§6、REST/WS と同じ絞り方)
//!
//! `GetCatalog` は絞らない(全タグ・PLC アドレス込みで返す - 案 B の核、
//! `has_any_read` だけを要求)。`ReadValues`/`StreamValues` はそれぞれの
//! ハンドラが [`GrpcService::authenticate`] から受け取った
//! `ApiKeyContext` で `can_read_value` を適用する:
//! `ReadValues` は明示 `tags` にスコープ外を含めば `PERMISSION_DENIED`、
//! 省略(全件)時はスコープ外を黙って除く。`StreamValues` は
//! `crate::subscribe_core::{initial_values, evaluate}` の `scope` 引数に
//! `Some(&ctx)` を渡し、resolve したマッチ集合をスコープで交差させる
//! （`crate::stream` の WebSocket 実装と同じ絞り方 - 同モジュールの doc
//! comment「per-tag read スコープの交差」参照）。

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use banto_collect::Quality;
use banto_server::ServerEvent;
use futures_util::StreamExt;
use serde_json::json;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tokio_stream::Stream;
use tonic::transport::Server;
use tonic::{Request, Response, Status};

use crate::api_keys::HubScopeChecks;
use crate::api_keys::{
    api_key_verdict, ApiKeyContext, ApiKeyRejection, ApiKeysService, UnauthenticatedReason,
};
use crate::audit::{AuditEntry, AuditLogService};
use crate::computed::ServerTagStore;
use crate::controller::CollectionController;
use crate::hub::{read_current, CollectorManager, Route, TagEntry};
use crate::settings::GrpcSettings;
use crate::stream::{
    ApiKeyStreamCredential, RecheckVerdict, Revalidator, RevokedReason, StreamRevalidationTiming,
};
use crate::subscribe_core::{
    self, interval_floor_ms, Mode, Subscription, TagPattern, EVAL_TICK_MS,
};
use crate::write_audit::WriteAuditService;
use crate::write_control::WriteControl;
use crate::write_path::{self, WriteRejection};
use crate::write_rate::WriteRateLimiter;

/// `build.rs`(`tonic-prost-build`)が生成した型一式。proto のパッケージ名
/// `tagserver.v1` をそのままモジュール名にする(prost の既定の命名規則)。
pub mod tagserver_v1 {
    include!(concat!(env!("OUT_DIR"), "/tagserver.v1.rs"));
}

use tagserver_v1::tag_service_server::{TagService as TagServiceTrait, TagServiceServer};
use tagserver_v1::{
    tag_value, write_value_request, Event as ProtoEvent, GetCatalogRequest, GetCatalogResponse,
    Quality as ProtoQuality, ReadValuesRequest, ReadValuesResponse, StreamEventsRequest,
    StreamValuesRequest, SubscribeMode, TagEntry as ProtoTagEntry, TagValue as ProtoTagValue,
    ValueBatch, WriteValueRequest, WriteValueResponse,
};

/// gRPC ストリーム(`StreamValues`/`StreamEvents`)の送信チャネル容量 -
/// `crate::stream::OUTBOUND_QUEUE_CAPACITY` と同じ桁(設計 §5.2 要件6
/// 「送信キュー(mpsc、容量 256 程度)」を gRPC 側にもそのまま適用)。
const STREAM_QUEUE_CAPACITY: usize = 256;

// --- 型変換 -------------------------------------------------------------------

fn to_proto_quality(quality: Quality) -> ProtoQuality {
    match quality {
        Quality::Good => ProtoQuality::Good,
        Quality::Bad => ProtoQuality::Bad,
        Quality::Stale => ProtoQuality::Stale,
    }
}

fn to_proto_tag_entry(entry: &TagEntry, restricted: bool) -> ProtoTagEntry {
    let (connection_id, group_id, tag_id) = entry.ids;
    ProtoTagEntry {
        external_name: entry.external_name.clone(),
        connection_id,
        group_id,
        tag_id,
        connection: entry.connection.clone(),
        group: entry.group.clone(),
        name: entry.name.clone(),
        address: entry.address.clone(),
        data_type: entry.data_type.clone(),
        unit: entry.unit.clone(),
        decimals: entry.decimals,
        period_ms: entry.period_ms,
        enabled: entry.enabled,
        writable: entry.writable,
        tag_kind: entry.tag_kind.clone(),
        // REST と同様に、非公開グループがある間は入力名を含みうる式を伏せる。
        expression: if restricted {
            None
        } else {
            entry.expression.clone()
        },
        retain: entry.retain,
    }
}

/// `crate::hub::effective_sample` の結果を [`ProtoTagValue`] へ包む -
/// REST の `crate::rest::value_entry`/WS の `ValueWire::from` と同じ変換点
/// (このモジュールの doc comment「意味論は REST/WS と完全に同一」参照)。
/// `str` oneof は使わない(T4 時点では `CurrentSample::value` が常に
/// `Option<f64>` - proto 自身の doc comment参照)。
fn tag_value_from_sample(
    external_name: &str,
    entry: &TagEntry,
    collect: Option<&banto_collect::CurrentValuesHandle>,
    server_store: &ServerTagStore,
    now_ms: i64,
) -> ProtoTagValue {
    let (v, q, t) = read_current(entry, collect, server_store, now_ms);
    ProtoTagValue {
        tag: external_name.to_string(),
        value: v.map(tag_value::Value::Num),
        quality: to_proto_quality(q) as i32,
        timestamp_ms: t,
    }
}

/// `CollectEvent` の中継(設計「kind/connection(外部名)/tag_key/level/value/
/// detail/ts_ms」)。`crate::stream::send_event`(WS の `EventWire`)と同じ
/// 情報源・同じ「接続キー → 外部名」解決(`crate::stream::resolve_connection_name`
/// を共有 - `banto_collect` の内部キー形式 `"conn:{id}"` は WS/gRPC どちらも
/// 外部名(接続の `name` 列)へ解決してから送る)。見つからなければ
/// (削除された接続の残留イベント等)`None` のまま送る - proto の
/// `optional` フィールドがそのまま「無ければ送らない」を表す。
async fn to_proto_event(
    event: &banto_collect::CollectEvent,
    manager: &CollectorManager,
) -> Option<ProtoEvent> {
    let connection = match &event.connection_key {
        Some(key) => crate::stream::resolve_connection_name(&manager.pool(), key).await,
        None => None,
    };
    let view = manager.published(Route::Grpc);
    let map = view.as_map();
    let restricted = map.restricted();
    if restricted && !map.event_visible(event.tag_key.as_deref()) {
        return None;
    }
    Some(ProtoEvent {
        kind: event.kind.as_str().to_string(),
        connection,
        tag_key: event.tag_key.clone(),
        level: event.level.map(|l| l.as_str().to_string()),
        value: event.value,
        detail: if restricted {
            None
        } else {
            event.detail.clone()
        },
        timestamp_ms: event.ts_ms,
    })
}

fn to_proto_value_batch(
    timestamp_ms: i64,
    values: Vec<subscribe_core::ResolvedValue>,
) -> ValueBatch {
    ValueBatch {
        timestamp_ms,
        values: values
            .into_iter()
            .map(|rv| ProtoTagValue {
                tag: rv.tag,
                value: rv.v.map(tag_value::Value::Num),
                quality: to_proto_quality(rv.q) as i32,
                timestamp_ms: rv.t,
            })
            .collect(),
    }
}

/// [`crate::write_path::WriteRejection`] を `tonic::Status` へ変換する
/// (設計 §5.4「gRPC 側のエラー写像」)。REST 側の対応物は
/// `crate::rest::write_rejection_response`。コード対応表:
///
/// | REST | gRPC |
/// | --- | --- |
/// | 404 | `NOT_FOUND` |
/// | 403 | `PERMISSION_DENIED` |
/// | 409 | `FAILED_PRECONDITION` |
/// | 422 | `INVALID_ARGUMENT` |
/// | 429 | `RESOURCE_EXHAUSTED` |
/// | 501 | `UNIMPLEMENTED` |
/// | 502 `write_failed` | `UNAVAILABLE` |
/// | 502 `write_uncertain`(#1201。結果不明なので再試行してよい合図にしない) | `UNKNOWN` |
/// | 503 | `UNAVAILABLE`(collection_not_running) / `FAILED_PRECONDITION`(writes_disabled) |
/// | 500(監査書き込み失敗等、防御的分岐) | `INTERNAL` |
///
/// message は常に `"{rest_error_code}: {detail}"`(detail が無ければ
/// `rest_error_code` のみ)- 設計「detail 文字列でコード名を併記」の実現。
///
/// #1201: `audit_id`(監査の行を作った後の失敗だけ `Some`)は metadata `audit-id`、
/// 受けていれば `correlation_id` は metadata `correlation-id` に載せる。
fn write_rejection_status(
    rejection: WriteRejection,
    audit_id: Option<i64>,
    correlation_id: Option<&str>,
) -> Status {
    let code = match &rejection {
        WriteRejection::CollectionNotRunning(_) => tonic::Code::Unavailable,
        WriteRejection::NotFound => tonic::Code::NotFound,
        WriteRejection::NotWritable => tonic::Code::PermissionDenied,
        WriteRejection::TagDisabled => tonic::Code::FailedPrecondition,
        WriteRejection::UnsupportedProtocol => tonic::Code::Unimplemented,
        WriteRejection::WritesDisabled => tonic::Code::FailedPrecondition,
        WriteRejection::RateLimited => tonic::Code::ResourceExhausted,
        WriteRejection::UnsupportedValueType(_)
        | WriteRejection::InvalidCorrelationId
        | WriteRejection::InvalidOnBehalfOf
        | WriteRejection::ValueOutOfRange(_)
        | WriteRejection::InvalidAddress(_) => tonic::Code::InvalidArgument,
        WriteRejection::WriteFailed(_) => tonic::Code::Unavailable,
        // #1201: 結果不明は再試行してよい合図(UNAVAILABLE)にしない。
        WriteRejection::WriteUncertain(_) => tonic::Code::Unknown,
        WriteRejection::AuditWriteFailed | WriteRejection::Internal(_) => tonic::Code::Internal,
        // #1525: 保存した書き込み先との不一致。REST の 409 に対応する。
        WriteRejection::WriteTargetChanged(_) => tonic::Code::FailedPrecondition,
        // T20-3a: `execute_write`(単票、この関数が変換する唯一の呼び出し
        // 元)は `BatchAborted`/`DuplicateTagInBatch` を絶対に返さない -
        // `write_path`の各バリアントのdoc comment参照。バッチ専用の
        // [`crate::write_path::execute_write_batch`] は別の応答形
        // (`crate::rest`の per-entry 封筒)を使い、この関数は通らない。
        WriteRejection::BatchAborted => unreachable!(
            "execute_write は BatchAborted を返さない - execute_write_batch 専用の結果"
        ),
        WriteRejection::DuplicateTagInBatch(_) => unreachable!(
            "execute_write は DuplicateTagInBatch を返さない - execute_write_batch 専用の結果"
        ),
        WriteRejection::BatchTooLarge => unreachable!(
            "execute_write は BatchTooLarge を返さない - execute_write_batch 専用の結果"
        ),
    };
    let rest_code = rejection.rest_error_code();
    let message = match rejection.detail() {
        Some(detail) => format!("{rest_code}: {detail}"),
        None => rest_code.to_string(),
    };
    let mut status = Status::new(code, message);
    if let Some(id) = audit_id {
        if let Ok(value) = id.to_string().parse() {
            status.metadata_mut().insert("audit-id", value);
        }
    }
    // metadata の値は ASCII のみ。`correlation_id` は検証済みで必ず ASCII。
    if let Some(Ok(value)) = correlation_id.map(str::parse) {
        status.metadata_mut().insert("correlation-id", value);
    }
    status
}

// --- 認証 ---------------------------------------------------------------------

/// [`GrpcService::authenticate`] が呼び出し元に求めるスコープ要件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequireScope {
    /// `GetCatalog`/`ReadValues`/`StreamValues`/`StreamEvents` - `read`
    /// スコープ必須(設計「ApiKeysService::lookup(read スコープ...)」)。
    Read,
    /// `WriteValue` - `read` は要求しない(`write:{tag}` の完全一致は
    /// ハンドラ自身が別途検査する、REST の `v1_write_value` と同じ構造)。
    None,
}

/// metadata `authorization: Bearer bh_...` から API キーを取り出す
/// （[`GrpcService::authenticate`] の doc comment 参照）。
fn bearer_api_key<T>(request: &Request<T>) -> Result<&str, Status> {
    let token = request
        .metadata()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let Some(token) = token else {
        return Err(Status::unauthenticated(
            "authorization メタデータ(Bearer bh_...)が必要です",
        ));
    };
    if !token.starts_with("bh_") {
        return Err(Status::unauthenticated(
            "gRPC は API キー(bh_...)のみ認証できます。セッション token は使えません",
        ));
    }
    Ok(token)
}

// --- ストリーミングの接続中の再検証（#442） --------------------------------------

/// gRPC のストリーミングの応答。値のキュー（容量 [`STREAM_QUEUE_CAPACITY`]）とは
/// 別に、終わり方のステータスを 1 つだけ受け取る口を持ち、**そちらを優先する**
/// （WebSocket の `close_tx` を writer が `biased` で優先するのと同じ理由: 値の
/// キューが満杯でも、失効のステータスは必ず届く。届けた時点で、キューに残った
/// 値は捨てる - 失効が確認された後の値は渡さない）。
///
/// 終わり方のステータスの送り手が何も送らずに消えた（バックプレッシャ・
/// 構成の終了など従来どおりの終わり方）ときは、キューに残った値を渡してから
/// 普通に終わる（`OK`、従来どおり）。
struct GuardedStream<T> {
    values: mpsc::Receiver<Result<T, Status>>,
    terminal: Option<oneshot::Receiver<Status>>,
    finished: bool,
}

impl<T> Stream for GuardedStream<T> {
    type Item = Result<T, Status>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.finished {
            return Poll::Ready(None);
        }
        if let Some(terminal) = this.terminal.as_mut() {
            match Pin::new(terminal).poll(cx) {
                Poll::Ready(Ok(status)) => {
                    this.finished = true;
                    this.terminal = None;
                    this.values.close();
                    return Poll::Ready(Some(Err(status)));
                }
                // 送り手が何も送らずに消えた: 従来どおりの終わり方。
                Poll::Ready(Err(_)) => this.terminal = None,
                Poll::Pending => {}
            }
        }
        match this.values.poll_recv(cx) {
            // #444 レビュー（P2）: 値の側が終わっていても、終わり方のステータスが
            // まだ確定していなければ終わりにしない。上の `terminal.poll` が
            // `Pending` を返した直後に、別のワーカーの `drive_stream` が
            // ステータスを送って値の送り手ごと消えると、ここで `None`（正常な
            // 終わり）を返してステータスを取りこぼす。`terminal.poll` が登録した
            // waker は、ステータスが送られたときにも、送られずに送り手が消えた
            // ときにも起こされる（`drive_stream` はどの終わり方でも送り手を
            // 送るか捨てるので、必ずどちらかになる）ので、再 poll で確定する。
            Poll::Ready(None) if this.terminal.is_some() => Poll::Pending,
            other => other,
        }
    }
}

/// gRPC のストリーミング 1 本の送信側。`source` の値を流しながら、同じ
/// [`Revalidator`]（WebSocket と共有、`crate::stream` の doc comment「接続中の
/// 再検証」）で資格情報を照合し直す:
///
/// - **使えないと確認できた**（[`RecheckVerdict::Revoked`]）→ そのステータス
///   （[`revoked_stream_status`]）でストリームを終える。
/// - **照合できない**（[`RecheckVerdict::Unknown`]、DB エラー・タイムアウト）→
///   続ける（次の期限でもう一度照合する）。
/// - **切断**（クライアントが応答のストリームを捨てた = `values` の受け手が
///   消えた）→ すぐ終わる。照合中の future も [`Revalidator`] ごと捨てる。
///
/// タイマーはストリーム 1 本につき 1 つ（この関数のローカルの `revalidator`）で、
/// 別タスクは起こさない。照合は `select!` の 1 分岐として配信と並行に進む。
async fn drive_stream<T: Send + 'static>(
    mut source: Pin<Box<dyn Stream<Item = T> + Send>>,
    values: mpsc::Sender<Result<T, Status>>,
    terminal: oneshot::Sender<Status>,
    mut revalidator: Revalidator,
) {
    let mut terminal = Some(terminal);
    loop {
        tokio::select! {
            verdict = revalidator.next_verdict() => match verdict {
                RecheckVerdict::Revoked { reason } => {
                    if let Some(terminal) = terminal.take() {
                        let _ = terminal.send(revoked_stream_status(reason));
                    }
                    return;
                }
                // 照合できない（DB エラー・タイムアウト）ときは終えない。
                RecheckVerdict::Valid | RecheckVerdict::Unknown => {}
            },
            () = values.closed() => return,
            item = source.next() => match item {
                // 設計「バックプレッシャは送信バッファ満杯で切断」-
                // `try_send` が `Full`(または受信側 drop 済みの `Closed`)なら
                // ストリームを終える(従来どおり)。
                Some(item) => {
                    if values.try_send(Ok(item)).is_err() {
                        return;
                    }
                }
                None => return,
            },
        }
    }
}

/// [`drive_stream`] を起こし、クライアントに返す応答のストリームを作る。
/// `initial` は最初に必ず送る値（`StreamValues` の初期スナップショット）。
fn spawn_guarded_stream<T: Send + 'static>(
    initial: Option<T>,
    source: Pin<Box<dyn Stream<Item = T> + Send>>,
    revalidator: Revalidator,
) -> GuardedStream<T> {
    let (tx, rx) = mpsc::channel(STREAM_QUEUE_CAPACITY);
    let (terminal_tx, terminal_rx) = oneshot::channel();
    if let Some(initial) = initial {
        // 作ったばかりのチャネルなので失敗しない。
        let _ = tx.try_send(Ok(initial));
    }
    tokio::spawn(drive_stream(source, tx, terminal_tx, revalidator));
    GuardedStream {
        values: rx,
        terminal: Some(terminal_rx),
        finished: false,
    }
}

/// #442: 使えないと確認できた資格情報で、gRPC のストリームを終えるステータス。
/// 接続時の拒否（[`api_key_rejection_status`]、#435）と同じ分類・同じ文面:
/// 失効・期限切れ・存在しない → `UNAUTHENTICATED`、トリップ →
/// `PERMISSION_DENIED`（`key_tripped`）。
///
/// gRPC は API キーでしか開けない（[`GrpcService::authenticate`]）ので、
/// セッション・ローカル管理モードの理由はここへは届かない。型の上で網羅するために
/// `UNAUTHENTICATED` を当てておく。
pub(crate) fn revoked_stream_status(reason: RevokedReason) -> Status {
    use UnauthenticatedReason as U;
    match reason {
        RevokedReason::ApiKeyRevoked => {
            api_key_rejection_status(ApiKeyRejection::Unauthenticated(U::Revoked))
        }
        RevokedReason::ApiKeyExpired => {
            api_key_rejection_status(ApiKeyRejection::Unauthenticated(U::Expired))
        }
        RevokedReason::ApiKeyNotFound => {
            api_key_rejection_status(ApiKeyRejection::Unauthenticated(U::NotFound))
        }
        RevokedReason::ApiKeyTripped => api_key_rejection_status(ApiKeyRejection::Tripped),
        RevokedReason::SessionRevoked => Status::unauthenticated(reason.as_str()),
    }
}

// --- サービス本体 ---------------------------------------------------------------

/// `TagService`(gRPC)の実装。REST の `TagSpaceState`/`WriteState` を
/// 1つの構造体にまとめたもの - gRPC は1つの `tonic::Request` にどの
/// メソッドかが紐づくため、REST のように読み取り用/書き込み用で状態型を
/// 分ける必要がない。`Clone` は安価(`Arc`/`SqlitePool` バックドの
/// フィールドのみ)。
#[derive(Clone)]
pub struct GrpcService {
    manager: Arc<CollectorManager>,
    collection_controller: Option<Arc<CollectionController>>,
    api_keys: ApiKeysService,
    audit: AuditLogService,
    write_audit: WriteAuditService,
    write_control: Arc<WriteControl>,
    rate_limiter: Arc<AsyncMutex<WriteRateLimiter>>,
    events: broadcast::Sender<ServerEvent>,
    /// #442: ストリーミングの再検証の間隔と上限（本番は 15 秒 / 5 秒）。
    revalidation: StreamRevalidationTiming,
}

impl GrpcService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        manager: Arc<CollectorManager>,
        api_keys: ApiKeysService,
        audit: AuditLogService,
        write_audit: WriteAuditService,
        write_control: Arc<WriteControl>,
        rate_limiter: Arc<AsyncMutex<WriteRateLimiter>>,
        events: broadcast::Sender<ServerEvent>,
    ) -> Self {
        Self {
            manager,
            collection_controller: None,
            api_keys,
            audit,
            write_audit,
            write_control,
            rate_limiter,
            events,
            revalidation: StreamRevalidationTiming::default(),
        }
    }

    /// #442: ストリーミングの再検証の間隔と上限を差し替える（テスト用。本番は
    /// 既定の 15 秒 / 5 秒のまま呼ばない。WebSocket 側で router に
    /// `Extension(StreamRevalidationTiming)` を重ねるのと同じ役割）。
    pub fn with_revalidation_timing(mut self, timing: StreamRevalidationTiming) -> Self {
        self.revalidation = timing;
        self
    }

    /// Enable the T14-4 stopped-state write gate for production wiring.
    /// `new` intentionally remains ungated for legacy integration tests and
    /// embedders that construct the service directly.
    pub fn with_controller(mut self, controller: Arc<CollectionController>) -> Self {
        self.collection_controller = Some(controller);
        self
    }

    /// `authorization: Bearer bh_...` メタデータを照合する - このモジュール
    /// の doc comment「認証」参照。
    ///
    /// - metadata が無い、`Bearer ` で始まらない、または `bh_` で始まらない
    ///   (セッション token 相当) → `UNAUTHENTICATED`(設計「セッション
    ///   token は gRPC では受けない」)
    /// - [`ApiKeyLookup::Valid`] → `require == Read` のときのみ `read`
    ///   スコープを要求(無ければ `PERMISSION_DENIED`)。`last_used_at` を
    ///   60秒スロットルで更新(REST と同じ [`crate::api_keys::should_touch_last_used`])
    /// - [`ApiKeyLookup::Revoked`] → `UNAUTHENTICATED` + audit_log 記録
    /// - [`ApiKeyLookup::Tripped`] → `PERMISSION_DENIED` + audit_log 記録
    ///   (read/write いずれも拒否 - REST と同じ規律)
    /// - [`ApiKeyLookup::Expired`]（H10 ①、docs/improvement-plan.md・
    ///   2026-08-08 オーナー決定）→ `UNAUTHENTICATED` + audit_log 記録
    ///   （`Revoked` と同じ扱い - REST の `require_tag_space_auth` と同じ
    ///   規律）
    /// - [`ApiKeyLookup::NotFound`] → `UNAUTHENTICATED`(記録しない - REST
    ///   の `require_tag_space_auth` と同じ理由、偽装キーは「誰が」を
    ///   特定できないノイズ)
    async fn authenticate<T>(
        &self,
        request: &Request<T>,
        require: RequireScope,
    ) -> Result<ApiKeyContext, Status> {
        let token = bearer_api_key(request)?;

        // H10 ①: 期限切れ判定 ([`crate::api_keys::ApiKeysService::lookup`])
        // に使う「今」も、last_used_at 更新に使う「今」も同じ
        // `self.manager.clock()` から一度だけ取る(REST の
        // `require_tag_space_auth` と同じ規約)。
        let now_ms = self.manager.clock().now_ms();
        // #435: 使えないキーの応答は `api_key_verdict` →
        // [`api_key_rejection_status`] の 1 か所で決める（REST・MCP と同じ分類）。
        match api_key_verdict(self.api_keys.check(token, now_ms).await) {
            Ok(ctx) => {
                // H10 ③(Option B): 「read 系 RPC に入れるか」だけを見る
                // ゲート(has_any_read = 素の read か任意の read:... を1つ
                // でも持つか)。個々のタグの値を読めるか(can_read_value)は
                // ここでは判定しない - `GetCatalog` は絞らず、
                // `ReadValues`/`StreamValues` は各ハンドラが ctx を使って
                // 個別に絞る(`crate::api_keys::ApiKeyContext` の doc
                // comment「read のタグ単位化」参照)。
                if require == RequireScope::Read && !ctx.has_any_read() {
                    return Err(Status::permission_denied("read スコープが必要です"));
                }
                if let Err(err) = self
                    .api_keys
                    .touch_last_used(ctx.id, now_ms, ctx.last_used_at_ms)
                    .await
                {
                    eprintln!("banto-hub: gRPC API キーの last_used_at 更新に失敗しました: {err}");
                }
                Ok(ctx)
            }
            Err((rejection, denied)) => {
                if let Some(denied) = denied {
                    self.record_denied(denied.id, denied.reason, &denied.name)
                        .await;
                }
                Err(api_key_rejection_status(rejection))
            }
        }
    }

    /// #442: ストリーミングの RPC（`StreamValues` / `StreamEvents`）の認証。
    /// [`Self::authenticate`]（`read` 必須）に通ったら、同じキーを接続中に
    /// 照合し直す [`Revalidator`] も返す（照合は WebSocket の `/api/v1/stream` と
    /// 同じ `ApiKeyStreamCredential`）。最初の期限はここから 1 周期後。
    async fn authenticate_stream<T>(
        &self,
        request: &Request<T>,
    ) -> Result<(ApiKeyContext, Revalidator), Status> {
        let ctx = self.authenticate(request, RequireScope::Read).await?;
        let token = bearer_api_key(request)?.to_string();
        let credential = Arc::new(ApiKeyStreamCredential::new(
            self.api_keys.clone(),
            token,
            self.manager.clone(),
        ));
        Ok((ctx, Revalidator::new(credential, self.revalidation)))
    }

    async fn record_denied(&self, id: i64, reason: &str, name: &str) {
        self.audit
            .record(AuditEntry {
                actor_username: None,
                actor_role: None,
                actor_id: None,
                actor_uid: None,
                actor_kind: None,
                action: "denied",
                resource: "api_keys",
                entity_id: Some(&id.to_string()),
                detail: Some(json!({ "reason": reason, "name": name, "origin": "grpc" })),
                origin: "grpc",
                result: "denied",
            })
            .await;
    }
}

#[tonic::async_trait]
impl TagServiceTrait for GrpcService {
    async fn get_catalog(
        &self,
        request: Request<GetCatalogRequest>,
    ) -> Result<Response<GetCatalogResponse>, Status> {
        self.authenticate(&request, RequireScope::Read).await?;
        let req = request.into_inner();
        // #682 PR-H: 応答の revision は map と同じ lock の読みから取る。
        let map = self.manager.published(Route::Grpc);
        let revision = map.revision();
        let restricted = map.as_map().restricted();
        let tags = map
            .iter()
            .filter(|entry| req.connection.is_empty() || entry.connection == req.connection)
            .filter(|entry| req.group.is_empty() || entry.group == req.group)
            .map(|entry| to_proto_tag_entry(entry, restricted))
            .collect();
        Ok(Response::new(GetCatalogResponse { revision, tags }))
    }

    async fn read_values(
        &self,
        request: Request<ReadValuesRequest>,
    ) -> Result<Response<ReadValuesResponse>, Status> {
        let ctx = self.authenticate(&request, RequireScope::Read).await?;
        let req = request.into_inner();
        // #682 PR-H: 応答の revision は map と同じ lock の読みから取る。
        let map = self.manager.published(Route::Grpc);
        let revision = map.revision();
        let now_ms = self.manager.clock().now_ms();
        let current = self.manager.current_values();
        let server_store = self.manager.server_store();

        let names: Vec<String> = if req.tags.is_empty() {
            map.iter()
                .map(|entry| entry.external_name.clone())
                .collect()
        } else {
            req.tags.clone()
        };

        if !req.tags.is_empty() {
            let unknown: Vec<&str> = names
                .iter()
                .map(String::as_str)
                .filter(|name| map.get(name).is_none())
                .collect();
            if !unknown.is_empty() {
                // 設計「未知タグは REST 同様 INVALID_ARGUMENT で全体拒否
                // (部分成功で誤解させない)」。
                return Err(Status::invalid_argument(format!(
                    "unknown_tag: {}",
                    unknown.join(", ")
                )));
            }
            // H10 ③(Option B、docs/archive/h10-3-read-scope-proposal.md §5 S4、
            // REST の v1_values `?tags=` と同じ規律): 明示指定でスコープ外
            // を1つでも挙げたら拒否(REST の 403 に対応する gRPC ステータス、
            // `write_rejection_status` の doc comment の対応表参照)。
            if let Some(name) = names.iter().find(|name| !ctx.can_read_value(name)) {
                return Err(Status::permission_denied(format!(
                    "missing_read_scope: {name}"
                )));
            }
        }

        // H10 ③: 暗黙の全件(tags 省略)はスコープ外を黙って除く。明示指定
        // (tags 非空)は直前の分岐でスコープ内であることを確認済みなので、
        // ここでのフィルタは no-op(全件そのまま通る)。
        let names: Vec<String> = names
            .into_iter()
            .filter(|name| ctx.can_read_value(name))
            .collect();

        let values = names
            .iter()
            .filter_map(|name| map.get(name).map(|entry| (name, entry)))
            .map(|(name, entry)| {
                tag_value_from_sample(name, entry, current.as_ref(), &server_store, now_ms)
            })
            .collect();

        Ok(Response::new(ReadValuesResponse {
            revision,
            timestamp_ms: now_ms,
            values,
        }))
    }

    type StreamValuesStream =
        Pin<Box<dyn Stream<Item = Result<ValueBatch, Status>> + Send + 'static>>;

    async fn stream_values(
        &self,
        request: Request<StreamValuesRequest>,
    ) -> Result<Response<Self::StreamValuesStream>, Status> {
        let (ctx, revalidator) = self.authenticate_stream(&request).await?;
        let req = request.into_inner();

        if req.tags.is_empty() {
            return Err(Status::invalid_argument("tags が空です"));
        }
        let mut patterns = Vec::with_capacity(req.tags.len());
        for raw in &req.tags {
            match TagPattern::parse(raw) {
                Ok(pattern) => patterns.push(pattern),
                Err(detail) => return Err(Status::invalid_argument(detail)),
            }
        }

        let view = self.manager.published(Route::Grpc);
        let map = view.as_map();
        // 設計 §5.2 要件4(WS と同意味論): 未知の具体名が混ざっていたら
        // 購読自体を拒否する。ワイルドカードは0件マッチでもエラーにしない。
        // H10 ③(Option B): この存在チェックは公開範囲の catalog に照らす
        // - per-tag read スコープは resolve 段(下の initial_values/evaluate)
        // でのみ交差させる。`crate::stream::handle_subscribe` と同じ判断
        // (同モジュールの doc comment参照)。
        for pattern in &patterns {
            if let TagPattern::Exact(name) = pattern {
                if map.get(name).is_none() {
                    return Err(Status::invalid_argument(format!("unknown_tag: {name}")));
                }
            }
        }

        let mode = match SubscribeMode::try_from(req.mode).unwrap_or(SubscribeMode::Unspecified) {
            SubscribeMode::Unspecified => {
                return Err(Status::invalid_argument("mode を指定してください"));
            }
            SubscribeMode::OnChange => Mode::OnChange,
            SubscribeMode::Interval => {
                if req.interval_ms <= 0 {
                    return Err(Status::invalid_argument(
                        "mode=INTERVAL には正の interval_ms が必須です",
                    ));
                }
                // クランプ採用(WS と同意味論、`crate::subscribe_core`
                // 参照)。
                let floor = interval_floor_ms(&patterns, map);
                Mode::Interval {
                    interval_ms: req.interval_ms.max(floor),
                }
            }
        };

        // 2026-09-15 オーナー決定（#335 追補、「外部出力を PLC への出力と
        // 勘違いしていた」）: run が AllSimulation 中でも外部への読み取り
        // 出力は常に配信する - run mode によるゲートは持たない。旧
        // `test_output` opt-in ゲートは #362 で撤去済み
        // （`StreamValuesRequest`の proto コメント参照）。

        let now_ms = self.manager.clock().now_ms();
        let current = self.manager.current_values();
        let server_store = self.manager.server_store();
        // H10 ③: ctx は gRPC では常に Some(API キー必須、セッション token
        // は受けない - このモジュールの doc comment「認証」参照)。素の
        // `read` キーは `can_read_value` が常に true を返すので、ここで
        // `Some(&ctx)` を渡しても無フィルタ相当のまま(後方互換)。
        let (initial, last) = subscribe_core::initial_values(
            &patterns,
            map,
            current.as_ref(),
            &server_store,
            now_ms,
            Some(&ctx),
        );
        let next_due_ms = match mode {
            Mode::Interval { interval_ms } => now_ms + interval_ms,
            Mode::OnChange => 0,
        };
        let subscription = Subscription {
            patterns,
            mode,
            last,
            next_due_ms,
        };

        let manager = self.manager.clone();
        let runtime_rx = self
            .collection_controller
            .as_ref()
            .map(|controller| controller.subscribe_status());
        let mut tick = tokio::time::interval(Duration::from_millis(EVAL_TICK_MS as u64));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // 250ms ごとに評価し、送るものがあればそれを 1 つ出す。収集の状態の
        // 送り手が消えたら終わる。送信・切断・再検証は `drive_stream`（#442）。
        let source = futures_util::stream::unfold(
            (
                tick,
                runtime_rx,
                subscription,
                manager,
                ctx,
                self.manager.publication_activity.grpc.track(1),
            ),
            |(mut tick, mut runtime_rx, mut subscription, manager, ctx, active)| async move {
                loop {
                    tokio::select! {
                        _ = tick.tick() => {}
                        changed = async {
                            match runtime_rx.as_mut() {
                                Some(receiver) => receiver.changed().await.map_err(|_| ()),
                                None => std::future::pending::<Result<(), ()>>().await,
                            }
                        } => {
                            if changed.is_err() {
                                return None;
                            }
                        }
                    }
                    // 2026-09-15 オーナー決定（上記参照）: このストリームは
                    // run mode によらず配信を続ける（AllSimulation でも
                    // 打ち切らない）。
                    let view = manager.published(Route::Grpc);
                    let map = view.as_map();
                    let now_ms = manager.clock().now_ms();
                    let current = manager.current_values();
                    let server_store = manager.server_store();
                    if let Some(values) = subscribe_core::evaluate(
                        &mut subscription,
                        map,
                        current.as_ref(),
                        &server_store,
                        now_ms,
                        Some(&ctx),
                    ) {
                        let batch = to_proto_value_batch(now_ms, values);
                        return Some((
                            batch,
                            (tick, runtime_rx, subscription, manager, ctx, active),
                        ));
                    }
                }
            },
        );

        // 設計「初期スナップショット必須」- subscribe 直後に必ず1回送る(空でも)。
        let stream = spawn_guarded_stream(
            Some(to_proto_value_batch(now_ms, initial)),
            Box::pin(source),
            revalidator,
        );
        Ok(Response::new(Box::pin(stream)))
    }

    type StreamEventsStream =
        Pin<Box<dyn Stream<Item = Result<ProtoEvent, Status>> + Send + 'static>>;

    async fn stream_events(
        &self,
        request: Request<StreamEventsRequest>,
    ) -> Result<Response<Self::StreamEventsStream>, Status> {
        let (_ctx, revalidator) = self.authenticate_stream(&request).await?;

        let events_rx = self.manager.subscribe_events();
        let manager = Arc::downgrade(&self.manager);
        // 送信・切断・再検証は `drive_stream`（#442）。以前は次のイベントを
        // 送ろうとして初めて切断に気づいていたが、`drive_stream` は切断で
        // すぐ終わる（イベントが来ないあいだも照合を続けない）。
        let source = futures_util::stream::unfold(
            (events_rx, manager),
            |(mut events_rx, manager)| async move {
                loop {
                    match events_rx.recv().await {
                        Ok(event) => {
                            let current_manager = manager.upgrade()?;
                            if let Some(proto_event) =
                                to_proto_event(&event, &current_manager).await
                            {
                                return Some((proto_event, (events_rx, manager)));
                            }
                        }
                        // WS と同じ「lag はスキップ」(設計 §5.2/§3.5)。
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            },
        );

        let stream = spawn_guarded_stream(None, Box::pin(source), revalidator);
        Ok(Response::new(Box::pin(stream)))
    }

    async fn write_value(
        &self,
        request: Request<WriteValueRequest>,
    ) -> Result<Response<WriteValueResponse>, Status> {
        let ctx = self.authenticate(&request, RequireScope::None).await?;
        let req = request.into_inner();

        // #1201: 自己申告の 2 つの形を入口で検証する(不正なら INVALID_ARGUMENT、
        // 監査に残さない)。proto3 の `optional string` なので、欄が無いときだけ無し。
        let meta =
            write_path::WriteMeta::parse(req.correlation_id.clone(), req.on_behalf_of.clone())
                .map_err(|rejection| write_rejection_status(rejection, None, None))?;

        // REST の事前段(b)と同じ規律: write:{tag} の完全一致(設計「write
        // scope 完全一致」)。
        if !ctx.has_write_scope(&req.tag) {
            // #711: スコープ外の拒否も書込み監査に残す。
            write_path::record_missing_write_scope(
                self.manager.as_ref(),
                &self.write_audit,
                &ctx,
                write_path::ExternalChannel::Grpc,
                &req.tag,
                &meta,
            );
            // #1201: 検証済みの `correlation_id` は拒否にも metadata で返す。
            let mut status = Status::permission_denied("missing_write_scope");
            if let Some(Ok(value)) = meta.correlation_id().map(str::parse) {
                status.metadata_mut().insert("correlation-id", value);
            }
            return Err(status);
        }

        // `oneof num|bool` を型情報を保ったまま `RequestedValue` へ - REST の
        // `parse_requested_value`(`crate::rest`)と同じく、ここで `f64` へ
        // 潰さない(2026-08-06 変更)。gate 7(`write_path::execute_write`)が
        // data_type との対称性(bit タグには bool のみ、数値タグには数値の
        // み)を検査する。
        let requested = match req.value {
            Some(write_value_request::Value::Num(n)) => Some(write_path::RequestedValue::Num(n)),
            Some(write_value_request::Value::Flag(b)) => Some(write_path::RequestedValue::Bool(b)),
            None => None,
        };

        let deps = write_path::WriteDeps {
            manager: self.manager.as_ref(),
            collection_controller: self.collection_controller.as_deref(),
            api_keys: &self.api_keys,
            write_audit: &self.write_audit,
            write_control: self.write_control.as_ref(),
            rate_limiter: self.rate_limiter.as_ref(),
            events: &self.events,
        };

        let outcome = write_path::execute_write(
            &deps,
            write_path::WritePrincipal::ApiKey {
                ctx: &ctx,
                channel: write_path::ExternalChannel::Grpc,
            },
            &req.tag,
            requested,
            &meta,
        )
        .await;
        match outcome.result {
            Ok(ok) => Ok(Response::new(WriteValueResponse {
                tag: ok.tag,
                result: "ok".to_string(),
                // 通常の成功は必ず log-before-write の行を作っている。生存信号の 2 回目以降の
                // 成功は行が無いので 0(proto3 の既定値、#1502 段 1b)。
                audit_id: outcome.audit_id.unwrap_or_default(),
                correlation_id: meta.correlation_id().map(str::to_string),
            })),
            Err(rejection) => Err(write_rejection_status(
                rejection,
                outcome.audit_id,
                meta.correlation_id(),
            )),
        }
    }
}

// --- サーバーのライフサイクル管理 ------------------------------------------------

/// gRPC サーバーの起動/停止マネージャ(設計 §5.4 実装指示「管理 UI 設定
/// ページ...保存で即時適用 - MqttPublisher と同じ再起動可能マネージャ
/// パターン」)。`crate::mqtt::MqttPublisher` と同型: 停止状態で構築し、
/// [`GrpcServer::apply`] が(既存タスクを止めてから)`enabled` なら
/// 新しい設定で起動し直す。
///
/// `MqttPublisher` と違い「接続できているか」のライブ状態は持たない -
/// gRPC サーバーは外部へ接続しに行くクライアントではなく、bind して
/// listen するだけなので、`enabled`(設定値)がそのままサーバーの意図した
/// 状態を表す(`GET /api/v1/status` の `grpc: { enabled, port }` は
/// 設定値をそのまま返すだけで足りる、実装指示どおり)。
pub struct GrpcServer {
    service: GrpcService,
    running: AsyncMutex<Option<JoinHandle<()>>>,
}

impl GrpcServer {
    /// 停止状態で構築する - 呼び出し側が続けて [`GrpcServer::apply`]
    /// `(&settings)` を呼ぶまで何もしない(`bin/banto-hub.rs` は起動直後に
    /// settings から読んだ設定を渡す)。
    pub fn new(service: GrpcService) -> Self {
        Self {
            service,
            running: AsyncMutex::new(None),
        }
    }

    pub(crate) async fn running(&self) -> bool {
        self.running
            .lock()
            .await
            .as_ref()
            .is_some_and(|task| !task.is_finished())
    }

    /// 現在の設定を即時反映する: 実行中インスタンスがあれば止め、
    /// `settings.enabled` なら `settings.bind:settings.port` で bind し直す
    /// (`MqttPublisher::apply`/`CollectorManager::apply_run` と同じ「古い
    /// タスクを止めて新しいタスク」パターン)。`bin/banto-hub.rs` の起動
    /// シーケンスと `PUT /api/grpc-settings` の両方から呼ばれる。
    ///
    /// 停止は `JoinHandle::abort`(グレースフルシャットダウンではない) -
    /// `MqttPublisher::stop_locked` が poll/eval タスクを abort するのと
    /// 同じ判断: gRPC サーバータスクは内部状態を持たない(`GrpcService`
    /// は読み取り専用ハンドルの束)ので、即座に打ち切っても不整合が残らない。
    ///
    /// `settings.bind` は `String` → `IpAddr` パース(2026-08-08 オーナー
    /// 決定、docs/improvement-plan.md H3)。以前のような
    /// `format!("0.0.0.0:{port}")` の文字列結合は使わない - IPv6 アドレス
    /// (`::1` 等)を渡すと `"::1:50051"` のような壊れた文字列になり
    /// パースに失敗するため、`SocketAddr::new(ip, port)` で組み立てる。
    /// パースに失敗した場合(DB に不正な文字列が直接書き込まれた場合など)
    /// は **panic しない** - eprintln で通知したうえで gRPC サーバーを
    /// 起動せずに戻る。gRPC は任意設定のサブシステムなので、bind
    /// アドレス1つの不正値でプロセス全体(REST/WS を含む)を落とす理由が
    /// ない(`grpc_config`が失敗したときに既定値へフォールバックする
    /// `crate::runtime`(旧 `bin/banto_hub/hub_run.rs`、T14-1で移設)と
    /// 同じ「壊れた設定で全体を道連れにしない」判断)。
    pub async fn apply(&self, settings: &GrpcSettings) {
        let mut guard = self.running.lock().await;
        if let Some(handle) = guard.take() {
            handle.abort();
        }
        if !settings.enabled {
            return;
        }

        let ip: IpAddr = match settings.bind.parse() {
            Ok(ip) => ip,
            Err(err) => {
                eprintln!(
                    "banto-hub: grpc.bind の値 \"{}\" を IP アドレスとして解釈できません\
                     ({err}) - gRPC サーバーは起動しません(管理 UI または \
                     PUT /api/grpc-settings で bind を修正してください)",
                    settings.bind
                );
                return;
            }
        };
        let addr = SocketAddr::new(ip, settings.port);
        let server = TagServiceServer::new(self.service.clone());
        let handle = tokio::spawn(async move {
            if let Err(err) = Server::builder().add_service(server).serve(addr).await {
                eprintln!("banto-hub: gRPC サーバーが終了しました: {err}");
            }
        });
        *guard = Some(handle);
    }

    /// プロセス終了時の停止(`bin/banto-hub.rs` のシャットダウン配線)。
    pub async fn shutdown(&self) {
        let mut guard = self.running.lock().await;
        if let Some(handle) = guard.take() {
            handle.abort();
        }
    }
}

/// #435: 使えない API キーへの gRPC の応答（HTTP 側は
/// `crate::rest::api_key_rejection_response`。分類は同じ
/// [`crate::api_keys::api_key_verdict`]）:
/// - 失効・期限切れ・存在しない → `UNAUTHENTICATED`
/// - トリップ → `PERMISSION_DENIED`（`key_tripped`）
/// - 照合できない（#434）→ `UNAVAILABLE`
pub(crate) fn api_key_rejection_status(rejection: ApiKeyRejection) -> Status {
    match rejection {
        ApiKeyRejection::Unauthenticated(UnauthenticatedReason::Revoked) => {
            Status::unauthenticated("この API キーは失効しています")
        }
        ApiKeyRejection::Unauthenticated(UnauthenticatedReason::Expired) => {
            Status::unauthenticated("この API キーは有効期限切れです")
        }
        ApiKeyRejection::Unauthenticated(UnauthenticatedReason::NotFound) => {
            Status::unauthenticated("無効な API キーです")
        }
        ApiKeyRejection::Tripped => Status::permission_denied("key_tripped"),
        ApiKeyRejection::Unavailable(err) => {
            eprintln!("banto-hub: gRPC 用 API キー照合に失敗しました: {err}");
            Status::unavailable(
                "API キーを照合できませんでした（一時的な障害）。再試行してください",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::CollectionState;

    /// #435: 使えない API キーへの gRPC の応答の表（分類は REST・MCP と同じ
    /// `api_key_verdict`）。
    #[test]
    fn api_key_rejection_status_table() {
        use ApiKeyRejection as R;
        use UnauthenticatedReason as U;
        let table = vec![
            (
                "revoked",
                R::Unauthenticated(U::Revoked),
                tonic::Code::Unauthenticated,
            ),
            (
                "expired",
                R::Unauthenticated(U::Expired),
                tonic::Code::Unauthenticated,
            ),
            (
                "not found",
                R::Unauthenticated(U::NotFound),
                tonic::Code::Unauthenticated,
            ),
            ("tripped", R::Tripped, tonic::Code::PermissionDenied),
            (
                "unavailable",
                R::Unavailable(banto_core::BantoError::Storage("db down".to_string())),
                tonic::Code::Unavailable,
            ),
        ];
        for (label, rejection, code) in table {
            let status = api_key_rejection_status(rejection);
            assert_eq!(status.code(), code, "{label}: {status:?}");
        }
        assert_eq!(
            api_key_rejection_status(R::Tripped).message(),
            "key_tripped"
        );
    }

    /// #442: 使えないと確認できた理由から、ストリームを終えるステータスの表
    /// （接続時の拒否と同じ分類・同じ文面）。
    #[test]
    fn revoked_stream_status_table() {
        use tonic::Code;
        let table = [
            (RevokedReason::ApiKeyRevoked, Code::Unauthenticated),
            (RevokedReason::ApiKeyExpired, Code::Unauthenticated),
            (RevokedReason::ApiKeyNotFound, Code::Unauthenticated),
            (RevokedReason::ApiKeyTripped, Code::PermissionDenied),
        ];
        for (reason, code) in table {
            assert_eq!(revoked_stream_status(reason).code(), code, "{reason:?}");
        }
        assert_eq!(
            revoked_stream_status(RevokedReason::ApiKeyTripped).message(),
            "key_tripped"
        );
        assert_eq!(
            revoked_stream_status(RevokedReason::ApiKeyRevoked).message(),
            api_key_rejection_status(ApiKeyRejection::Unauthenticated(
                UnauthenticatedReason::Revoked
            ))
            .message()
        );
    }

    // --- drive_stream（#442）: 偽の資格情報（`crate::stream::tests` と共有） ---

    use crate::stream::tests::{timing, wait_until, Answer, Probe};
    use std::sync::atomic::Ordering;

    /// 10ms ごとに通し番号を 1 つ出す（配信が続いていることを数えるための源）。
    fn counter_source() -> Pin<Box<dyn Stream<Item = u64> + Send>> {
        let mut tick = tokio::time::interval(Duration::from_millis(10));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Box::pin(futures_util::stream::unfold(
            (tick, 0u64),
            |(mut tick, n)| async move {
                tick.tick().await;
                Some((n, (tick, n + 1)))
            },
        ))
    }

    /// 何も出さない源（イベントが来ない `StreamEvents` と同じ）。
    fn silent_source() -> Pin<Box<dyn Stream<Item = u64> + Send>> {
        Box::pin(futures_util::stream::pending())
    }

    /// 次のステータスを待つ（値は読み飛ばす）。ステータス無しで終わったら失敗。
    async fn next_status(stream: &mut GuardedStream<u64>, bound: Duration) -> Status {
        tokio::time::timeout(bound, async {
            loop {
                match stream.next().await {
                    Some(Ok(_)) => continue,
                    Some(Err(status)) => return status,
                    None => panic!("the stream ended without a status"),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no status within {bound:?}"))
    }

    /// 使えないと確認できたら、キューに値が残っていても、そのステータスで
    /// 先に終わる（残りの値は渡さない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_revoked_credential_ends_the_stream_ahead_of_queued_values() {
        let probe = Probe::new(Answer::Revoked, Duration::ZERO);
        let source: Pin<Box<dyn Stream<Item = u64> + Send>> =
            Box::pin(futures_util::stream::iter(0..10u64).chain(futures_util::stream::pending()));
        let mut stream = spawn_guarded_stream(
            None,
            source,
            Revalidator::new(probe.credential(), timing(50, 1_000)),
        );
        // 照合で失効が確認され、送り手（と資格情報）が消えるまで読まない。
        assert!(
            wait_until(Duration::from_secs(5), || probe.live.load(Ordering::SeqCst)
                == 0)
            .await,
            "the stream should end after the revocation is confirmed"
        );
        match stream.next().await {
            Some(Err(status)) => assert_eq!(status.code(), tonic::Code::Unauthenticated),
            other => panic!("the status should come before the queued values: {other:?}"),
        }
        assert!(stream.next().await.is_none());
    }

    /// 照合が返らない・照合できないあいだは終わらず、値が流れ続ける。答えが
    /// 戻って使えないと分かったら、そのステータスで終わる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_check_that_cannot_answer_keeps_the_stream_delivering() {
        let probe = Probe::new(Answer::Hang, Duration::ZERO);
        let mut stream = spawn_guarded_stream(
            None,
            counter_source(),
            Revalidator::new(probe.credential(), timing(50, 100)),
        );
        let mut received = 0usize;
        // 各段の上限（周期 50ms・上限 100ms に対して十分に長い）。照合が
        // 始まらない（再検証が外れている）ときに、値を読み続けて止まらない
        // ようにする。
        let deadline = || tokio::time::Instant::now() + Duration::from_secs(5);
        // 返らない照合が 2 回打ち切られるまで、値を受け取り続ける。
        let until = deadline();
        while probe.dropped.load(Ordering::SeqCst) < 2 {
            assert!(
                tokio::time::Instant::now() < until,
                "no check was abandoned"
            );
            let item = tokio::time::timeout(Duration::from_secs(2), stream.next())
                .await
                .expect("values keep coming while the check hangs");
            assert!(matches!(item, Some(Ok(_))), "{item:?}");
            received += 1;
        }
        // 照合できない（DB エラー）が 2 回。
        probe.set(Answer::Unknown);
        let calls = probe.calls.load(Ordering::SeqCst);
        let until = deadline();
        while probe.calls.load(Ordering::SeqCst) < calls + 2 {
            assert!(tokio::time::Instant::now() < until, "no check was made");
            let item = tokio::time::timeout(Duration::from_secs(2), stream.next())
                .await
                .expect("values keep coming while the check cannot answer");
            assert!(matches!(item, Some(Ok(_))), "{item:?}");
            received += 1;
        }
        assert!(received > 0);

        probe.set(Answer::Revoked);
        let status = next_status(&mut stream, Duration::from_secs(2)).await;
        assert_eq!(status.code(), tonic::Code::Unauthenticated);
        assert!(stream.next().await.is_none());
    }

    /// クライアントが応答のストリームを捨てたら、値が来ないストリームでも
    /// すぐ終わり、照合中のものも含めて再検証が止まる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_response_stops_the_rechecks() {
        let probe = Probe::new(Answer::Hang, Duration::ZERO);
        let stream = spawn_guarded_stream(
            None,
            silent_source(),
            Revalidator::new(probe.credential(), timing(50, 10_000)),
        );
        assert!(
            wait_until(Duration::from_secs(5), || probe
                .in_flight
                .load(Ordering::SeqCst)
                == 1)
            .await,
            "a check should be in flight"
        );
        assert_eq!(probe.live.load(Ordering::SeqCst), 1);

        drop(stream);
        assert!(
            wait_until(Duration::from_secs(5), || {
                probe.live.load(Ordering::SeqCst) == 0
                    && probe.in_flight.load(Ordering::SeqCst) == 0
            })
            .await,
            "the credential and its in-flight check should be dropped on disconnect"
        );
        let calls = probe.calls.load(Ordering::SeqCst);
        // 周期（50ms）の何倍か待っても、照合は増えない。
        assert!(
            !wait_until(Duration::from_millis(300), || probe
                .calls
                .load(Ordering::SeqCst)
                > calls)
            .await,
            "no recheck after disconnect"
        );
    }

    /// 起こされた回数を数える waker（手で poll する [`GuardedStream`] のテスト用）。
    struct CountingWaker(std::sync::atomic::AtomicUsize);

    impl futures_util::task::ArcWake for CountingWaker {
        fn wake_by_ref(arc_self: &Arc<Self>) {
            arc_self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// 手で組んだ [`GuardedStream`]（`drive_stream` の側の送り手を返す）。
    #[allow(clippy::type_complexity)]
    fn guarded_by_hand() -> (
        GuardedStream<u64>,
        mpsc::Sender<Result<u64, Status>>,
        oneshot::Sender<Status>,
    ) {
        let (tx, rx) = mpsc::channel(STREAM_QUEUE_CAPACITY);
        let (terminal_tx, terminal_rx) = oneshot::channel();
        let stream = GuardedStream {
            values: rx,
            terminal: Some(terminal_rx),
            finished: false,
        };
        (stream, tx, terminal_tx)
    }

    /// #444 レビュー（P2）: `terminal.poll` が `Pending` を返した後で、
    /// `drive_stream` がステータスを送って値の送り手ごと消える順序を固定する。
    /// 値の側の終わり（`None`）を先に見ても正常な終わりにせず、起こされた
    /// 再 poll で、最初の終わりが必ずステータス、その次が `None` になる。
    #[test]
    fn a_status_sent_after_the_terminal_was_polled_is_not_lost_to_the_values_eof() {
        let (mut stream, values_tx, terminal_tx) = guarded_by_hand();
        let counter = Arc::new(CountingWaker(std::sync::atomic::AtomicUsize::new(0)));
        let waker = futures_util::task::waker(counter.clone());
        let mut cx = Context::from_waker(&waker);

        // 手順 1 の直後・手順 3 の前に当たる状態: ステータスはまだ未確定で、
        // 値の送り手はもう消えている（値の側は EOF）。
        drop(values_tx);
        assert!(
            Pin::new(&mut stream).poll_next(&mut cx).is_pending(),
            "the values' EOF must not end the stream while the status is undetermined"
        );
        // 手順 2: ステータスが送られる → 登録済みの waker が起こされる。
        terminal_tx
            .send(Status::unauthenticated("revoked"))
            .expect("the receiver is alive");
        assert!(
            counter.0.load(Ordering::SeqCst) >= 1,
            "the task must be woken"
        );
        match Pin::new(&mut stream).poll_next(&mut cx) {
            Poll::Ready(Some(Err(status))) => {
                assert_eq!(status.code(), tonic::Code::Unauthenticated)
            }
            other => panic!("the first ending must be the status: {other:?}"),
        }
        assert!(matches!(
            Pin::new(&mut stream).poll_next(&mut cx),
            Poll::Ready(None)
        ));
    }

    /// 同じ順序で、ステータスを送らずに送り手が消えた（従来どおりの終わり方）
    /// ときは、起こされた再 poll で `None`（正常な終わり）になる。
    #[test]
    fn a_terminal_dropped_without_a_status_ends_the_stream_normally() {
        let (mut stream, values_tx, terminal_tx) = guarded_by_hand();
        let counter = Arc::new(CountingWaker(std::sync::atomic::AtomicUsize::new(0)));
        let waker = futures_util::task::waker(counter.clone());
        let mut cx = Context::from_waker(&waker);

        values_tx.try_send(Ok(7)).unwrap();
        drop(values_tx);
        assert!(matches!(
            Pin::new(&mut stream).poll_next(&mut cx),
            Poll::Ready(Some(Ok(7)))
        ));
        assert!(Pin::new(&mut stream).poll_next(&mut cx).is_pending());
        drop(terminal_tx);
        assert!(
            counter.0.load(Ordering::SeqCst) >= 1,
            "the task must be woken"
        );
        assert!(matches!(
            Pin::new(&mut stream).poll_next(&mut cx),
            Poll::Ready(None)
        ));
    }

    /// 送り手が何も送らずに終わった（従来どおりの終わり方）ときは、残りの値を
    /// 渡してから普通に終わる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_source_that_ends_drains_the_queue_and_ends_without_a_status() {
        let probe = Probe::new(Answer::Valid, Duration::ZERO);
        let stream = spawn_guarded_stream(
            Some(100),
            Box::pin(futures_util::stream::iter(0..3u64)),
            Revalidator::new(probe.credential(), timing(10_000, 1_000)),
        );
        let items: Vec<_> =
            tokio::time::timeout(Duration::from_secs(5), stream.collect::<Vec<_>>())
                .await
                .expect("the stream should end");
        let values: Vec<u64> = items.into_iter().map(|item| item.unwrap()).collect();
        assert_eq!(values, vec![100, 0, 1, 2]);
    }

    #[test]
    fn stopped_collection_rejection_maps_to_unavailable() {
        let status = write_rejection_status(
            WriteRejection::CollectionNotRunning(CollectionState::Stopped),
            None,
            None,
        );
        assert_eq!(status.code(), tonic::Code::Unavailable);
        assert!(status.message().contains("collection_not_running"));
    }

    /// #1201: 確定した失敗は `UNAVAILABLE`、結果不明は `UNKNOWN`(再試行してよい
    /// 合図にしない)。どちらも `audit-id`・`correlation-id` の metadata が付く。
    #[test]
    fn write_failed_is_unavailable_and_write_uncertain_is_unknown() {
        for (rejection, code, name) in [
            (
                WriteRejection::WriteFailed("x".into()),
                tonic::Code::Unavailable,
                "write_failed",
            ),
            (
                WriteRejection::WriteUncertain("x".into()),
                tonic::Code::Unknown,
                "write_uncertain",
            ),
        ] {
            let status = write_rejection_status(rejection, Some(7), Some("c-1"));
            assert_eq!(status.code(), code, "{name}");
            assert_eq!(status.message(), format!("{name}: x"));
            let meta = status.metadata();
            assert_eq!(meta.get("audit-id").unwrap().to_str().unwrap(), "7");
            assert_eq!(meta.get("correlation-id").unwrap().to_str().unwrap(), "c-1");
        }
    }
}
