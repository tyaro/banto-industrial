import { describe, expect, it } from 'vitest';
import {
	isLanExposure,
	opcUaCertificateMayChange,
	opcUaPlainLanNotice,
	opcUaPlainLanWarning,
	opcUaSaveConfirmReasons,
	opcUaStatusPill,
	opcUaSwitchHint,
	validateOpcUaSettings
} from './opcuaSettingsForm';
import type { OpcUaSettings } from './opcuaSettingsAdmin';

const defaults: OpcUaSettings = {
	enabled: false,
	bind: '127.0.0.1',
	port: 4840,
	endpointPath: '/',
	namespaceUri: 'urn:banto:opcua:tags',
	advertisedHost: null,
	secureEndpoint: true,
	signOnlyEndpoint: false,
	plainEndpoint: false
};

describe('OPC UA 設定フォーム', () => {
	it('既定値とローカル IPv6 を受け付ける', () => {
		expect(validateOpcUaSettings(defaults)).toBeNull();
		expect(validateOpcUaSettings({ ...defaults, bind: '::1' })).toBeNull();
	});

	it('IP とポートとパスと Namespace URI を検証する', () => {
		for (const overrides of [
			{ bind: 'example.local' },
			{ bind: '999.0.0.1' },
			{ port: 0 },
			{ port: 65536 },
			{ port: 4840.5 },
			{ endpointPath: 'opcua' },
			{ endpointPath: '/tags?x=1' },
			{ namespaceUri: '  ' }
		]) {
			expect(validateOpcUaSettings({ ...defaults, ...overrides })).not.toBeNull();
		}
	});

	it('全インターフェースへの bind には公開ホストが必要', () => {
		for (const bind of ['0.0.0.0', '::', '0:0:0:0:0:0:0:0']) {
			expect(validateOpcUaSettings({ ...defaults, bind })).toContain('公開ホスト');
			expect(
				validateOpcUaSettings({ ...defaults, bind, advertisedHost: 'hub.example.local' })
			).toBeNull();
		}
	});

	it('公開ホストには URL、ポート、パスを受け付けない', () => {
		for (const advertisedHost of ['https://hub.local', 'hub.local:4840', 'hub.local/path']) {
			expect(validateOpcUaSettings({ ...defaults, advertisedHost })).toContain('公開ホスト');
		}
		expect(validateOpcUaSettings({ ...defaults, advertisedHost: '2001:db8::1' })).toBeNull();
		expect(validateOpcUaSettings({ ...defaults, advertisedHost: '[::1]' })).toBeNull();
		expect(validateOpcUaSettings({ ...defaults, advertisedHost: 'hub.example.local.' })).toBeNull();
		expect(validateOpcUaSettings({ ...defaults, advertisedHost: '::' })).not.toBeNull();
	});

	it('予約済み Namespace URI を拒否する', () => {
		for (const namespaceUri of ['http://opcfoundation.org/UA/', 'urn:banto:opcua:server']) {
			expect(validateOpcUaSettings({ ...defaults, namespaceUri })).toContain('Namespace URI');
		}
	});

	it('有効なら暗号化か平文のどちらかを開き、署名だけは暗号化と一緒のときだけ（#1017）', () => {
		const closed = { ...defaults, secureEndpoint: false };
		expect(validateOpcUaSettings(closed)).toBeNull();
		expect(validateOpcUaSettings({ ...closed, enabled: true })).toContain('少なくとも一方');
		expect(validateOpcUaSettings({ ...closed, enabled: true, plainEndpoint: true })).toBeNull();
		expect(validateOpcUaSettings({ ...defaults, enabled: true })).toBeNull();
		expect(validateOpcUaSettings({ ...defaults, signOnlyEndpoint: true })).toBeNull();
		expect(validateOpcUaSettings({ ...closed, signOnlyEndpoint: true })).toContain('署名だけ');
	});

	it('LAN の警告は平文を開いているときだけ出す（#1017）', () => {
		expect(opcUaPlainLanWarning(defaults, '0.0.0.0', 'hub.local')).toBeNull();
		const plain = { ...defaults, plainEndpoint: true };
		expect(opcUaPlainLanWarning(plain, '127.0.0.1', '')).toBeNull();
		expect(opcUaPlainLanWarning(plain, '0.0.0.0', 'hub.local')).toContain('LAN への公開に注意');
	});

	it('非ループバック bind または公開ホストなら LAN 警告を出す', () => {
		expect(isLanExposure('127.0.0.1', '')).toBe(false);
		expect(isLanExposure('::1', 'localhost')).toBe(false);
		expect(isLanExposure('0.0.0.0', 'hub.local')).toBe(true);
		expect(isLanExposure('127.0.0.1', 'hub.local')).toBe(true);
	});
});

