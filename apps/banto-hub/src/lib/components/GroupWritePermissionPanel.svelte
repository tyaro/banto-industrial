<script lang="ts">
	import { onMount } from 'svelte';
	import { isProviderError } from '@banto/admin-core';
	import { ConfirmDialog } from '@banto/ui';
	import { toastStore } from '#lib/toast.svelte.js';
	import {
		getGroupWritePermission,
		setGroupWritePermission,
		WritePermissionNotAppliedError
	} from '#lib/banto/tagRegistryAdmin.js';
	import {
		WRITE_PERMISSION_LABEL,
		writePermissionConfirm,
		writePermissionStateLabel,
		type GroupWritePermission
	} from '#lib/banto/groupWritePermission.js';
	import './switchPanel.css';

	let {
		groupId,
		groupName,
		canWrite,
		onChanged
	}: {
		groupId: number;
		groupName: string;
		canWrite: boolean;
		/** 保存を試みた後に呼ぶ（ページがグループとタグを読み直す）。 */
		onChanged: () => unknown;
	} = $props();
	let info = $state<GroupWritePermission | null>(null);
	let busy = $state(false);
	/** 確認に出している内容。保存にはこの `confirmation` を使う（読み直して入れ替えない）。 */
	let pending = $state<GroupWritePermission | null>(null);
	let error = $state('');
	/** 反映に失敗した切り替えの、設定しようとした値。`null` でなければ「もう一度設定する」を出す。 */
	let retryWritable = $state<boolean | null>(null);
	const lifetime = new AbortController();
	const confirm = $derived(pending ? writePermissionConfirm(groupName, pending) : null);
	const blocked = $derived(!!info?.writable && info.heartbeatTags.length > 0);

	function message(err: unknown, fallback: string): string {
		// 409・422 の `err.message` は決まった言い回しなので、サーバーの文を出す。
		if (isProviderError(err) && err.body.kind === 'validation') {
			return err.body.field_errors.map((e) => e.message).join('\n');
		}
		if (isProviderError(err) && err.body.kind === 'conflict') return err.body.message;
		return err instanceof Error ? err.message : fallback;
	}

	async function refresh() {
		if (busy || pending) return;
		busy = true;
		error = '';
		try {
			info = await getGroupWritePermission(groupId, lifetime.signal);
		} catch (err) {
			error = message(err, '書込みの許可を取得できませんでした');
		} finally {
			busy = false;
		}
	}

	onMount(() => {
		void refresh();
		return () => lifetime.abort();
	});

	/** 押したときに読み直してから、確認を出す。 */
	async function ask() {
		if (!info || busy || pending || !canWrite) return;
		busy = true;
		error = '';
		const { signal } = lifetime;
		const wasWritable = info.writable;
		try {
			const fresh = await getGroupWritePermission(groupId, signal);
			info = fresh;
			if (signal.aborted || !canWrite) return;
			if (fresh.writable !== wasWritable) {
				error = '書込みの許可が変わりました。最新の状態を確認してください。';
			} else if (!(fresh.writable && fresh.heartbeatTags.length > 0)) {
				pending = fresh;
			}
		} catch (err) {
			error = message(err, '書込みの許可を取得できませんでした');
		} finally {
			busy = false;
		}
	}

	/**
	 * 読み直して、保存値が望んだ値と同じならそのまま設定し直す（確認済みの値）。違えば
	 * 普通の切り替えと同じ確認を出す。
	 */
	async function retry() {
		const want = retryWritable;
		if (want === null || busy || pending || !canWrite) return;
		busy = true;
		error = '';
		const { signal } = lifetime;
		let same: GroupWritePermission | null = null;
		try {
			const fresh = await getGroupWritePermission(groupId, signal);
			info = fresh;
			if (signal.aborted || !canWrite) return;
			if (fresh.writable === want) same = fresh;
			else if (!(fresh.writable && fresh.heartbeatTags.length > 0)) pending = fresh;
		} catch (err) {
			error = message(err, '書込みの許可を取得できませんでした');
		} finally {
			busy = false;
		}
		if (same) await save(same, want);
	}

	function confirmed() {
		const shown = pending;
		if (!shown) return;
		pending = null;
		void save(shown, !shown.writable);
	}

	async function save(shown: GroupWritePermission, writable: boolean) {
		if (busy || !canWrite) return;
		busy = true;
		error = '';
		const { signal } = lifetime;
		try {
			info = await setGroupWritePermission(shown, writable, signal);
			retryWritable = null;
			if (!signal.aborted) toastStore.push('success', '書込みの許可を保存しました');
		} catch (err) {
			error = message(err, '書込みの許可を保存できませんでした');
			if (err instanceof WritePermissionNotAppliedError) retryWritable = writable;
			// 競合・通信切断時は自動再送せず、保存済みの内容を取り直す。
			if (!signal.aborted) {
				info = await getGroupWritePermission(groupId, signal).catch(() => null);
			}
		} finally {
			busy = false;
		}
		if (!signal.aborted) await onChanged();
	}
</script>

<section class="switch-panel" aria-label={WRITE_PERMISSION_LABEL} aria-busy={busy}>
	<header>
		<h4>{WRITE_PERMISSION_LABEL}</h4>
		<button type="button" class="banto-btn" disabled={busy || !!pending} onclick={refresh}>
			状態を更新
		</button>
	</header>
	{#if error}<p role="alert">{error}</p>{/if}
	{#if retryWritable !== null}
		<button
			type="button"
			class="banto-btn"
			disabled={!canWrite || busy || !!pending}
			onclick={retry}
		>
			もう一度設定する
		</button>
	{/if}
	{#if info}
		<div class="switch-row">
			<div>
				{#if blocked}
					<small>
						生存信号のタグ（{info.heartbeatTags.join('、')}）があるため、読み取り専用にできません。
					</small>
				{/if}
				{#if !info.applied}<small>まだ反映されていない変更があります</small>{/if}
			</div>
			<button
				type="button"
				role="switch"
				aria-checked={info.writable}
				aria-label={WRITE_PERMISSION_LABEL}
				disabled={!canWrite || busy || !!pending || blocked}
				onclick={ask}
			>
				<span aria-hidden="true"></span>{writePermissionStateLabel(info.writable)}
			</button>
		</div>
	{:else if busy}<p>読み込み中…</p>{/if}
</section>

<ConfirmDialog
	open={!!confirm}
	title={confirm?.title ?? ''}
	message={confirm?.message ?? ''}
	width="32rem"
	danger={confirm?.danger ?? false}
	confirmLabel={confirm?.confirmLabel ?? ''}
	cancelLabel="キャンセル"
	oncancel={() => (pending = null)}
	onconfirm={confirmed}
/>
