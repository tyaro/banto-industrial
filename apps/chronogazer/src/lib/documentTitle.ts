/**
 * 画面ごとの `document.title`（WCAG 2.4.2）。SvelteKit は画面を移った後に題名を
 * 読み上げるので、画面ごとに違う文が要る。入れるのはルートの `+layout.svelte`。
 * 帳票の名前などの利用者のデータは入れない（ブラウザの履歴に残る）。
 *
 * URL の path でなく `page.route.id` で引く（デモのビルドの base path に左右されない）。
 */
import { isStartupDeferral } from '#lib/banto/startupGate.js';
import { pageTitle } from '#lib/navigation.js';
import { SETTINGS_CATEGORIES } from '../routes/(app)/settings/categories.js';

const APP_NAME = 'ChronoGazer';

/** 帳票の下の画面。ナビに項目が無い。 */
const REPORT_SCREENS: Record<string, string> = {
	'/reports/daily': '日報',
	'/reports/monthly': '月報',
	'/reports/yearly': '年報',
	'/reports/finals': '完成版と未完成'
};

/** `<画面名> - <アプリ名>`、名前が無ければアプリ名だけ。 */
export function documentTitle(routeId: string | null, error: App.Error | null): string {
	const withApp = (name: string) => `${name} - ${APP_NAME}`;
	// 起動待ちの間はスプラッシュで、エラー画面ではない。
	if (error !== null) return isStartupDeferral(error) ? APP_NAME : withApp('エラー');
	// ルートのグループ `(app)` は URL に出ない。
	const path = routeId?.replace(/\/\([^/]+\)/g, '') ?? '';
	if (path === '/login') return withApp('ログイン');
	if (path === '/password-change') return withApp('パスワードの変更');
	const name = pageTitle(path);
	if (name === APP_NAME) return APP_NAME;
	const sub =
		SETTINGS_CATEGORIES.find((entry) => entry.path === path)?.label ?? REPORT_SCREENS[path];
	return withApp(sub ? `${sub} - ${name}` : name);
}
