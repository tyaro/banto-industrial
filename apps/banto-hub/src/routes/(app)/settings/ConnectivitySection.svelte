<script lang="ts">
	import MqttDeletionPanel from './MqttDeletionPanel.svelte';
	import OpcUaCertificatesPanel from './OpcUaCertificatesPanel.svelte';
	import OpcUaConnectionLog from './OpcUaConnectionLog.svelte';
	/**
	 * 接続カテゴリ（MQTT 発行・gRPC）（#359 段階1、PR #371 の Copilot
	 * レビュー是正で段階2改修）。元 `+page.svelte` の「MQTT 発行」「gRPC」
	 * セクションから markup・state・関数を無改変で移した。いずれも admin
	 * 限定（T3/T4、設計 §5.3/§5.4）。
	 *
	 * MQTT/gRPC の設定値そのものは `mqttSettingsStore`/`grpcSettingsStore`
	 * （2つ以上の section から参照される state）に出した - DataSection の
	 * 構成パッケージ import 成功後、この section を経由せず直接
	 * `mqttSettingsStore.load()`/`grpcSettingsStore.load()` を呼んで最新値を
	 * 反映する（元 `+page.svelte` の `applyMqttSettings`/`applyGrpcSettings`
	 * 直接呼び出しと同じ挙動）。フォーム送信中フラグ・エラー文言・
	 * `password` 入力欄はこの section にしか要らないのでローカルのまま残す。
	 *
	 * 接続状態表示（MQTT の「接続中/未接続」ピル）は、この section が
	 * ローカルに5秒ポーリングしていた `mqttConnected` を廃止し、
	 * `hubStatusStore.mqttConnected` を直接読むように変えた
	 * （`hubStatusStore.svelte.ts` の doc comment参照）。ポーリング自体は
	 * `/settings/data` へ直接遷移してもこの section を経由せず動くよう
	 * `settings/+layout.svelte`（admin 限定という既存条件は同じ）へ引き上げ
	 * 済みなので、この section 側は保存直後の即時反映のためだけに
	 * `hubStatusStore.load()` を呼ぶ。
	 */
	import { ConfirmDialog } from '@banto/ui';
	import { resolveAppPath } from '#lib/navigation.js';
	import { isAdmin } from '#lib/permissions.js';
	import { sessionStore } from '#lib/session.svelte.js';
	import { saveMqttSettings } from '#lib/banto/mqttSettingsAdmin.js';
	import { saveGrpcSettings } from '#lib/banto/grpcSettingsAdmin.js';
	import {
		getOpcUaStatus,
		isOpcUaRevision,
		OpcUaSaveUnconfirmedError,
		OpcUaSettingsChangedError,
		OpcUaSettingsSession,
		type OpcUaSettings,
		type OpcUaStatus
	} from '#lib/banto/opcuaSettingsAdmin.js';
	import {
		isLanExposure,
		opcUaNextSavedDoubt,
		opcUaPlainLanNotice,
		opcUaSaveConfirmReasons,
		opcUaStatusPill,
		opcUaSwitchHint,
		validateOpcUaSettings,
		type OpcUaEndpoints,
		type OpcUaSavedDoubt
	} from '#lib/banto/opcuaSettingsForm.js';
	import { OpcUaStatusPoller } from '#lib/banto/opcuaStatusPoller.js';
	import { toastStore } from '#lib/toast.svelte.js';
	import { errorMessage } from './shared';
	import { mqttSettingsStore } from './mqttSettingsStore.svelte';
	import { grpcSettingsStore } from './grpcSettingsStore.svelte';
	import { hubStatusStore } from './hubStatusStore.svelte';

	const canManageMqtt = $derived(isAdmin(sessionStore.role));
	const canManageGrpc = $derived(isAdmin(sessionStore.role));
	const canManageOpcUa = $derived(isAdmin(sessionStore.role));

	const mqttQosOptions: { value: 0 | 1; label: string }[] = [
		{ value: 0, label: '0（At most once）' },
		{ value: 1, label: '1（At least once）' }
	];

	let mqttPassword = $state('');

	let mqttLoaded = $state(false);
	let mqttSaving = $state(false);
	let mqttError: string | null = $state(null);

	/** 保存直後の即時反映用（5秒ポーリング自体は `settings/+layout.svelte` が担う）。 */
	async function refreshHubStatus(): Promise<void> {
		try {
			await hubStatusStore.load();
		} catch {
			// 状態表示だけの補助情報 - 取得失敗はエラー表示せず黙って保持する。
		}
	}

	$effect(() => {
		if (!canManageMqtt) return;
		let cancelled = false;
		(async () => {
			try {
				await mqttSettingsStore.load();
			} catch (err) {
				if (!cancelled) mqttError = errorMessage(err);
			} finally {
				if (!cancelled) mqttLoaded = true;
			}
		})();
		return () => {
			cancelled = true;
		};
	});

	async function submitMqttSettings(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		mqttError = null;
		mqttSaving = true;
		try {
			const saved = await saveMqttSettings({
				enabled: mqttSettingsStore.enabled,
				host: mqttSettingsStore.host,
				port: mqttSettingsStore.port,
				clientId: mqttSettingsStore.clientId,
				username: mqttSettingsStore.username.trim() === '' ? null : mqttSettingsStore.username,
				password: mqttPassword,
				prefix: mqttSettingsStore.prefix,
				qos: mqttSettingsStore.qos,
				minIntervalMs: mqttSettingsStore.minIntervalMs
			});
			mqttSettingsStore.applyLoaded(saved);
			mqttPassword = '';
			toastStore.push('success', 'MQTT 設定を保存しました(即時適用されます)');
			await refreshHubStatus();
		} catch (err) {
			mqttError = errorMessage(err);
		} finally {
			mqttSaving = false;
		}
	}

	let grpcLoaded = $state(false);
	let grpcSaving = $state(false);
	let grpcError: string | null = $state(null);

	$effect(() => {
		if (!canManageGrpc) return;
		let cancelled = false;
		(async () => {
			try {
				await grpcSettingsStore.load();
			} catch (err) {
				if (!cancelled) grpcError = errorMessage(err);
			} finally {
				if (!cancelled) grpcLoaded = true;
			}
		})();
		return () => {
			cancelled = true;
		};
	});

	async function submitGrpcSettings(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		grpcError = null;
		grpcSaving = true;
		try {
			const saved = await saveGrpcSettings({
				enabled: grpcSettingsStore.enabled,
				bind: grpcSettingsStore.bind,
				port: grpcSettingsStore.port
			});
			grpcSettingsStore.applyLoaded(saved);
			toastStore.push('success', 'gRPC 設定を保存しました(即時適用されます)');
		} catch (err) {
			grpcError = errorMessage(err);
		} finally {
			grpcSaving = false;
		}
	}

	let opcUaLoaded = $state(false);
	let opcUaLoadFailed = $state(false);
	let opcUaSaving = $state(false);
	let opcUaReloading = $state(false);
	let opcUaError: string | null = $state(null);
	/** 読み直さないと次の保存ができないときの文。読み直すまで出す（#1017）。 */
	let opcUaReloadNotice: string | null = $state(null);
	/** 読んだ版を持つ。 */
	const opcUaSession = new OpcUaSettingsSession();
	let opcUaEnabled = $state(false);
	/** 保存済みの設定。警告と保存の前の確認が、入力と比べる。 */
	let opcUaSaved: OpcUaSettings | null = $state(null);
	/** `opcUaSaved` が古いかもしれないときの理由。読み直せたら消える。 */
	let opcUaDoubt: OpcUaSavedDoubt | null = $state(null);
	/** 確認を待っている保存。確認した値をそのまま送る。 */
	let opcUaPending: { input: OpcUaSettings; reasons: string[] } | null = $state(null);
	let opcUaBind = $state('127.0.0.1');
	let opcUaPort = $state(4840);
	let opcUaEndpointPath = $state('/');
	let opcUaNamespaceUri = $state('urn:banto:opcua:tags');
	let opcUaAdvertisedHost = $state('');
	// どの接続を受けるか（#1017）。
	let opcUaEndpoints: OpcUaEndpoints = $state({
		secureEndpoint: true,
		signOnlyEndpoint: false,
		plainEndpoint: false
	});
	let opcUaRequireApiKey = $state(false);
	const opcUaInput: OpcUaSettings = $derived({
		enabled: opcUaEnabled,
		bind: opcUaBind.trim(),
		port: opcUaPort,
		endpointPath: opcUaEndpointPath.trim(),
		namespaceUri: opcUaNamespaceUri.trim(),
		advertisedHost: opcUaAdvertisedHost.trim() || null,
		...opcUaEndpoints,
		requireApiKey: opcUaRequireApiKey
	});
	const opcUaLanWarning = $derived(
		opcUaSaved ? opcUaPlainLanNotice(opcUaSaved, opcUaInput, opcUaDoubt) : null
	);
	const opcUaHint = $derived(opcUaSaved ? opcUaSwitchHint(opcUaSaved, opcUaDoubt) : null);
	const opcUaLanExposure = $derived(isLanExposure(opcUaBind, opcUaAdvertisedHost));

	/*
	 * listener の状態（#634）。保存（PUT）は起動の完了を待たずに返るので、
	 * 起動中・起動済み・失敗（理由つき）・停止は `GET /api/opcua-status` で見る。
	 * 起動中のあいだだけ 1 秒ごとに読み直し、1 回の取得には 5 秒の期限を
	 * 付ける（取得が終わらずに「起動中…」で止まらない）。古い応答は捨てる。
	 * 詳細は `OpcUaStatusPoller`（`opcuaStatusPoller.ts`）。
	 */
	let opcUaStatus: OpcUaStatus | null = $state(null);
	let opcUaStatusError: string | null = $state(null);
	const opcUaPill = $derived(opcUaStatusPill(opcUaStatus));
	const opcUaPoller = new OpcUaStatusPoller({
		load: (signal) => getOpcUaStatus(signal),
		onStatus: (status) => {
			opcUaStatus = status;
			opcUaStatusError = null;
		},
		onError: (err) => {
			opcUaStatusError = errorMessage(err);
		}
	});

	function refreshOpcUaStatus(): Promise<void> {
		return opcUaPoller.refresh();
	}

	$effect(() => {
		if (!canManageOpcUa) return;
		void opcUaPoller.start();
		return () => opcUaPoller.stop();
	});

	$effect(() => {
		if (!canManageOpcUa) return;
		let cancelled = false;
		(async () => {
			try {
				const loaded = await opcUaSession.load();
				if (cancelled || !loaded) return;
				applyOpcUaSettings(loaded);
			} catch (err) {
				if (!cancelled) {
					opcUaLoadFailed = true;
					opcUaError = errorMessage(err);
				}
			} finally {
				if (!cancelled) opcUaLoaded = true;
			}
		})();
		return () => {
			cancelled = true;
		};
	});

	async function retryLoadOpcUaSettings(): Promise<void> {
		opcUaError = null;
		opcUaLoaded = false;
		try {
			const loaded = await opcUaSession.load();
			if (loaded) applyOpcUaSettings(loaded);
			opcUaLoadFailed = false;
		} catch (err) {
			opcUaError = errorMessage(err);
		} finally {
			opcUaLoaded = true;
		}
	}

	/** 保存を断られた・結果や版が確認できない後の読み直し。失敗したら入力も版もそのまま。 */
	async function reloadChangedOpcUaSettings(): Promise<void> {
		opcUaError = null;
		opcUaReloading = true;
		try {
			const loaded = await opcUaSession.load();
			if (loaded) {
				applyOpcUaSettings(loaded);
				opcUaReloadNotice = null;
			}
		} catch (err) {
			opcUaDoubt = opcUaNextSavedDoubt(opcUaDoubt, { type: 'loadFailed' });
			opcUaError = errorMessage(err);
		} finally {
			opcUaReloading = false;
		}
	}

	function applyOpcUaSettings(settings: OpcUaSettings): void {
		opcUaEnabled = settings.enabled;
		opcUaSaved = settings;
		opcUaDoubt = opcUaNextSavedDoubt(opcUaDoubt, { type: 'loaded' });
		opcUaBind = settings.bind;
		opcUaPort = settings.port;
		opcUaEndpointPath = settings.endpointPath;
		opcUaNamespaceUri = settings.namespaceUri;
		opcUaAdvertisedHost = settings.advertisedHost ?? '';
		opcUaEndpoints = {
			secureEndpoint: settings.secureEndpoint,
			signOnlyEndpoint: settings.signOnlyEndpoint,
			plainEndpoint: settings.plainEndpoint
		};
		opcUaRequireApiKey = settings.requireApiKey;
	}

	async function submitOpcUaSettings(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (opcUaPending || opcUaSaving || !opcUaSaved) return;
		opcUaError = null;
		const input = { ...opcUaInput };
		const validationError = validateOpcUaSettings(input);
		if (validationError) {
			opcUaError = validationError;
			return;
		}
		const reasons = opcUaSaveConfirmReasons(opcUaSaved, input);
		if (reasons.length > 0) opcUaPending = { input, reasons };
		else await saveOpcUa(input);
	}

	async function confirmOpcUaSave(): Promise<void> {
		const pending = opcUaPending;
		opcUaPending = null;
		if (pending) await saveOpcUa(pending.input);
	}

	async function saveOpcUa(input: OpcUaSettings): Promise<void> {
		opcUaSaving = true;
		try {
			const saved = await opcUaSession.save(input);
			if (!saved) return;
			if (isOpcUaRevision(saved.revision)) {
				applyOpcUaSettings(saved);
				opcUaReloadNotice = null;
				toastStore.push(
					'success',
					input.enabled
						? 'OPC UA 設定を保存しました。サーバーを起動しています'
						: 'OPC UA 設定を保存しました'
				);
			} else {
				// 応答の中身は当てにせず、入力は残す。
				opcUaSaved = input;
				opcUaReloadNotice =
					'保存しました。ただし、新しい版を確認できないため、続けて変更する前に読み直してください。';
			}
			await refreshOpcUaStatus();
		} catch (err) {
			opcUaDoubt = opcUaNextSavedDoubt(opcUaDoubt, {
				type: 'saveFailed',
				error: err,
				sent: input
			});
			if (err instanceof OpcUaSettingsChangedError || err instanceof OpcUaSaveUnconfirmedError) {
				opcUaReloadNotice = err.message;
			} else opcUaError = errorMessage(err);
		} finally {
			opcUaSaving = false;
		}
	}
