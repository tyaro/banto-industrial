//! `banto-tagclient` S4a: read-only Hub contracts with owned restartable
//! connection generations, plus (Issue #123) a single-tag write path.
//!
//! This crate provides safe endpoint construction, Hub wire DTOs, an opaque
//! API-key boundary, external-name binding resolution, REST requests (read and a
//! single-tag write), network-free publish-gate core, direct authenticated
//! WebSocket handshakes, and a public owner for one generation. The consumed
//! `TagClientHandle::restart` API replaces credentials and endpoint ownership
//! only after the old worker is stopped and joined. PLC/Modbus access,
//! unordered batch/recipe writes, Tauri, and keyring integration remain
//! outside this crate's boundary (see the `write` module doc).
//!
//! **Bindings and writes are keyed by `external_name`
//! (`{connection}.{group}.{tag}`), never by the Hub's numeric
//! [`StableTagId`]** (2026-09-30 owner decision, docs/scada/scada-design.md §9.6).
//! Every Hub public contract (WebSocket subscribe, `POST /api/v1/values/{tag}`,
//! the write scope, MQTT) already speaks names, and a numeric ID changes on
//! delete-and-recreate or a CSV re-import and cannot be carried across
//! environments. A rename therefore leaves the old name unresolved
//! (in [`BindingResolution::unresolved`]; tag-server-design.md §4.1 "rename
//! is a breaking change") until the application supplies the new name, while a
//! delete-and-recreate under the same name resolves again on the next rebind.
//! [`StableTagId`] remains only as the Hub's wire shape in [`CatalogTag::ids`].
//!
//! While `Live` (and waiting as `Unbound`) the worker pings after an idle
//! interval and cuts the connection when nothing is received in time, so a
//! silently dead path reconnects (#1294; [`RestClient::with_liveness`], default
//! 10 s / 5 s). This proves liveness only, not that no delivery was missed.
//!
//! [`RestClient::fetch_status`] (#1223) reads `GET /api/v1/status` as a
//! [`HubStatus`]; check [`HubStatus::supports_write_contract`] before writing,
//! because the Hub version string cannot tell whether the #1201 write contract
//! is available (an older Hub omits `capabilities`, which means unsupported).
//!
//! [`RestClient::read_tag_now`] (#1670) has the Hub read one tag from the
//! device now, bypassing its collection cache; the [`read_now`] module doc
//! says what that does and does not guarantee after a write.
//!
//! [`RestClient::read_tags_now`] (#1670) returns several tags of one PLC
//! connection only when the Hub read all of them with one request to the PLC;
//! see the [`read_together`] module doc and check
//! [`HubStatus::supports_read_together`] first.
//!
//! [`RestClient::write_sequence`] (#1669) has the Hub write up to 16 tags of
//! one connection in the requested order and stop at the first one that is not
//! confirmed, optionally only if a condition tag holds a given value. A 200 is
//! not a success by itself: [`SequenceReport`] says what was written. Check
//! [`HubStatus::supports_write_sequence`] first.
//!
//! [`RestClient::write_together`] (#1668) has the Hub write up to 64 tags of
//! one connection with one write request to the PLC, or nothing. Check
//! [`HubStatus::supports_write_together`], then
//! [`CatalogTag::write_together`](types::CatalogTag::write_together), call it
//! and check [`TogetherReport::is_completed`]. After
//! [`TogetherOutcome::Uncertain`] or [`ErrorKind::WriteUncertain`] do not
//! resend automatically: a read showing the old value does not prove that
//! nothing was written.
//!
//! [`DbClient`] (#1692) calls the Hub's DB Commands: one batch into an
//! existing database table, sent at most once, with a last confirmation right
//! before the request leaves. It takes a [`DbApiKey`], not a [`SecretApiKey`].
//! [`DbClient::execute`] returns a [`DbExecuteOutcome`] instead of a `Result`;
//! treat [`DbExecuteOutcome::Unknown`], and a future dropped after the
//! confirmation, as "may have been stored". A duplicate says in its
//! [`DbDuplicateContent`] whether the stored row is the one sent, where the
//! command reports it. See the [`db_command`] module doc.
//!
//! [`DbClient::dataset_one`] (#1692) reads at most one row of a `zeroOrOne`
//! Dataset (for example a recipe by its number) and checks every column
//! against the schema. `Ok(None)` means only "there is no such row"; every
//! failure is a [`DbRowsError`]. [`DbClient::dataset_page`] reads one page of
//! a paged Dataset; the next page is asked for with the cursor of the last
//! one. See the [`db_dataset`] module doc.
//!
//! [`RestClient::write_tag`] is deliberately independent of `worker.rs`'s
//! reconnect/backoff supervisor: it is a single request that never retries
//! automatically (2026-09-01 owner decision), because resending a write the
//! caller cannot confirm was lost risks a double write to the PLC.
//!
//! #446: when banto-hub closes an open stream with close code 1008 (the
//! credential was revoked, expired, tripped, or is unknown), the worker keeps
//! the reason ([`close::classify_close`]), publishes `Unauthorized` with the
//! specific [`ErrorKind`] in `last_error`, and does not reconnect. Ordinary
//! disconnects still reconnect with backoff.
//!
//! #682 PR-1: a `Live` [`TagClientState`] carries one [`GenerationSnapshot`]
//! (`TagClientState::snapshot`) that holds the catalog, the
//! [`BindingResolution`], and the values of the same attempt, so a caller
//! never pairs values with a catalog from another generation
//! (docs/crates/banto-tagclient-partial-binding-design.md §6, R1-R7). The three parts
//! are separate `Arc`s, so cloning the state out of `state_watch` is O(1)
//! however large the catalog is. `generation` is a process-wide counter
//! (unique across every handle, so a new `start` after `shutdown` never reuses
//! a number); it advances on every attempt that fetched a catalog, so it is
//! only guaranteed to grow, not to grow by one. Every non-`Live` state drops the
//! snapshot together with `current`.
//! `TagClientState::current` stays as the values of that snapshot.
//!
//! #682 PR-2 (partial binding, design §8): an attempt goes `Live` as soon as
//! one requested binding resolves. Only the resolved names are subscribed,
//! fetched, and published; each unresolved request is listed in
//! [`BindingResolution::unresolved`] with its [`UnresolvedReason`] and no
//! value, and a later `config_changed` rebind moves names between the two
//! lists (created names resolve, renamed or deleted ones become unresolved;
//! similar names are never assigned). Duplicate bindings, requests, or
//! catalog names still fail the whole attempt.
//!
//! #682 PR-3: an attempt in which nothing resolved settles as
//! [`TagClientConnectionState::Unbound`]: the WebSocket is open but nothing
//! is subscribed, and `snapshot()` carries the catalog and the all-unresolved
//! resolution with `values: None` (`current()` is `None`). Before publishing
//! it the worker sends `{"op":"ping"}` and waits for `pong` (the Hub answers
//! only after it registered for configuration changes), then fetches the
//! catalog again and requires the same `revision` and `run_id` and still no
//! resolved name; otherwise it rebinds without publishing `Unbound`. A
//! `config_changed` while `Unbound` rebinds (and goes `Live` once a requested
//! name exists). Reaching `Unbound` starts a new rebind budget but does not
//! reset the reconnect backoff, which only `Live` data does
//! (docs/crates/banto-tagclient-partial-binding-design.md §5.1 / §7).
//!
//! The DTOs mirror the machine-facing snake_case `/api/v1/tags` and
//! `/api/v1/values` responses. Unknown mode, source, and quality strings are
//! retained as unknown values so a future Hub cannot silently become a real
//! value source or a good-quality value.

