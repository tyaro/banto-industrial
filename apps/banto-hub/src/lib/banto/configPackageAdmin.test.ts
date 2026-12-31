/**
 * 構成パッケージの書き出し・確認・取り込み（`configPackageAdmin.ts`）。
 *
 * API のクライアントは `vi.mock` で丸ごと差し替え、実 HTTP も `@banto/admin-core`（Svelte rune
 * 依存で最小 vitest 構成では読み込めない - `tagRegistryAdmin.test.ts` の doc comment参照）も
 * 経由しない。接続・グループ・タグは 1 回の要求でまとめて送るので、送った本文を見る。名前から ID を
 * 引いて保存するのはサーバーの仕事で、`core/src/rest/tests/config_package_import.rs` が確かめる。
 */
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import type { ConfigPackage } from './configPackage';
import { buildConfigPackage, parseConfigPackage, serializeConfigPackage } from './configPackage';
import type { BlockedReadOnlyTag, CollectionGroup, PlcConnection, Tag } from './tagRegistryAdmin';
import { FAKE_SECRET_DRIVER, TEST_DRIVERS } from './configPackageTestDrivers';

vi.mock('./tagRegistryAdmin', () => ({
	isVirtualConnection: (c: { protocol: string }) => c.protocol === 'virtual',
	// 版 3: 本物と同じ判定（`configPackageAdmin.ts` がパスワードの状態を見るのに使う）。
	isSecretStateWire: (value: unknown) =>
		typeof value === 'object' &&
		value !== null &&
		Object.keys(value).length === 1 &&
		Object.hasOwn(value, '$secret'),
	getConfigPackageRegistry: vi.fn(),
	importConfigPackageRegistry: vi.fn(),
	listDrivers: vi.fn(),
	listPlcConnections: vi.fn(),
	listCollectionGroups: vi.fn(),
	listTags: vi.fn()
}));

vi.mock('./grpcSettingsAdmin', () => ({
	getGrpcSettings: vi.fn(),
	saveGrpcSettings: vi.fn()
}));

vi.mock('./mqttSettingsAdmin', () => ({
	getMqttSettings: vi.fn(),
	saveMqttSettings: vi.fn()
}));

// S6（docs/hub/banto-hub-external-db-design.md §5.2・§6 item 6）: 上の
// `tagRegistryAdmin`/`grpcSettingsAdmin`/`mqttSettingsAdmin` と同じ理由
// （`@banto/admin-core`を経由させない）でモックする。
vi.mock('./sinkGroupsAdmin', () => ({
	listSinkGroups: vi.fn(),
	createSinkGroup: vi.fn(),
	updateSinkGroup: vi.fn(),
	deleteSinkGroup: vi.fn()
}));

import {
	getConfigPackageRegistry,
	importConfigPackageRegistry,
	listDrivers,
	listPlcConnections,
	listCollectionGroups,
	listTags
} from './tagRegistryAdmin';
import { getGrpcSettings, saveGrpcSettings } from './grpcSettingsAdmin';
import { getMqttSettings, saveMqttSettings } from './mqttSettingsAdmin';
import { listSinkGroups, createSinkGroup, updateSinkGroup } from './sinkGroupsAdmin';
vi.mock('./dbResourcesAdmin', () => ({ listDbResources: vi.fn(), saveDbResource: vi.fn() }));
import { listDbResources, saveDbResource, type DbResource } from './dbResourcesAdmin';
import {
	applyConfigPackage,
	inspectConfigPackage,
	ConfigPackageImportError,
	configPackageExportFilename,
	loadConfigPackage
} from './configPackageAdmin';
import {
	ConfigPackageRegistryError,
	type ConfigPackageItemError,
	type ConfigPackageRegistryInput,
	type ConfigPackageRegistryResult
} from './configPackageRegistry';

const pkg: ConfigPackage = {
	schemaVersion: 4,
	product: 'banto-hub',
	exportedAt: '2026-08-12T00:00:00.000Z',
	excludedSecrets: [],
	plcConnections: [
		{
			name: 'plc1',
			protocol: 'modbus-tcp',
			enabled: true,
			simulation: false,
			settings: { host: '192.168.11.200', port: 502, unit_id: 1, word_order: 'low_high' }
		}
	],
	collectionGroups: [
		{
			name: 'group1',
			plcConnectionName: 'plc1',
			periodMs: 1000,
			enabled: true,
			writable: true
		}
	],
	tags: [
		{
			name: 'tag1',
			comment: '',
			plcConnectionName: 'plc1',
			collectionGroupName: 'group1',
			address: 'D3000',
			dataType: 'i16',
			stringLength: null,
			stringEncoding: 'utf8',
			rawLo: null,
			rawHi: null,
			engLo: null,
			engHi: null,
			unit: null,
			decimals: 0,
			enabled: true,
			tagKind: 'plc',
			expression: null,
			retain: false
		}
	],
	sinkGroups: [],
	mqtt: {
		enabled: false,
		host: '',
		port: 1883,
		clientId: 'banto-hub',
		prefix: 'banto',
		qos: 1,
		minIntervalMs: 1000
	},
	grpc: { enabled: false, bind: '127.0.0.1', port: 50051 }
};

const currentMqtt = {
	enabled: false,
	host: '',
	port: 1883,
	clientId: 'banto-hub',
	username: null,
	prefix: 'banto',
	qos: 1 as const,
	minIntervalMs: 1000
};

function plcConnection(id: number, name: string): PlcConnection {
	return {
		id,
		name,
		protocol: 'modbus-tcp',
		enabled: true,
		simulation: false,
		settings: { host: '192.168.11.200', port: 502, unit_id: 1, word_order: 'low_high' }
	};
}

function collectionGroup(id: number, name: string, plcConnectionId: number): CollectionGroup {
	return {
		id,
		name,
		plcConnectionId,
		periodMs: 1000,
		enabled: true,
		writable: true,
		querySql: null
	};
}

function registryTag(id: number, name: string, collectionGroupId: number): Tag {
	return {
		id,
		name,
		comment: '',
		collectionGroupId,
		address: 'D3000',
		dataType: 'i16',
		stringLength: null,
		stringEncoding: 'utf8',
		rawLo: null,
		rawHi: null,
		engLo: null,
		engHi: null,
		unit: null,
		decimals: 0,
		enabled: true,
		writable: false,
		readOnlyMark: false,
		notWritableReason: 'group',
		writeKind: 'normal',
		tagKind: 'plc',
		expression: null,
		retain: false,
		revision: 3
	};
}

/** 保存で付く ID。接続は名前、タグは「接続/グループ/タグ」。無ければ 900 から順に付ける。 */
let savedIds: Record<string, number>;

/** 全部を受け付ける Hub の応答。 */
function accepted(input: ConfigPackageRegistryInput, dryRun: boolean): ConfigPackageRegistryResult {
	let next = 900;
	const id = (key: string) => savedIds[key] ?? next++;
	const count = (items: unknown[]) => ({ created: items.length, updated: 0 });
	const groups = new Map<string, NonNullable<typeof ids>['collectionGroups'][number]>();
	const ids: ConfigPackageRegistryResult['ids'] = {
		plcConnections: Object.fromEntries(input.plcConnections.map((c) => [c.name, id(c.name)])),
		collectionGroups: []
	};
	for (const tag of input.tags) {
		const key = `${tag.plcConnectionName}/${tag.collectionGroupName}`;
		const group = groups.get(key) ?? {
			plcConnectionName: tag.plcConnectionName,
			name: tag.collectionGroupName,
			id: id(key),
			tags: {}
		};
		group.tags[tag.name] = id(`${key}/${tag.name}`);
		groups.set(key, group);
	}
	ids.collectionGroups = [...groups.values()];
	return {
		ok: true,
		dryRun,
		counts: {
			plcConnections: count(input.plcConnections),
			collectionGroups: count(input.collectionGroups),
			tags: count(input.tags)
		},
		errors: [],
		...(dryRun ? { newlyWritable: { confirmation: 'shown', groups: [] } } : { ids })
	};
}

