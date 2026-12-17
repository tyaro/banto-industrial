<script lang="ts">
	// 共通運転バー（#1210、2026-12-17 オーナー決定）: ヘッダーの中に、全画面で同じ位置に
	// 「状態の表示」と操作ボタンの 2 組（運転／停止、サービス運転／サービス停止）を出す。
	// 状態・busy・進行は状態画面と共有する（`#lib/banto/runControl.svelte.ts`）ので、
	// ヘッダーと状態画面から同時に二重に操作できない。判定・ラベル・確認文は
	// `runControlView.ts`。「全 PLC シミュレーション」の開始と [設定モードに戻す]
	// （復旧）は状態画面だけに置く。
	//
	// 読み上げ: 状態は 3 秒ごとに取り直すが、`role="status"` / `aria-live` は付けない
	// （変わらない文を騒がせない・ページ内の `getByRole('status')` を増やさない）。
	// 切替の進行の文だけ `aria-live="polite"`（変わったときだけ読む）。
	import { runControl } from '#lib/banto/runControl.svelte.js';
	import {
		runBarCollectionButtons,
		runBarIndicator,
		runBarServiceButton,
		SERVICE_START_CONFIRM_TEXT,
		SERVICE_STOP_CONFIRM_TEXT
	} from '#lib/banto/runControlView.js';
	import { resolveAppPath } from '#lib/navigation.js';

	const indicator = $derived(runBarIndicator(runControl.status, runControl.statusFailed));
	const buttons = $derived(
		runBarCollectionButtons({
			status: runControl.status,
			failed: runControl.statusFailed,
			isAdmin: runControl.isAdmin,
			busy: runControl.collectionDisabled
		})
	);

	// サービスの組はローカルシェル（Tauri の中）の管理者だけ。遠隔のブラウザでは出さない。
	const showService = $derived(
		runControl.localShell && runControl.isAdmin && runControl.hostSwitch !== null
	);
	const serviceButton = $derived(runBarServiceButton(runControl.hostSwitch?.view));
	const serviceAllowed = $derived(
		serviceButton.kind === 'stop'
			? runControl.allowSwitchToDesktop
			: runControl.allowSwitchToService
	);
	const serviceTitle = $derived(
		serviceAllowed ? undefined : (runControl.disabledReason ?? '今は切り替えられません')
	);
	const progressMessage = $derived(
		runControl.hostSwitchBusy || (runControl.hostProgress && !runControl.hostProgress.done)
			? (runControl.hostProgress?.message ?? '切替処理が進行中です…')
			: null
	);

	function onCollection(): void {
		if (buttons.collection?.kind === 'start') void runControl.startCollectionWithConfirm();
		else if (buttons.collection?.kind === 'stop') void runControl.stopCollectionWithConfirm();
	}

	function onService(): void {
		if (serviceButton.kind === 'stop') void runControl.switchToDesktop(SERVICE_STOP_CONFIRM_TEXT);
		else void runControl.switchToService(SERVICE_START_CONFIRM_TEXT);
	}
</script>

<div class="run-bar" data-testid="run-bar">
	<a
		class="run-state tone-{indicator.tone}"
		href={resolveAppPath('/status')}
		title={indicator.title}
		data-testid="run-bar-state"
	>
		<span class="run-icon" aria-hidden="true">{indicator.icon}</span>
		<span class="run-label">{indicator.label}</span>
	</a>

	{#if buttons.collection}
		<button
			type="button"
			class="run-button"
			class:danger={buttons.collection.kind === 'stop'}
			onclick={onCollection}
			disabled={buttons.collectionDisabled}
			data-testid="run-bar-collection"
		>
			{buttons.collection.label}
		</button>
	{/if}

	{#if showService}
		<button
			type="button"
			class="run-button run-service"
			class:danger={serviceButton.kind === 'stop'}
			onclick={onService}
			disabled={!serviceAllowed}
			title={serviceTitle}
			data-testid="run-bar-service"
		>
			{serviceButton.label}
		</button>
	{/if}

	{#if progressMessage}
		<span class="run-progress" aria-live="polite" title={progressMessage}>{progressMessage}</span>
	{/if}
</div>

<style>
	.run-bar {
		display: flex;
		align-items: center;
		gap: 0.4rem;
		flex: 0 1 auto;
		min-width: 0;
	}

	.run-state {
		display: inline-flex;
		align-items: center;
		gap: 0.3rem;
		padding: 0.2rem 0.55rem;
		border-radius: 999px;
		border: 1px solid var(--banto-border);
		color: var(--banto-text);
		font-size: 0.75rem;
		font-weight: 600;
		white-space: nowrap;
		text-decoration: none;
		min-width: 0;
	}

	.run-state:hover {
		background: color-mix(in srgb, var(--banto-primary) 8%, transparent);
	}

	.run-icon {
		flex-shrink: 0;
	}

	.run-label {
		overflow: hidden;
		text-overflow: ellipsis;
	}

	.tone-muted {
		color: var(--banto-text-muted);
	}

	.tone-warn {
		color: var(--banto-danger);
		border-color: color-mix(in srgb, var(--banto-danger) 40%, var(--banto-border));
		background: color-mix(in srgb, var(--banto-danger) 10%, var(--banto-surface));
	}

	.tone-bad {
		color: var(--banto-danger);
		border-color: var(--banto-danger);
		font-weight: 700;
	}

	.run-button {
		flex-shrink: 0;
		padding: 0.2rem 0.6rem;
		border-radius: var(--banto-radius);
		border: 1px solid var(--banto-border);
		background: none;
		color: var(--banto-text);
		font-size: 0.75rem;
		cursor: pointer;
		white-space: nowrap;
	}

	.run-button:hover:not(:disabled) {
		background: color-mix(in srgb, var(--banto-primary) 8%, transparent);
	}

	.run-button.danger {
		border-color: var(--banto-danger);
		color: var(--banto-danger);
	}

	.run-button:disabled {
		opacity: 0.5;
		cursor: not-allowed;
	}

	.run-progress {
		min-width: 0;
		max-width: 14rem;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: 0.75rem;
		color: var(--banto-text-muted);
	}

	/* 狭い画面: 状態は文字を畳んでアイコンだけ（title・読み上げは全文）、停止ボタンとアイコンは残す。
	   サービスの組と進行の文は畳む（状態画面に同じ操作と進行がある）。 */
	@media (max-width: 700px) {
		.run-label {
			position: absolute;
			width: 1px;
			height: 1px;
			overflow: hidden;
			clip-path: inset(50%);
		}

		.run-state {
			padding: 0.2rem 0.4rem;
		}

		.run-service,
		.run-progress {
			display: none;
		}
	}
</style>
