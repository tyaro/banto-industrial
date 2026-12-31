import { describe, expect, it } from 'vitest';
import { copyBecomesWritable, isNeverWritable, predictedWritable } from './tagWritePermission';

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

describe('predictedWritable', () => {
	it('グループの許可・印・種類の全部を満たすときだけ書ける', () => {
		expect(predictedWritable({ writable: true }, false, PLC)).toBe(true);
		expect(predictedWritable({ writable: false }, false, PLC)).toBe(false);
		expect(predictedWritable({ writable: true }, true, PLC)).toBe(false);
		expect(predictedWritable({ writable: true }, false, { ...PLC, tagKind: 'db' })).toBe(false);
		expect(predictedWritable(undefined, false, PLC)).toBe(false);
	});
});

describe('copyBecomesWritable', () => {
	const on = { writable: true };
	const off = { writable: false };

	it('書けない元から書けるタグができるときだけ真', () => {
		expect(copyBecomesWritable(off, on, PLC)).toBe(true);
		expect(copyBecomesWritable(on, on, PLC)).toBe(false);
	});

	it('新しいタグが書けないなら偽', () => {
		expect(copyBecomesWritable(off, off, PLC)).toBe(false);
		expect(copyBecomesWritable(off, on, { ...PLC, writableArea: false })).toBe(false);
		expect(copyBecomesWritable(off, on, { ...PLC, driverWritable: false })).toBe(false);
	});
});
