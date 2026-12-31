<script lang="ts">
	import {
		configPackageErrorsView,
		type ConfigPackageItemError
	} from '#lib/banto/configPackageRegistry.js';

	let {
		errors
	}: {
		/** 取り込めない項目の誤り。無ければ何も出さない。 */
		errors: ConfigPackageItemError[];
	} = $props();
	let all = $state(false);
	const view = $derived(configPackageErrorsView(errors, all));
</script>

{#if view}
	<section aria-label="取り込めない項目">
		<p class="title">{view.title}</p>
		<ul class:all>
			{#each view.items as item, i (i)}
				<li>
					{#if item.name}<strong>{item.name}</strong>{/if}
					<span>{item.message}</span>
				</li>
			{/each}
		</ul>
		{#if view.hidden > 0}<p>ほか {view.hidden} 件</p>{/if}
		{#if view.expandable}
			<button type="button" aria-expanded={all} onclick={() => (all = !all)}>
				{all ? '一部だけ表示' : 'すべて表示'}
			</button>
		{/if}
	</section>
{/if}

<style>
	section {
		border: 1px solid var(--banto-danger, #b42318);
		border-radius: var(--banto-radius);
		background: var(--banto-surface);
		padding: 0.6rem 0.75rem;
		font-size: 0.85rem;
		line-height: 1.55;
	}
	p {
		margin: 0.35rem 0 0;
	}
	.title {
		margin: 0;
		font-weight: 600;
	}
	ul {
		margin: 0;
		padding: 0;
		list-style: none;
	}
	ul.all {
		max-height: 16rem;
		overflow-y: auto;
	}
	li {
		margin-top: 0.35rem;
		overflow-wrap: anywhere;
	}
	li > * {
		display: block;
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
