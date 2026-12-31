/**
 * Hub の口の模擬（設計 docs/demo-pages-design.md §3.3）。`/tags` の画面が使う登録の口
 * （接続・収集グループ・タグの一覧と登録・編集・削除、単体と一括、アドレスの解析）と、
 * 値の購読の前提の catalog。状態は {@link HubRegistry}（このタブのメモリだけ）。
 *
 * どの口が要るかは、デモのビルドで `/tags` を開き、模擬の「口がありません」の警告から
 * 拾った（2026-11-22・2026-11-23）。応答の型は各 `*Admin.ts` から取る（模擬の側で書き直さない）。
 * 本物の Hub にあって、ここに無い口（接続テスト・時計・診断・設定パッケージなど）は 501
 * （デモの対象外）になる。
 */
import {
	json,
	noContent,
	type DemoHttpRoute,
	type DemoRequest
} from '@banto-industrial/demo-backend';
import { demoKeyRoutes } from './apiKeys';
import type { ListParams, ListResult } from '@banto/admin-core';
import type { PublicationSettings } from '#lib/banto/groupPublication.js';
import type { GroupWritePermission } from '#lib/banto/groupWritePermission.js';
import type { HeartbeatEntry } from '#lib/banto/heartbeat.js';
import type { LocalAdminStatus } from '#lib/banto/localAdmin.js';
import type { CollectionTimingResponse, RawStatusResponse } from '#lib/banto/hubStatus.js';
import type { LoadedOpcUaSettings } from '#lib/banto/opcuaSettingsAdmin.js';
import type { PendingChange } from '#lib/banto/pendingChangesAdmin.js';
import type { AdminWriteTarget } from '#lib/banto/tagWrite.js';
import type {
	CollectionGroupInput,
	CollectionGroupUpdate,
	ParseAddressItem,
	PlcConnectionInput,
	PlcConnectionTestResult,
	Tag,
	TagInput
} from '#lib/banto/tagRegistryAdmin.js';
import {
	DemoConflictError,
	DemoNotFoundError,
	DemoRevisionConflictError,
	DemoValidationError,
	HubRegistry
} from './hubState';

/** `GET /api/status` の模擬（接続は登録の中身から、収集は動いている・外部への出力は無効）。 */
function statusOf(registry: HubRegistry): RawStatusResponse {
	return {
		version: 'demo',
		revision: registry.revision,
		lastConfigError: null,
		connections: [],
		writeEnabled: false,
		writeWasEnabledBeforeRestart: false,
		mqtt: { enabled: false, connected: false },
		grpc: { enabled: false, port: 0 },
		collectionState: 'running',
		collectionMode: 'configured',
		lastRuntimeError: null,
		system: {
			cpuPercent: 0,
			processMemoryBytes: 0,
			hostMemoryUsedBytes: 0,
			hostMemoryTotalBytes: 0
		},
		dbSource: [],
		ingest: [],
		sink: { sidecar: { state: 'unknown', lastSeenAt: null }, groups: [] }
	};
}

/** `GET /api/collection/timing` の模擬（収集は動いていて、遅れは無い）。 */
function collectionTimingOf(registry: HubRegistry): CollectionTimingResponse {
	return {
		running: true,
		groups: registry.groups.map((group) => ({
			groupId: group.id,
			groupName: group.name,
			connectionId: group.plcConnectionId,
			connectionName:
				registry.connections.find((c) => c.id === group.plcConnectionId)?.name ?? null,
			periodMs: group.periodMs,
			lateThresholdMs: Math.min(Math.floor(group.periodMs / 2), 500),
			recorded: 0,
			lastLateMs: 0,
			maxLateMs: 0,
			overCount: 0,
			skipped: 0,
			maxLateBreakdown: null,
			lastReadMs: null,
			maxReadMs: null
		})),
		save: {
			queuedRows: 0,
			unsavedRows: 0,
			droppedRows: 0,
			rejectedRows: 0,
			lateThresholdMs: 1500,
			currentWaitMs: null,
			lastSaveMs: null,
			maxSaveMs: 0,
			lateCount: 0
		}
	};
}

