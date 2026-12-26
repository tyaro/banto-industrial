<script lang="ts">
	/**
	 * 別ウィンドウの見張りの窓の中身（#1281 PR2。`routes/panel/[id]/+page.svelte` が、セッションを確かめた
	 * 後にだけ描く）。`/tags` の dock の `watch` パネルと同じ部品（`WatchPanel`）・口（`createWatchListStore`、
	 * キー `hub.watch.v1`）・ストリーム（`createTagValueStream` をタグ ID で購読）を使う。
	 *
	 * この窓は別の文書（別の JS ヒープ）なので、タグ一覧（接続・グループ・タグ）は自分で読む。名前の列の
	 * ために要るだけで、読むのは起動時と `config_changed` のとき（5 秒おきには読まない）。
	 *
	 * メインの窓での一覧の変更は push されないので、`PANEL_WATCH_REFRESH_MS` ごとに口の周回
	 * （`retryNow` = サーバーの最新の値を読んで、溜めている操作を当て直す）を回して取り込む。窓が見えて
	 * いない間（最小化など）は回さず、見えるようになった時は口自身が回す（`onVisible`）。窓での外す・
	 * 全部外すの操作は口が条件付き PUT で保存し、メインの窓は dock へ戻すときに読み直す。
	 * Tauri の API は呼ばない（この窓には IPC が無い）。
	 */
	import { onDestroy } from 'svelte';
	import WatchPanel, { type WatchRowView } from '#lib/components/WatchPanel.svelte';
	import { createWatchListStore, type WatchSaveStatus } from '#lib/watchListStore.js';
	import { checkIdsConcurrently, type WatchOp } from '#lib/watchList.js';
	import { buildWatchRowViews, externalNameResolver } from '#lib/watchRows.js';
	import {
		PANEL_WATCH_REFRESH_MS,
		shouldReloadOnResubscribe,
		shouldRetryStaleReload,
		unknownIdsToReload
	} from '#lib/watchPopOut.js';
	import { createTagValueStream } from '#lib/banto/tagValueStream.svelte.js';
	import { runControl } from '#lib/banto/runControl.svelte.js';
	import { createTagStopReasonResolver, liveConnectionIds } from '#lib/banto/tagStopReason.js';
	import {
		getTagPresence,
		listCollectionGroups,
		listPlcConnections,
		listTags,
		type CollectionGroup,
		type PlcConnection,
		type Tag
	} from '#lib/banto/tagRegistryAdmin.js';

	let connections = $state<PlcConnection[]>([]);
	let groups = $state<CollectionGroup[]>([]);
	let tags = $state<Tag[]>([]);
	let registryLoaded = $state(false);
	let registryError = $state(false);
	// 読み直しに失敗した、または購読の再開で読み直しが要るのに、まだ成功していない間 true（名前・単位が古いかもしれない）。成功で下ろす。
	let registryStale = $state(false);
	// `config_changed` の後、読み直しがまだ成功していない間 true（#1199: 一覧の「無効」を当てにしない）。
	let configBehind = $state(false);

	let reloadSeq = 0;
	async function reloadRegistry(): Promise<boolean> {
		const seq = ++reloadSeq;
		try {
			const [nextGroups, nextConnections, nextTags] = await Promise.all([
				listCollectionGroups(),
				listPlcConnections(),
				listTags()
			]);
			if (seq !== reloadSeq) return false;
			groups = nextGroups;
			connections = nextConnections;
			tags = nextTags;
			registryLoaded = true;
			registryError = false;
			registryStale = false;
			configBehind = false;
			return true;
		} catch {
			// 前の一覧を残す（読めていなければ行は出ない）。失敗は成功するまで周期で再試行する。
			if (seq === reloadSeq) {
				registryError = true;
				registryStale = true;
			}
			return false;
		}
	}
	void reloadRegistry();

	const watchStore = createWatchListStore({
		checkTagIds: (ids, onResult) => checkIdsConcurrently(ids, getTagPresence, undefined, onResult),
		onChange: () => syncWatchState()
	});
	onDestroy(() => watchStore.dispose());
	let watchIds = $state<number[]>(watchStore.list);
	let watchStatus = $state<WatchSaveStatus>(watchStore.status);
	function syncWatchState(): void {
		watchIds = watchStore.list;
		watchStatus = watchStore.status;
	}
	function applyWatchOp(op: WatchOp): void {
		watchStore.apply(op);
		syncWatchState();
	}
	void watchStore.load();

	$effect(() => {
		if (!registryLoaded) return;
		const ids = tags.map((t) => t.id);
		watchStore.setKnownLiveIds(ids);
	});

	// 見張りの一覧にタグ一覧に無い id が現れたら（メインの窓で作って足した）、タグ一覧を読み直す。
	// 同じ未知の集合では読まない・最短の間隔・二重に走らせない（判定は unknownIdsToReload）。
	let lastUnknown = new Set<number>();
	let lastUnknownReloadAt: number | null = null;
	let unknownReloading = false;
	function reloadForUnknownIds(): void {
		if (!registryLoaded || unknownReloading) return;
		const next = unknownIdsToReload({
			watchIds,
			knownIds: new Set(tags.map((t) => t.id)),
			lastUnknown,
			lastReloadAt: lastUnknownReloadAt,
			now: Date.now()
		});
		if (!next) return;
		const prev = lastUnknown;
		lastUnknown = next;
		lastUnknownReloadAt = Date.now();
		unknownReloading = true;
		void reloadRegistry()
			.then((ok) => {
				// 失敗したら前の集合へ戻す（最短の間隔の後に同じ id で再試行される）。
				if (!ok && lastUnknown === next) lastUnknown = prev;
			})
			.finally(() => {
				unknownReloading = false;
			});
	}
	$effect(() => {
		void watchIds;
		void tags;
		void registryLoaded;
		reloadForUnknownIds();
	});

	// メインの窓での変更を取り込む（上の doc）。
	$effect(() => {
		const timer = setInterval(() => {
			if (document.visibilityState !== 'hidden') {
				watchStore.retryNow();
				reloadForUnknownIds();
				retryStaleReload();
			}
		}, PANEL_WATCH_REFRESH_MS);
		return () => clearInterval(timer);
	});

	const tagById = $derived(new Map(tags.map((t) => [t.id, t])));
	const nameOf = $derived(externalNameResolver(connections, groups));

	// #1199: 収集の状態（品質の「停止中」「無効」の判定）。この窓には運転バーが無いので自分で
	// 借りる。IPC が無いので、ローカルシェルの切替の状態は取らない。
	runControl.localShell = false;
	$effect(() => runControl.acquire());
	const runStatus = $derived(runControl.statusFailed ? null : runControl.status);
	const collectionState = $derived(runStatus?.collection_state ?? null);
	// 文字列にして、状態の周回（3 秒）のたびに行を作り直さないようにする。
	// `null` は状態が不明で、空文字（読んでいる接続が無い）と区別する。
	const liveKey = $derived(
		runStatus === null ? null : liveConnectionIds(runStatus.connections).join(',')
	);
	const registryFresh = $derived(!configBehind && !registryStale && !registryError);
	const stopReasonOf = $derived(
		createTagStopReasonResolver({
			connections,
			groups,
			collectionState,
			liveConnectionIds:
				liveKey === null ? null : liveKey === '' ? [] : liveKey.split(',').map(Number),
			registryFresh
		})
	);
	const subscribeIds = $derived(watchIds.flatMap((id) => (tagById.has(id) ? [id] : [])));
	const stream = createTagValueStream({
		treeFilter: () => ({ type: 'all' }),
		connections: () => connections,
		groups: () => groups,
		ids: () => subscribeIds,
		enabled: () => subscribeIds.length > 0,
		// 別の所で設定が変わった: 消えたタグの最後の値を残さないよう購読し直し、タグ一覧と見張りの一覧を読み直す。
		onConfigChanged: () => {
			stream.resubscribe();
			configBehind = true;
			void reloadRegistry();
			watchStore.retryNow();
		},
		// #1199: つながるまでの間の `config_changed` は届かないので、読み直すまで一覧を当てにしない。
		// 購読し直しは、つながった直後のスナップショットがあるので要らない。
		onNoticeGap: () => {
			configBehind = true;
			void reloadRegistry();
		}
	});
	// 購読が止まっている間（見張りが空など）はソケットも閉じていて、その間の config_changed（タグの名前・単位の変更）
	// を取り逃す。開き直しで来るのは値のスナップショットだけなので、動き出したときにタグ一覧を読み直す。
	// 前の状態は $state にしない（reload で tags が変わっても effect が回り続けないように）。起動直後は読み済み。
	let prevSubscribed: boolean | null = null;
	$effect(() => {
		const active = subscribeIds.length > 0;
		const prev = prevSubscribed;
		prevSubscribed = active;
		if (shouldReloadOnResubscribe(prev, active)) {
			registryStale = true;
			retryStaleReload();
		}
	});
	// 読み直しが失敗したら、成功するまで周期のタイマーで再試行する（二重に走らせない）。
	let staleReloading = false;
	function retryStaleReload(): void {
		if (!shouldRetryStaleReload(registryStale, staleReloading)) return;
		staleReloading = true;
		void reloadRegistry().finally(() => {
			staleReloading = false;
		});
	}
	const rows = $derived.by((): WatchRowView[] =>
		buildWatchRowViews({
			ids: watchIds,
			loaded: registryLoaded,
			tagById,
			nameOf,
			values: stream.values,
			mode: stream.mode,
			isFlashing: (key) => stream.isFlashing(key),
			stopReasonOf
		})
	);
</script>

<div class="watch-window" data-testid="watch-window">
	{#if registryError && !registryLoaded}
		<p class="note" role="alert" data-testid="watch-window-registry-error">
			タグの一覧を読み込めませんでした。しばらくしてからこの窓を開き直してください。
		</p>
	{:else}
		{#if registryStale}
			<p class="note" role="status" data-testid="watch-window-registry-stale">
				タグの情報を読み直せていません。名前・単位が古いことがあります。
			</p>
		{/if}
		<WatchPanel
			{rows}
			status={stream.status}
			onRemove={(id) => applyWatchOp({ kind: 'remove', id })}
			onClear={() => applyWatchOp({ kind: 'clear' })}
			onResume={stream.resume}
			saveStatus={watchStatus}
			onRetrySave={() => watchStore.retryNow()}
		/>
	{/if}
</div>

<style>
	.watch-window {
		height: 100vh;
		display: flex;
		flex-direction: column;
		box-sizing: border-box;
		background: var(--banto-surface);
	}

	.note {
		margin: 0;
		padding: var(--banto-space-3, 0.75rem);
		color: var(--banto-text-muted);
	}
</style>
