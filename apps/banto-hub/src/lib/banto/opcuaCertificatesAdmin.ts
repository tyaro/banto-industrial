/**
 * OPC UA の証明書の管理（#1017、`/api/opcua-certificates`、管理者のセッションだけ）。
 * 画面は `settings/OpcUaCertificatesPanel.svelte`、設計は
 * docs/hub/opcua-security-design.md §3.2・§3.4・§4。
 *
 * - 操作（{@link CertificateOperation}）は、確認を開いたときの値を持つ。一覧を読み直しても、
 *   送る相手は変わらない。そのときの状態（作り直しは拇印）も必ず送り、違っていれば Hub が
 *   何も変えずに断る（一覧は 10 秒ごとなので、画面だけでは間に合わない）。
 * - 応答が得られない・Hub のものと分からない 5xx は「失敗」と言い切らない（Hub は、相手が
 *   切れても操作を最後まで進める）。
 */
import { ProviderError } from '@banto/admin-core';
import { currentToken, isErrorBody, type OpcUaSettings } from './opcuaSettingsAdmin';
import type { OpcUaSavedDoubt } from './opcuaSettingsForm';
import { createSerialPoller, PollTimeoutError, type SerialPoller } from './serialPoller';
import { CSRF_HEADER } from './setup';
import { sha1Hex } from './sha1';

const BASE = '/api/opcua-certificates';

/** 取り込める大きさ（Hub の `MAX_CERTIFICATE_BYTES` と同じ）。 */
export const MAX_CERTIFICATE_BYTES = 16 * 1024;

/** 操作の応答を待つ上限。Hub は起動し直しを 30 秒まで待ってから返す。 */
const OPERATION_TIMEOUT_MS = 120_000;

export type PeerState = 'pending' | 'trusted' | 'rejected';
export type CertificateValidity =
	'valid' | 'expires_soon' | 'expired' | 'not_yet_valid' | 'unknown';

export interface CertificateSummary {
	/** SHA-1、大文字の 16 進 40 桁。 */
	thumbprint: string;
	sha256: string | null;
	/** 相手が決めた文字。{@link shownSubject} を通して出す。 */
	subject: string;
	notBefore: number | null;
	notAfter: number | null;
	validity: CertificateValidity;
}

export interface PeerCertificate extends CertificateSummary {
	state: PeerState;
	/** `false` は断った記録だけで、証明書のファイルが無い。 */
	stored: boolean;
	deniedAt: number | null;
}

export interface CertificateList {
	/** まだ無いか、読めなければ `null`。 */
	own: CertificateSummary | null;
	peers: PeerCertificate[];
}

export interface CertificateRestart {
	result: 'not_running' | 'running' | 'failed' | 'starting' | 'superseded';
	error: string | null;
}

interface CertificateChange {
	certificate: PeerCertificate | null;
	previousState: PeerState | null;
	restart: CertificateRestart | null;
}

interface CertificateRegenerated {
	previousThumbprint: string | null;
	own: CertificateSummary | null;
	restart: CertificateRestart;
}

// --- 表示 -------------------------------------------------------------------

/** 拇印を 4 桁ずつに分ける。 */
export function thumbprintGroups(thumbprint: string): string[] {
	return thumbprint.match(/.{1,4}/gu) ?? [];
}

export function formatThumbprint(thumbprint: string): string {
	return thumbprintGroups(thumbprint).join(' ');
}

const SUBJECT_LIMIT = 120;

/**
 * 相手やファイルが決めた名前を、文字としてだけ出せる形にする。制御文字・文字の向きの指定・
 * 見えない文字を `U+FFFD` に替え、空白と重ね文字の連なりを縮めて、長さを切る。
 */
export function shownSubject(subject: string): string {
	const clean = subject
		.replace(/\s+/gu, ' ')
		.replace(/[\p{Cc}\p{Cf}\p{Cs}\p{Co}\p{Default_Ignorable_Code_Point}]/gu, '\u{FFFD}')
		.replace(/(\p{M}{2})\p{M}+/gu, '$1')
		.trim();
	if (clean === '') return '（名前なし）';
	const chars = [...clean];
	return chars.length > SUBJECT_LIMIT ? chars.slice(0, SUBJECT_LIMIT - 1).join('') + '…' : clean;
}

