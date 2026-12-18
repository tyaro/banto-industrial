<script lang="ts">
	import { onDestroy, tick, untrack, type Snippet } from 'svelte';
	import type { TimeRange } from '@banto-industrial/trend';
	import { isDemoBuild } from '#lib/banto/environment.js';
	import { loadPanelNotes, trendNotes, type TrendNote } from '#lib/banto/trendNotes.js';
	import { sessionStore } from '#lib/session.svelte.js';
	import type { TrendPenInfo } from './trendLogic';
	import NoteFootnotes from './NoteFootnotes.svelte';
	import { loadOutputNotes, noteOutputMessage } from './noteOutput';
	import { operationId, visibleNotes, type PickTime, type NoteMode } from './noteLayout';

	let {
		pens,
		view,
		following,
		freezeForPrint,
		chart
	}: {
		pens: readonly TrendPenInfo[];
		view: TimeRange | null;
		following: boolean;
		freezeForPrint: (period: TimeRange) => () => void;
		chart: Snippet<[TrendNote[], NoteMode, (notes: TrendNote[]) => void, PickTime | undefined]>;
	} = $props();

	// Pages の模擬サーバーにメモ API はない。非表示に固定して一覧の照会も止める。
	const demo = isDemoBuild();
	let mode = $state<NoteMode>(demo ? 'hidden' : 'full');
	let picking = $state(false);
	let records = $state<TrendNote[]>([]);
	let permission = $state(false);
	let more = $state(false);
	let readError = $state(false);
	let reload = $state(0);
	let loadedRange = $state<TimeRange | null>(null);
	const showing = $derived(view ? visibleNotes(records, view) : []);
	const canWrite = $derived(
		permission &&
			!sessionStore.authDisabled &&
			!sessionStore.publicViewer &&
			!!sessionStore.identity
	);
	const tags = $derived(
		pens.filter((p, i) => pens.findIndex((other) => other.tagId === p.tagId) === i)
	);
	// 追従で秒ごとに読み直さない。手動のパンと縮尺変更は確定した範囲を使う。
	const request = $derived(
		view && mode !== 'hidden' && pens.length
			? JSON.stringify([
					following ? Math.floor(view.endMs / 10000) : view.endMs,
					view.endMs - view.startMs,
					following,
					reload
				])
			: null
	);

	$effect(() => {
		const key = request;
		loadedRange = null;
		if (!key) {
			records = [];
			permission = false;
			more = false;
			readError = false;
			picking = false;
			return;
		}
		const range = untrack(() => view);
		if (!range) return;
		const tagIds = untrack(() => tags.map((t) => t.tagId));
		let current = true;
		let poll: ReturnType<typeof setTimeout>;
		async function refresh() {
			if (!range) return;
			try {
				const result = await loadPanelNotes({
					tagIds,
					fromMs: Math.floor(range.startMs),
					toMs: Math.ceil(range.endMs) - 1
				});
				if (!current) return;
				loadedRange = range;
				records = result.notes;
				more = result.more;
				permission = result.canCreate;
				readError = false;
			} catch {
				if (!current) return;
				records = [];
				more = false;
				permission = false;
				loadedRange = null;
				readError = true;
				picking = false;
			}
			poll = setTimeout(refresh, 30000);
		}
		const timer = setTimeout(refresh, 180);
		return () => {
			current = false;
			clearTimeout(timer);
			clearTimeout(poll);
		};
	});

	let panel = $state<HTMLDialogElement>();
	let page = $state<'list' | 'read' | 'add' | 'edit' | 'void'>('list');
	let list = $state<TrendNote[]>([]);
	let selected = $state<TrendNote | null>(null);
	let revisions = $state<TrendNote[]>([]);
	let loading = $state(false);
	let saving = $state(false);
	let problem = $state('');
	let text = $state('');
	let tagId = $state(0);
	let start = $state('');
	let end = $state('');
	let originalStart = $state('');
	let pickedTime = $state(0);
	let pickedValues = $state<(number | null)[]>([]);
	let ticket = 0;
	let lastRequest = '';
	let requestId = '';
	function local(ms: number) {
		const dt = new Date(ms);
		return new Date(ms - dt.getTimezoneOffset() * 60000).toISOString().slice(0, -1);
	}
	function date(ms: number) {
		return new Date(ms).toLocaleString();
	}
	function period(n: TrendNote) {
		return date(n.timeMs) + (n.endMs === null ? '' : ' 〜 ' + date(n.endMs));
	}
	function open() {
		picking = false;
		problem = '';
		lastRequest = '';
		ticket++;
		if (!panel?.open) panel?.showModal();
	}
	function close() {
		if (saving) return;
		ticket++;
		panel?.close();
		selected = null;
		list = [];
		revisions = [];
		problem = '';
	}
	function add(ms: number, values: (number | null)[]) {
		if (!canWrite || !tags.length) return;
		page = 'add';
		tagId = tags[0].tagId;
		text = '';
		end = '';
		pickedTime = ms;
		start = originalStart = local(ms);
		pickedValues = values;
		open();
	}
	function show(notes: TrendNote[]) {
		if (notes.length === 1) {
			void inspect(notes[0]);
			return;
		}
		page = 'list';
		list = notes;
		open();
	}
	async function inspect(note: TrendNote) {
		selected = note;
		page = 'read';
		revisions = [];
		loading = true;
		open();
		const id = ticket;
		try {
			const history = await trendNotes.history(note.id);
			if (ticket !== id) return;
			revisions = history;
			if (history.length) selected = history[history.length - 1];
		} catch {
			if (ticket === id) problem = '履歴を取得できませんでした。';
		} finally {
			if (ticket === id) loading = false;
		}
	}

	async function save() {
		if (saving || !canWrite) return;
		const body = text.trim();
		problem = '';
		if (page !== 'void' && (!body || Array.from(body).length > 1000)) {
			problem = 'メモは 1〜1000 文字で入力してください。';
			return;
		}
		const operation = JSON.stringify([
			page,
			selected?.id,
			selected?.revision,
			tagId,
			start,
			end,
			body
		]);
		// 送信後に応答だけ失われても、同じ操作を二重に記録しない。
		if (lastRequest !== operation) {
			requestId = operationId();
			lastRequest = operation;
		}
		saving = true;
		try {
			let updated: TrendNote;
			if (page === 'add') {
				const timeMs = start === originalStart ? pickedTime : new Date(start).getTime();
				const endMs = end ? new Date(end).getTime() : null;
				if (
					!Number.isFinite(timeMs) ||
					(endMs !== null && (!Number.isFinite(endMs) || endMs < timeMs))
				) {
					problem = '開始と終了の時刻を確認してください。';
					return;
				}
				const value =
					timeMs === pickedTime
						? (pickedValues[pens.findIndex((p) => p.tagId === tagId)] ?? null)
						: null;
				updated = await trendNotes.create({ requestId, timeMs, endMs, value, text: body, tagId });
			} else if (selected?.canEdit && !selected.voided) {
				const baseRevision = selected.revision;
				if (page === 'edit')
					updated = await trendNotes.edit(selected.id, { requestId, baseRevision, text: body });
				else if (page === 'void')
					updated = await trendNotes.void(selected.id, { requestId, baseRevision });
				else return;
			} else return;
			// 一覧の再照会前に開き直しても変更済みの版を使う。
			records = [updated, ...records.filter((n) => n.id !== updated.id)];
			reload++;
			saving = false;
			close();
		} catch {
			problem =
				'保存を確認できませんでした。再試行するか、一覧から最新の版と権限を確認してください。';
			reload++;
		} finally {
			saving = false;
		}
	}

	// 印刷は付箋の表示設定とは独立。取得中はグラフの時刻も固定し、紙面と同じ範囲で再照会する。
	let printRange = $state<TimeRange | null>(null);
	let printNotes = $state<TrendNote[] | null>(null);
	let printError = $state<{ range: TimeRange; following: boolean; message: string } | null>(null);
	// 紙面は対象の範囲が一致する失敗だけを示す。追従で右端が動いても画面には直前の失敗を残す。
	const failedHere = $derived(
		view &&
			printError &&
			view.startMs === printError.range.startMs &&
			view.endMs === printError.range.endMs
	);
	const failedWhileFollowing = $derived(
		following &&
			printError?.following &&
			view &&
			view.endMs - view.startMs === printError.range.endMs - printError.range.startMs
	);
	const outputRange = $derived(printRange ?? view);
	let releaseChart: (() => void) | undefined;
	let destroyed = false;
	onDestroy(() => {
		destroyed = true;
		releaseChart?.();
		releaseChart = undefined;
	});
	const canUsePanel = $derived(
		view &&
			loadedRange &&
			!more &&
			view.startMs === loadedRange.startMs &&
			view.endMs === loadedRange.endMs
	);
	const footnotes = $derived(
		printNotes ??
			(canUsePanel && !printRange
				? showing.filter((n) => !n.voided).sort((a, b) => a.timeMs - b.timeMs)
				: null)
	);

	async function printPeriod() {
		if (!view || printRange || demo || panel?.open) return;
		const range = { ...view };
		const wasFollowing = following;
		printRange = range;
		printError = null;
		try {
			releaseChart = freezeForPrint(range);
			const notes = await loadOutputNotes(
				tags.map((t) => t.tagId),
				range.startMs,
				range.endMs
			);
			if (destroyed) return;
			printNotes = notes;
			await tick();
			if (!destroyed) window.print();
		} catch (error) {
			if (!destroyed)
				printError = { range, following: wasFollowing, message: noteOutputMessage(error) };
		} finally {
			releaseChart?.();
			releaseChart = undefined;
			printNotes = null;
			printRange = null;
		}
	}
	function printShortcut(event: KeyboardEvent) {
		if (
			demo ||
			event.defaultPrevented ||
			!(event.ctrlKey || event.metaKey) ||
			event.altKey ||
			event.shiftKey ||
			event.key.toLowerCase() !== 'p'
		)
			return;
		// 印刷準備中の二重起動だけは抑止し、未表示・ダイアログ操作中はブラウザに任せる。
		if (!printRange && (!view || panel?.open)) return;
		event.preventDefault();
		if (!event.repeat && !printRange) void printPeriod();
	}
