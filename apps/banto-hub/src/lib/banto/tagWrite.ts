/**
 * 管理画面からの手動書き込みのクライアント（#1280 PR2、設計 docs/hub/hub-manual-write-design.md §4.3・§7）。
 *
 * - `GET /api/tags/{id}/write-target`: 書き込み先の確認用の情報と識別子（`target`）。
 * - `POST /api/tags/{id}/write`: `{ v, expectedTarget }`。識別子は確認のモーダルを開くときに
 *   読んだものをそのまま送り返す（サーバーが送る直前に照合する）。
 *
 * 結果の分類（§7.2）は `classifyWriteResponse` に寄せ、画面（`TagWritePanel.svelte`）は
 * 分類を描くだけにする。どの結果でも自動では送り直さない（特に `uncertain`）。
 */
import { getAuthProvider } from '@banto/admin-core';
import { actorUidFilters } from './auditLogAdmin';
import { CSRF_HEADER } from './setup';

/** `apps/banto-hub/core/src/write_target.rs` の `AdminWriteConnection`（wire は camelCase）。 */
export interface AdminWriteConnection {
	id: number;
	name: string;
	protocol: string;
	host: string | null;
	port: number | null;
	settings: Record<string, unknown>;
}

export interface AdminWriteScaling {
	rawLo: number;
	rawHi: number;
	engLo: number;
	engHi: number;
}

/** `AdminWriteTarget`。書けないとき `target` は空文字。 */
export interface AdminWriteTarget {
	tagId: number;
	tag: string;
	writable: boolean;
	reason?: string;
	target: string;
	destination: 'plc' | 'simulator' | null;
	connection: AdminWriteConnection | null;
	address: string;
	dataType: string;
	tagKind: string;
	scaling: AdminWriteScaling | null;
	stringLength: number | null;
	stringEncoding: string;
	unit: string | null;
}

/** `GET write-target` の結果。権限なし・存在なしは理由の語に直して返す。 */
export type WriteTargetFetch =
	{ kind: 'ok'; target: AdminWriteTarget } | { kind: 'error'; reason: string; message: string };

function headers(): Record<string, string> {
	const h: Record<string, string> = { ...CSRF_HEADER, 'Content-Type': 'application/json' };
	const auth = getAuthProvider() as { getToken?: () => string | null };
	const token = auth.getToken ? auth.getToken() : null;
	if (token) h.Authorization = `Bearer ${token}`;
	return h;
}

const NETWORK_ERROR_MESSAGE = 'サーバーに接続できません';

export async function fetchWriteTarget(tagId: number): Promise<WriteTargetFetch> {
	let response: Response;
	try {
		response = await fetch(`/api/tags/${tagId}/write-target`, { headers: headers() });
	} catch {
		return { kind: 'error', reason: 'network', message: NETWORK_ERROR_MESSAGE };
	}
	if (response.ok) {
		try {
			return { kind: 'ok', target: (await response.json()) as AdminWriteTarget };
		} catch {
			return {
				kind: 'error',
				reason: 'network',
				message: '応答を読み取れませんでした。少し待ってからタグを選び直してください。'
			};
		}
	}
	if (response.status === 401 || response.status === 403) {
		return { kind: 'error', reason: 'no_permission', message: reasonText('no_permission') };
	}
	if (response.status === 404) {
		return { kind: 'error', reason: 'not_found', message: reasonText('not_found') };
	}
	return {
		kind: 'error',
		reason: 'error',
		message: `${response.status} ${response.statusText}`.trim()
	};
}

/**
 * 文字列の符号化後のバイト数（UTF-8・ASCII だけ数える。ほかの符号化は画面では数えず、
 * サーバーに任せるので `null`）。`stringLength` は 16 ビットワードの数で、上限は 2 倍のバイト。
 */
export function encodedByteLength(text: string, encoding: string): number | null {
	const e = encoding.toLowerCase().replace(/[-_]/g, '');
	if (e === 'utf8' || e === 'ascii') return new TextEncoder().encode(text).length;
	return null;
}

