<script lang="ts">
	import type { DbColumn, DbPage } from '#lib/banto/dbResourcesAdmin.js';
	import { filterLabels, filterOps } from '#lib/banto/dbResourceForm.js';

	let { page = $bindable(), columns }: { page: DbPage; columns: DbColumn[] } = $props();
	const outputs = $derived(columns.filter((c) => c.role === 'output' && c.name));
	const stable = $derived(outputs.filter((c) => !c.nullable));
</script>

{#snippet options(available: DbColumn[], selected: string)}
	<option value="" disabled>列を選択</option>
	{#if selected && !available.some((c) => c.name === selected)}
		<option value={selected} disabled>{selected}（再選択してください）</option>
	{/if}
	{#each available as col (col)}
		<option value={col.name}>{col.name}</option>
	{/each}
{/snippet}

<section>
	<h4>一覧照会</h4>
	<p>
		すべての引数が等値条件になります。ページごとに読み取るため、途中でデータが変わると行の重複や抜けが生じる場合があります。
	</p>
	<label>
		1ページの上限（件）<input
			type="number"
			min="1"
			max="500"
			required
			bind:value={page.maxPageSize}
		/>
	</label>
	<h4>行キー</h4>
	<p>
		行を一意に識別でき、値が変わらない公開列を選んでください。複数列を組み合わせられます。ビューでは管理者が一意性を保証してください。
	</p>
	{#if !stable.length}
		<p class="warning">行キーと並べ方には、外部名を入力して「NULL 可」を外した公開列が必要です。</p>
	{/if}
	<div class="fields">
		{#each page.key as name, i (i)}
			<label>
				行キー {i + 1}<select required bind:value={page.key[i]}>
					{@render options(stable, name)}
				</select>
			</label>
			{#if page.key.length > 1}
				<button
					type="button"
					aria-label={'行キー ' + (i + 1) + ' を削除'}
					onclick={() => page.key.splice(i, 1)}
				>
					削除
				</button>
			{/if}
		{/each}
		<button
			type="button"
			disabled={page.key.length >= stable.length}
			onclick={() => page.key.push('')}
		>
			行キーを追加
		</button>
	</div>
	<h4>追加の絞り込み</h4>
	<p>利用側が指定できる条件を列ごとに選択します。複数の条件はすべて満たす必要があります。</p>
	{#each page.filters as rule, i (rule)}
		<div class="fields">
			<label>
				絞り込み列 {i + 1}<select required bind:value={rule.column}>
					{@render options(outputs, rule.column)}
				</select>
			</label>
			{#each filterOps as op (op)}
				<label><input type="checkbox" value={op} bind:group={rule.ops} />{filterLabels[op]}</label>
			{/each}
			<button type="button" onclick={() => page.filters.splice(i, 1)}>絞り込み列を削除</button>
		</div>
	{/each}
	<button
		type="button"
		disabled={page.filters.length >= outputs.length}
		onclick={() => page.filters.push({ column: '', ops: [] })}
	>
		絞り込み列を追加
	</button>
	<h4>許可する並べ方</h4>
	<p>先頭の組が既定です。各組の上から順に並べ、含まれない行キーは末尾に昇順で補います。</p>
	{#each page.sorts as group, i (group)}
		<fieldset>
			<legend>並べ方 {i + 1}{i === 0 ? '（既定）' : ''}</legend>
			{#each group as item, j (item)}
				<div class="fields">
					<label>
						並べる列 {j + 1}<select required bind:value={item.column}>
							{@render options(stable, item.column)}
						</select>
					</label>
					<label>
						方向<select bind:value={item.direction}>
							<option value="asc">昇順</option><option value="desc">降順</option>
						</select>
					</label>
					{#if group.length > 1}<button type="button" onclick={() => group.splice(j, 1)}>
							並べる列を削除
						</button>{/if}
				</div>
			{/each}
			<div class="fields">
				<button
					type="button"
					disabled={group.length >= stable.length}
					onclick={() => group.push({ column: '', direction: 'asc' })}
				>
					並べる列を追加
				</button>
				{#if i > 0}<button
						type="button"
						onclick={() => page.sorts.unshift(...page.sorts.splice(i, 1))}
					>
						既定にする
					</button>{/if}
				{#if page.sorts.length > 1}<button type="button" onclick={() => page.sorts.splice(i, 1)}>
						この組を削除
					</button>{/if}
			</div>
		</fieldset>
	{/each}
	<button
		type="button"
		disabled={page.sorts.length >= 200}
		onclick={() => page.sorts.push([{ column: '', direction: 'asc' }])}
	>
		並べ方を追加
	</button>
</section>

<style>
	section {
		margin: 1rem 0;
		padding: 0 0 1rem;
		border-block: 1px solid var(--banto-border);
	}
	h4 {
		margin: 1rem 0 0.35rem;
	}
	p {
		margin: 0.3rem 0 0.7rem;
		color: var(--banto-text-muted);
	}
	fieldset {
		min-width: 0;
		margin: 0.7rem 0;
		padding: 0.3rem 0.75rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
	}
	label {
		min-width: 0;
	}
</style>
