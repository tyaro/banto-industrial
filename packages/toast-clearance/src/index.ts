/**
 * 右下の通知（`@banto/ui` の ToastHost）を、フォームの「保存」「作成」などのボタンに重ねない。
 *
 * エラーの通知は閉じるまで残る（banto v17）ので、右のペインの下に出たボタンを覆うと、
 * 通知を閉じるまで保存し直せない。ボタンの位置を測り、ToastHost の下端の変数
 * `--banto-toast-bottom` をその上へ動かす。避けるものが無くなれば変数を消す。
 *
 * - `--banto-toast-avoid-bottom` は `@banto/grid-svelte` の一括操作バーが置く・消すので触らない
 *   （ToastHost は 2 つの大きい方を使う）。この変数を置くのはこの部品だけ。
 * - 数えるのは見えているボタンだけ。スクロールの入れ物で切れたもの・隠れたペインの中・
 *   モーダルの中（モーダルの間、通知はクリックを素通しする）は数えない。
 * - 位置は、スクロール・大きさの変化・並びと祖先の兄弟の増減・祖先の属性の変化のときだけ
 *   測り直す（毎フレームの監視はしない）。
 */
import { intersect, toastBottomFor, type Box } from './lift';

const VARIABLE = '--banto-toast-bottom';
const BUTTONS = 'button, a[href], input[type="submit"]';

/** action を付けた要素 → ボタンの並びのセレクタ（省くと、その要素が並び）。 */
const targets = new Map<HTMLElement, string | undefined>();
let watcher: Watcher | null = null;

interface Watcher {
	schedule(): void;
	stop(): void;
}

function rowsOf(target: HTMLElement, selector: string | undefined): HTMLElement[] {
	return selector ? [...target.querySelectorAll<HTMLElement>(selector)] : [target];
}

/** 並びの幅でなくボタンの幅で見る（横いっぱいの並びの左にボタンだけ、が多い）。 */
function buttonsOf(row: HTMLElement): HTMLElement[] {
	return row.matches(BUTTONS) ? [row] : [...row.querySelectorAll<HTMLElement>(BUTTONS)];
}

/** 画面に見えている部分。隠れている・切れている・モーダルの中なら `null`。 */
function visibleBox(button: HTMLElement): Box | null {
	if (button.closest('[aria-modal="true"]')) return null;
	if (getComputedStyle(button).visibility !== 'visible') return null;
	const own = button.getBoundingClientRect();
	let box: Box | null = intersect(own, own);
	for (let p = button.parentElement; p && p !== document.body && box; p = p.parentElement) {
		const { overflowX, overflowY } = getComputedStyle(p);
		if (overflowX === 'visible' && overflowY === 'visible') continue;
		box = intersect(box, p.getBoundingClientRect());
	}
	return box;
}

function measure(): void {
	const root = document.documentElement;
	const boxes: Box[] = [];
	for (const [target, selector] of targets) {
		for (const row of rowsOf(target, selector)) {
			for (const button of buttonsOf(row)) {
				const box = visibleBox(button);
				if (box) boxes.push(box);
			}
		}
	}
	const bottom = toastBottomFor(boxes, { width: root.clientWidth, height: root.clientHeight });
	const next = bottom === null ? '' : `${bottom}px`;
	// 同じ値は書かない（ルートの変数を書くと、画面全体のスタイルを計算し直す）。
	if (root.style.getPropertyValue(VARIABLE) === next) return;
	if (next) root.style.setProperty(VARIABLE, next);
	else root.style.removeProperty(VARIABLE);
}

function watch(): Watcher {
	let frame = 0;
	const schedule = () => {
		frame ||= requestAnimationFrame(() => {
			frame = 0;
			follow();
			measure();
		});
	};

	// 並びが動くのは、自分か、祖先のどれかの兄弟の大きさ・数が変わったとき。
	const sizes = new ResizeObserver(schedule);
	const tree = new MutationObserver(schedule);
	let sized = new Set<Element>();
	// 値は、中の増減も見るか（セレクタで探す入れ物）。
	let parents = new Map<Element, boolean>();
	function follow(): void {
		const nextParents = new Map<Element, boolean>();
		for (const [target, selector] of targets) {
			for (const row of [target, ...rowsOf(target, selector)]) {
				for (let p: Element | null = row; p && !nextParents.has(p); p = p.parentElement) {
					if (p === document.documentElement) break;
					nextParents.set(p, !!targets.get(p as HTMLElement));
				}
			}
		}
		const nextSized = new Set<Element>();
		for (const parent of nextParents.keys()) {
			nextSized.add(parent);
			for (const child of parent.children) nextSized.add(child);
		}
		for (const el of sized) if (!nextSized.has(el)) sizes.unobserve(el);
		for (const el of nextSized) if (!sized.has(el)) sizes.observe(el);
		sized = nextSized;

		const same =
			nextParents.size === parents.size &&
			[...nextParents].every(([parent, deep]) => parents.get(parent) === deep);
		if (same) return;
		parents = nextParents;
		tree.disconnect();
		for (const [parent, subtree] of parents) {
			tree.observe(parent, {
				childList: true,
				subtree,
				attributes: true,
				attributeFilter: ['class', 'style', 'hidden', 'inert']
			});
		}
	}

	// capture: どの入れ物がスクロールしても拾う（`scroll` は上がってこない）。
	const passive = { capture: true, passive: true } as const;
	window.addEventListener('scroll', schedule, passive);
	window.addEventListener('transitionend', schedule, passive);
	window.addEventListener('resize', schedule);

	return {
		schedule,
		stop() {
			window.removeEventListener('scroll', schedule, passive);
			window.removeEventListener('transitionend', schedule, passive);
			window.removeEventListener('resize', schedule);
			sizes.disconnect();
			tree.disconnect();
			cancelAnimationFrame(frame);
		}
	};
}

/**
 * Svelte の action。ボタンの並び（かボタンそのもの）に付ける。
 * 並びを部品の中が描くとき（`BantoForm` の `.footer`）は、外の入れ物に付けてセレクタを渡す。
 */
export function keepToastsClear(target: HTMLElement, selector?: string): { destroy(): void } {
	targets.set(target, selector);
	watcher ??= watch();
	watcher.schedule();
	return {
		destroy() {
			targets.delete(target);
			if (targets.size > 0) {
				watcher?.schedule();
				return;
			}
			watcher?.stop();
			watcher = null;
			measure();
		}
	};
}
