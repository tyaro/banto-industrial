/**
 * ヒストリカル画面の「CSV 出力」の純ロジック（#1207 R3 PR3）。
 *
 * - 出力は表示中の表示グループ・期間（2026-11-19 オーナー決定）。生の値か、間隔ごとの
 *   統計（平均・最大・最小）。横持ち（1 行 = 1 時刻、列 = タグ）。
 * - 先頭列は「時刻」（端末のローカル時刻）。タグの列の見出しは `名前` か `名前 [単位]`。
 *   単位は読み出しが返す**タグの今の単位**（`tags[].unit`）。単位の変更はたいてい表示の付け
 *   直しで、後から付けた今の単位が正しい（#1306、2026-12-07 オーナー決定）。値は保存したまま
 *   出し、保存時の単位が今と違う期間があるタグは出力の後に注記する（[`exportUnitNotes`]。
 *   CSV の列・行の形は変えない: 取り込む側を壊さないよう注記の行は足さない）。CSV を渡した先
 *   でも換算していないと分かるよう、保存の前に確かめ、単位の注記のファイル
 *   （[`buildUnitNotesCsv`]・[`unitNotesFileName`]）も保存できる（PR #1458 のオーナーのレビュー）。
 * - Excel で開く前提: 数式として読まれる見出しは先頭に `'` を付け（`formulaSafe`）、BOM を付ける。
 */
import { csvFilename, csvForExcel, toCsv, type GridColumn } from '@banto/grid-svelte';
import type { TrendNote } from '../banto/trendNotes';
import type { CollectExport, CollectExportParams, ExportStat } from '../banto/collectAdmin';
import {
	normalizeUnit,
	unitMismatchesOf,
	unitMismatchNotes,
	type HistoryRange
} from './historyLogic';

export const EXPORT_INTERVALS: readonly { ms: number; label: string }[] = [
	{ ms: 60_000, label: '1 分' },
	{ ms: 600_000, label: '10 分' },
	{ ms: 3_600_000, label: '1 時間' }
];

export const EXPORT_STATS: readonly { stat: ExportStat; label: string }[] = [
	{ stat: 'avg', label: '平均' },
	{ stat: 'max', label: '最大' },
	{ stat: 'min', label: '最小' }
];

export const EXPORT_RAW_NOTE = '記録したサンプルをそのまま出します（10 万行まで）';
export const EXPORT_UNAVAILABLE_MESSAGE = 'データを読み出せませんでした';

/** ダイアログの選択。 */
export type ExportChoice =
	{ mode: 'raw' } | { mode: 'interval'; intervalMs: number; stat: ExportStat };

export const DEFAULT_EXPORT_CHOICE: ExportChoice = {
	mode: 'interval',
	intervalMs: EXPORT_INTERVALS[0].ms,
	stat: 'avg'
};

/**
 * 読み出しの引数。生・間隔とも、表示している期間をそのまま使う（開始・終了を動かさない）。
 * 間隔の出力の区間は、サーバーが開始（`fromMs`）から間隔ごとに切る。
 */
export function exportRequestFor(
	range: HistoryRange,
	tagIds: readonly number[],
	choice: ExportChoice
): CollectExportParams {
	if (choice.mode === 'raw') {
		return { tagIds, fromMs: range.fromMs, toMs: range.toMs, mode: 'raw' };
	}
	return {
		tagIds,
		fromMs: range.fromMs,
		toMs: range.toMs,
		mode: 'interval',
		intervalMs: choice.intervalMs,
		stat: choice.stat
	};
}

/** 出力の対象（グループ・期間・タグ）が変わったかを見分ける鍵。 */
export function exportKey(
	groupName: string,
	range: HistoryRange,
	tagIds: readonly number[]
): string {
	return `${groupName}|${range.fromMs}|${range.toMs}|${tagIds.join(',')}`;
}

