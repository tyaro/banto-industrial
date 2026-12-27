//! DB 資源の版に保存する定義。SQL や接続の秘密値を持たない。
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Definition {
    pub connection_id: i64,
    pub schema: String,
    pub table: String,
    pub columns: Vec<Column>,
    /// 旧定義の引数から実行方式を推測しない。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<PageDefinition>,
    pub record_name: Option<String>,
    pub unique_constraint: Option<String>,
    /// 開発用。接続先がループバック IP の場合にだけ許可する。
    #[serde(default)]
    pub allow_insecure_loopback: bool,
    /// DB Command の無人の送り直し（#1710）。`manual`（省略時と同じ）か `automatic`。
    /// 省いた定義の JSON は変えないので、既存の版も変わらない。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resend: Option<String>,
}

impl Definition {
    pub(crate) fn resend_automatic(&self) -> bool {
        self.resend.as_deref() == Some("automatic")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Column {
    pub name: String,
    pub column: String,
    pub data_type: String,
    pub nullable: bool,
    pub role: String,
    pub max_bytes: Option<u32>,
    pub precision: Option<u32>,
    pub scale: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageDefinition {
    pub key: Vec<String>,
    pub filters: Vec<FilterRule>,
    pub sorts: Vec<Vec<PageSort>>,
    pub max_page_size: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FilterRule {
    pub column: String,
    pub ops: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PageSort {
    pub column: String,
    pub direction: String,
}

// 物理名は引用符で囲む前の識別子 1 個。PostgreSQL 既定の 63 バイトでの切り詰めを避ける。
fn identifier(v: &str) -> bool {
    !v.trim().is_empty() && v.len() <= 63 && !v.chars().any(char::is_control)
}

pub(super) fn public_name(v: &str) -> bool {
    v.len() <= 63
        && v.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && v.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn valid_type(c: &Column) -> bool {
    match (c.data_type.as_str(), c.max_bytes, c.precision, c.scale) {
        ("string", Some(1..=65536), None, None) => true,
        ("decimal", None, Some(p @ 1..=1000), Some(s)) => s <= p,
        (
            "int16" | "int32" | "int64" | "bool" | "float32" | "float64" | "timestamp",
            None,
            None,
            None,
        ) => true,
        _ => false,
    }
}

/// DB に接続せずに確認できる条件。下書き保存、検証、設定取込で共用する。
pub fn validate_definition(kind: &str, definition: &Definition) -> Result<(), String> {
    let d = definition;
    if d.connection_id <= 0 || !identifier(&d.schema) || !identifier(&d.table) {
        return Err("接続 ID とスキーマ・表の名前を確認してください".into());
    }
    let command = match kind {
        "command" => true,
        "dataset" => false,
        _ => return Err("資源の種類は dataset または command を指定してください".into()),
    };
    if d.resend.is_some()
        && (!command || !matches!(d.resend.as_deref(), Some("manual" | "automatic")))
    {
        return Err("resend は DB Command にだけ manual または automatic を指定できます".into());
    }
    if d.columns.len() > if command { 259 } else { 456 } {
        return Err("列の数が上限を超えています".into());
    }
    if d.page.is_some() != (d.mode.as_deref() == Some("page"))
        || (command && d.mode.is_some())
        || !matches!(d.mode.as_deref(), None | Some("page" | "zeroOrOne"))
    {
        return Err("Dataset の mode は zeroOrOne または page とし、page の場合のみ一覧設定を指定してください".into());
    }
    if d.mode.as_deref() == Some("zeroOrOne") {
        let mut arguments = d.columns.iter().filter(|c| c.role == "argument");
        if !arguments.next().is_some_and(|c| {
            !c.nullable && matches!(c.data_type.as_str(), "int16" | "int32" | "int64" | "string")
        }) || arguments.next().is_some()
        {
            return Err(
                "zeroOrOne は NULL 不可の整数または文字列の引数を 1 列指定してください".into(),
            );
        }
    }
    if command {
        if !d.unique_constraint.as_deref().is_some_and(identifier) {
            return Err("記録名とバッチ識別子の一意制約を指定してください".into());
        }
    } else if d.unique_constraint.is_some() || d.record_name.is_some() {
        return Err("Dataset には記録名・一意制約を指定できません".into());
    }
    let mut names = HashSet::new();
    let mut physical = HashSet::new();
    let mut outputs = 0;
    let mut args = 0;
    let mut values = 0;
    let mut fixed = HashSet::new();
    for c in &d.columns {
        // 同じ列を絞り込みにも結果にも使えるようにする。
        let argument = c.role == "argument";
        if !public_name(&c.name)
            || !names.insert((argument, &c.name))
            || !identifier(&c.column)
            || !physical.insert((argument, &c.column))
        {
            return Err("列の公開名・物理名、または重複を確認してください".into());
        }
        if !valid_type(c) {
            return Err(format!(
                "{} の型と文字列長・精度・小数桁の組合せを確認してください",
                c.name
            ));
        }
        match (command, c.role.as_str()) {
            (false, "output") => outputs += 1,
            (false, "argument") => args += 1,
            (true, "value") => values += 1,
            (true, "recordName" | "batchId" | "triggeredAt") => {
                let valid = match c.role.as_str() {
                    "recordName" => {
                        c.data_type == "string"
                            && d.record_name.as_deref().is_some_and(|v| {
                                !v.trim().is_empty()
                                    && !v.chars().any(char::is_control)
                                    && v.len() <= c.max_bytes.unwrap_or_default() as usize
                            })
                    }
                    "batchId" => {
                        matches!(c.data_type.as_str(), "string" | "int16" | "int32" | "int64")
                    }
                    _ => c.data_type == "timestamp",
                };
                if !valid || c.nullable || !fixed.insert(c.role.as_str()) {
                    return Err("記録名・バッチ識別子・合図の時刻の型、長さ、NULL 可否と重複を確認してください".into());
                }
            }
            _ => return Err("資源の種類と列の役割が一致しません".into()),
        }
    }
    if command {
        if fixed.len() != 3 || !(1..=256).contains(&values) {
            return Err(
                "記録名・バッチ識別子・合図の時刻を各 1 列、計測値を 1〜256 列指定してください"
                    .into(),
            );
        }
    } else if !(1..=200).contains(&outputs) || args > 256 {
        return Err("公開列を 1〜200 列、引数を 256 個以内で指定してください".into());
    }
    if let Some(page) = &d.page {
        page.validate(&d.columns)?;
    }
    Ok(())
}

impl PageDefinition {
    fn validate(&self, columns: &[Column]) -> Result<(), String> {
        let output = |name: &str| {
            columns
                .iter()
                .find(|c| c.role == "output" && c.name == name)
        };
        let stable = |name: &str| output(name).is_some_and(|c| !c.nullable);
        if !(1..=500).contains(&self.max_page_size) {
            return Err("一覧のページ上限を 1〜500 件で指定してください".into());
        }
        let mut keys = HashSet::new();
        if self.key.is_empty()
            || self
                .key
                .iter()
                .any(|name| !stable(name) || !keys.insert(name))
        {
            return Err("行キーは NULL 不可の公開列を重複なく指定してください".into());
        }
        let mut filters = HashSet::new();
        for rule in &self.filters {
            let mut ops = HashSet::new();
            if output(&rule.column).is_none()
                || !filters.insert(&rule.column)
                || rule.ops.is_empty()
                || rule.ops.iter().any(|op| {
                    !matches!(
                        op.as_str(),
                        "eq" | "lt" | "lte" | "gt" | "gte" | "isNull" | "isNotNull"
                    ) || !ops.insert(op)
                })
            {
                return Err("フィルターの公開列・演算子と重複を確認してください".into());
            }
        }
        if !(1..=200).contains(&self.sorts.len()) {
            return Err("一覧の並べ方を 1〜200 組指定してください".into());
        }
        let mut sorts = HashSet::new();
        for sort in &self.sorts {
            let mut names = HashSet::new();
            if sort.is_empty()
                || !sorts.insert(sort)
                || sort.iter().any(|s| {
                    !stable(&s.column)
                        || !names.insert(&s.column)
                        || !matches!(s.direction.as_str(), "asc" | "desc")
                })
            {
                return Err(
                    "並べ方は NULL 不可の公開列と昇順・降順を重複なく指定してください".into(),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn definitions_exclude_sql_secrets_and_ambiguous_fields() {
        let mut d = json!({"connectionId":1,"schema":"plant","table":"recipe",
            "columns":[{"name":"rpm","column":"回転数","dataType":"int32","role":"output","nullable":false}]});
        let parse = |raw: &serde_json::Value| serde_json::from_value::<Definition>(raw.clone());
        assert!(!parse(&d).unwrap().allow_insecure_loopback);
        d["sql"] = json!("SELECT 1");
        assert!(parse(&d).is_err());
        d.as_object_mut().unwrap().remove("sql");
        d["columns"][0]["password"] = json!("unused");
        assert!(parse(&d).is_err());
    }

    #[test]
    fn resend_is_optional_and_only_for_commands() {
        let raw = json!({"connectionId":1,"schema":"plant","table":"batch",
            "recordName":"line1","uniqueConstraint":"identity","columns":[
            {"name":"record","column":"record","role":"recordName","dataType":"string","nullable":false,"maxBytes":32},
            {"name":"batch","column":"batch","role":"batchId","dataType":"string","nullable":false,"maxBytes":16},
            {"name":"at","column":"at","role":"triggeredAt","dataType":"timestamp","nullable":false},
            {"name":"ok","column":"ok","role":"value","dataType":"bool","nullable":false}]});
        let mut d: Definition = serde_json::from_value(raw).unwrap();
        // 省いた定義は JSON に項目を足さない（版の元になる文字列が変わらない）。
        assert!(!serde_json::to_string(&d).unwrap().contains("resend"));
        assert!(!d.resend_automatic());
        for (value, automatic) in [("manual", false), ("automatic", true)] {
            d.resend = Some(value.into());
            assert!(validate_definition("command", &d).is_ok(), "{value}");
            assert_eq!(d.resend_automatic(), automatic);
            assert_eq!(serde_json::to_value(&d).unwrap()["resend"], value);
        }
        for value in ["", "Automatic", "always"] {
            d.resend = Some(value.into());
            assert!(validate_definition("command", &d).is_err(), "{value}");
        }
        let mut dataset: Definition = serde_json::from_value(json!({"connectionId":1,
            "schema":"plant","table":"recipe",
            "columns":[{"name":"rpm","column":"rpm","dataType":"int32","role":"output","nullable":false}]}))
        .unwrap();
        assert!(validate_definition("dataset", &dataset).is_ok());
        for value in ["manual", "automatic"] {
            dataset.resend = Some(value.into());
            assert!(validate_definition("dataset", &dataset).is_err(), "{value}");
        }
    }

    #[test]
    fn enforce_roles_names_types_and_limits() {
        let mut d:Definition=serde_json::from_value(json!({"connectionId":1,"schema":"plant","table":"recipe",
            "columns":[{"name":"rpm","column":"回転数","dataType":"decimal","precision":6,"scale":2,"role":"output","nullable":false}]})).unwrap();
        let valid = |d: &Definition| validate_definition("dataset", d).is_ok();
        assert!(valid(&d));
        assert!(validate_definition("command", &d).is_err());
        d.columns[0].scale = Some(7);
        assert!(!valid(&d));
        d.columns[0].scale = Some(0);
        d.columns.push(d.columns[0].clone());
        assert!(!valid(&d));
        d.columns[1].role = "argument".into();
        assert!(valid(&d));
        for name in ["", "A", "1bad", "bad name", "x.y", "日本語"] {
            d.columns[1].name = name.into();
            assert!(!valid(&d));
        }
        d.columns = (0..201)
            .map(|i| Column {
                name: format!("c{i}"),
                column: format!("c{i}"),
                ..d.columns[0].clone()
            })
            .collect();
        assert!(!valid(&d));
        d.columns.pop();
        assert!(valid(&d));
    }
}
