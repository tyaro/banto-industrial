//! Client of the Hub's Datasets (`/api/v1/datasets`, #1692;
//! docs/hub/db-resources-design.md §6): read at most one row of a `zeroOrOne`
//! dataset, for example a recipe by its number ([`DbClient::dataset_one`]),
//! or one page of a `page` dataset ([`DbClient::dataset_page`]).
//!
//! ```no_run
//! # use banto_tagclient::*;
//! # async fn example(client: DbClient) -> std::result::Result<(), Box<dyn std::error::Error>> {
//! let schema = client.dataset_schema("recipe").await?;
//! // Check the schema against the application's own mapping first.
//! let args = [("number".to_owned(), DbValue::Int32(42))];
//! match client.dataset_one(&schema, "run-51", &args).await {
//!     Ok(Some(row)) => { /* check the values, then use them */ }
//!     Ok(None) => { /* there is no such number */ }
//!     Err(error) => { /* not known whether the number exists */ }
//! }
//! # Ok(()) }
//! ```
//!
//! `Ok(None)` is returned only for a 200 answer with the version that was sent
//! and an empty row list. Every column of a row is checked against the schema;
//! if anything differs, no row is returned ([`DbRowsError::Protocol`]).
//! Nothing is resent and the schema is not fetched again by itself. Each call
//! uses a connection of its own, within the [`DbTimeouts`](crate::DbTimeouts)
//! of the client, and there is no confirmation before sending: the Hub only
//! reads.
//!
//! # Pages
//!
//! ```no_run
//! # use banto_tagclient::*;
//! # async fn example(client: DbClient) -> std::result::Result<(), Box<dyn std::error::Error>> {
//! let schema = client.dataset_schema("batches").await?;
//! let mut request = DbPageRequest {
//!     correlation_id: "list-1".into(),
//!     args: vec![("line".into(), DbValue::String("A".into()))],
//!     filters: vec![DbFilter {
//!         column: "weight".into(),
//!         op: DbFilterOp::Gte(DbValue::Decimal("10.00".into())),
//!     }],
//!     ..Default::default()
//! };
//! loop {
//!     // An error here leaves the list incomplete.
//!     let page = client.dataset_page(&schema, &request).await?;
//!     // Use `page.rows`.
//!     let Some(next) = page.next_cursor else { break };
//!     // The same request again; only the correlation ID may differ.
//!     request.cursor = Some(next);
//! }
//! # Ok(()) }
//! ```
//!
//! Each page is read on its own: rows added, changed or removed meanwhile can
//! be skipped or come twice. A cursor lasts at most 5 minutes and can be
//! dropped earlier; then the Hub answers `cursor_expired` and the reading
//! starts again from the first page (without a cursor, and without the rows
//! already taken). This crate does not do that by itself. A file written from
//! the pages, such as a CSV, is complete only after the page without a
//! `next_cursor`; do not treat one that stopped earlier as complete.
//!
//! The schema can be saved (`Serialize`) and read back (`Deserialize`) in the
//! form the Hub sends it. Values, cursors and the key are never logged, shown
//! by `Debug` or put into an error.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::ready;

use hyper::{Method, StatusCode};
use reqwest::Url;
use serde::de::{DeserializeOwned, Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Number, Value};

use crate::db_command::{
    correlation_id, decimal, public_name, timestamp, DbClient, DbRequestError, DbUnknownReason,
    DbValue, WireValues, MAX_METADATA_BYTES, MAX_REQUEST_BYTES, MAX_VALUES,
};
use crate::db_transport::Failure;
use crate::error::{Error, ErrorKind, Result};

mod page;
pub use page::{
    DbFilter, DbFilterOp, DbFilterRule, DbPage, DbPageDefinition, DbPageRequest, DbPageSort,
    DbSortDirection,
};

/// The Hub's limit for a row answer.
const MAX_ROWS_BYTES: usize = 4 * 1024 * 1024;
const ZERO_OR_ONE: &str = "zeroOrOne";

/// One entry of [`DbClient::list_datasets`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbDatasetEntry {
    pub name: String,
    pub contract_version: String,
}

