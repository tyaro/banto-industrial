import { isDemoBuild } from '#lib/banto/environment.js';
import { runWithLimit } from '#lib/banto/pollLimits.js';
import { trendNotes, type TrendNote } from '#lib/banto/trendNotes.js';

const batchSize = 16;
const maxOutput = 5000;
// サーバー側の読み取り上限 5 秒に通信・応答処理の時間を加える。
const batchTimeoutMs = 10_000;

export class NoteOutputError extends Error {}

/** 出力は表示上限で欠けた一覧を使わない。範囲の右端は含まない。 */
export async function loadOutputNotes(
	tagIds: readonly number[],
	fromMs: number,
	toExclusiveMs: number
): Promise<TrendNote[]> {
	if (isDemoBuild()) return [];
	const ids = [...new Set(tagIds)];
	const start = Math.ceil(fromMs);
	const end = Math.ceil(toExclusiveMs);
	if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end))
		throw new NoteOutputError('メモの出力期間を確認してください。');
	if (end <= start) return [];
	const notes: TrendNote[] = [];
	for (let i = 0; i < ids.length; i += batchSize) {
		const batch = ids.slice(i, i + batchSize);
		const outcome = await runWithLimit(
			() =>
				trendNotes.list({
					tagIds: batch,
					fromMs: start,
					toMs: end - 1,
					includeVoided: false,
					forOutput: true
				}),
			batchTimeoutMs
		);
		if (outcome.kind === 'timedOut')
			throw new NoteOutputError(
				'メモの取得がタイムアウトしました。時間をおいて、もう一度お試しください。'
			);
		if (outcome.kind === 'failed') throw outcome.error;
		const response = outcome.value;
		if (response.more || notes.length + response.notes.length > maxOutput)
			throw new NoteOutputError(
				'出力できるメモは 5000 件までです。出力期間を短くするか、タグを絞ってください。'
			);
		// 一覧は各メモの最新版だけを返す。期間が左端に掛かるものも含める。
		for (const note of response.notes) {
			if (!note.voided && note.timeMs < end && (note.endMs ?? note.timeMs) >= start)
				notes.push(note);
		}
	}
	return notes.sort((a, b) => a.timeMs - b.timeMs || a.tagId - b.tagId || a.id.localeCompare(b.id));
}

export function noteOutputMessage(error: unknown): string {
	return error instanceof NoteOutputError
		? error.message
		: 'メモの取得に失敗しました。時間をおいて、もう一度お試しください。';
}
