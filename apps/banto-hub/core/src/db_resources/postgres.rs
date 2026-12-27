//! DB 資源の接続枠と読み取り専用のカタログ照合。照会時にも同一取引で再確認する。
pub(crate) mod command;
mod page;
mod recipe;
mod value;
use super::model::{validate_definition, Column, Definition};
pub(crate) use page::{page_rows, valid_page_value};
pub(crate) use recipe::recipe_rows;
use sqlx::{
    postgres::{PgConnectOptions, PgSslMode},
    Connection, PgConnection,
};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::{timeout, Instant},
};

const BUSY: &str = "DB 検証が混み合っています";
const CATALOG_ERROR: &str = "PostgreSQL の定義と権限を確認できませんでした";

struct Slots {
    read: Semaphore,
    write: Semaphore,
    waiting: Semaphore,
}
impl Slots {
    const fn new(read: usize, write: usize, waiting: usize) -> Self {
        Self {
            read: Semaphore::const_new(read),
            write: Semaphore::const_new(write),
            waiting: Semaphore::const_new(waiting),
        }
    }
    fn for_kind(&self, kind: &str) -> &Semaphore {
        if kind == "command" {
            &self.write
        } else {
            &self.read
        }
    }
}

const READ_CAPACITY: usize = 8;
const WRITE_CAPACITY: usize = 4;
static TOTAL: Slots = Slots::new(READ_CAPACITY, WRITE_CAPACITY, 32);
static READ_STATS: Usage = Usage::new();
static WRITE_STATS: Usage = Usage::new();

struct Usage {
    waiting: AtomicUsize,
    timeouts: AtomicU64,
}

impl Usage {
    const fn new() -> Self {
        Self {
            waiting: AtomicUsize::new(0),
            timeouts: AtomicU64::new(0),
        }
    }
    fn enter_queue(&self) -> Waiting<'_> {
        self.waiting.fetch_add(1, Ordering::Relaxed);
        Waiting(self)
    }
    fn snapshot(&self, kind: &'static str, capacity: usize, slots: &Slots) -> SlotStatus {
        SlotStatus {
            kind,
            capacity,
            in_use: capacity - slots.for_kind(kind).available_permits(),
            waiting: self.waiting.load(Ordering::Relaxed),
            timeouts: self.timeouts.load(Ordering::Relaxed),
        }
    }
}

// 待機中に呼出元が切断した場合も、待機枠を返すのと同時に計数を戻す。
struct Waiting<'a>(&'a Usage);
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SlotStatus {
    kind: &'static str,
    capacity: usize,
    /// 管理側の検証と、通信終了後の後始末も含む全体枠の使用数。
    in_use: usize,
    waiting: usize,
    /// 起動後に rows / execute が timeout を返した要求数（結果不明も含む）。
    /// 受付前の HTTP 期限、管理検証、枠の待ち切れ（busy）は除く。
    timeouts: u64,
}

pub(super) fn slot_status() -> [SlotStatus; 2] {
    [
        READ_STATS.snapshot("dataset", READ_CAPACITY, &TOTAL),
        WRITE_STATS.snapshot("command", WRITE_CAPACITY, &TOTAL),
    ]
}

fn usage(kind: &str) -> &'static Usage {
    if kind == "command" {
        &WRITE_STATS
    } else {
        &READ_STATS
    }
}

pub(super) fn record_timeout(kind: &str) {
    usage(kind).timeouts.fetch_add(1, Ordering::Relaxed);
}
static PER_CONNECTION: LazyLock<Mutex<HashMap<i64, Weak<Slots>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
pub(crate) fn available_read_slots(id: i64) -> usize {
    slots(id).unwrap().read.available_permits()
}

fn slots(id: i64) -> Result<Arc<Slots>, String> {
    let mut entries = PER_CONNECTION.lock().map_err(|_| BUSY)?;
    entries.retain(|_, weak| weak.strong_count() > 0);
    if let Some(slots) = entries.get(&id).and_then(Weak::upgrade) {
        return Ok(slots);
    }
    let slots = Arc::new(Slots::new(2, 1, 8));
    entries.insert(id, Arc::downgrade(&slots));
    Ok(slots)
}

