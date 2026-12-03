/**
 * 見張っているタグの一覧を利用者ごとに保存する口（#1254。純粋な部分は `watchList.ts`）。
 *
 * PR #1282 のレビューで保存の周りの指摘が 3 回続いたので、継ぎはぎをやめて作り直した
 * （2026-11-22 オーナー決定）。`createSavedSetting` は使わず、`UiSettingsProvider` を直接使う
 * （`createSavedSetting` は PUT の失敗を再送せず、読みの成功の時点で操作を捨てていた: P2-1）。
 *
 * 正は「サーバーの値 + まだ確かめられていない操作」:
 * - `base`: 最後に確かめたサーバーの一覧（`null` は一度も読めていない）。
 * - `ops`: まだ確かめられていない利用者の操作（足す・外す・すべて外す）。**PUT が成功する
 *   まで捨てない**。
 * - `dead`: 消えたと確かめたタグの id。操作の列には入れない。表示から外し、利用者の操作で
 *   PUT するついでにだけ保存の一覧から落とす（古いタグ一覧を根拠に、自動で消すための PUT は
 *   しない: P2-2）。上限（`WATCH_LIMIT`）は `dead` を除いた件数で数える。
 * - `known`: ページの全件のタグ一覧の id（`setKnownLiveIds`）。**「生きている」の根拠にだけ
 *   使い、「消えた」の根拠にはしない**（PR #1282 の 4 回目のレビュー P2。一覧に無いことは、
 *   一覧が古い・読み直しが保留中なだけかもしれない）。
 *
 * 消えたかの判定（PR #1282 の 4 回目のレビュー P2、2026-11-22 オーナー決定）: タグ ID は再利用
 * されない（`crates/banto-tags/migrations/0003_tags.sql` の `INTEGER PRIMARY KEY AUTOINCREMENT`）
 * ので、ID ごとの `GET /api/tags/{id}` が 404 なら、その ID のタグは消えたと確定してよい
 * （`checkTagIds`、ページが渡す）。以前の「一覧の最大の ID より小さく一覧に無い」の判定は、
 * 最大の ID を消したときに確かめられず、見えない削除済みの ID が 100 件の枠を占めていた。
 * - 照会するのは、`known` にも `dead` にも無い id だけ。照会中の id は重ねて照会しない（周回と
 *   表示の確かめが同じ照会を待つ）。`gone` は `dead` に入れ、二度と照会しない。`exists` は
 *   その照会を待った周回の中でだけ生きているとし、覚えない（次に `known` に無ければまた照会
 *   してよい）。それ以外の失敗は「不明」で、`dead` に入れず上限にも数える（確かめられない物を
 *   勝手に消さない）。窓は不明の id を「確かめられないタグ」の行として出し、外せるようにする。
 * - 照会の途中で dispose されたら結果を当てない。
 * - 表示（`list`）= `base`（無ければ写し）から `dead` を除き、`ops` を当てたもの。
 *
 * 周回（1 本だけ）:
 * 1. その時点の操作の数 `n` を控え、`provider.get` で読む（provider は同じキーの書き込みを
 *    待ってから読む）。
 * 2. 先頭 `n` 件の操作を、いま分かっている `dead` だけで当てる。**上限で落ちる件数が 0 なら
 *    照会を待たずに 3 へ進む**（「すべて外す」・外す・枠に収まる追加は、在否の API が無応答でも
 *    止まらない。消えたと確定した id を落とすのは「ついで」で、急がない。表示のための照会
 *    （`setKnownLiveIds`）は別に走る）。落ちる件数が 1 以上のときだけ、サーバーの値と操作で足す
 *    id のうち `known` にも `dead` にも無いものを照会し（上の「消えたかの判定」）、**全体で
 *    {@link VERIFY_BUDGET_MS} まで**待つ。期限で打ち切った id は不明のまま上限に数える。結果は 1 件ずつ届き次第
 *    `dead` に入れる（ほかの id が遅くても、確定した分は期限の判定に使う）。期限（または全件の
 *    確定）の後に、その時点の `dead` で当て直す。期限の後に届いた結果は表示だけ更新する。
 * 3. サーバーの値（壊れていれば空）から `dead` を除き、先頭 `n` 件の操作を当てる。`n === 0`
 *    なら当てず書かない（`base` = サーバーの値）。
 * 4. 結果がサーバーの値と違う（壊れた値に操作で中身ができた場合も）なら、条件付きで書く
 *    （`updateUiSetting`、tyaro/banto#786）。別のタブが間に書いて `conflict` になったら、その
 *    値に当て直す（apply は同期で、何度当ててもよい）。応答だけ失われた書き込みは送り直さず、
 *    読み直して確かめる（違う値なら当て直す）。セッションが替わったら `unauthorized` で止まる。
 *    上限があるので、操作の束はそのままでは冪等でない（99 件に「200・201 を足す → 1 を外す」を
 *    当てると 201 が上限で落ちて 99 件になり、もう一度当てると 201 が入る）。そこで、書く値に
 *    決めた当て方で上限で落とした id は、その書き込みが入った・入ったか分からないときに、操作ごとに
 *    覚え（`limitDropped`）、以後の当て直し・再送・次の周回でもその操作から外したまま当てる（上限で
 *    落ちた件数には数え続ける）。これで束は「自分の結果にもう一度当てても同じ」になり、応答の失われた
 *    書き込みの後に、一度上限で落とした id を後から足すことがない（PR #1393 のオーナーのレビュー）。
 *    conflict など確かに書かれていなかった書き込みでは覚えず、当て直しで枠が空いていれば足す。書かない
 *    当て方（照会のための見送り・同じ値）でも覚えない。
 *    上限で操作を落とす値を書くのは、書く相手の値と操作で足す id のどれもが `dead`・`known` にあるか、
 *    この周回で照会を済ませた（`verifyWithin` に渡した）ものであるときだけ。そうでなければ書かずに
 *    周回をやり直す（次の周回は最初の GET で上限超えになり照会が走る。PR #1393 のレビュー）。
 * 5. 成功したら `base` を結果にし、先頭 `n` 件の操作を捨て、写しを書く。`known` があれば、一覧に
 *    新しく見えた id の表示のための照会を待たずに走らせる（保存はしない）。周回の間に来た操作が
 *    残っていれば、すぐ次の周回。サーバーの値に当てて上限で落ちた件数は `onChange` で渡す
 *    （上限の最終の判定はここだけ。`apply` の手元の判定は仮で、知らせない。操作は成功の
 *    ときだけ捨てるので、同じ操作の上限超えを二度知らせない）。
 * 6. 失敗したら操作は残す。`unauthorized`・`forbidden`、または持ち主が替わったら `blocked` で
 *    止める（自動で再送しない、写しも書かない）。それ以外は {@link RETRY_BASE_MS} から倍々に
 *    {@link RETRY_MAX_MS} を上限に待って再送する（ページが隠れている間は待つ）。新しい操作・
 *    `retryNow()`（config_changed・窓の「今すぐ再試行」）は待ちを打ち切ってすぐ周回する。
 *
 * 操作は当て直しても同じ結果になる（足すは重複を足さず、上限で落とした id は覚えて外したまま、
 * 外すは無ければ何もしない）。PUT が届いて応答だけ失われても、次の周回の GET に入っているので
 * PUT なしで確定する。別のタブが足した分も、毎回サーバーの値に当てるので消えない。
 *
 * 写し（localStorage `banto.watch.v1.<持ち主>`）: 最初の描画に使う。書くのは周回の成功の後だけ、
 * かつ持ち主が作った時点と同じときだけ。持ち主が分からなければ読まず書かない。デスクトップ版は
 * 起動ごとに origin が変わり localStorage が消えるので、本体はサーバー（`hub.watch.v1`）。
 *
 * 受け入れる残りの穴（制約）:
 * - 保存が成功する前にページを離れた操作は失われる（窓に「保存中」「保存できていません」を
 *   出して知らせる）。
 * - `clear`（すべて外す）は、書く時点の値の全部を外す。条件付きにしても、別のタブが先に足した分も外す。
 */
