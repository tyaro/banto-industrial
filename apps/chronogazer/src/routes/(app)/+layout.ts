// banto v3.0.0 の admin-template
// `apps/admin-template/src/routes/(app)/+layout.ts` を写した（v3.0.1 の #321 で
// 起動待ちの延期に差し替え）（v3 移行、I2b で
// 閲覧公開の `grantFallback` を戻した - 2026-10-04 オーナー決定で ChronoGazer
// でも閲覧公開を使う）。
// chronogazer 固有の差: 確定した `none` の資格情報なしの口は `grantFallback` を
// 直接呼ばず、`enterCredentiallessGrant`（`localDesktop` → `publicViewer` の順。
// #392 B2-2、`#lib/banto/grantPolicy.ts`）。エラー画面の本文は i18n ではなく
// `SESSION_CHECK_FAILED_MESSAGE`（日本語）。ロケールの同期
// （`syncLocaleFromProvider`）は無い。`base` は使わない（ChronoGazer は
// ルート直下に配信する）。
import { error, redirect } from '@sveltejs/kit';
import { getAuthProvider, getSessionController, resolveSettled } from '@banto/admin-core';
import { enterCredentiallessGrant } from '#lib/banto/grantPolicy.js';
import { isBantoReady } from '#lib/banto/setup.js';
import { deferUntilStarted } from '#lib/banto/startupGate.js';
import { SESSION_CHECK_FAILED_MESSAGE } from '#lib/banto/sessionGuard.js';

// 延期の 503 の本文（エラー画面は出さずスプラッシュが出るので実際には見えない）。
const STARTING_MESSAGE = '起動中…';
import { passwordChangeRequired } from '#lib/banto/passwordChange.js';
import { settings } from '#lib/settings.svelte.js';
import { publicNavItems, resolveAppPath } from '#lib/navigation.js';

