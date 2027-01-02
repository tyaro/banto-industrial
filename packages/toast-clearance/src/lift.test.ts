import { describe, expect, it } from 'vitest';
import {
	GAP,
	TOAST_WIDTH,
	intersect,
	placeToasts,
	type Box,
	type Corner,
	type Screen
} from './lift';

const screen: Screen = { width: 1280, height: 800 };
const base: Corner = { bottom: 16, right: 16 };
/** 既定は右端のペインの中のボタン。 */
const button = (top: number, left = 1000, width = 120, height = 36): Box => ({
	top,
	bottom: top + height,
	left,
	right: left + width
});

/** ToastHost が実際に占める所（高さの上限は画面の半分と、画面の上端まで）。 */
function occupied(at: Corner, toasts: number, { width, height }: Screen = screen): Box {
	const right = width - at.right;
	const bottom = height - at.bottom;
	const shown = Math.min(toasts, height / 2, bottom - GAP);
	return { top: bottom - shown, bottom, left: right - TOAST_WIDTH, right };
}

describe('placeToasts', () => {
	it('避けるボタンが無ければ既定の位置', () => {
		expect(placeToasts([], screen, 400, base)).toEqual(base);
		expect(placeToasts([button(740, 300), button(300)], screen, 200, base)).toEqual(base);
	});

	describe('y=600 と y=300 にボタンがあるとき', () => {
		const buttons = [button(600), button(300)];
		it.each([
			['低い通知は下の隙間（既定の位置）', 60, base],
			['ボタンの間に収まれば間', 200, { bottom: 208, right: 16 }],
			['間に収まらなければボタンの左', 400, { bottom: 16, right: 288 }]
		])('%s', (_, toasts, expected) => {
			const at = placeToasts(buttons, screen, toasts, base);
			expect(at).toEqual(expected);
			for (const b of buttons) expect(intersect(b, occupied(at, toasts))).toBeNull();
		});
	});

	it('隙間は、上下の空きまで含めてちょうど収まる所まで使う', () => {
		// 下のボタンの上端 600 - 8 から、上のボタンの下端 336 + 8 まで。
		const buttons = [button(600), button(300)];
		expect(placeToasts(buttons, screen, 248, base)).toEqual({ bottom: 208, right: 16 });
		// 間に収まらなくても、上のボタンの上に収まればそこへ。
		expect(placeToasts(buttons, screen, 249, base)).toEqual({ bottom: 508, right: 16 });
		expect(placeToasts(buttons, screen, 284, base)).toEqual({ bottom: 508, right: 16 });
		expect(placeToasts(buttons, screen, 285, base)).toEqual({ bottom: 16, right: 288 });
	});

	it('ずらした先の別のボタンにも重ならない', () => {
		// 左隣の列（x=672〜992）も下と真ん中がふさがっているので、さらに左へ。
		const buttons = [button(600), button(300), button(700, 700), button(400, 700)];
		const at = placeToasts(buttons, screen, 400, base);
		expect(at).toEqual({ bottom: 16, right: 588 });
		for (const b of buttons) expect(intersect(b, occupied(at, 400))).toBeNull();
	});

	it('左へずらせない狭い画面では、一番上のボタンの上で縮めてスクロールさせる', () => {
		const narrow = { width: 375, height: 800 };
		const buttons = [button(600, 16), button(300, 16)];
		const at = placeToasts(buttons, narrow, 400, base);
		expect(at).toEqual({ bottom: 508, right: 16 });
		for (const b of buttons) expect(intersect(b, occupied(at, 400, narrow))).toBeNull();
	});

	it('どこにも収まらなければ、下のボタンだけ避けて画面の中に残る', () => {
		const narrow = { width: 375, height: 800 };
		const at = placeToasts([button(600, 16), button(60, 16), button(300, 16)], narrow, 400, base);
		expect(at).toEqual({ bottom: 208, right: 16 });
		expect(occupied(at, 400, narrow).top).toBeGreaterThanOrEqual(GAP);
		// 上に余地が無いほど低い画面では既定。
		const low = { width: 375, height: 200 };
		expect(placeToasts([button(110, 16)], low, 100, base)).toEqual(base);
	});

	it('高さの上限は画面の半分で見る（それより積もっても位置は変わらない）', () => {
		const buttons = [button(700), button(200)];
		const at = placeToasts(buttons, screen, 400, base);
		expect(at).toEqual({ bottom: 108, right: 16 });
		expect(placeToasts(buttons, screen, 2000, base)).toEqual(at);
	});

	it('既定の位置（一括操作バーの上・右のランチャーの左）より下げず、右へ戻さない', () => {
		const raised = { bottom: 120, right: 90 };
		expect(placeToasts([button(740)], screen, 200, raised)).toEqual(raised);
		expect(placeToasts([button(600)], screen, 200, raised)).toEqual({ bottom: 208, right: 90 });
		expect(placeToasts([button(600), button(300)], screen, 400, raised)).toEqual({
			bottom: 120,
			right: 288
		});
	});

	it('画面の外のボタンは数えない', () => {
		expect(placeToasts([button(-50), button(900)], screen, 400, base)).toEqual(base);
	});

	it('高くなるほど収まりにくい（縮んでスクロールバーの分だけ高く測っても行き来しない）', () => {
		const narrow = { width: 375, height: 800 };
		for (const [size, left, expected] of [
			// 既定 → ボタンの間 → 一番上（そのあとは縮む）。
			[narrow, 16, 2],
			// 既定 → ボタンの間 → 一番上 → 左。
			[screen, 1000, 3]
		] as const) {
			const buttons = [button(600, left), button(300, left)];
			let moves = 0;
			for (let toasts = 20; toasts < 600; toasts += 1) {
				const a = placeToasts(buttons, size, toasts, base);
				const b = placeToasts(buttons, size, toasts + 1, base);
				if (a.bottom !== b.bottom || a.right !== b.right) moves += 1;
			}
			expect(moves).toBe(expected);
		}
	});
});

describe('intersect', () => {
	it('重なる部分を返す。接するだけ・大きさ 0 は重ならない', () => {
		expect(intersect(button(100), button(120))).toEqual({ ...button(120), bottom: 136 });
		expect(intersect(button(100), button(136))).toBeNull();
		expect(intersect(button(100, 0, 0, 0), button(100, 0, 0, 0))).toBeNull();
	});
});
