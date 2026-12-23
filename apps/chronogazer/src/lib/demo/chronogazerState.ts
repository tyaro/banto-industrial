/**
 * ChronoGazer の模擬のレジストリ（設計 docs/demo-pages-design.md §3.3）。接続・収集グループ・
 * タグ・しきい値・表示グループをこのタブのメモリだけに持つ（読み直すと初期のデータに戻る）。
 * 口（`chronogazerRoutes.ts`）が同じ物を見る。型は各 `*Admin.ts` から取る。
 *
 * 検証は最小限の規則だけ（必須・重複・参照の存在・周期）。本物の細かい検証は再現しない。
 * 誤りの形は本物（`banto_tags` の検証・`apps/chronogazer/core/src/rest.rs`）に合わせる:
 * 検証は 422 `validation`、使われている接続・グループの削除も 422（`field: "id"`）、
 * `expectedRevision` の不一致は 409 で本文は `kind: validation`（`field: "expectedRevision"`）。
 * Hub と違い、接続・グループの削除は配下を道連れにせず、残っていれば断る。
 */
import type { DisplayGroup } from '#lib/banto/displayGroupsAdmin.js';
import {
	ALLOWED_PERIOD_MS,
	type CollectionGroup,
	type CollectionGroupInput,
	type DriverInfo,
	type PlcConnection,
	type PlcConnectionInput,
	type Tag,
	type TagDataType,
	type TagInput
} from '#lib/banto/tagRegistryAdmin.js';
import type { TagThresholds, TagThresholdsInput } from '#lib/banto/tagThresholdsAdmin.js';
import type { TagIntegration, TagIntegrationInput } from '#lib/banto/tagIntegrationAdmin.js';
import type {
	ComputedItem,
	ComputedPage,
	DailyReportTable,
	MonthlyReportTable,
	Report,
	ReportInput,
	ReportItem,
	ReportSummary,
	YearlyReportTable
} from '#lib/banto/reportsAdmin.js';
import { demoDrivers } from './chronogazerDrivers';
import { seedConnections, seedDisplayGroups, seedGroups, seedTags } from './chronogazerSeed';

export interface FieldError {
	field: string;
	message: string;
}

/** 検証に失敗した入力（口が `kind: validation` にする）。`status` は本物に合わせて 409 もある。 */
export class DemoValidationError extends Error {
	constructor(
		readonly fieldErrors: FieldError[],
		readonly status: 422 | 409 = 422
	) {
		super(fieldErrors.map((e) => e.message).join(' / '));
	}
}

/** 無い id（口が 404 `not_found` にする）。 */
export class DemoNotFoundError extends Error {
	constructor(
		readonly resource: string,
		readonly id: number
	) {
		super(`${resource}/${id}`);
	}
}

const DATA_TYPES: readonly TagDataType[] = [
	'bit',
	'i16',
	'u16',
	'i32',
	'u32',
	'f32',
	'i64',
	'u64',
	'f64'
];

const MAX_NAME_LEN = 100;

/** `expectedRevision` が合わない（本物と同じく 409・`kind: validation`）。 */
function revisionConflict(): DemoValidationError {
	return new DemoValidationError(
		[
			{
				field: 'expectedRevision',
				message: '他の人が先に変更しました。読み込み直してからやり直してください'
			}
		],
		409
	);
}

function nameErrors(name: string): FieldError[] {
	if (name === '') return [{ field: 'name', message: '名前は必須です' }];
	if (name.length > MAX_NAME_LEN) {
		return [{ field: 'name', message: `名前は${MAX_NAME_LEN}文字以内です` }];
	}
	return [];
}

export class ChronoGazerRegistry {
	connections: PlcConnection[] = seedConnections();
	groups: CollectionGroup[] = seedGroups();
	tags: Tag[] = seedTags();
	thresholds: TagThresholds[] = [];
	integrations: TagIntegration[] = [];
	displayGroups: DisplayGroup[] = seedDisplayGroups();
	reports: Report[] = [];
	private readonly printers = new Map<number, string>();

	printOverview() {
		return {
			settings: Array.from(this.printers, ([reportId, printer]) => ({ reportId, printer })),
			jobs: []
		};
	}

