/**
 * Client for the 収集ランタイムの口（#383 段階2b / R1-C。口は C-1〜C-3a =
 * #406/#407/#408 で入っており、**この層は新しい API を足さない**）。
 *
 * `auditLogAdmin.ts` / `tagRegistryAdmin.ts` と同じ Tauri/REST
 * 分岐: Tauri webview は `invoke()`（`collect_*` コマンド、
 * `apps/chronogazer/src-tauri/src/lib.rs`）、組み込みサーバー配下の LAN
 * ブラウザは `fetch()`（`/api/collect*`、`apps/chronogazer/core/src/rest.rs`）。
 * どちらも同じ `chronogazer_core::collect::CollectorService` を通るので、
 * 床も形も経路で割れない。
 *
 * **床（両経路で同じ）**:
 * - 読み取り（`collect_status` / `collect_connections` / `collect_events_list`）
 *   = **viewer 以上**（`chronogazer_core::collect::COLLECT_READ_ROLE`）。
 * - 操作（`collect_start` / `collect_stop` / `collect_restart`）= **editor
 *   以上**（`COLLECT_OPERATION_ROLE`）。画面は editor 未満に操作を**出さない**
 *   （`routes/(app)/tags/+page.svelte` と同じ「見せない」方針）。
 *
 * **理由（`reason`）は状態に載っていない**: `collect_status` が返すのは公開用の
 * [`CollectorStateView`] で、`startFailed` に理由が無い（#407 レビュー P2-2 -
 * 状態の読み取りは viewer にも開いているため、接続先やパスを含みうる文言を
 * 載せない）。**理由が利用者に届く唯一の経路は「操作したとき」**で、
 * - 開始に失敗したら `collect_start` が `Err`（文言に理由が入る）、
 * - 失敗した状態のまま停止すると [`CollectOutcome::status`] が
 *   `startFailed` + `reason`（こちらは内部型の [`CollectorState`]。受け取れる
 *   のは editor 以上 = 操作した本人だけ）。
 * この 2 つを画面へ運ぶのが [`collectOperationDisplay`] で、`reason` を
 * **操作の結果としてだけ**出す。
 *
 * ポーリング・上限まわりの純関数（[`runWithLimit`] ほか）は `pollLimits.ts` のもの。
 * 収集の画面が要る分だけ再エクスポートして、画面側の import 元を 1 つに保つ。
 */
import { invoke } from '@tauri-apps/api/core';
import {
	createSnapshotListResource,
	getAuthProvider,
	isProviderError,
	ProviderError,
	type ErrorBody,
	type ListResult,
	type SnapshotListFailure,
	type SnapshotListFetcher,
	type SnapshotListMessages,
	type SnapshotListResource
} from '@banto/admin-core';
import { CSRF_HEADER, getBantoMode } from './setup';
import {
	isPollGenerationCurrent,
	isPollResultFresh,
	nextPollFailureCount,
	runWithLimit,
	type RunWithLimitOutcome
} from './pollLimits';

export {
	isPollGenerationCurrent,
	isPollResultFresh,
	nextPollFailureCount,
	runWithLimit,
	type RunWithLimitOutcome
};

// --- ワイヤ型（Rust 側の綴りをそのまま写す） --------------------------------

/**
 * `chronogazer_core::collect::CollectorStateView` の判別共用体（serde の
 * `{"state": ...}` 形）。
 *
 * **5 状態をそのまま見せる**のが画面の役目で、`stopped`（止めた）/
 * `noTargets`（収集対象が無い）/ `startFailed`（起動を試みて失敗した）を
 * 1 つに潰さない - どれも「動いていない」だが、次の一手が違う。
 *
 * **`startFailed` に理由は無い**（このモジュールの doc 参照）。
 *
 * **#414 段階2: `running` と `noTargets` は `exclusions`（開始時に外した設定の
 * 一覧）を持つ**。一覧は状態の中にあるので、停止・再起動で状態が変われば
 * 一緒に入れ替わる（前回の一覧は残らない）。
 */
export type CollectorStateView =
	| { state: 'stopped' }
	| { state: 'starting' }
	| {
			state: 'running';
			groups: number;
			tags: number;
			tagKeys: string[];
			exclusions: ExclusionView[];
	  }
	| { state: 'noTargets'; exclusions: ExclusionView[] }
	| { state: 'startFailed' };

/** `chronogazer_core::collect::ExclusionUnitView`。 */
export type ExclusionUnit = 'connection' | 'group' | 'tag';

/**
 * `chronogazer_core::collect::ExclusionView`（#414 段階2）: 開始時に外した
 * 設定 1 件。**判定は Rust（`banto_collect::build_config_lenient_from`）
 * だけ**で、画面は表示するだけ（ここに判定を書き写さない）。
 *
 * - `reason`: 機械可読な分類（`invalidAddress` / `unknownDataType` /
 *   `bitAddressOnNonBitType` / `unsupportedProtocol` / `driverUnavailable` /
 *   `invalidSettings` / `settingsVersionTooNew`（R2b-3a-3 から接続の設定は
 *   ドライバが判定する。`invalidPort` / `invalidUnitId` は無くなった）/
 *   `invalidPeriod` / `connectionExcluded` /
 *   `groupExcluded`）。
 * - `message`: 人間向けの文言。タグは保存時の拒否理由（#418）と同じ書き出しで、
 *   理由の部分はドライバの文言（R2b-3a-3 から計画はドライバでアドレスを読む）。
 *
 * 接続先ホスト・資格情報・ファイルパスは載っていない（Rust 側の doc と
 * テストが固定）。
 */
export interface ExclusionView {
	unit: ExclusionUnit;
	id: number;
	key: string;
	name: string;
	reason: string;
	message: string;
}

/**
 * `chronogazer_core::collect::CollectorState`（**内部型**）。
 *
 * [`CollectorStateView`] と同じ 5 状態・同じ綴りで、違いは **`startFailed` に
 * `reason` が付く**ことだけ。これを受け取れるのは [`CollectOutcome`]
 * （= editor 以上の操作の戻り値）経由だけで、状態の読み取り
 * （[`getCollectStatus`]）には載らない。
 */
export type CollectorState =
	| { state: 'stopped' }
	| { state: 'starting' }
	| {
			state: 'running';
			groups: number;
			tags: number;
			tagKeys: string[];
			exclusions: ExclusionView[];
	  }
	| { state: 'noTargets'; exclusions: ExclusionView[] }
	| { state: 'startFailed'; reason: string };

/**
 * `chronogazer_core::collect::CollectOutcome`。
 *
 * **`pending` は「失敗」ではない**: `true` は「上限まで待ったが、まだ終わって
 * いない」で、依頼は**確かにキューに入っている**（後から必ず実行される）。
 * 混雑で入れられなかったときは `pending` ではなく**エラー**が返る - その文言
 * には「この操作は実行されていません」が入る（`collect.rs` の
 * `ENQUEUE_BUSY_MESSAGE`）。画面はこの 2 つを混ぜない
 * （[`collectOperationDisplay`]）。
 */
export interface CollectOutcome {
	status: CollectorState;
	pending: boolean;
}

/**
 * `chronogazer_core::collect::Readout<T>`。読み出し 1 回の結末。
 *
 * 「**走っていない**」「**読めなかった**」「**読めて 0 件**」を別の値にする
 * ためだけの型（docs/implementation-checklist.md §5「エラーを空に潰さない」）。
 * **画面はこの 3 つを別々に見せる** - `unavailable` を「0 件」や「接続なし」に
 * 潰さない。
 */
export type Readout<T> =
	{ state: 'notRunning' } | { state: 'unavailable' } | { state: 'ready'; data: T };

/** [`Readout`] の 3 つのタグ（純関数の入力にするために名前を付けたもの）。 */
export type ReadoutState = Readout<unknown>['state'];

/**
 * `chronogazer_core::collect::QualityView`（現在値の品質）。
 *
 * - `good` / `bad`（読みに行って失敗した = 待てば直りうる）/ `stale`（古い）。
 * - **`invalid`**（#414 段階2）: 開始時に**設定が不正で外した**タグ。値も
 *   時刻も無い。設定を直して「収集を再起動」するまで読まない - **`bad` と
 *   混ぜない**。
 */
export type QualityView = 'good' | 'bad' | 'stale' | 'invalid';

