/**
 * I1 タグレジストリ API（`plc_connections`/`collection_groups`/`tags` -
 * banto-tags の三層レジストリ）のクライアント。
 *
 * relay-wright の同名ファイル（336行）から複製し、Tauri 分岐を削除して
 * HTTP 一択にした。**型定義・ワイヤ形状は relay-wright から1バイトも
 * 変えていない** — banto-hub の `/api/plc-connections|collection-groups|tags`
 * REST は relay-wright/chronogazer と完全に同型（camelCase の
 * `*Payload`/`*Input` DTO、`apps/banto-hub/core/src/rest.rs` の
 * `PlcConnectionPayload`/`CollectionGroupPayload`/`TagPayload` 参照）。
 *
 * relay-wright にあった「プレーン `vite dev`/デモモードでは
 * DEMO_MODE_MESSAGE で reject する」という三環境分岐は完全に削除した —
 * banto-hub にはそもそもデモモードが存在しない（`setup.ts` が常に HTTP
 * プロバイダを配線する）ため、`isTagRegistryAvailable()`/
 * `DEMO_MODE_MESSAGE` のような「利用不可」表現自体が不要と判断し、
 * ページ側の呼び出し元ごと削っている。
 */
import {
	getAuthProvider,
	ProviderError,
	type ErrorBody,
	type ListParams,
	type ListResult
} from '@banto/admin-core';
import { mapLiveReconfigureFailure } from './liveReconfigure';
import {
	publicationExpectation,
	type GroupPublication,
	type PublicationRoute,
	type RetainedDeletion
} from './groupPublication';
import type { GroupWritePermission } from './groupWritePermission';
import type { NewlyWritable } from './newlyWritable';
import {
	ConfigPackageRegistryError,
	type ConfigPackageRegistryInput,
	type ConfigPackageRegistryResult
} from './configPackageRegistry';
import type { NotWritableReason } from './tagWritePermission';
import { CSRF_HEADER } from './setup';
import { deferredDelete } from './deferredDelete.svelte';
import {
	mapClockUnavailable,
	type ClockReadView,
	type ClockSyncRecord,
	type ClockSyncSettings,
	type ClockSyncView
} from './plcClockAdmin';

// --- wire types (camelCase, matching the Rust serde shapes) -----------------

/**
 * S1（docs/hub/banto-hub-external-db-design.md §4.1・§6-4）: `'postgres'` は
 * PLC ではなく PostgreSQL への DB Source 接続 - mirrors
 * `banto_tags::plc_connection::POSTGRES_PROTOCOL`。
 *
 * R2a-2e（docs/hub/banto-hub-ingest-design.md §3.1）: `'push'` は取り込み口 -
 * 外の送り手（DB ブリッジ・スクリプト）が Hub へ値を送り込む接続（mirrors
 * `banto_tags::PUSH_PROTOCOL`）。R2a-2b のキーの画面（`apiKeyScopes.ts`）は
 * 文字列で比べていたので、ここで型に足す。
 */
export type PlcProtocol = string;

/**
 * S1: mirrors `banto_tags::plc_connection::POSTGRES_PROTOCOL`。この文字列を
 * ハードコードで比較する箇所（フォーム既定ポート・ツリーの DB バッジ・
 * コンテキストメニューのグループ作成禁止等）はすべてこの定数を使う。
 */
export const POSTGRES_PROTOCOL: PlcProtocol = 'postgres';

/** R2a-2e: mirrors `banto_tags::PUSH_PROTOCOL`（取り込み口 `push`）。 */
export const PUSH_PROTOCOL: PlcProtocol = 'push';

/**
 * R2a-2e（docs/hub/banto-hub-ingest-design.md §3.2）: `push` 接続の `settings` の
 * ブリッジの列の対応 1 つ（wire はサーバーの JSON のまま snake_case）。
 */
export interface PushBridgeColumnWire {
	column: string;
	key: string;
}

/** R2a-2e: ブリッジのクエリ 1 本（§3.2）。 */
export interface PushBridgeQueryWire {
	name: string;
	period_ms: number;
	sql: string;
	columns: PushBridgeColumnWire[];
}

/**
 * R2a-2e: `settings.bridge`（§3.2）。`db_connection_id` は読む DB の
 * `postgres` 接続の id（§10.2、Q8）。
 */
export interface PushBridgeWire {
	kind: 'db';
	db_connection_id: number;
	queries: PushBridgeQueryWire[];
}

/**
 * R2a-2e: `push` 接続の `settings`（mirrors `banto_tags::push::validate_push_settings`
 * の入力。§3.2）。秘密値は持たない。
 */
export interface PushSettingsWire {
	stale_timeout_ms?: number;
	bridge?: PushBridgeWire;
}

/**
 * T6-2 (docs/hub/tag-server-design.md §4.2/§4.3(a)): the two reserved
 * `protocol: "virtual"` connections `banto-hub` auto-provisions at startup
 * (`bin/banto-hub.rs::ensure_virtual_connection`) — `calc` hosts every
 * `tagKind: "computed"` tag's group, `mem` hosts every `"internal"` tag's
 * group. Mirrors `banto_tags::{CALC_CONNECTION_NAME, MEM_CONNECTION_NAME}`.
 * The backend also refuses to edit/delete a `"virtual"` connection
 * (`PlcConnectionService::update`/`delete`) — the plc-connections page uses
 * these names to show that row as read-only rather than letting the user
 * discover the 403 by trying.
 */
export const CALC_CONNECTION_NAME = 'calc';
export const MEM_CONNECTION_NAME = 'mem';

/** True for the two reserved auto-provisioned connections (see above). */
export function isVirtualConnection(conn: Pick<PlcConnection, 'protocol'>): boolean {
	return conn.protocol === 'virtual';
}

/**
 * S1（docs/hub/banto-hub-external-db-design.md §4.1）: `protocol === 'postgres'`
 * 判定 - mirrors `banto_tags::PlcConnection::is_db_source`。ツリーの DB
 * バッジ・グループ作成禁止・接続 Drawer のフィールド出し分け（database/
 * username/password を出す・unitId/wordOrder/simulation を隠す）が使う。
 */
export function isDbSourceConnection(conn: Pick<PlcConnection, 'protocol'>): boolean {
	return conn.protocol === POSTGRES_PROTOCOL;
}

/** R2a-2e: `protocol === 'push'`（取り込み口）判定 - mirrors `banto_tags::PUSH_PROTOCOL`。 */
export function isPushConnection(conn: Pick<PlcConnection, 'protocol'>): boolean {
	return conn.protocol === PUSH_PROTOCOL;
}

/**
 * R2b-6b（docs/hub/driver/banto-hub-driver-ui-design.md §5）: 応答の `settings` の秘密のキーの値
 * （`{"$secret": "set" | "unreadable"}`）。値・参照は返らない。値が無い秘密のキーは
 * `settings` に載らない - mirrors `banto_hub_core::rest::PlcConnectionResponse`。
 */
export type SecretStateWire = { $secret: 'set' | 'unreadable' };

/** `value` が応答の秘密のキーの値（{@link SecretStateWire}）か。 */
export function isSecretStateWire(value: unknown): value is SecretStateWire {
	if (typeof value !== 'object' || value === null || Array.isArray(value)) return false;
	const keys = Object.keys(value);
	return keys.length === 1 && keys[0] === '$secret';
}

/**
 * R2b-6b: `/api/plc-connections` の読み取りの形 - mirrors
 * `banto_hub_core::rest::PlcConnectionResponse`。`settings` の中はドライバ・ホストの接続の
 * JSON のまま（snake_case のキー。`modbus-tcp` は `host`・`port`・`unit_id`・`word_order`、
 * `postgres` は `host`・`port`・`database`・`username` と秘密の `password`、`push` は
 * R2a の `settings`）。外側の camelCase と一律に変換しない。
 *
 */
export interface PlcConnection {
	id: number;
	name: string;
	/** ドライバの id（`GET /api/drivers` の `id`）またはホストの接続（`postgres`・`push`・`virtual`）。 */
	protocol: string;
	enabled: boolean;
	simulation: boolean;
	settings: Record<string, unknown>;
}

