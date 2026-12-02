/**
 * モーダル（`aria-modal="true"` の Modal・Drawer・コマンドパレット）が開いて
 * いるかを監視する（2026-12-02、banto#1055・#1059）。banto v10 ではモーダルが
 * 開いている間、外側が `inert` になる。タグ削除の取り消しの猶予
 * （`deferredDeleteCore.ts`）を止める判断に使う。
 *
 * 検出は `@banto/ui` の `hasVisibleModalLayer()`（banto の `layering.ts`）に
 * 任せ、ここは「いつ再評価するか」だけを持つ: `document.body` の追加・削除と、
 * 層の有効・無効に効く属性（`aria-modal`・`inert`・`hidden`・`style`・`class`・
 * `data-layer-inactive`）の変化。常時の監視で重くしないよう、呼び出し側は
 * 猶予中のエントリがある間だけ `watchModalLayer` を動かし、無くなったら戻り値で外す。
 */
import { hasVisibleModalLayer } from '@banto/ui';

/** 開始時に一度、その後は変化のたびに `onChange(開いているか)` を呼ぶ。戻り値で監視を外す。 */
export function watchModalLayer(onChange: (open: boolean) => void): () => void {
	let last: boolean | null = null;
	const check = (): void => {
		const open = hasVisibleModalLayer();
		if (open === last) return;
		last = open;
		onChange(open);
	};
	check();
	const observer = new MutationObserver(check);
	observer.observe(document.body, {
		subtree: true,
		childList: true,
		attributes: true,
		attributeFilter: ['aria-modal', 'inert', 'hidden', 'style', 'class', 'data-layer-inactive']
	});
	return () => observer.disconnect();
}
