import type {
	DbColumn,
	DbKind,
	DbDefinition,
	DbGrant,
	DbOperation,
	DbPage,
	FilterOp,
	DbResource
} from './dbResourcesAdmin';

export const roleNames = {
	output: '公開列',
	argument: '引数',
	recordName: '記録名',
	batchId: 'バッチ識別子',
	triggeredAt: '合図の時刻',
	value: '計測値'
};
export const operationNames = { schema: '定義取得', rows: '行取得', execute: '登録' };
export function purpose(kind: DbKind, mode?: DbDefinition['mode'] | null) {
	if (kind === 'command') return 'バッチ登録';
	if (mode === 'page') return '一覧照会';
	return mode === 'zeroOrOne' ? 'レシピ照会' : '照会 API 非公開';
}
export const recipeTypes = ['int32', 'int16', 'int64', 'string'];

// 既存の引数や公開列を切替時に書き換えず、修正する項目を案内する。
export function recipeError(columns: DbColumn[]): string {
	const args = columns.filter((c) => c.role === 'argument');
	const outputs = columns.filter((c) => c.role === 'output');
	if (args.length + outputs.length !== columns.length)
		return 'レシピ照会には引数と公開列だけを指定してください。';
	if (args.length !== 1) return 'レシピ番号と照合する引数を1列だけ指定してください。';
	if (!recipeTypes.includes(args[0].dataType))
		return '引数の型を int16・int32・int64・string のいずれかに変更してください。';
	if (args[0].nullable) return '引数の「NULL 可」を外してください。';
	if (outputs.length < 1 || outputs.length > 200) return '公開列を1〜200列指定してください。';
	return columnError(columns);
}

function columnError(columns: DbColumn[]): string {
	for (const col of columns) {
		if (!typesFor(col.role).includes(col.dataType)) return '未対応の列の型です。';
		if (col.dataType === 'string') {
			if (col.maxBytes == null || col.maxBytes < 1 || col.maxBytes > 65536)
				return '文字列の最大バイト数を1〜65536で指定してください。';
		} else if (col.maxBytes != null) return '最大バイト数は文字列だけに指定できます。';
		if (col.dataType === 'decimal') {
			if (
				col.precision == null ||
				col.precision < 1 ||
				col.precision > 1000 ||
				col.scale == null ||
				col.scale < 0 ||
				col.scale > col.precision
			)
				return '精度を1〜1000、小数桁を0〜精度の範囲で指定してください。';
		} else if (col.precision != null || col.scale != null)
			return '精度・小数桁は decimal だけに指定できます。';
	}
	return '';
}
export const filterLabels: Record<FilterOp, string> = {
	eq: '等しい',
	lt: '未満',
	lte: '以下',
	gt: '超える',
	gte: '以上',
	isNull: 'NULL',
	isNotNull: 'NULL 以外'
};
export const filterOps = Object.keys(filterLabels) as FilterOp[];
export function newPage(): DbPage {
	return { key: [''], filters: [], sorts: [[{ column: '', direction: 'asc' }]], maxPageSize: 100 };
}

