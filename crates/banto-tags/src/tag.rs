//! Tag: one collection point (recorder-requirements.md §2 "用語" - "収集点。
//! 名前 + PLC アドレス + データ型 + スケーリング + 単位 + 小数桁"). Every tag
//! belongs to exactly one [`crate::collection_group::CollectionGroup`],
//! which is what actually drives *when* it gets read from the PLC (§3.1).
//!
//! ## The `address` (R2b-2b)
//!
//! Without a driver registry ([`TagService::new`]) the format of a `plc` tag's
//! address is deliberately left to I2 (`banto-plc`): this layer only checks it
//! is non-empty and saves the typed text. With one ([`TagService::with_registry`],
//! banto-hub) the save layer itself validates **every** tag's address - disabled
//! and `string` tags included - with the driver of the tag's connection and
//! stores the driver's `canonical` form (`40001` -> `400001`); see
//! [`normalize_tag_address`] (the single pure function the save path and the parse
//! API share) and docs/hub/driver/banto-hub-driver-address-design.md §3. A protocol change
//! or a group move to another driver re-parses the affected tags in the same
//! transaction (`reparse_tags`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use banto_core::{BantoError, FieldError, ListParams, ListResult};
use banto_driver_api::{DriverAddress, DriverRegistry};
use banto_storage::ColumnMap;
use serde::{Deserialize, Serialize};
use sqlx::{QueryBuilder, Sqlite, SqliteConnection, SqlitePool};

use crate::plc_connection::{
    CALC_CONNECTION_NAME, HUB_PROTOCOL, MEM_CONNECTION_NAME, MODBUS_PROTOCOL, POSTGRES_PROTOCOL,
    PUSH_PROTOCOL, VIRTUAL_PROTOCOL,
};
use crate::push::validate_push_key;
use crate::scaling::Scaling;
use crate::support::{map_write_error, max_length_message, range_message, required_message};

/// Data types accepted in `tags.data_type` (recorder-requirements.md §3.1:
/// "データ型（ビット/16bit/32bit 符号有無/実数）", plus S1's `"string"` for
/// MELSEC string devices - the relay-wright plan's 文字列タグ) - mirrors the
/// SQL `CHECK` in `migrations/0005_tags_allow_string.sql` (originally
/// `0003_tags.sql`).
///
/// `"string"` is registry vocabulary only as far as the recorder pipeline is
/// concerned: `banto-collect` skips string tags entirely (its tstore schema is
/// frozen numeric-only), and `banto_plc::DataType::parse("string")` returns
/// `None` on purpose. The consumer is relay-wright's engine (S2), which reads
/// string tags through `banto_plc`'s batch API using [`Tag::string_length`].
///
/// **#325 (2026-09-08 オーナー決定)** widened this with the three 64-bit
/// types `"i64"`/`"u64"`/`"f64"` (mirrored by
/// `migrations/0016_tags_allow_64bit.sql`). Being in this list makes them
/// *well-formed* values for the column; **where** such a tag may be placed is
/// a second, narrower rule - see [`MODBUS_ONLY_DATA_TYPES`].
pub const ALLOWED_DATA_TYPES: &[&str] = &[
    "bit", "i16", "u16", "i32", "u32", "f32", "i64", "u64", "f64", "string",
];

/// The numeric/bit subset of [`ALLOWED_DATA_TYPES`] - i.e. everything except
/// `"string"`. For consumers whose own vocabulary is numeric-only:
/// `banto-expr`'s type checker treats exactly these as numeric tag
/// references, and any similar consumer that borrowed the tag vocabulary
/// minus strings. `allowed_is_numeric_plus_string` below pins the
/// relationship so the two lists cannot drift apart silently.
///
/// Note this list widened with #325's 64-bit types too - it is "not a
/// string", nothing more. A consumer whose own SQL `CHECK` must stay frozen
/// (relay-wright's `write_targets`) filters this further at its own call
/// site rather than leaning on this constant; see
/// [`MODBUS_ONLY_DATA_TYPES`].
pub const NUMERIC_DATA_TYPES: &[&str] = &[
    "bit", "i16", "u16", "i32", "u32", "f32", "i64", "u64", "f64",
];

/// The 64-bit types supported by [`crate::plc_connection::MODBUS_PROTOCOL`]
/// (#325, **2026-09-08 オーナー決定**).
///
/// Two halves of that decision, both deliberate:
///
/// 1. **Modbus register support.** 64-bit values occupy four consecutive registers
///    (`banto_plc::DataType::register_span() == 4`), which the Modbus
///    decoder handles like any other multi-register type; SLMP, the
///    `"virtual"` `calc`/`mem` connections do not support these types,
///    so a 64-bit tag under any of them is rejected at
///    registration rather than silently never decoding. Enforced by
///    [`validate_tag_placement`] (which can join a tag's group back to its
///    connection), not by the SQL `CHECK` - exactly the same split, and for
///    exactly the same reason, as the `calc`/`mem`/`postgres` `tag_kind`
///    placement rules.
/// 2. **Precision loss is accepted.** Every tag value in this system travels
///    as `f64` (`banto_plc::TagValue::F64`), so an `i64`/`u64` beyond 2^53
///    loses low-order bits. The owner accepted this rather than widening the
///    whole value pipeline to a 64-bit integer variant.
///
/// PostgreSQL DB Source tags support `f64` (#1011). Hub and push tags
/// have their own placement rules.
///
/// **Registry-less services only** ([`TagService::new`], ChronoGazer until
/// R2b-7). With a registry (the Hub) the connection's driver decides through
/// `supported_kinds` instead (R2b-6b, docs/hub/driver/banto-hub-driver-ui-design.md §3.4) -
/// the same verdict for Modbus / SLMP, without the protocol name.
pub const MODBUS_ONLY_DATA_TYPES: &[&str] = &["i64", "u64", "f64"];

/// The one data type with a mandatory companion column (`string_length`) and
/// no scaling story. Kept as a named constant so the validation
/// below and any consumer reads as prose.
pub const STRING_DATA_TYPE: &str = "string";

/// `tags.string_encoding` vocabulary (T20 ①a, docs/hub/banto-hub-t20-design.md
/// §3.1, 2026-09-04 オーナー決定「文字コードは既定 UTF-8、タグ単位で
/// Shift-JIS も選択可」) - mirrors the SQL `CHECK` in
/// `migrations/0013_tags_add_string_encoding.sql`. Meaningful only for
/// `data_type == "string"` tags; every other tag simply carries the column's
/// default (`"utf8"`) unused, the same "default-only, never validated
/// against data_type" treatment as `decimals` on a bit tag.
pub const ALLOWED_STRING_ENCODINGS: &[&str] = &["utf8", "shift_jis"];

fn default_string_encoding() -> String {
    "utf8".to_string()
}

const MAX_NAME_LEN: usize = 100;
pub const MAX_COMMENT_LEN: usize = 500;
const MIN_DECIMALS: i64 = 0;
const MAX_DECIMALS: i64 = 6;
/// `string_length` bounds, in 16-bit words (2 SJIS bytes per word, so 128
/// words = 256 bytes). Mirrors the SQL `CHECK` in
/// `migrations/0005_tags_allow_string.sql`. The upper bound also stays well
/// inside `banto-plc`'s single-bulk-read word cap (480), so a registry-legal
/// string always fits one wire read.
const MIN_STRING_LENGTH: i64 = 1;
const MAX_STRING_LENGTH: i64 = 128;

/// The driver API's [`TagKind`](banto_driver_api::TagKind) of a tag, from its
/// `data_type` column (and, for `"string"`, `string_length` and
/// `string_encoding`) - the `kind` a driver's `parse_address` takes
/// (docs/hub/driver/banto-hub-driver-address-design.md §3.2). A pure function over the
/// raw fields so the save path (`TagInput`) and the read path (`Tag`) share
/// it: `tag_kind(&t.data_type, t.string_length, &t.string_encoding)`.
///
/// `None` when no valid kind can be built: an unknown `data_type`, or a
/// `"string"` whose length is missing / outside `1..=128` or whose encoding
/// is outside [`ALLOWED_STRING_ENCODINGS`]. The caller keeps reporting those
/// as the existing `dataType` / `stringLength` / `stringEncoding` field
/// errors and does not parse the address (R2b-1 §4.2: "if (1) refuses, don't
/// run the rest"). For non-string types the string columns are ignored.
///
/// Called by [`normalize_tag_address`] (R2b-2b), so the save path and the
/// parse API (R2b-2d) build the same `kind` the driver is asked about.
pub fn tag_kind(
    data_type: &str,
    string_length: Option<i64>,
    string_encoding: &str,
) -> Option<banto_driver_api::TagKind> {
    use banto_driver_api::{DataType, StringEncoding, TagKind};
    if data_type == STRING_DATA_TYPE {
        let words = u16::try_from(string_length?)
            .ok()
            .filter(|w| (MIN_STRING_LENGTH..=MAX_STRING_LENGTH).contains(&i64::from(*w)))?;
        let encoding = match string_encoding {
            "utf8" => StringEncoding::Utf8,
            "shift_jis" => StringEncoding::ShiftJis,
            _ => return None,
        };
        return Some(TagKind::string(words, encoding));
    }
    DataType::parse(data_type).map(TagKind::numeric)
}

fn default_decimals() -> i64 {
    0
}

fn default_enabled() -> bool {
    true
}

fn default_tag_kind() -> String {
    PLC_TAG_KIND.to_string()
}

/// Full `tag_kind` vocabulary from design §4.2's table (`plc` / `computed` /
/// `internal`), widened by the DB Source slice S2 with `db`
/// (docs/hub/banto-hub-external-db-design.md §4.1) - mirrors the SQL `CHECK`
/// added in `migrations/0006_tags_writable_kind.sql` and widened by
/// `migrations/0015_db_source_query_sql_and_tag_kind.sql`. All four are
/// accepted by [`validate_tag_input`] (design §6 item 9's "computed/internal
/// の受理は T6 で解禁" has been in effect since T6-2) - see [`PLC_TAG_KIND`]/
/// [`COMPUTED_TAG_KIND`]/[`INTERNAL_TAG_KIND`]/[`DB_TAG_KIND`] for each
/// species' own rules.
pub const ALLOWED_TAG_KINDS: &[&str] = &["plc", "computed", "internal", "db"];

/// A collection-driven tag (design §4.2's table): value comes from the
/// collection task, `address` is required, `expression` must be absent.
/// Placement: any connection EXCEPT the reserved `calc`/`mem` virtual ones
/// (T6-2 - see [`validate_tag_kind_placement`]).
pub const PLC_TAG_KIND: &str = "plc";

/// A computed tag (design §4.2's table, T6-2): value comes from evaluating
/// `expression` (`banto_expr::compile`, wired at the hub layer -
/// `apps/banto-hub/core/src/computed.rs`), so `address` must be absent and
/// `expression` is required. Placement: the tag's group must live under the
/// reserved `"virtual"` connection named
/// [`crate::plc_connection::CALC_CONNECTION_NAME`] (`"calc"`) - enforced by
/// [`validate_tag_kind_placement`], not the SQL schema (see that function's
/// doc comment for why the check needs a connection join and therefore
/// cannot live in [`validate_tag_input`] alone).
pub const COMPUTED_TAG_KIND: &str = "computed";

/// An internal tag (design §4.2's table, T6-2): value comes from client
/// writes and is held entirely in the hub's tag space (never sent to a PLC).
/// `address` must be absent like `computed`, but `expression` must ALSO be
/// absent (an internal tag's value is not derived - it is written).
/// Placement: the tag's group must live under the reserved `"virtual"`
/// connection named [`crate::plc_connection::MEM_CONNECTION_NAME`] (`"mem"`)
/// - same enforcement point as [`COMPUTED_TAG_KIND`].
pub const INTERNAL_TAG_KIND: &str = "internal";

/// An external-database tag (外部 DB 連携 S2,
/// docs/hub/banto-hub-external-db-design.md §4.1・§4.4, 2026-09-06 オーナー決定
/// 「案A: 既存3階層の流用」): value comes from **one result column of its
/// group's SELECT** (`crate::collection_group::CollectionGroup::query_sql`),
/// polled by the hub's DB Source engine (`apps/banto-hub/core/src/db_source`)
/// and written into the same `ServerTagStore` `computed`/`internal` tags use.
///
/// - `address` is the **result column name**, not a PLC address: it must
///   match `^[A-Za-z_][A-Za-z0-9_]*$` and be at most
///   [`MAX_DB_COLUMN_NAME_LEN`] characters (PostgreSQL's identifier limit),
///   and it is compared to the query's column names **case-sensitively**
///   (§4.1「大文字小文字は DB 側の規則に委ねずそのまま比較」).
/// - `expression` must be absent (like `plc`/`internal` - the value is read,
///   not derived).
/// - `data_type` may not be [`STRING_DATA_TYPE`]: v1 carries numeric/bool/
///   timestamp columns only, because `ServerTagStore` holds `Option<f64>`
///   (§4.4・§6-5). Text columns are a second-stage decision.
/// - `writable` is **normalized to `false`** rather than rejected (§6-10
///   「v1 は読み取り専用」) - see [`validate_tag_input`]'s DB branch for why
///   normalizing beats erroring here.
///
/// Placement: the tag's group must live under a connection whose `protocol`
/// is [`crate::plc_connection::POSTGRES_PROTOCOL`] - enforced by
/// [`validate_tag_kind_placement`], the same cross-table step that keeps
/// `computed`/`internal` under `calc`/`mem`.
pub const DB_TAG_KIND: &str = "db";

/// PostgreSQL's identifier length limit (`NAMEDATALEN - 1` = 63), used as the
/// cap on a [`DB_TAG_KIND`] tag's `address` (= result column name). A longer
/// name cannot come back from PostgreSQL at all - the server truncates its
/// own identifiers at this length - so accepting one would only ever produce
/// a tag that can never match a column.
pub const MAX_DB_COLUMN_NAME_LEN: usize = 63;

/// Upper bound on a hub tag's `address` (#383 段階3 P2): a banto-hub external
/// name is `接続名.グループ名.タグ名`, and each of the three names is capped at
/// 100 characters by this crate's own validation (`plc_connections.name`,
/// `collection_groups.name`, `tags.name` - the Hub stores its registry in the
/// same tables), so no real external name is longer than `3 * 100 + 2`.
pub const MAX_HUB_EXTERNAL_NAME_LEN: usize = 3 * MAX_NAME_LEN + 2;

/// #383 段階3 P2 (2026-10-10 オーナー決定 H1、`crate::plc_connection` の
/// "`\"hub\"`" 節): the shape a tag's `address` must have when its group sits
/// under a [`crate::plc_connection::HUB_PROTOCOL`] connection - there it is
/// not a PLC device address but **the Hub tag's external name** (identity by
/// name, scada-design.md §9.6). `address` is expected already trimmed (as
/// [`validate_tag_input`] stores it). `Err` carries the field message.
///
/// The rule is "could this be a banto-hub external name that a client can
/// actually subscribe to", and no more - banto-hub's own names are free text
/// (trimmed, non-empty, at most 100 characters each), so this does not invent
/// a stricter grammar than the Hub's:
///
/// - non-empty, at most [`MAX_HUB_EXTERNAL_NAME_LEN`] characters;
/// - at least two `.` - every external name the Hub publishes is
///   `{connection}.{group}.{tag}` (`apps/banto-hub/core/src/hub.rs`'s catalog
///   builder, the DB Source's likewise; `calc`/`mem` are connections too), so
///   an address with fewer dots cannot name any Hub tag (and catches a PLC
///   device address such as `D100` pasted by mistake);
/// - no `,` - `banto-tagclient` refuses a comma in a name it is asked to read
///   or subscribe (`RestClient::fetch_values`' single `tags=` query makes it
///   ambiguous), so such a tag could never be collected;
/// - no control characters - none can come from a trimmed Hub name typed
///   into a form, and one here would only ever be a copy/paste accident.
pub fn validate_hub_tag_address(address: &str) -> Result<(), String> {
    if address.is_empty() {
        return Err(required_message());
    }
    if address.chars().count() > MAX_HUB_EXTERNAL_NAME_LEN {
        return Err(max_length_message(MAX_HUB_EXTERNAL_NAME_LEN));
    }
    if address.contains(',') || address.chars().any(char::is_control) {
        return Err("Hub のタグ名（外部名）にカンマや制御文字は使えません".to_string());
    }
    if address.matches('.').count() < 2 {
        return Err(
            "Hub 経由のタグのアドレスは Hub のタグ名（外部名「接続名.グループ名.タグ名」）で\
             指定してください"
                .to_string(),
        );
    }
    Ok(())
}

/// A row of the `tags` table, wire-shaped (camelCase) for a future settings
/// grid (recorder-requirements.md §6 "タグ設定" screen).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Tag {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub comment: String,
    pub collection_group_id: i64,
    pub address: String,
    pub data_type: String,
    /// Number of consecutive 16-bit word devices a `"string"` tag occupies
    /// (SJIS capacity = 2 bytes per word). `Some(1..=128)` exactly when
    /// `data_type == "string"`, `None` otherwise - enforced by
    /// [`validate_tag_input`], same all-or-nothing style as scaling.
    pub string_length: Option<i64>,
    /// T20 ①a (docs/hub/banto-hub-t20-design.md §3.1): character encoding used to
    /// render this tag's value onto the wire when writing a `"string"` tag
    /// (`banto_plc_write::StringEncoding` at the write path -
    /// `apps/banto-hub/core/src/write_path.rs`). One of
    /// [`ALLOWED_STRING_ENCODINGS`], defaulting to `"utf8"`
    /// (`migrations/0013_tags_add_string_encoding.sql`). Carried on every tag
    /// row (not just string ones) the same way `decimals` is - unused by a
    /// non-string tag, never validated against `data_type` beyond the CHECK's
    /// own vocabulary.
    pub string_encoding: String,
    pub raw_lo: Option<f64>,
    pub raw_hi: Option<f64>,
    pub eng_lo: Option<f64>,
    pub eng_hi: Option<f64>,
    pub unit: Option<String>,
    pub decimals: i64,
    pub enabled: bool,
    /// Per-tag write opt-in (design §6 item 1: "per-tag opt-in"). Whether a
    /// `writable` tag can actually be *targeted* by a write (e.g. "is this
    /// tag's connection an SLMP connection under broker management") is not
    /// checked here - see this struct's module-level validation doc comment
    /// on [`validate_tag_input`] for why that question belongs to the write
    /// stack (T2-4), not the registry.
    pub writable: bool,
    /// One of [`ALLOWED_TAG_KINDS`] (design §4.2). T2's service layer only
    /// ever persists `"plc"` (see [`PLC_TAG_KIND`]) - the column carries the
    /// full T6 vocabulary already so no further migration is needed when
    /// `computed`/`internal` are unlocked.
    pub tag_kind: String,
    /// Computed-tag formula source (design §4.2, T6). Always `None` for a
    /// `tag_kind = "plc"` row - [`validate_tag_input`] enforces that a `plc`
    /// tag never carries an expression, since an address-driven tag's value
    /// is never derived from one.
    pub expression: Option<String>,
    /// Internal-tag "restore last value on restart" flag (design §4.2, T6).
    /// Accepted and persisted from T2 onward but not yet interpreted by any
    /// consumer - `tag_kind` staying `"plc"`-only until T6 means no row can
    /// reach the internal-tag code path that would read it.
    pub retain: bool,
    /// T18-1 (docs/hub/banto-hub-desktop-plan.md §9.4 TAG-UX-C 4点目「revision /
    /// ETag で後勝ち上書きを防ぐ」): 楽観的ロック用の行バージョン。
    /// `migrations/0009_tags_revision.sql` により新規行は `1` から始まり、
    /// [`TagService::update`]/[`TagService::update_tx`] が成功する度に必ず
    /// +1 される（`expected_revision` を指定しない呼び出しも例外ではない -
    /// 「チェックしない」と「増やさない」は別の話）。呼び出し側は編集画面を
    /// 開いた時点で取得したこの値を [`TagInput::expected_revision`] として
    /// 送り返すことで、他セッションが先に更新した行を黙って上書きしない
    /// ようにできる（差分表示 UI は本 PR のスコープ外 -
    /// [`TagUpdateError::RevisionConflict`] 参照）。
    pub revision: i64,
}

impl Tag {
    /// Convenience accessor for the collection scaling, if any (spec: "全
    /// NULL=スケーリングなし" - a persisted `Tag` row is always in that
    /// all-or-nothing state since [`TagService::create`]/[`TagService::update`]
    /// only ever write rows that already passed [`Scaling::from_parts`]).
    /// Callers doing per-sample scaling (I3's collection engine) build a
    /// [`Scaling`] once per tag via this method rather than re-validating
    /// the four columns on every reading.
    pub fn scaling(&self) -> Option<Scaling> {
        match (self.raw_lo, self.raw_hi, self.eng_lo, self.eng_hi) {
            (Some(raw_lo), Some(raw_hi), Some(eng_lo), Some(eng_hi)) => Some(Scaling {
                raw_lo,
                raw_hi,
                eng_lo,
                eng_hi,
            }),
            _ => None,
        }
    }
}

/// Per-group tag count (T18-5a 第2段, docs/hub/banto-hub-t18-design.md §4 決定6:
/// 薄い部品の先行配線). Lets the admin UI show "N tags" next to each
/// collection group without pulling every tag row. `collection_group_id`
/// carries no join to the group's name - the caller already has the group
/// list and zips these counts onto it by id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct GroupTagCount {
    pub collection_group_id: i64,
    pub tag_count: i64,
}

/// Create/update payload.
#[derive(Debug, Clone, Deserialize)]
pub struct TagInput {
    pub name: String,
    /// None keeps the stored comment on update; Some("") explicitly clears it.
    #[serde(default)]
    pub comment: Option<String>,
    pub collection_group_id: i64,
    pub address: String,
    pub data_type: String,
    #[serde(default)]
    pub string_length: Option<i64>,
    /// `#[serde(default = "default_string_encoding")]` (= `"utf8"`): an
    /// existing API client's payload (written before this field existed)
    /// still deserializes and creates a UTF-8-encoded tag - the new hub
    /// default (T20 ①a, 2026-09-04 オーナー決定), same "old payload still
    /// works" treatment as `writable`/`tag_kind` below.
    #[serde(default = "default_string_encoding")]
    pub string_encoding: String,
    #[serde(default)]
    pub raw_lo: Option<f64>,
    #[serde(default)]
    pub raw_hi: Option<f64>,
    #[serde(default)]
    pub eng_lo: Option<f64>,
    #[serde(default)]
    pub eng_hi: Option<f64>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default = "default_decimals")]
    pub decimals: i64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// `#[serde(default)]` (= `false`): an existing API client's payload
    /// (written before this field existed) still deserializes and creates a
    /// non-writable tag, exactly the pre-T2 behaviour (design §10-2:
    /// "既存の API クライアントのペイロードは無変更で通る").
    #[serde(default)]
    pub writable: bool,
    /// `#[serde(default = "default_tag_kind")]` (= `"plc"`) for the same
    /// reason as `writable` above - an existing payload with no `tagKind`
    /// field still creates the same `plc` tag it always did.
    #[serde(default = "default_tag_kind")]
    pub tag_kind: String,
    #[serde(default)]
    pub expression: Option<String>,
    #[serde(default)]
    pub retain: bool,
    /// T18-1 (docs/hub/banto-hub-desktop-plan.md §9.4 TAG-UX-C 4点目): 更新時の
    /// 楽観ロック用。create では無視。`None` なら revision チェック無し
    /// （relay-wright 等の既存クライアント互換）だが revision は +1 する。
    #[serde(default)]
    pub expected_revision: Option<i64>,
}

/// Normalized, validated fields extracted from a [`TagInput`]: trimmed
/// strings and the whitespace-only-unit-becomes-`None` normalization, so
/// [`TagService::create`]/[`TagService::update`] bind exactly what
/// [`validate_tag_input`] already checked instead of re-deriving it.
struct ValidatedTag {
    name: String,
    address: String,
    unit: Option<String>,
    /// 外部 DB 連携 S2 (§6-10): the value actually persisted into
    /// `tags.writable` - identical to `TagInput::writable` for every tag
    /// kind except [`DB_TAG_KIND`], which is always normalized to `false`
    /// (see [`validate_tag_input`]'s DB branch). Every INSERT/UPDATE binds
    /// this field rather than the raw input so the normalization cannot be
    /// forgotten on one of the (single/tx/batch) write paths.
    writable: bool,
}

/// If `address` is unmistakably a Modbus reference number
/// (`banto_plc::address::Address::parse`'s notation, I2 §3) in a read-only
/// area, names that area for the 2026-09-01 owner-decision-A check in
/// [`validate_tag_input`] above. `None` otherwise - either the address is not
/// in Modbus reference-number notation at all, or it is (`0xxxx`/`4xxxx`,
/// Coil/HoldingRegister - both writable areas).
///
/// Deliberately **not** a call into `banto-plc::address::Address::parse`:
/// that would make I1 (this crate) depend on I2 for something I2's own
/// module doc says is deliberately I2's job, not I1's (see
/// `crates/banto-plc/src/address.rs`'s module doc - "`Tag::address` column is
/// free-text precisely because this crate, not I1, owns the format"), and
/// would drag banto-plc's tokio/slmp/encoding_rs dependency stack into the
/// registry crate for a two-branch prefix check. So this reproduces only the
/// "digit count + leading digit selects the area" fragment of that parser's
/// grammar - not the numeric-range check, not the bit-suffix semantics, not
/// error reporting. That narrow duplication is fine (unlike the frame-level
/// duplication H9 fixed): the full address is still validated by I2 whenever
/// it is actually used for I/O, so a wrong verdict here can only be a false
/// negative on a *malformed* address (e.g. digits out of the 1..=65536
/// range), which I2 will reject anyway before it is ever read or written -
/// it can never be a false positive that blocks a legitimately-writable
/// address, because every SLMP device mnemonic starts with a letter
/// (`crates/banto-plc/src/slmp/address.rs`'s device table), so a plain 5-6
/// digit string can never be a valid address under any *other* protocol this
/// system supports either. That is also why no connection/protocol lookup is
/// needed here (contrast [`validate_tag_kind_placement`] below, which does
/// need one): the read-only-ness this function detects is a property of the
/// address text alone, independent of which connection the tag ends up on.
///
/// **T19 S1-b0 (2026-09-02 オーナー判断):** the digit-prefix-selects-area
/// mapping just above stays this function's own narrow reproduction (for the
/// reasons above), but *which areas are writable* no longer is - that one
/// fact now lives exactly once, in the dependency-free
/// `banto_plc_address::AddressArea::is_writable()`, which both `banto-plc`
/// (via a re-export) and `banto-plc-write`'s Modbus write planner also read.
/// This function calls it instead of hardcoding a second `'1'`/`'3'` rejection
/// list, so a future area's writability only needs deciding once. The
/// returned message strings (`"discrete input（1xxxx）"` /
/// `"input register（3xxxx）"`) and this function's overall behavior are
/// unchanged by this refactor - see the tests below.
fn modbus_read_only_area(address: &str) -> Option<&'static str> {
    // Strip an optional T8 bit-in-word suffix (`"30001.5"`) the same way
    // `Address::parse` does - only the base reference number selects the
    // area, and a bit suffix on Coil/DiscreteInput is already rejected by I2
    // as invalid, not our concern here.
    let base = address.split_once('.').map_or(address, |(base, _)| base);
    let len = base.chars().count();
    if (len != 5 && len != 6) || !base.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // Narrow digit-prefix-to-area mapping (see this function's doc comment
    // for why it stays hand-written here); the writability verdict itself
    // comes from `banto_plc_address::AddressArea::is_writable()` just below,
    // not from which arm of this match we land in.
    let area = match base.chars().next() {
        Some('0') => banto_plc_address::AddressArea::Coil,
        Some('1') => banto_plc_address::AddressArea::DiscreteInput,
        Some('3') => banto_plc_address::AddressArea::InputRegister,
        Some('4') => banto_plc_address::AddressArea::HoldingRegister,
        _ => return None,
    };
    if area.is_writable() {
        return None;
    }
    match area {
        banto_plc_address::AddressArea::DiscreteInput => Some("discrete input（1xxxx）"),
        banto_plc_address::AddressArea::InputRegister => Some("input register（3xxxx）"),
        // Filtered out by the `is_writable()` check above.
        banto_plc_address::AddressArea::Coil | banto_plc_address::AddressArea::HoldingRegister => {
            unreachable!("writable areas already returned None above")
        }
    }
}

/// Which address rules a save runs (R2b-2b, docs/hub/driver/banto-hub-driver-address-design.md
/// §3): the registry-less services ([`TagService::new`]) keep the old rules -
/// the address is only checked for being non-empty and a `writable` tag on a
/// Modbus read-only reference number is refused by [`modbus_read_only_area`]'s
/// narrow copy of the grammar - while a service built with a registry
/// ([`TagService::with_registry`]) hands the whole address verdict (grammar,
/// canonical form, `writable_area`) to [`normalize_tag_address`] and so must
/// not apply that copy a second time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AddressRules {
    Legacy,
    Registry,
}

impl AddressRules {
    fn of(registry: Option<&Arc<DriverRegistry>>) -> Self {
        if registry.is_some() {
            Self::Registry
        } else {
            Self::Legacy
        }
    }
}

/// Validate a [`TagInput`], collecting every violation (mirrors
/// `items::validate_item_input`'s "report everything, not just the first"
/// convention in the banto template repo). On success, returns the trimmed
/// `name`/`address` and normalized `unit` for the caller to bind directly.
///
/// **`writable` gets no validation here beyond accepting the bool as-is -
/// with one exception (2026-09-01 オーナー決定 A, below).**
/// Design §6 item 1 makes `writable` a per-tag opt-in, and item 7 restricts
/// which *connections* can actually be targeted for a write ("writable に
/// できるのは SLMP 接続配下のタグのみ"). That second rule is deliberately NOT
/// enforced in this crate: `banto-tags` (I1) is the registry and knows a
/// tag's protocol only indirectly (via its `PlcConnection`'s `protocol`
/// column), but "is this protocol part of the write stack" is a question
/// about `banto-plc-write`/`banto-broker`'s capabilities, not about registry
/// integrity - a `writable` Modbus tag is a perfectly well-formed *row* (I1's
/// own invariants all hold), it is simply not usable for a write today. That
/// check belongs to the app layer that owns the write path (T2-4), which can
/// reject or warn on `writable` + non-SLMP without I1 having to know the
/// write stack's protocol coverage at all - keeping the two concerns (row
/// validity vs. write-path capability) from being entangled in one crate.
///
/// **The exception (2026-09-01 オーナー決定 A, docs/hub/tag-server-design.md §6):
/// a Modbus DiscreteInput/InputRegister address IS checked here**, and
/// `writable = true` on one is rejected at registration. This does not
/// contradict the reasoning above - it is a different kind of fact:
/// "does the write stack currently support this protocol" (the paragraph
/// above) is a *temporary* capability gap that `#131` closes, and stays the
/// app layer's (`write_path.rs`) call. Whether `1xxxx`/`3xxxx` is writable at
/// all is not a capability gap that any write stack will ever close - it is
/// a *permanent* property of the Modbus address space itself (DiscreteInput/
/// InputRegister are read-only by wire protocol, full stop), so it is
/// exactly the same kind of fact as "is this address non-empty" or "is this
/// number in range" - i.e. squarely "is this row well-formed", which this
/// function already owns. See [`modbus_read_only_area`] for why this check
/// needs no protocol/connection lookup (and so can live in this synchronous,
/// DB-free function) despite address *format* otherwise being I2's concern.
///
/// **Existing rows are not migrated.** A `writable` tag already sitting on a
/// `1xxxx`/`3xxxx` address predates this check and stays as-is; the write
/// path (T2-4) already rejects any Modbus tag's write attempt outright
/// (design §6 item 7 - Modbus has no write stack wired in yet), so a
/// pre-existing bad row causes no real write to happen today. Only new
/// create/update *inputs* are checked (see [`TagService::create`]/
/// [`TagService::update`]) - there is no backfill migration scrubbing
/// existing `tags` rows.
///
/// `rules` ([`AddressRules`]): with a registry the `writable`-on-read-only-area
/// check above is skipped - [`normalize_tag_address`] decides it from the
/// driver's `writable_area` instead.
fn validate_tag_input(input: &TagInput, rules: AddressRules) -> Result<ValidatedTag, BantoError> {
    let mut errors: Vec<FieldError> = Vec::new();

    let trimmed_name = input.name.trim();
    if trimmed_name.is_empty() {
        errors.push(FieldError {
            field: "name".to_string(),
            message: required_message(),
        });
    } else if trimmed_name.chars().count() > MAX_NAME_LEN {
        errors.push(FieldError {
            field: "name".to_string(),
            message: max_length_message(MAX_NAME_LEN),
        });
    }

    if let Some(comment) = &input.comment {
        if comment.chars().count() > MAX_COMMENT_LEN {
            errors.push(FieldError {
                field: "comment".to_string(),
                message: max_length_message(MAX_COMMENT_LEN),
            });
        }
    }

    // Address format is protocol-dependent. Without a registry (the legacy
    // service) it is deliberately left to I2 - only non-empty is enforced here
    // (see this module's doc comment and migrations/0003_tags.sql). With a
    // registry, [`normalize_tag_address`] (run right after this function by the
    // save path) parses it with the connection's driver and stores the
    // canonical form. This applies to `plc` tags only (T6-2):
    // `computed`/`internal` tags have no PLC address at all (design §4.2's
    // table - "address なし") and must instead leave it blank, checked in the
    // `tag_kind`-specific block below.
    let trimmed_address = input.address.trim();
    if input.tag_kind == PLC_TAG_KIND && trimmed_address.is_empty() {
        errors.push(FieldError {
            field: "address".to_string(),
            message: required_message(),
        });
    }

    if !ALLOWED_DATA_TYPES.contains(&input.data_type.as_str()) {
        errors.push(FieldError {
            field: "dataType".to_string(),
            message: format!(
                "対応データ型は {} のいずれかです",
                ALLOWED_DATA_TYPES.join(", ")
            ),
        });
    }

    // `tag_kind` itself (design §4.2's table). All three species are accepted
    // as of T6-2 (design §6 item 9's staging is now lifted) - an outright
    // unknown value still gets the generic "must be one of" message.
    if !ALLOWED_TAG_KINDS.contains(&input.tag_kind.as_str()) {
        errors.push(FieldError {
            field: "tagKind".to_string(),
            message: format!("tagKind は {} のいずれかです", ALLOWED_TAG_KINDS.join(", ")),
        });
    }

    // design §4.2's table, per species (checked regardless of whether
    // `tag_kind` itself just failed above, so a bad payload sees every
    // problem in one response):
    // - `plc`: `address` required (checked above), `expression` forbidden -
    //   its value always comes from the collection task, never a formula.
    // - `computed`: `address` forbidden (there is no PLC address - the
    //   external name's `calc` prefix is a virtual connection, not a real
    //   one), `expression` required - its value always comes from evaluating
    //   the formula (banto-expr, wired at the hub layer, T6-2).
    // - `internal`: `address` forbidden (same reasoning as `computed` - the
    //   `mem` prefix is virtual too), `expression` ALSO forbidden - unlike
    //   `computed`, an internal tag's value is written by a client, not
    //   derived from a formula.
    match input.tag_kind.as_str() {
        PLC_TAG_KIND => {
            if input.expression.is_some() {
                errors.push(FieldError {
                    field: "expression".to_string(),
                    message: "plc タグには expression を設定できません".to_string(),
                });
            }
            // 2026-09-01 オーナー決定A (docs/hub/tag-server-design.md §6): Modbus
            // の DiscreteInput(1xxxx)/InputRegister(3xxxx) は仕様上ずっと
            // 読み取り専用 - どんな書き込みスタックを実装しても書けないので、
            // writable との組み合わせを登録時に拒否する。エラーは
            // `writable` 側に付ける（`computed` タグの場合と同じ流儀 - 問題は
            // address ではなく、その address に対して writable を立てたこと）。
            // Legacy rules only: with a registry the driver's `writable_area`
            // decides ([`normalize_tag_address`]).
            if input.writable && rules == AddressRules::Legacy {
                if let Some(area) = modbus_read_only_area(trimmed_address) {
                    errors.push(FieldError {
                        field: "writable".to_string(),
                        message: format!(
                            "{area} は Modbus 仕様上の読み取り専用領域のため \
                             writable にできません"
                        ),
                    });
                }
            }
        }
        COMPUTED_TAG_KIND => {
            if !trimmed_address.is_empty() {
                errors.push(forbidden_address_error(COMPUTED_TAG_KIND));
            }
            match input.expression.as_deref().map(str::trim) {
                None | Some("") => errors.push(FieldError {
                    field: "expression".to_string(),
                    message: required_message(),
                }),
                Some(_) => {}
            }
            if input.data_type == STRING_DATA_TYPE {
                errors.push(FieldError {
                    field: "dataType".to_string(),
                    message: "string 型は computed タグに設定できません".to_string(),
                });
            }
            // design §4.2's table: a computed tag's value is always decided
            // by its expression, never accepted from a client write - forcing
            // `writable == false` here (rather than special-casing tag_kind
            // in the write path) is what makes the write path's existing
            // gate 2 (`writable == false` -> 403) already the "computed タグ
            // への書き込みは常に403" rule from the T6-2 implementation
            // instructions, with no extra branch needed there.
            if input.writable {
                errors.push(FieldError {
                    field: "writable".to_string(),
                    message: "computed タグは writable にできません（値は式が決まります）"
                        .to_string(),
                });
            }
        }
        INTERNAL_TAG_KIND => {
            if !trimmed_address.is_empty() {
                errors.push(forbidden_address_error(INTERNAL_TAG_KIND));
            }
            if input.expression.is_some() {
                errors.push(FieldError {
                    field: "expression".to_string(),
                    message: "internal タグには expression を設定できません".to_string(),
                });
            }
            if input.data_type == STRING_DATA_TYPE {
                errors.push(FieldError {
                    field: "dataType".to_string(),
                    message: "string 型は internal タグに設定できません".to_string(),
                });
            }
        }
        DB_TAG_KIND => {
            // 外部 DB 連携 S2 (docs/hub/banto-hub-external-db-design.md §4.1・
            // §4.4): `address` はここでは PLC アドレスではなく**結果列名**。
            // 識別子として検証し（PostgreSQL の bare identifier 文法 +
            // 63 文字上限）、大文字小文字はそのまま保存する - DB Source
            // エンジンは `describe` が返した列名とこの文字列を**そのまま**
            // 比較する（[`DB_TAG_KIND`] の doc comment 参照）。
            errors.extend(db_column_address_error(trimmed_address));
            if input.expression.is_some() {
                errors.push(FieldError {
                    field: "expression".to_string(),
                    message: "db タグには expression を設定できません".to_string(),
                });
            }
            // §4.4・§6-5「v1 は数値・bool・timestamp のみ」: `ServerTagStore`
            // が `Option<f64>` である以上、文字列列を現在値として載せる先が
            // 無い。第2段で (a) ストアの値型拡張 / (b) read-on-demand の
            // どちらを採るかが決まるまで、登録時点で拒否する。
            if input.data_type == STRING_DATA_TYPE {
                errors.push(FieldError {
                    field: "dataType".to_string(),
                    message: "string 型は db タグに設定できません（v1 は数値・bool・\
                              timestamp のみ）"
                        .to_string(),
                });
            }
            // §6-10「v1 は読み取り専用」: `computed` は `writable` を**エラー**
            // にするが、`db` は**黙って false へ正規化する**。両者の差は
            // `plc_connection.rs` の `"virtual"` (simulation を拒否) と
            // `"postgres"` (unit_id/word_order/simulation を正規化) の差と
            // 同じ判断: `computed` の writable は「式が値を決める」という
            // 意味論と正面から矛盾する設定ミスだが、`db` の writable は
            // 汎用 UI / MCP クライアントがグループの `default_writable`
            // （既定 ON）をそのまま送ってくるだけの副産物であり、DB 種別を
            // 知らないクライアントに postgres 専用の分岐を強いてまで
            // エラーにする価値が無い。正規化した値は
            // [`ValidatedTag::writable`] 経由で INSERT/UPDATE に渡る。
        }
        // Unknown tag_kind: already reported above; no species-specific rule
        // applies.
        _ => {}
    }

    if !(MIN_DECIMALS..=MAX_DECIMALS).contains(&input.decimals) {
        errors.push(FieldError {
            field: "decimals".to_string(),
            message: range_message(MIN_DECIMALS, MAX_DECIMALS),
        });
    }

    // S1 string tags: `string_length` is mandatory (1..=128 words) for
    // data_type "string" and forbidden otherwise, and a string tag has no
    // scaling story at all - a raw/eng mapping over SJIS text is
    // meaningless, so setting one is a field error rather than silently
    // ignored. The ordinary scaling validation below is skipped for string
    // tags so a violation surfaces as the one intended message, not twice.
    // (#533: H/HH/L/LL thresholds are no longer part of a tag at all - they
    // are the consumer's setting, e.g. ChronoGazer's `recorder_tag_settings`.)
    // T20 ①a: `string_encoding` vocabulary check applies to every tag (the
    // column carries a default regardless of `data_type`, same as
    // `decimals`) - unlike `string_length`, an out-of-vocabulary value is
    // rejected even on a non-string tag, since the field is always present
    // with a real value (never `None`) and a typo should not silently sit
    // unused on a numeric tag.
    if !ALLOWED_STRING_ENCODINGS.contains(&input.string_encoding.as_str()) {
        errors.push(FieldError {
            field: "stringEncoding".to_string(),
            message: format!(
                "対応エンコーディングは {} のいずれかです",
                ALLOWED_STRING_ENCODINGS.join(", ")
            ),
        });
    }

    let is_string = input.data_type == STRING_DATA_TYPE;
    if is_string {
        match input.string_length {
            None => errors.push(FieldError {
                field: "stringLength".to_string(),
                message: required_message(),
            }),
            Some(len) if !(MIN_STRING_LENGTH..=MAX_STRING_LENGTH).contains(&len) => {
                errors.push(FieldError {
                    field: "stringLength".to_string(),
                    message: range_message(MIN_STRING_LENGTH, MAX_STRING_LENGTH),
                })
            }
            Some(_) => {}
        }

        if input.raw_lo.is_some()
            || input.raw_hi.is_some()
            || input.eng_lo.is_some()
            || input.eng_hi.is_some()
        {
            errors.push(FieldError {
                field: "scaling".to_string(),
                message: "string 型ではスケーリングを設定できません".to_string(),
            });
        }
    } else if input.string_length.is_some() {
        errors.push(FieldError {
            field: "stringLength".to_string(),
            message: "string 型でのみ設定できます".to_string(),
        });
    }

    if !is_string {
        if let Err(BantoError::Validation { field_errors }) = Scaling::from_parts(
            input.raw_lo,
            input.raw_hi,
            input.eng_lo,
            input.eng_hi,
            "scaling",
        ) {
            errors.extend(field_errors);
        }
    }

    if !errors.is_empty() {
        return Err(BantoError::Validation {
            field_errors: errors,
        });
    }

    // A whitespace-only unit is treated the same as an absent one - it is a
    // free-text display field (recorder-requirements.md §2), not something
    // worth a hard validation error over.
    let unit = input
        .unit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    Ok(ValidatedTag {
        name: trimmed_name.to_string(),
        address: trimmed_address.to_string(),
        unit,
        // 外部 DB 連携 S2 (§6-10「v1 は読み取り専用」): the one normalization
        // this function performs on a boolean - see the `DB_TAG_KIND` arm
        // above for why `db` normalizes where `computed` errors.
        writable: input.writable && input.tag_kind != DB_TAG_KIND,
    })
}

/// The `address` error of a `computed` / `internal` tag that carries one
/// (they have no PLC address - design §4.2's table). Shared by
/// [`validate_tag_input`] and [`normalize_tag_address`] so the message lives
/// once.
fn forbidden_address_error(tag_kind: &str) -> FieldError {
    FieldError {
        field: "address".to_string(),
        message: format!("{tag_kind} タグには address を設定できません"),
    }
}

/// The `address` error of a `db` tag whose (trimmed) address is not a valid
/// result column name, `None` when it is. Shared by [`validate_tag_input`] and
/// [`normalize_tag_address`].
fn db_column_address_error(trimmed_address: &str) -> Option<FieldError> {
    let message = if trimmed_address.is_empty() {
        required_message()
    } else if trimmed_address.chars().count() > MAX_DB_COLUMN_NAME_LEN {
        max_length_message(MAX_DB_COLUMN_NAME_LEN)
    } else if !is_db_column_identifier(trimmed_address) {
        "db タグの address は結果列名（英字またはアンダースコアで始まる \
         英数字/アンダースコア）で指定してください"
            .to_string()
    } else {
        return None;
    };
    Some(FieldError {
        field: "address".to_string(),
        message,
    })
}

/// A bare PostgreSQL column identifier: an ASCII letter or `_` followed by
/// ASCII letters/digits/`_` (外部 DB 連携 S2, §4.1). Deliberately narrower
/// than PostgreSQL's own quoted-identifier grammar - a `db` tag's `address`
/// is matched against the column names a query actually returns, and every
/// name the engine's generated wrapper can quote and select safely fits this
/// shape. Rejecting the rest at registration keeps the wrapper SQL builder
/// (`apps/banto-hub/core/src/db_source/convert.rs`) free of quoting corner
/// cases.
pub(crate) fn is_db_column_identifier(address: &str) -> bool {
    let mut chars = address.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The one `SELECT` behind both [`validate_tag_kind_placement`] and
/// [`validate_tag_kind_placement_tx`]: a tag's collection group joined back
/// to the connection it collects from. Kept as a constant so the pool-taking
/// and transaction-taking twins cannot query different things.
/// 1 つの収集グループに載せられる（banto-tstore の表の列になる）タグの上限（#1303）。
///
/// banto-tstore の `MAX_TAGS_PER_GROUP` と同じ値（`ptime` の 1 列と SQLite の列数の上限
/// 2000 から来る 1999）。banto-tags は banto-tstore に依存しないので値を写しており、
/// banto-collect の試験が一致を確かめる。オーナー決定（2026-11-22）: 表を分けて上限を
/// 外さず、登録の時点で断る。
pub const MAX_COLLECTED_TAGS_PER_GROUP: usize = 1999;

/// 収集（`banto_collect::build_config`）が tstore の列にするタグか。有効で、文字列でない
/// もの（無効・文字列は列にならない）。置き場の接続が `virtual`（calc/mem）・`postgres`
/// のグループは別に除く（[`group_capacity_errors_tx`]）。アドレス不正などで収集側が
/// 除くタグも、ここでは多めに数える（安全側）。
fn counts_toward_group_capacity(input: &TagInput) -> bool {
    input.enabled && input.data_type != STRING_DATA_TYPE
}

/// #1303: これからの書き込み（作成・更新の組）で、収集グループの列の数が `max` を超える
/// 行を探す。`rows` は `(移し先のグループ ID, 列になるか, 更新なら自分の ID)`。戻りは行ごと
/// （超える行だけ `Some`）。数え方は「今の DB の有効な文字列でないタグ（更新の対象の
/// 行は除く）＋ 新しい状態で列になる行」。呼び出し側の書き込みと同じトランザクションの
/// 接続で呼ぶこと（`BEGIN IMMEDIATE` の書き込みの錠の下なので、並行の要求との合計も
/// 数え間違えない）。
async fn group_capacity_errors_tx(
    connection: &mut SqliteConnection,
    rows: &[(i64, bool, Option<i64>)],
    max: usize,
) -> Result<Vec<Option<FieldError>>, BantoError> {
    let mut errors: Vec<Option<FieldError>> = vec![None; rows.len()];
    let own_ids: HashSet<i64> = rows.iter().filter_map(|(_, _, id)| *id).collect();
    let mut groups: Vec<i64> = rows
        .iter()
        .filter(|(_, counts, _)| *counts)
        .map(|(group, _, _)| *group)
        .collect();
    groups.sort_unstable();
    groups.dedup();
    for group_id in groups {
        let placement: Option<(String, String)> = sqlx::query_as(
            "SELECT cg.name, pc.protocol FROM collection_groups cg              JOIN plc_connections pc ON pc.id = cg.plc_connection_id WHERE cg.id = ?",
        )
        .bind(group_id)
        .fetch_optional(&mut *connection)
        .await
        .map_err(banto_storage::storage_error)?;
        let Some((group_name, protocol)) = placement else {
            continue;
        };
        if protocol == VIRTUAL_PROTOCOL || protocol == POSTGRES_PROTOCOL {
            continue;
        }
        let existing: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM tags WHERE collection_group_id = ? AND enabled = 1 AND data_type <> ?",
        )
        .bind(group_id)
        .bind(STRING_DATA_TYPE)
        .fetch_all(&mut *connection)
        .await
        .map_err(banto_storage::storage_error)?;
        let kept = existing.iter().filter(|id| !own_ids.contains(id)).count();
        let incoming = rows
            .iter()
            .filter(|(group, counts, _)| *counts && *group == group_id)
            .count();
        let total = kept + incoming;
        if total > max {
            let message = format!(
                "収集グループ「{group_name}」のタグは {max} 本までです（この操作で {total} 本になります）。別の収集グループに分けてください"
            );
            for (index, (group, counts, _)) in rows.iter().enumerate() {
                if *counts && *group == group_id {
                    errors[index] = Some(FieldError {
                        field: "collectionGroupId".to_string(),
                        message: message.clone(),
                    });
                }
            }
        }
    }
    Ok(errors)
}

/// 1 本の作成・更新の [`group_capacity_errors_tx`]。超えるなら検証の誤りにする。
async fn ensure_group_capacity_tx(
    connection: &mut SqliteConnection,
    input: &TagInput,
    own_id: Option<i64>,
    max: usize,
) -> Result<(), BantoError> {
    let rows = [(
        input.collection_group_id,
        counts_toward_group_capacity(input),
        own_id,
    )];
    let mut errors = group_capacity_errors_tx(connection, &rows, max).await?;
    match errors.remove(0) {
        Some(error) => Err(BantoError::Validation {
            field_errors: vec![error],
        }),
        None => Ok(()),
    }
}

const PLACEMENT_CONNECTION_SQL: &str =
    "SELECT pc.id, pc.name, pc.protocol FROM collection_groups cg \
     JOIN plc_connections pc ON pc.id = cg.plc_connection_id \
     WHERE cg.id = ?";

/// The `tag_kind` family of the placement rules (T6-2 / DB Source S2), reported
/// on `"tagKind"`: which species of tag may live under which connection. `None`
/// when `tag_kind` fits `protocol` (or is unknown, which [`validate_tag_input`]
/// reports). Shared by the legacy [`placement_verdict`] and the registry-mode
/// [`normalize_tag_address`] so the messages live once.
fn tag_kind_placement_error(conn_name: &str, protocol: &str, tag_kind: &str) -> Option<FieldError> {
    let is_virtual = protocol == VIRTUAL_PROTOCOL;
    let is_postgres = protocol == POSTGRES_PROTOCOL;
    let message = match tag_kind {
        PLC_TAG_KIND if is_virtual => {
            "plc タグは予約接続（calc/mem）配下に作成できません".to_string()
        }
        // 外部 DB 連携 S2 (docs/hub/banto-hub-external-db-design.md §4.1「配置
        // 制約」): `postgres` 接続は PLC 収集パイプラインに一切参加しない
        // (`banto_collect::build_config_from` が除外する) ので、その配下の
        // `plc` タグは永久に収集されない - `"virtual"` 配下の `plc` タグを
        // 拒否するのと全く同じ理由で登録時に拒否する。
        PLC_TAG_KIND if is_postgres => {
            "plc タグは DB 接続（postgres）配下に作成できません".to_string()
        }
        COMPUTED_TAG_KIND if !is_virtual || conn_name != CALC_CONNECTION_NAME => {
            format!("computed タグは予約接続 {CALC_CONNECTION_NAME} 配下にのみ作成できます")
        }
        INTERNAL_TAG_KIND if !is_virtual || conn_name != MEM_CONNECTION_NAME => {
            format!("internal タグは予約接続 {MEM_CONNECTION_NAME} 配下にのみ作成できます")
        }
        DB_TAG_KIND if !is_postgres => {
            format!("db タグは {POSTGRES_PROTOCOL} 接続配下にのみ作成できます")
        }
        // Unknown tag_kind is already rejected by validate_tag_input; no
        // placement rule to apply.
        _ => return None,
    };
    Some(FieldError {
        field: "tagKind".to_string(),
        message,
    })
}

/// Every placement rule, decided once against an already-fetched connection
/// row - the shared body of [`validate_tag_kind_placement`] and
/// [`validate_tag_kind_placement_tx`], which differ only in *how* they get
/// that row (a pool vs. a caller's transaction). Before #325 the rule set
/// was written out twice, once in each twin; it is written here exactly once
/// so a rule added to one can never be missing from the other.
///
/// Two families of rule live here:
///
/// - **`tag_kind` placement** (T6-2 / DB Source S2): which species of tag may
///   live under which connection - reported on `"tagKind"`.
/// - **`data_type` placement** (#325, 2026-09-08 オーナー決定): the 64-bit
///   types ([`MODBUS_ONLY_DATA_TYPES`]) under a [`MODBUS_PROTOCOL`] connection,
///   with `f64` also available to PostgreSQL DB Source tags (#1011).
///   Placement errors are reported on `"dataType"`.
///
/// Both are checked, and the `tag_kind` verdict is returned first when both
/// fail: a `computed` tag misplaced *and* typed `i64` is misplaced first and
/// foremost, and the caller's field-error list stays as short as the existing
/// twins' did.
///
/// A third family (#383 段階3 P2, 2026-10-10 オーナー決定 H1/H3/H5) applies
/// to a `plc` tag under a [`HUB_PROTOCOL`] connection - see [`hub_tag_errors`]:
/// `address` is the Hub tag's external name ([`validate_hub_tag_address`]),
/// `data_type` is numeric or `bit` (no `string`; the 64-bit types *are*
/// allowed - the Hub serves whatever its own connections carry, and the
/// value travels as `f64` exactly as it does from a direct Modbus read, the
/// precision trade-off [`MODBUS_ONLY_DATA_TYPES`] already accepts), and
/// `writable` must be `false` (no writes through the Hub). Every violation
/// of this family is reported together.
///
/// A fourth family (R2a-2a, docs/hub/banto-hub-ingest-design.md §3.3) applies to
/// a `plc` tag under a [`PUSH_PROTOCOL`] connection - see [`push_tag_errors`]:
/// the same shape as the hub family, with the sender's opaque key
/// ([`crate::push::validate_push_key`]) in place of the external name.
fn placement_verdict(conn_name: &str, protocol: &str, input: &TagInput) -> Result<(), BantoError> {
    let tag_kind = input.tag_kind.as_str();
    let data_type = input.data_type.as_str();
    let is_hub = protocol == HUB_PROTOCOL;
    let is_push = protocol == PUSH_PROTOCOL;

    let placement_error = |field: &str, message: String| -> Result<(), BantoError> {
        Err(BantoError::Validation {
            field_errors: vec![FieldError {
                field: field.to_string(),
                message,
            }],
        })
    };

    if let Some(error) = tag_kind_placement_error(conn_name, protocol, tag_kind) {
        return Err(BantoError::Validation {
            field_errors: vec![error],
        });
    }

    // #383 段階3 P2: Hub 経由のタグ（`hub` 接続配下の `plc` タグ）の規則。
    // 上の match を抜けた時点で `tag_kind` は `plc`（computed/internal/db は
    // `hub` 配下だと上で拒否済み）か未知の値（validate_tag_input が拒否済み）。
    if is_hub && tag_kind == PLC_TAG_KIND {
        let errors = hub_tag_errors(input);
        if !errors.is_empty() {
            return Err(BantoError::Validation {
                field_errors: errors,
            });
        }
        return Ok(());
    }

    // R2a-2a: `push` 接続配下の `plc` タグの規則（hub と同じ並び。64bit 型も可）。
    if is_push && tag_kind == PLC_TAG_KIND {
        let errors = push_tag_errors(input);
        if !errors.is_empty() {
            return Err(BantoError::Validation {
                field_errors: errors,
            });
        }
        return Ok(());
    }

    // #1011: レジストリなしでも PostgreSQL の db タグに f64 を許可する。
    let is_postgres_f64 =
        protocol == POSTGRES_PROTOCOL && tag_kind == DB_TAG_KIND && data_type == "f64";
    if MODBUS_ONLY_DATA_TYPES.contains(&data_type)
        && protocol != MODBUS_PROTOCOL
        && !is_postgres_f64
    {
        return placement_error(
            "dataType",
            "64bit 型（i64/u64/f64）は Modbus 接続配下で使用できます。PostgreSQL の db タグでは f64 を使用できます".to_string(),
        );
    }

    Ok(())
}

/// The hub-tag family of [`placement_verdict`] (#383 段階3 P2), every
/// violation at once: `address` must be an external name
/// ([`validate_hub_tag_address`]), `data_type` must not be `string` (H3: the
/// recorder pipeline is numeric-only - the Hub's own string tags are not
/// recordable), and `writable` must be `false` (H5: no writes through the
/// Hub). `writable` is **rejected** rather than normalized (contrast `db`
/// tags in [`validate_tag_input`]): the only registry editor that will create
/// hub tags is ChronoGazer, which always sends `writable: false`, so a `true`
/// here can only be a caller that believes it can write - and it cannot.
///
/// #383 段階3 P4 (2026-10-11 オーナー決定): **scaling is refused too**. The
/// Hub already publishes engineering values (its own tags carry their own
/// scaling), so a second linear conversion here would silently double-scale
/// every recorded sample. An identity mapping (`raw_lo == eng_lo` and
/// `raw_hi == eng_hi`) changes nothing and is let through; a partial set of
/// the four bounds is already reported by [`Scaling::from_parts`] in
/// [`validate_tag_input`], so this only looks at a complete set.
fn hub_tag_errors(input: &TagInput) -> Vec<FieldError> {
    let mut errors = Vec::new();
    if let Err(message) = validate_hub_tag_address(input.address.trim()) {
        errors.push(FieldError {
            field: "address".to_string(),
            message,
        });
    }
    if input.data_type == STRING_DATA_TYPE {
        errors.push(FieldError {
            field: "dataType".to_string(),
            message: "string 型は Hub 経由のタグに設定できません（数値・bit のみ）".to_string(),
        });
    }
    if input.writable {
        errors.push(FieldError {
            field: "writable".to_string(),
            message: "Hub 経由のタグは書き込み可にできません（Hub 経由の書き込みは行いません）"
                .to_string(),
        });
    }
    if hub_scaling_is_not_identity(input) {
        errors.push(FieldError {
            field: "scaling".to_string(),
            message: "Hub 経由のタグにはスケーリングを設定できません（Hub は工学値を送るため、                      ここで変換すると二重に換算されます）"
                .to_string(),
        });
    }
    errors
}

/// The push-tag family of [`placement_verdict`] (R2a-2a,
/// docs/hub/banto-hub-ingest-design.md §3.3), every violation at once - the
/// [`hub_tag_errors`] rules with the key grammar swapped in: `address` is the
/// sender's opaque key ([`crate::push::validate_push_key`]: 1..=256
/// characters after trimming, no control characters, case-sensitive), no
/// `string` (the recorder pipeline is numeric-only, §9.5-5), `writable`
/// refused (no write direction, §9.5-8 - refused rather than normalized, as
/// for hub tags), and no non-identity scaling (the sender sends engineering
/// values; `db_source` applies none either, so the bridge parity of §10.4
/// holds). The 64-bit types are allowed.
fn push_tag_errors(input: &TagInput) -> Vec<FieldError> {
    let mut errors = Vec::new();
    if let Err(message) = validate_push_key(&input.address) {
        errors.push(FieldError {
            field: "address".to_string(),
            message,
        });
    }
    errors.extend(push_tag_rest_errors(input));
    errors
}

/// [`push_tag_errors`] without the key itself: `string`, `writable` and
/// scaling. Registry mode ([`normalize_tag_address`]) takes the key verdict
/// from the `push` driver's `parse_address` (which wraps `validate_push_key`)
/// and adds these, so a bad key is reported once.
fn push_tag_rest_errors(input: &TagInput) -> Vec<FieldError> {
    let mut errors = Vec::new();
    if input.data_type == STRING_DATA_TYPE {
        errors.push(FieldError {
            field: "dataType".to_string(),
            message: "string 型は push 接続のタグに設定できません（数値・bit のみ）".to_string(),
        });
    }
    if input.writable {
        errors.push(FieldError {
            field: "writable".to_string(),
            message: "push 接続のタグは書き込み可にできません（値は送り手から受けるだけです）"
                .to_string(),
        });
    }
    if hub_scaling_is_not_identity(input) {
        errors.push(FieldError {
            field: "scaling".to_string(),
            message: "push 接続のタグにはスケーリングを設定できません（送り手は工学値を送ります）"
                .to_string(),
        });
    }
    errors
}

/// Whether a hub (or push) tag carries a real (non-identity) linear scaling - the
/// #383 段階3 P4 rule in [`hub_tag_errors`] (and [`push_tag_errors`]). Only a complete set of the four
/// bounds is judged (a partial set is [`Scaling::from_parts`]' error).
fn hub_scaling_is_not_identity(input: &TagInput) -> bool {
    match (input.raw_lo, input.raw_hi, input.eng_lo, input.eng_hi) {
        (Some(raw_lo), Some(raw_hi), Some(eng_lo), Some(eng_hi)) => {
            raw_lo != eng_lo || raw_hi != eng_hi
        }
        _ => false,
    }
}

/// Cross-table placement check (T6-2, design §4.2's reserved `calc`/`mem`
/// namespace): `tag_kind` alone (checked in [`validate_tag_input`], which has
/// no database access) cannot tell whether a tag's group sits under the
/// reserved `"virtual"` connections - that requires joining
/// `collection_groups` to `plc_connections`, i.e. a query. This function is
/// therefore a separate, `async`, pool-taking step run by
/// [`TagService::create`]/[`TagService::update`] AFTER
/// [`validate_tag_input`] passes.
///
/// **Why here and not in `apps/banto-hub` (hub layer)**: the T6-2
/// implementation instructions leave the placement open between `TagService`
/// and the hub layer, recommending `TagService` "レジストリの整合性制約として
/// 全アプリ共通であるべき" - `banto-tags` is shared by ChronoGazer /
/// relay-wright / banto-hub alike, and "a `computed` tag must live under
/// `calc`, an `internal` tag under `mem`, a `plc` tag under neither" is a
/// registry-integrity invariant (same category as the existing "収集グループ
/// は必ず実在する PLC 接続を指す" `FOREIGN KEY` check), not a hub-specific
/// business rule - every consumer of this crate should get it enforced
/// uniformly rather than only banto-hub bothering to check.
///
/// A `collection_group_id` that does not resolve to any row is reported by
/// the `FOREIGN KEY` failure at INSERT/UPDATE time
/// ([`crate::support::map_write_error`]) instead - this function returns
/// `Ok(())` for that case rather than manufacturing a second, duplicate
/// error for the same underlying problem.
///
/// **#325 (2026-09-08 オーナー決定)**: this step now also owns the 64-bit
/// `data_type` placement rule (hence the `data_type` parameter) - see
/// [`placement_verdict`], which holds the whole rule set for both this
/// function and its transaction-taking twin. The function keeps its
/// `_tag_kind_` name because `tag_kind` is still the bulk of what it decides
/// and every call site/doc reference in this crate and its consumers points
/// at that name.
///
/// **Legacy rules only (R2b-2b, design §3.2, owner review of #782)**: this
/// pool twin has no registry parameter. A registry-mode service parses the
/// address with the driver of the connection's *current* protocol, and that
/// read must share a write transaction with the INSERT/UPDATE that stores the
/// result - otherwise another writer can change the protocol in between - so
/// registry mode only ever goes through [`validate_tag_kind_placement_tx`]
/// (`create`/`update`/`create_batch` open `BEGIN IMMEDIATE` first).
async fn validate_tag_kind_placement(
    pool: &SqlitePool,
    input: &TagInput,
    exclude_tag_id: Option<i64>,
) -> Result<Placement, BantoError> {
    let row: Option<(i64, String, String)> = sqlx::query_as(PLACEMENT_CONNECTION_SQL)
        .bind(input.collection_group_id)
        .fetch_optional(pool)
        .await
        .map_err(banto_storage::storage_error)?;

    let Some((conn_id, conn_name, protocol)) = row else {
        return Ok(Placement::unchecked(input));
    };
    let placement = decide_placement(None, false, conn_id, &conn_name, &protocol, input)?;
    let Some(unique) = &placement.unique else {
        return Ok(placement);
    };
    let taken: Option<i64> = unique
        .taken_query(exclude_tag_id)
        .fetch_optional(pool)
        .await
        .map_err(banto_storage::storage_error)?;
    unique.verdict(taken)?;
    Ok(placement)
}

/// #383 段階3 P4（2026-10-11、Codex の指摘）: Hub 経由のタグの外部名は
/// **レジストリ全体で一意**（同じ Hub のタグを 2 本のタグにしない - 記録・
/// しきい値・ペンが別々のタグ ID に割れる）。`tags` は接続ではなくグループを
/// 参照するので、UNIQUE 索引では「hub 接続の下だけで一意」を表せない。そこで
/// 書き込みの前に**同じ実行者（プール、または呼び出し側のトランザクション）で**
/// 調べ、加えて migration `0020_tags_hub_external_name_unique.sql` のトリガで
/// 書き込みの文そのものでも断る（調べてから書くまでに割り込まれても重複を
/// 作らない - 素のプールの `create`/`update` は検査と書き込みが別の文のため）。
/// `exclude_tag_id` は更新するタグ自身（自分の今のアドレスとは衝突しない）。
const HUB_EXTERNAL_NAME_TAKEN_SQL: &str = "SELECT t.id FROM tags t \
     JOIN collection_groups g ON g.id = t.collection_group_id \
     JOIN plc_connections c ON c.id = g.plc_connection_id \
     WHERE c.protocol = ? AND t.address = ? AND (? IS NULL OR t.id <> ?) LIMIT 1";

/// 外部名が重複したときのメッセージ。トリガ（migration 0020）の `RAISE` の
/// 文言（[`HUB_EXTERNAL_NAME_TRIGGER_MESSAGE`]）を拾ったときも同じ文言にする。
fn hub_external_name_taken_message(address: &str) -> String {
    format!(
        "Hub のタグ {address} は既に登録されています（同じ Hub のタグを 2 本のタグにはできません）"
    )
}

/// トリガで断ったとき（検査と書き込みの間に割り込まれた）の文言。どの外部名かは
/// トリガの文言から取れないので、名指しはしない。
const HUB_EXTERNAL_NAME_TAKEN_RACE_MESSAGE: &str =
    "この Hub のタグ（外部名）は既に登録されています（同じ Hub のタグを 2 本のタグにはできません）";

/// migration 0020 のトリガが `RAISE(ABORT, ...)` で返す文言（[`map_tag_write_error`]
/// が `address` の検証エラーに載せ替える）。
pub(crate) const HUB_EXTERNAL_NAME_TRIGGER_MESSAGE: &str =
    "banto_tags: hub external name already registered";

/// R2a-2a（docs/hub/banto-hub-ingest-design.md §3.3）: `push` 接続の下の `plc` タグの
/// キーは**接続ごとに**一意（1 つのキーが 2 本のタグに割れると、送られた値が
/// どちらに入ったか分からない）。Hub の外部名と同じく、書き込みの前の照会と
/// migration `0024_tags_push_key_unique.sql` のトリガの二重。`exclude_tag_id` の
/// 意味も [`HUB_EXTERNAL_NAME_TAKEN_SQL`] と同じ。
const PUSH_KEY_TAKEN_SQL: &str = "SELECT t.id FROM tags t \
     JOIN collection_groups g ON g.id = t.collection_group_id \
     WHERE g.plc_connection_id = ? AND t.tag_kind = 'plc' AND t.address = ? \
     AND (? IS NULL OR t.id <> ?) LIMIT 1";

/// キーが重複したときのメッセージ（接続の中で）。
fn push_key_taken_message(key: &str) -> String {
    format!("キー {key} はこの接続で既に使われています（同じ接続の中でキーは一意です）")
}

/// トリガ（migration 0024）で断ったとき（検査と書き込みの間に割り込まれた）の文言。
const PUSH_KEY_TAKEN_RACE_MESSAGE: &str =
    "このキーはこの接続で既に使われています（同じ接続の中でキーは一意です）";

/// migration 0024 のトリガが `RAISE(ABORT, ...)` で返す文言（[`map_tag_write_error`]
/// が `address` の検証エラーに載せ替える）。
pub(crate) const PUSH_KEY_TRIGGER_MESSAGE: &str = "banto_tags: push key already registered";

const DUPLICATE_PUSH_KEY_IN_BATCH: &str = "リクエスト内の他の行と同じ接続・同じキーを指しています";

/// 一意でなければならないタグの `address`（[`unique_address`]）。同じ値どうしが
/// 衝突する: Hub の外部名はレジストリ全体、`push` のキーは接続の中。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum UniqueAddress {
    /// `hub` 接続の下の `plc` タグの外部名（#383 段階3 P4）。
    Hub(String),
    /// `push` 接続の下の `plc` タグのキー（R2a-2a）。
    Push { connection_id: i64, key: String },
}

/// タグの `address` が一意性の対象なら、その範囲と値。`address` は保存する形
/// （レジストリなしでは前後の空白を除いた綴り、あれば正規形 - [`Placement`]）。
fn unique_address(
    conn_id: i64,
    protocol: &str,
    input: &TagInput,
    address: &str,
) -> Option<UniqueAddress> {
    if input.tag_kind != PLC_TAG_KIND {
        return None;
    }
    let address = address.to_string();
    match protocol {
        HUB_PROTOCOL => Some(UniqueAddress::Hub(address)),
        PUSH_PROTOCOL => Some(UniqueAddress::Push {
            connection_id: conn_id,
            key: address,
        }),
        _ => None,
    }
}

impl UniqueAddress {
    /// 同じ値を持つ別のタグの id を引く照会（無ければ行なし）。
    fn taken_query(
        &self,
        exclude_tag_id: Option<i64>,
    ) -> sqlx::query::QueryScalar<'_, Sqlite, i64, sqlx::sqlite::SqliteArguments> {
        match self {
            UniqueAddress::Hub(address) => sqlx::query_scalar(HUB_EXTERNAL_NAME_TAKEN_SQL)
                .bind(HUB_PROTOCOL)
                .bind(address.as_str())
                .bind(exclude_tag_id)
                .bind(exclude_tag_id),
            UniqueAddress::Push { connection_id, key } => sqlx::query_scalar(PUSH_KEY_TAKEN_SQL)
                .bind(*connection_id)
                .bind(key.as_str())
                .bind(exclude_tag_id)
                .bind(exclude_tag_id),
        }
    }

    fn verdict(&self, taken: Option<i64>) -> Result<(), BantoError> {
        if taken.is_none() {
            return Ok(());
        }
        let message = match self {
            UniqueAddress::Hub(address) => hub_external_name_taken_message(address),
            UniqueAddress::Push { key, .. } => push_key_taken_message(key),
        };
        Err(BantoError::Validation {
            field_errors: vec![FieldError {
                field: "address".to_string(),
                message,
            }],
        })
    }

    /// バッチの中で同じ値の行が重なったときの文言。
    fn duplicate_in_batch_message(&self) -> &'static str {
        match self {
            UniqueAddress::Hub(_) => DUPLICATE_HUB_ADDRESS_IN_BATCH,
            UniqueAddress::Push { .. } => DUPLICATE_PUSH_KEY_IN_BATCH,
        }
    }
}

/// [`map_write_error`] に、migration 0020 のトリガ（Hub の外部名の一意性）と
/// 0024 のトリガ（`push` のキーの接続内の一意性）の拒否を `address` の検証エラー
/// として足したもの。タグの書き込みはすべてこれを使う。
fn map_tag_write_error(err: sqlx::Error) -> BantoError {
    if let Some(db_err) = err.as_database_error() {
        let race_message = if db_err.message().contains(HUB_EXTERNAL_NAME_TRIGGER_MESSAGE) {
            Some(HUB_EXTERNAL_NAME_TAKEN_RACE_MESSAGE)
        } else if db_err.message().contains(PUSH_KEY_TRIGGER_MESSAGE) {
            Some(PUSH_KEY_TAKEN_RACE_MESSAGE)
        } else {
            None
        };
        if let Some(message) = race_message {
            return BantoError::Validation {
                field_errors: vec![FieldError {
                    field: "address".to_string(),
                    message: message.to_string(),
                }],
            };
        }
    }
    map_write_error(
        err,
        "name",
        NAME_ALREADY_USED_IN_GROUP,
        "collectionGroupId",
        FK_MESSAGE,
    )
}

/// バッチの中で、一意でなければならない `address`（Hub の外部名・`push` の
/// 接続ごとのキー、[`UniqueAddress`]）が重なっている行（**純関数**）。
/// `unique_rows[i]` が `Some` の行だけを比べ、重なった行の位置を全部返す。
fn duplicate_unique_addresses(unique_rows: &[Option<UniqueAddress>]) -> Vec<usize> {
    let mut first_seen: HashMap<&UniqueAddress, usize> = HashMap::new();
    let mut dupes: Vec<usize> = Vec::new();
    for (index, address) in unique_rows.iter().enumerate() {
        let Some(address) = address else { continue };
        match first_seen.get(address) {
            Some(&first) => {
                if !dupes.contains(&first) {
                    dupes.push(first);
                }
                dupes.push(index);
            }
            None => {
                first_seen.insert(address, index);
            }
        }
    }
    dupes
}

const DUPLICATE_HUB_ADDRESS_IN_BATCH: &str =
    "リクエスト内の他の行と同じ Hub のタグ（外部名）を指しています";

/// Transaction-taking twin of [`validate_tag_kind_placement`] - identical
/// rules (both delegate to [`placement_verdict`]), differing only in reading
/// the connection row through the caller's `connection` so it sees that
/// transaction's uncommitted writes.
async fn validate_tag_kind_placement_tx(
    connection: &mut SqliteConnection,
    registry: Option<&DriverRegistry>,
    accept_hub_connections: bool,
    input: &TagInput,
    exclude_tag_id: Option<i64>,
) -> Result<Placement, BantoError> {
    let row: Option<(i64, String, String)> = sqlx::query_as(PLACEMENT_CONNECTION_SQL)
        .bind(input.collection_group_id)
        .fetch_optional(&mut *connection)
        .await
        .map_err(banto_storage::storage_error)?;
    let Some((conn_id, conn_name, protocol)) = row else {
        return Ok(Placement::unchecked(input));
    };
    let placement = decide_placement(
        registry,
        accept_hub_connections,
        conn_id,
        &conn_name,
        &protocol,
        input,
    )?;
    let Some(unique) = &placement.unique else {
        return Ok(placement);
    };
    let taken: Option<i64> = unique
        .taken_query(exclude_tag_id)
        .fetch_optional(&mut *connection)
        .await
        .map_err(banto_storage::storage_error)?;
    unique.verdict(taken)?;
    Ok(placement)
}

/// A disabled update at the same PLC read location may keep an old invalid
/// address. Only the address parse may be waived: kind placement, Hub/push
/// rules, driver kind/write restrictions and uniqueness still apply.
/// Read both rows through the caller's transaction so this decision cannot
/// race a concurrent change of placement.
async fn placement_for_update_tx(
    connection: &mut SqliteConnection,
    registry: Option<&DriverRegistry>,
    accept_hub_connections: bool,
    id: i64,
    input: &TagInput,
) -> Result<Placement, BantoError> {
    if let Some(registry) = registry.filter(|_| !input.enabled) {
        if let Some(before) = fetch_tag_row(connection, id)
            .await
            .map_err(banto_storage::storage_error)?
        {
            if before.tag_kind == PLC_TAG_KIND
                && input.tag_kind == PLC_TAG_KIND
                && before.collection_group_id == input.collection_group_id
                && before.address == input.address
                && before.data_type == input.data_type
                // A string's length and encoding determine the read span and
                // interpretation, even when its first device is unchanged.
                && before.string_length == input.string_length
                && (before.data_type != STRING_DATA_TYPE
                    || before.string_encoding == input.string_encoding)
                // With an unparseable address the driver cannot tell whether
                // this is a writable area. Do not newly enable writing here.
                && (!input.writable || before.writable)
            {
                let row: Option<(i64, String, String)> = sqlx::query_as(PLACEMENT_CONNECTION_SQL)
                    .bind(input.collection_group_id)
                    .fetch_optional(&mut *connection)
                    .await
                    .map_err(banto_storage::storage_error)?;
                if let Some((_, conn_name, protocol)) = row {
                    if let Err(errors) = normalize_tag_address_with_hub(
                        &conn_name,
                        &protocol,
                        input,
                        registry,
                        accept_hub_connections,
                    ) {
                        if errors.iter().all(|error| error.field == "address") {
                            return Ok(Placement {
                                unique: None,
                                address: before.address,
                            });
                        }
                        return Err(BantoError::Validation {
                            field_errors: errors,
                        });
                    }
                }
            }
        }
    }
    validate_tag_kind_placement_tx(
        connection,
        registry,
        accept_hub_connections,
        input,
        Some(id),
    )
    .await
}

/// What the cross-table placement step decides for one tag (R2b-2b): the
/// uniqueness scope of its `address` (if any) and **the `address` to store**.
/// Without a registry the stored address is the trimmed text, exactly as
/// before; with one it is the driver's `canonical` form
/// ([`normalize_tag_address`]). Every INSERT / UPDATE binds `address` from
/// here, never from the raw input, so a write path cannot forget it.
struct Placement {
    unique: Option<UniqueAddress>,
    address: String,
}

impl Placement {
    /// No connection row was found for the tag's group: nothing to check here
    /// (the FOREIGN KEY failure at write time reports it), the address stays
    /// the trimmed text.
    fn unchecked(input: &TagInput) -> Self {
        Self {
            unique: None,
            address: input.address.trim().to_string(),
        }
    }
}

/// The synchronous half of both placement twins, against an already-fetched
/// connection row: the legacy rules ([`placement_verdict`], address = trimmed
/// text) without a registry, [`normalize_tag_address`] with one.
fn decide_placement(
    registry: Option<&DriverRegistry>,
    accept_hub_connections: bool,
    conn_id: i64,
    conn_name: &str,
    protocol: &str,
    input: &TagInput,
) -> Result<Placement, BantoError> {
    let address = match registry {
        None => {
            placement_verdict(conn_name, protocol, input)?;
            input.address.trim().to_string()
        }
        Some(registry) => {
            normalize_tag_address_with_hub(
                conn_name,
                protocol,
                input,
                registry,
                accept_hub_connections,
            )
            .map_err(|field_errors| BantoError::Validation { field_errors })?
            .canonical
        }
    };
    let unique = unique_address(conn_id, protocol, input, &address);
    Ok(Placement { unique, address })
}

/// The verdict on a tag's `address` that does not need a database: the
/// canonical form to store and, for a `plc` tag under a driver, the parsed
/// address (R2b-2b, docs/hub/driver/banto-hub-driver-address-design.md §3.2・§7.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedAddress {
    /// The text to store in `tags.address`: the driver's `canonical` for a
    /// `plc` tag, the trimmed result column name for `db`, `""` for
    /// `computed` / `internal`.
    pub canonical: String,
    /// The driver's parse of a `plc` tag's address (its `area`,
    /// `writable_area`, `bit`, `word_count`); `None` for every other kind and
    /// when no `kind` could be built (an invalid `dataType` /
    /// `stringLength`, which [`TagService`]'s field validation reports).
    pub parsed: Option<DriverAddress>,
}

/// The registry-mode replacement of [`placement_verdict`] **and** the address
/// rules (R2b-2b): one pure function, shared by the save path
/// ([`TagService::with_registry`]) and the parse API (R2b-2d), so both give the
/// same verdict. `conn_name` / `protocol` are those of the connection the tag's
/// group sits under; `input` is only read.
///
/// 1. The `tagKind` placement family ([`tag_kind_placement_error`]): `plc`
///    under `virtual` / `postgres`, `computed` outside `calc`, `internal`
///    outside `mem`, `db` outside `postgres` - a single `tagKind` error,
///    returned alone.
/// 2. Per kind:
///    - `plc`: the connection's driver (`registry.get(protocol)`; a protocol
///      without one - `hub` is not in the Hub's registry - is an `address`
///      error) parses the address with [`tag_kind`] as the `kind`; its
///      `canonical` is the result, its message the `address` error, and a
///      `writable` tag on a `!writable_area` is a `writable` error. A kind the
///      driver's `supported_kinds` does not list (SLMP's 64-bit, Modbus's
///      `string`) is a `dataType` error before any parse (R2b-6b,
///      [`unsupported_kind_error`]); the driver owns every other kind-dependent
///      refusal (bit suffix, area / type mismatch), so [`MODBUS_ONLY_DATA_TYPES`] and
///      [`modbus_read_only_area`] are not consulted. Under `push` the driver is
///      the key grammar and the `push` rules for `string` / `writable` /
///      scaling are added without a second `address` error.
///    - `db`: the result-column-name rules; canonical = the trimmed name; the
///      driver is not called.
///    - `computed` / `internal`: a non-empty address is refused; canonical `""`.
///
/// Field validation that has nothing to do with the address (`name`,
/// `dataType`, `stringLength`, scaling, ...) is [`TagService`]'s
/// `validate_tag_input` and runs first on the save path; when no `kind` can be
/// built this returns the trimmed text without an error rather than repeat it.
pub fn normalize_tag_address(
    conn_name: &str,
    protocol: &str,
    input: &TagInput,
    registry: &DriverRegistry,
) -> Result<NormalizedAddress, Vec<FieldError>> {
    normalize_tag_address_with_hub(conn_name, protocol, input, registry, false)
}

fn normalize_tag_address_with_hub(
    conn_name: &str,
    protocol: &str,
    input: &TagInput,
    registry: &DriverRegistry,
    accept_hub_connections: bool,
) -> Result<NormalizedAddress, Vec<FieldError>> {
    if let Some(error) = tag_kind_placement_error(conn_name, protocol, &input.tag_kind) {
        return Err(vec![error]);
    }
    let trimmed = input.address.trim();
    let plain = |canonical: &str| NormalizedAddress {
        canonical: canonical.to_string(),
        parsed: None,
    };
    match input.tag_kind.as_str() {
        PLC_TAG_KIND if accept_hub_connections && protocol == HUB_PROTOCOL => {
            let errors = hub_tag_errors(input);
            if errors.is_empty() {
                Ok(plain(trimmed))
            } else {
                Err(errors)
            }
        }
        PLC_TAG_KIND => normalize_plc_address(protocol, input, trimmed, registry),
        DB_TAG_KIND => match db_column_address_error(trimmed) {
            Some(error) => Err(vec![error]),
            None => Ok(plain(trimmed)),
        },
        kind @ (COMPUTED_TAG_KIND | INTERNAL_TAG_KIND) => {
            if trimmed.is_empty() {
                Ok(plain(""))
            } else {
                Err(vec![forbidden_address_error(kind)])
            }
        }
        // Unknown tag_kind: reported by validate_tag_input; nothing to parse.
        _ => Ok(plain(trimmed)),
    }
}

/// The columns of a tag that decide its address verdict, as the parse API
/// ([`parse_tag_address`]) receives them.
#[derive(Debug, Clone, Copy)]
pub struct AddressProbe<'a> {
    pub tag_kind: &'a str,
    pub address: &'a str,
    pub data_type: &'a str,
    pub string_length: Option<i64>,
    pub string_encoding: &'a str,
}

/// The parse API's whole verdict (R2b-2d, docs/hub/driver/banto-hub-driver-address-design.md
/// §7.1): the address-independent field validation of [`validate_tag_input`]
/// first (`tagKind` / `dataType` / `stringLength` / `stringEncoding`, the same
/// messages the save path gives), then [`normalize_tag_address`] - the very
/// function the save path calls. The field validation must come first because
/// [`normalize_tag_address`] returns the typed spelling *without an error* when
/// no `kind` can be built (an invalid `dataType` / `stringLength`), which would
/// wrongly read as "ok". Rules about the other columns (`name`, scaling,
/// `expression`, `writable`) are not part of an address verdict and are not
/// run; `writable` is `false` so the verdict never depends on it (the caller
/// reads `NormalizedAddress::parsed`'s `writable_area` instead).
pub fn parse_tag_address(
    conn_name: &str,
    protocol: &str,
    probe: &AddressProbe<'_>,
    registry: &DriverRegistry,
) -> Result<NormalizedAddress, Vec<FieldError>> {
    let input = TagInput {
        comment: None,
        // Placeholders that satisfy the rules this function ignores.
        name: "parse".to_string(),
        collection_group_id: 0,
        address: probe.address.to_string(),
        data_type: probe.data_type.to_string(),
        string_length: probe.string_length,
        string_encoding: probe.string_encoding.to_string(),
        raw_lo: None,
        raw_hi: None,
        eng_lo: None,
        eng_hi: None,
        unit: None,
        decimals: default_decimals(),
        enabled: true,
        writable: false,
        tag_kind: probe.tag_kind.to_string(),
        expression: None,
        retain: false,
        expected_revision: None,
    };
    if let Err(BantoError::Validation { field_errors }) =
        validate_tag_input(&input, AddressRules::Registry)
    {
        let own: Vec<FieldError> = field_errors
            .into_iter()
            .filter(|e| {
                matches!(
                    e.field.as_str(),
                    "tagKind" | "dataType" | "stringLength" | "stringEncoding"
                )
            })
            .collect();
        if !own.is_empty() {
            return Err(own);
        }
    }
    normalize_tag_address(conn_name, protocol, &input, registry)
}

/// How [`offset_tag_address`] counts `n` (docs/hub/driver/banto-hub-driver-ui-design.md §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffsetUnit {
    /// `n` points of the tag's own kind (continuous registration): the driver's
    /// `offset_address` (an f32 `D100` + 1 = `D102`).
    Points,
    /// `n` words of physical displacement (offset copy, struct registration):
    /// the driver's `offset_words` (an f32 `D100` + 1 = `D101`; `D100.5` + 1 =
    /// `D101.5`).
    Words,
}

/// The address `n` units away from `probe`'s (R2b-6d-1, docs/hub/driver/banto-hub-driver-ui-design.md
/// §4.3): the pure core of `POST /api/tags/offset-addresses`. The address is first
/// verified with the very function the save path uses ([`parse_tag_address`]) and
/// moved from its canonical form by the connection's driver ([`OffsetUnit`]); the
/// moved address is verified again with the same kind, so leaving the address space
/// (a 64-bit tag running past the end) is an error of this item. Only a driver
/// connection can be moved: a protocol without a registry entry or a host-provided
/// one (`postgres` / `push` / `virtual`) is an `address` error.
pub fn offset_tag_address(
    conn_name: &str,
    protocol: &str,
    probe: &AddressProbe<'_>,
    registry: &DriverRegistry,
    n: i64,
    unit: OffsetUnit,
) -> Result<NormalizedAddress, Vec<FieldError>> {
    let address_error = |message: String| {
        vec![FieldError {
            field: "address".to_string(),
            message,
        }]
    };
    let entry = match registry.get(protocol) {
        Some(entry) if !matches!(entry.kind(), banto_driver_api::DriverKind::HostProvided(_)) => {
            entry
        }
        _ => {
            return Err(address_error(format!(
                "この接続のプロトコル {protocol} はアドレスを動かせません"
            )));
        }
    };
    let current = parse_tag_address(conn_name, protocol, probe, registry)?;
    let kind = tag_kind(probe.data_type, probe.string_length, probe.string_encoding)
        .ok_or_else(|| address_error("データ型から種類を組み立てられません".to_string()))?;
    let moved = match unit {
        OffsetUnit::Points => entry.base().offset_address(&current.canonical, &kind, n),
        OffsetUnit::Words => entry.base().offset_words(&current.canonical, n),
    }
    .map_err(|e| address_error(e.message().to_string()))?;
    parse_tag_address(
        conn_name,
        protocol,
        &AddressProbe {
            address: &moved,
            ..*probe
        },
        registry,
    )
}

/// The `plc` arm of [`normalize_tag_address`].
fn normalize_plc_address(
    protocol: &str,
    input: &TagInput,
    trimmed: &str,
    registry: &DriverRegistry,
) -> Result<NormalizedAddress, Vec<FieldError>> {
    let is_push = protocol == PUSH_PROTOCOL;
    let address_error = |message: String| FieldError {
        field: "address".to_string(),
        message,
    };
    let mut errors: Vec<FieldError> = Vec::new();
    let mut normalized = NormalizedAddress {
        canonical: trimmed.to_string(),
        parsed: None,
    };
    if trimmed.is_empty() {
        errors.push(address_error(required_message()));
    } else if let Some(entry) = registry.get(protocol) {
        // `None`: the `dataType` / `stringLength` / `stringEncoding` errors
        // belong to validate_tag_input - do not parse without a kind.
        if let Some(kind) = tag_kind(
            &input.data_type,
            input.string_length,
            &input.string_encoding,
        ) {
            // R2b-6b: the driver's `supported_kinds` decides the data type (the
            // registry-mode successor of `MODBUS_ONLY_DATA_TYPES`); a kind it does not
            // list is a `dataType` error and the address is not parsed. `push` keeps
            // its own rules (`push_tag_rest_errors`, the host's connection).
            if let Some(error) = (!is_push)
                .then(|| unsupported_kind_error(entry.base(), &kind))
                .flatten()
            {
                errors.push(error);
            } else {
                match entry.base().parse_address(trimmed, &kind) {
                    Ok(parsed) => {
                        normalized.canonical = parsed.canonical.clone();
                        // `push` has its own, differently worded `writable` rule
                        // below (a key is never writable), so it is not reported twice.
                        if input.writable && !parsed.writable_area && !is_push {
                            errors.push(FieldError {
                                field: "writable".to_string(),
                                message: format!(
                                "{} はプロトコル上の読み取り専用領域のため writable にできません",
                                parsed.area
                            ),
                            });
                        }
                        normalized.parsed = Some(parsed);
                    }
                    Err(error) => errors.push(address_error(error.message().to_string())),
                }
            }
        }
    } else {
        errors.push(address_error(format!(
            "この接続のドライバ {protocol} が見つかりません"
        )));
    }
    if is_push {
        errors.extend(push_tag_rest_errors(input));
    }
    if errors.is_empty() {
        Ok(normalized)
    } else {
        Err(errors)
    }
}

/// The `dataType` error of a `plc` tag whose kind `driver` does not list in
/// [`DriverBase::supported_kinds`](banto_driver_api::DriverBase::supported_kinds)
/// (R2b-6b, docs/hub/driver/banto-hub-driver-ui-design.md §3.4): with a registry this replaces
/// the protocol-name rule [`MODBUS_ONLY_DATA_TYPES`] (#325: the Modbus driver lists
/// the 64-bit types, the SLMP driver does not; the SLMP driver lists `string`, the
/// Modbus driver does not). Conformance C20 keeps the list and `parse_address` in
/// step, so this only words the refusal for the data-type field instead of the
/// address. `None` when the kind is listed, or has no [`KindName`] (a `TagKind`
/// added after this crate - left to `parse_address`).
fn unsupported_kind_error(
    driver: &dyn banto_driver_api::DriverBase,
    kind: &banto_driver_api::TagKind,
) -> Option<FieldError> {
    let name = banto_driver_api::KindName::of(kind)?;
    let supported = driver.supported_kinds();
    if supported.contains(&name) {
        return None;
    }
    let listed: Vec<String> = supported.iter().map(ToString::to_string).collect();
    Some(FieldError {
        field: "dataType".to_string(),
        message: format!(
            "{} の接続では {name} 型を使えません（使える型: {}）",
            driver.descriptor().display_name,
            listed.join(", ")
        ),
    })
}

fn column_map() -> ColumnMap {
    ColumnMap::new()
        .column("id", "id")
        .text_column("name", "name")
        .column("collectionGroupId", "collection_group_id")
        .column("address", "address")
        .column("dataType", "data_type")
        .column("stringLength", "string_length")
        .column("stringEncoding", "string_encoding")
        .column("rawLo", "raw_lo")
        .column("rawHi", "raw_hi")
        .column("engLo", "eng_lo")
        .column("engHi", "eng_hi")
        .column("unit", "unit")
        .column("decimals", "decimals")
        .column("enabled", "enabled")
        .column("writable", "writable")
        .column("tagKind", "tag_kind")
        .column("expression", "expression")
        .column("retain", "retain")
        .column("revision", "revision")
}

const RESOURCE: &str = "tags";
const COLUMNS: &str = "id, name, comment, collection_group_id, address, data_type, string_length, \
     string_encoding, raw_lo, raw_hi, eng_lo, eng_hi, unit, decimals, enabled, \
     writable, tag_kind, expression, retain, revision";
const FK_MESSAGE: &str = "指定された収集グループが見つかりません";
/// UNIQUE-violation message for `tags.name` (migration
/// `0011_tags_unique_name_per_group.sql`, 2026-08-31 オーナー決定:
/// 「タグ名の一意性を全タグ一意→収集グループ内一意へ緩和」)。外部名は
/// `{connection}.{group}.{tag}` の合成（`banto-hub-core::hub::build_catalog_from`）
/// であり末端のタグ名まで全体一意にする必要はなく、同型装置を複数台つないで
/// 同じ PLC アドレス（＝同じタグ名）を使う構成を許すための変更 - よって
/// `crate::support::NAME_ALREADY_USED`（`plc_connections` 用、今も全体一意）
/// とは異なる、スコープを明示した文言にする（`collection_groups` も 0022 で
/// 接続内一意になり、同じ形の文言を持つ - 2026-10-19 オーナー決定）。
const NAME_ALREADY_USED_IN_GROUP: &str = "この収集グループ内では既に使用されています";

/// Shared by [`TagService::create`] and [`TagService::create_batch`] (T11-1)
/// so the two INSERT statements cannot drift apart - both bind the exact
/// same 17 columns in the exact same order (see either call site).
fn insert_tag_sql() -> String {
    format!(
        "INSERT INTO tags (\
            name, comment, collection_group_id, address, data_type, string_length, \
            string_encoding, raw_lo, raw_hi, eng_lo, eng_hi, unit, decimals, enabled, \
            writable, tag_kind, expression, retain\
         ) VALUES (?, COALESCE(?, ''), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         RETURNING {COLUMNS}"
    )
}

/// Shared by [`TagService::update`] and [`TagService::update_tx`] (T18-1) so
/// the two UPDATE statements cannot drift apart - both bind the exact same
/// 17 columns in the exact same order (mirrors [`insert_tag_sql`]'s doc
/// comment), and both always advance `revision` regardless of whether the
/// caller opted into the optimistic-lock check.
///
/// `with_expected_revision` selects the `WHERE` clause: `true` adds
/// `AND revision = ?` (the caller must bind the expected revision as the
/// LAST parameter, after `id`) for [`TagInput::expected_revision`]'s `Some`
/// case; `false` keeps the pre-T18-1 unconditional `WHERE id = ?` for the
/// `None` case (relay-wright and any other client that never adopts the
/// lock).
fn update_tag_sql(with_expected_revision: bool) -> String {
    let where_clause = if with_expected_revision {
        "WHERE id = ? AND revision = ?"
    } else {
        "WHERE id = ?"
    };
    format!(
        "UPDATE tags SET \
            name = ?, comment = COALESCE(?, comment), collection_group_id = ?, address = ?, data_type = ?, \
            string_length = ?, string_encoding = ?, raw_lo = ?, raw_hi = ?, eng_lo = ?, eng_hi = ?, unit = ?, decimals = ?, \
            enabled = ?, \
            writable = ?, tag_kind = ?, expression = ?, retain = ?, revision = revision + 1 \
         {where_clause} RETURNING {COLUMNS}"
    )
}

/// Fetch a tag row by id on a caller-owned connection (as opposed to
/// [`TagService::get`], which always goes through the pool) - used by
/// [`TagService::update_tx`] to tell apart "no such tag" from "the tag
/// exists but `expected_revision` was stale" after a
/// [`update_tag_sql`]-with-lock `UPDATE` returns zero rows.
async fn fetch_tag_row(
    connection: &mut SqliteConnection,
    id: i64,
) -> Result<Option<Tag>, sqlx::Error> {
    // AssertSqlSafe: 補間されるのは COLUMNS 定数（本ファイル内の固定文字列）
    // のみで、外部入力は一切混入しない。id はプレースホルダでバインドする。
    sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM tags WHERE id = ?"
    )))
    .bind(id)
    .fetch_optional(&mut *connection)
    .await
}

impl Tag {
    /// The [`TagInput`] that would save this row as it is (no
    /// `expected_revision`) - what [`reparse_tags`] feeds to
    /// [`normalize_tag_address`].
    pub(crate) fn to_input(&self) -> TagInput {
        TagInput {
            comment: Some(self.comment.clone()),
            name: self.name.clone(),
            collection_group_id: self.collection_group_id,
            address: self.address.clone(),
            data_type: self.data_type.clone(),
            string_length: self.string_length,
            string_encoding: self.string_encoding.clone(),
            raw_lo: self.raw_lo,
            raw_hi: self.raw_hi,
            eng_lo: self.eng_lo,
            eng_hi: self.eng_hi,
            unit: self.unit.clone(),
            decimals: self.decimals,
            enabled: self.enabled,
            writable: self.writable,
            tag_kind: self.tag_kind.clone(),
            expression: self.expression.clone(),
            retain: self.retain,
            expected_revision: None,
        }
    }
}

/// The most tags a re-parse refusal names (the rest are "ほか N 件");
/// ChronoGazer's `ensure_protocol_change_keeps_tags_readable` uses the same 5.
const LISTED_TAGS_LIMIT: usize = 5;

/// Which tags a driver change touches: every tag under a connection (a
/// protocol change) or in one group (a group move).
#[derive(Debug, Clone, Copy)]
pub(crate) enum ReparseScope {
    Connection(i64),
    Group(i64),
}

/// One tag whose stored `address` differs from the canonical form the new
/// driver gives it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AddressRewrite {
    id: i64,
    address: String,
}

/// R2b-2b (docs/hub/driver/banto-hub-driver-address-design.md §3.3, Q2), shared by
/// [`crate::PlcConnectionService`]'s protocol change and
/// [`crate::CollectionGroupService`]'s move to a connection of another driver:
/// loads **every** tag in `scope` (disabled and `string` ones included, on the
/// caller's connection so it sees the caller's transaction) and runs
/// [`normalize_tag_address`] for the *new* `(conn_name, protocol)`.
///
/// If any tag does not pass, nothing is returned but a validation error on
/// `field` naming at most [`LISTED_TAGS_LIMIT`] of them (tag name, stored
/// address, the verdict's message) and "ほか N 件" for the rest, in the shape of
/// ChronoGazer's refusal: `{lead}タグ N 件が読めなくなります: …。{remedy}`. If all
/// pass, returns the tags whose canonical form differs from what is stored, for
/// [`apply_address_rewrites`] to write in the same transaction.
pub(crate) async fn reparse_tags(
    connection: &mut SqliteConnection,
    registry: &DriverRegistry,
    accept_hub_connections: bool,
    scope: ReparseScope,
    conn_name: &str,
    protocol: &str,
    refusal: (&str, &str, &str),
) -> Result<Vec<AddressRewrite>, BantoError> {
    let (field, lead, remedy) = refusal;
    let (filter, id) = match scope {
        ReparseScope::Connection(id) => (
            "collection_group_id IN \
             (SELECT id FROM collection_groups WHERE plc_connection_id = ?)",
            id,
        ),
        ReparseScope::Group(id) => ("collection_group_id = ?", id),
    };
    // AssertSqlSafe: COLUMNS と固定の WHERE 句（上の 2 択）だけを埋め込む。id は
    // プレースホルダでバインドする。
    let tags: Vec<Tag> = sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM tags WHERE {filter} ORDER BY id"
    )))
    .bind(id)
    .fetch_all(&mut *connection)
    .await
    .map_err(banto_storage::storage_error)?;

    let mut failures: Vec<(&Tag, String)> = Vec::new();
    let mut rewrites = Vec::new();
    for tag in &tags {
        match normalize_tag_address_with_hub(
            conn_name,
            protocol,
            &tag.to_input(),
            registry,
            accept_hub_connections,
        ) {
            Ok(normalized) => {
                if normalized.canonical != tag.address {
                    rewrites.push(AddressRewrite {
                        id: tag.id,
                        address: normalized.canonical,
                    });
                }
            }
            Err(errors) => {
                let message = errors
                    .iter()
                    .map(|e| e.message.as_str())
                    .collect::<Vec<_>>()
                    .join("／");
                failures.push((tag, message));
            }
        }
    }
    if failures.is_empty() {
        return Ok(rewrites);
    }
    let mut listed: Vec<String> = failures
        .iter()
        .take(LISTED_TAGS_LIMIT)
        .map(|(tag, message)| format!("「{}」（{}: {}）", tag.name, tag.address, message))
        .collect();
    if failures.len() > LISTED_TAGS_LIMIT {
        listed.push(format!("ほか {} 件", failures.len() - LISTED_TAGS_LIMIT));
    }
    Err(BantoError::Validation {
        field_errors: vec![FieldError {
            field: field.to_string(),
            message: format!(
                "{lead}タグ {} 件が読めなくなります: {}。{remedy}",
                failures.len(),
                listed.join("、")
            ),
        }],
    })
}

/// Writes the canonical forms [`reparse_tags`] found, on the same connection
/// (the caller's transaction): `address` and `revision + 1` (the optimistic
/// lock must notice the change, as for any tag update).
pub(crate) async fn apply_address_rewrites(
    connection: &mut SqliteConnection,
    rewrites: &[AddressRewrite],
) -> Result<(), BantoError> {
    for rewrite in rewrites {
        sqlx::query("UPDATE tags SET address = ?, revision = revision + 1 WHERE id = ?")
            .bind(&rewrite.address)
            .bind(rewrite.id)
            .execute(&mut *connection)
            .await
            .map_err(map_tag_write_error)?;
    }
    Ok(())
}

/// A single row's worth of field errors within a [`TagService::create_batch`]
/// call (T11-1, docs/archive/ux-plan.md §3: "行番号/インデックス付きのエラー一覧").
/// `index` is the row's 0-based position in the request's `tags` array, so a
/// client (the continuous-registration preview, and later T11-2's CSV
/// import) can point back at exactly the offending row/line.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchTagError {
    pub index: usize,
    pub field_errors: Vec<FieldError>,
}

/// Result of [`TagService::create_batch`] - see that method's doc comment for
/// the all-or-nothing contract each variant implies.
#[derive(Debug)]
pub enum BatchTagOutcome {
    /// At least one row failed validation (including duplicate-name
    /// detection). Nothing was written - not even the rows that were
    /// individually fine (design: "1件でもエラーがあれば全体を拒否").
    Invalid(Vec<BatchTagError>),
    /// Every row validated. `tags` carries the persisted rows in request
    /// order for a real apply (`dry_run: false`), or is `None` for
    /// `dry_run: true` (validation-only - nothing was written).
    Valid {
        count: usize,
        tags: Option<Vec<Tag>>,
    },
}

/// A single row's worth of field errors within a
/// [`TagService::update_batch_tx`] call (T18-3b, bulk tag operations).
/// Mirrors [`BatchTagError`], but additionally carries `id`: unlike a create
/// batch (whose rows have no identity yet), an update batch's rows already
/// carry the client's own numeric id, and echoing it back lets the client
/// map an error onto the right row without relying on `index` alone.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchTagUpdateError {
    pub index: usize,
    pub id: i64,
    pub field_errors: Vec<FieldError>,
}

/// Result of [`TagService::update_batch_tx`] - the update-side counterpart of
/// [`BatchTagOutcome`], same all-or-nothing contract (see that type's doc
/// comment), applied to updates instead of inserts.
#[derive(Debug)]
pub enum BatchTagUpdateOutcome {
    /// At least one row failed validation, tag-kind placement, referenced an
    /// id that does not exist, or carried a stale `expectedRevision`.
    /// Nothing was written - not even the rows that were individually fine.
    Invalid(Vec<BatchTagUpdateError>),
    /// Every row updated cleanly. `tags` carries the updated rows in request
    /// order for a real apply (`dry_run: false`), or is `None` for
    /// `dry_run: true` (validation-only - nothing was written, same
    /// "write-then-rollback inside the caller's transaction" pattern as
    /// [`TagService::create_batch_tx`] - see `tags_batch_update`'s REST
    /// handler for where that decision is made).
    Valid {
        count: usize,
        tags: Option<Vec<Tag>>,
    },
}

/// A single row's worth of field errors within a
/// [`TagService::delete_batch_tx`] call (T19 S2-c1, bulk tag delete).
/// Mirrors [`BatchTagUpdateError`]'s shape (`index` + `id` + `field_errors`)
/// even though a delete row has no other fields to validate - keeping the
/// same shape lets the REST layer's `BatchTagUpdateRowErrorResponse`-style
/// conversion and the frontend's shared error-table rendering apply
/// unchanged to delete results too.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchTagDeleteError {
    pub index: usize,
    pub id: i64,
    pub field_errors: Vec<FieldError>,
}

/// Result of [`TagService::delete_batch_tx`] - the delete-side counterpart of
/// [`BatchTagUpdateOutcome`]/[`BatchTagOutcome`], same all-or-nothing
/// contract (see [`BatchTagOutcome`]'s doc comment), applied to deletes.
/// `Valid` carries only `count` (unlike the create/update outcomes' `tags`)
/// - there is nothing left to hand back once a row is deleted.
#[derive(Debug)]
pub enum BatchTagDeleteOutcome {
    /// At least one `id` did not resolve to any row, or the same `id`
    /// appeared more than once in the request. Nothing was deleted - not
    /// even the ids that individually exist.
    Invalid(Vec<BatchTagDeleteError>),
    /// Every id resolved to a distinct existing row and was deleted.
    Valid { count: usize },
}

/// [`TagService::update_tx`]'s error type (T18-1, docs/hub/banto-hub-desktop-plan.md
/// §9.4 TAG-UX-C 4点目). A superset of `BantoError` that additionally
/// distinguishes the one new failure mode the optimistic-lock `WHERE id = ?
/// AND revision = ?` clause can produce: zero rows updated *because another
/// session already advanced the revision*, as opposed to zero rows updated
/// because the id does not exist at all. The hub REST layer needs this
/// distinction to answer with `409 Conflict` + the current row (so the admin
/// UI can refresh instead of silently overwriting) rather than a generic
/// `404`/`422`.
///
/// [`TagService::update`] (the pool-taking, pre-T18-1-shaped method that
/// relay-wright still calls) intentionally keeps its `Result<Tag, BantoError>`
/// signature instead of switching to this type - see that method's doc
/// comment for how it folds a conflict back into `BantoError`.
#[derive(Debug)]
pub enum TagUpdateError {
    /// Every other failure ([`validate_tag_input`]'s field errors,
    /// [`validate_tag_kind_placement_tx`]'s placement rule, the id simply
    /// not existing, a UNIQUE/FOREIGN KEY violation, ...) - unchanged from
    /// what [`TagService::update_tx`] returned before T18-1.
    Banto(BantoError),
    /// `WHERE id = ? AND revision = ?` matched zero rows, but the row
    /// itself still exists (a plain `SELECT ... WHERE id = ?` on the same
    /// connection found it) - i.e. another session updated it first. Carries
    /// that current row so the caller can hand it back to the client
    /// (differencing which fields actually changed is explicitly out of
    /// scope for this PR - see docs/hub/banto-hub-desktop-plan.md §9.4's
    /// implementation note). Boxed - `Tag` is large enough that
    /// `clippy::large_enum_variant` flags an unboxed `Tag` here (it would
    /// roughly triple this enum's size over the `Banto` variant).
    RevisionConflict(Box<Tag>),
}

impl From<BantoError> for TagUpdateError {
    fn from(err: BantoError) -> Self {
        Self::Banto(err)
    }
}

/// Service layer for the `tags` resource. No delete guard is needed here
/// (unlike [`crate::plc_connection::PlcConnectionService::delete`] /
/// [`crate::collection_group::CollectionGroupService::delete`]): nothing in
/// this crate references a `tags` row by id.
///
/// ## Registry mode (R2b-2b, docs/hub/driver/banto-hub-driver-address-design.md §3)
///
/// [`Self::new`] keeps the old rules (the address is any non-empty text, saved
/// as typed; [`placement_verdict`], [`MODBUS_ONLY_DATA_TYPES`] and
/// [`modbus_read_only_area`] decide the rest) - ChronoGazer and this crate's
/// own tests. [`Self::with_registry`] (banto-hub) makes the driver registry the
/// authority: **every** write (create / update, single / batch / `*_tx`)
/// validates the tag's address with the driver of its connection and stores the
/// driver's `canonical` form (`40001` is saved as `400001`) - for disabled and
/// `string` tags too (Q1), through the one pure function
/// [`normalize_tag_address`] that the parse API shares. The same registry
/// re-parses a connection's / group's tags when a protocol change or a group
/// move changes their driver ([`crate::PlcConnectionService`],
/// [`crate::CollectionGroupService`], Q2). A service without a registry never
/// rewrites an address.
#[derive(Clone)]
pub struct TagService {
    pool: SqlitePool,
    /// [`Self::with_registry`]'s registry; `None` = the old rules.
    registry: Option<Arc<DriverRegistry>>,
    accept_hub_connections: bool,
}

impl TagService {
    /// The old rules (no driver registry): ChronoGazer and `banto-tags`' own
    /// tests. See the type's "Registry mode" section.
    pub fn new(pool: SqlitePool) -> Self {
        Self {
            pool,
            registry: None,
            accept_hub_connections: false,
        }
    }

    /// The registry-authoritative service (banto-hub, R2b-2b): addresses are
    /// parsed by the connection's driver and stored in canonical form. Same
    /// shape as [`crate::PlcConnectionService::with_registry`].
    pub fn with_registry(pool: SqlitePool, registry: Arc<DriverRegistry>) -> Self {
        Self {
            pool,
            registry: Some(registry),
            accept_hub_connections: false,
        }
    }

    /// Allow ChronoGazer's Hub external-name tags in registry mode.
    pub fn accept_hub_connections(mut self) -> Self {
        self.accept_hub_connections = true;
        self
    }

    /// The registry passed to [`Self::with_registry`]; `None` for [`Self::new`].
    pub fn registry(&self) -> Option<&Arc<DriverRegistry>> {
        self.registry.as_ref()
    }

    fn rules(&self) -> AddressRules {
        AddressRules::of(self.registry.as_ref())
    }

    pub async fn list(&self, params: ListParams) -> Result<ListResult<Tag>, BantoError> {
        let columns = column_map();

        let mut rows_builder: QueryBuilder<Sqlite> =
            QueryBuilder::new(format!("SELECT {COLUMNS} FROM tags"));
        banto_storage::list_query::sqlite::apply_list_params(&mut rows_builder, &columns, &params)?;
        let rows: Vec<Tag> = rows_builder
            .build_query_as::<Tag>()
            .fetch_all(&self.pool)
            .await
            .map_err(banto_storage::storage_error)?;

        let mut count_builder: QueryBuilder<Sqlite> =
            QueryBuilder::new("SELECT COUNT(*) FROM tags");
        banto_storage::list_query::sqlite::append_list_where(
            &mut count_builder,
            &columns,
            &params,
        )?;
        let total_count: i64 = count_builder
            .build_query_scalar()
            .fetch_one(&self.pool)
            .await
            .map_err(banto_storage::storage_error)?;

        Ok(ListResult {
            rows,
            total_count: total_count as u64,
        })
    }

    /// Tag counts grouped by `collection_group_id` (T18-5a 第2段,
    /// docs/hub/banto-hub-t18-design.md §4 決定6). A fixed aggregate, not a
    /// `list`-style filter/sort/paginate query - covered by the existing
    /// `idx_tags_collection_group_id` index (`migrations/0003_tags.sql`).
    /// Groups with zero tags simply do not appear in the result; the caller
    /// treats a missing id as `0`.
    pub async fn count_by_group(&self) -> Result<Vec<GroupTagCount>, BantoError> {
        sqlx::query_as::<_, GroupTagCount>(
            "SELECT collection_group_id, COUNT(*) AS tag_count FROM tags \
             GROUP BY collection_group_id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(banto_storage::storage_error)
    }

    pub async fn get(&self, id: i64) -> Result<Tag, BantoError> {
        // AssertSqlSafe: fetch_tag_row と同じ理由 - COLUMNS 定数のみを埋め込む
        // 固定文字列で、外部入力は含まない。
        sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM tags WHERE id = ?"
        )))
        .bind(id)
        .fetch_one(&self.pool)
        .await
        .map_err(|err| banto_storage::not_found(err, RESOURCE, id.to_string()))
    }

    /// Tag `id` with the collection group and the connection it belongs to, read in
    /// **one** read transaction (a deferred `BEGIN`, rolled back - the same as
    /// `banto_collect::RegistrySnapshot::load`), so the three rows are of one settings
    /// generation: a write that moves the tag to another group, or changes the group's
    /// connection, cannot commit between the reads. banto-industrial #1280 (PR #1381
    /// owner review P2): banto-hub's admin-UI write reads its write target with this
    /// and compares it with the catalog. A missing tag is `NotFound` (`tags`); a missing
    /// group/connection (the foreign keys forbid it) is `NotFound` of that resource.
    pub async fn get_with_owners(
        &self,
        id: i64,
    ) -> Result<
        (
            Tag,
            crate::collection_group::CollectionGroup,
            crate::plc_connection::PlcConnection,
        ),
        BantoError,
    > {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(banto_storage::storage_error)?;
        // AssertSqlSafe(3 本とも): 補間されるのは各モジュールの COLUMNS 定数のみで、
        // 外部入力は含まない。ID はプレースホルダでバインドする。
        let tag = sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM tags WHERE id = ?"
        )))
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|err| banto_storage::not_found(err, RESOURCE, id.to_string()))?;
        let group = sqlx::query_as::<_, crate::collection_group::CollectionGroup>(
            sqlx::AssertSqlSafe(format!(
                "SELECT {} FROM collection_groups WHERE id = ?",
                crate::collection_group::COLUMNS
            )),
        )
        .bind(tag.collection_group_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|err| {
            banto_storage::not_found(
                err,
                crate::collection_group::RESOURCE,
                tag.collection_group_id.to_string(),
            )
        })?;
        let conn = sqlx::query_as::<_, crate::plc_connection::PlcConnection>(sqlx::AssertSqlSafe(
            format!(
                "SELECT {} FROM plc_connections WHERE id = ?",
                crate::plc_connection::COLUMNS
            ),
        ))
        .bind(group.plc_connection_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|err| {
            banto_storage::not_found(
                err,
                crate::plc_connection::RESOURCE,
                group.plc_connection_id.to_string(),
            )
        })?;
        tx.rollback().await.map_err(banto_storage::storage_error)?;
        Ok((tag, group, conn))
    }

    /// With a registry ([`Self::with_registry`]) the whole call is one
    /// `BEGIN IMMEDIATE` transaction around [`Self::create_tx`]: the
    /// connection's protocol is read, the address parsed by that driver and
    /// the row inserted under the same write lock, so another writer cannot
    /// change the connection's protocol (or the group's connection) in
    /// between and leave an address canonicalised by the old driver stored
    /// under the new protocol (design §3.2, owner review of #782). An error
    /// drops (rolls back) the transaction; nothing is written. The legacy
    /// ([`Self::new`]) path is unchanged.
    pub async fn create(&self, input: TagInput) -> Result<Tag, BantoError> {
        if self.registry.is_some() {
            let mut tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(banto_storage::storage_error)?;
            let created = self.create_tx(&mut tx, input).await?;
            tx.commit().await.map_err(banto_storage::storage_error)?;
            return Ok(created);
        }
        let mut validated = validate_tag_input(&input, self.rules())?;
        let placement = validate_tag_kind_placement(&self.pool, &input, None).await?;
        validated.address = placement.address;
        // #1303: 旧経路（registry なし）は錠の下でないので並行には弱い（relay-wright 向けの互換のみ）。
        {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(banto_storage::storage_error)?;
            ensure_group_capacity_tx(&mut conn, &input, None, MAX_COLLECTED_TAGS_PER_GROUP).await?;
        }
        // AssertSqlSafe: insert_tag_sql() は固定の列名・プレースホルダのみで
        // 構築される文字列で外部入力は含まれない（本ファイル内の関数定義参照）。
        sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(insert_tag_sql()))
            .bind(&validated.name)
            .bind(&input.comment)
            .bind(input.collection_group_id)
            .bind(&validated.address)
            .bind(&input.data_type)
            .bind(input.string_length)
            .bind(&input.string_encoding)
            .bind(input.raw_lo)
            .bind(input.raw_hi)
            .bind(input.eng_lo)
            .bind(input.eng_hi)
            .bind(&validated.unit)
            .bind(input.decimals)
            .bind(input.enabled)
            .bind(validated.writable)
            .bind(&input.tag_kind)
            .bind(&input.expression)
            .bind(input.retain)
            .fetch_one(&self.pool)
            .await
            .map_err(map_tag_write_error)
    }

    /// Transaction-compatible counterpart of [`Self::create`].
    pub async fn create_tx(
        &self,
        connection: &mut SqliteConnection,
        input: TagInput,
    ) -> Result<Tag, BantoError> {
        let mut validated = validate_tag_input(&input, self.rules())?;
        let placement = validate_tag_kind_placement_tx(
            connection,
            self.registry.as_deref(),
            self.accept_hub_connections,
            &input,
            None,
        )
        .await?;
        validated.address = placement.address;
        // #1303: 収集グループの列の上限（書き込みと同じトランザクションの中で数える）。
        ensure_group_capacity_tx(connection, &input, None, MAX_COLLECTED_TAGS_PER_GROUP).await?;
        // AssertSqlSafe: insert_tag_sql() は固定の列名・プレースホルダのみで
        // 構築される文字列で外部入力は含まれない（本ファイル内の関数定義参照）。
        sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(insert_tag_sql()))
            .bind(&validated.name)
            .bind(&input.comment)
            .bind(input.collection_group_id)
            .bind(&validated.address)
            .bind(&input.data_type)
            .bind(input.string_length)
            .bind(&input.string_encoding)
            .bind(input.raw_lo)
            .bind(input.raw_hi)
            .bind(input.eng_lo)
            .bind(input.eng_hi)
            .bind(&validated.unit)
            .bind(input.decimals)
            .bind(input.enabled)
            .bind(validated.writable)
            .bind(&input.tag_kind)
            .bind(&input.expression)
            .bind(input.retain)
            .fetch_one(&mut *connection)
            .await
            .map_err(map_tag_write_error)
    }

    /// **T18-1 optimistic lock** (docs/hub/banto-hub-desktop-plan.md §9.4
    /// TAG-UX-C 4点目): when `input.expected_revision` is `Some(r)`, the
    /// `UPDATE` only touches the row if it is still at revision `r`
    /// (`WHERE id = ? AND revision = ?`) - a stale caller (one that read the
    /// row before another session updated it) gets zero rows back instead of
    /// silently clobbering the newer write. `None` keeps the pre-T18-1
    /// unconditional `WHERE id = ?` for compatibility with clients that
    /// never adopted the lock (relay-wright today) - either way `revision`
    /// itself always advances by 1 on a successful update.
    ///
    /// This method's signature stays `Result<Tag, BantoError>` (unlike
    /// [`Self::update_tx`]) so relay-wright's existing call site keeps
    /// compiling and behaving as before: a revision conflict here is folded
    /// into a plain [`BantoError::Other`] with a Japanese "reload and retry"
    /// message rather than the richer [`TagUpdateError::RevisionConflict`]
    /// (which needs a caller that can actually show the current row - the
    /// hub REST layer, via [`Self::update_tx`]).
    ///
    /// With a registry ([`Self::with_registry`]) the whole call is one
    /// `BEGIN IMMEDIATE` transaction around [`Self::update_tx`] (parse and
    /// write under the same write lock, design §3.2, owner review of #782 -
    /// see [`Self::create`]); a revision conflict is still folded into
    /// `BantoError::Other` with the same message, and any error drops (rolls
    /// back) the transaction. The legacy ([`Self::new`]) path is unchanged.
    pub async fn update(&self, id: i64, input: TagInput) -> Result<Tag, BantoError> {
        if self.registry.is_some() {
            return match self.update_checked(id, input).await {
                Ok(tag) => Ok(tag),
                Err(TagUpdateError::Banto(err)) => Err(err),
                Err(TagUpdateError::RevisionConflict(_)) => Err(BantoError::Other(
                    "他のクライアントがこのタグを更新済みです。再読込してから保存してください。"
                        .to_string(),
                )),
            };
        }
        let mut validated = validate_tag_input(&input, self.rules())?;
        let placement = validate_tag_kind_placement(&self.pool, &input, Some(id)).await?;
        validated.address = placement.address;
        // #1303: 旧経路（registry なし）。create と同じく並行には弱い。
        {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(banto_storage::storage_error)?;
            ensure_group_capacity_tx(&mut conn, &input, Some(id), MAX_COLLECTED_TAGS_PER_GROUP)
                .await?;
        }
        let expected_revision = input.expected_revision;
        let sql = update_tag_sql(expected_revision.is_some());
        // AssertSqlSafe: update_tag_sql() は expected_revision の有無で固定の
        // WHERE 句を選ぶだけの純粋関数で、外部入力は含まれない。以降 `sql` は
        // 再利用しないのでそのまま move する。
        let mut query = sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(sql))
            .bind(&validated.name)
            .bind(&input.comment)
            .bind(input.collection_group_id)
            .bind(&validated.address)
            .bind(&input.data_type)
            .bind(input.string_length)
            .bind(&input.string_encoding)
            .bind(input.raw_lo)
            .bind(input.raw_hi)
            .bind(input.eng_lo)
            .bind(input.eng_hi)
            .bind(&validated.unit)
            .bind(input.decimals)
            .bind(input.enabled)
            .bind(validated.writable)
            .bind(&input.tag_kind)
            .bind(&input.expression)
            .bind(input.retain)
            .bind(id);
        if let Some(revision) = expected_revision {
            query = query.bind(revision);
        }
        match query.fetch_one(&self.pool).await {
            Ok(tag) => Ok(tag),
            Err(sqlx::Error::RowNotFound) => {
                if expected_revision.is_some() {
                    // Distinguish "no such tag" from "stale revision" the
                    // same way update_tx does, just without a connection to
                    // reuse - see that method's doc comment.
                    // AssertSqlSafe: fetch_tag_row と同じ理由 - COLUMNS 定数のみを
                    // 埋め込む固定文字列。
                    let current = sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(format!(
                        "SELECT {COLUMNS} FROM tags WHERE id = ?"
                    )))
                    .bind(id)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(banto_storage::storage_error)?;
                    match current {
                        Some(_) => Err(BantoError::Other(
                            "他のクライアントがこのタグを更新済みです。再読込してから保存してください。"
                                .to_string(),
                        )),
                        None => Err(BantoError::NotFound {
                            resource: RESOURCE.to_string(),
                            id: id.to_string(),
                        }),
                    }
                } else {
                    Err(BantoError::NotFound {
                        resource: RESOURCE.to_string(),
                        id: id.to_string(),
                    })
                }
            }
            Err(other) => Err(map_tag_write_error(other)),
        }
    }

    /// Transaction-compatible counterpart of [`Self::update`] - and the
    /// richer-error twin the hub REST layer (`tags_update`) actually calls.
    /// Same optimistic-lock semantics as `update` (see that method's doc
    /// comment for the WHERE-clause split on `expected_revision`), but on a
    /// stale revision this returns [`TagUpdateError::RevisionConflict`]
    /// carrying the tag's current row (re-fetched on the SAME `connection`,
    /// so it reflects whatever the caller's transaction can see) instead of
    /// folding the conflict into a generic error - the hub's REST handler
    /// rolls back and answers `409` with that row so the admin UI can offer
    /// "reload and retry" instead of silently overwriting.
    pub async fn update_tx(
        &self,
        connection: &mut SqliteConnection,
        id: i64,
        input: TagInput,
    ) -> Result<Tag, TagUpdateError> {
        let mut validated = validate_tag_input(&input, self.rules())?;
        let placement = placement_for_update_tx(
            connection,
            self.registry.as_deref(),
            self.accept_hub_connections,
            id,
            &input,
        )
        .await?;
        validated.address = placement.address;
        // #1303: 収集グループの列の上限。同じグループの中の更新は自分を除いて数えるので増えない。
        ensure_group_capacity_tx(connection, &input, Some(id), MAX_COLLECTED_TAGS_PER_GROUP)
            .await
            .map_err(TagUpdateError::Banto)?;
        let expected_revision = input.expected_revision;
        let sql = update_tag_sql(expected_revision.is_some());
        // AssertSqlSafe: update() と同じ理由 - update_tag_sql() は固定の
        // WHERE 句を選ぶだけの純粋関数で外部入力は含まれない。`sql` は
        // 以降再利用しないので move する。
        let mut query = sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(sql))
            .bind(&validated.name)
            .bind(&input.comment)
            .bind(input.collection_group_id)
            .bind(&validated.address)
            .bind(&input.data_type)
            .bind(input.string_length)
            .bind(&input.string_encoding)
            .bind(input.raw_lo)
            .bind(input.raw_hi)
            .bind(input.eng_lo)
            .bind(input.eng_hi)
            .bind(&validated.unit)
            .bind(input.decimals)
            .bind(input.enabled)
            .bind(validated.writable)
            .bind(&input.tag_kind)
            .bind(&input.expression)
            .bind(input.retain)
            .bind(id);
        if let Some(revision) = expected_revision {
            query = query.bind(revision);
        }
        match query.fetch_one(&mut *connection).await {
            Ok(tag) => Ok(tag),
            Err(sqlx::Error::RowNotFound) => {
                if expected_revision.is_some() {
                    let current = fetch_tag_row(connection, id)
                        .await
                        .map_err(banto_storage::storage_error)?;
                    match current {
                        Some(tag) => Err(TagUpdateError::RevisionConflict(Box::new(tag))),
                        None => Err(TagUpdateError::Banto(BantoError::NotFound {
                            resource: RESOURCE.to_string(),
                            id: id.to_string(),
                        })),
                    }
                } else {
                    Err(TagUpdateError::Banto(BantoError::NotFound {
                        resource: RESOURCE.to_string(),
                        id: id.to_string(),
                    }))
                }
            }
            Err(other) => Err(TagUpdateError::Banto(map_tag_write_error(other))),
        }
    }

    /// Pool-taking twin of [`Self::update_tx`] (#525 / PR #527 review): opens
    /// its own transaction, runs `update_tx`, commits on success and rolls
    /// back on any error, and returns the structured [`TagUpdateError`]
    /// ([`TagUpdateError::RevisionConflict`] with the current row,
    /// `Banto(NotFound)`, validation, ...). For callers without a
    /// transaction of their own (ChronoGazer's REST/Tauri `tags_update`)
    /// that still need to tell a stale `expected_revision` apart from the
    /// other failures. [`Self::update`] folds a conflict into
    /// `BantoError::Other`, and re-reading the row afterwards to classify it
    /// races with a concurrent delete; here the conflict/not-found decision
    /// is made inside the same transaction as the `UPDATE`.
    ///
    /// Validation and side effects are identical to [`Self::update`] (the
    /// two differ only in pool vs. connection for the placement check; there
    /// is no audit/notify step in either).
    ///
    /// **`BEGIN IMMEDIATE`**: the transaction is started with
    /// `begin_with("BEGIN IMMEDIATE")` rather than a plain `begin()` (SQLite's
    /// default `BEGIN DEFERRED`). `update_tx` runs read-only `SELECT`s (the
    /// placement check) before its `UPDATE`; under WAL, if another connection
    /// commits in between, the snapshot this transaction already established
    /// is stale and the `UPDATE` fails at once with `SQLITE_BUSY_SNAPSHOT`
    /// (517) - the busy handler / `busy_timeout` is NOT consulted for that
    /// case - surfacing as a storage error (HTTP 500) instead of a success or
    /// a `RevisionConflict`. `BEGIN IMMEDIATE` takes the write lock up front,
    /// so a concurrent writer just makes this call wait (within
    /// `busy_timeout`, 5 s by default in `banto_storage::connect_sqlite*`)
    /// and the later `UPDATE` sees the committed state. Same precedent and
    /// reasoning as `apps/banto-hub/core/src/sink/service.rs`.
    pub async fn update_checked(&self, id: i64, input: TagInput) -> Result<Tag, TagUpdateError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(banto_storage::storage_error)?;
        match self.update_tx(&mut tx, id, input).await {
            Ok(tag) => {
                tx.commit().await.map_err(banto_storage::storage_error)?;
                Ok(tag)
            }
            Err(err) => {
                // 失敗の原因をロールバックの失敗で隠さない。
                let _ = tx.rollback().await;
                Err(err)
            }
        }
    }

    /// Validate and update a batch of existing tags using a caller-owned
    /// SQLite transaction (T18-3b, bulk tag operations) - the update-side
    /// counterpart of [`Self::create_batch_tx`], following the exact same
    /// two-phase shape: validate every row first with no writes (so an
    /// `Invalid` outcome never leaves a partial write behind, since nothing
    /// was written yet), then, only if every row is clean, apply all updates
    /// on the same connection. Like `create_batch_tx`, this method never
    /// begins/commits/rolls back the transaction itself - the caller
    /// (`apps/banto-hub/core/src/rest.rs`'s `POST /api/tags/batch-update`)
    /// decides based on the returned [`BatchTagUpdateOutcome`], exactly like
    /// it does for `create_batch_tx`'s [`BatchTagOutcome`].
    ///
    /// Each `(id, input)` pair is validated with [`validate_tag_input`] +
    /// [`validate_tag_kind_placement_tx`], the same two checks a single
    /// [`Self::update_tx`] call runs, and `input.expected_revision` is
    /// honored per row exactly like `update_tx`'s optimistic lock (`Some(r)`
    /// requires the row to still be at revision `r`, `None` skips the
    /// check). Three failure modes specific to a *batch* of updates are also
    /// collected here as row-indexed field errors instead of aborting the
    /// whole call early (design: report every row's problem in one
    /// response, not just the first, same as `create_batch_tx`):
    ///
    /// - an `id` that does not resolve to any row (`"id"` field error),
    /// - an `expectedRevision` that no longer matches the row's current
    ///   revision (`"expectedRevision"` field error - the same conflict
    ///   [`TagUpdateError::RevisionConflict`] reports for a single update,
    ///   aggregated by row here instead of surfaced as a `409`),
    /// - a `name` colliding with another row already in the table,
    ///   EXCLUDING the row's own id - so a row that keeps its current name
    ///   is never falsely flagged just because that name also happens to be
    ///   its own.
    ///
    /// A DB-level failure surfacing only at `UPDATE` time is possible here
    /// too (the same accepted, intentionally-unhandled race window
    /// [`Self::create_batch_tx`]'s doc comment describes for `INSERT`) and is
    /// handled the same way: bubbled up as a plain `Err(BantoError)`, and the
    /// caller rolls back the whole transaction. **Note one case this
    /// pre-check's own id-exclusion cannot fully clear**: two rows swapping
    /// names with each other (`A→B`, `B→A`) passes this read-only validation
    /// pass (each candidate name's *current* owner is the row itself or the
    /// other swap partner, so nothing looks like a genuine clash), but the
    /// actual apply loop below issues one single-row `UPDATE` per row in
    /// sequence, not one atomic multi-row statement - so the first `UPDATE`
    /// of a swap collides with the UNIQUE constraint on `name` (the second
    /// row has not been renamed away yet) and surfaces as exactly this kind
    /// of DB-level `Err`, safely rolling back the whole batch rather than
    /// applying half a swap. Supporting real swaps would need either a
    /// temporary-name two-pass rename or a single multi-row `UPDATE ... FROM
    /// (VALUES ...)`; out of scope for T18-3b (judgment call, mirrors
    /// `create_batch_tx`'s own accepted race window).
    pub async fn update_batch_tx(
        &self,
        connection: &mut SqliteConnection,
        updates: &[(i64, TagInput)],
    ) -> Result<BatchTagUpdateOutcome, BantoError> {
        let mut row_errors: Vec<Vec<FieldError>> = vec![Vec::new(); updates.len()];
        let mut validated: Vec<Option<ValidatedTag>> = Vec::with_capacity(updates.len());

        // #383 段階3 P4 / R2a-2a: Hub の外部名・push のキー（行ごと。バッチ内の重複を下で調べる）。
        let mut hub_rows: Vec<Option<UniqueAddress>> = vec![None; updates.len()];
        let rules = self.rules();
        for (index, (id, input)) in updates.iter().enumerate() {
            match validate_tag_input(input, rules) {
                Ok(value) => validated.push(Some(value)),
                Err(BantoError::Validation { field_errors }) => {
                    row_errors[index].extend(field_errors);
                    validated.push(None);
                }
                Err(other) => return Err(other),
            }
            // With a registry the placement step (which parses the address)
            // runs only on a row whose fields already validated, so a bad
            // field is not reported twice; the legacy rules run on every row.
            if rules == AddressRules::Registry && validated[index].is_none() {
                continue;
            }
            match placement_for_update_tx(
                connection,
                self.registry.as_deref(),
                self.accept_hub_connections,
                *id,
                input,
            )
            .await
            {
                Ok(placement) => {
                    hub_rows[index] = placement.unique;
                    if let Some(value) = validated[index].as_mut() {
                        value.address = placement.address;
                    }
                }
                Err(BantoError::Validation { field_errors }) => {
                    row_errors[index].extend(field_errors)
                }
                Err(other) => return Err(other),
            }
        }

        for index in duplicate_unique_addresses(&hub_rows) {
            let message = hub_rows[index].as_ref().map_or(
                DUPLICATE_HUB_ADDRESS_IN_BATCH,
                UniqueAddress::duplicate_in_batch_message,
            );
            row_errors[index].push(FieldError {
                field: "address".to_string(),
                message: message.to_string(),
            });
        }

        // Existing-row snapshot: one query for every target id, used below to
        // detect (a) an id that does not exist and (b) a stale
        // expectedRevision - both without writing anything, mirroring
        // create_batch_tx's read-only validation pass.
        let ids: Vec<i64> = updates.iter().map(|(id, _)| *id).collect();
        let mut existing_revisions: HashMap<i64, i64> = HashMap::new();
        if !ids.is_empty() {
            let mut qb: QueryBuilder<Sqlite> =
                QueryBuilder::new("SELECT id, revision FROM tags WHERE id IN (");
            let mut separated = qb.separated(", ");
            for id in &ids {
                separated.push_bind(*id);
            }
            qb.push(")");
            let rows: Vec<(i64, i64)> = qb
                .build_query_as()
                .fetch_all(&mut *connection)
                .await
                .map_err(banto_storage::storage_error)?;
            existing_revisions = rows.into_iter().collect();
        }
        for (index, (id, input)) in updates.iter().enumerate() {
            match existing_revisions.get(id) {
                None => row_errors[index].push(FieldError {
                    field: "id".to_string(),
                    message: "見つかりません".to_string(),
                }),
                Some(&current_revision) => {
                    if let Some(expected) = input.expected_revision {
                        if expected != current_revision {
                            row_errors[index].push(FieldError {
                                field: "expectedRevision".to_string(),
                                message: "他のクライアントがこのタグを更新済みです。再読込してから保存してください。"
                                    .to_string(),
                            });
                        }
                    }
                }
            }
        }

        // Intra-batch duplicates: same aggregation style as create_batch_tx
        // (every index sharing a name with another index gets flagged, not
        // just the "later" occurrence). Keyed by (collection_group_id, name)
        // - not name alone - now that `tags.name` is only unique within its
        // group (migration 0011, 2026-08-31 オーナー決定): two rows in the
        // same batch that share a name but target *different* groups are not
        // a conflict, e.g. a bulk group-move that leaves some rows in their
        // original group and retargets others.
        let mut first_seen: HashMap<(i64, &str), usize> = HashMap::new();
        let mut batch_dupe_indices = Vec::new();
        for (index, (_, input)) in updates.iter().enumerate() {
            let Some(value) = &validated[index] else {
                continue;
            };
            let key = (input.collection_group_id, value.name.as_str());
            match first_seen.get(&key) {
                Some(&first) => {
                    if !batch_dupe_indices.contains(&first) {
                        batch_dupe_indices.push(first);
                    }
                    batch_dupe_indices.push(index);
                }
                None => {
                    first_seen.insert(key, index);
                }
            }
        }
        for index in batch_dupe_indices {
            row_errors[index].push(FieldError {
                field: "name".to_string(),
                message: "リクエスト内の他の行と名前が重複しています".to_string(),
            });
        }

        // Duplicates against already-persisted tags, excluding each row's own
        // current id (so keeping the current name is never a false
        // positive). The UNIQUE constraint at UPDATE time below remains the
        // final backstop for anything this snapshot cannot see - including a
        // same-batch name swap, which this exclusion alone cannot fully
        // clear (see this method's doc comment).
        //
        // The owner lookup is keyed by (collection_group_id, name), matching
        // the UNIQUE(collection_group_id, name) constraint (migration 0011)
        // - keying by name alone would let two existing tags in different
        // groups that happen to share a name silently collide in this
        // HashMap (last one read wins), hiding genuine same-group conflicts
        // or raising false ones depending on which row won.
        let candidate_names: Vec<&str> = validated
            .iter()
            .filter_map(|value| value.as_ref().map(|value| value.name.as_str()))
            .collect();
        if !candidate_names.is_empty() {
            let mut qb: QueryBuilder<Sqlite> =
                QueryBuilder::new("SELECT id, collection_group_id, name FROM tags WHERE name IN (");
            let mut separated = qb.separated(", ");
            for name in &candidate_names {
                separated.push_bind(*name);
            }
            qb.push(")");
            let existing_rows: Vec<(i64, i64, String)> = qb
                .build_query_as()
                .fetch_all(&mut *connection)
                .await
                .map_err(banto_storage::storage_error)?;
            let owner_by_group_name: HashMap<(i64, String), i64> = existing_rows
                .into_iter()
                .map(|(id, collection_group_id, name)| ((collection_group_id, name), id))
                .collect();
            for (index, (id, input)) in updates.iter().enumerate() {
                let Some(value) = &validated[index] else {
                    continue;
                };
                let key = (input.collection_group_id, value.name.clone());
                if let Some(&owner_id) = owner_by_group_name.get(&key) {
                    if owner_id != *id {
                        row_errors[index].push(FieldError {
                            field: "name".to_string(),
                            message: NAME_ALREADY_USED_IN_GROUP.to_string(),
                        });
                    }
                }
            }
        }

        // #1303: 収集グループの列の上限（グループごとの合計。同じバッチの更新は自分を除いて数える）。
        let capacity_rows: Vec<(i64, bool, Option<i64>)> = updates
            .iter()
            .map(|(id, input)| {
                (
                    input.collection_group_id,
                    counts_toward_group_capacity(input),
                    Some(*id),
                )
            })
            .collect();
        for (index, error) in
            group_capacity_errors_tx(connection, &capacity_rows, MAX_COLLECTED_TAGS_PER_GROUP)
                .await?
                .into_iter()
                .enumerate()
        {
            row_errors[index].extend(error);
        }

        let errors: Vec<BatchTagUpdateError> = row_errors
            .into_iter()
            .enumerate()
            .filter(|(_, field_errors)| !field_errors.is_empty())
            .map(|(index, field_errors)| BatchTagUpdateError {
                index,
                id: updates[index].0,
                field_errors,
            })
            .collect();
        if !errors.is_empty() {
            return Ok(BatchTagUpdateOutcome::Invalid(errors));
        }

        let mut updated = Vec::with_capacity(updates.len());
        let sql_with_revision = update_tag_sql(true);
        let sql_without_revision = update_tag_sql(false);
        for ((id, input), value) in updates.iter().zip(validated.iter()) {
            let value = value
                .as_ref()
                .expect("all batch rows were validated before update");
            let sql = if input.expected_revision.is_some() {
                &sql_with_revision
            } else {
                &sql_without_revision
            };
            // AssertSqlSafe: update() と同じ理由 - update_tag_sql() が返す
            // 固定文字列を、行ごとに使い回しているだけ（外部入力は含まれない）。
            let mut query = sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(&value.name)
                .bind(&input.comment)
                .bind(input.collection_group_id)
                .bind(&value.address)
                .bind(&input.data_type)
                .bind(input.string_length)
                .bind(&input.string_encoding)
                .bind(input.raw_lo)
                .bind(input.raw_hi)
                .bind(input.eng_lo)
                .bind(input.eng_hi)
                .bind(&value.unit)
                .bind(input.decimals)
                .bind(input.enabled)
                .bind(value.writable)
                .bind(&input.tag_kind)
                .bind(&input.expression)
                .bind(input.retain)
                .bind(*id);
            if let Some(revision) = input.expected_revision {
                query = query.bind(revision);
            }
            let row = query
                .fetch_one(&mut *connection)
                .await
                .map_err(map_tag_write_error)?;
            updated.push(row);
        }

        Ok(BatchTagUpdateOutcome::Valid {
            count: updated.len(),
            tags: Some(updated),
        })
    }

    pub async fn delete(&self, id: i64) -> Result<(), BantoError> {
        let result = sqlx::query("DELETE FROM tags WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(banto_storage::storage_error)?;
        if result.rows_affected() == 0 {
            return Err(BantoError::NotFound {
                resource: RESOURCE.to_string(),
                id: id.to_string(),
            });
        }
        Ok(())
    }

    /// Transaction-compatible counterpart of [`Self::delete`].
    pub async fn delete_tx(
        &self,
        connection: &mut SqliteConnection,
        id: i64,
    ) -> Result<(), BantoError> {
        let result = sqlx::query("DELETE FROM tags WHERE id = ?")
            .bind(id)
            .execute(&mut *connection)
            .await
            .map_err(banto_storage::storage_error)?;
        if result.rows_affected() == 0 {
            return Err(BantoError::NotFound {
                resource: RESOURCE.to_string(),
                id: id.to_string(),
            });
        }
        Ok(())
    }

    /// Delete a batch of existing tags using a caller-owned SQLite
    /// transaction (T19 S2-c1, UX-37 一括削除) - the delete-side counterpart
    /// of [`Self::create_batch_tx`]/[`Self::update_batch_tx`], following the
    /// same two-phase all-or-nothing shape: a read-only validation pass first
    /// (so an `Invalid` outcome never leaves a partial delete behind), then,
    /// only if every id is clean, delete every row on the same connection.
    ///
    /// **This method intentionally applies no delete semantics beyond what
    /// [`Self::delete_tx`] already applies per id.** See this type's own doc
    /// comment ("No delete guard is needed here ... nothing in this crate
    /// references a `tags` row by id") and [`Self::delete`]/[`Self::delete_tx`]
    /// themselves: today a tag can be deleted even while a `computed` tag's
    /// `expression` still names it (that reference is a free-form string
    /// resolved at collector-rebuild time by `banto_expr`, not a DB-level
    /// foreign key, so nothing here or in the single-row path checks it).
    /// Design decision (T19 S2-c1, 2026-09-03): keep this batch entry point's
    /// rejection surface identical to the single-row entry point's rather
    /// than inventing a new guard the single-row path does not also enforce.
    /// Inventing one here would make deleting one-by-one and deleting via
    /// this method behave differently for the exact same rows, which is a
    /// worse surprise than the pre-existing (and unchanged) dangling-reference
    /// behavior itself.
    ///
    /// Two failure modes are collected as row-indexed field errors instead of
    /// aborting the whole call early (same "report every row's problem in
    /// one response" style as `create_batch_tx`/`update_batch_tx`):
    ///
    /// - an `id` that does not resolve to any row (`"id"` field error,
    ///   `"見つかりません"` - the same case [`Self::delete_tx`] reports as
    ///   [`BantoError::NotFound`] for a single id),
    /// - an `id` repeated more than once within `ids` itself (`"id"` field
    ///   error) - every occurrence is flagged, not just the second one
    ///   onward (same style as the intra-batch duplicate-name checks in
    ///   `create_batch_tx`/`update_batch_tx`). Rejected rather than silently
    ///   deduplicated: a caller building a confirmation UI around "N件削除"
    ///   should never see fewer rows actually deleted than the count it
    ///   showed the user.
    ///
    /// `ids` empty returns `Valid { count: 0 }` immediately - nothing to
    /// validate, nothing to delete (mirrors `create_batch_tx`'s handling of
    /// an empty `inputs` slice, modulo that method going through its
    /// row-error machinery first; here there is nothing to iterate at all).
    pub async fn delete_batch_tx(
        &self,
        connection: &mut SqliteConnection,
        ids: &[i64],
    ) -> Result<BatchTagDeleteOutcome, BantoError> {
        if ids.is_empty() {
            return Ok(BatchTagDeleteOutcome::Valid { count: 0 });
        }

        let mut row_errors: Vec<Vec<FieldError>> = vec![Vec::new(); ids.len()];

        // Intra-batch duplicate ids: flag every occurrence (not just the
        // second one onward), same intent as create_batch_tx's/
        // update_batch_tx's duplicate-name checks, but computed in O(n)
        // instead of their O(n^2) `Vec::contains` scan - a batch has no
        // upper size limit, and an authenticated editor sending many
        // repeated ids would otherwise make this quadratic. First pass
        // finds which ids repeat at all (`HashSet`); second pass flags
        // every index whose id is in that set, which naturally visits
        // indices in ascending order.
        let mut seen_ids: HashSet<i64> = HashSet::new();
        let mut dupe_ids: HashSet<i64> = HashSet::new();
        for id in ids {
            if !seen_ids.insert(*id) {
                dupe_ids.insert(*id);
            }
        }
        for (index, id) in ids.iter().enumerate() {
            if dupe_ids.contains(id) {
                row_errors[index].push(FieldError {
                    field: "id".to_string(),
                    message: "リクエスト内で id が重複しています".to_string(),
                });
            }
        }

        // Existing-row check - one query for every target id, mirrors
        // update_batch_tx's existing-revisions snapshot (read-only, no
        // writes yet).
        let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new("SELECT id FROM tags WHERE id IN (");
        let mut separated = qb.separated(", ");
        for id in ids {
            separated.push_bind(*id);
        }
        qb.push(")");
        let existing_ids: HashSet<i64> = qb
            .build_query_scalar()
            .fetch_all(&mut *connection)
            .await
            .map_err(banto_storage::storage_error)?
            .into_iter()
            .collect();
        for (index, id) in ids.iter().enumerate() {
            if !existing_ids.contains(id) {
                row_errors[index].push(FieldError {
                    field: "id".to_string(),
                    message: "見つかりません".to_string(),
                });
            }
        }

        let errors: Vec<BatchTagDeleteError> = row_errors
            .into_iter()
            .enumerate()
            .filter(|(_, field_errors)| !field_errors.is_empty())
            .map(|(index, field_errors)| BatchTagDeleteError {
                index,
                id: ids[index],
                field_errors,
            })
            .collect();
        if !errors.is_empty() {
            return Ok(BatchTagDeleteOutcome::Invalid(errors));
        }

        // Every id validated (exists, no duplicates) - safe to delete one by
        // one on the same connection/transaction.
        for id in ids {
            let result = sqlx::query("DELETE FROM tags WHERE id = ?")
                .bind(id)
                .execute(&mut *connection)
                .await
                .map_err(banto_storage::storage_error)?;
            if result.rows_affected() == 0 {
                // Should not happen - the existence snapshot above just saw
                // this id on the very same connection/transaction. Treated as
                // a plain Err (caller rolls back the whole transaction)
                // rather than a row-indexed Invalid, mirroring the "DB-level
                // failure surfacing only at write time" race window
                // create_batch_tx/update_batch_tx already accept and document.
                return Err(BantoError::NotFound {
                    resource: RESOURCE.to_string(),
                    id: id.to_string(),
                });
            }
        }

        Ok(BatchTagDeleteOutcome::Valid { count: ids.len() })
    }

    /// Validate and insert a batch using a caller-owned SQLite transaction.
    /// Unlike [`Self::create_batch`], this method never starts or commits a
    /// transaction itself: the caller can inspect the resulting registry on
    /// the same connection and then commit or roll back the whole proposal.
    pub async fn create_batch_tx(
        &self,
        connection: &mut SqliteConnection,
        inputs: &[TagInput],
    ) -> Result<BatchTagOutcome, BantoError> {
        let mut row_errors: Vec<Vec<FieldError>> = vec![Vec::new(); inputs.len()];
        let mut validated: Vec<Option<ValidatedTag>> = Vec::with_capacity(inputs.len());
        // #383 段階3 P4 / R2a-2a: Hub の外部名・push のキー（行ごと。バッチ内の重複を下で調べる）。
        let mut hub_rows: Vec<Option<UniqueAddress>> = vec![None; inputs.len()];

        let rules = self.rules();
        for (index, input) in inputs.iter().enumerate() {
            match validate_tag_input(input, rules) {
                Ok(value) => validated.push(Some(value)),
                Err(BantoError::Validation { field_errors }) => {
                    row_errors[index].extend(field_errors);
                    validated.push(None);
                }
                Err(other) => return Err(other),
            }
            // See update_batch_tx: with a registry, placement only for valid rows.
            if rules == AddressRules::Registry && validated[index].is_none() {
                continue;
            }
            match validate_tag_kind_placement_tx(
                connection,
                self.registry.as_deref(),
                self.accept_hub_connections,
                input,
                None,
            )
            .await
            {
                Ok(placement) => {
                    hub_rows[index] = placement.unique;
                    if let Some(value) = validated[index].as_mut() {
                        value.address = placement.address;
                    }
                }
                Err(BantoError::Validation { field_errors }) => {
                    row_errors[index].extend(field_errors)
                }
                Err(other) => return Err(other),
            }
        }

        for index in duplicate_unique_addresses(&hub_rows) {
            let message = hub_rows[index].as_ref().map_or(
                DUPLICATE_HUB_ADDRESS_IN_BATCH,
                UniqueAddress::duplicate_in_batch_message,
            );
            row_errors[index].push(FieldError {
                field: "address".to_string(),
                message: message.to_string(),
            });
        }

        // Keyed by (collection_group_id, name), not name alone - see
        // update_batch_tx's identical comment above (migration 0011,
        // 2026-08-31 オーナー決定: `tags.name` はグループ内一意).
        let mut first_seen: HashMap<(i64, &str), usize> = HashMap::new();
        let mut batch_dupe_indices = Vec::new();
        for (index, input) in inputs.iter().enumerate() {
            let Some(value) = &validated[index] else {
                continue;
            };
            let key = (input.collection_group_id, value.name.as_str());
            match first_seen.get(&key) {
                Some(&first) => {
                    if !batch_dupe_indices.contains(&first) {
                        batch_dupe_indices.push(first);
                    }
                    batch_dupe_indices.push(index);
                }
                None => {
                    first_seen.insert(key, index);
                }
            }
        }
        for index in batch_dupe_indices {
            row_errors[index].push(FieldError {
                field: "name".to_string(),
                message: "リクエスト内の他の行と名前が重複しています".to_string(),
            });
        }

        // Existing-tag lookup keyed by (collection_group_id, name) - a plain
        // `HashSet<String>` of names would treat "same name, different
        // group" as a collision even though it is not one under
        // UNIQUE(collection_group_id, name) (migration 0011).
        let candidate_names: Vec<&str> = validated
            .iter()
            .filter_map(|value| value.as_ref().map(|value| value.name.as_str()))
            .collect();
        if !candidate_names.is_empty() {
            let mut qb: QueryBuilder<Sqlite> =
                QueryBuilder::new("SELECT collection_group_id, name FROM tags WHERE name IN (");
            let mut separated = qb.separated(", ");
            for name in &candidate_names {
                separated.push_bind(*name);
            }
            qb.push(")");
            let existing: Vec<(i64, String)> = qb
                .build_query_as()
                .fetch_all(&mut *connection)
                .await
                .map_err(banto_storage::storage_error)?;
            let existing_group_names: HashSet<(i64, String)> = existing.into_iter().collect();
            for (index, input) in inputs.iter().enumerate() {
                let Some(value) = &validated[index] else {
                    continue;
                };
                if existing_group_names.contains(&(input.collection_group_id, value.name.clone())) {
                    row_errors[index].push(FieldError {
                        field: "name".to_string(),
                        message: NAME_ALREADY_USED_IN_GROUP.to_string(),
                    });
                }
            }
        }

        // #1303: 収集グループの列の上限（グループごとの合計）。
        let capacity_rows: Vec<(i64, bool, Option<i64>)> = inputs
            .iter()
            .map(|input| {
                (
                    input.collection_group_id,
                    counts_toward_group_capacity(input),
                    None,
                )
            })
            .collect();
        for (index, error) in
            group_capacity_errors_tx(connection, &capacity_rows, MAX_COLLECTED_TAGS_PER_GROUP)
                .await?
                .into_iter()
                .enumerate()
        {
            row_errors[index].extend(error);
        }

        let errors: Vec<BatchTagError> = row_errors
            .into_iter()
            .enumerate()
            .filter(|(_, field_errors)| !field_errors.is_empty())
            .map(|(index, field_errors)| BatchTagError {
                index,
                field_errors,
            })
            .collect();
        if !errors.is_empty() {
            return Ok(BatchTagOutcome::Invalid(errors));
        }

        let mut created = Vec::with_capacity(inputs.len());
        let sql = insert_tag_sql();
        for (input, value) in inputs.iter().zip(validated.iter()) {
            let value = value
                .as_ref()
                .expect("all batch rows were validated before insertion");
            // AssertSqlSafe: insert_tag_sql() が返す固定文字列を、行ごとに
            // 使い回しているだけ（外部入力は含まれない）。
            let row = sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(&value.name)
                .bind(&input.comment)
                .bind(input.collection_group_id)
                .bind(&value.address)
                .bind(&input.data_type)
                .bind(input.string_length)
                .bind(&input.string_encoding)
                .bind(input.raw_lo)
                .bind(input.raw_hi)
                .bind(input.eng_lo)
                .bind(input.eng_hi)
                .bind(&value.unit)
                .bind(input.decimals)
                .bind(input.enabled)
                .bind(value.writable)
                .bind(&input.tag_kind)
                .bind(&input.expression)
                .bind(input.retain)
                .fetch_one(&mut *connection)
                .await
                .map_err(map_tag_write_error)?;
            created.push(row);
        }

        Ok(BatchTagOutcome::Valid {
            count: created.len(),
            tags: Some(created),
        })
    }

    /// Bulk create - T11-1 (docs/archive/ux-plan.md §3): the shared foundation both
    /// continuous registration and CSV import (T11-2) build on. Calling
    /// [`TagService::create`] `n` times would (a) be all-or-nothing only at
    /// the row level, leaving a partially-applied registry on a mid-batch
    /// failure, and (b) force the caller to rebuild the collector once per
    /// row (design: "1件ずつ POST を繰り返すと T7 の部分再構成がタグ追加の
    /// たびに走る（100点で100回）"). This method instead:
    ///
    /// 1. Validates every row ([`validate_tag_input`] +
    ///    [`validate_tag_kind_placement`]), collecting **every** row's
    ///    errors rather than stopping at the first (design: "行番号付き
    ///    エラー一覧").
    /// 2. Detects duplicate `name`s, both within the batch itself and
    ///    against already-persisted tags (design: "重複名(リクエスト内・
    ///    既存タグとの両方)も検証で検出").
    /// 3. If step 1 or 2 found anything, returns [`BatchTagOutcome::Invalid`]
    ///    and writes nothing at all, `dry_run` or not (design: "1件でも
    ///    エラーがあれば全体を拒否") - the caller does not need to re-check
    ///    this itself.
    /// 4. Otherwise, if `dry_run`, returns [`BatchTagOutcome::Valid`] with
    ///    `tags: None` - nothing was written, the caller only wanted to know
    ///    the batch *would* succeed (the continuous-registration preview,
    ///    and later T11-2's CSV dry-run step).
    /// 5. Otherwise, inserts every row in **one** `sqlx` transaction (design:
    ///    "単一トランザクションで全件 INSERT") and returns the persisted
    ///    rows in request order.
    ///
    /// This method never touches the collector - same as every other
    /// `TagService` method, rebuilding is the caller's job. The intended
    /// caller (`apps/banto-hub/core/src/rest.rs`'s `POST /api/tags/batch`)
    /// calls [`crate::plc_connection::PlcConnectionService`]'s sibling hub
    /// type (`CollectorManager::apply_run`) exactly once after a
    /// `Valid { tags: Some(_), .. }` result, never per row.
    ///
    /// A DB-level failure surfacing only at INSERT time (e.g. a `name` that
    /// became a duplicate, or a `collection_group_id` that stopped existing,
    /// between this method's own validation queries and the transaction
    /// below) is the one case this method cannot report per-row: it rolls
    /// the transaction back (nothing is written, all-or-nothing still holds)
    /// but surfaces as a plain `Err(BantoError::Validation)` with a single,
    /// unindexed `FieldError` rather than a `BatchTagOutcome::Invalid` entry.
    /// This is an accepted, intentionally-unhandled race window (judgment
    /// call, T11-1, 2026-08-07): closing it would require holding a
    /// transaction open across the whole validation pass, which would
    /// serialize every batch/CRUD write against every other one for the
    /// duration of a potentially large batch's validation queries - worse in
    /// practice than the rare surprise of a generic error message on an
    /// actual concurrent conflict.
    ///
    /// **Registry mode** ([`Self::with_registry`], design §3.2, owner review
    /// of #782): the validation above cannot be allowed to run outside the
    /// write transaction, because each row is parsed by the driver of its
    /// group's connection and another writer could change that protocol
    /// before the insert. So the whole call - validation, duplicate checks
    /// and insert - is one `BEGIN IMMEDIATE` transaction around
    /// [`Self::create_batch_tx`]. An `Invalid` outcome or an error drops
    /// (rolls back) it; a `dry_run` runs the same pass and rolls back even a
    /// `Valid` one, returning `tags: None`. This closes the race window
    /// described above for registry mode (at the price of holding the write
    /// lock during validation, which is the point); the legacy
    /// ([`Self::new`]) path is unchanged.
    pub async fn create_batch(
        &self,
        inputs: Vec<TagInput>,
        dry_run: bool,
    ) -> Result<BatchTagOutcome, BantoError> {
        if self.registry.is_some() {
            let mut tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(banto_storage::storage_error)?;
            let outcome = self.create_batch_tx(&mut tx, &inputs).await?;
            return match outcome {
                BatchTagOutcome::Valid { count, .. } if dry_run => {
                    let _ = tx.rollback().await;
                    Ok(BatchTagOutcome::Valid { count, tags: None })
                }
                BatchTagOutcome::Valid { .. } => {
                    tx.commit().await.map_err(banto_storage::storage_error)?;
                    Ok(outcome)
                }
                invalid @ BatchTagOutcome::Invalid(_) => {
                    let _ = tx.rollback().await;
                    Ok(invalid)
                }
            };
        }
        let mut row_errors: Vec<Vec<FieldError>> = vec![Vec::new(); inputs.len()];
        let mut validated: Vec<Option<ValidatedTag>> = Vec::with_capacity(inputs.len());
        // #383 段階3 P4 / R2a-2a: Hub の外部名・push のキー（行ごと。バッチ内の重複を下で調べる）。
        let mut hub_rows: Vec<Option<UniqueAddress>> = vec![None; inputs.len()];

        let rules = self.rules();
        for (index, input) in inputs.iter().enumerate() {
            match validate_tag_input(input, rules) {
                Ok(v) => validated.push(Some(v)),
                Err(BantoError::Validation { field_errors }) => {
                    row_errors[index].extend(field_errors);
                    validated.push(None);
                }
                Err(other) => return Err(other),
            }
            // See update_batch_tx: with a registry, placement only for valid rows.
            if rules == AddressRules::Registry && validated[index].is_none() {
                continue;
            }
            match validate_tag_kind_placement(&self.pool, input, None).await {
                Ok(placement) => {
                    hub_rows[index] = placement.unique;
                    if let Some(value) = validated[index].as_mut() {
                        value.address = placement.address;
                    }
                }
                Err(BantoError::Validation { field_errors }) => {
                    row_errors[index].extend(field_errors)
                }
                Err(other) => return Err(other),
            }
        }

        for index in duplicate_unique_addresses(&hub_rows) {
            let message = hub_rows[index].as_ref().map_or(
                DUPLICATE_HUB_ADDRESS_IN_BATCH,
                UniqueAddress::duplicate_in_batch_message,
            );
            row_errors[index].push(FieldError {
                field: "address".to_string(),
                message: message.to_string(),
            });
        }

        // Intra-batch duplicates: every index sharing a name with another
        // index gets flagged, not just the "later" occurrence - a preview/
        // CSV row list is easier to fix when every offending line is marked.
        // Keyed by (collection_group_id, name), not name alone - see
        // update_batch_tx's identical comment for why (migration 0011,
        // 2026-08-31 オーナー決定: `tags.name` はグループ内一意).
        let mut first_seen: HashMap<(i64, &str), usize> = HashMap::new();
        let mut batch_dupe_indices: Vec<usize> = Vec::new();
        for (index, input) in inputs.iter().enumerate() {
            let Some(v) = &validated[index] else { continue };
            let key = (input.collection_group_id, v.name.as_str());
            match first_seen.get(&key) {
                Some(&first) => {
                    if !batch_dupe_indices.contains(&first) {
                        batch_dupe_indices.push(first);
                    }
                    batch_dupe_indices.push(index);
                }
                None => {
                    first_seen.insert(key, index);
                }
            }
        }
        for index in batch_dupe_indices {
            row_errors[index].push(FieldError {
                field: "name".to_string(),
                message: "リクエスト内の他の行と名前が重複しています".to_string(),
            });
        }

        // Duplicates against already-persisted tags: one query covering
        // every syntactically-valid name in the batch, matched by
        // (collection_group_id, name) - a plain name-only HashSet would
        // treat "same name, different group" as a collision even though it
        // is not one under UNIQUE(collection_group_id, name) (migration
        // 0011).
        let candidate_names: Vec<&str> = validated
            .iter()
            .filter_map(|v| v.as_ref().map(|v| v.name.as_str()))
            .collect();
        if !candidate_names.is_empty() {
            let mut qb: QueryBuilder<Sqlite> =
                QueryBuilder::new("SELECT collection_group_id, name FROM tags WHERE name IN (");
            let mut separated = qb.separated(", ");
            for name in &candidate_names {
                separated.push_bind(*name);
            }
            qb.push(")");
            let existing: Vec<(i64, String)> = qb
                .build_query_as()
                .fetch_all(&self.pool)
                .await
                .map_err(banto_storage::storage_error)?;
            let existing_group_names: HashSet<(i64, String)> = existing.into_iter().collect();
            for (index, input) in inputs.iter().enumerate() {
                let Some(v) = &validated[index] else { continue };
                if existing_group_names.contains(&(input.collection_group_id, v.name.clone())) {
                    row_errors[index].push(FieldError {
                        field: "name".to_string(),
                        message: NAME_ALREADY_USED_IN_GROUP.to_string(),
                    });
                }
            }
        }

        // #1303: 収集グループの列の上限（グループごとの合計）。
        let capacity_rows: Vec<(i64, bool, Option<i64>)> = inputs
            .iter()
            .map(|input| {
                (
                    input.collection_group_id,
                    counts_toward_group_capacity(input),
                    None,
                )
            })
            .collect();
        // #1303: 数え終えたら接続を返す（この後の挿入のトランザクションが別の接続を取るので、
        // 借りたままだと接続 1 本のプールで待ち切れずに失敗する）。
        let capacity_errors = {
            let mut capacity_conn = self
                .pool
                .acquire()
                .await
                .map_err(banto_storage::storage_error)?;
            group_capacity_errors_tx(
                &mut capacity_conn,
                &capacity_rows,
                MAX_COLLECTED_TAGS_PER_GROUP,
            )
            .await?
        };
        for (index, error) in capacity_errors.into_iter().enumerate() {
            row_errors[index].extend(error);
        }

        let errors: Vec<BatchTagError> = row_errors
            .into_iter()
            .enumerate()
            .filter(|(_, field_errors)| !field_errors.is_empty())
            .map(|(index, field_errors)| BatchTagError {
                index,
                field_errors,
            })
            .collect();
        if !errors.is_empty() {
            return Ok(BatchTagOutcome::Invalid(errors));
        }

        if dry_run {
            return Ok(BatchTagOutcome::Valid {
                count: inputs.len(),
                tags: None,
            });
        }

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(banto_storage::storage_error)?;
        let mut created = Vec::with_capacity(inputs.len());
        let sql = insert_tag_sql();
        for (input, validated) in inputs.iter().zip(validated.iter()) {
            let validated = validated.as_ref().expect(
                "every row validated Ok in the pass above (errors would have returned already)",
            );
            // AssertSqlSafe: insert_tag_sql() が返す固定文字列を、行ごとに
            // 使い回しているだけ（外部入力は含まれない）。
            let row = sqlx::query_as::<_, Tag>(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(&validated.name)
                .bind(&input.comment)
                .bind(input.collection_group_id)
                .bind(&validated.address)
                .bind(&input.data_type)
                .bind(input.string_length)
                .bind(&input.string_encoding)
                .bind(input.raw_lo)
                .bind(input.raw_hi)
                .bind(input.eng_lo)
                .bind(input.eng_hi)
                .bind(&validated.unit)
                .bind(input.decimals)
                .bind(input.enabled)
                .bind(validated.writable)
                .bind(&input.tag_kind)
                .bind(&input.expression)
                .bind(input.retain)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_tag_write_error)?;
            created.push(row);
        }
        tx.commit().await.map_err(banto_storage::storage_error)?;

        Ok(BatchTagOutcome::Valid {
            count: created.len(),
            tags: Some(created),
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tag_kind_builds_the_driver_api_kind() {
        use banto_driver_api::{DataType, StringEncoding, TagKind};
        for name in NUMERIC_DATA_TYPES {
            assert_eq!(
                tag_kind(name, None, "utf8"),
                Some(TagKind::numeric(DataType::parse(name).unwrap())),
                "{name}"
            );
        }
        // The string columns are ignored for a numeric type.
        assert_eq!(
            tag_kind("u16", Some(999), "bogus"),
            Some(TagKind::numeric(DataType::U16))
        );
        assert_eq!(
            tag_kind("string", Some(16), "utf8"),
            Some(TagKind::string(16, StringEncoding::Utf8))
        );
        assert_eq!(
            tag_kind("string", Some(128), "shift_jis"),
            Some(TagKind::string(128, StringEncoding::ShiftJis))
        );
        for (data_type, len, enc) in [
            ("float", None, "utf8"),
            ("", None, "utf8"),
            ("U16", None, "utf8"),
            ("string", None, "utf8"),
            ("string", Some(0), "utf8"),
            ("string", Some(129), "utf8"),
            ("string", Some(-1), "utf8"),
            ("string", Some(70_000), "utf8"),
            ("string", Some(8), "ascii"),
        ] {
            assert_eq!(
                tag_kind(data_type, len, enc),
                None,
                "{data_type} {len:?} {enc}"
            );
        }
        // Every vocabulary entry is accepted (a new type added to the
        // vocabulary without a kind would fail here).
        for name in ALLOWED_DATA_TYPES {
            assert!(tag_kind(name, Some(1), "utf8").is_some(), "{name}");
        }
    }

    use super::*;
    use crate::collection_group::{CollectionGroupInput, CollectionGroupService};
    use crate::migrate;
    use crate::plc_connection::{PlcConnectionInput, PlcConnectionService};
    use banto_core::{FilterOp, FilterState, Pagination, SortDirection, SortState};
    use serde_json::json;

    async fn setup() -> (TagService, i64) {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        setup_on(pool).await
    }

    async fn setup_on(pool: SqlitePool) -> (TagService, i64) {
        migrate(&pool).await.expect("migrate");

        let plc_svc = PlcConnectionService::new(pool.clone());
        let conn = plc_svc
            .create(PlcConnectionInput {
                name: "PLC1".to_string(),
                protocol: "modbus-tcp".to_string(),
                host: "10.0.0.1".to_string(),
                port: 502,
                unit_id: 1,
                enabled: true,
                simulation: false,

                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .unwrap();

        let group_svc = CollectionGroupService::new(pool.clone());
        let group = group_svc
            .create(CollectionGroupInput {
                name: "Group1".to_string(),
                plc_connection_id: conn.id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap();

        (TagService::new(pool), group.id)
    }

    fn sample_input(name: &str, collection_group_id: i64) -> TagInput {
        TagInput {
            comment: None,
            name: name.to_string(),
            collection_group_id,
            address: "40001".to_string(),
            data_type: "i16".to_string(),
            string_length: None,
            string_encoding: default_string_encoding(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: None,
            decimals: 0,
            enabled: true,
            writable: false,
            tag_kind: PLC_TAG_KIND.to_string(),
            expression: None,
            retain: false,
            expected_revision: None,
        }
    }

    // --- #1303: 収集グループの列の上限 ---------------------------------

    async fn second_group(svc: &TagService) -> i64 {
        CollectionGroupService::new(svc.pool.clone())
            .create(CollectionGroupInput {
                name: "OtherGroup".to_string(),
                plc_connection_id: PlcConnectionService::new(svc.pool.clone())
                    .list(ListParams::default())
                    .await
                    .unwrap()
                    .rows[0]
                    .id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap()
            .id
    }

    async fn fill_group(svc: &TagService, group_id: i64, count: usize) {
        let inputs: Vec<TagInput> = (0..count)
            .map(|i| sample_input(&format!("Fill{i}"), group_id))
            .collect();
        match svc.create_batch(inputs, false).await.unwrap() {
            BatchTagOutcome::Valid { count: n, .. } => assert_eq!(n, count),
            BatchTagOutcome::Invalid(errors) => panic!("fill failed: {errors:?}"),
        }
    }

    fn assert_capacity_error(err: BantoError) {
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "collectionGroupId");
                assert!(
                    field_errors[0].message.contains("1999"),
                    "{}",
                    field_errors[0].message
                );
                assert!(
                    field_errors[0].message.contains("Group1")
                        || field_errors[0].message.contains("OtherGroup"),
                    "{}",
                    field_errors[0].message
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn group_accepts_exactly_the_limit_and_rejects_one_more() {
        let (svc, group_id) = setup().await;
        fill_group(&svc, group_id, MAX_COLLECTED_TAGS_PER_GROUP - 1).await;
        // 1999 本目は通る。
        let last = svc
            .create(sample_input("Last", group_id))
            .await
            .expect("1999th tag");
        // 2000 本目は断る。
        assert_capacity_error(
            svc.create(sample_input("TooMany", group_id))
                .await
                .unwrap_err(),
        );
        // 無効なタグ・文字列のタグは列にならないので通る。
        let mut disabled = sample_input("Disabled", group_id);
        disabled.enabled = false;
        let disabled = svc.create(disabled).await.expect("disabled tag");
        let mut string_tag = sample_input("Str", group_id);
        string_tag.data_type = STRING_DATA_TYPE.to_string();
        string_tag.string_length = Some(8);
        svc.create(string_tag).await.expect("string tag");
        // 同じグループの中の更新は本数が変わらないので通る。
        let mut renamed = sample_input("Last2", group_id);
        renamed.expected_revision = Some(last.revision);
        svc.update(last.id, renamed)
            .await
            .expect("same-group update");
        // 満杯のグループで無効→有効にすると断る。
        let mut enable = sample_input("Disabled", group_id);
        enable.expected_revision = Some(disabled.revision);
        assert_capacity_error(svc.update(disabled.id, enable).await.unwrap_err());
    }

    #[tokio::test]
    async fn batch_create_crossing_the_limit_is_rejected_per_row() {
        let (svc, group_id) = setup().await;
        fill_group(&svc, group_id, MAX_COLLECTED_TAGS_PER_GROUP - 1).await;
        let two = vec![sample_input("B1", group_id), sample_input("B2", group_id)];
        match svc.create_batch(two.clone(), false).await.unwrap() {
            BatchTagOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 2);
                assert!(errors.iter().all(|e| e
                    .field_errors
                    .iter()
                    .any(|f| f.field == "collectionGroupId")));
            }
            BatchTagOutcome::Valid { .. } => panic!("must be rejected"),
        }
        // 何も書かれていない。1 本なら通る。
        assert!(matches!(
            svc.create_batch(two[..1].to_vec(), false).await.unwrap(),
            BatchTagOutcome::Valid { count: 1, .. }
        ));
    }

    /// #1303: 接続 1 本のプールで、容量の数えが接続を返してから挿入が始まること。
    /// 借りたままだと挿入の `begin` が接続を待ち続けて（ここでは 2 秒で）失敗する。
    #[tokio::test]
    async fn batch_create_with_a_single_connection_pool_does_not_wait_for_itself() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_secs(2))
            .idle_timeout(None)
            .max_lifetime(None)
            .connect("sqlite::memory:")
            .await
            .expect("single-connection pool");
        let (svc, group_id) = setup_on(pool).await;
        let rows = vec![sample_input("One", group_id), sample_input("Two", group_id)];
        assert!(matches!(
            svc.create_batch(rows, false).await.expect("batch create"),
            BatchTagOutcome::Valid { count: 2, .. }
        ));
    }

    #[tokio::test]
    async fn moving_a_tag_into_a_full_group_is_rejected() {
        let (svc, group_id) = setup().await;
        let other = second_group(&svc).await;
        fill_group(&svc, group_id, MAX_COLLECTED_TAGS_PER_GROUP).await;
        let tag = svc.create(sample_input("Mover", other)).await.unwrap();

        // 1 本の更新。
        let mut moved = sample_input("Mover", group_id);
        moved.expected_revision = Some(tag.revision);
        assert_capacity_error(svc.update(tag.id, moved.clone()).await.unwrap_err());

        // 一括更新（旧グループ → 満杯のグループ）。
        let mut tx = svc.pool.begin().await.unwrap();
        let outcome = svc
            .update_batch_tx(&mut tx, &[(tag.id, moved)])
            .await
            .unwrap();
        match outcome {
            BatchTagUpdateOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1);
                assert_eq!(errors[0].field_errors[0].field, "collectionGroupId");
            }
            BatchTagUpdateOutcome::Valid { .. } => panic!("must be rejected"),
        }
        drop(tx);

        // 満杯のグループの中の一括更新（名前だけ）は通る。
        let fills = svc
            .list(ListParams::default())
            .await
            .unwrap()
            .rows
            .into_iter()
            .filter(|t| t.collection_group_id == group_id)
            .take(2)
            .collect::<Vec<_>>();
        let updates: Vec<(i64, TagInput)> = fills
            .iter()
            .map(|t| (t.id, sample_input(&format!("{}x", t.name), group_id)))
            .collect();
        let mut tx = svc.pool.begin().await.unwrap();
        assert!(matches!(
            svc.update_batch_tx(&mut tx, &updates).await.unwrap(),
            BatchTagUpdateOutcome::Valid { count: 2, .. }
        ));
    }

    // --- CRUD round trip -----------------------------------------------

    #[tokio::test]
    async fn create_then_get_round_trips() {
        let (svc, group_id) = setup().await;
        let created = svc
            .create(sample_input("Tag1", group_id))
            .await
            .expect("create should succeed");
        assert_eq!(created.name, "Tag1");
        assert_eq!(created.collection_group_id, group_id);
        assert_eq!(created.address, "40001");
        assert_eq!(created.data_type, "i16");
        assert_eq!(created.decimals, 0);
        assert!(created.enabled);
        assert_eq!(created.scaling(), None);

        let fetched = svc.get(created.id).await.expect("get should succeed");
        assert_eq!(fetched, created);
    }

    #[tokio::test]
    async fn comments_round_trip_for_every_tag_kind_and_survive_unrelated_updates() {
        let (svc, plc_group) = setup().await;
        let calc_group = virtual_group(&svc.pool, CALC_CONNECTION_NAME).await;
        let mem_group = virtual_group(&svc.pool, MEM_CONNECTION_NAME).await;
        let db_group = postgres_group(&svc.pool).await;
        let cases = [
            (PLC_TAG_KIND, plc_group, "40001"),
            (COMPUTED_TAG_KIND, calc_group, ""),
            (INTERNAL_TAG_KIND, mem_group, ""),
            (DB_TAG_KIND, db_group, "rate"),
        ];
        for (kind, group, address) in cases {
            let mut input = sample_input(kind, group);
            input.tag_kind = kind.to_string();
            input.address = address.to_string();
            if kind == COMPUTED_TAG_KIND {
                input.expression = Some("1 + 2".to_string());
            }
            if kind == DB_TAG_KIND {
                input.data_type = "f32".to_string();
            }
            let comment = format!("設備の説明: {kind}\n<script>alert(1)</script>");
            input.comment = Some(comment.clone());
            let created = svc
                .create(input.clone())
                .await
                .expect("create with comment");
            assert_eq!(created.comment, comment);
            assert_eq!(svc.get(created.id).await.unwrap().comment, comment);
            assert_eq!(serde_json::to_value(&created).unwrap()["comment"], comment);

            input.comment = None;
            input.enabled = false;
            let updated = svc
                .update(created.id, input.clone())
                .await
                .expect("update without comment");
            assert_eq!(updated.comment, comment);
            let reloaded = TagService::new(svc.pool.clone());
            assert_eq!(reloaded.get(created.id).await.unwrap().comment, comment);

            input.comment = Some(String::new());
            assert_eq!(svc.update(created.id, input).await.unwrap().comment, "");
        }
    }

    #[tokio::test]
    async fn comment_length_uses_unicode_characters_and_old_payloads_stay_empty() {
        let (svc, group) = setup().await;
        let legacy: TagInput = serde_json::from_value(json!({
            "name": "legacy", "collection_group_id": group,
            "address": "40001", "data_type": "i16"
        }))
        .unwrap();
        let old = svc.create(legacy).await.unwrap();
        assert_eq!(old.comment, "");
        let mut old_json = serde_json::to_value(&old).unwrap();
        old_json.as_object_mut().unwrap().remove("comment");
        assert_eq!(serde_json::from_value::<Tag>(old_json).unwrap().comment, "");

        let mut input = sample_input("boundary", group);
        input.comment = Some("界".repeat(MAX_COMMENT_LEN));
        let saved = svc.create(input.clone()).await.unwrap();
        assert_eq!(saved.comment.chars().count(), MAX_COMMENT_LEN);
        input.comment = Some("界".repeat(MAX_COMMENT_LEN + 1));
        let err = svc.update(saved.id, input).await.unwrap_err();
        assert!(
            matches!(err, BantoError::Validation { field_errors } if field_errors.iter().any(|error| error.field == "comment"))
        );
        assert_eq!(svc.get(saved.id).await.unwrap().comment, saved.comment);
        assert!(sqlx::query("UPDATE tags SET comment = ? WHERE id = ?")
            .bind("界".repeat(MAX_COMMENT_LEN + 1))
            .bind(saved.id)
            .execute(&svc.pool)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn migration_adds_empty_comment_without_changing_old_rows_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tags.sqlite3");
        let pool = banto_storage::connect_sqlite(&path).await.unwrap();
        crate::migrate_to(&pool, 26).await.unwrap();
        let conn = PlcConnectionService::new(pool.clone())
            .create(PlcConnectionInput {
                name: "PLC1".to_string(),
                protocol: "modbus-tcp".to_string(),
                host: "10.0.0.1".to_string(),
                port: 502,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .unwrap();
        let group = CollectionGroupService::new(pool.clone())
            .create(CollectionGroupInput {
                name: "G1".to_string(),
                plc_connection_id: conn.id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type) VALUES ('old', ?, '40001', 'i16')",
        )
        .bind(group.id)
        .execute(&pool)
        .await
        .unwrap();
        migrate(&pool).await.unwrap();
        let before = TagService::new(pool.clone()).get(1).await.unwrap();
        assert_eq!(before.comment, "");
        assert_eq!(before.name, "old");
        assert_eq!(before.address, "40001");
        pool.close().await;

        let reopened = banto_storage::connect_sqlite(&path).await.unwrap();
        migrate(&reopened).await.unwrap();
        assert_eq!(TagService::new(reopened).get(1).await.unwrap(), before);
    }

    #[tokio::test]
    async fn create_trims_name_and_address() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("  Padded  ", group_id);
        input.address = "  40001  ".to_string();
        let created = svc.create(input).await.expect("create should succeed");
        assert_eq!(created.name, "Padded");
        assert_eq!(created.address, "40001");
    }

    #[tokio::test]
    async fn create_normalizes_whitespace_only_unit_to_none() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.unit = Some("   ".to_string());
        let created = svc.create(input).await.unwrap();
        assert_eq!(created.unit, None);
    }

    #[tokio::test]
    async fn create_trims_unit() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.unit = Some("  degC  ".to_string());
        let created = svc.create(input).await.unwrap();
        assert_eq!(created.unit.as_deref(), Some("degC"));
    }

    #[tokio::test]
    async fn get_missing_id_is_not_found() {
        let (svc, _group_id) = setup().await;
        let err = svc.get(999).await.unwrap_err();
        assert!(matches!(err, BantoError::NotFound { .. }));
    }

    #[tokio::test]
    async fn update_changes_fields() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Before", group_id)).await.unwrap();
        let mut input = sample_input("After", group_id);
        input.data_type = "f32".to_string();
        input.decimals = 2;
        let updated = svc.update(created.id, input).await.expect("update ok");
        assert_eq!(updated.name, "After");
        assert_eq!(updated.data_type, "f32");
        assert_eq!(updated.decimals, 2);
    }

    #[tokio::test]
    async fn update_missing_id_is_not_found() {
        let (svc, group_id) = setup().await;
        let err = svc
            .update(999, sample_input("X", group_id))
            .await
            .unwrap_err();
        assert!(
            matches!(err, BantoError::NotFound { resource, id } if resource == "tags" && id == "999")
        );
    }

    // --- T18-1: revision optimistic lock ---------------------------------

    #[tokio::test]
    async fn create_sets_revision_to_one() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Rev1", group_id)).await.unwrap();
        assert_eq!(created.revision, 1);
    }

    #[tokio::test]
    async fn update_without_expected_revision_still_advances_it() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Rev2", group_id)).await.unwrap();
        assert_eq!(created.revision, 1);

        let mut input = sample_input("Rev2b", group_id);
        input.expected_revision = None;
        let updated = svc
            .update(created.id, input)
            .await
            .expect("update without expected_revision should still succeed");
        assert_eq!(updated.revision, 2);
    }

    #[tokio::test]
    async fn update_with_matching_expected_revision_succeeds_and_advances_it() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Rev3", group_id)).await.unwrap();

        let mut input = sample_input("Rev3b", group_id);
        input.expected_revision = Some(created.revision);
        let updated = svc
            .update(created.id, input)
            .await
            .expect("update with the current revision should succeed");
        assert_eq!(updated.revision, 2);
    }

    /// [`TagService::update`] (the pool-taking, relay-wright-compatible
    /// method) folds a stale `expected_revision` into a plain
    /// `BantoError::Other` - see that method's doc comment for why it does
    /// not return [`TagUpdateError`].
    #[tokio::test]
    async fn update_with_stale_expected_revision_is_rejected_as_other() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Rev4", group_id)).await.unwrap();

        // Another session updates first, advancing revision to 2.
        let mut first = sample_input("Rev4-updated", group_id);
        first.expected_revision = Some(created.revision);
        svc.update(created.id, first)
            .await
            .expect("first update should succeed");

        // A caller still holding the original (now stale) revision=1 is
        // rejected instead of silently overwriting the row above.
        let mut stale = sample_input("Rev4-stale", group_id);
        stale.expected_revision = Some(created.revision);
        let err = svc.update(created.id, stale).await.unwrap_err();
        match err {
            BantoError::Other(message) => assert!(
                message.contains("再読込"),
                "expected a reload-and-retry message, got {message:?}"
            ),
            other => panic!("expected BantoError::Other, got {other:?}"),
        }

        // The row itself must reflect the first (successful) update, not
        // the rejected stale one - "他セッション更新を黙って上書きしない".
        let current = svc.get(created.id).await.unwrap();
        assert_eq!(current.name, "Rev4-updated");
        assert_eq!(current.revision, 2);
    }

    #[tokio::test]
    async fn update_tx_with_matching_expected_revision_succeeds_and_advances_it() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Rev5", group_id)).await.unwrap();

        let mut input = sample_input("Rev5b", group_id);
        input.expected_revision = Some(created.revision);
        let mut tx = svc.pool.begin().await.expect("begin tx");
        let updated = svc
            .update_tx(&mut tx, created.id, input)
            .await
            .expect("update_tx with the current revision should succeed");
        assert_eq!(updated.revision, 2);
        tx.commit().await.expect("commit");
    }

    /// The richer [`TagUpdateError::RevisionConflict`] path (hub's
    /// `update_tx`, unlike the pool `update` above): a stale
    /// `expected_revision` returns the tag's CURRENT row so the caller can
    /// hand it back to the client instead of just a generic error.
    #[tokio::test]
    async fn update_tx_with_stale_expected_revision_returns_revision_conflict_with_current_tag() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Rev6", group_id)).await.unwrap();

        let mut first = sample_input("Rev6-updated", group_id);
        first.expected_revision = Some(created.revision);
        let after_first = svc
            .update(created.id, first)
            .await
            .expect("first update should succeed");

        let mut stale = sample_input("Rev6-stale", group_id);
        stale.expected_revision = Some(created.revision); // the original (now stale) revision=1
        let mut tx = svc.pool.begin().await.expect("begin tx");
        let err = svc.update_tx(&mut tx, created.id, stale).await.unwrap_err();
        match err {
            TagUpdateError::RevisionConflict(current) => {
                assert_eq!(current.id, created.id);
                assert_eq!(current.name, "Rev6-updated");
                assert_eq!(current.revision, after_first.revision);
            }
            other => panic!("expected RevisionConflict, got {other:?}"),
        }
        tx.rollback().await.expect("rollback");
    }

    /// A deleted id with `expected_revision` set must still report plain
    /// `NotFound` (there is no "current row" to conflict against), not
    /// `RevisionConflict`.
    #[tokio::test]
    async fn update_tx_with_expected_revision_on_a_deleted_id_is_not_found() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Rev7", group_id)).await.unwrap();
        svc.delete(created.id).await.expect("delete should succeed");

        let mut input = sample_input("Rev7-gone", group_id);
        input.expected_revision = Some(created.revision);
        let mut tx = svc.pool.begin().await.expect("begin tx");
        let err = svc.update_tx(&mut tx, created.id, input).await.unwrap_err();
        assert!(matches!(
            err,
            TagUpdateError::Banto(BantoError::NotFound { resource, id })
                if resource == "tags" && id == created.id.to_string()
        ));
        tx.rollback().await.expect("rollback");
    }

    /// `update_checked`（プールを取る版）も、古い版は現在の行つきの
    /// `RevisionConflict`、削除済みの id は `NotFound` を返し、成功は確定する。
    #[tokio::test]
    async fn update_checked_reports_conflict_and_not_found_and_commits_success() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Rev8", group_id)).await.unwrap();

        let mut first = sample_input("Rev8-updated", group_id);
        first.expected_revision = Some(created.revision);
        let updated = svc
            .update_checked(created.id, first)
            .await
            .expect("current revision should succeed");
        assert_eq!(updated.revision, 2);
        assert_eq!(svc.get(created.id).await.unwrap().name, "Rev8-updated");

        let mut stale = sample_input("Rev8-stale", group_id);
        stale.expected_revision = Some(created.revision);
        match svc.update_checked(created.id, stale).await.unwrap_err() {
            TagUpdateError::RevisionConflict(current) => {
                assert_eq!(current.name, "Rev8-updated");
                assert_eq!(current.revision, 2);
            }
            other => panic!("expected RevisionConflict, got {other:?}"),
        }
        assert_eq!(svc.get(created.id).await.unwrap().name, "Rev8-updated");

        svc.delete(created.id).await.unwrap();
        let mut gone = sample_input("Rev8-gone", group_id);
        gone.expected_revision = Some(created.revision);
        assert!(matches!(
            svc.update_checked(created.id, gone).await.unwrap_err(),
            TagUpdateError::Banto(BantoError::NotFound { .. })
        ));
    }

    /// **BEGIN IMMEDIATE の回帰**（#527 レビュー）: ファイル DB（WAL）で、
    /// 別コネクションが書き込みを保持している間に `update_checked` を始め、
    /// そのコネクションがコミットしても成功すること。素の `begin()`（DEFERRED）
    /// だと、先に検証用 `SELECT` で読み取りスナップショットを張ったあとに別の
    /// 書き込みがコミットされ、`UPDATE` が待たずに `SQLITE_BUSY_SNAPSHOT` で
    /// 失敗する（ストレージエラー）。
    #[tokio::test]
    async fn update_checked_waits_for_a_concurrent_writer_instead_of_failing_busy_snapshot() {
        let path = std::env::temp_dir().join(format!(
            "banto-tags-update-checked-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pool_a = banto_storage::connect_sqlite(&path)
            .await
            .expect("connect a");
        let (svc, group_id) = setup_on(pool_a.clone()).await;
        let t1 = svc.create(sample_input("Imm1", group_id)).await.unwrap();
        let t2 = svc.create(sample_input("Imm2", group_id)).await.unwrap();

        // 別コネクション（別プール）が書き込みロックを握る。
        let pool_b = banto_storage::connect_sqlite(&path)
            .await
            .expect("connect b");
        let mut writer = pool_b.acquire().await.expect("acquire b");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut *writer)
            .await
            .expect("begin immediate on b");
        sqlx::query("UPDATE tags SET name = 'Imm2-external' WHERE id = ?")
            .bind(t2.id)
            .execute(&mut *writer)
            .await
            .expect("external write");

        let svc_a = svc.clone();
        let mut input = sample_input("Imm1-updated", group_id);
        input.expected_revision = Some(t1.revision);
        let update = tokio::spawn(async move { svc_a.update_checked(t1.id, input).await });

        // update_checked が検証 SELECT まで進む時間を与えてからコミットする。
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        sqlx::query("COMMIT")
            .execute(&mut *writer)
            .await
            .expect("commit b");
        drop(writer);

        let updated = update
            .await
            .expect("join")
            .expect("update_checked は別コネクションのコミットを待って成功するはず");
        assert_eq!(updated.name, "Imm1-updated");
        assert_eq!(svc.get(t2.id).await.unwrap().name, "Imm2-external");

        pool_a.close().await;
        pool_b.close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[tokio::test]
    async fn delete_then_get_is_not_found() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("Doomed", group_id)).await.unwrap();
        svc.delete(created.id).await.expect("delete should succeed");
        let err = svc.get(created.id).await.unwrap_err();
        assert!(matches!(err, BantoError::NotFound { .. }));
    }

    #[tokio::test]
    async fn delete_missing_id_is_not_found() {
        let (svc, _group_id) = setup().await;
        let err = svc.delete(999).await.unwrap_err();
        assert!(matches!(err, BantoError::NotFound { .. }));
    }

    // --- validation: name / address / data_type / decimals -------------

    #[tokio::test]
    async fn create_rejects_empty_name() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.name = "   ".to_string();
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => assert_eq!(field_errors[0].field, "name"),
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_rejects_name_over_max_len() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.name = "あ".repeat(MAX_NAME_LEN + 1);
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "name");
                assert_eq!(field_errors[0].message, max_length_message(MAX_NAME_LEN));
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_rejects_empty_address() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.address = "   ".to_string();
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "address")
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// [`setup`]'s fixture connection is `modbus-tcp`, which is exactly the
    /// placement #325's [`MODBUS_ONLY_DATA_TYPES`] require - so under it
    /// **every** entry of [`ALLOWED_DATA_TYPES`] is creatable, 64-bit types
    /// included. The narrower "…and nowhere else" half of that rule is fixed
    /// separately by the `rejects_a_64bit_tag_under_*` tests below.
    #[tokio::test]
    async fn create_accepts_every_allowed_data_type() {
        let (svc, group_id) = setup().await;
        for (i, data_type) in ALLOWED_DATA_TYPES.iter().enumerate() {
            let mut input = sample_input(&format!("T{i}"), group_id);
            input.data_type = data_type.to_string();
            // "string" is the one type with a mandatory companion column.
            input.string_length = (*data_type == STRING_DATA_TYPE).then_some(8);
            svc.create(input)
                .await
                .unwrap_or_else(|e| panic!("data_type {data_type} should be accepted: {e:?}"));
        }
    }

    #[tokio::test]
    async fn create_rejects_unknown_data_type() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.data_type = "f128".to_string();
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "dataType")
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_accepts_decimals_boundaries() {
        let (svc, group_id) = setup().await;
        for (i, decimals) in [MIN_DECIMALS, MAX_DECIMALS].into_iter().enumerate() {
            let mut input = sample_input(&format!("D{i}"), group_id);
            input.decimals = decimals;
            svc.create(input).await.expect("boundary decimals ok");
        }
    }

    #[tokio::test]
    async fn create_rejects_out_of_range_decimals() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.decimals = 7;
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "decimals")
            }
            other => panic!("expected Validation, got {other:?}"),
        }

        let mut input2 = sample_input("Y", group_id);
        input2.decimals = -1;
        let err2 = svc.create(input2).await.unwrap_err();
        assert!(matches!(err2, BantoError::Validation { .. }));
    }

    #[tokio::test]
    async fn create_rejects_duplicate_name() {
        let (svc, group_id) = setup().await;
        svc.create(sample_input("Dup", group_id)).await.unwrap();
        let err = svc.create(sample_input("Dup", group_id)).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "name");
                assert_eq!(field_errors[0].message, NAME_ALREADY_USED_IN_GROUP);
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// 2026-08-31 オーナー決定の主目的そのもの: 同型構成の装置を複数台
    /// つないで同じ PLC アドレス（＝同じタグ名）を使う構成を許すため、
    /// `tags.name` の一意性を全体一意→収集グループ内一意へ緩和した
    /// （migration 0011）。同じ名前でも収集グループが違えば両方登録できる
    /// ことを、[`create_rejects_duplicate_name`]（同一グループでは拒否される
    /// こと）の直接の対になるテストとして確認する。
    #[tokio::test]
    async fn create_allows_the_same_name_in_a_different_collection_group() {
        let (svc, group_id) = setup().await;
        let other_group = CollectionGroupService::new(svc.pool.clone())
            .create(CollectionGroupInput {
                name: "OtherGroup".to_string(),
                plc_connection_id: PlcConnectionService::new(svc.pool.clone())
                    .list(ListParams::default())
                    .await
                    .unwrap()
                    .rows[0]
                    .id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap();

        let first = svc
            .create(sample_input("D100", group_id))
            .await
            .expect("first tag should be created");
        let second = svc
            .create(sample_input("D100", other_group.id))
            .await
            .expect("same name in a different group should be accepted");

        assert_eq!(first.name, "D100");
        assert_eq!(second.name, "D100");
        assert_ne!(first.collection_group_id, second.collection_group_id);
        assert_ne!(first.id, second.id);
    }

    #[tokio::test]
    async fn create_rejects_missing_collection_group_with_friendly_message() {
        let (svc, _group_id) = setup().await;
        let err = svc.create(sample_input("X", 999)).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "collectionGroupId");
                assert_eq!(field_errors[0].message, FK_MESSAGE);
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// The relationship [`NUMERIC_DATA_TYPES`]'s doc comment promises:
    /// exactly [`ALLOWED_DATA_TYPES`] minus `"string"`, in the same order.
    #[test]
    fn allowed_is_numeric_plus_string() {
        let mut expected: Vec<&str> = NUMERIC_DATA_TYPES.to_vec();
        expected.push(STRING_DATA_TYPE);
        assert_eq!(ALLOWED_DATA_TYPES, expected.as_slice());
    }

    /// The relationship [`MODBUS_ONLY_DATA_TYPES`]'s doc comment promises
    /// (#325): the placement-restricted set is a subset of the accepted
    /// vocabulary, and it is exactly the three 64-bit types - so a future
    /// data type added to [`ALLOWED_DATA_TYPES`] cannot accidentally inherit
    /// the Modbus-only restriction (or accidentally escape it) unnoticed.
    #[test]
    fn modbus_only_is_the_64bit_subset_of_allowed() {
        assert_eq!(MODBUS_ONLY_DATA_TYPES, &["i64", "u64", "f64"]);
        for data_type in MODBUS_ONLY_DATA_TYPES {
            assert!(
                ALLOWED_DATA_TYPES.contains(data_type),
                "{data_type:?} is Modbus-only but not in ALLOWED_DATA_TYPES at all"
            );
        }
    }

    // --- #325: 64bit 型の配置制約（Modbus 接続配下限定） ------------------
    //
    // 2026-09-08 オーナー決定の2点目: `i64`/`u64`/`f64` は `modbus-tcp`
    // 接続配下のタグでのみ登録できる。SQL CHECK は3型を素通しする（0016 の
    // header 参照）ので、ここで固定するのは `validate_tag_kind_placement`
    // (`placement_verdict`) の側だけである。

    /// Test helper: a `"slmp"` connection plus one group under it - the
    /// non-Modbus PLC placement 64-bit tags must be rejected from. Built with
    /// the services (not raw SQL) so it also proves an SLMP group is
    /// perfectly creatable; only the *tag* is refused.
    async fn slmp_group(pool: &SqlitePool) -> i64 {
        let conn = PlcConnectionService::new(pool.clone())
            .create(PlcConnectionInput {
                name: "SLMP1".to_string(),
                protocol: "slmp".to_string(),
                host: "192.168.1.10".to_string(),
                port: 5007,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("slmp connection should be creatable");
        CollectionGroupService::new(pool.clone())
            .create(CollectionGroupInput {
                name: "SlmpGroup".to_string(),
                plc_connection_id: conn.id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .expect("group under an slmp connection should be creatable")
            .id
    }

    /// Assert the `Validation` error a misplaced 64-bit tag must produce:
    /// one `dataType` field error carrying the owner-worded message.
    fn assert_64bit_placement_error(err: BantoError) {
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors.len(), 1, "{field_errors:?}");
                assert_eq!(field_errors[0].field, "dataType");
                assert_eq!(
                    field_errors[0].message,
                    "64bit 型（i64/u64/f64）は Modbus 接続配下で使用できます。PostgreSQL の db タグでは f64 を使用できます"
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// The permitted half of the rule: under [`setup`]'s `modbus-tcp`
    /// connection all three 64-bit types register and round-trip.
    #[tokio::test]
    async fn create_accepts_64bit_data_types_under_modbus() {
        let (svc, group_id) = setup().await;
        for data_type in MODBUS_ONLY_DATA_TYPES {
            let mut input = sample_input(&format!("W{data_type}"), group_id);
            input.data_type = (*data_type).to_string();
            let created = svc.create(input).await.unwrap_or_else(|e| {
                panic!("{data_type} under a modbus-tcp group should be accepted: {e:?}")
            });
            assert_eq!(&created.data_type, data_type);
            assert_eq!(svc.get(created.id).await.unwrap().data_type, *data_type);
        }
    }

    #[tokio::test]
    async fn create_rejects_a_64bit_tag_under_an_slmp_connection() {
        let (svc, _modbus_group) = setup().await;
        let group_id = slmp_group(&svc.pool).await;
        for data_type in MODBUS_ONLY_DATA_TYPES {
            let mut input = sample_input(&format!("S{data_type}"), group_id);
            input.address = "D100".to_string();
            input.data_type = (*data_type).to_string();
            assert_64bit_placement_error(svc.create(input).await.unwrap_err());
        }
        // ...and a 32-bit tag in the same place is still perfectly fine, so
        // the rejection is about the type, not about SLMP groups at large.
        let mut ok = sample_input("S32", group_id);
        ok.address = "D200".to_string();
        ok.data_type = "i32".to_string();
        svc.create(ok).await.expect("i32 under slmp is unaffected");
    }

    /// The reserved `calc`/`mem` virtual connections: a `computed`/`internal`
    /// tag is correctly placed as far as `tag_kind` goes, so this exercises
    /// the 64-bit rule on its own rather than piggybacking on a `tagKind`
    /// rejection.
    #[tokio::test]
    async fn create_rejects_a_64bit_tag_under_the_virtual_connections() {
        let (svc, _modbus_group) = setup().await;

        let calc_group = virtual_group(&svc.pool, CALC_CONNECTION_NAME).await;
        let mut computed = sample_input("c64", calc_group);
        computed.tag_kind = COMPUTED_TAG_KIND.to_string();
        computed.address = String::new();
        computed.expression = Some("1 + 1".to_string());
        computed.data_type = "f64".to_string();
        assert_64bit_placement_error(svc.create(computed).await.unwrap_err());

        let mem_group = virtual_group(&svc.pool, MEM_CONNECTION_NAME).await;
        let mut internal = sample_input("m64", mem_group);
        internal.tag_kind = INTERNAL_TAG_KIND.to_string();
        internal.address = String::new();
        internal.data_type = "u64".to_string();
        assert_64bit_placement_error(svc.create(internal).await.unwrap_err());
    }

    #[tokio::test]
    async fn legacy_postgres_db_tag_allows_f64_and_rejects_64bit_integers() {
        let (svc, _modbus_group) = setup().await;
        let group_id = postgres_group(&svc.pool).await;
        let mut input = db_tag_input("Rate", group_id, "rate");
        input.data_type = "f64".to_string();
        let created = svc.create(input.clone()).await.unwrap();
        assert_eq!(created.data_type, "f64");
        for data_type in ["i64", "u64"] {
            input.data_type = data_type.to_string();
            assert_64bit_placement_error(svc.create(input.clone()).await.unwrap_err());
        }
    }

    #[tokio::test]
    async fn registry_postgres_db_tags_keep_64bit_integer_compatibility() {
        let (legacy, _modbus_group) = setup().await;
        let group_id = postgres_group(&legacy.pool).await;
        let svc = TagService::with_registry(legacy.pool.clone(), Arc::new(DriverRegistry::new()));
        for data_type in ["i64", "u64"] {
            let mut input = db_tag_input(data_type, group_id, data_type);
            input.data_type = data_type.to_string();
            let created = svc.create(input.clone()).await.unwrap();
            assert_eq!(created.data_type, data_type);

            input.name = format!("{data_type}-renamed");
            input.enabled = false;
            let updated = svc.update(created.id, input.clone()).await.unwrap();
            assert_eq!(updated.name, input.name);
            assert_eq!(updated.data_type, data_type);
            assert!(!updated.enabled);
        }
    }

    /// `update` runs the same placement step as `create` (both call
    /// [`validate_tag_kind_placement`]), so an existing SLMP tag cannot be
    /// re-typed into a 64-bit type after the fact.
    #[tokio::test]
    async fn update_rejects_retyping_an_slmp_tag_to_64bit() {
        let (svc, _modbus_group) = setup().await;
        let group_id = slmp_group(&svc.pool).await;
        let mut original = sample_input("Retype", group_id);
        original.address = "D100".to_string();
        let created = svc.create(original.clone()).await.expect("i16 under slmp");

        let mut retyped = original;
        retyped.data_type = "i64".to_string();
        assert_64bit_placement_error(svc.update(created.id, retyped).await.unwrap_err());

        // The stored row is untouched.
        assert_eq!(svc.get(created.id).await.unwrap().data_type, "i16");
    }

    /// The other direction of the same rule under `update`: the tag keeps its
    /// 64-bit type but is moved to a group under a non-Modbus connection.
    /// `collection_group_id` is part of [`TagInput`], so a re-parent goes
    /// through exactly the same placement step.
    #[tokio::test]
    async fn update_rejects_moving_a_64bit_tag_to_a_non_modbus_group() {
        let (svc, modbus_group) = setup().await;
        let mut input = sample_input("Moved", modbus_group);
        input.data_type = "f64".to_string();
        let created = svc.create(input.clone()).await.expect("f64 under modbus");

        let slmp = slmp_group(&svc.pool).await;
        let mut moved = input;
        moved.collection_group_id = slmp;
        moved.address = "D100".to_string();
        assert_64bit_placement_error(svc.update(created.id, moved).await.unwrap_err());

        // The stored row still sits in its original (modbus) group.
        let fetched = svc.get(created.id).await.unwrap();
        assert_eq!(fetched.collection_group_id, modbus_group);
        assert_eq!(fetched.data_type, "f64");
    }

    /// The transaction-taking twin ([`validate_tag_kind_placement_tx`], the
    /// path the hub REST layer and every batch operation take) must reach the
    /// same verdict as the pool-taking one - they share
    /// [`placement_verdict`], and this is the tripwire for that sharing being
    /// undone.
    #[tokio::test]
    async fn the_transaction_path_rejects_a_64bit_tag_the_same_way() {
        let (svc, _modbus_group) = setup().await;
        let group_id = slmp_group(&svc.pool).await;
        let mut input = sample_input("TxS", group_id);
        input.address = "D100".to_string();
        input.data_type = "u64".to_string();

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let err = svc.create_tx(&mut tx, input).await.unwrap_err();
        tx.rollback().await.expect("rollback");
        assert_64bit_placement_error(err);
    }

    /// The batch path collects the same field error per row (the hub's CSV
    /// import surface), rather than erroring out the whole call.
    #[tokio::test]
    async fn create_batch_reports_the_64bit_placement_error_per_row() {
        let (svc, modbus_group) = setup().await;
        let slmp = slmp_group(&svc.pool).await;

        let mut bad = sample_input("B64", slmp);
        bad.address = "D100".to_string();
        bad.data_type = "i64".to_string();
        let mut good = sample_input("G64", modbus_group);
        good.data_type = "i64".to_string();

        let outcome = svc
            .create_batch(vec![good, bad], false)
            .await
            .expect("create_batch reports invalid rows instead of erroring");
        match outcome {
            BatchTagOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert_eq!(errors[0].index, 1);
                assert!(errors[0].field_errors.iter().any(|e| e.field == "dataType"));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    // --- validation: string tags (S1) -----------------------------------

    fn string_input(name: &str, group_id: i64, string_length: Option<i64>) -> TagInput {
        let mut input = sample_input(name, group_id);
        input.address = "D100".to_string();
        input.data_type = STRING_DATA_TYPE.to_string();
        input.string_length = string_length;
        input
    }

    #[tokio::test]
    async fn create_accepts_a_string_tag_and_round_trips_string_length() {
        let (svc, group_id) = setup().await;
        let created = svc
            .create(string_input("Recipe", group_id, Some(16)))
            .await
            .expect("string tag should be accepted");
        assert_eq!(created.data_type, "string");
        assert_eq!(created.string_length, Some(16));
        assert_eq!(created.scaling(), None);

        let fetched = svc.get(created.id).await.expect("get");
        assert_eq!(fetched, created);

        // Wire shape: camelCase like every other column.
        let json = serde_json::to_value(&fetched).expect("serialize");
        assert_eq!(json["stringLength"], json!(16));
        assert_eq!(json["dataType"], json!("string"));
    }

    #[tokio::test]
    async fn create_accepts_string_length_boundaries() {
        let (svc, group_id) = setup().await;
        for (i, len) in [MIN_STRING_LENGTH, MAX_STRING_LENGTH]
            .into_iter()
            .enumerate()
        {
            svc.create(string_input(&format!("S{i}"), group_id, Some(len)))
                .await
                .unwrap_or_else(|e| panic!("string_length {len} should be accepted: {e:?}"));
        }
    }

    #[tokio::test]
    async fn create_rejects_a_string_tag_without_string_length() {
        let (svc, group_id) = setup().await;
        let err = svc
            .create(string_input("S", group_id, None))
            .await
            .unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "stringLength");
                assert_eq!(field_errors[0].message, required_message());
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_rejects_out_of_range_string_length() {
        let (svc, group_id) = setup().await;
        for len in [0, -1, MAX_STRING_LENGTH + 1] {
            let err = svc
                .create(string_input("S", group_id, Some(len)))
                .await
                .unwrap_err();
            match err {
                BantoError::Validation { field_errors } => {
                    assert_eq!(field_errors[0].field, "stringLength", "len={len}");
                    assert_eq!(
                        field_errors[0].message,
                        range_message(MIN_STRING_LENGTH, MAX_STRING_LENGTH)
                    );
                }
                other => panic!("expected Validation for len={len}, got {other:?}"),
            }
        }
    }

    // --- validation: string_encoding (T20 ①a, docs/hub/banto-hub-t20-design.md
    // §3.1, migrations/0013_tags_add_string_encoding.sql) ------------------

    /// `sample_input`/`string_input` leave `string_encoding` at its
    /// `default_string_encoding()` value - a plain create round-trips it as
    /// `"utf8"`, matching the migration's column default and the 2026-09-04
    /// オーナー決定「文字コードは既定 UTF-8」.
    #[tokio::test]
    async fn create_defaults_string_encoding_to_utf8() {
        let (svc, group_id) = setup().await;
        let created = svc
            .create(string_input("Recipe", group_id, Some(16)))
            .await
            .expect("string tag should be accepted");
        assert_eq!(created.string_encoding, "utf8");

        let fetched = svc.get(created.id).await.expect("get");
        assert_eq!(fetched.string_encoding, "utf8");
        let json = serde_json::to_value(&fetched).expect("serialize");
        assert_eq!(json["stringEncoding"], json!("utf8"));
    }

    /// A tag can opt into `shift_jis` explicitly (per-tag choice, オーナー
    /// 決定「タグ単位で Shift-JIS も選択可」) and it round-trips through
    /// create -> get and through update.
    #[tokio::test]
    async fn string_encoding_round_trips_shift_jis_through_create_and_update() {
        let (svc, group_id) = setup().await;
        let mut input = string_input("Recipe", group_id, Some(16));
        input.string_encoding = "shift_jis".to_string();
        let created = svc
            .create(input)
            .await
            .expect("shift_jis should be accepted");
        assert_eq!(created.string_encoding, "shift_jis");
        let fetched = svc.get(created.id).await.expect("get");
        assert_eq!(fetched.string_encoding, "shift_jis");

        // Update back to utf8.
        let mut update_input = string_input("Recipe", group_id, Some(16));
        update_input.string_encoding = "utf8".to_string();
        let updated = svc
            .update(created.id, update_input)
            .await
            .expect("update back to utf8");
        assert_eq!(updated.string_encoding, "utf8");
    }

    /// A non-string (numeric) tag also carries `string_encoding` (the column
    /// has no `data_type`-conditional NULL - it always has a real value,
    /// unused by a numeric tag) and it still round-trips its default.
    #[tokio::test]
    async fn a_numeric_tag_also_carries_the_default_string_encoding_unused() {
        let (svc, group_id) = setup().await;
        let created = svc
            .create(sample_input("T", group_id))
            .await
            .expect("numeric tag should be accepted");
        assert_eq!(created.data_type, "i16");
        assert_eq!(created.string_encoding, "utf8");
    }

    /// [`ALLOWED_STRING_ENCODINGS`] vocabulary check rejects an out-of-list
    /// value with a `stringEncoding` field error - applies even to a numeric
    /// tag (the check does not condition on `data_type`, this function's doc
    /// comment above explains why).
    #[tokio::test]
    async fn create_rejects_an_unknown_string_encoding() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("T", group_id);
        input.string_encoding = "utf16".to_string();
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "stringEncoding");
                assert_eq!(
                    field_errors[0].message,
                    format!(
                        "対応エンコーディングは {} のいずれかです",
                        ALLOWED_STRING_ENCODINGS.join(", ")
                    )
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// The 0013 SQL `CHECK` and [`ALLOWED_STRING_ENCODINGS`] must agree in
    /// the rejection direction too: a value the Rust list rejects must also
    /// be rejected by the schema when the service layer is bypassed (mirrors
    /// `the_sql_check_accepts_nothing_beyond_allowed_data_types` below).
    #[tokio::test]
    async fn the_sql_check_accepts_nothing_beyond_allowed_string_encodings() {
        let (svc, group_id) = setup().await;
        for encoding in ["utf16", "UTF8", "shiftjis", ""] {
            let result = sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type, string_encoding) \
                 VALUES (?, ?, '40001', 'i16', ?)",
            )
            .bind(format!("raw-{encoding}"))
            .bind(group_id)
            .bind(encoding)
            .execute(&svc.pool)
            .await;
            assert!(
                result.is_err(),
                "the SQL CHECK accepted {encoding:?}, which is not in ALLOWED_STRING_ENCODINGS"
            );
        }
    }

    /// A row inserted before 0013 (no explicit `string_encoding`) backfills
    /// to the column default `'utf8'` - the same "ADD COLUMN with a DEFAULT"
    /// backfill guarantee as 0012's `default_writable` test.
    #[tokio::test]
    async fn a_row_inserted_without_string_encoding_defaults_to_utf8() {
        let (svc, group_id) = setup().await;
        sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type) \
             VALUES ('legacy', ?, '40001', 'i16')",
        )
        .bind(group_id)
        .execute(&svc.pool)
        .await
        .expect("insert without string_encoding should use the column default");

        let encoding: String =
            sqlx::query_scalar("SELECT string_encoding FROM tags WHERE name = 'legacy'")
                .fetch_one(&svc.pool)
                .await
                .expect("fetch string_encoding");
        assert_eq!(encoding, "utf8");
    }

    #[tokio::test]
    async fn create_rejects_string_length_on_a_numeric_tag() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.string_length = Some(4);
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "stringLength");
                assert_eq!(field_errors[0].message, "string 型でのみ設定できます");
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_rejects_scaling_on_a_string_tag() {
        let (svc, group_id) = setup().await;
        let mut input = string_input("S", group_id, Some(8));
        input.raw_lo = Some(0.0);
        input.raw_hi = Some(100.0);
        input.eng_lo = Some(0.0);
        input.eng_hi = Some(1.0);
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "scaling");
                assert_eq!(
                    field_errors[0].message,
                    "string 型ではスケーリングを設定できません"
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// Even a *partial* scaling (which for a numeric tag would produce the
    /// all-or-nothing message) is reported as the string-specific rejection -
    /// proves the ordinary scaling validation is skipped, not doubled up.
    #[tokio::test]
    async fn create_rejects_partial_scaling_on_a_string_tag_with_the_string_message() {
        let (svc, group_id) = setup().await;
        let mut input = string_input("S", group_id, Some(8));
        input.raw_lo = Some(0.0);
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors.len(), 1);
                assert_eq!(field_errors[0].field, "scaling");
                assert_eq!(
                    field_errors[0].message,
                    "string 型ではスケーリングを設定できません"
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn update_can_change_a_numeric_tag_into_a_string_tag_and_back() {
        let (svc, group_id) = setup().await;
        let created = svc.create(sample_input("T", group_id)).await.unwrap();

        let updated = svc
            .update(created.id, string_input("T", group_id, Some(32)))
            .await
            .expect("update to string");
        assert_eq!(updated.data_type, "string");
        assert_eq!(updated.string_length, Some(32));

        let back = svc
            .update(created.id, sample_input("T", group_id))
            .await
            .expect("update back to numeric");
        assert_eq!(back.data_type, "i16");
        assert_eq!(back.string_length, None);
    }

    /// The SQL `CHECK` (0005, widened by 0016) and [`ALLOWED_DATA_TYPES`]
    /// must agree in the rejection direction too: a type the Rust list
    /// rejects must also be rejected by the schema when the service layer is
    /// bypassed (mirrors `plc_connection.rs`'s CHECK symmetry tests).
    ///
    /// **#325**: the probe list no longer contains `"f64"` - that is now a
    /// legal *value* for the column (the SQL `CHECK` accepts it), merely one
    /// whose *placement* is restricted. The two sets are deliberately pinned
    /// separately: this test and
    /// `every_allowed_data_type_is_accepted_by_the_sql_check` fix what the
    /// schema allows, while `create_accepts_64bit_data_types_under_modbus`
    /// and the `rejects_a_64bit_tag_under_*` tests fix what
    /// [`validate_tag_kind_placement`] allows on top of it.
    #[tokio::test]
    async fn the_sql_check_accepts_nothing_beyond_allowed_data_types() {
        let (svc, group_id) = setup().await;
        // Reach the pool through the service's own connection: create a row via
        // raw SQL to bypass validate_tag_input.
        let created = svc.create(sample_input("probe", group_id)).await.unwrap();
        let _ = created;
        for data_type in ["f128", "int64", "STRING", "str", "I64", ""] {
            let result = sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES (?, ?, '40001', ?)",
            )
            .bind(format!("raw-{data_type}"))
            .bind(group_id)
            .bind(data_type)
            .execute(&svc.pool)
            .await;
            assert!(
                result.is_err(),
                "the SQL CHECK accepted {data_type:?}, which is not in ALLOWED_DATA_TYPES"
            );
        }
    }

    /// The other direction of the same pairing, and the one that would have
    /// caught a missing migration 0016: **every** entry of
    /// [`ALLOWED_DATA_TYPES`] must pass the SQL `CHECK` when the service
    /// layer (and therefore the Modbus-only placement rule) is bypassed
    /// entirely - the schema's job is "is this row well-formed", nothing
    /// more (see 0016's header).
    #[tokio::test]
    async fn every_allowed_data_type_is_accepted_by_the_sql_check() {
        let (svc, group_id) = setup().await;
        for (i, data_type) in ALLOWED_DATA_TYPES.iter().enumerate() {
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type, string_length) \
                 VALUES (?, ?, '40001', ?, ?)",
            )
            .bind(format!("raw{i}"))
            .bind(group_id)
            .bind(data_type)
            .bind((*data_type == STRING_DATA_TYPE).then_some(8_i64))
            .execute(&svc.pool)
            .await
            .unwrap_or_else(|e| {
                panic!("{data_type:?} is in ALLOWED_DATA_TYPES but the SQL CHECK rejected it: {e}")
            });
        }
    }

    // --- validation: scaling --------------------------------------------

    #[tokio::test]
    async fn create_accepts_full_scaling() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.raw_lo = Some(0.0);
        input.raw_hi = Some(4095.0);
        input.eng_lo = Some(0.0);
        input.eng_hi = Some(100.0);
        let created = svc.create(input).await.expect("full scaling should be ok");
        assert_eq!(
            created.scaling(),
            Some(Scaling {
                raw_lo: 0.0,
                raw_hi: 4095.0,
                eng_lo: 0.0,
                eng_hi: 100.0,
            })
        );
    }

    #[tokio::test]
    async fn create_rejects_partial_scaling() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.raw_lo = Some(0.0);
        input.raw_hi = Some(4095.0);
        // eng_lo/eng_hi left None: partial.
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "scaling")
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_rejects_degenerate_raw_range() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.raw_lo = Some(10.0);
        input.raw_hi = Some(10.0);
        input.eng_lo = Some(0.0);
        input.eng_hi = Some(100.0);
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "scaling")
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    // --- writable / tag_kind / expression / retain (T2-3, migration 0006) --

    /// The 4 new columns round-trip through create/get, including a
    /// `writable = true` tag - default() elsewhere in this test module
    /// (`sample_input`) always sets `writable: false`, so this is the one
    /// test that proves the opt-in flag itself persists.
    #[tokio::test]
    async fn create_then_get_round_trips_writable_and_kind_columns() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.writable = true;
        input.retain = true;
        let created = svc.create(input).await.expect("create should succeed");
        assert!(created.writable);
        assert_eq!(created.tag_kind, "plc");
        assert_eq!(created.expression, None);
        assert!(created.retain);

        let fetched = svc.get(created.id).await.expect("get should succeed");
        assert_eq!(fetched, created);

        // Wire shape: camelCase like every other column.
        let json = serde_json::to_value(&fetched).expect("serialize");
        assert_eq!(json["writable"], json!(true));
        assert_eq!(json["tagKind"], json!("plc"));
        assert_eq!(json["expression"], json!(null));
        assert_eq!(json["retain"], json!(true));
    }

    /// An existing API client's payload (no `writable`/`tagKind`/`expression`/
    /// `retain` fields at all) must still deserialize and create the exact
    /// pre-T2 tag - design §10-2's "既存の API クライアントのペイロードは
    /// 無変更で通る" backward-compatibility guarantee, exercised at the
    /// `TagInput` deserialization boundary rather than through the Rust
    /// struct literal every other test uses.
    #[tokio::test]
    async fn create_accepts_a_pre_t2_payload_missing_the_new_fields() {
        let (svc, group_id) = setup().await;
        // `TagInput` itself is snake_case on the wire (no `rename_all` - the
        // camelCase translation lives one layer up, in each app's own
        // `TagPayload`/`From<TagPayload> for TagInput`; see `rest.rs` in
        // banto-hub/relay-wright). This test targets `TagInput`'s own
        // deserialization boundary directly.
        let payload = json!({
            "name": "Legacy",
            "collection_group_id": group_id,
            "address": "40001",
            "data_type": "i16",
        });
        let input: TagInput = serde_json::from_value(payload).expect("legacy payload deserializes");
        let created = svc.create(input).await.expect("create should succeed");
        assert!(!created.writable);
        assert_eq!(created.tag_kind, "plc");
        assert_eq!(created.expression, None);
        assert!(!created.retain);
    }

    #[tokio::test]
    async fn create_accepts_tag_kind_plc() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.tag_kind = "plc".to_string();
        svc.create(input)
            .await
            .expect("tag_kind plc should be accepted in T2");
    }

    /// Test helper (T6-2): create a `"virtual"`-protocol connection named
    /// `conn_name` (e.g. [`CALC_CONNECTION_NAME`]/[`MEM_CONNECTION_NAME`])
    /// plus one collection group under it, and return the group's id - the
    /// shape [`validate_tag_kind_placement`] requires for `computed`/
    /// `internal` tags. Mirrors what `banto-hub` auto-provisions at startup
    /// (T6-2 architecture decision), but built directly here since this
    /// crate's tests do not depend on the hub layer.
    async fn virtual_group(pool: &sqlx::SqlitePool, conn_name: &str) -> i64 {
        let plc_svc = PlcConnectionService::new(pool.clone());
        let conn = plc_svc
            .create(PlcConnectionInput {
                name: conn_name.to_string(),
                protocol: VIRTUAL_PROTOCOL.to_string(),
                host: String::new(),
                port: 0,
                unit_id: 1,
                enabled: true,
                simulation: false,

                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("virtual connection should be creatable");
        let group_svc = CollectionGroupService::new(pool.clone());
        let group = group_svc
            .create(CollectionGroupInput {
                name: format!("{conn_name}-group"),
                plc_connection_id: conn.id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .expect("group under a virtual connection should be creatable");
        group.id
    }

    /// design §4.2's reserved namespace (T6-2): a `computed` tag must live
    /// under the `calc` virtual connection, and must supply `expression`
    /// with a blank `address`.
    #[tokio::test]
    async fn create_accepts_a_computed_tag_under_calc() {
        let (svc, _plc_group_id) = setup().await;
        let calc_group = virtual_group(&svc.pool, CALC_CONNECTION_NAME).await;

        let mut input = sample_input("avg", calc_group);
        input.tag_kind = COMPUTED_TAG_KIND.to_string();
        input.address = String::new();
        input.expression = Some("(a + b) / 2".to_string());
        let created = svc
            .create(input)
            .await
            .expect("a computed tag under calc should be accepted");
        assert_eq!(created.tag_kind, "computed");
        assert_eq!(created.address, "");
        assert_eq!(created.expression.as_deref(), Some("(a + b) / 2"));
    }

    /// The `internal` sibling: must live under `mem`, forbids `expression`,
    /// and may set `retain`.
    #[tokio::test]
    async fn create_accepts_an_internal_tag_under_mem() {
        let (svc, _plc_group_id) = setup().await;
        let mem_group = virtual_group(&svc.pool, MEM_CONNECTION_NAME).await;

        let mut input = sample_input("setpoint1", mem_group);
        input.tag_kind = INTERNAL_TAG_KIND.to_string();
        input.address = String::new();
        input.writable = true;
        input.retain = true;
        let created = svc
            .create(input)
            .await
            .expect("an internal tag under mem should be accepted");
        assert_eq!(created.tag_kind, "internal");
        assert_eq!(created.address, "");
        assert_eq!(created.expression, None);
        assert!(created.retain);
        assert!(created.writable);
    }

    /// A `computed`/`internal` tag whose group sits under an ordinary (non-
    /// virtual) connection is rejected - the reserved namespace is not
    /// optional.
    #[tokio::test]
    async fn create_rejects_computed_and_internal_outside_their_reserved_connection() {
        let (svc, plc_group_id) = setup().await;
        for kind in [COMPUTED_TAG_KIND, INTERNAL_TAG_KIND] {
            let mut input = sample_input(&format!("K-{kind}"), plc_group_id);
            input.tag_kind = kind.to_string();
            input.address = String::new();
            if kind == COMPUTED_TAG_KIND {
                input.expression = Some("1 + 1".to_string());
            }
            let err = svc.create(input).await.unwrap_err();
            match err {
                BantoError::Validation { field_errors } => {
                    assert_eq!(field_errors[0].field, "tagKind", "kind={kind}");
                    assert!(
                        field_errors[0].message.contains("予約接続"),
                        "kind={kind} message={:?}",
                        field_errors[0].message
                    );
                }
                other => panic!("expected Validation for kind={kind}, got {other:?}"),
            }
        }
    }

    /// The reverse direction: a `plc` tag cannot be placed under either
    /// reserved virtual connection.
    #[tokio::test]
    async fn create_rejects_a_plc_tag_under_a_virtual_connection() {
        let (svc, _plc_group_id) = setup().await;
        let calc_group = virtual_group(&svc.pool, CALC_CONNECTION_NAME).await;
        let input = sample_input("X", calc_group);
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "tagKind");
                assert!(field_errors[0].message.contains("予約接続"));
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// `computed`/`internal` reject a non-empty `address` even when placed
    /// correctly under `calc`/`mem` - design §4.2's table ("address なし").
    #[tokio::test]
    async fn create_rejects_a_non_empty_address_on_computed_and_internal() {
        let (svc, _plc_group_id) = setup().await;
        let calc_group = virtual_group(&svc.pool, CALC_CONNECTION_NAME).await;
        let mut input = sample_input("X", calc_group);
        input.tag_kind = COMPUTED_TAG_KIND.to_string();
        input.expression = Some("1 + 1".to_string());
        // sample_input's default address ("40001") is left as-is.
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert!(field_errors.iter().any(|e| e.field == "address"));
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// `computed` requires `expression`; omitting it (even with everything
    /// else correct) is rejected.
    #[tokio::test]
    async fn create_rejects_a_computed_tag_without_an_expression() {
        let (svc, _plc_group_id) = setup().await;
        let calc_group = virtual_group(&svc.pool, CALC_CONNECTION_NAME).await;
        let mut input = sample_input("X", calc_group);
        input.tag_kind = COMPUTED_TAG_KIND.to_string();
        input.address = String::new();
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert!(field_errors.iter().any(|e| e.field == "expression"));
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// `internal` forbids `expression` even under the correct `mem` group.
    #[tokio::test]
    async fn create_rejects_an_internal_tag_with_an_expression() {
        let (svc, _plc_group_id) = setup().await;
        let mem_group = virtual_group(&svc.pool, MEM_CONNECTION_NAME).await;
        let mut input = sample_input("X", mem_group);
        input.tag_kind = INTERNAL_TAG_KIND.to_string();
        input.address = String::new();
        input.expression = Some("1 + 1".to_string());
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "expression");
                assert_eq!(
                    field_errors[0].message,
                    "internal タグには expression を設定できません"
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// design §4.2's table: a computed tag's value is always the expression
    /// result, never a client write - `writable` is forced false at
    /// registration so the write path's existing "writable == false -> 403"
    /// gate already covers "computed タグへの書き込みは常に403" with no
    /// special-casing in the write path itself.
    #[tokio::test]
    async fn create_rejects_a_writable_computed_tag() {
        let (svc, _plc_group_id) = setup().await;
        let calc_group = virtual_group(&svc.pool, CALC_CONNECTION_NAME).await;
        let mut input = sample_input("X", calc_group);
        input.tag_kind = COMPUTED_TAG_KIND.to_string();
        input.address = String::new();
        input.expression = Some("1 + 1".to_string());
        input.writable = true;
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "writable");
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    // --- 2026-09-01 オーナー決定A: Modbus 読み取り専用領域への writable 拒否 --

    /// `1xxxx`(DiscreteInput) は Modbus 仕様上ずっと読み取り専用 - #131 で
    /// 書き込みスタックが実装されても書けるようにはならないので、登録時に
    /// 拒否する（docs/hub/tag-server-design.md §6 決定A）。
    #[tokio::test]
    async fn create_rejects_writable_discrete_input() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("DI1", group_id);
        input.address = "10001".to_string();
        input.data_type = "bit".to_string();
        input.writable = true;
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "writable");
                assert!(field_errors[0].message.contains("discrete input"));
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// `3xxxx`(InputRegister) も同じ理由で読み取り専用。
    #[tokio::test]
    async fn create_rejects_writable_input_register() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("IR1", group_id);
        input.address = "30001".to_string();
        input.writable = true;
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "writable");
                assert!(field_errors[0].message.contains("input register"));
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// The other two Modbus areas (`0xxxx` Coil / `4xxxx` HoldingRegister)
    /// stay writable - only DiscreteInput/InputRegister are read-only by
    /// wire protocol. `sample_input`'s default address is already `40001`
    /// (HoldingRegister), so this pins that the T2-era round trip
    /// (`create_then_get_round_trips_writable_and_kind_columns`) is not
    /// accidentally affected by this new check.
    #[tokio::test]
    async fn create_allows_writable_coil_and_holding_register() {
        let (svc, group_id) = setup().await;

        let mut coil = sample_input("Coil1", group_id);
        coil.address = "00001".to_string();
        coil.data_type = "bit".to_string();
        coil.writable = true;
        assert!(svc.create(coil).await.unwrap().writable);

        let mut holding = sample_input("HR1", group_id);
        holding.address = "40001".to_string();
        holding.writable = true;
        assert!(svc.create(holding).await.unwrap().writable);
    }

    /// A non-writable tag on a read-only area is unaffected - the check only
    /// fires on the `writable` + read-only-area *combination*, matching the
    /// "well-formed row today, not yet writable" framing used for the
    /// protocol-coverage exception in this module's other doc comment.
    #[tokio::test]
    async fn create_allows_non_writable_discrete_input() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("DI2", group_id);
        input.address = "10001".to_string();
        input.data_type = "bit".to_string();
        input.writable = false;
        assert!(!svc.create(input).await.unwrap().writable);
    }

    /// Direct unit coverage of the address-shape helper: only a 5/6-digit
    /// all-numeric reference number starting with `1`/`3` counts, matching
    /// `banto_plc::address::Address::parse`'s own grammar for those two
    /// prefixes (see this function's doc comment on why the rest of that
    /// grammar - range checks, bit-suffix rules - is deliberately not
    /// reproduced here).
    #[test]
    fn modbus_read_only_area_matches_only_the_two_readonly_prefixes() {
        assert_eq!(
            modbus_read_only_area("10001"),
            Some("discrete input（1xxxx）")
        );
        assert_eq!(
            modbus_read_only_area("30001"),
            Some("input register（3xxxx）")
        );
        assert_eq!(modbus_read_only_area("410000"), None); // 6-digit HoldingRegister
        assert_eq!(modbus_read_only_area("00001"), None); // Coil
        assert_eq!(modbus_read_only_area("40001"), None); // HoldingRegister
        assert_eq!(
            modbus_read_only_area("30001.5"),
            Some("input register（3xxxx）")
        ); // bit-in-word suffix stripped first
        assert_eq!(modbus_read_only_area("D100"), None); // SLMP, not digit-only
        assert_eq!(modbus_read_only_area(""), None);
        assert_eq!(modbus_read_only_area("1000"), None); // too short (4 digits)
    }

    /// `string` data type makes no sense for a computed/internal tag (their
    /// value is always numeric - banto-expr's own type system, and
    /// `ServerTagStore`'s value slot, are both `f64`-only).
    #[tokio::test]
    async fn create_rejects_string_data_type_on_computed_and_internal() {
        let (svc, _plc_group_id) = setup().await;
        let calc_group = virtual_group(&svc.pool, CALC_CONNECTION_NAME).await;
        let mut computed = sample_input("X", calc_group);
        computed.tag_kind = COMPUTED_TAG_KIND.to_string();
        computed.address = String::new();
        computed.expression = Some("1 + 1".to_string());
        computed.data_type = STRING_DATA_TYPE.to_string();
        let err = svc.create(computed).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert!(field_errors.iter().any(|e| e.field == "dataType"));
            }
            other => panic!("expected Validation for computed, got {other:?}"),
        }

        let mem_group = virtual_group(&svc.pool, MEM_CONNECTION_NAME).await;
        let mut internal = sample_input("Y", mem_group);
        internal.tag_kind = INTERNAL_TAG_KIND.to_string();
        internal.address = String::new();
        internal.data_type = STRING_DATA_TYPE.to_string();
        let err = svc.create(internal).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert!(field_errors.iter().any(|e| e.field == "dataType"));
            }
            other => panic!("expected Validation for internal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_rejects_an_unknown_tag_kind() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.tag_kind = "bogus".to_string();
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "tagKind");
                assert_eq!(
                    field_errors[0].message,
                    format!("tagKind は {} のいずれかです", ALLOWED_TAG_KINDS.join(", "))
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// design §4.2: a `plc` tag's value always comes from the collection
    /// task, never a formula - setting `expression` on a `plc` tag is
    /// rejected even though `tag_kind` itself is valid.
    #[tokio::test]
    async fn create_rejects_expression_on_a_plc_tag() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("X", group_id);
        input.expression = Some("a + b".to_string());
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "expression");
                assert_eq!(
                    field_errors[0].message,
                    "plc タグには expression を設定できません"
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// The SQL `CHECK` on `tag_kind` (migration 0006, widened by 0015 with
    /// `\'db\'`) must agree with [`ALLOWED_TAG_KINDS`] in **both** directions,
    /// bypassing `validate_tag_input` entirely - same style as
    /// `the_sql_check_accepts_nothing_beyond_allowed_data_types` above. The
    /// accept loop iterates [`ALLOWED_TAG_KINDS`] itself (rather than a
    /// hand-written list) so a future kind added to the Rust constant
    /// without the matching migration fails here immediately.
    #[tokio::test]
    async fn the_sql_check_accepts_nothing_beyond_allowed_tag_kinds() {
        let (svc, group_id) = setup().await;
        for tag_kind in ALLOWED_TAG_KINDS.iter().copied() {
            let result = sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type, tag_kind) \
                 VALUES (?, ?, '40001', 'i16', ?)",
            )
            .bind(format!("raw-{tag_kind}"))
            .bind(group_id)
            .bind(tag_kind)
            .execute(&svc.pool)
            .await;
            assert!(
                result.is_ok(),
                "the SQL CHECK should accept {tag_kind:?} (T6 vocabulary): {result:?}"
            );
        }
        for tag_kind in ["bogus", "PLC", ""] {
            let result = sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type, tag_kind) \
                 VALUES (?, ?, '40001', 'i16', ?)",
            )
            .bind(format!("raw-{tag_kind}"))
            .bind(group_id)
            .bind(tag_kind)
            .execute(&svc.pool)
            .await;
            assert!(
                result.is_err(),
                "the SQL CHECK accepted {tag_kind:?}, which is not in ALLOWED_TAG_KINDS"
            );
        }
    }

    // --- migration 0005 (table rebuild) -----------------------------------

    /// Migration 0005 rebuilds `tags` (SQLite cannot `ALTER` a `CHECK`), and
    /// every other test in this crate only ever runs it against an *empty*
    /// database. This is the test that exercises it populated - the direct
    /// sibling of `plc_connection.rs`'s
    /// `migration_0004_preserves_rows_and_foreign_keys_on_a_populated_database`,
    /// and applied the same faithful way: the entire file as one
    /// multi-statement `execute`, on a single pinned connection, inside one
    /// transaction, exactly as sqlx-sqlite's `Migrate::apply` runs it. The SQL
    /// comes from `include_str!` so this cannot drift into passing against a
    /// stale copy.
    #[tokio::test]
    async fn migration_0005_preserves_rows_and_foreign_keys_on_a_populated_database() {
        use sqlx::{Acquire, Executor};

        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        let mut conn = pool.acquire().await.expect("acquire one pinned connection");

        // The schema as of 0004, i.e. what a deployed pre-string database
        // looks like.
        for (label, sql) in [
            (
                "0001",
                include_str!("../migrations/0001_plc_connections.sql"),
            ),
            (
                "0002",
                include_str!("../migrations/0002_collection_groups.sql"),
            ),
            ("0003", include_str!("../migrations/0003_tags.sql")),
            (
                "0004",
                include_str!("../migrations/0004_plc_connections_allow_slmp.sql"),
            ),
        ] {
            conn.execute(sql)
                .await
                .unwrap_or_else(|e| panic!("pre-0005 migration {label} failed: {e}"));
        }

        // Non-default values throughout, so a column dropped or transposed by
        // the rebuild shows up as a mismatch rather than coinciding with a
        // default.
        conn.execute(
            "INSERT INTO plc_connections (id, name, protocol, host, port, unit_id, enabled) \
             VALUES (7, 'Line1 PLC', 'slmp', '192.168.1.10', 5007, 3, 0)",
        )
        .await
        .expect("seed connection");
        conn.execute(
            "INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, enabled) \
             VALUES (4, 'G1', 7, 1000, 1)",
        )
        .await
        .expect("seed collection group");
        conn.execute(
            "INSERT INTO tags (id, name, collection_group_id, address, data_type, \
             raw_lo, raw_hi, eng_lo, eng_hi, unit, decimals, threshold_h, enabled) \
             VALUES (9, 'T1', 4, 'D100', 'i16', 0, 100, 0, 50, 'degC', 2, 45, 1)",
        )
        .await
        .expect("seed tag");

        let migration = include_str!("../migrations/0005_tags_allow_string.sql");
        let mut tx = conn.begin().await.expect("begin, as the migrator does");
        tx.execute(migration).await.expect("0005 should apply");
        tx.commit().await.expect("0005 should commit");

        // Every column of the existing tag survived, values and all, with the
        // new column NULL.
        #[allow(clippy::type_complexity)]
        let tag: (
            i64,
            String,
            i64,
            String,
            String,
            Option<i64>,
            Option<f64>,
            Option<f64>,
            Option<String>,
            i64,
            Option<f64>,
            bool,
        ) = sqlx::query_as(
            "SELECT id, name, collection_group_id, address, data_type, string_length, \
             raw_lo, eng_hi, unit, decimals, threshold_h, enabled FROM tags",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("the seeded tag should have been copied across");
        assert_eq!(
            tag,
            (
                9,
                "T1".to_string(),
                4,
                "D100".to_string(),
                "i16".to_string(),
                None,
                Some(0.0),
                Some(50.0),
                Some("degC".to_string()),
                2,
                Some(45.0),
                true
            )
        );

        let violations: Vec<(String,)> = sqlx::query_as("PRAGMA foreign_key_check")
            .fetch_all(&mut *conn)
            .await
            .expect("foreign_key_check");
        assert!(
            violations.is_empty(),
            "the rebuild left dangling foreign keys: {violations:?}"
        );

        // Foreign keys are still *enforced*, not merely currently consistent.
        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('orphan', 999, 'D0', 'i16')",
            )
            .execute(&mut *conn)
            .await
            .is_err(),
            "foreign keys should still be enforced after the migration"
        );

        // The index survived under its original name.
        let index_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
             AND name = 'idx_tags_collection_group_id'",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("index lookup");
        assert_eq!(index_count, 1);

        // The point of the whole exercise: 'string' (with a length) is now
        // insertable, and nothing else new is.
        sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type, string_length) \
             VALUES ('Recipe', 4, 'D200', 'string', 16)",
        )
        .execute(&mut *conn)
        .await
        .expect("string should be accepted after the rebuild");
        assert!(sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type) \
             VALUES ('Nope', 4, 'D300', 'f64')",
        )
        .execute(&mut *conn)
        .await
        .is_err());
        // The defensive range CHECK on string_length holds too.
        assert!(sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type, string_length) \
             VALUES ('TooLong', 4, 'D400', 'string', 129)",
        )
        .execute(&mut *conn)
        .await
        .is_err());
    }

    // --- migration 0006 (plain ADD COLUMN) ---------------------------------

    /// Migration 0006's idempotency across app restarts is already covered by
    /// `migrate_is_idempotent` (crate root) - this test instead exercises the
    /// scenario that matters for a *deployed* database: applying 0006 against
    /// a database that already has real rows from 0001-0005 (i.e. an
    /// upgrade), the same "populated database" style as
    /// `migration_0005_preserves_rows_and_foreign_keys_on_a_populated_database`
    /// above. Unlike 0005, this migration is a plain `ADD COLUMN` (no table
    /// rebuild), so the existing row's id/values are trivially preserved by
    /// SQLite itself - what this test actually proves is that the new
    /// columns backfill to their documented defaults (`writable`/`retain` =
    /// false, `tag_kind` = `'plc'`, `expression` = NULL) on a row that predates
    /// them, and that the migration can be applied a second time consistent
    /// with `sqlx`'s own bookkeeping (via `migrate_is_idempotent`) without
    /// erroring on the already-added columns.
    #[tokio::test]
    async fn migration_0006_backfills_defaults_on_a_populated_database() {
        use sqlx::{Acquire, Executor};

        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        let mut conn = pool.acquire().await.expect("acquire one pinned connection");

        // The schema as of 0005, i.e. what a deployed pre-writable/kind
        // database looks like.
        for (label, sql) in [
            (
                "0001",
                include_str!("../migrations/0001_plc_connections.sql"),
            ),
            (
                "0002",
                include_str!("../migrations/0002_collection_groups.sql"),
            ),
            ("0003", include_str!("../migrations/0003_tags.sql")),
            (
                "0004",
                include_str!("../migrations/0004_plc_connections_allow_slmp.sql"),
            ),
            (
                "0005",
                include_str!("../migrations/0005_tags_allow_string.sql"),
            ),
        ] {
            conn.execute(sql)
                .await
                .unwrap_or_else(|e| panic!("pre-0006 migration {label} failed: {e}"));
        }

        conn.execute(
            "INSERT INTO plc_connections (id, name, protocol, host, port, unit_id, enabled) \
             VALUES (7, 'Line1 PLC', 'slmp', '192.168.1.10', 5007, 3, 0)",
        )
        .await
        .expect("seed connection");
        conn.execute(
            "INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, enabled) \
             VALUES (4, 'G1', 7, 1000, 1)",
        )
        .await
        .expect("seed collection group");
        conn.execute(
            "INSERT INTO tags (id, name, collection_group_id, address, data_type, enabled) \
             VALUES (9, 'T1', 4, 'D100', 'i16', 1)",
        )
        .await
        .expect("seed tag");

        let migration = include_str!("../migrations/0006_tags_writable_kind.sql");
        let mut tx = conn.begin().await.expect("begin, as the migrator does");
        tx.execute(migration).await.expect("0006 should apply");
        tx.commit().await.expect("0006 should commit");

        #[allow(clippy::type_complexity)]
        let row: (i64, String, bool, String, Option<String>, bool) = sqlx::query_as(
            "SELECT id, name, writable, tag_kind, expression, retain FROM tags WHERE id = 9",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("the pre-existing tag should have survived with backfilled defaults");
        assert_eq!(
            row,
            (9, "T1".to_string(), false, "plc".to_string(), None, false)
        );

        // The point of the exercise: the new columns are now writable and
        // enforce their own CHECK.
        sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type, writable, \
             tag_kind, expression, retain) \
             VALUES ('T2', 4, 'D200', 'i16', 1, 'internal', NULL, 1)",
        )
        .execute(&mut *conn)
        .await
        .expect("a full new-shape row should be accepted after the migration");
        assert!(sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type, tag_kind) \
             VALUES ('Bad', 4, 'D300', 'i16', 'bogus')",
        )
        .execute(&mut *conn)
        .await
        .is_err());
    }

    // --- migration 0011 (table rebuild: tags.name グループ内一意へ) --------

    /// Migration 0011 rebuilds `tags` again (SQLite cannot `ALTER` a
    /// column-level `UNIQUE` into a table-level composite one), so this test
    /// follows `migration_0005_preserves_rows_and_foreign_keys_on_a_populated_database`'s
    /// exact recipe: the whole migration chain 0001-0010 applied first (a
    /// faithful stand-in for a deployed pre-0011 database), non-default
    /// values throughout the seeded row so a dropped/transposed column would
    /// show up as a mismatch, then 0011 applied on its own pinned connection
    /// inside one transaction exactly as sqlx's own `Migrate::apply` runs it.
    #[tokio::test]
    async fn migration_0011_preserves_rows_and_allows_the_same_name_in_a_different_group() {
        use sqlx::{Acquire, Executor};

        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        let mut conn = pool.acquire().await.expect("acquire one pinned connection");

        // The schema as of 0010, i.e. what a deployed pre-0011 database
        // looks like.
        for (label, sql) in [
            (
                "0001",
                include_str!("../migrations/0001_plc_connections.sql"),
            ),
            (
                "0002",
                include_str!("../migrations/0002_collection_groups.sql"),
            ),
            ("0003", include_str!("../migrations/0003_tags.sql")),
            (
                "0004",
                include_str!("../migrations/0004_plc_connections_allow_slmp.sql"),
            ),
            (
                "0005",
                include_str!("../migrations/0005_tags_allow_string.sql"),
            ),
            (
                "0006",
                include_str!("../migrations/0006_tags_writable_kind.sql"),
            ),
            (
                "0007",
                include_str!("../migrations/0007_plc_connections_allow_virtual.sql"),
            ),
            (
                "0008",
                include_str!("../migrations/0008_plc_connections_add_simulation.sql"),
            ),
            ("0009", include_str!("../migrations/0009_tags_revision.sql")),
            (
                "0010",
                include_str!("../migrations/0010_plc_connections_add_word_order.sql"),
            ),
        ] {
            conn.execute(sql)
                .await
                .unwrap_or_else(|e| panic!("pre-0011 migration {label} failed: {e}"));
        }

        // Two connections, each with its own group, so the eventual
        // duplicate-name-across-groups insert below is a realistic "two
        // identical PLCs" scenario, not just two groups under one PLC.
        conn.execute(
            "INSERT INTO plc_connections (id, name, protocol, host, port, unit_id, enabled) \
             VALUES (7, 'Line1 PLC', 'slmp', '192.168.1.10', 5007, 3, 0)",
        )
        .await
        .expect("seed connection 1");
        conn.execute(
            "INSERT INTO plc_connections (id, name, protocol, host, port, unit_id, enabled) \
             VALUES (8, 'Line2 PLC', 'slmp', '192.168.1.11', 5007, 3, 1)",
        )
        .await
        .expect("seed connection 2");
        conn.execute(
            "INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, enabled) \
             VALUES (4, 'G1', 7, 1000, 1)",
        )
        .await
        .expect("seed collection group 1");
        conn.execute(
            "INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, enabled) \
             VALUES (5, 'G2', 8, 1000, 1)",
        )
        .await
        .expect("seed collection group 2");
        // Non-default values throughout - a column dropped or transposed by
        // the rebuild shows up as a mismatch rather than coinciding with a
        // default.
        conn.execute(
            "INSERT INTO tags (id, name, collection_group_id, address, data_type, string_length, \
             raw_lo, raw_hi, eng_lo, eng_hi, unit, decimals, threshold_h, threshold_hh, \
             threshold_l, threshold_ll, enabled, writable, tag_kind, expression, retain, revision) \
             VALUES (9, 'D100', 4, 'D100', 'i16', NULL, 0, 100, 0, 50, 'degC', 2, 45, 50, 10, 5, \
             1, 1, 'plc', NULL, 0, 3)",
        )
        .await
        .expect("seed tag");

        let migration = include_str!("../migrations/0011_tags_unique_name_per_group.sql");
        let mut tx = conn.begin().await.expect("begin, as the migrator does");
        tx.execute(migration).await.expect("0011 should apply");
        tx.commit().await.expect("0011 should commit");

        // Every column of the existing tag survived, values and all.
        #[allow(clippy::type_complexity)]
        let tag: (
            i64,
            String,
            i64,
            String,
            String,
            i64,
            bool,
            String,
            Option<String>,
            bool,
            i64,
        ) = sqlx::query_as(
            "SELECT id, name, collection_group_id, address, data_type, decimals, \
             writable, tag_kind, expression, retain, revision FROM tags WHERE id = 9",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("the seeded tag should have been copied across");
        assert_eq!(
            tag,
            (
                9,
                "D100".to_string(),
                4,
                "D100".to_string(),
                "i16".to_string(),
                2,
                true,
                "plc".to_string(),
                None,
                false,
                3
            )
        );

        let violations: Vec<(String,)> = sqlx::query_as("PRAGMA foreign_key_check")
            .fetch_all(&mut *conn)
            .await
            .expect("foreign_key_check");
        assert!(
            violations.is_empty(),
            "the rebuild left dangling foreign keys: {violations:?}"
        );

        // Foreign keys are still *enforced*, not merely currently consistent.
        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('orphan', 999, 'D0', 'i16')",
            )
            .execute(&mut *conn)
            .await
            .is_err(),
            "foreign keys should still be enforced after the migration"
        );

        // The index survived under its original name.
        let index_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
             AND name = 'idx_tags_collection_group_id'",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("index lookup");
        assert_eq!(index_count, 1);

        // The point of the whole exercise: the same PLC address ("D100"),
        // used as the tag name, is now registerable under a *different*
        // collection group - the "two identical PLCs" scenario the owner's
        // 2026-08-31 decision exists to unblock.
        sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type) \
             VALUES ('D100', 5, 'D100', 'i16')",
        )
        .execute(&mut *conn)
        .await
        .expect("the same tag name should now be accepted in a different collection group");

        // But the constraint is not simply gone: the *same* group still
        // rejects the *same* name.
        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('D100', 4, 'D200', 'i16')",
            )
            .execute(&mut *conn)
            .await
            .is_err(),
            "UNIQUE(collection_group_id, name) should still reject a same-group duplicate"
        );

        // Defense-in-depth CHECKs from earlier migrations survived the
        // rebuild too (0005's data_type/string_length, 0006's tag_kind).
        assert!(sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type) \
             VALUES ('Nope', 4, 'D300', 'f64')",
        )
        .execute(&mut *conn)
        .await
        .is_err());
        assert!(sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type, tag_kind) \
             VALUES ('Nope2', 4, 'D400', 'i16', 'bogus')",
        )
        .execute(&mut *conn)
        .await
        .is_err());
    }

    // --- 外部 DB 連携 S2 (docs/hub/banto-hub-external-db-design.md §4.1・§4.4・
    // §6-10): `tag_kind = "db"` の登録時検証と配置制約 --------------------

    /// A `db` group under a `"postgres"` connection - the placement the DB
    /// Source slice unlocks (`crate::collection_group` のモジュール doc
    /// comment「DB Source のグループ」節)。
    async fn postgres_group(pool: &SqlitePool) -> i64 {
        // R2b-1d (migration 0025): the endpoint lives in `settings`.
        sqlx::query(
            "INSERT INTO plc_connections (name, protocol, enabled, settings) \
             VALUES ('erp', 'postgres', 1, json_object('host', '10.0.0.50', 'port', 5432, \
             'database', 'erp', 'username', 'reader'))",
        )
        .execute(pool)
        .await
        .expect("seed postgres connection");
        let conn_id: i64 = sqlx::query_scalar("SELECT id FROM plc_connections WHERE name = 'erp'")
            .fetch_one(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO collection_groups (name, plc_connection_id, period_ms, enabled, query_sql) \
             VALUES ('q1', ?, 1000, 1, 'SELECT a FROM v1')",
        )
        .bind(conn_id)
        .execute(pool)
        .await
        .expect("seed postgres group");
        sqlx::query_scalar("SELECT id FROM collection_groups WHERE name = 'q1'")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    fn db_tag_input(name: &str, group_id: i64, column: &str) -> TagInput {
        let mut input = sample_input(name, group_id);
        input.tag_kind = DB_TAG_KIND.to_string();
        input.address = column.to_string();
        input.data_type = "f32".to_string();
        input
    }

    #[tokio::test]
    async fn create_accepts_a_db_tag_under_a_postgres_connection() {
        let (svc, _group_id) = setup().await;
        let group_id = postgres_group(&svc.pool).await;
        let created = svc
            .create(db_tag_input("Rate", group_id, "rate_per_min"))
            .await
            .expect("a db tag under a postgres group should be accepted");
        assert_eq!(created.tag_kind, DB_TAG_KIND);
        assert_eq!(created.address, "rate_per_min");
        assert!(!created.writable);
    }

    /// §6-10「v1 は読み取り専用」: `writable: true` は**エラーにせず**
    /// `false` へ正規化される（`computed` との違いは
    /// `validate_tag_input` の DB 分岐の doc comment 参照）。
    #[tokio::test]
    async fn create_normalizes_writable_to_false_for_a_db_tag() {
        let (svc, _group_id) = setup().await;
        let group_id = postgres_group(&svc.pool).await;
        let mut input = db_tag_input("Rate", group_id, "rate");
        input.writable = true;
        let created = svc
            .create(input)
            .await
            .expect("writable must be normalized, not rejected");
        assert!(!created.writable);

        // ...and the same on the update path (a tag flipped writable later
        // must not become writable either).
        let mut update = db_tag_input("Rate", group_id, "rate");
        update.writable = true;
        let updated = svc.update(created.id, update).await.expect("update");
        assert!(!updated.writable);
    }

    #[tokio::test]
    async fn create_rejects_a_db_tag_with_an_invalid_column_name() {
        let (svc, _group_id) = setup().await;
        let group_id = postgres_group(&svc.pool).await;
        for column in ["1abc", "a-b", "a b", "a\"b", "スキーマ", "a.b"] {
            let err = svc
                .create(db_tag_input("T", group_id, column))
                .await
                .unwrap_err();
            match err {
                BantoError::Validation { field_errors } => {
                    assert_eq!(field_errors[0].field, "address", "column: {column:?}");
                }
                other => panic!("expected Validation for {column:?}, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn create_rejects_a_db_tag_with_an_empty_or_over_long_column_name() {
        let (svc, _group_id) = setup().await;
        let group_id = postgres_group(&svc.pool).await;

        let err = svc
            .create(db_tag_input("T", group_id, "  "))
            .await
            .unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "address");
                assert_eq!(field_errors[0].message, required_message());
            }
            other => panic!("expected Validation, got {other:?}"),
        }

        let long = "a".repeat(MAX_DB_COLUMN_NAME_LEN + 1);
        let err = svc
            .create(db_tag_input("T2", group_id, &long))
            .await
            .unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "address");
                assert_eq!(
                    field_errors[0].message,
                    max_length_message(MAX_DB_COLUMN_NAME_LEN)
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }

        // Exactly at the limit is accepted.
        let at_limit = "a".repeat(MAX_DB_COLUMN_NAME_LEN);
        svc.create(db_tag_input("T3", group_id, &at_limit))
            .await
            .expect("a 63-character column name should be accepted");
    }

    /// §4.4・§6-5: `string` 型の db タグは登録時に拒否する。
    #[tokio::test]
    async fn create_rejects_a_string_db_tag() {
        let (svc, _group_id) = setup().await;
        let group_id = postgres_group(&svc.pool).await;
        let mut input = db_tag_input("S", group_id, "lot_no");
        input.data_type = STRING_DATA_TYPE.to_string();
        input.string_length = Some(8);
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert!(
                    field_errors.iter().any(|e| e.field == "dataType"),
                    "expected a dataType error, got {field_errors:?}"
                );
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_rejects_a_db_tag_with_an_expression() {
        let (svc, _group_id) = setup().await;
        let group_id = postgres_group(&svc.pool).await;
        let mut input = db_tag_input("E", group_id, "a");
        input.expression = Some("1 + 1".to_string());
        let err = svc.create(input).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "expression");
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// 配置制約その1: `db` タグは postgres 接続配下にしか置けない。
    #[tokio::test]
    async fn create_rejects_a_db_tag_outside_a_postgres_connection() {
        let (svc, group_id) = setup().await;
        let err = svc
            .create(db_tag_input("T", group_id, "a"))
            .await
            .unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "tagKind");
                assert!(field_errors[0].message.contains("postgres"));
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    /// 配置制約その2: `plc` タグは postgres 接続配下に置けない。
    #[tokio::test]
    async fn create_rejects_a_plc_tag_under_a_postgres_connection() {
        let (svc, _group_id) = setup().await;
        let group_id = postgres_group(&svc.pool).await;
        let err = svc.create(sample_input("P", group_id)).await.unwrap_err();
        match err {
            BantoError::Validation { field_errors } => {
                assert_eq!(field_errors[0].field, "tagKind");
                assert!(field_errors[0].message.contains("DB 接続"));
            }
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    // --- migration 0015 (table rebuild: tag_kind に \'db\' を追加) ----------

    /// Migration 0015 rebuilds `tags` a third time (SQLite cannot `ALTER` a
    /// `CHECK`), so this test follows
    /// `migration_0011_preserves_rows_and_allows_the_same_name_in_a_different_group`\'s
    /// exact recipe: the whole 0001-0014 chain applied first (a faithful
    /// stand-in for a deployed pre-0015 database), non-default values
    /// throughout the seeded row so a dropped/transposed column shows up as a
    /// mismatch, then 0015 applied on its own pinned connection inside one
    /// transaction exactly as sqlx\'s own `Migrate::apply` runs it.
    #[tokio::test]
    async fn migration_0015_preserves_rows_and_foreign_keys_on_a_populated_database() {
        use sqlx::{Acquire, Executor};

        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        let mut conn = pool.acquire().await.expect("acquire one pinned connection");

        for (label, sql) in [
            (
                "0001",
                include_str!("../migrations/0001_plc_connections.sql"),
            ),
            (
                "0002",
                include_str!("../migrations/0002_collection_groups.sql"),
            ),
            ("0003", include_str!("../migrations/0003_tags.sql")),
            (
                "0004",
                include_str!("../migrations/0004_plc_connections_allow_slmp.sql"),
            ),
            (
                "0005",
                include_str!("../migrations/0005_tags_allow_string.sql"),
            ),
            (
                "0006",
                include_str!("../migrations/0006_tags_writable_kind.sql"),
            ),
            (
                "0007",
                include_str!("../migrations/0007_plc_connections_allow_virtual.sql"),
            ),
            (
                "0008",
                include_str!("../migrations/0008_plc_connections_add_simulation.sql"),
            ),
            ("0009", include_str!("../migrations/0009_tags_revision.sql")),
            (
                "0010",
                include_str!("../migrations/0010_plc_connections_add_word_order.sql"),
            ),
            (
                "0011",
                include_str!("../migrations/0011_tags_unique_name_per_group.sql"),
            ),
            (
                "0012",
                include_str!("../migrations/0012_collection_groups_add_default_writable.sql"),
            ),
            (
                "0013",
                include_str!("../migrations/0013_tags_add_string_encoding.sql"),
            ),
            (
                "0014",
                include_str!("../migrations/0014_plc_connections_allow_postgres.sql"),
            ),
        ] {
            conn.execute(sql)
                .await
                .unwrap_or_else(|e| panic!("pre-0015 migration {label} failed: {e}"));
        }

        conn.execute(
            "INSERT INTO plc_connections (id, name, protocol, host, port, unit_id, enabled, \
             simulation, word_order) \
             VALUES (7, 'Line1 PLC', 'slmp', '192.168.1.10', 5007, 3, 0, 1, 'high_low')",
        )
        .await
        .expect("seed connection");
        conn.execute(
            "INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, enabled, \
             default_writable) VALUES (4, 'G1', 7, 2000, 0, 0)",
        )
        .await
        .expect("seed collection group");
        conn.execute(
            "INSERT INTO tags (id, name, collection_group_id, address, data_type, string_length, \
             raw_lo, raw_hi, eng_lo, eng_hi, unit, decimals, threshold_h, threshold_hh, \
             threshold_l, threshold_ll, enabled, writable, tag_kind, expression, retain, revision, \
             string_encoding) \
             VALUES (9, 'D100', 4, 'D100', 'i16', NULL, 0, 100, 0, 50, 'degC', 2, 45, 50, 10, 5, \
             1, 1, 'plc', NULL, 0, 3, 'shift_jis')",
        )
        .await
        .expect("seed tag");

        let migration = include_str!("../migrations/0015_db_source_query_sql_and_tag_kind.sql");
        let mut tx = conn.begin().await.expect("begin, as the migrator does");
        tx.execute(migration).await.expect("0015 should apply");
        tx.commit().await.expect("0015 should commit");

        // Every column of the existing tag survived, values and all
        // (including 0013\'s `string_encoding`, the column most likely to be
        // dropped by a stale column list).
        #[allow(clippy::type_complexity)]
        let tag: (
            i64,
            String,
            i64,
            String,
            String,
            i64,
            bool,
            String,
            Option<String>,
            bool,
            i64,
            String,
        ) = sqlx::query_as(
            "SELECT id, name, collection_group_id, address, data_type, decimals, \
             writable, tag_kind, expression, retain, revision, string_encoding \
             FROM tags WHERE id = 9",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("the seeded tag should have been copied across");
        assert_eq!(
            tag,
            (
                9,
                "D100".to_string(),
                4,
                "D100".to_string(),
                "i16".to_string(),
                2,
                true,
                "plc".to_string(),
                None,
                false,
                3,
                "shift_jis".to_string(),
            )
        );

        // The new `collection_groups.query_sql` column exists and defaults to
        // NULL on the pre-existing row.
        let query_sql: Option<String> =
            sqlx::query_scalar("SELECT query_sql FROM collection_groups WHERE id = 4")
                .fetch_one(&mut *conn)
                .await
                .expect("query_sql column should exist");
        assert_eq!(query_sql, None);

        let violations: Vec<(String,)> = sqlx::query_as("PRAGMA foreign_key_check")
            .fetch_all(&mut *conn)
            .await
            .expect("foreign_key_check");
        assert!(
            violations.is_empty(),
            "the rebuild left dangling foreign keys: {violations:?}"
        );

        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('orphan', 999, 'D0', 'i16')",
            )
            .execute(&mut *conn)
            .await
            .is_err(),
            "foreign keys should still be enforced after the migration"
        );

        let index_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
             AND name = 'idx_tags_collection_group_id'",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("index lookup");
        assert_eq!(index_count, 1);

        // 0011\'s UNIQUE(collection_group_id, name) survived.
        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('D100', 4, 'D200', 'i16')",
            )
            .execute(&mut *conn)
            .await
            .is_err(),
            "UNIQUE(collection_group_id, name) should still reject a same-group duplicate"
        );

        // The point of the whole exercise: `\'db\'` is now accepted...
        sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type, tag_kind) \
             VALUES ('rate', 4, 'rate_per_min', 'f32', 'db')",
        )
        .execute(&mut *conn)
        .await
        .expect("the widened CHECK should accept \'db\'");

        // ...while every earlier CHECK still rejects what it always did
        // (0005\'s data_type, 0006\'s tag_kind, 0013\'s string_encoding).
        for (label, sql) in [
            (
                "data_type",
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('Nope', 4, 'D300', 'f64')",
            ),
            (
                "tag_kind",
                "INSERT INTO tags (name, collection_group_id, address, data_type, tag_kind) \
                 VALUES ('Nope2', 4, 'D400', 'i16', 'bogus')",
            ),
            (
                "string_encoding",
                "INSERT INTO tags (name, collection_group_id, address, data_type, \
                 string_encoding) VALUES ('Nope3', 4, 'D500', 'i16', 'euc_jp')",
            ),
        ] {
            assert!(
                sqlx::query(sql).execute(&mut *conn).await.is_err(),
                "the {label} CHECK should have survived the rebuild"
            );
        }
    }

    // --- migration 0016 (table rebuild: data_type に 64bit 3型を追加) ------

    /// Migration 0016 rebuilds `tags` a fourth time for the same reason as
    /// 0011/0015 (SQLite cannot `ALTER` a `CHECK`), so this follows
    /// `migration_0015_preserves_rows_and_foreign_keys_on_a_populated_database`'s
    /// exact recipe: the whole 0001-0015 chain first (a faithful stand-in for
    /// a deployed pre-0016 database), non-default values throughout the
    /// seeded rows so a dropped/transposed column shows up as a mismatch,
    /// then 0016 applied on its own pinned connection inside one transaction
    /// exactly as sqlx's `Migrate::apply` runs it.
    ///
    /// The seeded tag deliberately uses `tag_kind = 'db'` - 0015's addition,
    /// i.e. the newest thing 0016 has to carry across.
    #[tokio::test]
    async fn migration_0016_preserves_rows_and_widens_data_type_on_a_populated_database() {
        use sqlx::{Acquire, Executor};

        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        let mut conn = pool.acquire().await.expect("acquire one pinned connection");

        for (label, sql) in [
            (
                "0001",
                include_str!("../migrations/0001_plc_connections.sql"),
            ),
            (
                "0002",
                include_str!("../migrations/0002_collection_groups.sql"),
            ),
            ("0003", include_str!("../migrations/0003_tags.sql")),
            (
                "0004",
                include_str!("../migrations/0004_plc_connections_allow_slmp.sql"),
            ),
            (
                "0005",
                include_str!("../migrations/0005_tags_allow_string.sql"),
            ),
            (
                "0006",
                include_str!("../migrations/0006_tags_writable_kind.sql"),
            ),
            (
                "0007",
                include_str!("../migrations/0007_plc_connections_allow_virtual.sql"),
            ),
            (
                "0008",
                include_str!("../migrations/0008_plc_connections_add_simulation.sql"),
            ),
            ("0009", include_str!("../migrations/0009_tags_revision.sql")),
            (
                "0010",
                include_str!("../migrations/0010_plc_connections_add_word_order.sql"),
            ),
            (
                "0011",
                include_str!("../migrations/0011_tags_unique_name_per_group.sql"),
            ),
            (
                "0012",
                include_str!("../migrations/0012_collection_groups_add_default_writable.sql"),
            ),
            (
                "0013",
                include_str!("../migrations/0013_tags_add_string_encoding.sql"),
            ),
            (
                "0014",
                include_str!("../migrations/0014_plc_connections_allow_postgres.sql"),
            ),
            (
                "0015",
                include_str!("../migrations/0015_db_source_query_sql_and_tag_kind.sql"),
            ),
        ] {
            conn.execute(sql)
                .await
                .unwrap_or_else(|e| panic!("pre-0016 migration {label} failed: {e}"));
        }

        conn.execute(
            "INSERT INTO plc_connections (id, name, protocol, host, port, unit_id, enabled, \
             simulation, word_order) \
             VALUES (7, 'Line1 PLC', 'modbus-tcp', '192.168.1.10', 502, 3, 0, 1, 'high_low')",
        )
        .await
        .expect("seed connection");
        conn.execute(
            "INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, enabled, \
             default_writable, query_sql) VALUES (4, 'G1', 7, 2000, 0, 0, 'SELECT a FROM v1')",
        )
        .await
        .expect("seed collection group");
        conn.execute(
            "INSERT INTO tags (id, name, collection_group_id, address, data_type, string_length, \
             raw_lo, raw_hi, eng_lo, eng_hi, unit, decimals, threshold_h, threshold_hh, \
             threshold_l, threshold_ll, enabled, writable, tag_kind, expression, retain, revision, \
             string_encoding) \
             VALUES (9, 'D100', 4, 'D100', 'i16', NULL, 0, 100, 0, 50, 'degC', 2, 45, 50, 10, 5, \
             1, 1, 'db', NULL, 0, 3, 'shift_jis')",
        )
        .await
        .expect("seed tag");

        let migration = include_str!("../migrations/0016_tags_allow_64bit.sql");
        let mut tx = conn.begin().await.expect("begin, as the migrator does");
        tx.execute(migration).await.expect("0016 should apply");
        tx.commit().await.expect("0016 should commit");

        #[allow(clippy::type_complexity)]
        let tag: (
            i64,
            String,
            i64,
            String,
            String,
            i64,
            bool,
            String,
            Option<String>,
            bool,
            i64,
            String,
        ) = sqlx::query_as(
            "SELECT id, name, collection_group_id, address, data_type, decimals, \
             writable, tag_kind, expression, retain, revision, string_encoding \
             FROM tags WHERE id = 9",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("the seeded tag should have been copied across");
        assert_eq!(
            tag,
            (
                9,
                "D100".to_string(),
                4,
                "D100".to_string(),
                "i16".to_string(),
                2,
                true,
                "db".to_string(),
                None,
                false,
                3,
                "shift_jis".to_string(),
            )
        );

        // Scaling/threshold columns survived too (they are not in the tuple
        // above, and a transposed column list is exactly what would scramble
        // them).
        #[allow(clippy::type_complexity)]
        let scaling: (
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<String>,
        ) = sqlx::query_as("SELECT raw_lo, raw_hi, eng_lo, eng_hi, unit FROM tags WHERE id = 9")
            .fetch_one(&mut *conn)
            .await
            .expect("scaling columns");
        assert_eq!(
            scaling,
            (
                Some(0.0),
                Some(100.0),
                Some(0.0),
                Some(50.0),
                Some("degC".to_string())
            )
        );

        // 0015's `collection_groups.query_sql` is untouched by this migration
        // (it does not rebuild that table at all).
        let query_sql: Option<String> =
            sqlx::query_scalar("SELECT query_sql FROM collection_groups WHERE id = 4")
                .fetch_one(&mut *conn)
                .await
                .expect("query_sql column should exist");
        assert_eq!(query_sql, Some("SELECT a FROM v1".to_string()));

        let violations: Vec<(String,)> = sqlx::query_as("PRAGMA foreign_key_check")
            .fetch_all(&mut *conn)
            .await
            .expect("foreign_key_check");
        assert!(
            violations.is_empty(),
            "the rebuild left dangling foreign keys: {violations:?}"
        );

        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('orphan', 999, 'D0', 'i16')",
            )
            .execute(&mut *conn)
            .await
            .is_err(),
            "foreign keys should still be enforced after the migration"
        );

        let index_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
             AND name = 'idx_tags_collection_group_id'",
        )
        .fetch_one(&mut *conn)
        .await
        .expect("index lookup");
        assert_eq!(index_count, 1);

        // 0011's UNIQUE(collection_group_id, name) survived.
        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('D100', 4, 'D200', 'i16')",
            )
            .execute(&mut *conn)
            .await
            .is_err(),
            "UNIQUE(collection_group_id, name) should still reject a same-group duplicate"
        );

        // The point of the whole exercise: the three 64-bit types are now
        // accepted by the column's CHECK.
        for data_type in ["i64", "u64", "f64"] {
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES (?, 4, '40001', ?)",
            )
            .bind(format!("wide-{data_type}"))
            .bind(data_type)
            .execute(&mut *conn)
            .await
            .unwrap_or_else(|e| panic!("the widened CHECK should accept {data_type:?}: {e}"));
        }

        // ...while every other CHECK still rejects what it always did
        // (0005/0016's data_type, 0015's tag_kind, 0013's string_encoding,
        // 0005's string_length range, 0003's decimals range).
        for (label, sql) in [
            (
                "data_type",
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('Nope', 4, 'D300', 'f128')",
            ),
            (
                "tag_kind",
                "INSERT INTO tags (name, collection_group_id, address, data_type, tag_kind) \
                 VALUES ('Nope2', 4, 'D400', 'i16', 'bogus')",
            ),
            (
                "string_encoding",
                "INSERT INTO tags (name, collection_group_id, address, data_type, \
                 string_encoding) VALUES ('Nope3', 4, 'D500', 'i16', 'euc_jp')",
            ),
            (
                "string_length",
                "INSERT INTO tags (name, collection_group_id, address, data_type, \
                 string_length) VALUES ('Nope4', 4, 'D600', 'string', 129)",
            ),
            (
                "decimals",
                "INSERT INTO tags (name, collection_group_id, address, data_type, decimals) \
                 VALUES ('Nope5', 4, 'D700', 'i16', 7)",
            ),
        ] {
            assert!(
                sqlx::query(sql).execute(&mut *conn).await.is_err(),
                "the {label} CHECK should have survived the rebuild"
            );
        }
    }

    // --- migration 0018 (table rebuild: しきい値の列を外す、#533) -----------

    /// #533: 0018 drops `threshold_h/hh/l/ll` from a populated pre-0018
    /// database (the real migrator run up to 0017, then [`crate::migrate`] -
    /// exactly what an app does on its next startup). Every remaining column
    /// of every row survives, the four columns are gone, the CHECK / FK /
    /// UNIQUE / index survive, and the AUTOINCREMENT position carries over
    /// (a tag deleted from the end before the migration does not get its id
    /// reused - ChronoGazer's `recorder_tag_settings` / `display_group_pens`
    /// point at `tags.id` without an FK and rely on that).
    ///
    /// 反証（2026-10-09 実施）: 0018 から `sqlite_sequence` の引き継ぎ（INSERT と
    /// UPDATE の 2 文）を外すと、最後の `assert_eq!(next.id, 4)` が 3 になって
    /// 落ちる。
    #[tokio::test]
    async fn migration_0018_drops_threshold_columns_and_preserves_rows_on_a_populated_database() {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        let mut migrator = sqlx::migrate!("./migrations");
        migrator.dangerous_set_table_name(crate::MIGRATIONS_TABLE);
        migrator
            .run_to(17, &pool)
            .await
            .expect("migrate up to 0017");

        sqlx::query(
            "INSERT INTO plc_connections (id, name, protocol, host, port, unit_id, enabled, \
             simulation, word_order) \
             VALUES (7, 'Line1 PLC', 'modbus-tcp', '192.168.1.10', 502, 3, 0, 1, 'high_low')",
        )
        .execute(&pool)
        .await
        .expect("seed connection");
        sqlx::query(
            "INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, enabled, \
             default_writable) VALUES (4, 'G1', 7, 2000, 0, 0)",
        )
        .execute(&pool)
        .await
        .expect("seed collection group");
        for (id, name) in [(1, 'A'), (2, 'B'), (3, 'C')] {
            sqlx::query(
                "INSERT INTO tags (id, name, collection_group_id, address, data_type, \
                 string_length, raw_lo, raw_hi, eng_lo, eng_hi, unit, decimals, threshold_h, \
                 threshold_hh, threshold_l, threshold_ll, enabled, writable, tag_kind, \
                 expression, retain, revision, string_encoding) \
                 VALUES (?, ?, 4, '40001', 'i64', NULL, 0, 100, 0, 50, 'degC', 2, 45, 50, 10, \
                 5, 0, 1, 'plc', NULL, 1, 3, 'shift_jis')",
            )
            .bind(id)
            .bind(name.to_string())
            .execute(&pool)
            .await
            .expect("seed tag with thresholds");
        }
        // The highest id is deleted before the migration: AUTOINCREMENT has
        // already handed it out, so it must never come back.
        sqlx::query("DELETE FROM tags WHERE id = 3")
            .execute(&pool)
            .await
            .expect("delete the last tag");

        crate::migrate(&pool).await.expect("0018 should apply");

        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('tags') ORDER BY cid")
                .fetch_all(&pool)
                .await
                .expect("table_info");
        assert_eq!(
            columns,
            [
                "id",
                "name",
                "collection_group_id",
                "address",
                "data_type",
                "string_length",
                "raw_lo",
                "raw_hi",
                "eng_lo",
                "eng_hi",
                "unit",
                "decimals",
                "enabled",
                "writable",
                "tag_kind",
                "expression",
                "retain",
                "revision",
                "string_encoding",
                "comment",
            ]
        );

        // The rows themselves, through the service (= the new `COLUMNS`).
        let svc = TagService::new(pool.clone());
        let a = svc.get(1).await.expect("tag 1 should survive");
        assert_eq!(
            a,
            Tag {
                comment: String::new(),
                id: 1,
                name: "A".to_string(),
                collection_group_id: 4,
                address: "40001".to_string(),
                data_type: "i64".to_string(),
                string_length: None,
                string_encoding: "shift_jis".to_string(),
                raw_lo: Some(0.0),
                raw_hi: Some(100.0),
                eng_lo: Some(0.0),
                eng_hi: Some(50.0),
                unit: Some("degC".to_string()),
                decimals: 2,
                enabled: false,
                writable: true,
                tag_kind: "plc".to_string(),
                expression: None,
                retain: true,
                revision: 3,
            }
        );
        assert_eq!(svc.get(2).await.expect("tag 2 should survive").name, "B");

        let violations: Vec<(String,)> = sqlx::query_as("PRAGMA foreign_key_check")
            .fetch_all(&pool)
            .await
            .expect("foreign_key_check");
        assert!(violations.is_empty(), "{violations:?}");
        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('orphan', 999, 'D0', 'i16')",
            )
            .execute(&pool)
            .await
            .is_err(),
            "foreign keys should still be enforced after the migration"
        );
        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('A', 4, 'D200', 'i16')",
            )
            .execute(&pool)
            .await
            .is_err(),
            "UNIQUE(collection_group_id, name) should have survived"
        );
        assert!(
            sqlx::query(
                "INSERT INTO tags (name, collection_group_id, address, data_type) \
                 VALUES ('Nope', 4, 'D300', 'f128')",
            )
            .execute(&pool)
            .await
            .is_err(),
            "the data_type CHECK should have survived"
        );
        let index_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
             AND name = 'idx_tags_collection_group_id'",
        )
        .fetch_one(&pool)
        .await
        .expect("index lookup");
        assert_eq!(index_count, 1);

        // AUTOINCREMENT carried over: id 3 is not reused.
        let next = svc
            .create(sample_input("D", 4))
            .await
            .expect("create after 0018");
        assert_eq!(next.id, 4);
    }

    /// 0018 on a database with no tag at all (a fresh install, or every tag
    /// deleted): the `sqlite_sequence` carry-over has nothing / only the old
    /// position to copy and must not fail; numbering continues past the old
    /// position.
    #[tokio::test]
    async fn migration_0018_applies_to_an_empty_tags_table() {
        let pool = banto_storage::connect_sqlite_memory()
            .await
            .expect("connect_sqlite_memory");
        let mut migrator = sqlx::migrate!("./migrations");
        migrator.dangerous_set_table_name(crate::MIGRATIONS_TABLE);
        migrator
            .run_to(17, &pool)
            .await
            .expect("migrate up to 0017");
        sqlx::query(
            "INSERT INTO plc_connections (id, name, protocol, host, port, unit_id, enabled) \
             VALUES (1, 'P', 'modbus-tcp', '127.0.0.1', 502, 1, 1)",
        )
        .execute(&pool)
        .await
        .expect("seed connection");
        sqlx::query(
            "INSERT INTO collection_groups (id, name, plc_connection_id, period_ms, enabled) \
             VALUES (1, 'G', 1, 1000, 1)",
        )
        .execute(&pool)
        .await
        .expect("seed group");
        sqlx::query(
            "INSERT INTO tags (id, name, collection_group_id, address, data_type) \
             VALUES (5, 'gone', 1, '40001', 'i16')",
        )
        .execute(&pool)
        .await
        .expect("seed tag");
        sqlx::query("DELETE FROM tags")
            .execute(&pool)
            .await
            .expect("delete every tag");

        crate::migrate(&pool).await.expect("0018 should apply");

        let created = TagService::new(pool.clone())
            .create(sample_input("new", 1))
            .await
            .expect("create after 0018");
        assert_eq!(created.id, 6);
    }

    /// #533: a tag carries no thresholds on the wire either - the serialized
    /// `Tag` has no `threshold*` key, and a `TagInput` without them
    /// round-trips through create/get unchanged.
    #[tokio::test]
    async fn tag_round_trips_without_thresholds() {
        let (svc, group_id) = setup().await;
        let input: TagInput = serde_json::from_value(serde_json::json!({
            "name": "T",
            "collection_group_id": group_id,
            "address": "40001",
            "data_type": "i16",
            "unit": "kPa",
            "decimals": 1,
        }))
        .expect("TagInput without thresholds");
        let created = svc.create(input).await.expect("create");
        assert_eq!(svc.get(created.id).await.unwrap(), created);
        let wire = serde_json::to_value(&created).unwrap();
        let keys: Vec<&String> = wire.as_object().unwrap().keys().collect();
        assert!(
            keys.iter().all(|key| !key.starts_with("threshold")),
            "{keys:?}"
        );
        assert_eq!(wire["unit"], "kPa");
    }

    // --- list -------------------------------------------------------------

    #[tokio::test]
    async fn list_filters_sorts_and_paginates_with_total_count() {
        let (svc, group_id) = setup().await;
        for (name, decimals) in [("A", 0), ("B", 1), ("C", 2)] {
            let mut input = sample_input(name, group_id);
            input.decimals = decimals;
            svc.create(input).await.unwrap();
        }

        let result = svc
            .list(ListParams {
                search: None,
                sort: vec![SortState {
                    field: "decimals".to_string(),
                    direction: SortDirection::Desc,
                }],
                filters: vec![FilterState {
                    field: "decimals".to_string(),
                    op: FilterOp::Gte,
                    value: json!(1),
                }],
                pagination: Some(Pagination {
                    offset: 0,
                    limit: 1,
                }),
            })
            .await
            .expect("list should succeed");

        assert_eq!(result.total_count, 2);
        assert_eq!(result.rows.len(), 1);
        assert_eq!(result.rows[0].name, "C");

        let searched = svc
            .list(ListParams {
                search: Some("B".to_string()),
                ..ListParams::default()
            })
            .await
            .expect("name search should succeed");
        assert_eq!(searched.total_count, 1);
        assert_eq!(searched.rows.len(), 1);
        assert_eq!(searched.rows[0].name, "B");
    }

    // --- count_by_group (T18-5a 第2段, docs/hub/banto-hub-t18-design.md §4 決定6) --

    #[tokio::test]
    async fn count_by_group_is_empty_for_an_empty_db() {
        let (svc, _group_id) = setup().await;
        let counts = svc
            .count_by_group()
            .await
            .expect("count_by_group should succeed");
        assert!(counts.is_empty());
    }

    #[tokio::test]
    async fn count_by_group_counts_tags_per_group() {
        let (svc, group_id) = setup().await;
        svc.create(sample_input("A", group_id)).await.unwrap();
        svc.create(sample_input("B", group_id)).await.unwrap();

        let plc_svc = PlcConnectionService::new(svc.pool.clone());
        let conn2 = plc_svc
            .create(PlcConnectionInput {
                name: "PLC2".to_string(),
                protocol: "modbus-tcp".to_string(),
                host: "10.0.0.2".to_string(),
                port: 502,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .unwrap();
        let group_svc = CollectionGroupService::new(svc.pool.clone());
        let group2 = group_svc
            .create(CollectionGroupInput {
                name: "Group2".to_string(),
                plc_connection_id: conn2.id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap();
        svc.create(sample_input("C", group2.id)).await.unwrap();

        let mut counts = svc
            .count_by_group()
            .await
            .expect("count_by_group should succeed");
        counts.sort_by_key(|c| c.collection_group_id);

        assert_eq!(
            counts,
            vec![
                GroupTagCount {
                    collection_group_id: group_id,
                    tag_count: 2,
                },
                GroupTagCount {
                    collection_group_id: group2.id,
                    tag_count: 1,
                },
            ]
        );
    }

    // --- create_batch (T11-1, docs/archive/ux-plan.md §3) --------------------------

    #[tokio::test]
    async fn create_batch_persists_every_row_in_request_order() {
        let (svc, group_id) = setup().await;
        let inputs = vec![
            sample_input("Batch1", group_id),
            sample_input("Batch2", group_id),
            sample_input("Batch3", group_id),
        ];
        let outcome = svc
            .create_batch(inputs, false)
            .await
            .expect("create_batch should succeed");
        match outcome {
            BatchTagOutcome::Valid { count, tags } => {
                assert_eq!(count, 3);
                let tags = tags.expect("a non-dry-run apply returns the created rows");
                assert_eq!(
                    tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
                    vec!["Batch1", "Batch2", "Batch3"]
                );
            }
            other => panic!("expected Valid, got {other:?}"),
        }

        let all = svc.list(ListParams::default()).await.unwrap();
        assert_eq!(all.total_count, 3);
    }

    #[tokio::test]
    async fn create_batch_rejects_everything_when_one_row_is_invalid() {
        let (svc, group_id) = setup().await;
        let mut bad = sample_input("Bad", group_id);
        bad.data_type = "f128".to_string(); // not in ALLOWED_DATA_TYPES
        let inputs = vec![
            sample_input("Good1", group_id),
            bad,
            sample_input("Good2", group_id),
        ];

        let outcome = svc
            .create_batch(inputs, false)
            .await
            .expect("create_batch should not error - it reports invalid rows instead");
        match outcome {
            BatchTagOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert_eq!(errors[0].index, 1);
                assert!(errors[0].field_errors.iter().any(|e| e.field == "dataType"));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }

        // All-or-nothing: not even the two valid rows were written.
        let all = svc.list(ListParams::default()).await.unwrap();
        assert_eq!(all.total_count, 0);
    }

    #[tokio::test]
    async fn create_batch_dry_run_validates_without_writing() {
        let (svc, group_id) = setup().await;
        let inputs = vec![
            sample_input("Preview1", group_id),
            sample_input("Preview2", group_id),
        ];

        let outcome = svc
            .create_batch(inputs, true)
            .await
            .expect("create_batch should succeed");
        match outcome {
            BatchTagOutcome::Valid { count, tags } => {
                assert_eq!(count, 2);
                assert!(tags.is_none(), "dry run must not report created rows");
            }
            other => panic!("expected Valid, got {other:?}"),
        }

        let all = svc.list(ListParams::default()).await.unwrap();
        assert_eq!(all.total_count, 0, "dry run must not write anything");
    }

    #[tokio::test]
    async fn create_batch_flags_every_index_sharing_a_duplicate_name_within_the_request() {
        let (svc, group_id) = setup().await;
        let inputs = vec![
            sample_input("Dup", group_id),
            sample_input("Unique", group_id),
            sample_input("Dup", group_id),
        ];

        let outcome = svc.create_batch(inputs, true).await.unwrap();
        match outcome {
            BatchTagOutcome::Invalid(errors) => {
                let indices: Vec<usize> = errors.iter().map(|e| e.index).collect();
                assert_eq!(indices, vec![0, 2], "{errors:?}");
                for err in &errors {
                    assert!(err.field_errors.iter().any(|e| e.field == "name"));
                }
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn create_batch_flags_a_name_already_used_by_an_existing_tag() {
        let (svc, group_id) = setup().await;
        svc.create(sample_input("Existing", group_id))
            .await
            .unwrap();

        let outcome = svc
            .create_batch(vec![sample_input("Existing", group_id)], false)
            .await
            .unwrap();
        match outcome {
            BatchTagOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1);
                assert_eq!(errors[0].index, 0);
                assert_eq!(errors[0].field_errors[0].field, "name");
                assert_eq!(
                    errors[0].field_errors[0].message,
                    NAME_ALREADY_USED_IN_GROUP
                );
            }
            other => panic!("expected Invalid, got {other:?}"),
        }

        // Still just the one pre-existing row.
        let all = svc.list(ListParams::default()).await.unwrap();
        assert_eq!(all.total_count, 1);
    }

    #[tokio::test]
    async fn create_batch_with_an_empty_vec_succeeds_trivially() {
        let (svc, _group_id) = setup().await;
        let outcome = svc.create_batch(Vec::new(), false).await.unwrap();
        match outcome {
            BatchTagOutcome::Valid { count, tags } => {
                assert_eq!(count, 0);
                assert_eq!(tags, Some(Vec::new()));
            }
            other => panic!("expected Valid, got {other:?}"),
        }
    }

    /// [`create_batch_flags_a_name_already_used_by_an_existing_tag`]'s direct
    /// negative counterpart: a name already used by a persisted tag in a
    /// *different* group must NOT be flagged - migration 0011's whole point.
    /// Also covers the `create_batch_tx`/`create_batch` bug this task fixed:
    /// the persisted-duplicate lookup used to be a name-only `HashSet`/
    /// `HashMap`, so two existing tags sharing a name across groups would
    /// silently collide inside it (last-inserted-wins on the hash key) -
    /// keying by `(collection_group_id, name)` fixes that.
    #[tokio::test]
    async fn create_batch_allows_a_name_already_used_by_an_existing_tag_in_a_different_group() {
        let (svc, group_id) = setup().await;
        let other_group = CollectionGroupService::new(svc.pool.clone())
            .create(CollectionGroupInput {
                name: "OtherGroup".to_string(),
                plc_connection_id: PlcConnectionService::new(svc.pool.clone())
                    .list(ListParams::default())
                    .await
                    .unwrap()
                    .rows[0]
                    .id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap();
        svc.create(sample_input("D100", group_id)).await.unwrap();

        let outcome = svc
            .create_batch(vec![sample_input("D100", other_group.id)], false)
            .await
            .unwrap();
        match outcome {
            BatchTagOutcome::Valid { count, tags } => {
                assert_eq!(count, 1);
                let tags = tags.expect("non-dry-run reports created rows");
                assert_eq!(tags[0].name, "D100");
                assert_eq!(tags[0].collection_group_id, other_group.id);
            }
            other => panic!("expected Valid, got {other:?}"),
        }

        let all = svc.list(ListParams::default()).await.unwrap();
        assert_eq!(all.total_count, 2, "both same-named tags should exist now");
    }

    /// Same fix, exercised on the intra-batch duplicate check instead of the
    /// persisted-tag one: two rows in one request sharing a name but
    /// targeting different groups are not a same-batch conflict either
    /// (previously keyed by name alone, same bug class as the test above).
    #[tokio::test]
    async fn create_batch_does_not_flag_the_same_name_across_different_groups_within_the_request() {
        let (svc, group_id) = setup().await;
        let other_group = CollectionGroupService::new(svc.pool.clone())
            .create(CollectionGroupInput {
                name: "OtherGroup".to_string(),
                plc_connection_id: PlcConnectionService::new(svc.pool.clone())
                    .list(ListParams::default())
                    .await
                    .unwrap()
                    .rows[0]
                    .id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap();

        let outcome = svc
            .create_batch(
                vec![
                    sample_input("D100", group_id),
                    sample_input("D100", other_group.id),
                ],
                false,
            )
            .await
            .unwrap();
        match outcome {
            BatchTagOutcome::Valid { count, tags } => {
                assert_eq!(count, 2);
                let tags = tags.expect("non-dry-run reports created rows");
                assert_eq!(tags[0].collection_group_id, group_id);
                assert_eq!(tags[1].collection_group_id, other_group.id);
            }
            other => panic!("expected Valid, got {other:?}"),
        }
    }

    // --- update_batch_tx (T18-3b, bulk tag operations) ----------------------

    #[tokio::test]
    async fn batch_update_preserves_omitted_comment_and_clears_explicit_empty_comment() {
        let (svc, group_id) = setup().await;
        let mut input = sample_input("batch-comment", group_id);
        input.comment = Some("点検記録".to_string());
        let created = svc.create(input.clone()).await.unwrap();

        input.comment = None;
        input.enabled = false;
        let mut tx = svc.pool.begin().await.unwrap();
        svc.update_batch_tx(&mut tx, &[(created.id, input.clone())])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(svc.get(created.id).await.unwrap().comment, "点検記録");

        input.comment = Some(String::new());
        let mut tx = svc.pool.begin().await.unwrap();
        svc.update_batch_tx(&mut tx, &[(created.id, input)])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(svc.get(created.id).await.unwrap().comment, "");
    }

    #[tokio::test]
    async fn update_batch_tx_updates_every_row_in_one_transaction() {
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("UB-A", group_id)).await.unwrap();
        let b = svc.create(sample_input("UB-B", group_id)).await.unwrap();

        let mut input_a = sample_input("UB-A2", group_id);
        input_a.enabled = false;
        let mut input_b = sample_input("UB-B2", group_id);
        input_b.enabled = false;

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .update_batch_tx(&mut tx, &[(a.id, input_a), (b.id, input_b)])
            .await
            .expect("update_batch_tx should succeed");
        match outcome {
            BatchTagUpdateOutcome::Valid { count, tags } => {
                assert_eq!(count, 2);
                let tags = tags.expect("a non-dry-run apply returns the updated rows");
                assert_eq!(
                    tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
                    vec!["UB-A2", "UB-B2"]
                );
                assert!(tags.iter().all(|t| !t.enabled));
            }
            other => panic!("expected Valid, got {other:?}"),
        }
        tx.commit().await.expect("commit");

        let fetched_a = svc.get(a.id).await.unwrap();
        let fetched_b = svc.get(b.id).await.unwrap();
        assert_eq!(fetched_a.name, "UB-A2");
        assert_eq!(fetched_b.name, "UB-B2");
        // update_tag_sql always advances revision, batch or not.
        assert_eq!(fetched_a.revision, 2);
        assert_eq!(fetched_b.revision, 2);
    }

    #[tokio::test]
    async fn update_batch_tx_moves_a_tag_to_another_collection_group() {
        let (svc, group_id) = setup().await;
        let other_group = CollectionGroupService::new(svc.pool.clone())
            .create(CollectionGroupInput {
                name: "OtherGroup".to_string(),
                plc_connection_id: PlcConnectionService::new(svc.pool.clone())
                    .list(ListParams::default())
                    .await
                    .unwrap()
                    .rows[0]
                    .id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap();
        let tag = svc.create(sample_input("UB-Move", group_id)).await.unwrap();

        let mut moved = sample_input("UB-Move", other_group.id);
        moved.expected_revision = Some(tag.revision);

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .update_batch_tx(&mut tx, &[(tag.id, moved)])
            .await
            .expect("update_batch_tx should succeed");
        assert!(matches!(
            outcome,
            BatchTagUpdateOutcome::Valid { count: 1, .. }
        ));
        tx.commit().await.expect("commit");

        let fetched = svc.get(tag.id).await.unwrap();
        assert_eq!(fetched.collection_group_id, other_group.id);
    }

    #[tokio::test]
    async fn update_batch_tx_aggregates_a_stale_expected_revision_as_a_row_error_and_writes_nothing(
    ) {
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("UB-C", group_id)).await.unwrap();
        let b = svc.create(sample_input("UB-D", group_id)).await.unwrap();

        // Another session updates `a` first, advancing its revision to 2.
        svc.update(a.id, sample_input("UB-C-bumped", group_id))
            .await
            .expect("first update should succeed");

        let mut input_a = sample_input("UB-C-stale", group_id);
        input_a.expected_revision = Some(a.revision); // now stale (a.revision == 1)
        let input_b = sample_input("UB-D2", group_id);

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .update_batch_tx(&mut tx, &[(a.id, input_a), (b.id, input_b)])
            .await
            .expect("update_batch_tx should not error - a stale revision is a row error");
        match outcome {
            BatchTagUpdateOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert_eq!(errors[0].index, 0);
                assert_eq!(errors[0].id, a.id);
                assert!(
                    errors[0]
                        .field_errors
                        .iter()
                        .any(|e| e.field == "expectedRevision"),
                    "{errors:?}"
                );
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        tx.rollback().await.expect("rollback");

        // All-or-nothing: `b`'s row was individually fine but must still be
        // untouched - only `a`'s own prior (non-batch) update is reflected.
        let fetched_b = svc.get(b.id).await.unwrap();
        assert_eq!(fetched_b.name, "UB-D");
    }

    #[tokio::test]
    async fn update_batch_tx_flags_a_nonexistent_id() {
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("UB-E", group_id)).await.unwrap();

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .update_batch_tx(
                &mut tx,
                &[
                    (a.id, sample_input("UB-E2", group_id)),
                    (999_999, sample_input("UB-Ghost", group_id)),
                ],
            )
            .await
            .expect("update_batch_tx should not error - a missing id is a row error");
        match outcome {
            BatchTagUpdateOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert_eq!(errors[0].index, 1);
                assert_eq!(errors[0].id, 999_999);
                assert!(errors[0].field_errors.iter().any(|e| e.field == "id"));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        tx.rollback().await.expect("rollback");

        // All-or-nothing: `a`'s individually-fine row was not written either.
        let fetched_a = svc.get(a.id).await.unwrap();
        assert_eq!(fetched_a.name, "UB-E");
    }

    #[tokio::test]
    async fn update_batch_tx_rejects_the_whole_batch_when_one_row_is_invalid() {
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("UB-F", group_id)).await.unwrap();
        let b = svc.create(sample_input("UB-G", group_id)).await.unwrap();

        let mut bad = sample_input("UB-F2", group_id);
        bad.data_type = "f128".to_string(); // not in ALLOWED_DATA_TYPES

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .update_batch_tx(
                &mut tx,
                &[(a.id, bad), (b.id, sample_input("UB-G2", group_id))],
            )
            .await
            .expect("update_batch_tx should not error - it reports invalid rows instead");
        match outcome {
            BatchTagUpdateOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert_eq!(errors[0].index, 0);
                assert_eq!(errors[0].id, a.id);
                assert!(errors[0].field_errors.iter().any(|e| e.field == "dataType"));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        tx.rollback().await.expect("rollback");

        // All-or-nothing: not even the individually-valid row `b` was written.
        let fetched_a = svc.get(a.id).await.unwrap();
        let fetched_b = svc.get(b.id).await.unwrap();
        assert_eq!(fetched_a.name, "UB-F");
        assert_eq!(fetched_b.name, "UB-G");
    }

    #[tokio::test]
    async fn update_batch_tx_flags_a_name_already_used_by_another_row() {
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("UB-H", group_id)).await.unwrap();
        let b = svc.create(sample_input("UB-I", group_id)).await.unwrap();

        // `a` tries to steal `b`'s current name.
        let input_a = sample_input("UB-I", group_id);

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .update_batch_tx(&mut tx, &[(a.id, input_a)])
            .await
            .expect("update_batch_tx should not error - it reports invalid rows instead");
        match outcome {
            BatchTagUpdateOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert_eq!(errors[0].id, a.id);
                assert!(
                    errors[0]
                        .field_errors
                        .iter()
                        .any(|e| e.field == "name" && e.message == NAME_ALREADY_USED_IN_GROUP),
                    "{errors:?}"
                );
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        tx.rollback().await.expect("rollback");
        assert_eq!(svc.get(b.id).await.unwrap().name, "UB-I");
    }

    /// [`update_batch_tx_flags_a_name_already_used_by_another_row`]'s direct
    /// negative counterpart, and a regression test for the bug this task
    /// fixed: the persisted-name owner lookup used to be a plain
    /// `HashMap<String, i64>` keyed by name alone, so an existing tag in a
    /// *different* group with the same target name would either falsely
    /// block this update or (worse, since `.collect()` on a duplicate key
    /// keeps only the last row read) silently mask a genuine same-group
    /// conflict elsewhere in the batch, depending on read order. Keying by
    /// `(collection_group_id, name)` fixes both failure modes.
    #[tokio::test]
    async fn update_batch_tx_allows_a_name_already_used_by_another_row_in_a_different_group() {
        let (svc, group_id) = setup().await;
        let other_group = CollectionGroupService::new(svc.pool.clone())
            .create(CollectionGroupInput {
                name: "OtherGroup".to_string(),
                plc_connection_id: PlcConnectionService::new(svc.pool.clone())
                    .list(ListParams::default())
                    .await
                    .unwrap()
                    .rows[0]
                    .id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap();
        let a = svc.create(sample_input("UB-H2", group_id)).await.unwrap();
        // `b` owns "UB-I2", but in the *other* group - not a conflict for `a`,
        // which stays in `group_id`.
        svc.create(sample_input("UB-I2", other_group.id))
            .await
            .unwrap();

        let input_a = sample_input("UB-I2", group_id);
        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .update_batch_tx(&mut tx, &[(a.id, input_a)])
            .await
            .expect("update_batch_tx should succeed");
        assert!(
            matches!(outcome, BatchTagUpdateOutcome::Valid { count: 1, .. }),
            "{outcome:?}"
        );
        tx.commit().await.expect("commit");
        assert_eq!(svc.get(a.id).await.unwrap().name, "UB-I2");
    }

    /// Same fix, exercised on the intra-batch duplicate check: two rows in
    /// one `update_batch_tx` request renamed to the *same* name but moved
    /// into two *different* groups is not a same-batch conflict (the
    /// bulk-move UI path - `apps/banto-hub/src/lib/banto/tagBulkOps.ts` -
    /// only ever changes `collectionGroupId`, but nothing stops a future
    /// caller from combining a rename with a move in one batch).
    #[tokio::test]
    async fn update_batch_tx_does_not_flag_the_same_name_across_different_groups_within_the_request(
    ) {
        let (svc, group_id) = setup().await;
        let other_group = CollectionGroupService::new(svc.pool.clone())
            .create(CollectionGroupInput {
                name: "OtherGroup".to_string(),
                plc_connection_id: PlcConnectionService::new(svc.pool.clone())
                    .list(ListParams::default())
                    .await
                    .unwrap()
                    .rows[0]
                    .id,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .unwrap();
        let a = svc.create(sample_input("UB-K1", group_id)).await.unwrap();
        let b = svc
            .create(sample_input("UB-K2", other_group.id))
            .await
            .unwrap();

        // Both renamed to "Shared", but landing in two different groups.
        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .update_batch_tx(
                &mut tx,
                &[
                    (a.id, sample_input("Shared", group_id)),
                    (b.id, sample_input("Shared", other_group.id)),
                ],
            )
            .await
            .expect("update_batch_tx should succeed");
        assert!(
            matches!(outcome, BatchTagUpdateOutcome::Valid { count: 2, .. }),
            "{outcome:?}"
        );
        tx.commit().await.expect("commit");
        assert_eq!(svc.get(a.id).await.unwrap().name, "Shared");
        assert_eq!(svc.get(b.id).await.unwrap().name, "Shared");
    }

    #[tokio::test]
    async fn update_batch_tx_does_not_falsely_flag_a_row_that_keeps_its_own_name() {
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("UB-J", group_id)).await.unwrap();

        // Same name, only `enabled` changes - must not collide with itself.
        let mut input_a = sample_input("UB-J", group_id);
        input_a.enabled = false;

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .update_batch_tx(&mut tx, &[(a.id, input_a)])
            .await
            .expect("update_batch_tx should succeed");
        assert!(matches!(
            outcome,
            BatchTagUpdateOutcome::Valid { count: 1, .. }
        ));
        tx.commit().await.expect("commit");
        assert!(!svc.get(a.id).await.unwrap().enabled);
    }

    #[tokio::test]
    async fn update_batch_tx_with_an_empty_slice_succeeds_trivially() {
        let (svc, _group_id) = setup().await;
        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc.update_batch_tx(&mut tx, &[]).await.unwrap();
        match outcome {
            BatchTagUpdateOutcome::Valid { count, tags } => {
                assert_eq!(count, 0);
                assert_eq!(tags, Some(Vec::new()));
            }
            other => panic!("expected Valid, got {other:?}"),
        }
        tx.rollback().await.expect("rollback");
    }

    // -----------------------------------------------------------------
    // T19 S2-c1 (UX-37): delete_batch_tx
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn delete_batch_tx_deletes_every_row_in_one_transaction() {
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("DB-A", group_id)).await.unwrap();
        let b = svc.create(sample_input("DB-B", group_id)).await.unwrap();
        let c = svc.create(sample_input("DB-C", group_id)).await.unwrap();

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .delete_batch_tx(&mut tx, &[a.id, b.id])
            .await
            .expect("delete_batch_tx should succeed");
        assert!(matches!(outcome, BatchTagDeleteOutcome::Valid { count: 2 }));
        tx.commit().await.expect("commit");

        assert!(svc.get(a.id).await.is_err());
        assert!(svc.get(b.id).await.is_err());
        // Not part of the batch - must survive untouched.
        assert!(svc.get(c.id).await.is_ok());
    }

    #[tokio::test]
    async fn delete_batch_tx_flags_a_nonexistent_id_and_deletes_nothing() {
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("DB-D", group_id)).await.unwrap();

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .delete_batch_tx(&mut tx, &[a.id, 999_999])
            .await
            .expect("delete_batch_tx should not error - a missing id is a row error");
        match outcome {
            BatchTagDeleteOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1, "{errors:?}");
                assert_eq!(errors[0].index, 1);
                assert_eq!(errors[0].id, 999_999);
                assert!(errors[0].field_errors.iter().any(|e| e.field == "id"));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        tx.rollback().await.expect("rollback");

        // All-or-nothing: `a` (individually a valid id) was not deleted either.
        assert!(svc.get(a.id).await.is_ok());
    }

    #[tokio::test]
    async fn delete_batch_tx_flags_a_duplicate_id_within_the_request() {
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("DB-E", group_id)).await.unwrap();
        let b = svc.create(sample_input("DB-F", group_id)).await.unwrap();

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .delete_batch_tx(&mut tx, &[a.id, b.id, a.id])
            .await
            .expect("delete_batch_tx should not error - a duplicate id is a row error");
        match outcome {
            BatchTagDeleteOutcome::Invalid(errors) => {
                // Every occurrence of the duplicated id is flagged (index 0
                // and index 2), not just the second one onward.
                assert_eq!(errors.len(), 2, "{errors:?}");
                assert_eq!(errors[0].index, 0);
                assert_eq!(errors[0].id, a.id);
                assert_eq!(errors[1].index, 2);
                assert_eq!(errors[1].id, a.id);
                for err in &errors {
                    assert!(err.field_errors.iter().any(|e| e.field == "id"));
                }
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        tx.rollback().await.expect("rollback");

        // All-or-nothing: neither `a` nor `b` was deleted.
        assert!(svc.get(a.id).await.is_ok());
        assert!(svc.get(b.id).await.is_ok());
    }

    #[tokio::test]
    async fn delete_batch_tx_flags_every_occurrence_when_all_ids_are_identical() {
        // Regression guard for the O(n) duplicate-detection rewrite: with
        // every id in the batch the same, all occurrences (not just the
        // second one onward, and not deduplicated to one error) must be
        // flagged.
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("DB-H", group_id)).await.unwrap();

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .delete_batch_tx(&mut tx, &[a.id, a.id, a.id])
            .await
            .expect("delete_batch_tx should not error - duplicate ids are row errors");
        match outcome {
            BatchTagDeleteOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 3, "{errors:?}");
                for (expected_index, err) in errors.iter().enumerate() {
                    assert_eq!(err.index, expected_index);
                    assert_eq!(err.id, a.id);
                    assert!(err.field_errors.iter().any(|e| e.field == "id"));
                }
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        tx.rollback().await.expect("rollback");

        // All-or-nothing: `a` was not deleted.
        assert!(svc.get(a.id).await.is_ok());
    }

    #[tokio::test]
    async fn delete_batch_tx_with_an_empty_slice_succeeds_trivially() {
        let (svc, _group_id) = setup().await;
        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc.delete_batch_tx(&mut tx, &[]).await.unwrap();
        assert!(matches!(outcome, BatchTagDeleteOutcome::Valid { count: 0 }));
        tx.rollback().await.expect("rollback");
    }

    #[tokio::test]
    async fn delete_batch_tx_rolls_back_on_invalid_leaving_the_transaction_usable() {
        // All-or-nothing must be enforced by the caller's transaction, not by
        // this method silently starting/committing its own - confirm the
        // same `tx` can still be used for something else after an `Invalid`
        // outcome (i.e. this method never poisons or partially writes to the
        // connection it was given).
        let (svc, group_id) = setup().await;
        let a = svc.create(sample_input("DB-G", group_id)).await.unwrap();

        let mut tx = svc.pool.begin().await.expect("begin tx");
        let outcome = svc
            .delete_batch_tx(&mut tx, &[a.id, 999_999])
            .await
            .expect("delete_batch_tx should not error");
        assert!(matches!(outcome, BatchTagDeleteOutcome::Invalid(_)));
        // The transaction itself is still open and usable (delete_batch_tx
        // did not write anything and did not roll back on its own - that is
        // the caller's job, exactly like create_batch_tx/update_batch_tx).
        let retry = svc
            .delete_batch_tx(&mut tx, &[a.id])
            .await
            .expect("delete_batch_tx should succeed the second time");
        assert!(matches!(retry, BatchTagDeleteOutcome::Valid { count: 1 }));
        tx.commit().await.expect("commit");
        assert!(svc.get(a.id).await.is_err());
    }

    // --- #383 段階3 P2: tags under a "hub" connection --------------------

    /// A group under the registry's (only) hub connection.
    async fn hub_group(pool: &SqlitePool) -> i64 {
        let conn = PlcConnectionService::new(pool.clone())
            .create(PlcConnectionInput {
                name: "Hub".to_string(),
                protocol: HUB_PROTOCOL.to_string(),
                host: String::new(),
                port: 0,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: String::new(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("hub connection should be creatable");
        CollectionGroupService::new(pool.clone())
            .create(CollectionGroupInput {
                name: "HubGroup".to_string(),
                plc_connection_id: conn.id,
                period_ms: 1_000,
                enabled: true,
                default_writable: false,
                query_sql: None,
            })
            .await
            .expect("group under the hub connection should be creatable")
            .id
    }

    fn hub_tag(name: &str, group_id: i64, address: &str) -> TagInput {
        let mut input = sample_input(name, group_id);
        input.address = address.to_string();
        input
    }

    fn field_errors_of(err: BantoError) -> Vec<FieldError> {
        match err {
            BantoError::Validation { field_errors } => field_errors,
            other => panic!("expected Validation, got {other:?}"),
        }
    }

    #[test]
    fn validate_hub_tag_address_table() {
        let longest = format!(
            "{}.{}.{}",
            "a".repeat(100),
            "b".repeat(100),
            "c".repeat(100)
        );
        assert_eq!(longest.chars().count(), MAX_HUB_EXTERNAL_NAME_LEN);
        let too_long = format!("{longest}d");
        let cases: &[(&str, bool)] = &[
            ("PLC1.Group1.Temp", true),
            ("calc.g.t", true),
            ("ライン1.グループ.温度", true),
            ("a.b.c.d", true), // a Hub name may itself contain a dot
            ("a b.c d.e f", true),
            (&longest, true),
            ("", false),
            ("D100", false),
            ("40001", false),
            ("conn.tag", false),
            ("a,b.c.d", false),
            ("a.b.c\u{7}", false),
            ("a.b\tc.d", false),
            (&too_long, false),
        ];
        for &(address, ok) in cases {
            assert_eq!(validate_hub_tag_address(address).is_ok(), ok, "{address:?}");
        }
    }

    /// A hub tag is an ordinary `plc` tag whose address is an external name.
    /// Every numeric type and `bit` are accepted - including the 64-bit types,
    /// which are otherwise Modbus-only (the Hub serves whatever its own
    /// connections carry).
    #[tokio::test]
    async fn a_hub_tag_with_an_external_name_and_a_numeric_type_is_accepted() {
        let (svc, _) = setup().await;
        let group = hub_group(&svc.pool).await;
        for (i, data_type) in NUMERIC_DATA_TYPES.iter().enumerate() {
            let mut input = hub_tag(&format!("T{i}"), group, &format!("PLC1.G.T{i}"));
            input.data_type = (*data_type).to_string();
            let tag = svc
                .create(input)
                .await
                .unwrap_or_else(|e| panic!("{data_type} hub tag should be accepted: {e:?}"));
            assert_eq!(tag.address, format!("PLC1.G.T{i}"));
            assert!(!tag.writable);
        }
    }

    /// A PLC device address, a string type and `writable` are all refused for
    /// a hub tag, and reported together.
    #[tokio::test]
    async fn a_hub_tag_rejects_device_addresses_strings_and_writable() {
        let (svc, _) = setup().await;
        let group = hub_group(&svc.pool).await;

        let mut input = hub_tag("Bad", group, "D100");
        input.data_type = STRING_DATA_TYPE.to_string();
        input.string_length = Some(4);
        input.writable = true;
        let errors = field_errors_of(svc.create(input).await.unwrap_err());
        let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
        assert_eq!(
            fields,
            vec!["address", "dataType", "writable"],
            "{errors:?}"
        );

        let mut writable_only = hub_tag("W", group, "PLC1.G.W");
        writable_only.writable = true;
        let errors = field_errors_of(svc.create(writable_only).await.unwrap_err());
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].field, "writable");
        assert!(errors[0].message.contains("Hub"), "{}", errors[0].message);
    }

    /// The same rules hold on the transaction path, on update, and in a batch.
    #[tokio::test]
    async fn hub_tag_rules_apply_to_update_tx_and_batch() {
        let (svc, plc_group) = setup().await;
        let group = hub_group(&svc.pool).await;
        let tag = svc.create(hub_tag("T", group, "PLC1.G.T")).await.unwrap();

        let mut tx = svc.pool.begin().await.unwrap();
        let err = svc
            .update_tx(&mut tx, tag.id, hub_tag("T", group, "D200"))
            .await
            .unwrap_err();
        match err {
            TagUpdateError::Banto(BantoError::Validation { field_errors }) => {
                assert_eq!(field_errors[0].field, "address");
            }
            other => panic!("expected a Validation error, got {other:?}"),
        }
        drop(tx);

        // Moving an existing PLC tag into the hub group re-checks its address.
        let plc_tag = svc.create(sample_input("P", plc_group)).await.unwrap();
        let errors = field_errors_of(
            svc.update(plc_tag.id, sample_input("P", group))
                .await
                .unwrap_err(),
        );
        assert_eq!(errors[0].field, "address");

        match svc
            .create_batch(
                vec![
                    hub_tag("B1", group, "PLC1.G.B1"),
                    hub_tag("B2", group, "PLC1"),
                ],
                true,
            )
            .await
            .unwrap()
        {
            BatchTagOutcome::Invalid(errors) => {
                assert_eq!(errors.len(), 1);
                assert_eq!(errors[0].index, 1);
                assert_eq!(errors[0].field_errors[0].field, "address");
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    /// The existing species rules still apply under a hub connection:
    /// computed/internal/db tags cannot live there.
    #[tokio::test]
    async fn only_plc_tags_can_live_under_a_hub_connection() {
        let (svc, _) = setup().await;
        let group = hub_group(&svc.pool).await;
        let mut computed = hub_tag("C", group, "");
        computed.tag_kind = COMPUTED_TAG_KIND.to_string();
        computed.expression = Some("1".to_string());
        let errors = field_errors_of(svc.create(computed).await.unwrap_err());
        assert_eq!(errors[0].field, "tagKind");

        let mut db = hub_tag("D", group, "col");
        db.tag_kind = DB_TAG_KIND.to_string();
        let errors = field_errors_of(svc.create(db).await.unwrap_err());
        assert_eq!(errors[0].field, "tagKind");
    }

    /// A second group under the (single) hub connection.
    async fn second_hub_group(pool: &SqlitePool) -> i64 {
        let conn_id: i64 =
            sqlx::query_scalar("SELECT id FROM plc_connections WHERE protocol = 'hub'")
                .fetch_one(pool)
                .await
                .unwrap();
        CollectionGroupService::new(pool.clone())
            .create(CollectionGroupInput {
                name: "HubGroup2".to_string(),
                plc_connection_id: conn_id,
                period_ms: 1_000,
                enabled: true,
                default_writable: false,
                query_sql: None,
            })
            .await
            .unwrap()
            .id
    }

    fn expect_address_taken(err: BantoError) {
        let errors = field_errors_of(err);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].field, "address");
        assert!(
            errors[0].message.contains("既に登録"),
            "{}",
            errors[0].message
        );
    }

    /// #383 段階3 P4 (2026-10-11, Codex): a Hub tag's external name is unique
    /// across the registry on **every** write path - create, create_tx,
    /// update, update_tx - not only in ChronoGazer's "Hub から追加". The same
    /// address under a PLC connection is unaffected, and a tag keeps its own
    /// address on update.
    #[tokio::test]
    async fn a_hub_external_name_is_unique_on_single_writes() {
        let (svc, plc_group) = setup().await;
        let group = hub_group(&svc.pool).await;
        let other_group = second_hub_group(&svc.pool).await;
        let first = svc.create(hub_tag("A", group, "PLC1.G.A")).await.unwrap();

        expect_address_taken(
            svc.create(hub_tag("A2", other_group, "PLC1.G.A"))
                .await
                .unwrap_err(),
        );
        let mut tx = svc.pool.begin().await.unwrap();
        expect_address_taken(
            svc.create_tx(&mut tx, hub_tag("A3", other_group, " PLC1.G.A "))
                .await
                .unwrap_err(),
        );
        drop(tx);

        // Updating a tag without changing its address is not a conflict.
        svc.update(first.id, hub_tag("A-renamed", group, "PLC1.G.A"))
            .await
            .expect("own address");
        let second = svc.create(hub_tag("B", group, "PLC1.G.B")).await.unwrap();
        expect_address_taken(
            svc.update(second.id, hub_tag("B", group, "PLC1.G.A"))
                .await
                .unwrap_err(),
        );
        let mut tx = svc.pool.begin().await.unwrap();
        match svc
            .update_tx(&mut tx, second.id, hub_tag("B", group, "PLC1.G.A"))
            .await
            .unwrap_err()
        {
            TagUpdateError::Banto(err) => expect_address_taken(err),
            other => panic!("expected Banto(Validation), got {other:?}"),
        }
        drop(tx);

        // The same string as a PLC address elsewhere is not a Hub tag.
        let mut plc = sample_input("P", plc_group);
        plc.address = "40001".to_string();
        svc.create(plc).await.unwrap();
    }

    /// The batch paths report duplicates per row: against existing tags and
    /// within the request itself, for create_batch, create_batch_tx and
    /// update_batch_tx.
    #[tokio::test]
    async fn a_hub_external_name_is_unique_in_batches() {
        let (svc, _) = setup().await;
        let group = hub_group(&svc.pool).await;
        svc.create(hub_tag("A", group, "PLC1.G.A")).await.unwrap();
        let fields_by_index = |errors: Vec<BatchTagError>| -> Vec<(usize, Vec<String>)> {
            errors
                .into_iter()
                .map(|e| {
                    (
                        e.index,
                        e.field_errors.into_iter().map(|f| f.field).collect(),
                    )
                })
                .collect()
        };

        let rows = vec![
            hub_tag("X", group, "PLC1.G.A"),
            hub_tag("Y", group, "PLC1.G.Y"),
            hub_tag("Z", group, "PLC1.G.Y"),
            hub_tag("OK", group, "PLC1.G.OK"),
        ];
        let expected = vec![
            (0, vec!["address".to_string()]),
            (1, vec!["address".to_string()]),
            (2, vec!["address".to_string()]),
        ];
        match svc.create_batch(rows.clone(), true).await.unwrap() {
            BatchTagOutcome::Invalid(errors) => assert_eq!(fields_by_index(errors), expected),
            other => panic!("expected Invalid, got {other:?}"),
        }
        let mut tx = svc.pool.begin().await.unwrap();
        match svc.create_batch_tx(&mut tx, &rows).await.unwrap() {
            BatchTagOutcome::Invalid(errors) => assert_eq!(fields_by_index(errors), expected),
            other => panic!("expected Invalid, got {other:?}"),
        }
        drop(tx);

        let other = svc.create(hub_tag("B", group, "PLC1.G.B")).await.unwrap();
        let mut tx = svc.pool.begin().await.unwrap();
        match svc
            .update_batch_tx(&mut tx, &[(other.id, hub_tag("B", group, "PLC1.G.A"))])
            .await
            .unwrap()
        {
            BatchTagUpdateOutcome::Invalid(errors) => {
                assert_eq!(errors[0].id, other.id);
                assert_eq!(errors[0].field_errors[0].field, "address");
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        drop(tx);
    }

    /// The migration-0020 triggers refuse a duplicate even when the
    /// application check is bypassed (a write racing past the check), and
    /// the error maps to the same `address` field.
    #[tokio::test]
    async fn the_trigger_refuses_a_duplicate_that_bypasses_the_check() {
        let (svc, _) = setup().await;
        let group = hub_group(&svc.pool).await;
        let a = svc.create(hub_tag("A", group, "PLC1.G.A")).await.unwrap();
        let b = svc.create(hub_tag("B", group, "PLC1.G.B")).await.unwrap();

        let insert = sqlx::query(
            "INSERT INTO tags (name, collection_group_id, address, data_type, string_encoding,              decimals, enabled, writable, tag_kind, retain)              VALUES ('A2', ?, 'PLC1.G.A', 'f32', 'utf8', 0, 1, 0, 'plc', 0)",
        )
        .bind(group)
        .execute(&svc.pool)
        .await
        .unwrap_err();
        expect_address_taken(map_tag_write_error(insert));

        let update = sqlx::query("UPDATE tags SET address = 'PLC1.G.A' WHERE id = ?")
            .bind(b.id)
            .execute(&svc.pool)
            .await
            .unwrap_err();
        assert!(
            update
                .as_database_error()
                .is_some_and(|e| e.message().contains(HUB_EXTERNAL_NAME_TRIGGER_MESSAGE)),
            "{update:?}"
        );
        // A tag may keep (rewrite) its own address.
        sqlx::query("UPDATE tags SET address = 'PLC1.G.A' WHERE id = ?")
            .bind(a.id)
            .execute(&svc.pool)
            .await
            .expect("own address is not a duplicate");
    }

    /// #383 段階3 P4: a hub tag refuses a real scaling (the Hub sends
    /// engineering values - converting again would double-scale), on create,
    /// on update and in a batch, while an identity mapping and no scaling at
    /// all are accepted.
    #[tokio::test]
    async fn a_hub_tag_refuses_a_non_identity_scaling() {
        let (svc, _) = setup().await;
        let group = hub_group(&svc.pool).await;

        let scaled = |name: &str, raw: (f64, f64), eng: (f64, f64)| {
            let mut input = hub_tag(name, group, &format!("PLC1.G.{name}"));
            input.raw_lo = Some(raw.0);
            input.raw_hi = Some(raw.1);
            input.eng_lo = Some(eng.0);
            input.eng_hi = Some(eng.1);
            input
        };

        let errors = field_errors_of(
            svc.create(scaled("S", (0.0, 4000.0), (0.0, 100.0)))
                .await
                .unwrap_err(),
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].field, "scaling");
        assert!(errors[0].message.contains("Hub"), "{}", errors[0].message);

        // An offset alone (same span) is still a conversion.
        let errors = field_errors_of(
            svc.create(scaled("O", (0.0, 100.0), (10.0, 110.0)))
                .await
                .unwrap_err(),
        );
        assert_eq!(errors[0].field, "scaling");

        // Identity and no scaling at all are accepted.
        svc.create(scaled("I", (0.0, 100.0), (0.0, 100.0)))
            .await
            .expect("an identity scaling changes nothing");
        let plain = svc
            .create(hub_tag("P", group, "PLC1.G.P"))
            .await
            .expect("a hub tag without scaling is accepted");

        // Update and batch hold the same rule.
        let errors = field_errors_of(
            svc.update(plain.id, scaled("P", (0.0, 1.0), (0.0, 2.0)))
                .await
                .unwrap_err(),
        );
        assert_eq!(errors[0].field, "scaling");
        match svc
            .create_batch(vec![scaled("B", (0.0, 1.0), (0.0, 2.0))], true)
            .await
            .unwrap()
        {
            BatchTagOutcome::Invalid(errors) => {
                assert_eq!(errors[0].field_errors[0].field, "scaling");
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    /// The scaling rule is hub-only: a PLC tag keeps its scaling.
    #[tokio::test]
    async fn a_plc_tag_still_accepts_scaling() {
        let (svc, plc_group) = setup().await;
        let mut input = sample_input("Scaled", plc_group);
        input.raw_lo = Some(0.0);
        input.raw_hi = Some(4000.0);
        input.eng_lo = Some(0.0);
        input.eng_hi = Some(100.0);
        svc.create(input)
            .await
            .expect("scaling outside the hub is unchanged");
    }

    /// Outside a hub connection nothing changes: the 64-bit types are still
    /// Modbus-only (SLMP rejects them) - the hub exemption is not a general
    /// relaxation.
    #[tokio::test]
    async fn the_64bit_rule_is_unchanged_outside_the_hub() {
        let (svc, _) = setup().await;
        let slmp = slmp_group(&svc.pool).await;
        let mut input = sample_input("Wide", slmp);
        input.address = "D100".to_string();
        input.data_type = "f64".to_string();
        let errors = field_errors_of(svc.create(input).await.unwrap_err());
        assert_eq!(errors[0].field, "dataType");
    }

    // --- R2a-2a: tags under a "push" connection --------------------------

    /// A new `push` connection named `name` with one group; returns the group id.
    async fn push_group(pool: &SqlitePool, name: &str) -> i64 {
        let conn = PlcConnectionService::new(pool.clone())
            .create(PlcConnectionInput {
                name: name.to_string(),
                protocol: PUSH_PROTOCOL.to_string(),
                host: String::new(),
                port: 0,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: String::new(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("push connection should be creatable");
        push_group_under(pool, conn.id, &format!("{name}-g")).await
    }

    async fn push_group_under(pool: &SqlitePool, connection_id: i64, name: &str) -> i64 {
        CollectionGroupService::new(pool.clone())
            .create(CollectionGroupInput {
                name: name.to_string(),
                plc_connection_id: connection_id,
                period_ms: 1_000,
                enabled: true,
                default_writable: false,
                query_sql: None,
            })
            .await
            .expect("group under the push connection should be creatable")
            .id
    }

    fn expect_key_taken(err: BantoError) {
        let errors = field_errors_of(err);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].field, "address");
        assert!(
            errors[0].message.contains("既に使われています"),
            "{}",
            errors[0].message
        );
    }

    /// §3.3 の表: キーの規則・`string` 不可・`writable` 不可・恒等でないスケーリング
    /// 不可を一度に全部返す。64bit 型と bit は通り、キーは前後の空白を除いて保存。
    #[tokio::test]
    async fn push_tag_rules() {
        let (svc, _) = setup().await;
        let group = push_group(&svc.pool, "Bridge1").await;

        let mut bad = hub_tag("Bad", group, &"k".repeat(257));
        bad.writable = true;
        bad.raw_lo = Some(0.0);
        bad.raw_hi = Some(100.0);
        bad.eng_lo = Some(0.0);
        bad.eng_hi = Some(10.0);
        let fields: Vec<String> = field_errors_of(svc.create(bad).await.unwrap_err())
            .into_iter()
            .map(|e| e.field)
            .collect();
        assert_eq!(fields, ["address", "writable", "scaling"]);

        let mut text = hub_tag("Text", group, "k.text");
        text.data_type = STRING_DATA_TYPE.to_string();
        text.string_length = Some(4);
        let errors = field_errors_of(svc.create(text).await.unwrap_err());
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].field, "dataType");

        let errors = field_errors_of(
            svc.create(hub_tag("Ctl", group, "a\u{7}b"))
                .await
                .unwrap_err(),
        );
        assert_eq!(errors[0].field, "address");

        // 64bit 型も可（Modbus 限定の規則の外）、恒等のスケーリングは通る、キーは
        // 前後の空白を除いて保存、大文字小文字はそのまま。
        let mut wide = hub_tag("Wide", group, "  Line1/Temp ");
        wide.data_type = "f64".to_string();
        wide.raw_lo = Some(0.0);
        wide.raw_hi = Some(1.0);
        wide.eng_lo = Some(0.0);
        wide.eng_hi = Some(1.0);
        let created = svc.create(wide).await.expect("f64 push tag");
        assert_eq!(created.address, "Line1/Temp");
        let mut bit = hub_tag("Run", group, "line1/temp");
        bit.data_type = "bit".to_string();
        svc.create(bit).await.expect("case differs -> another key");

        // computed / internal / db は push 接続の下に置けない（既存の種別の規則）。
        let mut db = hub_tag("Db", group, "v");
        db.tag_kind = DB_TAG_KIND.to_string();
        let errors = field_errors_of(svc.create(db).await.unwrap_err());
        assert_eq!(errors[0].field, "tagKind");
    }

    /// キーは**接続ごとに**一意（§3.3）: 同じ接続の別のグループでも断り、別の接続
    /// なら同じキーを使える。create / create_tx / update / update_tx のどれでも。
    #[tokio::test]
    async fn a_push_key_is_unique_per_connection_on_single_writes() {
        let (svc, plc_group) = setup().await;
        let group = push_group(&svc.pool, "Bridge1").await;
        let conn_id: i64 =
            sqlx::query_scalar("SELECT plc_connection_id FROM collection_groups WHERE id = ?")
                .bind(group)
                .fetch_one(&svc.pool)
                .await
                .unwrap();
        let sibling = push_group_under(&svc.pool, conn_id, "Bridge1-g2").await;
        let other = push_group(&svc.pool, "Bridge2").await;

        let first = svc.create(hub_tag("A", group, "line1.temp")).await.unwrap();
        expect_key_taken(
            svc.create(hub_tag("A2", sibling, "line1.temp"))
                .await
                .unwrap_err(),
        );
        let mut tx = svc.pool.begin().await.unwrap();
        expect_key_taken(
            svc.create_tx(&mut tx, hub_tag("A3", sibling, " line1.temp "))
                .await
                .unwrap_err(),
        );
        drop(tx);
        svc.create(hub_tag("A", other, "line1.temp"))
            .await
            .expect("another push connection may reuse the key");

        svc.update(first.id, hub_tag("A-renamed", group, "line1.temp"))
            .await
            .expect("own key");
        let second = svc
            .create(hub_tag("B", sibling, "line1.run"))
            .await
            .unwrap();
        expect_key_taken(
            svc.update(second.id, hub_tag("B", sibling, "line1.temp"))
                .await
                .unwrap_err(),
        );
        let mut tx = svc.pool.begin().await.unwrap();
        match svc
            .update_tx(&mut tx, second.id, hub_tag("B", sibling, "line1.temp"))
            .await
            .unwrap_err()
        {
            TagUpdateError::Banto(err) => expect_key_taken(err),
            other => panic!("expected Banto(Validation), got {other:?}"),
        }
        drop(tx);

        // A PLC address with the same text elsewhere is unaffected.
        let mut plc = sample_input("P", plc_group);
        plc.address = "40001".to_string();
        svc.create(plc).await.unwrap();
    }

    /// The batch paths report push-key duplicates per row (against existing
    /// tags and within the request), scoped to the connection: the same key
    /// under two push connections in one batch is fine.
    #[tokio::test]
    async fn a_push_key_is_unique_per_connection_in_batches() {
        let (svc, _) = setup().await;
        let group = push_group(&svc.pool, "Bridge1").await;
        let other = push_group(&svc.pool, "Bridge2").await;
        svc.create(hub_tag("A", group, "k.a")).await.unwrap();
        let by_index = |errors: Vec<BatchTagError>| -> Vec<(usize, Vec<String>)> {
            errors
                .into_iter()
                .map(|e| {
                    (
                        e.index,
                        e.field_errors.into_iter().map(|f| f.message).collect(),
                    )
                })
                .collect()
        };
        let rows = vec![
            hub_tag("X", group, "k.a"),
            hub_tag("Y", group, "k.y"),
            hub_tag("Z", group, "k.y"),
            hub_tag("Y", other, "k.y"),
            hub_tag("OK", group, "k.ok"),
        ];
        let check = |errors: Vec<BatchTagError>| {
            let got = by_index(errors);
            assert_eq!(
                got.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
                [0, 1, 2],
                "{got:?}"
            );
            assert!(got[0].1[0].contains("既に使われています"), "{got:?}");
            assert_eq!(got[1].1, [DUPLICATE_PUSH_KEY_IN_BATCH]);
            assert_eq!(got[2].1, [DUPLICATE_PUSH_KEY_IN_BATCH]);
        };
        match svc.create_batch(rows.clone(), true).await.unwrap() {
            BatchTagOutcome::Invalid(errors) => check(errors),
            other => panic!("expected Invalid, got {other:?}"),
        }
        let mut tx = svc.pool.begin().await.unwrap();
        match svc.create_batch_tx(&mut tx, &rows).await.unwrap() {
            BatchTagOutcome::Invalid(errors) => check(errors),
            other => panic!("expected Invalid, got {other:?}"),
        }
        drop(tx);

        let b = svc.create(hub_tag("B", group, "k.b")).await.unwrap();
        let mut tx = svc.pool.begin().await.unwrap();
        match svc
            .update_batch_tx(&mut tx, &[(b.id, hub_tag("B", group, "k.a"))])
            .await
            .unwrap()
        {
            BatchTagUpdateOutcome::Invalid(errors) => {
                assert_eq!(errors[0].id, b.id);
                assert_eq!(errors[0].field_errors[0].field, "address");
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
        drop(tx);
    }

    /// Migration 0024's triggers refuse a duplicate key under the same push
    /// connection even when the application check is bypassed, allow it
    /// under another connection, and the error maps to the `address` field.
    #[tokio::test]
    async fn the_push_trigger_refuses_a_duplicate_that_bypasses_the_check() {
        let (svc, _) = setup().await;
        let group = push_group(&svc.pool, "Bridge1").await;
        let other = push_group(&svc.pool, "Bridge2").await;
        let a = svc.create(hub_tag("A", group, "k.a")).await.unwrap();
        let b = svc.create(hub_tag("B", group, "k.b")).await.unwrap();
        let insert_sql = "INSERT INTO tags (name, collection_group_id, address, data_type, \
             string_encoding, decimals, enabled, writable, tag_kind, retain) \
             VALUES (?, ?, 'k.a', 'f32', 'utf8', 0, 1, 0, 'plc', 0)";

        let insert = sqlx::query(insert_sql)
            .bind("A2")
            .bind(group)
            .execute(&svc.pool)
            .await
            .unwrap_err();
        expect_key_taken(map_tag_write_error(insert));
        sqlx::query(insert_sql)
            .bind("A")
            .bind(other)
            .execute(&svc.pool)
            .await
            .expect("another push connection may use the same key");

        let update = sqlx::query("UPDATE tags SET address = 'k.a' WHERE id = ?")
            .bind(b.id)
            .execute(&svc.pool)
            .await
            .unwrap_err();
        assert!(
            update
                .as_database_error()
                .is_some_and(|e| e.message().contains(PUSH_KEY_TRIGGER_MESSAGE)),
            "{update:?}"
        );
        sqlx::query("UPDATE tags SET address = 'k.a' WHERE id = ?")
            .bind(a.id)
            .execute(&svc.pool)
            .await
            .expect("own key is not a duplicate");
    }

    #[test]
    fn duplicate_unique_addresses_scopes_push_keys_by_connection() {
        let hub = |a: &str| Some(UniqueAddress::Hub(a.to_string()));
        let push = |c: i64, k: &str| {
            Some(UniqueAddress::Push {
                connection_id: c,
                key: k.to_string(),
            })
        };
        let rows = vec![
            hub("x"),
            push(1, "x"),
            push(2, "x"),
            None,
            push(1, "x"),
            hub("x"),
        ];
        assert_eq!(duplicate_unique_addresses(&rows), vec![1, 4, 0, 5]);
    }

    /// PR #753 review P2, service side: a group that has tags cannot move
    /// into, out of, or between push connections (update and update_tx), so
    /// the reviewer's repro - B's group with "temperature" moved under A,
    /// which already has "temperature" - cannot happen, and PLC tags that
    /// break the push rules cannot ride in. Empty groups move freely and an
    /// in-place update of a push group is not a move.
    #[tokio::test]
    async fn groups_with_tags_cannot_move_into_out_of_or_between_push_connections() {
        let (svc, plc_group) = setup().await;
        let groups = CollectionGroupService::new(svc.pool.clone());
        let ga = push_group(&svc.pool, "A").await;
        let gb = push_group(&svc.pool, "B").await;
        svc.create(hub_tag("t", ga, "temperature")).await.unwrap();
        svc.create(hub_tag("t", gb, "temperature")).await.unwrap();
        let conn_of = |group: i64| {
            let pool = svc.pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT plc_connection_id FROM collection_groups WHERE id = ?",
                )
                .bind(group)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let a = conn_of(ga).await;
        let b = conn_of(gb).await;
        let plc_conn = conn_of(plc_group).await;
        let input = |name: &str, conn: i64| CollectionGroupInput {
            name: name.to_string(),
            plc_connection_id: conn,
            period_ms: 1_000,
            enabled: true,
            default_writable: false,
            query_sql: None,
        };
        let expect_move_refused = |err: BantoError| {
            let errors = field_errors_of(err);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].field, "plcConnectionId");
            assert!(errors[0].message.contains("push"), "{}", errors[0].message);
        };

        // push -> push (the repro), with update and update_tx.
        expect_move_refused(groups.update(gb, input("B-g", a)).await.unwrap_err());
        let mut tx = svc.pool.begin().await.unwrap();
        expect_move_refused(
            groups
                .update_tx(&mut tx, gb, input("B-g", a))
                .await
                .unwrap_err(),
        );
        drop(tx);
        // push -> modbus and modbus -> push (a writable/scaled PLC tag would ride in).
        expect_move_refused(groups.update(gb, input("B-g", plc_conn)).await.unwrap_err());
        let mut plc_tag = sample_input("w", plc_group);
        plc_tag.writable = true;
        svc.create(plc_tag).await.unwrap();
        expect_move_refused(groups.update(plc_group, input("G1", a)).await.unwrap_err());
        let keys_in_a: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM tags t JOIN collection_groups g ON g.id = t.collection_group_id \
             WHERE g.plc_connection_id = ?",
        )
        .bind(a)
        .fetch_one(&svc.pool)
        .await
        .unwrap();
        assert_eq!(keys_in_a, 1);

        // In place is not a move; an empty group may move anywhere.
        groups
            .update(gb, input("B-renamed", b))
            .await
            .expect("same connection");
        let empty = push_group_under(&svc.pool, b, "empty").await;
        groups
            .update(empty, input("empty", a))
            .await
            .expect("empty push -> push");
        groups
            .update(empty, input("empty", plc_conn))
            .await
            .expect("empty push -> modbus");
    }

    // ---- R2b-2b: registry mode (docs/hub/driver/banto-hub-driver-address-design.md §3) ----------
    //
    // The real Modbus / SLMP drivers live in crates that depend on this one, so these
    // tests use fakes with the same *shape* of behavior: `modbus-tcp` canonicalizes to
    // UPPER case, `slmp` to lower case (so a move between them rewrites every address),
    // both refuse `!` (a grammar error), `slmp` additionally refuses `string` and the
    // 64-bit types (and leaves them out of `supported_kinds`, so the refusal is the
    // R2b-6b `dataType` error), and an address starting with `r` is a read-only area. The same
    // cases against the real drivers (`40001` -> `400001`, `d100` -> `D100`) are in
    // `crates/banto-drivers/tests/tag_canonical.rs`.
    mod registry_mode {
        use super::*;
        use banto_driver_api::{
            AddressError, Capabilities, DriverAddress, DriverBase, DriverDescriptor, DriverEntry,
            DriverId, Settings, TagKind,
        };

        struct CanonDriver {
            descriptor: DriverDescriptor,
            lower: bool,
        }

        impl DriverBase for CanonDriver {
            fn descriptor(&self) -> &DriverDescriptor {
                &self.descriptor
            }
            fn validate_config(&self, _: &Settings) -> Vec<banto_driver_api::FieldError> {
                Vec::new()
            }
            fn parse_address(
                &self,
                text: &str,
                kind: &TagKind,
            ) -> Result<DriverAddress, AddressError> {
                let id = self.descriptor.id.clone();
                let text = text.trim();
                if text.is_empty() || text.contains('!') {
                    return Err(AddressError::new(format!(
                        "{text:?} は {id} のアドレスとして読めません"
                    )));
                }
                // Model the SLMP last-device occupancy boundary: one word
                // fits at D16777215, but a wider string runs past it.
                if text.eq_ignore_ascii_case("D16777215") && kind.word_count() > 1 {
                    return Err(AddressError::new("read extends beyond the final device"));
                }
                if self.lower {
                    if matches!(kind, TagKind::Str { .. }) {
                        return Err(AddressError::new(format!("{id} は string を読めません")));
                    }
                    if kind.word_count() == 4 {
                        return Err(AddressError::new(format!("{id} は 64 bit を読めません")));
                    }
                }
                let canonical = if self.lower {
                    text.to_lowercase()
                } else {
                    text.to_uppercase()
                };
                let read_only = canonical.to_lowercase().starts_with('r');
                Ok(DriverAddress::new(
                    id,
                    canonical,
                    if read_only { "read area" } else { "area" },
                    !read_only,
                    kind.word_count(),
                ))
            }
            fn offset_address(
                &self,
                canonical: &str,
                _: &TagKind,
                _: i64,
            ) -> Result<String, AddressError> {
                Ok(canonical.to_string())
            }
            fn address_help(&self) -> String {
                String::new()
            }
            /// In step with `parse_address` (C20): the UPPER fake reads every kind, the
            /// lower one keeps the default (no 64-bit, no `string`).
            fn supported_kinds(&self) -> Vec<banto_driver_api::KindName> {
                use banto_driver_api::{DataType, KindName};
                if self.lower {
                    return [
                        DataType::Bit,
                        DataType::I16,
                        DataType::U16,
                        DataType::I32,
                        DataType::U32,
                        DataType::F32,
                    ]
                    .into_iter()
                    .map(KindName::Numeric)
                    .collect();
                }
                [
                    DataType::Bit,
                    DataType::I16,
                    DataType::U16,
                    DataType::I32,
                    DataType::U32,
                    DataType::F32,
                    DataType::I64,
                    DataType::U64,
                    DataType::F64,
                ]
                .into_iter()
                .map(KindName::Numeric)
                .chain([KindName::String])
                .collect()
            }
        }

        /// `modbus-tcp` (UPPER), `slmp` (lower) and the real `push` key grammar.
        fn registry() -> Arc<DriverRegistry> {
            struct PushDriver(DriverDescriptor);
            impl DriverBase for PushDriver {
                fn descriptor(&self) -> &DriverDescriptor {
                    &self.0
                }
                fn validate_config(&self, _: &Settings) -> Vec<banto_driver_api::FieldError> {
                    Vec::new()
                }
                fn parse_address(
                    &self,
                    text: &str,
                    kind: &TagKind,
                ) -> Result<DriverAddress, AddressError> {
                    let key = validate_push_key(text).map_err(AddressError::new)?;
                    Ok(DriverAddress::new(
                        self.0.id.clone(),
                        key,
                        "key",
                        false,
                        kind.word_count(),
                    ))
                }
                fn offset_address(
                    &self,
                    c: &str,
                    _: &TagKind,
                    _: i64,
                ) -> Result<String, AddressError> {
                    Ok(c.to_string())
                }
                fn address_help(&self) -> String {
                    String::new()
                }
            }
            let descriptor = |id: &str| {
                DriverDescriptor::new(
                    DriverId::new(id).unwrap(),
                    "0.0.0",
                    id,
                    Capabilities::READ_ONLY,
                )
            };
            let mut registry = DriverRegistry::new();
            for (id, lower) in [("modbus-tcp", false), ("slmp", true)] {
                registry
                    .register(DriverEntry::host_provided(Arc::new(CanonDriver {
                        descriptor: descriptor(id),
                        lower,
                    })))
                    .unwrap();
            }
            registry
                .register(DriverEntry::host_provided(Arc::new(PushDriver(
                    descriptor("push"),
                ))))
                .unwrap();
            Arc::new(registry)
        }

        fn probe<'a>(tag_kind: &'a str, address: &'a str, data_type: &'a str) -> AddressProbe<'a> {
            AddressProbe {
                tag_kind,
                address,
                data_type,
                string_length: None,
                string_encoding: "utf8",
            }
        }

        /// `parse_tag_address` runs the field validation first: an invalid `dataType`
        /// is an error even though `normalize_tag_address` alone would return the
        /// spelling without one (no `kind` can be built), and the verdict of a valid
        /// input is exactly `normalize_tag_address`'s.
        #[test]
        fn parse_tag_address_validates_fields_before_the_address() {
            let registry = registry();
            let bad = parse_tag_address(
                "PLC1",
                "modbus-tcp",
                &probe("plc", "abc", "nope"),
                &registry,
            )
            .unwrap_err();
            assert!(bad.iter().all(|e| e.field == "dataType"), "{bad:?}");
            let ok = parse_tag_address(
                "PLC1",
                "modbus-tcp",
                &probe("plc", " abc ", "u16"),
                &registry,
            )
            .unwrap();
            assert_eq!(ok.canonical, "ABC");
            assert!(ok.parsed.is_some());
            // `computed` needs no expression for an address verdict.
            let computed =
                parse_tag_address("calc", "virtual", &probe("computed", "", "f64"), &registry)
                    .unwrap();
            assert_eq!(computed.canonical, "");
            assert!(parse_tag_address(
                "calc",
                "virtual",
                &probe("computed", "x", "f64"),
                &registry
            )
            .is_err());
        }

        /// (legacy service on the PLC1 / modbus-tcp group of [`setup`], the same pool
        /// with a registry, the group id).
        async fn reg_setup() -> (TagService, TagService, i64) {
            let (legacy, group) = setup().await;
            let reg = TagService::with_registry(legacy.pool.clone(), registry());
            (legacy, reg, group)
        }

        /// This test registry admits strings under SLMP and models the real
        /// driver's final-device occupancy rule without a crate dependency
        /// cycle (the real SLMP driver already depends on banto-tags).
        async fn slmp_string_boundary_setup() -> (TagService, TagService, i64) {
            let (legacy, _) = setup().await;
            let group = slmp_group(&legacy.pool).await;
            let mut registry = DriverRegistry::new();
            registry
                .register(DriverEntry::host_provided(Arc::new(CanonDriver {
                    descriptor: DriverDescriptor::new(
                        DriverId::new("slmp").unwrap(),
                        "0.0.0",
                        "slmp",
                        Capabilities::READ_ONLY,
                    ),
                    lower: false,
                })))
                .unwrap();
            let tags = TagService::with_registry(legacy.pool.clone(), Arc::new(registry));
            (legacy, tags, group)
        }

        /// **Parse and write share one `BEGIN IMMEDIATE` transaction** (design §3.2,
        /// owner review of #782). Another writer holds the write lock and changes the
        /// connection's protocol modbus-tcp -> slmp; the registry `create` of `Abc`
        /// (modbus-tcp canonicalises to `ABC`, slmp to `abc`) must neither complete
        /// while the lock is held nor store the old driver's form under the new
        /// protocol: it waits at its own `BEGIN IMMEDIATE`, then reads the committed
        /// protocol and is parsed by the NEW driver. (With the old pool path the
        /// protocol was read before the INSERT waited for the lock, and `ABC` landed
        /// under slmp.) The only wait is a bounded "has not completed" check; the
        /// release is explicit, so the outcome does not depend on timing.
        #[tokio::test]
        async fn registry_create_parses_inside_the_write_transaction() {
            let path = std::env::temp_dir().join(format!(
                "banto-tags-reg-create-{}-{}.db",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let pool_a = banto_storage::connect_sqlite(&path)
                .await
                .expect("connect a");
            let (_legacy, group) = setup_on(pool_a.clone()).await;
            let svc = TagService::with_registry(pool_a.clone(), registry());
            let conn_id: i64 =
                sqlx::query_scalar("SELECT plc_connection_id FROM collection_groups WHERE id = ?")
                    .bind(group)
                    .fetch_one(&pool_a)
                    .await
                    .unwrap();

            // The "other writer": holds the write lock and changes the protocol.
            let pool_b = banto_storage::connect_sqlite(&path)
                .await
                .expect("connect b");
            let mut writer = pool_b.acquire().await.expect("acquire b");
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut *writer)
                .await
                .unwrap();
            sqlx::query("UPDATE plc_connections SET protocol = 'slmp' WHERE id = ?")
                .bind(conn_id)
                .execute(&mut *writer)
                .await
                .unwrap();

            let svc_a = svc.clone();
            let mut create =
                tokio::spawn(async move { svc_a.create(tag_at("race", group, "Abc")).await });
            // Still blocked on the write lock (well inside the 5 s busy_timeout).
            let pending =
                tokio::time::timeout(std::time::Duration::from_millis(300), &mut create).await;
            assert!(pending.is_err(), "create must wait for the write lock");

            sqlx::query("COMMIT").execute(&mut *writer).await.unwrap();
            drop(writer);

            let created = create
                .await
                .expect("join")
                .expect("create after the commit");
            assert_eq!(
                created.address, "abc",
                "parsed by the committed (slmp) driver, not the old modbus-tcp one"
            );
            let stored: String = sqlx::query_scalar("SELECT address FROM tags WHERE name = 'race'")
                .fetch_one(&pool_a)
                .await
                .unwrap();
            assert_eq!(stored, "abc");

            pool_a.close().await;
            pool_b.close().await;
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
            }
        }

        fn conn_input(name: &str, protocol: &str) -> PlcConnectionInput {
            PlcConnectionInput {
                name: name.to_string(),
                protocol: protocol.to_string(),
                host: "10.0.0.9".to_string(),
                port: 502,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            }
        }

        /// A connection of `protocol` with one group under it: (connection id, group id).
        async fn conn_and_group(pool: &SqlitePool, name: &str, protocol: &str) -> (i64, i64) {
            let conn = PlcConnectionService::new(pool.clone())
                .create(conn_input(name, protocol))
                .await
                .unwrap();
            let group = CollectionGroupService::new(pool.clone())
                .create(CollectionGroupInput {
                    name: format!("{name}-g"),
                    plc_connection_id: conn.id,
                    period_ms: 1_000,
                    enabled: true,
                    default_writable: true,
                    query_sql: None,
                })
                .await
                .unwrap();
            (conn.id, group.id)
        }

        fn tag_at(name: &str, group: i64, address: &str) -> TagInput {
            let mut input = sample_input(name, group);
            input.address = address.to_string();
            input
        }

        fn string_tag(name: &str, group: i64, address: &str) -> TagInput {
            let mut input = tag_at(name, group, address);
            input.data_type = "string".to_string();
            input.string_length = Some(4);
            input
        }

        fn fields(errors: &[FieldError]) -> Vec<(&str, &str)> {
            errors
                .iter()
                .map(|e| (e.field.as_str(), e.message.as_str()))
                .collect()
        }

        async fn count_tags(pool: &SqlitePool) -> i64 {
            sqlx::query_scalar("SELECT COUNT(*) FROM tags")
                .fetch_one(pool)
                .await
                .unwrap()
        }

        async fn stored(pool: &SqlitePool) -> Vec<(String, String, i64)> {
            sqlx::query_as("SELECT name, address, revision FROM tags ORDER BY id")
                .fetch_all(pool)
                .await
                .unwrap()
        }

        // -- the save layer stores the canonical form, on every write path --

        #[tokio::test]
        async fn every_write_path_stores_the_canonical_address() {
            let (legacy, svc, group) = reg_setup().await;

            // Legacy `new` keeps the typed text.
            let old = legacy.create(tag_at("old", group, " abc ")).await.unwrap();
            assert_eq!(old.address, "abc");

            let created = svc.create(tag_at("a", group, " abc ")).await.unwrap();
            assert_eq!(created.address, "ABC");
            let updated = svc
                .update(created.id, tag_at("a", group, "def"))
                .await
                .unwrap();
            assert_eq!(updated.address, "DEF");
            let checked = svc
                .update_checked(created.id, tag_at("a", group, "ghi"))
                .await
                .unwrap();
            assert_eq!(checked.address, "GHI");

            let mut conn = svc.pool.acquire().await.unwrap();
            let tx_created = svc
                .create_tx(&mut conn, tag_at("b", group, "jkl"))
                .await
                .unwrap();
            assert_eq!(tx_created.address, "JKL");
            let tx_updated = svc
                .update_tx(&mut conn, tx_created.id, tag_at("b", group, "mno"))
                .await
                .unwrap();
            assert_eq!(tx_updated.address, "MNO");

            let outcome = svc
                .create_batch_tx(
                    &mut conn,
                    &[tag_at("c1", group, "p1"), tag_at("c2", group, "p2")],
                )
                .await
                .unwrap();
            let BatchTagOutcome::Valid {
                tags: Some(tags), ..
            } = outcome
            else {
                panic!("expected Valid");
            };
            assert_eq!(
                tags.iter().map(|t| t.address.as_str()).collect::<Vec<_>>(),
                ["P1", "P2"]
            );
            let outcome = svc
                .update_batch_tx(
                    &mut conn,
                    &[
                        (tags[0].id, tag_at("c1", group, "q1")),
                        (tags[1].id, tag_at("c2", group, "q2")),
                    ],
                )
                .await
                .unwrap();
            let BatchTagUpdateOutcome::Valid {
                tags: Some(tags), ..
            } = outcome
            else {
                panic!("expected Valid");
            };
            assert_eq!(
                tags.iter().map(|t| t.address.as_str()).collect::<Vec<_>>(),
                ["Q1", "Q2"]
            );
            drop(conn);

            let outcome = svc
                .create_batch(vec![tag_at("d1", group, "r1")], false)
                .await
                .unwrap();
            let BatchTagOutcome::Valid {
                tags: Some(tags), ..
            } = outcome
            else {
                panic!("expected Valid");
            };
            assert_eq!(tags[0].address, "R1");
        }

        #[tokio::test]
        async fn a_grammar_error_is_an_address_error_and_writes_nothing() {
            let (_, svc, group) = reg_setup().await;
            let err = svc.create(tag_at("bad", group, "a!b")).await.unwrap_err();
            let errors = field_errors_of(err);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].field, "address");
            assert!(
                errors[0].message.contains("読めません"),
                "{}",
                errors[0].message
            );
            assert_eq!(count_tags(&svc.pool).await, 0);

            // update: the stored row is untouched.
            let ok = svc.create(tag_at("ok", group, "abc")).await.unwrap();
            let err = svc
                .update(ok.id, tag_at("ok", group, "a!b"))
                .await
                .unwrap_err();
            assert_eq!(field_errors_of(err)[0].field, "address");
            assert_eq!(svc.get(ok.id).await.unwrap(), ok);

            // Batch: per-row errors by index, nothing written.
            let outcome = svc
                .create_batch(
                    vec![
                        tag_at("g1", group, "fine"),
                        tag_at("g2", group, "x!"),
                        tag_at("g3", group, "y!"),
                    ],
                    false,
                )
                .await
                .unwrap();
            let BatchTagOutcome::Invalid(rows) = outcome else {
                panic!("expected Invalid");
            };
            assert_eq!(rows.iter().map(|r| r.index).collect::<Vec<_>>(), [1, 2]);
            assert_eq!(count_tags(&svc.pool).await, 1);
        }

        /// Q1: a disabled tag and a `string` tag are validated like any other.
        #[tokio::test]
        async fn disabled_and_string_tags_are_refused_too() {
            let (_, svc, group) = reg_setup().await;
            let mut disabled = tag_at("off", group, "a!b");
            disabled.enabled = false;
            let errors = field_errors_of(svc.create(disabled).await.unwrap_err());
            assert_eq!(errors[0].field, "address");

            let slmp_group = slmp_group(&svc.pool).await;
            let errors = field_errors_of(
                svc.create(string_tag("s", slmp_group, "d100"))
                    .await
                    .unwrap_err(),
            );
            // R2b-6b: the slmp fake does not list `string` in `supported_kinds`, so
            // the refusal is on `dataType` (not the driver's `address` message).
            assert_eq!(
                fields(&errors),
                [(
                    "dataType",
                    "slmp の接続では string 型を使えません（使える型: bit, i16, u16, i32, u32, f32）"
                )]
            );
            // Under the driver that accepts `string` it is saved (and canonical).
            let ok = svc.create(string_tag("s", group, "d100")).await.unwrap();
            assert_eq!(ok.address, "D100");
            assert_eq!(count_tags(&svc.pool).await, 1);
        }

        #[tokio::test]
        async fn writable_follows_the_drivers_writable_area_not_the_legacy_modbus_copy() {
            let (legacy, svc, group) = reg_setup().await;
            let mut input = tag_at("w", group, "r100");
            input.writable = true;
            let errors = field_errors_of(svc.create(input.clone()).await.unwrap_err());
            assert_eq!(
                fields(&errors),
                [(
                    "writable",
                    "read area はプロトコル上の読み取り専用領域のため writable にできません"
                )]
            );
            // `30001` is a Modbus input register: the legacy copy refuses it, but with a
            // registry only the driver's `writable_area` counts (the fake says writable).
            let mut input = tag_at("w", group, "30001");
            input.writable = true;
            assert!(legacy.create(input.clone()).await.is_err());
            assert_eq!(svc.create(input).await.unwrap().address, "30001");
        }

        #[tokio::test]
        async fn the_64_bit_rule_is_the_drivers_in_registry_mode() {
            let (legacy, svc, group) = reg_setup().await;
            let slmp = slmp_group(&svc.pool).await;
            let mut input = tag_at("big", slmp, "d100");
            input.data_type = "i64".to_string();
            // Legacy: the old dataType rule.
            let errors = field_errors_of(legacy.create(input.clone()).await.unwrap_err());
            assert_eq!(errors[0].field, "dataType");
            // Registry (R2b-6b): the driver's `supported_kinds` decides, on `dataType`.
            let errors = field_errors_of(svc.create(input.clone()).await.unwrap_err());
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].field, "dataType");
            assert!(
                errors[0].message.contains("i64 型を使えません"),
                "{}",
                errors[0].message
            );
            // The same verdict through the parse API (the same function).
            let errors = parse_tag_address(
                "S",
                "slmp",
                &AddressProbe {
                    tag_kind: "plc",
                    address: "d100",
                    data_type: "f64",
                    string_length: None,
                    string_encoding: "utf8",
                },
                &registry(),
            )
            .unwrap_err();
            assert_eq!(errors[0].field, "dataType", "{errors:?}");
            // Under modbus it is fine.
            input.collection_group_id = group;
            assert_eq!(svc.create(input).await.unwrap().address, "D100");
        }

        #[tokio::test]
        async fn push_keys_are_trimmed_unique_and_reported_once() {
            let (_, svc, _) = reg_setup().await;
            let group = push_group(&svc.pool, "Bridge1").await;
            let created = svc.create(hub_tag("k1", group, " a.b ")).await.unwrap();
            assert_eq!(created.address, "a.b");
            // Uniqueness is on the canonical form.
            let err = svc.create(hub_tag("k2", group, "a.b  ")).await.unwrap_err();
            expect_key_taken(err);
            // A bad key: exactly one `address` error (no duplicate from the key + rules).
            let errors = field_errors_of(svc.create(hub_tag("k3", group, "  ")).await.unwrap_err());
            assert_eq!(
                errors.iter().filter(|e| e.field == "address").count(),
                1,
                "{errors:?}"
            );
            // `writable` is refused once, with the push wording, and so are string / scaling.
            let mut bad = hub_tag("k4", group, "k4");
            bad.writable = true;
            bad.data_type = "string".to_string();
            bad.string_length = Some(2);
            let errors = field_errors_of(svc.create(bad).await.unwrap_err());
            assert_eq!(
                errors.iter().filter(|e| e.field == "writable").count(),
                1,
                "{errors:?}"
            );
            assert!(errors.iter().any(|e| e.field == "dataType"), "{errors:?}");
            assert!(errors.iter().all(|e| e.field != "address"), "{errors:?}");
            // In a batch, two rows with the same canonical key collide.
            let outcome = svc
                .create_batch(
                    vec![hub_tag("b1", group, "x"), hub_tag("b2", group, " x ")],
                    true,
                )
                .await
                .unwrap();
            let BatchTagOutcome::Invalid(rows) = outcome else {
                panic!("expected Invalid");
            };
            assert_eq!(rows.len(), 2);
        }

        #[tokio::test]
        async fn db_computed_and_internal_keep_their_rules_under_a_registry() {
            let (_, svc, _) = reg_setup().await;
            let pg = postgres_group(&svc.pool).await;
            let db = svc
                .create(db_tag_input("col", pg, " value "))
                .await
                .unwrap();
            assert_eq!(db.address, "value");
            let errors = field_errors_of(
                svc.create(db_tag_input("bad", pg, "1 bad"))
                    .await
                    .unwrap_err(),
            );
            assert_eq!(errors[0].field, "address");
            // `plc` under postgres / virtual: the placement error, not a driver lookup.
            let errors = field_errors_of(svc.create(tag_at("p", pg, "abc")).await.unwrap_err());
            assert_eq!(
                fields(&errors),
                [(
                    "tagKind",
                    "plc タグは DB 接続（postgres）配下に作成できません"
                )]
            );
            let calc = virtual_group(&svc.pool, CALC_CONNECTION_NAME).await;
            let mut computed = tag_at("c", calc, "");
            computed.tag_kind = COMPUTED_TAG_KIND.to_string();
            computed.expression = Some("1 + 1".to_string());
            computed.writable = false;
            assert_eq!(svc.create(computed.clone()).await.unwrap().address, "");
            computed.address = "x".to_string();
            computed.name = "c2".to_string();
            let errors = field_errors_of(svc.create(computed).await.unwrap_err());
            assert_eq!(errors[0].field, "address");
            let mem = virtual_group(&svc.pool, MEM_CONNECTION_NAME).await;
            let mut internal = tag_at("i", mem, "");
            internal.tag_kind = INTERNAL_TAG_KIND.to_string();
            assert_eq!(svc.create(internal).await.unwrap().address, "");
        }

        #[test]
        fn normalize_tag_address_is_one_verdict_for_every_kind() {
            let registry = registry();
            let n = |protocol: &str, input: &TagInput| {
                normalize_tag_address("PLC1", protocol, input, &registry)
            };
            let ok = n("modbus-tcp", &tag_at("t", 1, " abc ")).unwrap();
            assert_eq!(ok.canonical, "ABC");
            let parsed = ok.parsed.unwrap();
            assert_eq!((parsed.area.as_str(), parsed.writable_area), ("area", true));
            // A protocol without a driver (`hub` is not in the Hub's registry).
            let errors = n("hub", &tag_at("t", 1, "a.b.c")).unwrap_err();
            assert_eq!(
                fields(&errors),
                [("address", "この接続のドライバ hub が見つかりません")]
            );
            // No kind to parse with: the dataType error is validate_tag_input's.
            let mut input = tag_at("t", 1, "abc");
            input.data_type = "bogus".to_string();
            let ok = n("modbus-tcp", &input).unwrap();
            assert_eq!((ok.canonical.as_str(), ok.parsed), ("abc", None));
            // Empty plc address.
            assert_eq!(
                n("modbus-tcp", &tag_at("t", 1, "  ")).unwrap_err()[0].field,
                "address"
            );
            // Unknown tag kind: nothing to parse.
            let mut input = tag_at("t", 1, " z ");
            input.tag_kind = "weird".to_string();
            assert_eq!(n("modbus-tcp", &input).unwrap().canonical, "z");
        }

        #[tokio::test]
        async fn only_an_explicit_host_can_save_hub_connections_and_external_names() {
            let (legacy, _, _) = reg_setup().await;
            let pool = legacy.pool.clone();
            let drivers = registry();
            let ordinary = PlcConnectionService::with_registry(pool.clone(), drivers.clone());
            assert_eq!(
                field_errors_of(ordinary.create(conn_input("Hub", "hub")).await.unwrap_err())[0]
                    .field,
                "protocol"
            );
            let connections = ordinary.accept_hub_connections();
            let hub = connections.create(conn_input("Hub", "hub")).await.unwrap();
            let mut changed = conn_input("Hub", "hub");
            changed.enabled = false;
            assert!(!connections.update(hub.id, changed).await.unwrap().enabled);
            assert!(
                connections
                    .update(hub.id, conn_input("Hub", "hub"))
                    .await
                    .unwrap()
                    .enabled
            );
            let mut with_settings = conn_input("Bad Hub", "hub");
            with_settings.settings = Some(serde_json::json!({ "unexpected": 1 }));
            assert_eq!(
                field_errors_of(connections.create(with_settings).await.unwrap_err())[0].field,
                "settings"
            );
            assert_eq!(
                field_errors_of(
                    connections
                        .create(conn_input("Other", "foo"))
                        .await
                        .unwrap_err()
                )[0]
                .field,
                "protocol"
            );
            let group = CollectionGroupService::with_registry(pool.clone(), drivers.clone())
                .accept_hub_connections()
                .create(CollectionGroupInput {
                    name: "Hub group".to_string(),
                    plc_connection_id: hub.id,
                    period_ms: 1_000,
                    enabled: true,
                    default_writable: false,
                    query_sql: None,
                })
                .await
                .unwrap();
            let ordinary_tags = TagService::with_registry(pool.clone(), drivers.clone());
            let input = tag_at("Temperature", group.id, " PLC.G.T ");
            assert_eq!(
                field_errors_of(ordinary_tags.create(input.clone()).await.unwrap_err())[0].field,
                "address"
            );
            let tags = ordinary_tags.accept_hub_connections();
            let created = tags.create(input).await.unwrap();
            assert_eq!(created.address, "PLC.G.T");
            let updated = tags
                .update(created.id, tag_at("Temperature", group.id, " PLC.G.U "))
                .await
                .unwrap();
            assert_eq!(updated.address, "PLC.G.U");
            assert_eq!(
                field_errors_of(
                    tags.create(tag_at("Empty", group.id, "  "))
                        .await
                        .unwrap_err()
                )[0]
                .field,
                "address"
            );
        }

        #[tokio::test]
        async fn registry_update_can_disable_an_old_invalid_tag_without_reparsing() {
            let (legacy, registry_tags, group) = reg_setup().await;
            let created = legacy.create(tag_at("Old", group, "bad!")).await.unwrap();
            let mut disabled = tag_at("Old", group, "bad!");
            disabled.enabled = false;
            assert!(
                !registry_tags
                    .update_checked(created.id, disabled.clone())
                    .await
                    .unwrap()
                    .enabled
            );
            assert_eq!(
                field_errors_of(
                    registry_tags
                        .update(created.id, tag_at("Old", group, "bad!"))
                        .await
                        .unwrap_err()
                )[0]
                .field,
                "address"
            );
            disabled.address = "other!".to_string();
            assert_eq!(
                field_errors_of(
                    registry_tags
                        .update(created.id, disabled)
                        .await
                        .unwrap_err()
                )[0]
                .field,
                "address"
            );
        }

        #[tokio::test]
        async fn disabled_update_still_checks_kind_and_driver_write_area() {
            let (legacy, tags, group) = reg_setup().await;
            let placed = tags.create(tag_at("Placed", group, "D100")).await.unwrap();
            let mut misplaced = tag_at("Placed", group, "D100");
            misplaced.enabled = false;
            misplaced.tag_kind = DB_TAG_KIND.to_string();
            assert_eq!(
                field_errors_of(tags.update(placed.id, misplaced).await.unwrap_err())[0].field,
                "tagKind"
            );

            let read_only = tags.create(tag_at("Read", group, "r100")).await.unwrap();
            let mut writable = tag_at("Read", group, "R100");
            writable.enabled = false;
            writable.writable = true;
            assert_eq!(
                field_errors_of(tags.update(read_only.id, writable).await.unwrap_err())[0].field,
                "writable"
            );

            // A malformed address cannot establish the driver's write area.
            let old = legacy.create(tag_at("Old", group, "bad!")).await.unwrap();
            let mut writable = tag_at("Old", group, "bad!");
            writable.enabled = false;
            writable.writable = true;
            assert!(tags.update(old.id, writable).await.is_err());
            assert!(tags.get(old.id).await.unwrap().enabled);
        }

        #[tokio::test]
        async fn disabled_update_still_checks_hub_and_push_write_and_scaling() {
            let (legacy, tags, _) = reg_setup().await;
            let hub = hub_group(&legacy.pool).await;
            let push = push_group(&legacy.pool, "Bridge").await;
            let tags = tags.accept_hub_connections();
            for (name, group, address) in [("Hub", hub, "PLC.G.T"), ("Push", push, "temperature")] {
                let created = tags.create(tag_at(name, group, address)).await.unwrap();
                let mut disabled = tag_at(name, group, address);
                disabled.enabled = false;
                disabled.writable = true;
                assert_eq!(
                    field_errors_of(tags.update(created.id, disabled.clone()).await.unwrap_err())
                        [0]
                    .field,
                    "writable"
                );
                disabled.writable = false;
                disabled.raw_lo = Some(0.0);
                disabled.raw_hi = Some(100.0);
                disabled.eng_lo = Some(0.0);
                disabled.eng_hi = Some(1.0);
                assert_eq!(
                    field_errors_of(tags.update(created.id, disabled).await.unwrap_err())[0].field,
                    "scaling"
                );
                assert!(tags.get(created.id).await.unwrap().enabled);
            }
        }

        #[tokio::test]
        async fn disabled_batch_checks_placement_and_keeps_legacy_address_exception() {
            let (legacy, tags, group) = reg_setup().await;
            let hub = hub_group(&legacy.pool).await;
            let push = push_group(&legacy.pool, "Bridge").await;
            let tags = tags.accept_hub_connections();
            let placed = tags.create(tag_at("Placed", group, "D100")).await.unwrap();
            let old = legacy.create(tag_at("Old", group, "bad!")).await.unwrap();
            let read_only = tags.create(tag_at("Read", group, "r100")).await.unwrap();
            let hub_tag = tags.create(tag_at("Hub", hub, "PLC.G.T")).await.unwrap();
            let push_tag = tags
                .create(tag_at("Push", push, "temperature"))
                .await
                .unwrap();
            let mut misplaced = tag_at("Placed", group, "D100");
            misplaced.enabled = false;
            misplaced.tag_kind = DB_TAG_KIND.to_string();
            let mut disabled = tag_at("Old", group, "bad!");
            disabled.enabled = false;
            let mut driver_write = tag_at("Read", group, "R100");
            driver_write.enabled = false;
            driver_write.writable = true;
            let mut hub_write = tag_at("Hub", hub, "PLC.G.T");
            hub_write.enabled = false;
            hub_write.writable = true;
            let mut push_scaling = tag_at("Push", push, "temperature");
            push_scaling.enabled = false;
            push_scaling.raw_lo = Some(0.0);
            push_scaling.raw_hi = Some(100.0);
            push_scaling.eng_lo = Some(0.0);
            push_scaling.eng_hi = Some(1.0);

            let mut tx = tags.pool.begin().await.unwrap();
            let outcome = tags
                .update_batch_tx(
                    &mut tx,
                    &[
                        (old.id, disabled.clone()),
                        (placed.id, misplaced),
                        (read_only.id, driver_write),
                        (hub_tag.id, hub_write),
                        (push_tag.id, push_scaling),
                    ],
                )
                .await
                .unwrap();
            let BatchTagUpdateOutcome::Invalid(errors) = outcome else {
                panic!("expected invalid placement");
            };
            assert_eq!(errors.len(), 4, "{errors:?}");
            for (error, (index, field)) in errors.iter().zip([
                (1, "tagKind"),
                (2, "writable"),
                (3, "writable"),
                (4, "scaling"),
            ]) {
                assert_eq!(error.index, index);
                assert_eq!(error.field_errors[0].field, field);
            }
            tx.rollback().await.unwrap();
            assert!(tags.get(old.id).await.unwrap().enabled);
            assert!(tags.get(placed.id).await.unwrap().enabled);
            assert!(tags.get(read_only.id).await.unwrap().enabled);
            assert!(tags.get(hub_tag.id).await.unwrap().enabled);
            assert!(tags.get(push_tag.id).await.unwrap().enabled);

            let mut tx = tags.pool.begin().await.unwrap();
            let outcome = tags
                .update_batch_tx(&mut tx, &[(old.id, disabled)])
                .await
                .unwrap();
            assert!(matches!(
                outcome,
                BatchTagUpdateOutcome::Valid { count: 1, .. }
            ));
            tx.commit().await.unwrap();
            let old = tags.get(old.id).await.unwrap();
            assert!(!old.enabled);
            assert_eq!(old.address, "bad!");
        }

        #[tokio::test]
        async fn disabled_string_update_rechecks_changed_length_and_encoding() {
            let (legacy, tags, group) = slmp_string_boundary_setup().await;
            let mut boundary = string_tag("Boundary", group, "D16777215");
            boundary.string_length = Some(1);
            let created = tags.create(boundary.clone()).await.unwrap();
            let mut widened = boundary;
            widened.enabled = false;
            widened.string_length = Some(2);
            assert_eq!(
                field_errors_of(tags.update(created.id, widened).await.unwrap_err())[0].field,
                "address"
            );
            assert!(tags.get(created.id).await.unwrap().enabled);

            let mut old = string_tag("OldString", group, "bad!");
            old.string_length = Some(1);
            old.string_encoding = "shift_jis".to_string();
            let created = legacy.create(old.clone()).await.unwrap();
            let mut disabled = old;
            disabled.enabled = false;
            let mut changed_encoding = disabled.clone();
            changed_encoding.string_encoding = "utf8".to_string();
            assert_eq!(
                field_errors_of(tags.update(created.id, changed_encoding).await.unwrap_err())[0]
                    .field,
                "address"
            );
            let saved = tags.update(created.id, disabled).await.unwrap();
            assert!(!saved.enabled);
            assert_eq!(saved.address, "bad!");
        }

        #[tokio::test]
        async fn disabled_string_batch_rechecks_width_and_keeps_old_invalid_address() {
            let (legacy, tags, group) = slmp_string_boundary_setup().await;
            let mut boundary = string_tag("Boundary", group, "D16777215");
            boundary.string_length = Some(1);
            let boundary_row = tags.create(boundary.clone()).await.unwrap();
            let mut widened = boundary;
            widened.enabled = false;
            widened.string_length = Some(2);

            let mut old = string_tag("OldString", group, "bad!");
            old.string_length = Some(1);
            old.string_encoding = "shift_jis".to_string();
            let old_row = legacy.create(old.clone()).await.unwrap();
            let mut disabled = old;
            disabled.enabled = false;

            let mut tx = tags.pool.begin().await.unwrap();
            let outcome = tags
                .update_batch_tx(
                    &mut tx,
                    &[(old_row.id, disabled.clone()), (boundary_row.id, widened)],
                )
                .await
                .unwrap();
            let BatchTagUpdateOutcome::Invalid(errors) = outcome else {
                panic!("expected invalid string width");
            };
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].index, 1);
            assert_eq!(errors[0].field_errors[0].field, "address");
            tx.rollback().await.unwrap();
            assert!(tags.get(old_row.id).await.unwrap().enabled);
            assert!(tags.get(boundary_row.id).await.unwrap().enabled);

            let mut tx = tags.pool.begin().await.unwrap();
            let outcome = tags
                .update_batch_tx(&mut tx, &[(old_row.id, disabled)])
                .await
                .unwrap();
            assert!(matches!(
                outcome,
                BatchTagUpdateOutcome::Valid { count: 1, .. }
            ));
            tx.commit().await.unwrap();
            assert!(!tags.get(old_row.id).await.unwrap().enabled);
        }

        // -- Q2: protocol change and group move re-parse the tags -----------------

        async fn conn_svc(pool: &SqlitePool) -> PlcConnectionService {
            PlcConnectionService::with_registry(pool.clone(), registry())
        }

        #[tokio::test]
        async fn a_protocol_change_that_leaves_a_tag_unreadable_is_refused_with_a_list() {
            let (_, svc, group) = reg_setup().await;
            // 7 tags the slmp fake cannot read: a disabled 64-bit one and strings.
            let mut disabled = tag_at("t-off", group, "abc");
            disabled.data_type = "i64".to_string();
            disabled.enabled = false;
            svc.create(disabled).await.unwrap();
            for i in 0..6 {
                svc.create(string_tag(&format!("t-str{i}"), group, &format!("d{i}")))
                    .await
                    .unwrap();
            }
            svc.create(tag_at("t-ok", group, "fine")).await.unwrap();
            let before = stored(&svc.pool).await;
            let conn_id: i64 =
                sqlx::query_scalar("SELECT id FROM plc_connections WHERE name = 'PLC1'")
                    .fetch_one(&svc.pool)
                    .await
                    .unwrap();

            let err = conn_svc(&svc.pool)
                .await
                .update(conn_id, conn_input("PLC1", "slmp"))
                .await
                .unwrap_err();
            let errors = field_errors_of(err);
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].field, "protocol");
            let message = &errors[0].message;
            assert!(message.contains("タグ 7 件が読めなくなります"), "{message}");
            assert!(message.contains("「t-off」"), "{message}");
            assert!(message.contains("ほか 2 件"), "{message}");
            // Five names listed (the remedy's own 「…」 quotes come after the first 。).
            let listed = message.split('。').next().unwrap();
            assert_eq!(listed.matches('「').count(), 5, "{message}");
            // Nothing changed: the protocol, the rows, their revisions.
            let protocol: String =
                sqlx::query_scalar("SELECT protocol FROM plc_connections WHERE id = ?")
                    .bind(conn_id)
                    .fetch_one(&svc.pool)
                    .await
                    .unwrap();
            assert_eq!(protocol, "modbus-tcp");
            assert_eq!(stored(&svc.pool).await, before);
        }

        #[tokio::test]
        async fn a_protocol_change_rewrites_every_tag_to_the_new_canonical_form() {
            let (_, svc, group) = reg_setup().await;
            svc.create(tag_at("a", group, "abc")).await.unwrap();
            let mut off = tag_at("b", group, "Def");
            off.enabled = false;
            svc.create(off).await.unwrap();
            assert_eq!(stored(&svc.pool).await[0].1, "ABC");
            let conn_id: i64 =
                sqlx::query_scalar("SELECT id FROM plc_connections WHERE name = 'PLC1'")
                    .fetch_one(&svc.pool)
                    .await
                    .unwrap();
            conn_svc(&svc.pool)
                .await
                .update(conn_id, conn_input("PLC1", "slmp"))
                .await
                .unwrap();
            assert_eq!(
                stored(&svc.pool).await,
                [
                    ("a".to_string(), "abc".to_string(), 2),
                    ("b".to_string(), "def".to_string(), 2),
                ]
            );
            // The same protocol again re-parses nothing.
            conn_svc(&svc.pool)
                .await
                .update(conn_id, conn_input("PLC1", "slmp"))
                .await
                .unwrap();
            assert_eq!(stored(&svc.pool).await[0].2, 2);
        }

        #[tokio::test]
        async fn a_connection_without_tags_changes_protocol_freely() {
            let (_, svc, _) = reg_setup().await;
            let (conn, _) = conn_and_group(&svc.pool, "Empty", "modbus-tcp").await;
            conn_svc(&svc.pool)
                .await
                .update(conn, conn_input("Empty", "slmp"))
                .await
                .unwrap();
        }

        #[tokio::test]
        async fn a_group_move_to_another_driver_reparses_and_a_same_driver_move_does_not() {
            let (_, svc, group) = reg_setup().await;
            let groups = CollectionGroupService::with_registry(svc.pool.clone(), registry());
            let group_input = |name: &str, conn: i64| CollectionGroupInput {
                name: name.to_string(),
                plc_connection_id: conn,
                period_ms: 1_000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            };
            let (slmp_conn, _) = conn_and_group(&svc.pool, "S1", "slmp").await;
            let (modbus2, _) = conn_and_group(&svc.pool, "M2", "modbus-tcp").await;
            svc.create(tag_at("a", group, "abc")).await.unwrap();
            // A non-canonical row (as if saved before R2b-2b), inserted raw.
            sqlx::query("UPDATE tags SET address = 'XyZ'")
                .execute(&svc.pool)
                .await
                .unwrap();

            // Same driver: no re-parse, no rewrite, no revision bump.
            groups
                .update(group, group_input("Group1", modbus2))
                .await
                .unwrap();
            assert_eq!(stored(&svc.pool).await, [("a".into(), "XyZ".into(), 1)]);

            // Another driver, a tag it cannot read: refused, with the list, nothing changes.
            svc.create(string_tag("s", group, "d1")).await.unwrap();
            let before = stored(&svc.pool).await;
            let errors = field_errors_of(
                groups
                    .update(group, group_input("Group1", slmp_conn))
                    .await
                    .unwrap_err(),
            );
            assert_eq!(errors[0].field, "plcConnectionId");
            assert!(
                errors[0].message.contains("タグ 1 件が読めなくなります"),
                "{}",
                errors[0].message
            );
            assert!(errors[0].message.contains("「s」"), "{}", errors[0].message);
            assert_eq!(stored(&svc.pool).await, before);
            assert_eq!(groups.get(group).await.unwrap().plc_connection_id, modbus2);

            // Another driver, everything readable: moved, and rewritten (same transaction).
            sqlx::query("DELETE FROM tags WHERE name = 's'")
                .execute(&svc.pool)
                .await
                .unwrap();
            groups
                .update(group, group_input("Group1", slmp_conn))
                .await
                .unwrap();
            assert_eq!(stored(&svc.pool).await, [("a".into(), "xyz".into(), 2)]);
            sqlx::query("UPDATE tags SET address = 'xYz'")
                .execute(&svc.pool)
                .await
                .unwrap();
            groups
                .update(group, group_input("Group1", modbus2))
                .await
                .unwrap();
            assert_eq!(stored(&svc.pool).await, [("a".into(), "XYZ".into(), 3)]);
        }

        /// The legacy group service never touches an address on a move.
        #[tokio::test]
        async fn the_legacy_group_service_does_not_rewrite_on_a_move() {
            let (_, svc, group) = reg_setup().await;
            let (slmp_conn, _) = conn_and_group(&svc.pool, "S1", "slmp").await;
            svc.create(tag_at("a", group, "abc")).await.unwrap();
            CollectionGroupService::new(svc.pool.clone())
                .update(
                    group,
                    CollectionGroupInput {
                        name: "Group1".to_string(),
                        plc_connection_id: slmp_conn,
                        period_ms: 1_000,
                        enabled: true,
                        default_writable: true,
                        query_sql: None,
                    },
                )
                .await
                .unwrap();
            assert_eq!(stored(&svc.pool).await, [("a".into(), "ABC".into(), 1)]);
        }
    }
}
