/**
 * T19 S3-a（UX-43、docs/hub/banto-hub-t19-design.md §8.2）: オフキャンバス
 * サイドバー（≤900px）の開閉状態と現在のビューポート判定を集約する
 * シングルトンストア。`commandPalette.svelte.ts` と同じ流儀（Svelte 5
 * runes のクラス）。
 *
 * banto#850（banto v10.2.0 の `@banto/ui`）の部品に寄せた窓口: 幅は `narrowViewport`、
 * シェルの表示は `resolveShellNav`（既定の `narrowSidebar: 'drawer'`）、開閉は
 * `createShellDrawer`（ドロワーでなくなると自分で閉じる）を使う。呼び出し側のために
 * 窓口の形（`view`・`drawerMode`・`open`・`toggleHamburger` ほか）は変えていない。
 * アプリに残したのは、☰ の振り分けとフォーカスの移し（#714）、バックドロップで閉じた
 * ときのフォーカス。純粋ロジックは `mobileNav.ts`（vitest 対象）。
 */
import { tick } from 'svelte';
import {
	createShellDrawer,
	NARROW_QUERY,
	narrowViewport,
	resolveShellNav,
	type ShellDrawer,
	type ShellNavView
} from '@banto/ui';
import { settings } from './settings.svelte';
import { findVisibleNavToggle, NAV_TOGGLE_ATTR, resolveHamburgerTarget } from './mobileNav';

/** `(app)/+layout.svelte` のバックドロップ `<button>` のクラス名。 */
export const NAV_BACKDROP_CLASS = 'nav-backdrop';

class MobileNavStore {
	/** メニューバーが「その他」にまとめても入りきらない（#1159、`Header` が `HeaderNav` から受けて渡す）。 */
	#menubarInsufficient = $state(false);

	// `createShellDrawer` はコンストラクタで `$effect` を登録するので、コンポーネントの外
	// （モジュールの読み込み時のシングルトン）では `$effect.root` で包む。読み込み時に作る
	// のは、`open` / `closeNav` が `watchViewport()` より前に呼ばれても動くようにするため
	// （アプリは SPA で `ssr = false` なので常にクライアントの runtime。vitest（node）はサーバー用の
	// runtime に解決され `$effect.root` の中身が走らない＝import しても壊れないが、このストアの
	// ドロワーの配線はそこでは試験できない。純粋ロジックは `mobileNav.ts` で試験している。
	// 幅は `narrowViewport` が毎回 matchMedia を読むので、最初の描画から正しい幅で始まる）。
	#drawer!: ShellDrawer;

	// ☰ のフォーカスを控える `change` 用の MediaQueryList。`change` は MediaQueryList の**作られた
	// 順**に配られ、配るたびにマイクロタスク（Svelte の flush）が走る。banto の `narrowViewport` の
	// ものが先だと、その flush で ☰ が DOM から消えた後にこちらへ届き、控えられない。そのため
	// 下の `$effect.root`（`narrowViewport.current` を読んで banto 側の MediaQueryList が作られる）
	// より前に、コンストラクタの先頭で作っておく（控えるのはこの先に作った change＝DOM 更新前。
	// 戻すのは `watchViewport` の setTimeout＝すべての change とその後の flush が済んだ後）。
	#narrowQuery: MediaQueryList | null;

	constructor() {
		this.#narrowQuery =
			typeof window !== 'undefined' && typeof window.matchMedia === 'function'
				? window.matchMedia(NARROW_QUERY)
				: null;
		$effect.root(() => {
			this.#drawer = createShellDrawer({ isDrawer: () => this.view.drawerMode });
		});
	}

	get menubarInsufficient(): boolean {
		return this.#menubarInsufficient;
	}

	setMenubarInsufficient(insufficient: boolean): void {
		this.#menubarInsufficient = insufficient;
	}

