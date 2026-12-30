import { describe, expect, it } from 'vitest';
import { copyBecomesWritable, isNeverWritable, provisionalWritable } from './tagWritePermission';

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

describe('provisionalWritable', () => {
	it('グループの許可・印・種類がそろったときだけ真', () => {
		expect(provisionalWritable({ writable: true }, { writable: true }, PLC)).toBe(true);
		expect(provisionalWritable({ writable: false }, { writable: true }, PLC)).toBe(false);
		expect(provisionalWritable({ writable: true }, { writable: false }, PLC)).toBe(false);
		expect(
			provisionalWritable({ writable: true }, { writable: true }, { ...PLC, tagKind: 'db' })
		).toBe(false);
	});

	it('これから作るタグには印が無い。グループが未選択なら偽', () => {
		expect(provisionalWritable({ writable: true }, undefined, PLC)).toBe(true);
		expect(provisionalWritable(undefined, undefined, PLC)).toBe(false);
	});
});

describe('copyBecomesWritable', () => {
	const on = { writable: true };
	const off = { writable: false };
	const copy = { group: on, traits: PLC };

	it('書けない元（印、または許可の無いグループ）から書けるタグができるときだけ真', () => {
		expect(copyBecomesWritable({ group: on, tag: off, traits: PLC }, copy)).toBe(true);
		expect(copyBecomesWritable({ group: off, tag: on, traits: PLC }, copy)).toBe(true);
		expect(copyBecomesWritable({ group: on, tag: on, traits: PLC }, copy)).toBe(false);
	});

	it('新しいタグが書けないなら偽', () => {
		const source = { group: on, tag: off, traits: PLC };
		expect(copyBecomesWritable(source, { group: off, traits: PLC })).toBe(false);
		expect(
			copyBecomesWritable(source, { group: on, traits: { ...PLC, writableArea: false } })
		).toBe(false);
	});
});
