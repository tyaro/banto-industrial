import { describe, expect, it } from 'vitest';
import { EMPTY_PEN_STYLE, type DisplayGroup } from '#lib/banto/displayGroupsAdmin.js';
import {
	MAX_PENS,
	addPen,
	appendPens,
	defaultHubTarget,
	hasHubPens,
	penKey,
	remainingPens,
	replacePenTag,
	canAddPen,
	colorSlotVar,
	defaultColorSlot,
	draftFromGroup,
	draftProblems,
	draftToInput,
	parseAxisText,
	axisText,
	fieldErrorTabs,
	effectiveColorSlot,
	emptyDraft,
	isDraftDirty,
	movePen,
	movedGroupIds,
	reloadLatestGroup,
	removePen,
	sortFieldErrors,
	tagsUsedByOtherPens,
	thresholdSummary,
	penThresholdText,
	limitPlaceholder,
	THRESHOLDS_UNREADABLE,
	type GroupDraft
} from './groupsPageLogic';

const group: DisplayGroup = {
	id: 7,
	name: 'ライン1',
	bundle: null,
	sortOrder: 0,
	kind: 'trend',
	attributes: { timeWindowSec: 1800 },
	pens: [
		{ tagId: 1, colorSlot: null, ...EMPTY_PEN_STYLE },
		{ tagId: 2, colorSlot: 5, ...EMPTY_PEN_STYLE }
	],
	revision: 3
};

function withPens(...tagIds: (number | null)[]): GroupDraft {
	return {
		...emptyDraft(),
		name: 'g',
		pens: tagIds.map((tagId) => ({ tagId, hubTag: null, colorSlot: null, ...EMPTY_PEN_STYLE }))
	};
}

describe('下書きと保存の形（#393）', () => {
	it('読み込んだグループの下書きは、そのまま保存の形に戻る（往復）', () => {
		const draft = draftFromGroup(group);
		expect(draftToInput(draft, group.revision)).toEqual({
			name: 'ライン1',
			bundle: null,
			kind: 'trend',
			attributes: { timeWindowSec: 1800 },
			pens: [
				{ tagId: 1, colorSlot: null, ...EMPTY_PEN_STYLE },
				{ tagId: 2, colorSlot: 5, ...EMPTY_PEN_STYLE }
			],
			expectedRevision: 3
		});
	});

	it('トレンド以外では時間窓を送らない（閉じた集合の外を送らない）', () => {
		for (const kind of ['digital', 'bar', 'gauge'] as const) {
			const input = draftToInput({ ...draftFromGroup(group), kind });
			expect(input.attributes).toEqual({});
			expect('expectedRevision' in input).toBe(false);
		}
	});

	it('時間窓が無いグループは既定の 10 分で開く', () => {
		const draft = draftFromGroup({ ...group, kind: 'gauge', attributes: {} });
		expect(draft.timeWindowSec).toBe(600);
	});

	it('未保存の判定: 名前・種別・ペン・色・順番の変更は未保存、トレンド以外の時間窓は数えない', () => {
		const baseline = draftFromGroup(group);
		expect(isDraftDirty(draftFromGroup(group), baseline)).toBe(false);
		expect(isDraftDirty({ ...baseline, name: 'x' }, baseline)).toBe(true);
		expect(isDraftDirty({ ...baseline, kind: 'bar' }, baseline)).toBe(true);
		expect(isDraftDirty({ ...baseline, timeWindowSec: 60 }, baseline)).toBe(true);
		expect(isDraftDirty(movePen(baseline, 0, 1), baseline)).toBe(true);
		expect(isDraftDirty(removePen(baseline, 1), baseline)).toBe(true);
		expect(
			isDraftDirty(
				{ ...baseline, pens: [baseline.pens[0], { ...baseline.pens[1], colorSlot: 6 }] },
				baseline
			)
		).toBe(true);

		const gauge = { ...baseline, kind: 'gauge' as const };
		expect(isDraftDirty({ ...gauge, timeWindowSec: 60 }, gauge)).toBe(false);
	});

	it('タグ未選択のペンは保存の前に止める（行の番号つき）', () => {
		expect(draftProblems(withPens(1, 2))).toEqual([]);
		expect(draftProblems(withPens(1, null, null))).toEqual([
			'ペン 2 のタグを選んでください',
			'ペン 3 のタグを選んでください'
		]);
	});
});

