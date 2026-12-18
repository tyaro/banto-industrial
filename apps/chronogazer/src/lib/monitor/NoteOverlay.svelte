<script lang="ts">
	import type { TimeRange } from '@banto-industrial/trend';
	import type { TrendNote } from '#lib/banto/trendNotes.js';
	import { layoutNotes, type NoteMode } from './noteLayout';

	let {
		notes,
		mode,
		tagIds,
		range,
		width,
		height,
		yAt,
		show
	}: {
		notes: TrendNote[];
		mode: NoteMode;
		tagIds: number[];
		range: TimeRange;
		width: number;
		height: number;
		yAt: (index: number, value: number | null) => number;
		show: (notes: TrendNote[]) => void;
	} = $props();
	const markers = $derived(layoutNotes(notes, tagIds, range, width, height, mode, yAt));
</script>

{#each markers as m (m.notes[0].id)}
	{@const first = m.notes[0]}
	{@const group = m.notes.length > 1}
	{@const label = group
		? 'メモ ' + m.notes.length + ' 件を表示'
		: first.tagName + '・' + new Date(first.timeMs).toLocaleString() + '・' + first.text}
	<span class="pin" style:left="{m.x}px" style:top="{m.y}px"></span>
	<button
		type="button"
		class="sticky"
		class:compact={group || mode === 'compact'}
		aria-label={label}
		title={label}
		style:left="{group ? m.left + Math.max(0, (m.width - 28) / 2) : m.left}px"
		style:top="{m.top}px"
		style:width="{group ? Math.min(28, m.width) : m.width}px"
		onclick={() => show(m.notes)}
	>
		{#if group}{m.notes.length}{:else if mode === 'compact'}✎{:else}{first.text}{/if}
	</button>
{/each}

<style>
	.pin {
		position: absolute;
		transform: translate(-50%, -50%);
		width: 6px;
		height: 6px;
		background: #996212;
		border: 1px solid #fff;
		border-radius: 50%;
	}
	.sticky {
		position: absolute;
		pointer-events: auto;
		height: 28px;
		box-sizing: border-box;
		background: #fff2b4;
		color: #422f09;
		border: 1px solid #c6a34b;
		border-left: 3px solid #bc8313;
		border-radius: 4px;
		box-shadow: 0 2px 4px #0002;
		font-size: 13px;
		padding: 0 6px;
		text-align: left;
		cursor: pointer;
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
	}
	.compact {
		border-radius: 50%;
		border-width: 1px;
		text-align: center;
		padding: 0;
		font-weight: 650;
	}
	.sticky:hover,
	.sticky:focus-visible {
		outline: 2px solid #ac7407;
		outline-offset: 1px;
	}
</style>
