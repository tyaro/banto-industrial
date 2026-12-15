<script lang="ts">
	/**
	 * 書き込み監査閲覧画面（T2-4、`admin` 限定、新規作成）。
	 * `apps/banto-hub/core/src/write_audit.rs`（`hub_write_audit` テーブル、
	 * log-before-write の記録先）を一覧する - `audit-log/+page.svelte` ほど
	 * 高度な仮想スクロール(BantoGrid)は使わず、`ts` 降順の最新
	 * `BLOCK_SIZE` 件をまとめて取得し「もっと読み込む」で追加取得する
	 * シンプルな実装にしている（書き込み監査は監査ログほど件数の伸びが
	 * 速くない想定 - 収集ではなく能動的な書き込み操作のみが対象）。
	 */
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { isProviderError } from '@banto/admin-core';
	import { toastStore } from '#lib/toast.svelte.js';
	import { formatSqliteUtc } from '#lib/banto/sqliteTime.js';
	import {
		listHeartbeats,
		listWriteAudit,
		type WriteAuditEntry
	} from '#lib/banto/writeAuditAdmin.js';
	import {
		elapsedText,
		heartbeatAuditLabel,
		targetLabel,
		timeText,
		writerText,
		type HeartbeatSection,
		currentElapsedSeconds,
		fetchedClock,
		reduceHeartbeatSection,
		staleNoteText
	} from '#lib/banto/heartbeat.js';
	import {
		channelLabel,
		operatorLabel,
		parseTagIdParam,
		writeAuditFilters
	} from '#lib/banto/tagWrite.js';
	import ActorUidFilter from '#lib/components/ActorUidFilter.svelte';

	function errorMessage(err: unknown): string {
		return isProviderError(err) ? err.message : String(err);
	}

	const actionLabels: Record<string, string> = {
		write: '書き込み',
		rate_limit_tripped: 'レート制限トリップ（過去の記録）'
	};

	const resultLabels: Record<string, string> = {
		ok: '成功',
		failed: '失敗',
		uncertain: '結果不明',
		suppressed_disabled: '抑制（受付off）',
		suppressed_rate_limited: '抑制（レート制限）',
		rejected: '拒否'
	};

	/** 拒否（#711）の理由のコード。`detail` の先頭に入る。 */
	const rejectionReasonLabels: Record<string, string> = {
		not_writable: '書込み不可のタグ',
		not_found: 'タグが存在しない',
		not_published: 'この経路では非公開のタグ',
		missing_write_scope: '書込みスコープがない',
		tag_disabled: 'タグが無効',
		// #1280: 管理画面の書き込みで、確認した後に書き込み先が変わった。
		write_target_changed: '確認の後で書き込み先が変わった',
		// 2026-12-16: 生存信号の上限（タグごとに 1 秒に 2 回）を超えた。API キーは止まらない。
		rate_limited: '生存信号の上限を超えた（キーは止まらない）'
	};

	/**
	 * 拒否の行の理由（例: 「書込み不可のタグ」）。detail が
	 * `not_writable（60 秒の窓で計 13 件）` の形のときは件数の注記も添える。
	 */
	function rejectionReason(row: WriteAuditEntry): string | null {
		if (row.result !== 'rejected' || !row.detail) return null;
		const match = /^([a-z_]+)(.*)$/s.exec(row.detail);
		if (!match) return row.detail;
		const label = rejectionReasonLabels[match[1]];
		return label ? `${label}${match[2]}` : row.detail;
	}

	function actionLabel(action: string, detail: string | null = null): string {
		return heartbeatAuditLabel(action, detail) ?? actionLabels[action] ?? action;
	}

	function resultLabel(result: string): string {
		return resultLabels[result] ?? result;
	}

	function isAlertResult(result: string): boolean {
		return result !== 'ok';
	}

	const BLOCK_SIZE = 100;

	let rows: WriteAuditEntry[] = $state([]);
	let totalCount = $state(0);
	let loading = $state(false);
	let loadedOffset = $state(0);
	/**
	 * 結果での絞り込み（#898）。空文字は「すべて」。`uncertain`（結果不明 =
	 * 送ったあとで結果が分からなくなった書込み）を `failed` と分けて見るため。
	 */
	let resultFilter = $state('');
	let actorUid = $state('');
	/**
	 * タグ ID での絞り込み（#1280 PR2: 書き込みの結果の「履歴を見る」が
	 * `?tagId=<id>` で開く）。URL から読み、「絞り込みを解除」で外せる。
	 */
	let tagIdFilter: number | null = $state(parseTagIdParam(page.url.searchParams.get('tagId')));

	/**
	 * 絞り込みを変えるたびに進める世代。`loadMore` は await の前に控え、戻った
	 * ときに世代が変わっていたら（= 前の絞り込みの応答）捨てる。
	 */
	let generation = 0;

	async function loadMore(): Promise<void> {
		const gen = generation;
		loading = true;
		try {
			const result = await listWriteAudit({
				pagination: { offset: loadedOffset, limit: BLOCK_SIZE },
				sort: [{ field: 'ts', direction: 'desc' }],
				filters: writeAuditFilters(resultFilter, tagIdFilter, actorUid)
			});
			if (gen !== generation) return;
			rows = [...rows, ...result.rows];
			totalCount = result.totalCount;
			loadedOffset += result.rows.length;
		} catch (err) {
			if (gen !== generation) return;
			toastStore.push('error', errorMessage(err));
		} finally {
			// 古い要求が、新しい要求の loading を落とさない。
			if (gen === generation) loading = false;
		}
	}

	/** 生存信号（#1502 段 2）の状態。`GET /api/heartbeats`（Hub の起動後の状態）。 */
	let heartbeatSection: HeartbeatSection = $state({ kind: 'loading' });
	let heartbeatsLoading = $state(false);
	/** 1 秒ごとに進める単調時計の現在値（経過の表示用。サーバーへは問い合わせない）。 */
	let nowMs = $state(performance.now());

	async function loadHeartbeats(): Promise<void> {
		heartbeatsLoading = true;
		try {
			const rows = await listHeartbeats();
			heartbeatSection = reduceHeartbeatSection(heartbeatSection, {
				type: 'ok',
				rows,
				fetchedAtMs: performance.now(),
				fetchedAtWall: Date.now()
			});
			nowMs = performance.now();
		} catch (err) {
			const message = errorMessage(err);
			heartbeatSection = reduceHeartbeatSection(heartbeatSection, { type: 'fail', message });
			toastStore.push('error', message);
		} finally {
			heartbeatsLoading = false;
		}
	}

	// 最初のページは mount で 1 回だけ。以後は絞り込みを変えるたびに先頭から読む。
	onMount(() => {
		void loadMore();
		void loadHeartbeats();
		const timer = setInterval(() => {
			nowMs = performance.now();
		}, 1000);
		return () => clearInterval(timer);
	});

	function clearTagIdFilter(): void {
		tagIdFilter = null;
		reloadFiltered();
	}

	function changeResultFilter(event: Event): void {
		resultFilter = (event.currentTarget as HTMLSelectElement).value;
		reloadFiltered();
	}

	function applyActorUid(uid: string): void {
		actorUid = uid;
		reloadFiltered();
	}

	function reloadFiltered(): void {
		generation += 1;
		rows = [];
		totalCount = 0;
		loadedOffset = 0;
		selected = null;
		void loadMore();
	}

	let selected: WriteAuditEntry | null = $state(null);

	function selectRow(row: WriteAuditEntry): void {
		selected = row;
	}

	const selectedDetail = $derived.by((): string | null => {
		if (!selected?.detail) return null;
		try {
			return JSON.stringify(JSON.parse(selected.detail), null, 2);
		} catch {
			return selected.detail;
		}
	});