describe('ペンの操作', () => {
	it(`ペンは ${MAX_PENS} 本まで足せる`, () => {
		let draft = emptyDraft();
		for (let i = 0; i < MAX_PENS; i += 1) {
			expect(canAddPen(draft)).toBe(true);
			draft = addPen(draft);
		}
		expect(draft.pens).toHaveLength(MAX_PENS);
		expect(canAddPen(draft)).toBe(false);
		expect(addPen(draft)).toBe(draft);
	});

	it('順番の入れ替えは端で何もしない', () => {
		const draft = withPens(1, 2, 3);
		expect(movePen(draft, 0, -1)).toBe(draft);
		expect(movePen(draft, 2, 1)).toBe(draft);
		expect(movePen(draft, 1, -1).pens.map((p) => p.tagId)).toEqual([2, 1, 3]);
		expect(movePen(draft, 1, 1).pens.map((p) => p.tagId)).toEqual([1, 3, 2]);
	});

	it('同じグループの他のペンが使っているタグは選べない', () => {
		const draft = withPens(1, null, 3);
		expect([...tagsUsedByOtherPens(draft, 0)]).toEqual(['tag:3']);
		expect([...tagsUsedByOtherPens(draft, 1)].sort()).toEqual(['tag:1', 'tag:3']);
	});

	it('色の既定はペンの位置 + 1 の枠（8 で頭打ち）、指定があればそれ', () => {
		expect([0, 1, 7, 8, 15, 20].map(defaultColorSlot)).toEqual([1, 2, 8, 9, 16, 16]);
		expect(effectiveColorSlot({ colorSlot: null }, 2)).toBe(3);
		expect(effectiveColorSlot({ colorSlot: 6 }, 2)).toBe(6);
		expect(colorSlotVar(4)).toBe('var(--banto-chart-4)');
		expect(colorSlotVar(9)).toBe('var(--banto-chart-9, var(--banto-chart-8))');
		expect(colorSlotVar(16)).toBe('var(--banto-chart-16, var(--banto-chart-8))');
	});
});

describe('しきい値の表示（記録計の側の設定を読むだけ、#532）', () => {
	it('LL / L / H / HH の順に、無いものは —', () => {
		expect(thresholdSummary({ thresholdL: 10, thresholdH: 90 })).toBe('LL — / L 10 / H 90 / HH —');
		expect(
			thresholdSummary({ thresholdLl: 0, thresholdL: 5, thresholdH: 95, thresholdHh: 100 })
		).toBe('LL 0 / L 5 / H 95 / HH 100');
	});

	it('1 つも無ければ「しきい値なし」、タグが見つからなければ —', () => {
		expect(thresholdSummary({})).toBe('しきい値なし');
		expect(thresholdSummary({ thresholdH: null })).toBe('しきい値なし');
		expect(thresholdSummary(undefined)).toBe('—');
	});
});

describe('penThresholdText（#532: 読めなかったことを「しきい値なし」に潰さない）', () => {
	const loaded = new Map([
		[2, { thresholdLl: null, thresholdL: null, thresholdH: 80, thresholdHh: null }]
	]);

	it.each<[string, number | null, boolean, typeof loaded | null, boolean, string]>([
		['タグ未選択', null, false, loaded, false, '—'],
		['タグが見つからない', 9, false, loaded, false, '—'],
		['しきい値を読み込み中', 2, true, null, false, '—'],
		['しきい値を読めなかった', 2, true, null, true, THRESHOLDS_UNREADABLE],
		['設定のあるタグ', 2, true, loaded, false, 'LL — / L — / H 80 / HH —'],
		['設定の無いタグ（既定）', 3, true, loaded, false, 'しきい値なし']
	])('%s', (_label, tagId, tagKnown, thresholds, failed, expected) => {
		expect(penThresholdText(tagId, tagKnown, thresholds, failed)).toBe(expected);
	});
});

