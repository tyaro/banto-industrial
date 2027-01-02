/**
 * 見張りの窓を OS の別ウィンドウへ出す（#1281 PR2）の、DOM・Tauri に触れない部分。
 *
 * 経路: `/tags` の dock の ⧉ → banto の `createPanelPopOut`（`#lib/banto/popOut.ts`）→ シェルの
 * `banto-tauri-panel` plugin が Hub の今の origin の `/panel/{id}` を新しい窓で開く。窓の中の
 * 画面は `routes/panel/[id]/+page.svelte`。窓には IPC が無く、Tauri の API は呼ばない。
 *
 * ここに置くのは（試験できるように）:
 * - どのパネルを別窓に出せるか（今は `watch` だけ。他のパネルには ⧉ を出さない）。
 * - パネルの窓がどの画面を描くか（`panelWindowKind`）と、窓の題名。
 * - セッションの状態から、窓が描くものを決める（`panelWindowGate`。ログイン画面へは飛ばさず案内だけ）。
 * - 出した id の記憶（localStorage。メインの窓が先に閉じても、次の起動で dock に戻すため、#1013）。
 * - dock の配置の保存の結果を、`restore` が返す「保存済み」の約束にする（`createLayoutSaveWatch`、#1019）。
 *   banto の admin-template の同名の部品と同じ働き（admin-core は import しない決まりなので、各アプリが持つ）。
 */

/** 別窓に出せるパネルの id（plugin が受ける文字は ASCII の英数・`-`・`_`、64 文字まで）。 */
export const POP_OUT_PANEL_IDS: readonly string[] = ['watch'];

/** 見張りの窓の題名（dock のタブ・窓のタイトル・`<title>` で同じ文字にする）。 */
export const WATCH_PANEL_TITLE = '見張り';

/** 別窓に出せるパネルか。他のパネルは dock の caps の `popOut: false` で ⧉ を出さない（banto v11.1.0、tyaro/banto#1127）。 */
export function canPopOutPanel(id: string): boolean {
	return POP_OUT_PANEL_IDS.includes(id);
}

/** パネルの窓が描くもの。 */
export type PanelWindowKind = 'watch' | 'unknown';

export function panelWindowKind(id: string): PanelWindowKind {
	return id === 'watch' ? 'watch' : 'unknown';
}

/** 窓の題名（`<title>`）。知らない id は id をそのまま出す。 */
export function panelWindowTitle(id: string): string {
	return panelWindowKind(id) === 'watch' ? WATCH_PANEL_TITLE : id;
}

/** パネルの窓のセッションの確かめの結果。 */
export type PanelAuthState =
	'checking' | 'ok' | 'passwordChange' | 'unauthenticated' | 'unverified';

/** 窓の本文の決め。`unknown` の id はセッションに関わらず「使えません」だけ出す。 */
export type PanelWindowGate =
	'checking' | 'login-required' | 'password-change' | 'unverified' | 'unknown-panel' | 'watch';

/**
 * `session`: 確かめたセッションの世代（`checked`、確かめ中は `null`）と controller の今の世代
 * （`current`）。違えば `ok` でも見張りを描かない（`checking`）: 世代が動いた（開いたメインの窓の
 * ログアウト・別の利用者のログイン、tyaro/banto#1128）その描画から、前の世代で読んだ行を出さない。
 * 確かめ直し（`panelSessionAction`）が済むと、新しい世代の `WatchWindow` を空から作る。
 */
export function panelWindowGate(
	id: string,
	auth: PanelAuthState,
	session?: { checked: number | null; current: number }
): PanelWindowGate {
	if (panelWindowKind(id) === 'unknown') return 'unknown-panel';
	if (auth === 'checking') return 'checking';
	if (auth === 'unauthenticated') return 'login-required';
	if (auth === 'passwordChange') return 'password-change';
	if (auth === 'unverified') return 'unverified';
	if (session && session.checked !== session.current) return 'checking';
	return 'watch';
}

/**
 * 確かめたセッションの世代と今の世代から、窓がすることを決める。確かめ中（`null`）は触らない。
 * 世代が動いたら（失効・別の持ち主・別タブのログイン／ログアウト）、中身を外して確かめ直す。
 */
export function panelSessionAction(checked: number | null, current: number): 'keep' | 'recheck' {
	return checked !== null && checked !== current ? 'recheck' : 'keep';
}

/** 出した id の記憶（`createPanelPopOut` の `storage`）。 */
export interface PanelPopOutStorage {
	load: () => string[];
	save: (ids: string[]) => void;
}

/** 出した id を 1 つの localStorage の項目（id の JSON 配列、空なら消す）に記憶する。 */
export function panelPopOutLocalStorage(
	key: string,
	storage: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> = localStorage
): PanelPopOutStorage {
	return {
		load: () => {
			const raw = storage.getItem(key);
			if (raw === null) return [];
			const value: unknown = JSON.parse(raw);
			return Array.isArray(value) ? value.filter((id): id is string => typeof id === 'string') : [];
		},
		save: (ids) => {
			if (ids.length === 0) storage.removeItem(key);
			else storage.setItem(key, JSON.stringify(ids));
		}
	};
}

