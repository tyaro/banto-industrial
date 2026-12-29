<script lang="ts">
	/** キーの平文は発行直後の応答にだけ含まれる。画面以外には保存しない。
	 * 新規発行は公開範囲で判定し、旧方式のスコープは一覧で確認できる。
	 */
	import { issuanceScopes, keyPreset, legacyAccess } from '#lib/banto/apiKeyScopes.js';
	import { IS_DEMO_BUILD } from '#lib/navigation.js';
	import { onMount, tick } from 'svelte';
	import KeyUpgradeDialog from './KeyUpgradeDialog.svelte';

	import { page } from '$app/state';
	import { isProviderError } from '@banto/admin-core';
	import { ConfirmDialog } from '@banto/ui';
	import {
		keyConfirm,
		revokedNotice,
		revokeFailedNotice,
		type KeyOperation
	} from '#lib/banto/apiKeyRevoke.js';
	import type { CertificateNotice } from '#lib/banto/opcuaCertificatesAdmin.js';
	import { toastStore } from '#lib/toast.svelte.js';
	import { formatSqliteUtc } from '#lib/banto/sqliteTime.js';
	import {
		listApiKeys,
		getKeyPreview,
		type KeyPreview,
		createApiKey,
		revokeApiKey,
		deleteApiKey,
		clearTripApiKey,
		apiKeyWarnings,
		describeApiKeyScope,
		pushConnectionOptions,
		reconcileIngestSelection,
		type ApiKeySummary,
		type IssuedApiKey
	} from '#lib/banto/apiKeysAdmin.js';
	import { listPlcConnections, type PlcConnection } from '#lib/banto/tagRegistryAdmin.js';

	function errorMessage(err: unknown): string {
		return isProviderError(err) ? err.message : String(err);
	}

	function applyFieldErrors(err: unknown): Record<string, string> | null {
		if (isProviderError(err) && err.body.kind === 'validation') {
			const map: Record<string, string> = {};
			for (const fe of err.body.field_errors) map[fe.field] = fe.message;
			return map;
		}
		return null;
	}

	let keys: ApiKeySummary[] = $state([]);
	let loading = $state(false);
	let legacyCount = $derived(keys.filter((key) => key.mode === 'legacy').length);

	/** H10 ①: 一覧の警告バッジ（`apiKeyWarnings`）の判定基準時刻。ティッカー
	 *  は持たず、一覧を読み直すたび（`reload()`）に更新する - 「今まさに
	 *  1秒後に切り替わる」精度は不要な表示用途のため。 */
	let nowMs = $state(Date.now());

	/** R2a-2b: `ingest:#{id}` の名前の解決と、作成フォームの `push` 接続の
	 *  選択肢。`null` = 一覧を読めなかった（「削除済み」と取り違えない）。 */
	let connections: PlcConnection[] | null = $state(null);
	let pushConnections = $derived(pushConnectionOptions(connections ?? []));

	async function reload(): Promise<void> {
		loading = true;
		try {
			const [keysResult, connectionsResult] = await Promise.allSettled([
				listApiKeys(lifetime.signal),
				listPlcConnections()
			]);
			if (lifetime.signal.aborted) return;
			if (connectionsResult.status === 'fulfilled') {
				connections = connectionsResult.value;
			} else {
				connections = null;
				toastStore.push(
					'error',
					`接続の一覧を読めませんでした: ${errorMessage(connectionsResult.reason)}`
				);
			}
			// 一覧を読めなかった/接続が消えた・push でなくなった場合、見えない選択が
			// ingest スコープとして残らないよう選択を整える。
			ingestConnectionIds = reconcileIngestSelection(ingestConnectionIds, connections);
			if (keysResult.status === 'fulfilled') {
				keys = keysResult.value;
				nowMs = Date.now();
			} else {
				toastStore.push('error', errorMessage(keysResult.reason));
			}
		} finally {
			loading = false;
		}
	}

	function describeScopes(scopes: string[]): string {
		return scopes.map((scope) => describeApiKeyScope(scope, connections)).join(', ');
	}

	const lifetime = new AbortController();
	onMount(() => {
		void reload();
		return () => lifetime.abort();
	});
	let review = $state<{ source: ApiKeySummary; initial?: KeyPreview; notice?: string } | null>(
		null
	);
	let replacement = $state<KeyPreview | null>(null);
	let replacementNote = $state('');
	let nameInput: HTMLInputElement;
	function resetForm() {
		name = '';
		adminScope = false;
		oldPreset = false;
		ingestConnectionIds = [];
		expiresAtInput = '';
		createErrors = {};
		replacement = null;
		replacementNote = '';
	}
	function prepareReplacement(p: KeyPreview) {
		const preset = keyPreset(p.retainedScopes);
		const keep = replacement?.id === p.id;
		if (!keep) {
			resetForm();
			name = p.name + '-更新';
		}
		adminScope = preset.admin;
		ingestConnectionIds = reconcileIngestSelection(preset.ids, connections);
		const missing = preset.ids.filter((id) => !ingestConnectionIds.includes(id));
		replacementNote = !missing.length
			? ''
			: (connections ? '現在選択できないため' : '接続一覧を取得できないため') +
				'、次の取り込み先は引き継いでいません。' +
				missing.map((id) => '#' + id).join('、');
		replacement = p;
		review = null;
		void tick().then(() => {
			nameInput?.focus();
		});
	}
	function upgraded() {
		review = null;
		if (replacement) resetForm();
		toastStore.push('success', 'このキーを新方式に切り替えました');
		void reload();
	}
	// --- create ---
	let name = $state('');
	let adminScope = $state(false);
	/** R2a-2b: 取り込み（`ingest:#{id}`）で選んだ `push` 接続の id。 */
	let ingestConnectionIds: number[] = $state([]);
	/** H10 ①: `"YYYY-MM-DD"` または空文字（空 = 無期限）。 */
	let expiresAtInput = $state('');
	let createErrors: Record<string, string> = $state({});
	let creating = $state(false);

	// 保存済みの古いリンクも受ける。読み書きの指定は送信せず、変更を画面に示す。
	let oldPreset = $state(false);
	function applyPresetFromQuery() {
		const params = page.url.searchParams;
		name = params.get('presetName') ?? '';
		const preset = keyPreset((params.get('presetScopes') ?? '').split(',').map((s) => s.trim()));
		adminScope = preset.admin;
		ingestConnectionIds = preset.ids;
		oldPreset = preset.obsolete;
	}
	applyPresetFromQuery();

	/** `expiresAtInput` を「その日のローカル終わり」の epoch ミリ秒へ変換
	 *  する（このファイル冒頭の docblock「H10 ①」参照）。空/不正な日付なら
	 *  `null`（無期限）。 */
	function expiresAtMs(): number | null {
		const trimmed = expiresAtInput.trim();
		if (trimmed === '') return null;
		const ms = new Date(`${trimmed}T23:59:59`).getTime();
		return Number.isNaN(ms) ? null : ms;
	}

	/** issuedKey はこの画面を離れる/リロードすると失われる意図的な一時状態。 */
	let issuedKey: IssuedApiKey | null = $state(null);
	let copied = $state(false);

	async function handleCreate(): Promise<void> {
		if (busy || issuedKey || review) return;
		creating = true;
		createErrors = {};
		const payload = {
			name,
			scopes: issuanceScopes(adminScope, ingestConnectionIds),
			expiresAt: expiresAtMs()
		};
		try {
			if (replacement) {
				// 別のキーの発行には切替用の条件付き POST を使えない。直前に再確認し、変化があれば発行を止める。
				const fresh = await getKeyPreview(replacement.id, lifetime.signal);
				if (lifetime.signal.aborted) return;
				if (fresh.expectedToken !== replacement.expectedToken) {
					const source = keys.find((k) => k.id === fresh.id);
					if (source)
						review = {
							source,
							initial: fresh,
							notice:
								'発行の準備後に権限が変わりました。発行を止めたので、最新の内容を確認し直してください。'
						};
					return;
				}
			}
			issuedKey = await createApiKey(payload, lifetime.signal);
			if (lifetime.signal.aborted) return;
			copied = false;
			toastStore.push('success', '発行しました');
			resetForm();
			await reload();
		} catch (err) {
			if (lifetime.signal.aborted) return;
			if (
				replacement &&
				isProviderError(err) &&
				['conflict', 'not_found'].includes(err.body.kind)
			) {
				toastStore.push(
					'error',
					'元のキーの状態が変わりました。発行を止めました。一覧を確認してください。'
				);
				resetForm();
				await reload();
				return;
			}
			const fieldErrors = applyFieldErrors(err);
			if (fieldErrors) createErrors = fieldErrors;
			else toastStore.push('error', errorMessage(err));
		} finally {
			creating = false;
		}
	}

	async function copyIssuedKey(): Promise<void> {
		if (!issuedKey) return;
		try {
			await navigator.clipboard.writeText(issuedKey.key);
			copied = true;
			toastStore.push('success', 'コピーしました');
		} catch {
			toastStore.push('error', 'コピーに失敗しました。手動で選択してコピーしてください。');
		}
	}

	function dismissIssuedKey(): void {
		issuedKey = null;
		copied = false;
	}

	// --- 失効と削除の確認 ---
	let pending: KeyOperation | null = $state.raw(null);
	const confirm = $derived(pending ? keyConfirm(pending) : null);

	function confirmPending(): void {
		const operation = pending;
		pending = null;
		if (operation?.kind === 'revoke') void handleRevoke(operation.key);
		else if (operation) void handleDelete(operation.key);
	}

	// --- revoke ---
	let revokingId: number | null = $state(null);
	/** 失効の結果のうち、閉じるまで画面に残すもの（#1017）。 */
	let notice: CertificateNotice | null = $state.raw(null);
	let noticeElement: HTMLElement | undefined = $state();

	async function handleRevoke(key: KeyOperation['key']): Promise<void> {
		revokingId = key.id;
		notice = null;
		try {
			const revoked = await revokeApiKey(key.id);
			notice = revokedNotice(key.name, revoked.opcuaRestart);
			if (!notice) toastStore.push('success', '失効しました');
		} catch (err) {
			notice = revokeFailedNotice(key.name, errorMessage(err));
		}
		// 応答だけが失われて失効が済んでいることもあるので、失敗でも一覧を読み直す。
		await reload();
		revokingId = null;
		await tick();
		noticeElement?.focus();
	}

	// --- delete (#713: 失効済みのキーだけ。名前を使い直せるようにする) ---
	let deletingId: number | null = $state(null);

	async function handleDelete(key: KeyOperation['key']): Promise<void> {
		deletingId = key.id;
		try {
			await deleteApiKey(key.id);
			toastStore.push('success', '削除しました');
			await reload();
		} catch (err) {
			toastStore.push('error', errorMessage(err));
		} finally {
			deletingId = null;
		}
	}

	// --- clear-trip (T2-4、設計 §6-4: トリップ解除。2026-12-16 からレート制限では自動でトリップしない) ---
	let clearingTripId: number | null = $state(null);

	async function handleClearTrip(key: ApiKeySummary): Promise<void> {
		clearingTripId = key.id;
		try {
			await clearTripApiKey(key.id);
			toastStore.push('success', 'トリップを解除しました');
			await reload();
		} catch (err) {
			toastStore.push('error', errorMessage(err));
		} finally {
			clearingTripId = null;
		}
	}

	let busy = $derived(
		loading || creating || revokingId !== null || deletingId !== null || clearingTripId !== null
	);
	function formatLastUsed(ms: number | null): string {
		return ms === null ? '未使用' : new Date(ms).toLocaleString('ja-JP');
	}

	/** H10 ①: 有効期限の表示（日付のみ - 発行フォームが日単位でしか
	 *  受け付けないことに合わせる、`formatLastUsed` は日時まで出すが
	 *  こちらは意図的に日付のみ）。 */
	function formatExpiresAt(ms: number | null): string {
		return ms === null ? '無期限' : new Date(ms).toLocaleDateString('ja-JP');
	}
