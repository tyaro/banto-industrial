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
		expect((await call('POST', '/' + key.id + '/revoke')).ok).toBe(true);
		expect((await call('DELETE', '/' + key.id)).status).toBe(204);
	});
	it('旧方式の発行を断り、admin と取り込みの指定を保つ', async () => {
		const { call } = setup();
		for (const scope of ['read', 'read:c.g.*', 'write:c.g.t'])
			expect((await call('POST', '', { name: 'old', scopes: [scope] })).status).toBe(422);
		const scopes = ['admin', 'ingest:#4'];
		expect(await (await call('POST', '', { name: 'db', scopes })).json()).toMatchObject({ scopes });
	});
});
