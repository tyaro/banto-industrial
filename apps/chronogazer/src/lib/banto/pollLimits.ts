/**
 * 上限付きの往復と、ポーリングの世代・連続失敗の数え方（純関数）。
 *
 * 収集の状態のポーリング（`collectAdmin.ts`・`valuesPoller.svelte.ts` ほか）が使う。
 */

/**
 * 飛行中だったポーリングの応答を今も適用してよいか（純関数）。
 *
 * ポーリング同士は直列化できても、**明示操作（接続・切断・一覧更新など）
 * との競合は残る**: 接続の前に飛ばしたポーリングが `connect()` の応答より
 * 後に着くと、新しい状態を古い状態で上書きしてしまう。明示操作の結果を
 * 反映するたびに進める番号を送信前に覚えておき、**着いたときに番号が
 * 変わっていたら捨てる**。
 */
export function isPollResultFresh(sentAtSeq: number, currentSeq: number): boolean {
	return sentAtSeq === currentSeq;
}

/**
 * 停止・再開を跨いだポーリングの世代が今も現役か（純関数）。
 *
 * `isPollResultFresh` が潰すのは**明示操作との競合**、こちらが潰すのは
 * **停止と再開の競合**: タブを隠した瞬間に飛んでいた要求が再表示後に解決
 * すると、停止したはずのループが次のタイマを張り、`startPolling()` の新しい
 * ループと**二重に回り続ける**。停止のたびに進む世代番号を送信時に覚えて
 * おき、**応答の適用と次回の予約の両方**をこれで守る。
 */
export function isPollGenerationCurrent(sentAtGeneration: number, current: number): boolean {
	return sentAtGeneration === current;
}

/**
 * 上限付きで 1 回走らせた往復の結末（[`runWithLimit`]）。
 *
 * `failed`（相手がエラーを返した／届かなかった）と `timedOut`（上限まで何も
 * 返ってこなかった）を**別の値**にしているのは、呼び出し側の次の一手が違う
 * ため: `failed` は「失敗した」と言い切ってよいが、`timedOut` は
 * **こちらが待つのをやめただけ**で、相手の処理は続いているかもしれない。
 *
 * `failed` が `error` を運ぶのは、明示操作が既存のエラー文言
 * （`errorMessage()`）をそのまま出せるようにするため。購読ポーリングは
 * 文言を使わないので、[`readSubscriptionWithLimit`] が落として渡す。
 */
export type RunWithLimitOutcome<T> =
	{ kind: 'ok'; value: T } | { kind: 'failed'; error: unknown } | { kind: 'timedOut' };

/**
 * 画面→アプリの往復を 1 回だけ走らせ、**上限を過ぎたら打ち切る**（レビュー
 * P2-3 で購読ポーリング用に作ったものを、明示操作にも使えるよう一般化）。
 *
 * 往復そのものを引数に取るので、`vi.useFakeTimers()` と「解決しない
 * Promise」だけでテストできる（即座に reject するモックでは、この欠陥は
 * 再現できない）。
 *
 * 打ち切りは 2 段構え:
 * 1. `AbortSignal` を往復に渡す（REST 経路は実際にソケットを畳む）。
 * 2. **試行ごとの「打ち切り済み」フラグ**。Tauri の `invoke` は中断できない
 *    ので、遅れて解決した応答が `ok` に化けないようここで止める - 通すと
 *    呼び出し側が「最新の状態を取得できた」と記録し、嘘の表示が新鮮扱いに
 *    戻る。
 *
 * **打ち切ってもアプリ側の処理は止まらない**: `abort` で畳めるのはこちらの
 * `fetch` だけで、axum のハンドラも Tauri のコマンドも走り続ける。呼び出し側
 * に渡した `signal` は「もう採用しない」という合図でもあるので、**遅れて解決
 * した応答で画面を書き換える前に `signal.aborted` を見ること**。
 */
export async function runWithLimit<T>(
	run: (signal: AbortSignal) => Promise<T>,
	timeoutMs: number
): Promise<RunWithLimitOutcome<T>> {
	const controller = new AbortController();
	/** この試行はもう打ち切った（以後の解決は採用しない）。 */
	let abandoned = false;
	let timer: ReturnType<typeof setTimeout> | null = null;

	const expiry = new Promise<RunWithLimitOutcome<T>>((resolve) => {
		timer = setTimeout(() => {
			abandoned = true;
			controller.abort();
			resolve({ kind: 'timedOut' });
		}, timeoutMs);
	});

	const attempt = run(controller.signal).then(
		(value): RunWithLimitOutcome<T> => (abandoned ? { kind: 'timedOut' } : { kind: 'ok', value }),
		(error): RunWithLimitOutcome<T> =>
			abandoned ? { kind: 'timedOut' } : { kind: 'failed', error }
	);

	try {
		return await Promise.race([attempt, expiry]);
	} finally {
		if (timer !== null) clearTimeout(timer);
	}
}

/**
 * 連続失敗回数の遷移（純関数）。**成功で 0 に戻す**のが要点 - 復帰したら
 * 1 回の成功で通常表示に戻る。
 */
export function nextPollFailureCount(current: number, outcome: 'ok' | 'failed'): number {
	return outcome === 'ok' ? 0 : current + 1;
}