/**
 * `chronogazer_core::collect::CurrentSampleView`（現在値 1 件）。
 *
 * `value` は読めなかった・外したときは `null`（**0 ではない**）。
 * `ptimeMs` は**読みに行った時刻**で、`bad` でも失敗した読み取りの時刻が入る
 * （切断中は毎周期進む）。`invalid` のときだけ `null`（一度も読んでいない）。
 *
 * `lastGoodMs`（#531 レビュー）は**最後に使える値を受け取った時刻**: 品質 good・
 * 有限値のサンプルでだけ進み、`bad` の間は止まる。`null` = 収集を開始してから
 * 一度も受け取っていない（`invalid` も `null`）。「最後に受け取った値」の表示は
 * これだけを使う（`ptimeMs` を使うと、切断中も時刻が進み、一度も読めていない
 * タグも何か受け取ったように見える）。
 */
export interface CurrentSampleView {
	value: number | null;
	ptimeMs: number | null;
	quality: QualityView;
	lastGoodMs: number | null;
}

/** `chronogazer_core::collect::ConnectionStatusView`。 */
export type ConnectionStatusView =
	{ status: 'connected' } | { status: 'reconnecting'; attempt: number } | { status: 'stopped' };

/**
 * `chronogazer_core::collect::ConnectionView`（#413）: 接続の状態に
 * `simulation` を添えた形（JSON は平たく並ぶ）。
 *
 * **`simulation` は走っている収集が起動時に使った値**で、レジストリ
 * （`/tags` の接続一覧）の今の値ではない - 切替は「収集を再起動」まで
 * 反映されないので、両者は一時的に食い違いうる。`true` の接続の値は現在値・
 * イベントには出るが、**データファイルには記録されない**。
 */
export type ConnectionView = ConnectionStatusView & { simulation: boolean };

/**
 * `chronogazer_core::collect::CollectEventRow`。
 *
 * **`detail` 列は無い**（C-3a が型でも SQL でも落とした。自由文で、切断理由や
 * 書き込み先のファイルパスを含みうるため）。画面は**無い列を作らない** -
 * 切断理由が要ると判断したら、発生源で「見せてよい理由」を分類するのが筋。
 */
export interface CollectEventRow {
	id: number;
	/** UTC epoch ミリ秒（`collect_events.ts`）。 */
	tsMs: number;
	kind: string;
	/** `conn:<id>`。収集エンジン全体のイベントでは `null`。 */
	connectionKey: string | null;
	connectionName?: string;
	/** `tag:<id>`。`threshold_*` だけ非 `null`。 */
	tagKey: string | null;
	tagName?: string;
	/** `H`/`HH`/`L`/`LL`（`threshold_*` だけ）。 */
	level: string | null;
	value: number | null;
	/**
	 * #532: 判定に使ったしきい値（その段の値。`threshold_*` だけ。`threshold_cleared`
	 * では離れた段の値）。しきい値は後から変えられるので、記録の時点の値を残す。
	 * #532 より前に記録された行は `null`。
	 */
	limitValue: number | null;
}

/**
 * `chronogazer_core::collect::CollectEventList`。イベント一覧 1 ページ分の
 * 応答。
 *
 * `rows`/`totalCount` は監査ログ一覧（`ListResult`）と同じ綴りで、そこに
 * **この応答が使ったスナップショット境界** `asOfId` が 1 つ足してある
 * （#409 レビュー P2-2）。件数も行も `id <= asOfId` で絞られている。
 * **表が空のときは `0`**（`collect_events.id` は 1 から振られるので、
 * 「どの行も含まない境界」）。
 */
export interface CollectEventList extends ListResult<CollectEventRow> {
	asOfId: number;
	countCapped?: boolean;
	gapInPeriod?: boolean;
	alarmGaps?: AlarmGap[];
	alarmGapsMore?: boolean;
}

export interface AlarmGap {
	producer: string;
	reason: string;
	firstDay: string;
	lastDay: string;
	seq?: [number, number] | null;
	count?: number | null;
	eventId?: string | null;
}

export function alarmGapLabel(gap: AlarmGap): string {
	const reason =
		gap.reason === 'retention_expired'
			? '警報履歴の保存期限切れ'
			: gap.reason === 'history_recreated'
				? '警報履歴の再作成'
				: gap.reason === 'rejected'
					? '取り込み拒否'
					: '理由不明';
	const days = gap.firstDay === gap.lastDay ? gap.firstDay : gap.firstDay + '〜' + gap.lastDay;
	const parts = [gap.producer, days, reason];
	if (gap.seq) parts.push('通番 ' + gap.seq.join('〜'));
	if (gap.count != null) parts.push(gap.count + ' 件');
	if (gap.eventId) parts.push('イベント ID ' + gap.eventId);
	return parts.join(' ・ ');
}

/**
 * `chronogazer_core::collect::HistoryPoint`（R1-D の D-3a）: 間引いた 1 区間の
 * 最小・最大。**欠測と非有限の値は `min`/`max` とも `null`**（0 ではない。
 * 線を切る）。`tMs` は区間の始まり、拡大しきって 1 区間 1 サンプル程度のときは
 * サンプルそのものの時刻（`banto-tsquery` の素通し）。
 */
export interface HistoryPoint {
	tMs: number;
	min: number | null;
	max: number | null;
}

/**
 * `chronogazer_core::collect::HistorySeries`: タグ 1 本の系列。
 *
 * - `simulation` は**レジストリの今の値**（走っている収集の値ではない）。
 *   シミュレーション接続の値は記録されないので、その区間は `null` になる。
 * - `binMs` は実際に使われた区間の幅で、**系列ごとに違いうる**（収集周期の
 *   違うグループのタグを混ぜたとき）。点の時刻も系列ごとに揃うとは限らない。
 */
export interface HistorySeries {
	tagId: number;
	simulation: boolean;
	binMs: number;
	points: HistoryPoint[];
	/**
	 * このタグのグループの 2 段目（Parquet）の元が読めない（#1306 読み出し ③c-2a）。
	 * `true` のときは `points`・`gaps`・`unitSpans` が空で `binMs` は 0。ほかのグループの
	 * 系列はふつうに返る（理由はサーバーのログだけ）。
	 */
	unreadable: boolean;
	/** 隠さない欠測（2 段目の印はあるのに読めない元の範囲。両端を含む、昇順で重ならない）。 */
	gaps: HistoryGap[];
	/**
	 * 値のある点を出した元の保存時の単位の区間（点の時刻 `tMs` で両端を含む、昇順）。
	 * 1 つの区間に単位が混ざった点も値は保存したまま返り、両方の単位の区間に入る。
	 */
	unitSpans: HistoryUnitSpan[];
}

/** `chronogazer_core::collect::HistoryGap`: 系列の隠さない欠測（両端を含む）。 */
export interface HistoryGap {
	fromMs: number;
	toMs: number;
}

/**
 * `chronogazer_core::collect::HistoryUnitSpan`: 系列の単位の区間（点の時刻で両端を含む）。
 * `unit` は保存時の単位（単位なしは `null`）。
 */
export interface HistoryUnitSpan {
	fromMs: number;
	toMs: number;
	unit: string | null;
}

/**
 * `chronogazer_core::collect::CollectHistory`: 履歴の読み出し結果。
 * `series` は要求順（重複は除く）で、レジストリに居ないタグは
 * `unknownTagIds` に出る（1 本の誤りで全体を落とさない）。
 */
export interface CollectHistory {
	fromMs: number;
	toMs: number;
	series: HistorySeries[];
	unknownTagIds: number[];
}

/** 履歴 1 回で読めるタグの本数の上限（`HISTORY_MAX_TAGS`。旧 8 → 16、PR 5a）。 */
export const HISTORY_MAX_TAGS = 16;
/** 期間 CSV に出せるタグの本数の上限（`EXPORT_MAX_TAGS`。8 のまま）。 */
export const EXPORT_MAX_TAGS = 8;
/** 履歴 1 回で読める期間の幅の上限（ミリ秒、31 日、`HISTORY_MAX_WINDOW_MS`）。 */
export const HISTORY_MAX_WINDOW_MS = 31 * 24 * 3_600_000;
/**
 * 系列 1 本あたりの `bins` の上限（`HISTORY_MAX_BINS`。返る点の数も系列ごとに
 * これ以下）。描画の 1 ピクセルに 1 区間あれば山を落とさないので、描画幅に
 * 合わせた値（`banto-tsquery` の内部の上限 20 万とは別）。
 */
export const HISTORY_MAX_BINS = 2000;
/**
 * 1 回の応答全体の予算: **タグの本数（重複を除く）× `bins`** の上限
 * （`HISTORY_MAX_POINTS`）。16 ペンなら 1 本 2000 区間まで。超えると
 * `validation`（`bins` の誤り）。
 */
export const HISTORY_MAX_POINTS = 32000;

