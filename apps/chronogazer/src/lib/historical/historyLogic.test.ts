/**
 * ヒストリカル画面のロジック（`historyLogic.ts`）のテスト。
 *
 * - 期間の検証（前後・31 日）・「前へ / 次へ」（現在を超えない）・URL の読み書き（おかしければ既定）。
 * - `bins` は描画幅・2000・ペン数 × bins ≤ 32000 に収まる。
 * - 期間の 2 つの形（両端を含む ⇔ 半開区間）の変換、部品の `TrendFetch` の形
 *   （ペンごとの系列・API の `binMs`・`unknownTagIds` の付帯情報・`ready` でないときの失敗）。
 */
import { describe, expect, it } from 'vitest';
import { ProviderError } from '@banto/admin-core';
import {
	boundaryValuesFrom,
	hybridData,
	penColor,
	timeBandLayout,
	type TrendPen
} from '@banto-industrial/trend';
import {
	HISTORY_MAX_BINS,
	HISTORY_MAX_POINTS,
	HISTORY_MAX_WINDOW_MS,
	type CollectHistory,
	type CollectHistoryParams,
	type Readout
} from '../banto/collectAdmin';
import {
	HISTORY_LIMIT_MESSAGE,
	HISTORY_PRESETS,
	RANGE_INVALID_MESSAGE,
	RANGE_ORDER_MESSAGE,
	RANGE_TOO_WIDE_MESSAGE,
	HistoryUnavailableError,
	activePresetWidth,
	canShiftNext,
	checkRange,
	archiveNotes,
	gapTimeBands,
	GAP_BAND_LABEL,
	createHistoryFetch,
	defaultRange,
	fromLocalInputValue,
	historyBins,
	historyDescription,
	historyErrorMessage,
	historyExtent,
	historyQuery,
	historyRequestFor,
	parseMsParam,
	presetRange,
	resolveRange,
	sameHistoryRange,
	shapeHistorySeries,
	shiftRange,
	toHistoryRange,
	toLocalInputValue,
	toTimeRange,
	unknownTagsNote,
	type HistoryExtras
} from './historyLogic';
import { trendPenId } from '../monitor/trendPens';

const NOW = 1_800_000_000_000;
const HOUR = 3_600_000;

describe('期間の候補・既定', () => {
	it('候補は 1・8・24 時間と 7・31 日で、どれも 31 日以内', () => {
		expect(HISTORY_PRESETS.map((p) => p.widthMs / HOUR)).toEqual([1, 8, 24, 168, 744]);
		for (const p of HISTORY_PRESETS) {
			expect(checkRange(presetRange(p.widthMs, NOW)).ok).toBe(true);
		}
	});

	it('既定は直近 1 時間（現在で終わる）', () => {
		expect(defaultRange(NOW)).toEqual({ fromMs: NOW - HOUR, toMs: NOW });
	});

	it('幅が候補に当たるときだけ印が付く', () => {
		expect(activePresetWidth(presetRange(8 * HOUR, NOW))).toBe(8 * HOUR);
		expect(activePresetWidth({ fromMs: NOW - 5 * HOUR, toMs: NOW })).toBeNull();
	});
});

describe('checkRange', () => {
	it('開始 < 終了・幅 31 日以内なら ok（ちょうど 31 日も ok）', () => {
		expect(checkRange({ fromMs: 1, toMs: 2 }).ok).toBe(true);
		expect(checkRange({ fromMs: 0, toMs: HISTORY_MAX_WINDOW_MS }).ok).toBe(true);
	});

	it('開始 >= 終了は順序の案内', () => {
		expect(checkRange({ fromMs: 5, toMs: 5 })).toEqual({ ok: false, message: RANGE_ORDER_MESSAGE });
		expect(checkRange({ fromMs: 9, toMs: 5 })).toEqual({ ok: false, message: RANGE_ORDER_MESSAGE });
	});

	it('31 日を 1 ms でも超えると幅の案内', () => {
		expect(checkRange({ fromMs: 0, toMs: HISTORY_MAX_WINDOW_MS + 1 })).toEqual({
			ok: false,
			message: RANGE_TOO_WIDE_MESSAGE
		});
	});

	it('数でない・負は入力の案内', () => {
		expect(checkRange({ fromMs: Number.NaN, toMs: 5 })).toEqual({
			ok: false,
			message: RANGE_INVALID_MESSAGE
		});
		expect(checkRange({ fromMs: -1, toMs: 5 }).ok).toBe(false);
	});
});

