<script lang="ts">
	import { isProviderError } from '@banto/admin-core';
	import {
		configurePrint,
		getPrintOverview,
		type PrintOverview,
		type PrintJob
	} from '#lib/banto/reportPrint.js';
	import type { ReportSummary } from '#lib/banto/reportsAdmin.js';
	import { kindLabel } from './reportsLogic.js';

	let { reports }: { reports: ReportSummary[] } = $props();
	const labels: Record<PrintJob['state'], string> = {
		queued: '印刷待ち',
		processing: '処理中・結果未確認',
		submitted: '送信済み',
		failed: '失敗・要確認',
		cancelled: '取消済み'
	};
	let overview = $state.raw<PrintOverview | null>(null);
	let busy = $state(false);
	let error = $state('');
	const printers = $derived(new Map(overview?.settings.map((s) => [s.reportId, s.printer])));
	const names = $derived(new Map(reports.map((r) => [r.id, r.name])));

	async function refresh(change?: { reportId: number; printer: string | null }) {
		if (busy) return;
		busy = true;
		error = '';
		try {
			if (change) await configurePrint(change.reportId, change.printer);
			overview = await getPrintOverview();
		} catch (err) {
			overview = null;
			error =
				isProviderError(err) && err.body.kind === 'validation'
					? err.body.field_errors.map((e) => e.message).join(' / ')
					: '自動印刷の設定と履歴を確認できません。更新して現在の設定を確認してください。';
		} finally {
			busy = false;
		}
	}

	function changePrinter(report: ReportSummary, printer: string | null) {
		const action = printer ? '印刷先を「' + printer + '」に設定' : '自動印刷を無効に';
		const warning = printers.has(report.id) ? ' この帳票の印刷待ちは取り消されます。' : '';
		if (window.confirm('「' + report.name + '」の' + action + 'しますか？' + warning))
			void refresh({ reportId: report.id, printer });
	}
</script>

<details
	ontoggle={(event) => {
		if (event.currentTarget.open) void refresh();
	}}
>
	<summary>自動印刷の設定と履歴</summary>
	<p>
		有効化後に完成した初版だけを1部印刷します。Windows
		にログインして印刷補助を起動し、同じプリンター名を指定してください。変更・無効化で取り消せるのは印刷待ちだけです。
	</p>
	<button type="button" onclick={() => refresh()} disabled={busy}>設定と履歴を更新</button>
	{#if busy}<span role="status"> 更新中…</span>{/if}
	{#if error}<p role="alert">{error}</p>{/if}
	{#if overview}
		{#each reports as report (report.id)}
			{@const printer = printers.get(report.id)}
			{#key printer}
				<form
					onsubmit={(event) => {
						event.preventDefault();
						const value = String(new FormData(event.currentTarget).get('printer') ?? '').trim();
						if (value && value !== printer) changePrinter(report, value);
					}}
				>
					<span>
						{report.name}（{kindLabel(report.kind)}）・{printer ? '有効 ' + printer : '無効'}
					</span>
					<input
						name="printer"
						aria-label={report.name + ' のプリンター名'}
						value={printer ?? ''}
						placeholder="プリンター名"
						required
						disabled={busy}
					/>
					<button type="submit" disabled={busy}>
						{printer ? '印刷先を変更' : '自動印刷を有効化'}
					</button>
					{#if printer}
						<button type="button" disabled={busy} onclick={() => changePrinter(report, null)}>
							自動印刷を無効化
						</button>
					{/if}
				</form>
			{/key}
		{/each}
		<p>
			送信済みでも用紙への印刷は未確認です。失敗したときや処理中のまま印刷補助が停止したときは、プリンターと出力を確認してください。自動再送はしません。
		</p>
		{#if overview.jobs.length}
			<div class="history">
				<table>
					<caption>印刷履歴（直近100件まで）</caption>
					<thead>
						<tr><th>更新日時</th><th>帳票</th><th>対象期間</th><th>プリンター</th><th>状態</th></tr>
					</thead>
					<tbody>
						{#each overview.jobs as job (job.id)}
							<tr>
								<td>{new Date(job.updatedAtMs).toLocaleString('ja-JP')}</td>
								<td>{names.get(job.reportId) ?? '削除済み'}（ID {job.reportId}）</td>
								<td>{kindLabel(job.kind)} {job.period} 第{job.revision}版</td>
								<td>{job.printer}</td>
								<td class:failed={job.state === 'failed'}>{labels[job.state]}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{:else}
			<p>印刷履歴はありません。</p>
		{/if}
	{/if}
</details>

<style>
	details {
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
		padding: 0.75rem;
		overflow-wrap: anywhere;
	}
	summary {
		cursor: pointer;
	}
	form {
		display: flex;
		gap: 0.5rem;
		flex-wrap: wrap;
		align-items: center;
		margin-top: 0.5rem;
	}
	input {
		background: var(--banto-surface);
		color: var(--banto-text);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
		padding: 0.4rem;
		font: inherit;
	}
	.history {
		max-height: 22rem;
		overflow: auto;
	}
	table {
		width: 100%;
		text-align: left;
		border-collapse: collapse;
	}
	th,
	td {
		border-bottom: 1px solid var(--banto-border);
		padding: 0.4rem;
	}
	.failed,
	[role='alert'] {
		color: var(--banto-danger);
	}
</style>
