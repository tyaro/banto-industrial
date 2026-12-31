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
	import './switchPanel.css';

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

<section class="switch-panel" aria-label="外部公開" aria-busy={busy}>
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
			<div class="switch-row">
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
