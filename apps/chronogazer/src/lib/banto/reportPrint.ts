import { httpRequest, invokeCommand } from './tagRegistryAdmin';
import { getBantoMode } from './setup';
import type { FinalTarget } from './reportFinals';

export interface PrintJob extends FinalTarget {
	id: number;
	revision: number;
	printer: string;
	state: 'queued' | 'processing' | 'submitted' | 'failed' | 'cancelled';
	updatedAtMs: number;
}

export interface PrintOverview {
	settings: { reportId: number; printer: string }[];
	jobs: PrintJob[];
}

const root = '/api/report-print';
export async function getPrintOverview(): Promise<PrintOverview> {
	if (getBantoMode() === 'tauri') return invokeCommand('reports_print_overview');
	return httpRequest(root, { method: 'GET' });
}

export async function configurePrint(reportId: number, printer: string | null): Promise<void> {
	if (getBantoMode() === 'tauri')
		return invokeCommand('reports_print_configure', { reportId, printer });
	return httpRequest(`${root}/${reportId}`, { method: 'PUT', body: { printer } });
}
