<!--
  トレンドの SVG の描画（制御された部品）。

  - 計算はすべて core（範囲・目盛り・縦軸・包絡・カーソル）に置き、ここは SVG の
    組み立てと操作の受け付けだけを持つ（後で Canvas に替えるとき、ここだけ替える）。
  - 表示範囲は利用側が持つ。拡大・縮小・パンの結果は `onRangeChange` で返すだけ。
  - 操作: Ctrl（mac は Cmd）+ホイールでポインタの時刻を基準に拡大・縮小、Shift+ホイールと
    ドラッグで横のパン。素のホイールはページのスクロールに任せる。キーボードは ← → で
    幅の 10% のパン、+ / - で中央基準の拡大・縮小、Esc でカーソルを消す。
  - 色はペンの `penColor`（`color` があればそれ、無ければ色の枠）、文字・線・背景は `--banto-*` のトークンだけ。
  - 線種・線幅・マーカーはペンの属性（`core/style.ts`）。線は `stroke-width`・`stroke-dasharray`
    （線なしは path を出さない）、マーカーは線の上に 1 本の path（`fill` = ペンの色、stroke なし）。
    凡例の見本は `TrendPenSwatch`（線 + 中央のマーカーの小さな SVG）。
  - 帯（`bands`）は指定したペンの縦軸で、描画域の背景（線の下）に描く（`core/bands.ts`）。
  - 管理線（`pen.limits`、`core/limits.ts`）はそのペンの縦軸で、帯の後・ペンの線の前に、描画域の
    幅いっぱいの細い破線と右端の内側の `label` で描く。越えた区間は、区間の矩形の clipPath で
    ペンの線・マーカーと同じ形を `colorVar` で重ね描きする（並びの順。線なしのペンは線を重ねず
    マーカーだけ）。どれも描画域の clip の内側。要約には管理線の値を足す（単位は付けない）。
  - bit のペンで `bitStyle: 'band'` のものは帯（タイムチャート）で描く（`core/bitBands.ts`）。描画域の
    下に、ペンの並びの順に積む（1 本目が一番下）。帯の分だけアナログの縦の長さは縮み（帯の合計は
    描画域の半分まで）、帯のペンは線・マーカー・管理線・縦軸の目盛りの持ち主から外れる。横の格子・
    カーソルの線は描画域の全体に引く。アナログの層（帯・管理線・線・マーカー・越えた区間）は
    `{uid}-analog-clip`（アナログの縦の長さまで）で切り、範囲外の値が bit の帯に重ならないようにする。True は濃い塗り、区間の中で変わったものは薄い塗り、帯の左端の
    内側にペンの `label`（帯が 10px 未満に縮んだら出さない。`showLabel`）。縦軸の持ち主が bit のペンなら目盛り（と横の格子）は 0・1 の 2 つだけ（`axisTickValues`）。bit のペンの値は False / True と出す（カーソル・凡例の範囲・要約。縦軸が
    bit のペンのときは 0・1 の目盛りも）。
  - 時刻の帯（`timeBands`）と印（`timeMarks`、`core/timeBands.ts`）は表示範囲で切って描く。penId 無しの帯は描画域の
    全高（帯の下の層）、penId 付きは bit の帯の中かアナログの域の上端の列（線の後）。印は縦の破線と上端の名前。
  - 凡例は `onPenSelect` を渡すとペンを選ぶボタンになる（押した印は `selectedPenId`、
    利用側の印は `legendBadge`）。どのペンを選ぶと何が変わるかは利用側が決める。
  - 時刻の軸の罫線の刻みは `timeStepMs`（null は自動）で固定でき、実際に使った刻みは `onTimeGrid` で
    返す（`core/timeTicks.ts` の `timeGrid`。ラベルは刻みの倍数に間引き、使えない指定は自動に戻す）。
  - 凡例は `legendPlacement: 'right'` で右の列に縦に並ぶ（箱が 700px 未満なら下）。列は描画域の高さに
    収まり、多ければ列だけがスクロールする。`legendValue` は各項目に足す値（現在値）。
  - `fillHeight` は高さを親（縦の flex）に合わせる。`height` は最低の高さになる。
  - 右の列・高さ合わせは画面だけのもの。印刷の間は、下の凡例と `height` の高さに戻す。
