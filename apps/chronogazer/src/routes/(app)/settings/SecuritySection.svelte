<script lang="ts">
	/**
	 * セキュリティカテゴリ（認証＝ログイン不要モード）（#359 chronogazer 分）。
	 * 元 `+page.svelte` の「認証」セクションから markup・state・関数を
	 * 無改変で移した。`tauri && canManageAuthMode()`（`shared.ts` 参照）
	 * のときだけ表示。
	 *
	 * `disabledDraft`/`disabledRoleDraft` は `authSettingsStore.value`
	 * （初回ロードは `settings/+layout.svelte` に集約済み、Account/
	 * Connectivity と共有）が変わるたびに同期する - 元 `+page.svelte` の
	 * `applyAuthSettingsToDrafts` が page-level effect（初回ロード）と
	 * `saveAuthSettings` の両方から呼ばれていたのと同じタイミングを
	 * `$effect` で再現する。
	 *
	 * `authSettingsStore.error`（初回ロード失敗時のメッセージ）をそのまま
	 * 表示する - 元 `+page.svelte` の page-level effect が失敗したときの
	 * `authError` 表示と同じ見た目（`authSettingsStore.svelte.ts` の doc
	 * comment参照）。保存操作自体の失敗は従来どおりトーストのみ。
	 *
	 * #392 B2-2: サービスの host（`chronogazer-server`）の HTTP の画面（`server`
	 * モード、admin）では、ログイン不要モードは読むだけ（REST では変えられない - それは
	 * デスクトップの窓のセッションを作り直す仕組み）にし、代わりにこの PC からの接続
	 * （`auth.local_grant`: off / viewer / editor / admin）を出す。変えられるのは
	 * `settingsEditableHere`（この PC から開いた画面）のときだけ。保存すると発行済みの
	 * `localDesktop` のトークン（この画面のセッションを含みうる）が失効するので、
	 * 保存の後は `refreshAll()` で確定し直す（入れなくなればログイン画面へ）。
	 */
	import { refreshAll } from '$app/navigation';
	import { getBantoMode, isTauri } from '#lib/banto/setup.js';
	import { getHostInfo, settingsEditableHere } from '#lib/banto/hostInfo.js';
	import { isAdmin } from '#lib/permissions.js';
	import { sessionStore } from '#lib/session.svelte.js';
	import { toastStore } from '#lib/toast.svelte.js';
	import {
		applyAuthSettings,
		applyLocalGrant,
		type AuthDisabledRole,
		type LocalGrantSetting
	} from '#lib/banto/authAdmin.js';
	import { UnsavedChangesNotice } from '@banto/forms';
	import { guardUnsavedChanges, UNSAVED_DISCARD, UNSAVED_NOTICE } from '#lib/unsavedChanges.js';
	import { authSettingsStore } from './authSettingsStore.svelte';
	import { userSource, readUserSource } from '#lib/banto/identity.svelte.js';
	import { UserManagementNotice } from '@banto/ui';
	import { canManageAuthMode, errorMessage } from './shared';

	const tauri = isTauri();
	const server = getBantoMode() === 'server';

	const localGrantOptions: { value: LocalGrantSetting; label: string }[] = [
		{ value: 'off', label: '使わない（ログインが必要）' },
		{ value: 'viewer', label: '閲覧者' },
		{ value: 'editor', label: '編集者' },
		{ value: 'admin', label: '管理者' }
	];
	let localGrantDraft = $state<LocalGrantSetting>('off');
	let applyingLocalGrant = $state(false);
	let restEditable = $state(false);

	$effect(() => {
		const next = authSettingsStore.value?.localGrant;
		if (next) localGrantDraft = next;
	});

	$effect(() => {
		if (!server) return;
		void (async () => {
			try {
				const host = await getHostInfo();
				restEditable = settingsEditableHere(host.hostKind, window.location.hostname);
			} catch {
				restEditable = false;
			}
		})();
	});

	const localGrantDirty = $derived(
		authSettingsStore.value?.localGrant !== undefined &&
			localGrantDraft !== authSettingsStore.value.localGrant
	);
	const localGrantGuard = guardUnsavedChanges({
		isDirty: () => server && localGrantDirty,
		isSaving: () => applyingLocalGrant
	});

	async function saveLocalGrant(): Promise<void> {
		if (
			localGrantDraft !== 'off' &&
			!window.confirm(
				'この PC で動いているプログラムは、ログインなしでこの権限の操作ができるようになります。この PC を完全に信頼できる場合のみ続行してください。'
			)
		) {
			return;
		}
		applyingLocalGrant = true;
		try {
			authSettingsStore.apply(await applyLocalGrant(localGrantDraft));
			toastStore.push('success', 'この PC からの接続の設定を更新しました');
			applyingLocalGrant = false;
			// 値が変わると発行済みの `localDesktop` のトークン（この画面のものも）が失効
			// するので、ガードから確定し直す（SecuritySection の上の保存と同じ形）。
			await refreshAll();
		} catch (err) {
			toastStore.push('error', errorMessage(err));
		} finally {
			applyingLocalGrant = false;
		}
	}

	const authDisabledRoleOptions: { value: AuthDisabledRole; label: string }[] = [
		{ value: 'admin', label: '管理者' },
		{ value: 'editor', label: '編集者' },
		{ value: 'viewer', label: '閲覧者' }
	];

	let disabledDraft = $state(false);
	let disabledRoleDraft = $state<AuthDisabledRole>('admin');
	let applyingAuth = $state(false);
	let username = $state('');
	let password = $state('');
	const needsAdmin = $derived(userSource.mode === 'joined' && !disabledDraft);

	// banto #214（admin-template と同じ）: 未保存の確認。保存済みの値
	// （`authSettingsStore.value`）と下書きが違えば未保存。保存が成功すると
	// 値が更新されて偽に戻り、失敗なら両方そのままで未保存の表示が残る。
	const dirty = $derived.by(() => {
		const value = authSettingsStore.value;
		return (
			value !== null &&
			(disabledDraft !== value.disabled || disabledRoleDraft !== value.disabledRole)
		);
	});
	const guard = guardUnsavedChanges({ isDirty: () => dirty, isSaving: () => applyingAuth });

	/** 保存済みの認証設定へ下書きを戻す（「変更を取り消す」）。 */
	function resetDraftsToSaved(): void {
		username = '';
		password = '';
		const value = authSettingsStore.value;
		if (!value) return;
		disabledDraft = value.disabled;
		disabledRoleDraft = value.disabledRole;
	}

	$effect(() => {
		const next = authSettingsStore.value;
		if (!next) return;
		disabledDraft = next.disabled;
		disabledRoleDraft = next.disabledRole;
	});

	// ESCAPE HATCH (spec M11, mirrors `auth_config_apply`'s Rust doc comment):
	// while login-not-required mode is CURRENTLY on, any role may still call
	// this - otherwise a synthetic session below `admin` (e.g. a kiosk set to
	// `viewer`) could never turn auth back on.
	const canManage = $derived(canManageAuthMode());

	async function saveAuthSettings(): Promise<void> {
		if (
			disabledDraft &&
			!window.confirm(
				'ログイン不要モードを有効にすると、この端末を開いた人は誰でもログインなしで操作できるようになります。この端末を完全に信頼できる場合のみ続行してください。'
			)
		) {
			return;
		}

		applyingAuth = true;
		try {
			const saved = applyAuthSettings(
				disabledDraft,
				disabledRoleDraft,
				needsAdmin ? { username, password } : undefined
			);
			password = '';
			const next = await saved;
			authSettingsStore.apply(next);
			// banto v2.0.0（#260、S-94/S-96/S-99）: Rust はこの適用の中でデスクトップの
			// セッションそのものを付け替え、セッションの `seq` を進める（ON にすると
			// Account -> Local(役割)、ON のまま役割を変えると Local の役割変更、OFF に
			// すると Local を終了）。画面の側は何も書かない: `sessionStore` の
			// identity・役割・`authDisabled` は SessionController の確定からの
			// `$derived`（`authDisabled` は `auth_resolve` の `kind === 'local'`）で、
			// この適用の答えから代入すると古い答えが書き戻しうる（S-61）。
			// `refreshAll()`（banto v4.0.0 で `invalidateAll()` から置き換え）で load をすべて走らせ直す:
			// - `(app)/+layout.ts` の `resolveSettled` が確定し直す。provider は
			//   この `seq` の前進を観測していないので最初の答えは捨てられ、
			//   追いつき（S-84）の後の答えで確定する。OFF にして Local が終わって
			//   いれば `none` で /login へ移る。
			// - `settings/+layout.ts`（`await parent()` の後に評価）がカテゴリと
			//   ESCAPE HATCH（`canManageAuthMode()`）を確定した役割・`authDisabled`
			//   から計算し直す。この画面が非可視になれば `security/+page.ts` の
			//   `guardCategory` が先頭カテゴリへ送る（PR #372 の空ページ対策）。
			// admin-template の `SecuritySection.svelte` と同じ形（PR1a の移行措置の
			// 説明を v2 の形に戻した）。
			// トーストは load の再実行の前に出す（admin-template と同じ順）。後だと、
			// OFF でログイン画面へ移った後に出る・確認できないとき最大 10 秒遅れる。
			toastStore.push('success', '認証設定を更新しました');
			// banto #214（admin-template と同じ）: 保存は済んだので、未保存の状態を
			// `refreshAll()` の前に消す。`refreshAll()` の `guardCategory` による
			// 遷移（セキュリティが見えなくなったとき）も `beforeNavigate` を通るので、
			// 未保存のまま残すと確認が出てしまう。
			resetDraftsToSaved();
			applyingAuth = false;
			await refreshAll();
		} catch (err) {
			// 排他違反（LANアクセス有効中の有効化など）はサーバ側の日本語メッセージ
			// (kind: 'other') をそのままトーストに出す（spec M11）。
			toastStore.push('error', errorMessage(err));
		} finally {
			applyingAuth = false;
		}
	}
