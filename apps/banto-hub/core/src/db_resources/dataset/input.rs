use super::{DatasetError, Recipe};
use serde::{
    de::{Error as _, MapAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::Value;
use std::fmt;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    contract_version: String,
    correlation_id: String,
    #[serde(deserialize_with = "one_argument")]
    args: (String, Value),
}

// Value::Object にしてからでは重複キーが消えるので、最初の 1 組の後で終端を確かめる。
fn one_argument<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(String, Value), D::Error> {
    struct Argument;
    impl<'de> Visitor<'de> for Argument {
        type Value = (String, Value);
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("one recipe argument")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let first = map
                .next_entry()?
                .ok_or_else(|| A::Error::custom("missing argument"))?;
            if map.next_key::<String>()?.is_some() {
                return Err(A::Error::custom("extra argument"));
            }
            Ok(first)
        }
    }
    deserializer.deserialize_map(Argument)
}

pub(super) fn parse(body: &[u8], recipe: &Recipe) -> Result<(String, Value), DatasetError> {
    use DatasetError::{ContractChanged, Invalid};
    // serde の構造体は配列形式でも読めるため、オブジェクト形式に限定する。
    if body.len() > 1024 * 1024 || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(Invalid);
    }
    let req: Request = serde_json::from_slice(body).map_err(|_| Invalid)?;
    if req.contract_version != recipe.version {
        return Err(ContractChanged);
    }
    let id = req.correlation_id;
    if !(1..=128).contains(&id.len())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Invalid);
    }
    let (name, value) = req.args;
    let c = recipe
        .definition
        .columns
        .iter()
        .find(|c| c.role == "argument" && c.name == name)
        .ok_or(Invalid)?;
    let valid = match c.data_type.as_str() {
        "int16" => value.as_i64().is_some_and(|n| i16::try_from(n).is_ok()),
        "int32" => value.as_i64().is_some_and(|n| i32::try_from(n).is_ok()),
        "int64" => value
            .as_str()
            .is_some_and(|s| s.parse::<i64>().is_ok_and(|n| n.to_string() == s)),
        "string" => value.as_str().is_some_and(|s| {
            !s.contains('\0') && s.len() <= c.max_bytes.unwrap_or_default() as usize
        }),
        _ => false,
    };
    if !valid {
        return Err(Invalid);
    }
    Ok((id, value))
}
