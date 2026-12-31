<script lang="ts">
	import { newlyWritableView, type NewlyWritable } from '#lib/banto/newlyWritable.js';

	let {
		newlyWritable
	}: {
		/** 今の入力の検証（dry run）の結果に付いたもの。増えるタグが無ければ何も出さない。 */
		newlyWritable: NewlyWritable | undefined;
	} = $props();
	let all = $state(false);
	const view = $derived(newlyWritableView(newlyWritable?.groups ?? [], all));
</script>

{#if view}
	<section class="newly-writable" aria-label="ほかのアプリから書けるようになるタグ">
		<p class="title">{view.title}</p>
		<div class="groups" class:all>
			{#each view.groups as group (group.id)}
				<p>
					<strong>{group.name}</strong>
					<span>{group.tags}</span>
					<small>{group.routes}</small>
				</p>
			{/each}
		</div>
		{#if view.hiddenGroups > 0}<p>ほか {view.hiddenGroups} グループ</p>{/if}
		{#if view.expandable}
			<button type="button" aria-expanded={all} onclick={() => (all = !all)}>
				{all ? '一部だけ表示' : 'すべて表示'}
			</button>
		{/if}
	</section>
{/if}

<style>
	.newly-writable {
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-surface);
		padding: 0.6rem 0.75rem;
		margin: 0.75rem 0;
		font-size: 0.85rem;
		line-height: 1.55;
	}
	p {
		margin: 0.35rem 0 0;
		overflow-wrap: anywhere;
	}
	.title {
		margin: 0;
		font-weight: 600;
	}
	p > * {
		display: block;
	}
	.groups.all {
		max-height: 16rem;
		overflow-y: auto;
	}
	button {
		margin-top: 0.35rem;
		padding: 0.25rem 0;
		border: none;
		background: none;
		color: var(--banto-primary);
		font: inherit;
		text-decoration: underline;
		cursor: pointer;
	}
</style>
