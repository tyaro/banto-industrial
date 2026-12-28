//! Client of the Hub's DB Commands (`/api/v1/db-commands`, #1692;
//! docs/hub/db-resources-design.md §7): store one batch in an existing
//! database table through the Hub.
//!
//! ```no_run
//! # use banto_tagclient::*;
//! # async fn example(key: String, pins: PinnedHubTls) -> Result<()> {
//! let client = DbClient::new_pinned(Endpoint::new("https://hub:8721")?, DbApiKey::new(key)?, pins)?;
//! let schema = client.command_schema("save_batch").await?;
//! // Check the schema against the application's own mapping, then record the
//! // request (correlation id, version, every value) before sending it.
//! let request = DbCommandRequest {
//!     contract_version: schema.contract_version,
//!     correlation_id: "run-52".into(),
//!     record_name: schema.record_name,
//!     batch_id: DbBatchId::string("00042").expect("not empty"),
//!     triggered_at: "2026-12-19T01:00:00Z".into(),
//!     values: vec![("weight".into(), DbValue::Decimal("11.25".into()))],
//! };
//! let still_wanted = || async { true };
//! match client.execute("save_batch", &request, still_wanted).await {
//!     DbExecuteOutcome::Success => { /* stored */ }
//!     DbExecuteOutcome::Duplicate { content: DbDuplicateContent::Match } => {
//!         /* an identical row is already there: may be treated as recorded */
//!     }
//!     DbExecuteOutcome::Duplicate { .. } => { /* a row with this id: not a success */ }
//!     DbExecuteOutcome::Failed { .. }
//!     | DbExecuteOutcome::Rejected { .. }
//!     | DbExecuteOutcome::NotSent { .. } => { /* certainly not stored by this request */ }
//!     DbExecuteOutcome::Unknown { .. } => { /* may be stored: see "Resending" */ }
//! }
//! # Ok(()) }
//! ```
//!
//! # Sent at most once
//!
//! [`DbClient::execute`] opens a new HTTP/1.1 connection for every call,
//! sends the request at most once and never resends, reconnects or follows a
//! redirect. A system proxy is not used.
//!
//! # Resending
//!
//! This client never resends by itself, and by default the application must
//! not do so automatically either. Only for a command whose schema says
//! [`DbResendPolicy::Automatic`] may the application send the same batch again
//! after an unknown result, and only if all of this holds (design
//! docs/hub/db-command-unattended-design.md, #1710):
//!
//! - a batch id is never reused for another batch, and one sender with one
//!   record of its own writes a record name;
//! - the recorded record name, batch id, trigger time and every value are sent
//!   unchanged, with a new correlation id only;
//! - the recorded contract version is used; after a version change nothing is
//!   resent automatically;
//! - the batch counts as recorded only on [`DbExecuteOutcome::Success`] or a
//!   duplicate with [`DbDuplicateContent::Match`];
//! - attempts are at least 5 s apart, longer if the failure lasts.
//!
//! The Hub administrator allows this per command, and separately chooses
//! whether acceptance comes back by itself after a restart or an audit failure
//! (docs/hub/banto-hub-operations.md, chapter 3). A Hub that does not report
//! the policy counts as [`DbResendPolicy::Manual`]: do not resend.
//!
//! # The confirmation
//!
//! `confirm` runs exactly once, after name resolution, TCP and TLS are done
//! and before the first byte of the request. It is not called when the
//! request is malformed or the connection fails. `false` closes the
//! connection and gives [`DbNotSentReason::Cancelled`]; after `true` the
//! request is written without waiting for anything else. If the connection
//! closes while `confirm` is running, `confirm` is still awaited to its end
//! (so that it is never cut in the middle) and the result is `NotSent`:
//! [`DbNotSentReason::ConnectionLost`] after `true`,
//! [`DbNotSentReason::Cancelled`] after `false`.
//!
//! # What an outcome rests on
//!
//! Success, duplicate and failure are taken only from a Hub answer that
//! repeats the contract version and the correlation id that were sent. The
//! one exception is the Hub's early rejection, marked `"started": false`. An
//! HTTP status alone never decides anything. Everything else after the first
//! byte - a lost connection, a timeout, an answer that cannot be read, does
//! not match or contradicts itself - is [`DbExecuteOutcome::Unknown`].
//!
//! `NotSent` is reported only if the HTTP layer never wrote to the connection
//! and the connection is already closed (see `db_transport.rs`).
//!
//! **Dropping the future of `execute`** (a `select!`, an outer timeout) closes
//! the connection and nothing goes on in the background. Dropped before
//! `confirm` returned `true`, nothing was sent. Dropped later, or if the
//! caller cannot tell, treat it as `Unknown`: the Hub may have stored the
//! batch.
//!
//! The Hub's answer carries no request id of its own, so there is none to
//! return; the correlation id is what ties the caller's record to the Hub's
//! audit.
//!
//! # Time limits
//!
//! [`DbTimeouts`]: connecting (name resolution, TCP and TLS together, 5 s by
//! default) and answering (10 s by default, counted from the moment `confirm`
//! returned `true`, body included). `confirm` itself has no limit; the caller
//! ends it. The Hub decides within 5 seconds, so an answer limit at or below
//! that would turn results the Hub is about to give into `Unknown`: it is
//! never shorter than 6 seconds.
//!
//! # What is not checked here
//!
//! The request's shape is checked before connecting ([`DbRequestError`]).
//! Agreement with the schema (missing or extra values, types, precision,
//! scale, maximum bytes) is the Hub's decision and comes back as
//! [`DbExecuteOutcome::Failed`] with `invalid_request`.
//!
//! Values, the batch id, the record name and the key are never logged or shown by `Debug`.

