//! DB 管理のうち定義の参照・下書き・検証だけ。実行権の発行や公開操作は提供しない。
use super::{
    audit_config_action, require_admin_scope, tool_error, tool_ok, ApiKeyContext, McpState,
    RpcError, ToolRegistry,
};
use crate::db_resources as db;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

pub(super) fn register(
    registry: ToolRegistry<McpState, ApiKeyContext>,
) -> ToolRegistry<McpState, ApiKeyContext> {
    let id = json!({"type":"integer","minimum":1});
    let generation = json!({"type":"integer","minimum":1,"description":"get_db_resource で取得した更新世代。変更されていれば拒否。"});
    let optional_number = json!({"type":["integer","null"],"minimum":0});
    let column = json!({
        "type":"object","additionalProperties":false,
        "required":["name","column","dataType","nullable","role"],
        "properties":{
            "name":{"type":"string","description":"公開名"},
            "column":{"type":"string","description":"PostgreSQL の列名"},
            "dataType":{"type":"string","enum":["int16","int32","int64","bool","string","decimal","float32","float64","timestamp"]},
            "nullable":{"type":"boolean"},
            "role":{"type":"string","enum":["argument","output","recordName","batchId","triggeredAt","value"]},
            "maxBytes":optional_number,"precision":optional_number,"scale":optional_number
        }
    });
    let rule = json!({
        "type":"object","additionalProperties":false,"required":["column","ops"],
        "properties":{"column":{"type":"string"},"ops":{"type":"array","minItems":1,"maxItems":7,"uniqueItems":true,
            "items":{"enum":["eq","lt","lte","gt","gte","isNull","isNotNull"]}}}
    });
    let sort = json!({
        "type":"object","additionalProperties":false,"required":["column","direction"],
        "properties":{"column":{"type":"string"},"direction":{"enum":["asc","desc"]}}
    });
    let page = json!({
        "type":["object","null"],"additionalProperties":false,"required":["key","filters","sorts","maxPageSize"],
        "description":"一覧の公開列名で指定。行キーは非 NULL・一意・不変を保証する。先頭の並べ方が既定。非 NULL 列に限り、不足する行キーは末尾に昇順で補う。",
        "properties":{
            "key":{"type":"array","minItems":1,"maxItems":200,"uniqueItems":true,"items":{"type":"string"}},
            "filters":{"type":"array","maxItems":200,"items":rule},
            "sorts":{"type":"array","minItems":1,"maxItems":200,"items":{"type":"array","minItems":1,"maxItems":200,"items":sort}},
            "maxPageSize":{"type":"integer","minimum":1,"maximum":500}
        }
    });
    let definition = json!({
        "type":"object","additionalProperties":false,
        "required":["connectionId","schema","table","columns"],
        "properties":{
            "connectionId":id,"schema":{"type":"string"},"table":{"type":"string"},
            "columns":{"type":"array","items":column,"minItems":1,"maxItems":456},
            "mode":{"enum":["zeroOrOne","page",null],"description":"一覧は page と page 設定を指定。レシピ照会は zeroOrOne。NULL 不可の整数または文字列の引数 1 列と公開列 1〜200 列。未指定では照会不可。"},
            "page":page,
            "recordName":{"type":["string","null"]},"uniqueConstraint":{"type":["string","null"]},
            "allowInsecureLoopback":{"type":"boolean","default":false,"description":"開発用のループバック IP だけで平文接続を許す。"},
            "resend":{"enum":["manual","automatic",null],"description":"command のみ。無人の送り直しを認めるなら automatic（全列に SELECT 権限が必要）。省略は manual。automatic では結果不明の後も登録受付を止めず、調査も起こさない。監査の障害からの自動復帰と運用手順がまだ無いので、automatic でも利用側はまだ自動で送り直さない（#1710）。"}
        }
    });
    registry.tool(json!({
        "name":"list_db_resources",
        "description":"DB 定義と更新世代を一覧にする。admin スコープ必須。実データは取得しない。",
        "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
    }),async0!(list)).tool(json!({
        "name":"get_db_resource",
        "description":"ID で DB 定義の下書き、検証状態、更新世代、有効版の番号を取得する。admin スコープ必須。",
        "inputSchema":{"type":"object","properties":{"id":id},"required":["id"],"additionalProperties":false}
    }),async1!(get)).tool(json!({
        "name":"create_db_resource",
        "description":"PostgreSQL の DB 定義を下書きで作成する。dataset は output と任意の argument、command は recordName、batchId、triggeredAt、value と記録名・一意制約を指定。string は maxBytes、decimal は precision と scale が必須。admin スコープ必須。",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["name","kind","definition"],
            "properties":{"name":{"type":"string"},"kind":{"type":"string","enum":["dataset","command"]},"definition":definition}}
    }),async1!(create)).tool(json!({
        "name":"update_db_resource",
        "description":"DB 定義の下書きを全項目で置き換える。有効版は変えない。admin スコープ必須。",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["id","generation","definition"],
            "properties":{"id":id,"generation":generation,"definition":definition}}
    }),async1!(update)).tool(json!({
        "name":"validate_db_resource",
        "description":"DB 定義の下書きについて接続、列、制約、権限を検証する。登録も有効化もしない。検証後は更新世代を再取得する。admin スコープ必須。",
        "inputSchema":{"type":"object","additionalProperties":false,"required":["id","generation"],
            "properties":{"id":id,"generation":generation}}
    }),async1!(validate))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    id: i64,
    generation: i64,
    definition: db::Definition,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Validate {
    id: i64,
    generation: i64,
}

