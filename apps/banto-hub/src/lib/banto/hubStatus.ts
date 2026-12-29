/**
 * 管理系状態 API（`GET /api/status`・`GET /api/values`）のクライアント。
 *
 * （banto v3.0.0 以降: ローカル管理中も管理系ルーターは bearer が必須で、画面は
 * ローカル管理の grant のトークン（`(app)/+layout.ts` の `grantFallback`）で呼ぶ。
 * 下の「未ログイン」の記述は v2 までの、認証を迂回していた時代のもの。）
 *
 * **2026-08-31 オーナー決定（案A）: `/api/v1/*` から管理系エンドポイントへ
 * 切り替えた。** 元々は `GET /api/v1/status`・`GET /api/v1/values`（タグ
 * 空間 API）を叩いていたが、`/api/v1/*` は `require_tag_space_auth`（API
 * キー or セッション bearer）固定で、設計 §5.6 の判断によりローカル管理モードの
 * バイパス対象**外**（PLC 書き込み経路と同じ境界を守るため）。ローカル管理モード
 * 中（未ロックダウン・未ログイン・API キー未発行）に管理 UI からこれを
 * 直接叩くと 401 になり、状態ページの「サーバー状態」「タグ現在値」が
 * 空になっていた（`hostSwitchGate.isPreflightOk` が `status.revision` を
 * 要求するため、切替ウィザードまで連鎖的に塞がれる）。
 *
 * `/api/status`・`/api/values`（`apps/banto-hub/core/src/rest.rs` の
 * `admin_status`/`admin_values`、新規）は管理系ルーターに置かれており、ロジックは `/api/v1/*` ハンドラと共有（`compute_status`/
 * `build_values_response`）した上で camelCase に包み直したもの。
 * `/api/v1/*` 自体はルート・認証・レスポンス形状とも一切変更していない
 * （機械クライアントの互換性を壊さないため）。
 *
 * **注意: この管理系エンドポイントの応答は camelCase**
 * （`usersAdmin.ts`/`tagRegistryAdmin.ts` 等、他の管理系 DTO と同じ命名
 * 規則）。`/api/v1/*` 側は意図して snake_case のまま
 * （`apps/banto-hub/core/src/rest.rs` の `StatusResponse`/`ValuesResponse`
 * 参照）- 混同しないこと。
 *
 * 認証はセッション bearer（`Authorization: Bearer <token>`）。管理系
 * ルーターの慣行どおり CSRF ヘッダ（`X-Banto-Client`）を要求するため付ける
 * （`/api/v1/*` は要求しないが、こちらは要求する - 管理系ルーター全体に
 * `require_banto_client_header` が掛かっているため）。
 */
import { getAuthProvider, ProviderError, type ErrorBody } from '@banto/admin-core';
import { CSRF_HEADER } from './setup';
import type { SecretStorageEntry } from './secretStorageView';

/** `GET /api/status` の `connections` 配列1件分。サーバーは
 * `simulation`/`configuredSimulation`/`effectiveSimulation` も返すが、この
 * 画面群はまだ使っていないので（T18-6時点）フィールドを増やさない -
 * 必要になったらここに追加する。 */
export interface ConnectionStatusEntry {
	name: string;
	id: number;
	/**
	 * T19 S2-a（UX-48、2026-09-03）: `unused` は「有効な収集グループが
	 * 1つも無い接続」（=収集側もセッションを張らない）を表す。`stopped`
	 * （無効化・未同期・実際に切れている等）とは意図的に区別する - 見た目
	 * が同じだと「壊れている」と誤解される（`docs/hub/banto-hub-t19-design.md`
	 * §3.8）。
	 */
	status: 'connected' | 'reconnecting' | 'stopped' | 'unused';
	attempt: number | null;
}

/** `GET /api/status` の `mqtt`（T3、設計 §5.3）。 */
export interface MqttStatusEntry {
	enabled: boolean;
	connected: boolean;
}

