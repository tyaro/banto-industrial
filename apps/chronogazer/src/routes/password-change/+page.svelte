<script lang="ts">
	/**
	 * パスワードの変更が必要な人に出すのはこの画面だけで、できるのは変更とログアウトだけ。
	 * 出入りは `+page.ts` が決める。
	 */
	import { goto, refreshAll } from '$app/navigation';
	import { getAuthProvider, getSessionController, resolveSettled } from '@banto/admin-core';
	import { logoutAndLeave } from '#lib/banto/logout.svelte.js';
	import { notifyLogoutOutcome } from '#lib/banto/logoutNotice.js';
	import { isLeavingForLogin } from '#lib/banto/logout.svelte.js';
	import { isNavigationSettled } from '#lib/banto/navigationSettled.svelte.js';
	import { checkNewPassword, passwordChangeRequired } from '#lib/banto/passwordChange.js';
	import { resolveAppPath } from '#lib/navigation.js';
	import { toastStore } from '#lib/toast.svelte.js';

	let { data } = $props();

	const controller = getSessionController();

	let currentPassword = $state('');
	let newPassword = $state('');
	let newPasswordConfirm = $state('');
	let error: string | null = $state(null);
	let changing = $state(false);
	let loggingOut = $state(false);

	// フォームは、ガードが確かめたセッションのもの。別のセッションを確かめている間は
	// 出さない（入力した値を別のアカウントへ送らない。仮のパスワードが同じこともある）。
	const live = $derived(
		controller.snapshot.status === 'active' &&
			controller.snapshot.generation === data.sessionGeneration &&
			passwordChangeRequired(controller.snapshot.identity)
	);

	// この画面の下でセッションが動いた（終わった・別の人がログインした・印が外れた）ら、
	// ガードを走らせ直して行き先を決める。自分の変更とログアウトの間は自分で移る。
	let requestedFor = '';
	$effect(() => {
		const snapshot = controller.snapshot;
		if (live || changing || isLeavingForLogin() || !isNavigationSettled()) return;
		const key = `${snapshot.generation}:${passwordChangeRequired(snapshot.identity)}`;
		if (requestedFor !== key) {
			requestedFor = key;
			void refreshAll();
		}
	});

	function clearFields(): void {
		currentPassword = '';
		newPassword = '';
		newPasswordConfirm = '';
	}

	// 入力した値は、別のセッションへ持ち越さない。
	$effect(() => {
		if (live) return;
		clearFields();
		error = null;
	});

	let formEl: HTMLFormElement | undefined = $state();
	$effect(() => {
		formEl?.querySelector('input')?.focus();
	});

	async function submit(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (!live || changing) return;
		error = checkNewPassword(newPassword, newPasswordConfirm);
		if (error) return;
		const provider = getAuthProvider();
		if (!provider.changePassword) {
			error = 'この環境ではパスワード変更に対応していません。';
			return;
		}
		changing = true;
		// 応答を待つ間にセッションが別の人へ替わりうる。世代でなく持ち主で比べる
		// （デスクトップは自分の変更でも確かめ直しを挟み、世代が進む）。
		const owner = controller.snapshot.owner;
		try {
			let result;
			let failure: string | undefined;
			try {
				result = await provider.changePassword(currentPassword, newPassword, {
					expectRevision: data.credentialRevision
				});
				failure = result.error;
			} catch (err) {
				failure = err instanceof Error ? err.message : String(err);
			}
			// 返っても投げても、先に確かめ直す（サーバーでは済んで、応答だけ失うことがある）。
			const settled = await resolveSettled(controller, { cause: 'signal' });
			const { status, owner: ownerNow, identity } = settled.snapshot;
			if (
				// superseded は何も送っていない: 資格情報がフォームを出したときのものではない。
				result?.superseded ||
				settled.outcome !== 'confirmed' ||
				status !== 'active' ||
				ownerNow !== owner
			) {
				// 古い結果は出さず、行き先はガードに任せる。
				clearFields();
				error = null;
				await refreshAll();
			} else if (!passwordChangeRequired(identity)) {
				if (result?.success) toastStore.push('success', 'パスワードを変更しました');
				await goto(resolveAppPath('/'), { replaceState: true });
			} else {
				error = failure ?? 'パスワードの変更に失敗しました';
			}
		} finally {
			changing = false;
		}
	}

	async function logout(): Promise<void> {
		loggingOut = true;
		try {
			await logoutAndLeave(() => goto(resolveAppPath('/login')), { notify: notifyLogoutOutcome });
		} finally {
			loggingOut = false;
		}
	}