/** 出力を始めた時点のタグ情報を固める（後で画面側の解決が変わっても CSV は変わらない）。 */
export function snapshotTagInfo(
	tagIds: readonly number[],
	tagInfo: (tagId: number) => ExportTagInfo
): (tagId: number) => ExportTagInfo {
	const map = new Map<number, ExportTagInfo>();
	for (const id of tagIds) {
		const info = tagInfo(id);
		map.set(id, { name: info.name });
	}
	return (tagId) => map.get(tagId) ?? { name: String(tagId) };
}

export type RunExportOutcome<S> = { kind: 'done'; result: S } | { kind: 'cancelled' };

/**
 * 読み出し → 保存の流れ。`signal` が中止されたら（ダイアログを閉じた・画面を離れた）、
 * 結果を無視して保存には進まない（Tauri ではサーバー側の読み出しは止まらない）。
 * 保存の直前と直後にも確かめ、中止後の失敗はエラーにせず `cancelled` にする。
 */
export async function runExport<D, S>(args: {
	signal: AbortSignal;
	fetch: () => Promise<D>;
	save: (data: D) => Promise<S>;
}): Promise<RunExportOutcome<S>> {
	const { signal } = args;
	try {
		const data = await args.fetch();
		if (signal.aborted) return { kind: 'cancelled' };
		const result = await args.save(data);
		if (signal.aborted) return { kind: 'cancelled' };
		return { kind: 'done', result };
	} catch (err) {
		if (signal.aborted) return { kind: 'cancelled' };
		throw err;
	}
}

const pad = (n: number, width = 2) => String(n).padStart(width, '0');

/** ローカル時刻の `YYYY/MM/DD HH:mm:ss`（`withMillis` なら `.SSS` 付き）。 */
export function exportTimeLabel(epochMs: number, withMillis: boolean): string {
	const d = new Date(epochMs);
	if (Number.isNaN(d.getTime())) return String(epochMs);
	const base = `${d.getFullYear()}/${pad(d.getMonth() + 1)}/${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
	return withMillis ? `${base}.${pad(d.getMilliseconds(), 3)}` : base;
}

/** 見出しの名前（単位は読み出しの `tags[].unit`〔今の単位〕から付ける）。 */
export interface ExportTagInfo {
	name: string;
}

/** 見出しが数式として読まれないようにする（`toCsv` は見出しを変えない）。 */
const FORMULA_START = /^[=+\-@\t\r\n＝＋－＠]/;
function safeHeader(text: string): string {
	return FORMULA_START.test(text) ? `'${text}` : text;
}

interface ExportRow {
	tMs: number;
	values: (number | null)[];
}

/**
 * 列の見出し（重複は ` (#タグID)` を足して区別する。見出しが列の ID になるため）。
 *
 * 単位は `tags[].unit`（読み出しの時点のタグの今の単位。`null`・空文字は付けない）。保存時の
 * 単位が違う期間があっても見出しは今の単位（[`exportUnitNotes`] で注記する）。
 */
export function exportHeaders(
	tags: readonly { tagId: number; unit: string | null }[],
	tagInfo: (tagId: number) => ExportTagInfo
): string[] {
	const used = new Set<string>(['時刻']);
	return tags.map(({ tagId, unit }) => {
		const info = tagInfo(tagId);
		const base = safeHeader(unit ? `${info.name} [${unit}]` : info.name);
		let header = base;
		if (used.has(header)) header = `${base} (#${tagId})`;
		let n = 2;
		while (used.has(header)) header = `${base} (#${tagId}-${n++})`;
		used.add(header);
		return header;
	});
}

/** 読み出し結果 → Excel 向けの CSV 文字列（BOM 付き）。 */
export function buildExportCsv(
	result: CollectExport,
	tagInfo: (tagId: number) => ExportTagInfo
): string {
	const withMillis = result.mode === 'raw';
	const headers = exportHeaders(result.tags, tagInfo);
	const columns: GridColumn<ExportRow>[] = [
		{
			id: '時刻',
			header: '時刻',
			accessor: (row) => exportTimeLabel(row.tMs, withMillis)
		},
		...headers.map((header, index): GridColumn<ExportRow> => ({
			id: header,
			header,
			accessor: (row) => {
				const v = row.values[index];
				return typeof v === 'number' && Number.isFinite(v) ? v : null;
			}
		}))
	];
	return csvForExcel(toCsv(columns, result.rows, { headers: true, formulaSafe: true }));
}

