<script lang="ts">
	import { getFinal, type FinalDetail, type FinalTarget } from '#lib/banto/reportFinals.js';
	import { classifyDailyError, rowLabels } from './reportDailyView.js';
	import {
		dayRowLabels,
		monthRowLabels,
		fiscalPeriodLabel,
		periodRangeLabel
	} from './reportPeriodView.js';
	import ReportTableView from './ReportTableView.svelte';
	import { kindLabel } from './reportsLogic.js';
	import { excelStatus } from './reportExcelView.js';

	let { target, latest }: { target: FinalTarget; latest: number } = $props();
	let revision = $derived(latest);
	let detail = $state.raw<FinalDetail | null>(null);
	let error = $state('');
	let retry = $state(0);

	$effect(() => {
		const requested = revision;
		const key = target;
		void retry;
		let active = true;
		detail = null;
		error = '';
		void getFinal(key, requested)
			.then((value) => {
				if (active) detail = value;
			})
			.catch((err) => {
				if (!active) return;
				const issue = classifyDailyError(err, '完成版を読み込めませんでした。');
				error = issue.kind === 'notFound' ? '指定した版が見つかりません。' : issue.message;
			});
		return () => {
			active = false;
		};
	});
</script>

<section class="saved" data-testid="report-final-detail" aria-label="完成版">
	<div class="controls">
		<strong>{kindLabel(target.kind)} {target.period} 完成版 第{revision}版</strong>
		{#if latest > 1}
			<button type="button" disabled={revision <= 1} onclick={() => revision--}>前の版</button>
			<button type="button" disabled={revision >= latest} onclick={() => revision++}>次の版</button>
			<button type="button" disabled={revision === latest} onclick={() => (revision = latest)}>
				最新版（第{latest}版）
			</button>
		{/if}
	</div>
	{#if error}
		<p role="alert">{error}</p>
		<button type="button" onclick={() => retry++}>再試行</button>
	{:else if detail}
		{@const { row, table, definition } = detail}
		{@const range = periodRangeLabel(table)}
		<h3>{definition.title || definition.name}</h3>
		{#if range}<p data-testid="report-period-range">{range}</p>{/if}
		<p>
			{definition.name}（定義 第{row.definitionRevision}版）・{new Date(
				row.createdAtMs
			).toLocaleString('ja-JP')}
			{row.automatic ? '自動' : '手動'}作成{row.missing ? '・記録なしを含む' : ''}
		</p>
		{#if 'fiscalYear' in table}<p>{fiscalPeriodLabel(table.fiscalYear, table.rows)}</p>{/if}
		{#if detail.reason}<p class="reason">作成理由 {detail.reason}</p>{/if}
		<div class="controls">
			<p class:changed={!!row.xlsxError}>
				Excel {excelStatus(row)}
				{#if row.xlsxError}
					{row.xlsxError}
				{:else if row.xlsxPath}
					（データフォルダ内）<code>{row.xlsxPath}</code>
				{:else}
					しばらくしてから再読み込みしてください。
				{/if}
			</p>
			{#if !row.xlsxPath}
				<button type="button" onclick={() => retry++}>この版を再読み込み</button>
			{/if}
		</div>
		{#if row.changedAtMs !== null}
			<p class="changed">
				元のデータが変わりました（{new Date(row.changedAtMs).toLocaleString('ja-JP')} 検出）。この版の値は保存時のままです。
			</p>
			{#each detail.changes as change, i (i)}<p>{change}</p>{/each}
		{/if}
		{#if definition.stampLabels.length}<div class="stamps">
				{#each definition.stampLabels as label, i (i)}<span>{label}</span>{/each}
			</div>{/if}
		<ReportTableView
			headLabel={'date' in table ? '時' : 'month' in table ? '日' : '月'}
			labels={'date' in table
				? rowLabels(table.rows)
				: 'month' in table
					? dayRowLabels(table.rows)
					: monthRowLabels(table.rows)}
			rows={table.rows}
			fromMs={table.fromMs}
			toMs={table.toMs}
			pages={table.pages}
			notes={table.notes}
			nowMs={table.toMs}
		/>
		<p class="muted">トレンドのメモは表示時点の内容です。</p>
	{:else}
		<p role="status">完成版を読み込んでいます。</p>
	{/if}
</section>

<style>
	.saved {
		display: grid;
		gap: 0.65rem;
		grid-template-columns: minmax(0, 1fr);
		padding: 1rem;
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
		overflow-wrap: anywhere;
	}
	h3,
	p {
		margin: 0;
	}
	.reason {
		white-space: pre-wrap;
	}
	.controls,
	.stamps {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: 0.5rem;
	}
	.stamps {
		justify-content: flex-end;
		gap: 0;
	}
	.stamps span {
		border: 1px solid var(--banto-border);
		padding: 0.25rem 0.75rem 2rem;
	}
	.changed,
	[role='alert'] {
		color: var(--banto-danger);
	}
	.muted {
		font-size: 0.85rem;
		color: var(--banto-text-muted);
	}
</style>