</script>

<div class="page">
	{#if live}
		<form bind:this={formEl} onsubmit={submit}>
			<h1>パスワードの変更</h1>
			<p class="note">続けるには、新しいパスワードを決めてください。</p>
			<p class="note">ユーザー名: <strong>{controller.snapshot.identity?.id}</strong></p>

			<label>
				今のパスワード
				<input type="password" bind:value={currentPassword} autocomplete="current-password" />
			</label>
			<label>
				新しいパスワード（8文字以上）
				<input type="password" bind:value={newPassword} autocomplete="new-password" />
			</label>
			<label>
				新しいパスワード（確認）
				<input type="password" bind:value={newPasswordConfirm} autocomplete="new-password" />
			</label>

			{#if error}
				<p class="error" role="alert">{error}</p>
			{/if}

			<button type="submit" disabled={changing || loggingOut}>パスワードを変更</button>
			<button type="button" class="secondary" onclick={logout} disabled={changing || loggingOut}>
				ログアウト
			</button>
		</form>
	{:else}
		<p class="note" role="status">確認しています…</p>
	{/if}
</div>

<style>
	.page {
		min-height: 100vh;
		display: grid;
		place-items: center;
	}

	form {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		width: 320px;
		padding: 2rem;
		background: var(--banto-surface);
		border: 1px solid var(--banto-border);
		border-radius: calc(var(--banto-radius) * 2);
		/* Glass preset (spec M12): no-op under standard (--banto-backdrop: none). */
		backdrop-filter: var(--banto-backdrop, none);
		-webkit-backdrop-filter: var(--banto-backdrop, none);
	}

	h1 {
		margin: 0;
		text-align: center;
		font-size: 1.5rem;
	}

	label {
		display: flex;
		flex-direction: column;
		gap: 0.3rem;
		font-size: 0.875rem;
		color: var(--banto-text-muted);
	}

	input {
		padding: 0.5rem 0.6rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: var(--banto-bg);
		color: var(--banto-text);
	}

	input:focus-visible {
		outline: none;
		box-shadow: var(--banto-focus-ring);
	}

	.error {
		margin: 0;
		text-align: center;
		color: var(--banto-danger);
		font-size: 0.8rem;
	}

	button {
		padding: 0.55rem;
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

	/* Glass preset accent (spec M12): the login button gets the accent
	   gradient; hover brightens it instead of swapping to the flat hover
	   color (a gradient has no single hover counterpart). */
	:global([data-banto-preset='glass']) button {
		background: var(--banto-accent-gradient);
	}

	:global([data-banto-preset='glass']) button:hover:not(:disabled) {
		background: var(--banto-accent-gradient);
		filter: brightness(1.08);
	}

	.note {
		margin: 0;
		text-align: center;
		color: var(--banto-text-muted);
		font-size: 0.875rem;
	}

	.note strong {
		color: var(--banto-text);
		overflow-wrap: anywhere;
	}

	/* 副操作（ログアウト）は塗らずに枠だけ。ガラスのプリセットでも同じ。 */
	button.secondary,
	:global([data-banto-preset='glass']) button.secondary {
		background: none;
		border: 1px solid var(--banto-border);
		color: var(--banto-text);
		font-weight: 400;
	}

	button.secondary:hover:not(:disabled),
	:global([data-banto-preset='glass']) button.secondary:hover:not(:disabled) {
		background: color-mix(in srgb, var(--banto-primary) 8%, transparent);
	}
</style>
