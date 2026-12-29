import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('./setup', () => ({ CSRF_HEADER: { 'X-Banto-Client': 'banto' } }));
vi.mock('@banto/admin-core', () => ({
	getAuthProvider: () => ({ getToken: () => 'test-token' }),
	ProviderError: class ProviderError extends Error {
		constructor(body: { kind: string; message?: string }) {
			super(body.message ?? body.kind);
		}
	}
}));

import {
	CertificateFeed,
	changedWhileConfirming,
	downloadOwnCertificate,
	failureNotice,
	formatThumbprint,
	listCertificates,
	MAX_CERTIFICATE_BYTES,
	operationConfirm,
	ownCertificateWarning,
	peerValidityWarning,
	plainEndpointNotice,
	prepareImport,
	restartNotice,
	runCertificateOperation,
	shownSubject,
	type CertificateList,
	type CertificateNotice,
	type CertificateOperation,
	type CertificateRestart,
	type PeerCertificate,
	type PeerState
} from './opcuaCertificatesAdmin';

const A = 'A1B2'.repeat(10);
const B = 'C3D4'.repeat(10);

const peer = (thumbprint: string, state: PeerState, stored = true): PeerCertificate => ({
	thumbprint,
	sha256: null,
	subject: 'CN=peer',
	notBefore: 0,
	notAfter: 1,
	validity: 'valid',
	state,
	stored,
	deniedAt: null
});
const listOf = (...peers: PeerCertificate[]): CertificateList => ({ own: null, peers });
const op = (
	kind: 'trust' | 'reject' | 'delete',
	state: PeerState = 'pending'
): CertificateOperation => ({ kind, thumbprint: A, subject: 'CN=peer', state });
const text = (notice: CertificateNotice) => notice.lines.join('\n');

const respond = (status: number, body: unknown) => {
	const mock = vi.fn<typeof fetch>(
		async () => new Response(typeof body === 'string' ? body : JSON.stringify(body), { status })
	);
	vi.stubGlobal('fetch', mock);
	return mock;
};

afterEach(() => vi.unstubAllGlobals());

describe('表示', () => {
	it('拇印は 4 桁ずつ区切る', () => {
		expect(formatThumbprint(A)).toBe(Array(10).fill('A1B2').join(' '));
		expect(formatThumbprint('')).toBe('');
	});

	it('名前の制御文字・向きの指定・見えない文字を替え、改行と空白を縮める', () => {
		expect(shownSubject('CN=a\u202Eb\u2066c\u200Bd\u0007e\u3164f')).toBe(
			'CN=a\uFFFDb\uFFFDc\uFFFDd\uFFFDe\uFFFDf'
		);
		expect(shownSubject('CN=a\n\n\u2028  拇印')).toBe('CN=a 拇印');
		expect(shownSubject('e' + '\u0301'.repeat(50))).toBe('e\u0301\u0301');
		expect(shownSubject(' \n ')).toBe('（名前なし）');
		expect(shownSubject('<b>CN=x</b>')).toBe('<b>CN=x</b>');
	});

	it('長い名前は切り、サロゲートの途中では切らない', () => {
		const shown = [...shownSubject('😀'.repeat(300))];
		expect(shown).toHaveLength(120);
		expect(shown.at(-1)).toBe('…');
		expect(shown.at(-2)).toBe('😀');
	});

	it('Hub の証明書の警告は、時計と、自動で作り直さないことに触れる', () => {
		expect(ownCertificateWarning('valid')).toBeNull();
		for (const validity of ['expires_soon', 'expired', 'not_yet_valid'] as const) {
			expect(ownCertificateWarning(validity)).toContain('時計');
			expect(ownCertificateWarning(validity)).toContain('自動では作り直しません');
		}
		expect(peerValidityWarning('valid')).toBeNull();
		expect(peerValidityWarning('expired')).toContain('信頼していても断ります');
	});

	it('平文の注意は、保存済みの設定で開いているときだけ', () => {
		const saved = { enabled: true, plainEndpoint: true } as never;
		expect(plainEndpointNotice(saved)).toContain('この一覧では止められません');
		expect(plainEndpointNotice({ enabled: false, plainEndpoint: true } as never)).toBeNull();
		expect(plainEndpointNotice({ enabled: true, plainEndpoint: false } as never)).toBeNull();
		expect(plainEndpointNotice(null)).toBeNull();
	});

	it('保存済みの表示が古いかもしれない間は、平文が開いていると言い切らない', () => {
		const open = { enabled: true, plainEndpoint: true } as never;
		const closed = { enabled: true, plainEndpoint: false } as never;
		const maybe = '可能性があります';
		for (const [saved, sent] of [
			[open, closed],
			[closed, open],
			[open, open]
		]) {
			expect(plainEndpointNotice(saved, { kind: 'unconfirmed', sent })).toContain(maybe);
		}
		expect(plainEndpointNotice(closed, { kind: 'unconfirmed', sent: closed })).toBeNull();
		expect(plainEndpointNotice(closed, { kind: 'changed' })).toContain(maybe);
		expect(plainEndpointNotice(open)).not.toContain(maybe);
	});
});