/** 長さの超過を画面で確かめる。超えていれば文言、問題なし・確かめられないときは空。 */
export function checkStringLength(
	text: string,
	stringLength: number | null,
	encoding: string
): string {
	if (stringLength == null) return '';
	const bytes = encodedByteLength(text, encoding);
	if (bytes === null) return '';
	const max = stringLength * 2;
	return bytes > max ? `文字列が長すぎます（${bytes} バイト、最大 ${max} バイト）。` : '';
}

/** 書けないときの理由（`reason` の語 → 画面の文言、§7.1）。 */
const REASON_TEXTS: Record<string, string> = {
	not_writable: 'このタグは書き込み不可に設定されています。',
	computed_tag: '演算タグには書き込めません。',
	db_tag: 'DB タグには書き込めません。',
	tag_disabled: 'タグが無効です。',
	write_unsupported_protocol: 'この接続のプロトコルは書き込みに対応していません。',
	writes_disabled: '書き込みが停止されています（write_enabled が切れています）。',
	collection_not_running: '収集が止まっているため書き込めません。',
	settings_not_applied: '設定の反映を待っています。少し待ってからタグを選び直してください。',
	no_permission: '書き込みには編集者以上の権限が要ります。',
	not_found: 'タグが見つかりません（削除された可能性があります）。'
};

/** 一時的な理由（待てば書けるようになる）。画面は書けるようになるまで読み直す。 */
const TRANSIENT_REASONS = new Set([
	'collection_not_running',
	'writes_disabled',
	'settings_not_applied'
]);

/**
 * 書き込み先の応答が「いまは書けないが、待てば書けるようになる」ものか。収集の停止・書き込みの
 * 停止・設定の反映待ちだけが当たる。権限・存在・型・無効などの恒久的な理由や、書けるものは当たらない。
 */
export function isTransientUnwritable(target: AdminWriteTarget | null): boolean {
	return !!target && !target.writable && !!target.reason && TRANSIENT_REASONS.has(target.reason);
}

/** 一時的な理由で書けないあいだ、書き込み先を読み直す間隔（ミリ秒）。 */
export const WRITE_TARGET_RECHECK_MS = 3000;

export function reasonText(reason: string | undefined): string {
	if (!reason) return '書き込めません。';
	return REASON_TEXTS[reason] ?? `書き込めません（${reason}）。`;
}

// ---- 値の範囲（送る前の画面での確認。最後の判断はサーバーの `convert_value`） ----

const INT_RANGES: Record<string, [number, number]> = {
	i16: [-32768, 32767],
	u16: [0, 65535],
	i32: [-2147483648, 2147483647],
	u32: [0, 4294967295],
	// JS の number で正確に扱える範囲まで（それを超える値は画面から送らない）。
	i64: [-Number.MAX_SAFE_INTEGER, Number.MAX_SAFE_INTEGER],
	u64: [0, Number.MAX_SAFE_INTEGER]
};

/** 工学値 → 生値（線形。サーバーの `unscale` と同じ向き）。 */
function toRaw(value: number, scaling: AdminWriteScaling | null): number {
	if (!scaling || scaling.engHi === scaling.engLo) return value;
	return (
		scaling.rawLo +
		((value - scaling.engLo) * (scaling.rawHi - scaling.rawLo)) / (scaling.engHi - scaling.engLo)
	);
}

/** 数値の入力を確かめる。問題なければ `null`、あれば画面に出す文言。 */
export function checkNumberInput(
	text: string,
	dataType: string,
	scaling: AdminWriteScaling | null
): string | null {
	const trimmed = text.trim();
	if (trimmed === '') return '値を入力してください。';
	const value = Number(trimmed);
	if (!Number.isFinite(value)) return '数値を入力してください。';
	const range = INT_RANGES[dataType];
	if (range) {
		const raw = toRaw(value, scaling);
		if (!scaling && !Number.isInteger(value)) return '整数を入力してください。';
		// スケーリングあり: 生値は四捨五入されるので半分まで許す。
		const slack = scaling ? 0.5 : 0;
		if (raw < range[0] - slack || raw > range[1] + slack) {
			return scaling
				? `範囲外です（生値 ${range[0]}〜${range[1]} に収まる値にしてください）。`
				: `範囲外です（${range[0]}〜${range[1]}）。`;
		}
	}
	return null;
}

