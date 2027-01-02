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
			expect(title(idOf(item.path))).toBe(`${item.label} - banto-hub`);
		}
	});

	it('設定はカテゴリの名前を先に付ける', () => {
		for (const category of SETTINGS_CATEGORIES) {
			expect(title(idOf(category.path))).toBe(`${category.label} - 設定 - banto-hub`);
		}
	});

	it('ログインとエラー', () => {
		expect(title('/login')).toBe('ログイン - banto-hub');
		expect(title('/(app)/tags', { status: 500, message: 'x' })).toBe('エラー - banto-hub');
		expect(title(null, { status: 404, message: 'Not Found' })).toBe('エラー - banto-hub');
	});

	it('名前の分からない経路はアプリ名だけ', () => {
		expect(title(null)).toBe('banto-hub');
		expect(title('/(app)/nowhere')).toBe('banto-hub');
	});

	it('見張りの窓は自分の題名のまま。エラーなら入れる', () => {
		expect(title('/panel/[id]')).toBeNull();
		expect(title('/panel/[id]', { status: 500, message: 'x' })).toBe('エラー - banto-hub');
	});

	it('どの画面も固有の名前を持つ', () => {
		const titles = routeIds.filter((id) => id !== '/panel/[id]').map((id) => title(id));
		expect(titles.length).toBeGreaterThan(0);
		expect(titles).not.toContain('banto-hub');
		expect(new Set(titles).size).toBe(titles.length);
	});
});
