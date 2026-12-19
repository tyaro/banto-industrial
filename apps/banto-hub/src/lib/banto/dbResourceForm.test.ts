import { describe, it, expect } from 'vitest';
import type { DbResource } from './dbResourcesAdmin';
import { newDefinition, forSave, grantsFor, selection } from './dbResourceForm';

describe('DB連携管理', () => {
	it('登録定義には制約対象の列と時刻・計測値を用意し、平文接続は既定で許さない', () => {
		const d = newDefinition('command');
		expect(d.allowInsecureLoopback).toBe(false);
		expect(d.columns.map((c) => [c.role, c.dataType, c.nullable])).toEqual([
			['recordName', 'string', false],
			['batchId', 'string', false],
			['triggeredAt', 'timestamp', false],
			['value', 'int32', false]
		]);
	});
	it('型を切り替えても以前の上限を送らない', () => {
		const d = newDefinition('dataset');
		const c = d.columns[0];
		Object.assign(c, { dataType: 'decimal', precision: 7, scale: 2, maxBytes: 1024 });
		expect(forSave(d).columns[0]).toMatchObject({ precision: 7, scale: 2, maxBytes: null });
		c.dataType = 'string';
		expect(forSave(d).columns[0]).toMatchObject({ precision: null, scale: null, maxBytes: 1024 });
	});
	it('有効な定義・契約・操作だけを許可し、契約の切替後は選択し直す', () => {
		const row: DbResource = {
			id: 7,
			kind: 'dataset',
			name: 'recipe',
			generation: 3,
			draft: newDefinition('dataset'),
			validated: true,
			draftVersion: 1,
			activeVersion: 1,
			activeConnectionId: 9,
			contractVersion: 'v1'
		};
		const cmd: DbResource = { ...row, id: 8, kind: 'command', draft: newDefinition('command') };
		const selected = [
			selection(row, 'schema'),
			selection(row, 'rows'),
			selection(row, 'execute'),
			selection(cmd, 'execute')
		];
		expect(grantsFor([row, cmd], selected)).toEqual([
			{ resourceId: 7, contractVersion: 'v1', operations: ['schema', 'rows'] },
			{ resourceId: 8, contractVersion: 'v1', operations: ['execute'] }
		]);
		expect(
			grantsFor(
				[
					{ ...row, contractVersion: 'v2' },
					{ ...cmd, activeVersion: null, activeConnectionId: null }
				],
				selected
			)
		).toEqual([]);
	});
});
