import { describe, expect, it } from 'vitest';
import { threePaneDockLayout, type DockLayout, type DockNode } from '@banto/dock-svelte';
import {
	LOG_BAND_MAX_VIEWPORT_HEIGHT,
	lowScreenDefaultLayout,
	lowScreenLogBand,
	startsLogInBand,
	type LogBandPane
} from './dockLogBand.svelte';

/** 部品の既定の配置（両ページと同じ: 追加パネル `log` を下の外周）。 */
function defaultLayout(hostHeight: number): DockLayout {
	return threePaneDockLayout({
		hostWidth: 1280,
		hostHeight,
		panels: {
			left: { title: '左' },
			center: { title: '中央' },
			right: { title: '右' },
			extra: [{ id: 'log', title: 'ログ', initial: { edge: 'bottom' } }]
		}
	});
}

function dockedIds(node: DockNode | null): string[] {
	if (!node) return [];
	if (node.type === 'panel') return [node.id];
	return node.children.flatMap((child) => dockedIds(child));
}

describe('startsLogInBand', () => {
	it('閾値未満なら帯、閾値以上なら開く、高さが分からなければ開く', () => {
		expect(LOG_BAND_MAX_VIEWPORT_HEIGHT).toBe(900);
		expect(startsLogInBand(614)).toBe(true); // 1366×768・125%
		expect(startsLogInBand(720)).toBe(true); // 1280×720
		expect(startsLogInBand(899)).toBe(true);
		expect(startsLogInBand(900)).toBe(false);
		expect(startsLogInBand(1080)).toBe(false); // 1920×1080
		expect(startsLogInBand(0)).toBe(false);
	});
});

describe('lowScreenDefaultLayout', () => {
	it('低い画面ではログを下端の帯にし、ほかの区画は木に残す', () => {
		const layout = lowScreenDefaultLayout(defaultLayout(720), 720);
		expect(dockedIds(layout.docked)).not.toContain('log');
		expect(dockedIds(layout.docked)).toEqual(expect.arrayContaining(['left', 'center', 'right']));
		expect(layout.autoHidden).toHaveLength(1);
		expect(layout.autoHidden?.[0]).toMatchObject({ edge: 'bottom' });
		expect(dockedIds(layout.autoHidden?.[0]?.node ?? null)).toEqual(['log']);
	});

	it('閾値の直前（899）は帯、閾値（900）以上はそのまま（下にドッキングして開く）', () => {
		expect(lowScreenDefaultLayout(defaultLayout(899), 899).autoHidden).toHaveLength(1);
		const tall = defaultLayout(900);
		expect(lowScreenDefaultLayout(tall, 900)).toBe(tall);
		const fullHd = defaultLayout(1080);
		const kept = lowScreenDefaultLayout(fullHd, 1080);
		expect(kept).toBe(fullHd);
		expect(dockedIds(kept.docked)).toContain('log');
		expect(kept.autoHidden ?? []).toHaveLength(0);
	});

	it('ログが木に無い配置（狭い表示など）はそのまま', () => {
		const layout: DockLayout = {
			version: 4,
			docked: { type: 'panel', id: 'center', title: '中央' },
			floating: []
		} as DockLayout;
		expect(lowScreenDefaultLayout(layout, 720)).toBe(layout);
	});
});