export function isBitType(dataType: string): boolean {
	return dataType === 'bit';
}

export function isStringType(dataType: string): boolean {
	return dataType === 'string';
}

// ---- 書き込みの送信と結果の分類（§7.2） ----

export type WriteValue = number | boolean | string;

export type WriteOutcome =
	/** 200。 */
	| { kind: 'ok'; auditId: number; correlationId?: string }
	/** 409 `write_target_changed`: 確認の後で書き込み先が変わった。何も送っていない。 */
	| { kind: 'target_changed'; auditId?: number; shapeChanged?: boolean }
	/** 502 `write_failed`: 書き込めなかった。機器に効いていない。 */
	| { kind: 'failed'; auditId?: number; detail?: string }
	/** 502 `write_uncertain`: 書けたか分からない。自動で送り直さない。 */
	| { kind: 'uncertain'; auditId?: number; detail?: string }
	/** 429・503: 上限・書き込みの停止・収集の停止。 */
	| { kind: 'limited'; code: string; message: string; auditId?: number }
	/** その他の拒否（403・404・409・422・501 など）。何も送っていない。 */
	| { kind: 'rejected'; code: string; message: string; auditId?: number }
	| { kind: 'network_error'; message: string }
	/** 500 など（502 の write_failed・write_uncertain と 503 以外の 5xx）。送った後かもしれない。 */
	| { kind: 'unknown'; message: string; auditId?: number };

const REJECTION_TEXTS: Record<string, string> = {
	not_found: 'タグが見つかりません。',
	not_writable: 'このタグは書き込み不可に設定されています。',
	tag_disabled: 'タグが無効です。',
	write_unsupported_protocol: 'この接続のプロトコルは書き込みに対応していません。',
	value_out_of_range: '値が範囲外です。',
	invalid_address: 'タグのアドレスが不正です。',
	unsupported_value_type: 'このタグの型に合わない値です。',
	rate_limited: '書き込みの回数の上限に達しました。少し待ってからやり直してください。',
	writes_disabled: '書き込みが停止されています（write_enabled が切れています）。',
	collection_not_running: '収集が止まっているため書き込めません。',
	api_key_cannot_use_admin_write: 'API キーでは管理画面の書き込みは使えません。',
	forbidden: '書き込みの権限がありません。',
	audit_write_failed: '監査の記録に失敗したため、何も送っていません。'
};

export const UNKNOWN_OUTCOME_MESSAGE =
	'サーバーの内部エラーです。書き込まれたかどうか分かりません。監査の履歴で確かめてください。';

export const UNREADABLE_RESPONSE_MESSAGE =
	'応答を読み取れませんでした。書き込まれたかどうか分かりません。監査の履歴で確かめてください。';

/** 送り先の表示（`null` は接続の無い内部タグ。機器には送らない）。 */
export function destinationText(d: AdminWriteTarget['destination']): string {
	if (d === 'simulator') return 'シミュレータ（実機には送りません）';
	if (d === null) return '内部タグ（Hub のメモリ。機器には送りません）';
	return '実機（PLC）';
}

/** スケールの表示。 */
export function scalingText(s: AdminWriteScaling | null): string {
	if (!s) return 'なし';
	return `生値 ${s.rawLo}〜${s.rawHi} ↔ 工学値 ${s.engLo}〜${s.engHi}`;
}