/**
 * `GET /api/status` の `grpc`（T4、設計 §5.4）。MQTT と違い「実際に
 * 接続できているか」のライブ状態は持たない - gRPC サーバーは listen する
 * だけなので、設定値がそのまま意図した状態を表す。
 */
export interface GrpcStatusEntry {
	enabled: boolean;
	port: number;
}

/**
 * `GET /api/status` の `system`（T19 S3-b、docs/hub/banto-hub-t19-design.md
 * §3.9、UX-46「サーバー状態の拡充」）。単位はいずれもサーバー側の生値
 * （バイト・パーセント） - MB/GB 表記やゲージ表示への整形は
 * `systemInfoFormat.ts` の純関数が担う（このファイルでは行わない）。
 * `cpu_percent` は論理コア1個 = 100%換算（`sysinfo::Process::cpu_usage`の
 * 単位そのまま）で、プロセス起動直後最初のポーリングでは `0` になりうる
 * （`apps/banto-hub/core/src/system_info.rs`のモジュール doc comment参照）。
 */
export interface SystemInfoEntry {
	cpu_percent: number;
	process_memory_bytes: number;
	host_memory_used_bytes: number;
	host_memory_total_bytes: number;
}

/**
 * S3（docs/hub/banto-hub-external-db-design.md §7 row S3、実装指示8）: `GET
 * /api/status` の `dbSource` 配列1件の中の `groups` 配列1件分 - mirrors
 * `banto_hub_core::rest::AdminDbSourceGroupStatusEntry`。`row_count_last`
 * は生成 SQL が `LIMIT 2` を付けるため `2` は「2行以上」を意味する
 * （`banto_hub_core::db_source::convert::build_wrapper_sql`）。
 */
export interface DbSourceGroupStatusEntry {
	group_id: number;
	group_name: string;
	last_ok_at: number | null;
	last_error: string | null;
	row_count_last: number | null;
}

/**
 * S3: `GET /api/status` の `dbSource` 配列1件分（接続ごとの運転状態） -
 * mirrors `banto_hub_core::rest::AdminDbSourceStatusEntry`。
 * `state`（`banto_hub_core::db_source::DbConnectionState::as_str`）は
 * `connected`/`backoff`/`error`/`stopped`/`disabled` のいずれか -
 * `stopped` は S2b（§4.8・§6-16「収集が Running でない」）、`disabled` は
 * 構成上無効（接続自体の `enabled = false`）で、両者は意図的に区別する。
 */
export interface DbSourceStatusEntry {
	connection_id: number;
	connection_name: string;
	state: 'connected' | 'backoff' | 'error' | 'stopped' | 'disabled' | string;
	last_poll_at: number | null;
	last_error: string | null;
	consecutive_failures: number;
	/** S2b（§4.8・§6-17）: この接続のタスクが異常終了して supervisor に作り直された回数。 */
	restarts: number;
	last_restart_reason: string | null;
	groups: DbSourceGroupStatusEntry[];
	/** R2b-1e: 保存したパスワードを読めないとき `unreadable`。古いサーバーは返さない。 */
	password_state?: 'unreadable' | null;
	/** R2b-1e: 読めない理由（`missing`/`undecryptable`/`invalid`）。 */
	password_unreadable_reason?: 'missing' | 'undecryptable' | 'invalid' | null;
}

/**
 * S6（docs/hub/banto-hub-external-db-design.md §5.2・§5.5・§7 row S6）: `GET
 * /api/status` の `sink.groups` 配列1件分 - mirrors
 * `banto_hub_core::rest::AdminSinkGroupStatusEntry`（サイドカーが最後に
 * `PUT /api/sink/status` で push した内容をそのまま映す）。
 */
export interface SinkGroupStatusEntry {
	id: number;
	state: string;
	queued: number;
	dropped: number;
	last_flush_at: number | null;
	last_error: string | null;
}

