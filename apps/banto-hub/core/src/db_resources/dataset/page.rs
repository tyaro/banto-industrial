use super::{cursor::Scope, postgres, DatasetError, PageCursors, Recipe};
use crate::db_resources::PageSort;
use serde::{
    de::{Error as _, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::{Map, Value};
use std::fmt;
use DatasetError::Invalid;

#[cfg(test)]
mod tests;

pub(super) const MAX_FILTERS: usize = 256;

pub(crate) struct PageQuery {
    pub args: Map<String, Value>,
    pub filters: Vec<PageFilter>,
    pub sort: Vec<PageSort>,
    pub page_size: usize,
    pub after: Option<Vec<Value>>,
}

#[derive(Serialize)]
pub(crate) struct PageFilter {
    pub column: String,
    pub op: String,
    pub value: Option<Value>,
}

pub(super) struct Continuation {
    scope: Scope,
    sort: Vec<PageSort>,
    pub limit: usize,
}

impl Continuation {
    pub(super) fn issue(
        self,
        cursors: &PageCursors,
        version: &str,
        rows: Vec<Value>,
    ) -> Result<Value, DatasetError> {
        let last = rows.last().ok_or(DatasetError::Database)?;
        let tuple = self
            .sort
            .iter()
            .map(|s| {
                last.get(&s.column)
                    .filter(|v| !v.is_null())
                    .ok_or(DatasetError::InvalidValue)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let after = pack(&tuple)?;
        let token = super::super::random_hex().map_err(|_| DatasetError::Storage)?;
        let response = super::bounded(
            serde_json::json!({"contractVersion":version,"rows":rows,"nextCursor":token}),
        )?;
        cursors.save(token, self.scope, after)?;
        Ok(response)
    }
}

fn pack(data: &impl Serialize) -> Result<Box<[u8]>, DatasetError> {
    serde_json::to_vec(data)
        .map(Vec::into_boxed_slice)
        .map_err(|_| DatasetError::Storage)
}

// args と各条件はスカラー値だけを持つオブジェクト。Map に上書きする前に重複を検出する。
struct Fields(Map<String, Value>);
impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Fields;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("object with scalar fields")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
                let mut fields = Map::new();
                while let Some((name, value)) = map.next_entry::<String, Value>()? {
                    if value.is_object() || value.is_array() || fields.insert(name, value).is_some()
                    {
                        return Err(A::Error::custom("invalid field"));
                    }
                }
                Ok(Fields(fields))
            }
        }
        d.deserialize_map(Object)
    }
}

// 省略は既定値、明示的な null は拒否。
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    contract_version: String,
    correlation_id: String,
    args: Fields,
    #[serde(default)]
    filters: Vec<Fields>,
    #[serde(default, deserialize_with = "present")]
    sort: Option<Vec<Fields>>,
    #[serde(default, deserialize_with = "present")]
    page_size: Option<usize>,
    #[serde(default, deserialize_with = "present")]
    cursor: Option<String>,
}

fn parse_sort(Fields(fields): Fields) -> Result<PageSort, DatasetError> {
    serde_json::from_value(Value::Object(fields)).map_err(|_| Invalid)
}

fn parse_filter(Fields(mut fields): Fields, r: &Recipe) -> Result<PageFilter, DatasetError> {
    let Some(Value::String(column)) = fields.remove("column") else {
        return Err(Invalid);
    };
    let Some(Value::String(op)) = fields.remove("op") else {
        return Err(Invalid);
    };
    let value = fields.remove("value");
    let page = r.definition.page.as_ref().ok_or(Invalid)?;
    if !fields.is_empty()
        || !page
            .filters
            .iter()
            .any(|f| f.column == column && f.ops.contains(&op))
    {
        return Err(Invalid);
    }
    let c = r
        .definition
        .columns
        .iter()
        .find(|c| c.role == "output" && c.name == column)
        .ok_or(Invalid)?;
    match (op.as_str(), &value) {
        ("isNull" | "isNotNull", None) => (),
        ("eq" | "lt" | "lte" | "gt" | "gte", Some(v))
            if !v.is_null() && postgres::valid_page_value(c, v) => {}
        _ => return Err(Invalid),
    }
    Ok(PageFilter { column, op, value })
}

pub(super) fn parse(
    body: &[u8],
    r: &Recipe,
    key_id: i64,
    cursors: &PageCursors,
) -> Result<(String, PageQuery, Continuation), DatasetError> {
    let page = r.definition.page.as_ref().ok_or(Invalid)?;
    if body.len() > 1024 * 1024 || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(Invalid);
    }
    let req: Request = serde_json::from_slice(body).map_err(|_| Invalid)?;
    if req.contract_version != r.version {
        return Err(DatasetError::ContractChanged);
    }
    let id = req.correlation_id;
    if !(1..=128).contains(&id.len())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Invalid);
    }
    let args = req.args.0;
    let mut ordered_args = Vec::new();
    for c in r.definition.columns.iter().filter(|c| c.role == "argument") {
        let value = args.get(&c.name).ok_or(Invalid)?;
        if !(value.is_null() && c.nullable
            || !value.is_null() && postgres::valid_page_value(c, value))
        {
            return Err(Invalid);
        }
        ordered_args.push((&c.name, value));
    }
    if ordered_args.len() != args.len() || req.filters.len() > MAX_FILTERS {
        return Err(Invalid);
    }
    let filters = req
        .filters
        .into_iter()
        .map(|f| parse_filter(f, r))
        .collect::<Result<Vec<_>, _>>()?;
    let mut sort = match req.sort {
        Some(fields) => fields
            .into_iter()
            .map(parse_sort)
            .collect::<Result<Vec<_>, _>>()?,
        None => page.sorts.first().ok_or(Invalid)?.clone(),
    };
    if !page.sorts.contains(&sort) {
        return Err(Invalid);
    }
    let page_size = req.page_size.unwrap_or(page.max_page_size.min(100));
    if !(1..=page.max_page_size).contains(&page_size) {
        return Err(Invalid);
    }
    // 引数の JSON 内の出現順や要求ごとの相関 ID は照合しない。補完前の指定順は区別する。
    let scope = Scope {
        key_id,
        conditions: pack(&(r.id, &r.version, ordered_args, &filters, &sort, page_size))?,
    };
    let after = req
        .cursor
        .as_deref()
        .map(|token| cursors.read(token, &scope))
        .transpose()?;
    for column in &page.key {
        if !sort.iter().any(|s| &s.column == column) {
            sort.push(PageSort {
                column: column.clone(),
                direction: "asc".into(),
            });
        }
    }
    let continuation = Continuation {
        scope,
        sort: sort.clone(),
        limit: page_size,
    };
    Ok((
        id,
        PageQuery {
            args,
            filters,
            sort,
            page_size,
            after,
        },
        continuation,
    ))
}
