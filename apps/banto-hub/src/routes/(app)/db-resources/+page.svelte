<script lang="ts">
	import { onMount } from 'svelte';
	import { sessionStore } from '#lib/session.svelte.js';
	import { isAdmin } from '#lib/permissions.js';
	import { IS_DEMO_BUILD } from '#lib/navigation.js';
	import { listPlcConnections, type PlcConnection } from '#lib/banto/tagRegistryAdmin.js';
	import {
		listDbResources,
		listDbKeys,
		saveDbResource,
		changeDbResource,
		deleteDbResource,
		issueDbKey,
		revokeDbKey,
		type DbResource,
		type DbKind,
		type DbDefinition,
		type DbKey
	} from '#lib/banto/dbResourcesAdmin.js';
	import {
		grantsFor,
		purpose,
		operationNames,
		operationsFor,
		selection
	} from '#lib/banto/dbResourceForm.js';
	import DefinitionEditor from './DefinitionEditor.svelte';
	import CommandControl from './CommandControl.svelte';

	const admin = $derived(!IS_DEMO_BUILD && isAdmin(sessionStore.role));
	let rows = $state<DbResource[]>([]);
	let keys = $state<DbKey[]>([]);
	let connections = $state<PlcConnection[]>([]);
	let editor = $state<{ kind: DbKind; original: DbResource | null } | null>(null);
	let busy = $state(false);
	let loaded = $state(false);
	let error = $state('');
	let keyName = $state('');
	let expires = $state('');
	let selected = $state<string[]>([]);
	const grants = $derived(grantsFor(rows, selected));
	let secret = $state('');
	let copied = $state('');
	let now = $state(Date.now());
	let disposed = false;

	function clearSecret() {
		secret = '';
		copied = '';
	}
	async function run(work: () => Promise<void>) {
		if (busy || !admin) return;
		busy = true;
		error = '';
		try {
			await work();
		} catch (e) {
			error = e instanceof Error ? e.message : 'DB連携の操作に失敗しました';
		} finally {
			busy = false;
		}
	}
	async function reload() {
		const [resources, allKeys, allConnections] = await Promise.all([
			listDbResources(),
			listDbKeys(),
			listPlcConnections()
		]);
		rows = resources;
		keys = allKeys;
		connections = allConnections.filter((c) => c.protocol === 'postgres');
		selected = [];
		loaded = true;
	}
	onMount(() => {
		void run(reload);
		const timer = setInterval(() => {
			now = Date.now();
		}, 30000);
		return () => {
			disposed = true;
			clearSecret();
			clearInterval(timer);
		};
	});
	function save(name: string, definition: DbDefinition) {
		const target = editor;
		if (!target) return;
		void run(async () => {
			const row = await saveDbResource(target.original, name, target.kind, definition);
			rows = [...rows.filter((r) => r.id !== row.id), row].sort((a, b) => a.id - b.id);
			editor = null;
		});
	}
	function change(row: DbResource, action: 'validate' | 'activate' | 'disable' | 'delete') {
		if (
			action === 'activate' &&
			!confirm(
				row.name +
					' の下書き v' +
					row.draftVersion +
					' を有効化しますか？ 以前の版の許可は引き継がれません。'
			)
		)
			return;
		if (
			action === 'disable' &&
			!confirm(row.name + ' を無効化しますか？ 再度有効化しても現在の許可は使えません。')
		)
			return;
		if (action === 'delete' && !confirm(row.name + ' の定義を削除しますか？')) return;
		void run(async () => {
			if (action === 'delete') {
				await deleteDbResource(row);
				rows = rows.filter((r) => r.id !== row.id);
				return;
			}
			try {
				const changed = await changeDbResource(row, action);
				rows = rows.map((r) => (r.id === row.id ? changed : r));
			} catch (e) {
				// 検証失敗でも世代が進み、以前の検証結果は無効になる。
				if (action === 'validate') await reload();
				throw e;
			}
		});
	}
	function issue(event: SubmitEvent) {
		event.preventDefault();
		void run(async () => {
			const result = await issueDbKey({
				name: keyName,
				expiresAt: new Date(expires).toISOString(),
				grants
			});
			if (disposed) return;
			secret = result.secret;
			keys.push(result.key);
			keyName = '';
			expires = '';
			selected = [];
		});
	}
	function revoke(key: DbKey) {
		if (!confirm(key.name + ' を失効しますか？ この操作は取り消せません。')) return;
		void run(async () => {
			await revokeDbKey(key.id);
			key.revoked = true;
			clearSecret();
		});
	}
	async function copySecret() {
		try {
			await navigator.clipboard.writeText(secret);
			copied = 'コピーしました';
		} catch {
			copied = '文字列を選択して手動でコピーしてください。';
		}
	}
