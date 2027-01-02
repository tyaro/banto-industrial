<script lang="ts">
	/**
	 * 「帳票」ページ（#1232 段 1b、docs/chronogazer/report-design.md §3・§9）: 帳票（日報・月報・
	 * 年報）の定義の一覧と編集。途中経過と、定義の削除後も参照できる完成版の一覧へ案内する。
	 *
	 * - 左 = 帳票の一覧（名前・種類・有効・項目の数）と、新規・写し・削除。
	 * - 右 = 編集。名前・種類・有効・表題・押印の欄の見出し（0〜6）・年度の始まりの月（年報だけ）、
	 *   ページの並びと、ページの中の項目（タグ・見出し・集計・単位・桁・末尾の印）。
	 * - 下書きは帳票単位で 1 つ。保存は全項目置換（`expectedRevision` 必須）。版の食い違い（409）は
	 *   入力を残したまま「最新の内容を読み込む」を出す（表示グループと同じ）。
	 * - 検証はサーバーの 1 か所。画面は集計の選択肢をタグの型・積算の設定で絞り（`reportsLogic.ts`）、
	 *   サーバーの誤りは `pages[0].items[2].unit` のようなパスで該当の欄の近くに出す。
	 * - viewer は閲覧のみ（ボタンを出さず、入力は無効）。
	 */
	import { onMount } from 'svelte';
	import { UnsavedChangesNotice } from '@banto/forms';
	import { keepToastsClear } from '@banto-industrial/toast-clearance';
	import { isProviderError } from '@banto/admin-core';
	import { guardUnsavedChanges, UNSAVED_DISCARD, UNSAVED_NOTICE } from '#lib/unsavedChanges.js';
	import { toastStore } from '#lib/toast.svelte.js';
	import { sessionStore } from '#lib/session.svelte.js';
	import { resolveAppPath } from '#lib/navigation.js';
	import { canWriteResources, isAdmin } from '#lib/permissions.js';
	import PrintPanel from '#lib/reports/PrintPanel.svelte';
	import { userSource } from '#lib/banto/identity.svelte.js';
	import { isDemoBuild } from '#lib/banto/environment.js';
	import { isRevisionConflict } from '#lib/banto/revisionConflict.js';
	import { listTags, type Tag } from '#lib/banto/tagRegistryAdmin.js';
	import { listTagIntegrations, type IntegrationKind } from '#lib/banto/tagIntegrationAdmin.js';
	import {
		createReport,
		deleteReport,
		duplicateReport,
		getReport,
		listReports,
		updateReport,
		type ReportAggregation,
		type ReportSummary
	} from '#lib/banto/reportsAdmin.js';
	import { errorText } from '../settings/modeSwitch';
	import {
		AGGREGATION_LABELS,
		KIND_OPTIONS,
		MAX_DECIMALS,
		MAX_NAME_CHARS,
		MAX_STAMP_LABELS,
		MAX_STAMP_LABEL_CHARS,
		MAX_UNIT_CHARS,
		addItemBlocker,
		availableAggregations,
		draftFromReport,
		draftProblems,
		draftToInput,
		emptyDraft,
		emptyMappedErrors,
		emptyPage,
		fiscalMonthForKind,
		isDraftDirty,
		reloadNeedsConfirm,
		itemErrorKey,
		kindLabel,
		viewLink,
		limitSummary,
		mapFieldErrors,
		moveItemToPage,
		moveWithin,
		newItemFor,
		withAggregation,
		type ItemDraft,
		type ReportDraft
	} from '#lib/reports/reportsLogic.js';

	const canWrite = $derived(canWriteResources(sessionStore.role));

	let reports = $state<ReportSummary[] | null>(null);
	let listError = $state<string | null>(null);
	let tags = $state<Tag[]>([]);
	let integrationKinds = $state<Record<number, IntegrationKind>>({});
	let tagsError = $state<string | null>(null);

	/** 選んだ帳票の ID、`'new'`（新規作成中）、`null`（未選択）。 */
	let selected = $state<number | 'new' | null>(null);
	let draft = $state<ReportDraft>(emptyDraft());
	let base = $state<ReportDraft>(emptyDraft());
	let editingRevision = $state(0);
	let loadingReport = $state(false);
	let saving = $state(false);
	let busyOther = $state(false);
	let errors = $state(emptyMappedErrors());
	let conflict = $state(false);
	let reloadingLatest = $state(false);

	const busy = $derived(saving || busyOther || loadingReport || reloadingLatest);
	const dirty = $derived(selected !== null && isDraftDirty(draft, base));
	const tagById = $derived(new Map(tags.map((t) => [t.id, t])));
	const limits = $derived(limitSummary(draft.pages));

	guardUnsavedChanges({ isDirty: () => dirty, isSaving: () => saving || busyOther });

	function errorMessage(err: unknown): string {
		if (isProviderError(err)) {
			return err.body.kind === 'validation'
				? err.body.field_errors.map((fe) => fe.message).join(' / ')
				: err.message;
		}
		return errorText(err);
	}

	async function reloadList(): Promise<void> {
		try {
			reports = await listReports();
			listError = null;
		} catch (err) {
			listError = errorMessage(err);
		}
	}

	async function reloadTags(): Promise<void> {
		try {
			const [tagRows, integrations] = await Promise.all([listTags(), listTagIntegrations()]);
			tags = tagRows;
			integrationKinds = Object.fromEntries(integrations.map((i) => [i.tagId, i.kind]));
			tagsError = null;
		} catch (err) {
			tagsError = errorMessage(err);
		}
	}

	onMount(() => {
		void reloadList();
		void reloadTags();
	});

	function confirmDiscard(): boolean {
		return !dirty || window.confirm(`${UNSAVED_NOTICE}。${UNSAVED_DISCARD}てよろしいですか？`);
	}

	function clearErrors(): void {
		errors = emptyMappedErrors();
		conflict = false;
	}

	async function openReport(id: number): Promise<void> {
		if (busy || selected === id || !confirmDiscard()) return;
		loadingReport = true;
		try {
			const report = await getReport(id);
			applyReport(report.id, draftFromReport(report), report.revision);
		} catch (err) {
			toastStore.push('error', errorMessage(err));
		} finally {
			loadingReport = false;
		}
	}

	function applyReport(id: number, next: ReportDraft, revision: number): void {
		selected = id;
		draft = next;
		base = structuredClone($state.snapshot(next));
		editingRevision = revision;
		clearErrors();
	}

	function startNew(): void {
		if (busy || !canWrite || !confirmDiscard()) return;
		const next = emptyDraft();
		selected = 'new';
		draft = next;
		base = structuredClone(next);
		editingRevision = 0;
		clearErrors();
	}

	function discardChanges(): void {
		draft = structuredClone($state.snapshot(base));
		clearErrors();
	}

	async function save(): Promise<void> {
		if (busy || !canWrite || selected === null) return;
		const problems = draftProblems(draft);
		if (problems.length > 0) {
			for (const problem of problems) toastStore.push('error', problem);
			return;
		}
		saving = true;
		clearErrors();
		const target = selected;
		try {
			const input = draftToInput(draft, target === 'new' ? undefined : editingRevision);
			const saved =
				target === 'new' ? await createReport(input) : await updateReport(target, input);
			toastStore.push(
				'success',
				target === 'new' ? `${saved.name} を作成しました` : `${saved.name} を更新しました`
			);
			applyReport(saved.id, draftFromReport(saved), saved.revision);
			await reloadList();
		} catch (err) {
			if (isProviderError(err) && err.body.kind === 'validation') {
				errors = mapFieldErrors(err.body.field_errors);
				conflict = isRevisionConflict(err);
				for (const message of errors.other) toastStore.push('error', message);
			} else {
				toastStore.push('error', errorMessage(err));
			}
		} finally {
			saving = false;
		}
	}

	/** 版の食い違いのあと、入力を捨てて最新の内容を読み込む。 */
	async function reloadLatest(): Promise<void> {
		if (typeof selected !== 'number' || busy) return;
		if (
			reloadNeedsConfirm(dirty) &&
			!window.confirm('保存していない変更を破棄して、最新の内容を読み込みますか？')
		) {
			return;
		}
		const id = selected;
		reloadingLatest = true;
		try {
			const report = await getReport(id);
			applyReport(report.id, draftFromReport(report), report.revision);
			await reloadList();
		} catch (err) {
			toastStore.push('error', errorMessage(err));
			await reloadList();
		} finally {
			reloadingLatest = false;
		}
	}

	async function duplicate(summary: ReportSummary): Promise<void> {
		if (busy || !canWrite) return;
		const name = window.prompt('写しの名前', `${summary.name} のコピー`)?.trim();
		if (!name) return;
		busyOther = true;
		try {
			const copy = await duplicateReport(summary.id, name);
			toastStore.push('success', `${copy.name} を作成しました`);
			await reloadList();
			if (confirmDiscard()) applyReport(copy.id, draftFromReport(copy), copy.revision);
		} catch (err) {
			toastStore.push('error', errorMessage(err));
		} finally {
			busyOther = false;
		}
	}

	async function remove(summary: ReportSummary): Promise<void> {
		if (busy || !canWrite) return;
		if (!window.confirm(`${summary.name} を削除しますか？`)) return;
		busyOther = true;
		try {
			await deleteReport(summary.id);
			toastStore.push('success', `${summary.name} を削除しました`);
			if (selected === summary.id) {
				selected = null;
				draft = emptyDraft();
				base = emptyDraft();
				clearErrors();
			}
			await reloadList();
		} catch (err) {
			toastStore.push('error', errorMessage(err));
		} finally {
			busyOther = false;
		}
	}

	// --- 下書きの編集 ---------------------------------------------------------

	function setKind(kind: ReportDraft['kind']): void {
		draft.kind = kind;
		draft.fiscalYearStartMonth = fiscalMonthForKind(kind, draft.fiscalYearStartMonth);
	}

	function addStamp(): void {
		if (draft.stampLabels.length < MAX_STAMP_LABELS) draft.stampLabels.push('');
	}

	function integrationOf(tagId: number | null): IntegrationKind | undefined {
		return tagId === null ? undefined : integrationKinds[tagId];
	}

	/** 項目の集計の選択肢。タグの型で絞るが、今の値は（誤りを見せるため）残す。 */
	function aggregationOptions(item: ItemDraft): ReportAggregation[] {
		const tag = item.tagId === null ? undefined : tagById.get(item.tagId);
		const options = tag ? availableAggregations(tag.dataType, integrationOf(item.tagId)) : [];
		return options.includes(item.aggregation) ? options : [item.aggregation, ...options];
	}

	function addItem(p: number, tagId: number): void {
		const tag = tagById.get(tagId);
		if (!tag || addItemBlocker(draft.pages, p) !== null) return;
		draft.pages[p].items.push(newItemFor(tag.id, tag.dataType, integrationOf(tag.id)));
	}

	function changeItemTag(p: number, i: number, tagId: number): void {
		const tag = tagById.get(tagId);
		if (!tag) return;
		const item = draft.pages[p].items[i];
		const options = availableAggregations(tag.dataType, integrationOf(tagId));
		const next = { ...$state.snapshot(item), tagId };
		draft.pages[p].items[i] = options.includes(next.aggregation)
			? next
			: withAggregation(next, options[0]);
	}

	function changeAggregation(p: number, i: number, aggregation: ReportAggregation): void {
		draft.pages[p].items[i] = withAggregation(
			$state.snapshot(draft.pages[p].items[i]),
			aggregation
		);
	}

	function addPage(): void {
		draft.pages.push(emptyPage());
	}

	function removePage(p: number): void {
		const page = draft.pages[p];
		if (
			page.items.length > 0 &&
			!window.confirm(`ページ ${p + 1} の項目 ${page.items.length} 個も消えます。よろしいですか？`)
		) {
			return;
		}
		draft.pages.splice(p, 1);
	}

	function movePage(p: number, delta: -1 | 1): void {
		draft.pages = moveWithin($state.snapshot(draft.pages), p, delta);
	}

	function moveItem(p: number, i: number, delta: -1 | 1): void {
		draft.pages[p].items = moveWithin($state.snapshot(draft.pages[p].items), i, delta);
	}

	function moveItemAcross(p: number, i: number, delta: -1 | 1): void {
		const next = moveItemToPage($state.snapshot(draft.pages), p, i, delta);
		if (next) draft.pages = next;
	}

	function tagLabel(tag: Tag): string {
		return `${tag.name}（${tag.dataType}${tag.unit ? `・${tag.unit}` : ''}）`;
	}