use std::collections::HashSet;
use std::fmt;
use std::future::{ready, Future};
use std::net::IpAddr;
use std::time::Duration;

use hyper::{header, Method, Request, StatusCode};
use reqwest::Url;
use serde::de::DeserializeOwned;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::db_transport::{authority, Failure, Transport};
use crate::endpoint::Endpoint;
use crate::error::{Error, ErrorKind, Result};
use crate::pinned_tls::PinnedHubTls;
use crate::secret::DbApiKey;

/// The Hub's request limit.
pub(crate) const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// The Hub's limit for a list or schema.
pub(crate) const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;
/// An execute answer is a few short fields.
const MAX_RESULT_BYTES: usize = 16 * 1024;
pub(crate) const MAX_VALUES: usize = 256;

const DEFAULT_CONNECT: Duration = Duration::from_secs(5);
const DEFAULT_RESPONSE: Duration = Duration::from_secs(10);
const MIN_CONNECT: Duration = Duration::from_millis(100);
const MIN_RESPONSE: Duration = Duration::from_secs(6);
const MAX_TIMEOUT: Duration = Duration::from_secs(3600);

/// Time limits of a [`DbClient`]; see the [module doc](self).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DbTimeouts {
    connect: Duration,
    response: Duration,
}

impl Default for DbTimeouts {
    fn default() -> Self {
        Self {
            connect: DEFAULT_CONNECT,
            response: DEFAULT_RESPONSE,
        }
    }
}

impl DbTimeouts {
    /// Name resolution, TCP and TLS together. Clamped to 100 ms..=1 hour.
    #[must_use]
    pub fn with_connect(mut self, limit: Duration) -> Self {
        self.connect = limit.clamp(MIN_CONNECT, MAX_TIMEOUT);
        self
    }

    /// From the start of sending to the end of the answer. Clamped to
    /// 6 s..=1 hour: the Hub itself may take 5 s, and a shorter limit would
    /// make its results unknown.
    #[must_use]
    pub fn with_response(mut self, limit: Duration) -> Self {
        self.response = limit.clamp(MIN_RESPONSE, MAX_TIMEOUT);
        self
    }
}

/// One entry of [`DbClient::list_commands`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbCommandEntry {
    pub name: String,
    pub contract_version: String,
}

/// The type of the batch id or of one value.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbCommandField {
    /// `None` for the batch id.
    pub name: Option<String>,
    /// `bool`, `int16`, `int32`, `int64`, `decimal`, `float32`, `float64`,
    /// `string` or `timestamp`; kept as text so that a type a newer Hub adds
    /// is not mistaken for a known one.
    #[serde(rename = "type")]
    pub data_type: String,
    pub nullable: bool,
    /// For `string`.
    pub max_bytes: Option<u32>,
    /// For `decimal`.
    pub precision: Option<u32>,
    /// For `decimal`.
    pub scale: Option<u32>,
}

/// The answer of [`DbClient::command_schema`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbCommandSchema {
    pub name: String,
    /// Opaque; it changes when the definition is switched.
    pub contract_version: String,
    /// The one record name this command accepts.
    pub record_name: String,
    pub batch_id: DbCommandField,
    pub values: Vec<DbCommandField>,
    /// What this key may do (`schema`, `execute`).
    pub operations: Vec<String>,
    /// Whether the definition allows unattended resending; see the
    /// [module doc](self). A Hub without this setting means `Manual`.
    #[serde(default)]
    pub resend: DbResendPolicy,
}

/// The `resend` setting of a command's definition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
pub enum DbResendPolicy {
    /// Never resend automatically. Also what an unknown value means.
    #[default]
    Manual,
    /// The application may resend under the conditions of the
    /// [module doc](self).
    Automatic,
}