/**
 * R2b-6b: 作成・更新の形 - mirrors `banto_hub_core::rest::PlcConnectionPayload`
 * （`deny_unknown_fields`）。**`settings` は丸ごと置き換え**（更新で省いた欄はスキーマの
 * 既定値）。秘密のキーだけ tri-state: 省略 = 保存済みを保つ、`null`・空文字 = 消す、
 * それ以外の文字列 = 置き換え。
 */
export interface PlcConnectionInput {
	name: string;
	protocol: string;
	enabled: boolean;
	simulation: boolean;
	settings: Record<string, unknown>;
}

/**
 * R2b-6b（設計 §4.1）: `GET /api/drivers` の `settingsSchema.fields` の 1 つ。**中は
 * `banto-driver-api` の serde の形のまま**（`kind` は `{"type": "integer", "min", "max"}` の
 * ようなタグつきで、`max_len` などは snake_case）- mirrors `banto_driver_api::SettingField`。
 */
export interface DriverSettingField {
	key: string;
	label: string;
	help: string | null;
	kind: DriverFieldKind;
	required: boolean;
	default: string | number | boolean | null;
	group: 'basic' | 'advanced';
}

/** mirrors `banto_driver_api::FieldKind`（`serde(tag = "type", rename_all = "snake_case")`）。 */
export type DriverFieldKind =
	| { type: 'text'; max_len: number | null; placeholder: string | null }
	| { type: 'host' }
	| { type: 'integer'; min: number | null; max: number | null }
	| { type: 'choice'; options: { value: string; label: string }[] }
	| { type: 'bool' }
	| { type: 'secret' };

/**
 * R2b-6b: `GET /api/drivers` の 1 行（機器のドライバだけ。ホストの接続は載らない）-
 * mirrors `banto_hub_core::rest::drivers::DriverListItem`。外側は camelCase。
 */
export interface DriverInfo {
	id: string;
	displayName: string;
	vendor: string | null;
	version: string;
	capabilities: { read: boolean; write: boolean };
	transports: string[];
	settingsSchema: { fields: DriverSettingField[] };
	/** `"u16"`・`"string"` などの文字列（`banto_driver_api::KindName`）。 */
	supportedKinds: string[];
	addressHelp: string;
	kind: 'frame' | 'session';
}

/**
 * S1（docs/hub/banto-hub-external-db-design.md §4.6）: `POST
 * /api/plc-connections/{id}/test`（保存済み postgres 接続の接続テスト）の
 * 応答 - mirrors `banto_hub_core::db_source::DbConnectionTestOutcome`。
 * T12 の {@link PlcConnectionTestResult}（保存前、PLC 専用）とは別物 -
 * こちらは常に `protocol === 'postgres'` の保存済み接続が対象で、
 * `elapsedMs`/`kind` は持たない代わりに成功時 `serverVersion`
 * （`SELECT version()`の結果）を持つ。
 */
export interface DbConnectionTestOutcome {
	ok: boolean;
	serverVersion?: string;
	error?: string;
}

/**
 * 保存済み postgres 接続の接続テスト。編集 Drawer は保存済みの設定を試す。
 * 未保存の作成ウィザードは testUnsavedPostgresConnection を使う（#1010）。
 */
export async function testSavedPlcConnection(id: number): Promise<DbConnectionTestOutcome> {
	return httpRequest<DbConnectionTestOutcome>(`/api/plc-connections/${id}/test`, {
		readOnly: true,
		method: 'POST'
	});
}

/** #1010: test the wizard's current PostgreSQL settings without creating a row. */
export async function testUnsavedPostgresConnection(
	settings: Record<string, unknown>
): Promise<DbConnectionTestOutcome> {
	const result = await testPlcConnection({
		protocol: POSTGRES_PROTOCOL,
		simulation: false,
		settings
	});
	return { ok: result.ok, ...(result.error ? { error: result.error.message } : {}) };
}

/** Mirrors `banto_tags::CollectionGroup`. */
export interface CollectionGroup {
	id: number;
	name: string;
	plcConnectionId: number;
	periodMs: number;
	enabled: boolean;
	/**
	 * グループの書込みの許可（docs/simple-tag-setup-design.md §4.2）。`false` なら、このグループの
	 * タグはどれも書けない。作成した後に変えられるのは
	 * `/api/collection-groups/{id}/write-permission` だけ。
	 */
	writable: boolean;
	/**
	 * S3（docs/hub/banto-hub-external-db-design.md §4.1・§4.2、2026-09-06
	 * オーナー決定「案A」）: このグループが1周期ごとに実行する SELECT 文
	 * （「1 グループ = 1 SELECT = N タグ」）。`protocol === 'postgres'` の
	 * 接続配下のグループでは常に非 `null`、それ以外の接続配下では常に
	 * `null` - mirrors `banto_tags::CollectionGroup::query_sql`。
	 */
	querySql: string | null;
}

/**
 * グループの更新の本文（mirrors `banto_hub_core::rest::CollectionGroupPayload`）。書込みの許可は
 * 含めない（サーバーが 422 で断る）。
 */
export interface CollectionGroupUpdate {
	name: string;
	plcConnectionId: number;
	periodMs: number;
	enabled: boolean;
	/** {@link CollectionGroup.writable}。更新では送らない。 */
	writable?: never;
	/**
	 * S3: `protocol: 'postgres'` 接続配下のグループでは必須、それ以外では
	 * 省略する（サーバーは非 postgres での指定を拒否する - mirrors
	 * `banto_hub_core::rest::CollectionGroupPayload::query_sql`、
	 * `crates/banto-tags/src/collection_group.rs::validate_query_sql`）。
	 * `undefined`/省略と空文字列はどちらも「未指定」として扱われる。
	 */
	querySql?: string;
}

/** グループの作成の本文。 */
export interface CollectionGroupInput extends Omit<CollectionGroupUpdate, 'writable'> {
	/** {@link CollectionGroup.writable}。 */
	writable: boolean;
}

/**
 * Selectable collection periods (ms) — mirrors
 * `banto_tags::ALLOWED_PERIOD_MS` (the backend rejects anything else with a
 * field-level validation error, so the UI only ever offers these).
 */
export const ALLOWED_PERIOD_MS: readonly number[] = [100, 200, 500, 1000, 2000, 5000, 10000, 60000];

export type TagDataType =
	'bit' | 'i16' | 'u16' | 'i32' | 'u32' | 'f32' | 'i64' | 'u64' | 'f64' | 'string';

/**
 * #325: Modbus で 4 レジスタを占有する 64bit 型。レジスタ数・精度・
 * ワード順の注記に使う。型の選択肢は tagDataTypeOptions.ts が決める。
 */
export const MODBUS_ONLY_DATA_TYPES: readonly TagDataType[] = ['i64', 'u64', 'f64'];

/**
 * PostgreSQL の DB タグを画面で登録・編集する際の型の選択肢。#1011 で f64 を追加。
 * i64/u64 は倍精度浮動小数点で精度が落ちるため候補から除く。Hub の API は
 * 互換性のため i64/u64 の登録・更新を引き続き受け付ける。
 */
export const DB_TAG_ALLOWED_DATA_TYPES: readonly TagDataType[] = [
	'bit',
	'i16',
	'u16',
	'i32',
	'u32',
	'f32',
	'f64'
];

/**
 * Tag species (T6-2, docs/hub/tag-server-design.md §4.2's table) — mirrors
 * `banto_tags::ALLOWED_TAG_KINDS`.
 *
 * - `plc` (default/existing): value from the collection task, `address`
 *   required, `expression` forbidden.
 * - `computed`: value from evaluating `expression` (banto-expr); `address`
 *   forbidden, `expression` required, never writable
 *   (write attempts always 403 — "値は式が決める").
 * - `internal`: value from client writes, held entirely in the tag space
 *   (never sent to a PLC); `address`/`expression` both forbidden, `retain`
 *   selects restart persistence.
 * - `db` (S3, docs/hub/banto-hub-external-db-design.md §4.1/§4.4): value from
 *   the DB Source poll of the group's `query_sql`; `address` is the
 *   **result column name** (not a PLC address, `^[A-Za-z_][A-Za-z0-9_]*$`,
 *   ≤ {@link MAX_DB_COLUMN_NAME_LEN} chars, compared verbatim), `expression`
 *   forbidden, `dataType !== 'string'` (v1 is numeric/bool/timestamp only),
 *   never writable.
 *
 * Placement is enforced server-side (`banto_tags::tag::validate_tag_kind_placement`):
 * `computed` only under the `calc` connection, `internal` only under `mem`,
 * `db` only under a `protocol === 'postgres'` connection, `plc` under none
 * of those three.
 */