describe('limitPlaceholder（管理線の入力はタグのしきい値の設定から読む）', () => {
	const loaded = new Map([
		[2, { thresholdLl: null, thresholdL: null, thresholdH: 80, thresholdHh: null }]
	]);
	it.each<
		[string, number | null, typeof loaded | null, boolean, 'thresholdH' | 'thresholdHh', string]
	>([
		['タグがまだ無い', null, loaded, false, 'thresholdH', 'タグの設定なし'],
		['読めなかった', 2, null, true, 'thresholdH', `タグのしきい値: ${THRESHOLDS_UNREADABLE}`],
		['まだ読んでいない', 2, null, false, 'thresholdH', ''],
		['値がある', 2, loaded, false, 'thresholdH', 'タグ: 80'],
		['値が無い', 2, loaded, false, 'thresholdHh', 'タグの設定なし']
	])('%s', (_label, tagId, thresholds, failed, key, expected) => {
		expect(limitPlaceholder(tagId, thresholds, failed, key)).toBe(expected);
	});
});

describe('グループの並べ替え', () => {
	const groups = [{ id: 1 }, { id: 2 }, { id: 3 }];
	it('1 つ動かした ID の並びを返し、端・不明なら null', () => {
		expect(movedGroupIds(groups, 2, -1)).toEqual([2, 1, 3]);
		expect(movedGroupIds(groups, 2, 1)).toEqual([1, 3, 2]);
		expect(movedGroupIds(groups, 1, -1)).toBeNull();
		expect(movedGroupIds(groups, 3, 1)).toBeNull();
		expect(movedGroupIds(groups, 99, 1)).toBeNull();
	});
});

describe('サーバーの検証エラーの振り分け', () => {
	it('欄・ペンの行・版の食い違い・その他に分け、どれも捨てない', () => {
		const sorted = sortFieldErrors([
			{ field: 'name', message: '既に使用されています' },
			{ field: 'kind', message: '種別' },
			{ field: 'attributes.timeWindowSec', message: '時間窓' },
			{ field: 'attributes.color', message: '使えない項目' },
			{ field: 'pens', message: '8 本まで' },
			{ field: 'pens[2].tagId', message: 'タグが見つかりません' },
			{ field: 'pens[2].colorSlot', message: '色' },
			{ field: 'pens[0].tagId', message: '重複' },
			{ field: 'expectedRevision', message: '先に更新されました' },
			{ field: 'displayGroups', message: '16 個まで' }
		]);
		expect(sorted).toEqual({
			name: ['既に使用されています'],
			bundle: [],
			kind: ['種別'],
			timeWindowSec: ['時間窓'],
			pens: ['8 本まで'],
			hubTagGroup: [],
			penRows: { 0: ['重複'], 2: ['タグが見つかりません', '色'] },
			revision: ['先に更新されました'],
			other: ['使えない項目', '16 個まで']
		});
	});
});

describe('欄のエラーがあるタブ', () => {
	it('設定の欄とペンの欄を分け、無ければどちらも false', () => {
		expect(fieldErrorTabs(sortFieldErrors([]))).toEqual({ settings: false, pens: false });
		expect(fieldErrorTabs(sortFieldErrors([{ field: 'name', message: 'a' }]))).toEqual({
			settings: true,
			pens: false
		});
		expect(
			fieldErrorTabs(sortFieldErrors([{ field: 'attributes.timeWindowSec', message: 'a' }]))
		).toEqual({ settings: true, pens: false });
		expect(fieldErrorTabs(sortFieldErrors([{ field: 'pens[1].tagId', message: 'a' }]))).toEqual({
			settings: false,
			pens: true
		});
		expect(
			fieldErrorTabs(
				sortFieldErrors([
					{ field: 'pens', message: 'a' },
					{ field: 'kind', message: 'b' }
				])
			)
		).toEqual({ settings: true, pens: true });
	});

	it('版の食い違い・その他だけならどちらでもない（それぞれ別の所に出る）', () => {
		expect(
			fieldErrorTabs(
				sortFieldErrors([
					{ field: 'expectedRevision', message: 'a' },
					{ field: 'x', message: 'b' }
				])
			)
		).toEqual({ settings: false, pens: false });
	});
});