/**
 * S6: `GET /api/status` の `sink.sidecar` - mirrors
 * `banto_hub_core::rest::AdminSinkSidecarStatusEntry`。`state` は
 * `"online"`（`SINK_SIDECAR_STALE_AFTER_MS`（15秒）以内に push があった）
 * または `"unknown"`（無い、または一度も push が無い）。
 */
export interface SinkSidecarStatusEntry {
	state: 'online' | 'unknown' | string;
	last_seen_at: number | null;
}

/** S6: `GET /api/status` の `sink` 節。 */
export interface SinkStatusEntry {
	sidecar: SinkSidecarStatusEntry;
	groups: SinkGroupStatusEntry[];
}

/**
 * R2a-2e（docs/hub/banto-hub-ingest-design.md §9）: `GET /api/status` の `ingest`
 * 配列の送り手 1 つ - mirrors `AdminIngestSenderStatusEntry`。`transport` は
 * `ws`（開いている WS、`connected_at` は開いた時刻）か `rest`（最後に受け付けた
 * 要求、`last_seen_at`）。API キーは名前だけ（値は来ない）。
 */
export interface IngestSenderStatusEntry {
	transport: 'ws' | 'rest' | string;
	api_key_name: string;
	peer: string | null;
	connected_at: number | null;
	last_seen_at: number | null;
}

/**
 * R2a-2e: `GET /api/status` の `ingest` 配列 1 件（`push` 接続ごとの受信の状態） -
 * mirrors `AdminIngestStatusEntry`。資格情報と値は来ない（保持値は数だけ）。
 */
export interface IngestStatusEntry {
	connection_id: number;
	name: string;
	enabled: boolean;
	bridge: boolean;
	/** `live`（送り手の最後の通信から `stale_timeout_ms` 以内）/ `down`。 */
	link: 'live' | 'down' | string;
	link_detail: string | null;
	last_seen_at: number | null;
	stale_timeout_ms: number;
	collecting: boolean;
	epoch: number;
	held_values: number;
	senders: IngestSenderStatusEntry[];
	accepted: number;
	rejected: number;
	rate_limited: number;
	too_many_items: number;
	/** 直近の未知のキー（新しい順、20 件まで）。 */
	unknown_keys: string[];
	last_source_time: number | null;
	/** 送り手の最後の `status`（サーバーが 1 KiB に切り詰め済み。画面でも切り詰める）。 */
	sender_status: string | null;
}

