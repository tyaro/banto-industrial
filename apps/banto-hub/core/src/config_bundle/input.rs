//! JSON の重複キーを Map への格納前に検出する。宣言では null、浮動小数、
//! オブジェクト以外の配列要素は使わない。構造体の位置指定も受け付けない。
use super::{error, Bundle, FieldError, Map, Value, VERSION};
use serde::{
    de::{DeserializeOwned, Error as _, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};

pub(crate) struct Checked(pub(crate) Value);

impl<'de> Deserialize<'de> for Checked {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Json)
    }
}

struct Json;
impl<'de> Visitor<'de> for Json {
    type Value = Checked;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("設定宣言の値")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Checked, E> {
        Ok(Checked(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Checked, E> {
        Ok(Checked(v.into()))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Checked, E> {
        Ok(Checked(v.into()))
    }
    fn visit_str<E>(self, v: &str) -> Result<Checked, E> {
        Ok(Checked(v.into()))
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Checked, M::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(M::Error::custom("重複キー"));
            }
            object.insert(key, map.next_value::<Checked>()?.0);
        }
        Ok(Checked(Value::Object(object)))
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Checked, S::Error> {
        let mut rows = Vec::new();
        while let Some(Checked(row)) = seq.next_element()? {
            if !row.is_object() {
                return Err(S::Error::custom("オブジェクトが必要です"));
            }
            rows.push(row);
        }
        Ok(Checked(Value::Array(rows)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    version: u8,
    bundle: String,
    #[serde(default)]
    prune: bool,
    connections: Option<Vec<Value>>,
    groups: Option<Vec<Value>>,
    tags: Option<Vec<Value>>,
    word_blocks: Option<Vec<Value>>,
}

/// 版 1 の形のままの行を、直し方を添えて断る。戻り値は欄の名前と理由（入力の値は入れない）。
type Refusal = Option<(&'static str, &'static str)>;

fn group_row(row: &Map<String, Value>) -> Refusal {
    (!row.get("writable").is_some_and(Value::is_boolean)).then_some((
        "writable",
        "グループの書込みの許可を true か false で指定してください。書込みに使うタグか生存信号のあるグループは true です",
    ))
}

fn tag_row(row: &Map<String, Value>) -> Refusal {
    row.contains_key("writable").then_some((
        "writable",
        "タグの writable は指定できません。この欄を消し、書込みの許可は groups[].writable で指定してください",
    ))
}

fn rows<T: DeserializeOwned>(
    field: &str,
    input: Option<Vec<Value>>,
    prune: bool,
    refuse: fn(&Map<String, Value>) -> Refusal,
) -> Result<Vec<T>, FieldError> {
    if prune && input.is_none() {
        return Err(error(field, "削除を指定するときは全種類の配列が必要です"));
    }
    input
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            // serde の構造体は配列でも読めるため、入れ子もオブジェクトに限定する。
            let invalid = || {
                error(
                    format!("{field}[{i}]"),
                    "必須項目・型・未対応の項目を確認してください",
                )
            };
            let Some(fields) = row.as_object() else {
                return Err(invalid());
            };
            if let Some((name, message)) = refuse(fields) {
                return Err(error(format!("{field}[{i}].{name}"), message));
            }
            if fields.values().any(Value::is_array) {
                return Err(invalid());
            }
            serde_json::from_value(row).map_err(|_| invalid())
        })
        .collect()
}

pub(super) fn decode(body: &[u8]) -> Result<Bundle, FieldError> {
    // serde のエラーは未知のキーや値を含み得るため、位置以外は外に出さない。
    let Checked(root) = serde_json::from_slice(body).map_err(|e| {
        error(
            format!("$ ({}:{})", e.line(), e.column()),
            "JSON の形式・重複キー・値の型を確認してください",
        )
    })?;
    if !root.is_object() {
        return Err(error("$", "宣言はオブジェクトで指定してください"));
    }
    let input: Input = serde_json::from_value(root)
        .map_err(|_| error("$", "宣言の必須項目・型・未対応の項目を確認してください"))?;
    if input.version != VERSION {
        return Err(error(
            "version",
            "対応する宣言の版は 2 です。版 1 の宣言は、すべての groups[] に writable（グループの書込みの許可）を足し、tags[] から writable を消して、version を 2 にしてください",
        ));
    }
    Ok(Bundle {
        version: input.version,
        bundle: input.bundle,
        prune: input.prune,
        connections: rows("connections", input.connections, input.prune, |_| None)?,
        groups: rows("groups", input.groups, input.prune, group_row)?,
        tags: rows("tags", input.tags, input.prune, tag_row)?,
        word_blocks: rows("wordBlocks", input.word_blocks, input.prune, |_| None)?,
    })
}