impl Slots {
    async fn reserve(
        &self,
        kind: &str,
    ) -> Result<(SemaphorePermit<'_>, SemaphorePermit<'static>), &'static str> {
        self.reserve_counted(kind, usage(kind)).await
    }

    async fn reserve_counted(
        &self,
        kind: &str,
        stats: &Usage,
    ) -> Result<(SemaphorePermit<'_>, SemaphorePermit<'static>), &'static str> {
        let _queued = TOTAL.waiting.try_acquire().map_err(|_| BUSY)?;
        let _local_queue = self.waiting.try_acquire().map_err(|_| BUSY)?;
        let _waiting = stats.enter_queue();
        timeout(Duration::from_millis(500), async {
            let local = self.for_kind(kind).acquire().await.map_err(|_| BUSY)?;
            let global = TOTAL.for_kind(kind).acquire().await.map_err(|_| BUSY)?;
            Ok((local, global))
        })
        .await
        .map_err(|_| BUSY)?
    }
}

pub(crate) async fn options_for(
    connections: &banto_tags::PlcConnectionService,
    definition: &Definition,
    application: &str,
) -> Result<PgConnectOptions, String> {
    let (conn, rows) = connections
        .get_with_secret_rows(definition.connection_id)
        .await
        .map_err(|_| "接続設定を読み取れません")?;
    if conn.protocol != "postgres" || !conn.enabled || conn.simulation {
        return Err("有効な PostgreSQL の実接続を指定してください".into());
    }
    let host = conn.setting_str("host").unwrap_or_default();
    let mode = ssl_mode(host, definition.allow_insecure_loopback)?;
    let port = conn
        .setting_i64("port")
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
        .ok_or("ポート番号が不正です")?;
    let user = conn
        .setting_str("username")
        .filter(|v| !v.is_empty())
        .ok_or("DB ユーザーを指定してください")?;
    let db = conn
        .setting_str("database")
        .filter(|v| !v.is_empty())
        .ok_or("DB 名を指定してください")?;
    let password = crate::secrets::open_connection_secret(
        &crate::secrets::ConnectionSecrets::platform_default(),
        &conn,
        banto_tags::PASSWORD_KEY,
        &rows,
    )
    .map_err(|_| "接続のパスワードを開けません")?
    .unwrap_or_default();
    // SQLx の環境変数で接続先を差し替えない。特に開発用の平文接続は IP と接続先の両方を固定する。
    if std::env::var_os("PGHOSTADDR").is_some() {
        return Err("DB 検証では PGHOSTADDR の指定を外してください".into());
    }
    Ok(PgConnectOptions::new_without_pgpass()
        .host(host)
        .port(port)
        .database(db)
        .username(user)
        .password(&password)
        .application_name(application)
        .ssl_mode(mode)
        .options([
            ("default_transaction_read_only", "on"),
            ("statement_timeout", "3000ms"),
            ("lock_timeout", "500ms"),
            // 無通信で後始末が届かないと、接続を捨てても PG 側に取引とロックが残る。登録の後始末の
            // 上限は受付から約 8.8 秒なので通常の処理は途中で切られない。取り消すのは未確定の取引だけ。
            ("idle_in_transaction_session_timeout", "10000ms"),
            ("search_path", "pg_catalog"),
        ]))
}
/// Source と別の枠を使う。呼出し中の SQLite の書込ロックは不要。
pub async fn validate_postgres(
    connections: &banto_tags::PlcConnectionService,
    kind: &str,
    definition: &Definition,
) -> Result<(), String> {
    validate_definition(kind, definition)?;
    timeout(Duration::from_secs(5), async {
        let local = slots(definition.connection_id)?;
        let _slots = local.reserve(kind).await?;
        let options = options_for(connections, definition, "banto-hub-db-validate").await?;
        let mut pg = timeout(Duration::from_secs(1), PgConnection::connect_with(&options))
            .await
            .map_err(|_| "DB 接続が時間切れです")?
            .map_err(|_| "PostgreSQL に接続できません。接続先・TLS・資格情報を確認してください")?;
        let mut tx = pg.begin().await.map_err(|_| CATALOG_ERROR)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(|_| CATALOG_ERROR)?;
        let result = check_catalog(&mut tx, kind, definition).await;
        tx.rollback().await.map_err(|_| CATALOG_ERROR)?;
        result
    })
    .await
    .map_err(|_| "DB 検証が時間切れです".to_string())?
}