/** [`getCollectHistory`] の引数。期間は両端を含み、`fromMs < toMs`。 */
export interface CollectHistoryParams {
	tagIds: readonly number[];
	fromMs: number;
	toMs: number;
	/** 区間の数の目安（≒ 描画幅のピクセル数）。 */
	bins: number;
}

/**
 * `GET /api/collect/history` のクエリ文字列。`tagIds` はカンマ区切り
 * （`?tagIds=1,2`）。上限の検証はサーバーが行う（ここで丸めない - 丸めると
 * 頼んだのと違う期間を黙って表示することになる）。
 */
export function collectHistoryQuery(params: CollectHistoryParams): string {
	return new URLSearchParams({
		tagIds: params.tagIds.join(','),
		fromMs: String(params.fromMs),
		toMs: String(params.toMs),
		bins: String(params.bins)
	}).toString();
}

/** `GET /api/collect/export` の出力の種類（`chronogazer_core::collect::export`）。 */
export type ExportMode = 'raw' | 'interval';
/** 間隔で揃えるときの統計。 */
export type ExportStat = 'avg' | 'min' | 'max';

/**
 * 期間 CSV の列（`chronogazer_core::collect::ExportTag`）。`unit` はタグの
 * 今の単位（空・未設定は `null`）、`unitSpans` は値を出した元の保存時の単位の区間。
 */
export interface ReportColumnTag {
	tagId: number;
	simulation: boolean;
	unit: string | null;
	unitSpans: HistoryUnitSpan[];
}

/** 期間 CSV の読み出しの結果（横持ち: 1 行 = 1 時刻、`values` は `tags` と同じ並び）。 */
export interface CollectExport {
	fromMs: number;
	toMs: number;
	mode: ExportMode;
	intervalMs: number | null;
	stat: ExportStat | null;
	/**
	 * 列。`unit` はタグの**今の単位**（見出しに付ける。空・未設定は `null`）。`unitSpans` は
	 * その列に値を出した元の保存時の単位の区間（`raw` は値の時刻、`interval` は区間の頭の時刻で
	 * 両端を含む。値の無い列は空）。期間の途中で単位を変えても断らず、値は保存したまま
	 * （#1306、2026-12-07 オーナー決定）。今の単位と違う区間は画面が注記する。
	 */
	tags: ReportColumnTag[];
	unknownTagIds: number[];
	rows: { tMs: number; values: (number | null)[] }[];
}

/** [`getCollectExport`] の引数。`intervalMs`・`stat` は `mode: 'interval'` のときだけ。 */
export interface CollectExportParams {
	tagIds: readonly number[];
	fromMs: number;
	toMs: number;
	mode: ExportMode;
	intervalMs?: number;
	stat?: ExportStat;
}

/** `GET /api/collect/export` のクエリ文字列（上限の検証はサーバー）。 */
export function collectExportQuery(params: CollectExportParams): string {
	const query = new URLSearchParams({
		tagIds: params.tagIds.join(','),
		fromMs: String(params.fromMs),
		toMs: String(params.toMs),
		mode: params.mode
	});
	if (params.mode === 'interval') {
		if (params.intervalMs !== undefined) query.set('intervalMs', String(params.intervalMs));
		if (params.stat !== undefined) query.set('stat', params.stat);
	}
	return query.toString();
}

const ERROR_KINDS = new Set([
	'not_found',
	'validation',
	'unauthorized',
	'forbidden',
	'conflict',
	'storage',
	'other'
]);

/** Same type guard as auditLogAdmin.ts. */
function isErrorBody(value: unknown): value is ErrorBody {
	if (typeof value !== 'object' || value === null) return false;
	const kind = (value as { kind?: unknown }).kind;
	return typeof kind === 'string' && ERROR_KINDS.has(kind);
}

function toProviderError(err: unknown): ProviderError {
	if (isProviderError(err)) return err;
	if (isErrorBody(err)) return new ProviderError(err);
	const message = err instanceof Error ? err.message : String(err);
	return new ProviderError({ kind: 'other', message });
}

async function invokeCommand<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
	try {
		return (await invoke(cmd, args)) as T;
	} catch (err) {
		throw toProviderError(err);
	}
}

const NETWORK_ERROR_MESSAGE = 'サーバーに接続できません';

/** Same token lookup as auditLogAdmin.ts. */
function currentToken(): string | null {
	const auth = getAuthProvider() as { getToken?: () => string | null };
	return auth.getToken ? auth.getToken() : null;
}

function authHeaders(): Record<string, string> {
	const headers: Record<string, string> = { ...CSRF_HEADER };
	const token = currentToken();
	if (token) headers.Authorization = `Bearer ${token}`;
	return headers;
}

async function errorFromResponse(response: Response): Promise<ProviderError> {
	let body: unknown;
	try {
		body = await response.json();
	} catch {
		return new ProviderError({
			kind: 'other',
			message: `${response.status} ${response.statusText}`
		});
	}
	if (isErrorBody(body)) return new ProviderError(body);
	return new ProviderError({ kind: 'other', message: `${response.status} ${response.statusText}` });
}

/**
 * `signal` の効き方は非対称: REST は実際にソケットを
 * 畳み、Tauri の `invoke` には中断の口が無いので呼び出し側の「打ち切り済み」
 * フラグ（[`runWithLimit`]）でしか守れない。
 */
async function httpJson<T>(path: string, method: string, signal?: AbortSignal): Promise<T> {
	let response: Response;
	try {
		response = await fetch(path, { method, headers: authHeaders(), signal });
	} catch {
		throw new ProviderError({ kind: 'other', message: NETWORK_ERROR_MESSAGE });
	}
	if (!response.ok) throw await errorFromResponse(response);
	return (await response.json()) as T;
}

// --- 読み取り（viewer 以上） ------------------------------------------------

export interface StateIntervalQuery {
	tagId: number;
	fromMs: number;
	toMs: number;
	runningValues: number[];
}

export interface StateIntervals {
	simulation: boolean;
	fromMs: number;
	toMs: number;
	intervals: { fromMs: number; toMs: number; value: number | null; durationMs: number }[];
	totals: { value: number; durationMs: number }[];
	runningMs: number;
	stoppedMs: number;
	unknownMs: number;
}

/** 記録値を半開区間で読む。トレンド描画用の間引いた値は使わない。 */
export async function getStateIntervals(
	query: StateIntervalQuery,
	signal?: AbortSignal
): Promise<Readout<StateIntervals>> {
	if (getBantoMode() === 'tauri')
		return invokeCommand<Readout<StateIntervals>>('collect_state_intervals', { ...query });
	const qs = new URLSearchParams({
		tagId: String(query.tagId),
		fromMs: String(query.fromMs),
		toMs: String(query.toMs),
		runningValues: query.runningValues.join(',')
	});
	return httpJson<Readout<StateIntervals>>(`/api/collect/state-intervals?${qs}`, 'GET', signal);
}

/**
 * 収集の状態（`viewer` 以上）。**ネットワークもディスクも DB もキューも
 * 通らない**ので、画面はこれをポーリングしてよい。
 */
export async function getCollectStatus(signal?: AbortSignal): Promise<CollectorStateView> {
	if (getBantoMode() === 'tauri') return invokeCommand<CollectorStateView>('collect_status');
	return httpJson<CollectorStateView>('/api/collect', 'GET', signal);
}

/**
 * `chronogazer_core::collect::ValuesResponse`: 現在値の [`Readout`] に、応答を作った
 * 時点の**サーバーの時刻** `serverNowMs`（UTC epoch ミリ秒、サンプルの `ptimeMs` と
 * 同じ時計。R1-D の D-3b）を足した形。トレンドの表示の時計に使う。
 */
export type ValuesResponse = Readout<Record<string, CurrentSampleView>> & {
	serverNowMs: number;
};

/**
 * 現在値（`viewer` 以上）。キーは `tag:<id>`。`notRunning` と `ready` のみ
 * （葉から読むので `unavailable` は返らない）。#414 段階2 で外したタグは
 * `quality: 'invalid'`・`value: null` で載る。応答には `serverNowMs` が添わる。
 */
export async function getCollectValues(signal?: AbortSignal): Promise<ValuesResponse> {
	if (getBantoMode() === 'tauri') return invokeCommand<ValuesResponse>('collect_values');
	return httpJson<ValuesResponse>('/api/collect/values', 'GET', signal);
}

/**
 * 接続ごとの状態（`viewer` 以上）。**3 つの結末すべてを返しうる唯一の口**
 * （走っていない / 読めなかった / 読めて 0 件）。
 */