</script>

<div class="page">
	<div class="page-header">
		<h2>書き込み監査</h2>
	</div>

	<section class="table-wrap heartbeats" data-testid="heartbeats">
		<div class="section-head">
			<h3>生存信号</h3>
			<button
				type="button"
				class="secondary small"
				onclick={loadHeartbeats}
				disabled={heartbeatsLoading}
			>
				{heartbeatsLoading ? '更新中…' : '更新'}
			</button>
		</div>
		<p class="note">
			Hub
			の起動後の状態です（再起動で消えます）。成功は節目（最初・回復・書き手や書込み先の変化）だけ下の監査に残ります。
		</p>
		{#if heartbeatSection.kind === 'loading'}
			<p class="loading">読み込み中…</p>
		{:else if heartbeatSection.kind === 'error'}
			<p class="note" role="alert" data-testid="heartbeats-error">
				生存信号の取得に失敗しました: {heartbeatSection.message}
				<button
					type="button"
					class="secondary small"
					onclick={loadHeartbeats}
					disabled={heartbeatsLoading}
				>
					再試行
				</button>
			</p>
		{:else}
			{@const loaded = heartbeatSection}
			<p class="note" data-testid="heartbeats-fetched">
				取得: {fetchedClock(loaded.fetchedAtWall)}
				{#if loaded.refreshError}
					<span class="stale-note" role="alert" data-testid="heartbeats-stale">
						{staleNoteText(loaded.fetchedAtWall)}: {loaded.refreshError}
					</span>
				{/if}
			</p>
			{#if loaded.rows.length === 0}
				<p class="note" data-testid="heartbeats-empty">
					生存信号のタグはありません。タグの編集で「書込みの種類」を生存信号にすると、ここに出ます。
				</p>
			{:else}
				<table>
					<thead>
						<tr>
							<th>タグ</th>
							<th>書込み先</th>
							<th>書き手</th>
							<th>最後の成功</th>
							<th>成功の回数</th>
							<th>最後の値</th>
							<th>最後の失敗</th>
							<th>連続した失敗</th>
						</tr>
					</thead>
					<tbody>
						{#each loaded.rows as hb (hb.tagId)}
							<tr class="static" class:alert-row={hb.consecutiveFailures > 0}>
								<td class="tag-name">{hb.externalName}</td>
								<td>{targetLabel(hb.target)}</td>
								<td>{writerText(hb.writer)}</td>
								<td>
									{timeText(hb.lastOkAt)}
									<small class="key-prefix">
										{elapsedText(
											currentElapsedSeconds(hb.secondsSinceLastOk, loaded.fetchedAtMs, nowMs)
										)}
									</small>
								</td>
								<td class="value">{hb.okCount.toLocaleString()}</td>
								<td class="value">{hb.lastValue ?? '—'}</td>
								<td>
									{#if hb.lastFailure}
										{timeText(hb.lastFailure.at)}
										<small class="key-prefix">{resultLabel(hb.lastFailure.result)}</small>
									{:else}
										—
									{/if}
								</td>
								<td class="value">{hb.consecutiveFailures}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			{/if}
		{/if}
	</section>

	<label class="filter">
		結果
		<select value={resultFilter} onchange={changeResultFilter}>
			<option value="">すべて</option>
			{#each Object.entries(resultLabels) as [value, label] (value)}
				<option {value}>{label}</option>
			{/each}
		</select>
	</label>

	<ActorUidFilter uid={actorUid} apply={applyActorUid} />

	{#if tagIdFilter !== null}
		<p class="note" data-testid="write-audit-tag-filter">
			タグ ID {tagIdFilter} の記録だけを表示しています。
			<button type="button" class="secondary small" onclick={clearTagIdFilter}>
				絞り込みを解除
			</button>
		</p>
	{/if}

	<p class="note">
		{totalCount.toLocaleString()}件の記録があります（{rows.length}件読み込み済み）。行をクリックすると下に詳細が表示されます。
	</p>

	<section class="table-wrap">
		{#if loading && rows.length === 0}
			<p class="loading">読み込み中…</p>
		{:else if rows.length === 0}
			<p class="note">書き込み監査の記録はありません。</p>
		{:else}
			<table>
				<thead>
					<tr>
						<th>時刻</th>
						<th>口</th>
						<th>操作者</th>
						<th>タグ</th>
						<th>要求値</th>
						<th>アクション</th>
						<th>結果</th>
					</tr>
				</thead>
				<tbody>
					{#each rows as row (row.id)}
						<tr class:alert-row={isAlertResult(row.result)} onclick={() => selectRow(row)}>
							<td>{formatSqliteUtc(row.ts)}</td>
							<td data-testid="write-audit-channel">{channelLabel(row.channel)}</td>
							<td data-testid="write-audit-operator">
								{operatorLabel(row)}{#if row.apiKeyPrefixSnapshot}
									<small class="key-prefix">
										{row.apiKeyPrefixSnapshot}
									</small>{/if}{#if row.operatorClaim}
									<small class="claim">申告: {row.operatorClaim}</small>{/if}
							</td>
							<td class="tag-name">{row.externalNameSnapshot}</td>
							<td class="value">{row.valueRequested ?? row.valueRequestedText ?? '-'}</td>
							<td>{actionLabel(row.action, row.detail)}</td>
							<td class:alert={isAlertResult(row.result)}>
								{resultLabel(row.result)}{#if rejectionReason(row)}
									<small class="key-prefix">{rejectionReason(row)}</small>{/if}
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
			{#if rows.length < totalCount}
				<button type="button" class="secondary" onclick={loadMore} disabled={loading}>
					{loading ? '読み込み中…' : 'もっと読み込む'}
				</button>
			{/if}
		{/if}
	</section>

	{#if selected}
		<section class="detail">
			<h3>詳細（ID: {selected.id}）</h3>
			<dl>
				<dt>時刻</dt>
				<dd>{formatSqliteUtc(selected.ts)}</dd>
				<dt>口</dt>
				<dd>{channelLabel(selected.channel)}</dd>
				<dt>操作者</dt>
				<dd>
					{operatorLabel(selected)}{#if selected.apiKeyPrefixSnapshot}
						<small class="key-prefix">
							{selected.apiKeyPrefixSnapshot}
						</small>{/if}{#if selected.apiKeyId !== null}（キー ID: {selected.apiKeyId}）{/if}
				</dd>
				<dt>利用者 UID</dt>
				<dd class="wrap" data-testid="audit-actor-uid">{selected.actorUid ?? '—'}</dd>
				<dt>操作者（申告）</dt>
				<dd class="wrap">
					{selected.operatorClaim ?? '—'}
					<small class="claim-note">
						呼出側の申告で、Hub は確かめていません。認証の根拠は API キーです。
					</small>
				</dd>
				<dt>相関 ID</dt>
				<dd class="wrap">{selected.correlationId ?? '—'}</dd>
				<dt>タグ</dt>
				<dd>
					{selected.externalNameSnapshot}{selected.tagId > 0
						? `（ID: ${selected.tagId}）`
						: '（タグなし）'}
				</dd>
				<dt>要求値</dt>
				<dd>{selected.valueRequested ?? selected.valueRequestedText ?? '-'}</dd>
				<dt>アクション</dt>
				<dd>{actionLabel(selected.action, selected.detail)}</dd>
				<dt>結果</dt>
				<dd class:alert={isAlertResult(selected.result)}>{resultLabel(selected.result)}</dd>
				{#if rejectionReason(selected)}
					<dt>理由</dt>
					<dd>{rejectionReason(selected)}</dd>
				{/if}
			</dl>
			{#if selectedDetail}
				<h4>詳細情報</h4>
				<pre>{selectedDetail}</pre>
			{/if}
		</section>
	{/if}
</div>

<style>
	.stale-note {
		color: var(--color-danger, #c0392b);
		margin-left: 0.75rem;
	}
	.key-prefix {
		color: var(--banto-text-muted, #6b7280);
		font-family: monospace;
		margin-left: 0.25rem;
	}

	.claim {
		display: block;
		color: var(--banto-text-muted, #6b7280);
		font-size: 0.75rem;
		overflow-wrap: anywhere;
		max-width: 16rem;
	}

	.claim-note {
		display: block;
		color: var(--banto-text-muted, #6b7280);
	}

	.wrap {
		overflow-wrap: anywhere;
	}

	.page {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.page-header h2 {
		margin: 0;
		font-size: 1.1rem;
	}

	.note {
		margin: 0;
		color: var(--banto-text-muted);
		font-size: 0.8rem;
	}

	.loading {
		color: var(--banto-text-muted);
	}

	.filter {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		font-size: 0.85rem;
	}

	.table-wrap {
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: calc(var(--banto-radius) * 2);
		padding: 1rem 1.25rem;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		max-height: 65vh;
		overflow-y: auto;
	}

	table {
		width: 100%;
		border-collapse: collapse;
		font-size: 0.85rem;
	}

	th {
		text-align: left;
		padding: 0.4rem 0.6rem;
		color: var(--banto-text-muted);
		font-weight: 600;
		border-bottom: 1px solid var(--banto-border);
		position: sticky;
		top: 0;
		background: var(--banto-surface);
	}

	td {
		padding: 0.4rem 0.6rem;
		border-bottom: 1px solid var(--banto-border);
	}

	tr {
		cursor: pointer;
	}

	tr.static {
		cursor: default;
	}

	.section-head {
		display: flex;
		align-items: center;
		gap: 0.75rem;
	}

	.section-head h3 {
		margin: 0;
		font-size: 0.95rem;
	}

	tr:hover td {
		background: color-mix(in srgb, var(--banto-primary) 6%, transparent);
	}

	tr.alert-row td {
		color: var(--banto-danger);
	}

	.tag-name {
		font-family: var(--banto-font-mono, monospace);
	}

	.value {
		font-variant-numeric: tabular-nums;
	}

	.detail {
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: calc(var(--banto-radius) * 2);
		padding: 1rem 1.25rem;
	}

	.detail h3 {
		margin: 0 0 0.75rem;
		font-size: 0.95rem;
	}

	.detail h4 {
		margin: 0.75rem 0 0.5rem;
		font-size: 0.85rem;
		color: var(--banto-text-muted);
	}

	dl {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 0.35rem 1rem;
		margin: 0;
		font-size: 0.85rem;
	}

	dt {
		color: var(--banto-text-muted);
	}

	dd {
		margin: 0;
	}

	dd.alert {
		color: var(--banto-danger);
		font-weight: 600;
	}

	pre {
		margin: 0;
		padding: 0.75rem;
		background: var(--banto-bg);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		font-size: 0.8rem;
		white-space: pre-wrap;
		word-break: break-word;
	}

	button {
		align-self: flex-start;
		padding: 0.5rem 1rem;
		border: none;
		border-radius: var(--banto-radius);
		background: var(--banto-primary);
		color: var(--banto-text-inverse);
		font-weight: 600;
		cursor: pointer;
	}

	button:disabled {
		opacity: 0.6;
		cursor: not-allowed;
	}

	button.small {
		padding: 0.15rem 0.5rem;
		font-size: 0.75rem;
	}

	button.secondary {
		background: transparent;
		border: 1px solid var(--banto-border);
		color: var(--banto-text);
		font-weight: 400;
	}
</style>
