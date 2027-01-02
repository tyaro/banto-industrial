/**
 * 右下の通知（`@banto/ui` の ToastHost）を、フォームの「保存」「作成」などのボタンに重ねない。
 *
 * エラーの通知は閉じるまで残る（banto v17）ので、右のペインの下に出たボタンを覆うと、
 * 通知を閉じるまで保存し直せない。ボタンの位置と通知の高さを測り、ToastHost の位置の変数
 * `--banto-toast-bottom`・`--banto-toast-right` で、ボタンに重ならない所へ動かす
 * （位置の決め方は `lift.ts`）。通知か避けるものが無くなれば変数を消す。
 *
 * - 変数は `body` に置く。既定の位置はテーマがルートに置く（ランチャーのバーの分）ので、
 *   ルートは触らずに残し、そこへ置いた見えない目印で測る。一括操作バーの
 *   `--banto-toast-avoid-bottom`（`@banto/grid-svelte`）もこの目印に入る。
 * - 通知は `data-toast-id` で探し、1 つずつの高さを足す。積もって縮んだ ToastHost の高さは使わない
 *   （持ち上げると縮み、縮むと下がる、を繰り返さないため）。
 * - 数えるのは見えているボタンだけ。スクロールの入れ物で切れたもの・隠れたペインの中・
 *   モーダルの中（モーダルの間、通知はクリックを素通しする）は数えない。
 * - 位置は、スクロール・大きさの変化・通知の増減・並びと祖先の兄弟の増減・祖先の属性の変化の
 *   ときだけ測り直す（毎フレームの監視はしない）。
 */
import { GAP, intersect, placeToasts, type Box, type Corner } from './lift';

const BOTTOM = '--banto-toast-bottom';
const RIGHT = '--banto-toast-right';
const TOAST = 'data-toast-id';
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

function toastElements(): Element[] {
	return [...document.querySelectorAll(`[${TOAST}]`)];
}

/** 変数を置く（`null` は消す）。同じ値は書かない（書くと画面全体のスタイルを計算し直す）。 */
function put(name: string, px: number | null): void {
	const { style } = document.body;
	const next = px === null ? '' : `${px}px`;
	if (style.getPropertyValue(name) === next) return;
	if (next) style.setProperty(name, next);
	else style.removeProperty(name);
}

function place(corner: Corner | null, base: Corner | null): void {
	put(BOTTOM, corner && corner.bottom !== base?.bottom ? corner.bottom : null);
	put(RIGHT, corner && corner.right !== base?.right ? corner.right : null);
}

/** ToastHost と同じ式で既定の位置に置く目印（`body` の外なので、この部品の変数は効かない）。 */
function createProbe(): HTMLElement {
	const probe = document.createElement('div');
	probe.style.cssText = `position: fixed; visibility: hidden; pointer-events: none;
		right: var(${RIGHT}, var(--banto-space-4, 1rem));
		bottom: max(var(${BOTTOM}, var(--banto-space-4, 1rem)),
			calc(var(--banto-toast-avoid-bottom, -100vh) + var(--banto-space-2, 0.5rem)));`;
	document.documentElement.append(probe);
	return probe;
}

function measure(probe: HTMLElement): void {
	const heights = toastElements().map((toast) => toast.getBoundingClientRect().height);
	if (heights.length === 0) return place(null, null);

	const boxes: Box[] = [];
	for (const [target, selector] of targets) {
		for (const row of rowsOf(target, selector)) {
			for (const button of buttonsOf(row)) {
				const box = visibleBox(button);
				if (box) boxes.push(box);
			}
		}
	}
	const { clientWidth: width, clientHeight: height } = document.documentElement;
	const toasts = heights.reduce((sum, h) => sum + Math.ceil(h) + GAP, -GAP);
	const { bottom, right } = getComputedStyle(probe);
	const base = { bottom: parseFloat(bottom), right: parseFloat(right) };
	place(placeToasts(boxes, { width, height }, toasts, base), base);
}

function watch(): Watcher {
	const probe = createProbe();
	let frame = 0;
	const schedule = () => {
		frame ||= requestAnimationFrame(() => {
			frame = 0;
			follow();
			measure(probe);
		});
	};

	// 並びが動くのは、自分か、祖先のどれかの兄弟の大きさ・数が変わったとき。
	const sizes = new ResizeObserver(schedule);
	const tree = new MutationObserver(schedule);
	// ルートの属性: 一括操作バーの高さと、ランチャーの位置。
	const root = new MutationObserver(schedule);
	root.observe(document.documentElement, { attributes: true });
	const toasts = new MutationObserver((records) => {
		const isToast = (node: Node) => (node as Element).hasAttribute?.(TOAST);
		if (records.some((r) => [...r.addedNodes, ...r.removedNodes].some(isToast))) schedule();
	});
	toasts.observe(document.body, { childList: true, subtree: true });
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
		const nextSized = new Set<Element>(toastElements());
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
			root.disconnect();
			toasts.disconnect();
			probe.remove();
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
			place(null, null);
		}
	};
}
