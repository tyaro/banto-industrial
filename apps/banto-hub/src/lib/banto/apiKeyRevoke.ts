/**
 * API キーの失効・削除の、確認の文と結果の文（画面は `api-keys/+page.svelte`）。
 *
 * OPC UA で使われていたキーの失効は、OPC UA を起動し直して全部の接続を切る（#1017、
 * docs/hub/opcua-security-design.md §3.3）。止まったまま・途中のことがあるので、結果は
 * すぐ消えるトーストでなく画面に残す。
 */
import type { ApiKeySummary, RevokedApiKey } from './apiKeysAdmin';
import { restartNotice, type CertificateNotice } from './opcuaCertificatesAdmin';

const OPCUA_PLACE = '「設定 → 接続」の OPC UA';

export interface KeyOperation {
	kind: 'revoke' | 'delete';
	/** 確認を開いたときの対象。 */
	key: Pick<ApiKeySummary, 'id' | 'name' | 'prefix'>;
}

export function keyConfirm({ kind, key }: KeyOperation): {
	title: string;
	message: string;
	confirmLabel: string;
} {
	if (kind === 'revoke') {
		return {
			title: `${key.name} を失効させますか？`,
			message:
				'このキーは使えなくなり、元に戻せません。\n\nOPC UA で使われているキーなら、OPC UA の全部の接続がいったん切れます（ほかの相手も含みます）。',
			confirmLabel: '失効させる'
		};
	}
	return {
		title: '失効済みのキーを削除しますか？',
		message: `${key.name}（${key.prefix}）を削除します。削除すると同じ名前で発行し直せます。書込み監査にはキーの名前とプレフィックスが残ります。\n\n通常は、失効したときに OPC UA の接続は切れています。まだ切れていなかった場合は、削除したときに OPC UA の全部の接続がいったん切れます。削除の結果には切断の結果が出ないので、${OPCUA_PLACE} の状態と監査ログで確かめてください。`,
		confirmLabel: '削除する'
	};
}

/** 失効した後に画面へ残す文。OPC UA に影響が無い（`null`・項目の無い古い Hub）なら `null`。 */
export function revokedNotice(
	name: string,
	restart: RevokedApiKey['opcuaRestart']
): CertificateNotice | null {
	if (!restart) return null;
	const notice = restartNotice(restart, '失効は済みましたが', OPCUA_PLACE);
	const lines = [`${name} を失効しました。`, ...notice.lines];
	if (restart.result === 'running') {
		lines.push('ほかの相手のつなぎ直しは受け付けています。');
	} else if (restart.result !== 'failed' && restart.result !== 'not_running') {
		lines.push('接続の切断が終わったかは、まだ確かめていません。');
	}
	return { ...notice, lines };
}

/** 失効の応答が失敗か、得られなかったとき。応答だけが失われ、失効が済んでいることもある。 */
export function revokeFailedNotice(name: string, detail: string): CertificateNotice {
	return {
		tone: 'error',
		lines: [
			`${name} の失効を確認できませんでした: ${detail}`,
			`一覧の状態を確かめてください。失効済みになっていて、OPC UA で使っていたキーなら、${OPCUA_PLACE} の状態も確かめてください。`
		]
	};
}
