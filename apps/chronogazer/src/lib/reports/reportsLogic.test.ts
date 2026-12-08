import { describe, expect, it } from 'vitest';
import type { Report } from '#lib/banto/reportsAdmin.js';
import {
	MAX_ITEMS_PER_PAGE,
	addItemBlocker,
	availableAggregations,
	canAddItem,
	draftAfterReload,
	draftFromReport,
	draftProblems,
	draftToInput,
	emptyDraft,
	fiscalMonthForKind,
	isDraftDirty,
	itemErrorKey,
	limitSummary,
	mapFieldErrors,
	moveItemToPage,
	moveWithin,
	reloadNeedsConfirm,
	newItemFor,
	tailDefaults,
	withAggregation,
	type ItemDraft,
	type PageDraft
} from './reportsLogic';

const item = (over: Partial<ItemDraft> = {}): ItemDraft => ({
	tagId: 1,
	heading: '',
	aggregation: 'average',
	unit: '',
	decimals: null,
	...tailDefaults('average'),
	...over
});
const pageOf = (n: number): PageDraft => ({
	heading: '',
	items: Array.from({ length: n }, () => item())
});

describe('雛形・種類・既定', () => {
	it('空の帳票は日報・有効・空のページ 1 つ', () => {
		expect(emptyDraft()).toEqual({
			name: '',
			kind: 'daily',
			enabled: true,
			title: '',
			stampLabels: [],
			fiscalYearStartMonth: null,
			pages: [{ heading: '', items: [] }]
		});
	});

	it('年度の始まりの月は年報だけ（既定 4・今の値は保つ）', () => {
		expect(fiscalMonthForKind('yearly', null)).toBe(4);
		expect(fiscalMonthForKind('yearly', 10)).toBe(10);
		expect(fiscalMonthForKind('daily', 10)).toBeNull();
		expect(fiscalMonthForKind('monthly', null)).toBeNull();
	});

	it('末尾の印の既定: 平均は合計なし、積算・1 だった時間は 4 つ全部', () => {
		expect(tailDefaults('average')).toEqual({
			tailMax: true,
			tailMin: true,
			tailAvg: true,
			tailSum: false
		});
		for (const agg of ['integral', 'on_time'] as const) {
			expect(tailDefaults(agg)).toEqual({
				tailMax: true,
				tailMin: true,
				tailAvg: true,
				tailSum: true
			});
		}
	});

	it('集計の種類を変えると印を既定に戻し、1 だった時間は桁を null にする', () => {
		const changed = withAggregation(item({ decimals: 2, tailSum: false }), 'on_time');
		expect(changed).toMatchObject({ aggregation: 'on_time', decimals: null, tailSum: true });
		expect(withAggregation(item({ decimals: 2 }), 'integral').decimals).toBe(2);
		expect(withAggregation(changed, 'average').tailSum).toBe(false);
	});
});

describe('availableAggregations / newItemFor', () => {
	it('数値は平均、bit は 1 だった時間', () => {
		expect(availableAggregations('f32', undefined)).toEqual(['average']);
		expect(availableAggregations('i16', 'none')).toEqual(['average']);
		expect(availableAggregations('bit', undefined)).toEqual(['on_time']);
		expect(availableAggregations('bit', 'rate')).toEqual(['on_time']);
	});

	it('積算は率かリングカウンタの設定があるときだけ', () => {
		expect(availableAggregations('u32', 'rate')).toEqual(['average', 'integral']);
		expect(availableAggregations('u32', 'ringCounter')).toEqual(['average', 'integral']);
	});

	it('タグを選んだ直後の項目は選べる最初の集計と既定の印', () => {
		expect(newItemFor(5, 'bit', undefined)).toMatchObject({
			tagId: 5,
			aggregation: 'on_time',
			tailSum: true,
			decimals: null
		});
		expect(newItemFor(6, 'f64', 'rate')).toMatchObject({ aggregation: 'average', tailSum: false });
	});
});

describe('下書きと本文の変換', () => {
	const report: Report = {
		id: 3,
		name: ' 日報A ',
		kind: 'yearly',
		enabled: false,
		title: null,
		stampLabels: ['承認'],
		fiscalYearStartMonth: 10,
		pages: [
			{
				heading: null,
				items: [
					{
						tagId: 9,
						heading: null,
						aggregation: 'on_time',
						unit: 'h',
						decimals: null,
						tailMax: true,
						tailMin: true,
						tailAvg: true,
						tailSum: true
					}
				]
			}
		],
		revision: 4,
		createdAt: '',
		updatedAt: ''
	};

	it('往復しても変わらず、空の欄は null で送る', () => {
		const draft = draftFromReport(report);
		expect(draft.title).toBe('');
		expect(isDraftDirty(draft, draftFromReport(report))).toBe(false);
		const input = draftToInput(draft, 4);
		expect(input).toMatchObject({
			name: '日報A',
			title: null,
			fiscalYearStartMonth: 10,
			expectedRevision: 4
		});
		expect(input.pages[0].heading).toBeNull();
		expect(input.pages[0].items[0]).toMatchObject({ heading: null, unit: 'h', decimals: null });
	});

	it('作成では expectedRevision を付けず、年報以外は月を送らない', () => {
		const draft = { ...draftFromReport(report), kind: 'daily' as const };
		const input = draftToInput(draft);
		expect('expectedRevision' in input).toBe(false);
		expect(input.fiscalYearStartMonth).toBeNull();
	});

	it('タグ未選択の項目は送る前に止める', () => {
		const draft = emptyDraft();
		draft.pages[0].items.push(item({ tagId: null }));
		expect(draftProblems(draft)).toEqual(['ページ 1 の項目 1 のタグを選んでください']);
	});
});

