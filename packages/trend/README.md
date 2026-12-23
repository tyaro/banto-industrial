# @banto-industrial/trend

記録計のトレンドの共通部品（時刻の軸・ペンごとの縦軸・MIN/MAX の包絡・カーソル）。ChronoGazer と temp-scada が使う。設計は [docs/chronogazer/trend-design.md](../../docs/chronogazer/trend-design.md)。

- 表示だけを持ち、データの取り方は持たない。利用側が `TrendFetch` を渡す。
- 共通の区間の契約は `Bin { tMs, min, max }` だけ（両方 `null` の区間は欠測）。
- データは「取得範囲 + ペンごとの `{ bins, binMs }`」（`TrendData`）で渡す。幅は API の実際の値をデータと組で持つ。
- `TrendChart` は制御された部品。表示範囲は利用側が持ち、操作の結果は `onRangeChange` で返る。

## 使い方

```svelte
<script lang="ts">
	import {
		TrendChart,
		binCount,
		createRangeLoader,
		presetRange,
		type TimeRange,
		type TrendData,
		type TrendPen
	} from '@banto-industrial/trend';

	const pens: TrendPen[] = [
		{ id: 'tag-1', label: '炉温', colorSlot: 1, unit: '℃', decimals: 1 },
		{ id: 'tag-2', label: '圧力', colorSlot: 2, unit: 'kPa', axis: 'right' }
	];
	let range = $state<TimeRange>(presetRange(60 * 60 * 1000, Date.now()));
	let width = $state(0);
	// 取得した範囲と各ペンの { bins, binMs } は組のまま持つ（読み直しを待つ間・失敗したときも、
	// 手元のデータは取得範囲と各系列の幅でだけ描かれる）。
	let data = $state<TrendData | null>(null);
	let loading = $state(false);

	const loader = createRangeLoader({
		// 利用側の取り方（ChronoGazer は GET /api/collect/history、SCADA は History API）。
		// 各ペンの { bins, binMs } を返す。binMs は API が返した実際の値を使う
		// （要求の区間の数から推定しない。収集周期まで広がり、ペンごとに違いうる）。
		fetch: ({ range, penIds, bins, signal }) => fetchHistory(range, penIds, bins, signal),
		onResult: (d) => {
			data = d;
			loading = false;
		},
		onError: () => (loading = false)
	});

	$effect(() => {
		if (width <= 0) return;
		loading = true;
		loader.request({ range, penIds: pens.map((p) => p.id), bins: binCount(width) });
	});
	$effect(() => () => loader.dispose());
</script>

<TrendChart
	label="炉の温度と圧力"
	{range}
	{pens}
	{data}
	{loading}
	bind:width
	onRangeChange={(r) => (range = r)}
/>
```

## 帯と凡例の選択（任意の props）

| props           | 型                                                             | 動き                                                                                                                                                                                                                              |
| --------------- | -------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `bands`         | `{ penId, items: { from, to, colorVar, label }[] }`            | `penId` のペンの縦軸で、横の帯を線の下に描く。`from`・`to` が `null` の側は縦軸の端まで（しきい値の帯など）                                                                                                                       |
| `timeBands`     | `{ fromMs, toMs, colorVar, label, penId? }[]`                  | 時刻の区間の帯。`[fromMs, toMs)` を表示範囲で切り、1px 未満は 1px に広げる。`penId` 無しは描画域の全高、bit のペンなら帯の中、アナログのペンなら上端の高さ 4px の列（ペンの並びの順）。ペンの組に無い `penId` は出さない          |
| `timeMarks`     | `{ tMs, label, penId?, colorVar? }[]`                          | 時刻の印。縦の破線（色は `colorVar` → ペンの色 → 控えめな文字色）。名前は前の名前から 48px 未満なら省く（線と `<title>` は残す）。右端から 48px 以内の印は名前を左に寄せる。同じ時刻の印は 1 本にまとめる（名前は「・」でつなぐ） |
| `onPenSelect`   | `(penId) => void`                                              | 渡すと凡例の各項目がボタンになる（押した結果は利用側が決める）                                                                                                                                                                    |
| `selectedPenId` | `string \| null`                                               | 凡例で押した印（`aria-pressed`）を付けるペン                                                                                                                                                                                      |
| `legendLabel`   | `string`                                                       | 凡例の一覧の名前（aria-label）                                                                                                                                                                                                    |
| `legendBadge`   | `Snippet<[TrendPen]>`                                          | 凡例の項目の末尾に足す利用側の印                                                                                                                                                                                                  |
| `timeStepMs`    | `number \| null`                                               | 時刻の軸の罫線の刻み（ms）。null は自動。`TIME_TICK_STEPS_MS` の値だけ受け、候補に無い値・罫線が 4px（`MIN_GRID_PX`）未満で並ぶ値は自動に戻す。ラベルは 80px 未満にならないよう、刻みの倍数に間引く                               |
| `onTimeGrid`    | `({ stepMs, labelStepMs, requestedStepMs, fallback }) => void` | 実際に使った刻みを知らせる（値が変わったときだけ）。`fallback` は `'unsupported-step'`・`'too-dense'`・null                                                                                                                       |