impl From<String> for DbResendPolicy {
    fn from(value: String) -> Self {
        match value.as_str() {
            "automatic" => Self::Automatic,
            _ => Self::Manual,
        }
    }
}

/// What the Hub says about the row that made an execution a duplicate. It
/// does not say which request wrote that row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbDuplicateContent {
    /// The trigger time and every value are the same (nulls equal nulls).
    Match,
    /// At least one of them differs.
    Mismatch,
    /// The row to compare with was not found. Not a match.
    Unverified,
    /// The Hub did not say: a `manual` command, an older Hub, or a value this
    /// crate does not know.
    NotReported,
}

/// One value of a batch. The variant must be the type the schema declares.
#[derive(Clone, PartialEq)]
pub enum DbValue {
    Null,
    Bool(bool),
    Int16(i16),
    Int32(i32),
    /// Sent as a decimal string, as the contract requires.
    Int64(i64),
    /// Fixed-point text such as `-11.25`: no exponent, no `+`.
    Decimal(String),
    /// Sent with the shortest digits that give the same `f32` back.
    Float32(f32),
    Float64(f64),
    String(String),
    /// UTC in RFC 3339 with `Z` and at most 6 fraction digits, such as
    /// `2026-12-19T01:00:00.123456Z`.
    Timestamp(String),
}

/// Only the type; never the value.
impl fmt::Debug for DbValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Null => "Null",
            Self::Bool(_) => "Bool(<redacted>)",
            Self::Int16(_) => "Int16(<redacted>)",
            Self::Int32(_) => "Int32(<redacted>)",
            Self::Int64(_) => "Int64(<redacted>)",
            Self::Decimal(_) => "Decimal(<redacted>)",
            Self::Float32(_) => "Float32(<redacted>)",
            Self::Float64(_) => "Float64(<redacted>)",
            Self::String(_) => "String(<redacted>)",
            Self::Timestamp(_) => "Timestamp(<redacted>)",
        })
    }
}

/// The batch id: an integer or non-empty text, of the type the schema
/// declares. Leading zeros of text are kept.
#[derive(Clone, PartialEq)]
pub struct DbBatchId(DbValue);

impl DbBatchId {
    pub fn int16(id: i16) -> Self {
        Self(DbValue::Int16(id))
    }

    pub fn int32(id: i32) -> Self {
        Self(DbValue::Int32(id))
    }

    pub fn int64(id: i64) -> Self {
        Self(DbValue::Int64(id))
    }

    /// [`DbRequestError::EmptyBatchId`] for empty text.
    pub fn string(id: impl Into<String>) -> std::result::Result<Self, DbRequestError> {
        let id = id.into();
        if id.is_empty() {
            return Err(DbRequestError::EmptyBatchId);
        }
        Ok(Self(DbValue::String(id)))
    }
}

impl fmt::Debug for DbBatchId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DbBatchId").field(&self.0).finish()
    }
}

/// One batch to store.
#[derive(Clone, PartialEq)]
pub struct DbCommandRequest {
    /// From the schema the values were mapped with. If the Hub answers
    /// `contract_changed`, check the mapping again; do not just replace the
    /// version.
    pub contract_version: String,
    /// New for every execution: 1 to 128 ASCII letters, digits, `-` or `_`.
    pub correlation_id: String,
    /// Exactly [`DbCommandSchema::record_name`].
    pub record_name: String,
    pub batch_id: DbBatchId,
    /// Same form as [`DbValue::Timestamp`].
    pub triggered_at: String,
    /// Every value of the schema once, by its public name.
    pub values: Vec<(String, DbValue)>,
}

/// Shows the version, the correlation id and the names and types of the
/// values; the record name, the batch id, the trigger time and the values are
/// hidden.
impl fmt::Debug for DbCommandRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbCommandRequest")
            .field("contract_version", &self.contract_version)
            .field("correlation_id", &self.correlation_id)
            .field("batch_id", &self.batch_id)
            .field("values", &self.values)
            .finish_non_exhaustive()
    }
}