function refused(errors: ConfigPackageItemError[], dryRun: boolean): ConfigPackageRegistryResult {
	const none = { created: 0, updated: 0 };
	return {
		ok: false,
		dryRun,
		counts: { plcConnections: none, collectionGroups: none, tags: none },
		errors
	};
}

/** 画面と同じ流れ（確認してから、その結果で取り込む）。 */
const apply = async (target: ConfigPackage) =>
	applyConfigPackage(target, (await inspectConfigPackage(target)).checked!);
/** 確認を通さずに取り込む。取り込みの側の検査と、保存の失敗を見る。 */
const applyOnly = (target: ConfigPackage, confirmation = 'shown') => {
	const { plcConnections, collectionGroups, tags } = target;
	const input = { plcConnections, collectionGroups, tags };
	return applyConfigPackage(target, { input, warnings: [], confirmation });
};
const bodies = (dryRun: boolean) =>
	vi
		.mocked(importConfigPackageRegistry)
		.mock.calls.filter((call) => (call[1] as boolean) === dryRun)
		.map(([body]) => body);
/** 最後に保存で送った本文。 */
const sent = () => bodies(false).at(-1)!;

beforeEach(() => {
	savedIds = {};
	vi.mocked(importConfigPackageRegistry)
		.mockReset()
		.mockImplementation(async (input: ConfigPackageRegistryInput, dryRun: boolean) =>
			accepted(input, dryRun)
		);
	vi.mocked(getConfigPackageRegistry).mockReset();
	vi.mocked(listDbResources).mockReset().mockResolvedValue([]);
	vi.mocked(saveDbResource).mockReset();
	vi.mocked(listDrivers).mockReset().mockResolvedValue(TEST_DRIVERS);
	vi.mocked(listPlcConnections).mockReset().mockResolvedValue([]);
	vi.mocked(listCollectionGroups).mockReset().mockResolvedValue([]);
	vi.mocked(listTags).mockReset().mockResolvedValue([]);
	vi.mocked(listSinkGroups).mockReset().mockResolvedValue([]);
	vi.mocked(createSinkGroup).mockReset();
	vi.mocked(updateSinkGroup).mockReset();
	vi.mocked(getGrpcSettings)
		.mockReset()
		.mockResolvedValue({ enabled: false, bind: '127.0.0.1', port: 50051 });
	vi.mocked(saveGrpcSettings)
		.mockReset()
		.mockResolvedValue({ enabled: false, bind: '127.0.0.1', port: 50051 });
	vi.mocked(getMqttSettings).mockReset().mockResolvedValue(currentMqtt);
	vi.mocked(saveMqttSettings)
		.mockReset()
		.mockResolvedValue({ ...currentMqtt, username: null });
});

const TAG_ERROR: ConfigPackageItemError = {
	kind: 'tag',
	index: 0,
	plcConnectionName: 'plc1',
	collectionGroupName: 'group1',
	tagName: 'tag1',
	fieldErrors: [{ field: 'address', message: '読めません' }]
};

describe('inspectConfigPackage: まとめて検査する dry run', () => {
	it('送る本文は接続・グループ・タグだけで、件数・書けるようになるタグ・確認の値を返す', async () => {
		const newlyWritable = {
			confirmation: 'abc',
			groups: [
				{
					groupId: null,
					connectionName: 'plc1',
					groupName: 'group1',
					tags: ['tag1'],
					writeRoutes: []
				}
			]
		};
		vi.mocked(importConfigPackageRegistry).mockImplementation(async (input, dryRun) => ({
			...accepted(input, dryRun),
			counts: {
				plcConnections: { created: 0, updated: 1 },
				collectionGroups: { created: 1, updated: 0 },
				tags: { created: 1, updated: 2 }
			},
			newlyWritable
		}));
		const inspection = await inspectConfigPackage(pkg);
		const { plcConnections, collectionGroups, tags } = pkg;
		expect(bodies(true)).toEqual([{ plcConnections, collectionGroups, tags }]);
		expect(bodies(false)).toEqual([]);
		expect(inspection.newlyWritable).toEqual(newlyWritable);
		expect(inspection.errors).toEqual([]);
		expect(inspection.counts).toMatchObject({
			plcConnections: { create: 0, update: 1 },
			tags: { create: 1, update: 2 }
		});
	});

	it('項目の誤りを返し、件数はファイルと今の設定から数える', async () => {
		vi.mocked(importConfigPackageRegistry).mockResolvedValue(refused([TAG_ERROR], true));
		const inspection = await inspectConfigPackage(pkg);
		expect(inspection.errors).toEqual([TAG_ERROR]);
		expect(inspection.newlyWritable).toBeUndefined();
		expect(inspection.counts.tags).toEqual({ create: 1, update: 0 });
	});

	it('確認の値が無い応答では、確認できたことにしない', async () => {
		vi.mocked(importConfigPackageRegistry).mockImplementation(async (input) => ({
			...accepted(input, true),
			newlyWritable: undefined
		}));
		await expect(inspectConfigPackage(pkg)).rejects.toThrow('確認の内容を取得できませんでした');
	});

	it('dry run の失敗はそのまま返す（確認できたことにしない）', async () => {
		vi.mocked(importConfigPackageRegistry).mockRejectedValue(
			new ConfigPackageRegistryError('refused', '大きすぎます')
		);
		await expect(inspectConfigPackage(pkg)).rejects.toThrow('大きすぎます');
	});

	it('仮想の接続は警告にして除き、その下のグループとタグは送る', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([
			{ ...plcConnection(1, 'calc'), protocol: 'virtual', settings: {} }
		]);
		const calc = { plcConnectionName: 'calc', collectionGroupName: 'group1' };
		const virtual: ConfigPackage = {
			...pkg,
			plcConnections: [{ ...pkg.plcConnections[0], name: 'calc', protocol: 'virtual' }],
			collectionGroups: [{ ...pkg.collectionGroups[0], plcConnectionName: 'calc' }],
			tags: [{ ...pkg.tags[0], ...calc, tagKind: 'computed', address: '', expression: '1' }]
		};
		const warning = "virtual connection 'calc' は構成パッケージに含めません";
		expect((await inspectConfigPackage(virtual)).warnings).toEqual([warning]);
		expect((await apply(virtual)).warnings).toEqual([warning]);
		for (const body of [...bodies(true), ...bodies(false)]) {
			expect(body.plcConnections).toEqual([]);
			expect(body.collectionGroups).toEqual(virtual.collectionGroups);
			expect(body.tags).toEqual(virtual.tags);
		}
	});

	it('接続を解決できないグループとそのタグは、警告にして除く', async () => {
		const lost: ConfigPackage = {
			...pkg,
			collectionGroups: [
				...pkg.collectionGroups,
				{ ...pkg.collectionGroups[0], plcConnectionName: 'none' }
			],
			tags: [...pkg.tags, { ...pkg.tags[0], plcConnectionName: 'none' }]
		};
		const warnings = [
			"collection group 'group1' の接続 'none' を解決できませんでした",
			"tag 'tag1' の接続 'none' のグループ 'group1' を解決できませんでした"
		];
		expect((await inspectConfigPackage(lost)).warnings).toEqual(warnings);
		expect((await apply(lost)).warnings).toEqual(warnings);
		expect(sent().collectionGroups).toEqual(pkg.collectionGroups);
		expect(sent().tags).toEqual(pkg.tags);
	});
});

