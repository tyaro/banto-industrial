<script lang="ts">
	/**
	 * パネルの窓（#1281 PR2）: シェルの `banto-tauri-panel` plugin が Hub の今の origin の `/panel/{id}` で
	 * 開く、別の OS ウィンドウ。banto の admin-template の `routes/panel/[id]` と同じ形で、**`(app)` の外**に
	 * ある（ヘッダ・サイドバーも、`(app)/+layout.ts` のログインへの redirect も受けない）。ログインはメインの
	 * 窓だけが持つので、未ログインでもここから `/login` へは遷移せず、案内だけ出す。
	 *
	 * - 描くのは `id` が `watch` のときだけ（`panelWindowGate`）。ほかの id は「この窓は使えません」。
	 * - セッションは `resolveSettled(getSessionController())`（ログイン済みの token は同じ origin の
	 *   localStorage から読む）。確かめられなかった（500・到達不能）ときは、ログアウトとは別の文言。
	 * - `<title>` はシェルが窓に付ける題名と同じ（読み込み中に変わらないように）。
	 * - 窓には IPC が無い。この画面は Tauri の API を呼ばない（`WatchWindow` も同じ）。
	 * ブラウザのタブでも同じコードで開ける（E2E はそれで確かめる）。
	 */
	import { page } from '$app/state';
	import { getSessionController, resolveSettled } from '@banto/admin-core';
	import { bantoReady } from '#lib/banto/setup.js';
	import { SESSION_CHECK_FAILED_MESSAGE } from '#lib/banto/sessionGuard.js';
	import WatchWindow from '#lib/components/WatchWindow.svelte';
	import { panelWindowGate, panelWindowTitle, type PanelAuthState } from '#lib/watchPopOut.js';

	const id = $derived(page.params.id ?? '');
	let auth: PanelAuthState = $state('checking');
	const gate = $derived(panelWindowGate(id, auth));

	$effect(() => {
		void (async () => {
			await bantoReady;
			const result = await resolveSettled(getSessionController());
			if (result.outcome === 'unverified') auth = 'unverified';
			else auth = result.snapshot.status === 'active' ? 'ok' : 'unauthenticated';
		})();
	});
</script>

<svelte:head>
	<title>{panelWindowTitle(id)}</title>
</svelte:head>

{#if gate === 'checking'}
	<p class="status" data-testid="panel-status-checking">確認しています…</p>
{:else if gate === 'login-required'}
	<p class="status" data-testid="panel-status-login-required">
		ログインが必要です。メインの窓でログインしてから、この窓を開き直してください。
	</p>
{:else if gate === 'unverified'}
	<p class="status" data-testid="panel-status-unverified">{SESSION_CHECK_FAILED_MESSAGE}</p>
{:else if gate === 'unknown-panel'}
	<p class="status" data-testid="panel-status-unknown">この窓は使えません。</p>
{:else}
	<WatchWindow />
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