/// Why a request was refused before connecting. Never contains a value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DbRequestError {
    /// The command name is not `[a-z][a-z0-9_]{0,62}`.
    InvalidCommandName,
    EmptyContractVersion,
    InvalidCorrelationId,
    EmptyRecordName,
    EmptyBatchId,
    /// `triggered_at` is not UTC RFC 3339 with `Z`.
    InvalidTriggeredAt,
    /// More than 256 values, or more filters than the Hub takes (256, or the
    /// `maxFilters` of the schema).
    TooManyValues,
    /// A value name is not `[a-z][a-z0-9_]{0,62}`.
    InvalidValueName {
        name: String,
    },
    DuplicateValueName {
        name: String,
    },
    /// Not fixed-point text.
    InvalidDecimal {
        name: String,
    },
    /// Not UTC RFC 3339 with `Z` and at most 6 fraction digits.
    InvalidTimestamp {
        name: String,
    },
    /// NaN or infinite.
    NonFiniteFloat {
        name: String,
    },
    /// The request is larger than the Hub's 1 MiB.
    RequestTooLarge,
    /// [`DbClient::dataset_one`] and [`DbClient::dataset_page`]: the dataset
    /// name is not `[a-z][a-z0-9_]{0,62}`.
    InvalidDatasetName,
    /// [`DbClient::dataset_one`]: the schema is not of a `zeroOrOne` dataset.
    NotZeroOrOne,
    /// [`DbClient::dataset_one`] and [`DbClient::dataset_page`]: the schema
    /// cannot be used (a malformed or repeated name, an unknown type, a
    /// missing limit), for example a saved copy that was damaged. `name` is
    /// the column or argument, or the part of the schema (`maxRows`,
    /// `columns`, `args`, `page`, `maxPageSize`, `key`, `filters`, `sorts`).
    InvalidSchema {
        name: String,
    },
    /// An argument of the schema was not given.
    MissingArgument {
        name: String,
    },
    /// The schema has no such argument.
    UnknownArgument {
        name: String,
    },
    /// Not the type of the schema, or null where it is not nullable.
    TypeMismatch {
        name: String,
    },
    /// [`DbClient::dataset_page`]: the schema is not of a `page` dataset.
    NotPaged,
    /// The schema does not allow this operator on the column `name`.
    FilterNotAllowed {
        name: String,
    },
    /// Not one of the sort orders of the schema.
    SortNotAllowed,
    /// The page size is not 1 to the `maxPageSize` of the schema.
    InvalidPageSize,
    /// The cursor is empty.
    EmptyCursor,
}

impl fmt::Display for DbRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (code, name) = match self {
            Self::InvalidCommandName => ("invalid_command_name", None),
            Self::EmptyContractVersion => ("empty_contract_version", None),
            Self::InvalidCorrelationId => ("invalid_correlation_id", None),
            Self::EmptyRecordName => ("empty_record_name", None),
            Self::EmptyBatchId => ("empty_batch_id", None),
            Self::InvalidTriggeredAt => ("invalid_triggered_at", None),
            Self::TooManyValues => ("too_many_values", None),
            Self::InvalidValueName { name } => ("invalid_value_name", Some(name)),
            Self::DuplicateValueName { name } => ("duplicate_value_name", Some(name)),
            Self::InvalidDecimal { name } => ("invalid_decimal", Some(name)),
            Self::InvalidTimestamp { name } => ("invalid_timestamp", Some(name)),
            Self::NonFiniteFloat { name } => ("non_finite_float", Some(name)),
            Self::RequestTooLarge => ("request_too_large", None),
            Self::InvalidDatasetName => ("invalid_dataset_name", None),
            Self::NotZeroOrOne => ("not_zero_or_one", None),
            Self::InvalidSchema { name } => ("invalid_schema", Some(name)),
            Self::MissingArgument { name } => ("missing_argument", Some(name)),
            Self::UnknownArgument { name } => ("unknown_argument", Some(name)),
            Self::TypeMismatch { name } => ("type_mismatch", Some(name)),
            Self::NotPaged => ("not_paged", None),
            Self::FilterNotAllowed { name } => ("filter_not_allowed", Some(name)),
            Self::SortNotAllowed => ("sort_not_allowed", None),
            Self::InvalidPageSize => ("invalid_page_size", None),
            Self::EmptyCursor => ("empty_cursor", None),
        };
        match name {
            Some(name) => write!(f, "{code}: {name:?}"),
            None => f.write_str(code),
        }
    }
}

impl std::error::Error for DbRequestError {}

/// Why nothing was sent.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DbNotSentReason {
    /// Refused before connecting.
    InvalidRequest(DbRequestError),
    /// The name could not be resolved or TCP could not connect. For plain
    /// `http`, also a connection that does not lead to a loopback address.
    Connect,
    /// The TLS handshake did not complete: a refused certificate, but also a
    /// connection cut during the handshake.
    Tls,
    /// Connecting (name resolution, TCP and TLS together) ran out of time.
    ConnectTimeout,
    /// The connection closed after it was established and before the request
    /// was written.
    ConnectionLost,
    /// `confirm` returned `false`.
    Cancelled,
}

