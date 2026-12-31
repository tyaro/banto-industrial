import {
	getConfigPackageRegistry,
	importConfigPackageRegistry,
	listCollectionGroups,
	listDrivers,
	listPlcConnections,
	listTags,
	isSecretStateWire,
	type BlockedReadOnlyTag,
	type CollectionGroup,
	type PlcConnection,
	type Tag
} from './tagRegistryAdmin';
import { getGrpcSettings, saveGrpcSettings } from './grpcSettingsAdmin';
import { getMqttSettings, saveMqttSettings, type MqttSettings } from './mqttSettingsAdmin';
import {
	createSinkGroup,
	listSinkGroups,
	updateSinkGroup,
	type SinkGroup,
	type SinkGroupInput
} from './sinkGroupsAdmin';
import {
	buildConfigPackage,
	checkConfigPackageConnectionFields,
	configPackageGroupKey,
	configPackagePushBridge,
	configPackageTagKey,
	describeConfigPackageTagRef,
	planByKey,
	planByName,
	serializeConfigPackage,
	ConfigPackageParseError,
	type ConfigPackage,
	type ConfigPackageImportOptions,
	type ConfigPackageImportSummary,
	type ConfigPackageInspection
} from './configPackage';
import {
	ConfigPackageRegistryError,
	type ConfigPackageChecked,
	type ConfigPackageItemError,
	type ConfigPackageRegistryCount,
	type ConfigPackageRegistryInput,
	type ConfigPackageRegistryResult
} from './configPackageRegistry';
import { dottedNameError } from './dottedName';
import { listDbResources, saveDbResource } from './dbResourcesAdmin';

/**
 * 取り込みを始めてからの失敗。`message` は何が保存されたかを伝える文で、詳しい理由があれば
 * `cause`。
 */
export class ConfigPackageImportError extends Error {
	/** 見せていた確認が古くなったか。`true` なら確認をやり直す。 */
	readonly recheck: boolean;
	/** 保存の時に見つかった項目の誤り。 */
	readonly errors: ConfigPackageItemError[];

	constructor(
		message: string,
		options: { recheck?: boolean; errors?: ConfigPackageItemError[]; cause?: unknown } = {}
	) {
		super(message, { cause: options.cause });
		this.name = 'ConfigPackageImportError';
		this.recheck = options.recheck ?? false;
		this.errors = options.errors ?? [];
	}
}

function uniqueWarnings(items: readonly string[]): string[] {
	return [...new Set(items)];
}

function buildConnectionMap(connections: readonly PlcConnection[]): Map<string, PlcConnection> {
	return new Map(connections.map((connection) => [connection.name, connection]));
}

/** 予約の `virtual` 接続（`calc`・`mem`）。パッケージに載せず、取り込みもしない。 */
function isVirtualConnection(connection: { protocol: string }): boolean {
	return connection.protocol === 'virtual';
}

/**
 * 版 3: 既存の `postgres` 接続のパスワードがこの PC で使えるか（応答の
 * `settings.password` が `{"$secret": "set"}`）。`unreadable`（保存した値をこの PC で
 * 読めない）と、値が無い（キーが載らない）は使えない。
 */
function hasUsablePassword(connection: PlcConnection): boolean {
	const value = connection.settings?.password;
	return isSecretStateWire(value) && value.$secret === 'set';
}

/**
 * 版 2（2026-10-19 オーナー決定: グループ名は接続内で一意）: 現在の環境の
 * グループ・タグを、パッケージと同じキー（`configPackageGroupKey`/
 * `configPackageTagKey`）で引けるようにする。接続名・グループ名は id から
 * 引く。引けない行（孤児）はキーを持たない（`undefined`）。
 */
interface RegistryKeys {
	groupKey(group: CollectionGroup): string | undefined;
	tagKey(tag: Tag): string | undefined;
}

