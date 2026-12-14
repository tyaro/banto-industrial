<script lang="ts">
	import { ConfirmDialog } from '@banto/ui';
	import { discardRetainedDeletion, listRetainedDeletions } from '#lib/banto/tagRegistryAdmin.js';
	import type { RetainedDeletion } from '#lib/banto/groupPublication.js';
	import { toastStore } from '#lib/toast.svelte.js';

	const limit = 20;
	let rows = $state<RetainedDeletion[]>([]);
	let after = $state<number[]>([0]);
	let more = $state(false);
	let busy = $state(false);
	let error = $state('');
	let pending = $state<RetainedDeletion | null>(null);

	async function load(cursors: number[], discard?: RetainedDeletion) {
		if (busy) return;
		busy = true;
		error = '';
		try {
			if (discard) {
				pending = null;
				await discardRetainedDeletion(discard.id);
				toastStore.push('success', '削除待ちの記録を破棄しました');
			}
			const { deletions } = await listRetainedDeletions(cursors[cursors.length - 1], limit + 1);
			rows = deletions.slice(0, limit);
			after = cursors;
			more = deletions.length > limit;
		} catch (err) {
			error = err instanceof Error ? err.message : '削除待ちを確認できませんでした';
		} finally {
			busy = false;
		}
	}
</script>

<details
	ontoggle={(event) => {
		if (event.currentTarget.open) void load([0]);
	}}
>
	<summary>保持値の削除待ち</summary>
	<p>
		現在の設定で削除できる保持値は、接続時に自動で削除を試みます。以前の接続先などで手動削除を確認した場合に限り、削除待ちの記録を破棄できます。
	</p>
	<button class="banto-btn" type="button" disabled={busy} onclick={() => load([0])}>
		最新の一覧を取得
	</button>
	{#if error}<p role="alert">{error}</p>{/if}
	{#each rows as row (row.id)}
		<div>
			<strong>{row.host}:{row.port}</strong> · グループ ID {row.groupId}
			<code>{row.topic}</code>
			{#if row.currentDestination}自動削除待ち
			{:else}現在の設定では削除不可
				<button class="banto-btn" type="button" disabled={busy} onclick={() => (pending = row)}>
					記録を破棄…
				</button>
			{/if}
		</div>
	{:else}{#if !busy && !error}<p>このページに削除待ちはありません。</p>{/if}{/each}
	{#if after.length > 1}<button
			class="banto-btn"
			type="button"
			disabled={busy}
			onclick={() => load(after.slice(0, -1))}
		>
			前へ
		</button>{/if}
	{#if more}<button
			class="banto-btn"
			type="button"
			disabled={busy}
			onclick={() => load([...after, rows[rows.length - 1].id])}
		>
			次へ
		</button>{/if}
</details>

<ConfirmDialog
	open={!!pending}
	title="ブローカーで保持値の削除を確認しましたか？"
	message={pending
		? pending.host +
			':' +
			pending.port +
			'\n' +
			pending.topic +
			'\n\nHub の削除待ちの記録を破棄し、再試行を取り消します。ブローカーの保持値はこの操作では削除されません。元に戻せません。'
		: ''}
	danger
	confirmLabel="削除を確認したので破棄"
	cancelLabel="キャンセル"
	oncancel={() => (pending = null)}
	onconfirm={() => {
		if (pending) void load(after, pending);
	}}
/>

<style>
	details {
		margin-top: 0.75rem;
		overflow-wrap: anywhere;
		font-size: 0.9rem;
	}
	summary {
		cursor: pointer;
		font-weight: 600;
	}
	div {
		border-top: 1px solid var(--banto-border);
		padding: 0.6rem 0;
	}
	code {
		display: block;
		margin: 0.25rem 0;
	}
	p[role='alert'] {
		color: var(--banto-danger);
	}
</style>
