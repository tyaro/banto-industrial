<script lang="ts">
	import {
		completeReport,
		getFinalStatus,
		type FinalStatus,
		type FinalTarget
	} from '#lib/banto/reportFinals.js';
	import { sessionStore } from '#lib/session.svelte.js';
	import { canWriteResources } from '#lib/permissions.js';
	import { resolveAppPath } from '#lib/navigation.js';
	import { classifyDailyError } from './reportDailyView.js';
	import FinalDetailView from './FinalDetailView.svelte';

	let { target, definitionRevision }: { target: FinalTarget; definitionRevision: number } =
		$props();
	const editor = $derived(
		canWriteResources(sessionStore.role) &&
			!sessionStore.publicViewer &&
			!sessionStore.localDesktop &&
			!sessionStore.authDisabled
	);
	let status = $state.raw<FinalStatus | null>(null);
	let reason = $state('');
	let accepted = $state(false);
	let busy = $state(false);
	let error = $state('');
	let saved = $state(0);
	const ready = $derived(
		status?.canComplete &&
			status.confirmationId &&
			editor &&
			status.definitionRevision === definitionRevision &&
			reason.trim() !== '' &&
			(!status.missing || accepted)
	);
	async function run(save: boolean) {
		if (busy || (save && !ready)) return;
		busy = true;
		error = '';
		const checked = status;
		status = null;
		saved = 0;
		try {
			if (save && checked?.confirmationId) {
				const row = await completeReport({
					...target,
					expectedRevision: checked.revision,
					expectedDefinitionRevision: checked.definitionRevision,
					reason: reason.trim(),
					acceptMissing: checked.missing && accepted,
					confirmationId: checked.confirmationId
				});
				saved = row.revision;
			} else {
				status = await getFinalStatus(target);
			}
		} catch (err) {
			const issue = classifyDailyError(
				err,
				save
					? '完成版の保存結果を確認できませんでした。完成状況を確認してください。'
					: '完成状況を確認できませんでした。'
			);
			error = issue.kind === 'notFound' ? '帳票が見つかりません。' : issue.message;
		} finally {
			busy = false;
			reason = '';
			accepted = false;
		}
	}
</script>

<div class="panel no-print" data-testid="report-final-status">
	<div class="actions">
		<button type="button" disabled={busy} onclick={() => run(false)}>完成状況を確認</button>
		<a href={resolveAppPath('/reports/finals')}>完成版と未完成の一覧</a>
	</div>
	{#if busy}<p role="status">処理中です。</p>
	{:else if error}<p role="alert">{error}</p>
	{:else if saved}
		<p role="status">完成版 第{saved}版を保存しました。</p>
		<FinalDetailView {target} latest={saved} />
	{:else if status}
		<p role="status">{status.message}</p>
		{#if status.missing}
			<ul aria-label="記録なしの欄">
				{#each status.missingFields as field, i (i)}
					<li>{field}</li>
				{/each}
			</ul>
		{/if}
		{#if status.definitionRevision !== definitionRevision}
			<p role="alert">定義が変わりました。途中経過を再読み込みしてください。</p>
		{:else if status.canComplete && editor}
			<p>
				{status.revision
					? '以前の版を残して新しい版を保存します。'
					: ''}保存時に元のデータを再集計します。
			</p>
			<label>
				完成の理由（必須）<textarea
					rows="2"
					maxlength="1000"
					bind:value={reason}
					aria-label="完成の理由"></textarea>
			</label>
			{#if status.missing}<label>
					<input type="checkbox" bind:checked={accepted} /> 記録なしの欄を含めて完成することを確認しました
				</label>{/if}
			<button
				type="button"
				class="primary"
				data-testid="report-final-submit"
				disabled={!ready}
				onclick={() => run(true)}
			>
				{status.revision ? '作り直す' : status.missing ? 'このまま完成' : '完成版を作る'}
			</button>
		{/if}
		{#if status.revision > 0}<FinalDetailView {target} latest={status.revision} />{/if}
	{/if}
</div>

<style>
	.panel {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.5rem;
	}
	.actions {
		display: flex;
		align-items: center;
		gap: 1rem;
		flex-wrap: wrap;
	}
	li {
		overflow-wrap: anywhere;
	}
	p {
		margin: 0;
	}
	[role='alert'] {
		color: var(--banto-danger);
	}
	textarea {
		display: block;
		width: min(36rem, 100%);
		box-sizing: border-box;
		background: var(--banto-surface);
		color: var(--banto-text);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
		padding: 0.5rem;
		font: inherit;
	}
	button {
		justify-self: start;
	}
</style>
