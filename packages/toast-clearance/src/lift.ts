/** 通知を持ち上げる高さの計算（DOM に触らない）。 */

/** 画面の左上を原点にした矩形（px）。 */
export interface Box {
	top: number;
	bottom: number;
	left: number;
	right: number;
}

/** 通知の出る帯の幅: ToastHost の `max-width` 320px と、画面の右端からの 1rem・余白。 */
export const TOAST_REACH = 320 + 16 + 8;
/** ボタンの上端と通知の間。 */
export const GAP = 8;
/** ToastHost の既定の下端（1rem）。これより下げない。 */
const MIN_BOTTOM = 16;
/** 通知 1 つ（数行）が入る高さ。これだけの余地が上に無いボタンは避けない（画面の外の通知は閉じられない）。 */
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
 * 通知の下端（画面の下からの px）。避けるボタンが無ければ `null`（= 既定の位置）。
 * 数えるのは、画面の下半分にかかり、通知の帯に横で重なるボタン。その一番上に合わせる。
 */
export function toastBottomFor(
	buttons: readonly Box[],
	viewport: { width: number; height: number }
): number | null {
	const { width, height } = viewport;
	const lowerRight: Box = {
		top: height / 2,
		bottom: height,
		left: width - TOAST_REACH,
		right: width
	};
	let bottom: number | null = null;
	for (const box of buttons) {
		if (box.top < MIN_ROOM || !intersect(box, lowerRight)) continue;
		bottom = Math.max(bottom ?? MIN_BOTTOM, Math.ceil(height - box.top) + GAP);
	}
	return bottom;
}