/// An argument or a column of a dataset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DbDatasetField {
    pub name: String,
    /// `bool`, `int16`, `int32`, `int64`, `decimal`, `float32`, `float64`,
    /// `string` or `timestamp`; kept as text so that a type a newer Hub adds
    /// is not mistaken for a known one.
    #[serde(rename = "type")]
    pub data_type: String,
    pub nullable: bool,
    /// For `string`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u32>,
    /// For `decimal`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<u32>,
    /// For `decimal`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
}

/// The answer of [`DbClient::dataset_schema`]. What a newer Hub adds is not
/// kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DbDatasetSchema {
    pub name: String,
    /// Opaque; it changes when the definition is switched.
    pub contract_version: String,
    /// `zeroOrOne` or `page`.
    pub mode: String,
    pub max_rows: u32,
    /// What this key may do (`schema`, `rows`).
    pub operations: Vec<String>,
    pub args: Vec<DbDatasetField>,
    pub columns: Vec<DbDatasetField>,
    /// Of a `page` dataset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<DbPageDefinition>,
    /// How many filters one request of a `page` dataset may have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_filters: Option<u32>,
}

/// One row: every column of the schema, in the schema's order.
#[derive(Clone, PartialEq)]
pub struct DbRow(Vec<(String, DbValue)>);

impl DbRow {
    /// `None` if there is no such column. A null is [`DbValue::Null`].
    pub fn get(&self, column: &str) -> Option<&DbValue> {
        self.iter()
            .find(|(name, _)| *name == column)
            .map(|(_, value)| value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &DbValue)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }

    pub fn into_values(self) -> Vec<(String, DbValue)> {
        self.0
    }
}

/// Column names and types only.
impl fmt::Debug for DbRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// Why there is no answer to [`DbClient::dataset_one`] or
/// [`DbClient::dataset_page`]. Never contains a value. None of these means
/// "there is no such row" or "there are no more rows".
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DbRowsError {
    /// Refused before connecting.
    InvalidRequest(DbRequestError),
    /// The Hub refused or failed with `code`, for example `multiple_rows`,
    /// `contract_changed`, `forbidden` or `timeout`; a code this crate does
    /// not know is passed on as it is. `reflection_pending` stands for the
    /// Hub's 409 `{"kind":"reflectionPending"}` while its settings have to be
    /// applied again, which carries no code of its own.
    Rejected { code: String },
    /// No complete answer: connecting, TLS, a time limit or a lost
    /// connection.
    Transport,
    /// An answer that cannot be read, is too large, does not agree with the
    /// schema, or is an error without a code.
    Protocol,
}

impl fmt::Display for DbRowsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(error) => write!(f, "invalid_request: {error}"),
            Self::Rejected { code } => write!(f, "rejected: {code:?}"),
            Self::Transport => f.write_str("transport"),
            Self::Protocol => f.write_str("protocol_error"),
        }
    }
}

impl std::error::Error for DbRowsError {}

impl DbClient {
    /// `GET /api/v1/datasets`: the datasets whose schema this key may read.
    ///
    /// Errors: [`ErrorKind::DatasetsUnsupported`] (404),
    /// [`ErrorKind::Unauthorized`], [`ErrorKind::DatasetForbidden`],
    /// [`ErrorKind::DatasetUnavailable`], [`ErrorKind::Transport`] (no
    /// connection or out of time) and [`ErrorKind::ProtocolError`].
    pub async fn list_datasets(&self) -> Result<Vec<DbDatasetEntry>> {
        self.fetch_dataset(&[]).await
    }

    /// `GET /api/v1/datasets/{name}/schema`.
    ///
    /// Errors as [`list_datasets`](Self::list_datasets). A name that does not
    /// exist is [`ErrorKind::DatasetForbidden`]; a malformed name is
    /// [`ErrorKind::InvalidDatasetName`] without connecting.
    pub async fn dataset_schema(&self, name: &str) -> Result<DbDatasetSchema> {
        if !public_name(name) {
            return Err(Error::new(ErrorKind::InvalidDatasetName));
        }
        let schema: DbDatasetSchema = self.fetch_dataset(&[name, "schema"]).await?;
        if schema.name != name {
            return Err(Error::new(ErrorKind::ProtocolError));
        }
        Ok(schema)
    }