/** `GET /api/status` の応答。 */
export interface StatusResponse {
	version: string;
	revision: number;
	last_config_error: string | null;
	connections: ConnectionStatusEntry[];
	/** T2-4（設計 §6-6）: 書き込み受付のライブフラグ（既定で有効。再起動では
	 * 永続値を復元し、収集の開始/停止では変わらない。2026-09-09 オーナー
	 * 決定 #340）。 */
	write_enabled: boolean;
	/** T2-4（設計 §6-6）: 起動時に復元した値。 */
	write_was_enabled_before_restart: boolean;
	/** #433: 書き込み受付の保存状態の注意書き（起動時に DB と状態ファイルが
	 * 食い違っていた、直近の停止・再開を片方に保存できなかった等）。無ければ `null`。 */
	write_persistence_warning: string | null;
	/** #437: DB に書けずデータディレクトリに保留している監査の件数（DB が戻ると
	 * 自動で流し込まれて 0 に戻る）。 */
	audit_pending_count: number;
	/** #437: 保留中で最も古い監査の時刻（`audit_log.ts` と同じ UTC の文字列）。無ければ `null`。 */
	audit_pending_oldest_ts: string | null;
	/** #437: 保留の上限（10,000 件）を超えて捨てた監査の件数（サーバーの起動から）。 */
	audit_dropped_count: number;
	/** #437: 保留ファイルにも書けずに失った監査の件数（サーバーの起動から）。 */
	audit_failed_count: number;
	/** T3（設計 §5.3）: MQTT publish の設定/接続状態。 */
	mqtt: MqttStatusEntry;
	/** T4（設計 §5.4）: gRPC サーバーの設定。 */
	grpc: GrpcStatusEntry;
	/** T14-4 の収集ライフサイクル状態 - mirrors `CollectionState::as_str()`
	 * (`apps/banto-hub/core/src/controller.rs`). `GET /api/status` の
	 * `collectionState` フィールド。 */
	collection_state: 'stopped' | 'starting' | 'running' | 'stopping' | 'faulted' | string;
	/**
	 * 2026-08-31 オーナー指摘（収集開始/停止 UI 追加）で新規に露出。
	 * mirrors `RunMode::as_str()`（`apps/banto-hub/core/src/controller.rs`）。
	 * `collection_state` だけでは「設定どおり運転」と「全 PLC
	 * シミュレーション運転」を区別できない
	 * （desktop-plan §9.7 の状態表 `running/configured` /
	 * `running/all_simulation` に対応するにはこちらも要る）。
	 */
	collection_mode: 'configured' | 'all_simulation' | string;
	/**
	 * 同上（2026-08-31）。`CollectionStatus.last_error` を運ぶ - 収集の
	 * 起動/実行時エラー（`faulted` 状態の原因）。`last_config_error` とは
	 * 別物（あちらは構成の静的検証エラー）なので混同しないこと。
	 */
	last_runtime_error: string | null;
	/** T19 S3-b（UX-46）: サーバー自身の CPU 使用率・メモリ使用量。 */
	system: SystemInfoEntry;
	/** S3（docs/hub/banto-hub-external-db-design.md §7 row S3）: DB Source の接続ごとの運転状態。 */
	db_source: DbSourceStatusEntry[];
	/** R2a-2e（docs/hub/banto-hub-ingest-design.md §9）: `push` 接続ごとの受信の状態。 */
	ingest: IngestStatusEntry[];
	/** S6（docs/hub/banto-hub-external-db-design.md §5.2・§5.5・§7 row S6）: DB Sink サイドカーの運転状態。 */
	sink: SinkStatusEntry;
	/** R2b-1e（接続設定の設計 §5.8・§6.5）: 秘密値の保存方式と警告。古いサーバーは返さない。 */
	secret_storage?: SecretStorageEntry;
}

/** サーバーの camelCase 応答（`AdminDbSourceGroupStatusEntry`）の生形。 */
interface RawDbSourceGroupStatusEntry {
	groupId: number;
	groupName: string;
	lastOkAt: number | null;
	lastError: string | null;
	rowCountLast: number | null;
}

/** サーバーの camelCase 応答（`AdminSinkGroupStatusEntry`）の生形。 */
interface RawSinkGroupStatusEntry {
	id: number;
	state: string;
	queued: number;
	dropped: number;
	lastFlushAt: number | null;
	lastError: string | null;
}

/** サーバーの camelCase 応答（`AdminSinkSidecarStatusEntry`）の生形。 */
interface RawSinkSidecarStatusEntry {
	state: string;
	lastSeenAt: number | null;
}

/** サーバーの camelCase 応答（`AdminSinkStatusEntry`）の生形。 */
interface RawSinkStatusEntry {
	sidecar: RawSinkSidecarStatusEntry;
	groups: RawSinkGroupStatusEntry[];
}

/** サーバーの camelCase 応答（`AdminDbSourceStatusEntry`）の生形。 */
interface RawDbSourceStatusEntry {
	connectionId: number;
	connectionName: string;
	state: string;
	lastPollAt: number | null;
	lastError: string | null;
	consecutiveFailures: number;
	restarts: number;
	lastRestartReason: string | null;
	groups: RawDbSourceGroupStatusEntry[];
	passwordState?: 'unreadable' | null;
	passwordUnreadableReason?: 'missing' | 'undecryptable' | 'invalid' | null;
}