pub mod binding;
pub mod close;
pub mod db_command;
pub mod db_dataset;
mod db_transport;
pub mod endpoint;
pub mod error;
mod handle;
mod pinned_tls;
pub mod read_now;
pub mod read_together;
pub mod rest;
pub mod secret;
#[cfg(test)]
mod squat_scenarios;
/// S2a remains crate-internal until the S2b-2 worker slice wires it in.
mod stream_core;
#[cfg(test)]
mod test_support;
pub mod types;
mod worker;
pub mod write;
pub mod write_sequence;
pub mod write_together;
mod ws_transport;

pub use binding::{
    resolve_bindings, BindingRequest, BindingResolution, ResolvedBinding, UnresolvedBinding,
    UnresolvedReason,
};
pub use db_command::{
    DbBatchId, DbClient, DbCommandEntry, DbCommandField, DbCommandRequest, DbCommandSchema,
    DbDuplicateContent, DbExecuteOutcome, DbNotSentReason, DbRequestError, DbResendPolicy,
    DbTimeouts, DbUnknownReason, DbValue,
};
pub use db_dataset::{
    DbDatasetEntry, DbDatasetField, DbDatasetSchema, DbFilter, DbFilterOp, DbFilterRule, DbPage,
    DbPageDefinition, DbPageRequest, DbPageSort, DbRow, DbRowsError, DbSortDirection,
};
pub use endpoint::{Endpoint, RestUrls};
pub use error::{Error, ErrorKind, Result, WriteErrorDetail};
pub use handle::TagClientHandle;
pub use pinned_tls::PinnedHubTls;
pub use read_now::{ReadNowValue, ReadValue};
pub use read_together::ReadTogetherValues;
pub use rest::RestClient;
pub use secret::{DbApiKey, SecretApiKey, SecretError};
pub use types::{
    BindingView, CatalogSnapshot, CatalogTag, CollectionMode, GenerationSnapshot, HubStatus,
    StableTagId, TagClientConnectionState, TagClientState, ValueEntry, ValueQuality, ValueSource,
    ValuesSnapshot, READ_NOW_TOGETHER_V1, WRITE_CONTRACT_V1, WRITE_SEQUENCE_V1, WRITE_TOGETHER_V1,
};
pub use write::{RequestedValue, WriteOptions, WriteReceipt};
pub use write_sequence::{
    SequenceEntry, SequenceOutcome, SequenceReport, SequenceState, WriteSequence,
};
pub use write_together::{TogetherEntry, TogetherOutcome, TogetherReport};
