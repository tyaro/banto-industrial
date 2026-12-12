<script lang="ts">
	/** 一覧の列を増やさず、詳細で確認した利用者 UID をほかの条件と組み合わせる。 */
	let { uid, apply }: { uid: string; apply: (uid: string) => void } = $props();
	let draft = $state('');

	function submit(event: SubmitEvent): void {
		event.preventDefault();
		if (draft !== uid) apply(draft);
	}

	function clear(): void {
		draft = '';
		apply('');
	}
</script>

<form onsubmit={submit}>
	<label>
		利用者 UID（完全一致）<input
			type="text"
			bind:value={draft}
			spellcheck="false"
			autocomplete="off"
		/>
	</label>
	<button type="submit" disabled={draft === uid}>UID で絞り込む</button>
	{#if uid}
		<button type="button" onclick={clear}>UID を解除</button>
		{#if uid !== draft}
			<span>適用中の UID：{uid}</span>
		{/if}
	{/if}
</form>

<style>
	form,
	label {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
		max-width: 100%;
		font-size: 0.8rem;
	}

	input,
	button {
		padding: 0.35rem 0.6rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-surface);
		color: var(--banto-text);
		font: inherit;
	}

	input {
		box-sizing: border-box;
		width: 34ch;
		max-width: 100%;
		min-width: 0;
		font-family: monospace;
	}

	button {
		cursor: pointer;
	}

	button:disabled {
		opacity: 0.6;
		cursor: default;
	}

	span {
		overflow-wrap: anywhere;
	}
</style>