/**
 * 保存時の単位が今の単位と違う期間があるタグの注記（出力の後に画面に出す。無ければ空）。
 * 文面はトレンドの注記と同じで、最後だけ「値はそのまま出力しています。」。
 */
export function exportUnitNotes(
	result: Pick<CollectExport, 'tags'>,
	tagInfo: (tagId: number) => ExportTagInfo
): string[] {
	return unitMismatchNotes(
		unitMismatchesOf(result.tags),
		(tagId) => tagInfo(tagId).name,
		'値はそのまま出力しています。'
	);
}

/** 単位の注記のファイルの備考（値は保存したまま）。 */
export const UNIT_NOTES_REMARK = '値は換算していません';

/** 単位の注記のファイルの見出し。 */
export const UNIT_NOTES_HEADERS = [
	'タグ',
	'期間の始め',
	'期間の終わり',
	'保存時の単位',
	'今の単位',
	'備考'
] as const;

interface UnitNoteRow {
	tag: string;
	fromMs: number;
	toMs: number;
	stored: string | null;
	current: string | null;
}

/**
 * 単位の注記のファイル（CSV、BOM 付き）の中身。保存時の単位が今の単位と違う区間ごとに 1 行:
 * タグ（CSV の列の見出しと同じ文字）、期間の始め・終わり（ローカル時刻。CSV の時刻の列と
 * 同じ書式: `raw` はミリ秒付き）、保存時の単位、今の単位（単位なしは空）、備考
 * [`UNIT_NOTES_REMARK`]。比べ方は [`unitMismatchesOf`] と同じ（空文字と `null` は同じ）。
 * 違う区間が無ければ `null`。
 */
export function buildUnitNotesCsv(
	result: Pick<CollectExport, 'mode' | 'tags'>,
	tagInfo: (tagId: number) => ExportTagInfo
): string | null {
	const withMillis = result.mode === 'raw';
	const headers = exportHeaders(result.tags, tagInfo);
	const rows: UnitNoteRow[] = [];
	result.tags.forEach((tag, index) => {
		const current = normalizeUnit(tag.unit);
		for (const span of tag.unitSpans) {
			const stored = normalizeUnit(span.unit);
			if (stored === current) continue;
			rows.push({ tag: headers[index], fromMs: span.fromMs, toMs: span.toMs, stored, current });
		}
	});
	if (rows.length === 0) return null;
	const [tagH, fromH, toH, storedH, currentH, remarkH] = UNIT_NOTES_HEADERS;
	const columns: GridColumn<UnitNoteRow>[] = [
		{ id: tagH, header: tagH, accessor: (r) => r.tag },
		{ id: fromH, header: fromH, accessor: (r) => exportTimeLabel(r.fromMs, withMillis) },
		{ id: toH, header: toH, accessor: (r) => exportTimeLabel(r.toMs, withMillis) },
		{ id: storedH, header: storedH, accessor: (r) => r.stored },
		{ id: currentH, header: currentH, accessor: (r) => r.current },
		{ id: remarkH, header: remarkH, accessor: () => UNIT_NOTES_REMARK }
	];
	return csvForExcel(toCsv(columns, rows, { headers: true, formulaSafe: true }));
}

/** 単位の注記のファイルの名前: CSV の名前の拡張子より前に `_単位の注記` を付ける。 */
export function unitNotesFileName(csvFileName: string): string {
	const stem = /\.csv$/i.test(csvFileName) ? csvFileName.slice(0, -4) : csvFileName;
	return `${stem}_単位の注記.csv`;
}

/** 保存の結果のうち、組の保存の後始末に要る部分（`SaveCsvResult` の一部）。 */
export interface SavePairOutcome {
	saved: boolean;
	fileName: string | null;
	notesFailed?: boolean;
	notesConflict?: string | null;
}