/** 登録の失敗を本物の Hub と同じ形の応答にする。 */
function failure(error: unknown): Response {
	if (error instanceof DemoValidationError) {
		return json({ kind: 'validation', field_errors: error.fieldErrors }, { status: 422 });
	}
	if (error instanceof DemoNotFoundError) {
		return json(
			{ kind: 'not_found', resource: error.resource, id: String(error.id) },
			{ status: 404 }
		);
	}
	if (error instanceof DemoConflictError) {
		return json({ kind: 'conflict', message: error.message }, { status: 409 });
	}
	if (error instanceof DemoRevisionConflictError) {
		return json(
			{ error: 'tag_revision_conflict', message: error.message, tag: error.current },
			{ status: 409 }
		);
	}
	throw error;
}

/** 書込みの許可を変える口。確認した内容のヘッダが無ければ 428。 */
function confirmedPermission(
	change: (id: number, body: unknown, expected: string) => GroupWritePermission
) {
	return async (req: DemoRequest): Promise<Response> => {
		const expected = req.headers.get('X-Banto-Expected-Write-Permission');
		if (expected === null) {
			return json(
				{
					error: 'confirmation_required',
					message: '書込みの許可を変える前に、今の内容を確認してください。'
				},
				{ status: 428 }
			);
		}
		return json(change(idOf(req), await req.json(), expected));
	};
}

/** 口の本体を包み、登録の失敗を応答にする。 */
function guarded(handle: (req: DemoRequest) => Response | Promise<Response>) {
	return async (req: DemoRequest): Promise<Response> => {
		try {
			return await handle(req);
		} catch (error) {
			return failure(error);
		}
	};
}

function idOf(req: DemoRequest): number {
	return Number(req.params.id);
}

/** `POST /api/tags/list` の絞り込み・並べ替え・ページング（`ListParams`）の最小の実装。 */
function listTags(tags: Tag[], params: ListParams): ListResult<Tag> {
	const search = params.search?.trim().toLowerCase();
	let rows = tags.filter((tag) => {
		if (search) {
			const hit = [tag.name, tag.comment, tag.address, tag.unit ?? ''].some((text) =>
				text.toLowerCase().includes(search)
			);
			if (!hit) return false;
		}
		return (params.filters ?? []).every((filter) => {
			const value = (tag as unknown as Record<string, unknown>)[filter.field];
			const operand = filter.value;
			switch (filter.op) {
				case 'eq':
					return value === operand;
				case 'ne':
					return value !== operand;
				case 'contains':
					return String(value ?? '')
						.toLowerCase()
						.includes(String(operand ?? '').toLowerCase());
				case 'starts_with':
					return String(value ?? '')
						.toLowerCase()
						.startsWith(String(operand ?? '').toLowerCase());
				case 'in':
					return Array.isArray(operand) && operand.includes(value);
				case 'is_null':
					return value === null || value === undefined;
				case 'not_null':
					return value !== null && value !== undefined;
				case 'lt':
					return (value as number) < (operand as number);
				case 'lte':
					return (value as number) <= (operand as number);
				case 'gt':
					return (value as number) > (operand as number);
				case 'gte':
					return (value as number) >= (operand as number);
				default:
					return true;
			}
		});
	});
	for (const sort of [...(params.sort ?? [])].reverse()) {
		const sign = sort.direction === 'desc' ? -1 : 1;
		rows = [...rows].sort((a, b) => {
			const x = (a as unknown as Record<string, unknown>)[sort.field];
			const y = (b as unknown as Record<string, unknown>)[sort.field];
			if (x === y) return 0;
			if (x === null || x === undefined) return 1;
			if (y === null || y === undefined) return -1;
			return (x < y ? -1 : 1) * sign;
		});
	}
	const totalCount = rows.length;
	if (params.pagination) {
		rows = rows.slice(params.pagination.offset, params.pagination.offset + params.pagination.limit);
	}
	return { rows, totalCount };
}

/** 模擬の監査 ID（書き込みのたびに進める）。 */
let demoAuditId = 0;