describe('「最新の内容を読み込む」（オーナーレビュー P2-2・P2-5）', () => {
	/** 後から解決・失敗させられる取得（遅れて届く応答の再現）。 */
	function deferred<T>() {
		let resolve!: (value: T) => void;
		let reject!: (err: unknown) => void;
		const promise = new Promise<T>((res, rej) => {
			resolve = res;
			reject = rej;
		});
		return { promise, resolve, reject };
	}
	const latest: DisplayGroup = { ...group, name: 'ライン1（他の人が更新）', revision: 4 };
	const describeError = (err: unknown) => String(err);

	it('読めたら最新の行で開き直す', async () => {
		const load = deferred<DisplayGroup[]>();
		const pending = reloadLatestGroup({
			id: group.id,
			load: () => load.promise,
			isCurrent: () => true,
			describeError
		});
		load.resolve([latest]);
		expect(await pending).toEqual({ kind: 'open', group: latest, groups: [latest] });
	});

	it('待っている間に選択・編集が変わったら、遅れて届いた応答で開き直さない（P2-2）', async () => {
		// 反証: `reloadLatestGroup` の `isCurrent()` の確認を消すと、この結果が `open` になって落ちる。
		let generation = 1;
		const load = deferred<DisplayGroup[]>();
		const pending = reloadLatestGroup({
			id: group.id,
			load: () => load.promise,
			isCurrent: () => generation === 1,
			describeError
		});
		generation = 2; // 別のグループを開いた・新規作成を始めた
		load.resolve([latest]);
		expect(await pending).toEqual({ kind: 'stale' });
	});

	it('読めなかったら古い行で開き直さず、理由を返す（P2-5）', async () => {
		// 反証: 失敗を握って一覧の古い内容で続ける形（修正前の `reloadGroups()` の振る舞い）にすると落ちる。
		const load = deferred<DisplayGroup[]>();
		const pending = reloadLatestGroup({
			id: group.id,
			load: () => load.promise,
			isCurrent: () => true,
			describeError
		});
		load.reject(new Error('サーバーに接続できません'));
		expect(await pending).toEqual({ kind: 'failed', message: 'Error: サーバーに接続できません' });
	});

	it('読めなかったが、その間に選択が変わっていたら何もしない', async () => {
		let current = true;
		const load = deferred<DisplayGroup[]>();
		const pending = reloadLatestGroup({
			id: group.id,
			load: () => load.promise,
			isCurrent: () => current,
			describeError
		});
		current = false;
		load.reject(new Error('x'));
		expect(await pending).toEqual({ kind: 'stale' });
	});

	it('読めたがグループが無ければ deleted', async () => {
		const other = { ...group, id: 99 };
		expect(
			await reloadLatestGroup({
				id: group.id,
				load: async () => [other],
				isCurrent: () => true,
				describeError
			})
		).toEqual({ kind: 'deleted', groups: [other] });
	});
});

const hubRow = {
	externalName: 'HUB/G/T1',
	name: 'T1',
	dataType: 'f32',
	unit: 'degC',
	decimals: 1
};

function hubPen(colorSlot: number | null = null) {
	return { tagId: null, hubTag: hubRow, colorSlot, ...EMPTY_PEN_STYLE };
}