    /// `POST /api/v1/datasets/{name}/rows` of a `zeroOrOne` dataset, sent at
    /// most once. `args` gives every argument of the schema once, in the
    /// schema's types; `correlation_id` is 1 to 128 ASCII letters, digits,
    /// `-` or `_`. The contract version sent is the schema's.
    ///
    /// `Ok(None)` means there is no such row and nothing else. Whether a
    /// string argument is within its maximum bytes is the Hub's decision. See
    /// the [module doc](self).
    pub async fn dataset_one(
        &self,
        schema: &DbDatasetSchema,
        correlation_id: &str,
        args: &[(String, DbValue)],
    ) -> std::result::Result<Option<DbRow>, DbRowsError> {
        let body = encode(schema, correlation_id, args).map_err(DbRowsError::InvalidRequest)?;
        self.post_rows(&schema.name, body, |status, answer| {
            classify(status, answer, schema)
        })
        .await
    }

    /// Sends a rows request once and reads the answer with `read`.
    async fn post_rows<T>(
        &self,
        name: &str,
        body: String,
        read: impl FnOnce(StatusCode, &[u8]) -> std::result::Result<T, DbRowsError>,
    ) -> std::result::Result<T, DbRowsError> {
        let url = self.endpoint.datasets_url(&[name, "rows"]);
        // Cannot fail: `build` made a request from the same parts.
        let request = self
            .http_request(Method::POST, &url, body)
            .map_err(|_| DbRowsError::Transport)?;
        let mut status = None;
        let result = match self.exchange(request, MAX_ROWS_BYTES, || ready(true)).await {
            Ok((code, body)) => {
                status = Some(code.as_u16());
                read(code, &body)
            }
            Err(Failure::Unknown(DbUnknownReason::ResponseTooLarge)) => Err(DbRowsError::Protocol),
            Err(_) => Err(DbRowsError::Transport),
        };
        if let Err(error) = &result {
            tracing::warn!(
                host = ?self.endpoint.host(),
                port = ?self.endpoint.port(),
                error = %error,
                status = ?status,
                "banto-hub Dataset rows failed"
            );
        }
        result
    }