/** `GET /api/tags/{id}/write-target` の模擬。 */
function writeTargetOf(registry: HubRegistry, tagId: number): AdminWriteTarget {
	const tag = registry.tag(tagId);
	if (!tag) throw new DemoNotFoundError('tags', tagId);
	const group = registry.group(tag.collectionGroupId);
	const connection = group ? registry.connection(group.plcConnectionId) : undefined;
	const base = {
		tagId,
		tag: registry.externalName(tag) ?? tag.name,
		address: tag.address,
		dataType: tag.dataType,
		tagKind: tag.tagKind,
		scaling:
			tag.rawLo !== null && tag.rawHi !== null && tag.engLo !== null && tag.engHi !== null
				? { rawLo: tag.rawLo, rawHi: tag.rawHi, engLo: tag.engLo, engHi: tag.engHi }
				: null,
		stringLength: tag.stringLength,
		stringEncoding: tag.stringEncoding,
		unit: tag.unit,
		destination: connection
			? connection.simulation
				? ('simulator' as const)
				: ('plc' as const)
			: null,
		connection: connection
			? {
					id: connection.id,
					name: connection.name,
					protocol: connection.protocol,
					host: typeof connection.settings.host === 'string' ? connection.settings.host : null,
					port: typeof connection.settings.port === 'number' ? connection.settings.port : null,
					settings: connection.settings
				}
			: null
	};
	const reason = !registry.tagWritable(tag)
		? 'not_writable'
		: !tag.enabled
			? 'tag_disabled'
			: undefined;
	if (reason) return { ...base, writable: false, reason, target: '' };
	return {
		...base,
		writable: true,
		target: `demo:${tag.id}:${tag.revision}:${tag.address}:${tag.dataType}:${connection?.id ?? 0}`
	};
}

/** `GET /api/heartbeats` の模擬。生存信号のタグごとに 1 行（デモには書き手がいないので成功の履歴は無い）。 */
function heartbeatsOf(registry: HubRegistry): HeartbeatEntry[] {
	return registry.tags
		.filter((tag) => tag.writeKind === 'heartbeat')
		.map((tag) => {
			const view = writeTargetOf(registry, tag.id);
			const written = registry.writtenValues.get(tag.id);
			return {
				tagId: tag.id,
				externalName: registry.externalName(tag) ?? tag.name,
				target: view.destination,
				writer: null,
				firstOkAt: null,
				lastOkAt: null,
				okCount: 0,
				lastValue: typeof written === 'number' ? written : null,
				lastFailure: null,
				consecutiveFailures: 0,
				secondsSinceLastOk: null
			};
		});
}