/** 値の検証に効く書き込み先の設定（型・スケール・文字列の長さと符号化）が変わったか。 */
export function valueShapeChanged(a: AdminWriteTarget, b: AdminWriteTarget): boolean {
	const sa = a.scaling;
	const sb = b.scaling;
	const scalingSame =
		sa === sb ||
		(!!sa &&
			!!sb &&
			sa.rawLo === sb.rawLo &&
			sa.rawHi === sb.rawHi &&
			sa.engLo === sb.engLo &&
			sa.engHi === sb.engHi);
	return (
		a.dataType !== b.dataType ||
		!scalingSame ||
		a.stringLength !== b.stringLength ||
		a.stringEncoding !== b.stringEncoding
	);
}

/** 応答（HTTP の状態と本文）を結果の種類に分ける。純関数（試験用に切り出し）。 */
export function classifyWriteResponse(status: number, body: unknown): WriteOutcome {
	const obj = (body && typeof body === 'object' ? body : {}) as Record<string, unknown>;
	const auditId = typeof obj.auditId === 'number' ? obj.auditId : undefined;
	const detail = typeof obj.detail === 'string' ? obj.detail : undefined;
	if (status >= 200 && status < 300) {
		if (obj.result === 'ok') {
			return {
				kind: 'ok',
				auditId: auditId ?? 0,
				correlationId: typeof obj.correlationId === 'string' ? obj.correlationId : undefined
			};
		}
		// 2xx なのに想定外の本文。成功とも拒否とも言えない。
		return { kind: 'unknown', message: UNREADABLE_RESPONSE_MESSAGE, auditId };
	}
	const code =
		typeof obj.error === 'string' ? obj.error : typeof obj.kind === 'string' ? obj.kind : 'error';
	if (code === 'write_target_changed') return { kind: 'target_changed', auditId };
	if (code === 'write_failed') return { kind: 'failed', auditId, detail };
	if (code === 'write_uncertain') return { kind: 'uncertain', auditId, detail };
	const message = REJECTION_TEXTS[code] ?? detail ?? `${status} ${code}`;
	if (
		status === 429 ||
		status === 503 ||
		code === 'rate_limited' ||
		code === 'writes_disabled' ||
		code === 'collection_not_running'
	) {
		return { kind: 'limited', code, message, auditId };
	}
	if (status >= 500 && status !== 503) {
		return { kind: 'unknown', message: UNKNOWN_OUTCOME_MESSAGE, auditId };
	}
	return {
		kind: 'rejected',
		code,
		message: detail && !REJECTION_TEXTS[code] ? detail : message,
		auditId
	};
}

export async function postTagWrite(
	tagId: number,
	v: WriteValue,
	expectedTarget: string
): Promise<WriteOutcome> {
	let response: Response;
	try {
		response = await fetch(`/api/tags/${tagId}/write`, {
			method: 'POST',
			headers: headers(),
			body: JSON.stringify({ v, expectedTarget })
		});
	} catch {
		// 送ったかどうかも分からないので、「送っていない」とは言わない。
		return { kind: 'network_error', message: NETWORK_ERROR_MESSAGE };
	}
	let body: unknown;
	try {
		body = await response.json();
	} catch {
		// 本文が切れた・読めない。サーバーは処理した後かもしれないので、状態に関わらず「分からない」。
		return { kind: 'unknown', message: UNREADABLE_RESPONSE_MESSAGE };
	}
	return classifyWriteResponse(response.status, body);
}

/** `uncertain` の注意（§7.2）。画面は結果の欄にこれを出す。 */
export const UNCERTAIN_CAUTION_LINES: readonly string[] = [
	'現在値は書き込みの結果ではありません。次に読めた値が送った値と同じでも、前から同じ値だった場合などがあり、この要求が効いた証拠にはなりません。',
	'結果は、設備側の応答や状態を運用の手順で確かめてください。確かめるまでは、同じ書き込みを画面からやり直さないでください。',
	'監査の記録は「結果不明」のまま残ります。'
];