function registryKeys(
	connections: readonly Pick<PlcConnection, 'id' | 'name'>[],
	groups: readonly CollectionGroup[]
): RegistryKeys {
	const connectionNameById = new Map(connections.map((c) => [c.id, c.name]));
	const groupById = new Map(groups.map((g) => [g.id, g]));
	const groupKey = (group: CollectionGroup): string | undefined => {
		const connectionName = connectionNameById.get(group.plcConnectionId);
		return connectionName === undefined
			? undefined
			: configPackageGroupKey(connectionName, group.name);
	};
	return {
		groupKey,
		tagKey(tag: Tag): string | undefined {
			const group = groupById.get(tag.collectionGroupId);
			if (!group) return undefined;
			const connectionName = connectionNameById.get(group.plcConnectionId);
			return connectionName === undefined
				? undefined
				: configPackageTagKey(connectionName, group.name, tag.name);
		}
	};
}

function buildKeyedMap<T>(
	items: readonly T[],
	key: (item: T) => string | undefined
): Map<string, T> {
	const map = new Map<string, T>();
	for (const item of items) {
		const k = key(item);
		if (k !== undefined) map.set(k, item);
	}
	return map;
}

/**
 * 既存のグループの書込みの許可は、取り込みでは変えない（更新の口が受け付けない）。ファイルの値と
 * 違うものを黙って落とさず知らせる。
 */
function groupPermissionWarnings(
	pkg: ConfigPackage,
	currentGroups: readonly CollectionGroup[],
	keys: RegistryKeys
): string[] {
	const label = (writable: boolean) => (writable ? '許可' : '許可しない');
	const current = buildKeyedMap(currentGroups, keys.groupKey);
	return pkg.collectionGroups.flatMap((group) => {
		const now = current.get(configPackageGroupKey(group.plcConnectionName, group.name));
		if (now === undefined || now.writable === group.writable) return [];
		return [
			`接続 '${group.plcConnectionName}' のグループ '${group.name}' の書込みの許可は、取り込みでは変わりません（今の設定: ${label(now.writable)}、ファイル: ${label(group.writable)}）`
		];
	});
}

/**
 * 接続名・グループ名に `.` は使えない（2026-11-12 オーナー決定、`dottedName.ts`）。取り込みで
 * **新しく作る**接続・グループのうち `.` を含む名前を、書き込む前にまとめて断る（途中まで
 * 書いてからサーバーに断られないように）。同じ名前の既存のものは更新で名前が変わらないので、
 * その規則より前の名前でも通す（サーバーと同じ）。確認の画面と書き込みの前の両方で呼ぶ。
 */
function checkConfigPackageDottedNames(
	pkg: Pick<ConfigPackage, 'plcConnections' | 'collectionGroups'>,
	currentConnections: readonly PlcConnection[],
	currentGroups: readonly CollectionGroup[]
): void {
	const connectionNames = new Set(currentConnections.map((connection) => connection.name));
	const keys = registryKeys(currentConnections, currentGroups);
	const groupKeys = new Set(currentGroups.map((group) => keys.groupKey(group)));
	const problems: string[] = [];
	for (const connection of pkg.plcConnections) {
		if (isVirtualConnection(connection) || connectionNames.has(connection.name)) continue;
		const message = dottedNameError(connection.name, '接続名');
		if (message !== null) problems.push(`接続 '${connection.name}': ${message}`);
	}
	for (const group of pkg.collectionGroups) {
		if (groupKeys.has(configPackageGroupKey(group.plcConnectionName, group.name))) continue;
		const message = dottedNameError(group.name, 'グループ名');
		if (message !== null) {
			problems.push(`収集グループ '${group.plcConnectionName} / ${group.name}': ${message}`);
		}
	}
	if (problems.length > 0) {
		throw new ConfigPackageParseError(
			`構成パッケージに作れない名前があります。名前を変えて書き出し直してください（${problems.join('、')}）`
		);
	}
}

function collectConnectionNames(
	current: readonly PlcConnection[],
	pkg: ConfigPackage
): Set<string> {
	const names = new Set(current.map((connection) => connection.name));
	for (const connection of pkg.plcConnections) {
		names.add(connection.name);
	}
	return names;
}

