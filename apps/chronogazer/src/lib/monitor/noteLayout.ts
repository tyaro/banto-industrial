import type { TimeRange } from '@banto-industrial/trend';
import type { TrendNote } from '#lib/banto/trendNotes.js';

export type NoteMode = 'full' | 'compact' | 'hidden';
export type PickTime = (ms: number, values: (number | null)[]) => void;

interface Marker {
	x: number;
	y: number;
	left: number;
	top: number;
	width: number;
	notes: TrendNote[];
}

// 範囲と重なる期間メモは左端でもたどれる。取消済みは履歴一覧だけで扱う。
export function visibleNotes(notes: TrendNote[], range: TimeRange) {
	return notes.filter((n) => n.timeMs < range.endMs && (n.endMs ?? n.timeMs) >= range.startMs);
}

// 描画域の端で折り返した後の矩形を使う。縮尺が変われば毎回元の各点から組み直す。
export function layoutNotes(
	notes: TrendNote[],
	tagIds: number[],
	range: TimeRange,
	width: number,
	height: number,
	mode: NoteMode,
	yAt: (penIndex: number, value: number | null) => number
) {
	const markers: Marker[] = [];
	if (mode === 'hidden' || width <= 0 || height <= 0 || range.endMs <= range.startMs)
		return markers;
	const w = Math.min(width, mode === 'compact' ? 28 : 128);
	for (const n of visibleNotes(notes, range)) {
		const index = tagIds.indexOf(n.tagId);
		if (n.voided || index < 0) continue;
		const x = Math.max(0, ((n.timeMs - range.startMs) / (range.endMs - range.startMs)) * width);
		const y = Math.max(0, Math.min(height, yAt(index, n.value)));
		const left = Math.max(0, Math.min(x - w / 2, width - w));
		const top = Math.max(0, Math.min(y < 38 ? y + 5 : y - 34, height - 28));
		const group = markers.find(
			(m) => Math.abs(m.left - left) < w + 4 && Math.abs(m.top - top) < 32
		);
		if (group) group.notes.push(n);
		else markers.push({ x, y, left, top, width: w, notes: [n] });
	}
	return markers;
}

// randomUUID は HTTPS とループバック限定。LAN の HTTP でも使える乱数から UUID v4 を作る。
export function operationId() {
	const bytes = crypto.getRandomValues(new Uint8Array(16));
	bytes[6] = (bytes[6] & 15) | 64;
	bytes[8] = (bytes[8] & 63) | 128;
	return Array.from(
		bytes,
		(b, i) => ([4, 6, 8, 10].includes(i) ? '-' : '') + b.toString(16).padStart(2, '0')
	).join('');
}