describe('shiftRange / canShiftNext', () => {
	const range = { fromMs: NOW - 10 * HOUR, toMs: NOW - 5 * HOUR };

	it('前へは同じ幅だけ過去へ', () => {
		expect(shiftRange(range, 'prev', NOW)).toEqual({
			fromMs: NOW - 15 * HOUR,
			toMs: NOW - 10 * HOUR
		});
	});

	it('次へは同じ幅だけ未来へ', () => {
		expect(shiftRange(range, 'next', NOW)).toEqual({ fromMs: NOW - 5 * HOUR, toMs: NOW });
	});

	it('次へは現在を超えない（超えるなら終わりを現在にして幅を保つ）', () => {
		const late = { fromMs: NOW - 3 * HOUR, toMs: NOW - HOUR };
		const next = shiftRange(late, 'next', NOW);
		expect(next.toMs).toBe(NOW);
		expect(next.toMs - next.fromMs).toBe(2 * HOUR);
	});

	it('終わりが現在以後なら次へは動かず、押せない', () => {
		const atNow = { fromMs: NOW - HOUR, toMs: NOW };
		expect(shiftRange(atNow, 'next', NOW)).toEqual(atNow);
		expect(canShiftNext(atNow, NOW)).toBe(false);
		expect(canShiftNext(range, NOW)).toBe(true);
	});

	it('前へは 0 より前へ行かず、幅を保つ', () => {
		expect(shiftRange({ fromMs: 1000, toMs: 5000 }, 'prev', NOW)).toEqual({
			fromMs: 0,
			toMs: 4000
		});
	});

	it('ずらした結果も 31 日以内のまま', () => {
		const wide = presetRange(HISTORY_MAX_WINDOW_MS, NOW - 40 * 24 * HOUR);
		expect(checkRange(shiftRange(wide, 'prev', NOW)).ok).toBe(true);
		expect(checkRange(shiftRange(wide, 'next', NOW)).ok).toBe(true);
	});
});

describe('datetime-local の変換', () => {
	it('往復で分までが保たれる', () => {
		const ms = new Date(2026, 10, 19, 9, 5).getTime();
		const text = toLocalInputValue(ms);
		expect(text).toBe('2026-11-19T09:05');
		expect(fromLocalInputValue(text)).toBe(ms);
	});

	it('空・壊れた値は null', () => {
		expect(fromLocalInputValue('')).toBeNull();
		expect(fromLocalInputValue('2026-11-19')).toBeNull();
		expect(fromLocalInputValue('2026-13-45T99:99')).toBeNull();
	});
});

describe('URL の読み書き', () => {
	it('parseMsParam は数字だけ', () => {
		expect(parseMsParam('123')).toBe(123);
		expect(parseMsParam(null)).toBeNull();
		expect(parseMsParam('-1')).toBeNull();
		expect(parseMsParam('1.5')).toBeNull();
		expect(parseMsParam('abc')).toBeNull();
		expect(parseMsParam('')).toBeNull();
	});

	it('from・to が正しければそのまま', () => {
		const r = resolveRange(String(NOW - 2 * HOUR), String(NOW - HOUR), NOW);
		expect(r).toEqual({ range: { fromMs: NOW - 2 * HOUR, toMs: NOW - HOUR }, fellBack: false });
	});

	it('両方無ければ既定（戻した扱いにしない）', () => {
		expect(resolveRange(null, null, NOW)).toEqual({ range: defaultRange(NOW), fellBack: false });
	});

	it('片方だけ・前後が逆・31 日超・数でないは既定に戻す', () => {
		const fallback = { range: defaultRange(NOW), fellBack: true };
		expect(resolveRange('100', null, NOW)).toEqual(fallback);
		expect(resolveRange('200', '100', NOW)).toEqual(fallback);
		expect(resolveRange('0', String(HISTORY_MAX_WINDOW_MS + 1), NOW)).toEqual(fallback);
		expect(resolveRange('x', 'y', NOW)).toEqual(fallback);
	});

	it('historyQuery を resolveRange が読み戻せる', () => {
		const range = { fromMs: NOW - 3 * HOUR, toMs: NOW - HOUR };
		const params = new URLSearchParams(historyQuery(7, range));
		expect(params.get('group')).toBe('7');
		expect(resolveRange(params.get('from'), params.get('to'), NOW).range).toEqual(range);
	});
});