describe('applyConfigPackage: 確かめた本文をそのまま送る', () => {
	const group = (plcConnectionName: string) => ({ ...pkg.collectionGroups[0], plcConnectionName });
	// `elsewhere` はパッケージに無く、今ある接続でだけ解決できる。
	const target: ConfigPackage = {
		...pkg,
		collectionGroups: [...pkg.collectionGroups, group('elsewhere')]
	};
	const elsewhere = [plcConnection(7, 'elsewhere')];

	it.each([
		['増えた', [], elsewhere],
		['消えた', elsewhere, []]
	])('確認の後に接続が%s', async (_, before, after) => {
		vi.mocked(listPlcConnections).mockResolvedValue(before);
		const inspection = await inspectConfigPackage(target);
		vi.mocked(listPlcConnections).mockResolvedValue(after);
		const summary = await applyConfigPackage(target, inspection.checked!);
		expect(sent()).toEqual(bodies(true)[0]);
		expect(sent().collectionGroups).toHaveLength(before.length + 1);
		expect(summary.warnings).toEqual(inspection.warnings);
	});

	it('誤りがある確認からは取り込めない', async () => {
		vi.mocked(importConfigPackageRegistry).mockResolvedValue(refused([TAG_ERROR], true));
		expect((await inspectConfigPackage(pkg)).checked).toBeUndefined();
	});
});

describe('applyConfigPackage: 保存の失敗', () => {
	const failure = async (target: ConfigPackage = pkg): Promise<ConfigPackageImportError> => {
		const err = await applyOnly(target).catch((e: unknown) => e);
		expect(err).toBeInstanceOf(ConfigPackageImportError);
		return err as ConfigPackageImportError;
	};
	const nothingAfter = () => {
		expect(saveDbResource).not.toHaveBeenCalled();
		expect(createSinkGroup).not.toHaveBeenCalled();
		expect(saveMqttSettings).not.toHaveBeenCalled();
		expect(saveGrpcSettings).not.toHaveBeenCalled();
	};
	const NOT_SAVED = '続き（DB 定義・sink group・MQTT・gRPC）は保存していません';

	it('見せた確認の値を付けて 1 回だけ保存する', async () => {
		await applyOnly(pkg, 'abc');
		expect(vi.mocked(importConfigPackageRegistry).mock.calls).toEqual([
			[expect.anything(), false, 'abc']
		]);
	});

	it.each([
		['changed', '確認の後に設定が変わった', true],
		['refused', 'サーバーの文', false],
		['savedNotApplied', NOT_SAVED, true]
	] as const)('%s: 続きを保存せずに伝える', async (reason, message, recheck) => {
		vi.mocked(importConfigPackageRegistry).mockRejectedValue(
			new ConfigPackageRegistryError(reason, 'サーバーの文')
		);
		const err = await failure();
		expect(err.message).toContain(message);
		expect(err.recheck).toBe(recheck);
		nothingAfter();
	});

	it('ほかの失敗（通信など）は、保存されたか分からないと伝える', async () => {
		const cause = new Error('切れました');
		vi.mocked(importConfigPackageRegistry).mockRejectedValue(cause);
		const err = await failure();
		expect(err.message).toContain('保存できたかどうか分かりません');
		expect(err.message).toContain(NOT_SAVED);
		expect(err).toMatchObject({ recheck: true, cause });
		nothingAfter();
	});

	it('項目の誤りは一覧で返す', async () => {
		vi.mocked(importConfigPackageRegistry).mockResolvedValue(refused([TAG_ERROR], false));
		const err = await failure();
		expect(err.message).toContain('何も保存していません');
		expect(err).toMatchObject({ recheck: false, errors: [TAG_ERROR] });
		nothingAfter();
	});

	it('MQTT・gRPC で失敗したら、取り込み済みのものと止まった所を伝え、その先を保存しない', async () => {
		const cause = new Error('だめ');
		vi.mocked(saveMqttSettings).mockRejectedValueOnce(cause);
		const mqtt = await failure();
		expect(mqtt.message).toMatch(/接続・グループ・タグは取り込みましたが、MQTT の設定の保存に失敗/);
		expect(mqtt).toMatchObject({ recheck: true, cause });
		expect(saveGrpcSettings).not.toHaveBeenCalled();
		vi.mocked(saveGrpcSettings).mockRejectedValueOnce(cause);
		expect((await failure()).message).toContain('gRPC の設定の保存に失敗');
	});
});

describe('loadConfigPackage: 1 回で読んだ設定だけから書き出す', () => {
	const registry = (blockedReadOnlyTags: BlockedReadOnlyTag[] = []) => ({
		plcConnections: [plcConnection(1, 'plc1')],
		collectionGroups: [collectionGroup(1, 'g1', 1), collectionGroup(2, 'g2', 1)],
		tags: [registryTag(7, 'tag1', 2)],
		blockedReadOnlyTags
	});
	const blocked = (
		id: number,
		groupId: number,
		reason: BlockedReadOnlyTag['reason']
	): BlockedReadOnlyTag => ({
		id,
		name: `t${id}`,
		groupId,
		connectionName: 'plc1',
		groupName: `g${groupId}`,
		reason
	});

	it('専用の口を 1 回だけ呼び、一覧は呼ばない（タグの writable から印を推測しない）', async () => {
		vi.mocked(getConfigPackageRegistry).mockResolvedValue(registry());
		const exported = await loadConfigPackage();
		expect(exported.plcConnections.map((c) => c.name)).toEqual(['plc1']);
		expect(exported.collectionGroups.map((g) => g.name)).toEqual(['g1', 'g2']);
		expect(exported.tags.map((t) => [t.collectionGroupName, t.name])).toEqual([['g2', 'tag1']]);
		expect(getConfigPackageRegistry).toHaveBeenCalledTimes(1);
		for (const list of [listPlcConnections, listCollectionGroups, listTags]) {
			expect(list).not.toHaveBeenCalled();
		}
	});

	const heading = '「以前の設定で読み取り専用」のタグがあるため、書き出せません。';
	const clearable = (groups: string) => `先にグループの設定に合わせてください（${groups}）。`;
	const unknown = (groups: string) =>
		`書けるかを確かめられないタグは、ドライバを入れるか番地を直してから合わせるか、いらなければ削除してください（${groups}）。`;

	it.each([
		[
			'外せるタグだけ',
			[blocked(1, 1, 'clearable'), blocked(2, 1, 'clearable'), blocked(3, 2, 'clearable')],
			clearable("接続 'plc1' のグループ 'g1': 2 件、接続 'plc1' のグループ 'g2': 1 件")
		],
		[
			'確かめられないタグだけ',
			[blocked(1, 2, 'unknown')],
			unknown("接続 'plc1' のグループ 'g2': 1 件")
		],
		[
			'両方',
			[blocked(1, 1, 'unknown'), blocked(2, 1, 'clearable')],
			clearable("接続 'plc1' のグループ 'g1': 1 件") + unknown("接続 'plc1' のグループ 'g1': 1 件")
		]
	])(
		'印が失われるタグがあれば、グループごとの件数を示して断る（%s）',
		async (_label, tags, text) => {
			vi.mocked(getConfigPackageRegistry).mockResolvedValue(registry(tags));
			await expect(loadConfigPackage()).rejects.toThrow(new Error(heading + text));
		}
	);

	it('読めなければ書き出さない', async () => {
		vi.mocked(getConfigPackageRegistry).mockRejectedValue(new Error('boom'));
		await expect(loadConfigPackage()).rejects.toThrow('boom');
	});
});

describe('applyConfigPackage: タグの writable は送らない', () => {
	it('書き出したパッケージの本文に、タグの writable・印・ID・版を載せない', async () => {
		const exported = buildConfigPackage({
			plcConnections: [plcConnection(1, 'plc1')],
			collectionGroups: [collectionGroup(1, 'group1', 1)],
			tags: [registryTag(7, 'tag1', 1)],
			mqtt: currentMqtt,
			grpc: pkg.grpc
		});
		await apply(parseConfigPackage(serializeConfigPackage(exported)));
		const [tag] = sent().tags;
		expect(tag.name).toBe('tag1');
		for (const field of ['writable', 'readOnlyMark', 'notWritableReason', 'id', 'revision']) {
			expect(tag).not.toHaveProperty(field);
		}
		expect(sent().plcConnections[0]).not.toHaveProperty('id');
		expect(sent().collectionGroups[0]).not.toHaveProperty('plcConnectionId');
	});
});

