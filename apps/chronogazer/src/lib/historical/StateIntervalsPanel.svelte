<script lang="ts">
	import { onDestroy, untrack } from 'svelte';
	import { isProviderError } from '@banto/admin-core';
	import { getStateIntervals, type StateIntervals } from '#lib/banto/collectAdmin.js';
	import type { Tag } from '#lib/banto/tagRegistryAdmin.js';
	import { dateInput, duration, isStateTag, localStamp, stateQuery } from './stateIntervals.js';

	let { tags, initial }: { tags: Tag[]; initial: { startMs: number; endMs: number } } = $props();
	const original = untrack(() => ({ ...initial }));
	const choices = $derived(tags.filter(isStateTag));
	let tagId = $state<number>(0);
	let from = $state(dateInput(original.startMs));
	let to = $state(dateInput(original.endMs));
	let values = $state('1');
	let pending = $state(false);
	let error = $state('');
	let result = $state.raw<StateIntervals | null>(null);
	let running = $state.raw<ReadonlySet<number>>(new Set());
	const pageSize = 50;
	let intervalsPage = $state(0);
	let totalsPage = $state(0);
	let controller: AbortController | undefined;
	onDestroy(() => controller?.abort());

	function clear() {
		result = null;
		error = '';
		intervalsPage = 0;
		totalsPage = 0;
	}
	async function load(event: SubmitEvent) {
		event.preventDefault();
		if (pending) return;
		clear();
		if (!choices.some((tag) => tag.id === tagId)) {
			error = '記録タグを選択してください。';
			return;
		}
		const query = stateQuery(tagId, from, to, values, original);
		if (typeof query === 'string') {
			error = query;
			return;
		}
		pending = true;
		controller = new AbortController();
		try {
			const response = await getStateIntervals(query, controller.signal);
			if (response.state !== 'ready') {
				error =
					response.state === 'notRunning'
						? '収集が停止しています。'
						: '記録を読み出せませんでした。もう一度お試しください。';
				return;
			}
			running = new Set(query.runningValues);
			result = response.data;
		} catch (err) {
			error =
				isProviderError(err) && err.body.kind === 'validation'
					? err.body.field_errors.map((e) => e.message).join(' / ')
					: `記録を読み出せませんでした（${err instanceof Error ? err.message : String(err)}）。`;
		} finally {
			pending = false;
		}
	}
</script>