</script>

<div class="page">
	<h2>APIキー</h2>
	{#if IS_DEMO_BUILD}<p class="note">
			デモ用のキーです。実際の Hub では使えません。変更はこのタブ内だけに保存されます。
		</p>{/if}

	{#if issuedKey}
		<section class="issued">
			<h3>発行しました: {issuedKey.name}</h3>
			<p class="warning">
				この画面を閉じる、またはリロードすると、このキーは二度と表示されません。今すぐコピーして安全な場所に保管してください。
			</p>
			<div class="key-row">
				<code class="key-value">{issuedKey.key}</code>
				<button type="button" onclick={copyIssuedKey}>{copied ? 'コピー済み' : 'コピー'}</button>
			</div>
			<p class="note">
				プレフィックス: {issuedKey.prefix} ・ 追加権限: {describeScopes(issuedKey.scopes) || 'なし'}
			</p>
			<button type="button" class="secondary" onclick={dismissIssuedKey}>閉じる</button>
		</section>
	{/if}

	<section class="create">
		<h3>{replacement ? '別のキーを発行' : '新規発行'}</h3>
		{#if replacement}
			<p class="note">
				「{replacement.name}」の代わりに、別の名前で発行します。新しいキーを配布した後、古いキーが不要になったら失効させてください。{replacementNote}
			</p>
			<button type="button" class="secondary" disabled={busy} onclick={resetForm}>
				発行の準備を取り消す
			</button>
		{/if}
		<p class="impact">
			新しいキーは、各経路に公開されたグループのタグを読めます。<strong>
				Hub が書込みを受け付けているときは、書込み可のタグに書き込めます。
			</strong>追加権限がなくても同じです。公開範囲は各グループの「設定」で変更できます。
		</p>
		{#if oldPreset}<p class="note">
				リンクに含まれる旧方式の読取り・書込みの指定は適用できません。新方式の権限を確認してください。
			</p>{/if}
		{#if replacement?.expiresAt != null}
			<p class="impact">
				元のキーの有効期限は {new Date(replacement.expiresAt).toLocaleString('ja-JP')} です。期限は自動で引き継がれません。{#if !expiresAtInput}<strong>
						このまま発行すると無期限になります。
					</strong>{/if}
			</p>
		{/if}
		<div class="form-grid">
			<label class="field">
				名前
				<input
					type="text"
					bind:this={nameInput}
					disabled={busy}
					bind:value={name}
					placeholder="MES連携用"
				/>
				{#if createErrors.name}<span class="err">{createErrors.name}</span>{/if}
			</label>
			<label class="field checkbox">
				<input type="checkbox" disabled={busy} bind:checked={adminScope} />
				admin（構成の管理・DB Sink 用）
			</label>
			<fieldset class="field wide ingest">
				<legend>取り込み（任意、push 接続へ値を送る。接続を選ぶと id で縛ります）</legend>
				{#if connections === null}
					<span class="hint">接続の一覧を読めませんでした。再読み込みしてください。</span>
				{:else if pushConnections.length === 0}
					<span class="hint">push 接続がありません。接続の画面で作成してください。</span>
				{:else}
					{#each pushConnections as connection (connection.id)}
						<label class="checkbox">
							<input
								type="checkbox"
								value={connection.id}
								disabled={busy}
								bind:group={ingestConnectionIds}
							/>
							{connection.name}（#{connection.id}）
						</label>
					{/each}
				{/if}
				<span class="hint">
					選択した接続への送信を追加で許可します。接続を改名しても有効です。送り手のキーでも公開タグの読み書きができます。
				</span>
			</fieldset>
			{#if createErrors.scopes}<span class="err">{createErrors.scopes}</span>{/if}
			<label class="field">
				有効期限（任意）
				<input type="date" disabled={busy} bind:value={expiresAtInput} />
				{#if createErrors.expiresAt}<span class="err">{createErrors.expiresAt}</span>{/if}
				<span class="hint">未入力なら無期限（既定）。指定した日の終わりまで有効です。</span>
			</label>
		</div>
		<button type="button" onclick={handleCreate} disabled={busy || !!issuedKey || !!review}>
			発行
		</button>
		{#if issuedKey}<span class="hint">
				発行済みのキーをコピーしてから表示を閉じてください。
			</span>{/if}
	</section>

	{#if notice}
		<section
			class="notice"
			class:attention={notice.tone !== 'ok'}
			role={notice.tone === 'ok' ? 'status' : 'alert'}
			tabindex="-1"
			bind:this={noticeElement}
			data-testid="api-key-revoke-result"
		>
			{#each notice.lines as line, i (i)}<p>{line}</p>{/each}
			<button type="button" class="secondary" onclick={() => (notice = null)}>閉じる</button>
		</section>
	{/if}

	<section class="list">
		<h3>一覧</h3>
		{#if keys.length}
			<p class="note">
				旧方式 {legacyCount} 件（失効済みを含む）。旧方式はスコープと公開範囲の両方で判定します。従来の制限を保つ場合は、そのまま利用できます。
			</p>
		{/if}
		{#if loading && keys.length === 0}
			<p class="loading">読み込み中…</p>
		{:else if keys.length === 0}
			<p class="note">発行済みのAPIキーはありません。</p>
		{:else}
			<table class="key-table">
				<thead>
					<tr>
						<th>名前</th>
						<th>プレフィックス</th>
						<th>判定方式</th><th>スコープ</th>
						<th>作成日時</th>
						<th>最終使用</th>
						<th>有効期限</th>
						<th>状態</th>
						<th>トリップ</th>
						<th></th>
					</tr>
				</thead>
				<tbody>
					{#each keys as key (key.id)}
						<tr class:revoked={key.revokedAt !== null} class:tripped={key.trippedAt !== null}>
							<td>{key.name}</td>
							<td><code>{key.prefix}</code></td>
							<td>
								{#if key.mode === 'legacy'}旧方式（スコープで判定）<small>
										{legacyAccess(key.scopes)}
									</small>{:else if key.mode === 'published'}新方式（公開範囲で判定）{:else}方式不明{/if}
							</td>
							<td>{describeScopes(key.scopes) || '追加権限なし'}</td>
							<td>{formatSqliteUtc(key.createdAt)}</td>
							<td>
								{formatLastUsed(key.lastUsedAt)}
								{#if apiKeyWarnings(key, nowMs).longUnused}
									<span class="badge badge-long-unused">長期未使用</span>
								{/if}
							</td>
							<td>
								{formatExpiresAt(key.expiresAt)}
								{#if apiKeyWarnings(key, nowMs).expired}
									<span class="badge badge-expired">期限切れ</span>
								{:else if apiKeyWarnings(key, nowMs).expiringSoon}
									<span class="badge badge-expiring-soon">期限接近</span>
								{/if}
							</td>
							<td>
								{key.revokedAt === null
									? apiKeyWarnings(key, nowMs).expired
										? '期限切れ'
										: key.trippedAt
											? '一時停止'
											: '有効'
									: `失効済み（${formatSqliteUtc(key.revokedAt)}）`}
							</td>
							<td>
								{#if key.trippedAt === null}
									-
								{:else}
									<span class="trip-badge">トリップ中（{formatSqliteUtc(key.trippedAt)}）</span>
								{/if}
							</td>
							<td class="actions">
								{#if key.mode === 'legacy'}
									<button
										type="button"
										class="secondary"
										onclick={() => (review = { source: key })}
										disabled={busy || !!review || !!issuedKey || !!replacement}
									>
										権限を確認
									</button>
								{/if}
								{#if key.trippedAt !== null}
									<button
										type="button"
										class="secondary"
										onclick={() => handleClearTrip(key)}
										disabled={busy || !!review}
									>
										トリップ解除
									</button>
								{/if}
								{#if key.revokedAt === null}
									<button
										type="button"
										class="danger"
										onclick={() => (pending = { kind: 'revoke', key })}
										disabled={busy || !!review}
									>
										失効
									</button>
								{:else}
									<button
										type="button"
										class="danger"
										onclick={() => (pending = { kind: 'delete', key })}
										disabled={busy || !!review}
									>
										削除
									</button>
								{/if}
							</td>
						</tr>
					{/each}
				</tbody>
			</table>
		{/if}
	</section>
</div>

<ConfirmDialog
	open={confirm !== null}
	title={confirm?.title ?? ''}
	message={confirm?.message ?? ''}
	danger
	confirmLabel={confirm?.confirmLabel}
	cancelLabel="キャンセル"
	oncancel={() => (pending = null)}
	onconfirm={confirmPending}
/>

{#if review}
	<KeyUpgradeDialog
		{...review}
		onclose={() => (review = null)}
		onupgraded={upgraded}
		onreplace={prepareReplacement}
	/>
{/if}

<style>
	.page {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		max-width: 84rem;
		min-width: 0;
	}

	h2 {
		margin: 0;
		font-size: 1.1rem;
	}

	section {
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: calc(var(--banto-radius) * 2);
		padding: 1rem 1.25rem;
	}

	h3 {
		margin: 0 0 0.75rem;
		font-size: 0.95rem;
	}

	.list {
		overflow-x: auto;
	}

	.notice {
		font-size: 0.85rem;
		overflow-wrap: anywhere;
	}

	.notice.attention {
		border-color: var(--banto-danger);
	}

	.notice p {
		margin: 0 0 0.35rem;
	}
	.impact {
		font-size: 0.9rem;
		line-height: 1.6;
		border-left: 3px solid var(--banto-primary);
		padding: 0.5rem 0.8rem;
		background: color-mix(in srgb, var(--banto-primary) 6%, transparent);
	}
	td small {
		display: block;
		color: var(--banto-text-muted);
	}
	td {
		overflow-wrap: anywhere;
	}
	td:first-child,
	td:nth-child(3) {
		min-width: 7rem;
	}
	td:last-child {
		min-width: 7rem;
	}
	.issued {
		border-color: var(--banto-primary);
	}

	.warning {
		margin: 0 0 0.75rem;
		padding: 0.6rem 0.8rem;
		border-radius: var(--banto-radius);
		background: color-mix(in srgb, var(--banto-danger) 12%, transparent);
		color: var(--banto-danger);
		font-size: 0.85rem;
		font-weight: 600;
	}

	.key-row {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		margin-bottom: 0.5rem;
	}

	.key-value {
		flex: 1;
		padding: 0.5rem 0.7rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
		font-size: 0.85rem;
		word-break: break-all;
	}

	.note {
		margin: 0 0 0.5rem;
		color: var(--banto-text-muted);
		font-size: 0.8rem;
	}

	.loading {
		color: var(--banto-text-muted);
	}

	.form-grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
		gap: 0.75rem;
		margin-bottom: 0.75rem;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		font-size: 0.8rem;
		color: var(--banto-text-muted);
	}

	.field.wide {
		grid-column: 1 / -1;
	}

	.field.checkbox {
		flex-direction: row;
		align-items: center;
		gap: 0.4rem;
	}

	.field input {
		padding: 0.4rem 0.5rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
		color: var(--banto-text);
		font-family: inherit;
	}

	.field.checkbox input {
		width: auto;
	}

	fieldset.ingest {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
	}

	fieldset.ingest legend {
		padding: 0 0.3rem;
	}

	fieldset.ingest .checkbox {
		display: flex;
		align-items: center;
		gap: 0.4rem;
		color: var(--banto-text);
	}

	fieldset.ingest .checkbox input {
		width: auto;
	}

	.hint {
		font-size: 0.7rem;
		color: var(--banto-text-muted);
	}

	.err {
		color: var(--banto-danger);
		font-size: 0.75rem;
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
	}

	td {
		padding: 0.4rem 0.6rem;
		border-bottom: 1px solid var(--banto-border);
	}

	tr.revoked td {
		color: var(--banto-text-muted);
	}

	tr.tripped td {
		color: var(--banto-danger);
	}

	.trip-badge {
		font-weight: 600;
	}

	/* H10 ①: 期限接近/期限切れ/長期未使用の警告バッジ。色分けは既存の
	   `.warning`（危険 = --banto-danger の12%ミックス背景 + 前景色）と
	   同じ手法を踏襲し、新しい色リテラルは増やさない - 深刻度の高い順に
	   danger（期限切れ）> primary（期限接近、まだ切れていない予告）>
	   text-muted（長期未使用、注意喚起のみで即時性はない）。 */
	.badge {
		display: inline-block;
		margin-left: 0.4rem;
		padding: 0.05rem 0.45rem;
		border-radius: var(--banto-radius);
		font-size: 0.72rem;
		font-weight: 600;
		white-space: nowrap;
	}

	.badge-expired {
		color: var(--banto-danger);
		background: color-mix(in srgb, var(--banto-danger) 12%, transparent);
	}

	.badge-expiring-soon {
		color: var(--banto-primary);
		background: color-mix(in srgb, var(--banto-primary) 12%, transparent);
	}

	.badge-long-unused {
		color: var(--banto-text-muted);
		background: color-mix(in srgb, var(--banto-text-muted) 12%, transparent);
	}

	td.actions {
		display: flex;
		gap: 0.4rem;
	}

	button {
		padding: 0.5rem 1rem;
		border: none;
		border-radius: var(--banto-radius);
		background: var(--banto-primary);
		color: var(--banto-text-inverse);
		font-weight: 600;
		cursor: pointer;
	}

	button:hover:not(:disabled) {
		background: var(--banto-primary-hover);
	}

	button:disabled {
		opacity: 0.6;
		cursor: not-allowed;
	}

	button.secondary {
		background: transparent;
		border: 1px solid var(--banto-border);
		color: var(--banto-text);
		font-weight: 400;
	}

	button.danger {
		padding: 0.3rem 0.6rem;
		font-size: 0.8rem;
		background: transparent;
		border: 1px solid var(--banto-danger);
		color: var(--banto-danger);
	}

	button.danger:hover {
		background: color-mix(in srgb, var(--banto-danger) 10%, transparent);
	}
</style>