describe('historyBins / historyRequestFor', () => {
	it('区間の数が描画域の幅を超えない', () => {
		for (const width of [200, 400, 800, 1200, 1900, 4000]) {
			for (const tags of [1, 3, 8]) {
				expect(historyBins(width, tags)).toBeLessThanOrEqual(width);
			}
		}
	});

	it('2000 以下・ペン数 × bins ≤ 32000 に収まる', () => {
		for (const width of [0, 1, 100, 1000, 5000, 20000]) {
			for (let tags = 1; tags <= 16; tags++) {
				const bins = historyBins(width, tags);
				expect(bins).toBeGreaterThanOrEqual(1);
				expect(bins).toBeLessThanOrEqual(HISTORY_MAX_BINS);
				expect(bins * tags).toBeLessThanOrEqual(HISTORY_MAX_POINTS);
			}
		}
	});

	it('50 以上は 25 刻み（リサイズのたびに読み直さない）', () => {
		expect(historyBins(1013, 2)).toBe(1000);
		expect(historyBins(49, 1)).toBe(49);
	});

	it('要求はタグの重複を除き、16 本までに切る', () => {
		const ids = Array.from({ length: 17 }, (_, i) => i + 1);
		const req = historyRequestFor({ fromMs: 0, toMs: HOUR }, [1, ...ids], 1000);
		expect(req?.tagIds).toEqual(ids.slice(0, 16));
		expect(req?.fromMs).toBe(0);
		expect(req?.toMs).toBe(HOUR);
	});

	it('タグが無い・幅が無い・期間が外れているなら null', () => {
		const range = { fromMs: 0, toMs: HOUR };
		expect(historyRequestFor(range, [], 1000)).toBeNull();
		expect(historyRequestFor(range, [1], 0)).toBeNull();
		expect(historyRequestFor({ fromMs: 5, toMs: 5 }, [1], 1000)).toBeNull();
	});
});

describe('期間の 2 つの形（両端を含む ⇔ 半開区間）', () => {
	it('toTimeRange は終わりを 1 ms 先にし、toHistoryRange で戻る', () => {
		const r = { fromMs: 1000, toMs: 1999 };
		expect(toTimeRange(r)).toEqual({ startMs: 1000, endMs: 2000 });
		expect(toHistoryRange(toTimeRange(r))).toEqual(r);
		expect(sameHistoryRange(r, { fromMs: 1000, toMs: 1999 })).toBe(true);
		expect(sameHistoryRange(r, { fromMs: 1000, toMs: 2000 })).toBe(false);
	});

	it('31 日ちょうどの期間は、戻しても 31 日以内のまま', () => {
		const r = { fromMs: NOW - HISTORY_MAX_WINDOW_MS, toMs: NOW };
		expect(checkRange(toHistoryRange(toTimeRange(r))).ok).toBe(true);
	});
});

describe('createHistoryFetch', () => {
	const signal = new AbortController().signal;
	const ready = (data: CollectHistory): Readout<CollectHistory> => ({ state: 'ready', data });

	it('タグの重複を除いて 1 回で読み、ペンごとの系列（昇順・API の binMs）にする', async () => {
		const calls: CollectHistoryParams[] = [];
		const extras = new WeakMap<object, HistoryExtras>();
		const fetch = createHistoryFetch(async (params) => {
			calls.push(params);
			return ready({
				fromMs: 1000,
				toMs: 1999,
				series: [
					{
						tagId: 5,
						simulation: false,
						binMs: 60_000,
						points: [
							{ tMs: 1500, min: 2, max: 3 },
							{ tMs: 1000, min: 1, max: 1 }
						],
						unreadable: false,
						gaps: [],
						unitSpans: []
					}
				],
				unknownTagIds: [9]
			});
		}, extras);
		const ids = [trendPenId(0, 5), trendPenId(1, 5), trendPenId(2, 9)];
		const out = await fetch({
			range: { startMs: 1000, endMs: 2000 },
			penIds: ids,
			bins: 10,
			signal
		});
		expect(calls).toEqual([{ tagIds: [5, 9], fromMs: 1000, toMs: 1999, bins: 10 }]);
		expect(out[ids[0]]).toEqual({
			binMs: 60_000,
			bins: [
				{ tMs: 1000, min: 1, max: 1 },
				{ tMs: 1500, min: 2, max: 3 }
			]
		});
		expect(out[ids[1]]).toEqual(out[ids[0]]);
		expect(out[ids[2]]).toBeUndefined();
		expect(extras.get(out)).toEqual({
			unknownTagIds: [9],
			simulationTagIds: [],
			unreadableTagIds: [],
			unitMismatches: [],
			gapTags: []
		});
	});

	it('ready でなければ HistoryUnavailableError を投げる（空に潰さない）', async () => {
		const fetch = createHistoryFetch(async () => ({ state: 'unavailable' }), new WeakMap());
		await expect(
			fetch({ range: { startMs: 0, endMs: 10 }, penIds: [trendPenId(0, 1)], bins: 1, signal })
		).rejects.toBeInstanceOf(HistoryUnavailableError);
	});
});