export async function getCollectConnections(
	signal?: AbortSignal
): Promise<Readout<Record<string, ConnectionView>>> {
	if (getBantoMode() === 'tauri')
		return invokeCommand<Readout<Record<string, ConnectionView>>>('collect_connections');
	return httpJson<Readout<Record<string, ConnectionView>>>(
		'/api/collect/connections',
		'GET',
		signal
	);
}

/**
 * 読み始めの遅れの内訳。`plcMs`・`wakeMs`・`otherMs` の合計が遅れ。見張り（何もしない処理）の
 * 遅れは合計に入らず、同じ時間帯に PC・収集の処理が動けていたかの目印。
 */
export interface LateBreakdown {
	/** 同じ接続の前の読取りの応答を待っていた時間。 */
	plcMs: number;
	/** 予定より遅く起きた時間。 */
	wakeMs: number;
	otherMs: number;
	/** `null` は測れなかった。 */
	pcStallMs: number | null;
	runtimeStallMs: number;
}

/** 値の保存の状態（収集全体で 1 つ。収集を始めてからのもの）。 */
export interface CollectSaveStatus {
	/** 保存待ちの列にある行。 */
	queuedRows: number;
	/** まだ確定していない行（列と書き手の中）。ふだんも 0 とは限らない。 */
	unsavedRows: number;
	/** 捨てた行の累計（記録に残らない）。 */
	droppedRows: number;
	/** 書き手が断った行の累計（記録に残らない）。 */
	rejectedRows: number;
	/** これを超えたら保存の遅れ。 */
	lateThresholdMs: number;
	/** 今、保存が終わるのを待っている最も古い行の待ち時間。 */
	currentWaitMs: number | null;
	lastSaveMs: number | null;
	maxSaveMs: number;
	/** 保存の遅れが始まった回数。 */
	lateCount: number;
}

/**
 * グループ 1 件の収集の遅れ。値はその接続の収集を始めてからのもの
 * （接続の構成を変えると 0 から）。
 */
export interface CollectTiming {
	/** 動いている構成でグループを読んでいる接続（`conn:<id>`）。 */
	connectionKey: string;
	periodMs: number;
	/** 「遅れた」と数える境界（周期の半分と 500 ms の短い方）。 */
	lateThresholdMs: number;
	/** 処理した回数（切断中なども含む）。 */
	recorded: number;
	/** 予定の時刻から読み始めるまでの遅れ。 */
	lastLateMs: number;
	maxLateMs: number;
	/** 境界を超えた回数。 */
	overCount: number;
	/** 遅れで記録できなかった（欠測にした）回数。 */
	skipped: number;
	/** 最大の遅れの内訳。遅れたことが無ければ `null`。 */
	maxLateBreakdown: LateBreakdown | null;
	/** 読取りの応答に掛かった時間。まだ読んでいない・読取りをしない接続は `null`。 */
	lastReadMs: number | null;
	maxReadMs: number | null;
}

/**
 * `chronogazer_core::collect::TimingResponse`: 収集の遅れの [`Readout`] に、値の保存の状態を
 * 足した形。`save` は収集していなければ `null`。
 */
export type CollectTimingResponse = Readout<Record<string, CollectTiming>> & {
	save: CollectSaveStatus | null;
};

/** グループ（`grp:<id>`）ごとの収集の遅れと、値の保存の状態（`viewer` 以上）。 */
export async function getCollectTiming(signal?: AbortSignal): Promise<CollectTimingResponse> {
	if (getBantoMode() === 'tauri') return invokeCommand<CollectTimingResponse>('collect_timing');
	return httpJson<CollectTimingResponse>('/api/collect/timing', 'GET', signal);
}

/**
 * `collect_events` の 1 ページ（**新しい順**、`viewer` 以上）。
 *
 * 総件数は `totalCount`（監査ログ一覧の `ListResult` と同じ綴り）。
 * `limit` はサーバー側で `1..=500` に丸められる（`?limit=` は URL に誰でも
 * 書けるため）。**`notRunning` は返らない** - 過去の記録なので、収集が
 * 止まっていても読めなければ意味が無い。
 *
 * **`asOfId` = スナップショット境界**（#409 レビュー P2-2）。`null` を渡すと
 * サーバーが**その時点の最大 `id`** を境界にして、使った境界を
 * [`CollectEventList.asOfId`] で返す。画面は 1 つの「世代」の最初の応答で
 * それを固定し、同じ世代の後続ブロックにすべて渡す - 渡さないと、ブロック
 * 取得の合間に足されたイベントで `offset` がずれ、**境界で行が重複し、末尾の
 * 行が一覧から漏れる**（世代と境界の判断は banto の `SnapshotListResource`。
 * 画面への繋ぎは [`createCollectEventsResource`]）。
 */
export async function listCollectEvents(
	offset: number,
	limit: number,
	asOfId: number | null,
	signal?: AbortSignal,
	period?: { fromMs?: number; toMs?: number }
): Promise<Readout<CollectEventList>> {
	if (getBantoMode() === 'tauri')
		return invokeCommand<Readout<CollectEventList>>('collect_events_list', {
			offset,
			limit,
			asOfId,
			fromMs: period?.fromMs,
			toMs: period?.toMs
		});
	const query = new URLSearchParams({ offset: String(offset), limit: String(limit) });
	if (asOfId !== null) query.set('asOfId', String(asOfId));
	if (period?.fromMs !== undefined) query.set('fromMs', String(period.fromMs));
	if (period?.toMs !== undefined) query.set('toMs', String(period.toMs));
	return httpJson<Readout<CollectEventList>>(`/api/collect/events?${query}`, 'GET', signal);
}

/**
 * タグごとの直近の履歴（`viewer` 以上、R1-D の D-3a）。リアルタイムトレンドの
 * 初期窓に使う。
 *
 * - **`notRunning` は返らない**（収集が止まっていても過去の記録は読める）。
 *   `unavailable` はデータファイルか設定 DB を読めなかったとき（理由は
 *   返らない）。
 * - 上限（タグ 16 本・期間 31 日・`bins` ≤ [`HISTORY_MAX_BINS`]・
 *   本数 × `bins` ≤ [`HISTORY_MAX_POINTS`]）を外れると `validation` のエラー。
 *   系列の点の数は `bins` 以下（素通しの経路でもサーバーが畳む）。
 * - 収集の操作キューを通らない。直近 1 秒ほどはまだデータファイルに無い
 *   ことがある（書き手の flush 間隔）ので、以後は現在値のポーリングで足す。
 */
export async function getCollectHistory(
	params: CollectHistoryParams,
	signal?: AbortSignal
): Promise<Readout<CollectHistory>> {
	if (getBantoMode() === 'tauri')
		return invokeCommand<Readout<CollectHistory>>('collect_history', {
			tagIds: [...params.tagIds],
			fromMs: params.fromMs,
			toMs: params.toMs,
			bins: params.bins
		});
	return httpJson<Readout<CollectHistory>>(
		`/api/collect/history?${collectHistoryQuery(params)}`,
		'GET',
		signal
	);
}

/**
 * 期間の CSV の材料（`viewer` 以上）。生の値か、決まった間隔の統計を、横持ちで返す。
 * 上限（タグ 8 本・期間 31 日・10 万行。`EXPORT_MAX_TAGS`）を外れると `validation`（行数は `toMs`）。
 * 収集の操作キューを通らない。
 */
export async function getCollectExport(
	params: CollectExportParams,
	signal?: AbortSignal
): Promise<Readout<CollectExport>> {
	if (getBantoMode() === 'tauri')
		return invokeCommand<Readout<CollectExport>>('collect_export', {
			tagIds: [...params.tagIds],
			fromMs: params.fromMs,
			toMs: params.toMs,
			mode: params.mode,
			intervalMs: params.mode === 'interval' ? (params.intervalMs ?? null) : null,
			stat: params.mode === 'interval' ? (params.stat ?? null) : null
		});
	return httpJson<Readout<CollectExport>>(
		`/api/collect/export?${collectExportQuery(params)}`,
		'GET',
		signal
	);
}

/** [`saveCsvFile`] の結果。`saved: false` は保存先の選択を取り消したとき。 */
export interface SaveCsvResult {
	saved: boolean;
	/** 保存したファイル名（Tauri のみ。ブラウザは `null`）。 */
	fileName: string | null;
	/** 単位の注記のファイルを保存した名前（Tauri のみ。渡さなかった・ブラウザは `null`）。 */
	notesFileName?: string | null;
	/** 単位の注記のファイルを書けなかった（CSV は保存した。Tauri のみ）。 */
	notesFailed?: boolean;
	/** 選んだ CSV の隣に同じ名前の単位の注記のファイルがあり、何も書かずに断った（その名前。Tauri のみ）。 */
	notesConflict?: string | null;
}

