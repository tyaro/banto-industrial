/**
 * 非同期の読みの「古い応答を捨てる」連番の道具（#1232 段 3c）。日報・月報・年報の画面が同じ形で
 * 使い、各画面に連番の扱いを写さない。`next()` で新しい読みの札を取り、完了時に `isCurrent` で
 * 自分が最新か確かめる。入力の変化・画面を離れるとき（`onDestroy`）は `invalidate()` で、
 * 進行中の読みの札をすべて無効にする（遅れて完了しても状態を書かない・遷移しない）。
 */
export interface RequestGuard {
	/** 新しい読みを始める。前の札はすべて無効になる。 */
	next(): number;
	/** `token` がまだ最新（無効にされていない）か。 */
	isCurrent(token: number): boolean;
	/** いま進行中の読みの札をすべて無効にする。 */
	invalidate(): void;
}

export function createRequestGuard(): RequestGuard {
	let seq = 0;
	return {
		next: () => ++seq,
		isCurrent: (token) => token === seq,
		invalidate: () => {
			seq++;
		}
	};
}