describe('2 段目の読み（#1306 読み出し ③c-2b）', () => {
	const DAY = 24 * HOUR;
	const base = {
		unreadable: false,
		gaps: [] as { fromMs: number; toMs: number }[],
		unitSpans: [] as { fromMs: number; toMs: number; unit: string | null }[]
	};
	const v = (tMs: number, x: number) => ({ tMs, min: x, max: x });
	const empty = (tMs: number) => ({ tMs, min: null, max: null });

	it('単位が今と同じなら点はそのまま（欠測も単位の違いも無い）', () => {
		const points = [v(2000, 2), v(0, 1), v(1000, 3)];
		const out = shapeHistorySeries(
			{ ...base, points, unitSpans: [{ fromMs: 0, toMs: 2000, unit: 'kPa' }] },
			'kPa'
		);
		expect(out.bins).toEqual([v(0, 1), v(1000, 3), v(2000, 2)]);
		expect(out.storedUnits).toEqual([]);
	});

	it('保存時の単位が今と違う区間も点は残し（今の単位で描く）、違う単位を注記の元に集める', () => {
		const points = [v(0, 0.5), v(1000, 0.6), v(2000, 600), v(3000, 610)];
		const out = shapeHistorySeries(
			{
				...base,
				points,
				unitSpans: [
					{ fromMs: 0, toMs: 1000, unit: 'MPa' },
					{ fromMs: 2000, toMs: 3000, unit: 'kPa' }
				]
			},
			'kPa'
		);
		expect(out.bins).toEqual(points);
		expect(out.storedUnits).toEqual(['MPa']);
	});

	it('単位なしは null と空文字を同じに扱い、今の単位が判らなければ比べない', () => {
		const points = [v(0, 1)];
		const spans = [{ fromMs: 0, toMs: 0, unit: null }];
		expect(shapeHistorySeries({ ...base, points, unitSpans: spans }, '').bins).toEqual([v(0, 1)]);
		expect(shapeHistorySeries({ ...base, points, unitSpans: spans }, null).bins).toEqual([v(0, 1)]);
		expect(shapeHistorySeries({ ...base, points, unitSpans: spans }, '').storedUnits).toEqual([]);
		const differs = shapeHistorySeries({ ...base, points, unitSpans: spans }, '℃');
		expect(differs.bins).toEqual([v(0, 1)]);
		expect(differs.storedUnits).toEqual([null]);
		expect(
			shapeHistorySeries(
				{ ...base, points, unitSpans: [{ fromMs: 0, toMs: 0, unit: 'MPa' }] },
				undefined
			).bins
		).toEqual([v(0, 1)]);
	});

	it('欠測が区間の境にそろわないとき、欠測をまたいで隣り合う点を結ばない', () => {
		// 区間は 1 時間。欠測は 00:30〜02:30（両端を含む）。01:00・02:00 の点は欠測の中だが、
		// サーバーは読めた元の値で包絡を返す（値を残し、前後とつながない 1 点になる）。
		const points = [v(0, 1), v(HOUR, 2), v(2 * HOUR, 3), v(3 * HOUR, 4)];
		const gaps = [{ fromMs: HOUR / 2, toMs: 2.5 * HOUR }];
		const out = shapeHistorySeries({ ...base, points, gaps }, 'kPa');
		expect(out.bins).toEqual([
			v(0, 1),
			empty(HOUR / 2),
			v(HOUR, 2),
			empty(2 * HOUR - 1),
			v(2 * HOUR, 3),
			empty(2.5 * HOUR + 1),
			v(3 * HOUR, 4)
		]);
		// 時刻は昇順のまま（部品の契約）。2 つ目の挟みは 01:00〜02:00 の間に収める。
		const times = out.bins.map((b) => b.tMs);
		expect(times).toEqual([...times].sort((a, b) => a - b));
	});

	it('bins=1 で 2 日・初日が欠測: 点は翌日の値の包絡を残し、欠測は gaps で示す（つなぐ相手が無い 1 点）', () => {
		const points = [{ tMs: 0, min: 10, max: 20 }];
		const gaps = [{ fromMs: 0, toMs: DAY - 1 }];
		const out = shapeHistorySeries({ ...base, points, gaps }, null);
		expect(out.bins).toEqual([{ tMs: 0, min: 10, max: 20 }]);
	});

	it('欠測の前後が値の無い点なら挟まない（線はもう切れている）', () => {
		const points = [v(0, 1), empty(HOUR), v(2 * HOUR, 3)];
		const gaps = [{ fromMs: HOUR, toMs: HOUR + 10 }];
		expect(shapeHistorySeries({ ...base, points, gaps }, null).bins).toEqual(points);
	});

	it('unreadable の系列は点を描かない', () => {
		const out = shapeHistorySeries({ ...base, unreadable: true, points: [v(0, 1)] }, 'kPa');
		expect(out.bins).toEqual([]);
	});

	it('createHistoryFetch: 読めない系列は描かず、単位の違いは値を残して extras に置く', async () => {
		const extras = new WeakMap<object, HistoryExtras>();
		const fetch = createHistoryFetch(
			async () => ({
				state: 'ready',
				data: {
					fromMs: 0,
					toMs: 1999,
					series: [
						{
							tagId: 1,
							simulation: false,
							binMs: 0,
							points: [],
							unreadable: true,
							gaps: [],
							unitSpans: []
						},
						{
							tagId: 2,
							simulation: false,
							binMs: 1000,
							points: [v(0, 0.5), v(1000, 500)],
							unreadable: false,
							gaps: [],
							unitSpans: [
								{ fromMs: 0, toMs: 0, unit: 'MPa' },
								{ fromMs: 1000, toMs: 1000, unit: 'kPa' }
							]
						}
					],
					unknownTagIds: []
				}
			}),
			extras,
			(tagId) => (tagId === 2 ? 'kPa' : undefined)
		);
		const ids = [trendPenId(0, 1), trendPenId(1, 2)];
		const out = await fetch({
			range: { startMs: 0, endMs: 2000 },
			penIds: ids,
			bins: 2,
			signal: new AbortController().signal
		});
		expect(out[ids[0]]).toEqual({ bins: [], binMs: 0 });
		expect(out[ids[1]]?.bins).toEqual([v(0, 0.5), v(1000, 500)]);
		const extra = extras.get(out);
		expect(extra?.unreadableTagIds).toEqual([1]);
		expect(extra?.unitMismatches).toEqual([{ tagId: 2, currentUnit: 'kPa', storedUnits: ['MPa'] }]);
		expect(archiveNotes(extra!, (id) => `タグ${id}`)).toEqual([
			'次のタグの一部の記録（締めた日のファイル）が読めないため、履歴を表示していません: タグ1',
			'タグ2: この期間の一部は保存時の単位が今の設定と違います（保存時: MPa、今: kPa）。値はそのまま表示しています。'
		]);
	});

	it('createHistoryFetch: 点が 1 つで線を切れない欠測も、ペン名と期間を注記する', async () => {
		const day1 = new Date(2026, 11, 1, 0, 0).getTime();
		const day2 = new Date(2026, 11, 2, 0, 0).getTime();
		const extras = new WeakMap<object, HistoryExtras>();
		const fetch = createHistoryFetch(
			async () => ({
				state: 'ready',
				data: {
					fromMs: day1,
					toMs: day2 + DAY - 1,
					series: [
						{
							tagId: 4,
							simulation: false,
							binMs: 2 * DAY,
							// bins=1: 初日が欠測、点は翌日の値の包絡だけ（線を切る場所が無い）。
							points: [{ tMs: day1, min: 10, max: 20 }],
							unreadable: false,
							gaps: [{ fromMs: day1, toMs: day2 - 1 }],
							unitSpans: [{ fromMs: day1, toMs: day1, unit: 'kPa' }]
						}
					],
					unknownTagIds: []
				}
			}),
			extras,
			() => 'kPa'
		);
		const id = trendPenId(0, 4);
		const out = await fetch({
			range: { startMs: day1, endMs: day2 + DAY - 1 },
			penIds: [id],
			bins: 1,
			signal: new AbortController().signal
		});
		expect(out[id]?.bins).toEqual([{ tMs: day1, min: 10, max: 20 }]);
		const extra = extras.get(out)!;
		expect(extra.gapTags).toEqual([{ tagId: 4, gaps: [{ fromMs: day1, toMs: day2 - 1 }] }]);
		expect(archiveNotes(extra, () => '圧力')).toEqual([
			'圧力: 記録の無い期間があります（12/01 00:00〜12/01 23:59）。締めた日のファイルが読めない期間です。'
		]);
	});

	it('境目の読み直し: 欠測の掛かる区間は有効な区間で置き換えず、欠測をまたいで線をつながない', async () => {
		const MIN = 60_000;
		const t0 = 1_800_000_000_000;
		const gaps = [{ fromMs: t0 + MIN, toMs: t0 + 2 * MIN }];
		const points = [
			{ tMs: t0, min: 1, max: 1 },
			{ tMs: t0 + 5 * MIN, min: 5, max: 5 }
		];
		const series = (pts: typeof points, g: typeof gaps) => ({
			tagId: 4,
			simulation: false,
			binMs: MIN,
			points: pts,
			unreadable: false,
			gaps: g,
			unitSpans: []
		});
		const read = async (params: { fromMs: number }) => ({
			state: 'ready' as const,
			data: {
				fromMs: params.fromMs,
				toMs: t0 + 10 * MIN,
				// 区間 [00:01, 00:03) の読み直し: 欠測は一部しか掛からず、有効な包絡が返る。
				series: [
					params.fromMs === t0
						? series(points, gaps)
						: series([{ tMs: t0 + MIN, min: 3, max: 3 }], gaps)
				],
				unknownTagIds: []
			}
		});
		const id = trendPenId(0, 4);
		const signal = new AbortController().signal;
		const history = await createHistoryFetch(
			read,
			new WeakMap()
		)({
			range: { startMs: t0, endMs: t0 + 10 * MIN },
			penIds: [id],
			bins: 10,
			signal
		});
		// 履歴の区切り（00:01 の null）が、生の値の始まり 00:03 をまたぐ区間になる。
		const req = { range: { startMs: t0 + MIN, endMs: t0 + 3 * MIN }, penIds: [id] };
		const call = (dropGappedSeries: boolean) =>
			createHistoryFetch(read, new WeakMap(), () => undefined, { dropGappedSeries })({
				...req,
				bins: 2,
				signal
			});
		const kept = boundaryValuesFrom(req, await call(false));
		expect(Object.values(kept)[0]).toMatchObject({ min: 3, max: 3 });
		const dropped = boundaryValuesFrom(req, await call(true));
		expect(Object.values(dropped)[0]).toEqual({ tMs: t0 + MIN, min: null, max: null });
		expect(history[id]?.bins.some((b) => b.min === null && b.tMs === t0 + MIN)).toBe(true);
		// hybridData で、区切りが null のまま 00:03 からの生の値とつながらない。
		const data = hybridData({
			history: { range: { startMs: t0, endMs: t0 + 10 * MIN }, series: history },
			live: { [id]: { liveFrom: t0 + 3 * MIN, samples: [{ tMs: t0 + 3 * MIN, value: 9 }] } },
			penIds: [id],
			boundary: dropped,
			binMs: MIN
		} as never);
		const at = (ms: number) => data?.series[id]?.bins.find((b) => b.tMs === ms);
		expect(at(t0 + MIN)).toEqual({ tMs: t0 + MIN, min: null, max: null });
	});

	it('createHistoryFetch: 同じ区間に単位が混ざった点も値を残し、今と違う単位を注記する', async () => {
		const extras = new WeakMap<object, HistoryExtras>();
		const fetch = createHistoryFetch(
			async () => ({
				state: 'ready',
				data: {
					fromMs: 0,
					toMs: 2 * DAY - 1,
					series: [
						{
							tagId: 5,
							simulation: false,
							binMs: 2 * DAY,
							// サーバーは保存した値のまま包絡にし、点は両方の単位の区間に入る。
							points: [{ tMs: 0, min: 0.5, max: 600 }],
							unreadable: false,
							gaps: [],
							unitSpans: [
								{ fromMs: 0, toMs: 0, unit: 'MPa' },
								{ fromMs: 0, toMs: 0, unit: 'kPa' }
							]
						}
					],
					unknownTagIds: []
				}
			}),
			extras,
			() => 'kPa'
		);
		const id = trendPenId(0, 5);
		const out = await fetch({
			range: { startMs: 0, endMs: 2 * DAY - 1 },
			penIds: [id],
			bins: 1,
			signal: new AbortController().signal
		});
		expect(out[id]?.bins).toEqual([{ tMs: 0, min: 0.5, max: 600 }]);
		const extra = extras.get(out)!;
		expect(extra.gapTags).toEqual([]);
		expect(archiveNotes(extra, () => '圧力')).toEqual([
			'圧力: この期間の一部は保存時の単位が今の設定と違います（保存時: MPa、今: kPa）。値はそのまま表示しています。'
		]);
	});

	it('注記: 欠測の期間は先頭 3 件と残りの件数', () => {
		const at = (d: number, h: number, m = 0) => new Date(2026, 11, d, h, m).getTime();
		const gaps = [1, 2, 3, 4, 5].map((d) => ({ fromMs: at(d, 1), toMs: at(d, 2, 30) }));
		expect(
			archiveNotes(
				{ unreadableTagIds: [], unitMismatches: [], gapTags: [{ tagId: 1, gaps }] },
				() => 'T'
			)
		).toEqual([
			'T: 記録の無い期間があります（12/01 01:00〜12/01 02:30、12/02 01:00〜12/02 02:30、12/03 01:00〜12/03 02:30 ほか 2 件）。締めた日のファイルが読めない期間です。'
		]);
	});

	it('注記: 凡例が同じ 2 つのタグの同じ欠測は 1 つにまとめる', () => {
		const gaps = [
			{ fromMs: new Date(2026, 11, 1, 1).getTime(), toMs: new Date(2026, 11, 1, 2).getTime() }
		];
		const notes = archiveNotes(
			{
				unreadableTagIds: [],
				unitMismatches: [],
				gapTags: [
					{ tagId: 1, gaps },
					{ tagId: 2, gaps }
				]
			},
			() => '圧力'
		);
		expect(notes).toHaveLength(1);
	});

	it('注記: 単位なしは「単位なし」と書き、無ければ空', () => {
		expect(archiveNotes({ unreadableTagIds: [], unitMismatches: [], gapTags: [] }, String)).toEqual(
			[]
		);
		expect(
			archiveNotes(
				{
					unreadableTagIds: [],
					unitMismatches: [{ tagId: 3, currentUnit: null, storedUnits: ['℃'] }],
					gapTags: []
				},
				() => 'T'
			)
		).toEqual([
			'T: この期間の一部は保存時の単位が今の設定と違います（保存時: ℃、今: 単位なし）。値はそのまま表示しています。'
		]);
	});
});