/** 単位の注記のファイル（#1306）。`fileName` はブラウザのダウンロードの名前（Tauri は保存した CSV の名前から Rust が決める）。 */
export interface CsvNotesFile {
	fileName: string;
	content: string;
}

function downloadCsv(fileName: string, content: string): void {
	const url = URL.createObjectURL(new Blob([content], { type: 'text/csv;charset=utf-8' }));
	try {
		const a = document.createElement('a');
		a.href = url;
		a.download = fileName;
		document.body.appendChild(a);
		a.click();
		document.body.removeChild(a);
	} finally {
		URL.revokeObjectURL(url);
	}
}

/**
 * CSV を保存する。Tauri は Rust 側の保存ダイアログ（`save_csv_file`。パスは画面に渡さない）、
 * ブラウザは `Blob` のダウンロード。
 *
 * `notes`（単位の注記のファイル、#1306）を渡すと 2 つ目のファイルも保存する。ダイアログは
 * 1 回だけ: Tauri は選んだ CSV の隣に Rust が決めた名前（`<CSV の名前>_単位の注記.csv`）で書き、
 * ブラウザは 2 つ目のダウンロードにする。
 */
export async function saveCsvFile(
	defaultName: string,
	content: string,
	notes?: CsvNotesFile
): Promise<SaveCsvResult> {
	if (getBantoMode() === 'tauri')
		return invokeCommand<SaveCsvResult>('save_csv_file', {
			defaultName,
			content,
			notes: notes?.content ?? null
		});
	downloadCsv(defaultName, content);
	if (notes) downloadCsv(notes.fileName, notes.content);
	return { saved: true, fileName: null };
}

// --- 操作（editor 以上） ----------------------------------------------------

/** 収集の操作 3 種。画面の文言もキーもこの 3 つで引く。 */
export type CollectAction = 'start' | 'stop' | 'restart';

const ACTION_PATH: Record<CollectAction, string> = {
	start: '/api/collect/start',
	stop: '/api/collect/stop',
	restart: '/api/collect/restart'
};

const ACTION_COMMAND: Record<CollectAction, string> = {
	start: 'collect_start',
	stop: 'collect_stop',
	restart: 'collect_restart'
};

/**
 * 収集の開始・停止・再起動（**`editor` 以上**）。
 *
 * **打ち切ってもアプリ側の処理は止まらない**（[`runWithLimit`] の性質）。戻り値の `pending` も「打ち切ったが依頼は
 * 入っている」であって失敗ではない - 言い分けは [`collectOperationDisplay`]。
 */
export async function runCollectAction(
	action: CollectAction,
	signal?: AbortSignal
): Promise<CollectOutcome> {
	if (getBantoMode() === 'tauri') return invokeCommand<CollectOutcome>(ACTION_COMMAND[action]);
	return httpJson<CollectOutcome>(ACTION_PATH[action], 'POST', signal);
}

// --- ここから下はすべて純関数（collectAdmin.test.ts が総当たりで固定する） ---

/**
 * 5 状態の見出し（純関数）。**どれか 2 つが同じ表示に潰れない**ことがこの
 * 関数の要点で、とくに `stopped` / `noTargets` / `startFailed` は「動いて
 * いない」点だけが同じで原因も次の一手も違う。
 */
export function collectStateLabel(state: CollectorStateView): string {
	switch (state.state) {
		case 'stopped':
			return '停止';
		case 'starting':
			return '開始中';
		case 'running':
			return `収集中（グループ${state.groups}件 / タグ${state.tags}件）`;
		case 'noTargets':
			return '収集対象がありません';
		case 'startFailed':
			return '開始に失敗しました';
	}
}

/**
 * 状態ごとの補足説明（次に何をすればよいか。純関数）。
 *
 * **`startFailed` で「理由」を出そうとしない** - 状態には載っていない
 * （このモジュールの doc）。代わりに**どうすれば理由が見られるか**を書く:
 * 操作すると理由が返る、という事実をそのまま案内する。
 */
export function collectStateDetail(state: CollectorStateView): string {
	switch (state.state) {
		case 'stopped':
			return '収集は動いていません。「収集を開始」で始められます。';
		case 'starting':
			return '開始処理が進んでいます。終わると状態が変わります。';
		case 'running':
			return 'タグの設定を変えたときは「収集を再起動」で反映します（自動では反映されません）。';
		case 'noTargets':
			// #414 段階2: 全部が設定の不正で外れた場合は、登録・有効化ではなく
			// 「直す」が次の一手（一覧は `collectExclusionsHeadline` の下に出る）。
			return state.exclusions.length > 0
				? '有効なタグがすべて設定の不正で外れたため、収集するものがありません（失敗ではありません）。下の「除外あり」の一覧の設定を「記録」ページで直してから「収集を開始」を押してください。'
				: '有効なタグが1件もないため、収集するものがありません（失敗ではありません）。「記録」ページでタグを登録・有効化してから「収集を再起動」を押してください。';
		case 'startFailed':
			return '前回の開始が失敗したままです。失敗した理由はこの状態表示には含まれません - 「収集を開始」を押すと、その結果として理由が表示されます。';
	}
}

/**
 * 操作の応答に載る内部状態（[`CollectorState`]）を、表示用の
 * [`CollectorStateView`] に落とす（純関数）。**落とすのは `reason` だけ**で、
 * 理由は [`startFailedReason`] が別に取り出す - 文言を組み立てる関数が
 * 「状態の名前」と「理由」を別々に扱えるようにするため。
 */
export function toCollectStateView(state: CollectorState): CollectorStateView {
	return state.state === 'startFailed' ? { state: 'startFailed' } : state;
}

/**
 * 状態が持つ除外の一覧（#414 段階2、純関数）。`running` / `noTargets` 以外は
 * 空（その時点で走っている構成が無い）。
 */
export function collectExclusions(state: CollectorStateView): ExclusionView[] {
	return state.state === 'running' || state.state === 'noTargets' ? state.exclusions : [];
}

/**
 * 除外の見出し（純関数）。0 件なら `null`（何も出さない）- 「除外なし」を
 * 常に出すと、読み手が毎回確かめる行が 1 つ増えるだけなので出さない。
 */
export function collectExclusionsHeadline(count: number): string | null {
	return count === 0 ? null : `除外あり（${count} 件）`;
}

/**
 * 除外欄の説明文（#414 段階2、#422 レビュー P2。純関数）。**状態ごとに
 * 分ける** - 除外欄は `running` と `noTargets` の両方で出るが、全部外れた
 * `noTargets` では収集エンジンが起動していないので、「残りは収集しています」
 * と言うと同じ画面の状態表示と矛盾する。次の一手も違う（`running` は
 * 「収集を再起動」、`noTargets` は走っていないので「収集を開始」）。
 *
 * - `summary`: 何が起きているか。
 * - `fix`: 画面が「記録」リンクの**直後**に続ける文。
 *
 * 除外欄を出さない状態（一覧が空・`running` / `noTargets` 以外）では `null`。
 */
export interface CollectExclusionsNote {
	summary: string;
	/**
	 * 「記録」リンクの直後に続ける文。**設定の不正を直す必要がある**ときだけ
	 * （親の除外に続く連鎖の理由だけのときは `null` で、画面はリンクも出さない）。
	 */
	fix: string | null;
}

/** 「記録」ページでは直らない（環境の）理由。これと連鎖（配下の除外）だけなら「「記録」ページで直して」は案内しない。 */
const NON_TAG_FIX_REASONS: ReadonlySet<string> = new Set([
	// 親（接続・グループ）が外れたことによる連鎖。原因は親の理由の側にある。
	'connectionExcluded',
	'groupExcluded'
]);

/** 除外のうち、「記録」ページで直すべきもの（設定の不正）が 1 件でもあるか。 */
export function exclusionsNeedSettingFix(exclusions: readonly ExclusionView[]): boolean {
	return exclusions.some((exclusion) => !NON_TAG_FIX_REASONS.has(exclusion.reason));
}

export function collectExclusionsNote(state: CollectorStateView): CollectExclusionsNote | null {
	const exclusions = collectExclusions(state);
	if (exclusions.length === 0) return null;
	const needsSettingFix = exclusionsNeedSettingFix(exclusions);
	// 設定の不正がなく、環境の理由だけなら「不正」とは言わない。
	const lead = needsSettingFix
		? '次の設定は不正なため、収集の開始時に外しました。'
		: '次の設定は収集できないため、収集の開始時に外しました。';
	switch (state.state) {
		case 'running':
			return {
				summary: `${lead}残りは収集しています（外したタグの値は記録されず、履歴は空欄になります）。`,
				fix: needsSettingFix ? 'で直してから「収集を再起動」を押してください。' : null
			};
		case 'noTargets':
			return {
				summary: `${lead}収集対象が残らなかったため、現在は収集していません（値は記録されていません）。`,
				fix: needsSettingFix ? 'で直してから「収集を開始」を押してください。' : null
			};
		default:
			return null;
	}
}

