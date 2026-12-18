import { checkRange, toLocalInputValue } from './historyLogic.js';
import type { StateIntervalQuery } from '#lib/banto/collectAdmin.js';
import type { Tag } from '#lib/banto/tagRegistryAdmin.js';

export function isStateTag(tag: Pick<Tag, 'dataType'>): boolean {
	return ['bit', 'i16', 'u16', 'i32', 'u32', 'i64', 'u64'].includes(tag.dataType);
}

function pad(n: number, digits = 2): string {
	return String(n).padStart(digits, '0');
}

export function duration(ms: number): string {
	const seconds = Math.floor(ms / 1000);
	return `${pad(Math.floor(seconds / 3600))}:${pad(Math.floor(seconds / 60) % 60)}:${pad(seconds % 60)}.${pad(ms % 1000, 3)}`;
}

export function dateInput(ms: number): string {
	const at = new Date(ms);
	return `${toLocalInputValue(ms)}:${pad(at.getSeconds())}.${pad(at.getMilliseconds(), 3)}`;
}

// 同じ時刻が 2 回ある日も区間の両端を区別できるようにする。
export function localStamp(ms: number): string {
	const minutes = -new Date(ms).getTimezoneOffset();
	const offset = Math.abs(minutes);
	return `${dateInput(ms).replace('T', ' ')} ${minutes < 0 ? '-' : '+'}${pad(Math.floor(offset / 60))}:${pad(offset % 60)}`;
}

function instant(input: string, initial: number): number {
	const match = /^(\d{4}-\d\d-\d\dT\d\d:\d\d)(?::(\d\d)(?:\.(\d{1,3}))?)?$/.exec(input);
	if (!match) return NaN;
	const normalized = `${match[1]}:${match[2] ?? '00'}.${(match[3] ?? '').padEnd(3, '0')}`;
	// 夏時間の終了で時刻が重なるとき、トレンドから渡された元の時刻を保存する。
	if (normalized === dateInput(initial)) return initial;
	const ms = Date.parse(normalized);
	return Number.isFinite(ms) && dateInput(ms) === normalized ? ms : NaN;
}

export function stateQuery(
	tagId: number,
	from: string,
	to: string,
	values: string,
	initial: { startMs: number; endMs: number }
): StateIntervalQuery | string {
	const fromMs = instant(from, initial.startMs);
	const toMs = instant(to, initial.endMs);
	const checked = checkRange({ fromMs, toMs });
	if (!checked.ok) return checked.message;
	const fields = values.split(/[,、，]/).map((s) => s.trim());
	if (
		fields.length > 256 ||
		fields.some((s) => !/^[-+]?\d+$/.test(s) || !Number.isSafeInteger(Number(s)))
	) {
		return '運転値は安全に扱える整数をカンマで区切り、1〜256 件で入力してください。';
	}
	const runningValues = fields.map(Number);
	if (new Set(runningValues).size !== fields.length) return '運転値が重複しています。';
	return { tagId, fromMs, toMs, runningValues };
}