const STATE_LABELS: Record<PeerState, string> = {
	pending: '確認待ち',
	trusted: '信頼',
	rejected: '拒否'
};

export function peerStateLabel(state: PeerState): string {
	return STATE_LABELS[state];
}

/** 有効期間の状態。期限切れかどうかは Hub の時計で見ている。 */
export function validityLabel(validity: CertificateValidity): string {
	switch (validity) {
		case 'valid':
			return '有効期間内';
		case 'expires_soon':
			return '期限まで 90 日未満';
		case 'expired':
			return '期限切れ';
		case 'not_yet_valid':
			return 'まだ有効期間の前';
		default:
			return '期限を読めません';
	}
}

/** Hub の証明書の警告。無ければ `null`。 */
export function ownCertificateWarning(validity: CertificateValidity): string | null {
	const clock = 'Hub の PC の時計がずれている可能性もあるので、先に時計を確かめてください。';
	const manual = '証明書は自動では作り直しません。';
	switch (validity) {
		case 'expires_soon':
			return `Hub の証明書の期限まで 90 日を切りました。${clock}${manual}`;
		case 'expired':
			return `Hub の証明書は期限切れです。相手に断られることがあります。${clock}${manual}`;
		case 'not_yet_valid':
			return `Hub の証明書は、まだ有効期間の前です。相手に断られることがあります。${clock}${manual}`;
		case 'unknown':
			return `Hub の証明書の期限を読めません。${manual}`;
		default:
			return null;
	}
}

/** 相手の証明書の期限の注意。無ければ `null`。 */
export function peerValidityWarning(validity: CertificateValidity): string | null {
	if (validity !== 'expired' && validity !== 'not_yet_valid') return null;
	return 'Hub の時計では有効期間の外です。この間は、信頼していても断ります。Hub と相手の時計も確かめてください。';
}

/**
 * 平文の接続が開いているときの注意。保存済みの表示が古いかもしれない間（`doubt`）は言い切らない。
 */
export function plainEndpointNotice(
	saved: OpcUaSettings | null,
	doubt: OpcUaSavedDoubt | null = null
): string | null {
	const open = (settings: OpcUaSettings | null) => !!settings?.enabled && settings.plainEndpoint;
	if (doubt?.kind === 'changed' || (doubt && (open(saved) || open(doubt.sent)))) {
		return '平文の接続が開いている可能性があります。上の OPC UA の設定を読み直して確かめてください。平文の接続は、この一覧では止められません。';
	}
	if (!open(saved)) return null;
	return '平文の接続は、この一覧では止められません。止めるには、上の「平文・匿名の接続を受ける」を外して保存します。';
}

// --- 操作と確認 ---------------------------------------------------------------

/** 確認を開いたときの対象。送るときもこの値だけを使う。 */
export type CertificateOperation =
	| {
			kind: 'trust' | 'reject' | 'delete';
			thumbprint: string;
			subject: string;
			state: PeerState;
	  }
	| {
			kind: 'import';
			bytes: Uint8Array<ArrayBuffer>;
			fileName: string;
			/** この画面で計算した拇印。 */
			thumbprint: string;
	  }
	| { kind: 'regenerate'; thumbprint: string | null };

export interface OperationConfirm {
	title: string;
	message: string;
	confirmLabel: string;
	danger: boolean;
	/** 相手が名乗った名前か、ファイル名。 */
	name: { label: string; value: string } | null;
}

const ALL_DISCONNECT = 'OPC UA サーバーが起動し直し、ほかの相手も含む全部の接続が一度切れます。';