describe('Hub のタグのペン（#1179 PR6b）', () => {
	const target = { kind: 'existing', collectionGroupId: 9 } as const;

	it('hubTag のペンは hubTag で送り、登録先 hubTagGroup を付ける（tagId のペンだけなら付けない）', () => {
		const draft = { ...withPens(1), hubTarget: target };
		expect(draftToInput(draft).hubTagGroup).toBeUndefined();
		const withHub = { ...draft, pens: [...draft.pens, hubPen(3)] };
		const input = draftToInput(withHub);
		expect(input.pens).toEqual([
			{ tagId: 1, colorSlot: null, ...EMPTY_PEN_STYLE },
			{ hubTag: hubRow, colorSlot: 3, ...EMPTY_PEN_STYLE }
		]);
		expect(input.hubTagGroup).toEqual({ collectionGroupId: 9 });
	});

	it('新しいグループへ登録するときは名前を trim して newGroup で送る', () => {
		const draft = {
			...emptyDraft(),
			pens: [hubPen()],
			hubTarget: { kind: 'new', name: ' Hub のタグ ', periodMs: 500 } as const
		};
		expect(draftToInput(draft).hubTagGroup).toEqual({
			newGroup: { name: 'Hub のタグ', periodMs: 500 }
		});
	});

	it('未保存の判定: hubTag のペンの追加・登録先の変更は未保存、hubTag が無ければ登録先は無関係', () => {
		const baseline = draftFromGroup(group);
		const added = { ...baseline, pens: [...baseline.pens, hubPen()], hubTarget: target };
		expect(isDraftDirty(added, baseline)).toBe(true);
		expect(
			isDraftDirty({ ...added, hubTarget: { kind: 'existing', collectionGroupId: 10 } }, added)
		).toBe(true);
		expect(isDraftDirty({ ...baseline, hubTarget: target }, baseline)).toBe(false);
	});

	it('重複判定のキーは tag:<id> と hub:<外部名>', () => {
		expect(penKey({ tagId: 4, hubTag: null })).toBe('tag:4');
		expect(penKey({ tagId: null, hubTag: hubRow })).toBe('hub:HUB/G/T1');
		expect(penKey({ tagId: null, hubTag: null })).toBeNull();
		const draft = { ...withPens(1), pens: [...withPens(1).pens, hubPen()] };
		expect([...tagsUsedByOtherPens(draft, 0)]).toEqual(['hub:HUB/G/T1']);
		expect([...tagsUsedByOtherPens(draft)].sort()).toEqual(['hub:HUB/G/T1', 'tag:1']);
	});

	it('draftProblems: タグ未選択と、hubTag のペンの登録先の不備を止める', () => {
		expect(draftProblems({ ...withPens(null), hubTarget: null })).toEqual([
			'ペン 1 のタグを選んでください'
		]);
		const noGroup = { ...emptyDraft(), pens: [hubPen()], hubTarget: null };
		expect(draftProblems(noGroup)).toHaveLength(1);
		const emptyName = {
			...noGroup,
			hubTarget: { kind: 'new', name: ' ', periodMs: 1000 } as const
		};
		expect(draftProblems(emptyName)[0]).toContain('名前');
		expect(draftProblems({ ...noGroup, hubTarget: target })).toEqual([]);
	});

	it('既定の登録先: Hub のグループがあれば最初のもの、無ければ「Hub のタグ」の新しいグループ', () => {
		expect(defaultHubTarget([{ id: 5 }, { id: 6 }])).toEqual({
			kind: 'existing',
			collectionGroupId: 5
		});
		expect(defaultHubTarget([])).toEqual({ kind: 'new', name: 'Hub のタグ', periodMs: 1000 });
	});

	it('appendPens: 残りを超えるなら黙って一部だけ足さず、何も足さない。hubTag を足すと登録先が決まる', () => {
		const draft = withPens(...Array.from({ length: MAX_PENS - 2 }, (_, i) => i + 1));
		expect(remainingPens(draft)).toBe(2);
		const three = [hubPen(), hubPen(), hubPen()];
		expect(appendPens(draft, three, target)).toBe(draft);
		const added = appendPens(draft, [hubPen()], target);
		expect(added.pens).toHaveLength(MAX_PENS - 1);
		expect(added.hubTarget).toEqual(target);
		expect(hasHubPens(added)).toBe(true);
		// 登録先が決まっているときは保つ。
		const kept = appendPens(
			{ ...added, hubTarget: { kind: 'existing', collectionGroupId: 1 } },
			[hubPen()],
			target
		);
		expect(kept.hubTarget).toEqual({ kind: 'existing', collectionGroupId: 1 });
	});

	it('replacePenTag: タグを置き換えても色は保つ', () => {
		const draft = {
			...withPens(1, 2),
			pens: [{ tagId: 1, hubTag: null, colorSlot: 6, ...EMPTY_PEN_STYLE }]
		};
		const replaced = replacePenTag(draft, 0, hubPen(), target);
		expect(replaced.pens[0]).toMatchObject({ tagId: null, hubTag: hubRow, colorSlot: 6 });
		expect(replaced.hubTarget).toEqual(target);
		expect(replacePenTag(draft, 5, hubPen(), target)).toBe(draft);
	});

	it('hubTag・hubTagGroup の誤りの位置を振り分ける', () => {
		const sorted = sortFieldErrors([
			{ field: 'pens[1].hubTag.dataType', message: '型' },
			{ field: 'pens[1].hubTag', message: '登録済み' },
			{ field: 'hubTagGroup.newGroup.name', message: '名前' },
			{ field: 'hubTagGroup', message: '登録先' }
		]);
		expect(sorted.penRows).toEqual({ 1: ['型', '登録済み'] });
		expect(sorted.hubTagGroup).toEqual(['名前', '登録先']);
		expect(sorted.other).toEqual([]);
		expect(fieldErrorTabs(sorted)).toEqual({ settings: false, pens: true });
		expect(
			fieldErrorTabs(sortFieldErrors([{ field: 'hubTagGroup.collectionGroupId', message: 'x' }]))
		).toEqual({ settings: false, pens: true });
	});
});

