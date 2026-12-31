<script lang="ts">
	import { onDestroy, tick, untrack } from 'svelte';
	import { isProviderError } from '@banto/admin-core';
	import { ConfirmDialog } from '@banto/ui';
	import { toastStore } from '#lib/toast.svelte.js';
	import {
		clearReadOnlyMarks,
		getGroupWritePermission,
		setGroupWritePermission,
		WritePermissionNotAppliedError
	} from '#lib/banto/tagRegistryAdmin.js';
	import {
		WRITE_PERMISSION_LABEL,
		clearReadOnlyConfirm,
		writePermissionConfirm,
		writePermissionStateLabel,
		type GroupWritePermission,
		type PermissionTag
	} from '#lib/banto/groupWritePermission.js';
	import ReadOnlyTagsSection from './ReadOnlyTagsSection.svelte';
	import './switchPanel.css';

	let {
		groupId,
		groupName,
		canWrite,
		reloadCount,
		onChanged
	}: {
		groupId: number;
		groupName: string;
		canWrite: boolean;
		/** ページが一覧を読み直した回数。変わったら、この欄も読み直す。 */
		reloadCount: number;
		/** 保存を試みた後に呼ぶ（ページがグループとタグを読み直す）。 */
		onChanged: () => unknown;
	} = $props();
	let info = $state<GroupWritePermission | null>(null);
	let busy = $state(false);
	/** 許可の切り替え（と設定し直し）か、印を外す操作。 */
	type Change = { writable: boolean } | { clear: PermissionTag[] };
	/**
	 * 確認に出している内容と、する変更。保存には `shown` の `confirmation` を使う
	 * （読み直して入れ替えない）。
	 */
	let pending = $state<{ shown: GroupWritePermission; change: Change } | null>(null);
	let error = $state('');
	/** 通信中・確認中に来た読み直し。終わった後に 1 回だけ行う。 */
	let readQueued = false;
	/** 直前の保存が、反映の失敗（500）だったか。 */
	let notApplied = false;
	const lifetime = new AbortController();
	const { signal } = lifetime;
	const confirm = $derived.by(() => {
		if (!pending) return null;
		const { shown, change } = pending;
		return 'clear' in change
			? clearReadOnlyConfirm(groupName, shown, change.clear)
			: writePermissionConfirm(groupName, shown, change.writable);
	});
	const blocked = $derived(!!info?.writable && info.heartbeatTags.length > 0);

	function message(err: unknown, fallback: string): string {
		// 409・422 の `err.message` は決まった言い回しなので、サーバーの文を出す。
		if (isProviderError(err) && err.body.kind === 'validation') {
			return err.body.field_errors.map((e) => e.message).join('\n');
		}
		if (isProviderError(err) && err.body.kind === 'conflict') return err.body.message;
		return err instanceof Error ? err.message : fallback;
	}

	/** 通信は 1 つずつ。`task` の後に、待たせていた読み直しを行う。 */
	async function run(task?: () => Promise<void>) {
		if (busy) return;
		busy = true;
		try {
			await task?.();
			while (readQueued && !pending && !signal.aborted) {
				readQueued = false;
				await read();
			}
		} finally {
			busy = false;
		}
	}

	/** 出ているエラーの文は消さない（409 の理由などは、読み直した後も見せる）。 */
	async function read() {
		try {
			info = await getGroupWritePermission(groupId, signal);
		} catch (err) {
			info = null;
			error ||= message(err, '書込みの許可を取得できませんでした');
		}
	}

	function requestRead() {
		readQueued = true;
		if (!pending) void run();
	}

	// 開いたときと、ページが一覧を読み直したとき。
	$effect(() => {
		void reloadCount;
		untrack(requestRead);
	});
	onDestroy(() => lifetime.abort());

	function refresh() {
		error = '';
		requestRead();
	}

	/** 押したときに読み直してから、`decide` の返す変更の確認を出す（`null` なら出さない）。 */
	function ask(decide: (fresh: GroupWritePermission) => Change | null) {
		if (!info || pending || !canWrite) return;
		void run(async () => {
			error = '';
			try {
				const fresh = await getGroupWritePermission(groupId, signal);
				info = fresh;
				if (signal.aborted || !canWrite) return;
				const change = decide(fresh);
				if (change) pending = { shown: fresh, change };
			} catch (err) {
				error = message(err, '書込みの許可を取得できませんでした');
			}
		});
	}

	function askSwitch() {
		const wasWritable = info?.writable;
		ask((fresh) => {
			if (fresh.writable !== wasWritable) {
				error = '書込みの許可が変わりました。最新の状態を確認してください。';
				return null;
			}
			if (fresh.writable && fresh.heartbeatTags.length > 0) return null;
			return { writable: !fresh.writable };
		});
	}

	/** 止まったグループを、保存されている値のまま設定し直す。 */
	function askAgain() {
		ask((fresh) => {
			if (fresh.held) return { writable: fresh.writable };
			toastStore.push('info', '書込みの停止はすでに解除されています');
			return null;
		});
	}

	/** 選んだタグの印を外す。止まっている間は断られるので、先に設定し直してもらう。 */
	function askClear(ids: number[]) {
		const chosen = new Set(ids);
		ask((fresh) => {
			if (fresh.held) return null;
			const clear = fresh.readOnlyTags.filter((t) => chosen.has(t.id));
			if (clear.length === ids.length) return { clear };
			error = '選んだタグの設定が変わりました。最新の状態を確認してください。';
			return null;
		});
	}

	function cancel() {
		pending = null;
		void run();
	}

	async function confirmed() {
		if (!pending) return;
		const { shown, change } = pending;
		pending = null;
		notApplied = false;
		await run(() => save(shown, change));
		// 止めている間は `held` の文を出すので、同じ意味のエラーを重ねない（解けた後に残さない）。
		if (notApplied && info?.held) error = '';
	}

	async function save(shown: GroupWritePermission, change: Change) {
		if (!canWrite) return;
		error = '';
		try {
			info =
				'clear' in change
					? await clearReadOnlyMarks(
							shown,
							change.clear.map((t) => t.id),
							signal
						)
					: await setGroupWritePermission(shown, change.writable, signal);
			if (!signal.aborted) toastStore.push('success', '書込みの許可を保存しました');
		} catch (err) {
			error = message(err, '書込みの許可を保存できませんでした');
			notApplied = err instanceof WritePermissionNotAppliedError;
			// 競合・通信切断時は自動再送せず、保存済みの内容を取り直す。
			readQueued = true;
		}
		if (signal.aborted) return;
		await onChanged();
		// ページの読み直しによる `reloadCount` の変化を先に受け、上の分と合わせて 1 回にする。
		await tick();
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
	{#if info?.held}
		<p role="alert">反映に失敗したため、このグループへの書込みを止めています。</p>
		<button
			type="button"
			class="banto-btn"
			disabled={!canWrite || busy || !!pending}
			onclick={askAgain}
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
				{#if !info.applied && !info.held}<small>まだ反映されていない変更があります</small>{/if}
			</div>
			<button
				type="button"
				role="switch"
				aria-checked={info.writable}
				aria-label={WRITE_PERMISSION_LABEL}
				disabled={!canWrite || busy || !!pending || blocked}
				onclick={askSwitch}
			>
				<span aria-hidden="true"></span>{writePermissionStateLabel(info.writable)}
			</button>
		</div>
		{#if info.readOnlyTags.length > 0}
			<ReadOnlyTagsSection
				tags={info.readOnlyTags}
				{canWrite}
				disabled={busy || !!pending || info.held}
				onclear={askClear}
			/>
		{/if}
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
	oncancel={cancel}
	onconfirm={confirmed}
/>
