import { error, redirect } from '@sveltejs/kit';
import { getSessionController, resolveSettled } from '@banto/admin-core';
import { isBantoReady } from '#lib/banto/setup.js';
import { deferUntilStarted } from '#lib/banto/startupGate.js';
import { SESSION_CHECK_FAILED_MESSAGE } from '#lib/banto/sessionGuard.js';
import { passwordChangeRequired } from '#lib/banto/passwordChange.js';
import { resolveAppPath } from '#lib/navigation.js';

// パスワードの変更が必要な人の画面。`(app)` の外なので、シェルも設定の読込みも始まらない。
// `(app)/+layout.ts` の逆で、確かめたセッションに印があるときだけ留まる。
export async function load() {
	deferUntilStarted(isBantoReady(), () => '起動中…');
	const result = await resolveSettled(getSessionController(), { cause: 'navigation' });
	// 確かめられないときはログアウトさせず、再試行できるエラー画面にする。
	if (result.outcome === 'unverified') error(503, SESSION_CHECK_FAILED_MESSAGE);
	const snapshot = result.snapshot;
	if (snapshot.status !== 'active') redirect(307, resolveAppPath('/login'));
	if (!passwordChangeRequired(snapshot.identity)) redirect(307, resolveAppPath('/'));
	// revision: ここで確かめた資格情報でだけ変更を送る。
	return { sessionGeneration: snapshot.generation, credentialRevision: result.ticket.revision };
}
