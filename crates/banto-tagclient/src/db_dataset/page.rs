//! One page of a `page` dataset (docs/hub/db-resources-design.md §6.1, §6.4).
//! What can be told from the schema is checked before connecting; how to read
//! page after page is in the [module doc](super).

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    answer_object, check_args, check_argument, check_fields, decode_row, DbDatasetSchema, DbRow,
    DbRowsError,
};
use crate::db_command::{
    correlation_id, public_name, DbClient, DbRequestError, DbValue, WireValue, WireValues,
    MAX_REQUEST_BYTES,
};
use hyper::StatusCode;

const PAGE: &str = "page";
/// The Hub's limits for a definition and a request.
const MAX_PAGE_SIZE: u32 = 500;
const DEFAULT_PAGE_SIZE: u32 = 100;
const MAX_FILTERS: u32 = 256;
const MAX_ARGS: usize = 256;
const MAX_COLUMNS: usize = 200;
const MAX_SORTS: usize = 200;

/// The list settings of a `page` dataset, as in the schema.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DbPageDefinition {
    /// The columns that identify a row.
    pub key: Vec<String>,
    /// The columns that can be filtered.
    pub filters: Vec<DbFilterRule>,
    /// The sort orders that can be asked for; the first one is the default.
    pub sorts: Vec<Vec<DbPageSort>>,
    pub max_page_size: u32,
}

/// The operators of one column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DbFilterRule {
    pub column: String,
    /// `eq`, `lt`, `lte`, `gt`, `gte`, `isNull` or `isNotNull`; kept as text
    /// so that an operator a newer Hub adds can be read.
    pub ops: Vec<String>,
}

/// One column of a sort order. To ask for an order of the schema, give one of
/// [`DbPageDefinition::sorts`] as it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DbPageSort {
    pub column: String,
    pub direction: DbSortDirection,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum DbSortDirection {
    Asc,
    Desc,
    /// A direction of a newer Hub, only for reading its schema.
    Other(String),
}

impl From<String> for DbSortDirection {
    fn from(text: String) -> Self {
        match text.as_str() {
            "asc" => Self::Asc,
            "desc" => Self::Desc,
            _ => Self::Other(text),
        }
    }
}

impl From<DbSortDirection> for String {
    fn from(direction: DbSortDirection) -> Self {
        match direction {
            DbSortDirection::Asc => "asc".into(),
            DbSortDirection::Desc => "desc".into(),
            DbSortDirection::Other(text) => text,
        }
    }
}

/// A condition on a column; all filters of a request have to hold. The value
/// is in the column's type and is not [`DbValue::Null`].
#[derive(Clone, Debug, PartialEq)]
pub enum DbFilterOp {
    Eq(DbValue),
    Lt(DbValue),
    Lte(DbValue),
    Gt(DbValue),
    Gte(DbValue),
    IsNull,
    IsNotNull,
}

impl DbFilterOp {
    /// The name in [`DbFilterRule::ops`].
    pub fn name(&self) -> &'static str {
        match self {
            Self::Eq(_) => "eq",
            Self::Lt(_) => "lt",
            Self::Lte(_) => "lte",
            Self::Gt(_) => "gt",
            Self::Gte(_) => "gte",
            Self::IsNull => "isNull",
            Self::IsNotNull => "isNotNull",
        }
    }

    fn value(&self) -> Option<&DbValue> {
        match self {
            Self::Eq(value)
            | Self::Lt(value)
            | Self::Lte(value)
            | Self::Gt(value)
            | Self::Gte(value) => Some(value),
            Self::IsNull | Self::IsNotNull => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DbFilter {
    pub column: String,
    pub op: DbFilterOp,
}

/// What [`DbClient::dataset_page`] asks for. For the next page, send the same
/// request with the `next_cursor` of the page before; only `correlation_id`
/// may differ.
#[derive(Clone, Default, PartialEq)]
pub struct DbPageRequest {
    /// 1 to 128 ASCII letters, digits, `-` or `_`.
    pub correlation_id: String,
    /// Every argument of the schema once, in the schema's types.
    pub args: Vec<(String, DbValue)>,
    pub filters: Vec<DbFilter>,
    /// `None` for the first of the schema's sort orders.
    pub sort: Option<Vec<DbPageSort>>,
    /// `None` for 100, or `max_page_size` if that is less.
    pub page_size: Option<u32>,
    /// `None` for the first page.
    pub cursor: Option<String>,
}

/// Neither values nor the cursor.
impl fmt::Debug for DbPageRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbPageRequest")
            .field("correlation_id", &self.correlation_id)
            .field("args", &self.args)
            .field("filters", &self.filters)
            .field("sort", &self.sort)
            .field("page_size", &self.page_size)
            .field("cursor", &self.cursor.as_ref().map(|_| Redacted))
            .finish()
    }
}