describe('確認', () => {
	it('どの操作にも拇印と名前を出す', () => {
		for (const kind of ['trust', 'reject', 'delete'] as const) {
			const confirm = operationConfirm(op(kind));
			expect(confirm.message).toContain(formatThumbprint(A));
			expect(confirm.name?.value).toBe('CN=peer');
		}
		expect(operationConfirm(op('trust')).message).toContain('見比べましたか');
	});

	it('全部の接続が切れることは、信頼しているものを外すときだけ示す', () => {
		for (const kind of ['reject', 'delete'] as const) {
			expect(operationConfirm(op(kind, 'trusted')).message).toContain('全部の接続が一度切れます');
			expect(operationConfirm(op(kind, 'pending')).message).not.toContain('全部の接続');
		}
		expect(operationConfirm(op('delete')).message).toContain('「確認待ち」に戻ります');
	});

	it('作り直しは、信頼し直しと、止まっていても起動することを示す', () => {
		const { message } = operationConfirm({ kind: 'regenerate', thumbprint: A });
		expect(message).toContain('信頼し直し');
		expect(message).toContain('止まっていても起動');
		expect(message).toContain(formatThumbprint(A));
	});

	it('確認の間に状態が変わったら分かる', () => {
		expect(changedWhileConfirming(op('delete'), listOf(peer(A, 'pending')))).toBe(false);
		expect(changedWhileConfirming(op('delete'), listOf(peer(A, 'trusted')))).toBe(true);
		expect(changedWhileConfirming(op('delete'), listOf(peer(B, 'trusted')))).toBe(false);
		expect(changedWhileConfirming({ kind: 'regenerate', thumbprint: A }, listOf())).toBe(true);
	});
});

describe('取り込むファイル', () => {
	const fileOf = (bytes: number[]) =>
		new File([new Uint8Array(bytes)], 'peer.der') as Pick<File, 'name' | 'size' | 'arrayBuffer'>;

	it('大きすぎるものは読まずに断り、ちょうどの大きさは通す', async () => {
		const arrayBuffer = vi.fn(async () => new Uint8Array([0x30]).buffer);
		await expect(
			prepareImport({ name: 'x', size: MAX_CERTIFICATE_BYTES + 1, arrayBuffer })
		).rejects.toThrow('16 KiB');
		expect(arrayBuffer).not.toHaveBeenCalled();
		await expect(
			prepareImport({ name: 'x', size: MAX_CERTIFICATE_BYTES, arrayBuffer })
		).resolves.toMatchObject({ kind: 'import' });
	});

	it('空・PEM は断る', async () => {
		await expect(prepareImport(fileOf([]))).rejects.toThrow('DER');
		await expect(
			prepareImport(fileOf([...new TextEncoder().encode('-----BEGIN')]))
		).rejects.toThrow('PEM');
	});

	it('どの接続（crypto.subtle の無い http の LAN）でも、確認の窓に DER の SHA-1 を出す', async () => {
		vi.stubGlobal('crypto', {});
		const sha1 = '2E34EAA7F13A6FADF3281E342B72D9D372A9596F';
		const op = await prepareImport(fileOf([0x30, 1, 2, 3]));
		expect(op).toMatchObject({ thumbprint: sha1, fileName: 'peer.der' });
		const confirm = operationConfirm(op);
		expect(confirm.message).toContain(formatThumbprint(sha1));
		expect(confirm.message).toContain('見比べましたか');
		expect(confirm.name?.value).toBe('peer.der（4 バイト）');
	});
});

