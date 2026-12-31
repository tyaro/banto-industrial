import {
	json,
	noContent,
	type DemoHttpRoute,
	type DemoRequest
} from '@banto-industrial/demo-backend';
import { parseIngestScope } from '#lib/banto/apiKeyScopes.js';
import type { ApiKeySummary, CreateApiKeyInput, KeyPreview } from '#lib/banto/apiKeysAdmin.js';

import type { HubRegistry } from './hubState';

function preview(
	registry: HubRegistry,
	keys: Map<number, ApiKeySummary>,
	key: ApiKeySummary
): KeyPreview {
	const { id, name, prefix, scopes, expiresAt, revokedAt, trippedAt } = key;
	const expired = (k: ApiKeySummary) => k.expiresAt !== null && k.expiresAt <= Date.now();
	const canRead = (k: ApiKeySummary, tag: string) =>
		k.scopes.some(
			(s) =>
				s === 'read' ||
				s === 'read:' + tag ||
				(s.startsWith('read:') && s.endsWith('.*') && tag.startsWith(s.slice(5, -1)))
		);
	const groups = new Map<number, KeyPreview['readGroups'][number]>();
	const writeTags: KeyPreview['writeTags'] = [];
	const visible: string[] = [];
	for (const tag of registry.tags) {
		const group = registry.group(tag.collectionGroupId);
		const connection = group && registry.connection(group.plcConnectionId);
		const externalName = registry.externalName(tag);
		if (!group || !connection || !externalName) continue;
		const settings = registry.publication(group.id).configured;
		const routes = (['rest', 'grpc', 'mcp'] as const).filter((route) => settings[route]);
		if (!routes.length) continue;
		visible.push(externalName);
		if (!canRead(key, externalName)) {
			const entry = groups.get(group.id) ?? {
				groupId: group.id,
				connection: connection.name,
				group: group.name,
				routes,
				additionalTagCount: 0
			};
			entry.additionalTagCount++;
			groups.set(group.id, entry);
		}
		if (registry.tagWritable(tag) && !scopes.includes('write:' + externalName))
			writeTags.push({ tagId: tag.id, externalName, routes });
	}
	const legacyReadOnlyKeys = [...keys.values()]
		.filter(
			(k) =>
				k.id !== id &&
				k.mode === 'legacy' &&
				!k.revokedAt &&
				!expired(k) &&
				k.scopes.every((s) => s === 'read' || s.startsWith('read:')) &&
				visible.some((t) => canRead(k, t))
		)
		.map((k) => k.name);
	const delta = {
		id,
		name,
		prefix,
		scopes,
		expiresAt,
		revokedAt,
		trippedAt,
		expired: expired(key),
		retainedScopes: scopes.filter((s) => s === 'admin' || parseIngestScope(s) !== null),
		readGroupCount: groups.size,
		readGroups: [...groups.values()],
		writeTagCount: writeTags.length,
		writeTags,
		legacyReadOnlyKeys,
		writeEnabled: false,
		writeTargetCheckEnabled: true
	};
	return { ...delta, expectedToken: JSON.stringify([registry.revision, delta]) };
}

function now() {
	return new Date().toISOString().slice(0, 19).replace('T', ' ');
}

function invalid(field: string, message: string) {
	return json({ kind: 'validation', field_errors: [{ field, message }] }, { status: 422 });
}

function conflict(message: string) {
	return json({ kind: 'conflict', message }, { status: 409 });
}

/** このタブ専用。平文は模擬の発行応答にだけ含め、外部には接続しない。 */
export function demoKeyRoutes(registry: HubRegistry): DemoHttpRoute[] {
	let next = 1;
	const keys = new Map<number, ApiKeySummary>();
	function add(
		name: string,
		mode: ApiKeySummary['mode'],
		scopes: string[],
		expiresAt: number | null = null
	) {
		const id = next++;
		const key: ApiKeySummary = {
			id,
			name,
			mode,
			scopes,
			prefix: 'demo' + String(id).padStart(4, '0'),
			expiresAt,
			createdAt: now(),
			lastUsedAt: null,
			revokedAt: null,
			trippedAt: null
		};
		keys.set(id, key);
		return key;
	}
	add('デモ・記録計', 'legacy', ['read']);
	add('デモ・警報', 'legacy', ['read']);
	add('デモ・モニター', 'published', []);
	add('デモ・管理', 'legacy', ['admin']);

	function byId(fn: (key: ApiKeySummary, req: DemoRequest) => Response | Promise<Response>) {
		return (req: DemoRequest) => {
			const key = keys.get(Number(req.params.id));
			return key
				? fn(key, req)
				: json({ kind: 'not_found', resource: 'api_keys', id: req.params.id }, { status: 404 });
		};
	}
	return [
		{
			method: 'GET',
			path: '/api/api-keys/:id/upgrade-preview',
			handle: byId((key) =>
				key.mode === 'legacy' ? json(preview(registry, keys, key)) : conflict('既に新方式です')
			)
		},
		{
			method: 'POST',
			path: '/api/api-keys/:id/upgrade',
			handle: byId(async (key, req) => {
				const body = await req.json<{ confirm: boolean; expectedToken: string }>();
				req.signal.throwIfAborted();
				if (body.confirm !== true) return invalid('confirm', '確認が必要です');
				const current = preview(registry, keys, key);
				if (
					keys.get(key.id) !== key ||
					key.mode !== 'legacy' ||
					current.expired ||
					key.revokedAt ||
					body.expectedToken !== current.expectedToken
				)
					return conflict('最新の権限を確認してください');
				key.mode = 'published';
				key.scopes = current.retainedScopes;
				return json({ id: key.id, mode: key.mode, scopes: key.scopes });
			})
		},
		{ method: 'GET', path: '/api/api-keys', handle: () => json([...keys.values()]) },
		{
			method: 'POST',
			path: '/api/api-keys',
			handle: async (req) => {
				const input = await req.json<CreateApiKeyInput>();
				req.signal.throwIfAborted();
				if (!input.name?.trim()) return invalid('name', '名前を入力してください');
				const name = input.name.trim();
				if ([...keys.values()].some((k) => k.name === name))
					return invalid('name', 'この名前は既に使われています');
				if (
					!Array.isArray(input.scopes) ||
					input.scopes.some(
						(s) => typeof s !== 'string' || (s !== 'admin' && parseIngestScope(s) === null)
					)
				)
					return invalid('scopes', '追加権限は admin と取り込みのみ指定できます');
				if (input.expiresAt != null && input.expiresAt <= Date.now())
					return invalid('expiresAt', '将来の日付を指定してください');
				const { id, prefix, scopes, mode } = add(
					name,
					'published',
					input.scopes,
					input.expiresAt ?? null
				);
				return json(
					{ id, prefix, name, scopes, mode, key: 'demo-only-' + prefix + '-not-a-credential' },
					{ status: 201 }
				);
			}
		},
		{
			method: 'POST',
			path: '/api/api-keys/:id/revoke',
			handle: byId((key) => {
				key.revokedAt ??= now();
				// デモに OPC UA の接続は無い。
				return json({ ...key, opcuaRestart: null });
			})
		},
		{
			method: 'POST',
			path: '/api/api-keys/:id/clear-trip',
			handle: byId((key) => {
				key.trippedAt = null;
				return json(key);
			})
		},
		{
			method: 'DELETE',
			path: '/api/api-keys/:id',
			handle: byId((key) => {
				if (key.revokedAt === null) return conflict('先に失効させてください');
				keys.delete(key.id);
				return noContent();
			})
		}
	];
}
