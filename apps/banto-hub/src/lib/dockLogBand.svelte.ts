/**
 * 低い画面では、下のログのパネル（追加パネル `log`）を下端の自動で隠す帯で始める（#1253、
 * 2026-11-21 オーナー決定。docs/hub/banto-hub-ui-improvement-proposal.md §下のログのパネル）。
 * `/tags` が使う（もとは `/monitor` と共用。#1255 段階 ③で `/monitor` は消えた）。
 *
 * 下の区画の高さは部品の決め打ち（枠の高さの 25%）なので、1280×720 や 1366×768・125%
 * （CSS で約 1093×614）の既定の配置では、`/tags` のタグ一覧に行が 1 行も出ない。
 *
 * - **既定の配置を部品が作ったときだけ**当てる: 保存値が無い・使えない（最初の描画の写しが無い、
 *   provider の値が無い・壊れている・部品が採らず既定へ戻した）、または「レイアウトを既定に戻す」。
 *   利用者が変えた配置（保存値）はそのまま従い、高さで畳み直さない（幅の狭い表示とは別の扱い）。
 * - 高さは**画面（ビューポートの CSS の高さ、`innerHeight`）**で測る（枠の高さはヘッダーや
 *   ツールバーの分だけページごとに違う）。
 * - 帯にするのは部品の口 `DockState.autoHideRegion('log', { edge: 'bottom' })`（聞かずに動かす。
 *   ピンを外したのと同じ形で、元の場所を覚えるので、帯のピンで下のドッキングへ戻せる）。
 * - **既定から始めたとき**は banto の保存の口（`createDockLayoutStore`、tyaro/banto#791）の
 *   `beforeBaseline` に載せる。口は、部品が既定を実際に入れた直後（マウント時の既定、provider の値が
 *   無い・使えないときの既定）、基準を取る直前に呼ぶ。ここで直した配置が基準になり、利用者の変更と
 *   しては書かれない（前の自前の口の `holding`・`rebaseline` は要らなくなった）。
 *   - 広い表示: `dock` で同期に帯にする。
 *   - 狭い表示（部品が追加パネルを隠す）の間はログが木に無いので、部品が控えている広い配置
 *     （`layoutSnapshot()`）に帯の補正をかけ、保存の口の対象（`createThreePaneLayoutTarget`）の
 *     `hydrate` で控えを置き換える。対象は置き換えが済むまで置き換え後の配置を答えるので、口の基準は
 *     補正後の配置になる。部品が控えの既定を広い幅で測り直す（`wideIsDefault`）のは効かなくなり、
 *     左右の幅は置き換えた時点の枠の幅で測った割合のままになる（前と同じ）。
 * - **「既定に戻す」**（口は `beforeBaseline` を呼ばない）: 部品の `resetLayout` の後に帯にする。
 *   利用者の操作なので、その結果を保存する。広い表示では `dock` の変更を部品が `'user'` として
 *   知らせる。狭い表示では `restoreLayout(補正後)` で控えを置き換え（部品は復元を知らせない）、
 *   済んだ配置を保存の口の `commit(…, 'user')` へ渡す。どちらも `'reset'` の書き込み（補正前の既定）
 *   は待ちの間（500ms）に置き換わる。
 */
import { createDockState, type DockLayout, type ThreePaneViewMenuItem } from '@banto/dock-svelte';

/**
 * この高さ（CSS px）未満の画面では、既定の配置でログを帯で始める。1280×720・1366×768 の 125%
 * （614）・1280×800 では帯、1920×1080 では開く。900 はその間で、下の 25% を取っても中央に
 * 一覧の行が十分に残る高さの目安（オーナーの目安の値）。
 */
export const LOG_BAND_MAX_VIEWPORT_HEIGHT = 900;

/** 下のログのパネルの id（両ページの追加パネル）。 */
export const LOG_PANEL_ID = 'log';

/** その高さの画面で、既定の配置のログを帯で始めるか。高さが分からない（0 以下）なら始めない。 */
export function startsLogInBand(viewportHeight: number): boolean {
	return viewportHeight > 0 && viewportHeight < LOG_BAND_MAX_VIEWPORT_HEIGHT;
}

function currentViewportHeight(): number {
	return typeof window === 'undefined' ? 0 : window.innerHeight;
}

/** ドッキング中のログを下端の帯へ移す（部品の口）。木に無ければ何もしない。移したか。 */
export function bandLogPanel(dock: {
	autoHideRegion(id: string, options?: object): boolean;
}): boolean {
	return dock.autoHideRegion(LOG_PANEL_ID, { edge: 'bottom' });
}

