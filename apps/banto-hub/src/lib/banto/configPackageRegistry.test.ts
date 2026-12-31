import { describe, expect, it } from 'vitest';
import {
	SHOWN_ERRORS,
	configPackageErrorsView,
	type ConfigPackageItemError
} from './configPackageRegistry';

const error = (extra: Partial<ConfigPackageItemError> = {}): ConfigPackageItemError => ({
	kind: 'tag',
	index: 0,
	plcConnectionName: 'line1',
	collectionGroupName: 'fast',
	tagName: 'temp',
	fieldErrors: [{ field: 'address', message: '読めません' }],
	...extra
});

describe('configPackageErrorsView', () => {
	it('誤りが無ければ何も出さない', () => {
		expect(configPackageErrorsView([], false)).toBeNull();
	});

	it('どの接続・グループ・タグかと文を出し、知らない欄の内部名は出さない', () => {
		const view = configPackageErrorsView(
			[
				error({
					kind: 'plcConnection',
					collectionGroupName: null,
					tagName: null,
					fieldErrors: [
						{ field: 'settings.host', message: '必須です' },
						{ field: 'settings.other_key', message: 'この欄は使えません' }
					]
				}),
				error({
					kind: 'collectionGroup',
					tagName: null,
					fieldErrors: [{ field: 'plcConnectionName', message: '接続が見つかりません' }]
				}),
				error(),
				error({ plcConnectionName: null, collectionGroupName: null, tagName: null }),
				error({
					kind: 'configuration',
					index: null,
					plcConnectionName: null,
					collectionGroupName: null,
					tagName: null,
					fieldErrors: [{ field: 'writeKind', message: '生存信号のタグ（a.b.c）に書けません' }]
				})
			],
			false
		)!;
		expect(view).toEqual({
			title: '取り込めない項目（5 件）',
			items: [
				{ name: '接続「line1」', message: 'ホスト: 必須です、この欄は使えません' },
				{ name: 'グループ「line1.fast」', message: '接続が見つかりません' },
				{ name: 'タグ「line1.fast.temp」', message: 'アドレス: 読めません' },
				{ name: '名前の無いタグ', message: 'アドレス: 読めません' },
				{ name: '', message: '生存信号のタグ（a.b.c）に書けません' }
			],
			hidden: 0,
			expandable: false
		});
	});

	it('多ければ先頭だけ出し、開くと全部出す', () => {
		const many = Array.from({ length: 300 }, (_, i) => error({ tagName: `t${i}` }));
		const closed = configPackageErrorsView(many, false)!;
		expect(closed.items).toHaveLength(SHOWN_ERRORS);
		expect(closed).toMatchObject({ hidden: 300 - SHOWN_ERRORS, expandable: true });
		const open = configPackageErrorsView(many, true)!;
		expect(open.items).toHaveLength(300);
		expect(open).toMatchObject({ hidden: 0, expandable: true });
	});
});
