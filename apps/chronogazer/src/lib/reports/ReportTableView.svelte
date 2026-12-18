<script lang="ts">
	/**
	 * 日報・月報・年報の途中経過の表（#1232 段 3c、docs/chronogazer/report-design.md §5.4・§5.5）。
	 * ページごとの表（行見出し・項目の列・欄の印・末尾の 4 行）と凡例と注記を出す共通の部品。
	 * 行見出しの並び・行の区間・「今」は呼び出し側が渡す（「今」は表を受け取った時点で 1 度だけ
	 * 取った値）。進行中の行の見せ方は `reportPeriodView.ts`。押印の欄は完成版のものなので出さない。
	 */
	import type { ComputedPage, ReportNote } from '#lib/banto/reportsAdmin.js';
	import NoteFootnotes from '#lib/monitor/NoteFootnotes.svelte';
	import { LEGEND, TAIL_ROWS, itemHeading, tailCellView } from '#lib/reports/reportDailyView.js';
	import {
		IN_PROGRESS_LEGEND,
		TAIL_MARK_NOTE,
		noteView,
		reportNoteTagIds,
		rowCellView
	} from '#lib/reports/reportPeriodView.js';

	interface Props {
		/** 行見出しの列の見出し（「時」「日」「月」）。 */
		headLabel: string;
		labels: string[];
		fromMs: number;
		toMs: number;
		rows: { startMs: number; endMs: number }[];
		pages: ComputedPage[];
		notes: ReportNote[];
		/** 表を受け取った時点の端末の時刻（ms）。 */
		nowMs: number;
	}

	let { headLabel, labels, fromMs, toMs, rows, pages, notes, nowMs }: Props = $props();
	const noteTags = $derived(reportNoteTagIds(pages, notes));

	const noteViews = $derived(notes.map((n) => noteView(n, pages, rows, nowMs, labels)));
	const pastNotes = $derived(noteViews.filter((n) => !n.inProgress));
	const progressNotes = $derived(noteViews.filter((n) => n.inProgress));
</script>

{#each pages as pg, pageIndex (pageIndex)}
	<div class="page-block">
		{#if pg.heading}<h3>{pg.heading}</h3>{/if}
		<div class="table-scroll">
			<table>
				<thead>
					<tr>
						<th scope="col" class="row-head">{headLabel}</th>
						{#each pg.items as it, i (i)}
							<th scope="col" class="num">
								{itemHeading(it, i)}
								{#if it.unit}<span class="unit">[{it.unit}]</span>{/if}
							</th>
						{/each}
					</tr>
				</thead>
				<tbody>
					{#each rows as row, r (r)}
						<tr>
							<th scope="row" class="row-head">{labels[r]}</th>
							{#each pg.items as it, i (i)}
								{@const v = it.cells[r] ? rowCellView(it.cells[r], it, row, nowMs) : null}
								<td class="num" class:muted={v?.muted} title={v?.description || undefined}>
									{#if v}
										{v.text}{#if v.mark}<span
												class="mark"
												class:word={v.word}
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
	{#each [...LEGEND, ...IN_PROGRESS_LEGEND] as entry (entry.mark)}
		<li><span class="mark word">{entry.mark}</span> {entry.text}</li>
	{/each}
	<li>{TAIL_MARK_NOTE}</li>
</ul>

{#if notes.length > 0}
	<section class="notes" aria-label="注記">
		<h3>注記</h3>
		{#if pastNotes.length > 0}
			<ul>
				{#each pastNotes as n, i (i)}
					<li>{n.text}</li>
				{/each}
			</ul>
		{/if}
		{#if progressNotes.length > 0}
			<h4>進行中の行</h4>
			<ul data-testid="report-progress-notes">
				{#each progressNotes as n, i (i)}
					<li>{n.text}</li>
				{/each}
			</ul>
		{/if}
	</section>
{/if}

{#if noteTags.length}
	<NoteFootnotes tagIds={noteTags} {fromMs} toExclusiveMs={toMs} />
{/if}

<style>
	.page-block h3,
	.notes h3 {
		margin: 0 0 0.35rem;
		font-size: 1rem;
	}
	.notes h4 {
		margin: 0.5rem 0 0.25rem;
		font-size: 0.9rem;
	}
	.table-scroll {
		overflow-x: auto;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
	}
	@media print {
		.table-scroll {
			overflow: visible;
		}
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