function collectTagKeys(
	current: readonly Tag[],
	keys: RegistryKeys,
	pkg: ConfigPackage
): Set<string> {
	const result = new Set<string>();
	for (const tag of current) {
		const key = keys.tagKey(tag);
		if (key !== undefined) result.add(key);
	}
	for (const tag of pkg.tags) {
		result.add(configPackageTagKey(tag.plcConnectionName, tag.collectionGroupName, tag.name));
	}
	return result;
}

function resolveMqttCredentials(
	existing: MqttSettings,
	options: ConfigPackageImportOptions
): { username: string | null; password: string } {
	const username = options.mqttUsername?.trim();
	const password = options.mqttPassword ?? '';
	return {
		username: username === undefined || username === '' ? existing.username : username,
		password
	};
}

/**
 * パッケージはタグの「以前の設定で読み取り専用」の印を持たないので、印が残ったまま書き出すと
 * 取り込んだ先で書けるようになる。残っていれば書き出さない。
 */
function assertNoBlockedTags(blocked: readonly BlockedReadOnlyTag[]): void {
	const describe = (reason: BlockedReadOnlyTag['reason']): string => {
		const counts = new Map<number, { label: string; count: number }>();
		for (const tag of blocked) {
			if (tag.reason !== reason) continue;
			const label = `接続 '${tag.connectionName}' のグループ '${tag.groupName}'`;
			const count = (counts.get(tag.groupId)?.count ?? 0) + 1;
			counts.set(tag.groupId, { label, count });
		}
		return [...counts.values()].map(({ label, count }) => `${label}: ${count} 件`).join('、');
	};
	if (blocked.length === 0) return;
	const clearable = describe('clearable');
	const unknown = describe('unknown');
	throw new Error(
		[
			'「以前の設定で読み取り専用」のタグがあるため、書き出せません。',
			clearable && `先にグループの設定に合わせてください（${clearable}）。`,
			unknown &&
				`書けるかを確かめられないタグは、ドライバを入れるか番地を直してから合わせるか、いらなければ削除してください（${unknown}）。`
		].join('')
	);
}

export async function loadConfigPackage(): Promise<ConfigPackage> {
	// 接続・グループ・タグと印の確認は 1 回の応答だけを使う（別々に読むと、間に変わった
	// 印を見落とす）。
	const [registry, sinkGroups, mqtt, grpc, dbResources] = await Promise.all([
		getConfigPackageRegistry(),
		listSinkGroups(),
		getMqttSettings(),
		getGrpcSettings(),
		listDbResources()
	]);
	assertNoBlockedTags(registry.blockedReadOnlyTags);
	const { plcConnections, collectionGroups, tags } = registry;
	return buildConfigPackage({
		plcConnections,
		collectionGroups,
		tags,
		sinkGroups,
		mqtt,
		grpc,
		dbResources
	});
}

/**
 * T19 S4（UX-42）: 元は `settings/+page.svelte` ローカル関数だったものを、
 * コマンドパレット（`commands.ts`）からも export できるようここへ移設。
 * 純関数なので vitest でテストできる（`configPackageAdmin.test.ts` 参照）。
 */
export function configPackageExportFilename(): string {
	const now = new Date();
	const y = now.getFullYear();
	const m = String(now.getMonth() + 1).padStart(2, '0');
	const d = String(now.getDate()).padStart(2, '0');
	return `banto-hub-config-${y}-${m}-${d}.json`;
}

/**
 * T19 S4（UX-42）: 設定画面の「JSON をダウンロード」ボタンとコマンド
 * パレットの `config.export` コマンドの両方から呼べる、export の中核処理。
 * `loadConfigPackage()` → `serializeConfigPackage()` → Blob → ブラウザ
 * ダウンロードのみを行い、トースト表示やエラー state は呼び出し側の責務
 * のまま据え置く（設定画面は既存の `configPackageWorking`/
 * `configPackageLoadError` state、パレットは `toastStore` を使う - 呼び出し
 * 元ごとに UI フィードバックの手段が違うため）。失敗時は呼び出し元が
 * catch できるよう例外はそのまま投げる。
 */