/** 除外の単位の表示（純関数）。`/tags` の 3 セクションの見出しと同じ語。 */
export function exclusionUnitLabel(unit: ExclusionUnit): string {
	switch (unit) {
		case 'connection':
			// `/tags` の「接続」節と同じ単位。
			return '接続';
		case 'group':
			return '収集グループ';
		case 'tag':
			return 'タグ';
	}
}

/**
 * 現在値の品質の表示（純関数）。**`invalid`（設定が不正で外した）と `bad`
 * （通信エラー）を同じ文言にしない** - 次の一手が違う（設定を直す / 待つ・
 * 接続を確かめる）。R1-D の監視画面が使う想定。
 */
export function qualityLabel(quality: QualityView): string {
	switch (quality) {
		case 'good':
			return '正常';
		case 'bad':
			return '通信エラー';
		case 'stale':
			return '更新停止';
		case 'invalid':
			return '設定不正（収集対象外）';
	}
}

/** 操作の応答に理由が載っていれば取り出す（純関数）。無ければ `null`。 */
export function startFailedReason(state: CollectorState): string | null {
	return state.state === 'startFailed' ? state.reason : null;
}

/** 操作ボタンの文言（純関数）。画面・通知・E2E がこの 1 か所を引く。 */
export function collectActionLabel(action: CollectAction): string {
	switch (action) {
		case 'start':
			return '収集を開始';
		case 'stop':
			return '収集を停止';
		case 'restart':
			return '収集を再起動';
	}
}

/**
 * 画面→アプリの**明示操作**（開始・停止・再起動）1 回に許す上限（ms）。
 *
 * 上限が無いと、応答しないアプリに当たったとき `busy` が降りず画面が
 * 操作不能になる。値の根拠は backend に合わせる:
 *
 * - `chronogazer_core::collect` の `COLLECT_ENQUEUE_TIMEOUT` = 5 秒
 *   （キューへの投入）と `COLLECT_OPERATION_TIMEOUT` = 30 秒（投入後の完了
 *   待ち）で、**正当に遅い最長は 5 + 30 = 35 秒**。それを超えたら backend 自身が
 *   エラーか `pending` で必ず戻る。
 * - つまり 60 秒まで何も返らないのは「遅い」ではなく「**アプリが応答して
 *   いない**」。待っている相手はローカル I/O だけ（PLC への接続は別タスク）。
 *
 * **打ち切りは失敗ではない**（[`collectOperationDisplay`] の `timedOut`）。
 */
export const COLLECT_UI_TIMEOUT_MS = 60000;

/**
 * 読み取り 1 回（状態・接続ごとの状態・イベント一覧）に許す上限（ms）。
 *
 * **これが無いと連続失敗を数える仕組みも、ポーリングのループごと止まる**
 * （`invoke` にも `fetch` にも上限が無く、TCP は繋がるが応答が返らない相手
 * では `catch` に入らない）。
 *
 * **なぜ 4 秒か**: backend 側の読み取りは
 * `chronogazer_core::collect::COLLECT_READ_TIMEOUT` = 2 秒で必ず打ち切られて
 * `unavailable` を返す（状態の読み取りに至ってはキューすら通らない）。
 * 2 倍の 4 秒まで何も返らないのは、backend が答えたのに**届いていない**
 * ということ。ポーリング間隔（2 秒）の 2 周期ぶんでもある。
 */
export const COLLECT_READ_TIMEOUT_MS = 4000;

/**
 * 読み取りが「恒久的に失敗している」と見なす連続失敗回数（成功で 0 に戻る）。
 *
 * **1 回では切り替えない**（スリープ復帰直後の取りこぼしで表示を揺らさない）。
 * 増やしすぎると、サーバープロセスが落ちたあとも古い状態を出し続ける時間が
 * 延びる。
 */
export const COLLECT_POLL_FAILURE_LIMIT = 2;

/** 表示が「今の状態ではない」（取得できていない）か（純関数）。 */
export function isCollectStale(consecutiveFailures: number): boolean {
	return consecutiveFailures >= COLLECT_POLL_FAILURE_LIMIT;
}

/**
 * 状態の見出し（純関数）。取得できていない間も**状態名は残す**（5 状態と
 * 1 対 1 でなくなるので 6 つ目の状態名を作らない）。添えるのは「取得できて
 * いない」という事実だけ。
 */
export function collectStateHeadline(state: CollectorStateView, stale: boolean): string {
	const label = collectStateLabel(state);
	return stale ? `${label}（状態を取得できていません）` : label;
}

/** 取得できていない表示の種類（文言を出し分けるためだけの型）。 */
export type CollectPollSubject = 'status' | 'connections' | 'timing';

/**
 * 取得できていない間に添える一文（純関数）。
 *
 * **いつの表示なのか**を必ず出す - 時刻が無いまま古い表示だけを残すと、
 * それが今の状態に見えてしまう。**表は消さない**（消すと「0 件」に潰れて
 * 別の嘘になる）ので、このひと言が唯一の断り書きになる。
 */
export function collectStaleNote(subject: CollectPollSubject, lastPolledAt: number | null): string {
	const what = { status: '収集の状態', connections: '接続ごとの状態', timing: '収集の遅れ' }[
		subject
	];
	if (lastPolledAt === null) {
		return `${what}を取得できていません（まだ一度も取得できていません）。`;
	}
	return `${what}を取得できていません。下の表示は${collectTimeLabel(lastPolledAt)}に取得したもので、最新ではありません。`;
}

/**
 * epoch ミリ秒の表示（純関数）。
 *
 * 表示は閲覧している端末のロケール・タイムゾーンに任せる（この画面にも揃えるべき独自の時刻書式は無い）。
 */
export function collectTimeLabel(epochMs: number): string {
	const at = new Date(epochMs);
	return Number.isNaN(at.getTime()) ? String(epochMs) : at.toLocaleString();
}

/**
 * 接続ごとの状態ブロックの見出し文（純関数）。
 *
 * **3 つを別々に見せる**のがこの関数の全部（docs/implementation-checklist.md
 * §5）: 「走っていない」「読めなかった」「読めて 0 件」を同じ文言にしない。
 * とくに `unavailable` を「接続なし」や「0 件」に潰さない - 次のポーリングで
 * 読めるかもしれない、という別の事実だから。
 */
export function collectConnectionsNote(state: ReadoutState, count: number): string {
	switch (state) {
		case 'notRunning':
			return '収集が動いていないため、接続ごとの状態はありません。';
		case 'unavailable':
			return '接続ごとの状態を読み取れませんでした（失敗ではありません - 収集が取り込み中などで応答できなかった可能性があります）。次の取得で読めることがあります。';
		case 'ready':
			return count === 0
				? '収集は動いていますが、接続は1件もありません。'
				: `${count}件の接続があります。`;
	}
}

/** 接続 1 件の状態の表示（純関数）。`attempt` は落とさない（ヘルスの実用情報）。 */
export function connectionStatusLabel(status: ConnectionStatusView): string {
	switch (status.status) {
		case 'connected':
			return '接続中';
		case 'reconnecting':
			// 0 = 回数を数えない接続（外部の取り込み: 購読が自分で張り直す。
			// `banto_collect::EXTERNAL_RECONNECT_ATTEMPT`）。
			return status.attempt > 0 ? `再接続中（${status.attempt}回目）` : '再接続中';
		case 'stopped':
			return '停止';
	}
}

/**
 * シミュレーション接続の注記（#413）。**走っている収集が**その接続を
 * シミュレータ相手に動かしているときだけ出す（`ConnectionView` の doc）。
 * 「値は記録されません」は `banto-collect` の約束で、
 * `apps/chronogazer/core/tests/simulation_not_recorded.rs` が固定している。
 */
export const SIMULATION_RUNNING_NOTE = 'シミュレーション中（値は記録されません）';

/** 接続の行に添える注記（純関数）。実機相手なら `null`（何も添えない）。 */
export function connectionSimulationNote(view: ConnectionView): string | null {
	return view.simulation ? SIMULATION_RUNNING_NOTE : null;
}

