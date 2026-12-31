//! #1584 Hub 1 台分の設定宣言。宣言単体の検査の後、保存済み設定との差分を計算する。
pub(crate) mod diff;
mod input;
pub(crate) use input::Checked;
pub(crate) mod ownership;
pub(crate) mod save;
pub(crate) mod snapshot;
#[cfg(test)]
mod tests;

use crate::{
    hub::{external_name, publication::Settings},
    word_blocks::{self, WordBlock},
};
use banto_core::FieldError;
use banto_driver_api::{keys, DriverRegistry, FieldKind};
use banto_tags::{
    parse_tag_address, AddressProbe, ALLOWED_PERIOD_MS, ALLOWED_WRITE_KINDS,
    MAX_COLLECTED_TAGS_PER_GROUP, PLC_TAG_KIND, WRITE_KIND_HEARTBEAT,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

/// 対応する宣言の版。書込みの可否はグループの許可で指定する。
const VERSION: u8 = 2;

/// 検証済みの宣言。差分と確認用に名前順でシリアライズする。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bundle {
    version: u8,
    pub(crate) bundle: String,
    pub(crate) prune: bool,
    #[serde(serialize_with = "ordered")]
    pub(crate) connections: Vec<Connection>,
    #[serde(serialize_with = "ordered")]
    pub(crate) groups: Vec<Group>,
    #[serde(serialize_with = "ordered")]
    pub(crate) tags: Vec<Tag>,
    #[serde(serialize_with = "ordered")]
    pub(crate) word_blocks: Vec<WordBlock>,
}

// 保存済みの親を調べる段階でも元の行番号でエラーを返せるよう、並べるのは出力時だけ。
trait Resource: Serialize {
    const KIND: &'static str;
    fn key(&self) -> (&str, &str, &str);
}

fn ordered<T: Resource, S: serde::Serializer>(
    rows: &[T],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut sorted: Vec<_> = rows.iter().collect();
    sorted.sort_unstable_by(|a, b| a.key().cmp(&b.key()));
    sorted.serialize(serializer)
}

impl Resource for Connection {
    const KIND: &'static str = "connection";
    fn key(&self) -> (&str, &str, &str) {
        ("", "", &self.name)
    }
}
impl Resource for Group {
    const KIND: &'static str = "group";
    fn key(&self) -> (&str, &str, &str) {
        (&self.connection, "", &self.name)
    }
}
impl Resource for Tag {
    const KIND: &'static str = "tag";
    fn key(&self) -> (&str, &str, &str) {
        (&self.connection, &self.group, &self.name)
    }
}
impl Resource for WordBlock {
    const KIND: &'static str = "wordBlock";
    fn key(&self) -> (&str, &str, &str) {
        ("", "", &self.name)
    }
}

