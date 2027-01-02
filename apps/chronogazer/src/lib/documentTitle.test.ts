import { describe, expect, it } from 'vitest';
import { documentTitle } from '#lib/documentTitle.js';
import { navItems } from '#lib/navigation.js';
import { SETTINGS_CATEGORIES } from '../routes/(app)/settings/categories.js';

// `src/routes` の画面を全部挙げる（中身は読み込まない）。
const routeIds = Object.keys(import.meta.glob('../routes/**/+page.svelte')).map((file) =>
	file.slice('../routes'.length, -'/+page.svelte'.length)
);
const title = (routeId: string | null, error: App.Error | null = null) =>
	documentTitle(routeId, error);
/** URL の path（グループ抜き）から route id を引く。 */
const idOf = (path: string) => {
	const id = routeIds.find((entry) => entry.replace(/\/\([^/]+\)/g, '') === path);
	if (id === undefined) throw new Error(`no route: ${path}`);
	return id;
};

describe('documentTitle', () => {
	it('ナビの画面は「画面名 - アプリ名」', () => {
		for (const item of navItems.filter((entry) => entry.activeMatch !== '/settings')) {
			expect(title(idOf(item.path))).toBe(`${item.label} - ChronoGazer`);
		}
	});

	it('設定はカテゴリの名前を先に付ける', () => {
		for (const category of SETTINGS_CATEGORIES) {
			expect(title(idOf(category.path))).toBe(`${category.label} - 設定 - ChronoGazer`);
		}
	});

	it('帳票の下の画面', () => {
		expect(title(idOf('/reports/daily'))).toBe('日報 - 帳票 - ChronoGazer');
		expect(title(idOf('/reports/monthly'))).toBe('月報 - 帳票 - ChronoGazer');
		expect(title(idOf('/reports/yearly'))).toBe('年報 - 帳票 - ChronoGazer');
		expect(title(idOf('/reports/finals'))).toBe('完成版と未完成 - 帳票 - ChronoGazer');
	});

	it('ログインとエラー', () => {
		expect(title('/login')).toBe('ログイン - ChronoGazer');
		expect(title('/(app)/tags', { status: 500, message: 'x' })).toBe('エラー - ChronoGazer');
		expect(title(null, { status: 404, message: 'Not Found' })).toBe('エラー - ChronoGazer');
	});

	it('起動待ちと、名前の分からない経路はアプリ名だけ', () => {
		expect(title('/(app)/tags', { status: 503, message: '起動中…', startupPending: true })).toBe(
			'ChronoGazer'
		);
		expect(title(null)).toBe('ChronoGazer');
		expect(title('/(app)/nowhere')).toBe('ChronoGazer');
	});

	it('どの画面も固有の名前を持つ', () => {
		const titles = routeIds.map((id) => title(id));
		expect(titles.length).toBeGreaterThan(0);
		expect(titles).not.toContain('ChronoGazer');
		expect(new Set(titles).size).toBe(titles.length);
	});
});
