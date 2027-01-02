<script lang="ts">
	import '../app.css';
	import { refreshAll } from '$app/navigation';
	import { page } from '$app/state';
	import { documentTitle } from '#lib/documentTitle.js';
	import { bantoReady } from '#lib/banto/setup.js'; // initBanto() (+ EventProvider) before any route guard runs (spec §3, §11.1)
	import { settings } from '#lib/settings.svelte.js';
	// Toast stack: `@banto/ui`'s ToastHost over the app's single store (banto #220 phase 3).
	import { ToastHost } from '@banto/ui';
	import { toastStore } from '#lib/toast.svelte.js';
	// banto v3.0.0（#286）: 起動待ちは「起動中…」と「サーバーに接続できません
	// ＋再接続」の 2 状態（`startup.ts` / `startupState.svelte.ts`）。
	import StartupSplash from '#lib/components/StartupSplash.svelte';
	import { isStartupDeferral } from '#lib/banto/startupGate.js';
	import {
		isNavigationSettled,
		trackFirstNavigation
	} from '#lib/banto/navigationSettled.svelte.js';
	import { startDraftSessionWatch } from '#lib/monitor/freeTrendDraftSessionWatch.js';

	let { children } = $props();

	// 自由トレンドの下書きは、セッションの境界（ログアウト・失効・持ち主の替わり）で全部捨てる
	// （#1258 再レビュー P2）。ログイン画面でも動くよう、ルートで 1 回だけ始める。
	startDraftSessionWatch();

	// Start theme handling (applies persisted mode, watches OS changes).
	$effect(() => {
		settings.init();
	});

	// banto v3.0.1（#321）、v4.0.0（#326・#325）: a protected route opened before startup finished was
	// deferred by its guard (`#lib/banto/startupGate.ts`) - nothing of it has
	// run. Keep the splash up instead of the error page, and re-run the loads
	// once startup has finished, so the same URL opens (or goes where the
	// guard sends it). A deferral can only come from a load started before
	// `bantoReady` resolved, so the re-run (which starts after it) clears it.
	//
	// The re-run waits until the navigation that produced the deferral has
	// COMPLETED and no other one is in flight (`isNavigationSettled()`): a
	// `refreshAll()` that starts while SvelteKit is still finishing a
	// navigation aborts it and leaves `beforeNavigate` - the unsaved-changes
	// guard - skipped (see `#lib/banto/navigationSettled.svelte.ts`). A fast
	// startup (Tauri, a local server) resolves `bantoReady` exactly then.
	// This layout is mounted by the first navigation, so it is also the one
	// that records its end for the whole app (`trackFirstNavigation`, which
	// wiring ① of `(app)/+layout.svelte` relies on too, banto #326).
	trackFirstNavigation();
	const startupDeferred = $derived(isStartupDeferral(page.error));
	let started = $state(false);
	// reject（デモの模擬の初期化の失敗）は下の `{:catch}` が出す。ここでは握りつぶす。
	void bantoReady.then(
		() => {
			started = true;
		},
		() => {}
	);
	$effect(() => {
		if (startupDeferred && started && isNavigationSettled()) {
			void refreshAll();
		}
	});

	// 画面ごとの題名（`#lib/documentTitle.ts`）。SvelteKit の読み上げ（`afterNavigate` の頃）より
	// 前に入るよう effect で入れる。
	$effect(() => {
		document.title = documentTitle(page.route.id, page.error);
	});
</script>

{#await bantoReady}
	<StartupSplash />
{:then}
	{#if startupDeferred}
		<StartupSplash />
	{:else}
		{@render children()}
		<ToastHost store={toastStore} />
	{/if}
{:catch}
	<!-- デモ（docs/demo-pages-design.md §3.1）: 模擬を入れられなかったら通常の provider は
	     作られていない。ここで止まる。製品のビルドは今までどおり何も出さない。 -->
	{#if import.meta.env.VITE_BANTO_DEMO === '1'}
		<p class="demo-start-failed" role="alert">デモを始められませんでした</p>
	{/if}
{/await}

<style>
	.demo-start-failed {
		min-height: 100vh;
		display: grid;
		place-items: center;
		color: var(--banto-text-muted);
	}
</style>
