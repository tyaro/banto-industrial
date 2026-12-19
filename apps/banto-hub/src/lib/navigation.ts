/**
 * サイドバーナビゲーション定義。relay-wright/chronogazer の navigation.ts
 * と同型だが、項目は banto-hub 独自（状態(/status)・タグ・
 * APIキー(admin限定)・ユーザー管理(admin限定)・監査ログ(admin限定)・
 * 書き込み監査(admin限定、T2-4)・設定）を書き下ろし。
 *
 * 状態モニタ(/status)を先頭に置くのは、このアプリの主用途が「タグサーバー
 * が正しく収集できているかを見る」ことだからで、ルート `/` からの
 * redirect 先にもなっている（routes/+page.ts）。
 *
 * T19 S1-d（UX-30、docs/hub/banto-hub-t19-design.md、2026-09-03）: 旧
 * `PLC接続`（`/plc-connections`）・`収集グループ`（`/collection-groups`）の
 * 2エントリを削除した。設定の入口はタグ画面（`/tags`）へ一本化済み（S1-a〜
 * S1-c）で、両画面の固有機能（接続テスト・シミュレーション切替・
 * `word_order`・calc/mem 配下のグループ操作・viewer の閲覧手段）は既に
 * タグ画面のツリー右クリックメニュー・Drawer へ移設されている（設計 §7.1）。
 * `commands.ts` はこの配列（`navItems`）から自動生成するため、削除した
 * 2エントリはコマンドパレットからも同時に消える。
 *
 * #359 段階2（設定画面のカテゴリ別ルート化）: `設定` の遷移先を先頭カテゴリ
 * `/settings/appearance` に変えた（`/settings` 自体は redirect 専用になる
 * ため、ナビからは直接その先を指す）。ただし「現在地の判定」
 * （`pageTitle()`・`Sidebar.svelte` の `isActive`）は `/settings` 配下の
 * どのカテゴリを開いていても『設定』のまま出したい - `path` を素直に
 * prefix 判定に使うと `/settings/data` などで前方一致しなくなる
 * （`path='/settings/appearance'` は `/settings/data` の prefix ではない）
 * ため、判定専用の `activeMatch`（既定は `path` 自身、他の項目は今までと
 * 同じ挙動）を導入し、`設定` だけ `/settings` を明示している。
 *
 * banto v4.0.0（SvelteKit 3、#325）: admin-template v4.0.0 の `navigation.ts` の
 * `AppPath` と `resolveAppPath()` を写した（ChronoGazer の同名ファイルと同じ）。
 * 表の `path`・`activeMatch` は SvelteKit 3 が生成する `Path` から作る
 * `AppPath` で型付けし（存在しないルートは型エラー）、URL にするとき
 * （`href`・`goto()`・`redirect()`）は `resolveAppPath()` を通す。banto-hub は
 * `base` を使わない（axum がルート直下に配信する）ので今は `path` そのままと
 * 同じ URL になるが、文字列の連結で base を足し引きしない（上流の移行で、
 * 自動移行が `resolve('')` で「base を外す」処理に書き換えてガードが壊れた、
 * #325。SvelteKit 3 の `resolve('')` は `base` ではなく `base + '/'`）。
 *
 * #1159（banto v7.2.0 のメニューバー、nav-menubar-plan.md §4.10・§4.11）:
 * `visibleNavItems()`（RBAC の絞り込みを純粋関数に切り出した）、`navBarEntries()`
 * （グループを最初のメンバーの位置に集める）、`isNavItemActive()` を足した。
 * メニューバー（`ShellMenubar.svelte`）とドック（`ShellLauncher.svelte`）が同じ
 * 関数で並べる。admin-template は管理ナビを別の区画（別の `<nav>`）にするが、Hub は
 * 「状態 / タグ / DB Sink / 管理 ▾ / 設定」の並びにしたいので、
 * `adminOnly` の項目を 1 つの「管理」グループとして**最初の管理項目の位置**に
 * 集める（`group` の指定は要らない）。
 */
import { resolve } from '$app/paths';
import type { Path, ResolvedPathname } from '$app/types';
import { APP_NAME } from '#lib/appName.js';
import { isAdmin, type Role } from '#lib/permissions.js';
import { treeTargetSearch } from '#lib/banto/tagsView.js';
import type { TreeFilterSelection } from '#lib/banto/treeFilterPrune.js';

