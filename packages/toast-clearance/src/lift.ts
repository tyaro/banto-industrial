/** 通知を置く位置の計算（DOM に触らない）。 */

/** 画面の左上を原点にした矩形（px）。 */
export interface Box {
	top: number;
	bottom: number;
	left: number;
	right: number;
}

/** 通知の右下の角（画面の下・右の端からの px）。 */
export interface Corner {
	bottom: number;
	right: number;
}

export interface Screen {
	width: number;
	height: number;
}

/** ToastHost の `max-width`。短い通知はこれより狭いが、広い方で見ておく。 */
export const TOAST_WIDTH = 320;
/** ボタンと通知の間。ToastHost が画面の上端と通知どうしの間に空ける幅（0.5rem）も同じ。 */
export const GAP = 8;
/** 通知 1 つ（数行）が入る高さ。積もった通知を縮めてスクロールさせるのは、ここまで。 */
const MIN_ROOM = 120;

/** 重なる部分。重ならなければ `null`。 */
export function intersect(a: Box, b: Box): Box | null {
	const box = {
		top: Math.max(a.top, b.top),
		bottom: Math.min(a.bottom, b.bottom),
		left: Math.max(a.left, b.left),
		right: Math.min(a.right, b.right)
	};
	return box.bottom > box.top && box.right > box.left ? box : null;
}

/**
 * 通知の位置。`toasts` は通知の本来の高さの合計（縮められる前）、`base` は既定の位置。
 *
 * 1. 既定の列で、丸ごと収まる一番下の隙間。
 * 2. ボタンの左へずらした列で、同じ隙間。
 * 3. 列のボタンすべての上（ToastHost が画面の上端までに縮めてスクロールさせるので、重ならない）。
 * 4. どこにも無ければ、下半分のボタンの上（上のボタンには重なりうる）。余地が無ければ既定。
 *
 * 縮むと通知の中にスクロールバーが出て本来の高さが増えることがあるが、低い通知が収まらない所に
 * 高い通知が収まることは無いので、測り直しても行き来しない。
 */
export function placeToasts(
	all: readonly Box[],
	screen: Screen,
	toasts: number,
	base: Corner
): Corner {
	const view: Box = { top: 0, left: 0, right: screen.width, bottom: screen.height };
	const buttons = all.flatMap((button) => intersect(button, view) ?? []);
	// ToastHost は画面の半分より高くならない。
	const need = Math.min(toasts, screen.height / 2);
	const above = (button: Box) => Math.ceil(screen.height - button.top) + GAP;
	const roomOver = (bottom: number) => screen.height - bottom - GAP;
	const ascending = (values: number[]) => values.sort((a, b) => a - b);

	const columns = [
		base.right,
		...ascending(buttons.map((b) => Math.ceil(screen.width - b.left) + GAP)).filter(
			(right) => right > base.right && screen.width - right - TOAST_WIDTH >= GAP
		)
	].map((right) => {
		// 左右に GAP を足した列に重なるボタン。
		const edge = screen.width - right;
		const inColumn = buttons.filter(
			(b) => b.right > edge - TOAST_WIDTH - GAP && b.left < edge + GAP
		);
		const bottoms = ascending(inColumn.map(above)).filter((bottom) => bottom > base.bottom);
		return { right, inColumn, bottoms: [base.bottom, ...bottoms] };
	});

	for (const { right, inColumn, bottoms } of columns) {
		const bottom = bottoms.find((candidate) => {
			const low = screen.height - candidate;
			return (
				roomOver(candidate) >= need &&
				inColumn.every((b) => b.top >= low + GAP || b.bottom <= low - need - GAP)
			);
		});
		if (bottom !== undefined) return { bottom, right };
	}

	for (const { right, bottoms } of columns) {
		const bottom = bottoms[bottoms.length - 1];
		if (roomOver(bottom) >= MIN_ROOM) return { bottom, right };
	}

	const lifts = columns[0].inColumn.filter((b) => b.bottom > screen.height / 2).map(above);
	const bottom = Math.max(base.bottom, ...lifts.filter((lift) => roomOver(lift) >= MIN_ROOM));
	return { bottom, right: base.right };
}
