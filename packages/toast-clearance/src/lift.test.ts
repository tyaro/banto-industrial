import { describe, expect, it } from 'vitest';
import { intersect, toastBottomFor, type Box } from './lift';

const viewport = { width: 1280, height: 800 };
/** 既定は右端のペインの中のボタン。 */
const button = (top: number, left = 1000, width = 120, height = 36): Box => ({
	top,
	bottom: top + height,
	left,
	right: left + width
});

describe('toastBottomFor', () => {
	it('避けるボタンが無ければ既定の位置', () => {
		expect(toastBottomFor([], viewport)).toBeNull();
	});

	it('下半分のボタンの上へ出す。上半分だけのボタンは数えない', () => {
		expect(toastBottomFor([button(740)], viewport)).toBe(68);
		expect(toastBottomFor([button(300)], viewport)).toBeNull();
		// 真ん中をまたぐボタンは数える。
		expect(toastBottomFor([button(380)], viewport)).toBe(428);
	});

	it('複数あれば、下半分にかかる一番上に合わせる', () => {
		expect(toastBottomFor([button(740), button(600), button(200)], viewport)).toBe(208);
	});

	it('通知の帯に横で重ならないボタンは数えない', () => {
		expect(toastBottomFor([button(740, 300)], viewport)).toBeNull();
		// 右端が帯の左端（936）にちょうど接するだけなら重ならない。
		expect(toastBottomFor([button(740, 816)], viewport)).toBeNull();
		expect(toastBottomFor([button(740, 817)], viewport)).toBe(68);
	});

	it('狭い画面では左のボタンも帯に入る', () => {
		expect(toastBottomFor([button(600, 16)], { width: 375, height: 800 })).toBe(208);
	});

	it('上に通知の入る余地が無いボタンは避けない', () => {
		const low = { width: 1280, height: 200 };
		expect(toastBottomFor([button(110)], low)).toBeNull();
		expect(toastBottomFor([button(120)], low)).toBe(88);
	});

	it('下端がほとんど切れていても、既定の位置より下げない', () => {
		expect(toastBottomFor([button(798)], viewport)).toBe(16);
	});
});

describe('intersect', () => {
	it('重なる部分を返す。接するだけ・大きさ 0 は重ならない', () => {
		expect(intersect(button(100), button(120))).toEqual({ ...button(120), bottom: 136 });
		expect(intersect(button(100), button(136))).toBeNull();
		expect(intersect(button(100, 0, 0, 0), button(100, 0, 0, 0))).toBeNull();
	});
});