describe('束（#1207・#1231 PR 5b）', () => {
	it('束の入力は前後の空白を除いて送り、空は null（束なし）にする', () => {
		const draft = draftFromGroup(group);
		expect(draftToInput({ ...draft, bundle: '  ライン A ' }).bundle).toBe('ライン A');
		expect(draftToInput({ ...draft, bundle: '   ' }).bundle).toBeNull();
		expect(draftToInput({ ...draft, bundle: '' }).bundle).toBeNull();
	});

	it('読み込んだ束は下書きに入り、変えると未保存になる', () => {
		const baseline = draftFromGroup({ ...group, bundle: 'A' });
		expect(baseline.bundle).toBe('A');
		expect(draftFromGroup(group).bundle).toBe('');
		expect(isDraftDirty({ ...baseline, bundle: 'B' }, baseline)).toBe(true);
		expect(isDraftDirty({ ...baseline, bundle: ' A ' }, baseline)).toBe(false);
	});

	it('束の誤りは「設定」のタブに出す', () => {
		const sorted = sortFieldErrors([{ field: 'bundle', message: '50 文字以内' }]);
		expect(sorted.bundle).toEqual(['50 文字以内']);
		expect(fieldErrorTabs(sorted)).toEqual({ settings: true, pens: false });
	});
});