/**
 * An app route's pathname as written in the nav/category tables: a leading
 * `/` and no base path (e.g. `/status`, `/settings/appearance`). Typed from
 * SvelteKit 3's generated `Path` union, so a table entry pointing at a route
 * that does not exist is a type error.
 */
export type AppPath = `/${Path}`;

/**
 * `AppPath` -> the href / `goto()` / `redirect()` target with the base path
 * prefixed (SvelteKit 3 `resolve()`, which takes the pathname without its
 * leading `/`). Use this, not string concatenation, wherever an `AppPath`
 * leaves the app as a URL.
 */
export function resolveAppPath(path: AppPath): ResolvedPathname {
	return resolve(path.slice(1) as Path);
}

export interface NavItem {
	path: AppPath;
	label: string;
	/** Placeholder icon (emoji) until an icon set is decided. */
	icon: string;
	/** RBAC: only shown to the `admin` role. Undefined/false = visible to every role. */
	adminOnly?: boolean;
	/**
	 * 「現在地」判定（前方一致）に使う基準パス。省略時は `path` を使う。
	 * `path` がナビの遷移先（クリック時の実際の URL）で、`activeMatch` は
	 * それとは独立に「この項目が現在地としてハイライトされるべき URL
	 * prefix」を表す - 通常は同じだが、`設定` のようにクリック時の遷移先が
	 * サブパスでも、判定は親パス配下すべてを対象にしたい場合に分ける。
	 */
	activeMatch?: AppPath;
	/**
	 * この項目が属するグループ（メニューバーでは 1 つのドロップダウンになる、
	 * nav-menubar-plan.md §4.10）。同じキーの項目は最初のメンバーの位置に集まる。
	 * `adminOnly` の項目は指定にかかわらず `ADMIN_GROUP_KEY` に入る。未指定 = 単独の項目。
	 * 今の Hub に管理以外のグループは無い。
	 */
	group?: NavGroupKey;
}

/** グループのキー。表示名は `NAV_GROUP_LABELS` で引く（Hub は i18n を使わず日本語を直書き）。 */
export type NavGroupKey = string;

/** `adminOnly` の項目をまとめるグループのキー。 */
export const ADMIN_GROUP_KEY: NavGroupKey = 'admin';

/** グループの表示名（メニューバーのドロップダウンのボタン）。 */
export const NAV_GROUP_LABELS: Record<NavGroupKey, string> = { [ADMIN_GROUP_KEY]: '管理' };

/**
 * デモ（GitHub Pages、docs/demo-pages-design.md §3.4・2026-11-23 決定）の対象画面。
 * デモのビルド（`VITE_BANTO_DEMO=1`）ではメニューに**この画面だけ**を出し、対象外の画面へ
 * アプリの中から着いた場合は `DemoOutOfScope.svelte` の案内を出す（直に開く・読み直すは
 * 静的な配信の 404）。ビルドの時点で定数なので、製品のビルドでは分岐ごと消える。
 */
export const DEMO_NAV_PATHS: readonly AppPath[] = ['/tags', '/api-keys'];

/** このビルドがデモか（ビルド時の定数）。純粋関数には引数で渡す（試験で切り替えられる）。 */
export const IS_DEMO_BUILD: boolean = import.meta.env.VITE_BANTO_DEMO === '1';

/** `pathname`（base 付きの URL の path）がデモの対象画面か。末尾の `/` は区別しない。 */
export function isDemoTargetPath(pathname: string): boolean {
	const trimmed = pathname.length > 1 ? pathname.replace(/\/+$/, '') : pathname;
	return DEMO_NAV_PATHS.some((path) => {
		const match = resolveAppPath(path);
		return trimmed === match || trimmed.startsWith(match + '/');
	});
}

export const navItems: NavItem[] = [
	{ path: '/status', label: '状態', icon: '📡' },
	{ path: '/tags', label: 'タグ', icon: '🏷️' },
	// S6（docs/hub/banto-hub-external-db-design.md §5.2・§7 row S6）: DB Sink の
	// sink group 管理画面。`GET /api/sink/groups`はロール不問（閲覧は
	// viewer も可）・作成/更新/削除は editor 以上（`require_editor`）と
	// サーバー側の権限に合わせ、ここでは admin 限定にしない - ページ内の
	// 「サイドカー用 API キー」セクションだけを admin 限定で出す
	// （`/api-keys`自体が admin 限定なのと同じ理由、`sink/+page.svelte`参照）。
	{ path: '/sink', label: 'DB Sink', icon: '🗄️' },
	{ path: '/api-keys', label: 'APIキー', icon: '🔑', adminOnly: true },
	{ path: '/users', label: 'ユーザー管理', icon: '👤', adminOnly: true },
	{ path: '/audit-log', label: '監査ログ', icon: '🧾', adminOnly: true },
	{ path: '/write-audit', label: '書き込み監査', icon: '✍️', adminOnly: true },
	{ path: '/db-resources', label: 'DB連携', icon: '🗃️', adminOnly: true },
	{ path: '/settings/appearance', label: '設定', icon: '⚙️', activeMatch: '/settings' }
];

