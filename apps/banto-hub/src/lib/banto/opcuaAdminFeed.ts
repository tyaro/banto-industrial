/**
 * OPC UA の管理の一覧（証明書・直近の接続。#1017）に共通の、通信と読み直し。
 */
import { ProviderError } from '@banto/admin-core';
import { currentToken, isErrorBody } from './opcuaSettingsAdmin';
import { createSerialPoller, PollTimeoutError, type SerialPoller } from './serialPoller';
import { CSRF_HEADER } from './setup';

export function adminHeaders(): Record<string, string> {
	const token = currentToken();
	return { ...CSRF_HEADER, ...(token ? { Authorization: `Bearer ${token}` } : {}) };
}

/** 断られた応答の文。Hub の文があればそれを使う。 */
export function refusalMessage(status: number, body: unknown): string {
	if (isErrorBody(body)) return new ProviderError(body).message;
	const message = (body as { message?: unknown } | null)?.message;
	return typeof message === 'string' ? message : `Hub に断られました（${status}）`;
}

export async function readFailure(response: Response): Promise<Error> {
	const body: unknown = await response.json().catch(() => null);
	return new Error(refusalMessage(response.status, body));
}

/** 一覧を 1 回読む。`isList` に合わない本文は失敗にする。 */
export async function readAdminList<T>(
	path: string,
	isList: (body: Partial<T>) => boolean,
	signal?: AbortSignal
): Promise<T> {
	let response: Response;
	try {
		response = await fetch(path, { headers: adminHeaders(), cache: 'no-store', signal });
	} catch {
		throw new Error('サーバーに接続できません');
	}
	if (!response.ok) throw await readFailure(response);
	const body = (await response.json().catch(() => null)) as T | null;
	if (!body || !isList(body)) throw new Error('Hub の応答を読めません');
	return body;
}

export interface AdminFeedOptions<T> {
	load: (signal: AbortSignal) => Promise<T>;
	onList: (list: T) => void;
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
export class AdminFeed<T> {
	private poller: SerialPoller | null = null;
	private open = false;
	private hidden = false;
	private changing = false;

	constructor(private readonly options: AdminFeedOptions<T>) {}

	/** 画面が見えているかに合わせて動かす。返すのは、画面を離れるときに呼ぶ後始末。 */
	follow(page: Document): () => void {
		const onVisibility = () => this.setHidden(page.hidden);
		page.addEventListener('visibilitychange', onVisibility);
		this.start(page.hidden);
		return () => {
			page.removeEventListener('visibilitychange', onVisibility);
			this.stop();
		};
	}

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
			run: this.options.load,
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
