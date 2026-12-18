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