export async function exportConfigPackageToDownload(): Promise<void> {
	const pkg = await loadConfigPackage();
	const blob = new Blob([serializeConfigPackage(pkg)], {
		type: 'application/json;charset=utf-8'
	});
	const url = URL.createObjectURL(blob);
	try {
		const a = document.createElement('a');
		a.href = url;
		a.download = configPackageExportFilename();
		a.click();
	} finally {
		URL.revokeObjectURL(url);
	}
}

// 確認時と適用直前の両方で検査する。その後の競合も POST の一意制約で拒否される。
async function checkDbImports(
	pkg: ConfigPackage,
	connections: PlcConnection[],
	groups: CollectionGroup[],
	sinks: SinkGroup[]
) {
	// DB 定義を含まない旧パッケージでも、既存接続の更新は有効版に影響する。
	const byName = buildConnectionMap(connections);
	const updates = new Map<number, string>();
	for (const incoming of pkg.plcConnections) {
		const current = byName.get(incoming.name);
		if (current && !isVirtualConnection(incoming)) updates.set(current.id, current.name);
	}
	if (!updates.size && !pkg.dbResources?.length) return;
	const existing = await listDbResources();
	for (const row of existing) {
		if (row.activeConnectionId === null) continue;
		const name = updates.get(row.activeConnectionId);
		if (name !== undefined) {
			throw new ConfigPackageParseError(
				'接続「' +
					name +
					'」は DB 定義「' +
					row.name +
					'」の有効版が使用中です。先にその定義を無効化してください。'
			);
		}
	}
	for (const resource of pkg.dbResources ?? []) {
		if (existing.some((row) => row.name === resource.name))
			throw new ConfigPackageParseError(
				'同名の DB 定義を上書きできません（' + resource.name + '）'
			);
		const conn = byName.get(resource.dbConnectionName);
		if (!conn) continue;
		if (
			conn.protocol !== 'postgres' ||
			existing.some((r) => r.draft.connectionId === conn.id && r.kind !== resource.kind)
		) {
			throw new ConfigPackageParseError(
				'取込先の接続の用途または有効な DB 定義を確認してください（' + conn.name + '）'
			);
		}
		if (
			resource.kind === 'command' &&
			(groups.some((g) => g.plcConnectionId === conn.id) ||
				sinks.some((g) => g.dbConnectionId === conn.id) ||
				connections.some(
					(c) =>
						c.protocol === 'push' &&
						(c.settings.bridge as { db_connection_id?: number } | undefined)?.db_connection_id ===
							conn.id
				))
		)
			throw new ConfigPackageParseError(
				'使用中の接続は DB Command 専用に変更できません（' + conn.name + '）'
			);
	}
}

/**
 * まとめて保存する口へ送る接続・グループ・タグ。仮想の接続と、参照を解決できない項目は、警告に
 * して除く（サーバーは誤りにする）。`calc`・`mem` は取り込み先に必ずあるので、その下のグループと
 * タグは送る。
 */