/**
 * 部品の既定の配置（`threePaneDockLayout` の結果）を、画面の高さで直した既定の配置。低ければ
 * ログを帯にした配置、そうでなければそのまま（ページと同じ部品の口を一時の `DockState` で使う）。
 */
export function lowScreenDefaultLayout(layout: DockLayout, viewportHeight: number): DockLayout {
	if (!startsLogInBand(viewportHeight)) return layout;
	const temp = createDockState(layout);
	return bandLogPanel(temp) ? $state.snapshot(temp.layout) : layout;
}

/** 部品（`ThreePaneDock`）の口のうち、ここで使うもの。 */
export interface LogBandPane {
	resetLayout(): Promise<string>;
	/** 保存の対象（狭い表示の間は控えた広い配置）。 */
	layoutSnapshot(): { schema: 1; panels: string[]; layout: object };
	/** 保存値を当てる（狭い表示の間は控えを置き換える）。 */
	restoreLayout(saved: unknown): Promise<{ outcome: string }>;
}

export interface LowScreenLogBandOptions {
	pane: () => LogBandPane | undefined;
	dock: { autoHideRegion(id: string, options?: object): boolean };
	/** 部品の `bind:narrow`（狭い表示を出しているか）。 */
	narrow: () => boolean;
	/**
	 * 保存の口の対象（`createThreePaneLayoutTarget` の戻り値）。狭い表示の既定の控えを、
	 * 口の基準ごと置き換えるのに使う（上の doc）。
	 */
	target: () => { hydrate(json: string): boolean };
	/** 保存の口の `commit`（狭い表示の「既定に戻す」の補正を利用者の変更として保存する）。 */
	commit: (saved: unknown, reason: 'user') => unknown;
	/** 既定は `window.innerHeight`（試験で差し替える）。 */
	viewportHeight?: () => number;
	/**
	 * 「既定に戻す」を始める直前に呼ぶ。返した関数には、部品の `resetLayout` の答えを渡す
	 * （別ウィンドウの見張りを閉じるのに使う。保存の報告より前に「保存済み」の約束を取る）。
	 */
	onResetStart?: () => (outcome: string) => void;
}

export interface LowScreenLogBand {
	/** 保存の口（`createDockLayoutStore`）の `beforeBaseline` に渡す。 */
	beforeBaseline(): void;
	/** 「表示」メニューの項目の「レイアウトを既定に戻す」を、この規則の既定に戻す形へ替える。 */
	viewItems(items: ThreePaneViewMenuItem[]): ThreePaneViewMenuItem[];
}

/** コンポーネントの初期化中に呼ぶ。 */
export function lowScreenLogBand(options: LowScreenLogBandOptions): LowScreenLogBand {
	const height = options.viewportHeight ?? currentViewportHeight;
	/** 最新の補正の世代（新しい既定・新しい「既定に戻す」で古い補正を見送る）。 */
	let generation = 0;

	/**
	 * 狭い表示で、控えた広い配置のログを帯にした保存値。補正が要らなければ `undefined`
	 * （ログが木に無い・すでに帯）。
	 */
	function bandedKept(
		pane: LogBandPane
	): { schema: 1; panels: string[]; layout: object } | undefined {
		const kept = pane.layoutSnapshot();
		const banded = lowScreenDefaultLayout(kept.layout as DockLayout, height());
		return banded === kept.layout ? undefined : { ...kept, layout: banded };
	}

	function reset(): void {
		const pane = options.pane();
		if (!pane) return;
		const gen = ++generation;
		const current = () => gen === generation && options.pane() === pane;
		void (async () => {
			const finish = options.onResetStart?.();
			const outcome = await pane.resetLayout();
			finish?.(outcome);
			if (outcome !== 'applied' || !current() || !startsLogInBand(height())) return;
			// 広い表示: 部品が `dock` の変更を `'user'` として知らせ、保存の口が書く。
			if (bandLogPanel(options.dock) || !options.narrow()) return;
			const next = bandedKept(pane);
			if (next === undefined) return;
			const result = await pane.restoreLayout(next);
			if (result.outcome !== 'applied' || !current()) return;
			options.commit(pane.layoutSnapshot(), 'user');
		})();
	}

	return {
		beforeBaseline() {
			const pane = options.pane();
			generation += 1;
			if (!pane || !startsLogInBand(height())) return;
			if (bandLogPanel(options.dock) || !options.narrow()) return;
			const next = bandedKept(pane);
			if (next !== undefined) options.target().hydrate(JSON.stringify(next));
		},
		viewItems(items) {
			return items.map((item) =>
				item.kind === 'action' && item.id === 'reset-layout'
					? { ...item, onSelect: () => reset() }
					: item
			);
		}
	};
}