fn ssl_mode(host: &str, allow_insecure_loopback: bool) -> Result<PgSslMode, String> {
    if host.is_empty() || host.contains('/') || host.chars().any(char::is_control) {
        return Err("TCP のホストを指定してください".into());
    }
    if allow_insecure_loopback {
        if !host.parse::<IpAddr>().is_ok_and(|addr| addr.is_loopback()) {
            return Err("開発用の平文接続はループバック IP だけに使えます".into());
        }
        Ok(PgSslMode::Disable)
    } else {
        Ok(PgSslMode::VerifyFull)
    }
}

#[derive(sqlx::FromRow)]
struct Attribute {
    name: String,
    type_name: String,
    modifier: i32,
    not_null: bool,
    writable: bool,
    required: bool,
    permitted: bool,
    readable: bool,
}
impl Attribute {
    fn matches(&self, c: &Column) -> bool {
        match (c.data_type.as_str(), self.type_name.as_str()) {
            ("string", "text")
            | ("bool", "bool")
            | ("int16", "int2")
            | ("int32", "int4")
            | ("int64", "int8")
            | ("float32", "float4")
            | ("float64", "float8") => true,
            ("timestamp", "timestamptz") => matches!(self.modifier, -1 | 6),
            // varchar(n) は文字数、maxBytes はバイト数。書込み時に宣言した上限まで保存できること。
            ("string", "varchar") => {
                self.modifier == -1
                    || self.modifier >= 4
                        && c.max_bytes.is_some_and(|b| b <= (self.modifier - 4) as u32)
            }
            ("decimal", "numeric") if self.modifier >= 4 => {
                let size = (self.modifier - 4) as u32;
                c.precision == Some(size >> 16) && c.scale == Some(size & 0xffff)
            }
            _ => false,
        }
    }
}

enum CatalogError {
    Mismatch(String),
    Query(sqlx::Error),
    Deadline,
}
impl From<&str> for CatalogError {
    fn from(message: &str) -> Self {
        Self::Mismatch(message.to_owned())
    }
}
impl From<String> for CatalogError {
    fn from(message: String) -> Self {
        Self::Mismatch(message)
    }
}

async fn check_catalog(pg: &mut PgConnection, kind: &str, d: &Definition) -> Result<(), String> {
    inspect(pg, kind, d, None)
        .await
        .map(|_| ())
        .map_err(|e| match e {
            CatalogError::Mismatch(message) => message,
            _ => CATALOG_ERROR.into(),
        })
}

// 0 は PostgreSQL で無制限。1 ms に満たない場合は次の文を開始しない。
async fn statement_budget(
    pg: &mut PgConnection,
    deadline: Option<Instant>,
) -> Result<(), CatalogError> {
    if let Some(end) = deadline {
        let ms = end
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(3000);
        if ms == 0 {
            return Err(CatalogError::Deadline);
        }
        sqlx::query("SELECT set_config('statement_timeout',$1,true)")
            .bind(ms.to_string())
            .execute(pg)
            .await
            .map_err(CatalogError::Query)?;
    }
    Ok(())
}

