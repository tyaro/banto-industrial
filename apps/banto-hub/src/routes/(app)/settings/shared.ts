/**
 * 設定画面の section コンポーネント（AppearanceSection/AccountSection/
 * ConnectivitySection/DataSection/SecuritySection.svelte）が2つ以上から
 * 参照する非リアクティブな共有関数の置き場（#359 段階1、上流テンプレート
 * v1.6.0 の settings/shared.ts と同じ役割・同じファイル名）。1つの section
 * にしか要らないものはここに出さず、その section 自身に残す。
 *
 * リアクティブな共有 state（MQTT/gRPC 設定値・収集状態）は
 * `mqttSettingsStore.svelte.ts` / `grpcSettingsStore.svelte.ts` /
 * `hubStatusStore.svelte.ts` を参照。Svelte 5 の rune は `.svelte.ts` でしか
 * 使えないため、プレーン TS のこのファイルには置けない（テンプレートの
 * doc comment と同じ理由）。
 */
import { isProviderError } from '@banto/admin-core';
import { ConfigPackageImportError } from '#lib/banto/configPackageAdmin.js';

/**
 * 失敗を画面に出す文にする。`ProviderError` は validation の field_errors を優先し、構成パッケージの
 * 取り込みの失敗は、何が保存されたかの文に理由（`cause`）を続ける。
 */
export function errorMessage(err: unknown): string {
	if (err instanceof ConfigPackageImportError) {
		return err.cause === undefined ? err.message : `${err.message} ${errorMessage(err.cause)}`;
	}
	if (isProviderError(err)) {
		if (err.body.kind === 'validation' && err.body.field_errors.length > 0) {
			return err.body.field_errors.map((fe) => fe.message).join(' / ');
		}
		return err.message;
	}
	return err instanceof Error ? err.message : String(err);
}
