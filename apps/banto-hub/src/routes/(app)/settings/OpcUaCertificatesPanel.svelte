<script lang="ts">
	/**
	 * OPC UA の証明書の管理（#1017、docs/hub/opcua-security-design.md §4）。Hub の証明書と、
	 * 相手の証明書の信頼・拒否。文と通信は `opcuaCertificatesAdmin.ts`。
	 *
	 * 名前（Subject）は相手が決めた文字なので、必ず `peerName` で囲んで拇印と並べる。
	 */
	import { tick } from 'svelte';
	import { ConfirmDialog } from '@banto/ui';
	import type { OpcUaSettings } from '#lib/banto/opcuaSettingsAdmin.js';
	import type { OpcUaSavedDoubt } from '#lib/banto/opcuaSettingsForm.js';
	import {
		CertificateFeed,
		changedWhileConfirming,
		downloadOwnCertificate,
		operationConfirm,
		ownCertificateWarning,
		peerStateLabel,
		peerValidityWarning,
		plainEndpointNotice,
		prepareImport,
		runCertificateOperation,
		shownSubject,
		thumbprintGroups,
		validityLabel,
		type CertificateList,
		type CertificateNotice,
		type CertificateOperation,
		type CertificateSummary,
		type PeerCertificate,
		type PeerState
	} from '#lib/banto/opcuaCertificatesAdmin.js';

	interface Props {
		/** 保存済みの OPC UA の設定（まだ読めていなければ `null`）。 */
		saved: OpcUaSettings | null;
		/** 保存済みの表示が古いかもしれない状態。 */
		doubt: OpcUaSavedDoubt | null;
		/** 操作の後に、OPC UA の状態を読み直す。 */
		onchanged: () => void;
	}
	let { saved, doubt, onchanged }: Props = $props();

	const uid = $props.id();
	const STATES: PeerState[] = ['pending', 'trusted', 'rejected'];

	let list = $state.raw<CertificateList | null>(null);
	let listReadAt: number | null = $state(null);
	let listError: string | null = $state(null);
	/** 一覧が今のものか。古い間は、一覧の状態を見て決める操作を送らない。 */
	let current = $state(false);

	let busy = $state(false);
	let pending = $state.raw<CertificateOperation | null>(null);
	let notice = $state.raw<CertificateNotice | null>(null);
	let copied: string | null = $state(null);

	let root: HTMLElement | undefined = $state();
	let result: HTMLElement | undefined = $state();
	let left = false;

	const pendingCount = $derived(list?.peers.filter((peer) => peer.state === 'pending').length ?? 0);
	const confirm = $derived(pending ? operationConfirm(pending) : null);
	const plainNotice = $derived(plainEndpointNotice(saved, doubt));

	const feed = new CertificateFeed({
		onList: (loaded) => {
			list = loaded;
			listReadAt = Date.now();
			listError = null;
		},
		onError: (message) => (listError = message),
		onCurrent: (value) => (current = value)
	});

	$effect(() => {
		left = false;
		const onVisibility = () => feed.setHidden(document.hidden);
		document.addEventListener('visibilitychange', onVisibility);
		feed.start(document.hidden);
		return () => {
			left = true;
			document.removeEventListener('visibilitychange', onVisibility);
			feed.stop();
		};
	});

	function when(ms: number | null): string {
		return ms === null ? '不明' : new Date(ms).toLocaleString('ja-JP');
	}

	/** 結果を残し、行き場を失ったフォーカスを受ける（ほかの場所を操作中なら動かさない）。 */
	async function show(next: CertificateNotice): Promise<void> {
		notice = next;
		await tick();
		const active = document.activeElement;
		if (!active || active === document.body || root?.contains(active)) result?.focus();
	}

	async function closeNotice(): Promise<void> {
		notice = null;
		await tick();
		root?.focus();
	}

	function ask(kind: 'trust' | 'reject' | 'delete', peer: PeerCertificate): void {
		const { thumbprint, subject, state } = peer;
		pending = { kind, thumbprint, subject, state };
	}

	async function run(): Promise<void> {
		const op = pending;
		pending = null;
		if (!op || busy) return;
		if (!current && op.kind !== 'import') {
			await show({
				tone: 'warn',
				lines: ['一覧を読めていないため送っていません。読み直せてから、もう一度操作してください。']
			});
			return;
		}
		if (changedWhileConfirming(op, list)) {
			await show({
				tone: 'warn',
				lines: [
					'確認している間に状態が変わったため、送っていません。一覧を見て、もう一度操作してください。'
				]
			});
			return;
		}
		busy = true;
		notice = null;
		feed.setChanging(true);
		const next = await runCertificateOperation(op);
		feed.setChanging(false);
		busy = false;
		if (left) return;
		onchanged();
		await show(next);
	}

	async function chooseFile(event: Event & { currentTarget: HTMLInputElement }): Promise<void> {
		const input = event.currentTarget;
		const file = input.files?.[0];
		if (!file || busy) return;
		busy = true;
		notice = null;
		try {
			const op = await prepareImport(file);
			if (!left) pending = op;
		} catch (err) {
			await show({ tone: 'error', lines: [(err as Error).message] });
		} finally {
			// 同じファイルをもう一度選べるようにする。
			input.value = '';
			busy = false;
		}
	}

	async function saveOwn(): Promise<void> {
		if (busy) return;
		busy = true;
		notice = null;
		try {
			const { blob, fileName } = await downloadOwnCertificate();
			if (left) return;
			// 設定の JSON・CSV の保存と同じ形（デスクトップ版の WebView も同じ）。
			const url = URL.createObjectURL(blob);
			try {
				const a = document.createElement('a');
				a.href = url;
				a.download = fileName;
				a.click();
			} finally {
				URL.revokeObjectURL(url);
			}
		} catch (err) {
			await show({
				tone: 'error',
				lines: [`証明書のファイルを保存できませんでした: ${(err as Error).message}`]
			});
		} finally {
			busy = false;
		}
	}

	async function copyThumbprint(thumbprint: string): Promise<void> {
		try {
			await navigator.clipboard.writeText(thumbprint);
			copied = '拇印をコピーしました。';
		} catch {
			copied = 'コピーできませんでした。拇印を選択して、手動でコピーしてください。';
		}
	}