function registryInput(
	pkg: ConfigPackage,
	currentConnections: readonly PlcConnection[],
	currentGroups: readonly CollectionGroup[],
	keys: RegistryKeys
): { input: ConfigPackageRegistryInput; warnings: string[] } {
	const warnings: string[] = [];
	const bridgeDb = (c: ConfigPackage['plcConnections'][number]) =>
		configPackagePushBridge(c)?.dbConnectionName;
	const connectionNames = new Set(currentConnections.map((c) => c.name));
	for (const c of pkg.plcConnections) {
		if (!isVirtualConnection(c) && bridgeDb(c) === undefined) connectionNames.add(c.name);
	}
	const plcConnections = pkg.plcConnections.filter((c) => {
		if (isVirtualConnection(c)) {
			warnings.push(`virtual connection '${c.name}' は構成パッケージに含めません`);
			return false;
		}
		const db = bridgeDb(c);
		if (db !== undefined && !connectionNames.has(db)) {
			warnings.push(`push 接続 '${c.name}' のブリッジが読む接続 '${db}' を解決できませんでした`);
			return false;
		}
		return true;
	});
	for (const c of plcConnections) connectionNames.add(c.name);

	const groupKeys = new Set(currentGroups.map(keys.groupKey));
	const collectionGroups = pkg.collectionGroups.filter((group) => {
		if (connectionNames.has(group.plcConnectionName)) return true;
		warnings.push(
			`collection group '${group.name}' の接続 '${group.plcConnectionName}' を解決できませんでした`
		);
		return false;
	});
	for (const g of collectionGroups) {
		groupKeys.add(configPackageGroupKey(g.plcConnectionName, g.name));
	}
	const tags = pkg.tags.filter((tag) => {
		if (groupKeys.has(configPackageGroupKey(tag.plcConnectionName, tag.collectionGroupName))) {
			return true;
		}
		warnings.push(
			`tag '${tag.name}' の接続 '${tag.plcConnectionName}' のグループ '${tag.collectionGroupName}' を解決できませんでした`
		);
		return false;
	});
	return { input: { plcConnections, collectionGroups, tags }, warnings };
}

function registryCounts(counts: ConfigPackageRegistryResult['counts']) {
	const of = ({ created, updated }: ConfigPackageRegistryCount) => ({
		create: created,
		update: updated
	});
	return {
		plcConnections: of(counts.plcConnections),
		collectionGroups: of(counts.collectionGroups),
		tags: of(counts.tags)
	};
}

/**
 * ファイルを選んだとき（と、確認のやり直し）の確認。項目の誤りと、新しく書けるようになるタグは、
 * サーバーの dry run（docs/simple-tag-setup-design.md §4.5）で求める。
 */
