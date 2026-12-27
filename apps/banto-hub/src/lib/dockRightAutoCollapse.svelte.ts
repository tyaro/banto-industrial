/**
 * 中間の幅（901px 以上 1200px 未満）では、`/tags` の右（属性）を右端の自動で隠す帯へ畳む（#1199、
 * 2026-12-27 オーナー決定。docs/hub/banto-hub-ui-improvement-proposal.md §下のログのパネル）。
 * 1366×768・125%（CSS で約 1093×614）では、編集していないときも案内だけの右が場所を取り、
 * 一覧が狭くなるため。900px 以下は部品の狭い表示が受け持ち、ここでは触らない。
 *
 * - 畳むのは、右が中央と同じ横の並びの右端に普通にドッキングされて開いていて、編集中でない
 *   ときだけ。利用者が閉じた・折りたたんだ・帯にした・浮かせた・タブの組に入れた・
 *   左や上や下などへ動かした右には触らない。
 * - 編集を始めると、ページの `revealRightPane` が元の場所へ戻す。閉じるとまた畳む。
 * - 利用者が開いた（帯のピン・「属性」・「表示」）ら、中間の幅を出るまで畳まない。操作ごとに
 *   印を付けず、「ページが動かしていないのに、開いていなかった右が開いた」ことで見分ける。
 *   ページや部品が配置を替えている間（`begin`）は見分けを止める。
 * - **畳んだ・戻したことは保存しない**。部品の報告（`onLayoutCommit`）は `report` を通し、
 *   自動で畳んだ右を元へ戻した配置に直してから保存の口へ渡す。直した結果が前に渡した配置と
 *   同じなら渡さない（利用者の変更ではない）。
 * - 配置の読み込みが決着する（`loaded`）まで畳まない。先に畳むと、読んだ配置の差し替えと競合する。
 */
import { untrack } from 'svelte';
import {
	createDockState,
	threePaneSavedLayout,
	type DockLayout,
	type DockNode
} from '@banto/dock-svelte';

/** 部品の狭い表示の上限（`mobileNavStore.isNarrow` と同じ境界）。 */
export const NARROW_MAX_WIDTH = 900;
/** この幅（CSS px）未満で右を畳む。1366 の 125%（1093）では畳み、1280 では畳まない。 */
export const RIGHT_COLLAPSE_BELOW_WIDTH = 1200;

/** 右（属性）のパネルの id（部品の `THREE_PANE_IDS.right`）。 */
const RIGHT = 'right';
/** 中央（一覧）のパネルの id（部品の `THREE_PANE_IDS.center`）。 */
const CENTER = 'center';

export type WidthZone = 'narrow' | 'middle' | 'wide';

/** 画面の幅の区分。幅が分からない（0 以下）なら畳まない側（`wide`）。 */
export function widthZone(width: number): WidthZone {
	if (!(width > 0) || width >= RIGHT_COLLAPSE_BELOW_WIDTH) return 'wide';
	return width <= NARROW_MAX_WIDTH ? 'narrow' : 'middle';
}

/** 部分木に中央のパネルがあるか（タブの組の中も含む）。 */
function hasCenter(node: DockNode): boolean {
	if (node.type === 'panel') return node.id === CENTER;
	return node.children.some(hasCenter);
}

/**
 * 右が単独の区画として、中央と同じ横の並びの右端にドッキングされ、開いているか。
 * タブの組の中・折りたたみ・利用者が中央の左や上下、画面の左端や上下の端へ動かした配置は偽。
 */
export function isRightPlainlyDocked(layout: DockLayout): boolean {
	const visit = (node: DockNode | null): boolean => {
		if (node?.type !== 'split') return false;
		const last = node.children.at(-1);
		if (
			node.direction === 'row' &&
			last?.type === 'panel' &&
			last.id === RIGHT &&
			last.collapsed !== true &&
			node.children.slice(0, -1).some(hasCenter)
		) {
			return true;
		}
		return node.children.some(visit);
	};
	return visit(layout.docked);
}

/** 右が単独で帯にあるか。 */
function isRightBanded(layout: DockLayout): boolean {
	return (layout.autoHidden ?? []).some((e) => e.node.type === 'panel' && e.node.id === RIGHT);
}

/** 帯の右を元の場所へ戻した保存値。帯に無ければそのまま。 */
export function withRightRestored(saved: unknown): unknown {
	const layout = (saved as { layout?: DockLayout } | null)?.layout;
	if (!layout || !isRightBanded(layout)) return saved;
	const temp = createDockState(layout);
	return temp.restoreAutoHidden(RIGHT)
		? threePaneSavedLayout($state.snapshot(temp.layout) as DockLayout)
		: saved;
}

export interface RightAutoCollapseOptions<Reason extends string, Outcome extends string> {
	dock: {
		readonly layout: DockLayout;
		readonly flyoutPanel: string | null;
		autoHideRegion(id: string, options?: { edge: 'right' }): boolean;
		restoreAutoHidden(id: string): boolean;
		closeFlyout(): void;
	};
	/** 画面（ビューポート）の CSS の幅。 */
	width: () => number;
	/** 部品の `bind:narrow`（狭い表示を出しているか）。 */
	narrow: () => boolean;
	/** 右で編集・登録しているか。 */
	editing: () => boolean;
	/** 保存の口の `commit`。 */
	commit: (saved: unknown, reason: Reason) => Promise<Outcome>;
}

