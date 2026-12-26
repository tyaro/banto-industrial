/**
 * #1199: 品質が「不良」の理由のうち、わざと止めているもの（無効・収集の停止）の判定。
 * 画面の表示だけに使う（外部に返す品質の値は変えない。2026-12-27 オーナー決定）。
 * 表示への当てはめ（`bad` で未確認でない等）は `monitorCellDisplay` が行う。
 * タグの表・書き込み欄・見張り（`/tags` と別の窓）が同じ判定を使う。
 */
import type { StatusResponse } from './hubStatus';
import type { TagKind } from './tagRegistryAdmin';

export interface TagStopReason {
	kind: 'disabled' | 'stopped';
	/** 品質のセルの `title`。 */
	title: string;
}

const CONNECTION_DISABLED: TagStopReason = { kind: 'disabled', title: '接続先が無効です' };
const GROUP_DISABLED: TagStopReason = { kind: 'disabled', title: '収集グループが無効です' };
const TAG_DISABLED: TagStopReason = { kind: 'disabled', title: 'タグが無効です' };
const COLLECTION_STOPPED: TagStopReason = { kind: 'stopped', title: '収集を停止しています' };

/**
 * まだ読み続けている（または繋ぎ直している）接続の id。無効にしても運転中に反映されて
 * いない接続を「無効」と出さないために使う。
 */
export function liveConnectionIds(connections: StatusResponse['connections']): number[] {
	return connections
		.filter((c) => c.status === 'connected' || c.status === 'reconnecting')
		.map((c) => c.id);
}

export interface TagStopReasonInput {
	connections: readonly { id: number; enabled: boolean }[];
	groups: readonly { id: number; enabled: boolean; plcConnectionId: number }[];
	/** `GET /api/status` の `collection_state`。未取得・取得に失敗中は `null`。 */
	collectionState: string | null;
	/** {@link liveConnectionIds}。未取得・取得に失敗中は空。 */
	liveConnectionIds: readonly number[];
}

export type TagStopReasonTag = { enabled: boolean; tagKind: TagKind; collectionGroupId: number };

/** 一覧を Map にしてから、タグごとの理由を返す関数を作る（タグは数万件になりうる）。 */
export function createTagStopReasonResolver(
	input: TagStopReasonInput
): (tag: TagStopReasonTag) => TagStopReason | null {
	const connectionById = new Map(input.connections.map((c) => [c.id, c]));
	const groupById = new Map(input.groups.map((g) => [g.id, g]));
	const live = new Set(input.liveConnectionIds);
	return (tag) => {
		const group = groupById.get(tag.collectionGroupId);
		const connection = group && connectionById.get(group.plcConnectionId);
		const connectionDisabled = connection !== undefined && !connection.enabled;
		const unapplied = connectionDisabled && live.has(connection.id);
		if (connectionDisabled && !unapplied) return CONNECTION_DISABLED;
		if (group !== undefined && !group.enabled) return GROUP_DISABLED;
		if (!tag.enabled) return TAG_DISABLED;
		if (unapplied) return null;
		// 内部タグは外から値を書くもので、収集の停止とは関係が無い。
		if (input.collectionState === 'stopped' && tag.tagKind !== 'internal') {
			return COLLECTION_STOPPED;
		}
		return null;
	};
}
