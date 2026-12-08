<script lang="ts">
	/**
	 * 日報の途中経過（#1232 段 2c-2、docs/chronogazer/report-design.md §5.4・§5.5・§9）。
	 * `/reports/daily?id=<帳票 id>&date=YYYY-MM-DD` で、帳票の定義に従った 1 日の表を今の値から
	 * 計算して出す。**完成版ではなく、保存もされない**（完成版の固定は段 4）。
	 *
	 * - 日付は `type="date"`・前日/翌日・今日。変えたら URL を `replaceState` で合わせる。
	 * - 再読み込みは手動だけ（自動の更新は無い）。古い応答は連番で捨て、読み込み中は前の表を消す。
	 * - 欄の状態（一部欠け・記録なし・まだ・当てられない）と末尾の行の印は文字でも区別し、凡例を
	 *   表の近くに出す。表示の規則は `reportDailyView.ts`。
	 * - 誤り: 404 は一覧へ戻る案内、422 はサーバーの文言、それ以外は固定の文言。古い表は残さない。
	 * - viewer も見られる（読むだけ）。印刷・CSV・xlsx は無い。押印の欄は完成版のものなので出さない。
	 */
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { resolveAppPath } from '#lib/navigation.js';
	import { getDailyReport, type DailyReportTable } from '#lib/banto/reportsAdmin.js';
	import {
		LEGEND,
		TAIL_ROWS,
		cellView,
		classifyDailyError,
		dailyViewQuery,
		itemHeading,
		noteText,
		parseDate,
		parseReportId,
		resolveDailyDate,
		rowLabels,
		shiftDay,
		tailCellView,
		todayLocal,
		type DailyViewError
	} from '#lib/reports/reportDailyView.js';

	const mountedAt = Date.now();
	const id = $derived(parseReportId(page.url.searchParams.get('id')));
	// `date` が省略されたときだけ今日。明示した不正な日付は読まずに誤りを出す。
	const resolved = $derived(resolveDailyDate(page.url.searchParams.get('date'), mountedAt));
	const date = $derived(resolved.ok ? resolved.date : null);
	const badDate = $derived(resolved.ok ? null : resolved.raw);

	let table = $state<DailyReportTable | null>(null);
	let loading = $state(false);
	let error = $state<DailyViewError | null>(null);
	let seq = 0;
	// URL の日付が変わったら入力欄も合わせる（戻る・進む・前日・翌日）。不正なら空。
	let dateDraft = $derived(date ?? '');

	async function load(reportId: number, day: string): Promise<void> {
		const mine = ++seq;
		table = null;
		error = null;
		loading = true;
		try {
			const result = await getDailyReport(reportId, day);
			if (mine !== seq) return;
			table = result;
		} catch (err) {
			if (mine !== seq) return;
			error = classifyDailyError(err);
		} finally {
			if (mine === seq) loading = false;
		}
	}

	// id・日付が変わったら読み直す（古い応答は `seq` で捨てる）。
	$effect(() => {
		const reportId = id;
		const day = date;
		if (reportId === null || day === null) {
			seq++;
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

<section class="daily-view" data-testid="report-daily-view">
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
			<p class="note">
				<strong>途中経過です。</strong>完成版ではなく、保存もされません。{#if table}帳票:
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
			{@const labels = rowLabels(table.rows)}
			{#each table.pages as pg, pageIndex (pageIndex)}
				<div class="page-block">
					{#if pg.heading}<h3>{pg.heading}</h3>{/if}
					<div class="table-scroll">
						<table>
							<thead>
								<tr>
									<th scope="col" class="row-head">時</th>
									{#each pg.items as it, i (i)}
										<th scope="col" class="num">
											{itemHeading(it, i)}
											{#if it.unit}<span class="unit">[{it.unit}]</span>{/if}
										</th>
									{/each}
								</tr>
							</thead>
							<tbody>
								{#each table.rows as _row, r (r)}
									<tr>
										<th scope="row" class="row-head">{labels[r]}</th>
										{#each pg.items as it, i (i)}
											{@const v = it.cells[r] ? cellView(it.cells[r], it) : null}
											<td class="num" class:muted={v?.muted} title={v?.description || undefined}>
												{#if v}
													{v.text}{#if v.mark}<span
															class="mark"
															class:word={v.text === ''}
															aria-label={v.description}
														>
															{v.mark}
														</span>{/if}
												{/if}
											</td>
										{/each}
									</tr>
								{/each}
							</tbody>
							<tfoot>
								{#each TAIL_ROWS as tr (tr.key)}
									<tr>
										<th scope="row" class="row-head">{tr.label}</th>
										{#each pg.items as it, i (i)}
											{@const v = tailCellView(it.tail[tr.key], it)}
											<td class="num" class:muted={v.muted} title={v.description || undefined}>
												{v.text}{#if v.mark}<span
														class="mark"
														class:word={v.text === ''}
														aria-label={v.description}
													>
														{v.mark}
													</span>{/if}
											</td>
										{/each}
									</tr>
								{/each}
							</tfoot>
						</table>
					</div>
				</div>
			{/each}

			<ul class="legend" aria-label="凡例">
				{#each LEGEND as entry (entry.mark)}
					<li><span class="mark word">{entry.mark}</span> {entry.text}</li>
				{/each}
			</ul>

			{#if table.notes.length > 0}
				<section class="notes" aria-label="注記">
					<h3>注記</h3>
					<ul>
						{#each table.notes as note, n (n)}
							<li>{noteText(note, table.pages)}</li>
						{/each}
					</ul>
				</section>
			{/if}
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
	.page-block h3,
	.notes h3 {
		margin: 0 0 0.35rem;
		font-size: 1rem;
	}
	.table-scroll {
		overflow-x: auto;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
	}
	table {
		border-collapse: collapse;
		min-width: 100%;
		font-size: 0.85rem;
		font-variant-numeric: tabular-nums;
	}
	th,
	td {
		padding: 0.25rem 0.6rem;
		border-bottom: 1px solid var(--banto-border);
		white-space: nowrap;
	}
	thead th {
		background: var(--banto-surface);
		font-weight: 600;
	}
	tfoot tr:first-child > * {
		border-top: 2px solid var(--banto-border);
	}
	.row-head {
		text-align: left;
		font-weight: 600;
	}
	.num {
		text-align: right;
	}
	.unit {
		color: var(--banto-text-muted);
		font-weight: 400;
		font-size: 0.75rem;
	}
	.muted {
		color: var(--banto-text-muted);
	}
	.mark {
		margin-left: 0.15rem;
		font-weight: 600;
	}
	.mark.word {
		font-size: 0.75rem;
		font-weight: 400;
		margin-left: 0;
	}
	.legend {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem 1rem;
		list-style: none;
		margin: 0;
		padding: 0;
		color: var(--banto-text-muted);
		font-size: 0.8rem;
	}
	.notes ul {
		margin: 0;
		padding-left: 1.2rem;
		font-size: 0.85rem;
	}
</style>
