<script lang="ts">
	/**
	 * 監視画面のトレンド（R1-D の D-3b、recorder-requirements.md §3.3 の「リアル
	 * タイム」）。共通の部品 `TrendChart`（`@banto-industrial/trend`）で描く。設計書
	 * docs/chronogazer/trend-design.md §8・§10 の 4b で**ハイブリッド**にした（直近は
	 * リングバッファ、過去は履歴の区間）。
	 *
	 * 他のパネルと同じく、**グループの定義・ペンごとの表示・描画データを props で受け取るだけ**で、
	 * 自分ではデータを取りに行かない（§3.7.4 の関所のプレビューが使い回す）。管理線・説明文の
	 * 判断は `trendLogic.ts`、データの持ち主は画面の `trendFeed.svelte.ts`。
	 *
	 * - **描画データ**は `hybridData` の結果（`data`）。表示範囲（`view`）は画面が持ち、
	 *   拡大・縮小・パンの結果は `onRangeChange` で返す。追従中は右端が今。
	 * - **「最新へ」**: 追従をやめているときだけ出す。押すと時間窓の幅で追従に戻る。
	 * - **値が無い区間は線を切る**（`null` は欠測。0 の位置に描かない、#414 段階2）。
	 * - **縦軸はペンごと**（部品の既定。単位は凡例に、Q7）。bit のペンは縦軸 0〜1（小数桁は指定しない。False / True で出し、属性で帯にもできる）
	 *   （`toTrendPens`。ヒストリカルと共通）。
	 * - **系列の色はペンの色の枠（`colorSlot`）**。部品が `--banto-chart-<枠>` で塗る。
	 * - **画面いっぱい + 右の列**（2026-12-23 オーナー決定）: グラフは空いた高さを使い（最低 320px）、
	 *   凡例は右に縦に並べて各信号の現在値を大きく出す。品質・しきい値の言い方はデジタル表示と同じ
	 *   （`views` は `penView`）。追従を止めて過去を見ていても、右は現在値のまま。印刷には出さない。
	 * - **凡例は部品のもの**（押せない一覧）。管理線はペンの属性で、部品が描く（`toTrendPens`）。
	 * - 部品の図は中が読まれないので、ペン・単位・窓・値の範囲を画面外の文
	 *   （`trendDescription`）で伝える（D-2 の `meterDescription` と同じ作法）。
	 * - 時間窓は端末ごと（Q4）。選んだ窓は画面が localStorage に覚え、グループの定義には
	 *   書かない。窓を選び直すと追従に戻る。
	 * - `width` は**描画域そのものの幅**（余白を除く。画面が履歴の区間の数を決めるのに使う）。
	 */
	import { TrendChart, type TimeRange, type TrendData } from '@banto-industrial/trend';
	import type { DisplayGroup } from '#lib/banto/displayGroupsAdmin.js';
	import {
		trendCurrentText,
		trendDescription,
		trendWindowLabel,
		type TrendPenInfo
	} from './trendLogic';
	import { lastReceivedText, type PenView } from './monitorLogic';
	import TrendNotes from './TrendNotes.svelte';
	import NoteOverlay from './NoteOverlay.svelte';
	import { sessionStore } from '#lib/session.svelte.js';
	import { toTrendPens } from './trendPens';
	import { gapTimeBands, type HistoryGapTag } from '#lib/historical/historyLogic.js';

	interface Props {
		group: Pick<DisplayGroup, 'name'>;
		pens: readonly TrendPenInfo[];
		/** 現在値の表示（`pens` と同じ並び）。 */
		views: readonly PenView[];
		/** 時刻の表示（端末のロケール）。 */
		timeLabel: (epochMs: number) => string;
		/** 設定不正のペンに添える記録へのリンク（`null` = 出さない）。 */
		tagsHref: string | null;
		/** 描画データ（`null` = まだ無い・別のグループのもの）。 */
		data: TrendData | null;
		/** 表示範囲（`null` = まだ無い。窓の幅の仮の範囲で何も描かない）。 */
		view: TimeRange | null;
		/** 追従中か（やめていれば「最新へ」を出す）。 */
		following: boolean;
		windowSec: number;
		windowOptions: readonly number[];
		onWindowChange: (sec: number) => void;
		/** 拡大・縮小・パン。 */
		onRangeChange: (range: TimeRange) => void;
		/** 「最新へ」。 */
		onFollowLatest: () => void;
		/** パネルの上に添える注記（履歴を読めない・不明なタグ・シミュレーション）。 */
		notices: readonly string[];
		/** 記録の無い期間のあるタグ（ペンの帯で示す。#1306）。 */
		gapTags?: readonly HistoryGapTag[];
		/** 履歴を読み込み中。 */
		historyLoading: boolean;
		/** 表示の時計（サーバーの時刻、ms。`null` = まだ無い）。パンの右端の丸めに使う。 */
		nowMs: number | null;
		/** 描画域の幅（px、画面が履歴の区間の数を決めるのに使う）。 */
		width?: number;
	}

	let {
		group,
		pens,
		views,
		timeLabel,
		tagsHref,
		data,
		view,
		following,
		windowSec,
		windowOptions,
		onWindowChange,
		onRangeChange,
		onFollowLatest,
		notices,
		gapTags = [],
		historyLoading,
		nowMs,
		width = $bindable(0)
	}: Props = $props();

	const trendPens = $derived(toTrendPens(pens));
	const penIds = $derived(trendPens.map((pen) => pen.id));
	const timeBands = $derived(gapTimeBands(gapTags, trendPens));
	const range = $derived(view ?? { startMs: 0, endMs: windowSec * 1000 });

	const description = $derived(
		trendDescription({
			windowSec,
			view,
			following,
			pens,
			penIds,
			data
		})
	);

	const liveChart = $derived({
		range,
		pens: trendPens,
		data,
		timeBands,
		nowMs,
		description,
		notices
	});
	let printChart = $state.raw<typeof liveChart | null>(null);
	const displayed = $derived(printChart ?? liveChart);
	// メモ照会中も収集は継続する。印刷開始時だけ描画入力をまとめて複製する。
	function freezeForPrint(period: TimeRange) {
		const snapshot = $state.snapshot({ ...liveChart, range: period });
		printChart = snapshot;
		return () => {
			if (printChart === snapshot) printChart = null;
		};
	}
