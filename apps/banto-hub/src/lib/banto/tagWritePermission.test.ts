import { describe, expect, it } from 'vitest';
import {
	copyBecomesWritable,
	isNeverWritable,
	keepsSavedWritable,
	hasClearableMark,
	isReadOnlyGroup,
	predictedReason,
	writableCellLabel,
	writePermissionLabel,
	type NotWritableReason,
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

describe('predictedReason', () => {
	const on = { writable: true };
	const off = { writable: false };

	it('書けるなら null、番地が未確認なら undefined', () => {
		expect(predictedReason(on, false, { ...PLC, writableArea: true })).toBeNull();
		expect(predictedReason(on, false, { tagKind: 'internal', protocol: 'virtual' })).toBeNull();
		expect(predictedReason(on, false, { ...PLC, writableArea: undefined })).toBeUndefined();
	});

	it('サーバーと同じ順で、最初に当たる理由を返す（種類・番地・ドライバ・グループ・印）', () => {
		const traits = { ...PLC, writableArea: false, driverWritable: false };
		expect(predictedReason(off, true, { ...traits, tagKind: 'computed' })).toBe('kind');
		expect(predictedReason(off, true, { ...traits, tagKind: 'db' })).toBe('kind');
		expect(predictedReason(off, true, { ...traits, protocol: 'push' })).toBe('kind');
		expect(predictedReason(off, true, traits)).toBe('address');
		expect(predictedReason(off, true, { ...traits, writableArea: true })).toBe('driver');
		// 番地が未確認でも、ほかの理由で書けないと分かる。
		const unknown = { ...PLC, writableArea: undefined, driverWritable: true };
		expect(predictedReason(off, true, unknown)).toBe('group');
		expect(predictedReason(undefined, false, unknown)).toBe('group');
		expect(predictedReason(on, true, unknown)).toBe('readOnlyMark');
	});
});

describe('理由の表示', () => {
	it('一覧では、グループが理由のときだけ理由を省く', () => {
		const cell = (notWritableReason: NotWritableReason | null) =>
			writableCellLabel({ notWritableReason });
		expect(cell(null)).toBe('はい');
		expect(cell('group')).toBe('いいえ');
		expect(cell('kind')).toBe('いいえ（計算・DB・取り込みのタグ）');
		expect(cell('address')).toBe('いいえ（番地が読み取り専用）');
		expect(cell('driver')).toBe('いいえ（接続の種類が書込みに未対応）');
		expect(cell('unknown')).toBe('いいえ（番地を確認できない）');
		expect(cell('readOnlyMark')).toBe('いいえ（以前の設定で読み取り専用）');
	});

	it('保存前の確認では、グループが理由でも出す', () => {
		expect(writePermissionLabel(null)).toBe('許可');
		expect(writePermissionLabel(undefined)).toBe('未確認');
		expect(writePermissionLabel('group')).toBe('不許可（グループが読み取り専用）');
		expect(writePermissionLabel('address')).toBe('不許可（番地が読み取り専用）');
	});
});

describe('isReadOnlyGroup', () => {
	it('許可していないグループ。DB Source には出さない', () => {
		expect(isReadOnlyGroup({ writable: false, querySql: null })).toBe(true);
		expect(isReadOnlyGroup({ writable: true, querySql: null })).toBe(false);
		expect(isReadOnlyGroup({ writable: false, querySql: 'SELECT 1' })).toBe(false);
	});
});

describe('hasClearableMark', () => {
	it('印があり、理由がグループか印のタグだけ', () => {
		const clearable = (readOnlyMark: boolean, notWritableReason: NotWritableReason | null) =>
			hasClearableMark({ readOnlyMark, notWritableReason });
		expect(clearable(true, 'group')).toBe(true);
		expect(clearable(true, 'readOnlyMark')).toBe(true);
		expect(clearable(false, 'group')).toBe(false);
		for (const reason of ['kind', 'address', 'driver', 'unknown'] as const) {
			expect(clearable(true, reason)).toBe(false);
		}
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
