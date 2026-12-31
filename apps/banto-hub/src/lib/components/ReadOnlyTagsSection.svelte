<script lang="ts">
	/** `GroupWritePermissionPanel` の、「以前の設定で読み取り専用」のタグを選んで印を外す欄。 */
	import type { PermissionTag } from '#lib/banto/groupWritePermission.js';
	import { READ_ONLY_MARK_LABEL } from '#lib/banto/tagWritePermission.js';

	let {
		tags,
		canWrite,
		disabled,
		onclear
	}: {
		tags: PermissionTag[];
		canWrite: boolean;
		disabled: boolean;
		onclear: (ids: number[]) => void;
	} = $props();
	let picked = $state.raw<number[]>([]);
	/** 選んだうち、今もあるもの。 */
	const chosen = $derived.by(() => {
		const ids = new Set(picked);
		return new Set(tags.filter((t) => ids.has(t.id)).map((t) => t.id));
	});
	const allChosen = $derived(chosen.size === tags.length);

	function pick(id: number, on: boolean) {
		picked = on ? [...chosen, id] : [...chosen].filter((other) => other !== id);
	}
</script>

<div class="read-only-tags" role="group" aria-label={READ_ONLY_MARK_LABEL}>
	<div class="switch-row">
		<span>{READ_ONLY_MARK_LABEL} {tags.length} 件</span>
		{#if canWrite}
			<button
				type="button"
				class="banto-btn banto-btn--secondary"
				disabled={disabled || chosen.size === 0}
				onclick={() => onclear([...chosen])}
			>
				グループの設定に合わせる
			</button>
		{/if}
	</div>
	{#if canWrite}
		<label>
			<input
				type="checkbox"
				checked={allChosen}
				indeterminate={chosen.size > 0 && !allChosen}
				onchange={(e) => (picked = e.currentTarget.checked ? tags.map((t) => t.id) : [])}
			/>
			すべて選ぶ
		</label>
	{/if}
	<ul>
		{#each tags as tag (tag.id)}
			<li>
				{#if canWrite}
					<label>
						<input
							type="checkbox"
							checked={chosen.has(tag.id)}
							onchange={(e) => pick(tag.id, e.currentTarget.checked)}
						/>
						{tag.name}
					</label>
				{:else}
					{tag.name}
				{/if}
			</li>
		{/each}
	</ul>
</div>

<style>
	.switch-row {
		flex-wrap: wrap;
	}

	label {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		cursor: pointer;
	}

	label,
	li {
		padding: 0.15rem 0;
		font-size: 0.85rem;
		overflow-wrap: anywhere;
	}

	ul {
		max-height: 10rem;
		margin: 0.35rem 0 0;
		padding: 0.35rem 0.6rem;
		overflow-y: auto;
		list-style: none;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
	}

	li label {
		padding: 0;
	}
</style>
