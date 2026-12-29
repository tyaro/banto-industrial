/**
 * `admin` 限定の API キー管理クライアント（新規作成、T0-2 の
 * `apps/banto-hub/core/src/api_keys.rs`/`rest.rs` の `/api/api-keys/*` に
 * 対応）。`usersAdmin.ts`/`tagRegistryAdmin.ts` と同じ httpRequest 雛形を
 * 流用した HTTP 専用クライアント。
 *
 * `POST /api/api-keys` の応答に含まれる平文 `key` は **この応答限り**
 * （`apps/banto-hub/core/src/api_keys.rs` の doc comment 参照 - DB には
 * ハッシュしか保存されない）。削除は失効済みのキーだけ（#713、2026-10-29
 * オーナー決定。有効なキーは 409 で断られる）。
 *
 * T2-4（設計 §6-4）: `trippedAt`/`clearTripApiKey` は以前のレート制限で
 * トリップしたキーの状態と解除（今は新しくトリップしない） - `revoke`（不可逆）とは別の
 * 解除可能な状態（`apps/banto-hub/core/src/api_keys.rs` のモジュール doc
 * comment「トリップ」参照）。
 *
 * H10 ①（docs/improvement-plan.md、2026-08-08 オーナー決定）: `expiresAt`
 * は任意のキー有効期限（epoch ミリ秒、`null` = 無期限・既定）。認可判断
 * （401 を返すかどうか）はサーバー側（`ApiKeysService::lookup`）が行う -
 * ここで re-export する `apiKeyWarnings` はあくまで UI の「期限接近」
 * 「期限切れ」「長期未使用」バッジ表示用の純関数であり、認可には関与
 * しない。実体は `./apiKeyWarnings` に切り出してある（このファイルは
 * `@banto/admin-core` を import するため vitest の最小構成では単体
 * テストできない - 同ファイルの doc comment参照）。
 *
 * R2a-2b（docs/hub/banto-hub-ingest-design.md §5）: スコープ `ingest:#{接続 id}`
 * の組み立て・一覧の表示（今の接続名、無ければ「（削除済み #12）」）は
 * `./apiKeyScopes`（純関数、同じ理由で切り出し）に置き、ここから re-export
 * する。`GET /api/api-keys` はスコープの文字列をそのまま返す（名前の解決は
 * 画面の側）。
 */
import { getAuthProvider, ProviderError, type ErrorBody } from '@banto/admin-core';
import type { PublicationRoute } from './groupPublication.js';
import type { CertificateRestart } from './opcuaCertificatesAdmin.js';
import { CSRF_HEADER } from './setup';

export {
	apiKeyWarnings,
	EXPIRY_WARNING_THRESHOLD_MS,
	LONG_UNUSED_THRESHOLD_MS,
	type ApiKeyWarnings,
	type ApiKeyExpiryInfo
} from './apiKeyWarnings';

export {
	describeApiKeyScope,
	ingestScope,
	parseIngestScope,
	pushConnectionOptions,
	reconcileIngestSelection,
	INGEST_SCOPE_PREFIX,
	PUSH_PROTOCOL,
	type ScopeConnection
} from './apiKeyScopes';

/** Mirrors `banto_hub_core::api_keys::ApiKeySummary`（wire は camelCase）。 */
export interface ApiKeySummary {
	mode: 'published' | 'legacy';
	id: number;
	name: string;
	prefix: string;
	scopes: string[];
	createdAt: string;
	lastUsedAt: number | null;
	revokedAt: string | null;
	/** T2-4: トリップした日時（2026-12-16 より前のレート制限超過で止まったキーだけ。今は新しくトリップしない）（ISO 文字列）、未トリップは null。 */
	trippedAt: string | null;
	/** H10 ①: 任意の有効期限（epoch ミリ秒）。`null` = 無期限（既定）。 */
	expiresAt: number | null;
}

export interface CreateApiKeyInput {
	name: string;
	scopes: string[];
	/** H10 ①: 任意の有効期限（epoch ミリ秒）。省略/`null` = 無期限（既定）。 */
	expiresAt?: number | null;
}