/// Why the result is not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DbUnknownReason {
    /// The Hub answered `unknown`: it could not determine whether the
    /// database committed.
    ReportedByHub,
    /// The connection failed while sending or before the answer was complete.
    ConnectionLost,
    /// No complete answer within the limit.
    ResponseTimeout,
    ResponseTooLarge,
    /// The answer is not a DB Command result (an error page, a redirect,
    /// broken JSON, a missing field).
    UnreadableResponse,
    /// The contract version or the correlation id is missing or is not the
    /// one that was sent.
    IdentityMismatch,
    /// An `outcome` this crate does not know.
    UnrecognizedOutcome,
    /// The parts of the answer do not go together (for example `success`
    /// with HTTP 500, or `success` with `"started": false`).
    Contradictory,
}

/// How an execution ended. Deliberately not a `Result`, so that `?` cannot
/// pass over [`Self::Unknown`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "an unknown outcome may have stored the batch and has to be recorded"]
pub enum DbExecuteOutcome {
    /// The Hub confirmed the commit of this request.
    Success,
    /// The same record name and batch id were already stored, by another
    /// request. This one stored nothing. Only [`DbDuplicateContent::Match`]
    /// says that the stored values are the ones sent.
    Duplicate { content: DbDuplicateContent },
    /// The Hub accepted the request's identity and confirms that it stored
    /// nothing. `code` is the Hub's, also when this crate does not know it.
    Failed { code: String },
    /// The Hub refused the request before starting it (`"started": false`).
    Rejected { code: String },
    /// Not one byte of the request was sent.
    NotSent { reason: DbNotSentReason },
    /// The batch may or may not be stored. Record it and look it up later;
    /// never resend automatically unless the conditions of the
    /// [module doc](self) hold. `code` is the Hub's, if it gave one.
    Unknown {
        reason: DbUnknownReason,
        code: Option<String>,
    },
}

/// A client of the Hub's DB Commands. See the [module doc](self).
pub struct DbClient {
    pub(crate) endpoint: Endpoint,
    secret: DbApiKey,
    transport: Transport,
    timeouts: DbTimeouts,
}

impl fmt::Debug for DbClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbClient")
            .field("host", &self.endpoint.host())
            .field("port", &self.endpoint.port())
            .field("timeouts", &self.timeouts)
            .finish_non_exhaustive()
    }
}

