/**
 * 見張りの窓の別ウィンドウ化（#1281 PR2）: banto の `createPanelPopOut` に、Hub の Tauri の関数
 * （`invoke`・`listen`）を渡す薄い包み。動きは `@banto/admin-core` の `panelWindow.ts` と、
 * シェルの `banto-tauri-panel` plugin（apps/banto-hub/src-tauri）にある。判断と試験できる部分は
 * `#lib/watchPopOut.ts`。ブラウザでは `onPopOut` が `undefined`（dock は ⧉ を描かない）で、
 * `connect()` は何も登録しない。
 *
 * `@tauri-apps/api` はここだけで import する（ブラウザで import しても安全。呼ぶのは `isLocalShell()` の
 * ときだけ）。`isPoppedOut` は `createSubscriber` で `$derived`・`$effect` の依存になる。
 *
 * セッション（tyaro/banto#1128）: `session` に `setup.ts` の `sharePanelSession` の結果を渡す。pop-out の
 * たびに、その窓のための切符が URL の fragment で渡り、窓はこの文書からだけトークンを受け取る
 * （`#lib/banto/panelSession.ts`）。切符を作れない（`admit` が `undefined`）ときは窓を開かず `onError`。
 * 呼ぶのは `bantoReady` の後（root layout が待ってから画面を描く）。
 */
import { createSubscriber } from 'svelte/reactivity';
import { invoke } from '@tauri-apps/api/core';
import {
	createPanelPopOut,
	type PanelPopOut,
	type PanelPopOutOptions,
	type PanelWindowContent
} from '@banto/admin-core';
import { isLocalShell } from './hostSwitchShell';
import { getPanelSessionShare } from './setup';
import { panelPopOutLocalStorage, themeBackgroundHex } from '../watchPopOut';

export interface AppPanelPopOutOptions<C extends PanelWindowContent> extends Pick<
	PanelPopOutOptions<C>,
	'detach' | 'restore' | 'onError' | 'onListError'
> {
	/** 出した id を覚える localStorage のキー。`null` = 再起動をまたいで覚えない。 */
	storageKey: string | null;
}

export function createAppPanelPopOut<C extends PanelWindowContent>(
	options: AppPanelPopOutOptions<C>
): PanelPopOut<C> {
	const { storageKey, ...rest } = options;
	const popOut = createPanelPopOut<C>({
		isTauri: isLocalShell,
		invoke,
		// 窓の最初の色（ダークテーマで白く光らないように）。開くたびに今のテーマから読む。
		background: themeBackgroundHex,
		listen: async (event, cb) => (await import('@tauri-apps/api/event')).listen(event, cb),
		storage: storageKey === null ? undefined : panelPopOutLocalStorage(storageKey),
		session: getPanelSessionShare(),
		...rest
	});
	const track = createSubscriber((update) => popOut.subscribe(update));
	return {
		...popOut,
		isPoppedOut: (id) => {
			track();
			return popOut.isPoppedOut(id);
		}
	};
}