export type TagKind = 'plc' | 'computed' | 'internal' | 'db';

/**
 * S3: mirrors `banto_tags::tag::DB_TAG_KIND`. Used wherever code needs to
 * compare `TagKind`/`Tag.tagKind` against the literal without retyping the
 * string (parallels {@link POSTGRES_PROTOCOL}).
 */
export const DB_TAG_KIND: TagKind = 'db';

/**
 * S3: mirrors `banto_tags::tag::MAX_DB_COLUMN_NAME_LEN` (PostgreSQL's bare
 * identifier limit) — the length cap on a `db` tag's `address` (= result
 * column name).
 */
export const MAX_DB_COLUMN_NAME_LEN = 63;

/**
 * S3: mirrors `banto_tags::tag`'s `is_db_column_identifier` — a bare
 * PostgreSQL identifier (letter/underscore, then letters/digits/underscores).
 * Client-side pre-check only; the server re-validates and is the source of
 * truth.
 */
const DB_COLUMN_IDENTIFIER_RE = /^[A-Za-z_][A-Za-z0-9_]*$/;

/**
 * S3: client-side mirror of `is_db_column_identifier` +
 * `MAX_DB_COLUMN_NAME_LEN` (both in `crates/banto-tags/src/tag.rs`'s
 * `DB_TAG_KIND` validation arm). Returns `true` for a syntactically valid
 * `db` tag `address` (a non-empty result column name within the length
 * cap) — does not check whether the column actually exists in the group's
 * `query_sql` result (that requires a `describeCollectionGroup` round trip).
 */
export function isValidDbColumnAddress(address: string): boolean {
	const trimmed = address.trim();
	// `Array.from` を経由するのは Rust 側 `chars().count()`（Unicode スカラ値
	// 単位）に合わせるため — `.length`（UTF-16 コード単位）だと日本語混じり
	// の不正な列名候補で上限判定がわずかにずれうる。
	const charCount = Array.from(trimmed).length;
	return (
		charCount > 0 && charCount <= MAX_DB_COLUMN_NAME_LEN && DB_COLUMN_IDENTIFIER_RE.test(trimmed)
	);
}

/**
 * `tags.string_encoding` vocabulary (T20 ①a, docs/hub/banto-hub-t20-design.md
 * §3.1) — mirrors `banto_tags::ALLOWED_STRING_ENCODINGS`.
 */
export type StringEncoding = 'utf8' | 'shift_jis';

/** #1502 段 1a: 書込みの種類。`heartbeat`（生存信号）は書けるタグだけ。 */
export type TagWriteKind = 'normal' | 'heartbeat';

export const TAG_KIND_OPTIONS: { value: TagKind; label: string }[] = [
	{ value: 'plc', label: 'plc（PLC 収集）' },
	{ value: 'computed', label: 'computed（演算タグ）' },
	{ value: 'internal', label: 'internal（内部タグ）' }
];

/** Mirrors `banto_tags::Tag`. */
export interface Tag {
	id: number;
	name: string;
	comment: string;
	collectionGroupId: number;
	address: string;
	dataType: TagDataType;
	/**
	 * Consecutive 16-bit word devices a `string` tag occupies; `Some(1..=128)`
	 * iff `dataType === 'string'`, `null` otherwise.
	 */
	stringLength: number | null;
	/**
	 * T20 ①a (docs/hub/banto-hub-t20-design.md §3.1, 2026-09-04 オーナー決定
	 * 「文字コードは既定 UTF-8、タグ単位で Shift-JIS も選択可」): `string`
	 * タグの書き込みに使うエンコーディング。数値/bit タグでも列自体は
	 * 常に持つ（既定 `'utf8'`）が、`dataType !== 'string'` では未使用。
	 */
	stringEncoding: StringEncoding;
	rawLo: number | null;
	rawHi: number | null;
	engLo: number | null;
	engHi: number | null;
	unit: string | null;
	decimals: number;
	enabled: boolean;
	/**
	 * 実効の書込み可否（グループの許可・印・番地などの種類。サーバーが求める。
	 * docs/simple-tag-setup-design.md §4.3）。入力ではない。
	 */
	writable: boolean;
	/** 「以前の設定で読み取り専用」の印。真ならグループが許可していても書けない。 */
	readOnlyMark: boolean;
	/** 書けない理由。書けるなら（`writable` が真なら）`null`。 */
	notWritableReason: NotWritableReason | null;
	/** #1502 段 1a: 書込みの種類。`heartbeat` は書けるタグだけ（サーバーが 422）。 */
	writeKind: TagWriteKind;
	/** T6-2: tag species — see {@link TagKind}. */
	tagKind: TagKind;
	/** T6-2: computed-tag formula source, only set when `tagKind === 'computed'`. */
	expression: string | null;
	/** T6-2: internal-tag restart-persistence flag. */
	retain: boolean;
	/**
	 * T18-1 (docs/hub/banto-hub-desktop-plan.md §9.4 TAG-UX-C 4点目):
	 * 楽観的ロック用の行バージョン。`update` が成功する度に +1 される。
	 * 編集フォームを開いた時点の値を保持しておき、保存時に
	 * {@link TagInput.expectedRevision} として送り返す。
	 */
	revision: number;
}

/** Mirrors `banto_hub_core::rest::TagPayload`. */
export interface TagInput {
	name: string;
	/** Omitted on update: keep the stored comment. Empty string: clear it. */
	comment?: string;
	collectionGroupId: number;
	address: string;
	dataType: TagDataType;
	stringLength?: number | null;
	/**
	 * T20 ①a: `#[serde(default = "default_tag_string_encoding")]`（= `'utf8'`）
	 * on the backend - omitting this still creates a UTF-8-encoded tag, so
	 * existing callers of `createTag`/`updateTag` are unaffected. Registration
	 * UI selection is out of scope for ①a; the field exists so a client can
	 * opt a tag into `'shift_jis'` via the API directly.
	 */
	stringEncoding?: StringEncoding;
	rawLo?: number | null;
	rawHi?: number | null;
	engLo?: number | null;
	engHi?: number | null;
	unit?: string | null;
	decimals: number;
	enabled: boolean;
	/** #1502 段 1a: `#[serde(default)]`（= `'normal'`）on the backend。 */
	writeKind?: TagWriteKind;
	/** T6-2: `#[serde(default)]` (= `"plc"`) on the backend. */
	tagKind?: TagKind;
	/** T6-2: required when `tagKind === 'computed'`, otherwise omitted. */
	expression?: string | null;
	/** T6-2: `#[serde(default)]` (= `false`) on the backend. */
	retain?: boolean;
	/**
	 * T18-1 (docs/hub/banto-hub-desktop-plan.md §9.4 TAG-UX-C 4点目):
	 * 更新時の楽観ロック。編集フォームを開いた時点の
	 * {@link Tag.revision} を渡す — サーバー側の行が既に進んでいたら
	 * `updateTag` は {@link TagRevisionConflictError} を投げる。
	 * 省略時（`createTag`/連続登録の `createTagsBatch` は常に省略）は
	 * `#[serde(default)]` によりチェック無しで更新される
	 * （バックエンド互換のための挙動で、このページの編集フローは
	 * 常に明示的に渡す）。
	 */
	expectedRevision?: number;
}

/** `string` tag `stringLength` bounds — mirrors the backend CHECK/validation. */
export const MIN_STRING_LENGTH = 1;
export const MAX_STRING_LENGTH = 128;
export { MAX_COMMENT_LENGTH } from './tagComment';

/**
 * `decimals` bounds — mirrors `banto_tags::tag::{MIN_DECIMALS, MAX_DECIMALS}`
 * (`crates/banto-tags/src/tag.rs`). T18-3e（BantoGrid セル編集）の
 * `decimals` 列 `validate` が使う。
 */
export const MIN_DECIMALS = 0;
export const MAX_DECIMALS = 6;

// --- error plumbing (mirrors writeRegistryAdmin.ts) --------------------------

const NETWORK_ERROR_MESSAGE = 'サーバーに接続できません';

const ERROR_KINDS = new Set([
	'not_found',
	'validation',
	'unauthorized',
	'forbidden',
	'conflict',
	'storage',
	'other'
]);