export class RightAutoCollapse<Reason extends string, Outcome extends string> {
	readonly #o: RightAutoCollapseOptions<Reason, Outcome>;
	/** 今の帯の右は、ここが畳んだものか。 */
	#ours = $state(false);
	/** 中間の幅にいる間に、利用者が右を開いた。 */
	#opened = false;
	/** 前に見たとき右が開いていたか。`undefined` = 見分けない（ページや部品が替えた直後）。 */
	#seen: boolean | undefined;
	#loaded = false;
	#busy = 0;
	#stopped = false;
	/** 保存の口へ最後に渡した配置と、その答え。 */
	#last: { json: string; outcome: Promise<Outcome> } | null = null;

	constructor(options: RightAutoCollapseOptions<Reason, Outcome>) {
		this.#o = options;
	}

	/** 自動で畳んでいるか（広い表示で。「属性」ボタンとメニューの見た目に使う）。 */
	get collapsed(): boolean {
		return this.#ours && !this.#o.narrow();
	}

	/** 今の幅・編集・配置に合わせて、畳む・戻す。 */
	step(): void {
		const { dock } = this.#o;
		const zone = widthZone(this.#o.width());
		if (zone !== 'middle') this.#opened = false;
		if (this.#stopped || !this.#loaded || this.#busy > 0 || this.#o.narrow()) {
			this.#seen = undefined;
			return;
		}
		if (this.#ours && !isRightBanded(dock.layout)) this.#ours = false;
		const docked = isRightPlainlyDocked(dock.layout);
		if (zone === 'middle' && docked && this.#seen === false) this.#opened = true;
		this.#seen = docked;
		if (zone === 'wide' && this.#ours) {
			this.#restore();
			this.#ours = false;
			this.#seen = undefined;
		} else if (zone === 'middle' && docked && !this.#opened && !this.#o.editing()) {
			this.#ours = dock.autoHideRegion(RIGHT, { edge: 'right' });
			this.#seen = !this.#ours;
		}
	}

	/** 利用者が「属性」ボタン・「表示」で、自動で畳んだ右を開く。 */
	open(): void {
		if (!this.collapsed) return;
		this.#opened = true;
		this.#restore();
		this.step();
	}

	#restore(): void {
		if (this.#o.dock.flyoutPanel === RIGHT) this.#o.dock.closeFlyout();
		this.#o.dock.restoreAutoHidden(RIGHT);
	}

	/** 配置の読み込みが決着した（成功・失敗とも）。 */
	loaded(): void {
		this.#loaded = true;
		this.#last = null;
		this.step();
	}

	/** ページや部品が配置を替え始めた。返した関数で終わりを知らせる。 */
	begin(): () => void {
		this.#busy += 1;
		this.#seen = undefined;
		let ended = false;
		return () => {
			if (ended) return;
			ended = true;
			this.#busy -= 1;
			this.step();
		};
	}

	/**
	 * `work` の間は配置を触らない。終わりは次のタスクまで待つ（部品の配置の差し替えの後、保存の口が
	 * 基準を取るのは後続のマイクロタスクなので、その後に畳む）。
	 */
	async hold<T>(work: Promise<T>): Promise<T> {
		const end = this.begin();
		try {
			return await work;
		} finally {
			setTimeout(end, 0);
		}
	}

	/** 「既定に戻す」が済んだ: 畳んだことも、利用者が開いたことも忘れる。 */
	forget(): void {
		this.#ours = false;
		this.#opened = false;
	}

	stop(): void {
		this.#stopped = true;
	}

	/** 部品の `onLayoutCommit` を受け、保存してよい配置に直して保存の口へ渡す。 */
	report(saved: unknown, reason: Reason): Promise<Outcome> {
		const value = this.#ours ? withRightRestored(saved) : saved;
		const json = JSON.stringify(value);
		if (reason !== 'reset' && this.#last?.json === json) return this.#last.outcome;
		const outcome = this.#o.commit(value, reason);
		const mine = { json, outcome };
		this.#last = mine;
		// 保存できなかった配置は、次の報告でまた渡す。
		void outcome.then((result) => {
			if (result !== 'saved' && result !== 'unchanged' && this.#last === mine) this.#last = null;
		});
		return outcome;
	}
}

/** コンポーネントの初期化中に呼ぶ（幅・編集・配置の変化で `step` を呼ぶ）。 */
export function createRightAutoCollapse<Reason extends string, Outcome extends string>(
	options: RightAutoCollapseOptions<Reason, Outcome>
): RightAutoCollapse<Reason, Outcome> {
	const collapse = new RightAutoCollapse(options);
	$effect(() => {
		void options.dock.layout;
		void options.width();
		void options.narrow();
		void options.editing();
		untrack(() => collapse.step());
	});
	$effect(() => () => collapse.stop());
	return collapse;
}
