/**
 * Hub の模擬のレジストリ（設計 docs/demo-pages-design.md §3.3）。接続・収集グループ・タグを
 * このタブのメモリだけに持つ（読み直すと初期のデータに戻る）。口（`hubRoutes.ts`）と
 * WebSocket（`hubStream.ts`）が同じ物を見る。型は各 `*Admin.ts` から取る。
 *
 * 検証は最小限の規則だけ（必須・重複・参照の存在・桁数）。本物の Hub の細かい検証は再現しない。
 * `revision` は登録の変更のたびに進み、変更を知らせる listener（`config_changed`）を呼ぶ。
 */
import type {
	CollectionGroup,
	CollectionGroupInput,
	CollectionGroupUpdate,
	DriverInfo,
	ParsedAddress,
	PlcConnection,
	PlcConnectionInput,
	Tag,
	TagDataType,
	TagInput
} from '#lib/banto/tagRegistryAdmin.js';
import {
	publicationRoutes,
	publicationExpectation,
	type GroupPublication,
	type PublicationSettings
} from '#lib/banto/groupPublication.js';
import type { GroupWritePermission, WriteRoute } from '#lib/banto/groupWritePermission.js';
import type { NewlyWritable } from '#lib/banto/newlyWritable.js';
import { hasClearableMark, type NotWritableReason } from '#lib/banto/tagWritePermission.js';
import { demoDrivers } from './hubDrivers';
import { seedConnections, seedGroups, seedTags } from './hubSeed';

/** 持つ形。書込みの可否は印（`readOnlyMark`）だけを持ち、`writable` と理由は返すときに計算する。 */
export type StoredTag = Omit<Tag, 'writable' | 'notWritableReason'>;

/** 本物と同じく、入力の `writable` は値（`null` を含む）によらず断る。 */
function writableFieldErrors(input: TagInput): FieldError[] {
	return 'writable' in input
		? [
				{
					field: 'writable',
					message:
						'タグの入力では書込みの可否を決められません。writable を省いて送ってください（可否はグループの書込みの許可と番地の種類で決まります）。'
				}
			]
		: [];
}

export interface FieldError {
	field: string;
	message: string;
}

/** 検証に失敗した入力（口が 422 `validation` にする）。 */
export class DemoValidationError extends Error {
	constructor(readonly fieldErrors: FieldError[]) {
		super(fieldErrors.map((e) => e.message).join(' / '));
	}
}

/** 重複・参照の残りなどで断る（口が 409 `conflict` にする）。 */
export class DemoConflictError extends Error {}

/** 無い id（口が 404 `not_found` にする）。 */
export class DemoNotFoundError extends Error {
	constructor(
		readonly resource: string,
		readonly id: number
	) {
		super(`${resource}/${id}`);
	}
}

/** `expectedRevision` が合わない（口が 409 `tag_revision_conflict` にする）。 */
export class DemoRevisionConflictError extends Error {
	constructor(readonly current: Tag) {
		super('他の人が先にこのタグを変更しました');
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
	'f64',
	'string'
];

export type RegistryListener = (revision: number) => void;

export class HubRegistry {
	connections: PlcConnection[] = seedConnections();
	groups: CollectionGroup[] = seedGroups();
	tags: StoredTag[] = seedTags();
	readonly #publication = new Map<number, PublicationSettings>();
	readonly drivers: DriverInfo[] = demoDrivers();
	revision = 1;
	/**
	 * `POST /api/tags/{id}/write` の模擬で書いた値（タグ ID → 現在値）。値の購読の模擬
	 * （`hubStream.ts`）は、あればタグごとの合成の値の代わりにこれを返す。このタブのメモリだけ。
	 */
	readonly writtenValues = new Map<number, number | string>();
	#nextConnectionId = 1 + Math.max(0, ...this.connections.map((c) => c.id));
	#nextGroupId = 1 + Math.max(0, ...this.groups.map((g) => g.id));
	#nextTagId = 1 + Math.max(0, ...this.tags.map((t) => t.id));
	readonly #listeners = new Set<RegistryListener>();

	/** 登録が変わったときの通知（解除の関数を返す）。 */
	onChange(listener: RegistryListener): () => void {
		this.#listeners.add(listener);
		return () => this.#listeners.delete(listener);
	}

