//! 登録済みの引数、絞り込み、並べ方による一覧。位置は前ページの末尾の値で決める。
use super::{
    inspect,
    recipe::{self, catalog_error, db_error, ident, projection},
    statement_budget, value, CatalogError, Column, Definition,
};
use crate::db_resources::{DatasetError as Error, PageFilter, PageQuery};
use futures_util::TryStreamExt;
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection, Row};
use std::future::Future;
use tokio::{sync::oneshot, time::Instant};

pub(crate) fn valid_page_value(c: &Column, v: &Value) -> bool {
    value::parameter(c, v).is_some()
}

pub(crate) async fn page_rows<Fut>(
    connections: &banto_tags::PlcConnectionService,
    d: &Definition,
    q: &PageQuery,
    deadline: Instant,
    cancelled: oneshot::Receiver<()>,
    recheck: impl Fn() -> Fut + Send + Sync,
) -> Result<Vec<Value>, Error>
where
    Fut: Future<Output = Result<(), Error>> + Send,
{
    recipe::read_rows(
        connections,
        d,
        recipe::Read::Page(q),
        deadline,
        cancelled,
        recheck,
    )
    .await
}

fn output<'a>(d: &'a Definition, name: &str) -> Option<&'a Column> {
    d.columns
        .iter()
        .find(|c| c.role == "output" && c.name == name)
}

// pg_constraint は物理列番号を保持する。列の宣言順は問わず、主キーか一意制約に
// 使われる列の集合を照合する。通常の継承では親の一意性が子の行まで及ばない。
pub(super) async fn check_key(
    pg: &mut PgConnection,
    d: &Definition,
    oid: i64,
) -> Result<(), CatalogError> {
    let page = d.page.as_ref().ok_or("一覧の定義がありません")?;
    let columns = page
        .key
        .iter()
        .map(|name| {
            output(d, name)
                .filter(|c| !c.nullable)
                .map(|c| c.column.clone())
        })
        .collect::<Option<Vec<_>>>()
        .ok_or("行キーは NULL 不可の公開列で指定してください")?;
    let unique: bool = sqlx::query_scalar(
        "SELECT EXISTS(
           SELECT FROM pg_constraint c
           JOIN pg_index i ON i.indexrelid=c.conindid
           JOIN pg_class t ON t.oid=c.conrelid
           WHERE c.conrelid=$1::bigint::oid AND c.contype IN ('u','p') AND c.convalidated
             AND i.indisvalid AND i.indisready AND i.indnkeyatts=cardinality($2::text[])
             AND (t.relkind='p' OR NOT EXISTS(SELECT FROM pg_inherits h WHERE h.inhparent=t.oid))
             AND ARRAY(SELECT a.attname::text FROM unnest(i.indkey) WITH ORDINALITY AS k(num,pos)
                    JOIN pg_attribute a ON a.attrelid=c.conrelid AND a.attnum=k.num
                    WHERE k.pos<=i.indnkeyatts AND a.attnotnull AND NOT a.attisdropped) @> $2
         )",
    )
    .bind(oid)
    .bind(columns)
    .fetch_one(pg)
    .await
    .map_err(CatalogError::Query)?;
    if !unique {
        return Err("行キーには NULL 不可の主キーまたは一意制約の全列を指定してください".into());
    }
    Ok(())
}

// 利用側の列名は公開列の検索だけに使い、SQL は個別に引用した物理名と固定の構文で作る。
#[derive(Default)]
struct Conditions {
    terms: Vec<String>,
    binds: Vec<String>,
}
impl Conditions {
    fn bind(&mut self, c: &Column, v: &Value) -> Result<String, Error> {
        self.binds
            .push(value::parameter(c, v).ok_or(Error::Invalid)?.into_owned());
        value::placeholder(c, self.binds.len()).ok_or(Error::SchemaChanged)
    }

    fn filters(&mut self, d: &Definition, q: &PageQuery) -> Result<(), Error> {
        if q.filters.len() > 256 {
            return Err(Error::Invalid);
        }
        for c in d.columns.iter().filter(|c| c.role == "argument") {
            let v = q.args.get(&c.name).ok_or(Error::Invalid)?;
            let name = ident(&c.column);
            let term = if v.is_null() && c.nullable {
                format!("{name} IS NULL")
            } else {
                format!("{name}={}", self.bind(c, v)?)
            };
            self.terms.push(term);
        }
        for f in &q.filters {
            self.filter(d, f)?;
        }
        Ok(())
    }

    fn filter(&mut self, d: &Definition, f: &PageFilter) -> Result<(), Error> {
        let c = output(d, &f.column).ok_or(Error::Invalid)?;
        let name = ident(&c.column);
        let term = match (f.op.as_str(), &f.value) {
            ("isNull", None) => format!("{name} IS NULL"),
            ("isNotNull", None) => format!("{name} IS NOT NULL"),
            (op, Some(v)) => {
                let operator = match op {
                    "eq" => "=",
                    "lt" => "<",
                    "lte" => "<=",
                    "gt" => ">",
                    "gte" => ">=",
                    _ => return Err(Error::Invalid),
                };
                format!("{name}{operator}{}", self.bind(c, v)?)
            }
            _ => return Err(Error::Invalid),
        };
        self.terms.push(term);
        Ok(())
    }

