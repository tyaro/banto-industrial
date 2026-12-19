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