</script>

<div class="page">
	<h2>帳票</h2>
	<a href={resolveAppPath('/reports/finals')}>完成版と未完成の一覧</a>
	<p class="note">
		日報・月報・年報の定義（どのタグを、どの集計で、どの順に載せるか）を保存します。
		{canWrite ? '' : '閲覧のみです（編集には editor 以上の権限が必要です）。'}
	</p>

	{#if reports && isAdmin(sessionStore.role) && !sessionStore.publicViewer && !sessionStore.authDisabled}
		{#if userSource.mode === 'joined'}
			<p class="note">
				共通認証の参加版では、印刷補助に必要なローカルログインが使えないため、自動印刷を設定できません。
			</p>
		{:else if userSource.mode === 'error'}
			<p class="note">認証方式を確認できないため、自動印刷の設定を表示できません。</p>
		{:else if userSource.mode === 'local'}
			{#if isDemoBuild()}
				<p class="note">デモの印刷設定はこのタブ内だけで有効です。プリンターには送信しません。</p>
			{/if}
			{#key sessionStore.identity}
				<PrintPanel {reports} />
			{/key}
		{/if}
	{/if}

	<div class="frame">
		<section class="list-pane" aria-label="帳票の一覧" data-testid="report-list">
			{#if canWrite}
				<div class="list-toolbar">
					<button type="button" class="primary" onclick={startNew} disabled={busy}>
						帳票を追加
					</button>
				</div>
			{/if}
			{#if listError}
				<p class="load-error" role="alert">
					{listError}
					<button type="button" onclick={() => void reloadList()}>再読み込み</button>
				</p>
			{:else if reports === null}
				<p class="loading">読み込み中…</p>
			{:else if reports.length === 0}
				<p class="note">
					帳票がありません。{canWrite ? '「帳票を追加」で作成します。' : ''}
				</p>
			{:else}
				<ul class="report-list">
					{#each reports as summary (summary.id)}
						<li class:selected={selected === summary.id}>
							<button
								type="button"
								class="report-open"
								onclick={() => void openReport(summary.id)}
								disabled={busy}
								aria-current={selected === summary.id ? 'true' : undefined}
							>
								<span class="report-name">{summary.name}</span>
								<span class="report-meta">
									{kindLabel(summary.kind)}・{summary.enabled
										? '有効'
										: '無効'}・{summary.itemCount}
									項目
								</span>
							</button>
							<a
								class="report-daily-link"
								href={`${resolveAppPath(viewLink(summary.kind).path)}?id=${summary.id}`}
								aria-label={`${summary.name} の${viewLink(summary.kind).label}`}
							>
								{viewLink(summary.kind).label}
							</a>
							{#if canWrite}
								<button
									type="button"
									class="secondary"
									onclick={() => void duplicate(summary)}
									disabled={busy}
									aria-label={`${summary.name} の写しを作る`}
								>
									写し
								</button>
								<button
									type="button"
									class="danger"
									onclick={() => void remove(summary)}
									disabled={busy}
									aria-label={`${summary.name} を削除`}
								>
									削除
								</button>
							{/if}
						</li>
					{/each}
				</ul>
			{/if}
		</section>

		<section class="editor-pane" aria-label="帳票の編集" data-testid="report-editor">
			{#if selected === null}
				<p class="note">左の一覧から帳票を選んでください。</p>
			{:else if loadingReport}
				<p class="loading">読み込み中…</p>
			{:else}
				<div class="edit-bar" use:keepToastsClear>
					<h3>{selected === 'new' ? '新しい帳票' : draft.name || '帳票'}</h3>
					{#if canWrite}
						<button type="button" class="primary" onclick={() => void save()} disabled={busy}>
							{saving ? '保存中…' : '保存'}
						</button>
						<button type="button" onclick={discardChanges} disabled={busy || !dirty}>
							{UNSAVED_DISCARD}
						</button>
						<UnsavedChangesNotice pending={dirty} label={UNSAVED_NOTICE} />
					{/if}
				</div>

				{#if conflict}
					<p class="load-error" role="alert">
						{errors.report.expectedRevision?.join(' / ')}
						<button type="button" onclick={() => void reloadLatest()} disabled={busy}>
							変更を破棄して最新を読み込む
						</button>
					</p>
				{/if}
				{#if tagsError}
					<p class="load-error" role="alert">
						タグの一覧を読めませんでした: {tagsError}
						<button type="button" onclick={() => void reloadTags()}>再読み込み</button>
					</p>
				{/if}

				<fieldset class="editor" disabled={!canWrite || busy}>
					<label class="field">
						<span>名前</span>
						<input type="text" maxlength={MAX_NAME_CHARS} bind:value={draft.name} />
						{#each errors.report.name ?? [] as message, i (i)}
							<span class="field-error">{message}</span>
						{/each}
					</label>

					<label class="field">
						<span>種類</span>
						<select
							value={draft.kind}
							onchange={(e) => setKind(e.currentTarget.value as ReportDraft['kind'])}
						>
							{#each KIND_OPTIONS as option (option.value)}
								<option value={option.value}>{option.label}</option>
							{/each}
						</select>
						{#each errors.report.kind ?? [] as message, i (i)}
							<span class="field-error">{message}</span>
						{/each}
					</label>

					{#if draft.kind === 'yearly'}
						<label class="field">
							<span>年度の始まりの月</span>
							<select
								value={String(draft.fiscalYearStartMonth ?? 4)}
								onchange={(e) => (draft.fiscalYearStartMonth = Number(e.currentTarget.value))}
							>
								{#each Array.from({ length: 12 }, (_, k) => k + 1) as month (month)}
									<option value={String(month)}>{month} 月</option>
								{/each}
							</select>
							{#each errors.report.fiscalYearStartMonth ?? [] as message, i (i)}
								<span class="field-error">{message}</span>
							{/each}
						</label>
					{/if}

					<label class="check">
						<input type="checkbox" bind:checked={draft.enabled} />
						<span>有効</span>
					</label>

					<label class="field">
						<span>表題（任意。空なら名前を表題にします）</span>
						<input type="text" maxlength={MAX_NAME_CHARS} bind:value={draft.title} />
						{#each errors.report.title ?? [] as message, i (i)}
							<span class="field-error">{message}</span>
						{/each}
					</label>

					<div class="field">
						<span>押印の欄の見出し（{draft.stampLabels.length} / {MAX_STAMP_LABELS}）</span>
						{#each draft.stampLabels as _label, s (s)}
							<div class="row">
								<input
									type="text"
									maxlength={MAX_STAMP_LABEL_CHARS}
									aria-label={`押印の欄 ${s + 1} の見出し`}
									bind:value={draft.stampLabels[s]}
								/>
								{#if canWrite}
									<button
										type="button"
										class="danger"
										onclick={() => draft.stampLabels.splice(s, 1)}
										aria-label={`押印の欄 ${s + 1} を消す`}
									>
										消す
									</button>
								{/if}
							</div>
							{#each errors.stamp[s] ?? [] as message, i (i)}
								<span class="field-error">{message}</span>
							{/each}
						{/each}
						{#each errors.report.stampLabels ?? [] as message, i (i)}
							<span class="field-error">{message}</span>
						{/each}
						{#if canWrite}
							<div>
								<button
									type="button"
									onclick={addStamp}
									disabled={draft.stampLabels.length >= MAX_STAMP_LABELS}
								>
									押印の欄を追加
								</button>
							</div>
						{/if}
					</div>
				</fieldset>

				<h3 class="pages-title">
					ページと項目
					<span class="note" data-testid="report-limits">
						（項目 {limits.total} / {limits.maxTotal}）
					</span>
				</h3>
				{#each errors.report.pages ?? [] as message, i (i)}
					<p class="field-error">{message}</p>
				{/each}

				<fieldset class="editor" disabled={!canWrite || busy}>
					{#each draft.pages as page, p (p)}
						<div class="page-card" data-testid={`report-page-${p}`}>
							<div class="row page-head">
								<strong>ページ {p + 1}</strong>
								<span class="note" class:over={limits.overPages.includes(p)}>
									項目 {limits.perPage[p]} / {limits.maxPerPage}
								</span>
								{#if canWrite}
									<span class="spacer"></span>
									<button
										type="button"
										onclick={() => movePage(p, -1)}
										disabled={p === 0}
										aria-label={`ページ ${p + 1} を上へ`}
									>
										↑
									</button>
									<button
										type="button"
										onclick={() => movePage(p, 1)}
										disabled={p === draft.pages.length - 1}
										aria-label={`ページ ${p + 1} を下へ`}
									>
										↓
									</button>
									<button
										type="button"
										class="danger"
										onclick={() => removePage(p)}
										disabled={draft.pages.length <= 1}
										aria-label={`ページ ${p + 1} を消す`}
									>
										ページを消す
									</button>
								{/if}
							</div>
							<label class="field">
								<span>見出し（任意）</span>
								<input type="text" maxlength={MAX_NAME_CHARS} bind:value={page.heading} />
								{#each errors.page[p]?.heading ?? [] as message, i (i)}
									<span class="field-error">{message}</span>
								{/each}
							</label>
							{#each errors.page[p]?.items ?? [] as message, i (i)}
								<span class="field-error">{message}</span>
							{/each}

							{#each page.items as item, i (i)}
								{@const tag = item.tagId === null ? undefined : tagById.get(item.tagId)}
								<div class="item-card" data-testid={`report-item-${p}-${i}`}>
									<div class="item-grid">
										<label class="field">
											<span>タグ</span>
											<select
												value={item.tagId === null ? '' : String(item.tagId)}
												onchange={(e) => changeItemTag(p, i, Number(e.currentTarget.value))}
											>
												{#if item.tagId === null || !tag}
													<option value={item.tagId === null ? '' : String(item.tagId)}>
														{item.tagId === null
															? '（選んでください）'
															: `ID ${item.tagId}（不明）`}
													</option>
												{/if}
												{#each tags as t (t.id)}
													<option value={String(t.id)}>{tagLabel(t)}</option>
												{/each}
											</select>
											{#each errors.item[itemErrorKey(p, i, 'tagId')] ?? [] as message, k (k)}
												<span class="field-error">{message}</span>
											{/each}
										</label>

										<label class="field">
											<span>見出し（空はタグの名前）</span>
											<input type="text" maxlength={MAX_NAME_CHARS} bind:value={item.heading} />
											{#each errors.item[itemErrorKey(p, i, 'heading')] ?? [] as message, k (k)}
												<span class="field-error">{message}</span>
											{/each}
										</label>

										<label class="field">
											<span>集計</span>
											<select
												value={item.aggregation}
												onchange={(e) =>
													changeAggregation(p, i, e.currentTarget.value as ReportAggregation)}
											>
												{#each aggregationOptions(item) as agg (agg)}
													<option value={agg}>{AGGREGATION_LABELS[agg]}</option>
												{/each}
											</select>
											{#each errors.item[itemErrorKey(p, i, 'aggregation')] ?? [] as message, k (k)}
												<span class="field-error">{message}</span>
											{/each}
										</label>

										<label class="field">
											<span>
												単位{item.aggregation === 'average' ? '（空はタグの単位）' : '（必須）'}
											</span>
											<input type="text" maxlength={MAX_UNIT_CHARS} bind:value={item.unit} />
											{#each errors.item[itemErrorKey(p, i, 'unit')] ?? [] as message, k (k)}
												<span class="field-error">{message}</span>
											{/each}
										</label>

										{#if item.aggregation !== 'on_time'}
											<label class="field">
												<span>桁</span>
												<select
													value={item.decimals === null ? '' : String(item.decimals)}
													onchange={(e) =>
														(item.decimals =
															e.currentTarget.value === '' ? null : Number(e.currentTarget.value))}
												>
													<option value="">タグの桁</option>
													{#each Array.from({ length: MAX_DECIMALS + 1 }, (_, d) => d) as d (d)}
														<option value={String(d)}>{d}</option>
													{/each}
												</select>
												{#each errors.item[itemErrorKey(p, i, 'decimals')] ?? [] as message, k (k)}
													<span class="field-error">{message}</span>
												{/each}
											</label>
										{:else}
											<div class="field">
												<span>桁</span>
												<span class="note">hh:mm で出します</span>
												{#each errors.item[itemErrorKey(p, i, 'decimals')] ?? [] as message, k (k)}
													<span class="field-error">{message}</span>
												{/each}
											</div>
										{/if}
									</div>

									<div class="row tails">
										<span class="note">末尾の行:</span>
										<label class="check">
											<input type="checkbox" bind:checked={item.tailMax} /><span>最大</span>
										</label>
										<label class="check">
											<input type="checkbox" bind:checked={item.tailMin} /><span>最小</span>
										</label>
										<label class="check">
											<input type="checkbox" bind:checked={item.tailAvg} /><span>平均</span>
										</label>
										<label class="check">
											<input type="checkbox" bind:checked={item.tailSum} /><span>合計</span>
										</label>
										{#if canWrite}
											<span class="spacer"></span>
											<button
												type="button"
												onclick={() => moveItem(p, i, -1)}
												disabled={i === 0}
												aria-label={`項目 ${i + 1} を上へ`}
											>
												↑
											</button>
											<button
												type="button"
												onclick={() => moveItem(p, i, 1)}
												disabled={i === page.items.length - 1}
												aria-label={`項目 ${i + 1} を下へ`}
											>
												↓
											</button>
											<button
												type="button"
												onclick={() => moveItemAcross(p, i, -1)}
												disabled={p === 0}
												aria-label={`項目 ${i + 1} を前のページへ`}
											>
												前のページへ
											</button>
											<button
												type="button"
												onclick={() => moveItemAcross(p, i, 1)}
												disabled={p === draft.pages.length - 1}
												aria-label={`項目 ${i + 1} を次のページへ`}
											>
												次のページへ
											</button>
											<button
												type="button"
												class="danger"
												onclick={() => page.items.splice(i, 1)}
												aria-label={`項目 ${i + 1} を消す`}
											>
												消す
											</button>
										{/if}
									</div>
								</div>
							{/each}

							{#if canWrite}
								{@const blocker = addItemBlocker(draft.pages, p)}
								<label class="field">
									<span>項目を追加</span>
									<select
										value=""
										disabled={blocker !== null || tags.length === 0}
										onchange={(e) => {
											const id = Number(e.currentTarget.value);
											e.currentTarget.value = '';
											if (id) addItem(p, id);
										}}
									>
										<option value="">タグを選んで追加…</option>
										{#each tags as t (t.id)}
											<option value={String(t.id)}>{tagLabel(t)}</option>
										{/each}
									</select>
									{#if blocker}
										<span class="note">{blocker}</span>
									{/if}
								</label>
							{/if}
						</div>
					{/each}
					{#if canWrite}
						<div>
							<button type="button" onclick={addPage}>ページを追加</button>
						</div>
					{/if}
				</fieldset>
			{/if}
		</section>
	</div>
</div>

<style>
	.page {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	h2 {
		margin: 0;
		font-size: 1.1rem;
	}

	h3 {
		margin: 0;
		font-size: 0.95rem;
	}

	.frame {
		display: grid;
		grid-template-columns: minmax(16rem, 22rem) 1fr;
		gap: 1rem;
		align-items: start;
	}

	@media (max-width: 800px) {
		.frame {
			grid-template-columns: 1fr;
		}
	}

	.list-pane,
	.editor-pane {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		box-sizing: border-box;
		padding: 0.75rem;
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: calc(var(--banto-radius) * 2);
	}

	.edit-bar {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		flex-wrap: wrap;
	}

	.edit-bar h3 {
		margin-right: auto;
	}

	.note {
		margin: 0;
		color: var(--banto-text-muted);
		font-size: 0.8rem;
	}

	.note.over {
		color: var(--banto-danger);
	}

	.loading {
		color: var(--banto-text-muted);
	}

	.load-error {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		flex-wrap: wrap;
		margin: 0;
		color: var(--banto-danger);
		font-size: 0.8rem;
	}

	button {
		height: var(--banto-control-height);
		box-sizing: border-box;
		padding: 0 0.75rem;
		background: transparent;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
		color: inherit;
		cursor: pointer;
	}

	button:disabled {
		opacity: 0.5;
		cursor: not-allowed;
	}

	button.primary {
		background: var(--banto-primary-solid);
		border-color: var(--banto-primary-solid);
		color: var(--banto-on-solid);
		font-weight: 600;
	}

	button.danger {
		border-color: var(--banto-danger);
		color: var(--banto-danger);
	}

	.report-list {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-direction: column;
		gap: 0.35rem;
	}

	.report-list li {
		display: flex;
		align-items: center;
		gap: 0.35rem;
	}

	.report-open {
		flex: 1;
		min-width: 0;
		height: auto;
		min-height: var(--banto-control-height);
		padding: 0.25rem 0.75rem;
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		text-align: left;
	}

	.report-list li.selected .report-open {
		border-color: var(--banto-primary);
	}

	.report-name {
		max-width: 100%;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.report-daily-link {
		white-space: nowrap;
		font-size: 0.8rem;
	}

	.report-meta {
		color: var(--banto-text-muted);
		font-size: 0.75rem;
	}

	.editor {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		border: none;
		margin: 0;
		padding: 0;
	}

	.pages-title {
		display: flex;
		align-items: baseline;
		gap: 0.5rem;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		font-size: 0.85rem;
	}

	.field input[type='text'],
	.field select {
		height: var(--banto-control-height);
		box-sizing: border-box;
		padding: 0 0.5rem;
		background: var(--banto-bg);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
		color: inherit;
		max-width: 24rem;
	}

	.check {
		display: inline-flex;
		align-items: center;
		gap: 0.3rem;
		font-size: 0.85rem;
	}

	.field-error {
		margin: 0;
		color: var(--banto-danger);
		font-size: 0.8rem;
	}

	.row {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		flex-wrap: wrap;
	}

	.row input[type='text'] {
		height: var(--banto-control-height);
		box-sizing: border-box;
		padding: 0 0.5rem;
		background: var(--banto-bg);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
		color: inherit;
	}

	.spacer {
		flex: 1;
	}

	.page-card {
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
		padding: 0.75rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
	}

	.item-card {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 0.6rem;
		background: var(--banto-bg);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius-md);
	}

	.item-grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(12rem, 1fr));
		gap: 0.6rem;
	}

	.item-grid .field input[type='text'],
	.item-grid .field select {
		max-width: none;
		width: 100%;
	}
</style>
