/**
 * T19 S3-a（UX-43、docs/hub/banto-hub-t19-design.md §8.2）の ☰・サイドバーまわりの、
 * 依存ゼロの純粋ロジック（vitest 対象。`mobileNav.svelte.ts` が runes に配線する）。
 *
 * banto#850（banto v10.2.0 の `@banto/ui`）の部品に寄せた: 幅の判定（`narrowViewport`）・
 * シェルの表示の決定（`resolveShellNav`）・ドロワーの開閉（`createShellDrawer`）は banto の
 * ものを使い、ここにあった写し（`resolveShellNav`・`MobileNavState`・`applyNarrowChange` ほか）
 * は消した。アプリに残したのは、☰ の振り分け先と、☰ の印・探索（#714）だけ。
 */

/** ☰ ボタンの振り分け先。 */
export type HamburgerTarget = 'offcanvas' | 'desktop-collapse';

/**
 * ☰ ボタンが何を切り替えるべきかを決める（docs/hub/banto-hub-t19-design.md の
 * 「ハンバーガーの振り分け」節）: サイドバーがドロワーのときはオフキャンバスの開閉、
 * それ以外（デスクトップ幅）はサイドバーの折り畳み（既存の `settings.toggleSidebar`）。
 */
export function resolveHamburgerTarget(drawerMode: boolean): HamburgerTarget {
	return drawerMode ? 'offcanvas' : 'desktop-collapse';
}

/** ☰ ボタン（ヘッダー側・サイドバー側）が付ける印。フォーカスの逃げ先の探索に使う。 */
export const NAV_TOGGLE_ATTR = 'data-nav-toggle';

/** サイドバー（`<aside>`）の id。トグルの `aria-controls` が指す。 */
export const SIDEBAR_ID = 'app-sidebar';

/**
 * #714: 折り畳み/開くボタンは状態により「サイドバー側」と「ヘッダー側」の
 * どちらか一方だけが出る（広幅・開いている → サイドバー側、折り畳み中 /
 * 狭幅 → ヘッダー側）。押すと押した側が消えるので、フォーカスの逃げ先は
 * **いま見えている方のトグル**を探して返す（`<body>` に落とさない）。
 */
export function findVisibleNavToggle(root: ParentNode = document): HTMLElement | null {
	for (const el of root.querySelectorAll<HTMLElement>(`[${NAV_TOGGLE_ATTR}]`)) {
		if (el.closest('[inert]')) continue;
		if (el.getClientRects().length === 0) continue;
		if (getComputedStyle(el).visibility === 'hidden') continue;
		return el;
	}
	return null;
}
