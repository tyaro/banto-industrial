import { describe, expect, it } from 'vitest';
import { tagFormToInput, type TagFormState } from './tagFormInput';
import type { TagKind } from './tagRegistryAdmin';
import { writeKindTraits } from './tagWritePermission';

function form(overrides: Partial<TagFormState> = {}): TagFormState {
	return {
		name: 'a',
		comment: '',
		collectionGroupId: '3',
		address: 'D100',
		dataType: 'u16',
		stringLength: '8',
		stringEncoding: 'utf8',
		rawLo: '',
		rawHi: '',
		engLo: '',
		engHi: '',
		unit: '',
		decimals: '0',
		enabled: true,
		writeKind: 'normal',
		tagKind: 'plc',
		expression: '1+1',
		retain: true,
		...overrides
	};
}

const SLMP = { protocol: 'slmp' };

describe('tagFormToInput', () => {
	it('どの種類・接続・番地でも writable を本文に入れない', () => {
		for (const tagKind of ['plc', 'computed', 'internal', 'db'] as TagKind[]) {
			for (const protocol of ['slmp', 'push', undefined]) {
				for (const writableArea of [true, false, undefined]) {
					// 余分な欄を持つフォームが渡っても写さない。
					const leaked = { ...form({ tagKind }), writable: false } as TagFormState;
					expect(tagFormToInput(leaked, { protocol, writableArea })).not.toHaveProperty('writable');
				}
			}
		}
	});

	it('種類が使わない欄を送らない', () => {
		expect(tagFormToInput(form(), SLMP)).toMatchObject({
			collectionGroupId: 3,
			address: 'D100',
			stringLength: undefined,
			expression: undefined,
			retain: false
		});
		expect(tagFormToInput(form({ tagKind: 'computed' }), SLMP)).toMatchObject({
			address: '',
			expression: '1+1',
			retain: false
		});
		expect(tagFormToInput(form({ tagKind: 'internal' }), SLMP)).toMatchObject({
			address: '',
			retain: true
		});
		expect(tagFormToInput(form({ tagKind: 'db', address: 'temp' }), SLMP).address).toBe('temp');
	});

	it('生存信号は、番地の解析が未着・失敗でも、接続が分からなくても残す', () => {
		const heartbeat = form({ writeKind: 'heartbeat' });
		expect(tagFormToInput(heartbeat, SLMP).writeKind).toBe('heartbeat');
		expect(tagFormToInput(heartbeat, { protocol: undefined }).writeKind).toBe('heartbeat');
		expect(tagFormToInput(heartbeat, { ...SLMP, writableArea: true }).writeKind).toBe('heartbeat');
	});

	it('編集では、番地やドライバが書けなくても保存済みの生存信号を保つ。新規は通常にする', () => {
		const heartbeat = form({ writeKind: 'heartbeat' });
		for (const limit of [{ driverWritable: false }, { writableArea: false }]) {
			const traits = { ...SLMP, tagKind: 'plc' as const, ...limit };
			const renamed = { ...heartbeat, name: 'renamed' };
			expect(tagFormToInput(renamed, writeKindTraits(traits, true)).writeKind).toBe('heartbeat');
			expect(tagFormToInput(heartbeat, writeKindTraits(traits, false)).writeKind).toBe('normal');
		}
	});

	it('種類で書けないと分かるときだけ通常に揃える', () => {
		const heartbeat = form({ writeKind: 'heartbeat' });
		expect(tagFormToInput(heartbeat, { ...SLMP, writableArea: false }).writeKind).toBe('normal');
		expect(tagFormToInput(heartbeat, { protocol: 'push' }).writeKind).toBe('normal');
		expect(tagFormToInput(heartbeat, { ...SLMP, driverWritable: false }).writeKind).toBe('normal');
		expect(tagFormToInput({ ...heartbeat, tagKind: 'computed' }, SLMP).writeKind).toBe('normal');
		expect(tagFormToInput({ ...heartbeat, tagKind: 'db' }, SLMP).writeKind).toBe('normal');
	});
});
