/**
 * 手動書き込みの「いま送っている・最後の結果」を、パネルの寿命から切り離して持つ（#1280 PR2）。
 *
 * 画面幅が変わると右ペインとドロワーでパネルが作り直される。送信中の POST は続くので、
 * `sending`・`outcome` をコンポーネントの中に持つと、監査 ID や「結果不明」の注意が消え、
 * 新しいパネルが二重に書き込めてしまう。モジュールの `$state` に置いて、どちらのインスタンスも読む。
 */
import type { WriteOutcome } from '#lib/banto/tagWrite.js';

export interface TagWriteSession {
	tagId: number | null;
	sending: boolean;
	outcome: WriteOutcome | null;
}

export const tagWriteSession: TagWriteSession = $state({
	tagId: null,
	sending: false,
	outcome: null
});

/** 送信を始める。同じタグが送信中なら false（二重送信の防止）。 */
export function beginTagWrite(tagId: number): boolean {
	if (tagWriteSession.sending) return false;
	tagWriteSession.tagId = tagId;
	tagWriteSession.sending = true;
	tagWriteSession.outcome = null;
	return true;
}

/** 送信を終える。結果があれば記録する（コンポーネントが消えていても残る）。 */
export function finishTagWrite(tagId: number, outcome?: WriteOutcome | null): void {
	if (tagWriteSession.tagId === tagId) {
		if (outcome !== undefined) tagWriteSession.outcome = outcome;
		tagWriteSession.sending = false;
	}
}

/** 結果だけを書き換える（送信中のままでもよい）。 */
export function setTagWriteOutcome(tagId: number, outcome: WriteOutcome | null): void {
	if (outcome === null && tagWriteSession.tagId !== tagId) return;
	tagWriteSession.tagId = tagId;
	tagWriteSession.outcome = outcome;
}

/** 別のタグを選んだとき: 送信中でなく、別のタグのものなら結果を捨てる。 */
export function clearOtherTagOutcome(tagId: number): void {
	if (!tagWriteSession.sending && tagWriteSession.tagId !== tagId) {
		tagWriteSession.tagId = null;
		tagWriteSession.outcome = null;
	}
}

export function isSendingTag(tagId: number): boolean {
	return tagWriteSession.sending && tagWriteSession.tagId === tagId;
}

export function resetTagWriteSession(): void {
	tagWriteSession.tagId = null;
	tagWriteSession.sending = false;
	tagWriteSession.outcome = null;
}