/** サーバーの camelCase 応答（`AdminSecretStorageEntry`）の生形。 */
interface RawSecretStorageEntry {
	scheme: string;
	plaintextWarning: string | null;
	plaintextRemaining: number;
	plaintextRemainingWarning: string | null;
}

/** サーバーの camelCase 応答（`AdminIngestSenderStatusEntry`）の生形。 */
interface RawIngestSenderStatusEntry {
	transport: string;
	apiKeyName: string;
	peer: string | null;
	connectedAt: number | null;
	lastSeenAt: number | null;
}

/** サーバーの camelCase 応答（`AdminIngestStatusEntry`）の生形。 */
interface RawIngestStatusEntry {
	connectionId: number;
	name: string;
	enabled: boolean;
	bridge: boolean;
	link: string;
	linkDetail: string | null;
	lastSeenAt: number | null;
	staleTimeoutMs: number;
	collecting: boolean;
	epoch: number;
	heldValues: number;
	senders: RawIngestSenderStatusEntry[];
	accepted: number;
	rejected: number;
	rateLimited: number;
	tooManyItems: number;
	unknownKeys: string[];
	lastSourceTime: number | null;
	senderStatus: string | null;
}

/** サーバーから受け取る camelCase の生レスポンス形（`AdminStatusResponse`）。 */
export interface RawStatusResponse {
	version: string;
	revision: number;
	lastConfigError: string | null;
	connections: ConnectionStatusEntry[];
	writeEnabled: boolean;
	writeWasEnabledBeforeRestart: boolean;
	writePersistenceWarning?: string | null;
	auditPendingCount?: number;
	auditPendingOldestTs?: string | null;
	auditDroppedCount?: number;
	auditFailedCount?: number;
	mqtt: MqttStatusEntry;
	grpc: GrpcStatusEntry;
	collectionState: string;
	collectionMode: string;
	lastRuntimeError: string | null;
	system: {
		cpuPercent: number;
		processMemoryBytes: number;
		hostMemoryUsedBytes: number;
		hostMemoryTotalBytes: number;
	};
	dbSource: RawDbSourceStatusEntry[];
	/** R2a-2e。古いサーバーは返さないので省略を許す（空配列として扱う）。 */
	ingest?: RawIngestStatusEntry[];
	sink: RawSinkStatusEntry;
	/** R2b-1e。古いサーバーは返さないので省略を許す。 */
	secretStorage?: RawSecretStorageEntry;
}

/** R2a-2e: `ingest` 1 件を snake_case の公開形へ。 */
function fromRawIngestStatus(entry: RawIngestStatusEntry): IngestStatusEntry {
	return {
		connection_id: entry.connectionId,
		name: entry.name,
		enabled: entry.enabled,
		bridge: entry.bridge,
		link: entry.link,
		link_detail: entry.linkDetail,
		last_seen_at: entry.lastSeenAt,
		stale_timeout_ms: entry.staleTimeoutMs,
		collecting: entry.collecting,
		epoch: entry.epoch,
		held_values: entry.heldValues,
		senders: entry.senders.map((sender) => ({
			transport: sender.transport,
			api_key_name: sender.apiKeyName,
			peer: sender.peer,
			connected_at: sender.connectedAt,
			last_seen_at: sender.lastSeenAt
		})),
		accepted: entry.accepted,
		rejected: entry.rejected,
		rate_limited: entry.rateLimited,
		too_many_items: entry.tooManyItems,
		unknown_keys: entry.unknownKeys,
		last_source_time: entry.lastSourceTime,
		sender_status: entry.senderStatus
	};
}

/** サーバーの camelCase 応答を、このファイルが公開する既存の型（snake_case
 * のキーを持つ `StatusResponse`）へ変換する。既存の呼び出し元
 * （`status`/`settings`/`tags` の各画面）はこのファイル冒頭のdoc comment
 * のとおり `/api/v1/*` 時代の snake_case キーのまま参照し続けられる -
 * サーバー側の命名規則の変更をこのモジュール内に閉じ込める。 */