export async function inspectConfigPackage(pkg: ConfigPackage): Promise<ConfigPackageInspection> {
	const [
		currentConnections,
		currentGroups,
		currentTags,
		currentSinkGroups,
		mqttSettings,
		grpcSettings,
		drivers
	] = await Promise.all([
		listPlcConnections(),
		listCollectionGroups(),
		listTags(),
		listSinkGroups(),
		getMqttSettings(),
		getGrpcSettings(),
		listDrivers()
	]);
	// 版 3（設計 §7.1）: 欠けた欄・秘密の欄をこの Hub のドライバのスキーマで断る。確認の
	// 画面に進む前（読み込みのエラーとして）に出す。
	checkConfigPackageConnectionFields(pkg, drivers);
	checkConfigPackageDottedNames(pkg, currentConnections, currentGroups);
	await checkDbImports(pkg, currentConnections, currentGroups, currentSinkGroups);

	const keys = registryKeys(currentConnections, currentGroups);
	const { input, warnings } = registryInput(pkg, currentConnections, currentGroups, keys);
	const checked = await importConfigPackageRegistry(input, true);
	const confirmation = checked.newlyWritable?.confirmation;
	if (checked.ok && !confirmation) {
		throw new Error('保存の前の確認の内容を取得できませんでした');
	}
	const currentConnectionNames = collectConnectionNames(currentConnections, pkg);
	const connectionPlans = planByName(
		pkg.plcConnections,
		currentConnections.filter((connection) => !isVirtualConnection(connection))
	);
	// 版 2: グループは (接続名, グループ名)、タグは (接続名, グループ名, タグ名) で
	// 突き合わせる（グループ名は接続内でのみ一意 - 2026-10-19 オーナー決定）。
	const groupPlans = planByKey(
		pkg.collectionGroups,
		currentGroups,
		(group) => configPackageGroupKey(group.plcConnectionName, group.name),
		keys.groupKey
	);
	const tagPlans = planByKey(
		pkg.tags,
		currentTags,
		(tag) => configPackageTagKey(tag.plcConnectionName, tag.collectionGroupName, tag.name),
		keys.tagKey
	);
	const sinkGroupPlans = planByName(pkg.sinkGroups, currentSinkGroups);
	const excluded = [...warnings];
	warnings.push(...groupPermissionWarnings(pkg, currentGroups, keys));

	// S6: sink group が参照する接続・タグが現在の環境に存在するか
	// （このパッケージ内で作成される予定のものも許容 - `currentConnectionNames`
	// は`collectConnectionNames`がパッケージ内の名前も既に足し込んでいる）。
	const currentTagKeys = collectTagKeys(currentTags, keys, pkg);
	for (const sinkGroup of pkg.sinkGroups) {
		if (!currentConnectionNames.has(sinkGroup.dbConnectionName)) {
			warnings.push(
				`sink group '${sinkGroup.name}' の接続 '${sinkGroup.dbConnectionName}' は現在の環境で見つかりません`
			);
		}
		for (const ref of sinkGroup.tags) {
			if (
				!currentTagKeys.has(
					configPackageTagKey(ref.plcConnectionName, ref.collectionGroupName, ref.tagName)
				)
			) {
				warnings.push(
					`sink group '${sinkGroup.name}' のタグ '${describeConfigPackageTagRef(ref)}' は現在の環境で見つかりません`
				);
			}
		}
	}

	return {
		counts: {
			plcConnections: {
				create: connectionPlans.create.length,
				update: connectionPlans.update.length
			},
			collectionGroups: { create: groupPlans.create.length, update: groupPlans.update.length },
			tags: { create: tagPlans.create.length, update: tagPlans.update.length },
			// 誤りがあると、サーバーの件数は 0。
			...(checked.ok ? registryCounts(checked.counts) : {}),
			...(pkg.dbResources?.length ? { dbResources: { create: pkg.dbResources.length } } : {}),
			sinkGroups: { create: sinkGroupPlans.create.length, update: sinkGroupPlans.update.length }
		},
		warnings: uniqueWarnings(warnings),
		mqttCredentialsRequired: pkg.mqtt.enabled,
		mqttSettings,
		grpcSettings,
		// S1（実装指示5）: export に password を含めない
		// （`CONFIG_PACKAGE_EXCLUDED_SECRETS`）ので、パッケージが持つ postgres 接続は
		// 必ずパスワード無しで import される。ただし apply 側は name が一致する既存接続を
		// `settings.password` 抜きで update する（秘密のキーの省略は「保つ」、REST の
		// tri-state）ので、使えるパスワードを持つ既存 postgres 接続を更新するだけの
		// ケースでは再入力は不要 - 過剰に「全件再設定要」と案内しないよう、実際に再設定が
		// 必要な接続だけに絞る（2026-09 レビュー是正）:
		// (a) 新規作成される postgres 接続（このパッケージにしか存在しない）
		// (b) 既存の接続を更新するが、今の `settings.password` が `{"$secret": "set"}` で
		//     ないもの（未設定・この PC で読めない `unreadable`・postgres 以外からの切り替え）
		//     - 版 3 で `passwordSet` の代わりに `$secret` の状態で見る（設計 §7.1）
		dbConnectionsPasswordRequired: [
			...connectionPlans.create
				.filter((connection) => connection.protocol === 'postgres')
				.map((connection) => connection.name),
			...connectionPlans.update
				.filter(
					({ incoming, existing }) =>
						incoming.protocol === 'postgres' && !hasUsablePassword(existing)
				)
				.map(({ incoming }) => incoming.name)
		],
		// R2a-2e（docs/hub/banto-hub-ingest-design.md §5.1）: API キーは移らない。
		ingestConnections: pkg.plcConnections
			.filter((connection) => connection.protocol === 'push')
			.map((connection) => connection.name),
		errors: checked.errors,
		newlyWritable: checked.newlyWritable,
		checked: checked.ok && confirmation ? { input, warnings: excluded, confirmation } : undefined
	};
}

const REST_NOT_SAVED = '続き（DB 定義・sink group・MQTT・gRPC）は保存していません。';