/**
 * セッションに見せるナビ項目（navItems の順のまま）。管理限定の項目は無効化せず
 * 隠す（RBAC、画面側のガードと同じ。`Sidebar.svelte` と同じ規則）。純粋関数。
 */
export function visibleNavItems(session: { role: Role }, demo: boolean = IS_DEMO_BUILD): NavItem[] {
	return navItems.filter(
		(item) =>
			(!item.adminOnly || isAdmin(session.role)) && (!demo || DEMO_NAV_PATHS.includes(item.path))
	);
}

/** グループ化したバーの 1 スロット: 単独の項目、または最初のメンバーの位置に集めたグループ。 */
export type NavBarEntry =
	{ kind: 'item'; item: NavItem } | { kind: 'group'; key: NavGroupKey; items: NavItem[] };

/**
 * `items` をバーのスロットに並べる（nav-menubar-plan.md §4.10）。グループは最初の
 * メンバーの位置に置き、後のメンバーも元の順で集める。`adminOnly` の項目は
 * `ADMIN_GROUP_KEY` の 1 グループにする。純粋関数 - 絞り込み済みの一覧
 * （`visibleNavItems()`）に適用する。
 */
export function navBarEntries(items: NavItem[]): NavBarEntry[] {
	const entries: NavBarEntry[] = [];
	const groups = new Map<NavGroupKey, NavItem[]>();
	for (const item of items) {
		const key = item.adminOnly ? ADMIN_GROUP_KEY : item.group;
		if (!key) {
			entries.push({ kind: 'item', item });
			continue;
		}
		const members = groups.get(key);
		if (members) {
			members.push(item);
		} else {
			const created = [item];
			groups.set(key, created);
			entries.push({ kind: 'group', key, items: created });
		}
	}
	return entries;
}

/**
 * 「現在地」判定（前方一致）。`activeMatch`（無ければ `path`）を base 付きの URL にして
 * 比べる（`設定` は遷移先が `/settings/appearance` でも `/settings` 配下ならハイライト）。
 */
export function isNavItemActive(item: NavItem, pathname: string): boolean {
	const match = resolveAppPath(item.activeMatch ?? item.path);
	return pathname === match || pathname.startsWith(match + '/');
}

/**
 * #1179 PR3b（docs/hub/banto-hub-ui-improvement-proposal.md §HUB への当てはめ、段階 ①）:
 * ツリーの選択を共有するページ。#1255 段階 ③でタグモニタ（`/monitor`）を `/tags` に
 * 吸収したので、今は `/tags` だけ（仕組みは、ナビのリンクに最後の対象を付けるために残す）。
 */
export const TREE_TARGET_SHARING_PATHS: readonly AppPath[] = ['/tags'];

/**
 * ナビ（メニューバー・ドック・サイドバー・コマンドパレット）のリンクの行き先。
 * ツリーの選択を共有するページへは、最後に選んだ対象（`#lib/treeSelection.svelte.ts`）
 * を `?target=` で付ける（タブは付けない - タグ登録は「タグ一覧」で開く）。
 * 行き先の URL が選択を決める（ページは URL だけを見る）ので、戻る・進む・
 * 再読み込みで別の値に化けない。
 */
export function navItemHref(path: AppPath, sharedTarget: TreeFilterSelection): string {
	const href = resolveAppPath(path);
	return TREE_TARGET_SHARING_PATHS.includes(path)
		? `${href}${treeTargetSearch(sharedTarget)}`
		: href;
}

export function pageTitle(pathname: string): string {
	const item = navItems.find((entry) => {
		const match = entry.activeMatch ?? entry.path;
		return pathname === match || pathname.startsWith(match + '/');
	});
	return item?.label ?? APP_NAME;
}
