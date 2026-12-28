<script lang="ts">
	import { onMount } from 'svelte';
	import { runControl } from '#lib/banto/runControl.svelte.js';
	import { formatSqliteUtc } from '#lib/banto/sqliteTime.js';
	import {
		DbRequestError,
		readCommandStatus,
		setCommandAcceptance,
		reportInvestigation,
		resolveInvestigation
	} from '#lib/banto/dbResourcesAdmin.js';
	import {
		type CommandStatus,
		type Resolution,
		acceptanceView,
		canResume,
		reportFailureText,
		resourceLabel,
		resultText,
		auditCategories
	} from '#lib/banto/dbCommandControl.js';
	import CloseInvestigation from './CloseInvestigation.svelte';

	// 定義の一覧。読めていない間は null。
	let { resources }: { resources: { id: number; name: string }[] | null } = $props();

	let snapshot = $state<CommandStatus | null>(null);
	let busy = $state(false);
	let loading = $state(false);
	let loadFailed = $state(false);
	let error = $state('');
	let message = $state('');
	let transactionsEnded = $state(false);
	let replayPrevented = $state(false);
	let autoResume = $state(false);
	let reportOpen = $state(false);
	// 報告の失敗は、成功するか利用者が閉じるまで残す。状態の更新では消さない。
	let reportFailure = $state('');
	let sourceId = $state('');
	let correlationId = $state('');
	let requestId = $state<number>();
	let selected = $state<number | null>(null);
	let generation = 0;
	const plc = $derived(runControl.statusFailed ? undefined : runControl.status?.write_enabled);
	const validId = (s: string) => /^[A-Za-z0-9_-]{1,128}$/.test(s);
	const view = $derived(acceptanceView(snapshot, loadFailed));
	const unknownReplies = $derived(snapshot?.unknownReplies.filter((u) => u.count > 0) ?? []);
	const canReport = $derived(
		validId(sourceId) &&
			validId(correlationId) &&
			(requestId == null || (Number.isSafeInteger(requestId) && requestId > 0))
	);

	function resetChecks() {
		transactionsEnded = false;
		replayPrevented = false;
		autoResume = false;
	}
	function apply(next: CommandStatus) {
		if (!canResume(next) || next.recent[0]?.id !== snapshot?.recent[0]?.id) resetChecks();
		if (!next.investigations.some((i) => i.id === selected)) selected = null;
		snapshot = next;
		loadFailed = false;
	}
	async function refresh() {
		if (busy || loading) return;
		const current = generation;
		loading = true;
		try {
			const latest = await readCommandStatus();
			if (current === generation) apply(latest);
		} catch {
			if (current === generation) {
				resetChecks();
				loadFailed = true;
			}
		} finally {
			loading = false;
		}
	}
	onMount(() => {
		void refresh();
		const timer = setInterval(() => void refresh(), 3000);
		return () => clearInterval(timer);
	});
	async function change(
		operation: () => Promise<CommandStatus>,
		notice: string,
		failed?: (e: unknown) => void
	) {
		if (busy) return false;
		generation++;
		busy = true;
		error = '';
		message = '';
		try {
			apply(await operation());
			message = notice;
			selected = null;
			return true;
		} catch (e) {
			if (failed) failed(e);
			else error = e instanceof Error ? e.message : '受付状態を変更できませんでした。';
			loadFailed = true;
			return false;
		} finally {
			resetChecks();
			busy = false;
			if (loadFailed) void refresh();
		}
	}
	function stop() {
		void change(
			() => setCommandAcceptance({ enabled: false }),
			'DB 登録受付を停止し、「自動で戻す」を外しました。処理中の件数を確認してください。'
		);
	}
	function resume() {
		if (!snapshot || loadFailed || !canResume(snapshot) || !transactionsEnded || !replayPrevented)
			return;
		const chosen = autoResume;
		const choice = chosen
			? 'Hub の再起動と監査の障害の後に、受付を自動で戻します。'
			: 'Hub の再起動と監査の障害の後は、自動では戻しません。';
		if (!confirm('Hub 全体の DB 登録受付を再開しますか？\n' + choice)) return;
		void change(
			() =>
				setCommandAcceptance({
					enabled: true,
					transactionsEnded,
					replayPrevented,
					autoResume: chosen
				}),
			'DB 登録受付を再開しました。' + choice
		);
	}
	async function report(event: SubmitEvent) {
		event.preventDefault();
		if (
			!canReport ||
			!confirm('DB 登録受付を停止して調査を登録しますか？「自動で戻す」も外れます。')
		)
			return;
		if (
			await change(
				() => reportInvestigation({ sourceId, correlationId, requestId: requestId ?? null }),
				'調査を登録し、DB 登録受付を停止しました。同じ案件は既存の記録にまとめられます。',
				(e) => {
					reportFailure = reportFailureText(
						e instanceof DbRequestError ? e.status : undefined,
						e instanceof Error ? e.message : ''
					);
				}
			)
		) {
			reportFailure = '';
			sourceId = '';
			correlationId = '';
			requestId = undefined;
		}
	}
	function close(id: number, input: Resolution) {
		void change(
			() => resolveInvestigation(id, input),
			'調査を終了しました。登録受付は停止したままで、「自動で戻す」も外れました（停止も保存しました）。'
		);
	}