function fromRawStatus(raw: RawStatusResponse): StatusResponse {
	return {
		version: raw.version,
		revision: raw.revision,
		last_config_error: raw.lastConfigError,
		connections: raw.connections,
		write_enabled: raw.writeEnabled,
		write_was_enabled_before_restart: raw.writeWasEnabledBeforeRestart,
		write_persistence_warning: raw.writePersistenceWarning ?? null,
		audit_pending_count: raw.auditPendingCount ?? 0,
		audit_pending_oldest_ts: raw.auditPendingOldestTs ?? null,
		audit_dropped_count: raw.auditDroppedCount ?? 0,
		audit_failed_count: raw.auditFailedCount ?? 0,
		mqtt: raw.mqtt,
		grpc: raw.grpc,
		collection_state: raw.collectionState,
		collection_mode: raw.collectionMode,
		last_runtime_error: raw.lastRuntimeError,
		system: {
			cpu_percent: raw.system.cpuPercent,
			process_memory_bytes: raw.system.processMemoryBytes,
			host_memory_used_bytes: raw.system.hostMemoryUsedBytes,
			host_memory_total_bytes: raw.system.hostMemoryTotalBytes
		},
		db_source: raw.dbSource.map((entry) => ({
			connection_id: entry.connectionId,
			connection_name: entry.connectionName,
			state: entry.state,
			last_poll_at: entry.lastPollAt,
			last_error: entry.lastError,
			consecutive_failures: entry.consecutiveFailures,
			restarts: entry.restarts,
			last_restart_reason: entry.lastRestartReason,
			groups: entry.groups.map((group) => ({
				group_id: group.groupId,
				group_name: group.groupName,
				last_ok_at: group.lastOkAt,
				last_error: group.lastError,
				row_count_last: group.rowCountLast
			})),
			password_state: entry.passwordState ?? null,
			password_unreadable_reason: entry.passwordUnreadableReason ?? null
		})),
		ingest: (raw.ingest ?? []).map(fromRawIngestStatus),
		sink: {
			sidecar: {
				state: raw.sink.sidecar.state,
				last_seen_at: raw.sink.sidecar.lastSeenAt
			},
			groups: raw.sink.groups.map((group) => ({
				id: group.id,
				state: group.state,
				queued: group.queued,
				dropped: group.dropped,
				last_flush_at: group.lastFlushAt,
				last_error: group.lastError
			}))
		},
		secret_storage: raw.secretStorage
			? {
					scheme: raw.secretStorage.scheme,
					plaintext_warning: raw.secretStorage.plaintextWarning ?? null,
					plaintext_remaining: raw.secretStorage.plaintextRemaining ?? 0,
					plaintext_remaining_warning: raw.secretStorage.plaintextRemainingWarning ?? null
				}
			: undefined
	};
}

/** `GET /api/values` の1タグ分（`{ tag, v, q, t }`）。 */
export interface ValueEntry {
	tag: string;
	v: number | null;
	q: 'good' | 'bad' | 'stale' | string;
	t: number;
}

/** `GET /api/values` の応答。 */
export interface ValuesResponse {
	revision: number;
	t: number;
	values: ValueEntry[];
}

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

/**
 * `signal` は呼び出し側が要求を中断するため（ポーリングの後始末など）。省略可で、
 * 渡さない既存の呼び出しは従来どおり。中断された fetch もネットワークエラーと
 * 同じ `ProviderError` になるので、呼び出し側は `signal.aborted` で見分ける。
 */
