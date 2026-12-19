<script lang="ts">
	import { untrack } from 'svelte';
	import type { PlcConnection } from '#lib/banto/tagRegistryAdmin.js';
	import type { DbResource, DbDefinition, DbKind } from '#lib/banto/dbResourcesAdmin.js';
	import {
		roleNames,
		typesFor,
		newColumn,
		newDefinition,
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
	function submit(event: SubmitEvent) {
		event.preventDefault();
		if (
			kind === 'command' &&
			draft.connectionId !== original?.draft.connectionId &&
			!confirm('この接続は下書き保存時に登録専用になります。保存しますか？')
		)
			return;
		save(name, forSave(draft));
	}
</script>

<form onsubmit={submit}>
	<h3>{kind === 'dataset' ? '照会' : 'バッチ登録'}の{original ? '下書きを編集' : '新規作成'}</h3>
	<p>外部名は英小文字で始まる英小文字・数字・下線で63文字以内です。</p>
	{#if kind === 'command'}
		<p class="warning">
			下書きを保存すると、選んだ接続はバッチ登録専用になります。定義を削除しても専用のままです。解除には接続自体の削除が必要です。
		</p>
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
					{#each typesFor(col.role) as type (type)}<option value={type}>{type}</option>{/each}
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
				<label><input type="checkbox" bind:checked={col.nullable} /> NULL 可</label>
				<button type="button" onclick={() => draft.columns.splice(i, 1)}>列を削除</button>
			{/if}
		</div>
	{/each}
	<div class="fields">
		{#if kind === 'dataset'}
			<button type="button" onclick={() => draft.columns.push(newColumn('output'))}>
				公開列を追加
			</button>
			<button type="button" onclick={() => draft.columns.push(newColumn('argument'))}>
				引数を追加
			</button>
		{:else}
			<button type="button" onclick={() => draft.columns.push(newColumn('value'))}>
				計測値を追加
			</button>
		{/if}
	</div>
	<div class="fields">
		<button class="primary" type="submit" disabled={!draft.connectionId}>下書きを保存</button>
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