/**
 * イベント一覧の件数・状態の一文（純関数）。
 *
 * ここでも `unavailable` を**空一覧に潰さない**。`notRunning` は
 * `collect_events_list` からは返らないが、型としては [`Readout`] なので
 * 分岐を残す（返らない値のために嘘の文言を書かず、「読み取れませんでした」と
 * 同じ扱いにもしない）。
 */
export function collectEventsNote(state: ReadoutState, totalCount: number): string {
	switch (state) {
		case 'notRunning':
			return '収集が動いていないため、イベントを読み取れませんでした。';
		case 'unavailable':
			return 'イベントを読み取れませんでした（0件ではありません）。「再読み込み」でもう一度試せます。';
		case 'ready':
			return totalCount === 0
				? 'イベントはまだ1件も記録されていません。'
				: `${totalCount.toLocaleString()}件の記録があります（新しい順）。`;
	}
}

// --- イベント一覧（`/events`）のブロック読み込み -------------------------------

/**
 * イベント一覧のブロック読み込みは banto の `SnapshotListResource`
 * （`@banto/admin-core`、banto #248。監査ログ画面と同じもの）に任せる。世代・
 * スナップショット境界（`asOfId`）・ブロック単位の失敗・世代違いの応答の
 * 破棄・上限切れと新しい世代での中断はリソースが持ち、ここに残るのは
 * `/events` 固有の継ぎ目だけ:
 *
 * - **`Readout` を失敗の型に載せる**（[`EventsReadoutError`]）。リソースが
 *   知っているのは「行を返した」か「投げた」かだけなので、`unavailable` /
 *   `notRunning`（サーバーは答えたが読めなかった）は取得関数が**専用の
 *   `ProviderError` を投げて**伝える。リソースは投げられた `ProviderError` を
 *   **同じオブジェクトのまま** `failures` に残す（banto v5.0.0 の約束）ので、
 *   画面は `instanceof` で往復の失敗と区別できる - **空一覧に潰さない**
 *   （docs/implementation-checklist.md §5）。
 * - **上限は [`COLLECT_READ_TIMEOUT_MS`]（4 秒）をリソースの
 *   `requestTimeoutMs` に渡す**だけ（取得関数の側では掛けない - 二重に掛けると
 *   どちらの文言が出るかが競争になる）。上限切れ・境界の食い違い・応答の形の
 *   不正の文言は [`EVENTS_MESSAGES`] の日本語。
 * - **トーストは出さない**（`notify: false`、2026-10-06 オーナー決定）。失敗は
 *   画面の注記と赤字で出す（[`eventsView`]）。
 *
 * サーバーは境界・行・件数を 1 つのトランザクションで読み、件数も行も
 * `id <= asOfId` で絞る。`collect_events` には削除がまだ無い（保持期間による
 * 削除は R0 §3.4 で未実装）ので、境界の中の件数は世代の中で変わらない - 変わったら
 * リソースが失効（`expired`）として続きを読まない（[`EVENTS_SNAPSHOT_EXPIRED_MESSAGE`]。
 * 今は起きない経路だが、削除を実装したときに黙って行がずれないための備え）。
 */

/**
 * サーバーは答えたが「読めなかった」/「走っていない」ブロックの失敗
 * （[`createCollectEventsFetcher`] が投げる）。`readout` に `Readout` の
 * タグをそのまま持つ。`message` は画面の注記と同じ文言（トーストは出さないが、
 * 文言だけを見る経路があっても嘘にならないように）。
 */
export class EventsReadoutError extends ProviderError {
	readonly readout: Exclude<ReadoutState, 'ready'>;

	constructor(readout: Exclude<ReadoutState, 'ready'>) {
		super({ kind: 'other', message: collectEventsNote(readout, 0) });
		this.name = 'EventsReadoutError';
		this.readout = readout;
	}
}

export function isEventsReadoutError(error: unknown): error is EventsReadoutError {
	return error instanceof EventsReadoutError;
}

/** イベントの読み取りが [`COLLECT_READ_TIMEOUT_MS`] 以内に返らなかったときの文言。 */
export function eventsTimeoutMessage(timeoutMs: number = COLLECT_READ_TIMEOUT_MS): string {
	return `イベントの読み取りが${Math.round(timeoutMs / 1000)}秒以内に返りませんでした。待つのをやめただけなので、「再読み込み」でもう一度試せます。`;
}

/**
 * 要求した境界と違う境界の応答が返ったときの文言。**採らない**（採ると
 * 重複・欠落が戻る）。サーバーが `asOfId` を無視している場合にここへ来る。
 */
export const EVENTS_BOUNDARY_MISMATCH_MESSAGE =
	'イベントの取得範囲がサーバー側で切り替わりました。「再読み込み」でもう一度読み込んでください。';

/** 応答の形が正しくない（一覧として書き込めない）ときの文言。 */
export const EVENTS_MALFORMED_MESSAGE =
	'イベントの読み取り結果の形が正しくありませんでした。「再読み込み」でもう一度試せます。';

/**
 * 境界の中の件数が世代の途中で変わった（失効）ときの文言。`collect_events` に
 * 削除が無い今は起きない（上の節の doc）。
 */
export const EVENTS_SNAPSHOT_EXPIRED_MESSAGE =
	'読み込みの途中で、イベントの件数が変わりました。このまま続きを読むと行がずれるため、続きの読み込みを止めています。「再読み込み」で最新の状態から読み直してください。';

/** リソース自身が作る失敗の日本語の文言（banto v5.0.0 の `messages`）。 */
export const EVENTS_MESSAGES: SnapshotListMessages = {
	timeout: (ms) => eventsTimeoutMessage(ms),
	boundaryMismatch: () => EVENTS_BOUNDARY_MISMATCH_MESSAGE,
	malformed: () => EVENTS_MALFORMED_MESSAGE
};

/** [`listCollectEvents`] の形（テストで偽のサーバーに差し替える口）。 */
export type CollectEventsLister = (
	offset: number,
	limit: number,
	asOfId: number | null,
	signal?: AbortSignal
) => Promise<Readout<CollectEventList>>;

/**
 * `createSnapshotListResource` に渡す取得 1 本（ブロック 1 つ）。要求の
 * `offset`/`limit` と**境界（`asOfId`）**、リソースの `signal`（上限切れ・
 * 世代の切り替え・`dispose()` で畳まれる。効くのは REST のみ）をそのまま
 * [`listCollectEvents`] に渡す。`ready` なら一覧をそのまま返し、それ以外は
 * [`EventsReadoutError`] を投げる（行も件数も触らせない）。往復の失敗は
 * そのまま投げる（握り潰さない）。
 */
export function createCollectEventsFetcher(
	list: CollectEventsLister = listCollectEvents
): SnapshotListFetcher<CollectEventRow> {
	return async (request, signal) => {
		const { offset, limit } = request.pagination;
		const readout = await list(offset, limit, request.asOfId, signal);
		if (readout.state !== 'ready') throw new EventsReadoutError(readout.state);
		return readout.data;
	};
}

/**
 * イベント一覧画面のブロック読み込み。取得は [`createCollectEventsFetcher`]、
 * 上限は [`COLLECT_READ_TIMEOUT_MS`]、文言は [`EVENTS_MESSAGES`]、トーストは
 * 出さない（`notify: false`）。`list` はテストで偽のサーバーに差し替える口。
 */
export function createCollectEventsResource(
	list: CollectEventsLister = listCollectEvents
): SnapshotListResource<CollectEventRow> {
	return createSnapshotListResource<CollectEventRow>(createCollectEventsFetcher(list), {
		requestTimeoutMs: COLLECT_READ_TIMEOUT_MS,
		messages: EVENTS_MESSAGES,
		notify: false
	});
}

/** まだ一度も読めていない間の注記（「0 件」と言い切らない）。 */
export const EVENTS_LOADING_NOTE = 'イベントを読み込んでいます。';

/** イベント一覧の画面に出す文（[`eventsView`] が導く）。 */
export interface EventsView {
	/** 件数・状態の注記（いつも出す）。 */
	note: string;
	/** 赤字で出す失敗（`null` = 出さない）。 */
	errorText: string | null;
	/** 失効の案内（`null` = 出さない）。 */
	expiredText: string | null;
}

/**
 * 画面に出す文（純関数。リソースの `failures`・`totalCount`・`expired` から
 * 導く）。**失敗しているブロックが 1 つでもあれば、失敗を出し続ける**
 * （別ブロックが成功していても「N 件の記録があります」で塗り潰さない）。
 *
 * - 注記: いちばん前のブロックの**読めなかった**失敗（[`EventsReadoutError`]）が
 *   あればその `Readout` の文言。無ければ、まだ一度も読めていない
 *   （`totalCount === null`）うちは「読み込んでいます」- **0 件と言い切らない**。
 *   読めていれば件数・件数の打ち切り・記録の欠けの注記。
 * - 赤字: いちばん前のブロックの**それ以外の**失敗（往復の失敗・上限切れ・
 *   境界の食い違い・応答の形の不正）の文言。
 * - 注記と赤字は**両方出ることがある**（別のブロックが別の理由で失敗したとき）。
 */