帯の型は汎用の形で、利用側の型（ChronoGazer のしきい値など）は利用側で変換して渡す。管理線（設計書 §10 の 7）に置き換えるときに見直す。

## 右の列の凡例と高さ合わせ（任意の props）

| props              | 型                            | 動き                                                                                                                           |
| ------------------ | ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `fillHeight`       | `boolean`                     | 高さを親（縦の flex で高さが決まる箱）に合わせる。`height` は最低の高さになる                                                  |
| `legendPlacement`  | `'bottom' \| 'right'`         | 既定は `bottom`。`right` は凡例を右の列に縦に並べ、列の中だけをスクロールする。部品の幅が 700px 未満なら下                     |
| `legendValue`      | `Snippet<[TrendPen, number]>` | 右の列の各項目に足す値（現在値など）。`onPenSelect` と併せるときはボタンの中に入るので、操作できる要素やブロック要素を入れない |
| `legendValueLabel` | `string`                      | `legendValue` を渡したときの列の見出し（既定は「現在値」）                                                                     |

右の列の 1 項目は 2 行（1 行目は名前、2 行目は左に縦軸の範囲・右に `legendValue`）。`legendValue` があるときは、カーソルを置いている間は左の範囲がカーソルの値に替わり、無いときは右にカーソルの値を出す。固定カーソル A・B があるときだけ 3 行目が増える。`legendValue` の外側の包みは `display: contents` なので、中身は 2 行目の並びにそのまま入る（次の行へ下ろすものは `flex-basis: 100%` を指定する）。

右の列と高さ合わせは画面だけのもので、印刷の間は下の凡例と `height` の高さに戻る。

## ペンの線種・線幅・マーカー

`TrendPen.color`（CSS の色の文字列、任意）。あれば `colorSlot` より優先して、線・マーカー・bit の帯・凡例の見本の色になる。null・未指定・空白だけは `colorSlot` の枠。前後の空白は除く。CSS として正しいかは検証しない（利用側の責任）。解決は `penColor`（`core/pens.ts`）。管理線を越えた区間の色は `TrendLimit.colorVar` のまま。注意: 管理線の `colorVar` に `var(--banto-warning)` を使うと `--banto-chart-2` のペンとほぼ同じ橙になり見分けにくい。

`TrendPen` の任意の `lineStyle`（`solid`・`dashed`・`dashDot`・`dashDotDot`・`none`）・`lineWidth`（1〜4 px、既定 1.5）・`marker`（`none`・`circle`・`square`・`triangle`・`diamond`）・`markerSize`（2〜8 px、既定 4）。`null`・未指定は既定、範囲外は丸める。計算は `dashArray`・`markerPoints`・`markerPath`（`core/style.ts`、描画の層から独立）。凡例の見本は `TrendPenSwatch`（`pen` を渡すと線 + 中央のマーカーの小さな SVG になり、表示グループのページでも使える）。

## 管理線と、越えた区間の色替え

`TrendPen.limits`（`{ value, side: 'upper' | 'lower', colorVar, label }[]`、null・空は引かない）。そのペンの縦軸で、描画域の幅いっぱいの細い破線を引き、右端の内側に `label` を添える。`upper` は値より上、`lower` は値より下を「越えた」区間とし、その区間だけペンの線とマーカーを `colorVar` で重ね描きする（並びの後ろが前の上に重なるので、H → HH の順に渡せば HH の色が勝つ）。縦軸の外の線は引かないが、越えた区間には効く。線なし（`lineStyle: 'none'`）のペンは線を重ねず、マーカーだけ。要約（aria）に「管理線 HH 90・H 80」と値を足す。計算は `limitLayout`（`core/limits.ts`、描画の層から独立）。

