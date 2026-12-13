/**
 * `admin` 限定の書き込み監査閲覧クライアント（T2-4、設計 §6-3、新規作成）。
 * `apps/banto-hub/core/src/write_audit.rs`/`rest.rs` の
 * `POST /api/write-audit/list` に対応する - `auditLogAdmin.ts` とほぼ同型
 * （フィルタ/ソート/ページングつきの POST 1本）。
 */
import {
	getAuthProvider,
	ProviderError,
	type ErrorBody,
	type ListParams,
	type ListResult
} from '@banto/admin-core';
import type { HeartbeatEntry } from './heartbeat';
import { CSRF_HEADER } from './setup';

/** Mirrors `banto_hub_core::write_audit::WriteAuditEntry`（wire は camelCase）。 */
export interface WriteAuditEntry {
	id: number;
	ts: string;
	/** #1280: 書き込みの口（`rest`・`grpc`・`mcp`・`admin_ui`。0113 より前の行は `api`）。 */
	channel: 'rest' | 'grpc' | 'mcp' | 'admin_ui' | 'api' | string;
	/** #1280: 管理 UI の書き込み（`channel: 'admin_ui'`）は null。 */
	apiKeyId: number | null;
	/** #1280: 管理 UI の書き込みは null。 */
	apiKeyNameSnapshot: string | null;
	/** #713: 書込み時点のプレフィックス（古い行は null）。 */
	apiKeyPrefixSnapshot: string | null;
	tagId: number;
	externalNameSnapshot: string;
	valueRequested: number | null;
	valueRequestedText: string | null;
	action: 'write' | 'rate_limit_tripped' | string;
	result:
		| 'ok'
		| 'failed'
		| 'uncertain'
		| 'suppressed_disabled'
		| 'suppressed_rate_limited'
		| 'rejected'
		| string;
	detail: string | null;
	/** #1201: 呼出側が付けた突き合わせ用の ID（古い行・バッチは null）。 */
	correlationId: string | null;
	/** #1201: 要求の `on_behalf_of`。呼出側の自己申告で、Hub は確かめていない。 */
	operatorClaim: string | null;
	/** #1280: 管理 UI の書き込みの操作者（ログインなしは組み込みの `admin`）。API キーの行は null。 */
	actorUsername: string | null;
	/** #1280: 操作者の `users.id`。 */
	actorId: number | null;
	/** 記録した時点の利用者 UID。API キー、ログインなし、旧記録では null。 */
	actorUid: string | null;
	/** #1280: 認証の方式（`account`・`grant:localAdmin`）。 */
	actorKind: string | null;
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

async function httpRequest<T>(path: string, body: unknown): Promise<T> {
	const headers: Record<string, string> = { ...CSRF_HEADER, 'Content-Type': 'application/json' };
	const token = currentToken();
	if (token) headers.Authorization = `Bearer ${token}`;

	let response: Response;
	try {
		response = await fetch(path, { method: 'POST', headers, body: JSON.stringify(body) });
	} catch {
		throw new ProviderError({ kind: 'other', message: NETWORK_ERROR_MESSAGE });
	}

	if (!response.ok) {
		let parsed: unknown;
		try {
			parsed = await response.json();
		} catch {
			throw new ProviderError({
				kind: 'other',
				message: `${response.status} ${response.statusText}`
			});
		}
		if (isErrorBody(parsed)) throw new ProviderError(parsed);
		throw new ProviderError({
			kind: 'other',
			message: `${response.status} ${response.statusText}`
		});
	}

	return (await response.json()) as T;
}

/** フィルタ/ソート/ページングつきの書き込み監査読み取り（admin限定の閲覧画面用）。 */
export async function listWriteAudit(params: ListParams): Promise<ListResult<WriteAuditEntry>> {
	return httpRequest<ListResult<WriteAuditEntry>>('/api/write-audit/list', params);
}

/** `GET /api/heartbeats`（admin のセッションは生存信号のタグ全部）。 */
export async function listHeartbeats(): Promise<HeartbeatEntry[]> {
	const headers: Record<string, string> = { ...CSRF_HEADER };
	const auth = getAuthProvider() as { getToken?: () => string | null };
	const token = auth.getToken ? auth.getToken() : null;
	if (token) headers.Authorization = `Bearer ${token}`;
	let response: Response;
	try {
		response = await fetch('/api/heartbeats', { headers });
	} catch {
		throw new ProviderError({ kind: 'other', message: 'サーバーに接続できません' });
	}
	if (!response.ok) {
		let parsed: unknown;
		try {
			parsed = await response.json();
		} catch {
			throw new ProviderError({
				kind: 'other',
				message: `${response.status} ${response.statusText}`
			});
		}
		if (isErrorBody(parsed)) throw new ProviderError(parsed);
		throw new ProviderError({
			kind: 'other',
			message: `${response.status} ${response.statusText}`
		});
	}
	return (await response.json()) as HeartbeatEntry[];
}