describe('ペンの属性の往復（#1207・#1231 PR 6a）', () => {
	const styled: DisplayGroup = {
		...group,
		pens: [
			{
				tagId: 1,
				colorSlot: 3,
				label: '入口',
				unit: '℃',
				decimals: 2,
				lineStyle: 'dashDot',
				lineWidth: 2.5,
				marker: 'diamond',
				markerSize: 6,
				axis: 'right',
				yMin: -1,
				yMax: 9,
				limitLines: true,
				limitHh: 8,
				limitH: 7,
				limitL: 1,
				limitLl: null,
				bitStyle: 'band',
				bitBandHeight: 24
			},
			{ tagId: 2, colorSlot: null, ...EMPTY_PEN_STYLE }
		]
	};

	it('読んだ属性を保存の本文にそのまま載せる（画面で保存し直しても消えない）', () => {
		const draft = draftFromGroup(styled);
		expect(draft.pens[0]).toMatchObject({
			label: '入口',
			lineWidth: 2.5,
			axis: 'right',
			yMax: 9,
			limitLines: true,
			limitH: 7,
			bitStyle: 'band',
			bitBandHeight: 24
		});
		const input = draftToInput(draft, styled.revision);
		expect(input.pens).toEqual([styled.pens[0], styled.pens[1]]);
	});

	it('サーバーがキーを省いても null として送る', () => {
		const bare = { ...group, pens: [{ tagId: 1, colorSlot: null }] } as unknown as DisplayGroup;
		const input = draftToInput(draftFromGroup(bare));
		expect(input.pens[0]).toEqual({ tagId: 1, colorSlot: null, ...EMPTY_PEN_STYLE });
	});

	it('属性の違いは未保存として拾い、同じなら拾わない', () => {
		const baseline = draftFromGroup(styled);
		expect(isDraftDirty(draftFromGroup(styled), baseline)).toBe(false);
		for (const change of [
			{ label: '出口' },
			{ lineStyle: 'solid' as const },
			{ yMin: 0 },
			{ limitLines: false },
			{ limitH: 6 },
			{ bitStyle: 'step' as const },
			{ bitBandHeight: 16 }
		]) {
			const pens = [{ ...baseline.pens[0], ...change }, baseline.pens[1]];
			expect(isDraftDirty({ ...baseline, pens }, baseline)).toBe(true);
		}
	});

	it('足したペン・タグを置き換えたペンの属性は全部 null（置き換えでも色だけ保つ）', () => {
		const added = addPen(draftFromGroup(styled));
		expect(added.pens[2]).toMatchObject(EMPTY_PEN_STYLE);
		const draft = draftFromGroup(styled);
		const replaced = replacePenTag(
			draft,
			0,
			{ tagId: 9, hubTag: null, colorSlot: null, ...EMPTY_PEN_STYLE },
			defaultHubTarget([])
		);
		expect(replaced.pens[0]).toMatchObject({ tagId: 9, colorSlot: 3, ...EMPTY_PEN_STYLE });
	});
});

