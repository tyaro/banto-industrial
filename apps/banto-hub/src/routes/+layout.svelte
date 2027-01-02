<script lang="ts">
	// relay-wright の同名ファイルから複製。
	import '../app.css';
	import { page } from '$app/state';
	import { documentTitle } from '#lib/documentTitle.js';
	import { bantoReady } from '#lib/banto/setup.js'; // initBanto() (+ EventProvider) をどのルートガードより先に完了させる
	import { settings } from '#lib/settings.svelte.js';
	// トーストの表示は `@banto/ui` の ToastHost（banto #220 段階 3）。ストアは
	// アプリ全体で 1 つ（`#lib/toast.svelte.ts`）。
	import { ToastHost } from '@banto/ui';
	import { toastStore } from '#lib/toast.svelte.js';
	import { trackFirstNavigation } from '#lib/banto/navigationSettled.svelte.js';

	let { children } = $props();

	$effect(() => {
		settings.init();
	});

	// banto v4.0.0（#326）: このレイアウトは最初のナビゲーションで mount される
	// ので、その終わりをアプリ全体のために記録する（`trackFirstNavigation`）。
	// `(app)/+layout.svelte` の配線①が `isNavigationSettled()` で使う
	// （`#lib/banto/navigationSettled.svelte.ts`）。SvelteKit は最初の
	// ナビゲーションを `navigating` に出さないので、これが無いとその間を
	// 「ナビゲーション中でない」と読んでしまう。
	trackFirstNavigation();

	// 画面ごとの題名（`#lib/documentTitle.ts`）。SvelteKit の読み上げ（`afterNavigate` の頃）より
	// 前に入るよう effect で入れる。`$derived` にしない: 自分の `<title>` を持つ画面から
	// 戻ったときにも入れ直す。
	$effect(() => {
		const title = documentTitle(page.route.id, page.error);
		if (title !== null) document.title = title;
	});
</script>

{#await bantoReady}
	<p class="banto-splash">起動中…</p>
{:then}
	{@render children()}
	<ToastHost store={toastStore} />
{:catch}
	<!-- デモ（docs/demo-pages-design.md §3.1）: 模擬を入れられなかったら通常の provider は
	     作られていない。ここで止まる。製品のビルドは今までどおり何も出さない。 -->
	{#if import.meta.env.VITE_BANTO_DEMO === '1'}
		<p class="banto-splash" role="alert">デモを始められませんでした</p>
	{/if}
{/await}

<style>
	.banto-splash {
		min-height: 100vh;
		display: grid;
		place-items: center;
		color: var(--banto-text-muted);
	}
</style>