	configurePrint(id: number, printer: unknown) {
		this.report(id);
		if (printer === null) {
			this.printers.delete(id);
			return;
		}
		if (
			typeof printer !== 'string' ||
			!printer ||
			printer !== printer.trim() ||
			Array.from(printer).length > 255 ||
			/\p{Cc}/u.test(printer)
		) {
			throw new DemoValidationError([
				{ field: 'printer', message: 'プリンター名を1〜255文字で指定してください' }
			]);
		}
		this.printers.set(id, printer);
	}
	readonly drivers: DriverInfo[] = demoDrivers();
	#nextConnectionId = 1 + Math.max(0, ...this.connections.map((c) => c.id));
	#nextGroupId = 1 + Math.max(0, ...this.groups.map((g) => g.id));
	#nextTagId = 1 + Math.max(0, ...this.tags.map((t) => t.id));
	#nextReportId = 1;

	connection(id: number): PlcConnection | undefined {
		return this.connections.find((c) => c.id === id);
	}

	group(id: number): CollectionGroup | undefined {
		return this.groups.find((g) => g.id === id);
	}

	tag(id: number): Tag | undefined {
		return this.tags.find((t) => t.id === id);
	}

	// --- 接続 -----------------------------------------------------------

	#validateConnection(input: PlcConnectionInput, selfId: number | null): void {
		const name = (input.name ?? '').trim();
		const errors = nameErrors(name);
		if (errors.length === 0 && this.connections.some((c) => c.name === name && c.id !== selfId)) {
			errors.push({ field: 'name', message: '同じ名前の接続があります' });
		}
		if (!this.drivers.some((d) => d.id === input.protocol)) {
			errors.push({ field: 'protocol', message: 'このデモで使えるドライバではありません' });
		}
		if (errors.length > 0) throw new DemoValidationError(errors);
	}

	createConnection(input: PlcConnectionInput): PlcConnection {
		this.#validateConnection(input, null);
		const created: PlcConnection = {
			id: this.#nextConnectionId++,
			name: input.name.trim(),
			protocol: input.protocol,
			enabled: input.enabled,
			simulation: input.simulation ?? false,
			settings: { ...input.settings }
		};
		this.connections = [...this.connections, created];
		return created;
	}

	updateConnection(id: number, input: PlcConnectionInput): PlcConnection {
		const current = this.connection(id);
		if (!current) throw new DemoNotFoundError('plc-connections', id);
		this.#validateConnection(input, id);
		const updated: PlcConnection = {
			...current,
			name: input.name.trim(),
			protocol: input.protocol,
			enabled: input.enabled,
			simulation: input.simulation ?? current.simulation,
			settings: { ...input.settings }
		};
		this.connections = this.connections.map((c) => (c.id === id ? updated : c));
		return updated;
	}

	/** 収集グループが残っていれば断る（本物の `delete`。件数を文言に入れる）。 */
	deleteConnection(id: number): void {
		if (!this.connection(id)) throw new DemoNotFoundError('plc-connections', id);
		const count = this.groups.filter((g) => g.plcConnectionId === id).length;
		if (count > 0) {
			throw new DemoValidationError([
				{
					field: 'id',
					message: `この接続を使用している収集グループが${count}件あるため削除できません`
				}
			]);
		}
		this.connections = this.connections.filter((c) => c.id !== id);
	}

	// --- 収集グループ -----------------------------------------------------

	#validateGroup(input: CollectionGroupInput, selfId: number | null): void {
		const name = (input.name ?? '').trim();
		const errors = nameErrors(name);
		if (
			errors.length === 0 &&
			this.groups.some(
				(g) => g.name === name && g.plcConnectionId === input.plcConnectionId && g.id !== selfId
			)
		) {
			errors.push({ field: 'name', message: '同じ接続に同じ名前のグループがあります' });
		}
		if (!this.connection(input.plcConnectionId)) {
			errors.push({ field: 'plcConnectionId', message: '接続が見つかりません' });
		}
		if (!ALLOWED_PERIOD_MS.includes(input.periodMs)) {
			errors.push({
				field: 'periodMs',
				message: `周期は ${ALLOWED_PERIOD_MS.join('・')} ms のいずれかです`
			});
		}
		if (errors.length > 0) throw new DemoValidationError(errors);
	}

	createGroup(input: CollectionGroupInput): CollectionGroup {
		this.#validateGroup(input, null);
		const created: CollectionGroup = {
			id: this.#nextGroupId++,
			name: input.name.trim(),
			plcConnectionId: input.plcConnectionId,
			periodMs: input.periodMs,
			enabled: input.enabled
		};
		this.groups = [...this.groups, created];
		return created;
	}

	updateGroup(id: number, input: CollectionGroupInput): CollectionGroup {
		const current = this.group(id);
		if (!current) throw new DemoNotFoundError('collection-groups', id);
		this.#validateGroup(input, id);
		const updated: CollectionGroup = {
			...current,
			name: input.name.trim(),
			plcConnectionId: input.plcConnectionId,
			periodMs: input.periodMs,
			enabled: input.enabled
		};
		this.groups = this.groups.map((g) => (g.id === id ? updated : g));
		return updated;
	}

	/** タグが残っていれば断る（本物の `delete`）。 */
	deleteGroup(id: number): void {
		if (!this.group(id)) throw new DemoNotFoundError('collection-groups', id);
		const count = this.tags.filter((t) => t.collectionGroupId === id).length;
		if (count > 0) {
			throw new DemoValidationError([
				{ field: 'id', message: `このグループに属するタグが${count}件あるため削除できません` }
			]);
		}
		this.groups = this.groups.filter((g) => g.id !== id);
	}

	// --- タグ -----------------------------------------------------------

	#validateTag(input: TagInput, selfId: number | null): void {
		const name = (input.name ?? '').trim();
		const errors = nameErrors(name);
		const group = this.group(input.collectionGroupId);
		if (!group) errors.push({ field: 'collectionGroupId', message: 'グループが見つかりません' });
		else if (
			errors.length === 0 &&
			this.tags.some((t) => t.name === name && t.collectionGroupId === group.id && t.id !== selfId)
		) {
			errors.push({ field: 'name', message: '同じグループに同じ名前のタグがあります' });
		}
		if (!DATA_TYPES.includes(input.dataType)) {
			errors.push({ field: 'dataType', message: 'データ型が正しくありません' });
		}
		if ((input.address ?? '').trim() === '') {
			errors.push({ field: 'address', message: 'アドレスは必須です' });
		}
		if (!Number.isInteger(input.decimals) || input.decimals < 0 || input.decimals > 6) {
			errors.push({ field: 'decimals', message: '小数の桁は 0〜6 です' });
		}
		if (errors.length > 0) throw new DemoValidationError(errors);
	}

	#buildTag(id: number, input: TagInput, revision: number): Tag {
		return {
			id,
			name: input.name.trim(),
			collectionGroupId: input.collectionGroupId,
			address: input.address.trim(),
			dataType: input.dataType,
			rawLo: input.rawLo ?? null,
			rawHi: input.rawHi ?? null,
			engLo: input.engLo ?? null,
			engHi: input.engHi ?? null,
			unit: input.unit ?? null,
			decimals: input.decimals,
			enabled: input.enabled,
			revision
		};
	}

	createTag(input: TagInput): Tag {
		this.#validateTag(input, null);
		const created = this.#buildTag(this.#nextTagId++, input, 1);
		this.tags = [...this.tags, created];
		return created;
	}

	updateTag(id: number, input: TagInput): Tag {
		const current = this.tag(id);
		if (!current) throw new DemoNotFoundError('tags', id);
		if (input.expectedRevision !== undefined && input.expectedRevision !== current.revision) {
			throw revisionConflict();
		}
		this.#validateTag(input, id);
		const updated = this.#buildTag(id, input, current.revision + 1);
		this.tags = this.tags.map((t) => (t.id === id ? updated : t));
		return updated;
	}

	/**
	 * タグを消す。そのしきい値も消す。表示グループのペンに使われていれば、参照元を並べて 422 で断り
	 * 何も消さない（本物 `display_groups.rs` の `delete_tag_unless_referenced`。自由トレンドは模擬しない）。
	 */
	deleteTag(id: number): void {
		if (!this.tag(id)) throw new DemoNotFoundError('tags', id);
		const referrers = this.displayGroups.filter((g) => g.pens.some((p) => p.tagId === id));
		if (referrers.length > 0) {
			// 本物の文に続けて、デモ固有の案内を足す（本物と違う理由: デモは表示グループのページが使えず、ペンから外せない）。
			const names = referrers.map((g) => `「${g.name}」`).join('');
			throw new DemoValidationError([
				{
					field: 'displayGroups',
					message: `このタグは表示グループ${names}のペンに割り当てられているため削除できません。先に「表示グループ」ページでペンから外してください（デモでは表示グループを編集できません。新しく追加したタグで削除を試せます）`
				}
			]);
		}
		this.tags = this.tags.filter((t) => t.id !== id);
		this.thresholds = this.thresholds.filter((t) => t.tagId !== id);
		this.integrations = this.integrations.filter((t) => t.tagId !== id);
	}

	// --- しきい値 ---------------------------------------------------------

	/** 保存の無いタグは全部 `null`・`revision: 0`。 */
	thresholdsOf(tagId: number): TagThresholds {
		if (!this.tag(tagId)) throw new DemoNotFoundError('tags', tagId);
		return (
			this.thresholds.find((t) => t.tagId === tagId) ?? {
				tagId,
				thresholdLl: null,
				thresholdL: null,
				thresholdH: null,
				thresholdHh: null,
				revision: 0
			}
		);
	}

	updateThresholds(tagId: number, input: TagThresholdsInput): TagThresholds {
		const current = this.thresholdsOf(tagId);
		if (input.expectedRevision !== undefined && input.expectedRevision !== current.revision) {
			throw revisionConflict();
		}
		// 本物（`apps/chronogazer/core/src/tag_thresholds.rs` の `validate_threshold_order`）と同じ:
		// 設定したものだけを順に比べ、`LL <= L <= H <= HH`（等しいのは可）。誤りは後ろの欄に付ける。
		const entries: [string, number | null | undefined][] = [
			['thresholdLl', input.thresholdLl],
			['thresholdL', input.thresholdL],
			['thresholdH', input.thresholdH],
			['thresholdHh', input.thresholdHh]
		];
		const set = entries.filter((e): e is [string, number] => e[1] !== null && e[1] !== undefined);
		for (let i = 1; i < set.length; i++) {
			const [prevField, prevValue] = set[i - 1];
			const [field, value] = set[i];
			if (prevValue > value) {
				throw new DemoValidationError([{ field, message: `${prevField} 以上の値にしてください` }]);
			}
		}
		const updated: TagThresholds = {
			tagId,
			thresholdLl: input.thresholdLl ?? null,
			thresholdL: input.thresholdL ?? null,
			thresholdH: input.thresholdH ?? null,
			thresholdHh: input.thresholdHh ?? null,
			revision: current.revision + 1
		};
		this.thresholds = [...this.thresholds.filter((t) => t.tagId !== tagId), updated];
		return updated;
	}

	// --- 積算の設定（#1306 段 2b ②） -----------------------------------------

	/** 保存の無いタグは `kind: 'none'`・`revision: 0`。 */
	integrationOf(tagId: number): TagIntegration {
		if (!this.tag(tagId)) throw new DemoNotFoundError('tags', tagId);
		return (
			this.integrations.find((t) => t.tagId === tagId) ?? {
				tagId,
				kind: 'none',
				ringSize: null,
				rateUnit: null,
				revision: 0
			}
		);
	}

	updateIntegration(tagId: number, input: TagIntegrationInput): TagIntegration {
		const tag = this.tag(tagId);
		const current = this.integrationOf(tagId);
		if (input.expectedRevision !== undefined && input.expectedRevision !== current.revision) {
			throw revisionConflict();
		}
		// 本物（`apps/chronogazer/core/src/tag_integration.rs` の `validate_integration_for`）の要点:
		// 文字列・bool には付けられない、リングカウンタは一周の大きさ（有限で 0 より大きい）が必須、率は単位が必須。
		const kind = input.kind ?? 'none';
		const errors: { field: string; message: string }[] = [];
		const dataType = String(tag?.dataType ?? '');
		if (kind !== 'none' && ['bit', 'bool', 'string'].includes(dataType)) {
			errors.push({ field: 'kind', message: 'bool・文字列のタグには積算を設定できません' });
		}
		if (kind === 'ringCounter') {
			const size = input.ringSize;
			if (size === null || size === undefined || !Number.isFinite(size) || size <= 0) {
				errors.push({
					field: 'ringSize',
					message: '一周の大きさは 0 より大きい数で入れてください'
				});
			}
		}
		if (kind === 'rate' && !input.rateUnit) {
			errors.push({ field: 'rateUnit', message: '率の時間の単位を選んでください' });
		}
		if (errors.length > 0) throw new DemoValidationError(errors);
		const updated: TagIntegration = {
			tagId,
			kind,
			ringSize: kind === 'ringCounter' ? (input.ringSize ?? null) : null,
			rateUnit: kind === 'rate' ? (input.rateUnit ?? null) : null,
			revision: current.revision + 1
		};
		this.integrations = [...this.integrations.filter((t) => t.tagId !== tagId), updated];
		return updated;
	}

	// --- 帳票の定義（#1232 段 1b）-------------------------------------------
	// 本物（`crates/banto-reports/src/reports.rs`）の要点だけ: 名前（必須・一意）、種類、
	// ページに項目 1 つ以上、タグの存在、版（更新は `expectedRevision` 必須）。集計とタグの型の
	// 組み合わせなど細かい検証は再現しない。

	reportSummaries(): ReportSummary[] {
		return this.reports.map((r) => ({
			id: r.id,
			name: r.name,
			kind: r.kind,
			enabled: r.enabled,
			title: r.title,
			revision: r.revision,
			pageCount: r.pages.length,
			itemCount: r.pages.reduce((n, p) => n + p.items.length, 0),
			updatedAt: r.updatedAt
		}));
	}

	/**
	 * 日報の表の模擬（#1232 段 2c-1）。本物は 2 段目の 1 時間の集計から計算する。模擬は日付が正しい
	 * （`YYYY-MM-DD`）ことと日報であることだけ確かめ、JST の 24 行に、タグと時刻だけで決まる値を返す。
	 */
	dailyReport(id: number, date: string): DailyReportTable {
		const report = this.report(id);
		const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(date);
		const startUtc = match ? Date.UTC(+match[1], +match[2] - 1, +match[3]) : Number.NaN;
		const valid =
			match !== null &&
			!Number.isNaN(startUtc) &&
			new Date(startUtc).toISOString().slice(0, 10) === date;
		if (!valid) {
			throw new DemoValidationError([
				{ field: 'date', message: '日付は YYYY-MM-DD で指定してください' }
			]);
		}
		if (report.kind !== 'daily') {
			throw new DemoValidationError([{ field: 'reportId', message: '日報の帳票ではありません' }]);
		}
		const offsetMs = 9 * 3_600_000;
		const fromMs = startUtc - offsetMs;
		const HOUR = 3_600_000;
		const rows = Array.from({ length: 24 }, (_, h) => ({
			startMs: fromMs + h * HOUR,
			endMs: fromMs + (h + 1) * HOUR,
			localHour: h,
			localTime: `${String(h).padStart(2, '0')}:00`,
			localDate: date
		}));
		const pages = this.demoPages(
			report,
			rows,
			(item, h) => 20 + (item.tagId % 7) + Math.sin(h / 4) * 3
		);
		return {
			reportId: report.id,
			name: report.name,
			title: report.title ?? report.name,
			stampLabels: report.stampLabels,
			revision: report.revision,
			date,
			fromMs,
			toMs: fromMs + 24 * HOUR,
			utcOffsetMs: offsetMs,
			rows,
			pages,
			notes: []
		};
	}

	/**
	 * 日報・月報・年報の模擬が共有する、ページ・項目・欄の組み立て（#1232 段 2c-1・3b）。`rows` の行
	 * ぶんの欄を `valueAt(項目, 行)` で作り、末尾の行は欄の値から求める。`ok` の欄の `validMs` は
	 * その行の長さ（`endMs - startMs`。月の日数や 2 月の違いに合わせる）。
	 */
	private demoPages(
		report: Report,
		rows: readonly { startMs: number; endMs: number }[],
		valueAt: (item: ReportItem, row: number) => number
	): ComputedPage[] {
		return report.pages.map((page) => ({
			heading: page.heading,
			items: page.items.map((item): ComputedItem => {
				const tag = this.tag(item.tagId);
				const cells = rows.map((r, row) => ({
					value: valueAt(item, row),
					state: 'ok' as const,
					validMs: r.endMs - r.startMs
				}));
				const values = cells.map((c) => c.value);
				const stat = (on: boolean, value: number) =>
					on ? { value, outOfRange: false, incomplete: false } : null;
				return {
					tagId: item.tagId,
					heading: item.heading ?? tag?.name ?? `タグ ${item.tagId}`,
					aggregation: item.aggregation,
					unit: item.unit ?? tag?.unit ?? null,
					decimals: item.decimals ?? tag?.decimals ?? 1,
					cells,
					tail: {
						max: stat(item.tailMax, Math.max(...values)),
						min: stat(item.tailMin, Math.min(...values)),
						avg: stat(item.tailAvg, values.reduce((a, b) => a + b, 0) / values.length),
						sum: stat(
							item.tailSum,
							values.reduce((a, b) => a + b, 0)
						)
					}
				};
			})
		}));
	}

	/**
	 * 月報の表の模擬（#1232 段 3b）。年月が `YYYY-MM` で月報であることだけ確かめ、JST の各日 1 行
	 * （月の日数・曜日は正しく）に、タグと日だけで決まる値を返す。
	 */
	monthlyReport(id: number, month: string): MonthlyReportTable {
		const report = this.report(id);
		const match = /^(\d{4})-(\d{2})$/.exec(month);
		const y = match ? +match[1] : 0;
		const m = match ? +match[2] : 0;
		if (!match || m < 1 || m > 12 || y < 1970 || y > 9000) {
			throw new DemoValidationError([
				{ field: 'month', message: '年月は YYYY-MM で指定してください' }
			]);
		}
		if (report.kind !== 'monthly') {
			throw new DemoValidationError([{ field: 'reportId', message: '月報の帳票ではありません' }]);
		}
		const offsetMs = 9 * 3_600_000;
		const DAY = 86_400_000;
		const days = new Date(Date.UTC(y, m, 0)).getUTCDate();
		const fromMs = Date.UTC(y, m - 1, 1) - offsetMs;
		const rows = Array.from({ length: days }, (_, d) => ({
			startMs: fromMs + d * DAY,
			endMs: fromMs + (d + 1) * DAY,
			date: `${month}-${String(d + 1).padStart(2, '0')}`,
			weekday: new Date(Date.UTC(y, m - 1, d + 1)).getUTCDay()
		}));
		return {
			reportId: report.id,
			name: report.name,
			title: report.title ?? report.name,
			stampLabels: report.stampLabels,
			revision: report.revision,
			month,
			fromMs,
			toMs: fromMs + days * DAY,
			utcOffsetMs: offsetMs,
			rows,
			pages: this.demoPages(report, rows, (item, d) => 20 + (item.tagId % 7) + Math.sin(d / 5) * 3),
			notes: []
		};
	}

	/**
	 * 年報の表の模擬（#1232 段 3b）。年度が正しく年報であることだけ確かめ、JST の始まりの月（無ければ
	 * 4 月）から 12 か月に、タグと月だけで決まる値を返す。
	 */
	yearlyReport(id: number, year: number): YearlyReportTable {
		const report = this.report(id);
		if (!Number.isInteger(year) || year < 1970 || year > 9000) {
			throw new DemoValidationError([{ field: 'year', message: '年度は YYYY で指定してください' }]);
		}
		if (report.kind !== 'yearly') {
			throw new DemoValidationError([{ field: 'reportId', message: '年報の帳票ではありません' }]);
		}
		const offsetMs = 9 * 3_600_000;
		const startMonth = report.fiscalYearStartMonth ?? 4;
		const rows = Array.from({ length: 12 }, (_, i) => {
			const index = startMonth - 1 + i;
			const ry = year + Math.floor(index / 12);
			const rm = (index % 12) + 1;
			return {
				startMs: Date.UTC(ry, rm - 1, 1) - offsetMs,
				endMs: Date.UTC(ry, rm, 1) - offsetMs,
				year: ry,
				month: rm
			};
		});
		return {
			reportId: report.id,
			name: report.name,
			title: report.title ?? report.name,
			stampLabels: report.stampLabels,
			revision: report.revision,
			fiscalYear: year,
			startMonth,
			fromMs: rows[0].startMs,
			toMs: rows[11].endMs,
			utcOffsetMs: offsetMs,
			rows,
			pages: this.demoPages(report, rows, (item, i) => 20 + (item.tagId % 7) + Math.sin(i / 2) * 3),
			notes: []
		};
	}

	report(id: number): Report {
		const found = this.reports.find((r) => r.id === id);
		if (!found) throw new DemoNotFoundError('reports', id);
		return found;
	}

	#buildReport(id: number, input: ReportInput, revision: number, createdAt: string): Report {
		const errors: FieldError[] = nameErrors((input.name ?? '').trim());
		const name = (input.name ?? '').trim();
		if (name && this.reports.some((r) => r.name === name && r.id !== id)) {
			errors.push({ field: 'name', message: '既に使用されています' });
		}
		if (!['daily', 'monthly', 'yearly'].includes(input.kind)) {
			errors.push({ field: 'kind', message: 'daily・monthly・yearly のどれかにしてください' });
		}
		const pages = (input.pages ?? []).map((page, p) => {
			if (page.items.length === 0) {
				errors.push({
					field: `pages[${p}].items`,
					message: 'ページには項目が 1 つ以上必要です'
				});
			}
			return {
				heading: page.heading?.trim() || null,
				items: page.items.map((item, i): ReportItem => {
					if (!this.tag(item.tagId)) {
						errors.push({
							field: `pages[${p}].items[${i}].tagId`,
							message: `タグ（ID ${item.tagId}）が見つかりません`
						});
					}
					if (item.aggregation !== 'average' && !item.unit?.trim()) {
						errors.push({
							field: `pages[${p}].items[${i}].unit`,
							message: '積算と 1 だった時間は単位が必要です'
						});
					}
					const all = item.aggregation !== 'average';
					return {
						tagId: item.tagId,
						heading: item.heading?.trim() || null,
						aggregation: item.aggregation,
						unit: item.unit?.trim() || null,
						decimals: item.aggregation === 'on_time' ? null : (item.decimals ?? null),
						tailMax: item.tailMax ?? true,
						tailMin: item.tailMin ?? true,
						tailAvg: item.tailAvg ?? true,
						tailSum: item.tailSum ?? all
					};
				})
			};
		});
		if (errors.length > 0) throw new DemoValidationError(errors);
		const now = new Date().toISOString();
		return {
			id,
			name,
			kind: input.kind,
			enabled: input.enabled ?? true,
			title: input.title?.trim() || null,
			stampLabels: (input.stampLabels ?? []).map((l) => l.trim()),
			fiscalYearStartMonth: input.kind === 'yearly' ? (input.fiscalYearStartMonth ?? 4) : null,
			pages,
			revision,
			createdAt,
			updatedAt: now
		};
	}

	createReport(input: ReportInput): Report {
		const id = this.#nextReportId;
		const created = this.#buildReport(id, input, 1, new Date().toISOString());
		this.#nextReportId += 1;
		this.reports = [...this.reports, created];
		return created;
	}

	updateReport(id: number, input: ReportInput): Report {
		const current = this.report(id);
		if (input.expectedRevision === undefined || input.expectedRevision !== current.revision) {
			throw revisionConflict();
		}
		const updated = this.#buildReport(id, input, current.revision + 1, current.createdAt);
		this.reports = this.reports.map((r) => (r.id === id ? updated : r));
		return updated;
	}

	deleteReport(id: number): void {
		this.report(id);
		this.printers.delete(id);
		this.reports = this.reports.filter((r) => r.id !== id);
	}

	duplicateReport(id: number, name: string): Report {
		const source = this.report(id);
		const copy = this.#buildReport(
			this.#nextReportId,
			{ ...source, name, stampLabels: source.stampLabels, expectedRevision: undefined },
			1,
			new Date().toISOString()
		);
		this.#nextReportId += 1;
		this.reports = [...this.reports, copy];
		return copy;
	}
}
