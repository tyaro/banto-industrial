<script lang="ts">
	import { onMount } from 'svelte';
	import { ConfirmDialog } from '@banto/ui';
	import { toastStore } from '#lib/toast.svelte.js';
	import { getGroupPublication, toggleGroupPublication } from '#lib/banto/tagRegistryAdmin.js';
	import {
		publicationRoutes,
		routeLabels,
		routeState,
		stopMessage,
		type PublicationRoute,
		type GroupPublication
	} from '#lib/banto/groupPublication.js';

	let { groupId, groupName, canWrite }: { groupId: number; groupName: string; canWrite: boolean } =
		$props();
	let info = $state<GroupPublication | null>(null);
	let busy = $state(false);
	let pending = $state<PublicationRoute | null>(null);
	let error = $state('');
	const lifetime = new AbortController();

	async function refresh() {
		if (busy || pending) return;
		busy = true;
		error = '';
		try {
			info = await getGroupPublication(groupId, lifetime.signal);
		} catch (err) {
			error = err instanceof Error ? err.message : '公開設定を取得できませんでした';
		} finally {
			busy = false;
		}
	}

	onMount(() => {
		void refresh();
		// 削除の確認応答が届いたら、次の確認操作を待たず件数に反映する。
		const timer = setInterval(() => {
			if (info?.mqttRetainedDeletionCount && !document.hidden) void refresh();
		}, 10000);
		return () => {
			clearInterval(timer);
			lifetime.abort();
		};
	});

	async function change(route: PublicationRoute, confirmed = false) {
		if (!info || busy || !canWrite || (!confirmed && pending)) return;
		pending = null;
		busy = true;
		error = '';
		const { signal } = lifetime;
		try {
			if (!confirmed) {
				const wasPublic = info.configured[route];
				info = await getGroupPublication(groupId, signal);
				if (signal.aborted || !canWrite) return;
				if (info.configured[route] !== wasPublic || !info.filtersApplied[route]) {
					error = '公開設定が変わりました。最新の状態を確認してください。';
					return;
				}
				if (wasPublic) {
					pending = route;
					return;
				}
			}
			info = await toggleGroupPublication(info, route, signal);
			if (!signal.aborted)
				toastStore.push('success', routeLabels[route] + ' の公開設定を保存しました');
		} catch (err) {
			error = err instanceof Error ? err.message : '公開設定を保存できませんでした';
			// 競合・通信切断時は自動再送せず、保存済みの設定を取り直す。
			if (!signal.aborted) info = await getGroupPublication(groupId, signal).catch(() => null);
		} finally {
			busy = false;
		}
	}
</script>

<section aria-label="外部公開" aria-busy={busy}>
	<header>
		<h4>外部公開</h4>
		<button type="button" class="banto-btn" disabled={busy || !!pending} onclick={refresh}>
			状態を更新
		</button>
	</header>
	<p>
		収集や管理画面での利用は続きます。{canWrite
			? '公開設定は経路ごとにすぐ保存されます。'
			: '変更には編集者以上の権限が必要です。'}
	</p>
	{#if error}<p role="alert">{error}</p>{/if}
	{#if info}
		{#each publicationRoutes as route (route)}
			{@const applied = info.filtersApplied[route]}
			{@const enabled = info.configured[route]}
			{@const state = routeState(route, info)}
			{@const waiting = route === 'mqtt' && info.mqttRetainedDeletionCount > 0}
			<div class="route">
				<div>
					<strong>{routeLabels[route]}</strong>
					{#if state}<small>{state}</small>{/if}
					{#if !applied}<small>公開設定は未適用です</small>{/if}
					{#if waiting}
						<p>
							保持値の削除待ち {info.mqttRetainedDeletionCount} 件。ブローカーの削除確認が届くまで保持値が残る場合があります。
						</p>
						{#if info.mqttRetainedUnavailableCount}
							<p>
								うち {info.mqttRetainedUnavailableCount} 件は以前の接続先や MQTT の無効化により、現在の設定では削除できません。管理者は設定画面の
								MQTT で確認してください。
							</p>
						{/if}
					{/if}
				</div>
				<button
					type="button"
					role="switch"
					aria-checked={enabled}
					aria-label={routeLabels[route] + ' の公開'}
					disabled={!canWrite || busy || !!pending || !applied}
					onclick={() => change(route)}
				>
					<span aria-hidden="true"></span>{enabled ? '公開' : waiting ? '発行停止' : '非公開'}
				</button>
			</div>
		{/each}
	{:else if busy}<p>読み込み中…</p>{/if}
</section>

<ConfirmDialog
	open={!!pending}
	title={pending ? routeLabels[pending] + ' の公開を停止しますか？' : ''}
	message={pending && info ? stopMessage(pending, groupName, info) : ''}
	width="32rem"
	danger
	confirmLabel="公開を停止"
	cancelLabel="キャンセル"
	oncancel={() => (pending = null)}
	onconfirm={() => {
		if (pending) void change(pending, true);
	}}
/>

<style>
	section {
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-surface);
		padding: 1rem;
	}
	header,
	.route {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 1rem;
	}
	h4,
	p {
		margin: 0;
	}
	p,
	small {
		display: block;
		color: var(--banto-text-muted);
		font-size: 0.85rem;
		line-height: 1.55;
		margin: 0.25rem 0;
	}
	p[role='alert'] {
		color: var(--banto-danger);
	}
	.route {
		padding: 0.65rem 0;
		border-top: 1px solid var(--banto-border);
		font-size: 0.925rem;
	}
	.route:first-of-type {
		margin-top: 0.75rem;
	}
	.route:last-child {
		padding-bottom: 0;
	}
	button[role='switch'] {
		background: transparent;
		border: none;
		display: flex;
		align-items: center;
		gap: 0.5rem;
		min-width: 7rem;
		min-height: 2rem;
		font: inherit;
		color: inherit;
		cursor: pointer;
	}
	button[role='switch']:disabled {
		cursor: default;
	}
	span {
		display: flex;
		align-items: center;
		width: 2.25rem;
		height: 1.3rem;
		padding: 3px;
		border-radius: 1rem;
		box-sizing: border-box;
		background: var(--banto-text-muted);
	}
	span::before {
		content: '';
		height: 100%;
		aspect-ratio: 1;
		background: white;
		border-radius: 50%;
	}
	[aria-checked='true'] span {
		justify-content: flex-end;
		background: var(--banto-primary);
	}
</style>