/**
 * 単位の注記のファイルとの組の保存の後にダイアログへ残す文（純関数、空 = 無い）。
 * - 同じ名前の注記のファイルが隣にあった（Tauri。CSV も注記も書いていない）: 名前の選び直し。
 * - 注記だけ書けなかった（Tauri）: CSV は保存済みだと添えて失敗を残す。
 * - ブラウザ（`fileName` なし）で注記を頼んだ: 2 つ目のダウンロードが止められても分からないので確かめを促す。
 */
export function savePairMessages(saved: SavePairOutcome, wantedNotes: boolean): string[] {
	if (saved.notesConflict) {
		return [
			`${saved.notesConflict} が同じ場所にあります。前の出力の単位の注記と取り違えないよう、CSV は保存していません。別の名前で保存し直してください。`
		];
	}
	if (!saved.saved) return [];
	if (saved.notesFailed) {
		return [
			'CSV は保存しましたが、単位の注記のファイルを保存できませんでした。同じ場所に前の出力の注記が残っていないか確かめ、必要なら別の名前で保存し直してください。'
		];
	}
	if (wantedNotes && saved.fileName === null) {
		return [
			'単位の注記のファイルは 2 つ目のダウンロードです。保存されたか、ブラウザの表示で確かめてください。'
		];
	}
	return [];
}

/** 単位の違う期間がある CSV を保存するときの選択（推奨・既定は `withNotes`）。 */
export type UnitNotesChoice = 'withNotes' | 'csvOnly' | 'cancel';

/** ファイル名に使えない文字・制御文字を `_` にする。 */
function sanitize(text: string): string {
	// eslint-disable-next-line no-control-regex
	const cleaned = text.replace(/[\\/:*?"<>|\u0000-\u001f\u007f]/g, '_').trim();
	return cleaned === '' ? 'export' : cleaned;
}

/** ファイル名の基（`csvFilename` が日時と拡張子を足す）。 */
export function exportFileBase(groupName: string, choice: ExportChoice): string {
	const group = sanitize(groupName);
	if (choice.mode === 'raw') return `${group}-raw`;
	const interval = EXPORT_INTERVALS.find((i) => i.ms === choice.intervalMs);
	const intervalLabel = sanitize((interval?.label ?? `${choice.intervalMs}ms`).replace(/ /g, ''));
	const stat = EXPORT_STATS.find((s) => s.stat === choice.stat)?.label ?? choice.stat;
	return `${group}-${intervalLabel}-${stat}`;
}

export function exportFileName(groupName: string, choice: ExportChoice, now?: Date): string {
	return csvFilename(exportFileBase(groupName, choice), now);
}

export function noteCsvFileName(groupName: string, now?: Date): string {
	return csvFilename(`${sanitize(groupName)}-メモ`, now);
}

/** formulaSafe に加え、空白・制御文字を読み飛ばす表計算ソフトにも備える。 */
function noteCell(text: string | null): string | null {
	return text && /^[\s\p{Cc}\p{Cf}]*[=+\-@＝＋－＠\t\r\n]/u.test(text) ? `'${text}` : text;
}

/** 測定値の表は変えず、取消を除いた最新版を 1 件 1 行で出力する。 */
export function buildNoteCsv(notes: TrendNote[]): string {
	const column = (
		id: string,
		accessor: (note: TrendNote) => string | number | null
	): GridColumn<TrendNote> => ({ id, header: id, accessor });
	const columns = [
		column('開始時刻', (n) => exportTimeLabel(n.timeMs, true)),
		column('終了時刻', (n) => (n.endMs === null ? null : exportTimeLabel(n.endMs, true))),
		column('タグID', (n) => n.tagId),
		column('タグ名', (n) => noteCell(n.tagName)),
		column('値', (n) => n.value),
		column('メモ', (n) => noteCell(n.text)),
		column('作成者', (n) => noteCell(n.creator)),
		column('最終操作者', (n) => noteCell(n.author)),
		column('最終記録時刻', (n) => exportTimeLabel(n.recordedAtMs, true)),
		column('版', (n) => n.revision),
		column('メモID', (n) => noteCell(n.id))
	];
	return csvForExcel(toCsv(columns, notes, { formulaSafe: true }));
}
