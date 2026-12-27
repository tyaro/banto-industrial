import { describe, expect, it } from 'vitest';
import {
	createDockState,
	threePaneDockLayout,
	threePaneSavedLayout,
	type DockLayout
} from '@banto/dock-svelte';
import { lowScreenDefaultLayout } from './dockLogBand.svelte';
import {
	isRightPlainlyDocked,
	RightAutoCollapse,
	widthZone,
	withRightRestored
} from './dockRightAutoCollapse.svelte';

/** `/tags` の既定の配置（低い画面ではログが下端の帯）。 */
function defaultLayout(viewportHeight = 614): DockLayout {
	const layout = threePaneDockLayout({
		hostWidth: 1093,
		hostHeight: 500,
		panels: {
			left: { title: '左' },
			center: { title: '中央' },
			right: { title: '右' },
			extra: [
				{ id: 'log', title: 'ログ', initial: { edge: 'bottom' } },
				{ id: 'watch', title: '見張り' }
			]
		}
	});
	return lowScreenDefaultLayout(layout, viewportHeight);
}

const saved = (layout: DockLayout) => JSON.stringify(threePaneSavedLayout(layout));

function setup(options: { width?: number; layout?: DockLayout; load?: boolean } = {}) {
	const dock = createDockState(options.layout ?? defaultLayout());
	const env = { width: options.width ?? 1093, narrow: false, editing: false, result: 'saved' };
	const commits: { json: string; reason: string }[] = [];
	const collapse = new RightAutoCollapse({
		dock,
		width: () => env.width,
		narrow: () => env.narrow,
		editing: () => env.editing,
		commit: async (value, reason: 'user' | 'reset') => {
			commits.push({ json: JSON.stringify(value), reason });
			return env.result;
		}
	});
	/** 部品の `onLayoutCommit`（今の配置をそのまま報告する）。 */
	const report = (reason: 'user' | 'reset' = 'user') =>
		collapse.report(JSON.parse(saved(dock.layout)), reason);
	if (options.load !== false) collapse.loaded();
	const set = (next: Partial<typeof env>) => {
		Object.assign(env, next);
		collapse.step();
	};
	return { dock, env, collapse, commits, report, set };
}

describe('widthZone', () => {
	it('901px 以上 1200px 未満が中間の幅', () => {
		expect([900, 901, 1093, 1199, 1200, 1280, 0].map(widthZone)).toEqual([
			'narrow',
			'middle',
			'middle',
			'middle',
			'wide',
			'wide',
			'wide'
		]);
	});
});

describe('withRightRestored（保存へ渡す配置）', () => {
	it.each([
		['ログが帯', 614],
		['ログが下に開く', 1080]
	])('畳んだだけなら、畳む前と同じ文字列になる（%s）', (_name, height) => {
		const before = defaultLayout(height);
		const dock = createDockState(before);
		expect(dock.autoHideRegion('right', { edge: 'right' })).toBe(true);
		expect(saved(dock.layout)).not.toBe(saved(before));
		const restored = withRightRestored(JSON.parse(saved(dock.layout)));
		expect(JSON.stringify(restored)).toBe(saved(before));
	});

	it('畳んでいる間のほかの変更は残し、右だけを開いた形に戻す', () => {
		const dock = createDockState(defaultLayout());
		dock.autoHideRegion('right', { edge: 'right' });
		dock.dismiss('left');
		const restored = withRightRestored(JSON.parse(saved(dock.layout))) as { layout: DockLayout };
		expect(isRightPlainlyDocked(restored.layout)).toBe(true);
		expect(createDockState(restored.layout).isVisible('left')).toBe(false);
	});

	it('右が帯に無ければそのまま返す', () => {
		const value = JSON.parse(saved(defaultLayout()));
		expect(withRightRestored(value)).toBe(value);
	});
});

