// CI の変更パス判定（#468）。`.github/workflows/ci.yml` の `changes` ジョブが
// 呼び、どの後続ジョブを走らせるかを GITHUB_OUTPUT に書き出す。
//
// 設計の要点:
// - 判定は純関数 `classify()` に閉じ込め、`ci-changes.test.mjs` で表として
//   総当たりする（`node --test .github/scripts/ci-changes.test.mjs`。CI の
//   `changes` ジョブも判定の前に毎回これを実行する）。
// - **判定の漏れは「必要なテストが走らない」側の失敗になる**ので、どの規則にも
//   当たらないパスはフル CI に倒す（`full`）。迷うものは実行する側に倒す。
// - 規則は上から順に見て、最初に当たったものを採る（具体的なものを先に書く）。
// - PR 以外の起動・`.github/**` の変更は、呼び出し側または規則でフル CI にする。
//   main への push も、docs だけの変更でなければフル（Swatinem/rust-cache が main で
//   保存するキャッシュを workspace 全体のものに保つため。ci.yml の rust ジョブ参照）。
//   **docs だけの push は PR の docs だけと同じ（Lint だけ）にする**（#ci-speed、
//   2026-11-23）。docs だけの変更では Cargo.lock も Rust のソースも変わらないので、
//   main のキャッシュを保存し直す必要がない。差分が取れない push（複数コミット・
//   force push・タグ）は files が null なのでフル。
//
// 共有 crate（`crates/<name>/`）の変更は、依存グラフで絞る（2026-10-16 オーナー決定）:
// - 依存グラフは `cargo metadata --format-version 1 --no-deps --offline`（ネットワーク
//   不要）の `packages[].dependencies[].path` から、workspace の中の path 依存だけで
//   組む（`graphFromMetadata()`）。normal・dev・build の依存をすべて辺にする（dev は
//   テストが、build は build.rs が壊れうるため）。target 固有の依存も含む。
// - 変わったファイルが属するパッケージ（パッケージのディレクトリの最長一致）と、
//   それに推移的に依存する workspace のパッケージだけを `-p` で clippy / test する。
// - E2E・PostgreSQL・linux-clippy は、届いたパッケージが `JOB_PACKAGES` の表に
//   当たるときだけ走らせる（例: chronogazer-core に届けば e2e-chronogazer）。
// - 安全側: グラフが無い（`cargo metadata` の失敗）・`crates/` の下でどのパッケージ
//   にも属さないパス・届く先が workspace の `RDEPS_FULL_RATIO` 以上、のどれでも
//   従来どおり Rust workspace 全体 + 両 E2E（`rust_all`）に倒す。`proto/`・`.cargo/`・
//   `.config/`・toolchain も従来どおり `rust_all`。
// - **root の Cargo.lock・Cargo.toml は、差分（PR の `HEAD^1`→`HEAD`、`analyzeCargoDiff()`）が
//   workspace の中だけなら、変わったパッケージ（と逆依存）に絞る**（2026-12-09）。絞るのは
//   次のときだけ: Cargo.lock は変わった `[[package]]` の塊がすべて `source`・`checksum` を
//   持たないグラフ内のパッケージで、版の行が書き換わっていない（塊の追加・削除・
//   dependencies の並びの変更は可）。Cargo.toml は `[workspace] members` の配列の `"path",`
//   行の追加だけ。外部の crate・版・`[workspace.dependencies]`・profile・lints・消された
//   members、差分が取れない・読めない・想定外の形は、すべて従来どおり `rust_all`。
// - **Cargo の依存に現れない結び付き**（`include_str!` で別パッケージのファイルを
//   読むなど）はグラフに出ない。今あるもの（banto-tagclient のテストが
//   banto-hub-core の stream.rs を読む）は RUST_PACKAGES.hub で拾っており、
//   `include_str!` / `include_bytes!` がパッケージをまたぐ箇所が判定で拾われて
//   いることはテストで確かめる。
//
// ブラウザで触れるデモ（GitHub Pages、docs/demo-pages-design.md §3.6）の組み立てと E2E
// （`run_e2e_demo_pages`）は、RULES とは独立の `DEMO_PATHS` を変更ファイルの全部に当てて
// 判定する（既存の領域の分類を変えずに足すため）。フル CI でも走る。
//
// 将来 `apps/banto-scada` を足すとき（ci.yml 冒頭のコメントにも同じ手順）:
//   1. RULES に `^apps/banto-scada/` → `scada`（と E2E を足すなら
//      `e2e/tests-banto-scada/` 等 → `e2e_scada`）を足す。
//   2. `derive()` に `run_frontend_scada` / `run_e2e_scada` と
//      RUST_PACKAGES.scada（Cargo のパッケージ名）を足す。E2E が build する
//      パッケージを JOB_PACKAGES.run_e2e_scada に足す（`crates/scada-*` は
//      依存グラフで自動的に拾われる）。
//   3. ci-changes.test.mjs に「scada だけの変更」の行を足す。
//   4. ci.yml に frontend-scada / e2e-scada ジョブを足し、ci-gate の `needs`
//      と GATE_JOBS に加える。

