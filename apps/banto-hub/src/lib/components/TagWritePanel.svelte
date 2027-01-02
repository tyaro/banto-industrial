<script lang="ts">
	/**
	 * `/tags` の右（属性）ペインの「値を書き込む」欄（#1280 PR2、
	 * docs/hub/hub-manual-write-design.md §7.1・§7.2）。
	 *
	 * - 選んだタグの書き込み先を `GET /api/tags/{id}/write-target` で読む。書けないなら理由を
	 *   出してボタンは出さない。
	 * - 行の選択・入力だけでは送らない。「書き込む…」で確認のモーダルを開き、**開くときに
	 *   書き込み先を読み直して**その応答から描く（§4.3）。モーダルの「書き込む」だけが
	 *   `POST` し、読んだ `target` を `expectedTarget` として送り返す。
	 * - 結果は §7.2 の表のとおり。現在値は次の受信値で更新され、送った値で上書きしない
	 *   （このコンポーネントは現在値を props で読むだけ）。`uncertain` は自動で送り直さず、
	 *   現在値を「書けた」の証拠にしない注意を出す。
	 * - 収集の停止・書き込みの停止のような一時的な理由で書けないあいだは、数秒おきに書き込み先を
	 *   読み直し、書けるようになったら欄を出す（状態が変わったときだけ描き直す。確認・送信の間は
	 *   読み直さない）。恒久的な理由では読み直さない（読み直し中の通信の誤りは次の回へ回す）。
	 * - 「履歴を見る」は監査画面を開ける管理者にだけ出す（Editor には監査 ID だけ）。
	 */
	import { onDestroy, untrack } from 'svelte';
	import { keepToastsClear } from '@banto-industrial/toast-clearance';
	import { Modal } from '@banto/ui';
	import {
		beginTagWrite,
		clearOtherTagOutcome,
		finishTagWrite,
		isSendingTag,
		setTagWriteOutcome,
		tagWriteSession
	} from '#lib/banto/tagWriteSession.svelte.js';
	import { resolveAppPath } from '#lib/navigation.js';
	import {
		changedTargetFields,
		checkNumberInput,
		connectionSettingsEntries,
		fetchWriteTarget,
		isBitType,
		isTransientUnwritable,
		WRITE_TARGET_RECHECK_MS,
		isStringType,
		postTagWrite,
		reasonText,
		UNCERTAIN_CAUTION_LINES,
		valueShapeChanged,
		destinationText,
		scalingText,
		type AdminWriteTarget,
		checkStringLength,
		type WriteOutcome,
		type WriteValue
	} from '#lib/banto/tagWrite.js';

	interface Props {
		tagId: number;
		/** 現在値の表示（購読の値。送った値では更新しない）。 */
		current: { value: string; quality: string; qualityTitle?: string; time: string };
		/** 履歴（`/write-audit`）へのリンクを出すか（管理者だけ）。 */
		showHistoryLink: boolean;
	}

	let { tagId, current, showHistoryLink }: Props = $props();

	/** 読み込みの状態。`target` は最後に読めた応答。 */
	let loadState: 'loading' | 'ready' | 'error' = $state('loading');
	let target: AdminWriteTarget | null = $state(null);
	let loadError = $state('');
	/** 理由の語（権限なし・存在なしなど、GET が失敗したときの分類）。 */
	let loadReason = $state('');

	let bitValue: boolean | null = $state(null);
	let numText = $state('');
	let strText = $state('');
	let inputError: string | null = $state(null);

	let confirmOpen = $state(false);
	/** モーダルが見せている書き込み先（開くときの読み直し。この `target` を送る）。 */
	let confirmTarget: AdminWriteTarget | null = $state(null);
	/** target_changed の後に、前の確認から変わった項目名（モーダルの該当行を強調する）。 */
	let changedFields: string[] = $state([]);
	let confirmValue: WriteValue | null = $state(null);
	let confirmNotice = $state('');
	let opening = $state(false);
	let shapeNotice = $state('');
	// 送信中と結果はパネルの寿命から切り離したストアに置く（幅の切替でパネルが作り直されても残す）。
	const sending = $derived(isSendingTag(tagId));
	const outcome: WriteOutcome | null = $derived(
		tagWriteSession.tagId === tagId ? tagWriteSession.outcome : null
	);
	let alive = true;
	let recheckTimer: ReturnType<typeof setTimeout> | undefined;
	function stopRecheck(): void {
		if (recheckTimer !== undefined) clearTimeout(recheckTimer);
		recheckTimer = undefined;
	}
	onDestroy(() => {
		alive = false;
		stopRecheck();
	});

	/** タグを切り替えた・再読み込みしたときの古い応答を捨てる世代。 */
	let generation = 0;

	/** 一時的な理由で書けないあいだ、一定間隔で（setTimeout の連鎖で）書き込み先を読み直す。 */
	function scheduleRecheck(gen: number): void {
		stopRecheck();
		if (!alive || gen !== generation || !isTransientUnwritable(target)) return;
		recheckTimer = setTimeout(() => void recheck(gen), WRITE_TARGET_RECHECK_MS);
	}

	async function recheck(gen: number): Promise<void> {
		recheckTimer = undefined;
		if (!alive || gen !== generation) return;
		// 確認・送信の最中は読み直さない（確認は開くときに自分で読み直す）。
		if (confirmOpen || opening || sending) {
			scheduleRecheck(gen);
			return;
		}
		const result = await fetchWriteTarget(tagId);
		if (!alive || gen !== generation) return;
		// 通信の誤り（`network`・`error`）では欄を変えずに次の回へ回す（一時的な切断で読み直しが
		// 止まり、案内が残ったままになるのを防ぐ）。権限なし・存在なしでは読み直しを止める。
		if (result.kind !== 'ok') {
			if (result.reason === 'network' || result.reason === 'error') scheduleRecheck(gen);
			return;
		}
		// 変わったときだけ描き直す（入力中の値は触らない）。
		if (target?.writable !== result.target.writable || target?.reason !== result.target.reason) {
			target = result.target;
		}
		scheduleRecheck(gen);
	}

	async function load(): Promise<void> {
		const gen = ++generation;
		stopRecheck();
		loadState = 'loading';
		const result = await fetchWriteTarget(tagId);
		if (gen !== generation) return;
		if (result.kind === 'ok') {
			target = result.target;
			loadState = 'ready';
			scheduleRecheck(gen);
		} else {
			target = null;
			loadError = result.message;
			loadReason = result.reason;
			loadState = 'error';
		}
	}

	// 選んだタグが変わったら読み直し、入力と結果を捨てる。
	$effect(() => {
		void tagId;
		bitValue = null;
		numText = '';
		strText = '';
		inputError = null;
		// ストアの読み取りで再実行しない（送信の開始・終了で確認を閉じてしまう）。
		untrack(() => clearOtherTagOutcome(tagId));
		confirmOpen = false;
		confirmTarget = null;
		confirmNotice = '';
		void load();
	});

	/** 確認に持ち込む値と、画面での範囲の確認。 */
	function pendingValue(t: AdminWriteTarget): WriteValue | null {
		if (isBitType(t.dataType)) {
			if (bitValue === null) {
				inputError = 'オンかオフを選んでください。';
				return null;
			}
			inputError = null;
			return bitValue;
		}
		if (isStringType(t.dataType)) {
			const lengthMessage = checkStringLength(strText, t.stringLength, t.stringEncoding);
			inputError = lengthMessage || null;
			return lengthMessage ? null : strText;
		}
		const message = checkNumberInput(numText, t.dataType, t.scaling);
		inputError = message;
		return message ? null : Number(numText.trim());
	}

	async function openConfirm(): Promise<void> {
		if (!target || opening || sending) return;
		const value = pendingValue(target);
		if (value === null) return;
		opening = true;
		setTagWriteOutcome(tagId, null);
		shapeNotice = '';
		let fresh: Awaited<ReturnType<typeof fetchWriteTarget>>;
		try {
			fresh = await fetchWriteTarget(tagId);
		} finally {
			opening = false;
		}
		if (fresh.kind !== 'ok') {
			target = null;
			loadError = fresh.message;
			loadReason = fresh.reason;
			loadState = 'error';
			return;
		}
		const old = target;
		target = fresh.target;
		if (!fresh.target.writable) return; // 理由は欄に出る（モーダルは開かない）
		if (valueShapeChanged(old, fresh.target)) {
			// 値の検証に効く設定が変わった。入力は古い設定で検証したので捨てる。
			bitValue = null;
			numText = '';
			strText = '';
			inputError = null;
			shapeNotice =
				'タグの設定（型・スケール・文字列の長さなど）が変わりました。何も送っていません。値をもう一度入力してください。';
			return;
		}
		confirmTarget = fresh.target;
		confirmValue = value;
		confirmNotice = '';
		changedFields = [];
		confirmOpen = true;
	}

	function closeConfirm(): void {
		if (sending) return;
		confirmOpen = false;
	}

	async function send(): Promise<void> {
		if (!confirmTarget || confirmValue === null || sending) return;
		const sentTagId = tagId;
		if (!beginTagWrite(sentTagId)) {
			// 別のタグの書き込みの結果を待っている間は送らない（同時に 1 件だけ）。黙って
			// 何もしないと押せたように見えるので、確認の中に知らせを出す。
			confirmNotice =
				'別のタグの書き込みの結果を待っています。結果が出てから、もう一度「書き込む」を押してください。';
			return;
		}
		try {
			await sendInner(sentTagId);
		} finally {
			// target_changed の読み直しが終わる（確認が新しい書き込み先になる・閉じる）まで
			// 「書き込む」を無効にしておく。古い識別子での再送を防ぐ。
			finishTagWrite(sentTagId);
		}
	}

	async function sendInner(sentTagId: number): Promise<void> {
		if (!confirmTarget || confirmValue === null) return;
		const result = await postTagWrite(sentTagId, confirmValue, confirmTarget.target);
		if (result.kind === 'target_changed') {
			// 何も送っていない。新しい書き込み先を読み直して、確認からやり直してもらう。
			if (!alive) {
				// 送った側のパネルはもう無い（幅の切替など）。結果だけを残す。
				setTagWriteOutcome(sentTagId, result);
				return;
			}
			const fresh = await fetchWriteTarget(sentTagId);
			if (!alive) {
				// 読み直しの間にパネルが外れた（幅の切替など）。新しいパネルに「何も送っていない・
				// 確認からやり直し」を出せるよう、結果だけを残す（PR #1383 のオーナーのレビュー P3）。
				setTagWriteOutcome(sentTagId, result);
				return;
			}
			if (
				fresh.kind === 'ok' &&
				fresh.target.writable &&
				valueShapeChanged(confirmTarget, fresh.target)
			) {
				// 値の検証に効く設定が変わった。確認の値は古い設定で検証したので捨てる。
				target = fresh.target;
				confirmOpen = false;
				confirmTarget = null;
				confirmValue = null;
				bitValue = null;
				numText = '';
				strText = '';
				inputError = null;
				setTagWriteOutcome(sentTagId, { ...result, shapeChanged: true });
				return;
			}
			if (fresh.kind === 'ok' && fresh.target.writable) {
				changedFields = changedTargetFields(confirmTarget, fresh.target);
				target = fresh.target;
				confirmTarget = fresh.target;
				confirmNotice =
					'確認の後で書き込み先の設定が変わりました。何も送っていません。' +
					(changedFields.length ? `変わったところ: ${changedFields.join('、')}。` : '') +
					'下の書き込み先を確かめて、よければもう一度「書き込む」を押してください。';
				return;
			}
			confirmOpen = false;
			setTagWriteOutcome(sentTagId, result);
			if (fresh.kind === 'ok') target = fresh.target;
			return;
		}
		confirmOpen = false;
		setTagWriteOutcome(sentTagId, result);
	}

	const destinationLabel = (t: AdminWriteTarget): string => destinationText(t.destination);

	function connectionLabel(t: AdminWriteTarget): string {
		const c = t.connection;
		if (!c) return '—（内部タグ）';
		const hostPort = c.host ? ` ${c.host}${c.port ? `:${c.port}` : ''}` : '';
		return `${c.name}（${c.protocol}${hostPort}）`;
	}

	const CONN_FIELDS = ['接続', '接続名', 'プロトコル', 'ホスト', 'ポート'];
	const isChanged = (...labels: string[]): boolean => labels.some((l) => changedFields.includes(l));

	function formatInput(t: AdminWriteTarget, v: WriteValue | null): string {
		if (v === null) return '';
		if (typeof v === 'boolean') return v ? 'オン' : 'オフ';
		if (typeof v === 'string') return v === '' ? '（空文字）' : v;
		return t.unit ? `${v} ${t.unit}` : String(v);
	}