describe('並べ替え・ページ間の移動', () => {
	it('moveWithin は端では動かさない', () => {
		expect(moveWithin([1, 2, 3], 0, 1)).toEqual([2, 1, 3]);
		expect(moveWithin([1, 2, 3], 0, -1)).toEqual([1, 2, 3]);
		expect(moveWithin([1, 2, 3], 2, 1)).toEqual([1, 2, 3]);
	});

	it('moveItemToPage: 下へなら次のページの先頭、上へなら前のページの末尾', () => {
		const pages: PageDraft[] = [
			{ heading: 'a', items: [item({ tagId: 1 }), item({ tagId: 2 })] },
			{ heading: 'b', items: [item({ tagId: 3 })] }
		];
		const down = moveItemToPage(pages, 0, 1, 1);
		expect(down?.[0].items.map((i) => i.tagId)).toEqual([1]);
		expect(down?.[1].items.map((i) => i.tagId)).toEqual([2, 3]);
		const up = moveItemToPage(pages, 1, 0, -1);
		expect(up?.[0].items.map((i) => i.tagId)).toEqual([1, 2, 3]);
		expect(pages[0].items).toHaveLength(2);
		expect(moveItemToPage(pages, 0, 0, -1)).toBeNull();
		expect(moveItemToPage(pages, 1, 0, 1)).toBeNull();
	});

	it('移し先が 1 ページの上限なら移さない', () => {
		const pages = [pageOf(2), pageOf(MAX_ITEMS_PER_PAGE)];
		expect(moveItemToPage(pages, 0, 0, 1)).toBeNull();
	});
});

describe('上限の数え上げ', () => {
	it('ページごとと全体を数える', () => {
		const summary = limitSummary([pageOf(21), pageOf(3)]);
		expect(summary).toMatchObject({ total: 24, perPage: [21, 3], overPages: [0] });
		expect(summary.overTotal).toBe(false);
		expect(
			limitSummary([pageOf(20), pageOf(20), pageOf(20), pageOf(20), pageOf(20), pageOf(1)])
		).toMatchObject({ total: 101, overTotal: true });
	});

	it('足せるかと理由', () => {
		expect(canAddItem([pageOf(19)], 0)).toBe(true);
		expect(canAddItem([pageOf(20)], 0)).toBe(false);
		expect(addItemBlocker([pageOf(20)], 0)).toContain('1 ページに 20 個');
		const full = [pageOf(20), pageOf(20), pageOf(20), pageOf(20), pageOf(20), pageOf(0)];
		expect(canAddItem(full, 5)).toBe(false);
		expect(addItemBlocker(full, 5)).toContain('全体で 100 個');
		expect(addItemBlocker([pageOf(1)], 0)).toBeNull();
	});
});

describe('mapFieldErrors', () => {
	it('帳票・押印・ページ・項目の欄へ振り分け、残りは other', () => {
		const mapped = mapFieldErrors([
			{ field: 'name', message: 'n' },
			{ field: 'fiscalYearStartMonth', message: 'f' },
			{ field: 'stampLabels', message: 'too many' },
			{ field: 'stampLabels[2]', message: 's' },
			{ field: 'pages', message: 'total' },
			{ field: 'pages[1].heading', message: 'h' },
			{ field: 'pages[1].items', message: 'i' },
			{ field: 'pages[0].items[2].aggregation', message: 'a' },
			{ field: 'pages[0].items[2].unit', message: 'u' },
			{ field: 'expectedRevision', message: 'rev' },
			{ field: 'reports', message: 'x' }
		]);
		expect(mapped.report.name).toEqual(['n']);
		expect(mapped.report.stampLabels).toEqual(['too many']);
		expect(mapped.report.pages).toEqual(['total']);
		expect(mapped.report.expectedRevision).toEqual(['rev']);
		expect(mapped.stamp[2]).toEqual(['s']);
		expect(mapped.page[1]).toEqual({ heading: ['h'], items: ['i'] });
		expect(mapped.item[itemErrorKey(0, 2, 'aggregation')]).toEqual(['a']);
		expect(mapped.item[itemErrorKey(0, 2, 'unit')]).toEqual(['u']);
		expect(mapped.other).toEqual(['x']);
	});
});

describe('409 の後の読み直し', () => {
	const current = { ...emptyDraft(), name: '手元の入力' };
	const latest = { ...emptyDraft(), name: '最新' };

	it('未保存の変更があるときだけ確認が要る', () => {
		expect(reloadNeedsConfirm(true)).toBe(true);
		expect(reloadNeedsConfirm(false)).toBe(false);
	});

	it('取り消しなら入力が残り、確定したときだけ最新に替わる', () => {
		expect(draftAfterReload(current, latest, true, false)).toBe(current);
		expect(draftAfterReload(current, latest, true, true)).toBe(latest);
		expect(draftAfterReload(current, latest, false, false)).toBe(latest);
	});
});
