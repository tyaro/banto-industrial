/** トレンドのメモ（#1323）。REST と Tauri は同じ型・権限・版を使う。 */
import { httpRequest, invokeCommand } from './tagRegistryAdmin';
import { getBantoMode } from './setup';

export interface TrendNote {
	id: string;
	revision: number;
	tagId: number;
	tagName: string;
	timeMs: number;
	endMs: number | null;
	value: number | null;
	text: string;
	/** 初版の作成者名。旧形式で不明の場合は null。 */
	creator: string | null;
	/** この版を記録した人。変更権限はサーバーが初版の書き手を基に判定する。 */
	author: string;
	recordedAtMs: number;
	voided: boolean;
	canEdit: boolean;
}

export interface NoteQuery {
	fromMs: number;
	toMs: number;
	tagIds: number[];
	includeVoided?: boolean;
	/** 出力時は取消済みを含めず、先頭 500 件より先も取得する。 */
	forOutput?: boolean;
}

export interface NoteList {
	notes: TrendNote[];
	more: boolean;
	canCreate: boolean;
}

export interface NoteCreate {
	requestId: string;
	tagId: number;
	timeMs: number;
	endMs?: number | null;
	value?: number | null;
	text: string;
}

export interface NoteVoid {
	requestId: string;
	baseRevision: number;
}

export interface NoteEdit extends NoteVoid {
	text: string;
}

const base = '/api/trend-notes';

/** 一覧に取消済みを残しながら、グラフの有効なメモにも 1 ページ分を確保する。 */
export async function loadPanelNotes(query: Omit<NoteQuery, 'includeVoided'>): Promise<NoteList> {
	const all = await trendNotes.list({ ...query, includeVoided: true });
	if (!all.more || !all.notes.some((n) => n.voided)) return all;

	// 2 回の照会の間に取り消されたメモを印に戻さない。有効な版は後の応答だけを使う。
	const active = await trendNotes.list({ ...query, includeVoided: false });
	const ids = new Set(active.notes.map((n) => n.id));
	const cancelled = all.notes.filter((n) => n.voided && !ids.has(n.id));
	const notes = [...active.notes, ...cancelled].sort((a, b) => b.timeMs - a.timeMs);
	return { notes, more: true, canCreate: active.canCreate };
}

export const trendNotes = {
	async list(query: NoteQuery): Promise<NoteList> {
		if (getBantoMode() === 'tauri') return invokeCommand<NoteList>('trend_notes_list', { query });
		return httpRequest<NoteList>(base + '/query', { method: 'POST', body: query });
	},
	async history(id: string): Promise<TrendNote[]> {
		if (getBantoMode() === 'tauri')
			return invokeCommand<TrendNote[]>('trend_notes_history', { id });
		return httpRequest<TrendNote[]>(`${base}/${encodeURIComponent(id)}/history`, { method: 'GET' });
	},
	async create(input: NoteCreate): Promise<TrendNote> {
		if (getBantoMode() === 'tauri')
			return invokeCommand<TrendNote>('trend_notes_create', { input });
		return httpRequest<TrendNote>(base, { method: 'POST', body: input });
	},
	async edit(id: string, input: NoteEdit): Promise<TrendNote> {
		if (getBantoMode() === 'tauri')
			return invokeCommand<TrendNote>('trend_notes_edit', { id, input });
		return httpRequest<TrendNote>(`${base}/${encodeURIComponent(id)}`, {
			method: 'PUT',
			body: input
		});
	},
	async void(id: string, input: NoteVoid): Promise<TrendNote> {
		if (getBantoMode() === 'tauri')
			return invokeCommand<TrendNote>('trend_notes_void', { id, input });
		return httpRequest<TrendNote>(`${base}/${encodeURIComponent(id)}/void`, {
			method: 'POST',
			body: input
		});
	}
};
