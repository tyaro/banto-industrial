<script lang="ts">
	/**
	 * 日報の途中経過（#1232 段 2c-2、docs/chronogazer/report-design.md §5.4・§5.5・§9）。
	 * `/reports/daily?id=<帳票 id>&date=YYYY-MM-DD` で、帳票の定義に従った 1 日の表を今の値から
	 * 計算して出す。表示時は読み取りだけ。完成状況の確認と手動の保存は CompletionPanel で行う。
	 *
	 * - 日付は `type="date"`・前日/翌日・今日。変えたら URL を `replaceState` で合わせる。
	 * - 再読み込みは手動だけ（自動の更新は無い）。古い応答は連番で捨て、読み込み中は前の表を消す。
	 * - 表の部分は `ReportTableView`（月報・年報と共通。進行中の行は「途中」の印で過去の欠測と分ける）。
	 * - 欄の状態（一部欠け・記録なし・まだ・当てられない）と末尾の行の印は文字でも区別し、凡例を
	 *   表の近くに出す。表示の規則は `reportDailyView.ts`。
	 * - 誤り: 404 は一覧へ戻る案内、422 はサーバーの文言、それ以外は固定の文言。古い表は残さない。
	 * - viewer も見られる（読むだけ）。押印の欄は完成版にだけ出す。
	 */
	import { onDestroy } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { resolveAppPath } from '#lib/navigation.js';
	import ReportTableView from '#lib/reports/ReportTableView.svelte';
	import CompletionPanel from '#lib/reports/CompletionPanel.svelte';
	import { sessionStore } from '#lib/session.svelte.js';
	import { createRequestGuard } from '#lib/reports/requestGuard.js';
	import { getDailyReport, type DailyReportTable } from '#lib/banto/reportsAdmin.js';
	import {
		classifyDailyError,
		dailyViewQuery,
		parseDate,
		parseReportId,
		resolveDailyDate,
		rowLabels,
		shiftDay,
		todayLocal,
		type DailyViewError
	} from '#lib/reports/reportDailyView.js';
	import { periodRangeLabel } from '#lib/reports/reportPeriodView.js';

	const mountedAt = Date.now();
	const id = $derived(parseReportId(page.url.searchParams.get('id')));
	// `date` が省略されたときだけ今日。明示した不正な日付は読まずに誤りを出す。
	const resolved = $derived(resolveDailyDate(page.url.searchParams.get('date'), mountedAt));
	const date = $derived(resolved.ok ? resolved.date : null);
	const badDate = $derived(resolved.ok ? null : resolved.raw);

	let table = $state<DailyReportTable | null>(null);
	const range = $derived(table ? periodRangeLabel(table) : null);
	// 表を受け取った時点の端末の時刻（進行中の行の判定。再描画で変えない）。
	let nowMs = $state(0);
	let loading = $state(false);
	let error = $state<DailyViewError | null>(null);
	const guard = createRequestGuard();
	onDestroy(() => guard.invalidate());
	// URL の日付が変わったら入力欄も合わせる（戻る・進む・前日・翌日）。不正なら空。
	let dateDraft = $derived(date ?? '');

	async function load(reportId: number, day: string): Promise<void> {
		const mine = guard.next();
		table = null;
		error = null;
		loading = true;
		try {
			const result = await getDailyReport(reportId, day);
			if (!guard.isCurrent(mine)) return;
			nowMs = Date.now();
			table = result;
		} catch (err) {
			if (!guard.isCurrent(mine)) return;
			error = classifyDailyError(err);
		} finally {
			if (guard.isCurrent(mine)) loading = false;
		}
	}

	// id・日付が変わったら読み直す（古い応答は 連番の道具（`requestGuard`）で捨てる）。
	$effect(() => {
		const reportId = id;
		const day = date;
		if (reportId === null || day === null) {
			guard.invalidate();
			table = null;
			error = null;
			loading = false;
			return;
		}
		void load(reportId, day);
	});

	function go(next: string): void {
		if (id === null) return;
		void goto(`${resolveAppPath('/reports/daily')}${dailyViewQuery(id, next)}`, {
			replaceState: true,
			reset: false
		});
	}

	function applyDate(): void {
		if (parseDate(dateDraft) === null) {
			dateDraft = date ?? '';
			return;
		}
		go(dateDraft);
	}

	function shift(days: number): void {
		if (date === null) return;
		const next = shiftDay(date, days);
		if (next !== null) go(next);
	}

	// 押した時点の今日（画面を開いたまま日付をまたいでも古い日へ行かない）。
	function goToday(): void {
		go(todayLocal(Date.now()));
	}
</script>

<section class="daily-view report-preview" data-testid="report-daily-view">
	<p class="back"><a href={resolveAppPath('/reports')}>← 帳票の一覧へ</a></p>

	{#if id === null}
		<p class="note" role="status">
			帳票が指定されていません。<a href={resolveAppPath('/reports')}>
				帳票の一覧
			</a>から日報の帳票を選んで 「日報を見る」を押してください。
		</p>
	{:else}
		<header class="head">
			<h2>{table ? table.title || table.name : '日報の途中経過'}</h2>
			{#if range}<p data-testid="report-period-range">{range}</p>{/if}
			<p class="note">
				<strong>
					途中経過です。
				</strong>表示だけでは保存しません。完成版は「完成状況を確認」から開けます。{#if table}帳票:
					{table.name}・{table.date}{/if}
			</p>
		</header>

		<div class="controls no-print">
			<button type="button" onclick={() => shift(-1)} disabled={loading || date === null}>
				前日
			</button>
			<input
				type="date"
				aria-label="日付"
				bind:value={dateDraft}
				onchange={applyDate}
				disabled={loading}
			/>
			<button type="button" onclick={() => shift(1)} disabled={loading || date === null}>
				翌日
			</button>
			<button type="button" onclick={goToday} disabled={loading}> 今日 </button>
			<button
				type="button"
				class="primary"
				onclick={() => {
					if (date !== null) void load(id, date);
				}}
				disabled={loading || date === null}
			>
				再読み込み
			</button>
		</div>

		{#if badDate !== null}
			<p class="error" role="alert">
				日付の指定が正しくありません（{badDate}）。日付を選び直してください。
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
						target={{ reportId: table.reportId, kind: 'daily', period: table.date }}
						definitionRevision={table.revision}
					/>
				{/key}
			{/key}
			<h3>途中経過</h3>
			<ReportTableView
				headLabel="時"
				labels={rowLabels(table.rows)}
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
	.daily-view {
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
	.controls input[type='date'] {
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
