<script lang="ts">
	/**
	 * 月報の途中経過（#1232 段 3c、docs/chronogazer/report-design.md §5.2・§9）。
	 * `/reports/monthly?id=<帳票 id>&month=YYYY-MM` で、帳票の定義に従った 1 か月（1 行 = 1 日）の
	 * 表を今の値から計算して出す。表示時は読み取りだけ。完成状況の確認と手動の保存は CompletionPanel で行う。
	 *
	 * - 月は `type="month"`・前月/翌月・今月。変えたら URL を `replaceState` で合わせる。`month` の
	 *   省略は端末のローカルの今月。明示した不正な値は API を呼ばず誤りを出す。
	 * - 再読み込みは手動だけ。古い応答は連番で捨て、読み込み中・誤りで前の表を残さない。
	 * - 行見出しは「1 日（月）」。今日の行は「途中」の印で過去の欠測と区別する（`ReportTableView`）。
	 * - 誤り: 404 は一覧へ戻る案内、422 はサーバーの文言、それ以外は固定の文言。
	 */
	import { onDestroy } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { resolveAppPath } from '#lib/navigation.js';
	import ReportTableView from '#lib/reports/ReportTableView.svelte';
	import CompletionPanel from '#lib/reports/CompletionPanel.svelte';
	import { sessionStore } from '#lib/session.svelte.js';
	import { createRequestGuard } from '#lib/reports/requestGuard.js';
	import { getMonthlyReport, type MonthlyReportTable } from '#lib/banto/reportsAdmin.js';
	import {
		classifyDailyError,
		parseReportId,
		type DailyViewError
	} from '#lib/reports/reportDailyView.js';
	import {
		currentMonthLocal,
		dayRowLabels,
		monthlyViewQuery,
		parseMonth,
		resolveMonth,
		shiftMonth,
		periodRangeLabel
	} from '#lib/reports/reportPeriodView.js';

	const FAILED_MESSAGE = '月報を読み込めませんでした。時間をおいて再読み込みしてください。';

	const mountedAt = Date.now();
	const id = $derived(parseReportId(page.url.searchParams.get('id')));
	const resolved = $derived(resolveMonth(page.url.searchParams.get('month'), mountedAt));
	const month = $derived(resolved.ok ? resolved.month : null);
	const badMonth = $derived(resolved.ok ? null : resolved.raw);

	let table = $state<MonthlyReportTable | null>(null);
	const range = $derived(table ? periodRangeLabel(table) : null);
	// 表を受け取った時点の端末の時刻（進行中の行の判定。再描画で変えない）。
	let nowMs = $state(0);
	let loading = $state(false);
	let error = $state<DailyViewError | null>(null);
	const guard = createRequestGuard();
	onDestroy(() => guard.invalidate());
	let monthDraft = $derived(month ?? '');

	async function load(reportId: number, ym: string): Promise<void> {
		const mine = guard.next();
		table = null;
		error = null;
		loading = true;
		try {
			const result = await getMonthlyReport(reportId, ym);
			if (!guard.isCurrent(mine)) return;
			nowMs = Date.now();
			table = result;
		} catch (err) {
			if (!guard.isCurrent(mine)) return;
			error = classifyDailyError(err, FAILED_MESSAGE);
		} finally {
			if (guard.isCurrent(mine)) loading = false;
		}
	}

	$effect(() => {
		const reportId = id;
		const ym = month;
		if (reportId === null || ym === null) {
			guard.invalidate();
			table = null;
			error = null;
			loading = false;
			return;
		}
		void load(reportId, ym);
	});

	function go(next: string): void {
		if (id === null) return;
		void goto(`${resolveAppPath('/reports/monthly')}${monthlyViewQuery(id, next)}`, {
			replaceState: true,
			reset: false
		});
	}

	function applyMonth(): void {
		if (parseMonth(monthDraft) === null) {
			monthDraft = month ?? '';
			return;
		}
		go(monthDraft);
	}

	function shift(months: number): void {
		if (month === null) return;
		const next = shiftMonth(month, months);
		if (next !== null) go(next);
	}

	// 押した時点の今月（画面を開いたまま月をまたいでも古い月へ行かない）。
	function goThisMonth(): void {
		go(currentMonthLocal(Date.now()));
	}
</script>

<section class="period-view report-preview" data-testid="report-monthly-view">
	<p class="back"><a href={resolveAppPath('/reports')}>← 帳票の一覧へ</a></p>

	{#if id === null}
		<p class="note" role="status">
			帳票が指定されていません。<a href={resolveAppPath('/reports')}>
				帳票の一覧
			</a>から月報の帳票を選んで 「月報を見る」を押してください。
		</p>
	{:else}
		<header class="head">
			<h2>{table ? table.title || table.name : '月報の途中経過'}</h2>
			{#if range}<p data-testid="report-period-range">{range}</p>{/if}
			<p class="note">
				<strong>
					途中経過です。
				</strong>表示だけでは保存しません。完成版は「完成状況を確認」から開けます。{#if table}帳票:
					{table.name}・{table.month}{/if}
			</p>
		</header>

		<div class="controls no-print">
			<button type="button" onclick={() => shift(-1)} disabled={loading || month === null}>
				前月
			</button>
			<input
				type="month"
				aria-label="月"
				bind:value={monthDraft}
				onchange={applyMonth}
				disabled={loading}
			/>
			<button type="button" onclick={() => shift(1)} disabled={loading || month === null}>
				翌月
			</button>
			<button type="button" onclick={goThisMonth} disabled={loading}> 今月 </button>
			<button
				type="button"
				class="primary"
				onclick={() => {
					if (month !== null) void load(id, month);
				}}
				disabled={loading || month === null}
			>
				再読み込み
			</button>
		</div>

		{#if badMonth !== null}
			<p class="error" role="alert">
				月の指定が正しくありません（{badMonth}）。月を選び直してください。
			</p>
		{:else if loading}
			<p class="loading" role="status">読み込んでいます。</p>
		{:else if error?.kind === 'notFound'}
			<p class="error" role="alert">
				帳票が見つかりません。<a href={resolveAppPath('/reports')}>帳票の一覧</a>へ戻ってください。
			</p>
		{:else if error}
			<p class="error" role="alert">{error.message}</p>
		{:else if table}
			{#key table}
				{#key sessionStore.identity}
					<CompletionPanel
						target={{ reportId: table.reportId, kind: 'monthly', period: table.month }}
						definitionRevision={table.revision}
					/>
				{/key}
			{/key}
			<h3>途中経過</h3>
			<ReportTableView
				headLabel="日"
				labels={dayRowLabels(table.rows)}
				rows={table.rows}
				fromMs={table.fromMs}
				toMs={table.toMs}
				pages={table.pages}
				notes={table.notes}
				{nowMs}
			/>
		{/if}
	{/if}
</section>

<style>
	.period-view {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		min-width: 0;
	}
	.back,
	.head h2,
	.head p {
		margin: 0;
	}
	.note {
		margin: 0;
		color: var(--banto-text-muted);
		font-size: 0.85rem;
	}
	.controls {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}
	.controls input[type='month'] {
		height: var(--banto-control-height);
		padding: 0 0.5rem;
		background: var(--banto-surface);
		color: var(--banto-text);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
	}
	.loading {
		margin: 0;
		color: var(--banto-text-muted);
	}
	.error {
		margin: 0;
		color: var(--banto-danger);
	}
</style>