/** 接続・グループ・タグを保存する。何が保存されたかを、失敗の文で伝える。 */
async function saveRegistry(
	input: ConfigPackageRegistryInput,
	confirmation: string
): Promise<Required<Pick<ConfigPackageRegistryResult, 'counts' | 'ids'>>> {
	let saved: ConfigPackageRegistryResult;
	try {
		saved = await importConfigPackageRegistry(input, false, confirmation);
	} catch (cause) {
		if (!(cause instanceof ConfigPackageRegistryError)) {
			throw new ConfigPackageImportError(
				`接続・グループ・タグを保存できたかどうか分かりません。${REST_NOT_SAVED}`,
				{ recheck: true, cause }
			);
		}
		if (cause.reason === 'changed') {
			throw new ConfigPackageImportError(
				'確認の後に設定が変わったため、何も保存していません。内容を確かめて、もう一度実行してください。',
				{ recheck: true }
			);
		}
		if (cause.reason === 'savedNotApplied') {
			throw new ConfigPackageImportError(`${cause.message} ${REST_NOT_SAVED}`, { recheck: true });
		}
		throw new ConfigPackageImportError(cause.message);
	}
	if (!saved.ok) {
		throw new ConfigPackageImportError('取り込めない項目があるため、何も保存していません。', {
			errors: saved.errors
		});
	}
	if (!saved.ids) {
		throw new ConfigPackageImportError(
			`接続・グループ・タグは保存しましたが、結果を読めませんでした。${REST_NOT_SAVED}`,
			{ recheck: true }
		);
	}
	return { counts: saved.counts, ids: saved.ids };
}

/** 接続・グループ・タグを保存した後の 1 つの保存。失敗したら、どこで止まったかを伝える。 */
async function saveAfterRegistry<T>(what: string, save: () => Promise<T>): Promise<T> {
	try {
		return await save();
	} catch (cause) {
		throw new ConfigPackageImportError(
			`接続・グループ・タグは取り込みましたが、${what}の保存に失敗し、そこで止めました。`,
			{ recheck: true, cause }
		);
	}
}

/**
 * 取り込む。`checked` は、見せた確認（{@link inspectConfigPackage}）の結果で、接続・グループ・
 * タグはその本文をそのまま送る（確認の後に接続が消えていれば、サーバーが誤りにする）。
 *
 * 接続・グループ・タグは 1 回でまとめて保存する（1 つでも誤りがあれば何も保存しない）。その後に、
 * DB 定義 → sink group → MQTT → gRPC を 1 件ずつ保存する。DB 定義が DB Command 専用にする接続を
 * ほかの用途と兼ねていないことは、その前に確かめてある（`parseConfigPackage`・`checkDbImports`）。
 */