import {
	getSessionController,
	ProviderError,
	updateUiSetting,
	type UiSettingsProvider
} from '@banto/admin-core';
import { getUiSettings } from './banto/setup';
import {
	applyWatchOp,
	parseWatchList,
	sameWatchList,
	serializeWatchList,
	watchListKeys,
	withoutDeadInOp,
	withoutIds,
	type AddResult,
	type WatchOp
} from './watchList';

/** 周回に失敗したときの最初の待ち（倍々に延ばす）。 */
export const RETRY_BASE_MS = 2_000;
/** 待ちの上限。 */
export const RETRY_MAX_MS = 60_000;
/** 上限で落ちる操作のときに、在否の照会の全体を待つ期限（打ち切った id は不明のまま進む）。 */
export const VERIFY_BUDGET_MS = 5_000;

/**
 * 保存の状態（窓の表示に使う）。
 * - `loading`: まだ一度も読めておらず、操作も無い（表示しない。写しを表示する）。
 * - `saved`: 読めていて、操作が無い（表示しない）。
 * - `saving`: 操作があり、周回中か直後に走る（「保存中」）。
 * - `retrying`: 操作があり、直前の周回が失敗して再送を待っている（「保存できていません」）。
 * - `blocked`: ログインの失効・権限・持ち主の替わりで保存できない。自動の再送はしない。
 */
