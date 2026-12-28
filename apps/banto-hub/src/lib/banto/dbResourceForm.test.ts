import { describe, it, expect } from 'vitest';
import type { DbResource } from './dbResourcesAdmin';
import {
	newDefinition,
	newColumn,
	forSave,
	grantsFor,
	selection,
	recipeError,
	pageError,
	newPage,
	purpose,
	resendValue
} from './dbResourceForm';

describe('DB連携管理', () => {
	it('一覧の行キーと並べ方は NULL 不可の公開列に限定し、用途変更後は一覧設定を送らない', () => {
		const d = newDefinition('dataset');
		d.mode = 'page';
		d.columns = [
			newColumn('output', 'id'),
			{ ...newColumn('output', 'note'), nullable: true },
			newColumn('argument', 'line')
		];
		const page = newPage();
		d.page = page;
		expect(purpose('dataset', d.mode)).toBe('一覧照会');
		expect(pageError(d.columns, page)).toContain('行キー');
		page.key = ['id'];
		page.sorts = [[{ column: 'id', direction: 'desc' }]];
		page.filters = [{ column: 'note', ops: ['isNull'] }];
		expect(pageError(d.columns, page)).toBe('');
		expect(forSave(d).page).toEqual(page);
		for (const key of [['line'], ['note'], ['id', 'id'], ['removed']])
			expect(pageError(d.columns, { ...page, key })).toContain('行キー');
		expect(
			pageError(d.columns, { ...page, sorts: [[{ column: 'note', direction: 'asc' }]] })
		).toContain('並べ方');
		expect(pageError(d.columns, { ...page, sorts: [...page.sorts, ...page.sorts] })).toContain(
			'並べ方'
		);
		expect(pageError(d.columns, { ...page, filters: [{ column: 'note', ops: [] }] })).toContain(
			'絞り込み'
		);
		expect(pageError(d.columns, { ...page, maxPageSize: 501 })).toContain('上限');
		d.mode = 'zeroOrOne';
		expect(forSave(d).page).toBeUndefined();
	});
	it('画面で編集して保存しても resend を落とさない', () => {
		const d = { ...newDefinition('command'), resend: 'automatic' as const };
		expect(forSave(d).resend).toBe('automatic');
		expect(forSave(newDefinition('command'))).not.toHaveProperty('resend');
	});
	it('引数から用途を推測せず、レシピでは番号1列と公開列1〜200列だけを許す', () => {
		const d = newDefinition('dataset');
		const arg = newColumn('argument', 'number');
		d.columns.push(arg);
		expect(forSave(d).mode).toBeUndefined();
		expect(purpose('dataset', d.mode)).toBe('照会 API 非公開');
		for (const dataType of ['int16', 'int32', 'int64', 'string']) {
			expect(
				recipeError([
					newColumn('output'),
					{ ...arg, dataType, maxBytes: dataType === 'string' ? 12 : null }
				])
			).toBe('');
		}
		expect(recipeError([arg])).toContain('公開列');
		expect(recipeError([...d.columns, arg])).toContain('引数');
		const wide = Array.from({ length: 200 }, (_, index) => newColumn('output', 'c' + index));
		expect(recipeError([arg, ...wide])).toBe('');
		expect(recipeError([...d.columns, ...wide])).toContain('公開列');
	});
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
	it('無人の送り直しを認めないままなら、省略と manual の書き方を変えない', () => {
		expect(resendValue(false, undefined)).toBeUndefined();
		expect(resendValue(false, 'manual')).toBe('manual');
		expect(resendValue(false, 'automatic')).toBeUndefined();
		expect(resendValue(true, undefined)).toBe('automatic');
		expect(JSON.stringify(forSave(newDefinition('command')))).not.toContain('resend');
		expect(forSave({ ...newDefinition('command'), resend: 'manual' }).resend).toBe('manual');
	});
});
