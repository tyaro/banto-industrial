/**
 * 画面ごとの `document.title`（WCAG 2.4.2）。SvelteKit は画面を移った後に題名を
 * 読み上げるので、画面ごとに違う文が要る。入れるのはルートの `+layout.svelte`。
 *
 * URL の path でなく `page.route.id` で引く（デモのビルドの base path に左右されない）。
 */
import { APP_NAME } from '#lib/appName.js';
import { pageTitle } from '#lib/navigation.js';
import { SETTINGS_CATEGORIES } from '../routes/(app)/settings/categories.js';

/** `<画面名> - <アプリ名>`。`null` は、その画面が自分で持つ `<title>` のままにする。 */
export function documentTitle(routeId: string | null, error: App.Error | null): string | null {
	const withApp = (name: string) => `${name} - ${APP_NAME}`;
	if (error !== null) return withApp('エラー');
	// ルートのグループ `(app)` は URL に出ない。
	const path = routeId?.replace(/\/\([^/]+\)/g, '') ?? '';
	// 見張りの窓は `<svelte:head>` で題名を持つ。
	if (path === '/panel/[id]') return null;
	if (path === '/login') return withApp('ログイン');
	if (path === '/password-change') return withApp('パスワードの変更');
	const name = pageTitle(path);
	if (name === APP_NAME) return APP_NAME;
	const category = SETTINGS_CATEGORIES.find((entry) => entry.path === path);
	return withApp(category ? `${category.label} - ${name}` : name);
}
