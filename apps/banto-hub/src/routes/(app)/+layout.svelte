<script lang="ts">
	// relay-wright の同名ファイルから複製（banto v2.0.0 の配線①②と世代ゲートは
	// admin-template から写した。下の「3 本の配線」）。
	// T19 S1-d（UX-45、docs/hub/banto-hub-t19-design.md §3.6、2026-09-03）:
	// `LocalAdminBanner`（ローカル管理モードの常時表示バナー）を撤去した
	// （2026-09-02 オーナー決定「常時表示しない」）。安全性は損なわれない -
	// ローカル管理モード中は非 loopback バインドが構造的に拒否される
	// （`enforce_loopback_when_local_admin`）ため、ローカル管理の grant を出す
	// 接続元は loopback に限られる（banto v3.0.0）。状態を知る手段は
	// `status/+page.svelte` の「サーバー状態」に事実として残した。
	import { untrack } from 'svelte';
	import { afterNavigate, goto, refreshAll } from '$app/navigation';
	import { getSessionController, notify } from '@banto/admin-core';
	import { isLeavingForLogin, leaveForLogin } from '#lib/banto/logout.svelte.js';
	import { isNavigationSettled } from '#lib/banto/navigationSettled.svelte.js';
	import { isDemoTargetPath, resolveAppPath } from '#lib/navigation.js';
	import { page } from '$app/state';
	import { OWNER_CHANGE_POLICY, watchOwnerChanges } from '#lib/banto/ownerChange.js';
	import Header from '#lib/components/Header.svelte';
	import Sidebar from '#lib/components/Sidebar.svelte';
	import ShellLauncher from '#lib/components/ShellLauncher.svelte';
	import { settings } from '#lib/settings.svelte.js';
	import CommandPalette from '#lib/components/CommandPalette.svelte';
	import { hasVisibleLayerAbove, hasVisibleMenuLayer, LAYER_MARKER_ATTR } from '@banto/ui';
	import { listPendingChanges } from '#lib/banto/pendingChangesAdmin.js';
	import { countUnappliedPendingChanges } from '#lib/banto/pendingUnappliedCount.js';
	import { commandPaletteStore } from '#lib/commandPalette.svelte.js';
	import { mobileNavStore } from '#lib/mobileNav.svelte.js';
	import { isAdmin } from '#lib/permissions.js';
	import { sessionStore } from '#lib/session.svelte.js';
	import { runControl } from '#lib/banto/runControl.svelte.js';

	let { children, data } = $props();
	let pendingCount = $state(0);

	const POLL_INTERVAL_MS = 3000;
	const hubAdmin = $derived(isAdmin(sessionStore.role));

	function handleKeydown(event: KeyboardEvent): void {
		if (event.key.toLowerCase() === 'k' && (event.ctrlKey || event.metaKey)) {
			event.preventDefault();
			// #381 レビュー対応14回目（層の約束・項目5の補足、`@banto/ui` の `layering.ts`）:
			// **コマンドパレットとコンテキストメニューは同時に出さない**（どちらも
			// z=1000）。`@banto/ui` v6.7.0 以降は同じ z の層を DOM の描画順で区別する
			// ので Esc・フォーカスが噛み合わなくなることはないが、一過性のメニューと
			// 未保存確認・フォーカストラップを持つパレットが重なって出るのは
			// UX として避ける（出す層は 1 つ、という運用方針）。メニューは
			// 一過性（Esc・外クリック・フォーカスが外れるで閉じる）なので、
			// 開いているあいだは**パレットを開かない**側に倒した - レイアウトから
			// ページのメニューを閉じる口が無いため（閉じてから `Ctrl+K`）。
			// 既に開いているパレットを閉じる方向のトグルは妨げない。
			if (!commandPaletteStore.open && hasVisibleMenuLayer()) return;
			commandPaletteStore.toggle();
		}

		// T19 S3-a（UX-43）: オフキャンバスが開いていれば Escape で閉じる。
		//
		// #381 レビュー対応（層の約束 - **正は `@banto/ui` の `layering.ts` の doc**）:
		// サイドバー（z-index 710）は、より手前の層（Drawer/Modal 900、
		// コマンドパレット・コンテキストメニュー 1000）には譲り、自分より下の層
		// （タグ・モニタ画面の退避ツリー = `@banto/ui` の `ThreePaneLayout` の
		// ドロワー。枠の中の z-index 2）には**閉じたことを `preventDefault` で
		// 知らせる**。部品のドロワーは開いているあいだ `data-esc-layer` の
		// サイドバーを上位層として譲るが（`hasVisibleLayerAbove`）、window の
		// リスナーの順序に依らず 1 回の Esc で 1 層だけ畳むため、消費を知らせるのは
		// こちらの責務。
		if (event.key === 'Escape') {
			// #381 レビュー対応15回目: オフキャンバスが開いているあいだ、サイドバー
			// 自身も層（`data-esc-layer`、z-index 710）として数えられるので、
			// **自分を「上位層」と誤認して永遠に譲らないよう** `except` に渡す
			// （Drawer 900・パレット 1000 には譲り、退避ツリー（枠の中の 2）には譲らない）。
			// 要素は `Sidebar` から受け渡さず、マーカーで引く（`Sidebar` は開いて
			// いるときだけこの属性を出す）。
			const sidebarEl = document.querySelector(`[${LAYER_MARKER_ATTR}='sidebar']`);
			if (event.defaultPrevented || hasVisibleLayerAbove({ except: sidebarEl })) return;
			if (mobileNavStore.open) {
				event.preventDefault();
				mobileNavStore.closeNav();
			}
		}
	}

	// T19 S3-a（UX-43）: ビューポート幅の変化の監視を開始する（幅で ☰ が消えるときの
	// フォーカスの移し、#714）。$effect のクリーンアップで購読解除する。`matchMedia` の
	// `change` を直接購読する理由は mobileNav.svelte.ts のコメント参照。
	$effect(() => {
		return mobileNavStore.watchViewport();
	});

	// banto v2.0.0（#260、設計 §6.1・§6.2）: 保護レイアウトの 3 本の配線。
	// banto v2.0.0（タグ v2.0.0 = dc61fc1）の admin-template
	// `routes/(app)/+layout.svelte` から写した（v2 移行 PR1d）。banto-hub 固有の差:
	// 通知は日本語の直書き（i18n なし）、`base` は無い。テンプレートの他の
	// シェル機能（未保存の変更の離脱ガード・コマンド履歴の所有者・ナビの
	// バッジ）は写していない（このシェルには元から無い、または別の実装）。
	//
	// ページは、それを作ったセッションのもの。load が確認した generation
	// （`data.sessionGeneration`、`+layout.ts`）がまだ生きている間だけ描き、
	// 次のセッションの load が終わったら作り直す（`{#key}`）。前のユーザーの
	// 画面（メモリ上の状態・未保存の入力）を次のセッションへ持ち越さない。
	// 同じセッションを確認し直しただけなら generation は変わらないので、普通の
	// `refreshAll()` で画面が作り直されることはない。**ローカル管理モード中**も、
	// grant のトークンによる通常のセッション（kind `localAdmin`、banto v3.0.0）
	// なので、同じトークンを確認し直しただけなら generation は据え置きで、タグ
	// 画面などが作り直されることはない。
	//
	// 配線①: controller の generation が、このページの load が確認したものと
	// 違えば load を走らせ直す（`refreshAll()`、v4.0.0 まで `invalidateAll()`）。
	// ガードがもう一度確定し、/login・再試行のエラー画面・（新しい）ユーザーで
	// 作り直した画面のどれかへ進む。generation が動くあらゆる経路をこれで拾う: 裏での失効の確定
	// （banto #241。admin-core の SSE の `401`・トークンの消去 → `signal()`。
	// v1 の `onSessionEnded` の役目）、このレイアウトの mount 前に確定した終了
	// （S-34/S-74）、`none` を経ない別タブのログイン（S-79/S-80、Remember me の
	// `localStorage` の `storage` イベント）、タグストリームの確認
	// （`sessionRecheck.ts`）が確定した `none`、ローカル管理の grant の失効（ロックダウン）。`requestedFor` で
	// 1 つの generation につき 1 回。ログアウト中（・/login へ移る途中、ローカル管理の
	// ロックダウンの後を含む）は走らせない: その手順が自分で /login へ移り、
	// ここで始めた invalidation は遷移に勝ってしまう（`#lib/banto/logout.svelte.ts`）。
	// `isLeavingForLogin()` はリアクティブなので、その間に飛ばした変化は終わった
	// ときに扱われる。
	// banto #326（v4.0.0）: ナビゲーションの途中も走らせない（別タブのログインや
	// 裏での失効の確定はナビゲーションの途中にも来るし、このレイアウトは
	// ナビゲーションの終わりに mount される）。そのとき始めた `refreshAll()` は
	// SvelteKit にそのナビゲーションを捨てさせ - 利用者の移動が失われる - その後の
	// `beforeNavigate`（タグ画面の未保存の変更の確認）を飛ばさせる
	// （`#lib/banto/navigationSettled.svelte.ts`）。`isNavigationSettled()` も
	// リアクティブなので、ナビゲーションが終わったら、その load が確認した
	// generation と比べ、それが古いときだけ走らせ直す。
	const sessionController = getSessionController();
	let requestedFor = -1;
	$effect(() => {
		const generation = sessionController.snapshot.generation;
		if (isLeavingForLogin()) return;
		if (!isNavigationSettled()) return;
		if (generation !== data.sessionGeneration && requestedFor !== generation) {
			requestedFor = generation;
			void refreshAll();
		}
	});

	// 配線②: 別のタブが別のユーザーでログインした。controller が処理するまで
	// 変更を持つ（`snapshot.pendingOwnerChange`）ので、このレイアウトが mount
	// していない間（間の 503 画面、S-81）に確定した変更も mount で知らせる。
	// 確定した `none` で破棄される（S-83）。画面の作り直しは配線①が行い、ここは
	// 知らせるだけ（`OWNER_CHANGE_POLICY = 'rebuild'`、オーナー決定: 現場の共有
	// 端末で使われうる）。共有のトークンは消さない（I-17）。配線③（切り替えの
	// 後の確認の失敗）は load の 503（`+layout.ts`）: 自動では戻らない
	// （S-36/S-60）。`untrack`: mount ごとに 1 回（以後は購読が扱う）。
	$effect(() =>
		untrack(() =>
			watchOwnerChanges(sessionController, {
				policy: OWNER_CHANGE_POLICY,
				notify: (policy) =>
					notify(
						'info',
						policy === 'relogin'
							? '別のユーザーでログインされました。もう一度ログインしてください。'
							: '別のユーザーでログインされました。画面をそのユーザーで開き直しました。'
					),
				goToLogin: () => leaveForLogin(() => goto(resolveAppPath('/login')))
			})
		)
	);

	// #1159（banto v7.2.0 のメニューバー、nav-menubar-plan.md §4.9・D10-a）: ナビの置き場所
	// ごとにシェルが出すものは `mobileNavStore.view`（`resolveShellNav`）が決める。
	// メニューバーでは >900px にサイドバーは無く（ヘッダーがナビを持つ）、≤900px、または
	// ヘッダーのナビが「その他」にも入らないときだけサイドバーがドロワーになる
	// （`menubarInsufficient`は `Header` が `HeaderNav` から受けて store に置く）。ヘッダーが
	// バーを外す ≤900px・置き場所の切り替えではフラグを落とす（新しいバーが測り直して報告する）。
	const view = $derived(mobileNavStore.view);
	const launcher = $derived(settings.navLayout === 'launcher');
	const launcherPosition = $derived(settings.launcherPosition);
	$effect(() => {
		if (settings.navLayout !== 'menubar' || mobileNavStore.isNarrow) {
			mobileNavStore.setMenubarInsufficient(false);
		}
	});
	// ドロワーでなくなった（バーが戻った・ドックにした・広幅になった）ら、開いたままにしない。
	$effect(() => {
		if (!view.drawerMode) mobileNavStore.closeNav();
	});

	// トーストの積み位置はこのシェルの外（ルートの兄弟）にあるので、ドックのあいだだけルートに
	// 印を付け、banto.css がトーストをバーから避ける（nav-launcher-plan.md §4.1）。外れたら消す
	// （ログイン画面などドックの無い画面のトーストは元の位置のまま）。
	$effect(() => {
		if (!launcher) return;
		const root = document.documentElement;
		root.setAttribute('data-banto-shell-nav', 'launcher');
		root.setAttribute('data-banto-shell-launcher-position', launcherPosition);
		return () => {
			root.removeAttribute('data-banto-shell-nav');
			root.removeAttribute('data-banto-shell-launcher-position');
		};
	});

	// ルート変更時はオフキャンバスを必ず閉じる（設計の「閉じる契機」の1つ）。
	afterNavigate(({ shallow }) => {
		if (shallow) return;

		mobileNavStore.closeNav();
	});

	// 共通運転バー（#1210）と状態画面が読む運転の状態を、このレイアウトの寿命で 3 秒ごとに取る。
	// デモ（VITE_BANTO_DEMO）の模擬も `GET /api/status` には答えるので、状態画面のために取る。
	$effect(() => runControl.acquire());

	$effect(() => {
		if (!hubAdmin) {
			pendingCount = 0;
			return;
		}

		let cancelled = false;

		async function pollPendingCount(): Promise<void> {
			try {
				const pendingChanges = await listPendingChanges();
				if (!cancelled) {
					// 実機で発見された不具合(2026-08-31、オーナー報告): 全件を
					// 数えると applied/canceled/failed も「未適用」に含めてし
					// まう（4件中3件キャンセル済み・1件適用済みなのに「未適用
					// 4件」と表示された）。未適用として数える state の判断は
					// `pendingUnappliedCount.ts` を参照。
					pendingCount = countUnappliedPendingChanges(pendingChanges);
				}
			} catch {
				// 常時表示用の補助ポーリングなので、失敗時は静かに無視する。
			}
		}

		void pollPendingCount();
		const timer = setInterval(() => void pollPendingCount(), POLL_INTERVAL_MS);

		return () => {
			cancelled = true;
			clearInterval(timer);
		};
	});