</script>

<svelte:window onpagehide={clearSecret} />
<div class="db">
	<h2>DB連携</h2>
	{#if !admin}
		<p>管理者のみ利用できます。</p>
	{:else}
		<p>
			PostgreSQL
			の表・ビューを定義し、検証してから有効化します。外部アプリは専用キーで一覧照会・レシピ照会・バッチ登録を実行できます。用途が未指定の照会は非公開です。
		</p>
		<section><CommandControl resources={loaded ? rows : null} /></section>
		{#if error}<p role="alert">{error}</p>{/if}
		<fieldset disabled={busy}>
			<div class="fields">
				<button disabled={!!editor} onclick={() => void run(reload)}>再読み込み</button>
				{#if busy}<span role="status">処理中…</span>{/if}
			</div>
			{#if loaded}
				<section>
					<h3>定義一覧</h3>
					{#if !connections.length}
						<p>タグ画面で PostgreSQL 接続を作成して適用してください。</p>
					{:else if !editor}
						<div class="fields">
							<button onclick={() => (editor = { kind: 'dataset', original: null })}>
								照会を追加
							</button>
							<button onclick={() => (editor = { kind: 'command', original: null })}>
								バッチ登録を追加
							</button>
						</div>
					{/if}
					{#if editor}
						<DefinitionEditor
							original={editor.original}
							kind={editor.kind}
							{connections}
							{save}
							cancel={() => {
								editor = null;
								error = '';
							}}
						/>
					{:else if rows.length}
						<div class="scroll">
							<table>
								<thead>
									<tr>
										<th>外部名 / 種別</th><th>下書き / 対象</th><th>有効版 / 契約</th><th>操作</th>
									</tr>
								</thead>
								<tbody>
									{#each rows as row (row.id)}
										<tr>
											<td>
												<strong>{row.name}</strong> #{row.id}<br />{row.kind === 'dataset'
													? '照会'
													: 'バッチ登録'}
											</td>
											<td>
												{purpose(row.kind, row.draft.mode)}<br />v{row.draftVersion} ・ {row.validated
													? '検証済み'
													: '未検証'}<br />{connections.find((c) => c.id === row.draft.connectionId)
													?.name ?? '#' + row.draft.connectionId} / {row.draft.schema}.{row.draft
													.table}
												{#if row.draft.resend === 'automatic'}
													<br />下書き ・ 無人の送り直しを認める
												{/if}
											</td>
											<td>
												{#if row.activeVersion !== null}{purpose(row.kind, row.activeMode)}<br
													/>v{row.activeVersion}<br /><code>
														{row.contractVersion}
													</code>
													{#if row.kind === 'command'}
														<!-- 一覧の応答が持つ設定は下書きの分だけ。版が違えば有効版の設定は言わない。 -->
														{#if row.activeVersion !== row.draftVersion}
															<br />無人の送り直し ・ 下書きと版が違うため、ここでは確認できません
														{:else if row.draft.resend === 'automatic'}
															<br />無人の送り直しを認める
														{/if}
													{/if}
												{:else}無効{/if}
											</td>
											<td>
												<div class="fields">
													<button onclick={() => (editor = { kind: row.kind, original: row })}>
														編集
													</button>
													<button onclick={() => change(row, 'validate')}>検証</button>
													<button
														disabled={!row.validated || row.draftVersion === row.activeVersion}
														onclick={() => change(row, 'activate')}
													>
														有効化
													</button>
													{#if row.activeVersion !== null}
														<button onclick={() => change(row, 'disable')}>無効化</button>
													{:else}
														<button class="danger" onclick={() => change(row, 'delete')}>
															削除
														</button>
													{/if}
												</div>
											</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					{:else}
						<p>登録された定義はありません。</p>
					{/if}
				</section>

				<section>
					<h3>DB操作専用キー</h3>
					{#if secret}
						<p>このキーは一度だけ表示されます。閉じる前に安全な場所に保存してください。</p>
						<code class="secret">{secret}</code>
						<div class="fields">
							<button onclick={copySecret}>コピー</button><button onclick={clearSecret}>
								閉じる
							</button><span role="status">{copied}</span>
						</div>
					{:else if rows.some((r) => r.activeVersion !== null)}
						<form onsubmit={issue}>
							<p>許可する操作を選択してください。許可は選んだ有効版に限ります。</p>
							{#each rows as row (row.id)}
								{#if row.activeVersion !== null}
									<div class="fields">
										<strong>
											{row.name} v{row.activeVersion} ・ {purpose(row.kind, row.activeMode)}
										</strong>
										{#each operationsFor(row.kind) as op (op)}
											<label>
												<input
													type="checkbox"
													value={selection(row, op)}
													bind:group={selected}
												/>{operationNames[op]}
											</label>
										{/each}
									</div>
								{/if}
							{/each}
							<div class="fields">
								<label>用途名<input required bind:value={keyName} /></label>
								<label>
									有効期限（この端末の時刻）<input
										type="datetime-local"
										required
										bind:value={expires}
									/>
								</label>
								<button
									class="primary"
									type="submit"
									disabled={!grants.length || !keyName.trim() || !expires}
								>
									専用キーを発行
								</button>
							</div>
						</form>
					{:else}
						<p>定義を有効化すると専用キーを発行できます。</p>
					{/if}
					{#if keys.length}
						<div class="scroll">
							<table>
								<thead>
									<tr><th>用途名</th><th>定義 / 契約 / 操作</th><th>有効期限</th><th>状態</th></tr>
								</thead>
								<tbody>
									{#each keys as key (key.id)}
										<tr>
											<td>{key.name} #{key.id}</td>
											<td>
												{#each key.grants as grant (grant.resourceId)}
													{@const row = rows.find((r) => r.id === grant.resourceId)}
													<div>
														{row?.name ?? '#' + grant.resourceId}
														<code>{grant.contractVersion}</code>
														・ {grant.operations.map((op) => operationNames[op]).join('、')}
														{#if row?.contractVersion !== grant.contractVersion}（対象版は無効）{/if}
													</div>
												{/each}
											</td>
											<td>{new Date(key.expiresAt).toLocaleString('ja-JP')}</td>
											<td>
												{#if key.revoked}失効済み{:else}
													{Date.parse(key.expiresAt) <= now ? '期限切れ' : '未失効'}
													<button class="danger" onclick={() => revoke(key)}>失効</button>
												{/if}
											</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					{/if}
				</section>
			{/if}
		</fieldset>
	{/if}
</div>

<style>
	.db {
		font-size: 0.875rem;
		overflow-wrap: anywhere;
	}
	h2 {
		font-size: 1.1rem;
		margin: 0;
	}
	.db :global(h3) {
		font-size: 1rem;
		margin: 0 0 0.75rem;
	}
	p {
		color: var(--banto-text-muted);
	}
	fieldset {
		min-width: 0;
		border: 0;
		padding: 0;
		margin: 0;
	}
	section {
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: calc(var(--banto-radius) * 2);
		padding: 1rem;
		margin: 0.8rem 0;
	}
	.scroll {
		overflow: auto;
	}
	table {
		width: 100%;
		border-collapse: collapse;
		min-width: 42rem;
	}
	th,
	td {
		padding: 0.65rem;
		text-align: left;
		border-bottom: 1px solid var(--banto-border);
	}
	.db :global(.fields) {
		display: flex;
		flex-wrap: wrap;
		align-items: end;
		gap: 0.65rem;
		margin: 0.6rem 0;
	}
	.db :global(label) {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.3rem;
	}
	.db :global(input:not([type='checkbox'])),
	.db :global(select),
	.db :global(button) {
		font: inherit;
		background: var(--banto-bg);
		color: var(--banto-text);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		padding: 0.4rem 0.6rem;
		max-width: 100%;
		box-sizing: border-box;
	}
	.db :global(button) {
		cursor: pointer;
	}
	.db :global(button.primary) {
		background: var(--banto-primary);
		color: var(--banto-text-inverse);
	}
	.db :global(button:hover:not(:disabled)) {
		border-color: var(--banto-primary);
	}
	.db :global(button:disabled) {
		opacity: 0.55;
		cursor: not-allowed;
	}
	.db :global(.warning),
	.db button.danger,
	p[role='alert'] {
		color: var(--banto-danger);
	}
	p[role='alert'] {
		position: sticky;
		top: 0;
		background: var(--banto-surface);
		padding: 0.7rem;
		border: 1px solid currentColor;
		z-index: 1;
	}
	.secret {
		display: block;
		padding: 0.75rem;
		background: var(--banto-bg);
		user-select: all;
	}
</style>
