//! Stable, non-sensitive error classification for the public boundary.
//!
//! [`Error`] carries a stable [`ErrorKind`] and, only for a write the Hub
//! answered with an error body, an optional [`WriteErrorDetail`] (the Hub's
//! machine code, `audit_id`, and the caller's own `correlation_id` echoed
//! back). It never carries a URL, header, secret, or free-form server text.

use std::fmt;

/// Machine-stable error category. Callers must match this enum rather than
/// parsing a human-readable error string.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ErrorKind {
    InvalidSecret,
    InvalidEndpoint,
    InvalidTagSelection,
    DuplicateBindingKey,
    DuplicateRequestedExternalName,
    DuplicateCatalogExternalName,
    /// banto-hub rejected a subscribe with `{"op":"error","code":"unknown_tag"}`:
    /// a requested tag disappeared between the catalog fetch and the
    /// subscribe. Rebindable - the next catalog moves that name to
    /// `BindingResolution::unresolved` (#682,
    /// docs/crates/banto-tagclient-partial-binding-design.md §4.3).
    ///
    /// A name missing from the catalog (never created, deleted, or the old
    /// name after a rename - tag-server-design.md §4.1) is not an error by
    /// itself: it is listed in `BindingResolution::unresolved` and the other
    /// bindings still go `Live` (or, when nothing resolved, the worker
    /// settles in `Unbound`). Its value is never treated as current.
    BindingUnresolved,
    Unauthorized,
    Transport,
    ProtocolError,
    CatalogUnavailable,
    RevisionMismatch,
    RuntimeMetadataMismatch,
    Stopped,
    /// Write rejected with HTTP 403 (`not_writable` / `missing_write_scope` /
    /// `session_token_cannot_write`; a 403 `key_tripped` is
    /// [`Self::KeyTripped`], tag-server-design.md §6 gates 2/8). A configuration or credential problem, not a transient
    /// server state - retrying the same request will not help.
    WriteForbidden,
    /// Write rejected with HTTP 503 (`writes_disabled` /
    /// `collection_not_running`, tag-server-design.md §6 gate 5;
    /// `simulation_write_rejected` was retired by #363, 2026-09-15 - a write
    /// to a simulated device is applied to the simulator rather than
    /// refused). A transient server-side state; the
    /// caller may choose to retry later, but this crate never does so
    /// automatically (2026-09-01 owner decision - see the `write` module doc).
    WriteUnavailable,
    /// Any other write-time rejection banto-hub returned *before sending*
    /// anything to the device (404 `not_found`, 409 `tag_disabled`, 422
    /// `unsupported_value_type`/`value_out_of_range`, 429 `rate_limited`,
    /// 501 `write_unsupported_protocol`). Nothing was sent. The request as
    /// constructed cannot succeed; the caller must change the tag, value, or
    /// timing before trying again.
    WriteRejected,
    /// 502 `write_failed`: the write was **not** carried out, and the Hub
    /// says so for certain (unlike [`Self::WriteUncertain`]). Whether it was
    /// sent to the device is **not** distinguished by this code: the Hub also
    /// answers 502 `write_failed` without sending anything, for example when
    /// there is no PLC session (racing a collection stop) or the driver
    /// rejected the request before sending. The audit row is written before
    /// sending, so the presence of an `audit_id` in [`Error::write_detail`]
    /// does not tell either. Do not show this to users as "sent to the
    /// device and failed"; telling the two apart needs an explicit Hub
    /// response first (#1293 review).
    WriteFailed,
    /// The write may or may not have reached the device (502
    /// `write_uncertain` or an unknown 502, 500 `internal`, 504 or any other
    /// 5xx that cannot guarantee nothing was sent, or a failure after
    /// the request was sent such as a timeout). The caller must check the
    /// physical state before writing again; this crate never retries.
    WriteUncertain,
    /// The write options (`correlation_id` / `on_behalf_of`) do not satisfy the
    /// Hub's rules. Nothing was sent.
    InvalidWriteOptions,
    /// #446: banto-hub closed the stream with close code 1008 and the reason
    /// `api_key_revoked` - an administrator revoked this key. Irreversible:
    /// only a different key helps, so the worker stops instead of
    /// reconnecting (see [`crate::close`]).
    KeyRevoked,
    /// #446: close 1008 `api_key_expired` - the key passed its
    /// `expires_at`. Irreversible for this key; the worker stops.
    KeyExpired,
    /// #446: close 1008 `api_key_tripped` - the key was tripped (for
    /// example by the write rate limit). **Reversible**: an administrator
    /// can clear the trip and the same key works again. The worker still
    /// stops (reconnecting immediately would be rejected); whether and how
    /// slowly to try again is the application's decision.
    KeyTripped,
    /// #446: close 1008 `api_key_not_found` - the Hub no longer knows this
    /// key (deleted, or the Hub's key table was replaced). The worker stops.
    KeyNotFound,
    /// #446: close 1008 with a reason this crate does not know (a newer Hub,
    /// or a session reason such as `session_revoked` that an API-key client
    /// should never receive). The Hub still said "this credential is no
    /// longer accepted", so the worker stops rather than reconnecting.
    CredentialRejected,
    /// Read-now (#1670): 404 `not_found` - the Hub has no readable tag of
    /// that name (also a tag that is not published to this API key). A 404
    /// without that code is [`Self::ProtocolError`] (an older Hub without the
    /// route, or a proxy).
    ReadNotFound,
    /// Read-now: 403 - this credential may not read the tag. A 403
    /// `key_tripped` is [`Self::KeyTripped`].
    ReadForbidden,
    /// Read-now: the tag cannot be read this way - 422 `not_plc_backed`
    /// (internal or computed tag), 422 `invalid_address`, 422
    /// `invalid_word_range` (a word block, which needs a range this crate does
    /// not send), or 501 `read_unsupported_protocol` (or, reading several
    /// tags, `read_together_unsupported`).
    ReadNotSupported,
    /// Read-now: 503 `no_session` - the Hub has no PLC session (for example
    /// collection is stopped). Nothing was read.
    ReadUnavailable,
    /// Read-now: 502 `read_failed` - the Hub tried to read the device and
    /// failed.
    ReadFailed,
    /// Reading several tags: 422 `not_one_request` or `different_connections`
    /// - they cannot be read with one request to one PLC. Nothing was read.
    ReadNotOneRequest,
    /// Reading several tags: 409 `read_target_changed` - the Hub has settings
    /// changes that are not applied, or its settings or collection changed
    /// during the read. No value is returned.
    ReadTargetChanged,
    /// DB Command (#1692): the resource name is not `[a-z][a-z0-9_]{0,62}`.
    /// Nothing was sent.
    InvalidDbCommandName,
    /// DB Command list/schema: 404 - this Hub has no DB Command routes (an
    /// older Hub, or a wrong path prefix). It never means "no such name":
    /// that is [`Self::DbCommandForbidden`], because the Hub does not tell
    /// which names exist.
    DbCommandsUnsupported,
    /// DB Command list/schema: 403 - the key has no `schema` permission for
    /// this name or the name does not exist (the Hub does not tell which), or
    /// the connection is plain HTTP from another PC. An older Hub without the
    /// routes that is still in local administration mode also answers 403 to
    /// another PC.
    DbCommandForbidden,
    /// DB Command list/schema: 409, 422, 503 or 504 - the Hub has the route
    /// but could not answer now (for example its audit database is not
    /// available, or its settings need to be applied again).
    DbCommandUnavailable,
    /// Dataset (#1692): the resource name is not `[a-z][a-z0-9_]{0,62}`.
    /// Nothing was sent.
    InvalidDatasetName,
    /// Dataset list/schema: 404 - this Hub has no Dataset routes (an older
    /// Hub, or a wrong path prefix).
    DatasetsUnsupported,
    /// Dataset list/schema: 403 - no such permission or no such name, or
    /// plain HTTP from another PC.
    DatasetForbidden,
    /// Dataset list/schema: 409, 422, 503 or 504 - the Hub could not answer
    /// now.
    DatasetUnavailable,
}