describe('ペンの属性の入力（#1207・#1231 PR 6b-2）', () => {
	const pen = (extra: Record<string, unknown>) => ({
		...withPens(1),
		pens: [{ ...withPens(1).pens[0], ...extra }]
	});

	it('縦軸の入力の文字: 空は null、途中の文字は黙って null にせず保存を止める', () => {
		expect(parseAxisText('')).toBeNull();
		expect(parseAxisText(' 1.5 ')).toBe(1.5);
		expect(parseAxisText('-')).toBe('invalid');
		expect(parseAxisText('1e')).toBe('invalid');
		expect(parseAxisText('Infinity')).toBe('invalid');
		expect(draftProblems(pen({ texts: { yMin: '-' } }))).toContain(
			'ペン 1 の縦軸の最小が数ではありません'
		);
		expect(draftProblems(pen({ texts: { yMax: '1e' } }))).toContain(
			'ペン 1 の縦軸の最大が数ではありません'
		);
		expect(draftProblems(pen({ texts: { yMin: '1', yMax: '2' } }))).toEqual([]);
	});

	it('最小 ≥ 最大は止める（値でも入力の文字でも）', () => {
		expect(draftProblems(pen({ texts: { yMin: '5', yMax: '5' } }))).toHaveLength(1);
		expect(draftProblems(pen({ yMin: 9, yMax: 3 }))).toHaveLength(1);
		expect(draftProblems(pen({ texts: { yMin: '', yMax: '5' } }))).toEqual([]);
	});

	it('入力して元の値に戻したら未保存ではない。往復で属性が変わらない', () => {
		const base = draftFromGroup({
			...group,
			pens: [{ tagId: 1, colorSlot: null, ...EMPTY_PEN_STYLE, yMin: 1.5, label: 'A' }]
		});
		expect(axisText(base.pens[0], 'yMin')).toBe('1.5');
		const edited = { ...base, pens: [{ ...base.pens[0], texts: { yMin: '2' } }] };
		expect(isDraftDirty(edited, base)).toBe(true);
		const back = { ...base, pens: [{ ...base.pens[0], texts: { yMin: '1.50' } }] };
		expect(isDraftDirty(back, base)).toBe(false);
		const partial = { ...base, pens: [{ ...base.pens[0], texts: { yMin: '-' } }] };
		expect(isDraftDirty(partial, base)).toBe(true);
		expect(draftToInput(base).pens[0]).toMatchObject({ yMin: 1.5, label: 'A', yMax: null });
		expect(draftToInput(edited).pens[0]).toMatchObject({ yMin: 2 });
	});

	it('管理線の入力: 数でなければ止め、上書きどうしの順序（LL ≦ L ≦ H ≦ HH）を設定したものだけ比べる', () => {
		expect(draftProblems(pen({ texts: { limitHh: '9x' } }))).toContain(
			'ペン 1 の管理線の HH が数ではありません'
		);
		expect(draftProblems(pen({ texts: { limitLl: '-' } }))).toContain(
			'ペン 1 の管理線の LL が数ではありません'
		);
		expect(
			draftProblems(pen({ texts: { limitHh: '90', limitH: '80', limitL: '20', limitLl: '10' } }))
		).toEqual([]);
		expect(draftProblems(pen({ texts: { limitHh: '70', limitH: '80' } }))).toHaveLength(1);
		expect(draftProblems(pen({ limitH: 5, limitL: 6 }))).toHaveLength(1);
		// 設定していない間は比べない（HH と LL だけ）。
		expect(draftProblems(pen({ limitHh: 10, limitLl: 1 }))).toEqual([]);
		expect(draftProblems(pen({ limitH: 5, limitL: 5 }))).toEqual([]);
	});

	it('管理線の入力して元の値に戻したら未保存ではない。チェックを外しても値は残る', () => {
		const base = draftFromGroup({
			...group,
			pens: [{ tagId: 1, colorSlot: null, ...EMPTY_PEN_STYLE, limitLines: true, limitH: 80 }]
		});
		const edited = { ...base, pens: [{ ...base.pens[0], texts: { limitH: '85' } }] };
		expect(isDraftDirty(edited, base)).toBe(true);
		expect(draftToInput(edited).pens[0]).toMatchObject({ limitH: 85, limitLines: true });
		const back = { ...base, pens: [{ ...base.pens[0], texts: { limitH: '80.0' } }] };
		expect(isDraftDirty(back, base)).toBe(false);
		const off = { ...base, pens: [{ ...base.pens[0], limitLines: null }] };
		expect(draftToInput(off).pens[0]).toMatchObject({ limitLines: null, limitH: 80 });
		expect(isDraftDirty(off, base)).toBe(true);
	});

	it('凡例の名前・単位は trim して空は null、文字数（code point）の上限で止める', () => {
		const input = draftToInput(pen({ label: '  温度 ', unit: '   ' }));
		expect(input.pens[0]).toMatchObject({ label: '温度', unit: null });
		expect(draftProblems(pen({ label: '😀'.repeat(64) }))).toEqual([]);
		expect(draftProblems(pen({ label: '😀'.repeat(65) }))).toHaveLength(1);
		expect(draftProblems(pen({ unit: 'a'.repeat(17) }))).toHaveLength(1);
		expect(isDraftDirty(pen({ label: ' ' }), pen({ label: null }))).toBe(false);
	});

	it('属性の field_errors はペンの行に出る（other に落とさない）', () => {
		const sorted = sortFieldErrors([
			{ field: 'pens[1].label', message: 'a' },
			{ field: 'pens[1].yMax', message: 'b' },
			{ field: 'pens[0].markerSize', message: 'c' }
		]);
		expect(sorted.penRows).toEqual({ 1: ['a', 'b'], 0: ['c'] });
		expect(sorted.other).toEqual([]);
	});
});