describe('configPackageExportFilename（T19 S4、UX-42: settings/+page.svelte ローカル関数から移設）', () => {
	afterEach(() => {
		vi.useRealTimers();
	});

	it('banto-hub-config-YYYY-MM-DD.json 形式で、月・日をゼロ埋めする', () => {
		vi.useFakeTimers();
		vi.setSystemTime(new Date(2026, 0, 5, 12, 0, 0));

		expect(configPackageExportFilename()).toBe('banto-hub-config-2026-01-05.json');
	});

	it('2桁の月・日でもゼロ埋めが二重にならない', () => {
		vi.useFakeTimers();
		vi.setSystemTime(new Date(2026, 10, 23, 0, 0, 0));

		expect(configPackageExportFilename()).toBe('banto-hub-config-2026-11-23.json');
	});
});

describe('applyConfigPackage: 全件成功する通常の import（回帰ガード）', () => {
	it('summary（ConfigPackageImportSummary）を resolve する', async () => {
		const summary = await apply(pkg);
		expect(summary.counts.plcConnections).toEqual({ create: 1, update: 0 });
		expect(summary.counts.collectionGroups).toEqual({ create: 1, update: 0 });
		expect(summary.counts.tags).toEqual({ create: 1, update: 0 });
		expect(sent().tags[0].comment).toBe('');
		expect(summary.mqttApplied).toBe(true);
		expect(summary.grpcApplied).toBe(true);
		expect(summary.warnings).toEqual([]);
	});

	// 構成パッケージの経路だけ未対応で、shift_jis のタグが utf8 へ戻った不具合の回帰ガード
	// （2026-09-05）。
	it('tag の stringEncoding をそのまま送る（shift_jis が utf8 に落ちない）', async () => {
		await apply({ ...pkg, tags: pkg.tags.map((t) => ({ ...t, stringEncoding: 'shift_jis' })) });
		expect(sent().tags[0]).toMatchObject({ name: 'tag1', stringEncoding: 'shift_jis' });
	});
});

// --- S1（docs/hub/banto-hub-external-db-design.md §4.1・§2.2、実装指示5）:
// 構成パッケージは postgres 接続のパスワードを一切含まない
// （`configPackage.test.ts`側で export 自体を固定済み）ので、import 経路
// （`applyConfigPackage`）が実際に「パスワード無しで作成する」呼び出しに
// なることをここで固定する。

describe('DB 定義の取込', () => {
	const connection = {
		name: 'pg1',
		protocol: 'postgres',
		enabled: true,
		simulation: false,
		settings: { host: '10.0.0.5', port: 5432, database: 'appdb', username: 'appuser' }
	};
	const incoming: ConfigPackage = {
		...pkg,
		plcConnections: [connection],
		collectionGroups: [],
		tags: [],
		dbResources: [
			{
				name: 'recipe',
				kind: 'dataset',
				dbConnectionName: 'pg1',
				schema: 'public',
				table: 'recipe',
				mode: 'zeroOrOne',
				columns: [
					{
						name: 'number',
						column: 'recipe_no',
						role: 'argument',
						dataType: 'int32',
						nullable: false
					},
					{ name: 'rpm', column: 'rpm', role: 'output', dataType: 'int32', nullable: false }
				]
			}
		]
	};
	it('取込先の接続 ID で平文例外なしの下書きを作る', async () => {
		savedIds = { pg1: 98 };
		expect((await inspectConfigPackage(incoming)).counts.dbResources).toEqual({ create: 1 });
		const result = await apply(incoming);
		expect(result.counts.dbResources).toEqual({ create: 1 });
		expect(saveDbResource).toHaveBeenCalledWith(
			null,
			'recipe',
			'dataset',
			expect.objectContaining({ connectionId: 98, allowInsecureLoopback: false, mode: 'zeroOrOne' })
		);
	});
	it('一覧照会を新しい接続 ID に結び直し、許可した順序を保つ', async () => {
		const page = {
			key: ['rpm'],
			filters: [],
			sorts: [[{ column: 'rpm', direction: 'desc' as const }]],
			maxPageSize: 20
		};
		const pkg: ConfigPackage = {
			...incoming,
			dbResources: incoming.dbResources?.map((r) => ({ ...r, mode: 'page', page }))
		};
		savedIds = { pg1: 98 };
		await apply(pkg);
		expect(saveDbResource).toHaveBeenCalledWith(
			null,
			'recipe',
			'dataset',
			expect.objectContaining({
				connectionId: 98,
				allowInsecureLoopback: false,
				mode: 'page',
				page
			})
		);
	});
	const active: DbResource = {
		id: 2,
		name: 'recipe',
		kind: 'dataset',
		generation: 3,
		draft: {
			connectionId: 21,
			schema: 'public',
			table: 't',
			columns: [],
			allowInsecureLoopback: false
		},
		draftVersion: 2,
		activeVersion: 1,
		activeConnectionId: 98,
		contractVersion: 'active',
		validated: false
	};
	it('確認後に同名の有効版ができた場合も接続を書き換える前に中止する', async () => {
		await inspectConfigPackage(incoming);
		vi.mocked(listDbResources).mockResolvedValue([active]);
		await expect(applyOnly(incoming)).rejects.toThrow('同名');
		expect(bodies(false)).toEqual([]);
		expect(saveDbResource).not.toHaveBeenCalled();
	});
	it('旧形式でも有効版が使う接続の更新を検出し、その前の接続も書き込まない', async () => {
		const legacy: ConfigPackage = {
			...pkg,
			plcConnections: [...pkg.plcConnections, { ...connection, name: 'new' }, connection]
		};
		vi.mocked(listPlcConnections).mockResolvedValue([
			plcConnection(1, 'plc1'),
			{ ...connection, id: 98 }
		]);
		await inspectConfigPackage(legacy);
		vi.mocked(listDbResources).mockResolvedValue([active]);
		const conflict = /pg1.*recipe.*先に.*無効化/;
		await expect(applyOnly(legacy)).rejects.toThrow(conflict);
		await expect(inspectConfigPackage(legacy)).rejects.toThrow(conflict);
		await expect(inspectConfigPackage({ ...legacy, dbResources: [] })).rejects.toThrow(conflict);
		expect(bodies(false)).toEqual([]);
	});
	it('保存に失敗したら、その定義の名前を伝え、続きを保存しない', async () => {
		vi.mocked(saveDbResource).mockRejectedValue(new Error('だめ'));
		await expect(apply(incoming)).rejects.toThrow(
			/取り込みましたが、DB 定義「recipe」の保存に失敗/
		);
		expect(saveMqttSettings).not.toHaveBeenCalled();
	});
	it('同じ用途の下書きだけが使う接続は別接続の有効版に妨げられない', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([{ ...connection, id: 21 }]);
		vi.mocked(listDbResources).mockResolvedValue([{ ...active, name: 'other' }]);
		savedIds = { pg1: 21 };
		await inspectConfigPackage(incoming);
		await apply(incoming);
		expect(saveDbResource).toHaveBeenCalledWith(
			null,
			'recipe',
			'dataset',
			expect.objectContaining({ connectionId: 21 })
		);
	});
});