{#snippet pager(label: string, count: number, index: number, change: (i: number) => void)}
	<div class="pages">
		<span aria-live="polite">
			{count === 0
				? '0 件'
				: `${index * pageSize + 1}〜${Math.min(count, (index + 1) * pageSize)} 件 / 全 ${count} 件`}
		</span>
		{#if count > pageSize}
			{@const pages = Math.ceil(count / pageSize)}
			<button
				type="button"
				aria-label={label + 'の前のページ'}
				disabled={!index}
				onclick={() => change(index - 1)}
			>
				前へ
			</button>
			<input
				type="number"
				aria-label={label + 'のページ番号'}
				min="1"
				max={pages}
				step="1"
				value={index + 1}
				onchange={(event) => {
					const target = event.currentTarget;
					const n = target.valueAsNumber;
					if (Number.isInteger(n) && n >= 1 && n <= pages) change(n - 1);
					else target.value = String(index + 1);
				}}
			/>
			/ {pages}
			<button
				type="button"
				aria-label={label + 'の次のページ'}
				disabled={(index + 1) * pageSize >= count}
				onclick={() => change(index + 1)}
			>
				次へ
			</button>
		{/if}
	</div>
{/snippet}

<section aria-label="状態区間・稼働時間">
	<h3>状態区間・稼働時間</h3>
	<p>
		選んだタグの記録値で集計します。運転値以外の整数は停止、記録がない時間は不明として扱います。
	</p>
	{#if !choices.length}
		<p role="status">選択できるビット型または整数型の記録タグがありません。</p>
	{:else}
		<form onsubmit={load} oninput={clear} onchange={clear}>
			<fieldset disabled={pending}>
				<label>
					記録タグ
					<select bind:value={tagId}>
						<option value={0}>選択してください</option>
						{#each choices as tag (tag.id)}
							<option value={tag.id}>
								{tag.name}（{tag.dataType}・ID {tag.id}）{tag.enabled ? '' : '［無効］'}
							</option>
						{/each}
					</select>
				</label>
				<label>開始<input type="datetime-local" step="0.001" bind:value={from} /></label>
				<label>終了（含まない）<input type="datetime-local" step="0.001" bind:value={to} /></label>
				<label>運転値（カンマ区切り）<input type="text" bind:value={values} /></label>
				<button type="submit" class="primary" disabled={!tagId}>
					{pending ? '集計中…' : '集計する'}
				</button>
			</fieldset>
		</form>
		<p>
			この端末の時刻で 31 日以内を指定してください。開始を含み、終了は含みません。運転値は整数で
			1〜256 件です。
		</p>
		{#if error}<p role="alert">{error}</p>{/if}
		{#if result}
			{@const data = result}
			{#if data.simulation}<p role="status" class="warning">
					現在の接続設定はシミュレーションです。シミュレーションの値は記録されません。
				</p>{/if}
			<p class="period">
				{localStamp(data.fromMs)} 〜 {localStamp(data.toMs)} 未満（合計 {duration(
					data.toMs - data.fromMs
				)}）
			</p>
			<dl>
				<div>
					<dt>運転時間</dt>
					<dd>{duration(data.runningMs)}</dd>
				</div>
				<div>
					<dt>停止時間</dt>
					<dd>{duration(data.stoppedMs)}</dd>
				</div>
				<div class:warning={data.unknownMs > 0}>
					<dt>不明時間</dt>
					<dd>{duration(data.unknownMs)}</dd>
				</div>
			</dl>
			{#if data.unknownMs === data.toMs - data.fromMs}
				<p role="status">全期間が不明です。運転・停止の判定に使える記録がありません。</p>
			{/if}
			<p>時間の長さは「時:分:秒.ミリ秒」で表示します。24 時間を超えても時間は通算します。</p>
			{#if data.totals.length}
				<div class="heading">
					<h4>記録値別の合計</h4>
					{@render pager('合計', data.totals.length, totalsPage, (i) => (totalsPage = i))}
				</div>
				<div class="scroll">
					<table aria-label="記録値別の合計">
						<thead><tr><th>記録値</th><th>判定</th><th>合計時間</th></tr></thead>
						<tbody>
							{#each data.totals.slice(totalsPage * pageSize, (totalsPage + 1) * pageSize) as row (row.value)}
								<tr>
									<td>{row.value}</td><td>{running.has(row.value) ? '運転' : '停止'}</td><td>
										{duration(row.durationMs)}
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			{/if}
			<div class="heading">
				<h4>状態区間</h4>
				{@render pager(
					'状態区間',
					data.intervals.length,
					intervalsPage,
					(i) => (intervalsPage = i)
				)}
			</div>
			<div class="scroll">
				<table aria-label="状態区間">
					<thead>
						<tr>
							<th>開始</th><th>終了（含まない）</th><th>記録値</th><th>判定</th><th>継続時間</th>
						</tr>
					</thead>
					<tbody>
						{#each data.intervals.slice(intervalsPage * pageSize, (intervalsPage + 1) * pageSize) as row (row.fromMs)}
							<tr class:warning={row.value === null}>
								<td>{localStamp(row.fromMs)}</td><td>{localStamp(row.toMs)}</td><td>
									{row.value ?? '—'}
								</td><td>
									{row.value === null ? '不明' : running.has(row.value) ? '運転' : '停止'}
								</td><td>{duration(row.durationMs)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	{/if}
</section>

<style>
	section {
		min-height: 0;
		overflow: auto;
		padding: 0.5rem 0.25rem 1rem;
		font-size: 0.875rem;
		font-variant-numeric: tabular-nums;
	}
	h3,
	h4,
	p,
	dd,
	dl {
		margin: 0;
	}
	h3 {
		font-size: 1.05rem;
	}
	h4 {
		font-size: 0.95rem;
	}
	p {
		margin: 0.55rem 0;
		line-height: 1.6;
		color: var(--banto-text-muted);
	}
	.period {
		color: var(--banto-text);
	}
	fieldset,
	.heading,
	.pages,
	dl {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		flex-wrap: wrap;
	}
	fieldset {
		margin: 1rem 0 0;
		padding: 0;
		border: 0;
		min-width: 0;
		align-items: flex-end;
	}
	label {
		display: grid;
		gap: 0.3rem;
		min-width: 0;
		max-width: 100%;
	}
	select,
	input,
	button {
		font: inherit;
		color: inherit;
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
		height: var(--banto-control-height);
		min-width: 0;
		box-sizing: border-box;
		padding: 0 0.6rem;
	}
	button {
		cursor: pointer;
	}
	button.primary {
		background: var(--banto-primary-solid);
		color: var(--banto-on-solid);
		font-weight: 600;
	}
	button:disabled {
		opacity: 0.5;
		cursor: default;
	}
	dl > div {
		flex: 1 1 10rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
		padding: 0.75rem;
	}
	dd {
		font-size: 1.25rem;
		font-weight: 600;
		margin-top: 0.25rem;
	}
	.heading {
		justify-content: space-between;
		margin: 1rem 0 0.45rem;
	}
	.pages input {
		width: 5.5rem;
	}
	.scroll {
		overflow: auto;
		max-height: 22rem;
	}
	table {
		border-collapse: collapse;
		width: 100%;
		white-space: nowrap;
	}
	td,
	th {
		text-align: left;
		padding: 0.4rem 0.6rem;
		border-bottom: 1px solid var(--banto-border);
	}
	th {
		position: sticky;
		top: 0;
		background: var(--banto-surface);
	}
	.warning {
		color: var(--banto-warning-tint-text);
		background: var(--banto-warning-tint);
		font-weight: 600;
	}
	[role='alert'] {
		color: var(--banto-danger);
	}
</style>