</script>

<section class="write-panel" data-testid="tag-write-panel" aria-label="値を書き込む">
	<h4>値を書き込む</h4>
	{#if loadState === 'loading'}
		<p class="note" data-testid="tag-write-loading">書き込み先を確認しています…</p>
	{:else if loadState === 'error'}
		<p class="note" data-testid="tag-write-unavailable" data-reason={loadReason}>
			{loadReason === 'network' || loadReason === 'error' ? loadError : reasonText(loadReason)}
		</p>
	{:else if target && !target.writable}
		<p class="note" data-testid="tag-write-unavailable" data-reason={target.reason}>
			{reasonText(target.reason)}
		</p>
	{:else if target}
		<dl class="facts">
			<dt>タグ</dt>
			<dd class="mono">{target.tag}</dd>
			<dt>接続先</dt>
			<dd>{connectionLabel(target)}</dd>
			{#if connectionSettingsEntries(target.connection?.settings).length}
				<dt>機器の設定</dt>
				<dd class="mono" data-testid="tag-write-settings">
					{connectionSettingsEntries(target.connection?.settings)
						.map((e) => `${e.key}: ${e.value}`)
						.join(' / ')}
				</dd>
			{/if}
			<dt>現在値</dt>
			<dd data-testid="tag-write-current" title={current.qualityTitle}>
				{current.value}（{current.quality}）
			</dd>
			<dt>更新時刻</dt>
			<dd>{current.time}</dd>
		</dl>
		<div
			class="dest-band"
			class:simulator={target.destination === 'simulator'}
			class:internal={target.destination === null}
			data-testid="tag-write-destination"
			data-destination={target.destination}
		>
			送り先: {destinationLabel(target)}
		</div>

		{#if shapeNotice}
			<p class="notice" role="status" data-testid="tag-write-shape-notice">{shapeNotice}</p>
		{/if}

		<div class="input-row">
			{#if isBitType(target.dataType)}
				<div class="bit-buttons" role="group" aria-label="書き込む値">
					<button
						type="button"
						class="secondary"
						class:chosen={bitValue === true}
						aria-pressed={bitValue === true}
						onclick={() => (bitValue = true)}
					>
						オン
					</button>
					<button
						type="button"
						class="secondary"
						class:chosen={bitValue === false}
						aria-pressed={bitValue === false}
						onclick={() => (bitValue = false)}
					>
						オフ
					</button>
				</div>
			{:else if isStringType(target.dataType)}
				<label class="field">
					書き込む文字列
					<input type="text" bind:value={strText} data-testid="tag-write-input" />
					{#if target.stringLength != null}
						<span class="note">
							最大 {target.stringLength * 2} バイト（{target.stringEncoding} で符号化）
						</span>
					{/if}
				</label>
			{:else}
				<label class="field">
					書き込む値{target.unit ? `（${target.unit}）` : ''}
					<input
						type="text"
						inputmode="decimal"
						bind:value={numText}
						data-testid="tag-write-input"
						onkeydown={(e) => {
							// Enter で送らない（確認のモーダルも開かない。ボタンだけが開く）。
							if (e.key === 'Enter') e.preventDefault();
						}}
					/>
				</label>
			{/if}
			<button
				type="button"
				use:keepToastsClear
				onclick={() => void openConfirm()}
				disabled={opening || sending}
				data-testid="tag-write-open"
			>
				{sending ? '送信中…' : '書き込む…'}
			</button>
		</div>
		{#if inputError}
			<p class="error" role="alert" data-testid="tag-write-input-error">{inputError}</p>
		{/if}
	{/if}

	{#if outcome}
		<div
			class="result result-{outcome.kind}"
			role="status"
			data-testid="tag-write-result"
			data-kind={outcome.kind}
		>
			{#if outcome.kind === 'ok'}
				<strong>書き込みました。</strong>
				<span>現在値は次に受信した値で更新されます。</span>
			{:else if outcome.kind === 'target_changed'}
				<strong>確認の後で書き込み先が変わりました。</strong>
				{#if outcome.shapeChanged}
					<span>
						書き込み先の設定（型・スケール・文字列の長さなど）が変わりました。何も送っていません。値をもう一度入力してください。
					</span>
				{:else}
					<span>何も送っていません。もう一度確認からやり直してください。</span>
				{/if}
			{:else if outcome.kind === 'failed'}
				<strong>書き込めませんでした。</strong>
				<span>機器には効いていません。{outcome.detail ?? ''}</span>
			{:else if outcome.kind === 'uncertain'}
				<strong>書けたか分かりません。</strong>
				<span>自動では送り直しません。</span>
				<ul class="caution" data-testid="tag-write-uncertain-caution">
					{#each UNCERTAIN_CAUTION_LINES as line (line)}
						<li>{line}</li>
					{/each}
				</ul>
			{:else if outcome.kind === 'limited'}
				<strong>書き込めません。</strong>
				<span>{outcome.message}</span>
			{:else if outcome.kind === 'rejected'}
				<strong>書き込みは受け付けられませんでした。</strong>
				<span>{outcome.message} 何も送っていません。</span>
			{:else if outcome.kind === 'unknown'}
				<strong>書き込まれたかどうか分かりません。</strong>
				<span>{outcome.message} 自動では送り直しません。</span>
			{:else}
				<strong>サーバーに接続できません。</strong>
				<span>書き込まれたかどうか分かりません。監査の履歴で確かめてください。</span>
			{/if}
			{#if 'auditId' in outcome && outcome.auditId}
				<span class="audit" data-testid="tag-write-audit-id">監査 ID: {outcome.auditId}</span>
				{#if showHistoryLink}
					<a
						href={`${resolveAppPath('/write-audit')}?tagId=${tagId}`}
						data-testid="tag-write-history-link"
					>
						履歴を見る
					</a>
				{/if}
			{/if}
		</div>
	{/if}
</section>

<Modal open={confirmOpen} title="書き込みの確認" width="480px" onclose={closeConfirm}>
	{#if confirmTarget}
		<div class="confirm" data-testid="tag-write-confirm">
			{#if confirmNotice}
				<p class="notice" role="alert" data-testid="tag-write-confirm-notice">{confirmNotice}</p>
			{/if}
			<dl class="facts">
				<dt>対象タグ</dt>
				<dd class="mono" data-testid="tag-write-confirm-tag">{confirmTarget.tag}</dd>
				<dt>接続先</dt>
				<dd class:changed={isChanged(...CONN_FIELDS)}>{connectionLabel(confirmTarget)}</dd>
				<dt>機器の設定</dt>
				<dd class="mono" data-testid="tag-write-confirm-settings">
					{#each connectionSettingsEntries(confirmTarget.connection?.settings) as e (e.key)}
						<div class:changed={isChanged(e.key)}>{e.key}: {e.value}</div>
					{:else}
						—
					{/each}
				</dd>
				<dt>番地・型</dt>
				<dd class="mono" class:changed={isChanged('番地', '型')}>
					{confirmTarget.address}（{confirmTarget.dataType}）
				</dd>
				<dt>スケール</dt>
				<dd data-testid="tag-write-confirm-scaling">{scalingText(confirmTarget.scaling)}</dd>
				<dt>現在値 → 新しい値</dt>
				<dd data-testid="tag-write-confirm-values">
					{current.value} → <strong>{formatInput(confirmTarget, confirmValue)}</strong>
				</dd>
			</dl>
			<div
				class="dest-band"
				class:simulator={confirmTarget.destination === 'simulator'}
				class:internal={confirmTarget.destination === null}
				class:changed={isChanged('送り先')}
				data-testid="tag-write-confirm-destination"
			>
				送り先: {destinationLabel(confirmTarget)}
			</div>
			<div class="actions">
				<button type="button" class="secondary" onclick={closeConfirm} disabled={sending}>
					キャンセル
				</button>
				<button
					type="button"
					onclick={() => void send()}
					disabled={sending}
					data-testid="tag-write-confirm-send"
				>
					{sending ? '書き込み中…' : '書き込む'}
				</button>
			</div>
		</div>
	{/if}
</Modal>

<style>
	.write-panel {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		padding: 0.75rem;
		margin-bottom: 0.75rem;
		border: 1px solid var(--banto-border);
		border-radius: calc(var(--banto-radius) * 2);
		background: var(--banto-surface);
	}

	h4 {
		margin: 0;
		font-size: 0.9rem;
	}

	.note {
		margin: 0;
		color: var(--banto-text-muted);
		font-size: 0.8rem;
	}

	.error {
		margin: 0;
		color: var(--banto-danger);
		font-size: 0.8rem;
	}

	.changed {
		outline: 2px solid var(--bi-warning, #d97706);
		background: color-mix(in srgb, var(--bi-warning, #d97706) 15%, transparent);
	}

	.facts {
		display: grid;
		grid-template-columns: max-content 1fr;
		gap: 0.25rem 0.75rem;
		margin: 0;
		font-size: 0.8rem;
	}

	.facts dt {
		color: var(--banto-text-muted);
	}

	.facts dd {
		margin: 0;
		overflow-wrap: anywhere;
	}

	.mono {
		font-family: var(--banto-font-mono, monospace);
	}

	.dest-band {
		padding: 0.25rem 0.5rem;
		border-radius: var(--banto-radius);
		border: 1px solid var(--banto-border);
		font-size: 0.8rem;
		font-weight: 600;
	}

	.dest-band.simulator {
		border-color: var(--banto-warning);
		color: var(--banto-warning);
		background: color-mix(in srgb, var(--banto-warning) 12%, transparent);
	}

	.dest-band.internal {
		border-color: var(--banto-accent, var(--banto-border));
		color: var(--banto-text-muted, inherit);
		border-style: dashed;
	}

	.input-row {
		display: flex;
		align-items: flex-end;
		gap: 0.5rem;
		flex-wrap: wrap;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		font-size: 0.8rem;
		flex: 1;
		min-width: 8rem;
	}

	.bit-buttons {
		display: flex;
		gap: 0.35rem;
	}

	button {
		padding: 0.4rem 0.9rem;
		border: none;
		border-radius: var(--banto-radius);
		background: var(--banto-primary);
		color: var(--banto-text-inverse);
		font-weight: 600;
		cursor: pointer;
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

	button.chosen {
		border-color: var(--banto-primary);
		background: color-mix(in srgb, var(--banto-primary) 15%, transparent);
		font-weight: 700;
	}

	.result {
		display: flex;
		flex-direction: column;
		gap: 0.2rem;
		padding: 0.5rem;
		border-radius: var(--banto-radius);
		border: 1px solid var(--banto-border);
		font-size: 0.8rem;
	}

	.result-failed,
	.result-uncertain,
	.result-rejected,
	.result-limited,
	.result-target_changed,
	.result-unknown,
	.result-network_error {
		border-color: var(--banto-danger);
	}

	.result-uncertain {
		background: color-mix(in srgb, var(--banto-warning) 12%, transparent);
	}

	.caution {
		margin: 0.25rem 0 0;
		padding-left: 1.1rem;
	}

	.audit {
		color: var(--banto-text-muted);
	}

	.confirm {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.notice {
		margin: 0;
		padding: 0.5rem;
		border: 1px solid var(--banto-warning);
		border-radius: var(--banto-radius);
		font-size: 0.85rem;
	}

	.actions {
		display: flex;
		justify-content: flex-end;
		gap: 0.5rem;
	}
</style>