describe('起動し直しの結果', () => {
	const cases: [CertificateRestart['result'], CertificateNotice['tone'], string][] = [
		['running', 'ok', '起動し直しました'],
		['not_running', 'ok', '起動し直していません'],
		['starting', 'warn', '起動し直しています'],
		['superseded', 'warn', '別の操作が引き継ぎました'],
		['failed', 'error', '信頼は外しましたが、OPC UA は止まったままです']
	];
	it.each(cases)('%s', async (result, tone, expected) => {
		respond(200, {
			certificate: peer(A, 'rejected'),
			previousState: 'trusted',
			restart: { result, error: result === 'failed' ? 'ポートが使用中' : null }
		});
		const notice = await runCertificateOperation(op('reject', 'trusted'));
		expect(notice.tone).toBe(tone);
		expect(text(notice)).toContain(expected);
		if (result === 'failed') {
			expect(text(notice)).toContain('ポートが使用中');
			expect(text(notice)).toContain('もう一度保存');
		}
	});

	it('知らない結果は、確かめるよう出す', () => {
		const notice = restartNotice({ result: 'later' as never, error: null }, '');
		expect(notice.tone).toBe('warn');
		expect(text(notice)).toContain('確かめてください');
	});
});

describe('操作', () => {
	const changed = (state: PeerState | null, previousState: PeerState | null = 'pending') => ({
		certificate: state && peer(A, state),
		previousState,
		restart: null
	});

	it('確認したときの拇印と状態で送る', async () => {
		const mock = respond(200, changed('trusted'));
		await runCertificateOperation(op('trust'));
		await runCertificateOperation(op('reject', 'trusted'));
		await runCertificateOperation(op('delete', 'rejected'));
		await runCertificateOperation({ kind: 'regenerate', thumbprint: A });
		await runCertificateOperation({ kind: 'regenerate', thumbprint: null });
		expect(mock.mock.calls.map(([url, init]) => [init!.method, url])).toEqual([
			['POST', `/api/opcua-certificates/${A}/trust?expectedState=pending`],
			['POST', `/api/opcua-certificates/${A}/reject?expectedState=trusted`],
			['DELETE', `/api/opcua-certificates/${A}?expectedState=rejected`],
			['POST', `/api/opcua-certificates/own/regenerate?expectedThumbprint=${A}`],
			['POST', '/api/opcua-certificates/own/regenerate?expectedThumbprint=none']
		]);
		expect(mock.mock.calls[0][1]!.headers).toMatchObject({
			Authorization: 'Bearer test-token',
			'X-Banto-Client': 'banto'
		});
	});

	it('済んだことを、前の状態に合わせて出す', async () => {
		respond(200, changed('trusted'));
		expect(await runCertificateOperation(op('trust'))).toMatchObject({
			tone: 'ok',
			thumbprint: A
		});
		respond(200, changed('rejected'));
		expect(text(await runCertificateOperation(op('reject')))).toBe('拒否しました。');
		respond(200, changed(null));
		expect(text(await runCertificateOperation(op('delete')))).toContain('一覧から消しました');
	});

	it('取り込みはファイルをそのまま送り、応答の拇印を出す', async () => {
		const bytes = new Uint8Array([0x30, 1]);
		const imported = (thumbprint: string): CertificateOperation => ({
			kind: 'import',
			bytes,
			fileName: 'x.der',
			thumbprint
		});
		const mock = respond(200, changed('trusted', null));
		expect(await runCertificateOperation(imported(A))).toMatchObject({ tone: 'ok', thumbprint: A });
		expect(mock.mock.calls[0][1]!.body).toBe(bytes);

		const other = await runCertificateOperation(imported(B));
		expect(other).toMatchObject({ tone: 'warn', thumbprint: A });
		expect(text(other)).toContain('違います');
	});

	it('作り直しは新しい拇印を出す。起動に失敗しても同じ', async () => {
		respond(200, {
			previousThumbprint: A,
			own: peer(B, 'trusted'),
			restart: { result: 'failed', error: 'x' }
		});
		const notice = await runCertificateOperation({ kind: 'regenerate', thumbprint: A });
		expect(notice).toMatchObject({ tone: 'error', thumbprint: B });
		expect(text(notice)).toContain('作り直しましたが、OPC UA は止まったまま');
		expect(text(notice)).toContain('信頼し直し');
	});

	it('通信断・本文を読めない 200 と 5xx は、失敗と言い切らない', async () => {
		vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new TypeError('network')));
		const notices = [await runCertificateOperation(op('trust'))];
		for (const [status, body] of [
			[200, '<html>'],
			[200, {}],
			[502, '<html>bad gateway</html>'],
			[504, ''],
			[503, { status: 'unavailable', reason: 'hub is shutting down' }],
			[500, { error: 'internal_error', message: '操作が異常終了しました' }]
		] as const) {
			respond(status, body);
			notices.push(await runCertificateOperation(op('trust')));
		}
		for (const notice of notices) {
			expect(notice.tone).toBe('warn');
			expect(text(notice)).toContain('結果を確認できません');
		}
		expect(text(notices.at(-1)!)).toContain('異常終了');
	});
});

