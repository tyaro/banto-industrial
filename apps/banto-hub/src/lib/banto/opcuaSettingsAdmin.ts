/** `admin` 限定の OPC UA サーバー設定クライアント（#201）。 */
import { getAuthProvider, ProviderError, type ErrorBody } from '@banto/admin-core';
import { CSRF_HEADER } from './setup';

export interface OpcUaSettings {
	enabled: boolean;
	bind: string;
	port: number;
	endpointPath: string;
	namespaceUri: string;
	advertisedHost: string | null;
	/** 署名と暗号化（SignAndEncrypt）のエンドポイントを開く（#1017）。 */
	secureEndpoint: boolean;
	/** 署名だけ（Sign、値は暗号化されない）も開く。`secureEndpoint` のときだけ選べる。 */
	signOnlyEndpoint: boolean;
	/** 平文・匿名のエンドポイントを開く。 */
	plainEndpoint: boolean;
	/** つなぐ相手に API キーを求める。 */
	requireApiKey: boolean;
}

/**
 * 読んだ（保存した）設定と、その版（#1017）。保存では版を `If-Match` に入れ、読んだ後に
 * 別の画面や API が変えていたら断られる。
 */
export interface LoadedOpcUaSettings extends OpcUaSettings {
	revision: string;
}

/** 読んだ後に設定が変わっていて、保存していない（412 `opcua_settings_changed`）。 */
export class OpcUaSettingsChangedError extends Error {
	constructor() {
		super(
			'ほかの画面か API で OPC UA の設定が変わったため、保存していません。読み直してから、もう一度変更してください。'
		);
		this.name = 'OpcUaSettingsChangedError';
	}
}

/** 保存の応答が得られない・読めない・5xx のため、保存されたかが分からない。 */
export class OpcUaSaveUnconfirmedError extends Error {
	/** `detail` は Hub の本文の `message`（原因が分かるとき）。 */
	constructor(detail?: string) {
		super(
			'保存できたか確認できません。読み直して確かめてください。' + (detail ? `（${detail}）` : '')
		);
		this.name = 'OpcUaSaveUnconfirmedError';
	}
}

/** 版の形（小文字 16 進 64 桁）。これ以外は「版を確認できない」とする。 */
export function isOpcUaRevision(value: unknown): value is string {
	return typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
}

/** 保存の応答の本文が設定の形か。版は問わない。 */
function isOpcUaSettings(value: unknown): value is OpcUaSettings {
	if (typeof value !== 'object' || value === null) return false;
	const v = value as Record<string, unknown>;
	return (
		['enabled', 'secureEndpoint', 'signOnlyEndpoint', 'plainEndpoint', 'requireApiKey'].every(
			(key) => typeof v[key] === 'boolean'
		) &&
		['bind', 'endpointPath', 'namespaceUri'].every((key) => typeof v[key] === 'string') &&
		typeof v.port === 'number' &&
		(v.advertisedHost === null || typeof v.advertisedHost === 'string')
	);
}

const NO_REVISION_MESSAGE =
	'Hub の応答に設定の版がありません。Hub と画面の版が合っているか確かめてください。';

/**
 * listener の状態（#634、`GET /api/opcua-status`）。設定の保存（PUT）は起動の
 * 完了を待たずに返るので、起動中・起動済み・失敗（理由つき）・停止はここで見る。
 */
export type OpcUaState = 'stopped' | 'starting' | 'running' | 'failed';

export interface OpcUaStatus {
	state: OpcUaState;
	/** 起動済みのときだけ、クライアントへ案内する endpoint の URL。 */
	endpoint: string | null;
	/** 失敗のときだけ、その理由。 */
	error: string | null;
	/** この状態を作った設定の世代。保存のたびに進む。 */
	generation: number;
}

const ERROR_KINDS = new Set([
	'not_found',
	'validation',
	'unauthorized',
	'forbidden',
	'conflict',
	'storage',
	'other'
]);

export function isErrorBody(value: unknown): value is ErrorBody {
	if (typeof value !== 'object' || value === null) return false;
	const kind = (value as { kind?: unknown }).kind;
	return typeof kind === 'string' && ERROR_KINDS.has(kind);
}

export function currentToken(): string | null {
	const auth = getAuthProvider() as { getToken?: () => string | null };
	return auth.getToken ? auth.getToken() : null;
}