describe('applyConfigPackage: postgres（DB Source）接続とグループの本文', () => {
	it('接続はパッケージの settings だけを送り、password を載せない（保存済みは保たれる）。グループの querySql はそのまま送る', async () => {
		const connection = {
			name: 'pg1',
			protocol: 'postgres',
			enabled: true,
			simulation: false,
			settings: { host: '10.0.0.5', port: 5432, database: 'appdb', username: 'appuser' }
		};
		const group = {
			name: 'group-pg',
			plcConnectionName: 'pg1',
			periodMs: 1000,
			enabled: true,
			writable: false,
			querySql: 'SELECT id, temperature FROM sensors'
		};
		vi.mocked(listPlcConnections).mockResolvedValue([
			{
				...connection,
				id: 4,
				settings: { ...connection.settings, password: { $secret: 'set' } }
			}
		]);
		await apply({ ...pkg, plcConnections: [connection], collectionGroups: [group], tags: [] });
		expect(sent()).toEqual({ plcConnections: [connection], collectionGroups: [group], tags: [] });
	});
});

// --- 2026-09 レビュー是正: `dbConnectionsPasswordRequired` の過剰報告修正 ---
// apply 側は既存接続を `password` 省略で update すると保存済みパスワードを
// 維持する（S1a tri-state）ため、既に `passwordSet: true` の既存 postgres
// 接続を更新するだけの場合は再入力不要 - 通知は「新規作成される postgres
// 接続」と「既存 postgres 接続で現在 `passwordSet: false` のもの」だけに
// 絞られることを固定する（`configPackageAdmin.ts` の `inspectConfigPackage`
// 参照）。

describe('inspectConfigPackage: dbConnectionsPasswordRequired は再設定が必要な postgres 接続だけを列挙する', () => {
	function pkgWithConnections(connections: ConfigPackage['plcConnections']): ConfigPackage {
		return { ...pkg, plcConnections: connections, collectionGroups: [], tags: [] };
	}

	const pgConnection = {
		name: 'pg1',
		protocol: 'postgres',
		enabled: true,
		simulation: false,
		settings: { host: '10.0.0.5', port: 5432, database: 'appdb', username: 'appuser' }
	};

	function existingPg(password?: unknown): PlcConnection {
		return {
			id: 1,
			name: 'pg1',
			protocol: 'postgres',
			enabled: true,
			simulation: false,
			settings: {
				host: '10.0.0.5',
				port: 5432,
				database: 'appdb',
				username: 'appuser',
				...(password === undefined ? {} : { password })
			}
		};
	}

	it('新規作成される postgres 接続（既存に同名が無い）は列挙される', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([]);

		const inspection = await inspectConfigPackage(pkgWithConnections([pgConnection]));

		expect(inspection.dbConnectionsPasswordRequired).toEqual(['pg1']);
	});

	it('既存 postgres 接続を更新するだけで、今の password が $secret: set なら列挙されない', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([
			{
				id: 1,
				name: 'pg1',
				protocol: 'postgres',
				enabled: true,
				simulation: false,
				settings: {
					host: '10.0.0.5',
					port: 5432,
					database: 'appdb',
					username: 'appuser',
					password: { $secret: 'set' }
				}
			}
		]);

		const inspection = await inspectConfigPackage(pkgWithConnections([pgConnection]));

		expect(inspection.dbConnectionsPasswordRequired).toEqual([]);
	});

	it('既存 postgres 接続を更新するだけでも、今の password が無ければ列挙される', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([
			{
				id: 1,
				name: 'pg1',
				protocol: 'postgres',
				enabled: true,
				simulation: false,
				settings: { host: '10.0.0.5', port: 5432, database: 'appdb', username: 'appuser' }
			}
		]);

		const inspection = await inspectConfigPackage(pkgWithConnections([pgConnection]));

		expect(inspection.dbConnectionsPasswordRequired).toEqual(['pg1']);
	});

	it('今の password が unreadable（この PC で読めない）なら列挙される', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([existingPg({ $secret: 'unreadable' })]);
		const inspection = await inspectConfigPackage(pkgWithConnections([pgConnection]));
		expect(inspection.dbConnectionsPasswordRequired).toEqual(['pg1']);
	});

	it('同名の既存接続が postgres 以外なら（切り替え）列挙される', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([
			{ ...existingPg(), protocol: 'modbus-tcp', settings: { host: 'h', port: 502 } }
		]);
		const inspection = await inspectConfigPackage(pkgWithConnections([pgConnection]));
		expect(inspection.dbConnectionsPasswordRequired).toEqual(['pg1']);
	});

	it('postgres 以外の接続は create/update いずれでも列挙されない', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([
			{
				id: 1,
				name: 'plc1',
				protocol: 'modbus-tcp',
				enabled: true,
				simulation: false,
				settings: { host: '192.168.11.200', port: 502, unit_id: 1, word_order: 'low_high' }
			}
		]);

		const inspection = await inspectConfigPackage(
			pkgWithConnections([
				{
					name: 'plc1',
					protocol: 'modbus-tcp',
					enabled: true,
					simulation: false,
					settings: { host: '192.168.11.200', port: 502, unit_id: 1, word_order: 'low_high' }
				},
				{
					name: 'plc2',
					protocol: 'modbus-tcp',
					enabled: true,
					simulation: false,
					settings: { host: '192.168.11.201', port: 502, unit_id: 1, word_order: 'low_high' }
				}
			])
		);

		expect(inspection.dbConnectionsPasswordRequired).toEqual([]);
	});
});

// --- S6（docs/hub/banto-hub-external-db-design.md §5.2・§6 item 6）: sink group
// の import/inspect - 接続名・タグ名からサーバー側 id への解決を含む点が
// 他のエンティティと違うため個別に固定する。