/** Mirrors REST の `IssuedApiKeyResponse` - `key` はこの応答でしか手に入らない平文全体。 */
export interface IssuedApiKey {
	mode: 'published';
	id: number;
	name: string;
	prefix: string;
	scopes: string[];
	key: string;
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

interface HttpInit {
	signal?: AbortSignal;
	method: string;
	body?: unknown;
	/** DELETE の 204 応答を JSON パースしない（`sinkGroupsAdmin.ts` と同じ規約）。 */
	expectNoContent?: boolean;
}

async function httpRequest<T>(path: string, init: HttpInit): Promise<T> {
	const hasBody = init.body !== undefined;
	const headers: Record<string, string> = { ...CSRF_HEADER };
	if (hasBody) headers['Content-Type'] = 'application/json';
	const token = currentToken();
	if (token) headers.Authorization = `Bearer ${token}`;

	let response: Response;
	try {
		response = await fetch(path, {
			method: init.method,
			...(init.signal ? { signal: init.signal } : {}),
			headers,
			body: hasBody ? JSON.stringify(init.body) : undefined
		});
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

	if (init.expectNoContent) return undefined as T;
	return (await response.json()) as T;
}

export async function listApiKeys(signal?: AbortSignal): Promise<ApiKeySummary[]> {
	return httpRequest<ApiKeySummary[]>('/api/api-keys', { method: 'GET', signal });
}

/** 発行 - 応答の `key` はこの呼び出し限りでしか手に入らない（呼び出し側は必ずその場で表示すること）。 */
export async function createApiKey(
	input: CreateApiKeyInput,
	signal?: AbortSignal
): Promise<IssuedApiKey> {
	return httpRequest<IssuedApiKey>('/api/api-keys', { method: 'POST', body: input, signal });
}

export interface RevokedApiKey extends ApiKeySummary {
	/** OPC UA で使われていたキーの、起動し直しの結果。使われていなければ `null`、古い Hub には無い。 */
	opcuaRestart?: CertificateRestart | null;
}

/** 失効（冪等）。行は残り、`revokedAt` が立つ（物理削除は `deleteApiKey`）。 */
export async function revokeApiKey(id: number): Promise<RevokedApiKey> {
	return httpRequest<RevokedApiKey>(`/api/api-keys/${id}/revoke`, { method: 'POST' });
}

/**
 * #713: 失効済みのキーを削除する（admin のみ。有効なキーは 409）。書込み監査
 * などの記録には、キーの名前とプレフィックスが残る。
 */
export async function deleteApiKey(id: number): Promise<void> {
	await httpRequest<void>(`/api/api-keys/${id}`, { method: 'DELETE', expectNoContent: true });
}

/** T2-4: トリップ解除（冪等）。`revoke` と違い再び通常どおり使えるようになる。 */
export async function clearTripApiKey(id: number): Promise<ApiKeySummary> {
	return httpRequest<ApiKeySummary>(`/api/api-keys/${id}/clear-trip`, { method: 'POST' });
}
export interface KeyPreview {
	id: number;
	name: string;
	prefix: string;
	scopes: string[];
	retainedScopes: string[];
	expiresAt: number | null;
	revokedAt: string | null;
	trippedAt: string | null;
	expired: boolean;
	readGroupCount: number;
	readGroups: {
		groupId: number;
		connection: string;
		group: string;
		routes: PublicationRoute[];
		additionalTagCount: number;
	}[];
	writeTagCount: number;
	writeTags: { tagId: number; externalName: string; routes: PublicationRoute[] }[];
	legacyReadOnlyKeys: string[];
	writeEnabled: boolean;
	writeTargetCheckEnabled: boolean;
	expectedToken: string;
}
export function getKeyPreview(id: number, signal: AbortSignal) {
	return httpRequest<KeyPreview>('/api/api-keys/' + id + '/upgrade-preview', {
		method: 'GET',
		signal
	});
}
export function upgradeKey(preview: KeyPreview, signal: AbortSignal) {
	return httpRequest<Pick<ApiKeySummary, 'id' | 'mode' | 'scopes'>>(
		'/api/api-keys/' + preview.id + '/upgrade',
		{ method: 'POST', body: { confirm: true, expectedToken: preview.expectedToken }, signal }
	);
}