export function createHubRoutes(registry: HubRegistry = new HubRegistry()): DemoHttpRoute[] {
	const pendingChanges: PendingChange[] = [];
	// ログイン済みの利用者として入るので、ローカル管理（ロックダウン前）の表示は出さない。
	const localAdmin: LocalAdminStatus = { lockedDown: true };
	return [
		...demoKeyRoutes(registry),
		{ method: 'GET', path: '/api/drivers', handle: () => json(registry.drivers) },
		{ method: 'GET', path: '/api/pending-changes', handle: () => json(pendingChanges) },
		{ method: 'GET', path: '/api/local-admin/status', handle: () => json(localAdmin) },
		{ method: 'GET', path: '/api/status', handle: () => json(statusOf(registry)) },
		{
			method: 'GET',
			path: '/api/collection/timing',
			handle: () => json(collectionTimingOf(registry))
		},
		{ method: 'GET', path: '/api/heartbeats', handle: () => json(heartbeatsOf(registry)) },
		{ method: 'GET', path: '/api/tag-catalog', handle: () => json(registry.catalog()) },
		// 下のログのパネルの取得。デモには記録が無いので空を返す（cursor 等は受け流す）。
		{
			method: 'GET',
			path: '/api/log-feed',
			handle: () => json({ entries: [], cursor: 'demo', more: false })
		},

		// /tags の NodeId のコピーが読む。デモは Hub の既定を返す。
		{
			method: 'GET',
			path: '/api/opcua-settings',
			handle: () =>
				json({
					enabled: false,
					bind: '127.0.0.1',
					port: 4840,
					endpointPath: '/',
					namespaceUri: 'urn:banto:opcua:tags',
					advertisedHost: null,
					secureEndpoint: true,
					signOnlyEndpoint: false,
					plainEndpoint: false,
					requireApiKey: false,
					revision: 'd'.repeat(64)
				} satisfies LoadedOpcUaSettings)
		},

		// --- 接続 ---
		{ method: 'GET', path: '/api/plc-connections', handle: () => json(registry.connections) },
		{
			method: 'POST',
			path: '/api/plc-connections',
			handle: guarded(async (req) =>
				json(registry.createConnection(await req.json<PlcConnectionInput>()), { status: 201 })
			)
		},
		{
			// 接続テスト（保存前）。どこにもつながないので、いつも成功にする。
			method: 'POST',
			path: '/api/plc-connections/test',
			handle: () => {
				const result: PlcConnectionTestResult = { ok: true, elapsedMs: 12, error: null };
				return json(result);
			}
		},
		{
			method: 'PUT',
			path: '/api/plc-connections/:id',
			handle: guarded(async (req) =>
				json(registry.updateConnection(idOf(req), await req.json<PlcConnectionInput>()))
			)
		},
		{
			method: 'DELETE',
			path: '/api/plc-connections/:id',
			handle: guarded((req) => {
				registry.deleteConnection(idOf(req));
				return noContent();
			})
		},

		// --- 収集グループ ---
		{ method: 'GET', path: '/api/mqtt-retain-deletions', handle: () => json({ deletions: [] }) },
		{
			method: 'GET',
			path: '/api/collection-groups/:id/publication',
			handle: guarded((req) => json(registry.publication(idOf(req))))
		},
		{
			method: 'PUT',
			path: '/api/collection-groups/:id/publication',
			handle: guarded(async (req) =>
				json(
					registry.setPublication(
						idOf(req),
						await req.json<PublicationSettings>(),
						req.headers.get('X-Banto-Expected-Publication')
					)
				)
			)
		},
		{
			method: 'GET',
			path: '/api/collection-groups/:id/write-permission',
			handle: guarded((req) => json(registry.writePermission(idOf(req))))
		},
		{
			method: 'PUT',
			path: '/api/collection-groups/:id/write-permission',
			handle: guarded(
				confirmedPermission((id, body, expected) => registry.setWritePermission(id, body, expected))
			)
		},
		{
			method: 'POST',
			path: '/api/collection-groups/:id/write-permission/clear-read-only',
			handle: guarded(
				confirmedPermission((id, body, expected) => registry.clearReadOnly(id, body, expected))
			)
		},
		{ method: 'GET', path: '/api/collection-groups', handle: () => json(registry.groups) },
		{
			method: 'POST',
			path: '/api/collection-groups',
			handle: guarded(async (req) =>
				json(registry.createGroup(await req.json<CollectionGroupInput>()), { status: 201 })
			)
		},
		{
			method: 'PUT',
			path: '/api/collection-groups/:id',
			handle: guarded(async (req) =>
				json(registry.updateGroup(idOf(req), await req.json<CollectionGroupUpdate>()))
			)
		},
		{
			method: 'DELETE',
			path: '/api/collection-groups/:id',
			handle: guarded((req) => {
				registry.deleteGroup(idOf(req));
				return noContent();
			})
		},

		// --- タグ ---
		{ method: 'GET', path: '/api/tags', handle: () => json(registry.tagViews()) },
		{
			method: 'POST',
			path: '/api/tags',
			handle: guarded(async (req) => {
				const expected = req.headers.get('X-Banto-Expected-Write-Permission');
				return json(registry.createTag(await req.json<TagInput>(), expected), { status: 201 });
			})
		},
		{
			method: 'POST',
			path: '/api/tags/list',
			handle: guarded(async (req) => {
				const params = await req.json<ListParams>();
				if (
					params.sort?.some((s) => s.field === 'writable') ||
					params.filters?.some((f) => f.field === 'writable')
				) {
					throw new DemoValidationError([
						{ field: 'writable', message: 'タグの一覧は writable で絞り込み・並べ替えできません。' }
					]);
				}
				return json(listTags(registry.tagViews(), params));
			})
		},
		{
			method: 'GET',
			path: '/api/tags/group-counts',
			handle: () => json(registry.groupCounts())
		},
		{
			method: 'POST',
			path: '/api/tags/parse-addresses',
			handle: guarded(async (req) => {
				const body = await req.json<{ connectionId: number; items: ParseAddressItem[] }>();
				return json({
					items: body.items.map((item) => registry.parseAddress(body.connectionId, item))
				});
			})
		},
		{
			method: 'POST',
			path: '/api/tags/offset-addresses',
			handle: guarded(async (req) => {
				const body = await req.json<{
					items: Parameters<HubRegistry['offsetAddress']>[0][];
				}>();
				return json({ items: body.items.map((item) => registry.offsetAddress(item)) });
			})
		},
		{
			method: 'POST',
			path: '/api/tags/batch',
			handle: guarded(async (req) => {
				const body = await req.json<{ tags: TagInput[]; dryRun: boolean }>();
				const expected = req.headers.get('X-Banto-Expected-Write-Permission');
				return json(registry.createTagsBatch(body.tags, body.dryRun === true, expected));
			})
		},
		{
			method: 'POST',
			path: '/api/tags/batch-update',
			handle: guarded(async (req) => {
				const body = await req.json<{ tags: (TagInput & { id: number })[]; dryRun: boolean }>();
				const expected = req.headers.get('X-Banto-Expected-Write-Permission');
				return json(registry.updateTagsBatch(body.tags, body.dryRun === true, expected));
			})
		},
		{
			method: 'POST',
			path: '/api/tags/batch-delete',
			handle: guarded(async (req) => {
				const body = await req.json<{ ids: number[] }>();
				return json(registry.deleteTagsBatch(body.ids));
			})
		},
		{
			// 管理画面からの手動書き込み（#1280、設計 hub-manual-write-design.md §7.3）。
			// 書ける条件はタグの実効の可否と有効だけ。接続の模擬（simulation）は送り先を
			// 「シミュレータ」にする。`target` は設定から作る印（照合の食い違いは `expectedTarget` の不一致で返す）。
			method: 'GET',
			path: '/api/tags/:id/write-target',
			handle: guarded((req) => json(writeTargetOf(registry, idOf(req))))
		},
		{
			method: 'POST',
			path: '/api/tags/:id/write',
			handle: guarded(async (req) => {
				const id = idOf(req);
				const view = writeTargetOf(registry, id);
				const body = await req.json<{ v: unknown; expectedTarget: string }>();
				if (!view.writable) {
					return json({ error: view.reason ?? 'not_writable', tagId: id }, { status: 403 });
				}
				if (body.expectedTarget !== view.target) {
					return json({ error: 'write_target_changed', tagId: id }, { status: 409 });
				}
				if (typeof body.v === 'boolean') registry.writtenValues.set(id, body.v ? 1 : 0);
				else if (typeof body.v === 'number' || typeof body.v === 'string')
					registry.writtenValues.set(id, body.v);
				else return json({ error: 'unsupported_value_type', tagId: id }, { status: 422 });
				return json({ tagId: id, tag: view.tag, result: 'ok', auditId: ++demoAuditId });
			})
		},
		{
			method: 'GET',
			path: '/api/tags/:id',
			handle: guarded((req) => {
				const tag = registry.tag(idOf(req));
				if (!tag) throw new DemoNotFoundError('tags', idOf(req));
				return json(registry.tagView(tag));
			})
		},
		{
			method: 'PUT',
			path: '/api/tags/:id',
			handle: guarded(async (req) => {
				const expected = req.headers.get('X-Banto-Expected-Write-Permission');
				return json(registry.updateTag(idOf(req), await req.json<TagInput>(), expected));
			})
		},
		{
			method: 'DELETE',
			path: '/api/tags/:id',
			handle: guarded((req) => {
				registry.deleteTag(idOf(req));
				return noContent();
			})
		}
	];
}
