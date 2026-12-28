import { describe, expect, it } from 'vitest';
import {
	isLanExposure,
	opcUaEndpointNote,
	opcUaPlainLanWarning,
	opcUaStatusPill,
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

	it('説明は今の選択に合わせる（#1017）', () => {
		const secure = opcUaEndpointNote(defaults);
		expect(secure).toContain('暗号化した接続を受けます');
		expect(secure).toContain('信頼するまでつながりません');
		expect(secure).toContain('平文の接続は受けません');
		expect(opcUaEndpointNote({ ...defaults, signOnlyEndpoint: true })).toContain(
			'署名だけの接続（値は暗号化されません）'
		);
		const plain = opcUaEndpointNote({ ...defaults, secureEndpoint: false, plainEndpoint: true });
		expect(plain).toBe('平文・匿名の接続を受けます。認証も暗号化もありません。');
		expect(opcUaEndpointNote({ ...defaults, secureEndpoint: false })).toContain('受けない設定');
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
