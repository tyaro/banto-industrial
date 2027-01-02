<script lang="ts">
	/**
	 * パネルの窓（#1281 PR2）: シェルの `banto-tauri-panel` plugin が Hub の今の origin の `/panel/{id}` で
	 * 開く、別の OS ウィンドウ。banto の admin-template の `routes/panel/[id]` と同じ形で、**`(app)` の外**に
	 * ある（ヘッダ・サイドバーも、`(app)/+layout.ts` のログインへの redirect も受けない）。ログインはメインの
	 * 窓だけが持つので、未ログインでもここから `/login` へは遷移せず、案内だけ出す。
	 *
	 * - 描くのは `id` が `watch` のときだけ（`panelWindowGate`）。ほかの id は「この窓は使えません」。
	 * - セッションは、この窓を開いたメインの窓から受け取る（banto v11.1.0 の
	 *   `createPanelSessionAuthProvider`、tyaro/banto#1128。`#lib/banto/setup.ts`・`panelSession.ts`）。
	 *   切符は URL の fragment、トークンはメモリだけ（web storage を読まず・書かない）。確かめは
	 *   `resolveSettled(getSessionController())`。引き継げない（切符が無い＝手で開いた・開いたメインの窓が
	 *   ログアウトした・閉じた・黙った）ときだけ「ログインが必要」で、開いた窓がログインし直せば戻る。
	 *   確かめられなかった（500・到達不能）ときは、ログアウトとは別の文言。
	 * - 描く中身はセッションの世代ごと: 世代が動いたら（ログアウト・別の利用者のログイン）その描画から
	 *   見張りを外し（`panelWindowGate` の `session`）、確かめ直してから新しい `WatchWindow` を空から作る。
	 *   別の利用者に変わっても、前の利用者の行は描かない。
	 * - `<title>` はシェルが窓に付ける題名と同じ（読み込み中に変わらないように）。
	 * - 窓には IPC が無い。この画面は Tauri の API を呼ばない（`WatchWindow` も同じ）。
	 * ブラウザのタブでも同じコードで開ける（E2E はそれで確かめる）。
	 */
	import { page } from '$app/state';
	import { getSessionController, resolveSettled } from '@banto/admin-core';
	import { bantoReady } from '#lib/banto/setup.js';
	import { SESSION_CHECK_FAILED_MESSAGE } from '#lib/banto/sessionGuard.js';
	import { passwordChangeRequired } from '#lib/banto/passwordChange.js';
	import WatchWindow from '#lib/components/WatchWindow.svelte';
	import {
		panelWindowGate,
		panelSessionAction,
		panelWindowTitle,
		type PanelAuthState
	} from '#lib/watchPopOut.js';

	const id = $derived(page.params.id ?? '');
	let auth = $state<PanelAuthState>('checking');

	// 確かめたセッションの世代。controller の世代が動いたら（失効・開いたメインの窓のログアウト・
	// 別の利用者のログイン）、前の利用者の中身を残さないよう `WatchWindow` を外して確かめ直す
	// （`(app)/+layout.svelte` の配線①と同じ口。`panelSessionAction`）。
	const controller = getSessionController();
	let checkedGeneration: number | null = $state(null);
	// 印（パスワードの変更が必要）は世代を動かさずに付き外れするので、今の identity を見る。
	// 印のある間は見張りを描かず、何も読まない。
	const gate = $derived(
		panelWindowGate(
			id,
			auth === 'ok' && passwordChangeRequired(controller.snapshot.identity)
				? 'passwordChange'
				: auth,
			{ checked: checkedGeneration, current: controller.snapshot.generation }
		)
	);

	async function check(): Promise<void> {
		await bantoReady;
		const result = await resolveSettled(controller);
		if (result.outcome === 'unverified') {
			auth = 'unverified';
			checkedGeneration = controller.snapshot.generation;
			return;
		}
		checkedGeneration = result.snapshot.generation;
		auth = result.snapshot.status === 'active' ? 'ok' : 'unauthenticated';
	}

	$effect(() => {
		void check();
	});

	// 本体の窓で変更してもトークンも世代も変わらないので、案内の間は自分で確かめ直す。
	// 印が外れれば identity が変わって `gate` が動く。確かめられなくても案内のまま次を待つ。
	const PASSWORD_RECHECK_MS = 3000;
	$effect(() => {
		if (gate !== 'password-change') return;
		let running = false;
		const timer = setInterval(() => {
			if (running) return;
			running = true;
			void resolveSettled(controller)
				.catch(() => {})
				.finally(() => (running = false));
		}, PASSWORD_RECHECK_MS);
		return () => clearInterval(timer);
	});

	$effect(() => {
		const current = controller.snapshot.generation;
		if (panelSessionAction(checkedGeneration, current) === 'recheck') {
			checkedGeneration = null;
			auth = 'checking';
			void check();
		}
	});
</script>

<svelte:head>
	<title>{panelWindowTitle(id)}</title>
</svelte:head>

{#if gate === 'checking'}
	<p class="status" data-testid="panel-status-checking">確認しています…</p>
{:else if gate === 'login-required'}
	<p class="status" data-testid="panel-status-login-required">
		ログインが必要です。この窓を開いたメインの窓でログインすると、ここにも表示されます。表示されない
		ときは、メインの窓の見張りの ⧉ から開き直してください。
	</p>
{:else if gate === 'password-change'}
	<p class="status" data-testid="panel-status-password-change">
		元の画面で、パスワードを変更してください。
	</p>
{:else if gate === 'unverified'}
	<p class="status" data-testid="panel-status-unverified">{SESSION_CHECK_FAILED_MESSAGE}</p>
{:else if gate === 'unknown-panel'}
	<p class="status" data-testid="panel-status-unknown">この窓は使えません。</p>
{:else}
	{#key checkedGeneration}
		<WatchWindow />
	{/key}
{/if}

<style>
	.status {
		min-height: 100vh;
		display: grid;
		place-items: center;
		margin: 0;
		padding: 1rem;
		text-align: center;
		color: var(--banto-text-muted);
	}
</style>