describe('失敗の応答', () => {
	it.each([
		[500, 'certificate_change_incomplete'],
		[500, 'certificate_files_failed'],
		[500, 'database_failed'],
		[409, 'certificate_not_stored'],
		[404, 'certificate_not_found'],
		[500, 'regenerate_unchanged'],
		[500, 'regenerate_inconsistent'],
		[503, 'opcua_not_ready'],
		[409, 'opcua_settings_invalid'],
		[413, 'certificate_too_large'],
		[422, 'invalid_certificate']
	])('%i %s はサーバーの文を使う', (status, error) => {
		const notice = failureNotice(status, { error, message: 'サーバーの文' });
		expect(notice.tone).toBe('error');
		expect(notice.lines[0]).toBe('サーバーの文');
	});

	it('確認の間に状態が変わっていたら、変更していないことを出す', () => {
		for (const extra of [{ currentState: 'trusted' }, { currentThumbprint: B }]) {
			const notice = failureNotice(409, {
				error: 'certificate_state_changed',
				message: 'サーバーの文',
				...extra
			});
			expect(notice.tone).toBe('warn');
			expect(notice.lines).toEqual([
				'確認している間に状態が変わったため、変更していません。一覧を見て、もう一度操作してください。'
			]);
		}
	});

	it('途中の失敗には起動し直しの結果を、作り直しの失敗には今の拇印を添える', () => {
		const restart = { result: 'failed', error: 'ポート' };
		expect(
			text(failureNotice(500, { error: 'certificate_change_incomplete', message: 'm', restart }))
		).toContain('信頼していませんが、OPC UA は止まったまま');
		expect(
			text(failureNotice(500, { error: 'regenerate_unchanged', message: 'm', restart }))
		).toContain('前の証明書のままですが、OPC UA は止まったまま');
		expect(
			failureNotice(500, {
				error: 'regenerate_inconsistent',
				message: 'm',
				currentThumbprint: B
			}).thumbprint
		).toBe(B);
		expect(
			text(
				failureNotice(500, {
					error: 'regenerate_inconsistent',
					message: 'm',
					currentThumbprint: null
				})
			)
		).toContain('読めません');
	});

	it('401・403 は共通の形の文、本文の無い 4xx は番号', () => {
		expect(text(failureNotice(403, { kind: 'forbidden', message: '権限がありません' }))).toBe(
			'権限がありません'
		);
		expect(text(failureNotice(401, { kind: 'unauthorized' }))).toBe('unauthorized');
		expect(text(failureNotice(400, null))).toContain('400');
	});
});