-->
<script lang="ts">
	import { flushSync, type Snippet } from 'svelte';
	import { linearScale } from '@banto/charts';
	import { bandLayout, type TrendBands } from './core/bands';
	import { limitLabelY, limitLayout } from './core/limits';
	import {
		cursorDiff,
		cursorReadout,
		formatDuration,
		placeCursor,
		type CursorPair,
		type CursorValue
	} from './core/cursor';
	import { drawableSeries, type TrendData } from './core/data';
	import { envelopePath, hasFiniteValue } from './core/geometry';
	import {
		dashArray,
		markerPath,
		markerPoints,
		resolveLineStyle,
		resolveLineWidth,
		resolveMarkerKind,
		resolveMarkerSize
	} from './core/style';
	import TrendPenSwatch from './TrendPenSwatch.svelte';
	import { bitBandLayout, bitMissingSpans, bitSpans } from './core/bitBands';
	import {
		timeBandLayout,
		timeMarkLayout,
		timeSummaryText,
		type TrendTimeBand,
		type TrendTimeMark
	} from './core/timeBands';
	import {
		effectiveClip,
		formatObservationTime,
		samplesInRange,
		samplesMarkerPoints,
		samplesPath
	} from './core/samples';
	import {
		axisOwners,
		axisTickValues,
		BIT_RANGE_TEXT,
		formatValue,
		isBitBand,
		penColor,
		resolveYDomain
	} from './core/pens';
	import type { TrendPen, YDomain } from './core/pens';
	import { isValidRange, panRange, zoomRange, type TimeRange } from './core/range';
	import { timeGrid, type TimeGridFallback } from './core/timeTicks';

	interface Props {
		range: TimeRange;
		pens: readonly TrendPen[];
		/**
		 * `data.range` は取得した範囲。読み直しの間・失敗後も、手元のデータはこの範囲と各系列の幅で
		 * だけ描く（取得していない時刻に線やカーソルの値を出さない）。
		 */
		data: TrendData | null;
		height?: number;
		/** 高さを親に合わせる（親は縦の flex）。`height` は最低の高さになる。 */
		fillHeight?: boolean;
		/** 凡例の置き場所。`right` は右の列に縦に並べる（箱が狭ければ下）。 */
		legendPlacement?: 'bottom' | 'right';
		/** 右の列の各項目に足す値（現在値）。渡すと列の上に `legendValueLabel` の見出しを出す。 */
		legendValue?: Snippet<[TrendPen, number]>;
		legendValueLabel?: string;
		/** 図の名前（aria-label）。 */
		label: string;
		/** 描画域の横幅（px）。利用側へ返す（`binCount` に使う）。 */
		width?: number;
		loading?: boolean;
		emptyMessage?: string;
		/** パンの丸めに使う今（既定は Date.now()）。 */
		nowMs?: number;
		onRangeChange?: (range: TimeRange) => void;
		/** 横の帯（しきい値など）。`penId` のペンの縦軸で、線の下に描く。 */
		bands?: TrendBands | null;
		/** 時刻の区間の帯。`penId` 無しは描画域の全高、あればそのペンの帯・列に描く。 */
		timeBands?: readonly TrendTimeBand[] | null;
		/** 時刻の印（縦の破線と名前）。 */
		timeMarks?: readonly TrendTimeMark[] | null;
		/** 凡例のペンを押したとき。渡すと凡例の各項目がボタンになる。 */
		onPenSelect?: (penId: string) => void;
		/** 凡例で押した印を付けるペン（`onPenSelect` を渡したときだけ使う）。 */
		selectedPenId?: string | null;
		/** 凡例の一覧の名前（aria-label）。 */
		legendLabel?: string;
		/** 凡例の項目の末尾に足す、利用側の印。 */
		legendBadge?: Snippet<[TrendPen]>;
		/** プロットと同じ座標で注釈を重ねる。y は指定ペンの軸かビット帯の中央。 */
		plotOverlay?: Snippet<[number, number, (penIndex: number, value: number | null) => number]>;
		/** 指定中だけ、カーソル配置の代わりにクリックまたは Enter で時刻を選ぶ。 */
		onPickTime?: (timeMs: number, values: (number | null)[]) => void;
		/**
		 * 時刻の軸の罫線の刻み（ms）。null は自動。`TIME_TICK_STEPS_MS` の値だけ受け、細かすぎて
		 * 罫線が `MIN_GRID_PX` 未満で並ぶとき・候補に無い値は自動に戻す。ラベルは `minLabelPx`（80）
		 * 未満にならないよう、刻みの倍数に間引く。
		 */
		timeStepMs?: number | null;
		/** 実際に使った刻みを知らせる。値が変わったときだけ呼ぶ（範囲・幅が無いときは呼ばない）。 */
		onTimeGrid?: (grid: {
			stepMs: number;
			labelStepMs: number;
			requestedStepMs: number | null;
			fallback: TimeGridFallback | null;
		}) => void;
	}

	let {
		range,
		pens,
		data,
		height = 360,
		fillHeight = false,
		legendPlacement = 'bottom',
		legendValue,
		legendValueLabel = '現在値',
		label,
		width = $bindable(0),
		loading = false,
		emptyMessage = 'この期間のデータはありません',
		nowMs,
		onRangeChange,
		bands = null,
		timeBands = null,
		timeMarks = null,
		onPenSelect,
		selectedPenId = null,
		legendLabel = '凡例',
		legendBadge,
		plotOverlay,
		onPickTime,
		timeStepMs = null,
		onTimeGrid
	}: Props = $props();

	const uid = $props.id();

	const MARGIN_TOP = 8;
	const MARGIN_BOTTOM = 24;
	const AXIS_W = 56;
	const EDGE_PAD = 8;
	/** キーボード・Shift+ホイールの 1 回のパン（幅に対する割合）。 */
	const PAN_STEP = 0.1;
	/** 1 回の拡大の倍率（縮小はその逆数）。 */
	const ZOOM_IN = 0.8;

	let outerWidth = $state(0);
	let outerHeight = $state(0);
	let printing = $state(false);
	let plotEl = $state<HTMLDivElement | null>(null);
	let cursorMs = $state<number | null>(null);
	/** 固定カーソル A・B（時刻 UTC ms）。範囲が動いても時刻で持つので線もいっしょに流れる。 */
	let fixed = $state<CursorPair>({ a: null, b: null });
	let announce = $state('');
	/** この px 以上動いたらクリックではなくドラッグ（パン）。 */
	const CLICK_SLOP = 4;
	let drag: {
		pointerId: number;
		x0: number;
		y0: number;
		range0: TimeRange;
		moved: boolean;
		/** 押した位置が描画域の中か（外から押したときはカーソルを置かない）。 */
		inPlot: boolean;
	} | null = null;

	const owners = $derived(axisOwners(pens));
	const marginLeft = $derived(owners.left !== null ? AXIS_W : EDGE_PAD);
	const marginRight = $derived(owners.right !== null ? AXIS_W : EDGE_PAD);
	const plotWidth = $derived(Math.max(0, outerWidth - marginLeft - marginRight));
	const side = $derived(legendPlacement === 'right' && !printing);
	const filling = $derived(fillHeight && !printing);
	const chartHeight = $derived(filling && outerHeight > 0 ? outerHeight : height);
	const plotHeight = $derived(Math.max(0, chartHeight - MARGIN_TOP - MARGIN_BOTTOM));
	const valid = $derived(isValidRange(range) && plotWidth > 0 && plotHeight > 0);

	$effect(() => {
		// 印刷の間の幅は利用側へ返さない（区間の数が変わって読み直しになる）。
		if (!printing) width = plotWidth;
	});

	// 印刷は紙の形（下の凡例・固定の高さ）に戻す。大きさの通知（ResizeObserver）は印刷までに
	// 届かないので、その場で測り直す。画面の形を変えない使い方では何もしない。
	$effect(() => {
		if (legendPlacement !== 'right' && !fillHeight) return;
		const set = (value: boolean) => {
			flushSync(() => (printing = value));
			if (!plotEl) return;
			outerWidth = plotEl.clientWidth;
			outerHeight = plotEl.clientHeight;
		};
		const before = () => set(true);
		const after = () => set(false);
		// `beforeprint` を通らない経路（印刷の表示の確認）は media の変化で拾う。
		const media = window.matchMedia?.('print');
		const change = (e: MediaQueryListEvent) => set(e.matches);
		window.addEventListener('beforeprint', before);
		window.addEventListener('afterprint', after);
		media?.addEventListener('change', change);
		return () => {
			window.removeEventListener('beforeprint', before);
			window.removeEventListener('afterprint', after);
			media?.removeEventListener('change', change);
		};
	});

	// 帯の置き場と、アナログの縦の長さ（帯の分を除く）。
	const bitLayout = $derived(bitBandLayout(pens, plotHeight));
	const analogHeight = $derived(bitLayout.analogHeight);
	const xScale = $derived(linearScale([range.startMs, range.endMs], [0, plotWidth]));
	// 取得範囲 ∩ 表示範囲と重なる区間だけを、縦軸・空の判定・線・カーソルで共用する。
	const drawable = $derived(drawableSeries(data, range));
	const emptyBins: never[] = [];
	// 縦軸・空の判定に使う区間。'samples' は線のために足した範囲の外の観測を除く。
	const extentBins = $derived(
		pens.map((p) => {
			const s = drawable.series[p.id];
			if (!s) return emptyBins;
			const eff = drawable.effective;
			return s.kind === 'samples' ? (eff ? samplesInRange(s.bins, eff) : emptyBins) : s.bins;
		})
	);
	const domains: YDomain[] = $derived(pens.map((p, i) => resolveYDomain(p, extentBins[i])));
	// 'samples' の線は有効範囲の x の幅で切る（外の観測は補間のために残しているだけ）。
	const lineClip = $derived(effectiveClip(drawable.effective, xScale, plotWidth));
	/** カーソルの吸着の幅（'samples' の系列）: 8px を時刻に直した ms。 */
	const SNAP_PX = 8;
	const snapMs = $derived(
		plotWidth > 0 && isValidRange(range) ? ((range.endMs - range.startMs) / plotWidth) * SNAP_PX : 0
	);
	const paths = $derived(
		valid
			? pens.map((p, i) => {
					const s = drawable.series[p.id];
					const eff = drawable.effective;
					if (!s || !eff || isBitBand(p)) return '';
					const ys = linearScale(domains[i], [analogHeight, 0]);
					if (s.kind === 'samples')
						return samplesPath(s.bins, s.binMs, xScale, ys, { step: !!p.bit });
					return envelopePath(s.bins, s.binMs, xScale, ys, {
						startMs: eff.startMs,
						endMs: eff.endMs
					});
				})
			: []
	);
	// マーカーは線と同じ区間・範囲で、ペンごとに 1 本の path（形は `core/style.ts`）。
	const markerPaths = $derived(
		valid
			? pens.map((p, i) => {
					const kind = resolveMarkerKind(p.marker);
					const s = drawable.series[p.id];
					const eff = drawable.effective;
					if (kind === 'none' || !s || !eff || isBitBand(p)) return '';
					const size = resolveMarkerSize(p.markerSize);
					const ys = linearScale(domains[i], [analogHeight, 0]);
					const plot = { width: plotWidth, height: analogHeight };
					const pts =
						s.kind === 'samples'
							? samplesMarkerPoints(s.bins, xScale, ys, eff, size, plot)
							: markerPoints(
									s.bins,
									s.binMs,
									xScale,
									ys,
									{ startMs: eff.startMs, endMs: eff.endMs },
									size,
									plot
								);
					return markerPath(pts, kind, size);
				})
			: []
	);
	const limitLayouts = $derived(
		valid
			? pens.map((p, i) =>
					isBitBand(p) ? { lines: [], rects: [] } : limitLayout(p.limits, domains[i], analogHeight)
				)
			: []
	);
	const bandRectList = $derived(valid ? bandLayout(bands, pens, domains, analogHeight) : []);
	const timeLayout = $derived(
		valid
			? timeBandLayout(timeBands, pens, range, plotWidth, bitLayout.bands, analogHeight)
			: { background: [], bitOverlays: [], lanes: [] }
	);
	const timeMarkLines = $derived(valid ? timeMarkLayout(timeMarks, pens, range, plotWidth) : []);
	// bit の帯: 位置と塗り。
	const bitBandViews = $derived(
		valid
			? bitLayout.bands.map((slot) => {
					const s = drawable.series[pens[slot.penIndex].id];
					const eff = drawable.effective;
					return {
						...slot,
						pen: pens[slot.penIndex],
						spans: s && eff ? bitSpans(s.bins, s.binMs, xScale, eff, s.kind) : [],
						missing: eff
							? bitMissingSpans(s?.bins ?? emptyBins, s?.binMs ?? 0, xScale, eff, s?.kind)
							: []
					};
				})
			: []
	);
	const xGrid = $derived(valid ? timeGrid(range, plotWidth, { stepMs: timeStepMs }) : null);

	let lastGridKey = '';
	$effect(() => {
		const g = xGrid;
		if (!g) {
			lastGridKey = '';
			return;
		}
		const key = `${g.stepMs}|${g.labelStepMs}|${g.requestedStepMs}|${g.fallback}`;
		if (key === lastGridKey) return;
		lastGridKey = key;
		onTimeGrid?.({
			stepMs: g.stepMs,
			labelStepMs: g.labelStepMs,
			requestedStepMs: g.requestedStepMs,
			fallback: g.fallback
		});
	});
	const yTickCount = $derived(Math.max(2, Math.floor(analogHeight / 40)));

	function axisTicks(index: number | null): { v: number; y: number }[] {
		if (index === null || !valid) return [];
		const [lo, hi] = domains[index];
		const y = linearScale([lo, hi], [analogHeight, 0]);
		return axisTickValues(pens[index], [lo, hi], yTickCount).map((v) => ({ v, y: y(v) }));
	}
	const leftTicks = $derived(axisTicks(owners.left));
	const rightTicks = $derived(axisTicks(owners.right));
	const gridTicks = $derived(owners.left !== null ? leftTicks : rightTicks);
	/** 縦軸の目盛りの文字。持ち主が bit のペン（段差）のときは 0・1 を False・True と出す。 */
	function tickText(index: number | null, v: number): string {
		if (index !== null && pens[index].bit) {
			if (v === 0) return 'False';
			if (v === 1) return 'True';
		}
		return formatValue(v);
	}

	const hasData = $derived(pens.some((_, i) => hasFiniteValue(extentBins[i])));
	const readout = $derived(
		cursorMs !== null
			? cursorReadout(pens, drawable.series, cursorMs, drawable.effective, snapMs)
			: null
	);
	const cursorX = $derived(cursorMs !== null && valid ? xScale(cursorMs) : null);
	const readoutA = $derived(
		fixed.a !== null
			? cursorReadout(pens, drawable.series, fixed.a, drawable.effective, snapMs)
			: null
	);
	const readoutB = $derived(
		fixed.b !== null
			? cursorReadout(pens, drawable.series, fixed.b, drawable.effective, snapMs)
			: null
	);
	/** 表示範囲の中にある固定カーソルの x（外は null で線を描かない）。 */
	function fixedX(t: number | null): number | null {
		if (t === null || !valid || t < range.startMs || t > range.endMs) return null;
		return xScale(t);
	}
	const fixedAX = $derived(fixedX(fixed.a));
	const fixedBX = $derived(fixedX(fixed.b));

	const pad2 = (n: number) => String(n).padStart(2, '0');
	// withSeconds: カーソルは横軸の秒の目盛りと照合できるよう秒まで出す（範囲の要約は分まで）。
	function formatDateTime(tMs: number, withSeconds = false): string {
		const d = new Date(tMs);
		const base = `${d.getFullYear()}/${pad2(d.getMonth() + 1)}/${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
		return withSeconds ? `${base}:${pad2(d.getSeconds())}` : base;
	}
	function rangeText(pen: TrendPen, d: YDomain): string {
		if (pen.bit) return BIT_RANGE_TEXT;
		const unit = pen.unit ? ` ${pen.unit}` : '';
		return `${formatValue(d[0], pen.decimals)}〜${formatValue(d[1], pen.decimals)}${unit}`;
	}
	/** 右の列の A・B・差は 1 行に詰めるので、単位を外す（同じ項目の現在値・範囲に出ている）。 */
	function withoutUnit(pen: TrendPen, text: string): string {
		const tail = pen.unit ? ` ${pen.unit}` : '';
		return tail && text.endsWith(tail) ? text.slice(0, -tail.length) : text;
	}
	function shortObservationTime(tMs: number, cursor: number | null): string {
		const full = formatObservationTime(tMs);
		const day = formatDateTime(tMs).slice(0, 11);
		return cursor !== null && formatDateTime(cursor).startsWith(day)
			? full.slice(day.length)
			: full;
	}
	function limitsText(p: TrendPen): string {
		const ls = (p.limits ?? []).filter((l) => Number.isFinite(l.value));
		return ls.length > 0
			? `（管理線 ${ls.map((l) => `${l.label} ${formatValue(l.value, p.decimals)}`).join('・')}）`
			: '';
	}
	const summary = $derived(
		isValidRange(range)
			? `${formatDateTime(range.startMs)}〜${formatDateTime(range.endMs)}。ペン ${pens.length} 本` +
					(pens.length > 0
						? `: ${pens.map((p, i) => `${p.label}（${rangeText(p, domains[i])}）${limitsText(p)}`).join('、')}。`
						: '。') +
					(onRangeChange
						? '左右の矢印キーで移動、+ と - で拡大・縮小、Ctrl+ホイールで拡大・縮小、Shift+ホイールかドラッグで移動。'
						: '') +
					'クリックでカーソル A・B を置く（3 回目からは近い方を移す）、Esc でカーソルを消す。' +
					timeSummaryText((timeBands ?? []).length, (timeMarks ?? []).length)
			: '表示範囲が不正です。'
	);

	const now = () => nowMs ?? Date.now();

	function emit(next: TimeRange) {
		if (!onRangeChange) return;
		if (next.startMs === range.startMs && next.endMs === range.endMs) return;
		onRangeChange(next);
	}
	/** 拡大・縮小の後、今を越えた分を戻す。 */
	function zoomAt(factor: number, anchorMs: number) {
		emit(panRange(zoomRange(range, factor, anchorMs), 0, now()));
	}
	function panBy(fraction: number) {
		emit(panRange(range, (range.endMs - range.startMs) * fraction, now()));
	}

	/** クライアント座標の x → 描画域の中の px（範囲外も返す）。 */
	function plotX(clientX: number): number | null {
		if (!plotEl || plotWidth <= 0) return null;
		return clientX - plotEl.getBoundingClientRect().left - marginLeft;
	}
	function plotY(clientY: number): number | null {
		if (!plotEl || plotHeight <= 0) return null;
		return clientY - plotEl.getBoundingClientRect().top - MARGIN_TOP;
	}
	function inPlotArea(clientX: number, clientY: number): boolean {
		const px = plotX(clientX);
		const py = plotY(clientY);
		return px !== null && py !== null && px >= 0 && px <= plotWidth && py >= 0 && py <= plotHeight;
	}
	function timeAt(clientX: number): number | null {
		const px = plotX(clientX);
		if (px === null || !isValidRange(range)) return null;
		return range.startMs + (px / plotWidth) * (range.endMs - range.startMs);
	}

	function onpointermove(e: PointerEvent) {
		const px = plotX(e.clientX);
		if (drag && drag.pointerId === e.pointerId && plotWidth > 0) {
			if (!drag.moved && Math.hypot(e.clientX - drag.x0, e.clientY - drag.y0) >= CLICK_SLOP)
				drag.moved = true;
			const w = drag.range0.endMs - drag.range0.startMs;
			if (drag.moved && onRangeChange)
				emit(panRange(drag.range0, (-(e.clientX - drag.x0) / plotWidth) * w, now()));
		}
		if (px !== null && px >= 0 && px <= plotWidth) cursorMs = timeAt(e.clientX);
		else if (!drag) cursorMs = null;
	}
	function overlayY(index: number, value: number | null) {
		const band = bitLayout.bands.find((b) => b.penIndex === index);
		if (band) return band.y + band.height / 2;
		if (value === null || !domains[index]) return 0;
		return linearScale(domains[index], [analogHeight, 0])(value);
	}

	function pick(t: number) {
		const ms = Math.min(Math.round(t), Math.ceil(range.endMs) - 1);
		// 包絡の幅がある場合、1 値と誤認させないよう高さだけを未指定にする。
		const values = cursorReadout(pens, drawable.series, ms, drawable.effective, snapMs).map((v) =>
			v.min === v.max ? v.min : null
		);
		onPickTime?.(ms, values);
	}

	function onpointerdown(e: PointerEvent) {
		if ((e.target as Element).closest('.bi-trend__overlay')) return;
		if (e.button !== 0 || !isValidRange(range)) return;
		drag = {
			pointerId: e.pointerId,
			x0: e.clientX,
			y0: e.clientY,
			range0: range,
			moved: false,
			inPlot: inPlotArea(e.clientX, e.clientY)
		};
		(e.currentTarget as Element).setPointerCapture?.(e.pointerId);
	}
	function place(tMs: number) {
		const r = placeCursor(fixed, tMs);
		fixed = r.state;
		announce = `カーソル ${r.placed === 'a' ? 'A' : 'B'} ${formatDateTime(tMs, true)}`;
	}
	function onpointerup(e: PointerEvent) {
		const click =
			drag !== null &&
			drag.pointerId === e.pointerId &&
			!drag.moved &&
			Math.hypot(e.clientX - drag.x0, e.clientY - drag.y0) < CLICK_SLOP;
		const downInPlot = drag?.inPlot ?? false;
		endDrag(e);
		if (!click || !downInPlot || !inPlotArea(e.clientX, e.clientY)) return;
		const t = timeAt(e.clientX);
		if (t === null) return;
		if (onPickTime) pick(t);
		else place(t);
	}
	function endDrag(e: PointerEvent) {
		if (!drag || drag.pointerId !== e.pointerId) return;
		drag = null;
		const el = e.currentTarget as Element;
		if (el.hasPointerCapture?.(e.pointerId)) el.releasePointerCapture(e.pointerId);
	}
	function onpointerleave() {
		if (!drag) cursorMs = null;
	}

	function onkeydown(e: KeyboardEvent) {
		if (e.target !== e.currentTarget) return;
		if (e.key === 'Enter' && onPickTime && valid) {
			e.preventDefault();
			pick((range.startMs + range.endMs) / 2);
			return;
		}
		if (e.key === 'Escape') {
			if (cursorMs !== null || fixed.a !== null || fixed.b !== null) {
				if (fixed.a !== null || fixed.b !== null) announce = 'カーソルを消しました';
				cursorMs = null;
				fixed = { a: null, b: null };
				e.preventDefault();
			}
			return;
		}
		if (!onRangeChange || !isValidRange(range)) return;
		const center = (range.startMs + range.endMs) / 2;
		if (e.key === 'ArrowLeft') panBy(-PAN_STEP);
		else if (e.key === 'ArrowRight') panBy(PAN_STEP);
		else if (e.key === '+' || e.key === '=') zoomAt(ZOOM_IN, center);
		else if (e.key === '-' || e.key === '_') zoomAt(1 / ZOOM_IN, center);
		else return;
		e.preventDefault();
	}

	// ホイールは preventDefault が要るので、非 passive で自分で登録する。
	$effect(() => {
		const el = plotEl;
		if (!el) return;
		const onwheel = (e: WheelEvent) => {
			if (!onRangeChange || !isValidRange(range)) return;
			if (e.ctrlKey || e.metaKey) {
				if (e.deltaY === 0) return;
				e.preventDefault();
				const anchor = timeAt(e.clientX) ?? (range.startMs + range.endMs) / 2;
				zoomAt(e.deltaY > 0 ? 1 / ZOOM_IN : ZOOM_IN, anchor);
			} else if (e.shiftKey) {
				// Shift+ホイールは、ブラウザによって deltaX に載る。
				const d = e.deltaX !== 0 ? e.deltaX : e.deltaY;
				if (d === 0) return;
				e.preventDefault();
				panBy(Math.sign(d) * PAN_STEP);
			}
		};
		el.addEventListener('wheel', onwheel, { passive: false });
		return () => el.removeEventListener('wheel', onwheel);
	});
</script>

<div class="bi-trend" class:bi-trend--side={side} class:bi-trend--fill={filling}>
	<div class="bi-trend__layout">
		<!-- 図は独自のキー操作（← → + - Esc）を持つので role="application" にして
	     フォーカスを受ける。Svelte は application を操作できない役割と数えるので、
	     その 2 つの警告だけを止める。 -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
		<div
			class="bi-trend__plot"
			class:bi-trend__plot--interactive={!!onRangeChange}
			bind:this={plotEl}
			bind:clientWidth={outerWidth}
			bind:clientHeight={outerHeight}
			style:height={filling ? undefined : `${height}px`}
			style:min-height={filling ? `${height}px` : undefined}
			role="application"
			aria-roledescription="トレンド"
			aria-label={label}
			aria-describedby="{uid}-summary"
			tabindex="0"
			{onkeydown}
			{onpointermove}
			{onpointerdown}
			{onpointerup}
			onpointercancel={endDrag}
			{onpointerleave}
		>
			<svg width={outerWidth} height={chartHeight} aria-hidden="true" focusable="false">
				<defs>
					<clipPath id="{uid}-clip">
						<rect x="0" y="0" width={plotWidth} height={plotHeight} />
					</clipPath>
					<pattern
						id="{uid}-missing"
						width="6"
						height="6"
						patternUnits="userSpaceOnUse"
						patternTransform="rotate(45)"
					>
						<line class="bi-trend__missing-line" x1="0" y1="0" x2="0" y2="6" />
					</pattern>
					<clipPath id="{uid}-eff-clip">
						<rect x={lineClip?.x ?? 0} y="0" width={lineClip?.width ?? 0} height={plotHeight} />
					</clipPath>
					<clipPath id="{uid}-analog-clip">
						<rect x="0" y="0" width={plotWidth} height={analogHeight} />
					</clipPath>
					{#each limitLayouts as lay, i (pens[i].id)}
						{#each lay.rects as r, j (j)}
							<clipPath id="{uid}-lim-{i}-{j}">
								<rect x="0" y={r.y} width={plotWidth} height={r.height} />
							</clipPath>
						{/each}
					{/each}
				</defs>
				<g transform="translate({marginLeft},{MARGIN_TOP})">
					{#each gridTicks as t (t.v)}
						<line class="bi-trend__grid" x1="0" x2={plotWidth} y1={t.y} y2={t.y} />
					{/each}
					{#each xGrid?.lines ?? [] as tMs (tMs)}
						<line class="bi-trend__grid" x1={xScale(tMs)} x2={xScale(tMs)} y1="0" y2={plotHeight} />
					{/each}
					{#each xGrid?.ticks ?? [] as t (t.tMs)}
						<text class="bi-trend__tick" x={xScale(t.tMs)} y={plotHeight + 16} text-anchor="middle">
							{t.label}
						</text>
					{/each}
					<rect class="bi-trend__frame" x="0" y="0" width={plotWidth} height={plotHeight} />

					{#if owners.left !== null}
						{#each leftTicks as t (t.v)}
							<text
								class="bi-trend__tick"
								x="-6"
								y={t.y}
								text-anchor="end"
								dominant-baseline="middle"
							>
								{tickText(owners.left, t.v)}
							</text>
						{/each}
					{/if}
					{#if owners.right !== null}
						{#each rightTicks as t (t.v)}
							<text
								class="bi-trend__tick"
								x={plotWidth + 6}
								y={t.y}
								text-anchor="start"
								dominant-baseline="middle"
							>
								{tickText(owners.right, t.v)}
							</text>
						{/each}
					{/if}

					<g clip-path="url(#{uid}-clip)">
						{#each timeLayout.background as b, i (i)}
							<rect
								x={b.x}
								y="0"
								width={b.width}
								height={plotHeight}
								fill={b.colorVar}
								fill-opacity="0.15"
							>
								<title>{b.label}</title>
							</rect>
						{/each}
						<g clip-path="url(#{uid}-analog-clip)">
							{#each bandRectList as b, i (i)}
								<rect
									class="bi-trend__band"
									x="0"
									y={b.y}
									width={plotWidth}
									height={b.height}
									fill={b.colorVar}
								>
									<title>{b.label}</title>
								</rect>
							{/each}
						</g>
						{#each bitBandViews as bb (bb.pen.id)}
							<rect class="bi-trend__bit-bg" x="0" y={bb.y} width={plotWidth} height={bb.height} />
							{#each bb.missing as ms, j (j)}
								<rect
									class="bi-trend__missing"
									x={ms.x}
									y={bb.y}
									width={ms.width}
									height={bb.height}
									fill="url(#{uid}-missing)"
								>
									<title>記録なし</title>
								</rect>
							{/each}
							{#each bb.spans as sp, j (j)}
								<rect
									x={sp.x}
									y={bb.y}
									width={sp.width}
									height={bb.height}
									fill={penColor(bb.pen)}
									opacity={sp.state === 'true' ? 1 : 0.4}
								/>
							{/each}
							{#if bb.showLabel}
								<text
									class="bi-trend__bit-label"
									x="4"
									y={bb.y + bb.height / 2}
									dominant-baseline="middle"
								>
									{bb.pen.label}
								</text>
							{/if}
						{/each}
						{#each timeLayout.bitOverlays as b, i (i)}
							<rect
								x={b.x}
								y={b.y}
								width={b.width}
								height={b.height}
								fill={b.colorVar}
								fill-opacity="0.35"
							>
								<title>{b.label}</title>
							</rect>
						{/each}
						<g clip-path="url(#{uid}-analog-clip)">
							{#each limitLayouts as lay, i (pens[i].id)}
								{#each lay.lines as l, j (j)}
									<line
										class="bi-trend__limit"
										x1="0"
										x2={plotWidth}
										y1={l.y}
										y2={l.y}
										stroke={l.colorVar}
									>
										<title>{l.label}</title>
									</line>
									<text
										class="bi-trend__limit-label"
										x={plotWidth - 4}
										y={limitLabelY(l.y)}
										text-anchor="end"
										fill={l.colorVar}
									>
										{l.label}
									</text>
								{/each}
							{/each}
							{#each pens as pen, i (pen.id)}
								{#if paths[i] && resolveLineStyle(pen.lineStyle) !== 'none'}
									<path
										class="bi-trend__line"
										d={paths[i]}
										clip-path="url(#{uid}-eff-clip)"
										stroke={penColor(pen)}
										stroke-width={resolveLineWidth(pen.lineWidth)}
										stroke-dasharray={dashArray(pen.lineStyle, pen.lineWidth) ?? undefined}
									/>
								{/if}
								{#if markerPaths[i]}
									<path class="bi-trend__marker" d={markerPaths[i]} fill={penColor(pen)} />
								{/if}
								{#each limitLayouts[i]?.rects ?? [] as r, j (j)}
									<g clip-path="url(#{uid}-lim-{i}-{j})">
										{#if paths[i] && resolveLineStyle(pen.lineStyle) !== 'none'}
											<path
												class="bi-trend__line"
												d={paths[i]}
												clip-path="url(#{uid}-eff-clip)"
												stroke={r.colorVar}
												stroke-width={resolveLineWidth(pen.lineWidth)}
												stroke-dasharray={dashArray(pen.lineStyle, pen.lineWidth) ?? undefined}
											/>
										{/if}
										{#if markerPaths[i]}
											<path class="bi-trend__marker" d={markerPaths[i]} fill={r.colorVar} />
										{/if}
									</g>
								{/each}
							{/each}
						</g>
						{#each timeLayout.lanes as b, i (i)}
							<rect
								x={b.x}
								y={b.y}
								width={b.width}
								height={b.height}
								fill={b.colorVar}
								fill-opacity="0.35"
							>
								<title>{b.label}</title>
							</rect>
						{/each}
						{#each timeMarkLines as m, i (i)}
							<line
								x1={m.x}
								x2={m.x}
								y1="0"
								y2={plotHeight}
								stroke={m.colorVar}
								stroke-dasharray="3 3"
							>
								<title>{m.label}</title>
							</line>
							{#if m.showLabel}
								<text
									class="bi-trend__limit-label"
									x={m.labelSide === 'left' ? m.x - 3 : m.x + 3}
									y="10"
									text-anchor={m.labelSide === 'left' ? 'end' : 'start'}
									fill={m.colorVar}
								>
									<title>{m.label}</title>{m.label}
								</text>
							{/if}
						{/each}
						{#if cursorX !== null}
							<line class="bi-trend__cursor" x1={cursorX} x2={cursorX} y1="0" y2={plotHeight} />
						{/if}
						{#each [{ name: 'A', x: fixedAX }, { name: 'B', x: fixedBX }] as c (c.name)}
							{#if c.x !== null}
								<line
									class="bi-trend__fixed"
									x1={c.x}
									x2={c.x}
									y1="0"
									y2={plotHeight}
									data-cursor={c.name}
								/>
								<text
									class="bi-trend__fixed-name"
									x={c.x > plotWidth - 14 ? c.x - 3 : c.x + 3}
									text-anchor={c.x > plotWidth - 14 ? 'end' : 'start'}
									y="10"
								>
									{c.name}
								</text>
							{/if}
						{/each}
					</g>

					{#if loading || (!hasData && valid)}
						<text
							class="bi-trend__message"
							x={plotWidth / 2}
							y={plotHeight / 2}
							text-anchor="middle"
							dominant-baseline="middle"
						>
							{loading ? '読み込み中…' : emptyMessage}
						</text>
					{/if}
				</g>
			</svg>
			{#if plotOverlay && valid}
				<div
					class="bi-trend__overlay"
					style:left="{marginLeft}px"
					style:top="{MARGIN_TOP}px"
					style:width="{plotWidth}px"
					style:height="{plotHeight}px"
				>
					{@render plotOverlay(plotWidth, plotHeight, overlayY)}
				</div>
			{/if}
		</div>

		{#if side || pens.length > 0 || cursorMs !== null || fixed.a !== null || fixed.b !== null}
			<div class="bi-trend__side">
				<div class="bi-trend__side-inner">
					{#if side}
						<div class="bi-trend__side-times">
							<div class="bi-trend__side-header">
								{#if legendValue}<p class="bi-trend__side-title">{legendValueLabel}</p>{/if}
								<p class="bi-trend__cursor-time bi-trend__cursor-time--hover">
									{#if cursorMs !== null}カーソル {formatDateTime(cursorMs, true)}{/if}
								</p>
							</div>
							{#if fixed.a !== null}
								<p class="bi-trend__cursor-time">A {formatDateTime(fixed.a, true)}</p>
							{/if}
							{#if fixed.b !== null}
								<p class="bi-trend__cursor-time">B {formatDateTime(fixed.b, true)}</p>
							{/if}
							{#if fixed.a !== null && fixed.b !== null}
								<p class="bi-trend__cursor-time">Δt {formatDuration(fixed.b - fixed.a)}</p>
							{/if}
						</div>
					{/if}
					{#if pens.length > 0}
						<ul class="bi-trend__legend" aria-label={legendLabel}>
							{#each pens as pen, i (pen.id)}
								<li class="bi-trend__legend-item">
									{#if onPenSelect}
										<button
											type="button"
											class="bi-trend__legend-button"
											aria-pressed={selectedPenId === pen.id}
											onclick={() => onPenSelect(pen.id)}
										>
											{#if side}{@render sideBody(pen, i)}{:else}{@render legendBody(pen, i)}{/if}
										</button>
									{:else if side}
										{@render sideBody(pen, i)}
									{:else}
										{@render legendBody(pen, i)}
									{/if}
								</li>
							{/each}
						</ul>
					{/if}
					{#if !side}
						{#if cursorMs !== null}
							<p class="bi-trend__cursor-time">{formatDateTime(cursorMs, true)}</p>
						{/if}
						{#if fixed.a !== null || fixed.b !== null}
							<p class="bi-trend__cursor-time">
								{#if fixed.a !== null}A {formatDateTime(fixed.a, true)}{/if}
								{#if fixed.b !== null}
									B {formatDateTime(fixed.b, true)}{/if}
								{#if fixed.a !== null && fixed.b !== null}
									Δt {formatDuration(fixed.b - fixed.a)}{/if}
							</p>
						{/if}
					{/if}
				</div>
			</div>
		{/if}
	</div>

	<p id="{uid}-summary" class="bi-trend__sr">{label}。{summary}</p>
	<p class="bi-trend__sr" aria-live="polite">{loading ? '読み込み中' : ''}</p>
	<p class="bi-trend__sr" aria-live="polite">{announce}</p>
</div>

{#snippet sideBody(pen: TrendPen, i: number)}
	<span class="bi-trend__side-head">
		<TrendPenSwatch {pen} />
		<span class="bi-trend__side-name" title={pen.label}>{pen.label}</span>
		{#if pen.axis === 'right'}<span class="bi-trend__muted">（右軸）</span>{/if}
	</span>
	<!-- 左は縦軸の範囲（現在値があるときは、カーソルを置いている間はカーソルの値）。右は現在値
	     （無ければカーソルの値）。左は 2 行ぶんの高さを常に取り、置くたびに高さが変わらないように。 -->
	<span class="bi-trend__side-main">
		{#if legendValue && readout}
			<span class="bi-trend__side-left" title={readout[i].text}>
				<span class="bi-trend__muted">カーソル</span>
				<span class="bi-trend__value">{readout[i].text}</span>
				{@render sideObsTime(readout[i], cursorMs)}
			</span>
		{:else}
			<span class="bi-trend__side-left bi-trend__muted" title={rangeText(pen, domains[i])}>
				{rangeText(pen, domains[i])}
			</span>
		{/if}
		{#if legendValue}
			<span class="bi-trend__current">{@render legendValue(pen, i)}</span>
		{:else if readout}
			<span class="bi-trend__side-right bi-trend__value">
				{readout[i].text}
				{@render sideObsTime(readout[i], cursorMs)}
			</span>
		{/if}
	</span>
	{#if readoutA || readoutB}
		<span class="bi-trend__side-fixed">
			{#if readoutA}
				<span class="bi-trend__value">
					A {withoutUnit(pen, readoutA[i].text)}
					{@render sideObsTime(readoutA[i], fixed.a)}
				</span>
			{/if}
			{#if readoutB}
				<span class="bi-trend__value">
					B {withoutUnit(pen, readoutB[i].text)}
					{@render sideObsTime(readoutB[i], fixed.b)}
				</span>
			{/if}
			{#if readoutA && readoutB}
				<span class="bi-trend__value">
					差 {withoutUnit(pen, cursorDiff(pen, readoutA[i], readoutB[i]))}
				</span>
			{/if}
		</span>
	{/if}
	{#if legendBadge}{@render legendBadge(pen)}{/if}
{/snippet}

{#snippet obsTime(v: CursorValue)}
	{#if typeof v.tMs === 'number'}<small class="bi-trend__muted">
			({formatObservationTime(v.tMs)})
		</small>{/if}
{/snippet}

<!-- 右の列は幅が狭いので、観測がカーソルと同じ日なら時刻だけを出す。 -->
{#snippet sideObsTime(v: CursorValue, cursor: number | null)}
	{#if typeof v.tMs === 'number'}<small class="bi-trend__muted bi-trend__obs">
			({shortObservationTime(v.tMs, cursor)})
		</small>{/if}
{/snippet}

{#snippet legendBody(pen: TrendPen, i: number)}
	<TrendPenSwatch {pen} />
	<span class="bi-trend__legend-label">{pen.label}</span>
	{#if pen.axis === 'right'}<span class="bi-trend__muted">（右軸）</span>{/if}
	<span class="bi-trend__muted">{rangeText(pen, domains[i])}</span>
	{#if readout}
		<span class="bi-trend__value">{readout[i].text}{@render obsTime(readout[i])}</span>
	{/if}
	{#if readoutA}<span class="bi-trend__value">
			A {readoutA[i].text}{@render obsTime(readoutA[i])}
		</span>{/if}
	{#if readoutB}<span class="bi-trend__value">
			B {readoutB[i].text}{@render obsTime(readoutB[i])}
		</span>{/if}
	{#if readoutA && readoutB}
		<span class="bi-trend__value">差 {cursorDiff(pen, readoutA[i], readoutB[i])}</span>
	{/if}
	{#if legendBadge}{@render legendBadge(pen)}{/if}
{/snippet}

<style>
	.bi-trend {
		display: flex;
		flex-direction: column;
		gap: var(--banto-space-1);
		color: var(--banto-text);
		min-width: 0;
	}
	.bi-trend__plot {
		position: relative;
		width: 100%;
		background: var(--banto-surface);
		touch-action: pan-y;
		user-select: none;
	}
	.bi-trend__overlay {
		position: absolute;
		pointer-events: none;
	}
	.bi-trend__plot--interactive {
		cursor: grab;
	}
	.bi-trend__plot:focus-visible {
		outline: none;
		box-shadow: var(--banto-focus-ring);
	}
	svg {
		display: block;
		overflow: visible;
	}
	.bi-trend__grid {
		stroke: var(--banto-chart-grid);
		stroke-width: 1;
	}
	.bi-trend__frame {
		fill: none;
		stroke: var(--banto-chart-axis);
		stroke-width: 1;
	}
	.bi-trend__tick {
		fill: var(--banto-text-muted);
		font-size: var(--banto-font-size-xs);
	}
	.bi-trend__line {
		fill: none;
		stroke-linejoin: round;
		stroke-linecap: round;
		vector-effect: non-scaling-stroke;
	}
	.bi-trend__marker {
		stroke: none;
	}
	.bi-trend__limit {
		stroke-width: 1;
		stroke-dasharray: 6 3;
		vector-effect: non-scaling-stroke;
	}
	.bi-trend__limit-label {
		font-size: var(--banto-font-size-xs);
	}
	.bi-trend__bit-bg {
		fill: none;
		stroke: var(--banto-chart-grid);
		stroke-width: 1;
	}
	.bi-trend__missing-line {
		stroke: var(--banto-chart-grid);
		stroke-width: 1.5;
	}
	.bi-trend__bit-label {
		fill: var(--banto-text-muted);
		font-size: var(--banto-font-size-xs);
	}
	.bi-trend__band {
		opacity: 0.12;
	}
	.bi-trend__cursor {
		stroke: var(--banto-text-muted);
		stroke-width: 1;
		stroke-dasharray: 4 3;
	}
	.bi-trend__fixed {
		stroke: var(--banto-text);
		stroke-width: 1.5;
	}
	.bi-trend__fixed-name {
		fill: var(--banto-text);
		font-size: var(--banto-font-size-xs);
		font-weight: 600;
	}
	.bi-trend__message {
		fill: var(--banto-text-muted);
		font-size: var(--banto-font-size-sm);
	}
	.bi-trend__legend {
		display: flex;
		flex-wrap: wrap;
		gap: var(--banto-space-1) var(--banto-space-2);
		margin: 0;
		padding: 0;
		list-style: none;
		font-size: var(--banto-font-size-sm);
	}
	.bi-trend__legend-item {
		display: inline-flex;
		align-items: center;
		gap: var(--banto-space-1);
	}
	.bi-trend__legend-button {
		display: inline-flex;
		align-items: center;
		gap: var(--banto-space-1);
		padding: 0.1rem 0.4rem;
		border: 1px solid var(--banto-border);
		border-radius: var(--banto-radius);
		background: transparent;
		color: var(--banto-text-muted);
		font: inherit;
		cursor: pointer;
	}
	.bi-trend__legend-button[aria-pressed='true'] {
		border-color: var(--banto-text);
		color: var(--banto-text);
	}
	.bi-trend__legend-button:focus-visible {
		outline: none;
		box-shadow: var(--banto-focus-ring);
	}
	.bi-trend__muted,
	.bi-trend__cursor-time {
		color: var(--banto-text-muted);
	}
	.bi-trend__cursor-time {
		margin: 0;
		font-size: var(--banto-font-size-xs);
	}
	.bi-trend__value {
		font-variant-numeric: tabular-nums;
	}
	/* 既定（下の凡例）では包みは無いのと同じ。 */
	.bi-trend__layout,
	.bi-trend__side,
	.bi-trend__side-inner {
		display: contents;
	}
	/* 高さ合わせ: 描画域の大きさは中身に依存させない（svg を流れから外す。伸び続けないように）。 */
	.bi-trend--fill {
		flex: 1 0 auto;
	}
	.bi-trend--fill .bi-trend__layout {
		display: flex;
		flex-direction: column;
		flex: 1 0 auto;
		gap: var(--banto-space-1);
	}
	.bi-trend--fill .bi-trend__plot {
		flex: 1 0 auto;
	}
	.bi-trend--fill .bi-trend__plot > svg {
		position: absolute;
		top: 0;
		left: 0;
	}
	.bi-trend--side {
		container-type: inline-size;
	}
	.bi-trend--side .bi-trend__layout {
		display: flex;
		flex-direction: row;
		gap: var(--banto-space-2);
	}
	.bi-trend--side .bi-trend__plot {
		flex: 1 1 0;
		width: auto;
		min-width: 0;
	}
	/* 列の中身は高さに数えない（多いときは列の中でスクロールする）。 */
	.bi-trend--side .bi-trend__side {
		display: block;
		position: relative;
		flex: 0 0 16rem;
	}
	.bi-trend--side .bi-trend__side-inner {
		display: flex;
		flex-direction: column;
		gap: var(--banto-space-1);
		position: absolute;
		inset: 0;
	}
	.bi-trend--side .bi-trend__legend {
		/* 中の読み上げ用の隠し文字（absolute）も、この箱の中でスクロールさせる。 */
		position: relative;
		flex: 0 1 auto;
		flex-direction: column;
		flex-wrap: nowrap;
		gap: 0;
		min-height: 0;
		overflow-y: auto;
		scrollbar-gutter: stable;
		padding: 0 2px;
	}
	.bi-trend--side .bi-trend__legend-item,
	.bi-trend--side .bi-trend__legend-button {
		display: flex;
		flex-direction: column;
		align-items: stretch;
		flex: 0 0 auto;
		gap: 0;
		min-width: 0;
		text-align: left;
	}
	.bi-trend--side .bi-trend__legend-item {
		border-bottom: 1px solid var(--banto-border);
		padding: 1px 0;
	}
	/* 見出しと項目の左端をそろえる（列の余白と同じ）。 */
	.bi-trend__side-times {
		padding: 0 2px;
	}
	.bi-trend__side-times p {
		margin: 0;
	}
	.bi-trend__side-header {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		column-gap: var(--banto-space-1);
		font-size: var(--banto-font-size-sm);
		line-height: 1.4;
		min-height: 1.4em;
	}
	.bi-trend__side-title {
		font-weight: 600;
	}
	.bi-trend__side-header .bi-trend__cursor-time {
		margin-left: auto;
	}
	.bi-trend__side-head,
	.bi-trend__side-main,
	.bi-trend__side-fixed {
		display: flex;
		align-items: center;
		column-gap: var(--banto-space-1);
		min-width: 0;
	}
	.bi-trend__side-head {
		line-height: 1.3;
	}
	.bi-trend__side-main,
	.bi-trend__side-fixed {
		flex-wrap: wrap;
	}
	.bi-trend__side-fixed {
		align-items: baseline;
		column-gap: 0.75rem;
		font-size: var(--banto-font-size-xs);
		line-height: 1.3;
	}
	.bi-trend__side-name {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	/* 2 行まで折り返し、それより長ければ省略（全文は title）。右の値を押しのけない。 */
	.bi-trend__side-left,
	.bi-trend__side-right {
		display: -webkit-box;
		-webkit-box-orient: vertical;
		-webkit-line-clamp: 2;
		line-clamp: 2;
		overflow: hidden;
		overflow-wrap: anywhere;
		font-size: var(--banto-font-size-xs);
		line-height: 1.25;
	}
	.bi-trend__side-left {
		flex: 1 1 0;
		min-width: 5.5rem;
		/* 値があっても無くても 2 行ぶん（現在値の無い使い方でも高さが変わらないように）。 */
		height: 2.5em;
		align-content: center;
	}
	.bi-trend__side-right {
		flex: 0 1 auto;
		max-width: 58%;
		margin-left: auto;
		text-align: right;
	}
	.bi-trend__obs {
		white-space: nowrap;
	}
	/* 利用側の中身を 2 行目の並びにそのまま入れる（注記や導線だけが次の行に下りられるように）。 */
	.bi-trend__current {
		display: contents;
	}
	@container (max-width: 699px) {
		.bi-trend--side .bi-trend__layout {
			flex-direction: column;
		}
		.bi-trend--side .bi-trend__plot {
			flex: 0 0 auto;
			width: 100%;
		}
		.bi-trend--side.bi-trend--fill .bi-trend__plot {
			flex: 1 0 auto;
		}
		.bi-trend--side .bi-trend__side {
			flex: 0 0 auto;
		}
		.bi-trend--side .bi-trend__side-inner {
			position: static;
		}
		.bi-trend--side .bi-trend__legend {
			flex-direction: row;
			flex-wrap: wrap;
			overflow: visible;
		}
		.bi-trend--side .bi-trend__legend-item {
			flex: 1 1 13rem;
		}
	}
	@media print {
		.bi-trend__current {
			display: none;
		}
	}
	.bi-trend__sr {
		position: absolute;
		width: 1px;
		height: 1px;
		margin: -1px;
		padding: 0;
		overflow: hidden;
		clip: rect(0 0 0 0);
		white-space: nowrap;
		border: 0;
	}
</style>