describe('説明文', () => {
	it('表示中の値の範囲は取得範囲 ∩ 表示範囲だけを見る', () => {
		const data = {
			range: { startMs: 0, endMs: 2000 },
			series: {
				a: {
					binMs: 1000,
					bins: [
						{ tMs: 0, min: 1, max: 2 },
						{ tMs: 1000, min: 5, max: 9 }
					]
				}
			}
		};
		expect(historyExtent(data, { startMs: 0, endMs: 2000 })).toEqual({ min: 1, max: 9 });
		expect(historyExtent(data, { startMs: 1000, endMs: 2000 })).toEqual({ min: 5, max: 9 });
		expect(historyExtent(null, { startMs: 0, endMs: 2000 })).toBeNull();
	});

	it('値が無ければその旨を言う', () => {
		const range = { fromMs: 0, toMs: HOUR };
		expect(historyDescription({ range, penLabels: ['A'], extent: null })).toContain(
			'この期間に表示できる値はありません。'
		);
		expect(historyDescription({ range, penLabels: ['A'], extent: { min: 1, max: 2 } })).toContain(
			'表示中の値の範囲は 1〜2。'
		);
	});
});

describe('表示・エラーの文言', () => {
	it('422（validation）は日本語の案内にする', () => {
		const err = new ProviderError({ kind: 'validation', field_errors: [] });
		expect(historyErrorMessage(err)).toBe(HISTORY_LIMIT_MESSAGE);
	});

	it('それ以外のエラーは理由を添える', () => {
		expect(historyErrorMessage(new Error('boom'))).toContain('boom');
		const other = new ProviderError({ kind: 'other', message: 'net down' });
		expect(historyErrorMessage(other)).toContain('net down');
	});

	it('不明なタグの注記は名前を挙げ、無ければ null', () => {
		expect(unknownTagsNote([], (id) => String(id))).toBeNull();
		expect(unknownTagsNote([3, 4], (id) => `タグ ID ${id}`)).toContain('タグ ID 3、タグ ID 4');
	});
});