export function operationConfirm(op: CertificateOperation): OperationConfirm {
	if (op.kind === 'regenerate') {
		return {
			title: 'Hub の証明書を作り直しますか？',
			message: [
				'拇印が変わり、すべての相手で信頼し直しが必要になります。',
				'全部の接続が切れます。OPC UA の設定が有効なら、いま止まっていても起動します。',
				`今の拇印: ${op.thumbprint ? formatThumbprint(op.thumbprint) : '読めません'}`
			].join('\n\n'),
			confirmLabel: '作り直す',
			danger: true,
			name: null
		};
	}
	if (op.kind === 'import') {
		return {
			title: 'この証明書を取り込んで信頼しますか？',
			message: [
				'取り込むと、すぐに信頼します。すでに拒否しているものも、信頼に変わります。',
				'相手の画面に出る拇印と、下の拇印を見比べましたか？ 同じときだけ信頼してください。',
				`拇印: ${formatThumbprint(op.thumbprint)}`
			].join('\n\n'),
			confirmLabel: '取り込んで信頼する',
			danger: false,
			name: {
				label: 'ファイル',
				value: `${shownSubject(op.fileName)}（${op.bytes.byteLength.toLocaleString('ja-JP')} バイト）`
			}
		};
	}
	const thumbprint = `拇印: ${formatThumbprint(op.thumbprint)}`;
	const name = { label: '相手が名乗った名前', value: shownSubject(op.subject) };
	const trusted = op.state === 'trusted';
	switch (op.kind) {
		case 'trust':
			return {
				title: 'この証明書を信頼しますか？',
				message: [
					'相手の画面に出る拇印と、下の拇印を見比べましたか？ 同じときだけ信頼してください。名前は相手が自由に決められます。',
					thumbprint
				].join('\n\n'),
				confirmLabel: '信頼する',
				danger: false,
				name
			};
		case 'reject':
			return {
				title: trusted ? '信頼をやめますか？' : 'この証明書を拒否しますか？',
				message: [
					trusted
						? `この相手はつながらなくなります。${ALL_DISCONNECT}`
						: 'この証明書の接続を断り続けます。後から信頼に変えられます。',
					thumbprint
				].join('\n\n'),
				confirmLabel: trusted ? '信頼をやめる' : '拒否する',
				danger: true,
				name
			};
		case 'delete':
			return {
				title: '一覧から消しますか？',
				message: [
					...(trusted ? [`信頼も外れ、この相手はつながらなくなります。${ALL_DISCONNECT}`] : []),
					`断った記録も消え、同じ証明書がまた来ると「確認待ち」に戻ります。断ったままにするなら、消さずに「${trusted ? '信頼をやめる' : '拒否'}」を選んでください。`,
					thumbprint
				].join('\n\n'),
				confirmLabel: '消す',
				danger: true,
				name
			};
	}
}

/**
 * 確認を開いている間に、対象の状態がほかの操作で変わったか。変わっていれば、確認で示した
 * 影響（全部の接続が切れるかなど）が違うので送らない。一覧から消えたものと、まだ一覧に出て
 * いない変更は Hub が断る。
 */
export function changedWhileConfirming(
	op: CertificateOperation,
	list: CertificateList | null
): boolean {
	if (!list || op.kind === 'import') return false;
	if (op.kind === 'regenerate') return (list.own?.thumbprint ?? null) !== op.thumbprint;
	const now = list.peers.find((peer) => peer.thumbprint === op.thumbprint);
	return now !== undefined && now.state !== op.state;
}

/** 選んだファイルを読む。取り込めないと分かるものは、文つきの `Error` にする。 */
export async function prepareImport(
	file: Pick<File, 'name' | 'size' | 'arrayBuffer'>
): Promise<CertificateOperation> {
	if (file.size > MAX_CERTIFICATE_BYTES) {
		throw new Error('証明書のファイルは 16 KiB までです。取り込んでいません。');
	}
	let bytes: Uint8Array<ArrayBuffer>;
	try {
		bytes = new Uint8Array(await file.arrayBuffer());
	} catch {
		throw new Error('ファイルを読めませんでした。取り込んでいません。');
	}
	// DER の証明書は必ず SEQUENCE（0x30）で始まる。PEM の拇印を計算して見せないため、ここで断る。
	if (bytes[0] !== 0x30) {
		throw new Error(
			'DER 形式の証明書ではありません（PEM は取り込めません）。DER 形式のファイル 1 枚を選んでください。'
		);
	}
	return {
		kind: 'import',
		bytes,
		fileName: file.name,
		thumbprint: sha1Hex(bytes).toUpperCase()
	};
}