export type WatchSaveStatus = 'loading' | 'saved' | 'saving' | 'retrying' | 'blocked';

export interface WatchListChange {
	/**
	 * 周回の中で、サーバーの値に当てて上限で落ちた件数（上限の最終の判定。`apply` の戻り値の
	 * `overLimit` は仮）。ふつうは 0。
	 */
	overLimit: number;
}

/** `GET /api/tags/{id}` の結果。404 は `gone`、200 は `exists`。 */
export type TagPresence = 'exists' | 'gone';

export interface WatchListStore {
	/** 最初の描画に使う写し。無い・壊れていれば空。 */
	readonly initial: number[];
	/**
	 * 今の一覧（表示に使う。`dead` を除く）。`known` に無い id（照会の失敗・照会の前・タグ一覧の
	 * 読み直しの保留中）も含む。窓はそれを「確かめられないタグ」の行として出す。
	 */
	readonly list: number[];
	readonly status: WatchSaveStatus;
	/**
	 * 操作を今の一覧に当て、保存の周回を始める。戻り値の `list` は当てた後の `list`。戻り値の
	 * `overLimit` は手元の仮の判定で、操作は捨てない（最終の判定は周回の `onChange`）。
	 */
	apply(op: WatchOp): AddResult;
	/**
	 * 生きていると分かっている id（ページの全件のタグ一覧）。照会を省くためだけに使い、ここに
	 * 無いことを「消えた」の根拠にしない。渡すと、一覧のうちここにも `dead` にも無い id を
	 * 照会する（表示の確かめ）。これだけでは保存しない。
	 */
	setKnownLiveIds(ids: Iterable<number>): void;
	/** 周回を始め、口が手すきになるまで待つ（最初の読み込みに使う）。 */
	load(): Promise<void>;
	/** 再送の待ちを打ち切ってすぐ周回する（`blocked` のときは何もしない）。 */
	retryNow(): void;
	/** ページを離れるときに呼ぶ（以後、周回の結果を当てず知らせない）。 */
	dispose(): void;
}

export interface WatchListStoreDeps {
	provider?: UiSettingsProvider;
	storage?: () => Pick<Storage, 'getItem' | 'setItem'> | undefined;
	owner?: () => string | null;
	/** `list`・`status` が変わったときに呼ぶ。 */
	onChange?: (change: WatchListChange) => void;
	/** ページが見えているか（既定は `document.visibilityState`）。テスト用。 */
	visible?: () => boolean;
	/** 見えるようになったら呼ぶ関数を登録し、外す関数を返す。テスト用。 */
	onVisible?: (listener: () => void) => () => void;
	/**
	 * id ごとの在否の照会（`GET /api/tags/{id}`、並列の数はページ側で絞る）。結果に入れた id
	 * だけが確定（`gone` は消えた、`exists` は生きている）で、入れない id は不明（照会の失敗）。
	 * reject は全件不明として扱う。無ければ照会しない（全部不明）。`onResult` は、1 件ずつ届き
	 * 次第呼ぶ（呼ばなくてもよい。戻り値の Map も同じに扱う）。
	 */
	checkTagIds?: (
		ids: readonly number[],
		onResult?: (id: number, presence: TagPresence) => void
	) => Promise<Map<number, TagPresence>>;
}

function defaultVisible(): boolean {
	return typeof document === 'undefined' || document.visibilityState !== 'hidden';
}

function defaultOnVisible(listener: () => void): () => void {
	if (typeof document === 'undefined') return () => {};
	const handler = (): void => {
		if (document.visibilityState !== 'hidden') listener();
	};
	document.addEventListener('visibilitychange', handler);
	return () => document.removeEventListener('visibilitychange', handler);
}

