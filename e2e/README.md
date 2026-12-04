# e2e/ — Playwright E2E スイート

このリポジトリには独立した6つの Playwright config がある。いずれも「LAN/REST モードの実サーバーに対する DOM テスト」で、モックした frontend ではない。ポート・一時 DB・出力ディレクトリは互いに分離してあるので、同一マシンで独立に実行できる。

| config                                    | 対象                                                      | コマンド                  | CI                 |
| ----------------------------------------- | --------------------------------------------------------- | ------------------------- | ------------------ |
| `playwright.config.ts`                    | ChronoGazer smoke                                         | `pnpm e2e`                | ✅                 |
| `public-viewer.playwright.config.ts`      | ChronoGazer 閲覧公開 (#507)                               | `pnpm e2e:public-viewer`  | ✅                 |
| `chronogazer-server.playwright.config.ts` | ChronoGazer サービス接続 (#392 B2-2)                      | `pnpm e2e:server`         | ✅                 |
| `banto-hub.playwright.config.ts`          | banto-hub 本体 (T18 機能一式)                             | `pnpm e2e:banto-hub`      | ✅                 |
| `banto-hub-perf.playwright.config.ts`     | banto-hub 性能計測（後述）                                | `pnpm e2e:banto-hub:perf` | ❌ opt-in のみ     |
| `demo-pages.playwright.config.ts`         | GitHub Pages のデモ（静的な配信、先に `pnpm demo:build`） | `pnpm e2e:demo-pages`     | ❌（CI は次の PR） |

`relay-wright.playwright.config.ts`（relay-wright 自身の E2E）は、relay-wright アプリ本体が 2026-09-24 に main から外され、タグ `archive/relay-wright-2026-09-24` に退避されたのに合わせて削除した（オーナー決定、docs/plan.md §4b）。

## ポート割り当て

| アプリ                         | ポート |
| ------------------------------ | ------ |
| chronogazer                    | 8798   |
| banto-hub-perf                 | 8801   |
| banto-hub（ロックダウン済み）  | 8802   |
| chronogazer 用の開発用 PLC     | 8803   |
| chronogazer 閲覧公開           | 8804   |
| banto-hub                      | 8805   |
| chronogazer 断線 E2E の PLC    | 8806   |
| chronogazer サービス接続       | 8807   |
| GitHub Pages のデモ            | 8808   |
| chronogazer の OPC UA 模擬 PLC | 8809   |

banto-hub は 2026-10-09 のオーナー決定で 8799 から 8805 に移した（オーナーが 8799 を
別の作業で使うため。banto 本体の E2E は今も 8799 を使う）。

`pnpm e2e:banto-hub` は **2台**の banto-hub を起動する（#341、2026-09-14）。
8805 はスイートの大半が使う。8802 はロックダウン済みでしか成り立たない spec 専用
（`banto-hub-status-pending-apply-cancel.spec.ts` など。「収集中の構成 CRUD は未適用キューへ
積まれる」契約は #341 以降ロックダウン済みのときだけ成り立つ）。
**banto v8 追従**: 初回セットアップは無くなり、どちらの Hub も起動の前に
`banto-hub create-admin`（`e2e/serve-with-first-admin.mjs`）で管理者を作る。create-admin は
ロックダウンも同時に行うので、**どちらも最初からロックダウン済み**（ローカル管理モードの Hub は
E2E に無い。ローカル管理の即時反映・ローカル管理の grant の経路は E2E では通らない）。ChronoGazer の
`pnpm e2e`・`pnpm e2e:public-viewer` も同じ形で、`banto-serve create-admin` が管理者を作る。
プロジェクト名は `chromium`（8805）と `chromium-locked-down`（8802）で、
片方だけ走らせたいときは `pnpm e2e:banto-hub --project=chromium-locked-down`
のように指定する。2台目は `BANTO_HUB_PROFILE`/`BANTO_HUB_ROOT` も分けてある
（profile 排他ロックが1台目と衝突しないようにするため）。

8803 は `pnpm e2e`（chronogazer）の 2 つ目の `webServer` で、開発用 PLC
（`apps/chronogazer/core/examples/dev_plc.rs`、Modbus TCP のランプ波
シミュレータ、`127.0.0.1` のみ）が待ち受ける。`user-simulator-roundtrip.spec.ts`
（R1-C の C-4）がこれを普通の Modbus TCP 接続として登録し、収集の一巡
（設定 → 開始 → データファイル生成 → イベント記録 → 停止）を画面から通す。
手で画面を触るときは `pnpm dev:plc`（既定 Modbus `127.0.0.1:15020`。
`pnpm dev:plc --protocol slmp` で SLMP `127.0.0.1:15000`、`--port` で変更）。

8809 は `pnpm e2e`（chronogazer）の 3 つ目の `webServer` で、同じ開発用 PLC の
バイナリを `--protocol opcua` で起動した OPC UA の模擬サーバー（`banto-opcua-server`、
暗号化なし・匿名、`127.0.0.1` のみ）が待ち受ける。NodeId
`nsu=urn:banto:opcua:tags;s=PLC2.Cell1.Ramp`（Double）が 1 秒ごとに +1 される。
`user-opcua-roundtrip.spec.ts`（#1324 段 4）がこれを普通の `opcua` 接続として
登録し、収集の一巡（接続・記録項目の登録 → 収集 → 値が変わる）と、string の
記録項目の拒否を通す。手で触るときは `pnpm dev:plc --protocol opcua`
（既定 `127.0.0.1:14840`）。

8804 は `pnpm e2e:public-viewer`（#507）の `banto-serve`。`BANTO_VIEWER_PUBLIC=1`
（閲覧公開 ON）で起動する 2 台目で、`pnpm e2e` のスモークスイート（8798）とは
別の config・別の一時 DB。`banto-serve` は `BANTO_VIEWER_PUBLIC` を起動時にしか
読まず、8798 側で ON にするとスモークの「未ログインならセットアップ画面」の前提が
変わるため分けてある。同じ `banto-serve` バイナリを使うので追加のビルドは要らない
（開発用 PLC も不要）。出力先は `e2e/test-results-public-viewer/`。

8806 は `pnpm e2e` の `user-simulator-disconnect.spec.ts`（R1-D の D-4、2026-10-09）が
**自分で子プロセスとして起動・停止する**開発用 PLC（8803 と同じバイナリ）。断線 → 復旧を
確かめるためにプロセスを止めるので、スイート共有の 8803 とは分けてある。起動前にポートが
使われていれば落ちる（他のプロセスの PLC を自分のものと取り違えない）。子プロセスは
`afterAll` とワーカーの終了時に必ず止める。

8807 は `pnpm e2e:server`（#392 B2-2、2026-10-14）の `chronogazer-server`（本番の
headless host）。`banto-serve` はこの PC からの接続（grant `localDesktop`）を常に閉じる
ので、スペック（`e2e/tests-chronogazer-server/local-grant.spec.ts`）が
`chronogazer-server` を**自分で子プロセスとして起動・再起動・停止する**（`webServer` は
無い）。データのルートは実行ごとの一時ディレクトリの中（`CHRONOGAZER_ROOT`）で、
ポートはデバッグビルドだけの `CHRONOGAZER_TEST_PORT` で 8807 にする。起動前にポートが
使われていれば落ちる。止め方はデバッグビルドだけの `--control-stdin` の `ctrl-c`。
出力先は `e2e/test-results-chronogazer-server/`。

## ビルド前提

いずれの config も `webServer`（`pnpm e2e:server` はスペック自身）は `cargo run` ではなく**ビルド済みバイナリ**を直接起動する（起動をほぼ瞬時にし、テスト実行中の不意な再コンパイルを避けるため）。実行前に:

```sh
pnpm install
pnpm build                                                          # フロントの静的ビルド（assets.rs が embed する）
cargo build -p chronogazer-core --bin banto-serve --features embed-ui   # pnpm e2e 用
cargo build -p chronogazer-core --example dev_plc                      # pnpm e2e 用（開発用 PLC）
cargo build -p chronogazer-core --bin chronogazer-server --features embed-ui  # pnpm e2e:server 用
cargo build -p banto-hub-host --bin banto-hub --features embed-ui       # pnpm e2e:banto-hub / :perf 用
pnpm exec playwright install chromium                               # 初回のみ
```

## banto-hub 性能計測ハーネス（T18-5a 第2段、opt-in）

`docs/hub/banto-hub-t18-design.md` §4 決定3/決定6 の性能目標を実測するハーネス。**CI では走らない**（`banto-hub.playwright.config.ts` の `testMatch: 'banto-hub-*.spec.ts'` に一致しないファイル名 `e2e/tests-banto-hub-perf/perf-tags-10k.spec.ts` を使い、専用 config からしか拾われない）。10,000 タグ・500 グループを seed するため使い捨ての専用 DB（一時ディレクトリ、実行後に自動削除）・専用ポート（8801）で動く — 本体 e2e や chronogazer の DB とは一切共有しない。

実行:

```sh
pnpm e2e:banto-hub:perf
```

計測する3項目（いずれも `console.log`/`console.warn` に出るほか、`e2e/perf-results/perf-tags-10k-<timestamp>.json` にも書き出す。`.gitignore` 済みなのでコミットされない）:

1. **初期表示**: `/tags` へ遷移してからグリッド最初の行描画+検索ボックス操作可能になるまでを3回計測し、各回と中央値を表示（目標 2 秒）。
2. **検索 p50/p95**: 検索ボックスへ部分一致クエリ（毎回別語・ヒット20件で固定）を入力してから件数表示（`N / 10000 件`）が更新されるまでを20回サンプリングし、p50/p95 を表示（目標 p95 100ms）。
3. **連続登録1,000件**: UI の連続登録ドロワーから 1,000 件（`MAX_CONTINUOUS_COUNT`）の dry-run 検証・適用それぞれの所要時間を計測（目標 各5秒）。

**性能目標は `expect` でハードアサートしない** — 実行環境（CPU/メモリ/ディスク）に数値が強く依存するため、未達は WARN 表示に留め、計測が完了すれば spec 自体は pass する。結果の解釈は決定3の基準機（Intel Core i5 第11世代・メモリ8〜16GB）を基準に、それ以外の環境での実行は参考値として扱うこと（spec の出力にも実行環境の CPU/メモリを添えている）。

seed（PLC接続20件・収集グループ500件・タグ10,000件を `POST /api/tags/batch` へ1,000件ずつ分割投入）自体の所要時間もログに出るが、計測対象（性能目標の対象）ではない。
