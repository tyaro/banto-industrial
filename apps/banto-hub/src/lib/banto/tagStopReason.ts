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
	/**
	 * `connections`・`groups`・タグの一覧が最新か。設定が変わったのに読み直せていない
	 * （保留・読み直し中・失敗）間は `false` で、`enabled=false` を「無効」の根拠にしない。
	 */
	registryFresh: boolean;
	connections: readonly { id: number; enabled: boolean }[];
	groups: readonly { id: number; enabled: boolean; plcConnectionId: number }[];
	/** `GET /api/status` の `collection_state`。未取得・取得に失敗中は `null`。 */
	collectionState: string | null;
	/**
	 * {@link liveConnectionIds}。状態が不明（未取得・取得に失敗中）なら `null`。不明の間は
	 * 無効な接続も読み続けているかもしれないので「無効」と出さない（通信異常を隠さない）。
	 */
	liveConnectionIds: readonly number[] | null;
}

export type TagStopReasonTag = { enabled: boolean; tagKind: TagKind; collectionGroupId: number };

/** 一覧を Map にしてから、タグごとの理由を返す関数を作る（タグは数万件になりうる）。 */
export function createTagStopReasonResolver(
	input: TagStopReasonInput
): (tag: TagStopReasonTag) => TagStopReason | null {
	const connectionById = new Map(input.connections.map((c) => [c.id, c]));
	const groupById = new Map(input.groups.map((g) => [g.id, g]));
	const live = input.liveConnectionIds === null ? null : new Set(input.liveConnectionIds);
	return (tag) => {
		const group = groupById.get(tag.collectionGroupId);
		const connection = group && connectionById.get(group.plcConnectionId);
		const connectionDisabled = connection !== undefined && !connection.enabled;
		// 無効にしたが、まだ読んでいる（または読んでいるか分からない）接続。
		const unapplied = connectionDisabled && (live === null || live.has(connection.id));
		if (input.registryFresh) {
			if (connectionDisabled && !unapplied) return CONNECTION_DISABLED;
			if (group !== undefined && !group.enabled) return GROUP_DISABLED;
			if (!tag.enabled) return TAG_DISABLED;
		}
		if (unapplied) return null;
		// 内部タグは外から値を書くもので、収集の停止とは関係が無い。
		if (input.collectionState === 'stopped' && tag.tagKind !== 'internal') {
			return COLLECTION_STOPPED;
		}
		return null;
	};
}