function defaultOwner(): string | null {
	try {
		const snapshot = getSessionController().snapshot;
		return snapshot.status === 'active' ? snapshot.owner : null;
	} catch {
		return null;
	}
}

function defaultStorage(): Pick<Storage, 'getItem' | 'setItem'> | undefined {
	try {
		return typeof localStorage === 'undefined' ? undefined : localStorage;
	} catch {
		return undefined;
	}
}

/**
 * ログインの失効・権限の不足か。provider は `ProviderError`（`body.kind`）で reject する
 * （セッションが替わって送らなかった書き込みも `unauthorized`）。
 */
function isAuthError(error: unknown): boolean {
	if (typeof error !== 'object' || error === null) return false;
	const body = (error as { body?: { kind?: unknown } }).body;
	const kind = body?.kind ?? (error as { kind?: unknown }).kind;
	return kind === 'unauthorized' || kind === 'forbidden';
}

/**
 * 書き込みが確かに書かれなかったか（banto の `isDefiniteRefusal` と conflict）。通信の失敗・5xx・
 * `other`・`storage` は入ったか分からないので false。
 */
function isDefiniteNoWrite(error: unknown): boolean {
	if (!(error instanceof ProviderError) || error.networkFailure !== undefined) return false;
	switch (error.body.kind) {
		case 'conflict':
		case 'validation':
		case 'bad_request':
		case 'unauthorized':
		case 'forbidden':
		case 'not_found':
			return true;
		default:
			return false;
	}
}