impl ErrorKind {
    /// Stable snake_case identifier suitable for telemetry or UI mapping.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidSecret => "invalid_secret",
            Self::InvalidEndpoint => "invalid_endpoint",
            Self::InvalidTagSelection => "invalid_tag_selection",
            Self::DuplicateBindingKey => "duplicate_binding_key",
            Self::DuplicateRequestedExternalName => "duplicate_requested_external_name",
            Self::DuplicateCatalogExternalName => "duplicate_catalog_external_name",
            Self::BindingUnresolved => "binding_unresolved",
            Self::Unauthorized => "unauthorized",
            Self::Transport => "transport",
            Self::ProtocolError => "protocol_error",
            Self::CatalogUnavailable => "catalog_unavailable",
            Self::RevisionMismatch => "revision_mismatch",
            Self::RuntimeMetadataMismatch => "runtime_metadata_mismatch",
            Self::Stopped => "stopped",
            Self::WriteForbidden => "write_forbidden",
            Self::WriteUnavailable => "write_unavailable",
            Self::WriteRejected => "write_rejected",
            Self::WriteFailed => "write_failed",
            Self::WriteUncertain => "write_uncertain",
            Self::InvalidWriteOptions => "invalid_write_options",
            Self::KeyRevoked => "key_revoked",
            Self::KeyExpired => "key_expired",
            Self::KeyTripped => "key_tripped",
            Self::KeyNotFound => "key_not_found",
            Self::CredentialRejected => "credential_rejected",
            Self::ReadNotFound => "read_not_found",
            Self::ReadForbidden => "read_forbidden",
            Self::ReadNotSupported => "read_not_supported",
            Self::ReadUnavailable => "read_unavailable",
            Self::ReadFailed => "read_failed",
            Self::ReadNotOneRequest => "read_not_one_request",
            Self::ReadTargetChanged => "read_target_changed",
            Self::InvalidDbCommandName => "invalid_db_command_name",
            Self::DbCommandsUnsupported => "db_commands_unsupported",
            Self::DbCommandForbidden => "db_command_forbidden",
            Self::DbCommandUnavailable => "db_command_unavailable",
            Self::InvalidDatasetName => "invalid_dataset_name",
            Self::DatasetsUnsupported => "datasets_unsupported",
            Self::DatasetForbidden => "dataset_forbidden",
            Self::DatasetUnavailable => "dataset_unavailable",
        }
    }

    /// #446: the Hub closed an open stream saying this credential is no
    /// longer accepted (close code 1008, classified by
    /// [`crate::close::classify_close`]). The worker publishes these as
    /// [`TagClientConnectionState::Unauthorized`](crate::TagClientConnectionState::Unauthorized)
    /// with the specific kind in `last_error` and does not reconnect.
    ///
    /// Plain [`Self::Unauthorized`] (a 401/403 on the catalog request or the
    /// handshake) is deliberately **not** included: it carries no reason.
    pub const fn is_credential_rejection(self) -> bool {
        matches!(
            self,
            Self::KeyRevoked
                | Self::KeyExpired
                | Self::KeyTripped
                | Self::KeyNotFound
                | Self::CredentialRejected
        )
    }
}