import { execFileSync } from 'node:child_process';
import { appendFileSync, readFileSync } from 'node:fs';
import { posix, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

/** 共有 crate の置き場の前置き（RULES・`touchesCrates`・`owningPackage` が共有する）。 */
export const CRATES_PREFIX = 'crates/';

/** 文字列を正規表現のリテラルとして使うためのエスケープ。 */
export const escapeRegExp = (/** @type {string} */ text) =>
	text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/** 領域フラグ。`full` はすべてを走らせる。 */
export const AREAS = [
	'full',
	'docs',
	'rust_all',
	'crates',
	'frontend_all',
	'frontend_packages',
	'hub',
	'chronogazer',
	'frontend_hub',
	'frontend_chronogazer',
	'wasm',
	'hub_sink',
	'alarm_server',
	'e2e_hub',
	'e2e_chronogazer',
	'demo_pages'
];

/**
 * パス → 領域の規則（上から順、最初に当たったものを採る）。
 * どれにも当たらないパスは `full` 扱い（`classify()` 参照）。
 * @type {Array<{ re: RegExp, areas: string[], why: string }>}
 */
export const RULES = [
	// --- フル CI（ワークフロー・判定スクリプト自身・ビルド/リリース用スクリプト）
	{ re: /^\.github\//, areas: ['full'], why: 'CI 定義・判定スクリプト自身' },
	{ re: /^scripts\//, areas: ['full'], why: 'ビルド/テスト基盤のスクリプト' },
	{ re: /^\.gitattributes$/, areas: ['full'], why: '改行・属性（全ファイルに効く）' },

	// --- 共有 crate（依存グラフで、そのパッケージと逆依存に絞る。`classify()` 参照）
	// banto-driver-wasm は WASM の領域でもある（凍結中の rust-wasm の発火条件。2026-12-06 オーナー決定）。
	{
		re: /^crates\/banto-driver-wasm\//,
		areas: ['crates', 'wasm'],
		why: '共有 crate（banto-driver-wasm。WASM の領域）'
	},
	{ re: new RegExp('^' + escapeRegExp(CRATES_PREFIX)), areas: ['crates'], why: '共有 crate' },

	// --- Rust workspace 全体
	// proto/** は banto-hub-core の build.rs が読む。.cargo/** は cargo 設定、
	// .config/** は cargo-nextest の設定（テストの並列・グループ）。
	{
		re: /^(proto|\.cargo|\.config)\//,
		areas: ['rust_all'],
		why: 'proto / cargo・nextest 設定'
	},
	{
		re: /^(Cargo\.toml|Cargo\.lock|rust-toolchain(\.toml)?|deny\.toml|\.?rustfmt\.toml|\.?clippy\.toml)$/,
		areas: ['rust_all'],
		why: 'workspace / toolchain / lint 設定'
	},

	// --- frontend 全体（root の依存・lint/format/TS 共通設定）
	{
		re: /^(package\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml|eslint\.config\.[cm]?js|\.prettierrc(\..+)?|\.prettierignore|tsconfig(\..+)?\.json|\.npmrc|\.nvmrc|\.node-version)$/,
		areas: ['frontend_all'],
		why: 'root の依存・lint/format/TS 共通設定'
	},

	// --- アプリ単位（banto-hub-sink を banto-hub より先に書く）
	{ re: /^apps\/banto-hub-sink\//, areas: ['hub_sink'], why: 'banto-hub-sink' },
	// 警報サーバー（#1439。画面の無い常駐で、Rust だけ。E2E・フロントのジョブは無い）。
	{ re: /^apps\/banto-alarm-server\//, areas: ['alarm_server'], why: 'banto-alarm-server' },
	// 画面だけの変更（SvelteKit のソース・フロントの設定）は Rust 系のジョブを走らせない
	// （2026-11-22 オーナー決定）。走るのは frontend-<app> と e2e-<app> だけ。
	// **Rust が読むものは外さない**: `static/`（chronogazer の src-tauri が include_str!）・
	// `src-tauri/`・`core/`・`host/`・`installer/` は下の `hub` / `chronogazer` のまま。
	// `apps/*/src/` と下の設定ファイルを Rust が読んでいないことは grep で確かめた
	// （include_str! / include_bytes! / include! / env!("CARGO_MANIFEST_DIR") /
	// rust-embed の folder（`../build`）/ tauri.conf.json の frontendDist。
	// 例外は次の fixtures 1 つだけ）。**Rust が `apps/*/src/` を読む箇所を足すときは、
	// この例外に足す。**
	{
		// banto-hub-core の bridge_load_fixtures.rs が読む（Rust の試験の入力）。
		re: /^apps\/banto-hub\/src\/lib\/banto\/bridgeLoad\.fixtures\.json$/,
		areas: ['hub'],
		why: 'Rust の試験が読む fixtures（画面の vitest と banto-hub-core の両方）'
	},
	// WASM Hub components（ci.yml の rust-wasm ジョブ）に関わる host のソース・試験
	// （2026-11-22 オーナー決定）。`banto_driver_wasm` を使うファイルと、rust-wasm が
	// nextest で走らせる試験（t12_*・*wasm*・共通の tests/common）。
	// rust-wasm の試験の名前（ci.yml の `-E`）を足したら、ここも合わせる。
	{
		re: /^apps\/banto-hub\/host\/(Cargo\.toml$|src\/bin\/(banto-hub\.rs$|banto_hub\/(wasm_plugins|win_service)\.rs$)|tests\/(common\/|t12_|[a-z0-9_]*wasm[a-z0-9_]*\.rs$))/,
		areas: ['hub', 'wasm'],
		why: 'banto-hub（WASM Hub components の host・試験）'
	},
	{
		re: /^apps\/banto-hub\/(src\/|package\.json$|(svelte|vite|vitest)\.config\.[cm]?[jt]s$|tsconfig(\..+)?\.json$)/,
		areas: ['frontend_hub'],
		why: 'banto-hub の画面（Rust は読まない）'
	},
	{ re: /^apps\/banto-hub\//, areas: ['hub'], why: 'banto-hub' },
	{
		re: /^apps\/chronogazer\/(src\/|package\.json$|(svelte|vite|vitest)\.config\.[cm]?[jt]s$|tsconfig(\..+)?\.json$)/,
		areas: ['frontend_chronogazer'],
		why: 'chronogazer の画面（Rust は読まない）'
	},
	{ re: /^apps\/chronogazer\//, areas: ['chronogazer'], why: 'chronogazer' },
	// デモの模擬（packages/demo-backend）は Hub・ChronoGazer の両方の画面が import する
	// （2026-11-23）ので、両方のフロントのジョブで check・test する。ほかの共通部品
	// （packages/trend）は ChronoGazer だけ。デモ自体の検査は `demo_pages`（下の DEMO_PATHS）。
	{
		re: /^packages\/demo-backend\//,
		areas: ['frontend_hub', 'frontend_packages'],
		why: 'デモの模擬（Hub・ChronoGazer の両方の画面が使う）'
	},
	// 通知をフォームのボタンに重ねない部品。重なりを確かめるのは本物の画面だけなので、
	// 両アプリの E2E も走らせる（check・test は frontend-chronogazer）。
	{
		re: /^packages\/toast-clearance\//,
		areas: ['frontend_hub', 'frontend_chronogazer', 'frontend_packages'],
		why: '通知の位置の部品（Hub・ChronoGazer の両方の画面が使う）'
	},
	// 共通のフロントの部品（いまは packages/trend だけ）。使うのは ChronoGazer の画面で、
	// 将来は temp-scada の画面も使う（別リポジトリなのでここでは見ない。banto-scada を
	// このリポジトリに足したら、run_frontend_scada もこの area で走らせる）。
	{
		re: /^packages\//,
		areas: ['frontend_packages'],
		why: '共通のフロントの部品（ChronoGazer が使う。将来は SCADA も）'
	},
	{
		re: /^installer-common\//,
		areas: ['hub', 'chronogazer'],
		why: 'Hub と ChronoGazer のインストーラが共有する NSIS の部品'
	},

	// --- E2E 基盤（アプリ固有のものを先に、残りは両方）
	{
		re: /^e2e\/(tests-banto-hub(-perf)?\/|banto-hub[^/]*$|global-teardown-banto-hub[^/]*$)/,
		areas: ['e2e_hub'],
		why: 'banto-hub の E2E'
	},
	{
		re: /^e2e\/(tests(-public-viewer|-chronogazer-server)?\/|(public-viewer\.|chronogazer-server\.)?playwright\.config\.ts$|global-teardown\.ts$|chronogazer-e2e-run-dir\.ts$)/,
		areas: ['e2e_chronogazer'],
		why: 'chronogazer の E2E'
	},
	{ re: /^e2e\/README\.md$/, areas: ['docs'], why: 'E2E の説明文書' },
	{ re: /^e2e\//, areas: ['e2e_hub', 'e2e_chronogazer'], why: 'E2E 共通（tsconfig 等）' },

	// --- 文書・エージェント向け設定（lint/format だけ）
	{
		re: /^interop\/opcua\//,
		areas: ['docs'],
		why: 'OPC UA interop は専用 opcua-interop workflow で検証'
	},
	{ re: /^docs\//, areas: ['docs'], why: 'docs' },
	{ re: /^[^/]+\.md$/, areas: ['docs'], why: 'root の Markdown' },
	{ re: /^(LICENSE|\.gitignore)$/, areas: ['docs'], why: 'ライセンス・ignore' },
	{ re: /^\.(claude|cursor)\//, areas: ['docs'], why: 'エージェント向け設定（CI は読まない）' }
];

/**
 * ブラウザで触れるデモ（GitHub Pages、docs/demo-pages-design.md §3.6）の組み立てと
 * E2E（`e2e-demo-pages` ジョブ）を走らせるパス。模擬の経路・組み立て・E2E そのものと、
 * 組み立てに効く画面の入口・設定。
 * **RULES とは独立に、変更ファイルの全部に当てる**（RULES は最初に当たった 1 規則だけを
 * 採るので、画面・E2E の領域に分類されたファイルが同時にここにも当たる必要があるため。
 * 既存の分類は変えない）。`.github/**`・`scripts/**` はフル CI なのでここに書かなくても
 * 走る（deploy-demo.yml・build-demo-pages.mjs は念のため明示）。
 */
export const DEMO_PATHS = [
	/^packages\/demo-backend\//,
	/^apps\/[^/]+\/src\/lib\/demo\//,
	/^apps\/[^/]+\/src\/hooks\.client\.ts$/,
	/^apps\/[^/]+\/src\/lib\/banto\/(setup|startup|environment)\.ts$/,
	/^apps\/[^/]+\/package\.json$/,
	/^apps\/[^/]+\/src\/app\.html$/,
	/^apps\/[^/]+\/src\/routes\/\+layout\.ts$/,
	/^apps\/[^/]+\/src\/routes\/\+layout\.svelte$/,
	// 公開の関門（2b-2）: メニュー・対象外の画面の案内・「デモを最初から」・ルートの redirect。
	/^apps\/[^/]+\/src\/lib\/(navigation|commands|navLayout)\.ts$/,
	/^apps\/[^/]+\/src\/lib\/components\/(Header|Sidebar|ShellLauncher|ShellMenubar|DemoOutOfScope)\.svelte$/,
	/^apps\/[^/]+\/src\/routes\/\(app\)\/\+layout\.(svelte|ts)$/,
	/^apps\/[^/]+\/src\/routes\/\+page\.ts$/,
	/^apps\/[^/]+\/(vite|svelte)\.config\.[cm]?[jt]s$/,
	/^scripts\/build-demo-pages\.mjs$/,
	/^e2e\/demo-pages/,
	/^e2e\/tests-demo-pages\//,
	/^\.github\/workflows\/deploy-demo\.yml$/
];

/**
 * Rust をアプリ単位に絞るときのパッケージ（Cargo の package 名）。
 * 依存する側（consumer）も含める:
 * - hub: banto-hub-sink は banto-hub-core を dev-dependency に持つ。
 *   crates/banto-tagclient のテスト（src/close.rs）は
 *   apps/banto-hub/core/src/stream.rs を include_str! で読む。
 *   banto-hub-host は bin `banto-hub`・`banto-hub-elev` の package（R1-7a、
 *   docs/hub/driver/banto-driver-api-design.md §2.4）。
 */
export const RUST_PACKAGES = {
	hub: ['banto-hub-core', 'banto-hub-host', 'banto-hub-shell', 'banto-hub-sink', 'banto-tagclient'],
	chronogazer: ['chronogazer-core', 'chronogazer', 'chronogazer-elev'],
	hub_sink: ['banto-hub-sink'],
	alarm_server: ['banto-alarm-server-core', 'banto-alarm-server-host']
};

/**
 * Rust の対象（`-p` に並ぶパッケージ）にこれらのどれかが入ったら走らせるジョブ。
 * 各ジョブが build / test するパッケージ（ci.yml の各ジョブの cargo の `-p`）。
 * - rust-db-source: `-p banto-hub-core`（db_source）と `-p banto-hub-sink`、加えて
 *   `-p banto-db-source`（R2a-3a。db_source・DB ブリッジが共有する crate。単体テストは
 *   PostgreSQL なしで走るが、ジョブの段で `cargo test -p banto-db-source` も流す）
 *   さらに `banto-hub-host` の統合試験 mcp の 1 件も走らせる（host は JOB_PACKAGES に足さない。
 *   試験ファイルが apps/banto-hub/** にあり、今の規則でもこのジョブは走る）
 * - linux-clippy: `-p chronogazer-elev -p banto-hub-core --lib`、`-p banto-hub-host
 *   --all-targets`（R1-7a で bin が移った先）、加えて
 *   `-p banto-instance-lock` の clippy・test（その段は Rust の対象にこの crate が
 *   入るときだけ。ci.yml の段の `if:`）と、同じく `-p banto-safe-root`
 * - e2e-hub: `-p banto-hub-host --bin banto-hub`（R1-7a。core の変更は host が
 *   core に依存するので逆依存で拾う）
 * - e2e-chronogazer: `-p chronogazer-core`（banto-serve・dev_plc・chronogazer-server）
 * - driver-api: `-p banto-driver-api -p banto-driver-engine -p banto-driver-conformance`（MSRV の check・
 *   `--all-features` の clippy / test・cargo-semver-checks。R1-1・R1-2、
 *   docs/hub/driver/banto-driver-api-design.md §9.1）
 */
export const JOB_PACKAGES = {
	run_driver_api: ['banto-driver-api', 'banto-driver-engine', 'banto-driver-conformance'],
	run_rust_db_source: ['banto-db-source', 'banto-hub-core', 'banto-hub-sink'],
	run_linux_clippy: [
		'chronogazer-elev',
		'banto-hub-core',
		'banto-hub-host',
		'banto-instance-lock',
		'banto-safe-root'
	],
	run_e2e_hub: ['banto-hub-host'],
	run_e2e_chronogazer: ['chronogazer-core']
};

/**
 * 共有 crate の変更が届くパッケージの数が workspace のこの割合以上なら、
 * `-p` を並べずに workspace 全体（`rust_all`）に倒す。全体とほとんど変わらない
 * 範囲を `-p` で流すと、main の全体キャッシュと feature の組み合わせがずれて
 * 作り直しが増えるだけになるため。
 *
 * 0.8 は暫定値（実測の根拠は無い）。分母は workspace 全体のパッケージ数で、今の
 * 最大でも約 50% しか届かないので、実質は保険にとどまる。`-p` を十数個並べるより
 * `--workspace` のほうがキャッシュで速いケースが出たら、実測して見直す（#640）。
 */
export const RDEPS_FULL_RATIO = 0.8;

/**
 * @typedef {{ packages: Array<{ name: string, dir: string, deps: string[] }> }} RustGraph
 *   workspace のパッケージ。`dir` はリポジトリ相対（`/` 区切り、末尾 `/` なし）、
 *   `deps` は workspace の中の path 依存のパッケージ名（normal・dev・build のすべて）。
 */

/**
 * 変更パスの正規化（前後の空白を落とし、`\` を `/` にする）。パスを規則に当てる
 * 側（`classifyAreas`）と、`crates/` に触れたかを見る側（`touchesCrates`）が
 * 同じ実装を使う。
 * @param {string} raw
 */
export const normalizePath = (raw) => raw.trim().replace(/\\/g, '/');

/**
 * 変更パスに `crates/` の下のものがあるか（依存グラフを読むかの判断）。
 * @param {string[]} files
 */
export function touchesCrates(files) {
	return files.some((f) => normalizePath(f).startsWith(CRATES_PREFIX));
}

const toSlash = (/** @type {string} */ p) => p.replace(/\\/g, '/').replace(/\/+$/, '');

/**
 * `cargo metadata --format-version 1 --no-deps` の JSON から依存グラフを組む（純関数）。
 * workspace の外を指す path 依存（無いはずだが）は辺にしない。
 * @param {any} meta
 * @returns {RustGraph}
 */
export function graphFromMetadata(meta) {
	const root = toSlash(meta.workspace_root);
	const members = new Set(meta.workspace_members);
	const pkgs = meta.packages.filter((/** @type {any} */ p) => members.has(p.id));
	/** @type {Map<string, string>} 絶対パス（`/` 区切り）→ パッケージ名 */
	const byDir = new Map(
		pkgs.map((/** @type {any} */ p) => [posix.dirname(toSlash(p.manifest_path)), p.name])
	);
	const rel = (/** @type {string} */ abs) => {
		if (abs === root) return '';
		if (!abs.startsWith(root + '/')) throw new Error(`workspace の外のパッケージ: ${abs}`);
		return abs.slice(root.length + 1);
	};
	return {
		packages: pkgs.map((/** @type {any} */ p) => ({
			name: p.name,
			dir: rel(posix.dirname(toSlash(p.manifest_path))),
			deps: [
				...new Set(
					p.dependencies
						.filter((/** @type {any} */ d) => d.path && byDir.has(toSlash(d.path)))
						.map((/** @type {any} */ d) => byDir.get(toSlash(d.path)))
				)
			].sort()
		}))
	};
}

/**
 * ファイルが属するパッケージ（ディレクトリの最長一致）。無ければ null。
 * ルート（`dir === ''`）がパッケージのときは、それ以外のパッケージに属さない
 * `crates/` の下のパスの持ち主にしない（`crates/README.md` を全体に倒す安全側が
 * 効かなくなるため）。今のルートは仮想マニフェストなので該当しない。
 * @param {RustGraph} graph
 * @param {string} file リポジトリ相対（`/` 区切り）
 */
export function owningPackage(graph, file) {
	let best = null;
	for (const p of graph.packages) {
		const inside =
			p.dir === ''
				? !file.startsWith(CRATES_PREFIX)
				: file === p.dir || file.startsWith(p.dir + '/');
		if (inside) {
			if (!best || p.dir.length > best.dir.length) best = p;
		}
	}
	return best ? best.name : null;
}

/**
 * `names` と、それに（推移的に）依存する workspace のパッケージ。
 * @param {RustGraph} graph
 * @param {Iterable<string>} names
 * @returns {Set<string>}
 */
export function reverseDeps(graph, names) {
	/** @type {Map<string, string[]>} 依存先 → 依存元 */
	const users = new Map();
	for (const p of graph.packages) {
		for (const d of p.deps) {
			if (!users.has(d)) users.set(d, []);
			users.get(d)?.push(p.name);
		}
	}
	const seen = new Set(names);
	const queue = [...seen];
	while (queue.length > 0) {
		const n = /** @type {string} */ (queue.pop());
		for (const u of users.get(n) ?? []) {
			if (!seen.has(u)) {
				seen.add(u);
				queue.push(u);
			}
		}
	}
	return seen;
}

/**
 * 変更パスの一覧から領域フラグを出す。
 * @param {string[]} files リポジトリ相対パス（`/` 区切り）
 * @returns {{ areas: Record<string, boolean>, matches: Array<{ file: string, areas: string[], why: string, package?: string }> }}
 */
export function classifyAreas(files) {
	/** @type {Record<string, boolean>} */
	const areas = Object.fromEntries(AREAS.map((a) => [a, false]));
	const matches = [];
	for (const raw of files) {
		const file = normalizePath(raw);
		if (file === '') continue;
		const rule = RULES.find((r) => r.re.test(file));
		const hit = rule
			? { file, areas: rule.areas, why: rule.why }
			: { file, areas: ['full'], why: 'どの規則にも当たらない（安全側でフル CI）' };
		for (const a of hit.areas) areas[a] = true;
		matches.push(hit);
		if (DEMO_PATHS.some((r) => r.test(file))) areas.demo_pages = true;
	}
	return { areas, matches };
}

/**
 * `crates/` の変更を依存グラフでパッケージに直す。直せないものは `rust_all` に倒す
 * （`areas` と `matches` を書き換える）。
 * @param {Record<string, boolean>} areas
 * @param {Array<{ file: string, areas: string[], why: string, package?: string }>} matches
 * @param {RustGraph | null} graph
 * @param {string[]} [extra] root の Cargo.lock・Cargo.toml の差分から出た、変わった workspace のパッケージ
 * @returns {{ changed: string[], affected: string[], fallback: string | null }}
 */
function resolveCrates(areas, matches, graph, extra = []) {
	/** @type {Set<string>} */
	const changed = new Set(extra);
	/** @type {string | null} */
	let fallback = null;
	for (const m of matches) {
		if (!m.areas.includes('crates')) continue;
		const owner = graph ? owningPackage(graph, m.file) : null;
		if (owner) {
			m.package = owner;
			m.why = `共有 crate（${owner} と逆依存）`;
			changed.add(owner);
		} else {
			m.areas = ['rust_all'];
			m.why = graph
				? 'crates/ の下でどのパッケージにも属さない（安全側で全体）'
				: '依存グラフが無い（安全側で全体）';
			areas.rust_all = true;
			fallback ??= m.why;
		}
	}
	if (!graph || changed.size === 0) return { changed: [...changed], affected: [], fallback };
	const affected = reverseDeps(graph, changed);
	if (affected.size >= RDEPS_FULL_RATIO * graph.packages.length) {
		areas.rust_all = true;
		fallback ??= `共有 crate の変更が ${affected.size}/${graph.packages.length} パッケージに届く（${RDEPS_FULL_RATIO * 100}% 以上なので全体）`;
	}
	return { changed: [...changed].sort(), affected: [...affected].sort(), fallback };
}

/**
 * root の Cargo.lock・Cargo.toml の差分が workspace の中だけに収まるかを判定する（純関数）。
 * 収まれば、変わった workspace のパッケージ名を返す。**少しでも読めない・想定外なら
 * `ok: false`（呼び出し側は `rust_all` に倒す）。**
 *
 * `diff` は `git diff -U1000000 --no-renames <base> <head> -- Cargo.lock Cargo.toml` の出力
 * （文脈を全部つけた 1 ファイル 1 hunk の形。ci.yml の diff ステップ）。`files` は変更ファイルの
 * うち root の Cargo.lock / Cargo.toml だけ（差分にそれ以外・足りないファイルがあれば失敗）。
 * - Cargo.lock: 変わった `[[package]]` の塊のすべてが、`source` を持たず（workspace のパッケージ）、
 *   `checksum` を持たず、グラフに実在し、版の行を書き換えていないこと。塊の追加・削除・
 *   `dependencies` の並びの変更は、その塊のパッケージが変わったとみなす。
 *   塊の外の行（`version = 4` の先頭など）が変わったら失敗。
 * - Cargo.toml: 変わった行がすべて `[workspace]` の `members = [` の配列の中の
 *   `"path",` の 1 行（glob でない）で、足されたパスがグラフのパッケージの dir に当たること。
 *   消された members は名前を引けないので失敗にする（安全側）。
 * @param {string | null | undefined} diff
 * @param {string[]} files
 * @param {RustGraph | null} graph
 * @returns {{ ok: true, packages: string[] } | { ok: false, reason: string }}
 */
export function analyzeCargoDiff(diff, files, graph) {
	const fail = (/** @type {string} */ reason) => ({ ok: false, reason });
	if (!graph) return fail('依存グラフが無い');
	if (typeof diff !== 'string' || diff.trim() === '') return fail('Cargo の差分が取れていない');
	const known = new Set(graph.packages.map((p) => p.name));
	const byDir = new Map(graph.packages.map((p) => [p.dir, p.name]));
	/** @type {Map<string, string[]>} */
	const sections = new Map();
	for (const part of diff.split(/^diff --git /m).filter((s) => s.trim() !== '')) {
		const m = /^a\/(\S+) b\/(\S+)\n/.exec(part);
		if (!m || m[1] !== m[2]) return fail('差分の見出しを読めない');
		if (sections.has(m[1])) return fail('同じファイルの差分が 2 つある');
		const lines = part.split('\n');
		if (lines.at(-1) === '') lines.pop();
		const hunks = lines.map((l, i) => (l.startsWith('@@') ? i : -1)).filter((i) => i >= 0);
		if (hunks.length !== 1) return fail(`${m[1]} の差分が 1 つの hunk でない`);
		if (lines.slice(0, hunks[0]).some((l) => /^(new|deleted) file mode|^Binary|^rename /.test(l)))
			return fail(`${m[1]} が追加・削除・バイナリ`);
		const h = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(lines[hunks[0]]);
		if (!h) return fail(`${m[1]} の hunk の見出しを読めない`);
		const body = lines.slice(hunks[0] + 1).filter((l) => !l.startsWith('\\'));
		const ctx = body.filter((l) => l[0] === ' ' || l === '').length;
		const del = body.filter((l) => l[0] === '-').length;
		const add = body.filter((l) => l[0] === '+').length;
		const oldN = h[2] === undefined ? 1 : Number(h[2]);
		const newN = h[4] === undefined ? 1 : Number(h[4]);
		if (ctx + del !== oldN || ctx + add !== newN)
			return fail(`${m[1]} の hunk の行数が見出しと合わない`);
		if (del + add === 0) return fail(`${m[1]} の差分に編集の行が無い`);
		sections.set(m[1], body);
	}
	const want = [...new Set(files)].sort();
	if ([...sections.keys()].sort().join('\n') !== want.join('\n'))
		return fail('差分のファイルが変更ファイルの一覧と合わない');
	/** @type {Set<string>} */
	const changed = new Set();
	for (const [file, lines] of sections) {
		if (lines.some((l) => !/^[ +-]/.test(l) && l !== '')) return fail(`${file} の行の形が想定外`);
		const r = file === 'Cargo.lock' ? lockPackages(lines, known) : tomlMembers(lines, byDir);
		if (!r.ok) return r;
		for (const n of r.packages) changed.add(n);
	}
	return { ok: true, packages: [...changed].sort() };
}

/**
 * @param {string[]} lines 全文脈の hunk の行（先頭 1 文字が ` `・`+`・`-`）
 * @param {Set<string>} known グラフのパッケージ名
 * @returns {{ ok: true, packages: string[] } | { ok: false, reason: string }}
 */
function lockPackages(lines, known) {
	const fail = (/** @type {string} */ reason) => ({ ok: false, reason: `Cargo.lock: ${reason}` });
	/** @type {string[][]} */
	const blocks = [[]];
	for (const l of lines) {
		if (l.slice(1) === '') blocks.push([]);
		else blocks.at(-1)?.push(l);
	}
	/** @type {Set<string>} */
	const changed = new Set();
	for (const b of blocks.filter((x) => x.length > 0)) {
		if (!b.some((l) => l[0] !== ' ')) continue;
		if (!b.some((l) => l.slice(1) === '[[package]]')) return fail('塊の外の行が変わった');
		const text = (/** @type {string} */ l) => l.slice(1);
		if (b.some((l) => /^(source|checksum) = /.test(text(l))))
			return fail('外部の crate が変わった');
		const names = new Set(
			b.map((l) => /^name = "([^"]+)"$/.exec(text(l))?.[1]).filter((n) => n !== undefined)
		);
		if (names.size !== 1) return fail('塊の名前が 1 つに決まらない');
		const [name] = names;
		if (!known.has(/** @type {string} */ (name)))
			return fail(`${name} は workspace のパッケージでない`);
		const ver = (/** @type {string} */ c) =>
			b.some((l) => l[0] === c && /^version = "/.test(text(l)));
		if (ver('+') && ver('-')) return fail(`${name} の版が変わった`);
		changed.add(/** @type {string} */ (name));
	}
	return { ok: true, packages: [...changed] };
}

/**
 * @param {string[]} lines
 * @param {Map<string, string>} byDir ディレクトリ → パッケージ名
 * @returns {{ ok: true, packages: string[] } | { ok: false, reason: string }}
 */
function tomlMembers(lines, byDir) {
	const fail = (/** @type {string} */ reason) => ({ ok: false, reason: `Cargo.toml: ${reason}` });
	let section = '';
	let inMembers = false;
	/** @type {string[]} */
	const packages = [];
	for (const l of lines) {
		const t = l.slice(1).trim();
		const edited = l[0] === '+' || l[0] === '-';
		if (/^\[.*\]$/.test(t)) {
			if (edited) return fail('テーブルの見出しが変わった');
			section = t;
			inMembers = false;
			continue;
		}
		if (section === '[workspace]' && !inMembers && /^members\s*=\s*\[\s*$/.test(t)) {
			if (edited) return fail('members の見出しが変わった');
			inMembers = true;
			continue;
		}
		if (inMembers) {
			if (t === ']') {
				if (edited) return fail('members の閉じが変わった');
				inMembers = false;
				continue;
			}
			if (!edited) continue;
			const m = /^"([^"*?[\]\\]+)",?\s*(#.*)?$/.exec(t);
			if (!m) return fail('members の行を読めない');
			if (l[0] === '-') return fail('members から消えたパッケージは名前を引けない');
			const name = byDir.get(posix.normalize(m[1]));
			if (!name) return fail(`members の ${m[1]} がグラフにない`);
			packages.push(name);
			continue;
		}
		if (edited) return fail('members の外が変わった');
	}
	return { ok: true, packages };
}

/**
 * 変更ファイルのうち、root の Cargo.lock・Cargo.toml。
 * @param {string[]} files
 */
export const rootCargoFiles = (files) => [
	...new Set(files.map(normalizePath).filter((f) => f === 'Cargo.lock' || f === 'Cargo.toml'))
];

/** #1409: run_wasm のとき rust_args の末尾に足す feature（host の `wasm-test-fixtures`）。 */
const WASM_FEATURES_ARG = '--features banto-hub-host/wasm-test-fixtures';

/**
 * 領域フラグと、共有 crate の変更が届くパッケージから、各ジョブを走らせるか・
 * Rust の対象を決める。
 * @param {Record<string, boolean>} a
 * @param {string[]} [crateAffected] 共有 crate の変更が届くパッケージ
 * @param {{ manual?: boolean }} [opts] `manual`: 手動の実行（workflow_dispatch）
 */
export function derive(a, crateAffected = [], opts = {}) {
	const full = a.full;
	const rustWorkspace = full || a.rust_all;
	const packages = new Set(crateAffected);
	for (const key of ['hub', 'chronogazer', 'hub_sink', 'alarm_server']) {
		if (a[key]) for (const p of RUST_PACKAGES[key]) packages.add(p);
	}
	const hits = (/** @type {keyof typeof JOB_PACKAGES} */ job) =>
		JOB_PACKAGES[job].some((p) => packages.has(p));
	// WASM Hub components（ci.yml の rust-wasm ジョブ）を走らせるのは、凍結中は次の 2 つだけ
	// （2026-12-06 オーナー決定「WASM ドライバへの移行はしばらく行わないので、凍結中は CI でも
	// 止める」。#1409。2026-11-22 の決定は「workspace 全体・依存グラフで届く変更でも走らせる」だった）:
	// - WASM の周りのファイルの変更（RULES の `wasm`。host のソース・試験と
	//   `crates/banto-driver-wasm/**`。依存グラフで届くだけの変更は数えない）、
	// - 手動の実行（workflow_dispatch）。
	// workspace 全体（push・タグ・`.github/`・Cargo.lock など）でも、banto-drivers に届く変更でも
	// 走らせない（製品は WASM を含まない）。偽のときは wasmtime をビルドしないよう、rust_args から
	// banto-driver-wasm を外す（`--workspace --exclude banto-driver-wasm`、-p の列なら列に入れない）。
	// **凍結を解くときは、ここを 2026-11-22 の条件（workspace 全体・banto-driver-wasm / banto-drivers
	// に届く変更でも真）に戻す。**
	const runWasm = Boolean(a.wasm || opts.manual);
	// rust-wasm は rust-test-build の nextest archive のテストを走らせる（自前でビルド
	// しない）。banto-driver-wasm と banto-hub-host のテストが archive に入るよう、
	// -p に両方を足す（WASM に関わる変更が host の外の crate だけのとき、host は
	// 依存グラフで入るとは限らない）。ほかのジョブの判定（hits）には混ぜない。
	const argPackages = new Set(packages);
	if (runWasm && !rustWorkspace) {
		argPackages.add('banto-driver-wasm');
		argPackages.add('banto-hub-host');
	}
	// 凍結中（runWasm が偽）は、共有 crate の変更が依存グラフで届いても -p に入れない。
	if (!runWasm) argPackages.delete('banto-driver-wasm');
	const runRust = rustWorkspace || packages.size > 0;
	return {
		// 判定したら必ず走る（repo 全体の ESLint + Prettier。docs の整形もここ）。
		run_lint_format: true,
		run_frontend_hub: full || a.frontend_all || a.hub || a.frontend_hub,
		// packages/*（共通の部品）は、それを使う ChronoGazer のフロントのジョブで check・test する。
		run_frontend_chronogazer:
			full || a.frontend_all || a.chronogazer || a.frontend_chronogazer || a.frontend_packages,
		run_rust: runRust,
		// #1409: WASM ドライバ（wasmtime）は既定で無効の feature。run_wasm のときだけ、
		// WASM の試験（フィクスチャつき）を archive・clippy・doctest に入れるため末尾に足す。
		// 偽のときは足さない（wasmtime をビルドしない）。
		rust_args: !runRust
			? ''
			: [
					rustWorkspace
						? runWasm
							? '--workspace'
							: '--workspace --exclude banto-driver-wasm'
						: [...argPackages]
								.sort()
								.map((p) => `-p ${p}`)
								.join(' '),
					...(runWasm ? [WASM_FEATURES_ARG] : [])
				].join(' '),
		run_wasm: runWasm,
		run_driver_api: rustWorkspace || hits('run_driver_api'),
		run_rust_db_source: rustWorkspace || a.hub || a.hub_sink || hits('run_rust_db_source'),
		run_linux_clippy: rustWorkspace || hits('run_linux_clippy'),
		run_e2e_hub:
			rustWorkspace ||
			a.frontend_all ||
			a.hub ||
			a.frontend_hub ||
			a.e2e_hub ||
			hits('run_e2e_hub'),
		// デモの組み立て + E2E（Rust を使わない）。フル CI、root の依存・設定（frontend_all。
		// vite・svelte などの版上げで組み立てが壊れうる）、デモの経路に触れたとき。
		run_e2e_demo_pages: full || a.frontend_all || a.demo_pages,
		run_e2e_chronogazer:
			rustWorkspace ||
			a.frontend_all ||
			a.chronogazer ||
			a.frontend_chronogazer ||
			a.e2e_chronogazer ||
			hits('run_e2e_chronogazer')
	};
}

/**
 * @param {{ event: string, files: string[] | null, graph?: RustGraph | null }} input
 *   `files` が null のとき（差分が取れなかった）はフル CI。`graph` は Rust の依存
 *   グラフ（`graphFromMetadata()`）。null なら `crates/` の変更は workspace 全体。
 */
export function classify({ event, files, graph = null, cargoDiff = null }) {
	const { areas, matches } = classifyAreas(files ?? []);
	// push（main）は、変更が docs だけのときに限りフルにしない（#ci-speed、2026-11-23）。
	const docsOnlyPush =
		event === 'push' &&
		files !== null &&
		areas.docs &&
		Object.entries(areas).every(([k, v]) => k === 'docs' || !v);
	const forced =
		event === 'pull_request' || docsOnlyPush
			? files === null
				? '差分を取得できなかった（安全側でフル CI）'
				: null
			: event === 'push'
				? 'push（main・タグ）は docs だけの変更でない限りフル CI'
				: `${event} イベント（PR 以外）はフル CI`;
	if (forced) areas.full = true;
	// root の Cargo.lock・Cargo.toml が workspace の中だけの変更なら、rust_all でなく
	// 変わったパッケージ（と逆依存）に絞る。読めない・外部の crate が絡むときは rust_all のまま。
	/** @type {string[]} */
	let cargoPackages = [];
	/** @type {string | null} */
	let cargoNote = null;
	const cargoFiles = rootCargoFiles(files ?? []);
	if (cargoFiles.length > 0) {
		const r = analyzeCargoDiff(cargoDiff, cargoFiles, graph);
		if (r.ok) {
			cargoPackages = r.packages;
			for (const m of matches) {
				if (!cargoFiles.includes(m.file)) continue;
				m.areas = [];
				m.why = `workspace の中だけの変更（${r.packages.join(', ') || 'パッケージなし'}）`;
			}
			areas.rust_all = matches.some((m) => m.areas.includes('rust_all'));
		} else {
			cargoNote = `Cargo.lock / Cargo.toml は全体に倒した（${r.reason}）`;
		}
	}
	const crates = resolveCrates(areas, matches, graph, cargoPackages);
	if (cargoNote && areas.rust_all) crates.fallback ??= cargoNote;
	return {
		areas,
		matches,
		forced,
		crates,
		jobs: derive(areas, crates.affected, { manual: event === 'workflow_dispatch' })
	};
}

/**
 * workspace の依存グラフを `cargo metadata` から読む（ネットワークを使わない）。
 * @param {string} cwd リポジトリのルート
 * @returns {RustGraph}
 */
export function loadRustGraph(cwd) {
	const out = execFileSync(
		'cargo',
		['metadata', '--format-version', '1', '--no-deps', '--offline'],
		{ cwd, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, stdio: ['ignore', 'pipe', 'inherit'] }
	);
	return graphFromMetadata(JSON.parse(out));
}

function main() {
	const event = process.env.CI_EVENT ?? '';
	const filesPath = process.env.CI_CHANGED_FILES;
	/** @type {string[] | null} */
	let files = null;
	if (filesPath && process.env.CI_DIFF_OK === 'true') {
		files = readFileSync(filesPath, 'utf8').split('\n');
	}
	// root の Cargo.lock・Cargo.toml の差分（ci.yml の diff ステップが書く）。取れなければ
	// null = その 2 ファイルは rust_all に倒れる。
	/** @type {string | null} */
	let cargoDiff = null;
	const cargoDiffPath = process.env.CI_CARGO_DIFF;
	if (cargoDiffPath && process.env.CI_CARGO_DIFF_OK === 'true') {
		try {
			cargoDiff = readFileSync(cargoDiffPath, 'utf8');
		} catch {
			cargoDiff = null;
		}
	}
	// グラフは PR で crates/ か root の Cargo.lock・Cargo.toml に触れたときだけ読む（push は
	// フルか docs だけなので要らない）。読めなければ null のまま = 全体に倒れる。
	/** @type {RustGraph | null} */
	let graph = null;
	if (
		event === 'pull_request' &&
		files &&
		(touchesCrates(files) || rootCargoFiles(files).length > 0)
	) {
		try {
			graph = loadRustGraph(fileURLToPath(new URL('../../', import.meta.url)));
		} catch (e) {
			console.log(
				`::warning::cargo metadata に失敗したので crates/・Cargo.lock の変更は全体で流す: ${e}`
			);
		}
	}
	const result = classify({ event, files, graph, cargoDiff });

	const lines = [
		...AREAS.map((a) => `${a}=${result.areas[a]}`),
		...Object.entries(result.jobs).map(([k, v]) => `${k}=${v}`)
	];
	console.log(lines.join('\n'));
	if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, lines.join('\n') + '\n');

	const { changed, affected, fallback } = result.crates;
	const summary = [
		'## 変更パス判定（#468）',
		'',
		result.forced ? `**${result.forced}**` : `変更ファイル ${result.matches.length} 件`,
		'',
		...(changed.length > 0 || fallback
			? [
					`- 変わった共有 crate: ${changed.map((c) => `\`${c}\``).join(', ') || '(なし)'}`,
					`- 届くパッケージ（${affected.length}）: ${affected.map((c) => `\`${c}\``).join(', ') || '(なし)'}`,
					...(fallback ? [`- **全体に倒した理由**: ${fallback}`] : []),
					''
				]
			: []),
		'| 出力 | 値 |',
		'| --- | --- |',
		...lines.map((l) => {
			const [k, ...v] = l.split('=');
			return `| \`${k}\` | \`${v.join('=') || '(空)'}\` |`;
		}),
		'',
		'<details><summary>ファイルごとの判定</summary>',
		'',
		'| ファイル | 領域 | 理由 |',
		'| --- | --- | --- |',
		...result.matches.map((m) => `| \`${m.file}\` | ${m.areas.join(', ')} | ${m.why} |`),
		'',
		'</details>',
		''
	];
	if (process.env.GITHUB_STEP_SUMMARY) {
		appendFileSync(process.env.GITHUB_STEP_SUMMARY, summary.join('\n'));
	}
}

if (process.argv[1] && resolve(fileURLToPath(import.meta.url)) === resolve(process.argv[1])) {
	main();
}