/// `host` as [`Endpoint::host`] gives it: IPv6 addresses keep their brackets.
fn is_loopback(host: &str) -> bool {
    let address = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || address
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

impl DbClient {
    /// `https` verifies the certificate with the operating system's trust.
    ///
    /// Plain `http` is accepted only for a loopback host (`localhost`,
    /// `127.0.0.0/8` or `[::1]`); any other host is refused with
    /// [`ErrorKind::InvalidEndpoint`]. The Hub always answers 403 to plain
    /// `http` DB requests from another PC, so it could not work and would only
    /// send the DB key unprotected.
    ///
    /// The address actually connected to is checked too: if a name such as
    /// `localhost` leads to another PC, nothing is sent and `confirm` is not
    /// asked ([`DbNotSentReason::Connect`]).
    pub fn new(endpoint: Endpoint, secret: DbApiKey) -> Result<Self> {
        if endpoint.scheme() == "http" && !endpoint.host().is_some_and(is_loopback) {
            return Err(Error::new(ErrorKind::InvalidEndpoint));
        }
        Self::build(endpoint, secret, None)
    }

    /// Trust only the pinned Hub certificates. Anything but `https` is
    /// refused with [`ErrorKind::InvalidEndpoint`].
    pub fn new_pinned(endpoint: Endpoint, secret: DbApiKey, pins: PinnedHubTls) -> Result<Self> {
        if endpoint.scheme() != "https" {
            return Err(Error::new(ErrorKind::InvalidEndpoint));
        }
        Self::build(endpoint, secret, Some(pins))
    }

    fn build(endpoint: Endpoint, secret: DbApiKey, pins: Option<PinnedHubTls>) -> Result<Self> {
        let transport = Transport::new(&endpoint, pins.as_ref())?;
        let client = Self {
            endpoint,
            secret,
            transport,
            timeouts: DbTimeouts::default(),
        };
        // An endpoint no request can be built for is refused now, not later.
        client.http_request(
            Method::GET,
            &client.endpoint.db_commands_url(&[]),
            String::new(),
        )?;
        Ok(client)
    }

    #[must_use]
    pub fn with_timeouts(mut self, timeouts: DbTimeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    /// `GET /api/v1/db-commands`: the commands whose schema this key may read.
    ///
    /// Errors: [`ErrorKind::DbCommandsUnsupported`] (404, a Hub without these
    /// routes), [`ErrorKind::Unauthorized`], [`ErrorKind::DbCommandForbidden`],
    /// [`ErrorKind::DbCommandUnavailable`], [`ErrorKind::Transport`] (no
    /// connection or out of time) and [`ErrorKind::ProtocolError`].
    pub async fn list_commands(&self) -> Result<Vec<DbCommandEntry>> {
        self.fetch(&[]).await
    }

    /// `GET /api/v1/db-commands/{name}/schema`.
    ///
    /// Errors as [`list_commands`](Self::list_commands). A name that does not
    /// exist is [`ErrorKind::DbCommandForbidden`], not a 404: the Hub does not
    /// tell a missing name from a missing permission. A malformed name is
    /// [`ErrorKind::InvalidDbCommandName`] without connecting.
    pub async fn command_schema(&self, name: &str) -> Result<DbCommandSchema> {
        if !public_name(name) {
            return Err(Error::new(ErrorKind::InvalidDbCommandName));
        }
        let schema: DbCommandSchema = self.fetch(&[name, "schema"]).await?;
        if schema.name != name {
            return Err(Error::new(ErrorKind::ProtocolError));
        }
        Ok(schema)
    }

    /// `POST /api/v1/db-commands/{name}/execute`: store one batch, sending
    /// the request at most once. `confirm` is asked once, right before the
    /// first byte. Read the [module doc](self) for the outcomes, the time
    /// limits, and what dropping this future means.
    pub async fn execute<C, Fut>(
        &self,
        name: &str,
        request: &DbCommandRequest,
        confirm: C,
    ) -> DbExecuteOutcome
    where
        C: FnOnce() -> Fut + Send,
        Fut: Future<Output = bool> + Send,
    {
        let invalid = |error| DbExecuteOutcome::NotSent {
            reason: DbNotSentReason::InvalidRequest(error),
        };
        if !public_name(name) {
            return invalid(DbRequestError::InvalidCommandName);
        }
        let body = match encode(request) {
            Ok(body) => body,
            Err(error) => return invalid(error),
        };
        let url = self.endpoint.db_commands_url(&[name, "execute"]);
        // Cannot fail: `build` made a request from the same parts.
        let Ok(http_request) = self.http_request(Method::POST, &url, body) else {
            return DbExecuteOutcome::NotSent {
                reason: DbNotSentReason::Connect,
            };
        };
        let outcome = match self.exchange(http_request, MAX_RESULT_BYTES, confirm).await {
            Ok((status, body)) => classify(status, &body, request),
            Err(Failure::NotSent(reason)) => DbExecuteOutcome::NotSent { reason },
            Err(Failure::Unknown(reason)) => DbExecuteOutcome::Unknown { reason, code: None },
        };
        match &outcome {
            DbExecuteOutcome::NotSent { reason } if *reason != DbNotSentReason::Cancelled => {
                tracing::warn!(
                    host = ?self.endpoint.host(),
                    port = ?self.endpoint.port(),
                    reason = ?reason,
                    "banto-hub DB command was not sent"
                );
            }
            DbExecuteOutcome::Unknown { reason, .. } => tracing::warn!(
                host = ?self.endpoint.host(),
                port = ?self.endpoint.port(),
                reason = ?reason,
                "banto-hub DB command result is unknown"
            ),
            _ => {}
        }
        outcome
    }

    pub(crate) async fn exchange<C, Fut>(
        &self,
        request: Request<String>,
        limit: usize,
        confirm: C,
    ) -> std::result::Result<(StatusCode, Vec<u8>), Failure>
    where
        C: FnOnce() -> Fut + Send,
        Fut: Future<Output = bool> + Send,
    {
        let DbTimeouts { connect, response } = self.timeouts;
        self.transport
            .exchange(request, connect, response, limit, confirm)
            .await
    }

    pub(crate) fn http_request(
        &self,
        method: Method,
        url: &Url,
        body: String,
    ) -> Result<Request<String>> {
        Request::builder()
            .method(method)
            .uri(url.path())
            .header(header::HOST, authority(&self.endpoint)?)
            .header(header::AUTHORIZATION, self.secret.authorization()?)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .map_err(|_| Error::new(ErrorKind::InvalidEndpoint))
    }

    async fn fetch<T: DeserializeOwned>(&self, path: &[&str]) -> Result<T> {
        let url = self.endpoint.db_commands_url(path);
        let request = self.http_request(Method::GET, &url, String::new())?;
        let failed = |kind: ErrorKind, status: Option<StatusCode>| {
            tracing::warn!(
                host = ?self.endpoint.host(),
                port = ?self.endpoint.port(),
                kind = kind.as_str(),
                status = ?status.map(|status| status.as_u16()),
                "banto-hub DB command list or schema failed"
            );
            Error::new(kind)
        };
        let (status, body) = self
            .exchange(request, MAX_METADATA_BYTES, || ready(true))
            .await
            .map_err(|failure| match failure {
                Failure::Unknown(DbUnknownReason::ResponseTooLarge) => {
                    failed(ErrorKind::ProtocolError, None)
                }
                _ => failed(ErrorKind::Transport, None),
            })?;
        let kind = match status.as_u16() {
            200 => {
                return serde_json::from_slice(&body)
                    .map_err(|_| failed(ErrorKind::ProtocolError, Some(status)))
            }
            401 => ErrorKind::Unauthorized,
            403 => ErrorKind::DbCommandForbidden,
            404 => ErrorKind::DbCommandsUnsupported,
            409 | 422 | 503 | 504 => ErrorKind::DbCommandUnavailable,
            _ => ErrorKind::ProtocolError,
        };
        Err(failed(kind, Some(status)))
    }
}

/// The Hub's rule for resource and value names.
pub(crate) fn public_name(name: &str) -> bool {
    name.len() <= 63
        && name
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub(crate) fn correlation_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The Hub's form; precision and scale come from the schema and are left to it.
pub(crate) fn decimal(text: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let text = text.strip_prefix('-').unwrap_or(text);
    match text.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(text),
    }
}

/// `YYYY-MM-DDThh:mm:ss[.f{1,6}]Z`. Field ranges only: a day that its month
/// does not have is left to the Hub.
pub(crate) fn timestamp(text: &str) -> bool {
    let Some(b) = text.strip_suffix('Z').map(str::as_bytes) else {
        return false;
    };
    if !(b.len() == 19 || (21..=26).contains(&b.len())) {
        return false;
    }
    let shape = b.iter().enumerate().all(|(i, byte)| match i {
        4 | 7 => *byte == b'-',
        10 => *byte == b'T',
        13 | 16 => *byte == b':',
        19 => *byte == b'.',
        _ => byte.is_ascii_digit(),
    });
    let two = |i: usize| (b[i] - b'0') * 10 + (b[i + 1] - b'0');
    shape
        && &b[..4] != b"0000"
        && (1..=12).contains(&two(5))
        && (1..=31).contains(&two(8))
        && two(11) < 24
        && two(14) < 60
        && two(17) < 60
}

fn check(request: &DbCommandRequest) -> std::result::Result<(), DbRequestError> {
    if request.contract_version.is_empty() {
        return Err(DbRequestError::EmptyContractVersion);
    }
    if !correlation_id(&request.correlation_id) {
        return Err(DbRequestError::InvalidCorrelationId);
    }
    if request.record_name.is_empty() {
        return Err(DbRequestError::EmptyRecordName);
    }
    if !timestamp(&request.triggered_at) {
        return Err(DbRequestError::InvalidTriggeredAt);
    }
    if request.values.len() > MAX_VALUES {
        return Err(DbRequestError::TooManyValues);
    }
    let mut seen = HashSet::new();
    for (name, value) in &request.values {
        let name = || name.clone();
        if !public_name(&name()) {
            return Err(DbRequestError::InvalidValueName { name: name() });
        }
        if !seen.insert(name()) {
            return Err(DbRequestError::DuplicateValueName { name: name() });
        }
        match value {
            DbValue::Decimal(text) if !decimal(text) => {
                return Err(DbRequestError::InvalidDecimal { name: name() })
            }
            DbValue::Timestamp(text) if !timestamp(text) => {
                return Err(DbRequestError::InvalidTimestamp { name: name() })
            }
            DbValue::Float32(number) if !number.is_finite() => {
                return Err(DbRequestError::NonFiniteFloat { name: name() })
            }
            DbValue::Float64(number) if !number.is_finite() => {
                return Err(DbRequestError::NonFiniteFloat { name: name() })
            }
            _ => {}
        }
    }
    Ok(())
}

fn encode(request: &DbCommandRequest) -> std::result::Result<String, DbRequestError> {
    check(request)?;
    let body = serde_json::to_string(&WireRequest {
        contract_version: &request.contract_version,
        correlation_id: &request.correlation_id,
        record_name: &request.record_name,
        batch_id: WireValue(&request.batch_id.0),
        triggered_at: &request.triggered_at,
        values: WireValues(&request.values),
    })
    .expect("strings, finite numbers and string keys always serialize");
    if body.len() > MAX_REQUEST_BYTES {
        return Err(DbRequestError::RequestTooLarge);
    }
    Ok(body)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireRequest<'a> {
    contract_version: &'a str,
    correlation_id: &'a str,
    record_name: &'a str,
    batch_id: WireValue<'a>,
    triggered_at: &'a str,
    values: WireValues<'a>,
}

/// Private, so that the public value type does not offer to print itself.
pub(crate) struct WireValue<'a>(pub(crate) &'a DbValue);

impl Serialize for WireValue<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self.0 {
            DbValue::Null => serializer.serialize_unit(),
            DbValue::Bool(value) => serializer.serialize_bool(*value),
            DbValue::Int16(value) => serializer.serialize_i16(*value),
            DbValue::Int32(value) => serializer.serialize_i32(*value),
            DbValue::Int64(value) => serializer.collect_str(value),
            DbValue::Float32(value) => serializer.serialize_f64(widen(*value)),
            DbValue::Float64(value) => serializer.serialize_f64(*value),
            DbValue::Decimal(text) | DbValue::String(text) | DbValue::Timestamp(text) => {
                serializer.serialize_str(text)
            }
        }
    }
}