</script>

<svelte:window onkeydown={printShortcut} />

{#if !demo}
	<div class="tools">
		<button type="button" disabled={!view || !!printRange} onclick={printPeriod}>
			表示期間を印刷
		</button>
		<label>
			メモ
			<select bind:value={mode} disabled={!!printRange}>
				<option value="full">付箋</option><option value="compact">印のみ</option><option
					value="hidden"
				>
					非表示
				</option>
			</select>
		</label>
		{#if mode !== 'hidden'}
			{#if canWrite}
				<button
					type="button"
					disabled={!!printRange}
					aria-pressed={picking}
					onclick={() => (picking = !picking)}
				>
					{picking ? '時刻選択をやめる' : 'メモを追加'}
				</button>
			{/if}
			<button
				type="button"
				disabled={!showing.length || !!printRange}
				onclick={() => show(showing)}
			>
				メモ一覧（{showing.length}）
			</button>
			{#if picking}<span role="status">
					グラフ上の時刻を選択。グラフで Enter を押すと中央の時刻で入力できます。
				</span>{/if}
			{#if more}<span role="status">
					メモの一部だけを表示しています。時間窓を狭めてください。
				</span>{/if}
			{#if readError}
				<span role="status">メモを取得できませんでした。</span>
				<button type="button" onclick={() => reload++}>メモを再読み込み</button>
			{/if}
		{/if}
	</div>
{/if}

{@render chart(
	showing,
	printRange ? 'hidden' : mode,
	show,
	!printRange && picking && canWrite ? add : undefined
)}

{#if !demo}
	{#if printError && (failedHere || failedWhileFollowing)}
		<p role="alert" class:previous={!failedHere}>
			印刷対象（{date(printError.range.startMs)} 〜 {date(printError.range.endMs)}） {printError.message}
		</p>
	{/if}
	{#if printRange && !printNotes}
		<p role="status">印刷用のメモを取得中です。取得完了後に印刷してください。</p>
	{:else if !failedHere}
		<div class="paper">
			{#if footnotes && outputRange}
				<NoteFootnotes
					tagIds={tags.map((t) => t.tagId)}
					fromMs={outputRange.startMs}
					toExclusiveMs={outputRange.endMs}
					notes={footnotes}
				/>
			{:else}
				<p>メモは未取得です。「表示期間を印刷」でメモを含めて印刷してください。</p>
			{/if}
		</div>
	{/if}
{/if}

<dialog
	bind:this={panel}
	aria-label="トレンドのメモ"
	oncancel={(e) => {
		e.preventDefault();
		close();
	}}
>
	<div class="heading">
		<h3>
			{page === 'list'
				? 'メモ一覧'
				: page === 'add'
					? 'メモを追加'
					: page === 'edit'
						? 'メモを訂正'
						: page === 'void'
							? 'メモの取消'
							: 'メモと履歴'}
		</h3>
		<button type="button" disabled={saving} onclick={close}>閉じる</button>
	</div>
	{#if page === 'list'}
		{#each list as n (n.id)}
			<button class="row" type="button" onclick={() => inspect(n)}>
				<small>
					{period(n)} · {n.tagName} · {n.creator ? `作成者 ${n.creator}` : `最終操作者 ${n.author}`}
				</small>
				<span>{n.voided ? '【取消済み】' : ''}{n.text}</span>
			</button>
		{/each}
	{:else}
		{#if page === 'add'}
			<label>
				タグ<select bind:value={tagId} disabled={saving}>
					{#each tags as t (t.tagId)}<option value={t.tagId}>{t.name}</option>{/each}
				</select>
			</label>
			<label>
				開始時刻<input type="datetime-local" step="0.001" disabled={saving} bind:value={start} />
			</label>
			<label>
				終了時刻（任意）<input
					type="datetime-local"
					step="0.001"
					disabled={saving}
					bind:value={end}
				/>
			</label>
		{:else if selected}
			<p>{selected.tagName} · {period(selected)}</p>
		{/if}
		{#if page === 'read' && selected}
			{#if loading}<p role="status">履歴を読み込んでいます。</p>{/if}
			{#each [...revisions].reverse() as rev (rev.revision)}
				<article>
					<small>
						第 {rev.revision} 版 · {rev.author} · {date(rev.recordedAtMs)}
						{rev.voided ? '（取消済み）' : ''}
					</small>
					<p>{rev.text}</p>
				</article>
			{/each}
			{#if !loading && !problem && canWrite && selected.canEdit && !selected.voided}
				<button
					type="button"
					onclick={() => {
						text = selected?.text ?? '';
						page = 'edit';
					}}
				>
					訂正する
				</button>
				<button type="button" onclick={() => (page = 'void')}>取り消す</button>
			{/if}
		{:else if page === 'void'}
			<p>{selected?.text}</p>
			<p>履歴を残して、このメモを取り消しますか？</p>
			<button type="button" disabled={saving || !canWrite} onclick={save}>取消を確定</button>
		{:else}
			<label>
				メモ（1000 文字まで）<textarea rows="4" disabled={saving} bind:value={text}></textarea>
			</label>
			<small>閲覧公開・ログイン不要の画面にも表示され、訂正・取消後も履歴が残ります。</small>
			<div>
				<button type="button" disabled={saving || !canWrite || !text.trim()} onclick={save}>
					{saving ? '保存中…' : '保存'}
				</button>
			</div>
		{/if}
	{/if}
	{#if problem}<p role="alert">{problem}</p>{/if}
</dialog>

<style>
	@media screen {
		.paper {
			display: none;
		}
	}

	.tools,
	.heading {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		align-items: center;
	}
	.tools {
		font-size: 0.85rem;
	}
	.tools label {
		display: flex;
		align-items: center;
		gap: 0.35rem;
	}
	button,
	select,
	input,
	textarea {
		font: inherit;
		border: 1px solid var(--banto-border);
		background: var(--banto-surface);
		color: inherit;
		padding: 0.35rem 0.6rem;
		border-radius: var(--banto-radius);
	}
	button:not(:disabled),
	select {
		cursor: pointer;
	}
	button:disabled {
		opacity: 0.6;
	}
	button:not(:disabled):hover,
	button[aria-pressed='true'] {
		background: var(--banto-warning-tint);
		color: var(--banto-warning-tint-text);
	}
	dialog {
		color: inherit;
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		width: min(32rem, 90vw);
		max-height: 80vh;
		overflow: auto;
		overflow-wrap: anywhere;
	}
	dialog::backdrop {
		background: #0005;
	}
	dialog label,
	.row {
		display: grid;
		gap: 0.35rem;
		margin: 0.65rem 0;
		width: 100%;
		text-align: left;
	}
	input,
	select,
	textarea,
	.row {
		min-width: 0;
		box-sizing: border-box;
	}
	.heading {
		justify-content: space-between;
	}
	h3 {
		margin: 0;
	}
	article {
		border-block-start: 1px solid var(--banto-border);
		padding: 0.75rem 0;
	}
	article p {
		white-space: pre-wrap;
		margin: 0.3rem 0;
	}
	small {
		color: var(--banto-text-muted);
	}
	[role='alert'] {
		color: var(--banto-danger);
	}
	@media print {
		.tools,
		.previous,
		dialog {
			display: none;
		}
	}
</style>