describe('applyConfigPackage: sink group は接続名・タグ名を id へ解決してから CRUD する', () => {
	const pkgWithSinkGroup: ConfigPackage = {
		...pkg,
		plcConnections: [
			{
				name: 'pg1',
				protocol: 'postgres',
				enabled: true,
				simulation: false,
				settings: { host: '10.0.0.5', port: 5432, database: 'appdb', username: 'appuser' }
			}
		],
		collectionGroups: [],
		tags: [],
		sinkGroups: [
			{
				name: 'line1-log',
				dbConnectionName: 'pg1',
				mode: 'interval',
				intervalMs: 1000,
				tableName: 'public.tag_history',
				storeBad: false,
				enabled: true,
				tags: [{ plcConnectionName: 'plc1', collectionGroupName: 'group1', tagName: 'temp01' }]
			}
		]
	};

	// 版 2: sink のタグ参照は (接続名, グループ名, タグ名) で引くので、既存の
	// タグの所属グループ・接続も現在の環境に置く。
	function seedPgConnectionAndTag(): void {
		vi.mocked(listPlcConnections).mockResolvedValue([plcConnection(2, 'plc1')]);
		vi.mocked(listCollectionGroups).mockResolvedValue([collectionGroup(1, 'group1', 2)]);
		savedIds = { pg1: 1 };
		vi.mocked(listTags).mockResolvedValue([
			{
				id: 55,
				name: 'temp01',
				comment: '',
				collectionGroupId: 1,
				address: 'D100',
				dataType: 'i16',
				stringLength: null,
				stringEncoding: 'utf8',
				rawLo: null,
				rawHi: null,
				engLo: null,
				engHi: null,
				unit: null,
				decimals: 0,
				enabled: true,
				writable: false,
				readOnlyMark: false,
				notWritableReason: 'group',
				writeKind: 'normal',
				tagKind: 'plc',
				expression: null,
				retain: false,
				revision: 1
			}
		]);
	}

	it('createSinkGroup には接続 id・タグ id 配列を解決して渡す（新規作成）', async () => {
		seedPgConnectionAndTag();
		vi.mocked(listSinkGroups).mockResolvedValue([]);
		vi.mocked(createSinkGroup).mockResolvedValue({
			id: 9,
			name: 'line1-log',
			dbConnectionId: 1,
			mode: 'interval',
			intervalMs: 1000,
			tableName: 'public.tag_history',
			storeBad: false,
			enabled: true,
			tagIds: [55]
		});

		await apply(pkgWithSinkGroup);

		expect(createSinkGroup).toHaveBeenCalledWith({
			name: 'line1-log',
			dbConnectionId: 1,
			mode: 'interval',
			intervalMs: 1000,
			tableName: 'public.tag_history',
			storeBad: false,
			enabled: true,
			tagIds: [55]
		});
		expect(updateSinkGroup).not.toHaveBeenCalled();
	});

	it('同名の既存 sink group があれば updateSinkGroup を呼ぶ（作成ではなく更新）', async () => {
		seedPgConnectionAndTag();
		vi.mocked(listSinkGroups).mockResolvedValue([
			{
				id: 9,
				name: 'line1-log',
				dbConnectionId: 1,
				mode: 'interval',
				intervalMs: 5000,
				tableName: 'public.tag_history',
				storeBad: false,
				enabled: true,
				tagIds: [55]
			}
		]);
		vi.mocked(updateSinkGroup).mockResolvedValue({
			id: 9,
			name: 'line1-log',
			dbConnectionId: 1,
			mode: 'interval',
			intervalMs: 1000,
			tableName: 'public.tag_history',
			storeBad: false,
			enabled: true,
			tagIds: [55]
		});

		await apply(pkgWithSinkGroup);

		expect(updateSinkGroup).toHaveBeenCalledWith(9, {
			name: 'line1-log',
			dbConnectionId: 1,
			mode: 'interval',
			intervalMs: 1000,
			tableName: 'public.tag_history',
			storeBad: false,
			enabled: true,
			tagIds: [55]
		});
		expect(createSinkGroup).not.toHaveBeenCalled();
	});

	it('同じパッケージで取り込んだタグは、応答の ID で参照する', async () => {
		savedIds = { pg1: 1, 'plc1/group1/tag1': 70, 'plc1/group2/tag1': 71 };
		const ref = { plcConnectionName: 'plc1', collectionGroupName: 'group2', tagName: 'tag1' };
		await apply({
			...pkgWithSinkGroup,
			plcConnections: [...pkg.plcConnections, ...pkgWithSinkGroup.plcConnections],
			collectionGroups: [pkg.collectionGroups[0], { ...pkg.collectionGroups[0], name: 'group2' }],
			tags: [pkg.tags[0], { ...pkg.tags[0], collectionGroupName: 'group2' }],
			sinkGroups: [{ ...pkgWithSinkGroup.sinkGroups[0], tags: [ref] }]
		});
		expect(createSinkGroup).toHaveBeenCalledWith(
			expect.objectContaining({ dbConnectionId: 1, tagIds: [71] })
		);
	});

	it('保存に失敗したら、その sink group の名前を伝え、続きを保存しない', async () => {
		seedPgConnectionAndTag();
		vi.mocked(createSinkGroup).mockRejectedValue(new Error('だめ'));
		await expect(apply(pkgWithSinkGroup)).rejects.toThrow(
			/取り込みましたが、sink group「line1-log」の保存に失敗/
		);
		expect(saveMqttSettings).not.toHaveBeenCalled();
	});

	it('接続を解決できない sink group は warning を積んで CRUD を呼ばない', async () => {
		const summary = await apply({ ...pkgWithSinkGroup, plcConnections: [] });
		expect(createSinkGroup).not.toHaveBeenCalled();
		expect(updateSinkGroup).not.toHaveBeenCalled();
		expect(summary.warnings.some((w) => w.includes('line1-log'))).toBe(true);
	});

	it('inspectConfigPackage は sinkGroups の create/update 件数を数える', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([]);
		vi.mocked(listCollectionGroups).mockResolvedValue([]);
		vi.mocked(listTags).mockResolvedValue([]);
		vi.mocked(listSinkGroups).mockResolvedValue([]);

		const inspection = await inspectConfigPackage(pkgWithSinkGroup);

		expect(inspection.counts.sinkGroups).toEqual({ create: 1, update: 0 });
	});

	it('inspectConfigPackage は未解決の接続・タグを warning に積む', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([]);
		vi.mocked(listCollectionGroups).mockResolvedValue([]);
		vi.mocked(listTags).mockResolvedValue([]);
		vi.mocked(listSinkGroups).mockResolvedValue([]);

		const pkgWithUnresolvedRefs: ConfigPackage = {
			...pkgWithSinkGroup,
			plcConnections: [],
			sinkGroups: [
				{
					...pkgWithSinkGroup.sinkGroups[0],
					dbConnectionName: 'no-such-connection',
					tags: [
						{ plcConnectionName: 'plc1', collectionGroupName: 'group1', tagName: 'no-such-tag' }
					]
				}
			]
		};

		const inspection = await inspectConfigPackage(pkgWithUnresolvedRefs);

		expect(inspection.warnings.some((w) => w.includes('no-such-connection'))).toBe(true);
		expect(inspection.warnings.some((w) => w.includes('no-such-tag'))).toBe(true);
	});
});

// 版 3（R2b-6b-3、設計 §7.1）: 欄はドライバのスキーマ（`GET /api/drivers`）で確かめ、
// 欠けた欄を既定で埋めずに断る。確認の画面（inspect）と書き込み（apply）の両方で断る。
describe('applyConfigPackage / inspectConfigPackage: 版 3 の settings（欠けた欄・秘密の欄の断り）', () => {
	const slmpConn: PlcConnection = {
		id: 7,
		name: 'plcq',
		protocol: 'slmp',
		enabled: true,
		simulation: false,
		settings: { host: '10.0.0.8', port: 5007, cpu_type: 'Q', word_order: 'low_high' }
	};

	function slmpPackage(name: string, settings: Record<string, unknown>): ConfigPackage {
		return parseConfigPackage(
			JSON.stringify({
				...pkg,
				plcConnections: [{ name, protocol: 'slmp', enabled: true, simulation: false, settings }],
				collectionGroups: [],
				tags: []
			})
		);
	}

	it('cpu_type を持たない SLMP 接続は、確認の画面でも書き込みでも断り、何も送らない', async () => {
		const missing = slmpPackage('plcq', { host: '10.0.0.8', port: 5007, word_order: 'low_high' });
		await expect(inspectConfigPackage(missing)).rejects.toThrow(
			/plcConnections\[0\]\.settings\.cpu_type がありません/
		);
		await expect(applyOnly(missing)).rejects.toThrow(/settings\.cpu_type がありません/);
		expect(importConfigPackageRegistry).not.toHaveBeenCalled();
		expect(saveMqttSettings).not.toHaveBeenCalled();
	});

	it('パッケージの settings をそのまま送る（既存の Q 接続を R に戻さない）', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([slmpConn]);
		await apply(slmpPackage('plcq', { ...slmpConn.settings }));
		expect(sent().plcConnections).toEqual([
			{
				name: 'plcq',
				protocol: 'slmp',
				enabled: true,
				simulation: false,
				settings: { host: '10.0.0.8', port: 5007, cpu_type: 'Q', word_order: 'low_high' }
			}
		]);
	});

	it('Secret の欄と既定の無い任意の欄が欠けた接続は通り、Secret の欄を送らない（保存済みを保つ）', async () => {
		const fake = parseConfigPackage(
			JSON.stringify({
				...pkg,
				plcConnections: [
					{
						name: 'fake',
						protocol: FAKE_SECRET_DRIVER.id,
						enabled: true,
						simulation: false,
						settings: { host: 'h' }
					}
				],
				collectionGroups: [],
				tags: []
			})
		);
		await expect(inspectConfigPackage(fake)).resolves.toBeDefined();
		await apply(fake);
		expect(sent().plcConnections[0].settings).toEqual({ host: 'h' });
	});

	it('取り込み先の Hub に無いドライバの接続は断る', async () => {
		vi.mocked(listDrivers).mockResolvedValue([]);
		const modbusOnly = { ...pkg, collectionGroups: [], tags: [] };
		await expect(inspectConfigPackage(modbusOnly)).rejects.toThrow(
			/protocol 'modbus-tcp' はこの banto-hub にありません/
		);
	});
});

