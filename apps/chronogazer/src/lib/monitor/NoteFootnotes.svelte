<script lang="ts">
	import { untrack } from 'svelte';
	import type { TrendNote } from '#lib/banto/trendNotes.js';
	import { loadOutputNotes, noteOutputMessage } from './noteOutput';

	let {
		tagIds,
		fromMs,
		toExclusiveMs,
		notes
	}: {
		tagIds: readonly number[];
		fromMs: number;
		toExclusiveMs: number;
		notes?: TrendNote[];
	} = $props();

	// 描画ごとに配列が作り直されても、同じ条件なら再照会しない。
	const query = $derived(
		notes === undefined ? JSON.stringify([tagIds, fromMs, toExclusiveMs]) : null
	);
	let result = $state<{ key: string; items?: TrendNote[]; error?: string }>();
	const loaded = $derived(result?.key === query ? result : undefined);
	const items = $derived(notes ?? loaded?.items);
	$effect(() => {
		const key = query;
		if (key === null) {
			result = undefined;
			return;
		}
		let active = true;
		result = undefined;
		untrack(() => loadOutputNotes(tagIds, fromMs, toExclusiveMs)).then(
			(items) => {
				if (active) result = { key, items };
			},
			(error) => {
				if (active) result = { key, error: noteOutputMessage(error) };
			}
		);
		return () => {
			active = false;
		};
	});

	function stamp(ms: number) {
		const d = new Date(ms);
		return (
			d.toLocaleString('ja-JP', { hour12: false }) +
			'.' +
			String(d.getMilliseconds()).padStart(3, '0')
		);
	}
</script>

<section class="footnotes" aria-label="トレンドのメモ（脚注）">
	<h3>トレンドのメモ（端末時刻）</h3>
	{#if loaded?.error}
		<p role="alert">{loaded.error}</p>
	{:else if !items}
		<p role="status">メモを取得中です。取得完了後に印刷してください。</p>
	{:else if !items.length}
		<p>対象期間のメモはありません。</p>
	{:else}
		<ol>
			{#each items as note (note.id)}
				<li>
					<strong>{note.tagName}</strong> · {stamp(note.timeMs)}{note.endMs === null
						? ''
						: ' 〜 ' + stamp(note.endMs)}
					{#if note.value !== null}
						· 値 {note.value}{/if}
					<div>
						作成者 {note.creator ?? '不明'} · 第 {note.revision} 版 · {note.author}（{stamp(
							note.recordedAtMs
						)}）
					</div>
					<p>{note.text}</p>
				</li>
			{/each}
		</ol>
	{/if}
</section>

<style>
	.footnotes {
		font-size: 0.85rem;
		overflow-wrap: anywhere;
	}
	h3 {
		font-size: 1rem;
		margin: 0;
		break-after: avoid;
	}
	ol {
		padding-inline-start: 2rem;
	}
	li {
		margin-block: 0.65rem;
		break-inside: avoid;
	}
	p {
		white-space: pre-wrap;
		margin: 0.25rem 0;
	}
	[role='alert'] {
		color: var(--banto-danger);
	}
	@media print {
		.footnotes {
			font-size: 10pt;
			color: black;
		}
	}
</style>