`TrendSeries.kind`（`'bins' | 'samples'`、未指定は `'bins'` で従来どおり）。`'samples'` は観測点の系列で、`bins` の各要素が観測 1 つ（`tMs` は観測の時刻そのもの、値は `min`。min・max とも null は「記録した欠測」）、`binMs` は記録周期。点を実時刻に置き（区間の中央にずらさない）、マーカーは間引かない（丸めて同じ座標の点だけ省く）。次の観測まで `binMs × 2` を超えて空いたり値が null の観測があると線を切る。bit のペンは前の値を次の観測まで保つ段差。カーソル（固定の A・B と差も）は最も近い観測（欠測なら「—」。有効範囲の中の観測だけ）へ 8px 以内なら吸着して値を出し（凡例に吸着した観測の時刻を添える。秒未満があればミリ秒まで）、離れた所は「—」（`cursorReadout` の `toleranceMs` に 8px 分の ms を渡す）。表示範囲の絞り込みは両側の外の観測を 1 つずつ残して線を端までつなぐが、縦軸の範囲には含めない。計算は `core/samples.ts`。

帯の欠測: bit の帯で、取得範囲 ∩ 表示範囲のうち値のある区間（`'bins'` は有限の値のある区間、`'samples'` は観測から次の観測まで）に覆われていない時刻は「記録なし」として斜線（`--banto-chart-grid`）で描く。記録された OFF（値 0）は覆うので、従来どおり空白のまま。取得範囲の外は何も描かない。計算は `bitMissingSpans`（`core/bitBands.ts`）。

## bit のペンの帯と True / False

`TrendPen.bit` が真のペンは、値 0 / 1 を `False` / `True`（0.5 以上が True）と出す。カーソルの値は `False`・`True`・区間の中で変わったら `False〜True`、凡例の範囲と要約は `False / True`、縦軸の持ち主が bit のペンなら 0・1 の目盛りが `False`・`True` になる。`formatBitValue`（`core/pens.ts`）。

`bitStyle: 'band'` なら描画域の下の帯（タイムチャート）で描く。`bitBandHeight`（px、既定 16、8〜32）。ペンの並びの順に下から積み、帯の間は 2px。帯の合計が描画域の半分を超えたら太さを同じ割合で縮める。アナログのペンの縦の長さは帯の分だけ縮み、帯のペンは線・マーカー・管理線・縦軸の目盛りの持ち主から外れる。True は濃い塗り、区間の中で変わった区間は薄い塗り（opacity 0.4）、False・欠測は塗らない。計算は `bitBandLayout`・`bitSpans`（`core/bitBands.ts`、描画の層から独立）。未指定・`'step'` は今までどおりの線（段差）。

## 操作

| 操作                     | 動き                               |
| ------------------------ | ---------------------------------- |
| Ctrl（Cmd）+ホイール     | ポインタの時刻を基準に拡大・縮小   |
| Shift+ホイール・ドラッグ | 横のパン（今より先へは行かない）   |
| ホイールだけ             | ページのスクロール（図は止めない） |
| ← →                      | 幅の 10% のパン                    |
| + / -                    | 中央を基準に拡大・縮小             |
| Esc                      | カーソルを消す                     |

## 確かめ方

```sh
pnpm --filter @banto-industrial/trend test   # vitest（TZ=Asia/Tokyo に固定）
pnpm --filter @banto-industrial/trend check  # svelte-check
```

## 時刻の軸の罫線の刻み

`timeGrid(range, plotWidthPx, { minLabelPx?, stepMs? })`（`core/timeTicks.ts`）は、罫線（`lines`）とラベル付きの目盛り（`ticks`、`lines` の部分集合）を返す。`stepMs` を省く・null なら自動で、`timeTicks` と同じ結果。`timeTicks`・`pickTimeStep`・`TIME_TICK_STEPS_MS`・`MIN_GRID_PX` も公開している。
