<script lang="ts">
	import { untrack } from 'svelte';
	import PageEditor from './PageEditor.svelte';
	import type { PlcConnection } from '#lib/banto/tagRegistryAdmin.js';
	import type { DbResource, DbDefinition, DbKind } from '#lib/banto/dbResourcesAdmin.js';
	import {
		roleNames,
		recipeError,
		newPage,
		pageError,
		recipeTypes,
		typesFor,
		newColumn,
		newDefinition,
		resendValue,
		forSave
	} from '#lib/banto/dbResourceForm.js';

	let {
		original,
		kind,
		connections,
		save,
		cancel
	}: {
		original: DbResource | null;
		kind: DbKind;
		connections: PlcConnection[];
		save: (name: string, definition: DbDefinition) => void;
		cancel: () => void;
	} = $props();

	let name = $state(untrack(() => original?.name ?? ''));
	let draft = $state<DbDefinition>(
		untrack(() =>
			original ? structuredClone($state.snapshot(original.draft)) : newDefinition(kind)
		)
	);
	const namePattern = '[a-z][a-z0-9_]{0,62}';
	const recipe = $derived(draft.mode === 'zeroOrOne');
	let page = $state(untrack(() => draft.page ?? newPage()));
	const prepared = $derived(forSave({ ...draft, page }));
	const problem = $derived(
		recipe
			? recipeError(prepared.columns)
			: draft.mode === 'page'
				? pageError(prepared.columns, page)
				: ''
	);
	const args = $derived(draft.columns.filter((c) => c.role === 'argument').length);
	const outputs = $derived(draft.columns.filter((c) => c.role === 'output').length);
	function submit(event: SubmitEvent) {
		event.preventDefault();
		if (problem) return;
		if (
			kind === 'command' &&
			draft.connectionId !== original?.draft.connectionId &&
			!confirm('この接続は下書き保存時に登録専用になります。保存しますか？')
		)
			return;
		save(name, prepared);
	}
</script>