/// One page, in the order asked for.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct DbPage {
    pub rows: Vec<DbRow>,
    /// `None` after the last page.
    pub next_cursor: Option<String>,
}

impl fmt::Debug for DbPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbPage")
            .field("rows", &self.rows)
            .field("next_cursor", &self.next_cursor.as_ref().map(|_| Redacted))
            .finish()
    }
}

struct Redacted;

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl DbClient {
    /// `POST /api/v1/datasets/{name}/rows` of a `page` dataset, sent at most
    /// once. The contract version sent is the schema's.
    ///
    /// The page is returned only if all of it agrees with the schema and the
    /// request; otherwise it is [`DbRowsError::Protocol`] and no row is. An
    /// empty page without a `next_cursor` means that nothing (more) matches. A
    /// cursor that is too old is [`DbRowsError::Rejected`] with
    /// `cursor_expired`: read again from the first page. Whether a value is
    /// within the precision, scale or maximum bytes of its column is the Hub's
    /// decision. See the [module doc](super).
    pub async fn dataset_page(
        &self,
        schema: &DbDatasetSchema,
        request: &DbPageRequest,
    ) -> std::result::Result<DbPage, DbRowsError> {
        let (body, page_size) = encode(schema, request).map_err(DbRowsError::InvalidRequest)?;
        self.post_rows(&schema.name, body, |status, answer| {
            classify(status, answer, schema, page_size, request.cursor.as_deref())
        })
        .await
    }
}

/// What the Hub requires of a `page` definition. An operator or direction this
/// crate does not know is left in place.
fn check_page(schema: &DbDatasetSchema) -> std::result::Result<&DbPageDefinition, DbRequestError> {
    let invalid = |name: &str| DbRequestError::InvalidSchema { name: name.into() };
    let page = schema.page.as_ref().ok_or_else(|| invalid("page"))?;
    if !(1..=MAX_PAGE_SIZE).contains(&page.max_page_size) {
        return Err(invalid("maxPageSize"));
    }
    if schema.max_rows != page.max_page_size {
        return Err(invalid("maxRows"));
    }
    if !(1..=MAX_COLUMNS).contains(&schema.columns.len()) {
        return Err(invalid("columns"));
    }
    if schema.args.len() > MAX_ARGS {
        return Err(invalid("args"));
    }
    let column = |name: &str| schema.columns.iter().find(|c| c.name == name);
    let stable = |name: &str| column(name).is_some_and(|c| !c.nullable);
    let mut keys = HashSet::new();
    if page.key.is_empty()
        || page
            .key
            .iter()
            .any(|name| !stable(name) || !keys.insert(name))
    {
        return Err(invalid("key"));
    }
    let mut filtered = HashSet::new();
    for rule in &page.filters {
        let mut ops = HashSet::new();
        if column(&rule.column).is_none()
            || !filtered.insert(&rule.column)
            || rule.ops.is_empty()
            || rule.ops.iter().any(|op| !ops.insert(op))
        {
            return Err(invalid("filters"));
        }
    }
    if !(1..=MAX_SORTS).contains(&page.sorts.len()) {
        return Err(invalid("sorts"));
    }
    let mut sorts = HashSet::new();
    for sort in &page.sorts {
        let mut names = HashSet::new();
        if sort.is_empty()
            || !sorts.insert(sort)
            || sort
                .iter()
                .any(|s| !stable(&s.column) || !names.insert(&s.column))
        {
            return Err(invalid("sorts"));
        }
    }
    Ok(page)
}