export function pageError(columns: DbColumn[], page: DbPage): string {
	const outputs = columns.filter((c) => c.role === 'output');
	const args = columns.filter((c) => c.role === 'argument');
	if (
		outputs.length + args.length !== columns.length ||
		outputs.length < 1 ||
		outputs.length > 200 ||
		args.length > 256
	)
		return '一覧照会には公開列を1〜200列、引数を256列以内で指定してください。';
	for (const group of [outputs, args]) {
		if (
			new Set(group.map((c) => c.name)).size !== group.length ||
			new Set(group.map((c) => c.column)).size !== group.length
		)
			return '公開列同士、引数同士で外部名や DB 列名が重複しています。';
	}
	const stable = new Set(outputs.filter((c) => !c.nullable && c.name).map((c) => c.name));
	if (!Number.isInteger(page.maxPageSize) || page.maxPageSize < 1 || page.maxPageSize > 500)
		return '1ページの上限は1〜500件の整数で指定してください。';
	if (
		!page.key.length ||
		page.key.some((name) => !stable.has(name)) ||
		new Set(page.key).size !== page.key.length
	)
		return '行キーには NULL 不可の公開列を重複なく指定してください。';
	if (
		new Set(page.filters.map((rule) => rule.column)).size !== page.filters.length ||
		page.filters.some(
			(rule) =>
				!rule.column ||
				!outputs.some((c) => c.name === rule.column) ||
				!rule.ops.length ||
				new Set(rule.ops).size !== rule.ops.length ||
				rule.ops.some((op) => !filterOps.includes(op))
		)
	)
		return '絞り込みの公開列を重複なく選び、許可する条件を1つ以上選択してください。';
	if (
		!page.sorts.length ||
		page.sorts.length > 200 ||
		page.sorts.some(
			(sort) =>
				!sort.length ||
				new Set(sort.map((s) => s.column)).size !== sort.length ||
				sort.some((s) => !stable.has(s.column) || !['asc', 'desc'].includes(s.direction))
		)
	)
		return '並べ方を1〜200組指定し、各組には NULL 不可の公開列を重複なく指定してください。';
	if (
		new Set(page.sorts.map((sort) => JSON.stringify(sort.map((s) => [s.column, s.direction]))))
			.size !== page.sorts.length
	)
		return '同じ並べ方が複数登録されています。';
	return columnError(columns);
}
export function typesFor(role: DbColumn['role']) {
	switch (role) {
		case 'recordName':
			return ['string'];
		case 'batchId':
			return ['string', 'int16', 'int32', 'int64'];
		case 'triggeredAt':
			return ['timestamp'];
		default:
			return [
				'int32',
				'int16',
				'int64',
				'bool',
				'float32',
				'float64',
				'decimal',
				'string',
				'timestamp'
			];
	}
}
export function newColumn(role: DbColumn['role'], name = ''): DbColumn {
	const dataType = typesFor(role)[0];
	return {
		name,
		column: name,
		role,
		dataType,
		nullable: false,
		maxBytes: dataType === 'string' ? 256 : null
	};
}
export function newDefinition(kind: DbKind): DbDefinition {
	return {
		connectionId: 0,
		schema: 'public',
		table: '',
		allowInsecureLoopback: false,
		columns:
			kind === 'dataset'
				? [newColumn('output')]
				: [
						newColumn('recordName', 'record_name'),
						newColumn('batchId', 'batch_id'),
						newColumn('triggeredAt', 'triggered_at'),
						newColumn('value')
					]
	};
}

/**
 * 「無人の送り直し」の選択を定義の値にする。省略と `manual` は同じ意味だが JSON は違うので、
 * 「認めない」は元の書き方を保ち、開いて保存しただけで定義が変わらないようにする。
 */
export function resendValue(
	automatic: boolean,
	original: DbDefinition['resend']
): DbDefinition['resend'] {
	if (automatic) return 'automatic';
	return original === 'manual' ? 'manual' : undefined;
}

// 型変更前の設定を送らない。
export function forSave(d: DbDefinition): DbDefinition {
	return {
		...d,
		page: d.mode === 'page' ? d.page : undefined,
		columns: d.columns.map((c) => ({
			...c,
			maxBytes: c.dataType === 'string' ? c.maxBytes : null,
			precision: c.dataType === 'decimal' ? c.precision : null,
			scale: c.dataType === 'decimal' ? c.scale : null
		}))
	};
}
export function operationsFor(kind: DbKind): DbOperation[] {
	return kind === 'dataset' ? ['schema', 'rows'] : ['schema', 'execute'];
}
export function selection(r: DbResource, op: DbOperation) {
	return [r.id, r.contractVersion, op].join(':');
}
// 選択を有効版に固定する。再読込で版が変わった場合に新しい版を自動で許可しない。
export function grantsFor(rows: DbResource[], selected: string[]): DbGrant[] {
	return rows.flatMap((r) => {
		if (r.activeVersion === null || !r.contractVersion) return [];
		const operations = operationsFor(r.kind).filter((op) => selected.includes(selection(r, op)));
		return operations.length
			? [{ resourceId: r.id, contractVersion: r.contractVersion, operations }]
			: [];
	});
}