fn parse<T: DeserializeOwned>(args: Option<Value>) -> Result<T, RpcError> {
    // 不正なフィールドに渡された秘密値等をエラーへ引用しない。
    serde_json::from_value(args.unwrap_or(Value::Null))
        .map_err(|_| RpcError::invalid_params("DB 定義の入力項目を確認してください"))
}

fn failure(error: db::Error) -> Value {
    match error {
        db::Error::Invalid(message) => tool_error(message),
        db::Error::NotFound => tool_error("DB 定義が見つかりません"),
        db::Error::Conflict => tool_error("DB 定義の名前、状態、接続を確認してください"),
        db::Error::Precondition => {
            tool_error("更新世代が変わりました。get_db_resource で読み直してください")
        }
        db::Error::Storage => tool_error("DB 定義を読み書きできませんでした"),
    }
}

async fn list(state: &McpState, ctx: &ApiKeyContext) -> Value {
    if let Err(err) = require_admin_scope(ctx) {
        return err;
    }
    match db::list(&state.manager.pool()).await {
        Ok(rows) => tool_ok(json!({"resources":rows})),
        Err(e) => failure(e),
    }
}

async fn get(
    state: &McpState,
    ctx: &ApiKeyContext,
    args: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let target: Target = parse(args)?;
    Ok(match db::get(&state.manager.pool(), target.id).await {
        Ok(row) => tool_ok(json!({"resource":row})),
        Err(e) => failure(e),
    })
}

async fn create(
    state: &McpState,
    ctx: &ApiKeyContext,
    args: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let input = parse(args)?;
    let pool = state.manager.pool();
    let actor = ctx.actor_label();
    Ok(change(state, ctx, "create", async move {
        db::create(&pool, &actor, input).await
    })
    .await)
}

async fn update(
    state: &McpState,
    ctx: &ApiKeyContext,
    args: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let Update {
        id,
        generation,
        definition,
    } = parse(args)?;
    let pool = state.manager.pool();
    let actor = ctx.actor_label();
    Ok(change(state, ctx, "edit", async move {
        db::update(
            &pool,
            &actor,
            id,
            generation,
            db::EditResource { definition },
        )
        .await
    })
    .await)
}

async fn validate(
    state: &McpState,
    ctx: &ApiKeyContext,
    args: Option<Value>,
) -> Result<Value, RpcError> {
    if let Err(err) = require_admin_scope(ctx) {
        return Ok(err);
    }
    let Validate { id, generation } = parse(args)?;
    let pool = state.manager.pool();
    let connections = state.manager.plc_connections();
    let actor = ctx.actor_label();
    Ok(change(state, ctx, "validate", async move {
        db::validate(&pool, &connections, &actor, id, generation).await
    })
    .await)
}

// 台帳は DB 操作と同じ取引で監査する。MCP の構成操作としても成功を記録する。
async fn change(
    state: &McpState,
    ctx: &ApiKeyContext,
    action: &'static str,
    work: impl std::future::Future<Output = Result<db::Resource, db::Error>> + Send + 'static,
) -> Value {
    let Some(task) = state.manager.detached().spawn(work) else {
        return tool_error("Hub は終了中です");
    };
    match task.await {
        Ok(Ok(row)) => {
            audit_config_action(
                state,
                ctx,
                action,
                "db_resources",
                Some(&row.id.to_string()),
                Some(json!({"generation":row.generation})),
            )
            .await;
            tool_ok(json!({"resource":row}))
        }
        Ok(Err(e)) => failure(e),
        Err(_) => failure(db::Error::Storage),
    }
}