// Auth guard for the whole (app) group (spec §8.1), banto Issue #260 (design
// §6.1, v2.0.0): the session is confirmed by the SessionController - the
// only writer of "who is signed in" (ADR-0016). This load's only side
// effects are the controller's confirmation and, for a confirmed `none`,
// the grant policy's issuance (ADR-0017); it writes no store (`sessionStore`
// is derived from `controller.snapshot`). Runs only after provider
// selection/detection (spec §11.1's three-way environment probe) has
// finished - but never WAITS for it (banto #321): while startup is still
// running the guard throws the startup deferral (`startupGate.ts`) before
// touching any provider or the session, so the root layout can show the
// startup splash ("起動中…" -> "サーバーに接続できません" + 再接続, #286) and
// re-run this load once startup has finished. Awaiting `bantoReady` here
// kept the first load - and with it the whole screen - blank while the
// server was unreachable. The child loads all `await parent()`, so none of
// them (and no protected component) runs before this guard has passed.
//
// - `resolveSettled()` asks again after `superseded` and returns only
//   `confirmed` or `unverified` (I-16). `unverified` - the server could not
//   verify the session (banto #204: a 500 / unreachable, Tauri's
//   `auth_resolve` hitting a DB error), or it kept changing, or the 10 s
//   deadline passed - is the retryable error page (`routes/+error.svelte`):
//   nothing is cleared, the stored token (Remember me included) is kept, and
//   "再試行" re-runs this load (S-36/S-60: after a switch of user it is NOT
//   left automatically).
// - viewer-public-plan §3.1-6 (ADR-0012): a CONFIRMED `none` goes through
//   `grantFallback(..., { kind: 'publicViewer' })` - when `server.viewerPublic`
//   is ON (`status()`'s `grants.publicViewer`) it enters the `publicViewer`
//   grant (`enterGrant('publicViewer')`): the fixed-identity
//   `{id:'public',role:'viewer'}` session bound to this confirmation's ticket
//   (S-42/S-52) and confirms it. Its result is handled the same way:
//   `unverified` is the error page, not /login (S-66); only a confirmed
//   `none` goes to /login. Only the HTTP provider implements `status()`'s
//   `grants` and `enterGrant()`; Tauri goes straight to /login.
// - #392 B2-2: before the public viewer, the `localDesktop` grant (this PC's
//   connection to the service, `chronogazer-server`) is tried first -
//   `enterCredentiallessGrant` chains the two `grantFallback`s
//   (`#lib/banto/grantPolicy.ts`). After a logout the tab is on /login, which
//   this guard does not cover, so it is not re-entered automatically there
//   (2026-10-14 owner decision 3: /login offers「この PC として続ける」).
export async function load({ url }) {
	deferUntilStarted(isBantoReady(), () => STARTING_MESSAGE);
	const controller = getSessionController();
	let result = await resolveSettled(controller, { cause: 'navigation' });
	if (result.outcome === 'unverified') sessionCheckFailed();
	if (result.snapshot.status === 'none') {
		result = await enterCredentiallessGrant(controller, getAuthProvider(), result.ticket);
		if (result.outcome === 'unverified') sessionCheckFailed();
		if (result.snapshot.status !== 'active') redirect(307, resolveAppPath('/login'));
	}
	const snapshot = result.snapshot;

	// パスワードを変えるまでは、`(app)` の画面を出さず、設定の読込みも始めない
	// （サーバーも断る）。`routes/password-change` はこのグループの外。
	if (passwordChangeRequired(snapshot.identity)) redirect(307, resolveAppPath('/password-change'));

	// viewer-public-plan §3.1-6: a public-viewer session may only browse the
	// nav allowlist (`navigation.ts`'s `NavItem.publicViewer`) - RBAC's
	// `viewer` role remains the real data-access boundary (ADR-0012 §帰結),
	// this only keeps the SCREEN a bookmarked/typed URL lands on inside the
	// allowed area, same intent as `users/+page.ts`'s own role redirect but
	// applied to every path under (app) at once.
	// banto v4.0.0（#325）: `url.pathname` carries the base path, so compare it
	// with each entry resolved the same way (`resolveAppPath`). ChronoGazer has
	// no base path today, but the form is the template's: SvelteKit 3's
	// `resolve('')` is `base + '/'`, not `base`, so stripping that prefix (what
	// `sv migrate` turns a "strip `base`" step into) also strips the leading
	// `/` of the remainder - nothing matches and every screen bounces to the
	// first entry, a redirect loop on that entry itself. `guard.test.ts` pins
	// this down.
	if (snapshot.kind === 'publicViewer') {
		const allowed = publicNavItems().some((item) => {
			const itemPath = resolveAppPath(item.path);
			return url.pathname === itemPath || url.pathname.startsWith(itemPath + '/');
		});
		if (!allowed) {
			const firstPublicNavItem = publicNavItems()[0];
			if (firstPublicNavItem) redirect(307, resolveAppPath(firstPublicNavItem.path));
		}
	}

	// M12: now that the session is confirmed, pull theme settings from the
	// UiSettingsProvider (settings DB) - a value saved from another
	// client/session beats this tab's localStorage cache. Fire-and-forget:
	// navigation must not wait on (or fail with) a settings read. The read can
	// outlive this session (a login in another tab, a logout), so it is told
	// whether the generation THIS load confirmed is still live (#1215) and
	// drops its response otherwise. The same controller backs the Tauri path.
	const confirmedGeneration = snapshot.generation;
	void settings.syncFromProvider(() => controller.snapshot.generation === confirmedGeneration);

	// The generation THIS load confirmed (I-16) - never a `snapshot.generation`
	// read now: after the awaits above another session may already have been
	// confirmed (e.g. a login in another tab during the settings sync), and
	// `+layout.svelte` renders the page only while it is still the live
	// generation (the generation gate) and re-runs the loads when it is not
	// (wiring ①).
	return { sessionGeneration: snapshot.generation };
}

/** The retryable error page (banto #204): the session could not be verified. */
function sessionCheckFailed(): never {
	error(503, SESSION_CHECK_FAILED_MESSAGE);
}
