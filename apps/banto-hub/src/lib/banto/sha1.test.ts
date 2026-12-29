// @ts-expect-error - このアプリは Node の型を入れていない（試験は Node で動く）。
import { createHash } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import { sha1Hex } from './sha1';

const text = (value: string) => new TextEncoder().encode(value);

describe('sha1Hex', () => {
	it.each([
		['', 'da39a3ee5e6b4b0d3255bfef95601890afd80709'],
		['abc', 'a9993e364706816aba3e25717850c26c9cd0d89d'],
		[
			'abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq',
			'84983e441c3bd26ebaae4aa1f95129e5e54670f1'
		]
	])('既知の値 %j', (value, expected) => {
		expect(sha1Hex(text(value))).toBe(expected);
	});

	it.each([0, 1, 55, 56, 63, 64, 65, 119, 120, 1000, 16384])(
		'%i バイトで node:crypto と同じ',
		(length) => {
			const bytes = Uint8Array.from({ length }, (_, i) => (i * 151 + (i >> 8) + 200) & 0xff);
			expect(sha1Hex(bytes)).toBe(createHash('sha1').update(bytes).digest('hex'));
			// 大きなバッファの一部でも、その範囲だけを計算する。
			const outer = new Uint8Array(length + 7).fill(0xff);
			outer.set(bytes, 3);
			expect(sha1Hex(outer.subarray(3, 3 + length))).toBe(sha1Hex(bytes));
		}
	);
});