</script>

{#if canManageMqtt}
	<section>
		<h2>
			MQTT 発行
			<span
				class="status-pill"
				class:ok={hubStatusStore.mqttConnected}
				class:bad={!hubStatusStore.mqttConnected}
			>
				{hubStatusStore.mqttConnected ? '接続中' : '未接続'}
			</span>
		</h2>
		{#if mqttLoaded}
			<form onsubmit={submitMqttSettings}>
				<label class="field checkbox">
					<input type="checkbox" bind:checked={mqttSettingsStore.enabled} />
					MQTT 発行を有効にする
				</label>

				<label class="field">
					ブローカーホスト
					<input type="text" bind:value={mqttSettingsStore.host} placeholder="例: 192.168.1.10" />
				</label>
				<label class="field">
					ポート
					<input type="number" min="1" max="65535" bind:value={mqttSettingsStore.port} />
				</label>
				<label class="field">
					クライアント ID
					<input type="text" bind:value={mqttSettingsStore.clientId} />
				</label>
				<label class="field">
					ユーザー名（任意）
					<input type="text" bind:value={mqttSettingsStore.username} autocomplete="off" />
				</label>
				<label class="field">
					パスワード（変更する場合のみ入力。空欄なら現在の値を維持）
					<input
						type="password"
						bind:value={mqttPassword}
						autocomplete="new-password"
						placeholder="変更しない場合は空欄のまま"
					/>
				</label>
				<label class="field">
					トピック prefix
					<input type="text" bind:value={mqttSettingsStore.prefix} />
				</label>

				<h3>QoS</h3>
				<div class="options" role="radiogroup" aria-label="MQTT QoS">
					{#each mqttQosOptions as option (option.value)}
						<label class:selected={mqttSettingsStore.qos === option.value}>
							<input
								type="radio"
								name="mqtt-qos"
								checked={mqttSettingsStore.qos === option.value}
								onchange={() => (mqttSettingsStore.qos = option.value)}
							/>
							{option.label}
						</label>
					{/each}
				</div>

				<label class="field">
					最短発行間隔（ミリ秒）
					<input type="number" min="0" bind:value={mqttSettingsStore.minIntervalMs} />
				</label>

				{#if mqttError}
					<p class="error">{mqttError}</p>
				{/if}

				<button type="submit" disabled={mqttSaving}>保存(即時適用)</button>
				<p class="note">
					トピックは <code>{'{prefix}/{connection}/{group}/{tag}'}</code> の形式で発行されます。パスワードは
					サーバーに平文で保存されます(閉域 LAN 前提)。
				</p>
			</form>
			<MqttDeletionPanel />
		{:else}
			<p class="note">読み込み中...</p>
		{/if}
	</section>
{/if}
{#if canManageGrpc}
	<section>
		<h2>
			gRPC
			<span
				class="status-pill"
				class:ok={grpcSettingsStore.enabled}
				class:bad={!grpcSettingsStore.enabled}
			>
				{grpcSettingsStore.enabled ? '有効' : '無効'}
			</span>
		</h2>
		{#if grpcLoaded}
			<form onsubmit={submitGrpcSettings}>
				<label class="field checkbox">
					<input type="checkbox" bind:checked={grpcSettingsStore.enabled} />
					gRPC サーバーを有効にする
				</label>

				<label class="field">
					Bind アドレス
					<input type="text" bind:value={grpcSettingsStore.bind} placeholder="127.0.0.1" />
				</label>
				<p class="note">
					127.0.0.1 = このPCのみ(既定・推奨) / 0.0.0.0 = 全インターフェース(非推奨: TLS が 無いため
					API キーが平文で LAN に流れます)。
				</p>

				<label class="field">
					ポート
					<input type="number" min="1" max="65535" bind:value={grpcSettingsStore.port} />
				</label>

				{#if grpcError}
					<p class="error">{grpcError}</p>
				{/if}

				<button type="submit" disabled={grpcSaving}>保存(即時適用)</button>
				<p class="note">
					REST/WebSocket とは別ポートで listen します(既定 50051)。無効化中はこのポートで一切 listen
					しません。
				</p>
			</form>
		{:else}
			<p class="note">読み込み中...</p>
		{/if}
	</section>
{/if}

{#if canManageOpcUa}
	<section>
		<h2>
			OPC UA
			<span
				class="status-pill"
				class:ok={opcUaPill.tone === 'ok'}
				class:bad={opcUaPill.tone === 'bad'}
				data-testid="opcua-status-pill"
			>
				{opcUaPill.label}
			</span>
		</h2>
		{#if opcUaStatus?.state === 'starting'}
			<p class="note" role="status">
				OPC UA サーバーを起動しています。初回は 10 秒ほどかかることがあります。
			</p>
		{:else if opcUaStatus?.state === 'running' && opcUaStatus.endpoint}
			<p class="note">エンドポイント: <code>{opcUaStatus.endpoint}</code></p>
		{:else if opcUaStatus?.state === 'failed'}
			<p class="error" role="alert">
				OPC UA サーバーを起動できませんでした: {opcUaStatus.error ?? '理由不明'}
				（設定を見直して保存し直すと、もう一度起動します）
			</p>
		{/if}
		{#if opcUaStatusError}
			<p class="error" role="alert">状態を読み取れませんでした: {opcUaStatusError}</p>
		{/if}
		{#if opcUaLoaded && opcUaLoadFailed}
			<p class="error" role="alert">{opcUaError}</p>
			<button type="button" onclick={retryLoadOpcUaSettings}>再読み込み</button>
		{:else if opcUaLoaded}
			<form onsubmit={submitOpcUaSettings}>
				<p class="note">
					上の表示はサーバーの実際の状態です。保存済みの設定:
					{opcUaSaved?.enabled ? '有効' : '無効'}
					{#if opcUaDoubt}
						（前に読んだ内容。今の設定と違うことがあります）
					{/if}
				</p>
				<fieldset class="opcua-fields" disabled={opcUaSaving || opcUaReloading}>
					<label class="field checkbox">
						<input type="checkbox" bind:checked={opcUaEnabled} />
						OPC UA サーバーを有効にする
					</label>
					<label class="field">
						Bind アドレス
						<input type="text" bind:value={opcUaBind} placeholder="127.0.0.1" required />
					</label>
					<label class="field">
						ポート
						<input type="number" min="1" max="65535" step="1" bind:value={opcUaPort} required />
					</label>
					<label class="field">
						エンドポイントパス
						<input type="text" bind:value={opcUaEndpointPath} placeholder="/" required />
					</label>
					<label class="field">
						Namespace URI
						<input
							type="text"
							bind:value={opcUaNamespaceUri}
							placeholder="urn:banto:opcua:tags"
							required
						/>
					</label>
					<label class="field">
						公開ホスト（任意）
						<input
							type="text"
							bind:value={opcUaAdvertisedHost}
							placeholder="例: hub.example.local"
						/>
					</label>
					<div class="endpoints" role="group" aria-labelledby="opcua-endpoints-title">
						<h3 id="opcua-endpoints-title">受ける接続</h3>
						<label class="field checkbox">
							<input
								type="checkbox"
								checked={opcUaEndpoints.secureEndpoint}
								aria-describedby="opcua-secure-note"
								onchange={(event) => {
									opcUaEndpoints.secureEndpoint = event.currentTarget.checked;
									if (!opcUaEndpoints.secureEndpoint) opcUaEndpoints.signOnlyEndpoint = false;
								}}
							/>
							暗号化した接続を受ける（推奨）
						</label>
						<p class="note" id="opcua-secure-note">
							どちらの側も相手の証明書を信頼するまでつながりません。相手から 1
							度つなぐと、断られて下の「相手の証明書」の「確認待ち」に出るので、そこで信頼します。
						</p>
						<label class="field checkbox">
							<input
								type="checkbox"
								bind:checked={opcUaEndpoints.signOnlyEndpoint}
								disabled={!opcUaEndpoints.secureEndpoint}
								aria-describedby="opcua-sign-note"
							/>
							署名だけの接続も受ける
						</label>
						<p class="note" id="opcua-sign-note">
							値は暗号化されません。暗号化した接続を受けるときだけ選べます。
						</p>
						<label class="field checkbox">
							<input
								type="checkbox"
								bind:checked={opcUaEndpoints.plainEndpoint}
								aria-describedby="opcua-plain-note"
							/>
							平文・匿名の接続を受ける
						</label>
						<p class="note" id="opcua-plain-note">
							認証も暗号化もありません。相手の証明書の信頼では止められません。
						</p>
						<!-- 一緒に選べない組み合わせでも無効にしない。保存済みがその組み合わせのとき、どちらも外せるように。 -->
						<label class="field checkbox">
							<input
								type="checkbox"
								bind:checked={opcUaRequireApiKey}
								aria-describedby="opcua-api-key-note"
							/>
							API キーを求める
						</label>
						<p class="note" id="opcua-api-key-note">
							暗号化した接続と署名だけの接続に効きます。平文の接続とは一緒に選べません。相手の利用者名にキーの名前、パスワードにキーの文字列を入れます。キーは「<a
								href={resolveAppPath('/api-keys')}
							>
								API キー
							</a>」の画面で発行します（スコープのある旧い方式のキーは使えません）。求めないときは、証明書を信頼した相手がキー無しで読めます。その場合も、送られてきたキーが違えば断ります。
						</p>
					</div>
				</fieldset>
				<p class="note">
					0.0.0.0 または :: で待ち受ける場合は、クライアントが接続するホスト名または IP
					アドレスを入力してください。ポートや URL は不要です。
				</p>
				{#if !opcUaLanExposure}
					<p class="note">この PC からのみ接続できます。</p>
				{/if}
				{#if opcUaLanWarning}
					<p class="error" role="alert">{opcUaLanWarning}</p>
				{/if}
				{#if opcUaHint}
					<p class="note">{opcUaHint}</p>
				{/if}
				{#if opcUaReloadNotice}
					<p class="error" role="alert">{opcUaReloadNotice}</p>
					<button
						type="button"
						disabled={opcUaSaving || opcUaReloading}
						onclick={reloadChangedOpcUaSettings}
					>
						最新の設定を読み直す
					</button>
				{/if}
				{#if opcUaError}
					<p class="error" role="alert">{opcUaError}</p>
				{/if}
				<button
					type="submit"
					disabled={opcUaSaving || opcUaReloading || opcUaReloadNotice !== null}
				>
					保存(即時適用)
				</button>
				{#if opcUaSaved?.enabled}
					<p class="note">
						内容を変えて保存するとサーバーが起動し直し、つながっている相手は一度切れます。
					</p>
				{/if}
			</form>
			<ConfirmDialog
				open={opcUaPending !== null}
				title="OPC UA の設定を保存しますか？"
				message={opcUaPending?.reasons.join('\n\n') ?? ''}
				danger
				confirmLabel="保存する"
				cancelLabel="キャンセル"
				oncancel={() => (opcUaPending = null)}
				onconfirm={() => void confirmOpcUaSave()}
			/>
		{:else}
			<p class="note">読み込み中...</p>
		{/if}
		<OpcUaCertificatesPanel
			saved={opcUaSaved}
			doubt={opcUaDoubt}
			onchanged={() => void refreshOpcUaStatus()}
		/>
		<OpcUaConnectionLog />
	</section>
{/if}

<style>
	/* 通信中に入力を止めるためだけの囲み。枠と余白を持たせない。 */
	.opcua-fields {
		display: contents;
	}

	/* 長い文が狭い画面で横にはみ出さないようにする。 */
	.endpoints {
		min-width: 0;
		overflow-wrap: anywhere;
	}

	/* 説明は上の選択肢のものと分かる間隔にする。 */
	.endpoints .note {
		margin: 0.2rem 0 0.9rem;
	}

	.status-pill {
		font-size: 0.7rem;
		font-weight: 600;
		padding: 0.15rem 0.55rem;
		border-radius: 999px;
	}

	.status-pill.ok {
		color: var(--banto-success, #1a7f37);
		background: color-mix(in srgb, var(--banto-success, #1a7f37) 15%, transparent);
	}

	.status-pill.bad {
		color: var(--banto-text-muted);
		background: color-mix(in srgb, var(--banto-text-muted) 15%, transparent);
	}

	.note code {
		background: var(--banto-bg);
		border: 1px solid var(--banto-border);
		border-radius: 4px;
		padding: 0.05rem 0.3rem;
		font-size: 0.75rem;
	}
</style>
