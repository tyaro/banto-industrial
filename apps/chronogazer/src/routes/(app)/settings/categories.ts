/**
 * 設定カテゴリの単一情報源（#359 chronogazer 分）。route の `path` とナビ用
 * ラベルをここに1本化し、次から参照する:
 * - `+layout.ts`（現在のセッションで見えるカテゴリだけに絞り込み、
 *   `categories` として返す）。
 * - `+layout.svelte`（絞り込み済みのカテゴリからナビを描画する）。
 * - `+page.ts`（`/settings` を `categories[0].path` へ redirect する）。
 * - 各カテゴリ自身の `+page.ts`（`guardCategory` 参照）。
 *
 * banto-hub（#371、`apps/banto-hub/src/routes/(app)/settings/categories.ts`）
 * と同じ役割・ファイル名・実装。chronogazer も paraglide を使っていないため
 * `labelKey` ではなく日本語の `label` を直接持たせている。
 */
import { redirect } from '@sveltejs/kit';
import { resolveAppPath, type AppPath } from '#lib/navigation.js';

export type SettingsCategoryId =
	'appearance' | 'account' | 'connectivity' | 'data' | 'security' | 'collect' | 'reports' | 'mode';

export interface SettingsCategory {
	id: SettingsCategoryId;
	path: AppPath;
	label: string;
}

/** 表示され得る全カテゴリ（ナビ順）。`+layout.ts` がこれを現在のセッションで見える subset に絞り込む。 */
export const SETTINGS_CATEGORIES: SettingsCategory[] = [
	{ id: 'appearance', path: '/settings/appearance', label: '外観' },
	{ id: 'account', path: '/settings/account', label: 'アカウント' },
	{ id: 'connectivity', path: '/settings/connectivity', label: '接続' },
	{ id: 'data', path: '/settings/data', label: 'データ' },
	{ id: 'security', path: '/settings/security', label: 'セキュリティ' },
	// #383 段階2b / R1-C（C-3b）: 収集ランタイムの状態と操作。ナビの最後に足す
	// （既存カテゴリの順序は変えない）。**admin 限定ではない** -
	// 状態の読み取りは viewer 以上なので、操作を出さないだけで閲覧はできる
	// （`+layout.ts` の `visible.collect` とその doc 参照）。
	{ id: 'collect', path: '/settings/collect', label: '収集' },
	// #1628: 帳票の 1 日の始まり。読むのは全ロールなので、admin 限定の「データ」には置かない。
	{ id: 'reports', path: '/settings/reports', label: '帳票' },
	// #623 PR-4: 設定モード ⇔ 運用モードの切り替え（Tauri のデスクトップの窓・admin だけ）。
	{ id: 'mode', path: '/settings/mode', label: '運用モード' }
];

/**
 * 各カテゴリ自身の `+page.ts` から呼ぶガード: `+layout.ts` が計算した
 * 可視カテゴリに `id` が含まれていなければ、先頭の可視カテゴリへ
 * redirect する（権限の無いカテゴリへの直接 URL アクセス対策）。
 */
export function guardCategory(categories: SettingsCategory[], id: SettingsCategoryId): void {
	if (categories.some((category) => category.id === id)) return;
	const first = categories[0];
	if (first) redirect(307, resolveAppPath(first.path));
}
