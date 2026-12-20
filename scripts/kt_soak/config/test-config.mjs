// 実際の管理 UI の CSV 解析だけを Node 24 で実行する。通信しない。
import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { test } from 'node:test';

const parser = new URL('../../../apps/banto-hub/src/lib/banto/tagCsv.ts', import.meta.url);
// Vite が補う拡張子を Node の TypeScript ローダーでも解決する。
registerHooks({
	resolve(name, context, next) {
		return next(name === './tagComment' ? './tagComment.ts' : name, context);
	}
});
const { parseTagsCsv, TAG_CSV_COLUMNS } = await import(parser.href);
const load = (name) => readFileSync(new URL(name, import.meta.url), 'utf8');

test('Hub の新規追加 CSV と ChronoGazer の登録表が同じ16点を読み取る', () => {
	const csv = load('hub-tags.csv');
	const manual = load('README.md');
	assert.equal(csv.split(/\r?\n/)[0], TAG_CSV_COLUMNS.join(','));
	const connections = [{ id: 4, name: 'KT_R08', protocol: 'slmp', enabled: false }];
	const groups = [{ id: 7, name: 'Read1s', plcConnectionId: 4, periodMs: 1000 }];
	const result = parseTagsCsv(csv, connections, groups);
	assert.equal(result.ok, true, JSON.stringify(result.errors));
	assert.equal(result.rows.length, 16);
	const table = manual.split(/\r?\n/).filter((line) => /^\| D\d+ /.test(line));
	assert.equal(table.length, 16);
	for (const [i, { tag }] of result.rows.entries()) {
		const name = 'D' + (10000 + i);
		assert.deepEqual(
			table[i]
				.split('|')
				.slice(1, -1)
				.map((cell) => cell.trim()),
			[name, name, 'u16']
		);
		assert.deepEqual(JSON.parse(JSON.stringify(tag)), {
			name,
			address: name,
			collectionGroupId: 7,
			comment: '',
			dataType: 'u16',
			decimals: 0,
			enabled: true,
			writable: false,
			tagKind: 'plc',
			retain: false
		});
	}
	assert.equal(parseTagsCsv(csv, connections, []).ok, false);
});