// --- 版 2（2026-10-19 オーナー決定: グループ名は接続内で一意）: グループは
// (接続名, グループ名)、タグは (接続名, グループ名, タグ名) で既存と突き合わせる。
// 名前だけで突き合わせると、別の接続の同名グループを更新して接続を付け替えたり、
// 別のグループの同名タグを動かしたりしてしまう。

describe('applyConfigPackage / inspectConfigPackage: 版 2 のキーで突き合わせる', () => {
	const tagTemplate = pkg.tags[0];

	it('comment・writeKind: 旧いパッケージ（省略）では送らず（保存済みを保つ）、明示の値は送る（#1502）', async () => {
		const legacy = parseConfigPackage(
			JSON.stringify({
				...pkg,
				tags: [{ ...tagTemplate, comment: undefined, writeKind: undefined }]
			})
		);
		await apply(legacy);
		expect(sent().tags[0]).not.toHaveProperty('comment');
		expect(sent().tags[0]).not.toHaveProperty('writeKind');

		const explicit = { ...pkg, tags: [{ ...tagTemplate, comment: '', writeKind: 'normal' }] };
		await apply(parseConfigPackage(JSON.stringify(explicit)));
		expect(sent().tags[0]).toMatchObject({ comment: '', writeKind: 'normal' });
	});

	it('同名のグループ・タグは、接続・グループが違えば別のものとして全部送る', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([
			plcConnection(1, 'plc1'),
			plcConnection(2, 'plc2')
		]);
		vi.mocked(listCollectionGroups).mockResolvedValue([collectionGroup(10, 'group1', 1)]);
		vi.mocked(listTags).mockResolvedValue([registryTag(100, 'tag1', 10)]);
		const group = pkg.collectionGroups[0];
		const same: ConfigPackage = {
			...pkg,
			plcConnections: [
				{ ...pkg.plcConnections[0], name: 'plc1' },
				{ ...pkg.plcConnections[0], name: 'plc2' }
			],
			collectionGroups: [
				group,
				{ ...group, name: 'group2' },
				{ ...group, plcConnectionName: 'plc2' }
			],
			tags: [
				tagTemplate,
				{ ...tagTemplate, collectionGroupName: 'group2' },
				{ ...tagTemplate, plcConnectionName: 'plc2' }
			]
		};
		// パッケージとして妥当（同じ名前でも接続・グループが違えば重複ではない）。
		expect(() => parseConfigPackage(JSON.stringify(same))).not.toThrow();
		expect((await inspectConfigPackage(same)).warnings).toEqual([]);
		// 誤りがあるときの件数は、今の設定との突き合わせで数える。
		vi.mocked(importConfigPackageRegistry).mockResolvedValueOnce(refused([TAG_ERROR], true));
		const { counts } = await inspectConfigPackage(same);
		expect(counts.collectionGroups).toEqual({ create: 2, update: 1 });
		expect(counts.tags).toEqual({ create: 2, update: 1 });

		expect((await apply(same)).warnings).toEqual([]);
		expect(sent().collectionGroups).toEqual(same.collectionGroups);
		expect(sent().tags).toEqual(same.tags);
	});

	it('sink group のタグ参照は、同名タグのうち接続・グループが一致するものへ解決する', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([
			plcConnection(1, 'plc1'),
			plcConnection(2, 'plc2'),
			{
				...plcConnection(3, 'pg1'),
				protocol: 'postgres',
				settings: { host: 'h', port: 5432, password: { $secret: 'set' } }
			}
		]);
		vi.mocked(listCollectionGroups).mockResolvedValue([
			collectionGroup(10, 'group1', 1),
			collectionGroup(20, 'group1', 2)
		]);
		vi.mocked(listTags).mockResolvedValue([
			registryTag(100, 'temp01', 10),
			registryTag(200, 'temp01', 20)
		]);
		vi.mocked(createSinkGroup).mockImplementation(async (input) => ({ id: 9, ...input }));

		const sinkOnly: ConfigPackage = {
			...pkg,
			plcConnections: [],
			collectionGroups: [],
			tags: [],
			sinkGroups: [
				{
					name: 'line2-log',
					dbConnectionName: 'pg1',
					mode: 'interval',
					intervalMs: 1000,
					tableName: 'public.tag_history',
					storeBad: false,
					enabled: true,
					tags: [{ plcConnectionName: 'plc2', collectionGroupName: 'group1', tagName: 'temp01' }]
				}
			]
		};

		const inspection = await inspectConfigPackage(sinkOnly);
		expect(inspection.warnings).toEqual([]);

		await apply(sinkOnly);
		expect(createSinkGroup).toHaveBeenCalledWith(
			expect.objectContaining({ dbConnectionId: 3, tagIds: [200] })
		);
	});

	it('参照先のタグが現在の環境に無ければ、接続・グループ・タグの組で warning を出す', async () => {
		vi.mocked(listPlcConnections).mockResolvedValue([plcConnection(1, 'plc1')]);
		vi.mocked(listCollectionGroups).mockResolvedValue([collectionGroup(10, 'group1', 1)]);
		vi.mocked(listTags).mockResolvedValue([registryTag(100, 'temp01', 10)]);

		const inspection = await inspectConfigPackage({
			...pkg,
			plcConnections: [],
			collectionGroups: [],
			tags: [],
			sinkGroups: [
				{
					name: 'log',
					dbConnectionName: 'plc1',
					mode: 'interval',
					intervalMs: 1000,
					tableName: 'public.tag_history',
					storeBad: false,
					enabled: true,
					// 同名のタグはあるが、別の接続（plc2）を指している。
					tags: [{ plcConnectionName: 'plc2', collectionGroupName: 'group1', tagName: 'temp01' }]
				}
			]
		});
		expect(inspection.warnings).toEqual([
			"sink group 'log' のタグ 'plc2 / group1 / temp01' は現在の環境で見つかりません"
		]);
	});
});

