<script lang="ts">
	/**
	 * 帳票の 1 日の始まり（#1628、docs/chronogazer/report-day-boundary-design.md §3）。
	 * 読むのは全ロール、追加・時刻の変更・取り消しは管理者のログインだけに出す。
	 * 変えた人の列は、サーバーが `changedBy` を返したときだけ出す。
	 */
	import { onMount } from 'svelte';
	import { ConfirmDialog, DateInput, TimeInput } from '@banto/ui';
	import { isProviderError } from '@banto/admin-core';
	import { UnsavedChangesNotice } from '@banto/forms';
	import { isAdmin } from '#lib/permissions.js';
	import { sessionStore } from '#lib/session.svelte.js';
	import { guardUnsavedChanges, UNSAVED_DISCARD, UNSAVED_NOTICE } from '#lib/unsavedChanges.js';
	import { runWithLimit } from '#lib/banto/pollLimits.js';
	import { COLLECT_UI_TIMEOUT_MS } from '#lib/banto/collectAdmin.js';
	import { isRevisionConflict } from '#lib/banto/revisionConflict.js';
	import {
		addReportDayStart,
		defaultApplyFrom,
		describeDayLengthChanges,
		isRefusal,
		listReportDayStarts,
		removeReportDayStart,
		updateReportDayStart,
		type ReportDayStart,
		type ReportDayStartSettings
	} from '#lib/banto/reportDayStarts.js';
	import { errorMessage } from './shared';

	const canEdit = $derived(
		isAdmin(sessionStore.role) && !sessionStore.publicViewer && !sessionStore.authDisabled
	);

	let settings = $state.raw<ReportDayStartSettings | null>(null);
	let busy = $state(false);
	/** 画面の内容が古い（版の食い違い・行が無い・結果が分からない）。読み直すまで変えられない。 */
	let stale = $state(false);
	/** 結果の分からなかった変更を送ったときの版。版が変わるのを確かめるまで持つ。 */
	let unconfirmedRevision: number | null = null;
	/** 読み直しても版が変わっていない（遅れて確定することがある）。 */
	let unchanged = $state(false);
	let error = $state('');
	let notice = $state('');
	let applyFromError = $state('');
	let timeError = $state('');

	let addDate = $state<string | null>(null);
	let addDateText = $state('');
	let addTime = $state<string | null>(null);
	let addTimeText = $state('');
	let editing = $state.raw<ReportDayStart | null>(null);
	let editTime = $state<string | null>(null);
	let editTimeText = $state('');
	let removing = $state.raw<ReportDayStart | null>(null);

	const showChangedBy = $derived(
		settings?.starts.some((start) => start.changedBy !== undefined) ?? false
	);
	const addDirty = $derived(
		settings !== null && (addDateText !== defaultApplyFrom(settings) || addTimeText !== '')
	);
	const editDirty = $derived(editing !== null && editTimeText !== editing.time);
	const guard = guardUnsavedChanges({
		isDirty: () => canEdit && (addDirty || editDirty),
		isSaving: () => busy
	});

	/** 未保存の入力がある間は、ほかの行の操作でそれを捨てない。 */
	const rowsLocked = $derived(addDirty || editDirty);

	const addExists = $derived(
		settings?.starts.some((start) => start.applyFrom === addDateText.trim()) ?? false
	);
	const addChanges = $derived(
		settings && describeDayLengthChanges(settings.starts, addDateText, addTimeText)
	);
	const editChanges = $derived(
		settings &&
			editing &&
			describeDayLengthChanges(settings.starts, editing.applyFrom, editTimeText)
	);
	const removeMessage = $derived.by(() => {
		if (!settings || !removing) return '';
		const changes = describeDayLengthChanges(settings.starts, removing.applyFrom, null) ?? [];
		return [
			`${removing.applyFrom} からの ${removing.time} を取り消します。`,
			...(changes.length ? changes.map((line) => `${line}。`) : ['日の長さは変わりません。']),
			'時刻を直すときは、取り消さずに「変更」を使ってください。'
		].join('\n');
	});

	function clearErrors(): void {
		error = '';
		notice = '';
		applyFromError = '';
		timeError = '';
		unchanged = false;
	}

	/**
	 * 成功の知らせは、次の入力を始めたら消す（「未保存の変更があります」と並べず、入力を
	 * 戻しても出さない）。再読み込みのあとの案内（`unchanged`）は残す。
	 * 部品はカレンダー・一覧から選んだときも `onTextInput` を呼ぶ。
	 */
	function dismissNotice(): void {
		if (!unchanged) notice = '';
	}

	function resetAdd(): void {
		const date = settings ? defaultApplyFrom(settings) : '';
		addDate = date || null;
		addDateText = date;
		addTime = null;
		addTimeText = '';
	}

	function startEdit(start: ReportDayStart): void {
		clearErrors();
		editing = start;
		editTime = start.time;
		editTimeText = start.time;
	}

	function apply(value: ReportDayStartSettings): void {
		settings = value;
		stale = false;
		editing = null;
		resetAdd();
	}

	async function load(): Promise<void> {
		if (busy) return;
		busy = true;
		clearErrors();
		const result = await runWithLimit(() => listReportDayStarts(), COLLECT_UI_TIMEOUT_MS);
		busy = false;
		if (result.kind === 'ok') {
			apply(result.value);
			if (result.value.revision === unconfirmedRevision) {
				unchanged = true;
				notice = 'まだ変わっていません。少し待ってから、もう一度再読み込みして確かめてください。';
			} else {
				unconfirmedRevision = null;
			}
			return;
		}
		// 読めなかったのを「設定なし」に見せない。
		settings = null;
		editing = null;
		error =
			result.kind === 'failed'
				? `読み込めませんでした。${errorMessage(result.error)}`
				: '読み込めませんでした。';
	}

	async function change(run: () => Promise<ReportDayStartSettings>, done: string): Promise<void> {
		if (busy || stale || !settings) return;
		const sentRevision = settings.revision;
		unconfirmedRevision = null;
		busy = true;
		clearErrors();
		const result = await runWithLimit(run, COLLECT_UI_TIMEOUT_MS);
		busy = false;
		if (result.kind === 'ok') {
			apply(result.value);
			notice = done;
			return;
		}
		if (result.kind === 'failed' && isRefusal(result.error)) {
			showFailure(result.error);
			return;
		}
		// 時間切れ・通信断・応答の破損・5xx は、サーバーでは確定しているかもしれない。
		unconfirmedRevision = sentRevision;
		stale = true;
		error = '結果を確認できません。再読み込みして確かめてください。';
	}

	function showFailure(failure: unknown): void {
		if (
			isRevisionConflict(failure) ||
			(isProviderError(failure) && failure.body.kind === 'conflict')
		) {
			stale = true;
			error = errorMessage(failure);
			return;
		}
		if (isProviderError(failure)) {
			if (failure.body.kind === 'not_found') {
				stale = true;
				error = 'この行はもうありません。再読み込みしてください。';
				return;
			}
			if (failure.body.kind === 'validation') {
				const of = (field: string) =>
					failure.body.kind === 'validation'
						? failure.body.field_errors
								.filter((item) => item.field === field)
								.map((item) => item.message)
								.join(' / ')
						: '';
				applyFromError = of('applyFrom');
				timeError = of('time');
				if (applyFromError || timeError) return;
			}
		}
		error = errorMessage(failure);
	}

	function add(event: SubmitEvent): void {
		event.preventDefault();
		const current = settings;
		if (!current || addExists || !addDateText || !addTimeText) return;
		void change(
			() => addReportDayStart(addDateText.trim(), addTimeText.trim(), current.revision),
			'追加しました。'
		);
	}

	function save(event: SubmitEvent): void {
		event.preventDefault();
		const current = settings;
		const row = editing;
		if (!current || !row || !editTimeText) return;
		void change(
			() => updateReportDayStart(row.applyFrom, editTimeText.trim(), current.revision),
			'時刻を変更しました。'
		);
	}

	function remove(): void {
		const current = settings;
		const row = removing;
		removing = null;
		if (!current || !row) return;
		editing = null;
		void change(
			() => removeReportDayStart(row.applyFrom, current.revision),
			'取り消しました。'
		).then(() => {
			// 取り消しには入力欄が無いので、欄の誤りは下にまとめて出す。
			if (applyFromError) error = applyFromError;
			applyFromError = '';
		});
	}

	onMount(() => {
		void load();
	});