</script>

{#if userSource.management}
	<section>
		<h2>共通認証</h2>
		<UserManagementNotice management={userSource.management} />
		{#if server}
			<p>共通認証への参加はサービスを停止し、管理者が join-identity を実行します。</p>
		{/if}
	</section>
{:else if userSource.mode === 'error'}
	<p class="error">利用者の管理先を確認できませんでした。</p>
	<button type="button" onclick={readUserSource}>再試行</button>
{/if}

{#if server && isAdmin(sessionStore.role) && authSettingsStore.value?.localGrantSupported}
	<section>
		<h2>この PC からの接続</h2>
		<p class="note">
			サービスを動かしているこの PC
			の画面（http://127.0.0.1:&lt;ポート&gt;/）から、ログインなしで入るときの権限です。LAN
			の他の端末には効きません。
		</p>

		{#if restEditable}
			<div class="server-fields">
				<label class="field">
					ログインなしで入るときの権限
					<select bind:value={localGrantDraft} data-testid="local-grant-select">
						{#each localGrantOptions as option (option.value)}
							<option value={option.value}>{option.label}</option>
						{/each}
					</select>
				</label>
			</div>

			<div class="save-row">
				<button type="button" onclick={saveLocalGrant} disabled={applyingLocalGrant}>
					保存して適用
				</button>
				{#if localGrantDirty}
					<button
						type="button"
						onclick={() => {
							if (authSettingsStore.value?.localGrant)
								localGrantDraft = authSettingsStore.value.localGrant;
						}}
						disabled={applyingLocalGrant}
					>
						{UNSAVED_DISCARD}
					</button>
				{/if}
				<UnsavedChangesNotice pending={localGrantGuard.pending} label={UNSAVED_NOTICE} />
			</div>
		{:else}
			<p class="status">
				現在の設定: <strong>
					{localGrantOptions.find((option) => option.value === authSettingsStore.value?.localGrant)
						?.label ?? '—'}
				</strong>
			</p>
			<p class="note">この設定は、サービスを動かしている PC から開いた画面でだけ変更できます。</p>
		{/if}

		{#if authSettingsStore.value?.disabled}
			<p class="note" data-testid="local-grant-no-login-note">
				いまはログインなしの設定のため、この PC
				からは誰でもログインなしの権限で入れます。ここで保存した権限が効くのは、サービスを止めて
				{#if userSource.mode === 'joined'}
					<code>chronogazer-server join-identity</code> で Banto Hub の管理者を確認し、ログイン必須にした後からです。
				{:else if userSource.mode === 'local'}
					<code>chronogazer-server create-admin --username &lt;名前&gt;</code>
					で最初の管理者を作った後（ログイン必須になった後）からです。
				{:else}
					ログイン必須にした後からです。
				{/if}
			</p>
		{/if}

		{#if authSettingsStore.value?.localGrantRestartRequired}
			<p class="note">
				保存した権限で入れるのは、サービスを次に起動したときからです（「使わない」にするのはすぐ効きます）。
			</p>
		{/if}

		{#if authSettingsStore.error}
			<p class="error">{authSettingsStore.error}</p>
		{/if}

		<p class="status">
			ログイン不要モード: <strong>
				{authSettingsStore.value?.disabled ? '有効' : '無効'}
			</strong>（ここからは変更できません）
		</p>
	</section>
{/if}

{#if tauri && canManage}
	<section>
		<h2>認証</h2>

		<label class="toggle">
			<input
				type="checkbox"
				bind:checked={disabledDraft}
				onchange={() => {
					password = '';
				}}
			/>
			ログイン不要モードを有効にする
		</label>

		<div class="server-fields">
			<label class="field">
				起動時のロール
				<select bind:value={disabledRoleDraft} disabled={!disabledDraft}>
					{#each authDisabledRoleOptions as option (option.value)}
						<option value={option.value}>{option.label}</option>
					{/each}
				</select>
			</label>
		</div>

		{#if needsAdmin}
			<div class="server-fields">
				<p>
					保存のたびに Banto Hub
					でこのアプリの管理者としてログインできるか確認します。パスワードは保存しません。
				</p>
				<label class="field">
					管理者のユーザー名<input type="text" bind:value={username} autocomplete="username" />
				</label>
				<label class="field">
					管理者のパスワード<input
						type="password"
						bind:value={password}
						autocomplete="current-password"
					/>
				</label>
			</div>
		{/if}
		<div class="save-row">
			<button
				type="button"
				onclick={saveAuthSettings}
				disabled={applyingAuth ||
					userSource.mode === 'loading' ||
					userSource.mode === 'error' ||
					(needsAdmin && (!username || !password))}
			>
				保存して適用
			</button>
			{#if dirty}
				<button type="button" onclick={resetDraftsToSaved} disabled={applyingAuth}>
					{UNSAVED_DISCARD}
				</button>
			{/if}
			<UnsavedChangesNotice pending={guard.pending} label={UNSAVED_NOTICE} />
		</div>

		{#if authSettingsStore.error}
			<p class="error">{authSettingsStore.error}</p>
		{/if}

		{#if authSettingsStore.value}
			<p class="status">
				状態: <strong>
					{authSettingsStore.value.disabled
						? '有効（ログイン画面なし）'
						: '無効（通常のログインが必要）'}
				</strong>
			</p>
		{/if}

		<p class="note warning">
			この端末を完全に信頼できる場合のみ有効化してください。
			{#if userSource.management}共通認証への参加中は、この PC 以外からの接続は受け付けません。{:else}LANアクセスは閲覧公開を有効にした場合のみ併用できます。{/if}
		</p>
	</section>
{/if}

<style>
	.note.warning {
		color: var(--banto-danger);
	}
</style>
