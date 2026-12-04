/**
 * ドックの枠の配置を利用者ごとに保存する口（#1253。純粋なキーと読み込みは `dockLayout.ts`）。
 * ページの名前でキーを分ける（もとは `/monitor` と `/tags` が使った。#1255 段階 ③で `/monitor` は消えた）。
 *
 * 保存そのものは banto の `@banto/dock-svelte` の `createDockLayoutStore` に任せる（tyaro/banto#791 の口。
 * それまで持っていた写し＝自前の保存の口と、`layoutSnapshot()` を `$effect` で読む配線
 * `dockLayoutPersist.svelte.ts` は消した）。部品の `onLayoutCommit` が「保存してよい配置が確定した」
 * ときだけ知らせるので、ドラッグの途中や広い ⇄ 狭いの切り替えの途中の配置は保存しない。
 * ここに残るのは Hub の決めごとだけ:
 *
 * - **キーと持ち主**（互換は保たない方針）: provider は `hub.dock.v2.<page>`（サーバーの保存値は従来と同じ）、
 *   localStorage の写しは banto の `scope` に任せて `banto.dock.v2.<page>:<持ち主>`（`dockLayoutKeys` が返すのは
 *   素の `banto.dock.v2.<page>`）。旧い写し `banto.dock.v2.<page>.<持ち主>` は読まない・移さない
 *   （最初の 1 回だけ既定で描き、サーバーの値を読んで以後は新しい写しを使う）。持ち主が確かめられない
 *   （`scope.owner` が `null`）ときは写しを使わない。
 * - **持ち主の照合**: `scope: currentSessionScope()`・`isCurrent: isCurrentSessionScope`（`@banto/admin-core`、
 *   世代と持ち主）を banto の口へ渡す。作った後にセッションが替わっていたら、読んだ値も書き込みも
 *   写しの書き込みも捨てる（別の利用者へログインし直したタブで、前の利用者の配置を使わない・書かない）。
 * - **保存値の外形の検証**は `parseStoredDockLayout`（`validate`）。中身は部品の `restoreLayout` が照らす。
 * - 「既定に戻す」は既定の配置を利用者の変更として書く（`reset: 'save'`。前と同じ）。
 * - 書き込みは最後の報告から 500ms 後に 1 回（banto の既定）。失敗しても再送しない（次の確定が次の書き込み）。
 *
 * 配線（`ThreePaneDock`）: `createThreePaneLayoutTarget(dock, () => threePane)` を `dock` に渡し、
 * `initialLayout={target.initialLayout}`・`onLayoutCommit={store.commit}`、枠のマウント後に
 * `target.attach(onRestore の status)` → `store.load()`、ページを離れるときに `store.dispose()`。
 * 低い画面でログを帯で始める補正は `beforeBaseline`（`dockLogBand.svelte.ts`）。
 *
 * banto v11（tyaro/banto#1118）: 読み込みの失敗（provider が投げる・get が reject）のとき `load()` は表示・写し・
 * 基準・待っている書き込みに触らない（今の表示を残す）。ここでも**既定に戻さない**。`onLoadError` で知らせるだけ。
 * `userWinsOverLoad: true` は、`/tags` が読み込み中も配置を操作できる画面なので、答えが届く前の利用者の変更を
 * 遅れて来た答えで巻き戻さず、利用者の配置を残して書くため。
 */
import {
	currentSessionScope,
	isCurrentSessionScope,
	type SessionScope,
	type UiSettingsProvider
} from '@banto/admin-core';
import {
	createDockLayoutStore,
	type DockLayoutStore,
	type ThreePaneLayoutTarget
} from '@banto/dock-svelte';
import { getUiSettings } from './banto/setup';
import { dockLayoutKeys, parseStoredDockLayout } from './dockLayout';

export interface HubDockLayoutStoreOptions {
	/** `createThreePaneLayoutTarget` の戻り値。 */
	target: ThreePaneLayoutTarget;
	/** 部品が既定を入れた直後、基準を取る直前（banto の `beforeBaseline`）。 */
	beforeBaseline?: () => void;
	/** 既定は `getUiSettings()`（Hub のサーバー、利用者ごと）。 */
	provider?: () => UiSettingsProvider;
	/** 既定は `globalThis.localStorage`（banto の口が決める）。 */
	storage?: Storage | null;
	/** 作った時点のセッション。既定は `currentSessionScope()`（試験で差し替える）。 */
	scope?: SessionScope;
	/** `scope` がまだ今のセッションか。既定は `isCurrentSessionScope`（試験で差し替える）。 */
	isCurrent?: (scope: SessionScope) => boolean;
	/** 読み込みの失敗を 1 回だけ知らせる（今の表示は残る。既定に戻さない）。 */
	onLoadError?: (error: unknown) => void;
}

/** `/tags` などのページの配置の保存（上の doc）。コンポーネントの初期化中に作る。 */
export function createHubDockLayoutStore(
	page: string,
	options: HubDockLayoutStoreOptions
): DockLayoutStore {
	const keys = dockLayoutKeys(page);
	return createDockLayoutStore({
		dock: options.target,
		settingKey: keys.setting,
		provider: options.provider ?? getUiSettings,
		defaultLayout: () => options.target.defaultLayout,
		storageKey: keys.local,
		scope: options.scope ?? currentSessionScope(),
		isCurrent: options.isCurrent ?? isCurrentSessionScope,
		...(options.storage !== undefined ? { storage: options.storage } : {}),
		userWinsOverLoad: true,
		...(options.onLoadError ? { onLoadError: options.onLoadError } : {}),
		validate: (json) => (parseStoredDockLayout(json) === undefined ? null : json),
		...(options.beforeBaseline ? { beforeBaseline: options.beforeBaseline } : {})
	});
}