function isErrorBody(value: unknown): value is ErrorBody {
	if (typeof value !== 'object' || value === null) return false;
	const kind = (value as { kind?: unknown }).kind;
	return typeof kind === 'string' && ERROR_KINDS.has(kind);
}

function currentToken(): string | null {
	const auth = getAuthProvider() as { getToken?: () => string | null };
	return auth.getToken ? auth.getToken() : null;
}

interface HttpInit {
	method: string;
	body?: unknown;
	expectNoContent?: boolean;
	expectedPublication?: string;
	expectedWritePermission?: string;
	/**
	 * `true` なら変更系のメソッド（POST）でも、タグ削除の取り消し猶予を打ち切らない
	 * （`deferredDelete.flush()` を呼ばない）。副作用の無い読み取りの POST
	 * （`POST /api/tags/parse-addresses`・接続テストなど）用 - 入力に追従して何度も呼ぶので、
	 * 呼ぶたびに猶予を潰すと「元に戻す」が効かなくなる。
	 */
	readOnly?: boolean;
	/**
	 * T18-1 (docs/hub/banto-hub-desktop-plan.md §9.4 TAG-UX-C 4点目):
	 * エラーレスポンスの body が共通の `ErrorBody`（`kind` タグ）形状を
	 * していない呼び出し元固有のエラー（例: `tags_update` の 409
	 * `tag_revision_conflict` — `error`/`message`/`tag` という別形状）を
	 * 独自の `Error` にマップするためのフック。`undefined` を返した場合は
	 * 通常の `ErrorBody`/`other` フォールバックに委ねる。body が JSON でなければ
	 * `undefined` を渡す。
	 */
	mapErrorBody?: (body: unknown, status: number) => Error | undefined;
	/** 中断の口。中断で `fetch` が投げたら、通信の失敗（`NETWORK_ERROR_MESSAGE`）と同じ扱い。 */
	signal?: AbortSignal;
}

async function httpRequest<T>(path: string, init: HttpInit): Promise<T> {
	/**
	 * T19 S2-c2 (UX-40, docs/hub/banto-hub-t19-design.md §3.10): 変更系リクエストの
	 * 直前で、タグ削除の取り消し猶予（`deferredDelete.svelte.ts`）を打ち切って
	 * 即時実行する。GET では呼ばない - 猶予中の行は画面側が `pendingIds` で
	 * 一覧から除外しているので、GET の再読込で行が復活することはない。逆に
	 * GET でも flush すると、`(app)/+layout.svelte` の3秒ポーリングのような
	 * 定期 GET が猶予をほぼ即座に潰してしまい、取り消しの猶予がほぼ機能
	 * しなくなる。
	 *
	 * 変更系（POST/PUT/DELETE 等）の直前で flush する理由: 猶予中に別の
	 * 変更系リクエストを送ると、サーバー上にはまだ削除されていないタグが
	 * 残っているために矛盾が起きうる。特にタグ名はグループ内で一意なので、
	 * 削除したはずの名前で新規作成すると「名前が既に使われています」で
	 * 弾かれ、画面上は消えているのに同名では作れない、という状態になる。
	 */
	if (init.method !== 'GET' && !init.readOnly) {
		await deferredDelete.flush();
	}

	const hasBody = init.body !== undefined;
	const headers: Record<string, string> = { ...CSRF_HEADER };
	if (init.expectedPublication) headers['X-Banto-Expected-Publication'] = init.expectedPublication;
	if (init.expectedWritePermission) {
		headers['X-Banto-Expected-Write-Permission'] = init.expectedWritePermission;
	}
	if (hasBody) headers['Content-Type'] = 'application/json';
	const token = currentToken();
	if (token) headers.Authorization = `Bearer ${token}`;

	let response: Response;
	try {
		response = await fetch(path, {
			method: init.method,
			headers,
			body: hasBody ? JSON.stringify(init.body) : undefined,
			...(init.signal ? { signal: init.signal } : {})
		});
	} catch {
		throw new ProviderError({ kind: 'other', message: NETWORK_ERROR_MESSAGE });
	}

	if (!response.ok) {
		let body: unknown;
		try {
			body = await response.json();
		} catch {
			const mapped = init.mapErrorBody?.(undefined, response.status);
			if (mapped) throw mapped;
			throw new ProviderError({
				kind: 'other',
				message: `${response.status} ${response.statusText}`
			});
		}
		const mapped = init.mapErrorBody?.(body, response.status);
		if (mapped) throw mapped;
		// #341 レビュー対応2（2026-09-14）: 「保存はできたが走行中の収集へ
		// 反映できなかった」500 は全レジストリ CRUD（単票・一括とも）が返し
		// うるので、呼び出しごとの `mapErrorBody` ではなくここで一律に解釈
		// する - 汎用の「500 Internal Server Error」を見せると、保存済みの
		// 変更をやり直して二重に作ってしまう（`liveReconfigure.ts` 参照）。
		const liveApplyFailure = mapLiveReconfigureFailure(body, response.status);
		if (liveApplyFailure) throw liveApplyFailure;
		if (isErrorBody(body)) throw new ProviderError(body);
		throw new ProviderError({
			kind: 'other',
			message: `${response.status} ${response.statusText}`
		});
	}

	if (response.status === 202) {
		let body: unknown;
		try {
			body = await response.json();
		} catch {
			throw new ProviderError({
				kind: 'other',
				message: `${response.status} ${response.statusText}`
			});
		}
		if (isQueuedWhileRunningBody(body)) throw new QueuedWhileRunningError(body);
		throw new ProviderError({
			kind: 'other',
			message: `${response.status} ${response.statusText}`
		});
	}

	if (init.expectNoContent) return undefined as T;
	return (await response.json()) as T;
}

/**
 * 監査③（2026-08-12）是正: **ロックダウン済みで**収集稼働中のときは
 * plc-connections/collection-groups/tags の作成・更新・削除が即時適用されず
 * `queue_pending_registry_change`（`apps/banto-hub/core/src/rest.rs`）が
 * 202 Accepted +
 * `QueuedPendingChangeResponse { queued: true, pending, status, message }`
 * を返す。`response.ok` は 202 も真になるため、これを検出せず素通しすると
 * 呼び出し元が「作成済みリソース」型（`PlcConnection`/`CollectionGroup`/
 * `Tag`）として扱ってしまい `.id`/`.name` が `undefined` になる
 * （configPackageAdmin.ts の import がこれで壊れていた）。この 202 を
 * 検出して判別可能な例外に変換し、呼び出し元に「作成済みではなくキュー
 * 投入された」ことを必ず伝える。
 *
 * #341（オーナー決定 2026-09-09）: この 202 が返るのは**ロックダウン済みの
 * ときだけ**になった - ローカル管理中（未ロックダウン）は収集稼働中でも queue を
 * 経由せず即時・無停止で反映され、通常どおり作成済みリソースが返る
 * （サーバー側 `registry_change_should_queue` の doc comment 参照）。この
 * 例外クラス自体はロックダウン後の契約として残す。
 */
export class QueuedWhileRunningError extends Error {
	readonly pending: unknown;
	readonly status: unknown;

	constructor(body: { message: string; pending?: unknown; status?: unknown }) {
		super(body.message);
		this.name = 'QueuedWhileRunningError';
		this.pending = body.pending;
		this.status = body.status;
	}
}

export function isQueuedWhileRunningError(error: unknown): error is QueuedWhileRunningError {
	return error instanceof QueuedWhileRunningError;
}

function isQueuedWhileRunningBody(
	value: unknown
): value is { queued: true; message: string; pending?: unknown; status?: unknown } {
	if (typeof value !== 'object' || value === null) return false;
	const v = value as { queued?: unknown; message?: unknown };
	return v.queued === true && typeof v.message === 'string';
}

// --- PLC connections --------------------------------------------------------

/** R2b-6b: 一覧（{@link PlcConnection}）。 */
export async function listPlcConnections(): Promise<PlcConnection[]> {
	return httpRequest<PlcConnection[]>('/api/plc-connections', { method: 'GET' });
}

/** R2b-6b: 作成（{@link PlcConnectionInput}）。 */
export async function createPlcConnection(input: PlcConnectionInput): Promise<PlcConnection> {
	return httpRequest<PlcConnection>('/api/plc-connections', { method: 'POST', body: input });
}

