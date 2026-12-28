import { getAuthProvider } from '@banto/admin-core';
import { CSRF_HEADER } from './setup';
import type { CommandStatus, Resolution } from './dbCommandControl';

export type DbKind = 'dataset' | 'command';
export interface DbColumn {
	name: string;
	column: string;
	role: 'output' | 'argument' | 'value' | 'recordName' | 'batchId' | 'triggeredAt';
	dataType: string;
	nullable: boolean;
	maxBytes?: number | null;
	precision?: number | null;
	scale?: number | null;
}
export type FilterOp = 'eq' | 'lt' | 'lte' | 'gt' | 'gte' | 'isNull' | 'isNotNull';
export interface DbPage {
	key: string[];
	filters: { column: string; ops: FilterOp[] }[];
	sorts: { column: string; direction: 'asc' | 'desc' }[][];
	maxPageSize: number;
}
export interface DbDefinition {
	mode?: 'zeroOrOne' | 'page';
	page?: DbPage;
	connectionId: number;
	schema: string;
	table: string;
	columns: DbColumn[];
	recordName?: string | null;
	uniqueConstraint?: string | null;
	allowInsecureLoopback: boolean;
	/** DB Command の無人の送り直し（#1710）。省略は manual。 */
	resend?: 'manual' | 'automatic';
}
export interface DbResource {
	id: number;
	name: string;
	kind: DbKind;
	generation: number;
	draft: DbDefinition;
	validated: boolean;
	contractVersion: string | null;
	draftVersion: number;
	activeVersion: number | null;
	activeMode?: DbDefinition['mode'] | null;
	activeConnectionId: number | null;
}
export type DbOperation = 'schema' | 'rows' | 'execute';
export interface DbGrant {
	resourceId: number;
	contractVersion: string;
	operations: DbOperation[];
}
interface IssueKey {
	name: string;
	expiresAt: string;
	grants: DbGrant[];
}
export interface DbKey extends IssueKey {
	id: number;
	revoked: boolean;
}

/** Hub が断った操作。`status` で、何も変わっていないかを呼び出し側が区別する。 */
export class DbRequestError extends Error {
	constructor(
		message: string,
		readonly status: number
	) {
		super(message);
	}
}

async function request<T>(
	path: string,
	method = 'GET',
	body?: unknown,
	generation?: number
): Promise<T> {
	const headers: Record<string, string> = { ...CSRF_HEADER };
	const auth = getAuthProvider() as { getToken?: () => string | null };
	const token = auth.getToken?.();
	if (token) headers.Authorization = 'Bearer ' + token;
	if (body !== undefined) headers['Content-Type'] = 'application/json';
	if (generation !== undefined) headers['If-Match'] = '"' + generation + '"';
	const response = await fetch(path, {
		method,
		headers,
		body: JSON.stringify(body),
		cache: 'no-store'
	});
	if (!response.ok) {
		const error = await response.json().catch(() => null);
		throw new DbRequestError(
			error?.message ?? 'DB連携の操作に失敗しました（' + response.status + '）',
			response.status
		);
	}
	return response.status === 204 ? (undefined as T) : await response.json();
}

const resources = '/api/db-resources';
const keys = '/api/db-keys';
export function listDbResources() {
	return request<DbResource[]>(resources);
}
export function listDbKeys() {
	return request<DbKey[]>(keys);
}
export function saveDbResource(
	original: DbResource | null,
	name: string,
	kind: DbKind,
	definition: DbDefinition
) {
	return original
		? request<DbResource>(resources + '/' + original.id, 'PUT', { definition }, original.generation)
		: request<DbResource>(resources, 'POST', { name, kind, definition });
}
export function changeDbResource(row: DbResource, action: 'activate' | 'disable' | 'validate') {
	return request<DbResource>(
		resources + '/' + row.id + '/' + action,
		'POST',
		undefined,
		row.generation
	);
}
export function deleteDbResource(row: DbResource) {
	return request<void>(resources + '/' + row.id, 'DELETE', undefined, row.generation);
}
export function issueDbKey(body: IssueKey) {
	return request<{ key: DbKey; secret: string }>(keys, 'POST', body);
}
export function revokeDbKey(id: number) {
	return request<void>(keys + '/' + id, 'DELETE');
}

const acceptance = '/api/db-command-acceptance';
const investigations = '/api/db-command-investigations';
export function readCommandStatus() {
	return request<CommandStatus>(acceptance);
}
export function setCommandAcceptance(
	input:
		| { enabled: false }
		| {
				enabled: true;
				transactionsEnded: boolean;
				replayPrevented: boolean;
				autoResume: boolean;
		  }
) {
	return request<CommandStatus>(acceptance, 'PUT', input);
}
export function reportInvestigation(input: {
	sourceId: string;
	correlationId: string;
	requestId: number | null;
}) {
	return request<CommandStatus>(investigations, 'POST', input);
}
export function resolveInvestigation(id: number, input: Resolution) {
	return request<CommandStatus>(investigations + '/' + id + '/close', 'POST', input);
}