	#changed(): void {
		this.revision += 1;
		for (const listener of [...this.#listeners]) listener(this.revision);
	}

	connection(id: number): PlcConnection | undefined {
		return this.connections.find((c) => c.id === id);
	}

	publication(id: number): GroupPublication {
		if (!this.group(id)) throw new DemoNotFoundError('collection-groups', id);
		const tags = this.tags.filter((t) => t.collectionGroupId === id);
		const defaults = { rest: true, grpc: true, mcp: true, mqtt: true, opcua: true };
		return {
			groupId: id,
			configured: { ...(this.#publication.get(id) ?? defaults) },
			filtersApplied: defaults,
			writeFiltersApplied: ['rest', 'grpc', 'mcp'],
			tagCount: tags.length,
			writableTagCount: tags.filter((t) => this.tagWritable(t)).length,
			mqttRetainedDeletionCount: 0,
			mqttRetainedUnavailableCount: 0,
			activity: {
				websocketSubscriptions: 0,
				grpcSubscriptions: 0,
				restRecentKeys: { count: 0, lowerBound: false },
				mcpRecentKeys: { count: 0, lowerBound: false },
				windowSeconds: 300,
				grpcRunning: false,
				mqttRunning: false,
				mqttConnected: false,
				opcuaState: 'stopped'
			}
		};
	}

	setPublication(id: number, next: PublicationSettings, expected: string | null): GroupPublication {
		const current = this.publication(id);
		if (
			!next ||
			Object.keys(next).length !== publicationRoutes.length ||
			publicationRoutes.some((route) => typeof next[route] !== 'boolean')
		)
			throw new DemoValidationError([
				{ field: 'configured', message: '5 経路すべてを指定してください' }
			]);
		if (expected !== null && expected !== publicationExpectation(current))
			throw new DemoConflictError('公開設定が変わりました。最新の状態を確認してください。');
		if (publicationRoutes.some((route) => current.configured[route] !== next[route])) {
			this.#publication.set(id, { ...next });
			this.#changed();
		}
		return this.publication(id);
	}

	/** 書込みに使える公開中の経路。 */
	#writeRoutes(groupId: number): WriteRoute[] {
		const configured = this.#publication.get(groupId);
		return (['rest', 'grpc', 'mcp'] as const).filter((route) => configured?.[route] ?? true);
	}

	writePermission(id: number): GroupWritePermission {
		const group = this.group(id);
		if (!group) throw new DemoNotFoundError('collection-groups', id);
		const tags = this.tags.filter((t) => t.collectionGroupId === id);
		const opposite = { ...group, writable: !group.writable };
		const { configured } = this.publication(id);
		const named = (list: StoredTag[]) => list.map((t) => ({ id: t.id, name: t.name }));
		return {
			groupId: id,
			writable: group.writable,
			applied: true,
			held: false,
			tagCount: tags.length,
			switchedTags: named(
				tags.filter((t) => this.tagWritable(t) !== this.tagWritable(t, opposite))
			),
			readOnlyTags: named(tags.map((t) => this.tagView(t)).filter(hasClearableMark)),
			heartbeatTags: tags.filter((t) => t.writeKind === 'heartbeat').map((t) => t.name),
			writeRoutes: this.#writeRoutes(id),
			// ヘッダに載せるので ASCII にする。
			confirmation: encodeURIComponent(JSON.stringify([group, configured, tags]))
		};
	}

	#confirmedPermission(id: number, expected: string): GroupWritePermission {
		const current = this.writePermission(id);
		if (expected === current.confirmation) return current;
		throw new DemoConflictError(
			'書込みの許可か、対象のタグ・公開の設定が変わりました。最新の内容を確認してからやり直してください。'
		);
	}

	/** 「以前の設定で読み取り専用」の印を外す（本物の `clear_read_only`）。 */
	clearReadOnly(id: number, body: unknown, expected: string): GroupWritePermission {
		const current = this.#confirmedPermission(id, expected);
		const tagIds = (body as { tagIds?: unknown } | null)?.tagIds;
		const known = new Set(current.readOnlyTags.map((t) => t.id));
		if (!Array.isArray(tagIds) || tagIds.length === 0 || !tagIds.every((t) => known.has(t))) {
			throw new DemoValidationError([
				{ field: 'tagIds', message: '「以前の設定で読み取り専用」のタグから選んでください' }
			]);
		}
		this.#apply({
			tags: this.tags.map((t) =>
				tagIds.includes(t.id) ? { ...t, readOnlyMark: false, revision: t.revision + 1 } : t
			)
		});
		return this.writePermission(id);
	}