/**
 * R2b-6b: 新しい形の更新。`settings` は丸ごと置き換え、秘密のキーを送らなければ保存済みを
 * 保つ（{@link PlcConnectionInput}）。
 */
export async function updatePlcConnection(
	id: number,
	input: PlcConnectionInput
): Promise<PlcConnection> {
	return httpRequest<PlcConnection>(`/api/plc-connections/${id}`, {
		method: 'PUT',
		body: input
	});
}

/** R2b-6b（設計 §4.1）: `GET /api/drivers`（{@link DriverInfo}）。 */
export async function listDrivers(): Promise<DriverInfo[]> {
	return httpRequest<DriverInfo[]>('/api/drivers', { method: 'GET' });
}

export async function deletePlcConnection(id: number): Promise<void> {
	await httpRequest<void>(`/api/plc-connections/${id}`, {
		method: 'DELETE',
		expectNoContent: true
	});
}

// --- collection groups ------------------------------------------------------

export async function listCollectionGroups(): Promise<CollectionGroup[]> {
	return httpRequest<CollectionGroup[]>('/api/collection-groups', { method: 'GET' });
}

export async function createCollectionGroup(input: CollectionGroupInput): Promise<CollectionGroup> {
	return httpRequest<CollectionGroup>('/api/collection-groups', { method: 'POST', body: input });
}

export async function updateCollectionGroup(
	id: number,
	input: CollectionGroupUpdate
): Promise<CollectionGroup> {
	return httpRequest<CollectionGroup>(`/api/collection-groups/${id}`, {
		method: 'PUT',
		body: input
	});
}

export async function deleteCollectionGroup(id: number): Promise<void> {
	await httpRequest<void>(`/api/collection-groups/${id}`, {
		method: 'DELETE',
		expectNoContent: true
	});
}

/**
 * S3（docs/hub/banto-hub-external-db-design.md §7 row S3）: `POST
 * /api/collection-groups/{id}/describe` の1列分 - mirrors
 * `banto_hub_core::db_source::DescribeColumnOutcome`。`kind` は
 * `banto_hub_core::db_source::convert::ColumnKind::classify` の3値
 * （未対応型は `null`）で、タグ登録 UI が「結果列名」候補の一覧描画・
 * 未対応列のグレーアウトに使う。
 */
export interface DescribeColumn {
	name: string;
	pgType: string;
	supported: boolean;
	kind?: 'numeric' | 'bool' | 'epoch';
}

/**
 * S3: `POST /api/collection-groups/{id}/describe` の応答 - mirrors
 * `banto_hub_core::db_source::DescribeGroupOutcome`。{@link DbConnectionTestOutcome}
 * と同じ「`ok: false` も 200 で返る」規約（接続テストと同じ性質の疎通確認）。
 */
export interface DescribeGroupOutcome {
	ok: boolean;
	columns?: DescribeColumn[];
	error?: string;
}

/**
 * S3: 保存済み postgres グループの `query_sql` を describe する。保存前
 * （新規作成ウィザード中）のグループには呼べない - 呼び出し側
 * （タグ登録フォーム）は `group` が非 `null` のときだけ「列を取得」
 * ボタンを有効にする（`testSavedPlcConnection` と同じ「保存済みのみ」
 * 制約）。
 */
export async function describeCollectionGroup(groupId: number): Promise<DescribeGroupOutcome> {
	return httpRequest<DescribeGroupOutcome>(`/api/collection-groups/${groupId}/describe`, {
		method: 'POST'
	});
}

// --- tags -------------------------------------------------------------------

export async function listTags(): Promise<Tag[]> {
	return httpRequest<Tag[]>('/api/tags', { method: 'GET' });
}

/** 「以前の設定で読み取り専用」の印が、構成パッケージで失われると困るタグ。 */
export interface BlockedReadOnlyTag {
	id: number;
	name: string;
	groupId: number;
	connectionName: string;
	groupName: string;
	/** `clearable`: 印を外せる。`unknown`: ドライバが無い・番地を解釈できないなど。 */
	reason: 'clearable' | 'unknown';
}

/** 1 つの時点でまとめて読んだ設定（Mirrors `banto_hub_core` の `ConfigPackageRegistry`）。 */
export interface ConfigPackageRegistry {
	plcConnections: PlcConnection[];
	collectionGroups: CollectionGroup[];
	tags: Tag[];
	blockedReadOnlyTags: BlockedReadOnlyTag[];
}

export async function getConfigPackageRegistry(): Promise<ConfigPackageRegistry> {
	return httpRequest<ConfigPackageRegistry>('/api/config-package/registry', { method: 'GET' });
}

/** 本文の上限（mirrors `banto_hub_core::rest::config_package::MAX_IMPORT_BYTES`）。 */
const MAX_CONFIG_PACKAGE_BYTES = 16 * 1024 * 1024;
const CONFIG_PACKAGE_TOO_LARGE = '構成パッケージが大きすぎます（16 MiB まで）';

/** 保存（dry run を含む）の失敗のうち、保存されたかどうかが分かるもの。 */
function mapConfigPackageRegistryError(body: unknown, status: number): Error | undefined {
	if (status === 413) return new ConfigPackageRegistryError('refused', CONFIG_PACKAGE_TOO_LARGE);
	const saved = mapLiveReconfigureFailure(body, status);
	if (saved) return new ConfigPackageRegistryError('savedNotApplied', saved.message);
	if (status < 400 || status >= 500) return undefined;
	const { message } = (body ?? {}) as { message?: unknown };
	return new ConfigPackageRegistryError(
		status === 409 && isErrorBody(body) && body.kind === 'conflict' ? 'changed' : 'refused',
		isErrorBody(body)
			? new ProviderError(body).message
			: typeof message === 'string'
				? message
				: `取り込みを受け付けられませんでした（${status}）`
	);
}

/**
 * `POST /api/config-package/registry`: 接続・グループ・タグをまとめて検査して保存する
 * （docs/hub/hub-access-simplification-design.md §5.9）。項目や構成の誤りは `ok: false` で返る。
 * 保存には、利用者に見せた dry run の `newlyWritable.confirmation` を付ける。
 * {@link ConfigPackageRegistryError} 以外の失敗は、保存されたかどうかが分からない。
 * dry run は何も変えないので、タグ削除の取り消し猶予を確定させない。
 */
export function importConfigPackageRegistry(
	body: ConfigPackageRegistryInput,
	dryRun: true
): Promise<ConfigPackageRegistryResult>;
export function importConfigPackageRegistry(
	body: ConfigPackageRegistryInput,
	dryRun: false,
	confirmation: string
): Promise<ConfigPackageRegistryResult>;
export async function importConfigPackageRegistry(
	body: ConfigPackageRegistryInput,
	dryRun: boolean,
	confirmation?: string
): Promise<ConfigPackageRegistryResult> {
	const request = { dryRun, ...body };
	// サーバーは本文を読み終える前に 413 を返して切るので、ブラウザでは通信の失敗に見える。
	if (new Blob([JSON.stringify(request)]).size > MAX_CONFIG_PACKAGE_BYTES) {
		throw new ConfigPackageRegistryError('refused', CONFIG_PACKAGE_TOO_LARGE);
	}
	return httpRequest<ConfigPackageRegistryResult>('/api/config-package/registry', {
		method: 'POST',
		body: request,
		expectedWritePermission: confirmation,
		readOnly: dryRun,
		mapErrorBody: mapConfigPackageRegistryError
	});
}

/**
 * T18-5a 第2段（docs/hub/banto-hub-t18-design.md §4 決定6「薄い部品の先行配線」）:
 * `POST /api/tags/list` — フィルタ/ソート/ページングつきのタグ一覧。
 * `listWriteAudit`（`writeAuditAdmin.ts`）と同型の素通し呼び出し。まだどの
 * UI からも使われていない（配線のみ）。
 */
export async function listTagsPaged(params: ListParams): Promise<ListResult<Tag>> {
	return httpRequest<ListResult<Tag>>('/api/tags/list', { method: 'POST', body: params });
}

/**
 * T18-5a 第2段（同 §4 決定6）: `GET /api/tags/group-counts` の応答行 -
 * mirrors `banto_tags::GroupTagCount`。
 */
export interface GroupTagCount {
	collectionGroupId: number;
	tagCount: number;
}