    // 混在方向でも、先頭列が進む、または同値かつ残りの列が進む、を末尾から組み立てる。
    fn ordering(&mut self, d: &Definition, q: &PageQuery) -> Result<String, Error> {
        if q.sort.is_empty() || q.after.as_ref().is_some_and(|a| a.len() != q.sort.len()) {
            return Err(Error::Invalid);
        }
        let mut order = Vec::new();
        let mut continuation = None;
        for (i, s) in q.sort.iter().enumerate().rev() {
            let c = output(d, &s.column)
                .filter(|c| !c.nullable)
                .ok_or(Error::Invalid)?;
            let name = ident(&c.column);
            let (direction, op) = match s.direction.as_str() {
                "asc" => ("ASC", ">"),
                "desc" => ("DESC", "<"),
                _ => return Err(Error::Invalid),
            };
            order.push(format!("p.{name} {direction}"));
            if let Some(last) = &q.after {
                let arg = self.bind(c, &last[i])?;
                let advance = format!("{name}{op}{arg}");
                continuation = Some(match continuation {
                    None => advance,
                    Some(suffix) => format!("({advance} OR ({name}={arg} AND {suffix}))"),
                });
            }
        }
        if let Some(term) = continuation {
            self.terms.push(term)
        }
        order.reverse();
        Ok(order.join(","))
    }
}

pub(super) async fn select(
    pg: &mut PgConnection,
    d: &Definition,
    q: &PageQuery,
    deadline: Instant,
) -> Result<Vec<Value>, Error> {
    let page = d.page.as_ref().ok_or(Error::SchemaChanged)?;
    if !(1..=500).contains(&q.page_size) || q.page_size > page.max_page_size {
        return Err(Error::Invalid);
    }
    let outputs: Vec<_> = d.columns.iter().filter(|c| c.role == "output").collect();
    let table = format!("{}.{}", ident(&d.schema), ident(&d.table));
    let lock = ident(&outputs.first().ok_or(Error::SchemaChanged)?.column);
    statement_budget(pg, Some(deadline))
        .await
        .map_err(catalog_error)?;
    sqlx::query(AssertSqlSafe(format!("SELECT {lock} FROM {table} LIMIT 0")))
        .execute(&mut *pg)
        .await
        .map_err(db_error)?;
    let view = inspect(pg, "dataset", d, Some(deadline))
        .await
        .map_err(catalog_error)?;
    let mut plan = Conditions::default();
    plan.filters(d, q)?;
    let order = plan.ordering(d, q)?;
    let predicate = if plan.terms.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", plan.terms.join(" AND "))
    };
    let projection = outputs
        .iter()
        .map(|c| projection(c))
        .collect::<Vec<_>>()
        .join(",");
    let limit = plan.binds.len() + 1;
    let sql = if view {
        // ビューでは管理者の一意性保証に加え、次ページ確認用の1行まで含む範囲で
        // DB と同じ照合規則でキーの重複を検出する。全件のウィンドウ集計はしない。
        let raw = outputs
            .iter()
            .map(|c| ident(&c.column))
            .collect::<Vec<_>>()
            .join(",");
        let keys = page
            .key
            .iter()
            .map(|name| output(d, name).map(|c| ident(&c.column)))
            .collect::<Option<Vec<_>>>()
            .ok_or(Error::SchemaChanged)?
            .join(",");
        format!("SELECT {projection}, count(*) OVER (PARTITION BY {keys}) FROM
            (SELECT {raw} FROM {table} AS p{predicate} ORDER BY {order} LIMIT ${limit}) AS p ORDER BY {order}")
    } else {
        format!("SELECT {projection} FROM {table} AS p{predicate} ORDER BY {order} LIMIT ${limit}")
    };
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for v in plan.binds {
        query = query.bind(v)
    }
    statement_budget(pg, Some(deadline))
        .await
        .map_err(catalog_error)?;
    let mut stream = query.bind((q.page_size + 1) as i64).fetch(pg);
    let mut rows = Vec::with_capacity(q.page_size + 1);
    let mut bytes = 2;
    while let Some(row) = stream.try_next().await.map_err(db_error)? {
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        if view && row.try_get::<i64, _>(outputs.len()).map_err(db_error)? != 1 {
            return Err(Error::InvalidValue);
        }
        if rows.len() == q.page_size {
            // 次行は返さない。ページ境界の NULL・不正な並べ替え値は見逃さない。
            for s in &q.sort {
                let i = outputs
                    .iter()
                    .position(|c| c.name == s.column)
                    .ok_or(Error::SchemaChanged)?;
                recipe::decode(&row, i, outputs[i], recipe::Mode::Page)?;
            }
            rows.push(Value::Null);
        } else {
            bytes += usize::from(!rows.is_empty());
            rows.push(recipe::decode_row(
                &row,
                &outputs,
                &mut bytes,
                recipe::Mode::Page,
            )?);
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests;
