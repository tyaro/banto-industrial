import { describe, expect, it } from 'vitest';
import {
	copyBecomesWritable,
	isNeverWritable,
	keepsSavedWritable,
	predictedWritable,
	writeKindTraits
} from './tagWritePermission';
import type { Tag } from './tagRegistryAdmin';

const PLC = { tagKind: 'plc', protocol: 'slmp' } as const;

describe('isNeverWritable', () => {
	it('計算・db・push・読み取り専用の番地だけ真', () => {
		expect(isNeverWritable({ tagKind: 'computed', protocol: 'virtual' })).toBe(true);
		expect(isNeverWritable({ tagKind: 'db', protocol: 'postgres' })).toBe(true);
		expect(isNeverWritable({ tagKind: 'plc', protocol: 'push' })).toBe(true);
		expect(isNeverWritable({ ...PLC, writableArea: false })).toBe(true);
		expect(isNeverWritable({ ...PLC, writableArea: true })).toBe(false);
		expect(isNeverWritable({ tagKind: 'internal', protocol: 'virtual' })).toBe(false);
	});

	it('解析の未着・失敗、接続の未選択は書けないと決めつけない', () => {
		expect(isNeverWritable({ ...PLC, writableArea: undefined })).toBe(false);
		expect(isNeverWritable({ tagKind: 'plc', protocol: undefined })).toBe(false);
	});
});

describe('writeKindTraits', () => {
	const readOnly = { ...PLC, writableArea: false, driverWritable: false };

	it('新規はそのまま', () => {
		expect(writeKindTraits(readOnly, false)).toEqual(readOnly);
	});

	it('編集は番地とドライバを見ない。計算・db・push は書けないまま', () => {
		expect(isNeverWritable(writeKindTraits(readOnly, true))).toBe(false);
		for (const traits of [
			{ tagKind: 'computed', protocol: 'virtual' },
			{ tagKind: 'db', protocol: 'postgres' },
			{ tagKind: 'plc', protocol: 'push' }
		] as const) {
			expect(isNeverWritable(writeKindTraits(traits, true))).toBe(true);
		}
	});
});

describe('predictedWritable', () => {
	it('グループの許可・印・種類の全部を満たすときだけ書ける', () => {
		const parsed = { ...PLC, writableArea: true };
		expect(predictedWritable({ writable: true }, false, parsed)).toBe(true);
		expect(predictedWritable({ writable: false }, false, PLC)).toBe(false);
		expect(predictedWritable({ writable: true }, true, PLC)).toBe(false);
		expect(predictedWritable({ writable: true }, false, { ...PLC, tagKind: 'db' })).toBe(false);
		expect(predictedWritable(undefined, false, PLC)).toBe(false);
	});

	it('番地の解析が無い PLC タグは未確認。番地なしで決まるものは偽', () => {
		const on = { writable: true };
		expect(predictedWritable(on, false, PLC)).toBeUndefined();
		expect(predictedWritable({ writable: false }, false, PLC)).toBe(false);
		expect(predictedWritable(on, true, PLC)).toBe(false);
		expect(predictedWritable(on, false, { ...PLC, driverWritable: false })).toBe(false);
		expect(predictedWritable(on, false, { tagKind: 'plc', protocol: 'push' })).toBe(false);
		expect(predictedWritable(on, false, { tagKind: 'computed', protocol: 'virtual' })).toBe(false);
		expect(predictedWritable(on, false, { tagKind: 'internal', protocol: 'virtual' })).toBe(true);
	});
});

describe('keepsSavedWritable', () => {
	const saved = {
		tagKind: 'plc',
		collectionGroupId: 3,
		address: '300001',
		dataType: 'i16',
		stringLength: null,
		stringEncoding: 'utf8'
	} as Tag;
	const form = {
		tagKind: 'plc',
		collectionGroupId: '3',
		address: '300001',
		dataType: 'i16',
		stringLength: '',
		stringEncoding: 'utf8'
	} as const;

	it('可否に効く欄が同じなら真。文字列でない型の文字列長・文字コードは見ない', () => {
		expect(keepsSavedWritable(form, saved)).toBe(true);
		expect(
			keepsSavedWritable({ ...form, stringLength: '8', stringEncoding: 'shift_jis' }, saved)
		).toBe(true);
	});

	it('種類・グループ・番地・型が変われば偽', () => {
		expect(keepsSavedWritable({ ...form, tagKind: 'internal' }, saved)).toBe(false);
		expect(keepsSavedWritable({ ...form, collectionGroupId: '4' }, saved)).toBe(false);
		expect(keepsSavedWritable({ ...form, address: '400001' }, saved)).toBe(false);
		expect(keepsSavedWritable({ ...form, dataType: 'u16' }, saved)).toBe(false);
	});

	it('文字列の型では文字列長と文字コードも見る', () => {
		const stringSaved = { ...saved, dataType: 'string', stringLength: 8 } as Tag;
		const stringForm = { ...form, dataType: 'string', stringLength: '8' } as const;
		expect(keepsSavedWritable(stringForm, stringSaved)).toBe(true);
		expect(keepsSavedWritable({ ...stringForm, stringLength: '9' }, stringSaved)).toBe(false);
		expect(keepsSavedWritable({ ...stringForm, stringEncoding: 'shift_jis' }, stringSaved)).toBe(
			false
		);
	});
});

describe('copyBecomesWritable', () => {
	const on = { writable: true };
	const off = { writable: false };

	it('書けない元から書けるタグができるときだけ真', () => {
		expect(copyBecomesWritable(off, on, PLC)).toBe(true);
		expect(copyBecomesWritable(on, on, PLC)).toBe(false);
	});

	it('写しの可否が未確認でも真（安全側）', () => {
		expect(copyBecomesWritable(off, on, { ...PLC, writableArea: undefined })).toBe(true);
	});

	it('新しいタグが書けないなら偽', () => {
		expect(copyBecomesWritable(off, off, PLC)).toBe(false);
		expect(copyBecomesWritable(off, on, { ...PLC, writableArea: false })).toBe(false);
		expect(copyBecomesWritable(off, on, { ...PLC, driverWritable: false })).toBe(false);
	});
});
