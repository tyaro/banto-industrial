/**
 * #1159（banto v7.2.0 のメニューバー）: ☰ の振り分け先を決める、依存ゼロの純粋ロジック
 * （vitest 対象。`mobileNav.svelte.ts` が runes に配線する）。
 *
 * banto#850（banto v10.2.0 の `@banto/ui`）の部品に寄せた: 幅の判定・シェルの表示の決定・
 * ドロワーの開閉は banto のものを使い、ここにあった写し（`resolveShellNav`・
 * `MobileNavState`・`applyNarrowChange` ほか）は消した。アプリに残したのは ☰ の振り分け先だけ
 * （☰・サイドバーのトグルの印と探索は `sidebarToggle.ts`）。
 */

/** ☰ ボタンの振り分け先。 */
export type HamburgerTarget = 'offcanvas' | 'desktop-collapse';

/**
 * ☰ ボタンが何を切り替えるか: サイドバーがドロワーのときはその開閉、それ以外
 * （サイドバー表示の広幅・狭幅の列）はサイドバーの折り畳み（`settings.toggleSidebar`）。
 */
export function resolveHamburgerTarget(drawerMode: boolean): HamburgerTarget {
	return drawerMode ? 'offcanvas' : 'desktop-collapse';
}