/**
 * グループ別のタグ件数集計（`GET /api/tags/group-counts`）。まだどの UI
 * からも使われていない（配線のみ）。
 */
export async function listTagGroupCounts(): Promise<GroupTagCount[]> {
	return httpRequest<GroupTagCount[]>('/api/tags/group-counts', { method: 'GET' });
}

/**
 * R2b-2d（docs/hub/driver/banto-hub-driver-address-design.md §7.1）: `POST /api/tags/parse-addresses`
 * の要求の 1 行。**`tagKind` は必須**（保存と同じ種類ごとの規則をサーバーが当てる）。
 */
export interface ParseAddressItem {
	tagKind: TagKind;
	address: string;
	dataType: TagDataType;
	stringLength?: number | null;
	stringEncoding?: StringEncoding;
}

/**
 * 1 行の解析結果。`ok: true` の `canonical` が保存される形（`40001` → `400001`）。
 * `area`・`writableArea`・`bit`・`wordCount` は `plc` のときだけ値を持ち、それ以外は `null`。
 */
export type ParsedAddress =
	| {
			ok: true;
			canonical: string;
			area: string | null;
			writableArea: boolean | null;
			/** R2b-6d-1: `area` の中の位置（`bit` を含まない。数値の位置を持たないドライバは `null`）。 */
			index: number | null;
			bit: number | null;
			wordCount: number | null;
	  }
	| { ok: false; message: string };

/**
 * `POST /api/tags/parse-addresses`: 保存と同じ関数でアドレスを解析した結果を、入力と同じ順で返す
 * （副作用なし・viewer 以上）。文法を TS に写さず、サーバーに一本化するための口。
 * 通信の失敗は例外（呼び出し側は「判定不能」として扱い、既定を当てない）。
 */
export async function parseTagAddresses(
	connectionId: number,
	items: ParseAddressItem[]
): Promise<ParsedAddress[]> {
	const response = await httpRequest<{ items: ParsedAddress[] }>('/api/tags/parse-addresses', {
		method: 'POST',
		body: { connectionId, items },
		readOnly: true
	});
	return response.items;
}

/**
 * R2b-6d: `POST /api/tags/offset-addresses` の要求の 1 行。**接続は項目ごと**（絞り込み「すべて」で
 * 複数の接続のタグが混ざる）。`unit`: `"points"` = `n` 点ぶん（連続登録。型のワード数ぶん動く）、
 * `"words"` = `n` ワードぶんの物理的な変位（オフセットコピー・構造体登録。ワード内ビットはビットを保つ）。
 */
export interface OffsetAddressItem {
	connectionId: number;
	tagKind?: TagKind;
	address: string;
	dataType: TagDataType;
	stringLength?: number | null;
	stringEncoding?: StringEncoding;
	n: number;
	unit: 'points' | 'words';
}

/** 1 回の要求の項目の上限（`rest/tags.rs::MAX_PARSE_ADDRESS_ITEMS`）。 */
export const MAX_ADDRESS_ITEMS_PER_REQUEST = 10_000;

/**
 * `POST /api/tags/offset-addresses`: 各項目の接続のドライバでアドレスを動かした結果を、
 * `parse-addresses` と同じ形・同じ順で返す（副作用なし・viewer 以上）。通信の失敗は例外
 * （呼び出し側は「算出できない」として扱い、推測で埋めない）。
 */
export async function offsetTagAddresses(items: OffsetAddressItem[]): Promise<ParsedAddress[]> {
	const response = await httpRequest<{ items: ParsedAddress[] }>('/api/tags/offset-addresses', {
		method: 'POST',
		body: { items },
		readOnly: true
	});
	return response.items;
}

/**
 * タグを保存する関数の `confirmation` は、利用者に見せた dry run の
 * `newlyWritable.confirmation`。サーバーが保存と同じ取引で照合する
 * （docs/hub/hub-access-simplification-design.md §5.8）。
 */
export async function createTag(input: TagInput, confirmation: string): Promise<Tag> {
	return httpRequest<Tag>('/api/tags', {
		method: 'POST',
		body: input,
		expectedWritePermission: confirmation
	});
}

/**
 * タグの保存が、確認の値の食い違い（409 の `kind: "conflict"`）で断られたときのサーバーの文。
 * ほかの失敗は `null`。タグの版の食い違いは形が違い、{@link TagRevisionConflictError} になる。
 */
export function tagSaveConflictMessage(error: unknown): string | null {
	return error instanceof ProviderError && error.body.kind === 'conflict'
		? error.body.message
		: null;
}

/**
 * T18-1 (docs/hub/banto-hub-desktop-plan.md §9.4 TAG-UX-C 4点目): `updateTag` が
 * `expectedRevision` を渡した際、サーバー側の行が既に他クライアントの
 * 更新で先に進んでいた場合に投げる — mirrors
 * `banto_hub_core::rest::RegistryMutationError::TagRevisionConflict` の
 * 409 応答 `{ error: "tag_revision_conflict", message, tag }`。
 * `current` はその時点のサーバー最新の {@link Tag} で、呼び出し元は
 * これでフォームを上書きする（差分の並列表示は本 PR のスコープ外 -
 * ローカル編集は破棄してサーバー最新を表示するだけ）。
 */
export class TagRevisionConflictError extends Error {
	readonly current: Tag;

	constructor(message: string, current: Tag) {
		super(message);
		this.name = 'TagRevisionConflictError';
		this.current = current;
	}
}

export function isTagRevisionConflictError(error: unknown): error is TagRevisionConflictError {
	return error instanceof TagRevisionConflictError;
}

function mapTagUpdateErrorBody(body: unknown, status: number): Error | undefined {
	if (status !== 409 || typeof body !== 'object' || body === null) return undefined;
	const { error, message, tag } = body as { error?: unknown; message?: unknown; tag?: unknown };
	if (error !== 'tag_revision_conflict' || typeof message !== 'string' || tag === null) {
		return undefined;
	}
	return new TagRevisionConflictError(message, tag as Tag);
}

/** `confirmation` は {@link createTag} と同じ。 */
export async function updateTag(id: number, input: TagInput, confirmation: string): Promise<Tag> {
	return httpRequest<Tag>(`/api/tags/${id}`, {
		method: 'PUT',
		body: input,
		expectedWritePermission: confirmation,
		mapErrorBody: mapTagUpdateErrorBody
	});
}

export async function getTag(id: number): Promise<Tag> {
	return httpRequest<Tag>(`/api/tags/${id}`, { method: 'GET' });
}

/** {@link getTagPresence} の 1 件ごとの期限（ミリ秒）。 */
export const TAG_PRESENCE_TIMEOUT_MS = 5000;

/** {@link getTagPresence} が 404（`not_found`）を受けた印。 */
class TagGoneError extends Error {}

/**
 * #1254（PR #1282 の 4 回目のレビュー P2）: タグがまだあるかを `GET /api/tags/{id}` で確かめる。
 * タグ ID は再利用されない（AUTOINCREMENT）ので、404（`not_found`）なら消えたと確定してよい
 * （`'gone'`）。200 は `'exists'`。それ以外の失敗（通信・権限・5xx）は reject（不明）。
 *
 * 期限（{@link TAG_PRESENCE_TIMEOUT_MS}）を付けて呼ぶ。返らない照会 1 件で、見張りの一覧の保存の
 * 周回（`watchListStore.verify`）が止まり、外す・すべて外すも保存されなくなるため。期限切れは
 * 通信の失敗と同じく reject（不明）になり、その項目は確かめられないまま残って周回は進む。
 */
export async function getTagPresence(id: number): Promise<'exists' | 'gone'> {
	const controller = new AbortController();
	const timer = setTimeout(() => controller.abort(), TAG_PRESENCE_TIMEOUT_MS);
	try {
		await httpRequest<Tag>(`/api/tags/${id}`, {
			method: 'GET',
			signal: controller.signal,
			mapErrorBody: (body, status) => {
				const kind = (body as { kind?: unknown } | null)?.kind;
				return status === 404 && kind === 'not_found' ? new TagGoneError() : undefined;
			}
		});
		return 'exists';
	} catch (error) {
		if (error instanceof TagGoneError) return 'gone';
		throw error;
	} finally {
		clearTimeout(timer);
	}
}

export async function deleteTag(id: number): Promise<void> {
	await httpRequest<void>(`/api/tags/${id}`, { method: 'DELETE', expectNoContent: true });
}

