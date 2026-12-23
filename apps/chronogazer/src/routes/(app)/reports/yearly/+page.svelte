<script lang="ts">
	/**
	 * 年報の途中経過（#1232 段 3c、docs/chronogazer/report-design.md §5.2・§9）。
	 * `/reports/yearly?id=<帳票 id>&year=YYYY` で、帳票の定義に従った 1 年度（1 行 = 1 か月）の表を
	 * 今の値から計算して出す。表示時は読み取りだけ。完成状況の確認と手動の保存は CompletionPanel で行う。
	 *
	 * - 年度は「始まりの月がある年」（4 月始まりの 2026 年度 = 2026-04〜2027-03）。`type="number"`・
	 *   前年度/翌年度・今年度。変えたら URL を `replaceState` で合わせる。
	 * - `year` の省略と「今年度」は今日を含む年度。始まりの月は帳票ごとなので `getReport` で定義を
	 *   読んで決め（無ければ 4）、URL を合わせてから表を読む。定義の読みの失敗も同じ誤りの表示で、
	 *   古い応答は表の読みと同じ連番で捨てる。明示した不正な値は API を呼ばず誤りを出す。
	 * - 行見出しは「2026 年 4 月」。今月の行は「途中」の印で過去の欠測と区別する。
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
	import { getReport, getYearlyReport, type YearlyReportTable } from '#lib/banto/reportsAdmin.js';
	import {
		classifyDailyError,
		parseReportId,
		type DailyViewError
	} from '#lib/reports/reportDailyView.js';
	import {
		currentFiscalYearLocal,
		fiscalPeriodLabel,
		monthRowLabels,
		parseYear,
		resolveYearParam,
		shiftYear,
		shouldRedirectToFiscalYear,
		yearlyViewQuery,
		periodRangeLabel
	} from '#lib/reports/reportPeriodView.js';

	const FAILED_MESSAGE = '年報を読み込めませんでした。時間をおいて再読み込みしてください。';

	const id = $derived(parseReportId(page.url.searchParams.get('id')));
	const yearParam = $derived(resolveYearParam(page.url.searchParams.get('year')));
	const year = $derived(yearParam.kind === 'ok' ? yearParam.year : null);
	const badYear = $derived(yearParam.kind === 'bad' ? yearParam.raw : null);

	let table = $state<YearlyReportTable | null>(null);
	const range = $derived(table ? periodRangeLabel(table) : null);
	// 表を受け取った時点の端末の時刻（進行中の行の判定。再描画で変えない）。
	let nowMs = $state(0);
	let loading = $state(false);
	let error = $state<DailyViewError | null>(null);
	const guard = createRequestGuard();
	onDestroy(() => guard.invalidate());
	let yearDraft = $derived(year === null ? '' : String(year));

	async function load(reportId: number, fy: number): Promise<void> {
		const mine = guard.next();
		table = null;
		error = null;
		loading = true;
		try {
			const result = await getYearlyReport(reportId, fy);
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

	function go(reportId: number, fy: number): void {
		void goto(`${resolveAppPath('/reports/yearly')}${yearlyViewQuery(reportId, fy)}`, {
			replaceState: true,
			reset: false
		});
	}

	/** 帳票の定義の始まりの月から今日を含む年度を決め、URL を合わせる（表は URL の変化で読む）。 */
	async function goCurrentFiscalYear(reportId: number): Promise<void> {
		const mine = guard.next();
		const startedYearParamKind = yearParam.kind;
		table = null;
		error = null;
		loading = true;
		try {
			const report = await getReport(reportId);
			if (!guard.isCurrent(mine)) return;
			// 待つ間に画面を離れた・別の帳票や年度の指定へ移ったなら、遅れた応答で年報へ連れ戻さない。
			if (
				!shouldRedirectToFiscalYear({
					pathname: page.url.pathname,
					expectedPathname: resolveAppPath('/reports/yearly'),
					currentId: id,
					requestedId: reportId,
					yearParamKind: yearParam.kind,
					startedYearParamKind
				})
			) {
				return;
			}
			const fy = currentFiscalYearLocal(Date.now(), report.fiscalYearStartMonth);
			// 同じ年度なら URL は変わらず効果が走らないので、直接読み直す。
			if (fy === year) void load(reportId, fy);
			else go(reportId, fy);
		} catch (err) {
			if (!guard.isCurrent(mine)) return;
			error = classifyDailyError(err, FAILED_MESSAGE);
			loading = false;
		}
	}

	$effect(() => {
		const reportId = id;
		if (reportId === null || yearParam.kind === 'bad') {
			guard.invalidate();
			table = null;
			error = null;
			loading = false;
			return;
		}
		if (yearParam.kind === 'omitted') {
			void goCurrentFiscalYear(reportId);
			return;
		}
		void load(reportId, yearParam.year);
	});

	function applyYear(): void {
		const parsed = parseYear(String(yearDraft));
		if (parsed === null || id === null) {
			yearDraft = year === null ? '' : String(year);
			return;
		}
		go(id, parsed);
	}

	function shift(years: number): void {
		if (year === null || id === null) return;
		const next = shiftYear(year, years);
		if (next !== null) go(id, next);
	}
</script>

<section class="period-view report-preview" data-testid="report-yearly-view">
	<p class="back"><a href={resolveAppPath('/reports')}>← 帳票の一覧へ</a></p>

	{#if id === null}
		<p class="note" role="status">
			帳票が指定されていません。<a href={resolveAppPath('/reports')}>
				帳票の一覧
			</a>から年報の帳票を選んで 「年報を見る」を押してください。
		</p>
	{:else}
		<header class="head">
			<h2>{table ? table.title || table.name : '年報の途中経過'}</h2>
			{#if range}<p data-testid="report-period-range">{range}</p>{/if}
			<p class="note">
				<strong>
					途中経過です。
				</strong>表示だけでは保存しません。完成版は「完成状況を確認」から開けます。{#if table}帳票:
					{table.name}{/if}
			</p>
			{#if table}
				<p class="period" data-testid="report-yearly-period">
					{fiscalPeriodLabel(table.fiscalYear, table.rows)}
				</p>
			{/if}
		</header>

		<div class="controls no-print">
			<button type="button" onclick={() => shift(-1)} disabled={loading || year === null}>
				前年度
			</button>
			<input
				type="number"
				aria-label="年度"
				min="1970"
				max="9000"
				step="1"
				bind:value={yearDraft}
				onchange={applyYear}
				disabled={loading}
			/>
			<button type="button" onclick={() => shift(1)} disabled={loading || year === null}>
				翌年度
			</button>
			<button type="button" onclick={() => void goCurrentFiscalYear(id)} disabled={loading}>
				今年度
			</button>
			<button
				type="button"
				class="primary"
				onclick={() => {
					if (year !== null) void load(id, year);
				}}
				disabled={loading || year === null}
			>
				再読み込み
			</button>
		</div>

		{#if badYear !== null}
			<p class="error" role="alert">
				年度の指定が正しくありません（{badYear}）。1970〜9000 の 4 桁の年度を選び直してください。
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
						target={{ reportId: table.reportId, kind: 'yearly', period: String(table.fiscalYear) }}
						definitionRevision={table.revision}
					/>
				{/key}
			{/key}
			<h3>途中経過</h3>
			<ReportTableView
				headLabel="月"
				labels={monthRowLabels(table.rows)}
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
	.period {
		margin-top: 0.25rem;
		font-weight: 600;
	}
	.controls {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.5rem;
	}
	.controls input[type='number'] {
		width: 6rem;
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
