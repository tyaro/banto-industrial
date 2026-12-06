/**
 * 記録計の側のタグごとの積算の設定（#1306 段 2b ②）の API クライアント。
 * `tagThresholdsAdmin.ts` と同じ三環境分岐:
 *
 * - Tauri webview -> `invoke()` の `tag_integration_*` コマンド
 *   （`apps/chronogazer/src-tauri/src/lib.rs`）。
 * - LAN ブラウザ（組み込みサーバー） -> `/api/tag-integration[...]`
 *   （`apps/chronogazer/core/src/rest/tag_integration.rs`）。
 *
 * 積算の属性（率・リングカウンタ）はタグ定義ではなく記録計の設定（2026-12-06
 * オーナー決定）。**既定は設定なし**（行が無いタグは `kind: 'none'`・版 0）。
 * 設定は集計の読み出し（帳票など）だけが使い、収集には影響しない。保存は全項目
 * 置換・楽観ロック（`expectedRevision`、食い違いは `409` = `isRevisionConflict`）。
 */
import { httpRequest, invokeCommand } from './tagRegistryAdmin';
import { getBantoMode } from './setup';

export type IntegrationKind = 'none' | 'rate' | 'ringCounter';
export type RateUnit = 'perSecond' | 'perMinute' | 'perHour';

/** Mirrors `chronogazer_core::tag_integration::TagIntegration`. */
export interface TagIntegration {
	tagId: number;
	kind: IntegrationKind;
	/** リングカウンタの一周の大きさ（`ringCounter` のときだけ）。 */
	ringSize: number | null;
	/** 率の時間の単位（`rate` のときだけ）。 */
	rateUnit: RateUnit | null;
	/** 楽観ロックの版。設定の無い（一度も保存していない）タグは 0。 */
	revision: number;
}

/** Mirrors `chronogazer_core::tag_integration::TagIntegrationPayload`（全項目置換）。 */
export interface TagIntegrationInput {
	kind: IntegrationKind;
	ringSize: number | null;
	rateUnit: RateUnit | null;
	/** 編集を始めたときの `revision`（設定が無ければ 0）。省略すると版を確かめない。 */
	expectedRevision?: number;
}

export async function listTagIntegrations(): Promise<TagIntegration[]> {
	if (getBantoMode() === 'tauri') return invokeCommand<TagIntegration[]>('tag_integration_list');
	return httpRequest<TagIntegration[]>('/api/tag-integration', { method: 'GET' });
}

export async function getTagIntegration(tagId: number): Promise<TagIntegration> {
	if (getBantoMode() === 'tauri') {
		return invokeCommand<TagIntegration>('tag_integration_get', { tagId });
	}
	return httpRequest<TagIntegration>(`/api/tag-integration/${tagId}`, { method: 'GET' });
}

export async function updateTagIntegration(
	tagId: number,
	input: TagIntegrationInput
): Promise<TagIntegration> {
	if (getBantoMode() === 'tauri') {
		return invokeCommand<TagIntegration>('tag_integration_update', { tagId, input });
	}
	return httpRequest<TagIntegration>(`/api/tag-integration/${tagId}`, {
		method: 'PUT',
		body: input
	});
}