async function httpGet<T>(path: string, signal?: AbortSignal): Promise<T> {
	const headers: Record<string, string> = { ...CSRF_HEADER };
	const token = currentToken();
	if (token) headers.Authorization = `Bearer ${token}`;

	let response: Response;
	try {
		response = await fetch(path, { method: 'GET', headers, signal });
	} catch {
		throw new ProviderError({ kind: 'other', message: NETWORK_ERROR_MESSAGE });
	}

	if (!response.ok) {
		let body: unknown;
		try {
			body = await response.json();
		} catch {
			throw new ProviderError({
				kind: 'other',
				message: `${response.status} ${response.statusText}`
			});
		}
		if (isErrorBody(body)) throw new ProviderError(body);
		throw new ProviderError({
			kind: 'other',
			message: `${response.status} ${response.statusText}`
		});
	}

	return (await response.json()) as T;
}

export async function getHubStatus(signal?: AbortSignal): Promise<StatusResponse> {
	const raw = await httpGet<RawStatusResponse>('/api/status', signal);
	return fromRawStatus(raw);
}

/**
 * 読み始めの遅れの内訳。`plcMs`・`wakeMs`・`otherMs` の合計が遅れ。見張り（何もしない処理）の
 * 遅れは合計に入らず、同じ時間帯に PC・収集の処理が動けていたかの目印。
 */
export interface LateBreakdown {
	/** 同じ接続の前の読取りの応答を待っていた時間。 */
	plcMs: number;
	/** 予定より遅く起きた時間。 */
	wakeMs: number;
	otherMs: number;
	/** `null` は測れなかった。 */
	pcStallMs: number | null;
	runtimeStallMs: number;
}

/** 値の保存の状態（収集全体で 1 つ。収集を始めてからのもの）。 */
export interface CollectSaveStatus {
	/** 保存待ちの列にある行。 */
	queuedRows: number;
	/** まだ確定していない行（列と書き手の中）。ふだんも 0 とは限らない。 */
	unsavedRows: number;
	/** 捨てた行の累計（記録に残らない）。 */
	droppedRows: number;
	/** 書き手が断った行の累計（記録に残らない）。 */
	rejectedRows: number;
	/** これを超えたら保存の遅れ。 */
	lateThresholdMs: number;
	/** 今、保存が終わるのを待っている最も古い行の待ち時間。 */
	currentWaitMs: number | null;
	lastSaveMs: number | null;
	maxSaveMs: number;
	/** 保存の遅れが始まった回数。 */
	lateCount: number;
}

/** `GET /api/collection/timing` のグループ 1 件分。値はその接続の収集を始めてからのもの。 */
export interface CollectionTimingGroup {
	groupId: number;
	groupName: string | null;
	/** 動いている構成の接続。名前は登録に無ければ `null`。 */
	connectionId: number;
	connectionName: string | null;
	periodMs: number;
	/** 「遅れた」と数える境界（周期の半分と 500 ms の短い方）。 */
	lateThresholdMs: number;
	/** 処理した回数（切断中なども含む）。 */
	recorded: number;
	/** 予定の時刻から読み始めるまでの遅れ。 */
	lastLateMs: number;
	maxLateMs: number;
	/** 境界を超えた回数。 */
	overCount: number;
	/** 遅れで記録できなかった（欠測にした）回数。 */
	skipped: number;
	/** 最大の遅れの内訳。遅れたことが無ければ `null`。 */
	maxLateBreakdown: LateBreakdown | null;
	/** 読取りの応答に掛かった時間。まだ読んでいない・読取りをしない接続は `null`。 */
	lastReadMs: number | null;
	maxReadMs: number | null;
}

export interface CollectionTimingResponse {
	running: boolean;
	/** 並びはサーバーが決める。 */
	groups: CollectionTimingGroup[];
	/** 収集していなければ `null`。 */
	save: CollectSaveStatus | null;
}

/** 収集グループごとの収集の遅れ。 */
export async function getCollectionTiming(signal?: AbortSignal): Promise<CollectionTimingResponse> {
	return httpGet<CollectionTimingResponse>('/api/collection/timing', signal);
}

/** 全タグの現在値スナップショット（`?tags=` 省略 = 全件）。 */
export async function getHubValues(): Promise<ValuesResponse> {
	return httpGet<ValuesResponse>('/api/values');
}
