<script lang="ts">
	/**
	 * OPC UA の直近の接続の記録（#1017、docs/hub/opcua-security-design.md §4）。文と通信は
	 * `opcuaConnectionLog.ts`。
	 */
	import { AdminFeed } from '#lib/banto/opcuaAdminFeed.js';
	import {
		detailLabel,
		emptyLogNote,
		FIRST_SHOWN,
		outcomeLabel,
		protectionLabel,
		readConnectionLog,
		type ConnectionLog
	} from '#lib/banto/opcuaConnectionLog.js';

	const uid = $props.id();

	let log = $state.raw<ConnectionLog | null>(null);
	let readAt: number | null = $state(null);
	let error: string | null = $state(null);
	/** 一覧が今のものか。隠れて戻った直後などは `false`。 */
	let current = $state(false);
	let all = $state(false);

	const shown = $derived(log ? (all ? log.events : log.events.slice(0, FIRST_SHOWN)) : []);

	const feed = new AdminFeed<ConnectionLog>({
		load: readConnectionLog,
		onList: (loaded) => {
			log = loaded;
			readAt = Date.now();
			error = null;
		},
		onError: (message) => (error = message),
		onCurrent: (value) => (current = value)
	});

	$effect(() => feed.follow(document));

	function when(ms: number): string {
		return new Date(ms).toLocaleString('ja-JP');
	}
</script>

<div class="connections" role="group" aria-labelledby="{uid}-title" data-testid="opcua-connections">
	<h3 id="{uid}-title">直近の接続</h3>
	<p class="note">
		受け付けた時刻だけで、いまつながっているかは分かりません。接続がすべて切れたかの判定には使えません。直近
		{log?.capacity ?? 256}
		件までで、OPC UA が起動し直すと消えます。
	</p>
	<p class="note">
		断った相手は、ここに出ないことがあります。証明書で断った相手は、上の「確認待ち」に出ます。利用者名を送ってきて断った相手は、暗号化した接続と署名だけの接続では理由つきで残りますが、平文の接続では残りません（平文でつなぐ相手の設定は匿名（Anonymous）にしてください）。API
		キーを求めているときに匿名でつないできて断った相手も残りません（相手に API
		キーを入れてください）。
	</p>

	{#if error}
		<p class="error" role="alert">
			接続の記録を読めません: {error}{#if readAt !== null}。下の記録は最新ではありません（{when(
					readAt
				)} の内容）{/if}
		</p>
	{:else if log && !current && readAt !== null}
		<p class="note">読み直しています。下の記録は {when(readAt)} の内容です。</p>
	{/if}

	{#if log}
		{#if log.events.length === 0}
			<p class="note">{emptyLogNote(log.state)}</p>
		{:else}
			<ul id="{uid}-list">
				{#each shown as event, i (i)}
					<li>
						<div class="line">
							<time datetime={new Date(event.at).toISOString()}>{when(event.at)}</time>
							<strong class:rejected={event.outcome !== 'accepted'}>
								{outcomeLabel(event.outcome)}
							</strong>
							<span class:plain={event.securityMode === 'None'}>{protectionLabel(event)}</span>
						</div>
						<div class="detail">{detailLabel(event)}</div>
					</li>
				{/each}
			</ul>
			{#if log.events.length > FIRST_SHOWN}
				<button
					type="button"
					class="toggle"
					aria-expanded={all}
					aria-controls="{uid}-list"
					onclick={() => (all = !all)}
				>
					{all ? `新しい ${FIRST_SHOWN} 件だけ表示` : `すべて表示（${log.events.length} 件）`}
				</button>
			{/if}
		{/if}
	{:else if !error}
		<p class="note">読み込み中...</p>
	{/if}
</div>

<style>
	.connections {
		min-width: 0;
		margin-top: 1.25rem;
		padding-top: 0.25rem;
		border-top: 1px solid var(--banto-border);
		font-size: 0.8rem;
		overflow-wrap: anywhere;
	}

	.connections .note {
		margin: 0 0 0.4rem;
	}

	ul {
		margin: 0.6rem 0;
		padding: 0;
		list-style: none;
	}

	li {
		padding: 0.4rem 0;
		border-bottom: 1px solid var(--banto-border);
	}

	.line {
		display: flex;
		flex-wrap: wrap;
		gap: 0.1rem 0.75rem;
	}

	.line > * {
		min-width: 0;
	}

	.rejected,
	.plain {
		color: var(--banto-danger);
	}

	.detail {
		color: var(--banto-text-muted);
	}

	.toggle {
		border: 1px solid var(--banto-border);
		background: var(--banto-bg);
		color: var(--banto-text);
	}

	.toggle:hover {
		background: color-mix(in srgb, var(--banto-text) 8%, var(--banto-bg));
	}
</style>