describe('読み込み', () => {
	it('一覧の形でない応答は失敗にする', async () => {
		const mock = respond(200, listOf(peer(A, 'rejected', false)));
		expect((await listCertificates()).peers[0].stored).toBe(false);
		expect(mock.mock.calls[0][1]!.cache).toBe('no-store');
		respond(200, {});
		await expect(listCertificates()).rejects.toThrow('読めません');
		respond(500, { error: 'database_failed', message: 'DB の文' });
		await expect(listCertificates()).rejects.toThrow('DB の文');
	});

	it('Hub の証明書は、応答の名前で保存する', async () => {
		vi.stubGlobal(
			'fetch',
			vi.fn(
				async () =>
					new Response(new Uint8Array([0x30]), {
						headers: { 'Content-Disposition': `attachment; filename="banto-hub-opcua-${A}.der"` }
					})
			)
		);
		const { blob, fileName } = await downloadOwnCertificate();
		expect(fileName).toBe(`banto-hub-opcua-${A}.der`);
		expect(blob.size).toBe(1);
		respond(404, { error: 'own_certificate_missing', message: 'まだありません' });
		await expect(downloadOwnCertificate()).rejects.toThrow('まだありません');
	});
});

describe('一覧の読み直し', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	/** 呼ばれた順に、あとから応答を返せる読込み。 */
	function setup() {
		const replies: ((list: CertificateList) => void)[] = [];
		const signals: AbortSignal[] = [];
		const shown: CertificateList[] = [];
		const errors: string[] = [];
		const currents: boolean[] = [];
		const feed = new CertificateFeed({
			load: (signal) => {
				signals.push(signal);
				return new Promise((resolve) => replies.push(resolve));
			},
			onList: (list) => shown.push(list),
			onError: (message) => errors.push(message),
			onCurrent: (value) => currents.push(value)
		});
		const reply = async (index: number, list: CertificateList) => {
			replies[index](list);
			await vi.advanceTimersByTimeAsync(0);
		};
		return { feed, signals, shown, errors, currents, reply };
	}
	const before = listOf(peer(A, 'pending'));
	const after = listOf(peer(A, 'trusted'));

	it('操作の前に始まった古い一覧は捨て、操作の後にすぐ読み直す', async () => {
		const { feed, signals, shown, reply } = setup();
		feed.start(false);
		feed.setChanging(true);
		expect(signals[0].aborted).toBe(true);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(signals).toHaveLength(1);

		feed.setChanging(false);
		expect(signals).toHaveLength(2);
		await reply(1, after);
		await reply(0, before);
		expect(shown).toEqual([after]);
	});

	it('操作の後は読み直せるまで古いまま。操作の前に始まった応答では戻らない', async () => {
		const { feed, currents, reply } = setup();
		feed.start(false);
		await reply(0, before);
		expect(currents.at(-1)).toBe(true);
		await vi.advanceTimersByTimeAsync(10_000);
		feed.setChanging(true);
		expect(currents.at(-1)).toBe(false);
		await reply(1, before);
		expect(currents.at(-1)).toBe(false);

		// 信頼が成功した後の読み直し。遅い間は古いまま、時間切れでも古いまま。
		feed.setChanging(false);
		await vi.advanceTimersByTimeAsync(9_999);
		expect(currents.at(-1)).toBe(false);
		await vi.advanceTimersByTimeAsync(1);
		expect(currents.at(-1)).toBe(false);
		await vi.advanceTimersByTimeAsync(10_000);
		await reply(3, after);
		expect(currents.at(-1)).toBe(true);
		feed.stop();
	});

	/** 画面と同じ順で送り、続けて一覧を読み直す。 */
	async function operate(feed: CertificateFeed, operation: CertificateOperation) {
		feed.setChanging(true);
		const notice = await runCertificateOperation(operation);
		feed.setChanging(false);
		await vi.advanceTimersByTimeAsync(0);
		return notice;
	}

	it('一覧より速い変更は画面の照合を通るが、Hub が断り、読み直した状態になる', async () => {
		let list = before;
		const shown: CertificateList[] = [];
		const currents: boolean[] = [];
		const feed = new CertificateFeed({
			load: async () => list,
			onList: (loaded) => shown.push(loaded),
			onError: () => {},
			onCurrent: (value) => currents.push(value)
		});
		feed.start(false);
		await vi.advanceTimersByTimeAsync(0);
		const asked = op('delete', 'pending');
		// 別の管理者が信頼した。画面の一覧はまだ「確認待ち」。
		list = after;
		expect(changedWhileConfirming(asked, shown.at(-1)!)).toBe(false);
		const mock = respond(409, {
			error: 'certificate_state_changed',
			message: 'm',
			currentState: 'trusted'
		});
		const notice = await operate(feed, asked);
		expect(mock.mock.calls[0][0]).toContain('expectedState=pending');
		expect(text(notice)).toContain('変更していません');
		expect(shown.at(-1)).toBe(after);
		expect(currents.at(-1)).toBe(true);
		feed.stop();
	});

	it.each([500, 504])('%i で結果不明の後に読み直しも失敗したら、古いまま', async (status) => {
		let fail = false;
		const errors: string[] = [];
		const currents: boolean[] = [];
		const feed = new CertificateFeed({
			load: async () => {
				if (fail) throw new Error('読めません');
				return before;
			},
			onList: () => {},
			onError: (message) => errors.push(message),
			onCurrent: (value) => currents.push(value)
		});
		feed.start(false);
		await vi.advanceTimersByTimeAsync(0);
		expect(currents.at(-1)).toBe(true);
		fail = true;
		respond(status, '');
		expect(text(await operate(feed, op('trust')))).toContain('結果を確認できません');
		expect(errors).toEqual(['読めません']);
		expect(currents.at(-1)).toBe(false);
		await vi.advanceTimersByTimeAsync(10_000);
		expect(currents.at(-1)).toBe(false);
		fail = false;
		await vi.advanceTimersByTimeAsync(10_000);
		expect(currents.at(-1)).toBe(true);
		feed.stop();
	});

	it('普通の読み直しの間は今のまま。読み込みの失敗で古くなり、次の成功で戻る', async () => {
		const { feed, signals, currents, reply } = setup();
		feed.start(false);
		await reply(0, before);
		await vi.advanceTimersByTimeAsync(10_000);
		expect(signals).toHaveLength(2);
		expect(currents).toEqual([true]);
		await vi.advanceTimersByTimeAsync(10_000);
		expect(currents).toEqual([true, false]);
		await vi.advanceTimersByTimeAsync(10_000);
		expect(currents).toEqual([true, false]);
		await reply(2, after);
		expect(currents).toEqual([true, false, true]);
		// 隠れている間に変わっていることがあるので、戻っても読み直せるまで古い。
		feed.setHidden(true);
		feed.setHidden(false);
		expect(currents.at(-1)).toBe(false);
		await reply(3, after);
		expect(currents.at(-1)).toBe(true);
		feed.stop();
	});

	it('10 秒ごとに、前の応答を待ってから読み直す。期限は 10 秒', async () => {
		const { feed, signals, errors, reply } = setup();
		feed.start(false);
		await vi.advanceTimersByTimeAsync(9_000);
		expect(signals).toHaveLength(1);
		await reply(0, before);
		await vi.advanceTimersByTimeAsync(9_999);
		expect(signals).toHaveLength(1);
		await vi.advanceTimersByTimeAsync(1);
		expect(signals).toHaveLength(2);
		await vi.advanceTimersByTimeAsync(10_000);
		expect(signals[1].aborted).toBe(true);
		expect(errors).toEqual(['時間内に応答がありませんでした']);
		feed.stop();
	});

	it('隠れている間は止め、戻ったらすぐ読む。離れた後の応答は届かない', async () => {
		const { feed, signals, shown, reply } = setup();
		feed.start(true);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(signals).toHaveLength(0);
		feed.setHidden(false);
		expect(signals).toHaveLength(1);
		feed.stop();
		await reply(0, before);
		// 離れた後に操作が終わっても、読み直しは再開しない。
		feed.setChanging(true);
		feed.setChanging(false);
		await vi.advanceTimersByTimeAsync(60_000);
		expect(shown).toEqual([]);
		expect(signals).toHaveLength(1);
	});
});