// --- T11-1 一括登録 (docs/archive/ux-plan.md §3) -------------------------------------

/** Mirrors `banto_hub_core::rest::BatchTagFieldErrorResponse`. */
export interface BatchTagFieldError {
	field: string;
	message: string;
}

/**
 * 行番号(0起点)付きのフィールドエラー — mirrors
 * `banto_hub_core::rest::BatchTagRowErrorResponse`. `index` はリクエストの
 * `tags` 配列内の位置（連続登録プレビューの行、将来の T11-2 では CSV の
 * データ行に対応）。
 */
export interface BatchTagRowError {
	index: number;
	fieldErrors: BatchTagFieldError[];
}

/**
 * `POST /api/tags/batch` の応答 — mirrors
 * `banto_hub_core::rest::BatchTagsResponse`。**常に HTTP 200** で返る
 * （`ok: false` は「1件以上のエラーで全体拒否」という通常の応答であって
 * 例外ではない — 認証/権限/DB エラーは通常どおり `httpRequest` が
 * `ProviderError` を投げる）。
 */
export interface BatchTagsResult {
	ok: boolean;
	dryRun: boolean;
	/** 適用された(または dry run で適用されたはずの)件数。`ok: false` なら常に0。 */
	count: number;
	errors: BatchTagRowError[];
	/** `ok && !dryRun` のときだけ存在(実際に作成されたタグ)。 */
	tags?: Tag[];
	/** `ok && dryRun` のときだけ存在。 */
	newlyWritable?: NewlyWritable;
}

/**
 * T11-1 の一括登録 API。連続登録（`#lib/banto/continuousRegistration.ts`
 * が展開した `TagInput[]`）と、将来の T11-2 CSV インポートが共有する。
 * `dryRun: true` は検証のみで DB 無変更（プレビュー確認後に
 * `dryRun: false` で本適用する2段階フロー — 設計「dry-run 必須」）。
 * 保存のときは `confirmation`（{@link createTag} と同じ）を渡す。
 */
export function createTagsBatch(tags: TagInput[], dryRun: true): Promise<BatchTagsResult>;
export function createTagsBatch(
	tags: TagInput[],
	dryRun: false,
	confirmation: string
): Promise<BatchTagsResult>;
export async function createTagsBatch(
	tags: TagInput[],
	dryRun: boolean,
	confirmation?: string
): Promise<BatchTagsResult> {
	return httpRequest<BatchTagsResult>('/api/tags/batch', {
		method: 'POST',
		body: { tags, dryRun },
		expectedWritePermission: confirmation
	});
}

// --- T18-3b 一括操作 (docs/hub/banto-hub-t18-design.md「T18-3b 一括操作」) -------

/**
 * `POST /api/tags/batch-update` の1行分 - mirrors
 * `banto_hub_core::rest::TagBatchUpdatePayload`（`#[serde(flatten)]` で
 * {@link TagInput} の全フィールドを JSON 直下に展開し、`id` だけ乗せる形。
 * 単票 PUT（`updateTag`）と同じく `expectedRevision` は任意 - 一括操作の
 * 呼び出し元（`+page.svelte`/`#lib/banto/tagBulkOps.ts`）は常に選択時点の
 * {@link Tag.revision} を明示的に渡す。
 */
export interface BatchTagUpdateRow extends TagInput {
	id: number;
}

/**
 * 行番号(0起点)付きのフィールドエラー — mirrors
 * `banto_hub_core::rest::BatchTagUpdateRowErrorResponse`。T11-1 の
 * {@link BatchTagRowError} と同じ形に、行が元々持っている `id` を足した
 * だけ（更新対象なので、クライアントは `index` だけでなく `id` でも行を
 * 突き合わせられる）。
 */
export interface BatchTagUpdateRowError {
	index: number;
	id: number;
	fieldErrors: BatchTagFieldError[];
}

/**
 * `POST /api/tags/batch-update` の応答 — mirrors
 * `banto_hub_core::rest::BatchTagsUpdateResponse`。T11-1 の
 * {@link BatchTagsResult} と同じ「常に HTTP 200、`ok: false` は行ごと
 * エラーの通常応答」契約（あちらの doc comment 参照）。
 */
export interface BatchTagsUpdateResult {
	ok: boolean;
	dryRun: boolean;
	/** 適用された(または dry run で適用されたはずの)件数。`ok: false` なら常に0。 */
	count: number;
	errors: BatchTagUpdateRowError[];
	/** `ok && !dryRun` のときだけ存在(実際に更新されたタグ)。 */
	tags?: Tag[];
	/** `ok && dryRun` のときだけ存在。 */
	newlyWritable?: NewlyWritable;
}

/**
 * T18-3b の一括更新 API。`createTagsBatch`（T11-1、新規作成）の更新版 -
 * 稼働中は 202 でキュー投入される（`httpRequest` が既存どおり
 * {@link QueuedWhileRunningError} を投げる）ので、呼び出し元は他の
 * 書き込み系呼び出しと同じ catch で扱える。保存のときは `confirmation`
 * （{@link createTag} と同じ）を渡す。
 */
export function updateTagsBatch(
	rows: BatchTagUpdateRow[],
	dryRun: true
): Promise<BatchTagsUpdateResult>;
export function updateTagsBatch(
	rows: BatchTagUpdateRow[],
	dryRun: false,
	confirmation: string
): Promise<BatchTagsUpdateResult>;
export async function updateTagsBatch(
	rows: BatchTagUpdateRow[],
	dryRun: boolean,
	confirmation?: string
): Promise<BatchTagsUpdateResult> {
	return httpRequest<BatchTagsUpdateResult>('/api/tags/batch-update', {
		method: 'POST',
		body: { tags: rows, dryRun },
		expectedWritePermission: confirmation
	});
}

// --- T19 S2-c1 一括削除 (UX-37) -----------------------------------------------

/**
 * 行番号(0起点)付きのフィールドエラー — mirrors
 * `banto_hub_core::rest::BatchTagDeleteRowErrorResponse`。
 * {@link BatchTagUpdateRowError} と全く同じ形（`id` を含む）だが、
 * サーバー側の型が別物（`banto_tags::BatchTagDeleteError`）なので専用の
 * 型として定義する。
 */
export interface BatchTagDeleteRowError {
	index: number;
	id: number;
	fieldErrors: BatchTagFieldError[];
}

/**
 * `POST /api/tags/batch-delete` の応答 — mirrors
 * `banto_hub_core::rest::BatchTagsDeleteResponse`。`BatchTagsUpdateResult`
 * と同じ「常に HTTP 200、`ok: false` は行ごとエラーの通常応答」契約だが、
 * `dryRun`/`tags` は持たない（削除に事前検証プレビューの意味が薄いため -
 * `tags_batch_delete`の doc comment 参照）。
 */
export interface BatchTagsDeleteResult {
	ok: boolean;
	/** 削除された(または `ok: false` なら常に0の)件数。 */
	count: number;
	errors: BatchTagDeleteRowError[];
}

/**
 * T19 S2-c1（UX-37）一括削除。`updateTagsBatch`と同型 - 稼働中は 202 で
 * キュー投入される（`httpRequest` が既存どおり
 * {@link QueuedWhileRunningError} を投げる）ので、呼び出し元は他の
 * 書き込み系呼び出しと同じ catch で扱える。`dryRun` パラメータは無い
 * （`tags_batch_delete`の doc comment 参照）。
 */
export async function deleteTagsBatch(ids: number[]): Promise<BatchTagsDeleteResult> {
	return httpRequest<BatchTagsDeleteResult>('/api/tags/batch-delete', {
		method: 'POST',
		body: { ids }
	});
}

// --- T12 接続テスト (docs/archive/ux-plan.md §4) -------------------------------------

/**
 * `POST /api/plc-connections/test` のリクエスト — mirrors
 * `banto_hub_core::rest::PlcConnectionTestPayload`。フォームの現在値
 * （未保存でもよい）をそのまま送る。`connectionId` は「保存済み接続の
 * 編集フォームからのテスト」のときだけ付与する（省略時はバックエンドが
 * 「新規作成中の接続」として扱う）。
 */
