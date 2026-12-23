/** ライブのトレンドの段取り（`liveTrend.svelte.ts`）: 応答の観測の時刻でサンプルを置く。 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

import { LiveTrend } from './liveTrend.svelte';
import { trendPenId } from './trendPens';

const NOW = 1_000 * 3_600_000;

describe('LiveTrend', () => {
	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	it('同じ観測を何度読んでも 1 点で、時刻は `ptimeMs`', () => {
		const trend = new LiveTrend();
		const poll = (serverNowMs: number, ptimeMs: number, value: number) =>
			trend.update({
				target: { id: 1, pens: [{ tagId: 7 }] },
				current: {
					phase: 'ready',
					values: { 'tag:7': { value, ptimeMs, quality: 'good', lastGoodMs: ptimeMs } },
					failures: 0,
					lastOkAt: 0,
					serverNowMs
				},
				width: 600,
				windowSec: 60,
				periodMs: 5000,
				views: [{ value }],
				visible: true,
				collectPeriodOf: () => 10_000
			});
		poll(NOW, NOW - 2000, 1);
		poll(NOW + 5000, NOW - 2000, 1);
		poll(NOW + 10_000, NOW + 8000, 1);
		expect(trend.feed.live[trendPenId(0, 7)]?.samples).toEqual([
			{ tMs: NOW - 2000, value: 1 },
			{ tMs: NOW + 8000, value: 1 }
		]);
		trend.reset();
	});

	it('観測の時刻が同じまま stale になったら、収集周期の後から欠測', () => {
		const trend = new LiveTrend();
		const poll = (serverNowMs: number, quality: 'good' | 'stale') =>
			trend.update({
				target: { id: 1, pens: [{ tagId: 7 }] },
				current: {
					phase: 'ready',
					values: { 'tag:7': { value: 1, ptimeMs: NOW, quality, lastGoodMs: NOW } },
					failures: 0,
					lastOkAt: 0,
					serverNowMs
				},
				width: 600,
				windowSec: 60,
				periodMs: 5000,
				views: [{ value: quality === 'good' ? 1 : null }],
				visible: true,
				collectPeriodOf: () => 1000
			});
		poll(NOW, 'good');
		poll(NOW + 5000, 'stale');
		expect(trend.feed.live[trendPenId(0, 7)]?.samples).toEqual([
			{ tMs: NOW, value: 1 },
			{ tMs: NOW + 1000, value: null, mark: true }
		]);
		trend.reset();
	});
});
