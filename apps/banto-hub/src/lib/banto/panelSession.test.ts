import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
	createPanelSessionAuthProvider,
	panelSessionTicketFromFragment,
	sharePanelSession,
	type PanelSessionAuthProvider,
	type PanelSessionChannel,
	type PanelSessionShare
} from '@banto/admin-core';
import {
	PANEL_SESSION_TICKETS_KEY,
	authProviderKind,
	panelSessionTicketStorage,
	panelWindowIdFromPath
} from './panelSession';

describe('パネルの窓の文書か', () => {
	it('/panel/{id} だけがパネルの窓', () => {
		expect(panelWindowIdFromPath('/panel/watch')).toBe('watch');
		expect(panelWindowIdFromPath('/panel/watch/')).toBe('watch');
		for (const path of ['/', '/tags', '/panel', '/panel/', '/panel/watch/x', '/x/panel/watch']) {
			expect(panelWindowIdFromPath(path)).toBeNull();
		}
	});

	it('デモはデモの provider、パネルの窓はセッションを受け取る provider、他はメインの窓', () => {
		expect(authProviderKind({ demo: true, pathname: '/panel/watch' })).toBe('demo');
		expect(authProviderKind({ demo: false, pathname: '/panel/watch' })).toBe('panel');
		expect(authProviderKind({ demo: false, pathname: '/tags' })).toBe('main');
	});
});

describe('切符の置き場（メインの窓の sessionStorage）', () => {
	function fakeStorage() {
		const map = new Map<string, string>();
		return {
			map,
			getItem: (k: string) => map.get(k) ?? null,
			setItem: (k: string, v: string) => void map.set(k, v),
			removeItem: (k: string) => void map.delete(k)
		};
	}

	it('保存した切符を読み、空にすると項目を消す', () => {
		const s = fakeStorage();
		const store = panelSessionTicketStorage(s);
		expect(store.load()).toBeUndefined();
		store.save({ watch: 'a'.repeat(32) });
		expect(JSON.parse(s.map.get(PANEL_SESSION_TICKETS_KEY)!)).toEqual({ watch: 'a'.repeat(32) });
		expect(store.load()).toEqual({ watch: 'a'.repeat(32) });
		store.save({});
		expect(s.map.has(PANEL_SESSION_TICKETS_KEY)).toBe(false);
	});

	it('置き場が無ければ何も覚えない', () => {
		const store = panelSessionTicketStorage(undefined);
		expect(store.load()).toBeUndefined();
		expect(() => store.save({ watch: 'a'.repeat(32) })).not.toThrow();
	});
});

/**
 * banto の口を Hub の配線（`setup.ts`）と同じ形で組み、窓の間の受け渡しを確かめる。窓の間の
 * `BroadcastChannel` は、同じ「origin」の全員に届く模擬（自分には届かない）にする。
 */
describe('見張りの窓へのセッションの引き継ぎ（tyaro/banto#1128）', () => {
	type Handler = (data: unknown) => void;
	let members: Set<Handler>;
	const disposers: (() => void)[] = [];

	function channel(): PanelSessionChannel {
		let mine: Handler | null = null;
		return {
			post: (message) => {
				const copy = structuredClone(message);
				for (const h of [...members]) if (h !== mine) queueMicrotask(() => h(copy));
			},
			listen: (handler) => {
				mine = handler;
				members.add(handler);
			},
			close: () => {
				if (mine) members.delete(mine);
			}
		};
	}

	function mainWindow(token: string | null, ticketStore = new Map<string, string>()) {
		const listeners = new Set<() => void>();
		const auth = {
			token,
			getToken: () => auth.token,
			onCredentialChanged: (l: () => void) => {
				listeners.add(l);
				return () => listeners.delete(l);
			},
			set(next: string | null) {
				auth.token = next;
				for (const l of listeners) l();
			}
		};
		const share: PanelSessionShare = sharePanelSession({
			authProvider: auth,
			createChannel: () => channel(),
			ticketStorage: panelSessionTicketStorage({
				getItem: (k) => ticketStore.get(k) ?? null,
				setItem: (k, v) => void ticketStore.set(k, v),
				removeItem: (k) => void ticketStore.delete(k)
			})
		});
		disposers.push(() => share.stop());
		return { auth, share, ticketStore };
	}

	function panelWindow(hash: string): PanelSessionAuthProvider {
		const provider = createPanelSessionAuthProvider({
			panelId: 'watch',
			ticket: panelSessionTicketFromFragment(hash),
			createChannel: () => channel(),
			requestTimeoutMs: 50
		});
		disposers.push(() => provider.dispose());
		return provider;
	}

	const settle = () => new Promise((r) => setTimeout(r, 0));

	afterEach(() => {
		for (const d of disposers.splice(0)) d();
	});

	beforeEach(() => {
		members = new Set();
	});

	it('切符の無い窓（手で開いた /panel/watch）は何も受け取らない＝ログインが必要', async () => {
		mainWindow('tok-A');
		const panel = panelWindow('');
		await settle();
		expect(panel.getToken()).toBeNull();
		expect((await panel.resolve()).status).toBe('none');
	});

	it('開いた窓の切符を持つ窓だけがトークンを受け取り、ほかの切符には渡さない', async () => {
		const main = mainWindow('tok-A');
		const ticket = main.share.admit('watch');
		expect(ticket).toMatch(/^[0-9a-f]{32}$/);
		const panel = panelWindow(`#panel-session=${ticket}`);
		const stranger = panelWindow(`#panel-session=${'f'.repeat(32)}`);
		await settle();
		expect(panel.getToken()).toBe('tok-A');
		expect(stranger.getToken()).toBeNull();
	});

	it('開いた窓のログアウトで手放し、別の利用者のログインでそのトークンへ替わる', async () => {
		const main = mainWindow('tok-A');
		const panel = panelWindow(`#panel-session=${main.share.admit('watch')}`);
		await settle();
		expect(panel.getToken()).toBe('tok-A');
		main.auth.set(null);
		await settle();
		expect(panel.getToken()).toBeNull();
		main.auth.set('tok-B');
		await settle();
		expect(panel.getToken()).toBe('tok-B');
	});

	it('メインの窓を再読み込みしても、覚えた切符で開いている窓へ答える（ticketStorage）', async () => {
		const first = mainWindow('tok-A');
		const ticket = first.share.admit('watch');
		first.share.stop();
		const reloaded = mainWindow('tok-A', first.ticketStore);
		const panel = panelWindow(`#panel-session=${ticket}`);
		await settle();
		expect(panel.getToken()).toBe('tok-A');
		reloaded.share.revoke('watch');
		await settle();
		expect(panel.getToken()).toBeNull();
	});
});
