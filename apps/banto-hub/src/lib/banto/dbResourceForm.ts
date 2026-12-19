import type {
	DbColumn,
	DbKind,
	DbDefinition,
	DbGrant,
	DbOperation,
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

// 型変更前の設定を送らない。
export function forSave(d: DbDefinition): DbDefinition {
	return {
		...d,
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