</script>

<h3>バッチ登録の受付と復旧</h3>
<div class="fields">
	<strong>
		PLC 書き込み受付 ・ {plc === undefined ? '確認できません' : plc ? '受付中' : '停止中'}
	</strong>
	<strong>DB 登録受付 ・ {view.label}</strong>
	<button disabled={busy || loading} onclick={() => void refresh()}>受付状態を更新</button>
	{#if view.stop}
		<button class="warning" disabled={busy} onclick={stop}>{view.stop}</button>
	{/if}
</div>
<!-- 文が変わらない間は要素を作り直さないので、定期の更新では読み上げを繰り返さない。 -->
{#if view.note?.alert}
	<p role="alert" class="warning">{view.note.text}</p>
{:else if view.note}
	<p role="status">{view.note.text}</p>
{/if}
<p>
	DB 登録受付は Hub 全体に適用されます。Hub
	の再起動と監査の障害の後は、再開のときに「自動で戻す」を選んでいなければ停止したままです。PLC
	書き込み受付や収集状態とは独立しています。停止しても開始済みの取引は取り消されません。
</p>
{#if reportFailure}
	<div class="fields">
		<p role="alert" class="warning">{reportFailure}</p>
		<button type="button" onclick={() => (reportFailure = '')}>報告の失敗の知らせを閉じる</button>
	</div>
{/if}
{#if error}<p role="alert" class="warning">{error}</p>{:else if message}<p role="status">
		{message}
	</p>{/if}
{#if snapshot && !loadFailed}
	<div class="fields">
		<span>処理中 {snapshot.inFlight} 件</span>
		<span>監査保留 {snapshot.pending} 件</span>
		<strong class:warning={snapshot.unresolved > 0}>調査中 {snapshot.unresolved} 件</strong>
		<span class:warning={snapshot.auditFailed}>
			監査 ・ {snapshot.auditFailed ? '書き込み障害' : '正常'}
		</span>
		<span>
			登録監査の最終障害（起動後） ・
			{#if snapshot.lastAuditFailureAt}
				<time datetime={snapshot.lastAuditFailureAt.replace(' ', 'T') + 'Z'}>
					{formatSqliteUtc(snapshot.lastAuditFailureAt)}
				</time>
			{:else}
				なし
			{/if}
		</span>
	</div>
	{#if unknownReplies.length}
		<h4>応答が結果不明になった登録（無人の送り直し）</h4>
		<ul>
			{#each unknownReplies as item (item.resourceId)}
				<li>
					{resourceLabel(item.resourceId, resources)} ・ {item.count} 件 ・ 最後
					<time datetime={item.lastAt.replace(' ', 'T') + 'Z'}>
						{formatSqliteUtc(item.lastAt)}
					</time>
				</li>
			{/each}
		</ul>
		<p>監査の保持期間の中の件数です。続くときは、DB と回線を調べてください。</p>
	{/if}
	<fieldset disabled={busy}>
		{#if !snapshot.enabled}
			{#if canResume(snapshot)}
				<details>
					<summary>DB 登録受付の再開条件を確認</summary>
					<label>
						<input type="checkbox" bind:checked={transactionsEnded} /> 切断した接続を含め、外部 DB の該当取引はすべて終了した
					</label>
					<label>
						<input type="checkbox" bind:checked={replayPrevented} /> 無人の送り直しを認めた定義を除き、送信元で元の要求が再実行されないことを確認した
					</label>
					<label>
						<input type="checkbox" bind:checked={autoResume} /> Hub の再起動と監査の障害の後に、受付を自動で戻す
					</label>
					<p>
						選ばなければ、どちらの後も停止したままです。管理者の停止、応答喪失の報告、調査の終了、無人の送り直しを認めない定義の結果不明で、この設定は外れます。
					</p>
					<button
						class="primary"
						disabled={!transactionsEnded || !replayPrevented}
						onclick={resume}
					>
						DB 登録受付を再開
					</button>
				</details>
			{:else}
				<p>処理中・監査保留・調査中がすべて 0 件で、監査が正常な場合に再開できます。</p>
			{/if}
		{/if}
		{#if snapshot.investigations.length}
			<h4>結果不明の調査</h4>
			<p>
				元の要求を再送せず、記録名とバッチ識別子で保存行を検索し、合図の時刻と全計測値を NULL
				も含め送信時の記録と照合してください。
			</p>
			{#each snapshot.investigations as item (item.id)}
				<div class="fields">
					<strong>調査 #{item.id} ・ {formatSqliteUtc(item.openedAt)}</strong>
					<span>送信元 {item.sourceId ?? '未指定'} / 相関 ID {item.correlationId}</span>
					<span>要求 ID {item.requestId ?? '不明'} ・ {resultText(item)}</span>
					<button
						disabled={snapshot.enabled || snapshot.inFlight !== 0}
						onclick={() => (selected = item.id)}
					>
						照合結果を入力
					</button>
				</div>
				{#if selected === item.id && !snapshot.enabled && !snapshot.inFlight}
					<CloseInvestigation {item} submit={close} cancel={() => (selected = null)} />
				{/if}
			{/each}
		{/if}
		<details bind:open={reportOpen}>
			<summary>送信元での応答喪失を報告</summary>
			<p>
				SCADA などで再送を止めてから登録します。DB
				登録受付も停止し、「自動で戻す」も外れます。送信元と相関 ID は英数字・ハイフン・下線で各
				1〜128 文字です。Hub の要求 ID が分かる場合は指定してください。
			</p>
			<form class="fields" onsubmit={report}>
				<label>送信元 ID<input required maxlength="128" bind:value={sourceId} /></label>
				<label>相関 ID<input required maxlength="128" bind:value={correlationId} /></label>
				<label>
					要求 ID（任意）<input
						type="number"
						min="1"
						max={Number.MAX_SAFE_INTEGER}
						bind:value={requestId}
					/>
				</label>
				<button type="submit" disabled={!canReport}>調査を登録</button>
			</form>
		</details>
	</fieldset>
	<details>
		<summary>用途別の実行枠と時間切れ</summary>
		<div class="scroll">
			<table>
				<thead>
					<tr><th>用途</th><th>使用中 / 上限</th><th>待機中</th><th>起動後の時間切れ</th></tr>
				</thead>
				<tbody>
					{#each snapshot.slots as slot (slot.kind)}
						<tr>
							<th scope="row">{slot.kind === 'dataset' ? '照会' : '登録'}</th>
							<td>{slot.inUse} / {slot.capacity}</td>
							<td>{slot.waiting} 件</td>
							<td>{slot.timeouts} 件</td>
						</tr>
					{/each}
				</tbody>
			</table>
		</div>
		<p>
			使用中・待機中には管理画面の検証を含みます。時間切れは行取得・登録実行の処理が時間切れと判定した応答数です。結果不明を含み、枠待ちの混雑、検証、HTTP
			受付時の時間切れは除きます。
		</p>
	</details>
	<details>
		<summary>直近の登録結果と監査の保持状況</summary>
		{#if snapshot.recent.length}
			<div class="scroll">
				<table>
					<caption>登録実行の直近 100 件まで（この端末の時刻）</caption>
					<thead>
						<tr>
							<th>要求 ID / 時刻</th><th>相関 ID</th><th>定義 ID / 契約</th><th>保存結果 / 理由</th>
						</tr>
					</thead>
					<tbody>
						{#each snapshot.recent as row (row.id)}
							<tr>
								<td>#{row.id} ・ {formatSqliteUtc(row.at)}</td><td>{row.correlationId}</td><td>
									#{row.resourceId} ・ {row.contractVersion}
								</td><td>
									{resultText(row)}
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{:else}<p>登録実行の記録はありません。</p>{/if}
		{#each snapshot.retention as entry (entry.category)}
			<p>
				{auditCategories[entry.category] ?? entry.category} ・ 確定済み {entry.count} 件 ・ 最古 {entry.oldestAt
					? formatSqliteUtc(entry.oldestAt)
					: '—'}
			</p>
		{/each}
	</details>
{/if}

<style>
	fieldset {
		padding: 0;
		margin: 0;
		border: 0;
		min-width: 0;
	}
	details {
		border-top: 1px solid var(--banto-border);
		padding: 0.55rem 0;
	}
	summary {
		cursor: pointer;
	}
	label {
		margin: 0.5rem 0;
	}
	ul {
		font-size: 0.82rem;
		padding-left: 1.2rem;
	}
	p {
		font-size: 0.82rem;
	}
	.scroll {
		overflow: auto;
	}
	table {
		width: 100%;
		min-width: 37rem;
		border-collapse: collapse;
	}
	th,
	td,
	caption {
		text-align: left;
		padding: 0.5rem;
		border-bottom: 1px solid var(--banto-border);
	}
</style>
