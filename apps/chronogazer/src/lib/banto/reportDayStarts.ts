/**
 * 帳票の 1 日の始まりの設定（#1628、docs/chronogazer/report-day-boundary-design.md
 * §3・§7）の呼び出しと、変える前に示す日報の区切りの計算。REST とデスクトップ
 * （Tauri）で同じ形。読むのは誰でも、変えるのは管理者のログインだけ（サーバーが断る）。
 */
import { httpRequest, invokeCommand } from './tagRegistryAdmin';
import { getBantoMode } from './setup';

export interface ReportDayStart {
	/** 適用開始日（`YYYY-MM-DD`）。 */
	applyFrom: string;
	/** その日からの 1 日の始まり（`HH:MM`）。 */
	time: string;
	/** 管理者のログインにだけ返る。 */
	changedBy?: string;
	changedAtMs: number;
}

export interface ReportDayStartSettings {
	revision: number;
	/** 適用開始日の昇順。どの行よりも前の日は `00:00`。 */
	starts: ReportDayStart[];
	today: string;
	todayTime: string;
	/** `null` は制限なし。 */
	earliestApplyFrom: string | null;
}

const path = '/api/report-day-starts';
const rowPath = (applyFrom: string) => `${path}/${encodeURIComponent(applyFrom)}`;

export async function listReportDayStarts(): Promise<ReportDayStartSettings> {
	if (getBantoMode() === 'tauri') return invokeCommand('report_day_starts_list');
	return httpRequest(path, { method: 'GET' });
}

export async function addReportDayStart(
	applyFrom: string,
	time: string,
	expectedRevision: number
): Promise<ReportDayStartSettings> {
	const input = { applyFrom, time, expectedRevision };
	if (getBantoMode() === 'tauri') return invokeCommand('report_day_starts_add', { input });
	return httpRequest(path, { method: 'POST', body: input });
}

export async function updateReportDayStart(
	applyFrom: string,
	time: string,
	expectedRevision: number
): Promise<ReportDayStartSettings> {
	const input = { time, expectedRevision };
	if (getBantoMode() === 'tauri')
		return invokeCommand('report_day_starts_update', { applyFrom, input });
	return httpRequest(rowPath(applyFrom), { method: 'PUT', body: input });
}

export async function removeReportDayStart(
	applyFrom: string,
	expectedRevision: number
): Promise<ReportDayStartSettings> {
	if (getBantoMode() === 'tauri')
		return invokeCommand('report_day_starts_remove', { applyFrom, expectedRevision });
	return httpRequest(`${rowPath(applyFrom)}?expectedRevision=${expectedRevision}`, {
		method: 'DELETE'
	});
}

/** サーバーが処理せずに断ったと分かる `ErrorBody` の種類。 */
const REFUSED_KINDS = new Set([
	'validation',
	'bad_request',
	'conflict',
	'not_found',
	'unauthorized',
	'forbidden'
]);

/**
 * 変更の失敗が、サーバーが確かに断ったもの（何も変わっていない）か。通信断・
 * 応答の破損・5xx（`storage`・`other`）・知らない誤りは、送った変更が確定して
 * いるかもしれないので `false`。
 */
export function isRefusal(failure: unknown): boolean {
	const kind = (failure as { body?: { kind?: unknown } } | null | undefined)?.body?.kind;
	return typeof kind === 'string' && REFUSED_KINDS.has(kind);
}

const DATE = /^\d{4}-\d{2}-\d{2}$/;
const TIME = /^([01]\d|2[0-3]):[0-5]\d$/;

/** `date`（`YYYY-MM-DD`）の `days` 日後。 */
export function addDays(date: string, days: number): string {
	const [year, month, day] = date.split('-').map(Number);
	return new Date(Date.UTC(year, month - 1, day + days)).toISOString().slice(0, 10);
}

/**
 * 追加の日付の初期値。選べる最も早い日と今日の翌日の遅いほうから、行の無い最初の日。
 */
export function defaultApplyFrom(
	settings: Pick<ReportDayStartSettings, 'today' | 'earliestApplyFrom' | 'starts'>
): string {
	const tomorrow = addDays(settings.today, 1);
	const earliest = settings.earliestApplyFrom;
	let date = earliest !== null && earliest > tomorrow ? earliest : tomorrow;
	while (settings.starts.some((start) => start.applyFrom === date)) date = addDays(date, 1);
	return date;
}

type Start = Pick<ReportDayStart, 'applyFrom' | 'time'>;

/** `date` の 1 日の始まり。`starts` は適用開始日の昇順。 */
function timeOn(starts: Start[], date: string): string {
	return starts.findLast((start) => start.applyFrom <= date)?.time ?? '00:00';
}

const monthDay = (date: string) => `${Number(date.slice(5, 7))}/${Number(date.slice(8, 10))}`;

/**
 * `applyFrom` の行を `time` にする（`null` は取り消し）と区切りの長さが変わる日報を、
 * 文にして返す。長さが変わるのは適用開始日の前の日と、後に行があればその行の前の日だけ
 * （間の日は始まりと終わりが一緒にずれる）。入力が途中なら `null`。
 */
export function describeDayLengthChanges(
	starts: Start[],
	applyFrom: string,
	time: string | null
): string[] | null {
	if (!DATE.test(applyFrom) || (time !== null && !TIME.test(time))) return null;
	const changed = starts.filter((start) => start.applyFrom !== applyFrom);
	if (time !== null) {
		changed.push({ applyFrom, time });
		changed.sort((a, b) => a.applyFrom.localeCompare(b.applyFrom));
	}
	const next = starts.find((start) => start.applyFrom > applyFrom);
	const days = [addDays(applyFrom, -1)];
	// 行が翌日なら、その前の日は `applyFrom` の日そのもの。
	if (next) days.push(addDays(next.applyFrom, -1));
	return days.flatMap((day) => {
		const end = addDays(day, 1);
		const from = timeOn(changed, day);
		const to = timeOn(changed, end);
		const oldFrom = timeOn(starts, day);
		const oldTo = timeOn(starts, end);
		// 長さは終わりと始まりの時刻の差で決まる。
		if (minutes(to) - minutes(from) === minutes(oldTo) - minutes(oldFrom)) return [];
		return [
			`${monthDay(day)} の日報は ${monthDay(day)} ${from}〜${monthDay(end)} ${to} になります`
		];
	});
}

function minutes(time: string): number {
	return Number(time.slice(0, 2)) * 60 + Number(time.slice(3));
}