// --- 通信 -------------------------------------------------------------------

function headers(): Record<string, string> {
	const token = currentToken();
	return { ...CSRF_HEADER, ...(token ? { Authorization: `Bearer ${token}` } : {}) };
}

/** 断られた応答の文。Hub の文があればそれを使う。 */
function refusalMessage(status: number, body: unknown): string {
	if (isErrorBody(body)) return new ProviderError(body).message;
	const message = (body as { message?: unknown } | null)?.message;
	return typeof message === 'string' ? message : `Hub に断られました（${status}）`;
}

async function readFailure(response: Response): Promise<Error> {
	const body: unknown = await response.json().catch(() => null);
	return new Error(refusalMessage(response.status, body));
}

export async function listCertificates(signal?: AbortSignal): Promise<CertificateList> {
	let response: Response;
	try {
		response = await fetch(BASE, { headers: headers(), cache: 'no-store', signal });
	} catch {
		throw new Error('サーバーに接続できません');
	}
	if (!response.ok) throw await readFailure(response);
	const list = (await response.json().catch(() => null)) as CertificateList | null;
	if (!list || !Array.isArray(list.peers)) throw new Error('Hub の応答を読めません');
	return list;
}

/** Hub の証明書のファイルと、保存する名前。 */
export async function downloadOwnCertificate(): Promise<{ blob: Blob; fileName: string }> {
	let response: Response;
	try {
		response = await fetch(`${BASE}/own`, {
			headers: headers(),
			cache: 'no-store',
			signal: AbortSignal.timeout(10_000)
		});
	} catch {
		throw new Error('サーバーに接続できません');
	}
	if (!response.ok) throw await readFailure(response);
	const name = /filename="([\w.-]+)"/.exec(response.headers.get('Content-Disposition') ?? '');
	try {
		return { blob: await response.blob(), fileName: name?.[1] ?? 'banto-hub-opcua.der' };
	} catch {
		throw new Error('証明書のファイルを受け取れませんでした');
	}
}

// --- 操作の結果 ---------------------------------------------------------------

/** 画面に残す結果。 */
export interface CertificateNotice {
	tone: 'ok' | 'warn' | 'error';
	lines: string[];
	/** 結果に添える拇印。 */
	thumbprint?: string;
}

const CHECK_STATUS = '上の OPC UA の状態を確かめてください。';

/** 起動し直しの結果の文。`failed` の前半は、何が済んだかを `done` で示す。 */
export function restartNotice(restart: CertificateRestart, done: string): CertificateNotice {
	switch (restart.result) {
		case 'running':
			return {
				tone: 'ok',
				lines: ['OPC UA サーバーを起動し直しました。前の接続はすべて切れています。']
			};
		case 'not_running':
			return { tone: 'ok', lines: ['OPC UA サーバーは動いていないので、起動し直していません。'] };
		case 'starting':
			return { tone: 'warn', lines: [`OPC UA サーバーを起動し直しています。${CHECK_STATUS}`] };
		case 'superseded':
			return {
				tone: 'warn',
				lines: [
					`起動を待つ間に、設定の保存や Hub の終了など別の操作が引き継ぎました。前の接続は切れています。${CHECK_STATUS}`
				]
			};
		case 'failed':
			return {
				tone: 'error',
				lines: [
					`${done}、OPC UA は止まったままです。`,
					`理由: ${restart.error || '不明'}`,
					'原因を直してから、上の OPC UA の設定をもう一度保存してください。'
				]
			};
		default:
			return { tone: 'warn', lines: [`起動し直しの結果が分かりません。${CHECK_STATUS}`] };
	}
}

/** 結果を確認できないとき。 */
function unconfirmed(detail?: string): CertificateNotice {
	return {
		tone: 'warn',
		lines: [
			'結果を確認できません。操作が済んでいることもあります。下の一覧と、上の OPC UA の状態で確かめてください。',
			...(detail ? [detail] : [])
		]
	};
}

