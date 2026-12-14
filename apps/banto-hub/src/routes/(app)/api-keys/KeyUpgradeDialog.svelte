<script lang="ts">
	import { onMount } from 'svelte';
	import { Modal, Button } from '@banto/ui';
	import { isProviderError } from '@banto/admin-core';
	import {
		getKeyPreview,
		upgradeKey,
		type KeyPreview,
		type ApiKeySummary
	} from '#lib/banto/apiKeysAdmin.js';
	import { routeLabels, type PublicationRoute } from '#lib/banto/groupPublication.js';

	let {
		source,
		initial,
		notice = '',
		onclose,
		onupgraded,
		onreplace
	}: {
		source: ApiKeySummary;
		initial?: KeyPreview;
		notice?: string;
		onclose: () => void;
		onupgraded: () => void;
		onreplace: (p: KeyPreview) => void;
	} = $props();
	let preview = $state<KeyPreview | null>(null);
	let busy = $state(false);
	let saving = $state(false);
	let understood = $state(false);
	let error = $state('');
	let changed = $state('');
	const lifetime = new AbortController();
	const describe = (routes: PublicationRoute[]) =>
		routes.map((route) => routeLabels[route]).join('・');
	const displayError = (err: unknown) =>
		err instanceof Error ? err.message : '権限を確認できませんでした。';

	async function load() {
		busy = true;
		error = '';
		understood = false;
		preview = null;
		try {
			const result = await getKeyPreview(source.id, lifetime.signal);
			if (!lifetime.signal.aborted) preview = result;
		} catch (err) {
			if (!lifetime.signal.aborted)
				error =
					isProviderError(err) && ['conflict', 'not_found'].includes(err.body.kind)
						? '既に切替済みか、削除されたキーです。画面を再読み込みして一覧を確認してください。'
						: displayError(err);
		} finally {
			busy = false;
		}
	}
	onMount(() => {
		changed = notice;
		if (initial) preview = initial;
		else void load();
		return () => lifetime.abort();
	});

	async function accept() {
		if (!preview || !understood || saving || busy || preview.expired || preview.revokedAt) return;
		saving = true;
		error = '';
		try {
			await upgradeKey(preview, lifetime.signal);
			if (!lifetime.signal.aborted) onupgraded();
		} catch (err) {
			if (lifetime.signal.aborted) return;
			understood = false;
			if (isProviderError(err) && err.body.kind === 'conflict') {
				changed = '確認後に設定が変わりました。最新の権限を確認し直してください。';
				await load();
			} else error = displayError(err);
		} finally {
			saving = false;
		}
	}
</script>

<Modal
	open
	title={'権限の確認 — ' + source.name}
	width="43rem"
	onRequestClose={() => !saving}
	{onclose}
>
	<div class="review">
		{#if changed}<p role="alert">{changed}</p>{/if}
		{#if error}<p role="alert">{error}</p>{/if}
		{#if busy}<p>最新の権限を確認しています…</p>
		{:else if preview}
			{@const p = preview}
			<p>旧方式のスコープ <code>{p.scopes.join(', ') || 'なし'}</code></p>
			<p>新方式で残る追加権限 <code>{p.retainedScopes.join(', ') || 'なし'}</code></p>
			<section aria-label="権限の増分">
				<h4>新たに書き込めるタグ {p.writeTagCount} 件</h4>
				{#if p.writeTagCount}
					<ul>
						{#each p.writeTags as tag (tag.tagId)}
							<li><code>{tag.externalName}</code><small>{describe(tag.routes)}</small></li>
						{/each}
					</ul>
				{/if}
				<h4>読取り範囲が広がるグループ {p.readGroupCount} 件</h4>
				{#if p.readGroupCount}
					<ul>
						{#each p.readGroups as group (group.groupId)}
							<li>
								{group.connection} / {group.group}（追加 {group.additionalTagCount} タグ）<small>
									{describe(group.routes)}
								</small>
							</li>
						{/each}
					</ul>
				{/if}
				{#if !p.readGroupCount && !p.writeTagCount}<p>
						現在公開されているタグに対する権限は変わりません。
					</p>{/if}
			</section>
			<p>
				Hub 全体の書込み受付は<strong>
					{p.writeEnabled ? '有効' : '停止中'}
				</strong>です。{!p.writeEnabled
					? '上の件数は受付再開後の権限です。'
					: ''}書込み先の照合（#1525）は{p.writeTargetCheckEnabled ? '有効' : '無効'}です。
			</p>
			{#if p.legacyReadOnlyKeys.length}
				<p>同じ経路に残る旧方式の読取り専用キー（トリップ中を含む）</p>
				<ul>
					{#each p.legacyReadOnlyKeys as other (other)}<li>{other}</li>{/each}
				</ul>
				<p>これらは引き続き読取り専用です。個別に切り替えると書込みも可能になります。</p>
			{/if}
			<p>
				新方式では、今後公開されるタグも読め、書込み可なら書き込めます。同じ経路で相手ごとに読取り専用にするには旧方式を維持するか、利用する経路を分けてください。
			</p>
			{#if p.expired || p.revokedAt}
				<p>
					このキーは{p.revokedAt
						? '失効済み'
						: '期限切れ'}のため切り替えられません。新しいキーを別に発行できます。
				</p>
			{:else}
				<p>
					<strong>
						このキーを切り替える
					</strong>と、キーの文字列と有効期限は変わりません。旧方式には戻せません。購読中の接続には再接続後に適用されます。{p.trippedAt
						? 'トリップは解除されません。'
						: ''}
				</p>
			{/if}
			<p>
				<strong>
					別のキーを発行
				</strong>する場合は、追加権限を引き継いだ発行フォームを開きます。この操作では元のキーを失効させません。
			</p>
			<label>
				<input
					type="checkbox"
					bind:checked={understood}
					disabled={saving}
				/>新方式の権限と影響を確認しました
			</label>
			<div class="actions">
				<Button variant="secondary" onclick={onclose} disabled={saving}>キャンセル</Button>
				<Button variant="secondary" disabled={!understood || saving} onclick={() => onreplace(p)}>
					別のキーの発行を準備
				</Button>
				{#if !p.revokedAt && !p.expired}<Button
						variant="danger"
						disabled={!understood || saving || !p.writeTargetCheckEnabled}
						onclick={accept}
					>
						{saving ? '切り替え中…' : 'このキーを切り替える'}
					</Button>{/if}
			</div>
		{/if}
		{#if !preview}<div class="actions">
				<Button variant="secondary" onclick={onclose}>閉じる</Button>{#if !busy}<Button
						onclick={load}
					>
						再読み込み
					</Button>{/if}
			</div>{/if}
	</div>
</Modal>

<style>
	.review {
		display: grid;
		gap: 0.7rem;
		line-height: 1.55;
		font-size: 0.9rem;
		overflow-wrap: anywhere;
	}
	h4,
	p,
	ul {
		margin: 0;
	}
	section {
		background: var(--banto-bg);
		padding: 0.8rem;
		border-radius: var(--banto-radius);
		display: grid;
		gap: 0.5rem;
	}
	ul {
		max-height: 10rem;
		overflow: auto;
		padding-left: 1.35rem;
	}
	li + li {
		margin-top: 0.2rem;
	}
	small {
		margin-left: 0.6rem;
		color: var(--banto-text-muted);
	}
	label {
		font-weight: 600;
	}
	input {
		margin-right: 0.5rem;
	}
	[role='alert'] {
		color: var(--banto-danger);
	}
	.actions {
		display: flex;
		gap: 0.5rem;
		justify-content: flex-end;
		flex-wrap: wrap;
	}
</style>
