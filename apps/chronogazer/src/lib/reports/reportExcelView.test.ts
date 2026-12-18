import { expect, it } from 'vitest';
import { excelStatus } from './reportExcelView';

it('未完成は Excel 出力待ちに数えず、完成版の出力結果を区別する', () => {
	const row = { revision: 1, xlsxPath: null, xlsxError: null };
	expect(excelStatus({ ...row, revision: 0 })).toBe('対象外');
	expect(excelStatus(row)).toBe('出力待ち');
	expect(excelStatus({ ...row, xlsxError: '同名ファイルがあります' })).toBe('出力失敗');
	expect(excelStatus({ ...row, xlsxPath: 'reports/yearly/2026/温度_id42_FY2026.xlsx' })).toBe(
		'出力済み'
	);
});
