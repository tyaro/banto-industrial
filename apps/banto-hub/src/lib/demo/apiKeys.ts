import {
	json,
	noContent,
	type DemoHttpRoute,
	type DemoRequest
} from '@banto-industrial/demo-backend';
import { parseIngestScope } from '#lib/banto/apiKeyScopes.js';
import type { ApiKeySummary, CreateApiKeyInput } from '#lib/banto/apiKeysAdmin.js';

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
export function demoKeyRoutes(): DemoHttpRoute[] {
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

	function byId(fn: (key: ApiKeySummary, req: DemoRequest) => Response | Promise<Response>) {
		return (req: DemoRequest) => {
			const key = keys.get(Number(req.params.id));
			return key
				? fn(key, req)
				: json({ kind: 'not_found', resource: 'api_keys', id: req.params.id }, { status: 404 });
		};
	}
	return [
		{ method: 'GET', path: '/api/api-keys', handle: () => json([...keys.values()]) },
		{
			method: 'POST',
			path: '/api/api-keys',
			handle: async (req) => {
				const input = await req.json<CreateApiKeyInput>();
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
				return json(key);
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