</script>

<svelte:window onkeydown={handleKeydown} />

<div
	class="shell"
	class:with-launcher={launcher}
	class:launcher-top={launcher && launcherPosition === 'top'}
	class:launcher-left={launcher && launcherPosition === 'left'}
	class:launcher-right={launcher && launcherPosition === 'right'}
>
	{#if mobileNavStore.drawerMode && mobileNavStore.open}
		<!--
			T19 S3-a（UX-43）: ≤900px オフキャンバスのバックドロップ。z-index は
			Drawer/Modal(900)・CommandPalette/ToastHost/TreeContextMenu(1000)
			より下の 700 に固定する — サイドバーは常設ナビであり、Drawer や
			CommandPalette 等の一時的な最前面 UI の「下」にとどまるべきなので、
			それらが開いていればオフキャンバスより手前に表示され続ける。
		-->
		<button
			type="button"
			class="nav-backdrop"
			onclick={() => mobileNavStore.closeNavFromBackdrop()}
			aria-label="背景をクリックしてメニューを閉じる"
		></button>
	{/if}
	{#if launcher}
		<ShellLauncher {pendingCount} />
	{:else if view.showSidebar}
		<Sidebar {pendingCount} />
	{/if}
	<div class="main">
		<Header {pendingCount} />
		<main>
			{#if data.sessionGeneration === sessionController.snapshot.generation}
				{#key data.sessionGeneration}
					<!-- デモ（docs/demo-pages-design.md §3.4）: 対象外の画面は中身を描かず案内を出す。外側の
					     分岐は定数だけにする（呼び出しを含む条件は実行時の derived になり、製品のビルドから
					     デモの部品が消えない）。動的 import も同じ理由 - 製品のビルドにデモの文言を入れない。 -->
					{#if import.meta.env.VITE_BANTO_DEMO === '1'}
						{#if isDemoTargetPath(page.url.pathname)}
							{@render children()}
						{:else}
							{#await import('#lib/components/DemoOutOfScope.svelte') then demoNotice}
								<demoNotice.default />
							{/await}
						{/if}
					{:else}
						{@render children()}
					{/if}
				{/key}
			{/if}
		</main>
	</div>
</div>

{#if commandPaletteStore.open}
	<CommandPalette />
{/if}

<style>
	/*
	 * T19 S3-a（UX-43、docs/hub/banto-hub-t19-design.md §8.2）: 真の固定。
	 * ページ全体をスクロールさせるのではなく、シェルをビューポート全高に
	 * 固定し（`overflow: hidden`）、ヘッダーは縮まない固定領域、本文
	 * （`main`）だけが独自スクロール領域を持つ。position: fixed は使わない
	 * - flex + 専用スクロール領域のほうが破綻しにくい（§8.2）。
	 * `100dvh` はモバイルのアドレスバー増減に追従する動的ビューポート単位。
	 * 未対応ブラウザ向けに `100vh` を先に書いてフォールバックする。
	 */
	.shell {
		display: flex;
		height: 100vh;
		height: 100dvh;
		overflow: hidden;
	}

	.main {
		flex: 1;
		display: flex;
		flex-direction: column;
		min-width: 0;
		height: 100%;
	}

	main {
		flex: 1;
		min-height: 0;
		overflow-y: auto;
		padding: 1.25rem;
	}

	/* ドック（nav-launcher-plan.md §4.1）: 固定のバーが本文の端を覆わないよう、置いた辺に
	   バーの分の余白を取る。上のバーはヘッダーの下に置く（バーをヘッダーの高さだけ下げる）。 */
	.shell.with-launcher main {
		padding-bottom: calc(1.25rem + var(--banto-shell-launcher-reserve));
	}

	.shell.launcher-top main,
	.shell.launcher-left main,
	.shell.launcher-right main {
		padding-bottom: 1.25rem;
	}

	.shell.launcher-top {
		--banto-shell-launcher-inset-top: var(--banto-shell-header-height);
	}

	.shell.launcher-top main {
		padding-top: calc(1.25rem + var(--banto-shell-launcher-reserve));
	}

	.shell.launcher-left main {
		padding-left: calc(1.25rem + var(--banto-shell-launcher-reserve));
	}

	.shell.launcher-right main {
		padding-right: calc(1.25rem + var(--banto-shell-launcher-reserve));
	}

	/* ≤900px はどの位置でも下の全幅タブバー（§4.6, D5）。 */
	@media (max-width: 900px) {
		.shell.with-launcher main,
		.shell.launcher-top main,
		.shell.launcher-left main,
		.shell.launcher-right main {
			padding: 1.25rem 1.25rem calc(1.25rem + var(--banto-shell-launcher-tabbar-reserve));
		}
	}

	/*
	 * T19 S3-a（UX-43）: ≤900px オフキャンバスのバックドロップ。z-index は
	 * Drawer/Modal(900) より下の 700 に固定する（サイドバー本体は 710、
	 * Sidebar.svelte 参照）。理由: サイドバーは常設ナビであり、ユーザーが
	 * 明示的に開いた Drawer/Modal/CommandPalette 等の一時的な最前面 UI より
	 * 手前に出てそれらを隠してはならない。
	 */
	.nav-backdrop {
		position: fixed;
		inset: 0;
		z-index: 700;
		display: block;
		width: 100%;
		border: none;
		margin: 0;
		padding: 0;
		background: rgba(0, 0, 0, 0.35);
		cursor: pointer;
	}
</style>