export async function applyConfigPackage(
	pkg: ConfigPackage,
	checked: ConfigPackageChecked,
	options: ConfigPackageImportOptions = {}
): Promise<ConfigPackageImportSummary> {
	const [currentConnections, currentGroups, currentTags, currentSinkGroups, currentMqtt, drivers] =
		await Promise.all([
			listPlcConnections(),
			listCollectionGroups(),
			listTags(),
			listSinkGroups(),
			getMqttSettings(),
			listDrivers()
		]);
	// 版 3: 確認の画面（`inspectConfigPackage`）と同じ確かめを、書き込む前にもう一度する
	// （確認の後にドライバの構成が変わっても、欠けた欄を既定で埋めて書き込まない）。
	checkConfigPackageConnectionFields(pkg, drivers);
	checkConfigPackageDottedNames(pkg, currentConnections, currentGroups);
	await checkDbImports(pkg, currentConnections, currentGroups, currentSinkGroups);

	const keys = registryKeys(currentConnections, currentGroups);
	const { input } = checked;
	const warnings = [...checked.warnings, ...groupPermissionWarnings(pkg, currentGroups, keys)];

	const { counts, ids } = await saveRegistry(input, checked.confirmation);

	// パッケージに無い今ある接続・タグは今の一覧から、保存したものは応答の ID で引く。
	const connectionIds = new Map(currentConnections.map((c) => [c.name, c.id]));
	for (const [name, id] of Object.entries(ids.plcConnections)) connectionIds.set(name, id);
	const tagIds = new Map(currentTags.map((tag) => [keys.tagKey(tag), tag.id]));
	for (const group of ids.collectionGroups) {
		for (const [name, id] of Object.entries(group.tags)) {
			tagIds.set(configPackageTagKey(group.plcConnectionName, group.name, name), id);
		}
	}

	for (const { name, kind, dbConnectionName, ...definition } of pkg.dbResources ?? []) {
		await saveAfterRegistry(`DB 定義「${name}」`, async () => {
			const connectionId = connectionIds.get(dbConnectionName);
			if (connectionId === undefined) {
				throw new ConfigPackageParseError(`DB 接続が見つかりません（${dbConnectionName}）`);
			}
			await saveDbResource(null, name, kind, {
				...definition,
				connectionId,
				allowInsecureLoopback: false
			});
		});
	}

	const sinkGroupByName = new Map(currentSinkGroups.map((group) => [group.name, group]));
	for (const sinkGroup of pkg.sinkGroups) {
		const dbConnectionId = connectionIds.get(sinkGroup.dbConnectionName);
		if (dbConnectionId === undefined) {
			warnings.push(
				`sink group '${sinkGroup.name}' の接続 '${sinkGroup.dbConnectionName}' を解決できませんでした`
			);
			continue;
		}
		const sinkTagIds: number[] = [];
		for (const ref of sinkGroup.tags) {
			const id = tagIds.get(
				configPackageTagKey(ref.plcConnectionName, ref.collectionGroupName, ref.tagName)
			);
			if (id === undefined) {
				warnings.push(
					`sink group '${sinkGroup.name}' のタグ '${describeConfigPackageTagRef(ref)}' を解決できませんでした`
				);
			} else {
				sinkTagIds.push(id);
			}
		}
		// タグを 1 件も解決できなければ送らない（サーバーは 1 件以上を求める。理由は上の警告）。
		if (sinkTagIds.length === 0 && sinkGroup.tags.length > 0) continue;
		const sinkInput: SinkGroupInput = {
			name: sinkGroup.name,
			dbConnectionId,
			mode: sinkGroup.mode,
			intervalMs: sinkGroup.intervalMs,
			tableName: sinkGroup.tableName,
			storeBad: sinkGroup.storeBad,
			enabled: sinkGroup.enabled,
			tagIds: sinkTagIds
		};
		const existing = sinkGroupByName.get(sinkGroup.name);
		await saveAfterRegistry(`sink group「${sinkGroup.name}」`, () =>
			existing ? updateSinkGroup(existing.id, sinkInput) : createSinkGroup(sinkInput)
		);
	}

	const mqtt = resolveMqttCredentials(currentMqtt, options);
	await saveAfterRegistry('MQTT の設定', () =>
		saveMqttSettings({
			enabled: pkg.mqtt.enabled,
			host: pkg.mqtt.host,
			port: pkg.mqtt.port,
			clientId: pkg.mqtt.clientId,
			username: mqtt.username,
			password: mqtt.password,
			prefix: pkg.mqtt.prefix,
			qos: pkg.mqtt.qos,
			minIntervalMs: pkg.mqtt.minIntervalMs
		})
	);
	await saveAfterRegistry('gRPC の設定', () => saveGrpcSettings(pkg.grpc));

	const sinkPlan = planByName(pkg.sinkGroups, currentSinkGroups);
	return {
		counts: {
			...registryCounts(counts),
			sinkGroups: { create: sinkPlan.create.length, update: sinkPlan.update.length },
			...(pkg.dbResources?.length ? { dbResources: { create: pkg.dbResources.length } } : {})
		},
		mqttApplied: true,
		grpcApplied: true,
		warnings: uniqueWarnings(warnings),
		// R2a-2e（docs/hub/banto-hub-ingest-design.md §5.1）: キーは移らないので、取り込み先の ID を
		// 案内する。
		ingestConnections: input.plcConnections.flatMap(({ name, protocol }) =>
			protocol === 'push' ? [{ name, id: ids.plcConnections[name] }] : []
		)
	};
}