/// The `f64` whose shortest text is also the shortest text of `value`
/// (0.1, not 0.10000000149011612). The Hub reads the number as `f64` and
/// narrows it, so fall back to the exact widening if that would not give
/// `value` back.
fn widen(value: f32) -> f64 {
    match value.to_string().parse::<f64>() {
        Ok(short) if short as f32 == value => short,
        _ => f64::from(value),
    }
}

pub(crate) struct WireValues<'a>(pub(crate) &'a [(String, DbValue)]);

impl Serialize for WireValues<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, value) in self.0 {
            map.serialize_entry(name, &WireValue(value))?;
        }
        map.end()
    }
}

/// Deserialized directly, not through a `Value`, so that a repeated key is an
/// error. A field that is present must have its type: `null` is not "omitted".
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireResult {
    outcome: String,
    #[serde(default, deserialize_with = "present")]
    contract_version: Option<String>,
    #[serde(default, deserialize_with = "present")]
    correlation_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    code: Option<String>,
    #[serde(default, deserialize_with = "present")]
    started: Option<bool>,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn classify(status: StatusCode, body: &[u8], sent: &DbCommandRequest) -> DbExecuteOutcome {
    use DbUnknownReason as Reason;
    // serde would also fill a struct from a JSON array.
    let object = body.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{');
    let result = match serde_json::from_slice::<WireResult>(body) {
        Ok(result) if object => result,
        _ => {
            return DbExecuteOutcome::Unknown {
                reason: Reason::UnreadableResponse,
                code: None,
            }
        }
    };
    let WireResult {
        outcome,
        contract_version,
        correlation_id,
        code,
        started,
    } = result;
    let unknown = |reason, code| DbExecuteOutcome::Unknown { reason, code };

    // Both repeated and equal, both omitted, or not acceptable.
    let identified = match (&contract_version, &correlation_id) {
        (Some(version), Some(id)) => {
            if *version != sent.contract_version || *id != sent.correlation_id {
                return unknown(Reason::IdentityMismatch, code);
            }
            true
        }
        (None, None) => false,
        _ => return unknown(Reason::IdentityMismatch, code),
    };
    let not_started = started == Some(false);
    if not_started && outcome != "failed" {
        return unknown(Reason::Contradictory, code);
    }
    match outcome.as_str() {
        // The Hub omits the identity when it lost the connection.
        "unknown" => return unknown(Reason::ReportedByHub, code),
        "success" | "duplicate" | "failed" => {}
        _ => return unknown(Reason::UnrecognizedOutcome, code),
    }
    if !identified && !not_started {
        return unknown(Reason::IdentityMismatch, code);
    }
    let agrees = match outcome.as_str() {
        "success" => status == StatusCode::OK,
        "duplicate" => status == StatusCode::CONFLICT,
        _ => status.is_client_error() || matches!(status.as_u16(), 503 | 504),
    };
    if !agrees {
        return unknown(Reason::Contradictory, code);
    }
    match (outcome.as_str(), code) {
        ("success", _) => DbExecuteOutcome::Success,
        ("duplicate", _) => DbExecuteOutcome::Duplicate {
            content: duplicate_content(body),
        },
        (_, Some(code)) if not_started => DbExecuteOutcome::Rejected { code },
        (_, Some(code)) => DbExecuteOutcome::Failed { code },
        (_, None) => unknown(Reason::UnreadableResponse, None),
    }
}

/// Read apart from [`WireResult`], so that nothing about `content` can change
/// which outcome the answer is.
fn duplicate_content(body: &[u8]) -> DbDuplicateContent {
    let answer = serde_json::from_slice::<serde_json::Value>(body).unwrap_or_default();
    match answer.get("content").and_then(serde_json::Value::as_str) {
        Some("match") => DbDuplicateContent::Match,
        Some("mismatch") => DbDuplicateContent::Mismatch,
        Some("unverified") => DbDuplicateContent::Unverified,
        _ => DbDuplicateContent::NotReported,
    }
}

#[cfg(test)]
pub(crate) mod tests;