</script>

<!-- 区切りは余白だけなので、選択してコピーしても空白は入らない。 -->
{#snippet thumb(value: string)}
	<code class="thumb">
		{#each thumbprintGroups(value) as group, i (i)}<span>{group}</span><wbr />{/each}
	</code>
{/snippet}

{#snippet peerName(value: string)}
	<bdi class="peer-name">{value}</bdi>
{/snippet}

{#snippet validity(cert: CertificateSummary)}
	<dt>期限</dt>
	<dd>{when(cert.notAfter)}（{validityLabel(cert.validity)}）</dd>
	{#if cert.validity === 'not_yet_valid'}
		<dt>開始</dt>
		<dd>{when(cert.notBefore)}</dd>
	{/if}
{/snippet}

{#snippet sha256(value: string | null)}
	{#if value}
		<details>
			<summary>SHA-256</summary>
			{@render thumb(value)}
		</details>
	{/if}
{/snippet}

<div
	class="certificates"
	role="group"
	aria-labelledby="{uid}-title"
	tabindex="-1"
	bind:this={root}
	data-testid="opcua-certificates"
>
	<h3 id="{uid}-title">証明書</h3>

	<div role="status">
		{#if busy}
			<p class="note">処理しています。1 分ほどかかることがあります。</p>
		{:else if list && !current && !listError}
			<p class="note">一覧を読み直しています。読み直せるまで操作できません。</p>
		{/if}
	</div>
	{#if notice}
		<div
			class="result {notice.tone}"
			role={notice.tone === 'ok' ? 'status' : 'alert'}
			tabindex="-1"
			bind:this={result}
			data-testid="opcua-certificates-result"
		>
			<p>
				<strong>
					{notice.tone === 'ok' ? '完了' : notice.tone === 'warn' ? '確認が必要' : '失敗・停止'}
				</strong>
			</p>
			{#each notice.lines as line, i (i)}<p>{line}</p>{/each}
			{#if notice.thumbprint}{@render thumb(notice.thumbprint)}{/if}
			<div class="actions">
				<button type="button" class="plain" onclick={() => void closeNotice()}>閉じる</button>
			</div>
		</div>
	{/if}
	{#if listError}
		<p class="error" role="alert">
			証明書の一覧を読めません: {listError}{#if listReadAt !== null}。下の一覧は最新ではありません（{when(
					listReadAt
				)} の内容）。読み直せるまで操作できません{/if}
		</p>
	{/if}

	{#if list}
		<h4>この Hub の証明書</h4>
		{#if list.own}
			{@const own = list.own}
			{@const warning = ownCertificateWarning(own.validity)}
			<div class="card">
				<dl>
					<dt>拇印（SHA-1）</dt>
					<dd>{@render thumb(own.thumbprint)}</dd>
					{@render validity(own)}
				</dl>
				{@render sha256(own.sha256)}
				{#if warning}<p class="error">{warning}</p>{/if}
				<div class="actions">
					<button type="button" class="plain" onclick={() => void copyThumbprint(own.thumbprint)}>
						拇印をコピー
					</button>
					<button type="button" class="plain" disabled={busy} onclick={() => void saveOwn()}>
						ファイルを保存
					</button>
				</div>
				<p class="note" role="status">{copied ?? ''}</p>
			</div>
		{:else}
			<p class="note">
				Hub の証明書は、まだ無いか、読めません。まだ無いときは、OPC UA
				を有効にして起動すると作られます。
			</p>
		{/if}
		<div class="actions">
			<button
				type="button"
				class="danger"
				disabled={busy || !current}
				onclick={() =>
					(pending = { kind: 'regenerate', thumbprint: list?.own?.thumbprint ?? null })}
			>
				作り直す
			</button>
		</div>

		<h4>相手の証明書（確認待ち {pendingCount} 件）</h4>
		<p class="note">
			相手から 1 度つなぐと、断られて「確認待ち」に出ます。信頼した後に、もう一度つなぎます。
		</p>
		<p class="note">名前は相手が名乗ったものです。相手の画面に出る拇印と見比べてください。</p>
		{#if plainNotice}<p class="error">{plainNotice}</p>{/if}

		{#each STATES as state (state)}
			{@const peers = list.peers.filter((peer) => peer.state === state)}
			<h5>{peerStateLabel(state)}（{peers.length} 件）</h5>
			{#if peers.length === 0}
				<p class="note">ありません。</p>
			{:else}
				<ul>
					{#each peers as peer (peer.thumbprint)}
						{@const id = `${uid}-${peer.thumbprint}`}
						{@const warning = peerValidityWarning(peer.validity)}
						<li class="card" aria-labelledby={id}>
							<dl>
								<dt>拇印（SHA-1）</dt>
								<dd {id}>{@render thumb(peer.thumbprint)}</dd>
								<dt>相手が名乗った名前</dt>
								<dd>{@render peerName(shownSubject(peer.subject))}</dd>
								{@render validity(peer)}
								<dt>状態</dt>
								<dd>
									{peerStateLabel(peer.state)}{#if peer.deniedAt !== null}（{when(peer.deniedAt)} に拒否）{/if}
								</dd>
							</dl>
							{@render sha256(peer.sha256)}
							{#if warning}<p class="note">{warning}</p>{/if}
							{#if !peer.stored}
								<p class="note" id="{id}-missing">
									証明書のファイルが残っていないので、ここからは信頼できません。相手にもう一度つないでもらうか、ファイルを取り込んでください。
								</p>
							{/if}
							<div class="actions">
								{#if peer.state !== 'trusted'}
									<button
										type="button"
										disabled={busy || !current || !peer.stored}
										aria-describedby={peer.stored ? id : `${id} ${id}-missing`}
										onclick={() => ask('trust', peer)}
									>
										信頼する
									</button>
								{/if}
								{#if peer.state !== 'rejected'}
									<button
										type="button"
										class="plain"
										disabled={busy || !current}
										aria-describedby={id}
										onclick={() => ask('reject', peer)}
									>
										{peer.state === 'trusted' ? '信頼をやめる' : '拒否する'}
									</button>
								{/if}
								<button
									type="button"
									class="plain"
									disabled={busy || !current}
									aria-describedby={id}
									onclick={() => ask('delete', peer)}
								>
									消す
								</button>
							</div>
						</li>
					{/each}
				</ul>
			{/if}
		{/each}

		<label class="field import">
			証明書のファイルを取り込んで信頼する（DER 形式 1 枚、16 KiB まで）
			<input
				type="file"
				accept=".der,.cer,.crt"
				disabled={busy}
				aria-describedby="{uid}-import-note"
				onchange={(event) => void chooseFile(event)}
			/>
		</label>
		<p class="note" id="{uid}-import-note">
			選んだ後に確認します。すでに確認待ち・拒否のものを取り込むと、信頼に変わります。
		</p>
	{:else if !listError}
		<p class="note">読み込み中...</p>
	{/if}
</div>

<ConfirmDialog
	open={confirm !== null}
	title={confirm?.title ?? ''}
	message={confirm?.message ?? ''}
	danger={confirm?.danger ?? false}
	confirmLabel={confirm?.confirmLabel}
	cancelLabel="キャンセル"
	requestKey={pending}
	oncancel={() => (pending = null)}
	onconfirm={() => void run()}
>
	{#if confirm?.name}
		<div class="confirm-name">
			<span>{confirm.name.label}</span>
			{@render peerName(confirm.name.value)}
		</div>
	{/if}
</ConfirmDialog>

<style>
	.certificates {
		min-width: 0;
		margin-top: 1.25rem;
		padding-top: 0.25rem;
		border-top: 1px solid var(--banto-border);
		font-size: 0.8rem;
		overflow-wrap: anywhere;
	}

	.certificates:focus {
		outline: none;
	}

	h4,
	h5 {
		margin: 1.1rem 0 0.4rem;
		font-size: 0.85rem;
	}

	h5 {
		margin-top: 0.8rem;
		font-size: 0.8rem;
	}

	ul {
		margin: 0;
		padding: 0;
		list-style: none;
	}

	.card,
	.result {
		min-width: 0;
		margin: 0 0 0.6rem;
		padding: 0.6rem 0.75rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
	}

	.result.warn,
	.result.error {
		border-color: var(--banto-danger);
	}

	/* 共通の `.error` の文字色と余白を、囲みには使わない。 */
	.result.error {
		margin: 0 0 0.6rem;
		color: var(--banto-text);
	}

	.result p {
		margin: 0 0 0.35rem;
	}

	dl {
		margin: 0;
	}

	dt {
		color: var(--banto-text-muted);
		font-size: 0.75rem;
	}

	dd {
		min-width: 0;
		margin: 0 0 0.4rem;
	}

	.thumb {
		font-size: 0.85rem;
	}

	.thumb span {
		margin-right: 0.5em;
	}

	/* 相手が決めた文字。向きの指定や重ね文字が、囲みの外（拇印など）へ及ばないようにし、どこまでが名前かを線で示す。 */
	.peer-name {
		display: block;
		max-width: 100%;
		max-height: 6em;
		padding-left: 0.5rem;
		border-left: 3px solid var(--banto-border);
		overflow: hidden;
		line-height: 1.5;
		overflow-wrap: anywhere;
		unicode-bidi: isolate;
	}

	.confirm-name span {
		color: var(--banto-text-muted);
		font-size: 0.75rem;
	}

	.actions {
		display: flex;
		flex-wrap: wrap;
		gap: 0.5rem;
		margin-top: 0.5rem;
	}

	.actions .plain {
		border: 1px solid var(--banto-border);
		background: var(--banto-bg);
		color: var(--banto-text);
	}

	.actions .plain:hover:not(:disabled) {
		background: color-mix(in srgb, var(--banto-text) 8%, var(--banto-bg));
	}

	.import {
		margin-top: 1.1rem;
	}

	.import input {
		max-width: 100%;
		min-width: 0;
		box-sizing: border-box;
	}
</style>
