import { describe, expect, it } from 'vitest';
import { createRequestGuard } from './requestGuard';
import { shouldRedirectToFiscalYear } from './reportPeriodView';

describe('createRequestGuard', () => {
	it('最新の札だけが有効', () => {
		const g = createRequestGuard();
		const a = g.next();
		expect(g.isCurrent(a)).toBe(true);
		const b = g.next();
		expect(g.isCurrent(a)).toBe(false);
		expect(g.isCurrent(b)).toBe(true);
	});

	it('invalidate で進行中の札が無効になる', () => {
		const g = createRequestGuard();
		const a = g.next();
		g.invalidate();
		expect(g.isCurrent(a)).toBe(false);
		expect(g.isCurrent(g.next())).toBe(true);
	});

	it('無効にした後に遅れた読みが完了しても遷移しない', async () => {
		const g = createRequestGuard();
		let resolveDef!: () => void;
		const pending = new Promise<void>((r) => (resolveDef = r));
		const redirects: number[] = [];
		const run = async (): Promise<void> => {
			const mine = g.next();
			await pending;
			if (!g.isCurrent(mine)) return;
			if (
				shouldRedirectToFiscalYear({
					pathname: '/reports/yearly',
					expectedPathname: '/reports/yearly',
					currentId: 1,
					requestedId: 1,
					yearParamKind: 'omitted',
					startedYearParamKind: 'omitted'
				})
			) {
				redirects.push(1);
			}
		};
		const done = run();
		g.invalidate(); // 画面を離れた
		resolveDef();
		await done;
		expect(redirects).toEqual([]);
	});
});