impl std::fmt::Debug for Bundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bundle").finish_non_exhaustive()
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Connection {
    pub(crate) name: String,
    pub(crate) protocol: String,
    pub(crate) enabled: bool,
    pub(crate) simulation: bool,
    pub(crate) settings: Map<String, Value>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Group {
    pub(crate) connection: String,
    pub(crate) name: String,
    pub(crate) period_ms: i64,
    pub(crate) enabled: bool,
    pub(crate) writable: bool,
    pub(crate) publication: Settings,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Tag {
    pub(crate) connection: String,
    pub(crate) group: String,
    pub(crate) name: String,
    pub(crate) address: String,
    pub(crate) data_type: String,
    pub(crate) enabled: bool,
    pub(crate) write_kind: String,
}

fn error(field: impl Into<String>, message: &'static str) -> FieldError {
    FieldError {
        field: field.into(),
        message: message.into(),
    }
}

fn name(value: &mut String, field: String) -> Result<(), FieldError> {
    *value = value.trim().to_owned();
    if value.is_empty() || value.chars().count() > 100 || value.chars().any(char::is_control) {
        return Err(error(
            field,
            "名前は制御文字を含まない1〜100文字で指定してください",
        ));
    }
    Ok(())
}

const DUPLICATE: &str = "同じ名前の定義が重複しています";
const SLMP: &str = "slmp";
const ALLOWED: &[&str] = &[keys::HOST, keys::PORT, keys::CPU_TYPE, keys::WORD_ORDER];

fn connection_settings(
    registry: &DriverRegistry,
    c: &mut Connection,
    i: usize,
) -> Result<(), FieldError> {
    let field = format!("connections[{i}].settings");
    let invalid = || {
        error(
            &field,
            "許可された SLMP 設定を正しい型と範囲で指定してください",
        )
    };
    let Some(driver) = registry.get(SLMP).filter(|_| c.protocol == SLMP) else {
        return Err(error(
            format!("connections[{i}].protocol"),
            "登録済みの SLMP ドライバだけを指定できます",
        ));
    };
    // 宣言対象外の既定値（時計設定など）は適用時にも上書きしない。
    let mut schema = driver.base().settings_schema();
    schema
        .fields
        .retain(|f| ALLOWED.contains(&f.key.as_str()) && !matches!(f.kind, FieldKind::Secret));
    if !c.settings.contains_key(keys::HOST)
        || !c.settings.contains_key(keys::PORT)
        || c.settings
            .keys()
            .any(|k| !schema.fields.iter().any(|f| f.key == *k))
    {
        return Err(invalid());
    }
    c.settings = banto_tags::settings_from_schema(&schema, &c.settings).map_err(|errors| {
        let mut err = invalid();
        if let Some(key) = errors
            .first()
            .and_then(|e| e.key.strip_prefix("settings."))
            .filter(|key| ALLOWED.contains(key))
        {
            err.field = format!("{field}.{key}");
        }
        err
    })?;
    if !banto_tags::validate_settings_with_registry(registry, SLMP, &c.settings).is_empty() {
        return Err(invalid());
    }
    Ok(())
}

fn tag_address(registry: &DriverRegistry, t: &mut Tag, i: usize) -> Result<(), FieldError> {
    if !ALLOWED_WRITE_KINDS.contains(&t.write_kind.as_str()) {
        return Err(error(
            format!("tags[{i}].writeKind"),
            "normal か heartbeat（生存信号）を指定してください",
        ));
    }
    let probe = AddressProbe {
        tag_kind: PLC_TAG_KIND,
        address: &t.address,
        data_type: &t.data_type,
        string_length: None,
        string_encoding: "utf8",
    };
    let address = parse_tag_address(&t.connection, SLMP, &probe, registry).map_err(|errors| {
        // ドライバのメッセージには入力値を含み得る。既知の位置だけを返す。
        if errors.iter().any(|e| {
            matches!(
                e.field.as_str(),
                "dataType" | "stringLength" | "stringEncoding"
            )
        }) {
            error(
                format!("tags[{i}].dataType"),
                "このタグのデータ型は指定できません",
            )
        } else {
            error(
                format!("tags[{i}].address"),
                "SLMP の番地とデータ型を確認してください",
            )
        }
    })?;
    if t.write_kind == WRITE_KIND_HEARTBEAT && !address.parsed.is_some_and(|p| p.writable_area) {
        return Err(error(
            format!("tags[{i}].writeKind"),
            "生存信号には、書き込みできる番地が必要です",
        ));
    }
    t.address = address.canonical;
    Ok(())
}

/// 生の JSON から、DB や機器にアクセスせずに宣言単体で検証できる内容を確認する。
/// 重複キーを失うので、呼び出し前に JSON の値へ変換しないこと。
pub fn parse(registry: &DriverRegistry, body: &[u8]) -> Result<Bundle, FieldError> {
    let mut b = input::decode(body)?;
    name(&mut b.bundle, "bundle".into())?;
    let mut connections = HashMap::new();
    for (i, c) in b.connections.iter_mut().enumerate() {
        let field = format!("connections[{i}].name");
        name(&mut c.name, field.clone())?;
        if connections
            .insert(c.name.clone(), (c.enabled, c.simulation))
            .is_some()
        {
            return Err(error(field, DUPLICATE));
        }
        connection_settings(registry, c, i)?;
    }
    let mut groups = HashSet::new();
    for (i, g) in b.groups.iter_mut().enumerate() {
        name(&mut g.connection, format!("groups[{i}].connection"))?;
        name(&mut g.name, format!("groups[{i}].name"))?;
        if !groups.insert((&g.connection, &g.name)) {
            return Err(error(format!("groups[{i}].name"), DUPLICATE));
        }
        if !ALLOWED_PERIOD_MS.contains(&g.period_ms) {
            return Err(error(
                format!("groups[{i}].periodMs"),
                "許可されていない収集周期です",
            ));
        }
    }
    let mut names = HashSet::new();
    let mut counts = HashMap::new();
    for (i, t) in b.tags.iter_mut().enumerate() {
        name(&mut t.connection, format!("tags[{i}].connection"))?;
        name(&mut t.group, format!("tags[{i}].group"))?;
        name(&mut t.name, format!("tags[{i}].name"))?;
        if !names.insert(external_name(&t.connection, &t.group, &t.name)) {
            return Err(error(format!("tags[{i}].name"), DUPLICATE));
        }
        tag_address(registry, t, i)?;
        if t.enabled {
            let n = counts.entry((&t.connection, &t.group)).or_insert(0usize);
            *n += 1;
            if *n > MAX_COLLECTED_TAGS_PER_GROUP {
                return Err(error(
                    format!("tags[{i}].group"),
                    "グループの収集タグ数が上限を超えています",
                ));
            }
        }
    }
    let mut timings = HashMap::new();
    for (i, w) in b.word_blocks.iter_mut().enumerate() {
        name(&mut w.connection, format!("wordBlocks[{i}].connection"))?;
        if connections
            .get(&w.connection)
            .is_some_and(|&(enabled, simulation)| !enabled || simulation)
        {
            return Err(error(
                format!("wordBlocks[{i}].connection"),
                "有効な非模擬 SLMP 接続が必要です",
            ));
        }
        word_blocks::validate(registry, w).map_err(|e| {
            error(
                format!("wordBlocks[{i}].{}", e.field),
                "外部名、番地範囲、時間設定を確認してください",
            )
        })?;
        if !names.insert(w.name.clone()) {
            return Err(error(format!("wordBlocks[{i}].name"), DUPLICATE));
        }
        if timings
            .insert(&w.connection, w.timing)
            .is_some_and(|prior| prior != w.timing)
        {
            return Err(error(
                format!("wordBlocks[{i}].timing"),
                "同一接続の時間設定は統一してください",
            ));
        }
    }
    Ok(b)
}