export function createWatchListStore(deps: WatchListStoreDeps = {}): WatchListStore {
	const currentOwner = deps.owner ?? defaultOwner;
	const owner = currentOwner();
	const keys = watchListKeys(owner);
	const storage = deps.storage ?? defaultStorage;
	const provider = deps.provider ?? getUiSettings();
	const visible = deps.visible ?? defaultVisible;
	const onVisible = deps.onVisible ?? defaultOnVisible;

	function readLocal(): number[] {
		if (keys.local === undefined) return [];
		try {
			return parseWatchList(storage()?.getItem(keys.local)) ?? [];
		} catch {
			return [];
		}
	}

	function writeLocal(next: readonly number[]): void {
		if (keys.local === undefined || currentOwner() !== owner) return;
		try {
			storage()?.setItem(keys.local, serializeWatchList(next));
		} catch {
			// 写しは best-effort（本体はサーバー）。
		}
	}

	const initial = readLocal();
	let base: number[] | null = null;
	let ops: WatchOp[] = [];
	const dead = new Set<number>();
	/**
	 * 足す操作ごとの、上限で落とした id（書こうとした値で落としたもの）。以後の当て直し・再送・
	 * 次の周回でも、その操作から外したままにする（冒頭の手順 4、PR #1393 のオーナーのレビュー）。
	 */
	const limitDropped = new WeakMap<WatchOp, Set<number>>();
	/** 生きていると分かっている id（`setKnownLiveIds`）。`null` はまだ渡されていない。 */
	let known: Set<number> | null = null;
	/** 照会中の id と、その結果（不明は `undefined`）。同じ id の照会を重ねない。 */
	const inflight = new Map<number, Promise<TagPresence | undefined>>();
	let list: number[] = [...initial];
	let lastError: null | 'read' | 'write' | 'auth' = null;
	let disposed = false;
	/** 走っている周回の列（1 本だけ）。 */
	let running: Promise<void> | null = null;
	/** 周回の途中で `kick` された（終わったらもう一度回る）。 */
	let again = false;
	let retryDelay = RETRY_BASE_MS;
	let retryTimer: ReturnType<typeof setTimeout> | null = null;
	let stopWaitingVisible: (() => void) | null = null;

	function computeList(): number[] {
		let next = withoutIds(base ?? initial, dead);
		for (const op of ops) next = applyWatchOp(next, opToApply(op)).list;
		return next;
	}

	function notify(overLimit = 0): void {
		if (disposed) return;
		list = computeList();
		deps.onChange?.({ overLimit });
	}

	/**
	 * `ids` のうち `known` にも `dead` にも無いものの在否を確かめ、`gone` を `dead` に足す
	 * （冒頭「消えたかの判定」）。照会中の id は新しく照会せず、その結果を待つ。戻り値は、この
	 * 呼び出しで `dead` が増えたか。dispose の後は結果を当てない。
	 */
	async function verify(ids: Iterable<number>): Promise<void> {
		const check = deps.checkTagIds;
		if (check === undefined) return;
		const targets = [...new Set(ids)].filter((id) => !dead.has(id) && !known?.has(id));
		const fresh = targets.filter((id) => !inflight.has(id));
		if (fresh.length > 0) {
			// 1 件ごとの結果は届き次第 `dead` に入れる（ほかの id の照会が遅くても、先に確定した
			// 結果は期限の判定に使える。PR #1282 の 5 回目のレビュー P2）。
			const settlers = new Map<number, (presence: TagPresence | undefined) => void>();
			for (const id of fresh) {
				const one = new Promise<TagPresence | undefined>((resolve) => {
					settlers.set(id, resolve);
				});
				inflight.set(id, one);
				void one.finally(() => {
					if (inflight.get(id) === one) inflight.delete(id);
				});
			}
			const settle = (id: number, presence: TagPresence | undefined): void => {
				const resolve = settlers.get(id);
				if (resolve === undefined) return;
				settlers.delete(id);
				if (presence === 'gone' && !disposed && !dead.has(id)) {
					dead.add(id);
					notify();
				}
				resolve(presence);
			};
			void Promise.resolve()
				.then(() => check(fresh, settle))
				.then(
					(result) => {
						for (const id of fresh) settle(id, result.get(id));
					},
					() => {
						for (const id of fresh) settle(id, undefined);
					}
				);
		}
		await Promise.all(targets.map((id) => inflight.get(id)));
	}

	/**
	 * 在否の照会を、全体で `ms` までだけ待つ。期限で打ち切って進み、打ち切った id は不明のまま
	 * （上限に数える）。期限の後に届いた結果は `dead` に入れて表示だけ更新し、その周回の保存の
	 * 結果は変えない。
	 */
	async function verifyWithin(ids: Iterable<number>, ms: number): Promise<void> {
		const done = verify(ids);
		let timer: ReturnType<typeof setTimeout> | undefined;
		const expired = new Promise<void>((resolve) => {
			timer = setTimeout(resolve, ms);
		});
		try {
			await Promise.race([done, expired]);
		} finally {
			clearTimeout(timer);
		}
	}

	/** 当てる形の操作: 足す `ids` から `dead` と、その操作で前に上限で落とした id を除く。 */
	function opToApply(op: WatchOp): WatchOp {
		const withoutDead = withoutDeadInOp(op, dead);
		const dropped = limitDropped.get(op);
		if (withoutDead.kind !== 'add' || dropped === undefined || dropped.size === 0)
			return withoutDead;
		return { kind: 'add', ids: withoutDead.ids.filter((id) => !dropped.has(id)) };
	}

	/**
	 * サーバーの値から `dead` を除き、操作を順に当てる（上限で落ちた件数も数える）。前に上限で
	 * 落とした id（`limitDropped`）は当てず、当てる値にまだ入っていなければ上限で落ちた件数に
	 * 数える（入っていれば重複で、上限には関係ない）。`newlyDropped` は、この当て方で新しく上限で
	 * 落ちた id（書く値に決めたときだけ `limitDropped` に足す）。
	 */
	function applyPending(
		server: readonly number[],
		pending: readonly WatchOp[]
	): { list: number[]; overLimit: number; newlyDropped: Map<WatchOp, number[]> } {
		let applied = withoutIds(server, dead);
		let overLimit = 0;
		const newlyDropped = new Map<WatchOp, number[]>();
		for (const op of pending) {
			const dropped = limitDropped.get(op);
			if (dropped !== undefined) {
				for (const id of dropped) if (!dead.has(id) && !applied.includes(id)) overLimit += 1;
			}
			const target = opToApply(op);
			const result = applyWatchOp(applied, target);
			applied = result.list;
			overLimit += result.overLimit;
			if (target.kind === 'add' && result.overLimit > 0) {
				const fresh = target.ids.filter((id) => !applied.includes(id));
				if (fresh.length > 0) newlyDropped.set(op, fresh);
			}
		}
		return { list: applied, overLimit, newlyDropped };
	}

	/** 書く値に決めた当て方で落とした id を、操作ごとに覚える（以後も落としたまま）。 */
	function rememberDropped(newlyDropped: ReadonlyMap<WatchOp, readonly number[]>): void {
		for (const [op, ids] of newlyDropped) {
			let set = limitDropped.get(op);
			if (set === undefined) {
				set = new Set<number>();
				limitDropped.set(op, set);
			}
			for (const id of ids) set.add(id);
		}
	}

	function ownerChanged(): boolean {
		return currentOwner() !== owner;
	}

	function cancelRetry(): void {
		if (retryTimer !== null) clearTimeout(retryTimer);
		retryTimer = null;
		stopWaitingVisible?.();
		stopWaitingVisible = null;
	}

	function scheduleRetry(): void {
		cancelRetry();
		if (disposed) return;
		const delay = retryDelay;
		retryDelay = Math.min(retryDelay * 2, RETRY_MAX_MS);
		retryTimer = setTimeout(() => {
			retryTimer = null;
			kick();
		}, delay);
	}

	/** 待ちを打ち切って周回する。周回中なら、終わった後にもう一度回る。 */
	function kick(): void {
		cancelRetry();
		if (disposed || lastError === 'auth') return;
		if (running !== null) {
			again = true;
			return;
		}
		if (!visible()) {
			stopWaitingVisible = onVisible(() => kick());
			return;
		}
		running = loop().finally(() => {
			running = null;
		});
	}

	async function loop(): Promise<void> {
		for (;;) {
			again = false;
			const ok = await syncOnce();
			if (disposed) return;
			if (!ok) {
				if (lastError === 'auth') return;
				if (again) continue;
				// 読めていて操作も無い（config_changed の読み直しの失敗）なら、待って読み直さない。
				if (base !== null && ops.length === 0) return;
				scheduleRetry();
				return;
			}
			if (ops.length === 0 && !again) return;
		}
	}

	function fail(error: unknown, kind: 'read' | 'write'): false {
		if (disposed) return false;
		lastError = isAuthError(error) || ownerChanged() ? 'auth' : kind;
		notify();
		return false;
	}

	async function syncOnce(): Promise<boolean> {
		const n = ops.length;
		const pending = ops.slice(0, n);
		let raw: string | null;
		try {
			raw = (await provider.get(keys.setting)).value;
		} catch (error) {
			return fail(error, 'read');
		}
		if (disposed) return false;
		if (ownerChanged()) return fail(null, 'read');
		const parsed = parseWatchList(raw);
		const server = parsed ?? [];
		let next = server;
		let overLimit = 0;
		// この周回で照会を済ませた（verifyWithin に渡した）id。呼ばなかった周回は空のまま。
		const verifiedThisCycle = new Set<number>();
		if (n > 0) {
			const candidates = [...server];
			for (const op of pending) if (op.kind === 'add') candidates.push(...op.ids);
			let applied = applyPending(server, pending);
			// 上限で落ちる操作があるときだけ、消えたかの確定を待つ（冒頭の手順 2）。落ちないなら
			// 照会を待たない（「すべて外す」・外す・枠に収まる追加が、照会の無応答に足止めされない）。
			if (applied.overLimit > 0 && deps.checkTagIds !== undefined) {
				for (const id of candidates) verifiedThisCycle.add(id);
				await verifyWithin(candidates, VERIFY_BUDGET_MS);
				if (disposed) return false;
				if (ownerChanged()) return fail(null, 'read');
				applied = applyPending(server, pending);
			}
			overLimit = applied.overLimit;
			next = applied.list;
			const broken = raw !== null && raw !== '' && parsed === undefined;
			if (!sameWatchList(next, server) || (broken && next.length > 0)) {
				// 条件付きで書く（tyaro/banto#786）。別のタブが間に書いて conflict になったら、
				// updateUiSetting がその値で apply をやり直す。apply は同期で、上限で落とした id は
				// 書く値に決めたときに控え（staged）、その書き込みが入った・入ったか分からないときだけ
				// 覚える（覚えた id は当てないので、自分の結果に当て直しても同じ。conflict など確かに
				// 書かれていなければ覚えず、当て直しで枠が空けば足す）。
				// 最後に呼ばれた apply の結果を控え、成功後の base・写し・知らせに使う。
				let written = applied;
				// 上限で操作を落とす値を書くのは、書く相手の値と、操作で足す id のどれもが、dead・known
				// にあるか、この周回で照会を済ませた（verifiedThisCycle）ものであるときだけ。そうでなければ
				// 書かずに周回をやり直す（やり直した周回は最初の GET で上限超えになり verifyWithin が走って
				// その id が入るので、繰り返し続けない）。
				const addedIds = new Set<number>();
				for (const op of pending) if (op.kind === 'add') for (const id of op.ids) addedIds.add(id);
				const unchecked = (id: number): boolean =>
					!verifiedThisCycle.has(id) && !dead.has(id) && !(known?.has(id) ?? false);
				let needsVerify = false;
				let staged: ReadonlyMap<WatchOp, readonly number[]> | null = null;
				// set の結果で staged を覚える・捨てる。get・remove・sessionGuard は元のまま。set は
				// 同期のうちに元の set を呼ぶ（banto は呼んだ瞬間にセッションを捕まえる。間に await を挟まない）。
				const rememberingProvider: UiSettingsProvider = {
					get: (key) => provider.get(key),
					remove: (key, options) => provider.remove(key, options),
					set: (key, value, options) => {
						const mine = staged;
						staged = null;
						const result = provider.set(key, value, options);
						return result.then(
							(r) => {
								if (mine !== null) rememberDropped(mine);
								return r;
							},
							(error: unknown) => {
								if (mine !== null && !isDefiniteNoWrite(error)) rememberDropped(mine);
								throw error;
							}
						);
					},
					...(provider.sessionGuard !== undefined
						? { sessionGuard: () => provider.sessionGuard!() }
						: {})
				};
				try {
					await updateUiSetting(rememberingProvider, keys.setting, (current) => {
						needsVerify = false;
						staged = null;
						const currentParsed = parseWatchList(current);
						const currentList = currentParsed ?? [];
						written = applyPending(currentList, pending);
						if (
							current !== null &&
							deps.checkTagIds !== undefined &&
							written.overLimit > 0 &&
							(currentList.some(unchecked) || [...addedIds].some(unchecked))
						) {
							needsVerify = true;
							return current;
						}
						const currentBroken = current !== null && current !== '' && currentParsed === undefined;
						if (
							current !== null &&
							sameWatchList(written.list, currentList) &&
							!(currentBroken && written.list.length > 0)
						) {
							return current;
						}
						// 書こうとした値で落とした id は、その書き込みが入った・入ったか分からないときに
						// 覚える（rememberingProvider）。
						staged = written.newlyDropped;
						return serializeWatchList(written.list);
					});
				} catch (error) {
					return fail(error, 'write');
				}
				if (disposed) return false;
				// base・ops・写し・知らせは変えない。次の周回の最初の GET で上限超えを見て照会を通る。
				if (needsVerify) return true;
				overLimit = written.overLimit;
				next = written.list;
			}
		}
		base = [...next];
		ops = ops.slice(n);
		lastError = null;
		retryDelay = RETRY_BASE_MS;
		writeLocal(next);
		notify(overLimit);
		// 周回で一覧が替わった後、手がかりがあれば、新しく見えた id の表示のための照会を待たずに
		// 走らせる（自動の PUT はしない。5 回目のレビュー P3）。
		if (known !== null) void verify(base);
		return true;
	}

	return {
		initial,
		get list() {
			return list;
		},
		get status(): WatchSaveStatus {
			if (lastError === 'auth') return 'blocked';
			if (ops.length === 0) return base === null ? 'loading' : 'saved';
			return lastError === null ? 'saving' : 'retrying';
		},
		apply(op) {
			if (disposed) return { list, added: 0, duplicates: 0, overLimit: 0 };
			// 手元の上限の判定は仮（操作は捨てない）。最終の判定は周回の中（冒頭の手順 5）。
			const result = applyWatchOp(list, withoutDeadInOp(op, dead));
			// 操作の無い間の失敗（読み直しの失敗）を、新しい操作の「保存できていません」にしない。
			if (ops.length === 0 && lastError !== 'auth') lastError = null;
			ops.push(op);
			notify();
			kick();
			return { ...result, list };
		},
		setKnownLiveIds(ids) {
			if (disposed) return;
			known = new Set(ids);
			// 表示の確かめ: 周回とは別に走ってよい（同じ id の照会は `verify` が重ねない）。
			void verify(list);
		},
		load() {
			kick();
			return running ?? Promise.resolve();
		},
		retryNow() {
			kick();
		},
		dispose() {
			disposed = true;
			cancelRetry();
		}
	};
}
