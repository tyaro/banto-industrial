/**
 * **サーバーがローカル管理モード（未ロックダウン）か**（Svelte 5 runes）。
 *
 * banto v3.0.0（ADR-0017）でローカル管理は grant のセッション（`kind === 'localAdmin'`）に
 * なったが、「サーバーがローカル管理中か」と「このタブがローカル管理の grant で操作しているか」は
 * 別の軸（2026-10-04 オーナー指示）:
 *
 * - **サーバーの状態**（このストア、`GET /api/local-admin/status` の `lockedDown`）は、
 *   ロックダウンの欄（設定の「セキュリティ」カテゴリ、`settings/+layout.ts` の可視判定と
 *   `guardCategory`、`SecuritySection.svelte`）と、ローカル管理を示す表示（`status/+page.svelte`）
 *   を出し分ける。**アカウントでログインしたままでもロックダウンできる**（初回セットアップで
 *   作った admin はそのままアカウントのセッションになり、ロックダウンにはまさにその admin が
 *   要る）。
 * - **セッションの種別**（`sessionStore.localAdminGrant`）は「誰として操作しているか」
 *   だけに使う。
 *
 * `lockedDown` が `null`（未取得・取得失敗）のときは `serverLocalAdmin` は false:
 * 「分からない」はロックダウン済みと同じ扱いで、欄を出さない側に倒す（v1 の
 * `shouldBypassLoginForLocalAdmin` と同じ安全側）。読み直すのは設定グループの
 * `+layout.ts` の load（毎回）と状態ページの表示時、ロックダウンの直後（`SecuritySection`）。
 */
import { fetchLocalAdminStatusOrNull } from './localAdmin';

class LocalAdminStateStore {
	/** `GET /api/local-admin/status` の `lockedDown`。`null` = 未取得・取得失敗。 */
	lockedDown: boolean | null = $state(null);

	/** サーバーがローカル管理モード（未ロックダウン）だと**確認できている**か。 */
	readonly serverLocalAdmin: boolean = $derived(this.lockedDown === false);

	/** サーバーに問い合わせて更新する。失敗は `null`（reject しない）。 */
	async refresh(signal?: AbortSignal): Promise<boolean | null> {
		const status = await fetchLocalAdminStatusOrNull(signal);
		this.lockedDown = status === null ? null : status.lockedDown;
		return this.lockedDown;
	}

	/** 自分の操作で状態が確定したとき（ロックダウン成功）に、問い合わせずに反映する。 */
	markLockedDown(): void {
		this.lockedDown = true;
	}
}

export const localAdminState = new LocalAdminStateStore();