	setWritePermission(id: number, body: unknown, expected: string): GroupWritePermission {
		const writable = (body as { writable?: unknown } | null)?.writable;
		if (typeof writable !== 'boolean' || Object.keys(body as object).length !== 1) {
			throw new DemoValidationError([
				{ field: 'writable', message: 'writable だけを指定してください' }
			]);
		}
		const current = this.#confirmedPermission(id, expected);
		if (current.writable === writable) return current;
		if (!writable && current.heartbeatTags.length > 0) {
			throw new DemoValidationError([
				{
					field: 'writable',
					message: `生存信号のタグ（${current.heartbeatTags.join('、')}）があるため、書込みの許可を外せません。`
				}
			]);
		}
		this.#apply({ groups: this.groups.map((g) => (g.id === id ? { ...g, writable } : g)) });
		return this.writePermission(id);
	}

	group(id: number): CollectionGroup | undefined {
		return this.groups.find((g) => g.id === id);
	}

	tag(id: number): StoredTag | undefined {
		return this.tags.find((t) => t.id === id);
	}

	// --- 接続 -----------------------------------------------------------

	#validateConnection(input: PlcConnectionInput, selfId: number | null): void {
		const errors: FieldError[] = [];
		const name = (input.name ?? '').trim();
		if (name === '') errors.push({ field: 'name', message: '名前は必須です' });
		else if (/[.*]/.test(name)) {
			errors.push({ field: 'name', message: '名前に . と * は使えません' });
		} else if (this.connections.some((c) => c.name === name && c.id !== selfId)) {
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
			simulation: input.simulation,
			settings: { ...input.settings }
		};
		this.connections = [...this.connections, created];
		this.#changed();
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
			simulation: input.simulation,
			settings: { ...input.settings }
		};
		this.#apply({ connections: this.connections.map((c) => (c.id === id ? updated : c)) });
		return updated;
	}

	/** 配下のグループ・タグごと消す（本物の `cascade_delete_tx`。応答は 204 で、件数は監査にだけ載る）。 */
	deleteConnection(id: number): { deletedGroups: number; deletedTags: number } {
		if (!this.connection(id)) throw new DemoNotFoundError('plc-connections', id);
		const groupIds = new Set(this.groups.filter((g) => g.plcConnectionId === id).map((g) => g.id));
		const deletedTags = this.tags.filter((t) => groupIds.has(t.collectionGroupId)).length;
		this.tags = this.tags.filter((t) => !groupIds.has(t.collectionGroupId));
		for (const groupId of groupIds) this.#publication.delete(groupId);
		this.groups = this.groups.filter((g) => !groupIds.has(g.id));
		this.connections = this.connections.filter((c) => c.id !== id);
		this.#changed();
		return { deletedGroups: groupIds.size, deletedTags };
	}

	// --- 収集グループ -----------------------------------------------------

	#validateGroup(input: CollectionGroupInput | CollectionGroupUpdate, selfId: number | null): void {
		const errors: FieldError[] = [];
		const name = (input.name ?? '').trim();
		if (name === '') errors.push({ field: 'name', message: '名前は必須です' });
		else if (/[.*]/.test(name)) {
			errors.push({ field: 'name', message: '名前に . と * は使えません' });
		} else if (
			this.groups.some(
				(g) => g.name === name && g.plcConnectionId === input.plcConnectionId && g.id !== selfId
			)
		) {
			errors.push({ field: 'name', message: '同じ接続に同じ名前のグループがあります' });
		}
		if (!this.connection(input.plcConnectionId)) {
			errors.push({ field: 'plcConnectionId', message: '接続が見つかりません' });
		}
		if (!Number.isFinite(input.periodMs) || input.periodMs < 100) {
			errors.push({ field: 'periodMs', message: '周期は 100ms 以上です' });
		}
		if (errors.length > 0) throw new DemoValidationError(errors);
	}

	/**
	 * 書けない理由（本物の `write_permission.rs`。書けるなら `null`）。デモには書込みに対応
	 * しないドライバが無いので、`driver` は返さない。
	 */
	#notWritableReason(tag: StoredTag, group: CollectionGroup | undefined): NotWritableReason | null {
		if (!group) return 'unknown';
		if (tag.tagKind !== 'internal') {
			if (tag.tagKind !== 'plc' || this.connection(group.plcConnectionId)?.protocol === 'push') {
				return 'kind';
			}
			const parsed = this.parseAddress(group.plcConnectionId, tag);
			if (!parsed.ok) return 'unknown';
			if (parsed.writableArea !== true) return 'address';
		}
		if (!group.writable) return 'group';
		return tag.readOnlyMark ? 'readOnlyMark' : null;
	}

	/** 実効の可否。 */
	tagWritable(tag: StoredTag, group = this.group(tag.collectionGroupId)): boolean {
		return this.#notWritableReason(tag, group) === null;
	}

	/** 管理の口が返す形（`writable` は実効の値）。 */
	tagView(tag: StoredTag): Tag {
		const notWritableReason = this.#notWritableReason(tag, this.group(tag.collectionGroupId));
		return { ...tag, writable: notWritableReason === null, notWritableReason };
	}

	tagViews(): Tag[] {
		return this.tags.map((t) => this.tagView(t));
	}

	#unwritableHeartbeats(): StoredTag[] {
		return this.tags.filter((t) => t.writeKind === 'heartbeat' && !this.tagWritable(t));
	}

	/**
	 * 設定を差し替える。書けない生存信号のタグが新しく生まれる変更は、元に戻して断る（本物の
	 * `new_unwritable_heartbeats`。前から書けないものは数えない）。`dryRun` は検査だけ。
	 */
	#apply(
		next: Partial<Pick<HubRegistry, 'connections' | 'groups' | 'tags'>>,
		dryRun = false
	): void {
		const before = { connections: this.connections, groups: this.groups, tags: this.tags };
		const known = new Set(this.#unwritableHeartbeats().map((t) => t.id));
		Object.assign(this, next);
		const broken = this.#unwritableHeartbeats().filter((t) => !known.has(t.id));
		if (broken.length > 0 || dryRun) Object.assign(this, before);
		if (broken.length > 0) {
			const names = broken.map((t) => t.name).join('、');
			throw new DemoValidationError([
				{
					field: 'configuration',
					message: `生存信号のタグ（${names}）に書き込めなくなるため、保存できません。書込みを許可しているグループの、書き込める番地に置いてください。`
				}
			]);
		}
		if (!dryRun) this.#changed();
	}

	/**
	 * タグを `after` にすると新しく書けるようになるタグ（本物の `newly_writable_tags`）: 新しい
	 * タグ、書けなかったタグ、書込みに使える経路が増えるグループへ移ったタグ。
	 */
	#newlyWritable(after: StoredTag[]): NewlyWritable {
		const old = new Map(this.tags.map((t) => [t.id, t]));
		const routes = new Map(this.groups.map((g) => [g.id, this.#writeRoutes(g.id)]));
		const gainsRoute = (from: number, to: number) =>
			(routes.get(to) ?? []).some((route) => !routes.get(from)?.includes(route));
		const added = after.filter((tag) => {
			const before = old.get(tag.id);
			if (before === tag || !this.tagWritable(tag)) return false;
			return (
				!before ||
				!this.tagWritable(before) ||
				gainsRoute(before.collectionGroupId, tag.collectionGroupId)
			);
		});
		const groups = this.groups.flatMap((group) => {
			const tags = added.filter((t) => t.collectionGroupId === group.id);
			if (tags.length === 0) return [];
			return [
				{
					groupId: group.id,
					connectionName: this.connection(group.plcConnectionId)?.name ?? '',
					groupName: group.name,
					tags: tags.map((t) => t.name),
					writeRoutes: routes.get(group.id) ?? []
				}
			];
		});
		const targets = added.map((t) => [
			old.has(t.id) ? t.id : null,
			t.collectionGroupId,
			t.name,
			t.address,
			t.dataType
		]);
		const contents = groups.map((g) => [g.groupId, g.writeRoutes]);
		// ヘッダに載せるので ASCII にする。
		return { confirmation: encodeURIComponent(JSON.stringify([contents, targets])), groups };
	}

	/**
	 * タグの保存。確認の値（`expected`。無ければ見ない）が合わなければ断る。`dryRun` は保存せず、
	 * 新しく書けるようになるタグを返す。
	 */
	#saveTags(after: StoredTag[], dryRun: boolean, expected: string | null): NewlyWritable {
		const newlyWritable = this.#newlyWritable(after);
		this.#apply({ tags: after }, true);
		if (dryRun) return newlyWritable;
		if (expected !== null && expected !== newlyWritable.confirmation) {
			throw new DemoConflictError(
				'書けるようになるタグか、公開の設定が変わりました。最新の内容を確認してからやり直してください。'
			);
		}
		this.#apply({ tags: after });
		return newlyWritable;
	}

	createGroup(input: CollectionGroupInput): CollectionGroup {
		this.#validateGroup(input, null);
		const created: CollectionGroup = {
			id: this.#nextGroupId++,
			name: input.name.trim(),
			plcConnectionId: input.plcConnectionId,
			periodMs: input.periodMs,
			enabled: input.enabled,
			writable: input.writable ?? true,
			querySql: null
		};
		this.groups = [...this.groups, created];
		this.#changed();
		return created;
	}

	updateGroup(id: number, input: CollectionGroupUpdate): CollectionGroup {
		const current = this.group(id);
		if (!current) throw new DemoNotFoundError('collection-groups', id);
		if ('writable' in input) {
			throw new DemoValidationError([
				{ field: 'writable', message: 'グループの更新では書込みの許可を変えられません' }
			]);
		}
		this.#validateGroup(input, id);
		const updated: CollectionGroup = {
			...current,
			name: input.name.trim(),
			plcConnectionId: input.plcConnectionId,
			periodMs: input.periodMs,
			enabled: input.enabled
		};
		this.#apply({ groups: this.groups.map((g) => (g.id === id ? updated : g)) });
		return updated;
	}

	/** 属するタグごと消す（本物の `cascade_delete_tx`。応答は 204 で、件数は監査にだけ載る）。 */
	deleteGroup(id: number): { deletedTags: number } {
		if (!this.group(id)) throw new DemoNotFoundError('collection-groups', id);
		const deletedTags = this.tags.filter((t) => t.collectionGroupId === id).length;
		this.tags = this.tags.filter((t) => t.collectionGroupId !== id);
		this.#publication.delete(id);
		this.groups = this.groups.filter((g) => g.id !== id);
		this.#changed();
		return { deletedTags };
	}

	// --- タグ -----------------------------------------------------------

	/** 1 本のタグの入力の検証。`pending` は同じ一括の中の、まだ登録していない名前。 */
	validateTag(
		input: TagInput,
		selfId: number | null,
		pending: StoredTag[] = [],
		checkNameDup = true
	): FieldError[] {
		const errors: FieldError[] = [];
		const name = (input.name ?? '').trim();
		if (name === '') errors.push({ field: 'name', message: '名前は必須です' });
		else if (/[.*]/.test(name)) {
			errors.push({ field: 'name', message: '名前に . と * は使えません' });
		}
		const group = this.group(input.collectionGroupId);
		if (!group) errors.push({ field: 'collectionGroupId', message: 'グループが見つかりません' });
		else if (
			checkNameDup &&
			name !== '' &&
			[...this.tags, ...pending].some(
				(t) => t.name === name && t.collectionGroupId === group.id && t.id !== selfId
			)
		) {
			errors.push({ field: 'name', message: '同じグループに同じ名前のタグがあります' });
		}
		if (!DATA_TYPES.includes(input.dataType)) {
			errors.push({ field: 'dataType', message: 'データ型が正しくありません' });
		}
		if ((input.tagKind ?? 'plc') === 'plc' && (input.address ?? '').trim() === '') {
			errors.push({ field: 'address', message: 'アドレスは必須です' });
		}
		if (!Number.isInteger(input.decimals) || input.decimals < 0 || input.decimals > 6) {
			errors.push({ field: 'decimals', message: '小数の桁は 0〜6 です' });
		}
		if (input.dataType === 'string') {
			const len = input.stringLength;
			if (len == null || !Number.isInteger(len) || len < 1 || len > 128) {
				errors.push({ field: 'stringLength', message: '文字列の長さは 1〜128 です' });
			}
		}
		// 更新で writeKind を省けば保存済みを残すので、合成した値で見る。
		const mergedKind =
			input.writeKind ?? (selfId === null ? undefined : this.tag(selfId)?.writeKind) ?? 'normal';
		const tagKind = input.tagKind ?? 'plc';
		const push = group && this.connection(group.plcConnectionId)?.protocol === 'push';
		if (mergedKind === 'heartbeat' && (tagKind === 'db' || tagKind === 'computed' || push)) {
			errors.push({
				field: 'writeKind',
				message: '生存信号（heartbeat）は書き込み可のタグにだけ設定できます'
			});
		}
		return errors;
	}

	#buildTag(id: number, input: TagInput, revision: number, current?: StoredTag): StoredTag {
		return {
			id,
			name: input.name.trim(),
			// 更新で省けば保存済みを残す。空文字なら消す（tagRegistryAdmin の約束）。
			comment: input.comment ?? current?.comment ?? '',
			collectionGroupId: input.collectionGroupId,
			address: (input.address ?? '').trim(),
			dataType: input.dataType,
			stringLength: input.dataType === 'string' ? (input.stringLength ?? null) : null,
			stringEncoding: input.stringEncoding ?? 'utf8',
			rawLo: input.rawLo ?? null,
			rawHi: input.rawHi ?? null,
			engLo: input.engLo ?? null,
			engHi: input.engHi ?? null,
			unit: input.unit ?? null,
			decimals: input.decimals,
			enabled: input.enabled,
			// 入力では変えられない。作成は印なし、更新は今の印を保つ。
			readOnlyMark: current?.readOnlyMark ?? false,
			writeKind: input.writeKind ?? current?.writeKind ?? 'normal',
			tagKind: input.tagKind ?? 'plc',
			expression: input.expression ?? null,
			retain: input.retain ?? false,
			revision
		};
	}

	createTag(input: TagInput, expected: string | null = null): Tag {
		const rejected = writableFieldErrors(input);
		if (rejected.length > 0) throw new DemoValidationError(rejected);
		const errors = this.validateTag(input, null);
		if (errors.length > 0) throw new DemoValidationError(errors);
		const created = this.#buildTag(this.#nextTagId, input, 1);
		this.#saveTags([...this.tags, created], false, expected);
		this.#nextTagId += 1;
		return this.tagView(created);
	}

	updateTag(id: number, input: TagInput, expected: string | null = null): Tag {
		const current = this.tag(id);
		if (!current) throw new DemoNotFoundError('tags', id);
		const rejected = writableFieldErrors(input);
		if (rejected.length > 0) throw new DemoValidationError(rejected);
		if (input.expectedRevision !== undefined && input.expectedRevision !== current.revision) {
			throw new DemoRevisionConflictError(this.tagView(current));
		}
		const errors = this.validateTag(input, id);
		if (errors.length > 0) throw new DemoValidationError(errors);
		const updated = this.#buildTag(id, input, current.revision + 1, current);
		const after = this.tags.map((t) => (t.id === id ? updated : t));
		this.#saveTags(after, false, expected);
		return this.tagView(updated);
	}

	deleteTag(id: number): void {
		if (!this.tag(id)) throw new DemoNotFoundError('tags', id);
		this.tags = this.tags.filter((t) => t.id !== id);
		this.#changed();
	}

	/** 一括の作成。エラーがあれば 1 本も作らない。`dryRun` は検証だけ。 */
	createTagsBatch(inputs: TagInput[], dryRun: boolean, expected: string | null = null) {
		const rejected = inputs.flatMap((input, index) => {
			const fieldErrors = writableFieldErrors(input);
			return fieldErrors.length > 0 ? [{ index, fieldErrors }] : [];
		});
		if (rejected.length > 0) return { ok: false, dryRun, count: 0, errors: rejected };
		const errors: { index: number; fieldErrors: FieldError[] }[] = [];
		const pending: StoredTag[] = [];
		let nextId = this.#nextTagId;
		inputs.forEach((input, index) => {
			const fieldErrors = this.validateTag(input, null, pending);
			if (fieldErrors.length > 0) errors.push({ index, fieldErrors });
			else pending.push(this.#buildTag(nextId++, input, 1));
		});
		if (errors.length > 0) return { ok: false, dryRun, count: inputs.length, errors };
		const newlyWritable = this.#saveTags([...this.tags, ...pending], dryRun, expected);
		if (dryRun) return { ok: true, dryRun, count: inputs.length, errors, newlyWritable };
		this.#nextTagId = nextId;
		return {
			ok: true,
			dryRun,
			count: pending.length,
			errors,
			tags: pending.map((t) => this.tagView(t))
		};
	}

	updateTagsBatch(
		rows: (TagInput & { id: number })[],
		dryRun: boolean,
		expected: string | null = null
	) {
		const rejected = rows.flatMap((row, index) => {
			const fieldErrors = writableFieldErrors(row);
			return fieldErrors.length > 0 ? [{ index, id: row.id, fieldErrors }] : [];
		});
		if (rejected.length > 0) return { ok: false, dryRun, count: 0, errors: rejected };
		const errors: { index: number; id: number; fieldErrors: FieldError[] }[] = [];
		const updates: StoredTag[] = [];
		rows.forEach((row, index) => {
			const current = this.tag(row.id);
			if (!current) {
				errors.push({
					index,
					id: row.id,
					fieldErrors: [{ field: 'id', message: 'タグが見つかりません' }]
				});
				return;
			}
			// 名前の一意は、更新を当てた後の状態で下で見る（同じバッチの他の行を含む）。
			const fieldErrors = this.validateTag(row, row.id, [], false);
			// 単体 PUT と違い 409 ではなく行エラー（本物の update_batch_tx と同じ形）。
			if (row.expectedRevision !== undefined && row.expectedRevision !== current.revision) {
				fieldErrors.push({
					field: 'expectedRevision',
					message: '他のクライアントがこのタグを更新済みです。再読込してから保存してください。'
				});
			}
			if (fieldErrors.length > 0) errors.push({ index, id: row.id, fieldErrors });
			else updates.push(this.#buildTag(row.id, row, current.revision + 1, current));
		});
		if (errors.length === 0) {
			const after = new Map(this.tags.map((t) => [t.id, t]));
			for (const u of updates) after.set(u.id, u);
			const counts = new Map<string, number>();
			for (const t of after.values()) {
				const key = `${t.collectionGroupId}|${t.name}`;
				counts.set(key, (counts.get(key) ?? 0) + 1);
			}
			rows.forEach((row, index) => {
				const u = after.get(row.id)!;
				if ((counts.get(`${u.collectionGroupId}|${u.name}`) ?? 0) > 1) {
					errors.push({
						index,
						id: row.id,
						fieldErrors: [{ field: 'name', message: '同じグループに同じ名前のタグがあります' }]
					});
				}
			});
		}
		if (errors.length > 0) return { ok: false, dryRun, count: rows.length, errors };
		const byId = new Map(updates.map((t) => [t.id, t]));
		const after = this.tags.map((t) => byId.get(t.id) ?? t);
		const newlyWritable = this.#saveTags(after, dryRun, expected);
		if (dryRun) return { ok: true, dryRun, count: rows.length, errors, newlyWritable };
		return {
			ok: true,
			dryRun,
			count: updates.length,
			errors,
			tags: updates.map((t) => this.tagView(t))
		};
	}

	deleteTagsBatch(ids: number[]) {
		const errors = ids.flatMap((id, index) =>
			this.tag(id)
				? []
				: [{ index, id, fieldErrors: [{ field: 'id', message: 'タグが見つかりません' }] }]
		);
		if (errors.length > 0) return { ok: false, count: ids.length, errors };
		const drop = new Set(ids);
		this.tags = this.tags.filter((t) => !drop.has(t.id));
		this.#changed();
		return { ok: true, count: ids.length, errors };
	}

	groupCounts(): { collectionGroupId: number; tagCount: number }[] {
		return this.groups.map((g) => ({
			collectionGroupId: g.id,
			tagCount: this.tags.filter((t) => t.collectionGroupId === g.id).length
		}));
	}

	/** `接続名.グループ名.タグ名`（購読・値の `tag`）。 */
	externalName(tag: StoredTag): string | null {
		const group = this.group(tag.collectionGroupId);
		const connection = group ? this.connection(group.plcConnectionId) : undefined;
		return group && connection ? `${connection.name}.${group.name}.${tag.name}` : null;
	}

	/** `GET /api/tag-catalog`（camelCase の生の形。`tagMonitorAdmin.ts` が snake_case に直す）。 */
	catalog(): { revision: number; tags: unknown[] } {
		const entries = this.tags.flatMap((tag) => {
			const group = this.group(tag.collectionGroupId);
			const connection = group ? this.connection(group.plcConnectionId) : undefined;
			if (!group || !connection) return [];
			return [
				{
					externalName: `${connection.name}.${group.name}.${tag.name}`,
					tagKey: `tag:${tag.id}`,
					ids: [connection.id, group.id, tag.id],
					connection: connection.name,
					group: group.name,
					name: tag.name,
					address: tag.address,
					dataType: tag.dataType,
					unit: tag.unit,
					decimals: tag.decimals,
					periodMs: group.periodMs,
					enabled: tag.enabled && group.enabled && connection.enabled,
					writable: this.tagWritable(tag),
					tagKind: tag.tagKind,
					expression: tag.expression,
					retain: tag.retain,
					simulation: connection.simulation
				}
			];
		});
		return { revision: this.revision, tags: entries };
	}

	/** アドレスの解析（最小限の規則: 形が合うかだけ。細かい範囲の検証は再現しない）。 */
	parseAddress(
		connectionId: number,
		item: {
			tagKind: string;
			address: string;
			dataType: string;
			stringLength?: number | null;
		}
	): ParsedAddress {
		const address = (item.address ?? '').trim();
		if (address === '') return { ok: false, message: 'アドレスを入力してください' };
		const connection = this.connection(connectionId);
		if (item.tagKind !== 'plc' || !connection) {
			return {
				ok: true,
				canonical: address,
				area: null,
				writableArea: null,
				index: null,
				bit: null,
				wordCount: null
			};
		}
		const wordCount = ['i32', 'u32', 'f32'].includes(item.dataType)
			? 2
			: ['i64', 'u64', 'f64'].includes(item.dataType)
				? 4
				: item.dataType === 'string'
					? Number.isInteger(item.stringLength) &&
						(item.stringLength as number) >= 1 &&
						(item.stringLength as number) <= 128
						? (item.stringLength as number)
						: null
					: 1;
		if (connection.protocol === 'modbus-tcp') {
			const m = /^([0134])(\d{4,5})$/.exec(address);
			if (!m) return { ok: false, message: 'Modbus のアドレスは 40001 のような形です' };
			return {
				ok: true,
				canonical: address,
				area: m[1],
				writableArea: m[1] === '0' || m[1] === '4',
				index: Number(m[2]) - 1,
				bit: null,
				wordCount
			};
		}
		const m = /^([A-Za-z]{1,2})(\d+)$/.exec(address);
		if (!m) return { ok: false, message: 'アドレスは D100・M10 のような形です' };
		const area = m[1].toUpperCase();
		return {
			ok: true,
			canonical: `${area}${m[2]}`,
			area,
			writableArea: true,
			index: Number(m[2]),
			bit: null,
			wordCount
		};
	}

	/**
	 * アドレスを動かす（`POST /api/tags/offset-addresses` の模擬）。`points` は型のワード数 × `n`、
	 * `words` は `n` ワード。動かした後は `parseAddress` で解析し直す（本物と同じ「動かして再検証」）。
	 * 末尾の数字は十進で扱う（`parseAddress` と同じ最小の規則）。接続が無い・範囲外・解析できない行は
	 * その行だけ `ok: false`。
	 */
	offsetAddress(item: {
		connectionId: number;
		tagKind?: string;
		address: string;
		dataType: string;
		stringLength?: number | null;
		n: number;
		unit: 'points' | 'words';
	}): ParsedAddress {
		const tagKind = item.tagKind ?? 'plc';
		const connection = this.connection(item.connectionId);
		if (!connection) return { ok: false, message: `接続 ${item.connectionId} が見つかりません` };
		const base = this.parseAddress(item.connectionId, {
			tagKind,
			address: item.address,
			dataType: item.dataType,
			stringLength: item.stringLength
		});
		if (!base.ok || tagKind !== 'plc') return base;
		const perPoint =
			item.dataType === 'string' ? Math.max(1, item.stringLength ?? 1) : (base.wordCount ?? 1);
		const step = item.unit === 'points' ? item.n * perPoint : item.n;
		const address = item.address.trim();
		const digits = /^([A-Za-z]{1,2})(\d+)$/.exec(address) ?? /^([0134])(\d{4,5})$/.exec(address);
		if (!digits) return { ok: false, message: 'アドレスを動かせません' };
		const next = Number(digits[2]) + step;
		if (
			!Number.isSafeInteger(next) ||
			next < 0 ||
			(connection.protocol === 'modbus-tcp' && next < 1)
		) {
			return { ok: false, message: 'アドレスの範囲外です' };
		}
		const moved = `${digits[1]}${String(next).padStart(digits[2].length, '0')}`;
		return this.parseAddress(item.connectionId, {
			tagKind,
			address: moved,
			dataType: item.dataType,
			stringLength: item.stringLength
		});
	}
}