describe('lowScreenLogBand（banto の保存の口の beforeBaseline と「既定に戻す」、banto#791）', () => {
	function setup(options: { narrow: boolean; height?: number; resetOutcome?: string }) {
		let kept = defaultLayout(800);
		const restored: unknown[] = [];
		const hydrated: string[] = [];
		const committed: unknown[] = [];
		let banded = 0;
		let finishRestore: (() => void) | null = null;
		const pane: LogBandPane = {
			resetLayout: async () => {
				kept = defaultLayout(800);
				return options.resetOutcome ?? 'applied';
			},
			layoutSnapshot: () => ({ schema: 1, panels: [], layout: kept }),
			restoreLayout: (saved) =>
				new Promise((resolve) => {
					restored.push(saved);
					finishRestore = () => {
						kept = (saved as { layout: DockLayout }).layout;
						resolve({ outcome: 'applied' });
					};
				})
		};
		let current: LogBandPane | undefined = pane;
		const band = lowScreenLogBand({
			pane: () => current,
			// 狭い表示ではログが木に無い（部品の口は動かせない）。
			dock: {
				autoHideRegion: () => {
					if (options.narrow) return false;
					banded += 1;
					return true;
				}
			},
			narrow: () => options.narrow,
			target: () => ({
				hydrate: (json: string) => {
					hydrated.push(json);
					return true;
				}
			}),
			commit: (saved, reason) => committed.push({ saved, reason }),
			viewportHeight: () => options.height ?? 800
		});
		const resetItem = () =>
			band
				.viewItems([{ kind: 'action', id: 'reset-layout', label: '戻す', onSelect: () => {} }])
				.find((item) => item.kind === 'action') as { onSelect: () => void };
		return {
			band,
			restored,
			hydrated,
			committed,
			banded: () => banded,
			resetItem,
			detach: () => (current = undefined),
			finish: async () => {
				finishRestore?.();
				await flush();
			},
			kept: () => kept
		};
	}
	const flush = () => new Promise((r) => setTimeout(r, 0));

	it('広い表示の既定は、dock で同期に帯にする（控えは置き換えない）', () => {
		const t = setup({ narrow: false });
		t.band.beforeBaseline();
		expect(t.banded()).toBe(1);
		expect(t.hydrated).toEqual([]);
	});

	it('狭い表示の既定は、控えをログを帯にした配置で置き換える（保存の口の対象の hydrate）', () => {
		const t = setup({ narrow: true });
		t.band.beforeBaseline();
		expect(t.hydrated).toHaveLength(1);
		const layout = (JSON.parse(t.hydrated[0]!) as { layout: DockLayout }).layout;
		expect(dockedIds(layout.autoHidden?.[0]?.node ?? null)).toEqual(['log']);
		expect(dockedIds(layout.docked)).not.toContain('log');
		expect(t.restored).toEqual([]);
		expect(t.committed).toEqual([]);
	});

	it('高い画面では何もしない', () => {
		for (const narrow of [false, true]) {
			const t = setup({ narrow, height: 1080 });
			t.band.beforeBaseline();
			expect(t.banded()).toBe(0);
			expect(t.hydrated).toEqual([]);
		}
	});

	it('広い表示の「既定に戻す」は、戻した後に dock で帯にする（保存は部品の知らせに任せる）', async () => {
		const t = setup({ narrow: false });
		t.resetItem().onSelect();
		await flush();
		expect(t.banded()).toBe(1);
		expect(t.committed).toEqual([]);
	});

	it('狭い表示の「既定に戻す」は、戻した既定を帯にして控えを置き換え、済んだ配置を利用者の変更として保存する', async () => {
		const t = setup({ narrow: true });
		t.resetItem().onSelect();
		await flush();
		expect(t.restored).toHaveLength(1);
		expect(t.committed).toEqual([]);
		await t.finish();
		expect(dockedIds(t.kept().autoHidden?.[0]?.node ?? null)).toEqual(['log']);
		expect(t.committed).toEqual([
			{ saved: { schema: 1, panels: [], layout: t.kept() }, reason: 'user' }
		]);
		expect(t.hydrated).toEqual([]);
	});

	it('「既定に戻す」が断られた・枠が外れた・後から新しい既定が来たら補正しない', async () => {
		const refused = setup({ narrow: false, resetOutcome: 'refused' });
		refused.resetItem().onSelect();
		await flush();
		expect(refused.banded()).toBe(0);

		const gone = setup({ narrow: true });
		gone.resetItem().onSelect();
		await flush();
		gone.detach();
		await gone.finish();
		expect(gone.committed).toEqual([]);

		const superseded = setup({ narrow: true });
		superseded.resetItem().onSelect();
		await flush();
		superseded.band.beforeBaseline();
		await superseded.finish();
		expect(superseded.committed).toEqual([]);
	});
});