	/** ナビの置き場所・幅・入りきらないかから決めるシェルの表示（banto の `resolveShellNav`）。 */
	get view(): ShellNavView {
		return resolveShellNav(settings.navLayout, this.isNarrow, this.#menubarInsufficient);
	}

	/**
	 * サイドバーがドロワー（オフキャンバス）になっているか。≤900px に加え、メニューバーが
	 * 入りきらないときの >900px も含む。`isNarrow` はビューポート幅そのもの。
	 */
	get drawerMode(): boolean {
		return this.view.drawerMode;
	}

	get open(): boolean {
		return this.#drawer.open;
	}

	get isNarrow(): boolean {
		return narrowViewport.current;
	}

	closeNav(): void {
		this.#drawer.close();
	}

	/**
	 * バックドロップのクリックで閉じる（#714 の続き）。バックドロップ自身が閉じると同時に
	 * DOM から消えるので、フォーカスが `<body>` に落ちる。クリックしたボタンはサイドバーの
	 * 外にあり `Sidebar.svelte` の退避（中にフォーカスがあるときだけ動く）では拾えないため、
	 * 閉じた後に見えている ☰ へ移す。バックドロップ以外にフォーカスがあるとき
	 * は奪わない。
	 */
	closeNavFromBackdrop(): void {
		const active = document.activeElement;
		// クリックでボタンにフォーカスが付かない環境（Safari 等）では `<body>` のまま。
		const hadFocus =
			active === document.body ||
			(active instanceof HTMLElement && active.classList.contains(NAV_BACKDROP_CLASS));
		this.closeNav();
		if (!hadFocus) return;
		void tick().then(() => findVisibleNavToggle()?.focus());
	}

	toggleNav(): void {
		this.#drawer.toggle();
	}

	/**
	 * `(app)/+layout.svelte` の `$effect` から一度だけ呼ぶ。返り値の関数を `$effect` の
	 * クリーンアップとして呼ぶこと。
	 *
	 * 幅の切り替えで、フォーカスのあった ☰ が消えることがある（#714）。消えるとフォーカスが
	 * `<body>` に落ちるので、**DOM 更新前**に「☰ にフォーカスがあったか」を控え、更新後に
	 * 見えている側の ☰ へ移す（☰ 以外にフォーカスがあるときは奪わない）。MediaQueryList は
	 * コンストラクタの先頭で作ってある（`change` は作られた順に配られ、配るたびに Svelte の flush
	 * が走るので、banto の `narrowViewport` のものより先に作っておくと DOM の更新前に控えられる）。
	 * 戻すのは、そのときフォーカスが落ちている（null・`<body>`・DOM から外れた要素）ときだけ
	 * （入力欄など別の要素に移っていれば奪わない）。`change` が続けて来たら前のタイマーを
	 * 消して予約し直し、後始末でもタイマーを消す。
	 * 戻すのは `tick()` ではなく `setTimeout(0)`: `tick()` の続きはこのコールバックの直後のマイクロ
	 * タスクで走り、banto 側の change とその flush（DOM 更新）より前になってしまう。マクロタスクなら
	 * すべての MediaQueryList の change と、それぞれの後の flush が済んでから走る。
	 * 状態を書かないので、effect の依存の罠（2026-09-04 の `effect_update_depth_exceeded`）とは
	 * 無縁。SSR・`matchMedia` 未実装では何もしない。
	 */
	watchViewport(): () => void {
		const query = this.#narrowQuery;
		if (!query) return () => {};
		let timer: ReturnType<typeof setTimeout> | undefined;
		const onChange = (): void => {
			const active = document.activeElement;
			const hadToggleFocus = active instanceof HTMLElement && active.hasAttribute(NAV_TOGGLE_ATTR);
			if (!hadToggleFocus) return;
			clearTimeout(timer);
			timer = setTimeout(() => {
				timer = undefined;
				const now = document.activeElement;
				const focusLost =
					now === null || now === document.body || (now instanceof Node && !now.isConnected);
				if (focusLost) findVisibleNavToggle()?.focus();
			}, 0);
		};
		query.addEventListener('change', onChange);
		return () => {
			query.removeEventListener('change', onChange);
			clearTimeout(timer);
		};
	}

	/**
	 * `Header.svelte`（狭幅・折り畳み中）と `Sidebar.svelte`（広幅・開いている間）の
	 * トグルから呼ぶ振り分け: ドロワーのときはオフキャンバスの開閉、デスクトップでは
	 * サイドバーの折り畳み。デスクトップでは押したボタンが入れ替わって消えるので、
	 * 描画後に見えている側のトグルへフォーカスを移す（#714）。
	 */
	toggleHamburger(): void {
		if (resolveHamburgerTarget(this.drawerMode) === 'offcanvas') {
			this.toggleNav();
		} else {
			settings.toggleSidebar();
			void tick().then(() => findVisibleNavToggle()?.focus());
		}
	}
}

export const mobileNavStore = new MobileNavStore();