/// Extra, non-sensitive facts from a Hub write error body. Only built inside
/// this crate. `code` is restricted to `[a-z0-9_]{1,64}` (anything else is
/// dropped so a reverse proxy's free text never gets in), `correlation_id` is
/// kept only when it equals the value the caller sent, and `detail` is never
/// read.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct WriteErrorDetail {
    code: Option<String>,
    audit_id: Option<i64>,
    correlation_id: Option<String>,
}

impl WriteErrorDetail {
    pub(crate) fn new(
        code: Option<String>,
        audit_id: Option<i64>,
        correlation_id: Option<String>,
    ) -> Self {
        Self {
            code,
            audit_id,
            correlation_id,
        }
    }

    /// The Hub's `error` code (for example `not_writable`, `rate_limited`,
    /// `write_failed`), when it is a well-formed snake_case token.
    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// The audit row id, present when the Hub failed after writing the audit row.
    pub fn audit_id(&self) -> Option<i64> {
        self.audit_id
    }

    /// The `correlation_id` the Hub echoed, only if it matches what was sent.
    pub fn correlation_id(&self) -> Option<&str> {
        self.correlation_id.as_deref()
    }
}

/// Error carrying a stable category and, for write errors only, an optional
/// [`WriteErrorDetail`]. It deliberately has no source message, URL, response
/// body text, header, or secret field.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Error {
    kind: ErrorKind,
    detail: Option<Box<WriteErrorDetail>>,
}

impl Error {
    pub(crate) const fn new(kind: ErrorKind) -> Self {
        Self { kind, detail: None }
    }

    pub(crate) fn with_detail(mut self, detail: Option<WriteErrorDetail>) -> Self {
        self.detail = detail.map(Box::new);
        self
    }

    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The Hub's code / `audit_id` / `correlation_id` for a write the Hub
    /// answered with an error body; `None` otherwise (including failures
    /// before or while sending).
    pub fn write_detail(&self) -> Option<&WriteErrorDetail> {
        self.detail.as_deref()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.kind.as_str())
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