</script>

<section class="trend-panel" aria-label={`${group.name} のトレンド表示`}>
	<div class="toolbar">
		<label class="window">
			時間窓
			<select
				value={String(windowSec)}
				disabled={!!printChart}
				onchange={(event) => onWindowChange(Number(event.currentTarget.value))}
			>
				{#each windowOptions as option (option)}
					<option value={String(option)}>{trendWindowLabel(option)}</option>
				{/each}
			</select>
		</label>
		{#if !following}
			<button type="button" class="latest" disabled={!!printChart} onclick={onFollowLatest}>
				最新へ
			</button>
			<span class="paused" role="status">追従を止めています</span>
		{/if}
		{#if historyLoading}
			<span class="loading" role="status">履歴を読み込んでいます。</span>
		{/if}
	</div>

	{#each displayed.notices as notice (notice)}
		<p class="note warn" role="status">{notice}</p>
	{/each}

	<p class="sr-only">{displayed.description}</p>

	{#key JSON.stringify( [sessionStore.identity?.accountId, sessionStore.localDesktop, sessionStore.authDisabled, sessionStore.publicViewer, sessionStore.role, group.name, pens.map((p) => p.tagId)] )}
		<TrendNotes {freezeForPrint} {pens} {view} {following}>
			{#snippet chart(notes, mode, show, onPickTime)}
				<TrendChart
					{onPickTime}
					label={`${group.name} のトレンド`}
					range={displayed.range}
					pens={displayed.pens}
					data={displayed.data}
					timeBands={displayed.timeBands}
					height={320}
					fillHeight
					legendPlacement="right"
					emptyMessage="表示できる値はまだありません"
					bind:width
					nowMs={displayed.nowMs ?? undefined}
					onRangeChange={printChart ? undefined : onRangeChange}
					legendLabel="ペン"
				>
					{#snippet legendValue(_pen, index)}
						{@const view = views[index]}
						{#if view && pens[index]}
							{@const lastReceived = lastReceivedText(view, timeLabel)}
							<span class="current" data-state={view.state} data-level={view.level}>
								<span class="value-label">現在値</span>
								<span class="reading">
									{#if view.state !== 'good'}<span class="state">{view.stateLabel}</span>{/if}
									{#if view.levelLabel && view.level !== 'normal'}
										<span class="level">{view.levelLabel}</span>
									{/if}
									<span class="number">
										<span class="value">{trendCurrentText(view, pens[index])}</span>
										{#if pens[index].unit}<span class="unit">{pens[index].unit}</span>{/if}
									</span>
								</span>
								{#if lastReceived !== null}<span class="last-received">{lastReceived}</span>{/if}
								{#if view.linkToTags && tagsHref}
									<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- tagsHref は呼び出し側が resolveAppPath() で作る -->
									<a class="fix-link" href={tagsHref}>「記録」ページで直す</a>
								{/if}
							</span>
						{/if}
					{/snippet}
					{#snippet plotOverlay(plotWidth, plotHeight, yAt)}
						<NoteOverlay
							{notes}
							{mode}
							range={displayed.range}
							{show}
							{yAt}
							width={plotWidth}
							height={plotHeight}
							tagIds={pens.map((p) => p.tagId)}
						/>
					{/snippet}
				</TrendChart>
			{/snippet}
		</TrendNotes>
	{/key}
</section>

<style>
	.trend-panel {
		/* 画面の残りの高さを使う（低い窓では中身の高さのまま、親がスクロールする）。 */
		flex: 1 0 auto;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 0.75rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-surface);
		min-width: 0;
	}

	/* 右の列の 2 行目（左は部品の縦軸の範囲・カーソルの値）にそのまま並ぶ。 */
	.current {
		display: contents;
	}

	.reading {
		display: flex;
		flex: 0 1 auto;
		flex-wrap: wrap;
		justify-content: flex-end;
		align-items: baseline;
		gap: 0.35rem;
		max-width: 100%;
		margin-left: auto;
	}

	.last-received,
	.fix-link {
		display: block;
		flex: 0 0 100%;
		min-width: 0;
	}

	.number {
		margin-left: auto;
		min-width: 0;
		text-align: right;
		overflow-wrap: anywhere;
	}

	.value {
		font-size: 1.5rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		line-height: 1.2;
	}

	.unit {
		margin-left: 0.25rem;
		color: var(--banto-text-muted);
	}

	/* 品質・しきい値の色はデジタル表示（`DigitalPanel.svelte`）と同じ。 */
	.state,
	.level {
		padding: 0.05rem 0.4rem;
		border-radius: var(--banto-radius);
		font-size: 0.75rem;
	}

	.current[data-state='bad'] .state,
	.current[data-state='invalid'] .state {
		background: var(--banto-danger-tint);
		color: var(--banto-danger-tint-text);
	}

	.current[data-state='stale'] .state,
	.current[data-state='uncollected'] .state,
	.current[data-level='H'] .level,
	.current[data-level='L'] .level {
		background: var(--banto-warning-tint);
		color: var(--banto-warning-tint-text);
	}

	.current[data-level='HH'] .level,
	.current[data-level='LL'] .level {
		background: var(--banto-danger-tint);
		color: var(--banto-danger-tint-text);
	}

	.current:not([data-state='good']) .value {
		color: var(--banto-text-muted);
	}

	.current[data-level='H'] .value,
	.current[data-level='L'] .value {
		color: var(--banto-warning);
	}

	.current[data-level='HH'] .value,
	.current[data-level='LL'] .value {
		color: var(--banto-danger);
	}

	.last-received,
	.fix-link {
		font-size: 0.75rem;
		text-align: right;
		color: var(--banto-text-muted);
	}

	.fix-link {
		color: var(--banto-primary);
	}

	.toolbar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.75rem;
		font-size: 0.85rem;
	}

	.window {
		display: inline-flex;
		align-items: center;
		gap: 0.4rem;
		color: var(--banto-text-muted);
	}

	.window select {
		font: inherit;
	}

	.loading,
	.paused {
		color: var(--banto-text-muted);
	}

	.latest {
		font: inherit;
	}

	.note {
		margin: 0;
		font-size: 0.85rem;
	}

	.note.warn {
		color: var(--banto-warning-tint-text);
		background: var(--banto-warning-tint);
		padding: 0.35rem 0.6rem;
		border-radius: var(--banto-radius);
	}

	/* 読み上げ用の隠し文字。`.sr-only` はパネルの説明文だけにする。 */
	.value-label,
	.sr-only {
		position: absolute;
		width: 1px;
		height: 1px;
		padding: 0;
		margin: -1px;
		overflow: hidden;
		clip: rect(0, 0, 0, 0);
		white-space: nowrap;
		border: 0;
	}
	@media print {
		.toolbar {
			display: none;
		}
		.trend-panel {
			display: block;
		}
		.trend-panel :global(.bi-trend__overlay) {
			display: none;
		}
	}
</style>