describe('OPC UA の平文の警告と切り替えの手順（#1017）', () => {
	const exposed: OpcUaSettings = {
		...defaults,
		enabled: true,
		bind: '0.0.0.0',
		advertisedHost: 'hub.local',
		plainEndpoint: true
	};

	it('保存済みが公開中なら、入力を変えてもその警告を 1 つ出す', () => {
		for (const input of [exposed, { ...exposed, plainEndpoint: false }, defaults]) {
			expect(opcUaPlainLanNotice(exposed, input)).toContain('いまも平文');
		}
	});

	it('保存済みが公開中でなければ、入力の値の警告', () => {
		const saved = { ...exposed, enabled: false };
		expect(opcUaPlainLanNotice(saved, exposed)).toContain('LAN への公開に注意');
		expect(opcUaPlainLanNotice(saved, exposed)).not.toContain('いまも');
		expect(opcUaPlainLanNotice(saved, defaults)).toBeNull();
	});

	it('切り替えの手順は、保存済みが有効で平文だけのとき', () => {
		const plainOnly = { ...exposed, secureEndpoint: false };
		expect(opcUaSwitchHint(plainOnly)).toContain('平文を閉じます');
		expect(opcUaSwitchHint(exposed)).toBeNull();
		expect(opcUaSwitchHint({ ...plainOnly, enabled: false })).toBeNull();
	});
});

describe('OPC UA の保存の前の確認（#1017）', () => {
	const running: OpcUaSettings = { ...defaults, enabled: true };

	it('当てはまる理由が無ければ確認しない', () => {
		expect(opcUaSaveConfirmReasons(running, running)).toEqual([]);
		expect(opcUaSaveConfirmReasons(running, { ...running, port: 4841 })).toEqual([]);
		expect(opcUaSaveConfirmReasons(running, { ...running, plainEndpoint: true })).toEqual([]);
	});

	it('平文を LAN へ出す保存は、変更が無くても毎回確かめる', () => {
		const exposed = { ...running, bind: '0.0.0.0', advertisedHost: 'hub.local' };
		const plain = { ...exposed, plainEndpoint: true };
		expect(opcUaSaveConfirmReasons(plain, plain)).toEqual([expect.stringContaining('閉域網の外')]);
		expect(opcUaSaveConfirmReasons(plain, { ...plain, enabled: false })[0]).not.toContain(
			'閉域網の外'
		);
	});

	it('開いている接続を閉じるときは、閉じるものを並べる', () => {
		const all = { ...running, signOnlyEndpoint: true, plainEndpoint: true };
		expect(opcUaSaveConfirmReasons(all, running)).toEqual([
			expect.stringContaining('平文・匿名の接続、署名だけの接続を閉じます')
		]);
		expect(opcUaSaveConfirmReasons(all, { ...all, enabled: false })).toEqual([
			expect.stringContaining('平文・匿名の接続、暗号化した接続、署名だけの接続を閉じます')
		]);
		// 保存済みが無効なら、開いているものは無い。
		expect(opcUaSaveConfirmReasons({ ...all, enabled: false }, running)).toEqual([]);
	});

	it('証明書に求めるホストが増えるときだけ、作り直しになりうる', () => {
		const changed = (saved: Partial<OpcUaSettings>, input: Partial<OpcUaSettings>) =>
			opcUaCertificateMayChange({ ...defaults, ...saved }, { ...defaults, ...input });
		expect(changed({}, { port: 4841, endpointPath: '/a', namespaceUri: 'urn:x' })).toBe(false);
		expect(changed({}, { advertisedHost: 'localhost' })).toBe(false);
		expect(changed({}, { bind: '::1' })).toBe(false);
		expect(changed({ advertisedHost: 'hub.local' }, { advertisedHost: 'hub.local.' })).toBe(false);
		expect(changed({ advertisedHost: 'hub.local' }, {})).toBe(false);
		expect(changed({}, { advertisedHost: 'hub.local' })).toBe(true);
		expect(changed({}, { bind: '192.0.2.1' })).toBe(true);
		expect(changed({}, { bind: '0.0.0.0', advertisedHost: 'hub.local' })).toBe(true);
		// 無効のままの保存でも、次の起動で変わりうる。
		expect(opcUaSaveConfirmReasons(defaults, { ...defaults, advertisedHost: 'hub.local' })).toEqual(
			[expect.stringContaining('拇印')]
		);
	});
});

describe('OPC UA の状態のピル（#634）', () => {
	const base = { endpoint: null, error: null, generation: 1 };

	it('起動中は中立、起動済みは ok、失敗・停止・未確認は bad', () => {
		expect(opcUaStatusPill({ ...base, state: 'starting' })).toEqual({
			label: '起動中…',
			tone: null
		});
		expect(
			opcUaStatusPill({ ...base, state: 'running', endpoint: 'opc.tcp://127.0.0.1:4840/' })
		).toEqual({ label: '待受中', tone: 'ok' });
		expect(opcUaStatusPill({ ...base, state: 'failed', error: 'bind' })).toEqual({
			label: '起動失敗',
			tone: 'bad'
		});
		expect(opcUaStatusPill({ ...base, state: 'stopped' })).toEqual({
			label: '停止',
			tone: 'bad'
		});
		expect(opcUaStatusPill(null)).toEqual({ label: '状態: 未確認', tone: 'bad' });
	});
});