describe('RightAutoCollapse', () => {
	it('配置の読み込みが決着するまで、保存値を当てている間は畳まない', async () => {
		const t = setup({ load: false });
		t.collapse.step();
		expect(t.collapse.collapsed).toBe(false);
		const end = t.collapse.begin();
		t.collapse.loaded();
		expect(t.collapse.collapsed).toBe(false);
		end();
		expect(t.collapse.collapsed).toBe(true);
	});

	it('中間の幅で畳み、広げると元の配置に戻す。どちらも変更として渡さない', async () => {
		const t = setup({ width: 1280 });
		const before = saved(t.dock.layout);
		await t.report();
		expect(t.commits).toHaveLength(1);
		t.set({ width: 1093 });
		expect(t.dock.isAutoHidden('right')).toBe(true);
		await t.report();
		t.set({ width: 1280 });
		expect(saved(t.dock.layout)).toBe(before);
		await t.report();
		expect(t.commits).toEqual([{ json: before, reason: 'user' }]);
	});

	it('保存できなかった配置は、同じ内容でも次の報告でまた渡す', async () => {
		const t = setup();
		t.env.result = 'failed';
		await t.report();
		await Promise.resolve();
		await t.report();
		expect(t.commits).toHaveLength(2);
	});

	it('編集中は畳まず、閉じると畳む（ページが編集のために開いた分は数えない）', () => {
		const t = setup();
		t.set({ editing: true });
		const end = t.collapse.begin();
		t.dock.restoreAutoHidden('right');
		t.collapse.step();
		end();
		expect(isRightPlainlyDocked(t.dock.layout)).toBe(true);
		t.set({ editing: false });
		expect(t.collapse.collapsed).toBe(true);
	});

	it.each([
		['ボタン・メニュー', (t: ReturnType<typeof setup>) => t.collapse.open()],
		[
			'帯のピン',
			(t: ReturnType<typeof setup>) => {
				t.dock.restoreAutoHidden('right');
				t.collapse.step();
			}
		]
	])('利用者が開いたら、中間の幅を出るまで畳まない（%s）', (_name, open) => {
		const t = setup();
		open(t);
		expect(t.collapse.collapsed).toBe(false);
		t.set({ editing: true });
		t.set({ editing: false });
		expect(isRightPlainlyDocked(t.dock.layout)).toBe(true);
		t.set({ width: 1280 });
		t.set({ width: 1093 });
		expect(t.collapse.collapsed).toBe(true);
	});

	it('利用者が閉じた・帯にした・浮かせた・タブの組に入れた・折りたたんだ右には触らない', () => {
		const arrange: ((dock: ReturnType<typeof createDockState>) => void)[] = [
			(dock) => dock.dismiss('right'),
			(dock) => void dock.autoHideRegion('right', { edge: 'right' }),
			(dock) => dock.undockPanel('right'),
			(dock) => dock.dockExisting('right', 'center', 'center'),
			(dock) => dock.setDockedCollapsed('right', true)
		];
		for (const change of arrange) {
			const dock = createDockState(defaultLayout());
			change(dock);
			const before = saved(dock.layout);
			expect(before).not.toBe(saved(defaultLayout()));
			const t = setup({ layout: JSON.parse(before).layout as DockLayout });
			expect(t.collapse.collapsed).toBe(false);
			t.set({ width: 1280 });
			expect(saved(t.dock.layout)).toBe(before);
		}
	});

	type Dock = ReturnType<typeof createDockState>;
	const movedAway: [string, (dock: Dock) => void][] = [
		['中央の左', (dock) => dock.dockExisting('right', 'center', 'left')],
		['中央の上', (dock) => dock.dockExisting('right', 'center', 'top')],
		['中央の下', (dock) => dock.dockExisting('right', 'center', 'bottom')],
		['左端', (dock) => dock.dockExistingAtEdge('right', 'left')],
		['上端', (dock) => dock.dockExistingAtEdge('right', 'top')],
		['下端', (dock) => dock.dockExistingAtEdge('right', 'bottom')]
	];

	const moved = (move: (dock: Dock) => void): DockLayout => {
		const dock = createDockState(defaultLayout());
		move(dock);
		expect(saved(dock.layout)).not.toBe(saved(defaultLayout()));
		return JSON.parse(saved(dock.layout)).layout as DockLayout;
	};

	it.each(movedAway)('利用者が単独で動かした右は畳まない（%s）', (_name, move) => {
		const layout = moved(move);
		const before = saved(layout);
		for (const width of [1093, 1280]) {
			const t = setup({ width, layout });
			t.set({ width: 1093 });
			expect(t.collapse.collapsed).toBe(false);
			expect(saved(t.dock.layout)).toBe(before);
			expect(t.commits).toEqual([]);
		}
	});

	it.each(movedAway)(
		'中間の幅で開いた右を動かした後は、編集の開閉でも再読込でも畳まない（%s）',
		(_name, move) => {
			const t = setup();
			t.collapse.open();
			move(t.dock);
			t.collapse.step();
			const before = saved(t.dock.layout);
			t.set({ editing: true });
			t.set({ editing: false });
			expect(t.collapse.collapsed).toBe(false);
			expect(saved(t.dock.layout)).toBe(before);

			const reloaded = setup({ layout: JSON.parse(before).layout as DockLayout });
			reloaded.set({ editing: true });
			reloaded.set({ editing: false });
			expect(reloaded.collapse.collapsed).toBe(false);
			expect(saved(reloaded.dock.layout)).toBe(before);
		}
	);

	it.each<[string, (dock: Dock) => void]>([
		['既定', () => {}],
		['ツリーを隠した', (dock) => dock.dismiss('left')],
		['画面の右端へ動かした', (dock) => dock.dockExistingAtEdge('right', 'right')]
	])('右端の列にある右は、中間の幅で読み込むと畳む（%s）', (_name, arrange) => {
		const dock = createDockState(defaultLayout());
		arrange(dock);
		const t = setup({ layout: JSON.parse(saved(dock.layout)).layout as DockLayout });
		expect(t.collapse.collapsed).toBe(true);
	});

	it('畳んだ右を利用者が動かした後は、その配置をそのまま渡す', async () => {
		const t = setup();
		t.collapse.open();
		t.dock.autoHideRegion('right', { edge: 'right' });
		t.collapse.step();
		await t.report();
		expect(t.commits.at(-1)?.json).toBe(saved(t.dock.layout));
		expect(t.collapse.collapsed).toBe(false);
	});

	it('狭い表示の間は触らず、広い幅へ戻ると元の配置に戻す', () => {
		const t = setup();
		const banded = saved(t.dock.layout);
		t.set({ width: 880, narrow: true });
		expect(t.collapse.collapsed).toBe(false);
		expect(saved(t.dock.layout)).toBe(banded);
		t.set({ width: 1280 });
		expect(saved(t.dock.layout)).toBe(banded);
		t.set({ narrow: false });
		expect(saved(t.dock.layout)).toBe(saved(defaultLayout()));
	});

	it('「既定に戻す」の後は、自分で開いた後でもまた畳み、既定の配置を渡す', async () => {
		const t = setup();
		t.collapse.open();
		const end = t.collapse.begin();
		t.dock.hydrate(JSON.stringify(defaultLayout()));
		await t.report('reset');
		t.collapse.forget();
		end();
		expect(t.collapse.collapsed).toBe(true);
		await t.report();
		expect(t.commits).toEqual([{ json: saved(defaultLayout()), reason: 'reset' }]);
	});
});