<form onsubmit={submit}>
	<h3>{kind === 'dataset' ? '照会' : 'バッチ登録'}の{original ? '下書きを編集' : '新規作成'}</h3>
	<p>外部名は英小文字で始まる英小文字・数字・下線で63文字以内です。</p>
	{#if kind === 'command'}
		<p class="warning">
			下書きを保存すると、選んだ接続はバッチ登録専用になります。定義を削除しても専用のままです。解除には接続自体の削除が必要です。
		</p>
	{:else}
		<label>
			照会の用途<select bind:value={draft.mode}>
				<option value={undefined}>未指定（照会 API 非公開）</option>
				<option value="zeroOrOne">レシピ照会（0件または1件）</option>
				<option value="page">一覧照会（ページ単位）</option>
			</select>
		</label>
		{#if recipe}
			<p>
				レシピ番号の引数は整数または文字列で NULL
				不可です。番号に一致する行が2件以上ある場合は照会エラーになります。
			</p>
		{/if}
		<p>下書きを保存しても有効版の用途は変わりません。検証後に有効化すると切り替わります。</p>
	{/if}
	<div class="fields">
		<label>
			定義の外部名<input required pattern={namePattern} readonly={!!original} bind:value={name} />
		</label>
		<label>
			PostgreSQL 接続<select required bind:value={draft.connectionId}>
				<option value={0} disabled>選択してください</option>
				{#each connections as conn (conn.id)}
					<option value={conn.id}>
						{conn.name}{!conn.enabled ? '（無効）' : conn.simulation ? '（シミュレーション）' : ''}
					</option>
				{/each}
			</select>
		</label>
		<label>スキーマ<input required bind:value={draft.schema} /></label>
		<label>
			{kind === 'command' ? '表' : '表・ビュー'}<input required bind:value={draft.table} />
		</label>
		{#if kind === 'command'}
			<label>固定の記録名<input required bind:value={draft.recordName} /></label>
			<label>
				記録名とバッチ識別子の一意制約名<input required bind:value={draft.uniqueConstraint} />
			</label>
		{/if}
	</div>
	{#if kind === 'command'}
		<label>
			無人の送り直し<select
				aria-describedby="resend-help"
				value={draft.resend === 'automatic'}
				onchange={(e) =>
					(draft.resend = resendValue(e.currentTarget.value === 'true', original?.draft.resend))}
			>
				<option value={false}>認めない（既定）</option>
				<option value={true}>認める</option>
			</select>
		</label>
		<p id="resend-help">
			認めると、登録の結果が不明になっても受付を止めず、重複のときは保存済みの行と中身を比べます。対応する全列に
			SELECT
			権限が必要です。利用側が同じ内容を送り直す作りであることを確かめてから選んでください。設定を変えて有効化すると版が変わるので、先に利用側の未送信の控えを送り終えてください。認める定義と認めない定義を混ぜると、認めない定義の結果不明で
			Hub 全体の受付が止まります。
		</p>
	{/if}
	<label>
		<input type="checkbox" bind:checked={draft.allowInsecureLoopback} /> 開発用にループバック IP の平文接続を許可（通常は
		TLS verify-full）
	</label>
	<h4>列の対応</h4>
	{#each draft.columns as col, i (col)}
		{@const fixed = ['recordName', 'batchId', 'triggeredAt'].includes(col.role)}
		<div class="fields column">
			<strong>{roleNames[col.role]}</strong>
			<label>列の外部名<input required pattern={namePattern} bind:value={col.name} /></label>
			<label>DB 列名<input required bind:value={col.column} /></label>
			<label>
				型<select bind:value={col.dataType}>
					{#each typesFor(col.role) as type (type)}
						<option
							value={type}
							disabled={recipe && col.role === 'argument' && !recipeTypes.includes(type)}
						>
							{type}
						</option>
					{/each}
				</select>
			</label>
			{#if col.dataType === 'string'}
				<label>
					最大バイト数<input type="number" min="1" max="65536" required bind:value={col.maxBytes} />
				</label>
			{:else if col.dataType === 'decimal'}
				<label>
					精度<input type="number" min="1" max="1000" required bind:value={col.precision} />
				</label>
				<label>
					小数桁<input
						type="number"
						min="0"
						max={col.precision ?? 1000}
						required
						bind:value={col.scale}
					/>
				</label>
			{/if}
			{#if !fixed}
				<label>
					<input
						type="checkbox"
						disabled={recipe && col.role === 'argument' && !col.nullable}
						bind:checked={col.nullable}
					/> NULL 可
				</label>
				<button type="button" onclick={() => draft.columns.splice(i, 1)}>列を削除</button>
			{/if}
		</div>
	{/each}
	<div class="fields">
		{#if kind === 'dataset'}
			<button
				type="button"
				disabled={outputs >= 200}
				onclick={() => draft.columns.push(newColumn('output'))}
			>
				公開列を追加
			</button>
			<button
				type="button"
				disabled={args >= (recipe ? 1 : 256)}
				onclick={() => draft.columns.push(newColumn('argument'))}
			>
				引数を追加
			</button>
		{:else}
			<button type="button" onclick={() => draft.columns.push(newColumn('value'))}>
				計測値を追加
			</button>
		{/if}
	</div>
	{#if draft.mode === 'page'}
		<PageEditor bind:page columns={draft.columns} />
	{/if}
	<div class="fields">
		{#if problem}<span class="warning" role="alert">{problem}</span>{/if}
		<button class="primary" type="submit" disabled={!draft.connectionId || !!problem}>
			下書きを保存
		</button>
		<button type="button" onclick={cancel}>キャンセル</button>
	</div>
</form>

<style>
	.column {
		padding: 0.65rem 0;
		border-top: 1px solid var(--banto-border);
	}
	.column input:not([type='checkbox']) {
		width: 9em;
	}
	strong {
		align-self: center;
		min-width: 6.5em;
	}
</style>