// R2a-2e（docs/hub/banto-hub-ingest-design.md §3.1・§5.1・§10.2）: push 接続の
// ブリッジは読む postgres 接続を名前（`dbConnectionName`）で送り、取り込み先の id に付け直すのは
// サーバー。API キーは移らないので、結果に push 接続の新しい id を返す。
describe('applyConfigPackage: R2a-2e push 接続のブリッジ', () => {
	const PG_SETTINGS = { host: '10.0.0.5', port: 5432, database: 'appdb', username: 'appuser' };

	function pushPackage(): ConfigPackage {
		return {
			...pkg,
			plcConnections: [
				// わざと push を postgres より前に並べる。
				{
					name: 'Bridge1',
					protocol: 'push',
					enabled: true,
					simulation: false,
					settings: {
						stale_timeout_ms: 5000,
						bridge: {
							kind: 'db',
							dbConnectionName: 'pg-a',
							queries: [
								{
									name: 'line1',
									period_ms: 1000,
									sql: 'SELECT temp FROM line1_now',
									columns: [{ column: 'temp', key: 'line1.temp' }]
								}
							]
						}
					}
				},
				{
					name: 'pg-a',
					protocol: 'postgres',
					enabled: true,
					simulation: false,
					settings: { ...PG_SETTINGS }
				}
			],
			collectionGroups: [],
			tags: []
		};
	}

	function savedConnection(
		input: { name: string; protocol: string; settings?: Record<string, unknown> },
		id: number
	): PlcConnection {
		return {
			id,
			name: input.name,
			protocol: input.protocol,
			enabled: true,
			simulation: false,
			settings: input.settings ?? {}
		};
	}

	it('ブリッジは接続名のまま送り、結果に push 接続の id を返す', async () => {
		savedIds = { 'pg-a': 40, Bridge1: 41 };
		const target = pushPackage();
		const summary = await apply(target);
		expect(sent().plcConnections).toEqual(target.plcConnections);
		expect(summary.ingestConnections).toEqual([{ name: 'Bridge1', id: 41 }]);
		expect(summary.warnings).toEqual([]);
	});

	it('ブリッジの読む接続を引けなければ、警告を積んでその接続と子を除く', async () => {
		const broken = pushPackage();
		broken.plcConnections = broken.plcConnections.filter((c) => c.name !== 'pg-a');
		broken.collectionGroups = [{ ...pkg.collectionGroups[0], plcConnectionName: 'Bridge1' }];
		broken.tags = [{ ...pkg.tags[0], plcConnectionName: 'Bridge1' }];
		const summary = await apply(broken);
		expect(sent()).toEqual({ plcConnections: [], collectionGroups: [], tags: [] });
		expect(summary.warnings).toEqual([
			"push 接続 'Bridge1' のブリッジが読む接続 'pg-a' を解決できませんでした",
			"collection group 'group1' の接続 'Bridge1' を解決できませんでした",
			"tag 'tag1' の接続 'Bridge1' のグループ 'group1' を解決できませんでした"
		]);
		expect(summary.ingestConnections).toEqual([]);
	});

	/** 書き出し元の Hub: pg-a は id 3、Bridge1（id 12）のブリッジは id 3 を読む。 */
	function exportedFromSourceHub(): string {
		return serializeConfigPackage(
			buildConfigPackage({
				plcConnections: [
					savedConnection(
						{
							name: 'Bridge1',
							protocol: 'push',
							settings: {
								bridge: {
									kind: 'db',
									db_connection_id: 3,
									queries: [
										{
											name: 'q',
											period_ms: 500,
											sql: 'SELECT 1 AS v',
											columns: [{ column: 'v', key: 'k' }]
										}
									]
								}
							}
						},
						12
					),
					savedConnection(
						{
							name: 'pg-a',
							protocol: 'postgres',
							settings: {
								host: 'db',
								port: 5432,
								database: 'd',
								username: 'u',
								password: { $secret: 'set' }
							}
						},
						3
					)
				],
				collectionGroups: [],
				tags: [],
				mqtt: { ...currentMqtt },
				grpc: { enabled: false, bind: '127.0.0.1', port: 50051 }
			})
		);
	}

	it('往復: 書き出した Hub の id・秘密の状態を送らず、ブリッジは名前で送る', async () => {
		const exported = exportedFromSourceHub();
		expect(exported).not.toContain('db_connection_id');
		savedIds = { 'pg-a': 80, Bridge1: 81 };
		const summary = await apply(parseConfigPackage(exported));
		expect(JSON.stringify(sent())).not.toContain('$secret');
		const settings = (name: string) => sent().plcConnections.find((c) => c.name === name)?.settings;
		expect(settings('pg-a')).toEqual({ host: 'db', port: 5432, database: 'd', username: 'u' });
		expect(settings('Bridge1')).toEqual({
			bridge: {
				kind: 'db',
				dbConnectionName: 'pg-a',
				queries: [
					{ name: 'q', period_ms: 500, sql: 'SELECT 1 AS v', columns: [{ column: 'v', key: 'k' }] }
				]
			}
		});
		expect(summary.ingestConnections).toEqual([{ name: 'Bridge1', id: 81 }]);
	});

	it('inspectConfigPackage は push 接続の名前を ingestConnections に出す（キーは移らない案内用）', async () => {
		const inspection = await inspectConfigPackage(pushPackage());
		expect(inspection.ingestConnections).toEqual(['Bridge1']);
		expect((await inspectConfigPackage(pkg)).ingestConnections).toEqual([]);
	});
});

describe('秘密の欄が null のパッケージは書き込みの前に断る（保存済みの秘密を消さない）', () => {
	const nullSecretConnections: ConfigPackage['plcConnections'][] = [
		[
			{
				name: 'pg1',
				protocol: 'postgres',
				enabled: true,
				simulation: false,
				settings: {
					host: '10.0.0.5',
					port: 5432,
					database: 'appdb',
					username: 'appuser',
					password: null
				}
			}
		],
		[
			{
				name: 'fake1',
				protocol: FAKE_SECRET_DRIVER.id,
				enabled: true,
				simulation: false,
				settings: { host: 'h', token: null }
			}
		]
	];

	for (const connections of nullSecretConnections) {
		it(`${connections[0].protocol}: inspect と apply が断り、何も送らない`, async () => {
			vi.mocked(listPlcConnections).mockResolvedValue([]);
			const target: ConfigPackage = {
				...pkg,
				plcConnections: connections,
				collectionGroups: [],
				tags: []
			};

			await expect(inspectConfigPackage(target)).rejects.toThrow(/は秘密の欄です/);
			await expect(applyOnly(target)).rejects.toThrow(/は秘密の欄です/);

			expect(importConfigPackageRegistry).not.toHaveBeenCalled();
		});
	}
});

describe('applyConfigPackage / inspectConfigPackage: 接続名・グループ名の「.」（2026-11-12 オーナー決定）', () => {
	function dottedPackage(connectionName: string, groupName: string): ConfigPackage {
		return {
			...pkg,
			plcConnections: [{ ...pkg.plcConnections[0], name: connectionName }],
			collectionGroups: [
				{ ...pkg.collectionGroups[0], name: groupName, plcConnectionName: connectionName }
			],
			tags: [],
			sinkGroups: []
		};
	}

	it('新しく作る「.」を含む接続・グループは、確認の画面でも書き込みでも名前を示して断り、何も送らない', async () => {
		const dotted = dottedPackage('plc.1', 'fast.1');
		const expected =
			/接続 'plc\.1': 接続名に「\.」は使えません.*収集グループ 'plc\.1 \/ fast\.1': グループ名に「\.」は使えません/;
		await expect(inspectConfigPackage(dotted)).rejects.toThrow(expected);
		await expect(applyOnly(dotted)).rejects.toThrow(expected);
		expect(importConfigPackageRegistry).not.toHaveBeenCalled();
	});

	it('既存と同じ名前（規則より前の「.」を含む名前）の接続・グループは更新として通す', async () => {
		const conn = plcConnection(1, 'plc.1');
		const group = collectionGroup(2, 'fast.1', 1);
		vi.mocked(listPlcConnections).mockResolvedValue([conn]);
		vi.mocked(listCollectionGroups).mockResolvedValue([group]);
		const dotted = dottedPackage('plc.1', 'fast.1');
		await apply(dotted);
		expect(sent()).toMatchObject({
			plcConnections: dotted.plcConnections,
			collectionGroups: dotted.collectionGroups
		});
	});
});

describe('applyConfigPackage / inspectConfigPackage: グループの書込みの許可', () => {
	it('既存のグループの許可は変えず、ファイルの値と違えば確認と結果の両方で知らせる', async () => {
		const conn = plcConnection(1, 'plc1');
		const group = collectionGroup(2, 'group1', 1);
		vi.mocked(listPlcConnections).mockResolvedValue([conn]);
		vi.mocked(listCollectionGroups).mockResolvedValue([group]);
		const file = (writable: boolean): ConfigPackage => ({
			...pkg,
			collectionGroups: [{ ...pkg.collectionGroups[0], writable }],
			tags: [],
			sinkGroups: []
		});
		const notice =
			/'group1' の書込みの許可は、取り込みでは変わりません（今の設定: 許可、ファイル: 許可しない）/;
		expect((await inspectConfigPackage(file(false))).warnings).toEqual([
			expect.stringMatching(notice)
		]);
		expect((await apply(file(false))).warnings).toEqual([expect.stringMatching(notice)]);
		expect((await apply(file(true))).warnings).toEqual([]);
	});

	it('グループの許可はファイルの値を送る（新しいグループはこの値で作られる）', async () => {
		await apply({
			...pkg,
			collectionGroups: [{ ...pkg.collectionGroups[0], writable: false }],
			tags: []
		});
		expect(sent().collectionGroups[0]).toMatchObject({ name: 'group1', writable: false });
	});
});
