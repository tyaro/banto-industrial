//! JSON 型を暗黙変換せず検査し、列と同じ順のバインド値に変換する。
use super::super::value::parameter;
use super::{Definition, Value};
use std::borrow::Cow;

pub(super) type Params<'a> = Vec<Option<Cow<'a, str>>>;

pub(super) fn parse<'a>(d: &Definition, body: &'a Value) -> Option<Params<'a>> {
    let values = body.get("values")?.as_object()?;
    if values.len() != d.columns.iter().filter(|c| c.role == "value").count()
        || body.get("recordName")?.as_str()? != d.record_name.as_deref()?
    {
        return None;
    }
    let mut result = Vec::with_capacity(d.columns.len());
    for c in &d.columns {
        let value = if c.role == "value" {
            values.get(&c.name)?
        } else {
            body.get(&c.role)?
        };
        if value.is_null() && c.nullable {
            result.push(None);
        } else {
            result.push(Some(parameter(c, value)?));
        }
    }
    Some(result)
}
