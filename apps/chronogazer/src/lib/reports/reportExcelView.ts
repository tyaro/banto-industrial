import type { FinalRow } from '#lib/banto/reportFinals.js';

export function excelStatus(row: Pick<FinalRow, 'revision' | 'xlsxPath' | 'xlsxError'>) {
	if (row.revision === 0) return '対象外';
	if (row.xlsxError) return '出力失敗';
	return row.xlsxPath ? '出力済み' : '出力待ち';
}
