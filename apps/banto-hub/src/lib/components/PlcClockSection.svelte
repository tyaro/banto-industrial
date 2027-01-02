<script lang="ts">
	/**
	 * 接続の編集 Drawer の「PLC の時計」（H2 #1065・H3 #1068 の Hub の REST の画面）。
	 *
	 * - 表示: `GET /api/plc-connections/{id}/clock`（PLC の時刻・Hub の PC の時刻・差）。
	 *   **自動のポーリングはしない**。読むたびに PLC と通信するので、開いただけでは読まず、
	 *   ボタンを押したときだけ読む（サーバー側も 5 秒は直近の結果を使い回す）。
	 * - 設定: `PUT .../clock-sync`。接続の「保存」（保留キュー・適用）とは別に**即時に保存**される。
	 *   未保存の変更は `dirty`（`$bindable`）で親に伝え、Drawer が Esc・外側のクリックで
	 *   閉じないようにする。
	 * - 手動: `POST .../clock-sync`。PLC の時計を書き換える。REST は Hub の `enabled`
	 *   （定期の設定）を問わないので、ここでも定期の有効・無効や設定の未保存と無関係に押せる。
	 *   確認ダイアログで危険（SNTP・GOT との上書き、イベント履歴 24000）を示す。
	 * - 保留（接続の向け先が変わった後、時計の番地を確かめるまで何も送らない。#1507）: 理由と
	 *   時刻を出し、「今すぐ合わせる」を止める。ふつうの設定の保存は保留を解かない（`holdVersion`
	 *   を送らない）。解くのは「時計の番地を確かめて再開する」だけで、確認の後に GET で読んだ
	 *   `hold.version` を添えて保存済みの設定（`baseline`）をそのまま PUT する（409 は
	 *   接続先がまた変わったので読み直す）。
	 * - 直近の結果（`last`）は Hub のメモリだけ（再起動で消える）。
	 * - 古い応答は捨てる: 要求ごとの番号と、`connectionId` が変わるたび（・破棄のとき）に進める
	 *   世代で、応答が来た時点で今の接続・今の要求のものでなければ状態へ書かない
	 *   （`ConnectionDrawer.svelte` の `rangeDiagnosticRequest` と同じ流儀）。
	 *   `last` だけは専用の版（`lastVersion`）も持ち、手動実行が書くたびに進める。設定の読込み・
	 *   保存は開始時の版と応答時の版が同じときだけ `last` を書く（遅れた応答が新しい結果を戻さない）。
	 */
	import { untrack } from 'svelte';
	import { keepToastsClear } from '@banto-industrial/toast-clearance';
	import { isProviderError } from '@banto/admin-core';
	import { toastStore } from '#lib/toast.svelte.js';
	import {
		getClockSync,
		putClockSync,
		readPlcClock,
		runClockSync
	} from '#lib/banto/tagRegistryAdmin.js';
	import {
		clockReadResultLabel,
		clockSyncResultLabel,
		deviceCodeSuffix,
		formatOffset,
		holdSummary,
		isClockSyncFormDirty,
		plcTimeText,
		readingDiffText,
		resumeConfirmation,
		scheduleSummary,
		settingsToForm,
		validateClockSyncForm,
		type ClockReadView,
		type ClockSyncForm,
		type ClockSyncFormErrors,
		type ClockSyncHold,
		type ClockSyncRecord,
		type ClockSyncSettings
	} from '#lib/banto/plcClockAdmin.js';
	import { formatSqliteUtc } from '#lib/banto/sqliteTime.js';

	let {
		connectionId,
		connectionName,
		settingsMatch,
		savedKey,
		hostBusy,
		// 親が読む出力用の bindable（この部品の中では書くだけ）。
		// eslint-disable-next-line no-useless-assignment
		dirty = $bindable(),
		// eslint-disable-next-line no-useless-assignment
		busy = $bindable()
	}: {
		connectionId: number;
		/** 確認ダイアログに出す、保存済みの接続名（フォームの未保存の名前ではない）。 */
		connectionName: string;
		/**
		 * フォームの接続先が保存済みと同じか。違う間は読取りと手動の時計合わせを止める（REST は
		 * 適用済みの＝変更前の接続先へ送るので、画面の変更後の PLC と取り違えないため）。
		 * 設定の保存（PUT）は接続 id に付くので止めない。
		 */
		settingsMatch: boolean;
		/**
		 * 保存済みの接続の接続先の署名（protocol・simulation・settings）。変わったら（接続先を
		 * 変えて保存したら）前の PLC の読取り結果を捨てる。設定のフォーム・直近の結果は消さない。
		 */
		savedKey: string | null;
		/**
		 * 親が接続の保存・削除の最中か。その間は PLC に書く操作（設定の保存・手動の時計合わせ）を
		 * 始めさせない（逆向きは親が `busy` で止める）。読取り（何も書かない）は止めない。
		 */
		hostBusy: boolean;
		/** 時計合わせの設定に未保存の変更があるか（読み込んだ設定とフォームが違う）。 */
		dirty?: boolean;
		/** 設定の保存中・手動の時計合わせ中か（親は処理中の間 Drawer を閉じさせない）。 */
		busy?: boolean;
	} = $props();

	function errorMessage(err: unknown): string {
		return isProviderError(err) ? err.message : String(err);
	}

	const blankForm = (): ClockSyncForm => ({ enabled: false, kind: 'hourly', hour: 0, minute: 5 });

	let baseline: ClockSyncSettings | null = $state(null);
	let form: ClockSyncForm = $state(blankForm());
	let formErrors: ClockSyncFormErrors = $state({});
	let last: ClockSyncRecord | null = $state(null);
	/**
	 * 読んだ保留の印（再開のときだけその版を添え、読んだ後に接続先がまた変わっていれば
	 * Hub が 409 で断る。#1507）。
	 */
	let hold: ClockSyncHold | null = $state(null);
	let loading = $state(true);
	let loadError: string | null = $state(null);
	let saving = $state(false);
	let resuming = $state(false);
	let running = $state(false);
	let reading = $state(false);
	let readResult: ClockReadView | null = $state(null);
	/** 設定の欄と保存は、読込み中・保存中・読込み失敗（基準値なし）の間は触れない。 */
	const settingsLocked = $derived(loading || saving || resuming || baseline === null);
	/** フォームの未保存の変更（再開は保存済みの設定で行うので、あれば先に保存か破棄を促す）。 */
	const formDirty = $derived(baseline !== null && isClockSyncFormDirty(baseline, form));
	const idPrefix = $derived(`plc-clock-${connectionId}`);

	// 世代: 接続が変わる・部品が破棄されるたびに進める（遅れた応答を捨てる）。
	let generation = 0;
	// `last` 専用の版（手動実行が `last` を書くたびに進める）。
	let lastVersion = 0;
	let loadRequest = 0;
	let saveRequest = 0;
	let runRequest = 0;
	let readRequest = 0;

	function reset(): void {
		baseline = null;
		form = blankForm();
		formErrors = {};
		last = null;
		hold = null;
		lastVersion = 0;
		loading = true;
		loadError = null;
		saving = false;
		resuming = false;
		running = false;
		reading = false;
		readResult = null;
	}

	/**
	 * `preserveEdits`: 保存済みの接続が変わった後の読み直し用。フォームに未保存の変更があれば
	 * 保留と直近の結果だけ更新し、設定の基準値とフォームは触らない（編集を消さない）。
	 */
	async function load(preserveEdits = false): Promise<void> {
		const id = connectionId;
		const gen = generation;
		const request = ++loadRequest;
		const lastAtStart = lastVersion;
		const isCurrent = () => gen === generation && id === connectionId && request === loadRequest;
		loading = true;
		loadError = null;
		try {
			const view = await getClockSync(id);
			if (!isCurrent()) return;
			hold = view.hold ?? null;
			if (!(preserveEdits && baseline !== null && isClockSyncFormDirty(baseline, form))) {
				baseline = view.settings;
				form = settingsToForm(view.settings);
				formErrors = {};
			}
			if (lastVersion === lastAtStart) last = view.last;
		} catch (err) {
			if (isCurrent()) loadError = errorMessage(err);
		} finally {
			if (isCurrent()) loading = false;
		}
	}

	// 親は保存のたびに接続のオブジェクトを作り直すので、prop の getter をそのまま追うと id が
	// 同じでも effect が走り直して編集が消える。値が変わったときだけ通知する $derived を挟む。
	const observedConnectionId = $derived(connectionId);
	$effect(() => {
		void observedConnectionId;
		untrack(() => {
			generation += 1;
			reset();
			void load();
		});
		return () => {
			generation += 1;
		};
	});

	$effect(() => {
		dirty = baseline !== null && isClockSyncFormDirty(baseline, form);
	});
	$effect(() => {
		busy = saving || running || resuming;
	});
	// 部品が消えた後に未保存・処理中の印を親へ残さない。
	$effect(() => () => {
		dirty = false;
		busy = false;
	});

	// 保存済みの接続先が変わったら、前の PLC の読取り結果（と途中の読取り）を捨てる。
	let previousSavedKey: string | null | undefined;
	$effect(() => {
		const key = savedKey;
		untrack(() => {
			if (previousSavedKey !== undefined && key !== previousSavedKey) {
				readResult = null;
				readRequest += 1;
				reading = false;
				// 引き出しを開いたまま向け先を保存すると接続 id は変わらず、サーバーで立った保留が
				// 画面に出ない。保留と直近の結果を読み直す（フォームの編集は残す）。
				void load(true);
			}
			previousSavedKey = key;
		});
	});

	async function readClock(): Promise<void> {
		if (reading || !settingsMatch) return;
		const id = connectionId;
		const gen = generation;
		const request = ++readRequest;
		const isCurrent = () => gen === generation && id === connectionId && request === readRequest;
		reading = true;
		try {
			const result = await readPlcClock(id);
			if (isCurrent()) readResult = result;
		} catch (err) {
			if (isCurrent()) toastStore.push('error', errorMessage(err));
		} finally {
			if (isCurrent()) reading = false;
		}
	}

	async function saveSettings(): Promise<void> {
		// 読めていない既定値で上書き保存させない。
		if (saving || resuming || loading || baseline === null || hostBusy) return;
		const parsed = validateClockSyncForm(form);
		if (!parsed.ok) {
			formErrors = parsed.errors;
			return;
		}
		formErrors = {};
		const id = connectionId;
		const gen = generation;
		const request = ++saveRequest;
		const lastAtStart = lastVersion;
		const isCurrent = () => gen === generation && id === connectionId && request === saveRequest;
		saving = true;
		try {
			// #1507 レビュー: ふつうの保存では保留の版を添えない（保留を解かない）。保留中は
			// サーバーが 409 で断り、その文言をトーストに出す。解くのは `resumeFromHold` だけ。
			const view = await putClockSync(id, parsed.settings, null);
			if (!isCurrent()) return;
			loadRequest += 1;
			baseline = view.settings;
			hold = view.hold ?? null;
			form = settingsToForm(view.settings);
			if (lastVersion === lastAtStart) last = view.last;
			toastStore.push('success', '時計合わせの設定を保存しました');
		} catch (err) {
			if (isCurrent()) toastStore.push('error', errorMessage(err));
		} finally {
			if (isCurrent()) saving = false;
		}
	}

	async function resumeFromHold(): Promise<void> {
		if (hold === null || baseline === null || saving || resuming || loading || hostBusy) return;
		if (formDirty || !settingsMatch) return;
		const id = connectionId;
		const gen = generation;
		const request = ++saveRequest;
		const lastAtStart = lastVersion;
		const isCurrent = () => gen === generation && id === connectionId && request === saveRequest;
		resuming = true;
		try {
			// 確認に見せる向け先は、再開を押したときに読み直した GET の `hold.target` だけから作る
			// （親の props は古いことがある）。同じ応答の `hold.version` を送るので、別の端末が
			// 向け先を変えていても、見せたものと違う向け先の保留は解けない（#1509 レビュー）。
			const fresh = await getClockSync(id);
			if (!isCurrent()) return;
			const confirmation = resumeConfirmation(fresh);
			if (confirmation === null) {
				baseline = fresh.settings;
				hold = fresh.hold ?? null;
				form = settingsToForm(fresh.settings);
				loadRequest += 1;
				toastStore.push(
					'error',
					fresh.hold
						? '向け先を確かめられません。画面を読み直してください'
						: '時計合わせはすでに再開されています'
				);
				return;
			}
			// 画面の保留も読み直した版に合わせる（確認の間に別の端末が動いても、送る版は上の応答のまま）。
			hold = fresh.hold ?? null;
			const target = confirmation.targetLines.join('\n');
			if (
				!window.confirm(
					`接続「${connectionName}」の時計の番地を確かめて、PLC の時計合わせを再開します。\n\n${target}\n\nこの向け先の PLC で、上の時計の番地（時刻・要求・完了・エラー）が時計合わせ用に空いていて、別の用途に使われていないことを確かめましたか？ 再開すると定期・手動の時計合わせがこの PLC に時刻を書き込みます。`
				)
			) {
				return;
			}
			// 保存する値は確かめで読んだ保存済みの設定のまま（フォームの未保存の変更は混ぜない）。
			const view = await putClockSync(id, fresh.settings, confirmation.version);
			if (!isCurrent()) return;
			loadRequest += 1;
			baseline = view.settings;
			hold = view.hold ?? null;
			form = settingsToForm(view.settings);
			if (lastVersion === lastAtStart) last = view.last;
			toastStore.push('success', '時計合わせを再開しました');
		} catch (err) {
			if (!isCurrent()) return;
			// HTTP の状態は ProviderError に残らないので、409（版の不一致）を他の断りと
			// 見分けない。サーバーの文言をそのまま出し、通信の失敗でなければ読み直す
			// （版が変わっていれば新しい保留と版が出る）。
			toastStore.push('error', errorMessage(err));
			if (isProviderError(err) && !err.networkFailure) void load();
		} finally {
			if (isCurrent()) resuming = false;
		}
	}

	async function runNow(): Promise<void> {
		if (running || !settingsMatch || hostBusy || hold !== null) return;
		if (
			!window.confirm(
				`接続「${connectionName}」の PLC の時計を Hub の PC の現地時刻に書き換えます。PLC 自身の SNTP・PLC のプログラム・GOT の時刻同期などが同じ時計を合わせていると互いに上書きします。実行のたびに PLC のイベント履歴に「時計設定」（イベントコード 24000）が残ります。実行しますか？`
			)
		) {
			return;
		}
		const id = connectionId;
		const gen = generation;
		const request = ++runRequest;
		const isCurrent = () => gen === generation && id === connectionId && request === runRequest;
		running = true;
		try {
			const record = await runClockSync(id);
			if (isCurrent()) {
				last = record;
				lastVersion += 1;
				// 合わせる前の読取り結果（と途中の読取り）は古い。「合わせた後の差」は直近の結果に出る。
				readRequest += 1;
				reading = false;
				readResult = null;
			}
		} catch (err) {
			if (isCurrent()) toastStore.push('error', errorMessage(err));
		} finally {
			if (isCurrent()) running = false;
		}
	}