/** 出した id を覚える項目のキー（持ち主ごと。dock の配置の保存の持ち主と同じ）。 */
export function popOutStorageKey(owner: string | null): string | null {
	return owner === null ? null : `banto.popout.v1.tags:${owner}`;
}

/** `createLayoutSaveWatch()`: 「今からの配置が保存された」を待つ口。 */
export interface LayoutSaveWatch {
	/** dock の `commit` の答え（`'saved'` だけが保存済み）を、報告のたびに順に渡す。 */
	track: (outcome: Promise<string>) => void;
	/** 呼んだ後の報告が保存されたら `true` で解ける。保存されない間は保留のまま。 */
	next: () => Promise<boolean>;
}

export function createLayoutSaveWatch(): LayoutSaveWatch {
	let reports = 0;
	let waiting: { after: number; resolve: (saved: boolean) => void }[] = [];
	return {
		track: (outcome) => {
			const report = ++reports;
			void outcome.then(
				(result) => {
					if (result !== 'saved') return;
					const answered = waiting.filter((w) => w.after < report);
					waiting = waiting.filter((w) => w.after >= report);
					for (const w of answered) w.resolve(true);
				},
				() => {}
			);
		},
		next: () => {
			const after = reports;
			return new Promise<boolean>((resolve) => waiting.push({ after, resolve }));
		}
	};
}

/** 窓の中で、メインの窓での一覧の変更を取り込む間隔（ms）。窓が見えている間だけ。 */
export const PANEL_WATCH_REFRESH_MS = 5000;

/**
 * CSS の色の文字（`#rgb`・`#rrggbb`・`rgb(r, g, b)`・`rgb(r g b / a)`）を `#rrggbb` にする。窓の背景
 * （`createPanelPopOut` の `background`）用。読めない・不透明でない・範囲外は `undefined`（渡さない）。
 */
export function cssColorToHex(value: string | null | undefined): string | undefined {
	const text = (value ?? '').trim().toLowerCase();
	let m = /^#([0-9a-f]{3})$/.exec(text);
	if (m) return `#${[...m[1]].map((c) => c + c).join('')}`;
	m = /^#([0-9a-f]{6})$/.exec(text);
	if (m) return text;
	const rgb =
		/^rgba?\(\s*(\d{1,3})\s*[ ,]\s*(\d{1,3})\s*[ ,]\s*(\d{1,3})\s*(?:[,/]\s*([0-9.]+%?)\s*)?\)$/.exec(
			text
		);
	if (!rgb) return undefined;
	if (rgb[4] !== undefined) {
		const a = rgb[4].endsWith('%') ? parseFloat(rgb[4]) / 100 : parseFloat(rgb[4]);
		if (!(a >= 1)) return undefined;
	}
	const channels = [rgb[1], rgb[2], rgb[3]].map(Number);
	if (channels.some((c) => c > 255)) return undefined;
	return `#${channels.map((c) => c.toString(16).padStart(2, '0')).join('')}`;
}

/** 今のテーマの背景色（`--banto-bg`）を `#rrggbb` で。読めなければ `undefined`。 */
export function themeBackgroundHex(): string | undefined {
	if (typeof document === 'undefined') return undefined;
	return cssColorToHex(getComputedStyle(document.documentElement).getPropertyValue('--banto-bg'));
}

/** 未知の id を理由にタグ一覧を読み直す最短の間隔（ミリ秒）。 */
export const UNKNOWN_RELOAD_MIN_MS = 5000;

/**
 * 見張りの一覧にタグ一覧（registry）に無い id がある。別の窓で作られたタグかもしれないので、タグ一覧を
 * 読み直すか決める。読み直しても無い id（消されたタグ）で毎回全件を読まないよう、前に読み直したときの
 * 未知の集合に無い id が増えたときだけ、かつ最短の間隔を空けて読む。
 * 読み直すなら今の未知の集合（覚えておく分）を、要らなければ `null` を返す。
 */
export function unknownIdsToReload(input: {
	watchIds: readonly number[];
	knownIds: ReadonlySet<number>;
	lastUnknown: ReadonlySet<number>;
	lastReloadAt: number | null;
	now: number;
	minIntervalMs?: number;
}): Set<number> | null {
	const unknown = new Set(input.watchIds.filter((id) => !input.knownIds.has(id)));
	if (![...unknown].some((id) => !input.lastUnknown.has(id))) return null;
	const min = input.minIntervalMs ?? UNKNOWN_RELOAD_MIN_MS;
	if (input.lastReloadAt !== null && input.now - input.lastReloadAt < min) return null;
	return unknown;
}

/**
 * 購読が「止まっていた → 動き出した」ときだけ true。購読を止めている間（見張りが空・タグが未知）は
 * ソケットも閉じていて `config_changed`（タグの名前・単位の変更）を取り逃す。開き直しで来るのは値の
 * スナップショットだけなので、そのときタグ一覧を読み直す。最初の評価（`prevActive === null`）は
 * 起動時に読んでいるので false。
 */
export function shouldReloadOnResubscribe(prevActive: boolean | null, active: boolean): boolean {
	return prevActive === false && active;
}

/** 再開時の読み直しがまだ成功していなければ（`stale`）、走っていない（`inFlight` でない）ときに再試行する。 */
export function shouldRetryStaleReload(stale: boolean, inFlight: boolean): boolean {
	return stale && !inFlight;
}
