/**
 * 構成パッケージの接続・グループ・タグをまとめて検査・保存する口（`POST
 * /api/config-package/registry`、docs/hub/hub-access-simplification-design.md §5.9）の型と、
 * 誤りの一覧の文。要求は `tagRegistryAdmin.ts` の `importConfigPackageRegistry`。
 */
import type { ConfigPackage } from './configPackage';
import type { NewlyWritable } from './newlyWritable';

export type ConfigPackageRegistryInput = Pick<
	ConfigPackage,
	'plcConnections' | 'collectionGroups' | 'tags'
>;

/**
 * 成功した dry run で確かめた内容。保存はこれをそのまま送る（作り直すと、確認の後の変更で
 * 除く項目が変わり、見せていないものを保存しうる）。
 */
export interface ConfigPackageChecked {
	/** dry run に送った本文。 */
	input: ConfigPackageRegistryInput;
	/** 本文から除いた項目の警告。 */
	warnings: string[];
	confirmation: string;
}

/** 1 つの項目の誤り。名前は読めたものだけ。 */
export interface ConfigPackageItemError {
	/** `configuration` は全部を当てた後の構成の誤り（生存信号など）で、名前が無い。 */
	kind: 'plcConnection' | 'collectionGroup' | 'tag' | 'configuration';
	index: number | null;
	plcConnectionName: string | null;
	collectionGroupName: string | null;
	tagName: string | null;
	fieldErrors: { field: string; message: string }[];
}

export interface ConfigPackageRegistryCount {
	created: number;
	updated: number;
}

/** 取り込んだ項目の、この Hub での ID。 */
export interface ConfigPackageSavedIds {
	/** 名前 → ID。 */
	plcConnections: Record<string, number>;
	collectionGroups: {
		plcConnectionName: string;
		name: string;
		id: number;
		/** 名前 → ID。 */
		tags: Record<string, number>;
	}[];
}

export interface ConfigPackageRegistryResult {
	/** `false` なら何も保存していない（`errors` に理由）。 */
	ok: boolean;
	dryRun: boolean;
	counts: Record<'plcConnections' | 'collectionGroups' | 'tags', ConfigPackageRegistryCount>;
	errors: ConfigPackageItemError[];
	/** 保存したときだけ。 */
	ids?: ConfigPackageSavedIds;
	/** 成功した dry run だけ。 */
	newlyWritable?: NewlyWritable;
}

/**
 * 保存されたかどうかが分かる失敗。
 *
 * - `changed`: 確認の後に設定が変わった。何も保存していない。
 * - `refused`: 断られた。何も保存していない。
 * - `savedNotApplied`: 保存したが、稼働中の設定に反映できなかった。
 */
export class ConfigPackageRegistryError extends Error {
	constructor(
		readonly reason: 'changed' | 'refused' | 'savedNotApplied',
		message: string
	) {
		super(message);
		this.name = 'ConfigPackageRegistryError';
	}
}

/** 閉じているときに出す誤りの数。 */
export const SHOWN_ERRORS = 5;

/** 「必須です」のように、文だけでは欄が分からないものがあるので添える。ほかの欄は添えない。 */
const FIELD_LABELS: Record<string, string> = {
	name: '名前',
	protocol: '接続の種類',
	'settings.host': 'ホスト',
	'settings.port': 'ポート',
	'settings.unit_id': 'ユニットID',
	'settings.word_order': 'ワード順',
	'settings.cpu_type': 'CPU種別',
	'settings.database': 'データベース名',
	'settings.username': 'ユーザー名',
	periodMs: '周期',
	querySql: 'SQL',
	address: 'アドレス',
	dataType: 'データ型',
	stringLength: '文字列の長さ',
	stringEncoding: '文字コード',
	unit: '単位',
	decimals: '小数桁数',
	expression: '式'
};

export interface ConfigPackageErrorsView {
	title: string;
	/** `name` は「タグ「line1.fast.temp」」。構成全体の誤りは空。 */
	items: { name: string; message: string }[];
	hidden: number;
	expandable: boolean;
}

function itemName(error: ConfigPackageItemError): string {
	const kinds = { plcConnection: '接続', collectionGroup: 'グループ', tag: 'タグ' };
	if (error.kind === 'configuration') return '';
	const names = [error.plcConnectionName, error.collectionGroupName, error.tagName];
	const known = names.filter((name) => name !== null);
	return known.length === 0
		? `名前の無い${kinds[error.kind]}`
		: `${kinds[error.kind]}「${known.join('.')}」`;
}

/** 画面に出す内容。誤りが無ければ `null`。`all` なら全部出す。 */
export function configPackageErrorsView(
	errors: ConfigPackageItemError[],
	all: boolean
): ConfigPackageErrorsView | null {
	if (errors.length === 0) return null;
	const shown = all ? errors : errors.slice(0, SHOWN_ERRORS);
	return {
		title: `取り込めない項目（${errors.length} 件）`,
		items: shown.map((error) => ({
			name: itemName(error),
			message: error.fieldErrors
				.map(({ field, message }) => {
					const label = FIELD_LABELS[field];
					return label === undefined ? message : `${label}: ${message}`;
				})
				.join('、')
		})),
		hidden: errors.length - shown.length,
		expandable: errors.length > SHOWN_ERRORS
	};
}
