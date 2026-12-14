export const routeLabels = {
	rest: 'REST・WebSocket',
	grpc: 'gRPC',
	mcp: 'MCP',
	opcua: 'OPC UA',
	mqtt: 'MQTT'
} as const;
export type PublicationRoute = keyof typeof routeLabels;
export const publicationRoutes = Object.keys(routeLabels) as PublicationRoute[];
export type PublicationSettings = Record<PublicationRoute, boolean>;

interface RecentKeys {
	count: number;
	lowerBound: boolean;
}
export interface GroupPublication {
	groupId: number;
	configured: PublicationSettings;
	filtersApplied: PublicationSettings;
	writeFiltersApplied: PublicationRoute[];
	tagCount: number;
	writableTagCount: number;
	mqttRetainedDeletionCount: number;
	mqttRetainedUnavailableCount: number;
	activity: {
		websocketSubscriptions: number;
		grpcSubscriptions: number;
		restRecentKeys: RecentKeys;
		mcpRecentKeys: RecentKeys;
		windowSeconds: number;
		grpcRunning: boolean;
		mqttRunning: boolean;
		mqttConnected: boolean;
		opcuaState: 'stopped' | 'starting' | 'running' | 'failed' | null;
	};
}
export interface RetainedDeletion {
	id: number;
	host: string;
	port: number;
	topic: string;
	groupId: number;
	pendingSince: string;
	currentDestination: boolean;
}

export function publicationExpectation({
	configured,
	tagCount,
	writableTagCount
}: GroupPublication) {
	return JSON.stringify({ configured, tagCount, writableTagCount });
}

export function routeState(route: PublicationRoute, { activity: a }: GroupPublication): string {
	switch (route) {
		case 'grpc':
			return a.grpcRunning ? '稼働中' : '停止中';
		case 'opcua':
			return a.opcuaState
				? { stopped: '停止中', starting: '起動中', running: '稼働中', failed: '起動失敗' }[
						a.opcuaState
					]
				: '状態不明';
		case 'mqtt':
			return !a.mqttRunning
				? '停止中'
				: a.mqttConnected
					? 'ブローカーに接続済み'
					: 'ブローカーに未接続';
		default:
			return '';
	}
}

const effects: Record<PublicationRoute, string> = {
	rest: 'REST での一覧表示・読取り・書込みと WebSocket での値の配信が止まります。',
	grpc: 'gRPC での一覧表示・読取り・値の配信・書込みが止まります。',
	mcp: 'MCP での外部向けの一覧表示・読取り・書込みが止まります。管理用の設定ツールには影響しません。',
	opcua: 'タグのノードが消え、読取りと監視ができなくなります。フォルダーは残る場合があります。',
	mqtt: '新しい値の発行が止まります。保持値はブローカーが削除を受け付けるまで残る場合があります。接続先が変わった場合は、以前のブローカーで削除を確認してください。'
};

export function stopMessage(
	route: PublicationRoute,
	groupName: string,
	info: GroupPublication
): string {
	const a = info.activity;
	const recent = (keys: RecentKeys) =>
		'直近 ' +
		a.windowSeconds / 60 +
		' 分間に利用した API キーは ' +
		keys.count +
		' 件' +
		(keys.lowerBound ? '以上' : '') +
		'です。';
	const usage: Record<PublicationRoute, string> = {
		rest:
			'WebSocket の購読数は ' +
			a.websocketSubscriptions +
			' 件です。REST で' +
			recent(a.restRecentKeys),
		grpc: '値の購読数は ' + a.grpcSubscriptions + ' 件です。',
		mcp: recent(a.mcpRecentKeys),
		opcua: 'セッション数は取得できません。',
		mqtt: routeState('mqtt', info) + 'です。'
	};
	return [
		'「' +
			groupName +
			'」のタグ ' +
			info.tagCount +
			' 件（書込み可 ' +
			info.writableTagCount +
			' 件）が対象です。',
		effects[route],
		'経路全体の利用状況（他のグループを含む）\n' + usage[route]
	].join('\n\n');
}