/** 5xx のうち、本文の `error` で Hub 自身が結果を言い切っているもの。 */
const DEFINITE_FAILURES = new Set([
	'certificate_change_incomplete',
	'certificate_files_failed',
	'database_failed',
	'regenerate_unchanged',
	'regenerate_inconsistent',
	'opcua_not_ready'
]);

/** 失敗の応答を、画面に残す文にする。`body` は JSON として読めなければ `null`。 */
export function failureNotice(status: number, body: unknown): CertificateNotice {
	const { error, message, restart, currentThumbprint } = (body ?? {}) as {
		error?: unknown;
		message?: unknown;
		restart?: CertificateRestart | null;
		currentThumbprint?: unknown;
	};
	if (status >= 500 && !(typeof error === 'string' && DEFINITE_FAILURES.has(error))) {
		return unconfirmed(typeof message === 'string' ? message : undefined);
	}
	if (error === 'certificate_state_changed') {
		return {
			tone: 'warn',
			lines: [
				'確認している間に状態が変わったため、変更していません。一覧を見て、もう一度操作してください。'
			]
		};
	}
	const lines = [refusalMessage(status, body)];
	if (restart) {
		const done =
			error === 'regenerate_unchanged'
				? '前の証明書のままですが'
				: 'この証明書は信頼していませんが';
		lines.push(...restartNotice(restart, done).lines);
	}
	if (error === 'regenerate_inconsistent') {
		lines.push(
			'原因を直してから、もう一度作り直すか、今の拇印を確かめて上の OPC UA の設定を保存してください。拇印が変わっていれば、相手は信頼し直しが必要です。'
		);
		if (typeof currentThumbprint === 'string') {
			lines.push('今の拇印:');
			return { tone: 'error', lines, thumbprint: currentThumbprint };
		}
		lines.push('今の拇印は読めません。');
	}
	return { tone: 'error', lines };
}

function withRestart(
	line: string,
	restart: CertificateRestart | null,
	done: string
): CertificateNotice {
	if (!restart) return { tone: 'ok', lines: [line] };
	const notice = restartNotice(restart, done);
	// `failed` の文は済んだことも含むので、繰り返さない。
	return restart.result === 'failed' ? notice : { ...notice, lines: [line, ...notice.lines] };
}

/** 済んだ操作の結果。応答の形が違えば `null`。 */
function successNotice(op: CertificateOperation, body: unknown): CertificateNotice | null {
	if (typeof body !== 'object' || body === null) return null;
	if (op.kind === 'regenerate') {
		const done = body as CertificateRegenerated;
		if (!done.restart) return null;
		const notice = withRestart(
			'Hub の証明書を作り直しました。',
			done.restart,
			'証明書は作り直しましたが'
		);
		notice.lines.push(
			'すべての相手で、信頼し直しが必要です。',
			done.own ? '新しい拇印:' : '新しい拇印は読めませんでした。一覧で確かめてください。'
		);
		return { ...notice, thumbprint: done.own?.thumbprint };
	}
	const change = body as CertificateChange;
	if (change.certificate === undefined || change.restart === undefined) return null;
	const thumbprint = change.certificate?.thumbprint;
	if (op.kind === 'delete') {
		return withRestart(
			'一覧から消しました。同じ証明書がまた来ると「確認待ち」に出ます。',
			change.restart,
			'信頼は外しましたが'
		);
	}
	if (!thumbprint) return null;
	if (op.kind === 'reject') {
		return {
			...withRestart(
				change.previousState === 'trusted' ? '信頼をやめました。' : '拒否しました。',
				change.restart,
				'信頼は外しましたが'
			),
			thumbprint
		};
	}
	const notice = withRestart(
		'信頼しました。相手からもう一度つないでください。',
		change.restart,
		'信頼しましたが'
	);
	const warning = peerValidityWarning(change.certificate!.validity);
	if (warning) {
		notice.tone = notice.tone === 'error' ? 'error' : 'warn';
		notice.lines.push(warning);
	}
	if (op.kind === 'import' && op.thumbprint !== thumbprint) {
		notice.tone = 'warn';
		notice.lines.push(
			'取り込んだ証明書の拇印が、確認で出したものと違います。次の拇印を相手の画面と見比べてください。'
		);
	}
	return { ...notice, thumbprint };
}

