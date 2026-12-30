/**
 * 収集グループの書込みの許可の口（`/api/collection-groups/{id}/write-permission`、
 * docs/hub/hub-access-simplification-design.md §5.7）のクライアント。
 */
import type { PublicationRoute } from './groupPublication';
import { httpRequest } from './tagRegistryAdmin';

export interface GroupWritePermissionTag {
	id: number;
	name: string;
}

/** Mirrors `banto_hub_core` の `GroupWritePermission`。 */
export interface GroupWritePermission {
	groupId: number;
	/** DB の今の許可。 */
	writable: boolean;
	applied: boolean;
	tagCount: number;
	/** 切り替えると可否が変わるタグ。 */
	switchedTags: GroupWritePermissionTag[];
	/** 「以前の設定で読み取り専用」の印があるタグ（書ける種類のものだけ）。 */
	readOnlyTags: GroupWritePermissionTag[];
	/** 生存信号のタグの名前。 */
	heartbeatTags: string[];
	writeRoutes: PublicationRoute[];
	/** PUT の `x-banto-expected-write-permission` に渡す値。 */
	confirmation: string;
}

export async function getGroupWritePermission(groupId: number): Promise<GroupWritePermission> {
	return httpRequest<GroupWritePermission>(`/api/collection-groups/${groupId}/write-permission`, {
		method: 'GET'
	});
}
