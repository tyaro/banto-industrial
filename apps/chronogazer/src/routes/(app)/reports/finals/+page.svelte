<script lang="ts">
	import { onMount } from 'svelte';
	import { resolveAppPath } from '#lib/navigation.js';
	import { listFinals, type FinalRow } from '#lib/banto/reportFinals.js';
	import { listReports, type ReportSummary } from '#lib/banto/reportsAdmin.js';
	import { kindLabel, viewLink } from '#lib/reports/reportsLogic.js';
	import FinalDetailView from '#lib/reports/FinalDetailView.svelte';
	import { excelStatus } from '#lib/reports/reportExcelView.js';

	const size = 20;
	let rows = $state.raw<FinalRow[]>([]);
	let definitions = $state.raw<ReportSummary[] | null>(null);
	let offset = $state(0);
	let selected = $state.raw<FinalRow | null>(null);
	let loading = $state(false);
	let failed = $state(false);
	function preview(row: FinalRow) {
		const field = row.kind === 'daily' ? 'date' : row.kind === 'monthly' ? 'month' : 'year';
		return `${resolveAppPath(viewLink(row.kind).path)}?id=${row.reportId}&${field}=${encodeURIComponent(row.period)}`;
	}
	async function load(next: number) {
		if (loading) return;
		selected = null;
		failed = false;
		loading = true;
		try {
			// 現在の定義は途中経過のリンクにだけ使う。定義一覧が読めなくても保存済みの版は開ける。
			[rows, definitions] = await Promise.all([
				listFinals({ offset: next, limit: size + 1 }),
				listReports().catch(() => null)
			]);
			offset = next;
		} catch {
			failed = true;
		} finally {
			loading = false;
		}
	}
	onMount(() => {
		void load(0);
	});
</script>

<section class="finals" data-testid="report-final-list">
	<a href={resolveAppPath('/reports')}>← 帳票の一覧へ</a>
	<h2>完成版と未完成の一覧</h2>
	<p>
		各期間の最新版と、締めから7日たっても完成しなかった期間を表示します。定義を削除した後も完成版は開けます。
		完成版は順次 Excel に出力します。出力待ちの場合は、しばらくしてから再読み込みしてください。
	</p>
	<div class="controls">
		<button type="button" disabled={loading} onclick={() => load(offset)}>再読み込み</button>
		<button type="button" disabled={loading || offset === 0} onclick={() => load(offset - size)}>
			前のページ
		</button>
		<button
			type="button"
			disabled={loading || rows.length <= size}
			onclick={() => load(offset + size)}
		>
			次のページ
		</button>
		{#if rows.length && !loading && !failed}<span>
				{offset + 1}〜{offset + Math.min(size, rows.length)}件
			</span>{/if}
	</div>
	{#if loading}<p role="status">読み込んでいます。</p>
	{:else if failed}<p role="alert">一覧を読み込めませんでした。再読み込みしてください。</p>
	{:else if !rows.length}<p role="status">該当する帳票はありません。</p>
	{:else}
		{#if !definitions}
			<p role="status">帳票の定義を読み込めなかったため、途中経過へのリンクを表示できません。</p>
		{/if}
		<div class="scroll">
			<table>
				<thead>
					<tr>
						<th>期間</th><th>帳票名</th><th>状態</th><th>Excel 出力</th><th>作成・通知日時</th><th>
							操作
						</th>
					</tr>
				</thead>
				<tbody>
					{#each rows.slice(0, size) as row (JSON.stringify([row.reportId, row.kind, row.period]))}
						<tr class:chosen={selected === row}>
							<td>{kindLabel(row.kind)} {row.period}</td>
							<td>{row.name}</td>
							<td>
								{#if row.revision}第{row.revision}版{row.missing ? '・記録なしを含む' : ''}
									{#if row.changedAtMs !== null}<strong>元のデータが変わりました</strong>{/if}
								{:else}<strong>未完成</strong>{row.message}{/if}
							</td>
							<td>
								{#if row.revision && row.xlsxError}
									<strong>{excelStatus(row)}</strong>{row.xlsxError}
								{:else}
									{excelStatus(row)}
								{/if}
							</td>
							<td>{new Date(row.createdAtMs).toLocaleString('ja-JP')}</td>
							<td>
								<div class="controls">
									{#if row.revision}
										<button
											type="button"
											aria-expanded={selected === row}
											onclick={() => (selected = selected === row ? null : row)}
										>
											{selected === row ? '閉じる' : '開く'}
										</button>
									{/if}
									{#if definitions?.some((d) => d.id === row.reportId && d.kind === row.kind)}
										<a href={preview(row)}>途中経過を見る</a>
									{/if}
								</div>
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		{#if selected}
			{#key selected}
				<FinalDetailView
					target={{ reportId: selected.reportId, kind: selected.kind, period: selected.period }}
					latest={selected.revision}
				/>
			{/key}
		{/if}
	{/if}
</section>

<style>
	.finals {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 0.75rem;
		min-width: 0;
	}
	h2,
	p {
		margin: 0;
	}
	.controls {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: center;
	}
	.scroll {
		overflow: auto;
		max-height: 45vh;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
	}
	table {
		border-collapse: collapse;
		width: 100%;
		background: var(--banto-surface);
	}
	td,
	th {
		text-align: left;
		padding: 0.5rem 0.75rem;
		border-bottom: 1px solid var(--banto-border);
	}
	td:first-child,
	td:last-child {
		white-space: nowrap;
	}
	td:nth-child(2),
	td:nth-child(3),
	td:nth-child(4) {
		overflow-wrap: anywhere;
		min-width: 10rem;
	}
	th {
		position: sticky;
		top: 0;
		background: var(--banto-surface);
	}
	strong,
	[role='alert'] {
		display: block;
		color: var(--banto-danger);
	}
	.chosen {
		box-shadow: inset 4px 0 var(--banto-primary-solid);
	}
</style>
