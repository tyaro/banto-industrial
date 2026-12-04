/**
 * 見張りの窓へのログインのセッションの引き継ぎ（#1281 PR2、banto v11.1.0 の tyaro/banto#1128）。
 *
 * パネルの窓（`/panel/{id}`、シェルの `banto-tauri-panel` が Hub の HTTPS の origin に開く）は IPC が無く、
 * `sessionStorage` も窓ごとなので、メインの窓のトークンは届かない。banto の口で、同じ origin の
 * `BroadcastChannel` を通して**その窓を開いたメインの窓だけ**から渡す:
 *
 * - メインの窓（シェルのときだけ）: `sharePanelSession({ authProvider, sessionController, ticketStorage })`
 *   を `bantoReady` の中で 1 回だけ作り（文書の寿命。`/tags` を離れても開いている窓へ答え続ける）、
 *   `createPanelPopOut` の `session` に渡す（`#lib/banto/popOut.ts`）。pop-out のたびに、その窓のための
 *   切符が plugin の `open` の `fragment`（`#panel-session=<切符>`）で窓の URL に載る。
 * - パネルの窓: `createPanelSessionAuthProvider({ panelId, ticket: panelSessionTicketFromFragment(location.hash) })`
 *   を auth provider にする（`setup.ts`）。トークンはメモリだけに持ち、web storage を読まず・書かない。
 *   切符が無い（手で開いた `/panel/watch`）・開いた窓がログアウトした・閉じた・黙った（15 秒）ときは
 *   「ログインが必要」で、開いた窓がログインし直せば（別の利用者でも）そのセッションを受け取る。
 *   描く中身はセッションの世代ごとに作り直す（`routes/panel/[id]/+page.svelte`、`panelWindowGate`）。
 *
 * 切符（`ticketStorage`）はメインの窓の `sessionStorage` に置く（採用。メインの窓を再読み込みしても、
 * 開いている見張りの窓へ答え続けるため）。`localStorage` には置かない（同じ origin のすべての文書が
 * 切符に答えることになる）。前提: この origin のページはすべて Hub 自身のもの（banto の設計 §4.1）。
 */
import type { PanelSessionTicketStorage } from '@banto/admin-core';

/** 切符を覚える `sessionStorage` のキー（パネルの id → 切符）。 */
export const PANEL_SESSION_TICKETS_KEY = 'banto.panel-session.tickets.v1';

/**
 * パネルの窓の文書か（`/panel/{id}` で開かれた文書）。そうなら id を、違えば `null`。
 * パネルの窓は自分の中で他の画面へ移らない（リンクを持たない）ので、文書の最初の path で決めてよい。
 */
export function panelWindowIdFromPath(pathname: string): string | null {
	const m = /^\/panel\/([^/]+)\/?$/.exec(pathname);
	if (!m) return null;
	try {
		return decodeURIComponent(m[1]);
	} catch {
		return null;
	}
}

/** どの auth provider で文書を始めるか。 */
export type AuthProviderKind = 'demo' | 'panel' | 'main';

export function authProviderKind(input: { demo: boolean; pathname: string }): AuthProviderKind {
	if (input.demo) return 'demo';
	return panelWindowIdFromPath(input.pathname) === null ? 'main' : 'panel';
}

/** 切符の置き場（メインの窓の `sessionStorage`）。読めない・壊れた値は「無し」。 */
export function panelSessionTicketStorage(
	storage:
		Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | undefined = typeof sessionStorage ===
	'undefined'
		? undefined
		: sessionStorage
): PanelSessionTicketStorage {
	return {
		load: () => {
			const raw = storage?.getItem(PANEL_SESSION_TICKETS_KEY);
			return raw == null ? undefined : (JSON.parse(raw) as unknown);
		},
		save: (tickets) => {
			if (!storage) return;
			if (Object.keys(tickets).length === 0) storage.removeItem(PANEL_SESSION_TICKETS_KEY);
			else storage.setItem(PANEL_SESSION_TICKETS_KEY, JSON.stringify(tickets));
		}
	};
}