    async fn fetch_dataset<T: DeserializeOwned>(&self, path: &[&str]) -> Result<T> {
        let url: Url = self.endpoint.datasets_url(path);
        let request = self.http_request(Method::GET, &url, String::new())?;
        let failed = |kind: ErrorKind, status: Option<StatusCode>| {
            tracing::warn!(
                host = ?self.endpoint.host(),
                port = ?self.endpoint.port(),
                kind = kind.as_str(),
                status = ?status.map(|status| status.as_u16()),
                "banto-hub Dataset list or schema failed"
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
            403 => ErrorKind::DatasetForbidden,
            404 => ErrorKind::DatasetsUnsupported,
            409 | 422 | 503 | 504 => ErrorKind::DatasetUnavailable,
            _ => ErrorKind::ProtocolError,
        };
        Err(failed(kind, Some(status)))
    }
}

#[derive(Clone, Copy)]
enum Type {
    Bool,
    Int16,
    Int32,
    Int64,
    Decimal { precision: u32, scale: u32 },
    Float32,
    Float64,
    String { max_bytes: u32 },
    Timestamp,
}

/// `None` for a type this crate does not know, or for limits the Hub does not
/// declare for that type.
fn field_type(field: &DbDatasetField) -> Option<Type> {
    let limits = (field.max_bytes, field.precision, field.scale);
    Some(match (field.data_type.as_str(), limits) {
        ("bool", (None, None, None)) => Type::Bool,
        ("int16", (None, None, None)) => Type::Int16,
        ("int32", (None, None, None)) => Type::Int32,
        ("int64", (None, None, None)) => Type::Int64,
        ("decimal", (None, Some(precision @ 1..=1000), Some(scale))) if scale <= precision => {
            Type::Decimal { precision, scale }
        }
        ("float32", (None, None, None)) => Type::Float32,
        ("float64", (None, None, None)) => Type::Float64,
        ("string", (Some(max_bytes @ 1..=65536), None, None)) => Type::String { max_bytes },
        ("timestamp", (None, None, None)) => Type::Timestamp,
        _ => return None,
    })
}

/// Well-formed names, each once, of known types.
fn check_fields(fields: &[DbDatasetField]) -> std::result::Result<(), DbRequestError> {
    let mut seen = HashSet::new();
    for field in fields {
        if !public_name(&field.name)
            || !seen.insert(field.name.as_str())
            || field_type(field).is_none()
        {
            return Err(DbRequestError::InvalidSchema {
                name: field.name.clone(),
            });
        }
    }
    Ok(())
}

/// What the Hub requires of a `zeroOrOne` definition: one row, 1 to 200
/// columns, and one integer or string argument that is not nullable.
fn check_zero_or_one(schema: &DbDatasetSchema) -> std::result::Result<(), DbRequestError> {
    let invalid = |name: &str| Err(DbRequestError::InvalidSchema { name: name.into() });
    if schema.max_rows != 1 {
        return invalid("maxRows");
    }
    if !(1..=200).contains(&schema.columns.len()) {
        return invalid("columns");
    }
    let [argument] = schema.args.as_slice() else {
        return invalid("args");
    };
    let usable = matches!(
        field_type(argument),
        Some(Type::Int16 | Type::Int32 | Type::Int64 | Type::String { .. })
    );
    if argument.nullable || !usable {
        return invalid(&argument.name);
    }
    Ok(())
}

fn check_argument(
    field: &DbDatasetField,
    value: &DbValue,
) -> std::result::Result<(), DbRequestError> {
    let name = || field.name.clone();
    let mismatch = || Err(DbRequestError::TypeMismatch { name: name() });
    if *value == DbValue::Null {
        return if field.nullable { Ok(()) } else { mismatch() };
    }
    match (field_type(field), value) {
        (Some(Type::Bool), DbValue::Bool(_))
        | (Some(Type::Int16), DbValue::Int16(_))
        | (Some(Type::Int32), DbValue::Int32(_))
        | (Some(Type::Int64), DbValue::Int64(_))
        | (Some(Type::String { .. }), DbValue::String(_)) => Ok(()),
        (Some(Type::Decimal { .. }), DbValue::Decimal(text)) => {
            if decimal(text) {
                Ok(())
            } else {
                Err(DbRequestError::InvalidDecimal { name: name() })
            }
        }
        (Some(Type::Timestamp), DbValue::Timestamp(text)) => {
            if timestamp(text) {
                Ok(())
            } else {
                Err(DbRequestError::InvalidTimestamp { name: name() })
            }
        }
        (Some(Type::Float32), DbValue::Float32(number)) if number.is_finite() => Ok(()),
        (Some(Type::Float64), DbValue::Float64(number)) if number.is_finite() => Ok(()),
        (Some(Type::Float32), DbValue::Float32(_)) | (Some(Type::Float64), DbValue::Float64(_)) => {
            Err(DbRequestError::NonFiniteFloat { name: name() })
        }
        _ => mismatch(),
    }
}

fn encode(
    schema: &DbDatasetSchema,
    id: &str,
    args: &[(String, DbValue)],
) -> std::result::Result<String, DbRequestError> {
    if !public_name(&schema.name) {
        return Err(DbRequestError::InvalidDatasetName);
    }
    if schema.mode != ZERO_OR_ONE {
        return Err(DbRequestError::NotZeroOrOne);
    }
    if schema.contract_version.is_empty() {
        return Err(DbRequestError::EmptyContractVersion);
    }
    check_fields(&schema.args)?;
    check_fields(&schema.columns)?;
    check_zero_or_one(schema)?;
    if !correlation_id(id) {
        return Err(DbRequestError::InvalidCorrelationId);
    }
    check_args(&schema.args, args)?;
    let body = serde_json::to_string(&WireRows {
        contract_version: &schema.contract_version,
        correlation_id: id,
        args: WireValues(args),
    })
    .expect("strings, finite numbers and string keys always serialize");
    if body.len() > MAX_REQUEST_BYTES {
        return Err(DbRequestError::RequestTooLarge);
    }
    Ok(body)
}

/// Every argument of the schema once, in its type.
fn check_args(
    declared: &[DbDatasetField],
    args: &[(String, DbValue)],
) -> std::result::Result<(), DbRequestError> {
    if args.len() > MAX_VALUES {
        return Err(DbRequestError::TooManyValues);
    }
    let fields: HashMap<&str, &DbDatasetField> = declared
        .iter()
        .map(|field| (field.name.as_str(), field))
        .collect();
    let mut seen = HashSet::new();
    for (name, value) in args {
        let owned = || name.clone();
        if !public_name(name) {
            return Err(DbRequestError::InvalidValueName { name: owned() });
        }
        if !seen.insert(name.as_str()) {
            return Err(DbRequestError::DuplicateValueName { name: owned() });
        }
        let Some(field) = fields.get(name.as_str()) else {
            return Err(DbRequestError::UnknownArgument { name: owned() });
        };
        check_argument(field, value)?;
    }
    if let Some(field) = declared
        .iter()
        .find(|field| !seen.contains(field.name.as_str()))
    {
        return Err(DbRequestError::MissingArgument {
            name: field.name.clone(),
        });
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireRows<'a> {
    contract_version: &'a str,
    correlation_id: &'a str,
    args: WireValues<'a>,
}

/// A JSON value in which no object repeats a key (`Value` alone would keep
/// the last one).
struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Any;
        impl<'de> Visitor<'de> for Any {
            type Value = Value;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> std::result::Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E>(self, value: bool) -> std::result::Result<Value, E> {
                Ok(Value::Bool(value))
            }
            fn visit_i64<E>(self, value: i64) -> std::result::Result<Value, E> {
                Ok(Value::from(value))
            }
            fn visit_u64<E>(self, value: u64) -> std::result::Result<Value, E> {
                Ok(Value::from(value))
            }
            fn visit_f64<E>(self, value: f64) -> std::result::Result<Value, E> {
                Ok(Number::from_f64(value).map_or(Value::Null, Value::Number))
            }
            fn visit_str<E>(self, value: &str) -> std::result::Result<Value, E> {
                Ok(Value::String(value.to_owned()))
            }
            fn visit_string<E>(self, value: String) -> std::result::Result<Value, E> {
                Ok(Value::String(value))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Value, A::Error> {
                let mut values = Vec::new();
                while let Some(Unique(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(Value::Array(values))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Value, A::Error> {
                let mut object = Map::new();
                while let Some((key, Unique(value))) = map.next_entry::<String, Unique>()? {
                    if object.insert(key, value).is_some() {
                        return Err(A::Error::custom("repeated key"));
                    }
                }
                Ok(Value::Object(object))
            }
        }
        deserializer.deserialize_any(Any).map(Unique)
    }
}

/// The object of a 200 answer with the version that was sent; anything else
/// is an error.
fn answer_object(
    status: StatusCode,
    body: &[u8],
    contract_version: &str,
) -> std::result::Result<Map<String, Value>, DbRowsError> {
    let Ok(Unique(Value::Object(mut answer))) = serde_json::from_slice(body) else {
        return Err(DbRowsError::Protocol);
    };
    if status != StatusCode::OK {
        let refused = status.is_client_error() || matches!(status.as_u16(), 502..=504);
        let code = match answer.remove("code") {
            Some(Value::String(code)) if refused && !code.is_empty() => code,
            None if status == StatusCode::CONFLICT
                && answer.get("kind").and_then(Value::as_str) == Some("reflectionPending") =>
            {
                "reflection_pending".to_owned()
            }
            _ => return Err(DbRowsError::Protocol),
        };
        return Err(DbRowsError::Rejected { code });
    }
    let version = answer.get("contractVersion").and_then(Value::as_str);
    if version != Some(contract_version) {
        return Err(DbRowsError::Protocol);
    }
    Ok(answer)
}

fn classify(
    status: StatusCode,
    body: &[u8],
    schema: &DbDatasetSchema,
) -> std::result::Result<Option<DbRow>, DbRowsError> {
    let mut answer = answer_object(status, body, &schema.contract_version)?;
    if answer.get("nextCursor") != Some(&Value::Null) {
        return Err(DbRowsError::Protocol);
    }
    let Some(Value::Array(mut rows)) = answer.remove("rows") else {
        return Err(DbRowsError::Protocol);
    };
    if rows.len() > 1 {
        return Err(DbRowsError::Protocol);
    }
    match rows.pop() {
        None => Ok(None),
        Some(row) => decode_row(row, &schema.columns, true)
            .map(Some)
            .ok_or(DbRowsError::Protocol),
    }
}

/// Exactly the columns of the schema, each in the Hub's form of its type.
fn decode_row(row: Value, columns: &[DbDatasetField], year_zero: bool) -> Option<DbRow> {
    let Value::Object(mut row) = row else {
        return None;
    };
    let mut values = Vec::with_capacity(columns.len());
    for column in columns {
        let value = decode(row.remove(&column.name)?, column, year_zero)?;
        values.push((column.name.clone(), value));
    }
    row.is_empty().then_some(DbRow(values))
}

fn decode(value: Value, column: &DbDatasetField, year_zero: bool) -> Option<DbValue> {
    if value.is_null() {
        return column.nullable.then_some(DbValue::Null);
    }
    Some(match (field_type(column)?, value) {
        (Type::Bool, Value::Bool(value)) => DbValue::Bool(value),
        (Type::Int16, Value::Number(n)) => DbValue::Int16(i16::try_from(n.as_i64()?).ok()?),
        (Type::Int32, Value::Number(n)) => DbValue::Int32(i32::try_from(n.as_i64()?).ok()?),
        (Type::Int64, Value::String(text)) => {
            let number = text.parse::<i64>().ok()?;
            (number.to_string() == text).then_some(DbValue::Int64(number))?
        }
        (Type::Decimal { precision, scale }, Value::String(text)) => {
            fits(&text, precision, scale).then_some(DbValue::Decimal(text))?
        }
        (Type::Float32, Value::Number(n)) => {
            let wide = n.as_f64()?;
            let number = wide as f32;
            // Neither infinity nor a zero that was not zero.
            (number.is_finite() && (number != 0.0 || wide == 0.0))
                .then_some(DbValue::Float32(number))?
        }
        (Type::Float64, Value::Number(n)) => DbValue::Float64(n.as_f64()?),
        (Type::String { max_bytes }, Value::String(text)) => {
            // PostgreSQL text cannot hold NUL.
            (text.len() <= max_bytes as usize && !text.contains('\0'))
                .then_some(DbValue::String(text))?
        }
        (Type::Timestamp, Value::String(text)) => ((year_zero || !text.starts_with("0000-"))
            && answered_timestamp(&text))
        .then_some(DbValue::Timestamp(text))?,
        _ => return None,
    })
}

/// Fixed-point text within `numeric(precision, scale)`.
fn fits(text: &str, precision: u32, scale: u32) -> bool {
    if !decimal(text) {
        return false;
    }
    let text = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    whole.trim_start_matches('0').len() <= precision.saturating_sub(scale) as usize
        && fraction.len() <= scale as usize
}

/// As [`timestamp`], but the day must exist in its month, and a `zeroOrOne`
/// answer may also carry the year 0 (a leap year, like 2000).
fn answered_timestamp(text: &str) -> bool {
    let text = match text.strip_prefix("0000-") {
        Some(rest) => Cow::Owned(format!("2000-{rest}")),
        None => Cow::Borrowed(text),
    };
    if !timestamp(&text) {
        return false;
    }
    // The shape was checked above: these are digits.
    let number = |range: std::ops::Range<usize>| text[range].parse::<u32>().unwrap_or(0);
    let year = number(0..4);
    let last = match number(5..7) {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    number(8..10) <= last
}

#[cfg(test)]
mod tests;
