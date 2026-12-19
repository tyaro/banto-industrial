use super::{CommandError, Invalid};
use serde::{
    de::{Error as _, MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use serde_json::{Map, Value};
use std::fmt;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    contract_version: String,
    correlation_id: String,
    record_name: String,
    batch_id: Value,
    triggered_at: String,
    #[serde(deserialize_with = "read_values")]
    values: Map<String, Value>,
}

pub(super) fn identifier(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

// JSON オブジェクトに変換した後では重複が消える。最上位は derive、values はここで拒否する。
fn read_values<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Map<String, Value>, D::Error> {
    struct Fields;
    impl<'de> Visitor<'de> for Fields {
        type Value = Map<String, Value>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("measurement object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut result = Map::new();
            while let Some((name, value)) = map.next_entry::<String, Value>()? {
                if result.len() >= 256
                    || value.is_object()
                    || value.is_array()
                    || result.insert(name, value).is_some()
                {
                    return Err(A::Error::custom("invalid measurement"));
                }
            }
            Ok(result)
        }
    }
    deserializer.deserialize_map(Fields)
}

pub(super) fn parse(bytes: &[u8]) -> Result<Value, CommandError> {
    if bytes.len() > 1024 * 1024 || bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err(Invalid);
    }
    let body: Request = serde_json::from_slice(bytes).map_err(|_| Invalid)?;
    if !identifier(&body.correlation_id)
        || !identifier(&body.contract_version)
        || body.batch_id.is_object()
        || body.batch_id.is_array()
    {
        return Err(Invalid);
    }
    serde_json::to_value(body).map_err(|_| Invalid)
}