async fn inspect(
    pg: &mut PgConnection,
    kind: &str,
    d: &Definition,
    deadline: Option<Instant>,
) -> Result<bool, CatalogError> {
    statement_budget(pg, deadline).await?;
    let command = kind == "command";
    let row:Option<(i64,String,bool,bool,bool)>=sqlx::query_as(
        "SELECT c.oid::bigint, c.relkind::text, has_schema_privilege(n.oid,'USAGE'),
         pg_has_role(c.relowner,'USAGE'),
         c.relispartition OR EXISTS (SELECT FROM pg_trigger t WHERE t.tgrelid=c.oid AND NOT t.tgisinternal AND (t.tgtype & 4)<>0)
         OR EXISTS (SELECT FROM pg_rewrite r WHERE r.ev_class=c.oid)
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname::text=$1 AND c.relname::text=$2")
        .bind(&d.schema).bind(&d.table).fetch_optional(&mut *pg).await.map_err(CatalogError::Query)?;
    let (oid, relkind, usage, owner, unsafe_insert) =
        row.ok_or("指定した表またはビューがありません")?;
    if !usage || owner {
        return Err("スキーマの利用権限がある所有者以外のユーザーを指定してください".into());
    }
    let view = relkind == "v";
    if command && (relkind != "r" || unsafe_insert) {
        return Err(
            "登録用にはパーティション、INSERT トリガー、ルールのない通常表が必要です".into(),
        );
    }
    if !command && !view && relkind != "r" && relkind != "p" {
        return Err("照会には表またはビューを指定してください".into());
    }
    statement_budget(pg, deadline).await?;
    let attrs:Vec<Attribute>=sqlx::query_as(
        "SELECT a.attname::text AS name, COALESCE(t.typname::text,'') AS type_name, a.atttypmod AS modifier,
                a.attnotnull AS not_null, a.attgenerated='' AND a.attidentity<>'a' AS writable,
                a.attnotnull AND NOT a.atthasdef AND a.attidentity='' AND a.attgenerated='' AS required,
                has_column_privilege(a.attrelid,a.attnum,$2::text) AS permitted,
                has_column_privilege(a.attrelid,a.attnum,'SELECT') AS readable
         FROM pg_attribute a LEFT JOIN pg_type t ON t.oid=a.atttypid AND t.typnamespace='pg_catalog'::regnamespace
         WHERE a.attrelid=$1::bigint::oid AND a.attnum>0 AND NOT a.attisdropped")
        .bind(oid).bind(if command {"INSERT"} else {"SELECT"}).fetch_all(&mut *pg).await.map_err(CatalogError::Query)?;
    for col in &d.columns {
        let attr = attrs
            .iter()
            .find(|a| a.name == col.column)
            .ok_or("対象列がないか、未対応の型です")?;
        if !attr.permitted {
            return Err("対象列の権限がありません".into());
        }
        // ON CONFLICT ON CONSTRAINT は衝突判定に使う両列の SELECT も要求する。
        if command && matches!(col.role.as_str(), "recordName" | "batchId") && !attr.readable {
            return Err("記録名とバッチ識別子の両列に SELECT 権限が必要です".into());
        }
        // #1710: 重複のときに保存済みの行と比べるので、全列を読める必要がある。
        if command && d.resend_automatic() && !attr.readable {
            return Err("無人の送り直しを認める定義は、全列に SELECT 権限が必要です".into());
        }
        if command && !attr.writable {
            return Err("自動生成列には登録できません".into());
        }
        if !attr.matches(col) || (!view && attr.not_null == col.nullable) {
            return Err(format!("{} の型または NULL 条件が登録内容と異なります", col.name).into());
        }
    }
    if !command {
        if d.mode.as_deref() == Some("page") && !view {
            statement_budget(pg, deadline).await?;
            page::check_key(pg, d, oid).await?;
        }
        return Ok(view);
    }
    if attrs
        .iter()
        .any(|a| a.required && !d.columns.iter().any(|c| c.column == a.name))
    {
        return Err("値の指定が必要な列が不足しています".into());
    }
    let physical = |role: &str| d.columns.iter().find(|c| c.role == role).map(|c| &c.column);
    statement_budget(pg, deadline).await?;
    let unique: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_constraint c
         JOIN pg_attribute a ON a.attrelid=c.conrelid AND a.attname::text=$3
         JOIN pg_attribute b ON b.attrelid=c.conrelid AND b.attname::text=$4
         WHERE c.conrelid=$1::bigint::oid AND c.conname::text=$2 AND c.contype IN ('u','p')
         AND NOT c.condeferrable AND c.convalidated AND a.attnotnull AND b.attnotnull
         AND (c.conkey=ARRAY[a.attnum,b.attnum] OR c.conkey=ARRAY[b.attnum,a.attnum]))",
    )
    .bind(oid)
    .bind(&d.unique_constraint)
    .bind(physical("recordName"))
    .bind(physical("batchId"))
    .fetch_one(&mut *pg)
    .await
    .map_err(CatalogError::Query)?;
    if !unique {
        return Err("記録名とバッチ識別子だけの遅延不可の一意制約を指定してください".into());
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