/** 書き込みの口（`channel`）の表示名。 */
export function channelLabel(channel: string): string {
	switch (channel) {
		case 'admin_ui':
			return '管理画面';
		case 'rest':
			return 'REST';
		case 'grpc':
			return 'gRPC';
		case 'mcp':
			return 'MCP';
		case 'api':
			return 'API（経路不明）';
		default:
			return channel;
	}
}

/** 認証の方式（`actorKind`）の表示名。 */
export function actorKindLabel(kind: string | null): string | null {
	if (!kind) return null;
	if (kind === 'account') return 'ログイン';
	if (kind.startsWith('grant:')) return `grant（${kind.slice('grant:'.length)}）`;
	return kind;
}

/**
 * 監査の行の操作者の表示。管理画面の行は利用者（と認証の方式）、API キーの行はキーの名前。
 * どちらも無ければ `—`。
 */
export function operatorLabel(row: {
	actorUsername: string | null;
	actorKind: string | null;
	apiKeyNameSnapshot: string | null;
}): string {
	if (row.actorUsername) {
		const kind = actorKindLabel(row.actorKind);
		return kind ? `${row.actorUsername}（${kind}）` : row.actorUsername;
	}
	if (row.apiKeyNameSnapshot) return `APIキー: ${row.apiKeyNameSnapshot}`;
	return '—';
}

/** `/write-audit?tagId=<id>` の `tagId`。正の整数でなければ `null`（絞り込まない）。 */
export function parseTagIdParam(raw: string | null): number | null {
	if (raw === null || !/^\d+$/.test(raw)) return null;
	const id = Number(raw);
	return Number.isSafeInteger(id) && id > 0 ? id : null;
}

/** 監査一覧の絞り込み（結果・タグ ID・利用者 UID）。 */
export function writeAuditFilters(
	result: string,
	tagId: number | null,
	actorUid = ''
): { field: string; op: 'eq'; value: string | number }[] {
	const filters: { field: string; op: 'eq'; value: string | number }[] = [];
	if (result) filters.push({ field: 'result', op: 'eq', value: result });
	if (tagId !== null) filters.push({ field: 'tagId', op: 'eq', value: tagId });
	filters.push(...actorUidFilters(actorUid));
	return filters;
}

/** 接続の機器の振り分けの設定（例: Modbus の `unit_id`）をキー順の「キー: 値」に直す。入れ子の値は JSON。 */
export function connectionSettingsEntries(
	settings: Record<string, unknown> | null | undefined
): { key: string; value: string }[] {
	if (!settings) return [];
	return Object.keys(settings)
		.sort()
		.map((key) => {
			const v = settings[key];
			return { key, value: typeof v === 'string' ? v : (JSON.stringify(v) ?? 'null') };
		});
}

/** 書き込み先 2 つの違いを日本語の項目名で返す（設定は鍵の名前のまま）。 */
export function changedTargetFields(a: AdminWriteTarget, b: AdminWriteTarget): string[] {
	const out: string[] = [];
	const ca = a.connection;
	const cb = b.connection;
	if ((ca?.id ?? null) !== (cb?.id ?? null)) out.push('接続');
	if ((ca?.name ?? null) !== (cb?.name ?? null)) out.push('接続名');
	if ((ca?.protocol ?? null) !== (cb?.protocol ?? null)) out.push('プロトコル');
	if ((ca?.host ?? null) !== (cb?.host ?? null)) out.push('ホスト');
	if ((ca?.port ?? null) !== (cb?.port ?? null)) out.push('ポート');
	const ea = new Map(connectionSettingsEntries(ca?.settings).map((e) => [e.key, e.value]));
	const eb = new Map(connectionSettingsEntries(cb?.settings).map((e) => [e.key, e.value]));
	for (const key of [...new Set([...ea.keys(), ...eb.keys()])].sort()) {
		if (ea.get(key) !== eb.get(key)) out.push(key);
	}
	if (a.address !== b.address) out.push('番地');
	if (a.dataType !== b.dataType) out.push('型');
	if (a.destination !== b.destination) out.push('送り先');
	return out;
}