</script>

<section class="test-connection clock" aria-label="PLC の時計">
	<h4>PLC の時計</h4>
	{#if !settingsMatch}
		<p class="hint" data-testid="clock-unsaved">
			接続の設定を保存してから使ってください（保存済みの接続先に送るため）。
		</p>
	{/if}

	{#if hold}
		<div class="hold" role="alert" data-testid="clock-hold">
			<strong>時計合わせは保留中です</strong>
			<div data-testid="clock-hold-reason">{holdSummary(hold, formatSqliteUtc(hold.since))}</div>
			<p class="hint">
				接続の向け先が変わったため、新しい PLC
				の時計の番地を確かめるまで、定期も手動も何も送りません。
			</p>
			<button
				type="button"
				class="test-btn"
				data-testid="clock-resume"
				onclick={resumeFromHold}
				disabled={resuming || saving || loading || hostBusy || formDirty || !settingsMatch}
			>
				{resuming ? '再開中…' : '時計の番地を確かめて再開する'}
			</button>
			{#if formDirty}
				<p class="hint warn" data-testid="clock-resume-dirty">
					時計合わせの設定に未保存の変更があります。保留中は保存できません。変更を破棄してから再開してください（再開は保存済みの設定で行います）。
				</p>
				<button
					type="button"
					class="test-btn"
					data-testid="clock-discard"
					onclick={() => {
						if (baseline !== null) form = settingsToForm(baseline);
					}}
					disabled={resuming || saving || loading}
				>
					変更を破棄
				</button>
			{:else if !settingsMatch}
				<p class="hint warn">接続の設定を保存してから再開してください。</p>
			{/if}
		</div>
	{/if}

	<div class="block">
		<button type="button" class="test-btn" onclick={readClock} disabled={reading || !settingsMatch}>
			{reading ? '読取り中…' : 'PLC の時計を読む'}
		</button>
		{#if readResult}
			<div class="test-result" data-testid="clock-read-result">
				{#if readResult.result === 'ok' && readResult.plcTime !== null}
					<div>PLC: {plcTimeText(readResult.plcTime)}</div>
					<div>Hub の PC: {plcTimeText(readResult.pcTime)}</div>
					{#if readResult.offsetSeconds !== null}
						<div>差: {formatOffset(readResult.offsetSeconds)}</div>
					{/if}
					<div class="hint">差は ±1 秒の誤差があります</div>
				{:else}
					<div class="error">
						{clockReadResultLabel(readResult.result)}{deviceCodeSuffix(
							readResult.result,
							readResult.code
						)}
					</div>
					{#if readResult.message}<div>{readResult.message}</div>{/if}
				{/if}
				{#if readResult.cached}
					<div class="hint">（5 秒以内の前回の結果）</div>
				{/if}
			</div>
		{/if}
	</div>

	<div class="block">
		<h5>時計合わせの設定</h5>
		{#if loadError}
			<div class="test-result error" role="alert">
				<span>{loadError}</span>
				<button type="button" class="secondary" onclick={() => void load()} disabled={loading}>
					再読込み
				</button>
			</div>
		{/if}
		<label class="field checkbox">
			<input type="checkbox" bind:checked={form.enabled} disabled={settingsLocked} />
			時刻表で定期的に合わせる
		</label>
		<div class="schedule">
			<div class="field">
				<label for="{idPrefix}-kind">時刻表</label>
				<select id="{idPrefix}-kind" bind:value={form.kind} disabled={settingsLocked}>
					<option value="hourly">毎時</option>
					<option value="daily">毎日</option>
				</select>
			</div>
			{#if form.kind === 'daily'}
				<div class="field">
					<label for="{idPrefix}-hour">時</label>
					<input
						id="{idPrefix}-hour"
						type="number"
						min="0"
						max="23"
						step="1"
						bind:value={form.hour}
						disabled={settingsLocked}
					/>
					{#if formErrors.hour}<span class="err">{formErrors.hour}</span>{/if}
				</div>
			{/if}
			<div class="field">
				<label for="{idPrefix}-minute">分</label>
				<input
					id="{idPrefix}-minute"
					type="number"
					min="0"
					max="59"
					step="1"
					bind:value={form.minute}
					disabled={settingsLocked}
				/>
				{#if formErrors.minute}<span class="err">{formErrors.minute}</span>{/if}
			</div>
		</div>
		<button
			type="button"
			class="test-btn"
			use:keepToastsClear
			onclick={saveSettings}
			disabled={settingsLocked || hostBusy}
		>
			{saving ? '保存中…' : '時計合わせの設定を保存'}
		</button>
		<p class="hint">
			この設定は接続の「保存」とは別に、すぐに反映されます（保留中の変更・適用を通りません）。時刻は
			Hub の PC の現地時刻です。Hub の停止中などで過ぎた回は後から実行しません。
		</p>
		<p class="hint warn">
			PLC 自身の SNTP・PLC のプログラム・GOT
			の時刻同期などが同じ時計を合わせていると互いに上書きします。毎回 PLC
			のイベント履歴に「時計設定」（イベントコード
			24000）が残るので、間隔を短くしすぎないでください。
		</p>
		<p class="hint">
			実際に書くには、ドライバの接続設定で時計合わせを有効にする必要があります。WASM ドライバは
			clock_set を有効にして書込みを許可したもの、ネイティブ SLMP
			は時計の方式（回路とのやりとり・特殊リレー）を選んだ接続です。
		</p>
	</div>

	<div class="block">
		<button
			type="button"
			class="test-btn danger"
			onclick={runNow}
			disabled={running || !settingsMatch || hostBusy || hold !== null}
		>
			{running ? '時計合わせ中…' : '今すぐ PLC の時計を合わせる'}
		</button>
		{#if hold}
			<p class="hint warn">保留中のため合わせられません（{hold.reason}）。</p>
		{/if}
	</div>

	<div class="block" data-testid="clock-last">
		<h5>直近の結果</h5>
		{#if last}
			<div class="test-result">
				<div>
					実行: {formatSqliteUtc(last.at)}（{last.trigger === 'schedule' ? '定期' : '手動'}）
				</div>
				<div>
					結果: {clockSyncResultLabel(last.result)}{deviceCodeSuffix(last.result, last.code)}
				</div>
				{#if last.time}<div>渡した時刻: {plcTimeText(last.time)}</div>{/if}
				{#if last.message}<div>{last.message}</div>{/if}
				{#if last.before}<div>合わせる前の差: {readingDiffText(last.before)}</div>{/if}
				{#if last.after}<div>合わせた後の差: {readingDiffText(last.after)}</div>{/if}
			</div>
		{:else}
			<p class="hint">まだ実行していません（Hub の再起動で消えます）。</p>
		{/if}
		{#if baseline}
			<p class="hint">
				現在の設定: {baseline.enabled ? '有効' : '無効'}・{scheduleSummary(baseline.schedule)}
			</p>
		{/if}
	</div>
</section>

<style>
	.test-connection {
		display: flex;
		flex-direction: column;
		gap: 0.6rem;
		margin-bottom: 0.75rem;
	}

	h4,
	h5 {
		margin: 0;
	}

	h4 {
		font-size: 0.9rem;
	}

	h5 {
		font-size: 0.8rem;
		color: var(--banto-text-muted);
	}

	.block {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.5rem;
	}

	.schedule {
		display: flex;
		flex-wrap: wrap;
		gap: 0.75rem;
	}

	.field {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		font-size: 0.8rem;
		color: var(--banto-text-muted);
	}

	.field.checkbox {
		flex-direction: row;
		align-items: center;
		gap: 0.4rem;
	}

	.field input,
	.field select {
		padding: 0.4rem 0.5rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
		color: var(--banto-text);
	}

	.field.checkbox input {
		width: auto;
	}

	.test-btn {
		display: inline-flex;
		flex-shrink: 0;
		white-space: nowrap;
		align-items: center;
		gap: 0.4rem;
		background: var(--banto-bg);
		color: var(--banto-text);
		border: 1px solid var(--banto-border);
		font-weight: 500;
	}

	.test-btn:hover:not(:disabled) {
		background: var(--banto-surface);
	}

	.test-btn.danger {
		border-color: var(--banto-danger);
		color: var(--banto-danger);
	}

	.test-result {
		font-size: 0.8rem;
		min-width: 0;
		overflow-wrap: anywhere;
	}

	.test-result.error,
	.error {
		color: var(--banto-danger);
		font-weight: 600;
	}

	.hint {
		margin: 0;
		font-size: 0.7rem;
		color: var(--banto-text-muted);
	}

	.hold {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.4rem;
		padding: 0.6rem 0.75rem;
		border: 1px solid var(--banto-warning);
		border-radius: var(--banto-radius);
		font-size: 0.8rem;
	}

	.hold strong {
		color: var(--banto-warning);
	}

	.hint.warn {
		color: var(--banto-warning);
	}

	.err {
		color: var(--banto-danger);
		font-size: 0.75rem;
	}

	button {
		padding: 0.5rem 1rem;
		border: none;
		border-radius: var(--banto-radius);
		background: var(--banto-primary);
		color: var(--banto-text-inverse);
		font-weight: 600;
		cursor: pointer;
	}

	button:hover:not(:disabled) {
		background: var(--banto-primary-hover);
	}

	button:disabled {
		opacity: 0.6;
		cursor: not-allowed;
	}

	button.secondary {
		background: transparent;
		border: 1px solid var(--banto-border);
		color: var(--banto-text-muted);
	}
</style>