async function request<T>(
	method: 'GET' | 'PUT',
	path: '/api/opcua-settings' | '/api/opcua-status',
	body?: OpcUaSettings,
	signal?: AbortSignal,
	revision?: string
): Promise<T> {
	const headers: Record<string, string> = { ...CSRF_HEADER };
	if (body) headers['Content-Type'] = 'application/json';
	if (revision !== undefined) headers['If-Match'] = `"${revision}"`;
	const token = currentToken();
	if (token) headers.Authorization = `Bearer ${token}`;

	let response: Response;
	try {
		response = await fetch(path, {
			method,
			headers,
			body: body ? JSON.stringify(body) : undefined,
			cache: 'no-store',
			signal
		});
	} catch {
		if (method === 'PUT') throw new OpcUaSaveUnconfirmedError();
		throw new ProviderError({ kind: 'other', message: 'サーバーに接続できません' });
	}

	// 中継の 502/504 では Hub が保存を終えていることがある。Hub 自身の 5xx とは見分けられない。
	if (method === 'PUT' && response.status >= 500) {
		const error = (await response.json().catch(() => null)) as { message?: unknown } | null;
		const message = error?.message;
		throw new OpcUaSaveUnconfirmedError(typeof message === 'string' ? message : undefined);
	}

	if (!response.ok) {
		let error: unknown;
		try {
			error = await response.json();
		} catch {
			throw new ProviderError({
				kind: 'other',
				message: `${response.status} ${response.statusText}`
			});
		}
		if (isErrorBody(error)) throw new ProviderError(error);
		// 版の照合の応答は `{ error, message }`。
		const { error: code, message } = (error ?? {}) as { error?: unknown; message?: unknown };
		if (response.status === 412 && code === 'opcua_settings_changed') {
			throw new OpcUaSettingsChangedError();
		}
		if (typeof code === 'string' && typeof message === 'string') {
			throw new ProviderError({ kind: 'other', message });
		}
		throw new ProviderError({
			kind: 'other',
			message: `${response.status} ${response.statusText}`
		});
	}

	try {
		return (await response.json()) as T;
	} catch {
		// 本文の読み取りも `signal` で打ち切られる。
		if (method === 'PUT') throw new OpcUaSaveUnconfirmedError();
		throw new ProviderError({ kind: 'other', message: 'サーバーに接続できません' });
	}
}

export function getOpcUaSettings(): Promise<LoadedOpcUaSettings> {
	return request<LoadedOpcUaSettings>('GET', '/api/opcua-settings');
}

/**
 * 設定を保存する。サーバーは保存して listener の停止・起動を始めたらすぐ返る
 * （#634）。起動の結果は {@link getOpcUaStatus} で見る。
 * 版の形が違えば送らない（`If-Match` の無い保存はしない）。
 */
export async function saveOpcUaSettings(
	input: OpcUaSettings,
	revision: string
): Promise<LoadedOpcUaSettings> {
	if (!isOpcUaRevision(revision)) {
		throw new ProviderError({ kind: 'other', message: NO_REVISION_MESSAGE });
	}
	return request<LoadedOpcUaSettings>('PUT', '/api/opcua-settings', input, undefined, revision);
}

/**
 * 画面が持つ「読んだ版」。版は読み込み・保存に成功したときだけ進む（失敗では前のまま）。
 * 保存の結果や次の版が確認できないときは版を捨て、読み直すまで保存しない。
 * 読み込みと保存は重ねない。
 */
export class OpcUaSettingsSession {
	private revision: string | null = null;
	private loading: Promise<LoadedOpcUaSettings> | null = null;
	private saving = false;

	constructor(private readonly api = { get: getOpcUaSettings, save: saveOpcUaSettings }) {}

	/** 読み込み中なら同じ結果を返す。保存中は何もせず `null`。 */
	load(): Promise<LoadedOpcUaSettings | null> {
		if (this.saving) return Promise.resolve(null);
		this.loading ??= this.api
			.get()
			.then((loaded) => {
				if (!isOpcUaRevision(loaded?.revision)) {
					throw new ProviderError({ kind: 'other', message: NO_REVISION_MESSAGE });
				}
				this.revision = loaded.revision;
				return loaded;
			})
			.finally(() => {
				this.loading = null;
			});
		return this.loading;
	}

	/**
	 * 読んだ版で保存する。読み込み中・保存中・版を持たないときは何もせず `null`。
	 * 戻り値の版が {@link isOpcUaRevision} でなければ、保存はできたが次の版が分からない。
	 */
	async save(input: OpcUaSettings): Promise<LoadedOpcUaSettings | null> {
		if (this.saving || this.loading || this.revision === null) return null;
		this.saving = true;
		try {
			const saved = await this.api.save(input, this.revision);
			// 本文が設定の形でなければ、保存されたとも言えない。
			if (!isOpcUaSettings(saved)) throw new OpcUaSaveUnconfirmedError();
			this.revision = isOpcUaRevision(saved.revision) ? saved.revision : null;
			return saved;
		} catch (err) {
			if (err instanceof OpcUaSaveUnconfirmedError) this.revision = null;
			throw err;
		} finally {
			this.saving = false;
		}
	}
}

/** `signal` で打ち切れる（画面は期限つきで呼ぶ。`opcuaStatusPoller.ts`）。 */
export function getOpcUaStatus(signal?: AbortSignal): Promise<OpcUaStatus> {
	return request<OpcUaStatus>('GET', '/api/opcua-status', undefined, signal);
}