/// The body, and how many rows the answer may have.
fn encode(
    schema: &DbDatasetSchema,
    request: &DbPageRequest,
) -> std::result::Result<(String, u32), DbRequestError> {
    if !public_name(&schema.name) {
        return Err(DbRequestError::InvalidDatasetName);
    }
    if schema.mode != PAGE {
        return Err(DbRequestError::NotPaged);
    }
    if schema.contract_version.is_empty() {
        return Err(DbRequestError::EmptyContractVersion);
    }
    check_fields(&schema.args)?;
    check_fields(&schema.columns)?;
    let page = check_page(schema)?;
    if !correlation_id(&request.correlation_id) {
        return Err(DbRequestError::InvalidCorrelationId);
    }
    check_args(&schema.args, &request.args)?;
    let max_filters = schema.max_filters.unwrap_or(MAX_FILTERS).min(MAX_FILTERS);
    if request.filters.len() > max_filters as usize {
        return Err(DbRequestError::TooManyValues);
    }
    for filter in &request.filters {
        check_filter(schema, page, filter)?;
    }
    if let Some(sort) = &request.sort {
        if !page.sorts.contains(sort) {
            return Err(DbRequestError::SortNotAllowed);
        }
    }
    let page_size = request
        .page_size
        .unwrap_or(page.max_page_size.min(DEFAULT_PAGE_SIZE));
    if !(1..=page.max_page_size).contains(&page_size) {
        return Err(DbRequestError::InvalidPageSize);
    }
    if request.cursor.as_deref() == Some("") {
        return Err(DbRequestError::EmptyCursor);
    }
    let body = serde_json::to_string(&WirePage {
        contract_version: &schema.contract_version,
        correlation_id: &request.correlation_id,
        args: WireValues(&request.args),
        filters: request
            .filters
            .iter()
            .map(|filter| WireFilter {
                column: &filter.column,
                op: filter.op.name(),
                value: filter.op.value().map(WireValue),
            })
            .collect(),
        sort: request.sort.as_deref(),
        page_size: request.page_size,
        cursor: request.cursor.as_deref(),
    })
    .expect("strings, finite numbers and string keys always serialize");
    if body.len() > MAX_REQUEST_BYTES {
        return Err(DbRequestError::RequestTooLarge);
    }
    Ok((body, page_size))
}

fn check_filter(
    schema: &DbDatasetSchema,
    page: &DbPageDefinition,
    filter: &DbFilter,
) -> std::result::Result<(), DbRequestError> {
    let name = || filter.column.clone();
    let allowed = page
        .filters
        .iter()
        .any(|rule| rule.column == filter.column && rule.ops.iter().any(|o| o == filter.op.name()));
    let column = schema.columns.iter().find(|c| c.name == filter.column);
    let (true, Some(column)) = (allowed, column) else {
        return Err(DbRequestError::FilterNotAllowed { name: name() });
    };
    match filter.op.value() {
        None => Ok(()),
        // A null is asked for with `IsNull`, also in a nullable column.
        Some(DbValue::Null) => Err(DbRequestError::TypeMismatch { name: name() }),
        Some(value) => check_argument(column, value),
    }
}

/// The Hub refuses an explicit null, so what is not given is left out.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WirePage<'a> {
    contract_version: &'a str,
    correlation_id: &'a str,
    args: WireValues<'a>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    filters: Vec<WireFilter<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sort: Option<&'a [DbPageSort]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_size: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cursor: Option<&'a str>,
}

#[derive(Serialize)]
struct WireFilter<'a> {
    column: &'a str,
    op: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<WireValue<'a>>,
}

fn classify(
    status: StatusCode,
    body: &[u8],
    schema: &DbDatasetSchema,
    page_size: u32,
    sent_cursor: Option<&str>,
) -> std::result::Result<DbPage, DbRowsError> {
    let mut answer = answer_object(status, body, &schema.contract_version)?;
    let next_cursor = match answer.remove("nextCursor") {
        Some(Value::Null) => None,
        // The same cursor again would read the same page for ever.
        Some(Value::String(next)) if !next.is_empty() && Some(next.as_str()) != sent_cursor => {
            Some(next)
        }
        _ => return Err(DbRowsError::Protocol),
    };
    let Some(Value::Array(rows)) = answer.remove("rows") else {
        return Err(DbRowsError::Protocol);
    };
    let page_size = page_size as usize;
    // The Hub gives a cursor only after a full page.
    if rows.len() > page_size || (next_cursor.is_some() && rows.len() != page_size) {
        return Err(DbRowsError::Protocol);
    }
    // A list has the years 1 to 9999 only.
    let rows = rows
        .into_iter()
        .map(|row| decode_row(row, &schema.columns, false))
        .collect::<Option<Vec<_>>>()
        .ok_or(DbRowsError::Protocol)?;
    Ok(DbPage { rows, next_cursor })
}

#[cfg(test)]
mod tests;