export function eventsView(state: {
	failures: readonly SnapshotListFailure[];
	totalCount: number | null;
	expired: boolean;
	countCapped?: boolean;
	gapInPeriod?: boolean;
}): EventsView {
	let readout: Exclude<ReadoutState, 'ready'> | null = null;
	let errorText: string | null = null;
	// `failures` はブロック順（昇順）。それぞれの種類でいちばん前のものを採る。
	for (const failure of state.failures) {
		if (failure.kind !== 'error') continue;
		if (isEventsReadoutError(failure.error)) {
			readout ??= failure.error.readout;
		} else {
			errorText ??= failure.error.message;
		}
	}
	const note =
		readout !== null
			? collectEventsNote(readout, state.totalCount ?? 0)
			: state.totalCount === null
				? EVENTS_LOADING_NOTE
				: state.countCapped
					? '100,000 件を超えています。期間を絞ると以前の記録も確認できます。'
					: state.gapInPeriod && state.totalCount === 0
						? '記録を確認できない期間が含まれています。'
						: collectEventsNote('ready', state.totalCount);
	return {
		note,
		errorText,
		expiredText: state.expired ? EVENTS_SNAPSHOT_EXPIRED_MESSAGE : null
	};
}

/**
 * 明示操作 1 回の結末を、画面に出す 2 行へ落とす（純関数。総当たりで固定する）。
 *
 * **3 つを混ぜない**のがこの関数の要点:
 *
 * | 結末 | 意味 | 出し方 |
 * | --- | --- | --- |
 * | `failed` | 相手がエラーを返した。混雑での**未受付**もここ（backend の文言に「この操作は実行されていません」が入る） | `error`。**`pending` と混ぜない** |
 * | `timedOut` | **こちらが待つのをやめただけ**。処理は続いているかもしれない | `notice`。「失敗しました」と言わない |
 * | `ok` + `pending` | 依頼は**確かにキューに入った**が、まだ終わっていない | `notice`。「完了しました」と言わない |
 * | `ok` + `!pending` | 終わった | `notice`（現在の状態を添える） |
 *
 * `errorText` を呼び出し側から受け取るのは、`errorMessage()`（`ProviderError`
 * の文言化）を通した結果をそのまま出しつつ、この関数を純粋に保つため
 * 。
 *
 * **`ok` のときだけ理由が出る**: [`CollectOutcome::status`] は内部型なので、
 * 失敗した状態のまま停止・再起動したときに `startFailed` の `reason` が
 * 載ってくる。状態表示には無い情報なので、ここで必ず見せる。
 */
export interface CollectOperationDisplay {
	/** 受け付けた・完了した・打ち切ったときの文言（`null` = 出さない）。 */
	notice: string | null;
	/** エラーとして出す文言（`null` = 出さない）。 */
	error: string | null;
}

export function collectOperationDisplay(
	action: CollectAction,
	outcome: RunWithLimitOutcome<CollectOutcome>,
	errorText: string | null
): CollectOperationDisplay {
	const label = collectActionLabel(action);
	if (outcome.kind === 'failed') {
		// backend の文言をそのまま出す。「実行されていません」（混雑）なのか
		// 「試して失敗した」（開始の失敗）なのかは backend の文言が言い分けて
		// いるので、ここで勝手にどちらかへ丸めない。
		return { notice: null, error: `「${label}」: ${errorText ?? '理由不明'}` };
	}
	if (outcome.kind === 'timedOut') {
		const seconds = Math.round(COLLECT_UI_TIMEOUT_MS / 1000);
		return {
			notice: `「${label}」の応答が${seconds}秒以内に返りませんでした。待つのをやめただけなので、操作は続いている可能性があります。結果は下の状態表示が追いつきます。`,
			error: null
		};
	}
	const { status, pending } = outcome.value;
	if (pending) {
		return {
			notice: `「${label}」を受け付けました。まだ終わっていません - 結果は下の状態表示が追いつきます。`,
			error: null
		};
	}
	const reason = startFailedReason(status);
	const stateLabel = collectStateLabel(toCollectStateView(status));
	const suffix = reason === null ? '' : ` 開始に失敗した理由: ${reason}`;
	return {
		notice: `「${label}」が完了しました（現在の状態: ${stateLabel}）。${suffix}`,
		error: null
	};
}

/**
 * 収集・しきい値（`banto_collect::EventKind`）と置き場（`banto-historian`）の
 * 種類をイベント一覧画面の「種類」列に日本語で出す（#415）。
 * 知らない種類が来たら**綴りをそのまま出す**（落としも失敗もしない。
 * 監査ログ画面の `actionLabel` と同じ作法）。
 *
 * `clock_regression_*` は H4（時計逆行の検出/復帰、
 * docs/improvement-plan.md）で、既存の「〜超過/〜復帰」「書き込み失敗/
 * 書き込み復帰」の命名に揃えて「時刻逆行」「時刻逆行復帰」とした。
 *
 * **Rust 側に種類を足したらここも足す**（このテストは
 * `EVENT_KINDS` に列挙された種類のラベル漏れを検出する。Rust の種類追加は
 * 自動では検出しないため、種類を更新したら `EVENT_KINDS` と
 * ラベル表を両方更新する）。
 */
const eventKindLabels: Record<string, string> = {
	collection_started: '収集開始',
	collection_stopped: '収集停止',
	// 種別の綴り（`plc_*`）は変えない。外部の取り込みの接続にも同じ種別が出る
	// （`banto-collect` の `external` のモジュール doc）ので、表示は「PLC」を付けない。
	plc_connected: '接続',
	plc_disconnected: '切断',
	plc_reconnected: '再接続',
	threshold_entered: 'しきい値超過',
	threshold_cleared: 'しきい値復帰',
	clock_regression_entered: '時刻逆行',
	clock_regression_cleared: '時刻逆行復帰',
	append_failure_entered: '書き込み失敗',
	append_failure_cleared: '書き込み復帰',
	collection_late_entered: '収集の遅れ',
	collection_late_cleared: '収集の遅れ復帰',
	save_dropped_entered: '記録の欠落',
	save_dropped_cleared: '記録の欠落の終わり',
	save_late_entered: '保存の遅れ',
	save_late_cleared: '保存の遅れ復帰',
	events_dropped: '出来事の保存の欠け',
	abnormal_end: '異常終了',
	archive_rewritten: 'アーカイブ再作成',
	archive_failed: 'アーカイブ作成失敗',
	// 警報サーバーの store::EVENT_KINDS。
	'alarm:occurred': '警報発生',
	'alarm:reoccurred': '警報再発',
	'alarm:returned': '警報復帰',
	'alarm:acked': '警報確認',
	'alarm:autoAcked': '警報自動確認',
	'alarm:unavailableStarted': '警報判定不能',
	'alarm:unavailableEnded': '警報判定再開',
	'alarm:engineUnavailableStarted': '警報エンジン利用不可',
	'alarm:engineUnavailableEnded': '警報エンジン復旧',
	'alarm:ended': '警報終了',
	'alarm:definitionsApplied': '警報定義適用',
	'alarm:projectTakenOver': '警報プロジェクト引継ぎ'
};

export function eventKindLabel(kind: string): string {
	return eventKindLabels[kind] ?? kind;
}

/**
 * イベント一覧の「水準」列の文言（#532、純関数）。しきい値のイベントは、判定に
 * 使ったしきい値を添える: 超過は `H 80 以上` / `L 10 以下`（上側は `>=`、下側は
 * `<=` で判定する - `banto-collect` の `classify_threshold`）、復帰は
 * `H 80 から復帰`。しきい値が記録されていない行（#532 より前）は段の名前だけ。
 * 段の無いイベントは `-`。
 */
export function eventLevelLabel(
	row: Pick<CollectEventRow, 'kind' | 'level' | 'limitValue'>
): string {
	if (row.level === null) return '-';
	if (row.limitValue === null || !Number.isFinite(row.limitValue)) return row.level;
	const limit = `${row.level} ${row.limitValue}`;
	switch (row.kind) {
		case 'threshold_entered':
			return `${limit} ${row.level === 'H' || row.level === 'HH' ? '以上' : '以下'}`;
		case 'threshold_cleared':
			return `${limit} から復帰`;
		default:
			return limit;
	}
}