export interface PlcConnectionTestRequest {
	protocol: PlcProtocol;
	simulation: boolean;
	/** ドライバの `settings`（snake_case の JSON。秘密の欄は省略 = 保存済みから補う）。 */
	settings: Record<string, unknown>;
	connectionId?: number;
}

/**
 * 接続テスト失敗の理由 — mirrors
 * `banto_hub_core::rest::PlcConnectionTestError`。`message` は
 * 対処ヒント込みの日本語文言なので、UI はそのまま表示すればよい
 * （`kind` は表示の出し分けに使ってもよいが必須ではない）。
 */
export interface PlcConnectionTestError {
	kind: 'tcp' | 'timeout' | 'protocol' | 'device' | 'unsupported';
	message: string;
}

/**
 * `POST /api/plc-connections/test` の応答 — mirrors
 * `banto_hub_core::rest::PlcConnectionTestResponse`。**常に HTTP 200**
 * （`ok: false` は「疎通確認の結果が失敗だった」という通常の応答であって
 * 例外ではない — 認証/権限/CSRF エラーは通常どおり `httpRequest` が
 * `ProviderError` を投げる）。
 */
export interface PlcConnectionTestResult {
	ok: boolean;
	elapsedMs: number;
	error: PlcConnectionTestError | null;
}

/**
 * T12: 接続の保存前に疎通確認する。TCP 接続だけでなく実プロトコルでの
 * 軽い読み出し1回まで行う（docs/archive/ux-plan.md §4）。
 */
export async function testPlcConnection(
	input: PlcConnectionTestRequest
): Promise<PlcConnectionTestResult> {
	return httpRequest<PlcConnectionTestResult>('/api/plc-connections/test', {
		readOnly: true,
		method: 'POST',
		body: input
	});
}

/** Optional, session-bound range information. Confirmed outside tags become Bad. */
export interface PlcRangeDiagnostic {
	status: 'current' | 'unavailable' | 'unsupported';
	reason?: string;
	catalogRevision?: number;
	driverVersion?: string;
	model?: { name: string; code: number; family: string; rawName: number[] } | null;
	modelReason?: string | null;
	counts?: Array<{
		area: string;
		scope: string;
		unit: string;
		bound: 'exact' | 'atLeast' | 'unknown';
		points: number | null;
		reason: string | null;
		source: string;
	}>;
	tags?: Array<{
		tagId: number;
		address: string;
		verdict: 'inside' | 'outside' | 'unknown' | 'invalid' | 'unsupported';
		reason: string;
	}>;
}

/** Reuse the running broker connection; this never opens another PLC socket. */
export async function diagnosePlcConnection(id: number): Promise<PlcRangeDiagnostic> {
	return httpRequest<PlcRangeDiagnostic>(`/api/plc-connections/${id}/diagnostics`, {
		method: 'POST',
		body: { tagIds: [] }
	});
}

export async function getCurrentPlcRangeDiagnostic(id: number): Promise<PlcRangeDiagnostic> {
	return httpRequest<PlcRangeDiagnostic>(`/api/plc-connections/${id}/diagnostics`, {
		method: 'GET'
	});
}

// --- PLC の時計（H2/H3、型と表示は `plcClockAdmin.ts`、画面は `PlcClockSection.svelte`） ---

/** 時計合わせの設定と直近の結果（editor 以上）。 */
export async function getClockSync(id: number): Promise<ClockSyncView> {
	return httpRequest<ClockSyncView>(`/api/plc-connections/${id}/clock-sync`, {
		method: 'GET',
		mapErrorBody: mapClockUnavailable('saved')
	});
}

/**
 * 時計合わせの設定を即時に保存する（保留キューを通らない）。`readOnly: true` は
 * タグと無関係な変更系のため、タグ削除の取り消し猶予を打ち切らない。
 * `holdVersion` は保留中に読んだ `hold.version`（確かめた向け先の版）。保留中は
 * これが今の版と同じときだけ保存して解く（違えば 409）。保留でなければ省く。
 */
export async function putClockSync(
	id: number,
	settings: ClockSyncSettings,
	holdVersion: number | null = null
): Promise<ClockSyncView> {
	return httpRequest<ClockSyncView>(`/api/plc-connections/${id}/clock-sync`, {
		method: 'PUT',
		body: holdVersion === null ? settings : { ...settings, holdVersion },
		readOnly: true,
		mapErrorBody: mapClockUnavailable('saved')
	});
}

/**
 * PLC の時計を今すぐ書き換える（Hub の `enabled` を問わない）。`readOnly: true` は
 * タグと無関係な変更系のため、タグ削除の取り消し猶予を打ち切らない。
 */
export async function runClockSync(id: number): Promise<ClockSyncRecord> {
	return httpRequest<ClockSyncRecord>(`/api/plc-connections/${id}/clock-sync`, {
		method: 'POST',
		readOnly: true,
		mapErrorBody: mapClockUnavailable('run')
	});
}

/** PLC の時計を読むだけ（サーバーが 5 秒使い回す。ポーリングしない）。 */
export async function readPlcClock(id: number): Promise<ClockReadView> {
	return httpRequest<ClockReadView>(`/api/plc-connections/${id}/clock`, {
		method: 'GET',
		mapErrorBody: mapClockUnavailable('saved')
	});
}

export function getGroupPublication(id: number, signal: AbortSignal) {
	return httpRequest<GroupPublication>('/api/collection-groups/' + id + '/publication', {
		method: 'GET',
		signal
	});
}

export function toggleGroupPublication(
	info: GroupPublication,
	route: PublicationRoute,
	signal: AbortSignal
) {
	return httpRequest<GroupPublication>('/api/collection-groups/' + info.groupId + '/publication', {
		method: 'PUT',
		body: { ...info.configured, [route]: !info.configured[route] },
		signal,
		expectedPublication: publicationExpectation(info)
	});
}

export function getGroupWritePermission(id: number, signal: AbortSignal) {
	return httpRequest<GroupWritePermission>('/api/collection-groups/' + id + '/write-permission', {
		method: 'GET',
		signal
	});
}

/** 428・500（`write_permission_not_applied`）は `{error, message}` の形なので、文をそのまま出す。 */
function mapWritePermissionError(body: unknown): Error | undefined {
	const { error, message } = (body ?? {}) as { error?: unknown; message?: unknown };
	if (error !== 'confirmation_required' && error !== 'write_permission_not_applied') return;
	if (typeof message !== 'string') return;
	if (error === 'write_permission_not_applied') return new WritePermissionNotAppliedError(message);
	return new ProviderError({ kind: 'other', message });
}

/** 保存の結果を確かめられず、サーバーがそのグループの書込みを止めた。もう一度設定すると解ける。 */
export class WritePermissionNotAppliedError extends ProviderError {
	constructor(message: string) {
		super({ kind: 'other', message });
	}
}

/** `info` は確認に出した内容。その `confirmation` を付けて保存する。 */
function changeWritePermission(
	info: GroupWritePermission,
	signal: AbortSignal,
	request: { method: 'PUT' | 'POST'; path: string; body: unknown }
) {
	return httpRequest<GroupWritePermission>(
		'/api/collection-groups/' + info.groupId + '/write-permission' + request.path,
		{
			method: request.method,
			body: request.body,
			signal,
			expectedWritePermission: info.confirmation,
			mapErrorBody: mapWritePermissionError
		}
	);
}

export function setGroupWritePermission(
	info: GroupWritePermission,
	writable: boolean,
	signal: AbortSignal
) {
	return changeWritePermission(info, signal, { method: 'PUT', path: '', body: { writable } });
}

/** 「以前の設定で読み取り専用」の印を外す。`tagIds` は `info.readOnlyTags` から選ぶ。 */
export function clearReadOnlyMarks(
	info: GroupWritePermission,
	tagIds: number[],
	signal: AbortSignal
) {
	return changeWritePermission(info, signal, {
		method: 'POST',
		path: '/clear-read-only',
		body: { tagIds }
	});
}

export function listRetainedDeletions(afterId: number, limit: number) {
	return httpRequest<{ deletions: RetainedDeletion[] }>(
		'/api/mqtt-retain-deletions?afterId=' + afterId + '&limit=' + limit,
		{ method: 'GET' }
	);
}

export function discardRetainedDeletion(id: number) {
	return httpRequest<void>('/api/mqtt-retain-deletions/' + id + '/discard', {
		method: 'POST',
		body: { confirm: true },
		expectNoContent: true
	});
}