describe('gapTimeBands（欠測の帯、#1306 ③）', () => {
	const pen = (index: number, tagId: number, label: string, colorSlot: number): TrendPen => ({
		id: trendPenId(index, tagId),
		label,
		colorSlot
	});

	it('欠測の期間をペンごとの帯にする（両端を含むので toMs + 1、同じタグの複数ペンへ全部、ペンに無いタグは飛ばす）。色と名前はそのペンのもの', () => {
		const pens = [pen(0, 1, 'A', 1), pen(1, 2, 'B', 2), pen(2, 1, 'C', 3)];
		const bands = gapTimeBands(
			[
				{ tagId: 1, gaps: [{ fromMs: 100, toMs: 199 }] },
				{ tagId: 9, gaps: [{ fromMs: 0, toMs: 5 }] }
			],
			pens
		);
		expect(bands).toEqual([
			{
				fromMs: 100,
				toMs: 200,
				colorVar: penColor(pens[0]),
				label: `A: ${GAP_BAND_LABEL}`,
				penId: pens[0].id
			},
			{
				fromMs: 100,
				toMs: 200,
				colorVar: penColor(pens[2]),
				label: `C: ${GAP_BAND_LABEL}`,
				penId: pens[2].id
			}
		]);
	});

	it('欠測が無ければ空', () => {
		expect(gapTimeBands([], [pen(0, 1, 'A', 1)])).toEqual([]);
		expect(gapTimeBands([{ tagId: 1, gaps: [] }], [pen(0, 1, 'A', 1)])).toEqual([]);
	});

	it('アナログ 3 本の真ん中だけ欠測しても、列の帯は真ん中のペンの色と名前。パンで外れた帯があれば残る方のペンのもの', () => {
		const pens = [pen(0, 1, 'A', 1), pen(1, 2, 'B', 2), pen(2, 3, 'C', 3)];
		const bands = gapTimeBands(
			[
				{ tagId: 2, gaps: [{ fromMs: 100, toMs: 199 }] },
				{ tagId: 3, gaps: [{ fromMs: 1000, toMs: 1099 }] }
			],
			pens
		);
		const layout = (startMs: number, endMs: number) =>
			timeBandLayout(bands, pens, { startMs, endMs }, 1000, [], 200).lanes;
		// 両方の帯が範囲にある: B が 1 列目、C が 2 列目。
		const both = layout(0, 1200);
		expect(both.map((l) => [l.label, l.colorVar])).toEqual([
			[`B: ${GAP_BAND_LABEL}`, penColor(pens[1])],
			[`C: ${GAP_BAND_LABEL}`, penColor(pens[2])]
		]);
		// B の帯が範囲の外に出ると、C だけが一番上に残る（名前と色で C と分かる）。
		const onlyC = layout(500, 1200);
		expect(onlyC).toHaveLength(1);
		expect(onlyC[0].y).toBe(0);
		expect(onlyC[0].label).toBe(`C: ${GAP_BAND_LABEL}`);
		expect(onlyC[0].colorVar).toBe(penColor(pens[2]));
	});
});