function operationRequest(op: CertificateOperation): [path: string, init: RequestInit] {
	switch (op.kind) {
		case 'regenerate':
			return [
				`${BASE}/own/regenerate?expectedThumbprint=${op.thumbprint ?? 'none'}`,
				{ method: 'POST' }
			];
		case 'import':
			return [
				BASE,
				{
					method: 'POST',
					headers: { 'Content-Type': 'application/octet-stream' },
					body: op.bytes
				}
			];
		case 'delete':
			return [`${BASE}/${op.thumbprint}?expectedState=${op.state}`, { method: 'DELETE' }];
		default:
			return [`${BASE}/${op.thumbprint}/${op.kind}?expectedState=${op.state}`, { method: 'POST' }];
	}
}

/** 操作を 1 回送り、画面に残す結果を返す。例外は投げない。 */
export async function runCertificateOperation(
	op: CertificateOperation
): Promise<CertificateNotice> {
	const [path, init] = operationRequest(op);
	let response: Response;
	try {
		response = await fetch(path, {
			...init,
			headers: { ...headers(), ...(init.headers as Record<string, string> | undefined) },
			cache: 'no-store',
			signal: AbortSignal.timeout(OPERATION_TIMEOUT_MS)
		});
	} catch {
		return unconfirmed();
	}
	const body: unknown = await response.json().catch(() => null);
	if (!response.ok) return failureNotice(response.status, body);
	return successNotice(op, body) ?? unconfirmed();
}

// --- 一覧の読み直し ------------------------------------------------------------

export interface CertificateFeedOptions {
	load?: (signal: AbortSignal) => Promise<CertificateList>;
	onList: (list: CertificateList) => void;
	onError: (message: string) => void;
	/** 一覧が今のものと言えるか。普通の読み直しの間は変わらない。 */
	onCurrent?: (current: boolean) => void;
	intervalMs?: number;
	timeoutMs?: number;
}

/**
 * 一覧を 10 秒ごとに読み直す（`serialPoller.ts` の上）。画面を開いていて、見えていて、操作中で
 * ないときだけ動く。止めた回の応答は捨てるので、操作の前に始まった古い一覧は届かない。
 *
 * 読み直しを止めたとき（操作中・隠れている間）と読み込みに失敗したときは「古い」にし、その後の
 * 読み込みの成功で戻す。
 */
export class CertificateFeed {
	private poller: SerialPoller | null = null;
	private open = false;
	private hidden = false;
	private changing = false;

	constructor(private readonly options: CertificateFeedOptions) {}

	start(hidden: boolean): void {
		this.open = true;
		this.hidden = hidden;
		this.sync();
	}

	stop(): void {
		this.open = false;
		this.sync();
	}

	setHidden(hidden: boolean): void {
		this.hidden = hidden;
		this.sync();
	}

	/** 操作を送る前に `true`、結果が出たら `false`（すぐ読み直す）。 */
	setChanging(changing: boolean): void {
		this.changing = changing;
		this.sync();
	}

	private sync(): void {
		if (!this.open || this.hidden || this.changing) {
			this.poller?.stop();
			this.poller = null;
			// 止めている間に変わっていることがある。
			this.options.onCurrent?.(false);
			return;
		}
		this.poller ??= createSerialPoller({
			intervalMs: this.options.intervalMs ?? 10_000,
			timeoutMs: this.options.timeoutMs ?? 10_000,
			run: this.options.load ?? listCertificates,
			onResult: (list) => {
				this.options.onList(list);
				this.options.onCurrent?.(true);
			},
			onError: (error) => {
				this.options.onCurrent?.(false);
				this.options.onError(
					error instanceof PollTimeoutError
						? '時間内に応答がありませんでした'
						: error instanceof Error
							? error.message
							: String(error)
				);
			}
		});
	}
}
