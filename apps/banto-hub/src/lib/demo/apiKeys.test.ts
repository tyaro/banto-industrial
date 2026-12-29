import { describe, expect, it } from 'vitest';
import { createHubRoutes } from './hubRoutes';
import { HubRegistry } from './hubState';

function setup() {
	const registry = new HubRegistry();
	const routes = createHubRoutes(registry);
	function call(method: 'GET' | 'POST' | 'DELETE', path = '', body?: unknown) {
		const full = '/api/api-keys' + path;
		const route = routes.find(
			(r) => r.method === method && r.path === full.replace(/\/\d+/, '/:id')
		)!;
		return route.handle({
			method,
			url: new URL('http://demo.test' + full),
			params: { id: path.split('/')[1] },
			headers: new Headers(),
			signal: new AbortController().signal,
			text: async () => '',
			json: async () => body as never
		});
	}
	return { registry, call };
}

describe('API キーのデモ', () => {
	it('旧方式を残し、追加権限なしで発行する。平文を再表示せず、削除には失効を要する', async () => {
		const { call } = setup();
		const create = await call('POST', '', { name: 'ordinary', scopes: [] });
		expect(create.status).toBe(201);
		const key = await create.json();
		expect(key).toMatchObject({ mode: 'published', scopes: [] });
		const keys = await (await call('GET')).json();
		expect(keys[0].mode).toBe('legacy');
		expect(JSON.stringify(keys)).not.toContain(key.key);
		expect((await call('DELETE', '/' + key.id)).status).toBe(409);
		const revoked = await call('POST', '/' + key.id + '/revoke');
		expect(await revoked.json()).toMatchObject({ id: key.id, opcuaRestart: null });
		expect((await call('DELETE', '/' + key.id)).status).toBe(204);
	});
	it('旧方式の発行を断り、admin と取り込みの指定を保つ', async () => {
		const { call } = setup();
		for (const scope of ['read', 'read:c.g.*', 'write:c.g.t'])
			expect((await call('POST', '', { name: 'old', scopes: [scope] })).status).toBe(422);
		const scopes = ['admin', 'ingest:#4'];
		expect(await (await call('POST', '', { name: 'db', scopes })).json()).toMatchObject({ scopes });
	});
	it('公開範囲が変わった確認は無効にし、改めて同意したキーだけを一度切り替える', async () => {
		const { call, registry } = setup();
		const preview = async () => (await call('GET', '/4/upgrade-preview')).json();
		const old = await preview();
		expect(old.legacyReadOnlyKeys).toEqual(['デモ・記録計', 'デモ・警報']);
		expect(old.readGroupCount).toBeGreaterThan(0);
		expect(old.writeEnabled).toBe(false);
		const id = old.readGroups[0].groupId;
		registry.setPublication(id, { ...registry.publication(id).configured, rest: false }, null);
		const upgrade = (expectedToken: string, confirm = true) =>
			call('POST', '/4/upgrade', { confirm, expectedToken });
		expect((await upgrade(old.expectedToken)).status).toBe(409);
		const fresh = await preview();
		expect(fresh.readGroups[0].routes).toEqual(['grpc', 'mcp']);
		expect((await upgrade(fresh.expectedToken, false)).status).toBe(422);
		expect(await (await upgrade(fresh.expectedToken)).json()).toEqual({
			id: 4,
			mode: 'published',
			scopes: ['admin']
		});
		expect((await upgrade(fresh.expectedToken)).status).toBe(409);
		expect((await call('GET', '/1/upgrade-preview')).ok).toBe(true);
	});
	it('書込みの増分を確認できる。失効後はプレビューのみ可能', async () => {
		const { call, registry } = setup();
		const tag = registry.tags[0];
		tag.writable = true;
		await call('POST', '/1/revoke');
		const p = await (await call('GET', '/1/upgrade-preview')).json();
		expect(p.revokedAt).toBeTruthy();
		expect(p.writeTags).toContainEqual({
			tagId: tag.id,
			externalName: registry.externalName(tag),
			routes: ['rest', 'grpc', 'mcp']
		});
		expect(
			(await call('POST', '/1/upgrade', { confirm: true, expectedToken: p.expectedToken })).status
		).toBe(409);
	});
});