</script>

<section aria-label="帳票の 1 日の始まり">
	<h2>帳票の 1 日の始まり</h2>
	<p class="note">
		日報・月報・年報の 1 日をどの時刻で区切るかを決めます。完成した帳票は変わりません。
	</p>

	{#if settings}
		<p class="status">今日（{settings.today}）の 1 日の始まり: {settings.todayTime}</p>
		{#if settings.starts.length}
			<div class="table-scroll">
				<table>
					<thead>
						<tr>
							<th>適用開始日</th>
							<th>時刻</th>
							<th>変えた時刻</th>
							{#if showChangedBy}<th>変えた人</th>{/if}
							{#if canEdit}<th>操作</th>{/if}
						</tr>
					</thead>
					<tbody>
						{#each settings.starts as start (start.applyFrom)}
							<tr>
								<td>{start.applyFrom}</td>
								<td>{start.time}</td>
								<td>{new Date(start.changedAtMs).toLocaleString('ja-JP')}</td>
								{#if showChangedBy}<td>{start.changedBy ?? ''}</td>{/if}
								{#if canEdit}
									<td class="actions">
										<button
											type="button"
											aria-label={`${start.applyFrom} の時刻を変更`}
											disabled={busy || stale || rowsLocked}
											onclick={() => startEdit(start)}
										>
											変更
										</button>
										<button
											type="button"
											aria-label={`${start.applyFrom} を取り消し`}
											disabled={busy || stale || rowsLocked}
											onclick={() => {
												clearErrors();
												removing = start;
											}}
										>
											取り消し
										</button>
									</td>
								{/if}
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
			<p class="note">{settings.starts[0].applyFrom} より前の日は 00:00 です。</p>
			{#if canEdit && rowsLocked && !stale}
				<p class="note">入力中の変更を保存するか、取り消してから操作してください。</p>
			{/if}
		{:else}
			<p class="note">設定はありません。どの日も 00:00 です。</p>
		{/if}

		{#if canEdit && editing}
			<form onsubmit={save} aria-label="時刻の変更">
				<h3>{editing.applyFrom} からの時刻を変更</h3>
				<label class="field" for="day-start-edit-time">時刻</label>
				<TimeInput
					id="day-start-edit-time"
					bind:value={editTime}
					text={editTimeText}
					onTextInput={(text) => {
						editTimeText = text;
						dismissNotice();
					}}
					disabled={busy}
					invalid={!!timeError}
				/>
				{#if timeError}<p class="error" role="alert">{timeError}</p>{/if}
				{#if applyFromError}<p class="error" role="alert">{applyFromError}</p>{/if}
				{#if editDirty && editChanges}
					{#each editChanges as line (line)}<p class="note">{line}。</p>{:else}
						<p class="note">日の長さは変わりません。</p>
					{/each}
				{/if}
				<div class="save-row">
					<button type="submit" disabled={busy || stale || !editDirty || !editTimeText}>
						時刻を保存
					</button>
					<button
						type="button"
						disabled={busy}
						onclick={() => {
							clearErrors();
							editing = null;
						}}
					>
						やめる
					</button>
				</div>
			</form>
		{:else if canEdit}
			<form onsubmit={add} aria-label="追加">
				<h3>追加</h3>
				<label class="field" for="day-start-date">適用開始日</label>
				<DateInput
					id="day-start-date"
					bind:value={addDate}
					text={addDateText}
					onTextInput={(text) => {
						addDateText = text;
						dismissNotice();
					}}
					min={settings.earliestApplyFrom ?? undefined}
					disabled={busy}
					invalid={!!applyFromError}
				/>
				{#if applyFromError}<p class="error" role="alert">{applyFromError}</p>{/if}
				<label class="field" for="day-start-time">時刻</label>
				<TimeInput
					id="day-start-time"
					bind:value={addTime}
					text={addTimeText}
					onTextInput={(text) => {
						addTimeText = text;
						dismissNotice();
					}}
					disabled={busy}
					invalid={!!timeError}
				/>
				{#if timeError}<p class="error" role="alert">{timeError}</p>{/if}
				{#if addExists}
					<p class="note">
						この適用開始日の設定は既にあります。時刻を直すときは、一覧の「変更」を使ってください。
					</p>
				{:else if addChanges}
					{#each addChanges as line (line)}<p class="note">{line}。</p>{:else}
						<p class="note">日の長さは変わりません。</p>
					{/each}
				{/if}
				<div class="save-row">
					<button
						type="submit"
						disabled={busy || stale || addExists || !addDateText || !addTimeText}
					>
						追加する
					</button>
					{#if addDirty}
						<button
							type="button"
							disabled={busy}
							onclick={() => {
								clearErrors();
								resetAdd();
							}}
						>
							{UNSAVED_DISCARD}
						</button>
					{/if}
					<UnsavedChangesNotice pending={guard.pending} label={UNSAVED_NOTICE} />
				</div>
			</form>
		{/if}
	{:else if busy}
		<p class="note" role="status">読み込み中です。</p>
	{/if}

	{#if error}<p class="error" role="alert">{error}</p>{/if}
	{#if notice}<p class="note" role="status">{notice}</p>{/if}
	{#if stale || unchanged || (!settings && !busy)}
		<div class="save-row">
			<button type="button" disabled={busy} onclick={load}>再読み込み</button>
		</div>
	{/if}

	<ConfirmDialog
		open={removing !== null}
		title="取り消しの確認"
		message={removeMessage}
		confirmLabel="取り消す"
		cancelLabel="やめる"
		danger
		onconfirm={remove}
		oncancel={() => (removing = null)}
	/>
</section>

<style>
	h3 {
		margin: 1rem 0 0.5rem;
		font-size: 0.9rem;
	}

	form {
		display: flex;
		flex-direction: column;
		gap: 0.4rem;
		min-width: 0;
	}

	form h3,
	form p {
		margin-bottom: 0;
	}

	form p.note {
		margin-top: 0;
	}

	.table-scroll {
		overflow-x: auto;
		margin-top: 0.75rem;
	}

	table {
		width: 100%;
		border-collapse: collapse;
		font-size: 0.85rem;
	}

	th,
	td {
		padding: 0.35rem 0.5rem;
		border-bottom: 1px solid var(--banto-border);
		text-align: left;
		white-space: nowrap;
	}

	.actions {
		display: flex;
		gap: 0.4rem;
	}
</style>
