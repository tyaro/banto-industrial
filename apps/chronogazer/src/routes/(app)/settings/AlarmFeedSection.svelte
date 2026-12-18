<script lang="ts">
	import { onMount } from 'svelte';
	import { UnsavedChangesNotice } from '@banto/forms';
	import { guardUnsavedChanges, UNSAVED_DISCARD, UNSAVED_NOTICE } from '#lib/unsavedChanges.js';
	import {
		alarmFeedState,
		destinationChanged,
		getAlarmFeed,
		setAlarmFeed,
		type AlarmFeed,
		type AlarmFeedSettings
	} from '#lib/banto/alarmFeed.js';
	import { runWithLimit, COLLECT_UI_TIMEOUT_MS } from '#lib/banto/collectAdmin.js';

	let saved = $state.raw<AlarmFeed | null>(null);
	let draft = $state<AlarmFeedSettings>({ enabled: false, producer: '', baseUrl: '', caPem: '' });
	let key = $state('');
	let busy = $state(false);
	let error = $state('');
	let notice = $state('');
	const changed = $derived(saved !== null && destinationChanged(saved, draft));
	const dirty = $derived(saved !== null && (changed || saved.enabled !== draft.enabled || !!key));
	const needsKey = $derived(changed || (!saved?.hasKey && draft.enabled));
	const guard = guardUnsavedChanges({ isDirty: () => dirty, isSaving: () => busy && dirty });

	function reset(value: AlarmFeed) {
		draft = {
			enabled: value.enabled,
			producer: value.producer,
			baseUrl: value.baseUrl,
			caPem: value.caPem
		};
		key = '';
		error = '';
		notice = '';
	}

	async function update(save: boolean) {
		if (busy || (save ? !dirty : dirty)) return;
		busy = true;
		error = '';
		notice = '';
		const result = await runWithLimit(
			() => (save ? setAlarmFeed(draft, key) : getAlarmFeed()),
			COLLECT_UI_TIMEOUT_MS
		);
		busy = false;
		// キーを含み得る応答本文や例外は表示しない。
		key = '';
		if (result.kind === 'ok') {
			saved = result.value;
			reset(result.value);
			if (save) notice = '警報サーバーの設定を保存しました。';
		} else if (result.kind === 'timedOut' && save) {
			saved = null;
			error = '保存結果を確認できません。しばらく待ってから設定を再読み込みしてください。';
		} else if (save) {
			error = '設定を保存できませんでした。設備 ID、接続先、証明書と API キーを確認してください。';
		} else {
			saved = null;
			error = '警報サーバーの設定を読み込めませんでした。';
		}
	}
	onMount(() => {
		void update(false);
	});
</script>

<section aria-label="警報サーバー">
	<h2>警報サーバー</h2>
	<p class="note">
		1 台の警報履歴を「イベント」に取り込みます。API キーの保存には Windows 版の記録計が必要です。
	</p>
	{#if saved}
		{@const current = saved}
		<p class="status" role="status">
			{alarmFeedState(saved.state)} ・ 最終同期成功 {saved.lastSuccessMs === null
				? '未確認'
				: new Date(saved.lastSuccessMs).toLocaleString('ja-JP')}
		</p>
		<form
			onsubmit={(event) => {
				event.preventDefault();
				void update(true);
			}}
		>
			<fieldset disabled={busy}>
				<label class="toggle">
					<input type="checkbox" bind:checked={draft.enabled} />警報履歴を取り込む
				</label>
				<label class="field">
					設備 ID
					<input
						bind:value={draft.producer}
						required
						maxlength="64"
						pattern="(?!local$)[A-Za-z0-9._\-]+"
						title="半角英数字と . _ - の1〜64文字。local は使用できません。"
					/>
				</label>
				<span class="note">
					同じ設備では同じ ID を使います。半角英数字と . _ - の1〜64文字で、local は使用できません。
				</span>
				<label class="field">
					接続先 URL
					<input
						type="url"
						required
						bind:value={draft.baseUrl}
						placeholder="https://alarm.example.com"
					/>
				</label>
				<span class="note">
					HTTPS を使用してください。HTTP はループバック IP（127.0.0.1 など）に限ります。
				</span>
				<label class="field">
					信頼する証明書（PEM、任意）
					<textarea bind:value={draft.caPem} rows="3" spellcheck="false"></textarea>
				</label>
				<span class="note">指定した場合はその1枚だけを信頼します。</span>
				<label class="field">
					警報サーバーの API キー（alarm.read）
					<input type="password" autocomplete="new-password" bind:value={key} required={needsKey} />
				</label>
				<span class="note">
					{saved.hasKey ? 'キー登録済み。' : 'キー未登録。'}{needsKey
						? 'キーを入力してください。'
						: '空欄で保存すると登録済みのキーを維持します。'}
				</span>
				{#if saved.producer && saved.producer !== draft.producer.trim()}
					<span class="note">設備 ID を変更すると以前の設備からの取り込みは終了します。</span>
				{/if}
				<div class="save-row">
					<button type="submit" disabled={!dirty || (needsKey && !key.trim())}>
						警報設定を保存
					</button>
					{#if dirty}
						<button type="button" onclick={() => reset(current)}>{UNSAVED_DISCARD}</button>
					{/if}
					<UnsavedChangesNotice pending={guard.pending} label={UNSAVED_NOTICE} />
				</div>
			</fieldset>
		</form>
	{/if}
	<button type="button" disabled={busy || dirty} onclick={() => update(false)}>
		警報設定と状態を再読み込み
	</button>
	{#if error}<p class="error" role="alert">{error}</p>{/if}
	{#if notice && !dirty}<p class="note" role="status">{notice}</p>{/if}
</section>

<style>
	fieldset {
		display: grid;
		gap: 0.6rem;
		border: 0;
		padding: 0;
		min-width: 0;
		margin: 1rem 0;
	}
	fieldset span.note {
		margin: 0;
	}
	textarea {
		background: var(--banto-bg);
		color: var(--banto-text);
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		resize: vertical;
	}
</style>
