// `ci-changes.mjs` の判定表テスト（#468）。
// 実行: `node --test .github/scripts/ci-changes.test.mjs`
// CI の `changes` ジョブも判定の前に毎回これを実行する。

import { execFileSync } from 'node:child_process';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { posix } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
	classify,
	analyzeCargoDiff,
	classifyAreas,
	DEMO_PATHS,
	derive,
	escapeRegExp,
	graphFromMetadata,
	JOB_PACKAGES,
	loadRustGraph,
	normalizePath,
	owningPackage,
	RDEPS_FULL_RATIO,
	reverseDeps,
	RUST_PACKAGES,
	touchesCrates
} from './ci-changes.mjs';

const REPO_ROOT = fileURLToPath(new URL('../../', import.meta.url));

/**
 * 表テスト用の固定の依存グラフ。実グラフ（`cargo metadata`）の一部を写したもの
 * （辺が実グラフにもあることは下の「固定のグラフは実グラフの一部」で確かめる）。
 * 実グラフが育っても表の期待が揺れないように、表はこちらで引く。
 * @type {import('./ci-changes.mjs').RustGraph}
 */
const G = {
	packages: [
		{ name: 'banto-plc-address', dir: 'crates/banto-plc-address', deps: [] },
		// R2b-1c: 接続の settings を `banto_driver_api::Settings` に直して検証する
		// （`settings_json.rs`、`with_registry`）ので banto-driver-api に依存する。
		{
			name: 'banto-tags',
			dir: 'crates/banto-tags',
			deps: ['banto-driver-api', 'banto-plc-address']
		},
		// R1-1: 公開するドライバ API（依存ゼロ）と、その型を再輸出する banto-plc。
		{ name: 'banto-driver-api', dir: 'crates/banto-driver-api', deps: [] },
		// R2b-3b-core: 公開する適合テストは API と本物のエンジンに依存。
		{
			name: 'banto-driver-conformance',
			dir: 'crates/banto-driver-conformance',
			deps: ['banto-driver-api', 'banto-driver-engine']
		},
		{
			name: 'banto-driver-engine',
			dir: 'crates/banto-driver-engine',
			deps: ['banto-driver-api']
		},
		// R1-3b: ホストが注入する組み込みドライバ一式。bin（R1-7a から banto-hub-host）・shell・
		// sink のテストが使う（G には写していない broker / collect にも依存する）。
		// R1-4a: broker の表の 2 行を、下の 2 つのドライバ crate の `dial` で組む。
		{
			name: 'banto-drivers',
			dir: 'crates/banto-drivers',
			deps: ['banto-driver-api', 'banto-driver-modbus', 'banto-driver-slmp', 'banto-driver-wasm']
		},
		{ name: 'banto-driver-wasm', dir: 'crates/banto-driver-wasm', deps: ['banto-driver-api'] },
		// R1-4a: banto-broker から移した SLMP / Modbus TCP のドライバ（内部 crate）。driver-api は
		// dev-dependency。banto-plc・banto-tags・broker・plc-write にも依存するが、G には写して
		// いない（banto-plc / banto-tags の行の期待を R1-6 まで揺らさないため。banto-drivers が
		// broker / collect を写していないのと同じ扱い）。
		// R1-5: tests/conformance.rs の dev-dependency で適合テスト一式に依存する（dev の辺も
		// 推移的に辿るので、conformance の変更でドライバ → banto-drivers → hub まで走る）。
		{
			name: 'banto-driver-modbus',
			dir: 'crates/banto-driver-modbus',
			deps: ['banto-driver-api', 'banto-driver-conformance']
		},
		{
			name: 'banto-driver-slmp',
			dir: 'crates/banto-driver-slmp',
			deps: ['banto-driver-api', 'banto-driver-conformance']
		},
		{
			name: 'banto-plc',
			dir: 'crates/banto-plc',
			deps: ['banto-driver-api', 'banto-plc-address']
		},
		{ name: 'banto-instance-lock', dir: 'crates/banto-instance-lock', deps: [] },
		// R2a-3a: db_source・DB ブリッジが共有する crate（依存は sqlx だけ）。
		{ name: 'banto-db-source', dir: 'crates/banto-db-source', deps: [] },
		{ name: 'banto-rtsp', dir: 'crates/banto-rtsp', deps: [] },
		{ name: 'banto-tagclient', dir: 'crates/banto-tagclient', deps: [] },
		{ name: 'banto-hub-bootstrap', dir: 'crates/banto-hub-bootstrap', deps: ['banto-tagclient'] },
		{ name: 'banto-service-elev', dir: 'crates/banto-service-elev', deps: [] },
		{ name: 'banto-service-control', dir: 'crates/banto-service-control', deps: [] },
		{
			name: 'banto-safe-root',
			dir: 'crates/banto-safe-root',
			// banto-service-elev は dev-dependency。
			deps: ['banto-service-elev']
		},
		{
			name: 'banto-secret-store',
			dir: 'crates/banto-secret-store',
			deps: ['banto-hub-bootstrap', 'banto-safe-root']
		},
		{
			name: 'chronogazer-core',
			dir: 'apps/chronogazer/core',
			deps: ['banto-instance-lock', 'banto-safe-root', 'banto-service-control', 'banto-tags']
		},
		{
			name: 'chronogazer-elev',
			dir: 'apps/chronogazer/elev',
			deps: ['banto-safe-root', 'banto-service-control', 'banto-service-elev', 'chronogazer-core']
		},
		{
			name: 'chronogazer',
			dir: 'apps/chronogazer/src-tauri',
			deps: ['banto-safe-root', 'banto-service-control', 'chronogazer-core']
		},
		{
			name: 'banto-hub-core',
			dir: 'apps/banto-hub/core',
			// R2b-0: banto-drivers には dev-dependency でも依存しない（R1-7a で bin が
			// banto-hub-host へ移り、R2b-0 で実ドライバを使うテストも host へ移した。src 内の
			// 単体テストは偽のドライバ表、tests/ に残った統合テストは HubDrivers::none()）。
			// R2a-2a: 適合テスト一式は dev-dependency（`PushDriver` の static_checks）。
			// R2b-1b: 接続の秘密値の封印（`src/secrets.rs`）で banto-secret-store に依存する。
			deps: [
				'banto-db-source',
				'banto-driver-api',
				'banto-driver-conformance',
				'banto-instance-lock',
				'banto-safe-root',
				'banto-secret-store',
				'banto-service-control',
				'banto-service-elev',
				'banto-tags'
			]
		},
		// R1-7a: bin `banto-hub`・`banto-hub-elev` の package。banto-drivers を normal で持つ。
		// R2b-0: core から移した統合テスト（tests/）の dev-dependency に banto-tags（ほかに
		// banto-plc・broker・collect なども持つが、core と同じく G には写していない）。
		{
			name: 'banto-hub-host',
			dir: 'apps/banto-hub/host',
			deps: ['banto-drivers', 'banto-hub-core', 'banto-safe-root', 'banto-tags']
		},
		{
			name: 'banto-hub-shell',
			dir: 'apps/banto-hub/src-tauri',
			deps: ['banto-drivers', 'banto-hub-core', 'banto-service-elev']
		},
		{
			name: 'banto-hub-sink',
			dir: 'apps/banto-hub-sink',
			// banto-drivers・banto-hub-core・banto-tags は dev-dependency。banto-db-source は
			// R2a-3b の DB ブリッジ（src/source/）が normal で使う。
			deps: [
				'banto-db-source',
				'banto-drivers',
				'banto-hub-core',
				'banto-safe-root',
				'banto-service-control',
				'banto-tagclient',
				'banto-tags'
			]
		}
	]
};

/** 実グラフ（`cargo metadata`）。1 回だけ読む。 */
let realGraph;
function real() {
	realGraph ??= loadRustGraph(REPO_ROOT);
	return realGraph;
}

/** #1409: run_wasm のとき rust_args の末尾に付く feature。 */
const WASM_FEATURES = ' --features banto-hub-host/wasm-test-fixtures';
/** 凍結中（2026-12-06）: run_wasm が偽の workspace 全体。 */
const WS = '--workspace --exclude banto-driver-wasm';
/** run_wasm が真の workspace 全体。 */
const WS_WASM = `--workspace${WASM_FEATURES}`;

/** `-p a -p b` → ['a', 'b']。`--workspace` は実グラフの全パッケージ。 */
function rustPackages(rustArgs, graph) {
	// #1409: run_wasm のときの `--features ...` は対象のパッケージではない。
	rustArgs = rustArgs.replace(WASM_FEATURES, '').trim();
	if (rustArgs === '--workspace') return graph.packages.map((p) => p.name);
	if (rustArgs === WS)
		return graph.packages.map((p) => p.name).filter((n) => n !== 'banto-driver-wasm');
	return rustArgs === '' ? [] : rustArgs.split(' ').filter((w) => w !== '-p');
}

const ALL = {
	run_lint_format: true,
	run_frontend_hub: true,
	run_frontend_chronogazer: true,
	run_rust: true,
	rust_args: WS,
	run_wasm: false,
	run_driver_api: true,
	run_rust_db_source: true,
	run_linux_clippy: true,
	run_e2e_hub: true,
	run_e2e_chronogazer: true,
	run_e2e_demo_pages: true
};

const NONE = {
	run_lint_format: true,
	run_frontend_hub: false,
	run_frontend_chronogazer: false,
	run_rust: false,
	rust_args: '',
	run_wasm: false,
	run_driver_api: false,
	run_rust_db_source: false,
	run_linux_clippy: false,
	run_e2e_hub: false,
	run_e2e_chronogazer: false,
	run_e2e_demo_pages: false
};

const HUB_RUST =
	'-p banto-hub-core -p banto-hub-host -p banto-hub-shell -p banto-hub-sink -p banto-tagclient';
const CHRONO_RUST = '-p chronogazer -p chronogazer-core -p chronogazer-elev';

/** [名前, 変更ファイル, 期待するジョブ] */
const TABLE = [
	// --- issue #468 で確かめる 4 つの組み合わせ
	['docs だけ', ['docs/plan.md', 'README.md'], NONE],
	[
		'hub だけ（frontend）',
		['apps/banto-hub/src/routes/+page.svelte'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true }
	],
	[
		'hub だけ（core）',
		['apps/banto-hub/core/src/stream.rs'],
		{
			...NONE,
			run_frontend_hub: true,
			run_rust: true,
			rust_args: HUB_RUST,
			run_linux_clippy: true,
			run_rust_db_source: true,
			run_e2e_hub: true
		}
	],
	[
		'chronogazer だけ',
		['apps/chronogazer/src/lib/foo.ts', 'apps/chronogazer/core/src/lib.rs'],
		{
			...NONE,
			run_frontend_chronogazer: true,
			run_rust: true,
			rust_args: CHRONO_RUST,
			run_linux_clippy: true,
			run_e2e_chronogazer: true
		}
	],
	[
		'packages だけ（共通のフロントの部品）は ChronoGazer のフロントだけ',
		['packages/trend/src/core/range.ts', 'packages/trend/package.json'],
		{ ...NONE, run_frontend_chronogazer: true }
	],
	[
		'デモの模擬（packages/demo-backend）は両アプリのフロントとデモの E2E（両アプリが import する）',
		['packages/demo-backend/src/index.ts'],
		{
			...NONE,
			run_frontend_hub: true,
			run_frontend_chronogazer: true,
			run_e2e_hub: true,
			run_e2e_demo_pages: true
		}
	],
	[
		'通知の位置の部品（packages/toast-clearance）は両アプリのフロントと E2E',
		['packages/toast-clearance/src/index.ts'],
		{
			...NONE,
			run_frontend_hub: true,
			run_frontend_chronogazer: true,
			run_e2e_hub: true,
			run_e2e_chronogazer: true
		}
	],
	[
		'アプリの lib/demo（Hub）はそのアプリの画面とデモの E2E',
		['apps/banto-hub/src/lib/demo/mockFetch.ts'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'デモの組み立てに効く: Hub の package.json',
		['apps/banto-hub/package.json'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'デモの組み立てに効く: ChronoGazer の package.json',
		['apps/chronogazer/package.json'],
		{ ...NONE, run_frontend_chronogazer: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'デモの組み立てに効く: Hub の app.html',
		['apps/banto-hub/src/app.html'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'デモの組み立てに効く: ChronoGazer の routes/+layout.ts',
		['apps/chronogazer/src/routes/+layout.ts'],
		{ ...NONE, run_frontend_chronogazer: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'デモの組み立てに効く: ChronoGazer の lib/banto/startup.ts',
		['apps/chronogazer/src/lib/banto/startup.ts'],
		{ ...NONE, run_frontend_chronogazer: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'デモの組み立てに効く: ChronoGazer の lib/banto/environment.ts',
		['apps/chronogazer/src/lib/banto/environment.ts'],
		{ ...NONE, run_frontend_chronogazer: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: Hub の lib/navigation.ts',
		['apps/banto-hub/src/lib/navigation.ts'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: ChronoGazer の lib/navigation.ts',
		['apps/chronogazer/src/lib/navigation.ts'],
		{ ...NONE, run_frontend_chronogazer: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: Hub の routes/(app)/+layout.ts',
		['apps/banto-hub/src/routes/(app)/+layout.ts'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: ChronoGazer の routes/(app)/+layout.ts',
		['apps/chronogazer/src/routes/(app)/+layout.ts'],
		{ ...NONE, run_frontend_chronogazer: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: Hub の lib/navLayout.ts',
		['apps/banto-hub/src/lib/navLayout.ts'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: ChronoGazer の lib/navLayout.ts',
		['apps/chronogazer/src/lib/navLayout.ts'],
		{ ...NONE, run_frontend_chronogazer: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: Hub の lib/commands.ts',
		['apps/banto-hub/src/lib/commands.ts'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: ChronoGazer の lib/components/Header.svelte',
		['apps/chronogazer/src/lib/components/Header.svelte'],
		{ ...NONE, run_frontend_chronogazer: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: Hub の lib/components/DemoOutOfScope.svelte',
		['apps/banto-hub/src/lib/components/DemoOutOfScope.svelte'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: Hub の routes/(app)/+layout.svelte',
		['apps/banto-hub/src/routes/(app)/+layout.svelte'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: ChronoGazer の routes/(app)/+layout.svelte',
		['apps/chronogazer/src/routes/(app)/+layout.svelte'],
		{ ...NONE, run_frontend_chronogazer: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'公開の関門に効く: Hub の routes/+page.ts',
		['apps/banto-hub/src/routes/+page.ts'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: true }
	],
	[
		'画面だけの変更はデモの E2E を走らせない',
		['apps/banto-hub/src/routes/(app)/tags/+page.svelte'],
		{ ...NONE, run_frontend_hub: true, run_e2e_hub: true }
	],
	[
		'デモの E2E だけの変更',
		['e2e/tests-demo-pages/hub.spec.ts', 'e2e/demo-pages.playwright.config.ts'],
		{ ...NONE, run_e2e_hub: true, run_e2e_chronogazer: true, run_e2e_demo_pages: true }
	],
	[
		'crates の変更は、そのパッケージと逆依存だけ（banto-tags）',
		['crates/banto-tags/src/lib.rs'],
		{
			...NONE,
			run_rust: true,
			rust_args: [
				'-p banto-hub-core',
				'-p banto-hub-host',
				'-p banto-hub-shell',
				'-p banto-hub-sink',
				'-p banto-tags',
				'-p chronogazer',
				'-p chronogazer-core',
				'-p chronogazer-elev'
			].join(' '),
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true,
			run_e2e_chronogazer: true
		}
	],
	[
		'banto-instance-lock だけ（両アプリの core に届く）',
		['crates/banto-instance-lock/src/lib.rs'],
		{
			...NONE,
			run_rust: true,
			rust_args: [
				'-p banto-hub-core',
				'-p banto-hub-host',
				'-p banto-hub-shell',
				'-p banto-hub-sink',
				'-p banto-instance-lock',
				'-p chronogazer',
				'-p chronogazer-core',
				'-p chronogazer-elev'
			].join(' '),
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true,
			run_e2e_chronogazer: true
		}
	],
	[
		'banto-secret-store だけ（R2b-1b から banto-hub-core（`src/secrets.rs`）とその逆依存に届く。windows-latest で DPAPI の封印のテストが走る）',
		['crates/banto-secret-store/src/acl.rs', 'crates/banto-secret-store/Cargo.toml'],
		{
			...NONE,
			run_rust: true,
			rust_args: [
				'-p banto-hub-core',
				'-p banto-hub-host',
				'-p banto-hub-shell',
				'-p banto-hub-sink',
				'-p banto-secret-store'
			].join(' '),
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true
		}
	],
	[
		'banto-db-source（R2a-3a の新 crate。db_source の逆依存の hub-core・host・shell と、hub-core を dev-dependency に持つ sink に届き、PostgreSQL のジョブが走る）',
		['crates/banto-db-source/src/ladder.rs', 'crates/banto-db-source/Cargo.toml'],
		{
			...NONE,
			run_rust: true,
			rust_args: [
				'-p banto-db-source',
				'-p banto-hub-core',
				'-p banto-hub-host',
				'-p banto-hub-shell',
				'-p banto-hub-sink'
			].join(' '),
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true
		}
	],
	[
		'banto-safe-root（#623 PR-1a の新 crate。hub・chronogazer の両方に届く）',
		['crates/banto-safe-root/src/acl.rs', 'crates/banto-safe-root/Cargo.toml'],
		{
			...NONE,
			run_rust: true,
			rust_args: [
				'-p banto-hub-core',
				'-p banto-hub-host',
				'-p banto-hub-shell',
				'-p banto-hub-sink',
				'-p banto-safe-root',
				'-p banto-secret-store',
				'-p chronogazer',
				'-p chronogazer-core',
				'-p chronogazer-elev'
			].join(' '),
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true,
			run_e2e_chronogazer: true
		}
	],
	[
		'banto-service-elev（dev-dependency を辿って banto-safe-root・banto-secret-store の逆依存まで届く）',
		['crates/banto-service-elev/src/win.rs'],
		{
			...NONE,
			run_rust: true,
			rust_args: [
				'-p banto-hub-core',
				'-p banto-hub-host',
				'-p banto-hub-shell',
				'-p banto-hub-sink',
				'-p banto-safe-root',
				'-p banto-secret-store',
				'-p banto-service-elev',
				'-p chronogazer',
				'-p chronogazer-core',
				'-p chronogazer-elev'
			].join(' '),
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true,
			run_e2e_chronogazer: true
		}
	],
	[
		'banto-tagclient（sink に届くので PostgreSQL は走る。R2b-1b から banto-hub-bootstrap → banto-secret-store → banto-hub-core の辺で hub 側と hub の E2E も走る）',
		['crates/banto-tagclient/src/lib.rs'],
		{
			...NONE,
			run_rust: true,
			rust_args: [
				'-p banto-hub-bootstrap',
				'-p banto-hub-core',
				'-p banto-hub-host',
				'-p banto-hub-shell',
				'-p banto-hub-sink',
				'-p banto-secret-store',
				'-p banto-tagclient'
			].join(' '),
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true
		}
	],
	[
		'banto-driver-api（R1-1 の公開 crate。MSRV / semver の driver-api ジョブが走る。R1-3b から core が直接依存するので hub 側も走る。R2b-1c から banto-tags が依存するので、その逆依存の chronogazer も走る）',
		['crates/banto-driver-api/src/types.rs', 'crates/banto-driver-api/CHANGELOG.md'],
		{
			...NONE,
			run_rust: true,
			rust_args:
				'-p banto-driver-api -p banto-driver-conformance -p banto-driver-engine -p banto-driver-modbus -p banto-driver-slmp -p banto-drivers -p banto-hub-core -p banto-hub-host -p banto-hub-shell -p banto-hub-sink -p banto-plc -p banto-tags -p chronogazer -p chronogazer-core -p chronogazer-elev',
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true,
			run_e2e_chronogazer: true,
			run_driver_api: true
		}
	],
	[
		'banto-driver-conformance（R1-2 の公開 crate。driver-api ジョブが走る。R1-5 から Modbus / SLMP のドライバが dev-dependency で使うので、その逆依存の hub 側も走る。R2b-0 で外れた banto-hub-core は、R2a-2a から PushDriver の適合テストの dev-dependency で戻る）',
		[
			'crates/banto-driver-conformance/src/frame.rs',
			'crates/banto-driver-conformance/CHANGELOG.md'
		],
		{
			...NONE,
			run_rust: true,
			rust_args:
				'-p banto-driver-conformance -p banto-driver-modbus -p banto-driver-slmp -p banto-drivers -p banto-hub-core -p banto-hub-host -p banto-hub-shell -p banto-hub-sink',
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true,
			run_driver_api: true
		}
	],
	[
		'banto-drivers（R1-3b の内部 crate）は hub の 3 パッケージが使う（host は normal、sink は dev。banto-hub-core は R2b-0 で dev からも外した）。公開 crate ではないので driver-api ジョブは走らない',
		['crates/banto-drivers/src/lib.rs'],
		{
			...NONE,
			run_rust: true,
			rust_args: '-p banto-drivers -p banto-hub-host -p banto-hub-shell -p banto-hub-sink',
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true
		}
	],
	[
		'banto-driver-modbus（R1-6 の行、R2b-0 で書き換え。lib.rs だけの変更。banto-drivers 経由で hub の 3 パッケージ（host・shell・sink）へ届く。banto-hub-core は banto-drivers に dev-dependency でも依存しないので入らない。Hub の E2E は host が対象なので走る）',
		['crates/banto-driver-modbus/src/lib.rs'],
		{
			...NONE,
			run_rust: true,
			rust_args:
				'-p banto-driver-modbus -p banto-drivers -p banto-hub-host -p banto-hub-shell -p banto-hub-sink',
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true
		}
	],
	[
		'banto-driver-wasm は registry を通じて Hub host・shell・sink へ届く',
		['crates/banto-driver-wasm/src/lib.rs'],
		{
			...NONE,
			run_rust: true,
			rust_args:
				'-p banto-driver-wasm -p banto-drivers -p banto-hub-host -p banto-hub-shell -p banto-hub-sink' +
				WASM_FEATURES,
			run_wasm: true,
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true
		}
	],
	[
		'banto-driver-api の逆依存（banto-plc）だけの変更では driver-api ジョブは走らない',
		['crates/banto-plc/src/decode.rs'],
		{ ...NONE, run_rust: true, rust_args: '-p banto-plc' }
	],
	[
		'逆依存の無い crate はその crate だけ',
		['crates/banto-rtsp/src/lib.rs'],
		{ ...NONE, run_rust: true, rust_args: '-p banto-rtsp' }
	],
	['crates/ の下でどのパッケージにも属さないパスは全体', ['crates/README.md'], ALL_BUT_FRONTEND()],
	[
		'グラフに無い crate（新しく足した等）は全体',
		['crates/banto-new/src/lib.rs'],
		ALL_BUT_FRONTEND()
	],
	[
		'crates + root の Cargo.toml は全体（root が勝つ）',
		['crates/banto-rtsp/Cargo.toml', 'Cargo.toml'],
		ALL_BUT_FRONTEND()
	],
	[
		'crates + hub の app は和集合',
		['crates/banto-secret-store/src/lib.rs', 'apps/banto-hub/core/src/lib.rs'],
		{
			...NONE,
			run_frontend_hub: true,
			run_rust: true,
			rust_args: [
				'-p banto-hub-core',
				'-p banto-hub-host',
				'-p banto-hub-shell',
				'-p banto-hub-sink',
				'-p banto-secret-store',
				'-p banto-tagclient'
			].join(' '),
			run_rust_db_source: true,
			run_linux_clippy: true,
			run_e2e_hub: true
		}
	],
	[
		'chronogazer の elev だけ（昇格の境界）',
		['apps/chronogazer/elev/src/lib.rs'],
		{
			...NONE,
			run_rust: true,
			rust_args: CHRONO_RUST,
			run_linux_clippy: true,
			run_frontend_chronogazer: true,
			run_e2e_chronogazer: true
		}
	],

	// --- それ以外
	[
		'banto-hub-sink だけ',
		['apps/banto-hub-sink/src/main.rs'],
		{ ...NONE, run_rust: true, rust_args: '-p banto-hub-sink', run_rust_db_source: true }
	],
	// #1439: 警報サーバーは Rust だけ（フロント・E2E・DB のジョブは走らせない）。
	[
		'banto-alarm-server だけ',
		['apps/banto-alarm-server/core/src/lib.rs'],
		{
			...NONE,
			run_rust: true,
			rust_args: '-p banto-alarm-server-core -p banto-alarm-server-host'
		}
	],
	// R2a-3c: 突き合わせのテスト（§10.4、R2a の完了条件）は PostgreSQL のジョブで走る。
	[
		'banto-hub-sink の統合テストだけ',
		['apps/banto-hub-sink/tests/bridge_parity.rs'],
		{ ...NONE, run_rust: true, rust_args: '-p banto-hub-sink', run_rust_db_source: true }
	],
	['Cargo.lock', ['Cargo.lock'], ALL_BUT_FRONTEND()],
	['root Cargo.toml', ['Cargo.toml'], ALL_BUT_FRONTEND()],
	['rust-toolchain.toml', ['rust-toolchain.toml'], ALL_BUT_FRONTEND()],
	['proto', ['proto/tagserver/v1/tagserver.proto'], ALL_BUT_FRONTEND()],
	['.cargo', ['.cargo/config.toml'], ALL_BUT_FRONTEND()],
	['.config (nextest)', ['.config/nextest.toml'], ALL_BUT_FRONTEND()],
	[
		'pnpm-lock.yaml',
		['pnpm-lock.yaml'],
		{
			...NONE,
			run_frontend_hub: true,
			run_frontend_chronogazer: true,
			run_e2e_hub: true,
			run_e2e_chronogazer: true,
			run_e2e_demo_pages: true
		}
	],
	[
		'eslint.config.js',
		['eslint.config.js'],
		{
			...NONE,
			run_frontend_hub: true,
			run_frontend_chronogazer: true,
			run_e2e_hub: true,
			run_e2e_chronogazer: true,
			run_e2e_demo_pages: true
		}
	],
	['.github の変更はフル', ['.github/workflows/ci.yml'], ALL],
	['OPC UA interop 専用 workflow の変更はフル', ['.github/workflows/opcua-interop.yml'], ALL],
	['判定スクリプト自身もフル', ['.github/scripts/ci-changes.mjs'], ALL],
	['scripts/ はフル', ['scripts/build-release.ps1'], ALL],
	['どの規則にも当たらないパスはフル', ['some-new-dir/file.txt'], ALL],
	[
		'OPC UA interop の依存・試験ファイルだけ',
		['interop/opcua/requirements.txt', 'interop/opcua/smoke.py'],
		NONE
	],
	['未知の interop パスはフル', ['interop/other/smoke.py'], ALL],
	['.gitattributes はフル', ['.gitattributes'], ALL],
	[
		'hub の E2E だけ',
		['e2e/tests-banto-hub/banto-hub-smoke.spec.ts'],
		{ ...NONE, run_e2e_hub: true }
	],
	[
		'hub の Playwright 設定',
		['e2e/banto-hub.playwright.config.ts'],
		{ ...NONE, run_e2e_hub: true }
	],
	['chronogazer の E2E だけ', ['e2e/tests/smoke.spec.ts'], { ...NONE, run_e2e_chronogazer: true }],
	[
		'chronogazer の Playwright 設定',
		['e2e/playwright.config.ts'],
		{ ...NONE, run_e2e_chronogazer: true }
	],
	[
		'chronogazer の閲覧公開 E2E（spec と config）',
		['e2e/tests-public-viewer/public-viewer.spec.ts', 'e2e/public-viewer.playwright.config.ts'],
		{ ...NONE, run_e2e_chronogazer: true }
	],
	[
		'chronogazer のサービス接続 E2E（spec と config、#392 B2-2）',
		[
			'e2e/tests-chronogazer-server/local-grant.spec.ts',
			'e2e/chronogazer-server.playwright.config.ts'
		],
		{ ...NONE, run_e2e_chronogazer: true }
	],
	[
		'E2E 共通（tsconfig）は両方',
		['e2e/tsconfig.json'],
		{ ...NONE, run_e2e_hub: true, run_e2e_chronogazer: true }
	],
	['E2E の README は docs', ['e2e/README.md'], NONE],
	['.claude の設定は docs 扱い', ['.claude/launch.json'], NONE],
	[
		'hub と chronogazer の両方',
		['apps/banto-hub/src/app.css', 'apps/chronogazer/src/app.css'],
		{
			...NONE,
			run_frontend_hub: true,
			run_frontend_chronogazer: true,
			run_e2e_hub: true,
			run_e2e_chronogazer: true
		}
	],
	[
		'docs + crates なら crates 側',
		['docs/plan.md', 'crates/banto-rtsp/src/lib.rs'],
		{ ...NONE, run_rust: true, rust_args: '-p banto-rtsp' }
	],
	['Windows 区切りでも同じ判定', ['apps\\banto-hub-sink\\src\\main.rs'], null],
	['変更 0 件（空行だけ）', ['', '  '], NONE]
];

function ALL_BUT_FRONTEND() {
	return {
		...ALL,
		run_frontend_hub: false,
		run_frontend_chronogazer: false,
		run_e2e_demo_pages: false
	};
}

for (const [name, files, expected] of TABLE) {
	test(`PR: ${name}`, () => {
		const got = classify({ event: 'pull_request', files, graph: G }).jobs;
		const want = expected ?? {
			...NONE,
			run_rust: true,
			rust_args: '-p banto-hub-sink',
			run_rust_db_source: true
		};
		assert.deepEqual(got, want);
	});
}

test('push（main）で docs だけなら PR の docs だけと同じ', () => {
	const files = ['docs/plan.md', 'docs/hub/tag-server-design.md', 'README.md'];
	const r = classify({ event: 'push', files });
	assert.equal(r.forced, null);
	assert.deepEqual(r.jobs, NONE);
	assert.deepEqual(r.jobs, classify({ event: 'pull_request', files }).jobs);
});

test('push（main）で docs 以外が 1 つでも混ざればフル', () => {
	for (const other of [
		'crates/banto-rtsp/src/lib.rs',
		'.github/workflows/ci.yml',
		'unknown-dir/foo.bin'
	]) {
		const r = classify({ event: 'push', files: ['docs/plan.md', 'README.md', other] });
		assert.ok(r.forced, other);
		assert.deepEqual(r.jobs, ALL, other);
	}
});

test('push（main）で差分が無い・取れないときはフル', () => {
	assert.deepEqual(classify({ event: 'push', files: null }).jobs, ALL);
	assert.deepEqual(classify({ event: 'push', files: [] }).jobs, ALL);
	assert.deepEqual(classify({ event: 'push', files: [''] }).jobs, ALL);
});

test('PR 以外の起動（workflow_dispatch 等）はフル', () => {
	// 手動の実行（workflow_dispatch）だけ run_wasm も真（2026-12-06 凍結中の条件）。
	assert.deepEqual(classify({ event: 'workflow_dispatch', files: null }).jobs, {
		...ALL,
		rust_args: WS_WASM,
		run_wasm: true
	});
	assert.deepEqual(classify({ event: 'merge_group', files: ['docs/plan.md'] }).jobs, ALL);
});

test('PR で差分が取れなかったらフル', () => {
	const r = classify({ event: 'pull_request', files: null });
	assert.deepEqual(r.jobs, ALL);
	assert.ok(r.forced);
});

test('banto-hub-sink は banto-hub に誤って当たらない', () => {
	const { areas } = classifyAreas(['apps/banto-hub-sink/Cargo.toml']);
	assert.equal(areas.hub, false);
	assert.equal(areas.hub_sink, true);
});

// 今リポジトリにある全ファイルが、フォールバック（どの規則にも当たらない）に
// 落ちずに明示の規則で分類されること。新しいトップレベルのディレクトリや
// 設定ファイルを足したら、ここで気付いて RULES に足す（落ちても CI 上は
// フル CI になるだけで危険側ではないが、判定表を網羅に保つため）。
test('リポジトリの全ファイルが明示の規則に当たる', (t) => {
	let files;
	try {
		files = execFileSync('git', ['ls-files'], { encoding: 'utf8' }).split('\n');
	} catch {
		t.skip('git ls-files が使えない');
		return;
	}
	const unmatched = classifyAreas(files)
		.matches.filter((m) => m.why.startsWith('どの規則にも当たらない'))
		.map((m) => m.file);
	assert.deepEqual(unmatched, []);
});

// RUST_PACKAGES・JOB_PACKAGES の名前が workspace の実在パッケージと一致すること（改名で
// `cargo -p` が「そんなパッケージは無い」と落ちる / 対象から漏れるのを防ぐ）。
test('RUST_PACKAGES・JOB_PACKAGES は workspace の実在パッケージ', () => {
	const names = new Set(real().packages.map((p) => p.name));
	for (const pkgs of [...Object.values(RUST_PACKAGES), ...Object.values(JOB_PACKAGES)]) {
		for (const p of pkgs) assert.ok(names.has(p), `${p} は workspace に無い`);
	}
});

// --- 共有 crate の依存グラフ（2026-10-16 オーナー決定）

test('push（main）は crates/ の変更でもグラフに関係なくフル', () => {
	const r = classify({ event: 'push', files: ['crates/banto-rtsp/src/lib.rs'], graph: G });
	assert.deepEqual(r.jobs, ALL);
});

test('グラフが無い（cargo metadata の失敗）なら crates/ の変更は全体', () => {
	const r = classify({ event: 'pull_request', files: ['crates/banto-rtsp/src/lib.rs'] });
	assert.deepEqual(r.jobs, ALL_BUT_FRONTEND());
	assert.match(r.crates.fallback ?? '', /依存グラフが無い/);
});

test(`逆依存が workspace の ${RDEPS_FULL_RATIO * 100}% 以上に届くなら全体`, () => {
	// 5 パッケージのうち base を変えると 4/5 = 80% に届く。
	const g = {
		packages: [
			{ name: 'base', dir: 'crates/base', deps: [] },
			{ name: 'a', dir: 'crates/a', deps: ['base'] },
			{ name: 'b', dir: 'crates/b', deps: ['a'] },
			{ name: 'c', dir: 'crates/c', deps: ['base'] },
			{ name: 'lone', dir: 'crates/lone', deps: [] }
		]
	};
	const r = classify({ event: 'pull_request', files: ['crates/base/src/lib.rs'], graph: g });
	assert.equal(r.jobs.rust_args, WS);
	assert.equal(r.jobs.run_e2e_hub, true);
	assert.match(r.crates.fallback ?? '', /4\/5/);
	// 2/5 = 40% なら -p のまま。
	const r2 = classify({ event: 'pull_request', files: ['crates/a/src/lib.rs'], graph: g });
	assert.equal(r2.jobs.rust_args, '-p a -p b');
	assert.equal(r2.jobs.run_e2e_hub, false);
	assert.equal(r2.crates.fallback, null);
});

test('graphFromMetadata は workspace の path 依存だけを normal・dev・build の別なく辺にする', () => {
	const meta = {
		workspace_root: 'D:\\ws',
		workspace_members: ['x', 'y', 'z'],
		packages: [
			{
				id: 'x',
				name: 'x',
				manifest_path: 'D:\\ws\\crates\\x\\Cargo.toml',
				dependencies: [
					{ name: 'serde', path: null, kind: null },
					{ name: 'outside', path: 'D:\\elsewhere\\outside', kind: null }
				]
			},
			{
				id: 'y',
				name: 'y',
				manifest_path: 'D:\\ws\\apps\\y\\core\\Cargo.toml',
				dependencies: [
					{ name: 'x', path: 'D:\\ws\\crates\\x', kind: 'dev' },
					{ name: 'x', path: 'D:\\ws\\crates\\x', kind: null, target: 'cfg(windows)' }
				]
			},
			{
				id: 'z',
				name: 'z',
				manifest_path: 'D:/ws/apps/z/Cargo.toml',
				dependencies: [{ name: 'y', rename: 'yy', path: 'D:/ws/apps/y/core/', kind: 'build' }]
			}
		]
	};
	assert.deepEqual(graphFromMetadata(meta), {
		packages: [
			{ name: 'x', dir: 'crates/x', deps: [] },
			{ name: 'y', dir: 'apps/y/core', deps: ['x'] },
			{ name: 'z', dir: 'apps/z', deps: ['y'] }
		]
	});
});

test('ファイルの持ち主はディレクトリの最長一致（前方一致の取り違えをしない）', () => {
	const g = {
		packages: [
			{ name: 'outer', dir: 'apps/hub', deps: [] },
			{ name: 'inner', dir: 'apps/hub/core', deps: [] },
			{ name: 'tags', dir: 'crates/banto-tags', deps: [] }
		]
	};
	assert.equal(owningPackage(g, 'apps/hub/core/src/lib.rs'), 'inner');
	assert.equal(owningPackage(g, 'apps/hub/src/x.rs'), 'outer');
	assert.equal(owningPackage(g, 'crates/banto-tagsx/src/lib.rs'), null);
	assert.equal(owningPackage(g, 'crates/README.md'), null);
});

test('ルートがパッケージでも、crates/ の下の非パッケージパスの持ち主にしない', () => {
	const g = {
		packages: [
			{ name: 'rootpkg', dir: '', deps: [] },
			{ name: 'tags', dir: 'crates/banto-tags', deps: [] }
		]
	};
	// crates/ の下でどのパッケージにも属さないパスは null（= 全体に倒れる）。
	assert.equal(owningPackage(g, 'crates/README.md'), null);
	assert.equal(owningPackage(g, 'crates/banto-tagsx/src/lib.rs'), null);
	assert.equal(owningPackage(g, 'crates/banto-tags/src/lib.rs'), 'tags');
	// crates/ の外のルート直下はルートのパッケージのもの。
	// （関数単体の挙動を固定するだけ。本番では resolveCrates に crates 領域のファイルしか
	// 渡らないので、この分岐は通らない。#647）
	assert.equal(owningPackage(g, 'src/main.rs'), 'rootpkg');
	// 判定全体でも rust_all に倒れる。
	const r = classify({ event: 'pull_request', files: ['crates/README.md'], graph: g });
	assert.equal(r.jobs.rust_args, WS);
	assert.equal(r.areas.rust_all, true);
});

test('今のルートは仮想マニフェスト（ルートのパッケージが無い）', () => {
	assert.equal(
		real().packages.some((p) => p.dir === ''),
		false,
		'ルートがパッケージになった。owningPackage のルートの扱い（#640）を見直す'
	);
});

test('パスの正規化は classifyAreas と crates/ の検出で同じ（バックスラッシュ区切り・前後の空白）', () => {
	assert.equal(
		normalizePath('  crates\\banto-tags\\src\\lib.rs \r\n'),
		'crates/banto-tags/src/lib.rs'
	);
	for (const f of ['crates/x/a.rs', 'crates\\x\\a.rs', '  crates/x/a.rs\r', ' crates\\x\\a.rs ']) {
		assert.equal(touchesCrates([f]), true, JSON.stringify(f));
		assert.equal(classifyAreas([f]).matches[0].areas[0], 'crates', JSON.stringify(f));
	}
	for (const f of ['apps/crates/a.rs', 'docs/crates/a.md', 'cratesx/a.rs', '']) {
		assert.equal(touchesCrates([f]), false, JSON.stringify(f));
	}
	assert.equal(touchesCrates(['docs/a.md', ' crates\\x\\a.rs']), true);
});

test('固定のグラフ G は実グラフの一部（辺が実在する）', () => {
	const byName = new Map(real().packages.map((p) => [p.name, p]));
	for (const p of G.packages) {
		const r = byName.get(p.name);
		assert.ok(r, `${p.name} は実グラフに無い`);
		assert.equal(p.dir, r.dir, `${p.name} のディレクトリ`);
		for (const d of p.deps) assert.ok(r.deps.includes(d), `${p.name} → ${d} は実グラフに無い`);
	}
});

test('実グラフ: 主な crate の逆依存が期待のパッケージを含む', () => {
	const g = real();
	const want = {
		'banto-safe-root': [
			'banto-secret-store',
			'chronogazer-core',
			'chronogazer',
			'chronogazer-elev',
			'banto-hub-core',
			'banto-hub-sink'
		],
		// R2b-1b から banto-hub-core（`src/secrets.rs`）が使う。chronogazer は #1324 段 5 で外れた。
		'banto-secret-store': ['banto-hub-core', 'banto-hub-host', 'banto-hub-shell'],
		// R2a-3a: db_source（hub-core）が使い、host・shell が hub-core を経由する。sink は
		// R2a-3b から DB ブリッジが直接使う（hub-core は dev-dependency）。
		'banto-db-source': ['banto-hub-core', 'banto-hub-host', 'banto-hub-shell', 'banto-hub-sink'],
		'banto-instance-lock': [
			'chronogazer-core',
			'chronogazer',
			'chronogazer-elev',
			'banto-hub-core',
			'banto-hub-shell',
			'banto-hub-sink'
		],
		'banto-service-control': [
			'chronogazer-core',
			'chronogazer',
			'chronogazer-elev',
			'banto-hub-core',
			'banto-hub-shell',
			'banto-hub-sink'
		],
		// dev-dependency（banto-safe-root → banto-service-elev）を辿る。
		'banto-service-elev': [
			'banto-safe-root',
			'banto-secret-store',
			'chronogazer-core',
			'banto-hub-core'
		],
		// dev の辺（banto-hub-sink → banto-tags）も辿る。
		'banto-tags': ['banto-hub-core', 'banto-hub-sink', 'chronogazer-core']
	};
	for (const [crate, users] of Object.entries(want)) {
		const got = reverseDeps(g, [crate]);
		for (const u of users) assert.ok(got.has(u), `${crate} の逆依存に ${u} が無い`);
		assert.ok(got.size < g.packages.length, `${crate} の逆依存が workspace 全体になった`);
	}
});

test('実グラフ: banto-driver-api は依存ゼロ、engine と conformance は公開 crate だけに依存し、変更すると driver-api ジョブが走る', () => {
	const g = real();
	const api = g.packages.find((p) => p.name === 'banto-driver-api');
	assert.ok(api, 'banto-driver-api が workspace に無い');
	assert.deepEqual(
		api.deps,
		[],
		'banto-driver-api に workspace の依存ができた（公開できなくなる）'
	);
	assert.ok(reverseDeps(g, ['banto-driver-api']).has('banto-plc'));
	// R2b-3b-core: 適合テストも本物の実行系を使い、公開する crate だけに依存する。
	const conformance = g.packages.find((p) => p.name === 'banto-driver-conformance');
	assert.ok(conformance, 'banto-driver-conformance が workspace に無い');
	assert.deepEqual(
		conformance.deps,
		['banto-driver-api', 'banto-driver-engine'],
		'banto-driver-conformance に公開対象以外の workspace の依存ができた'
	);
	const engine = g.packages.find((p) => p.name === 'banto-driver-engine');
	assert.ok(engine, 'banto-driver-engine が workspace に無い');
	assert.deepEqual(engine.deps, ['banto-driver-api']);
	const engineChange = classify({
		event: 'pull_request',
		files: ['crates/banto-driver-engine/src/lib.rs'],
		graph: g
	});
	assert.equal(engineChange.jobs.run_driver_api, true);
	assert.ok(engineChange.jobs.rust_args.includes('-p banto-driver-engine'));
	assert.ok(engineChange.jobs.rust_args.includes('-p banto-driver-conformance'));
	assert.ok(engineChange.jobs.rust_args.includes('-p banto-broker'));
	// 公開 crate の専用ジョブは engine 自身も明示して MSRV/features/semver を確認する。
	const workflow = readFileSync(new URL('../workflows/ci.yml', import.meta.url), 'utf8');
	const driverStart = workflow.indexOf('  driver-api:');
	assert.notEqual(driverStart, -1, 'driver-api ジョブが無い');
	const remainingJobs = workflow.slice(driverStart + '  driver-api:'.length);
	const nextJob = remainingJobs.search(/^ {2}[a-zA-Z0-9_-]+:/m);
	assert.notEqual(nextJob, -1, 'driver-api の次のジョブが無い');
	const driverJob = workflow.slice(driverStart, driverStart + '  driver-api:'.length + nextJob);
	assert.match(
		driverJob,
		/cargo check -p banto-driver-api -p banto-driver-engine -p banto-driver-conformance/
	);
	assert.match(
		driverJob,
		/for pkg in banto-driver-api banto-driver-engine banto-driver-conformance;/
	);
	assert.equal(
		classify({
			event: 'pull_request',
			files: ['crates/banto-driver-conformance/src/lib.rs'],
			graph: g
		}).jobs.run_driver_api,
		true
	);
	const jobs = classify({
		event: 'pull_request',
		files: ['crates/banto-driver-api/src/lib.rs'],
		graph: g
	}).jobs;
	assert.equal(jobs.run_driver_api, true);
	assert.equal(jobs.run_rust, true);
});

test('実グラフ: crates/ の下の追跡ファイルはすべてどれかのパッケージに属する', (t) => {
	let files;
	try {
		files = execFileSync('git', ['ls-files', 'crates'], { encoding: 'utf8', cwd: REPO_ROOT })
			.split('\n')
			.filter((f) => f !== '');
	} catch {
		t.skip('git ls-files が使えない');
		return;
	}
	const g = real();
	assert.deepEqual(
		files.filter((f) => owningPackage(g, f) === null),
		[]
	);
});

test('WASM crate の変更は Hub host を選び、固定ゲストの ignored 接続試験を明示実行する', () => {
	const jobs = classify({
		event: 'pull_request',
		files: ['crates/banto-driver-wasm/src/lib.rs'],
		graph: real()
	}).jobs;
	assert.equal(jobs.run_rust, true);
	assert.ok(jobs.rust_args.includes('-p banto-hub-host'));
	const workflow = readFileSync(new URL('../workflows/ci.yml', import.meta.url), 'utf8');
	const jobStart = workflow.indexOf('\n  rust-wasm:\n');
	const jobEnd = workflow.indexOf('\n  rust-test:\n', jobStart);
	assert.ok(jobStart > 0 && jobEnd > jobStart, 'rust-wasm ジョブがない');
	const job = workflow.slice(jobStart, jobEnd);
	// #ci-speed（2026-10-28）: 別ジョブ rust-wasm に切り出した。条件はジョブ側（run_wasm）。
	assert.ok(
		job.includes("if: needs.changes.outputs.run_wasm == 'true'"),
		'rust-wasm のジョブ条件が run_wasm でない'
	);
	// ステップの範囲（名前で切り出す）。ゲストの照合・ビルドと nextest の実行は別ステップ。
	const stepRange = (/** @type {string} */ name, /** @type {string | null} */ next) => {
		const s = job.indexOf(`      - name: ${name}\n`);
		assert.ok(s > 0, `ステップがない: ${name}`);
		const e = next === null ? job.length : job.indexOf(`      - name: ${next}\n`, s);
		assert.ok(e > s, `ステップの終わりがない: ${name}`);
		return job.slice(s, e);
	};
	const build = stepRange('Build and verify WASM guests', 'Save WASM guest components');
	const test = stepRange('test (WASM Hub components)', null);
	const jobEnv = job.slice(0, job.indexOf('    steps:\n'));
	// ピンの SHA は job の env に 1 回だけ書き、ビルドのステップはそれを参照する。
	const pins = {
		WIT_MAIN: '3b7f0f6120af689fdd7a807cff7837657242c6b2',
		MODBUS_BASE: '5233d55a4d1c278c473e9c44df608c1423c1a629'
	};
	for (const [name, sha] of Object.entries(pins)) {
		assert.ok(
			jobEnv.includes(`      WASM_GUEST_PIN_${name}: '${sha}'\n`),
			`job env のピン: ${name}`
		);
		assert.ok(build.includes(`$env:WASM_GUEST_PIN_${name}`), `ビルドが env を使わない: ${name}`);
		assert.ok(!build.includes(sha), `ビルドのステップに SHA の直書き: ${name}`);
		assert.ok(!test.includes(sha), `テストのステップに SHA の直書き: ${name}`);
	}
	assert.equal(jobEnv.match(/^ {6}WASM_GUEST_PIN_\w+: '[0-9a-f]{40}'$/gm)?.length, 13);
	// #902: 固定の driver.wit は guest main と同じか、古い WIT のときだけ差し替える。
	assert.match(build, /\$canonicalSha = \$env:WASM_GUEST_PIN_WIT_MAIN\n/);
	assert.match(build, /\$sha = \$env:WASM_GUEST_PIN_MODBUS_BASE\n/);
	assert.match(build, /\$legacyDriverWit = '313a79ed545a366c938c9bc2d8f86f7c3ca0141e'/);
	assert.match(build, /function Enter-GuestPin/);
	assert.match(build, /Enter-GuestPin \$sha 'canonical guest'/);
	for (const label of ['read WIT mismatch', 'WIT swap failed', 'swapped WIT mismatch']) {
		assert.ok(build.includes(label), `pin guard missing: ${label}`);
	}
	for (const revision of [
		'${canonicalSha}:wit/driver.wit',
		'HEAD:crates/banto-driver-wasm/wit/driver.wit',
		'${sha}:component/manifest.json',
		'HEAD:crates/banto-driver-wasm/tests/manifest.json'
	]) {
		assert.ok(build.includes(revision), `blob reference missing: ${revision}`);
	}
	for (const label of [
		'canonical WIT blob lookup failed',
		'host WIT blob lookup failed',
		'canonical manifest blob lookup failed',
		'host manifest blob lookup failed'
	]) {
		assert.ok(build.includes(label), `Git error guard missing: ${label}`);
	}
	assert.doesNotMatch(build, /Get-FileHash/);
	assert.match(build, /canonical WIT and host WIT differ/);
	assert.match(build, /canonical manifest and host manifest differ/);
	// ゲストの toolchain は env の 1.98.1 を使い、ビルドは cargo +<toolchain> build。
	assert.ok(jobEnv.includes("      WASM_GUEST_TOOLCHAIN: '1.98.1'\n"));
	assert.match(build, /cargo "\+\$\(\$env:WASM_GUEST_TOOLCHAIN\)" build/);
	assert.match(build, /\$wasmToolsVersion = wasm-tools --version/);
	assert.ok(build.includes("'^wasm-tools ' + [regex]::Escape($env:WASM_TOOLS_VERSION)"));
	assert.match(build, /wasm-tools version mismatch/);
	// テストは rust-test-build の nextest archive を走らせる（ここではビルドしない）。
	assert.doesNotMatch(test, /cargo "?\+/);
	assert.doesNotMatch(test, /cargo build|cargo test/);
	assert.ok(test.includes('--run-ignored $RunIgnored'));
	assert.ok(test.includes("[string]$RunIgnored = 'only'"));
	assert.match(test, /--no-tests=fail/);
	// 件数の検査（Invoke-ArchivedTestGroup にまとめた形）。
	assert.ok(test.includes("$hubConn = 'banto-hub-host::t12_connection_test'"));
	assert.match(
		test,
		/Binary = \$hubConn; Name = 'wasm_fc3_connection_test_direct_reuse_and_changed_settings'; Expected = 1 \}/
	);
	assert.match(test, /Binary = 'banto-driver-wasm::component'; Expected = 3 \}/);
	assert.match(test, /did not run as expected/);
});

// 過去の実例（実グラフで引く）。今までの判定は 3 つとも workspace 全体だった。
const PR_622 = [
	'.github/scripts/ci-changes.mjs',
	'.github/scripts/ci-changes.test.mjs',
	'.github/workflows/ci.yml',
	'Cargo.lock',
	'Cargo.toml',
	'apps/banto-hub/core/Cargo.toml',
	'apps/banto-hub/core/src/bin/banto-hub-elev.rs',
	'apps/banto-hub/core/src/service_elevated.rs',
	'apps/chronogazer/README.md',
	'apps/chronogazer/core/src/bin/chronogazer_server/service.rs',
	'apps/chronogazer/core/src/server_service.rs',
	'apps/chronogazer/elev/Cargo.toml',
	'apps/chronogazer/elev/build.rs',
	'apps/chronogazer/elev/chronogazer-elev.manifest',
	'apps/chronogazer/elev/chronogazer-elev.rc',
	'apps/chronogazer/elev/src/lib.rs',
	'apps/chronogazer/elev/src/main.rs',
	'apps/chronogazer/elev/src/tests.rs',
	'apps/chronogazer/elev/src/win.rs',
	'crates/banto-secret-store/Cargo.toml',
	'crates/banto-secret-store/src/acl.rs',
	'crates/banto-service-control/src/install.rs',
	'docs/README.md',
	'docs/chronogazer/chronogazer-service-design.md'
];
const PR_637 = [
	'apps/chronogazer/elev/Cargo.toml',
	'apps/chronogazer/elev/src/lib.rs',
	'apps/chronogazer/elev/src/tests.rs',
	'apps/chronogazer/elev/src/win.rs',
	'crates/banto-secret-store/Cargo.toml',
	'crates/banto-secret-store/src/acl.rs',
	'crates/banto-secret-store/src/acl/guard.rs',
	'crates/banto-secret-store/src/acl/guard/tests.rs',
	'crates/banto-secret-store/src/acl/guard/win.rs',
	'crates/banto-secret-store/src/lib.rs',
	'crates/banto-service-elev/src/lib.rs',
	'crates/banto-service-elev/src/win.rs',
	'docs/chronogazer/chronogazer-service-design.md'
];

test('実例 #622: .github・root の Cargo.toml / Cargo.lock を含むので今までどおりフル', () => {
	assert.deepEqual(classify({ event: 'pull_request', files: PR_622, graph: real() }).jobs, ALL);
});

test('実例 #622 から .github・root の Cargo を除いた部分: 逆依存に絞る', () => {
	const files = PR_622.filter((f) => !/^(\.github\/|Cargo\.(toml|lock)$)/.test(f));
	const g = real();
	const jobs = classify({ event: 'pull_request', files, graph: g }).jobs;
	const pkgs = rustPackages(jobs.rust_args, g);
	for (const p of [
		'banto-secret-store',
		'banto-service-control',
		'banto-hub-core',
		'banto-hub-sink',
		'chronogazer-core',
		'chronogazer-elev'
	]) {
		assert.ok(pkgs.includes(p), `${p} が対象に無い`);
	}
	assert.ok(!pkgs.includes('banto-rtsp'));
	assert.ok(pkgs.length < g.packages.length);
	assert.equal(jobs.run_e2e_hub, true);
	assert.equal(jobs.run_e2e_chronogazer, true);
	assert.equal(jobs.run_rust_db_source, true);
	assert.equal(jobs.run_linux_clippy, true);
});

test('実例 #637（banto-secret-store・banto-service-elev・chronogazer-elev）: 逆依存に絞る', () => {
	const g = real();
	const jobs = classify({ event: 'pull_request', files: PR_637, graph: g }).jobs;
	const pkgs = rustPackages(jobs.rust_args, g);
	for (const p of [
		'banto-secret-store',
		'banto-service-elev',
		'chronogazer-core',
		'chronogazer-elev',
		'chronogazer',
		// banto-service-elev → banto-hub-core（昇格の部品）。
		'banto-hub-core',
		'banto-hub-shell',
		// banto-service-elev →（dev）banto-safe-root → banto-tags（#623 PR3b で banto-tags が
		// banto-safe-root に依存した。dev の辺もたどるのは分類器の決まり）。
		'banto-tags',
		// banto-safe-root → banto-tstore → banto-tsquery（#623 PR4 で banto-tstore が
		// banto-safe-root に依存した）。
		'banto-tstore',
		'banto-tsquery'
	]) {
		assert.ok(pkgs.includes(p), `${p} が対象に無い`);
	}
	for (const p of ['banto-plc', 'banto-rtsp']) {
		assert.ok(!pkgs.includes(p), `${p} は対象に要らない`);
	}
	assert.equal(jobs.run_frontend_hub, false);
	assert.equal(jobs.run_frontend_chronogazer, true);
	assert.equal(jobs.run_e2e_hub, true);
	assert.equal(jobs.run_e2e_chronogazer, true);
});

test('実例: banto-instance-lock だけの変更は両アプリの core と、その逆依存', () => {
	const g = real();
	const jobs = classify({
		event: 'pull_request',
		files: ['crates/banto-instance-lock/src/lib.rs'],
		graph: g
	}).jobs;
	const pkgs = rustPackages(jobs.rust_args, g);
	assert.ok(pkgs.includes('banto-instance-lock'));
	assert.ok(pkgs.includes('chronogazer-core') && pkgs.includes('banto-hub-core'));
	assert.ok(!pkgs.includes('banto-tags') && !pkgs.includes('banto-secret-store'));
	assert.equal(jobs.run_frontend_hub || jobs.run_frontend_chronogazer, false);
	assert.equal(jobs.run_e2e_hub && jobs.run_e2e_chronogazer, true);
});

// `include_str!` / `include_bytes!` で別パッケージのファイルを読む箇所は Cargo の依存に
// 出ない。読まれる側のファイルが変わったとき、読む側のパッケージが Rust の対象に
// 入ることを確かめる（入らなければ RUST_PACKAGES に足す。今は banto-tagclient が
// banto-hub-core の stream.rs を読む 1 か所）。`concat!(env!("CARGO_MANIFEST_DIR"), ..)`
// や実行時の `fs::read` は見ていない。
test('パッケージをまたぐ include_str! / include_bytes! は読む側が対象に入る', (t) => {
	let files;
	try {
		files = execFileSync('git', ['ls-files', '--', 'crates/*.rs', 'apps/*.rs'], {
			encoding: 'utf8',
			cwd: REPO_ROOT
		})
			.split('\n')
			.filter((f) => f !== '');
	} catch {
		t.skip('git ls-files が使えない');
		return;
	}
	const g = real();
	const cross = [];
	for (const file of files) {
		const src = readFileSync(new URL(file, new URL('../../', import.meta.url)), 'utf8');
		for (const m of src.matchAll(/include_(?:str|bytes)!\s*\(\s*"([^"]+)"\s*\)/g)) {
			const target = posix.normalize(posix.join(posix.dirname(file), m[1]));
			const reader = owningPackage(g, file);
			const owner = owningPackage(g, target);
			if (!reader || !owner || reader === owner) continue;
			cross.push(`${reader} ← ${target}`);
			const jobs = classify({ event: 'pull_request', files: [target], graph: g }).jobs;
			assert.ok(
				rustPackages(jobs.rust_args, g).includes(reader),
				`${target} が変わっても ${reader}（${file} が読む）が対象に入らない`
			);
		}
	}
	// 走査が空振りしていないこと（既知の 1 か所を見つける）。
	assert.ok(cross.includes('banto-tagclient ← apps/banto-hub/core/src/stream.rs'), cross.join());
});

test('escapeRegExp は正規表現の特別な文字をすべて文字どおりにする', () => {
	// 特別な文字を全部並べても、エスケープ後は元の文字列にだけ一致する。
	const specials = '.*+?^${}()|[]\\';
	const re = new RegExp('^' + escapeRegExp(specials) + '$');
	assert.ok(re.test(specials));
	assert.ok(!re.test('x'));
	// 1 文字ずつでも、その文字だけに一致して、ほかの文字には一致しない。
	for (const ch of specials) {
		const one = new RegExp('^' + escapeRegExp(ch) + '$');
		assert.ok(one.test(ch), ch);
		assert.ok(!one.test('a'), ch);
	}
	// `crates/` のような特別でない文字はそのまま。ドットは任意の 1 文字にならない。
	assert.equal(escapeRegExp('crates/'), 'crates/');
	assert.ok(!new RegExp('^' + escapeRegExp('a.b') + '$').test('axb'));
});

test('WASM FC3 の wasm-tools は固定版の検証済みバイナリを fallback なしで使う', () => {
	const workflow = readFileSync(new URL('../workflows/ci.yml', import.meta.url), 'utf8');
	const jobStart = workflow.indexOf('\n  rust-wasm:\n');
	const jobEnd = workflow.indexOf('\n  rust-test:\n', jobStart);
	assert.ok(jobStart !== -1 && jobEnd > jobStart);
	const job = workflow.slice(jobStart, jobEnd);
	const installStart = job.indexOf('      - name: Install wasm-tools (verified binary)\n');
	const keyStart = job.indexOf('      - name: Compute WASM guest cache key\n');
	const buildStart = job.indexOf('      - name: Build and verify WASM guests\n');
	const testStart = job.indexOf('      - name: test (WASM Hub components)\n');
	assert.ok(installStart !== -1 && keyStart > installStart && buildStart > keyStart);
	assert.ok(testStart > buildStart);
	// 版は job の env に 1 回だけ。install はそれを参照する。
	const jobEnv = job.slice(0, job.indexOf('    steps:\n'));
	assert.ok(jobEnv.includes("      WASM_TOOLS_VERSION: '1.262.0'\n"));
	const install = job.slice(installStart, keyStart);
	assert.ok(!install.match(/wasm-tools@\d/));
	assert.ok(install.includes('        uses: taiki-e/install-action@v2\n'));
	assert.ok(install.includes('          tool: wasm-tools@${{ env.WASM_TOOLS_VERSION }}\n'));
	assert.ok(install.includes('          checksum: true\n'));
	assert.ok(install.includes('          fallback: none\n'));
	// #ci-speed（2026-10-28）: 条件はステップの `if:` からジョブ rust-wasm の `run_wasm` に移した。
	assert.ok(!install.includes('if: '));
	assert.ok(!job.slice(testStart, testStart + 200).includes('if: needs.changes'));
	assert.ok(job.includes("if: needs.changes.outputs.run_wasm == 'true'"));
	// 版の照合はビルドのステップ（キャッシュに当たっても毎回走る）。
	assert.match(job.slice(buildStart, testStart), /wasm-tools --version/);
	assert.doesNotMatch(workflow, /cargo \+1\.98\.1 install wasm-tools/);
	assert.doesNotMatch(workflow, /wasm-tools@1\.262\.0/);
});

test('WASM ゲストのキャッシュは main だけが保存し、当たっても照合と validate を毎回走らせる', () => {
	const workflow = readFileSync(new URL('../workflows/ci.yml', import.meta.url), 'utf8');
	const jobStart = workflow.indexOf('\n  rust-wasm:\n');
	const jobEnd = workflow.indexOf('\n  rust-test:\n', jobStart);
	const job = workflow.slice(jobStart, jobEnd);
	const at = (/** @type {string} */ name) => {
		const i = job.indexOf(`      - name: ${name}\n`);
		assert.ok(i > 0, `ステップがない: ${name}`);
		return i;
	};
	const keyStart = at('Compute WASM guest cache key');
	const restoreStart = at('Restore WASM guest components');
	const buildStart = at('Build and verify WASM guests');
	const saveStart = at('Save WASM guest components');
	const testStart = at('test (WASM Hub components)');
	assert.ok(keyStart < restoreStart && restoreStart < buildStart);
	assert.ok(buildStart < saveStart && saveStart < testStart);
	const key = job.slice(keyStart, restoreStart);
	const restore = job.slice(restoreStart, buildStart);
	const build = job.slice(buildStart, saveStart);
	const save = job.slice(saveStart, testStart);
	// キー: ピンを名前で全部拾い、数を検査し、fixture をハッシュする。
	assert.ok(key.includes("-like 'WASM_GUEST_PIN_*'"));
	assert.ok(key.includes('hashFiles('));
	assert.match(key, /\$pins\.Count -ne 13/);
	// restore は完全一致のキーだけ（restore-keys で古いキャッシュを拾わない）。
	assert.ok(restore.includes('uses: actions/cache/restore@'));
	assert.ok(restore.includes('key: ${{ steps.guest-key.outputs.key }}'));
	assert.ok(!restore.includes('restore-keys'));
	// save は main だけ。
	assert.ok(save.includes('uses: actions/cache/save@'));
	assert.ok(save.includes("github.ref == 'refs/heads/main'"));
	assert.ok(!save.includes('restore-keys'));
	// キャッシュに当たっても、照合と validate は条件の外で毎回走る。
	assert.ok(!build.includes('if: '), 'ビルドのステップが条件付きになっている');
	for (const guard of [
		'wasm-tools validate $File',
		'wasm-tools component targets $Wit $File --world $world',
		'git -C $guest checkout --quiet --force --detach $pin',
		'canonical WIT and host WIT differ',
		'canonical manifest and host manifest differ',
		'wasm-tools version mismatch'
	]) {
		assert.ok(build.includes(guard), `毎回走らせる検査がない: ${guard}`);
	}
	// cache-hit を見るのは省略してよいもの（cargo build・component new）だけ。validate は見ない。
	const testFn = build.slice(
		build.indexOf('function Test-GuestComponent'),
		build.indexOf('# Guest main:')
	);
	assert.ok(testFn.includes('wasm-tools validate') && !testFn.includes('$guestsCached'));
	const buildFn = build.slice(
		build.indexOf('function Build-GuestComponent'),
		build.indexOf('function Test-GuestComponent')
	);
	assert.ok(buildFn.includes('if ($guestsCached)'));
	assert.ok(buildFn.includes('wasm-tools component new'));
});

// --- run_wasm（2026-11-22 オーナー決定）: WASM に関係する変更のときだけ。
// 以前は `-p banto-hub-host` が入る変更ならすべて走り、host のほかの場所でも約 17 分かかった。

const pr = (/** @type {string[]} */ files) =>
	classify({ event: 'pull_request', files, graph: G }).jobs;

test('run_wasm（凍結中、2026-12-06）: WASM の周りのファイル（host の WASM・crates/banto-driver-wasm/）の変更だけ true', () => {
	// host のほかの場所（WASM と関係ない）は Rust 系は走るが rust-wasm は走らない。
	for (const f of [
		'apps/banto-hub/host/src/lib.rs',
		'apps/banto-hub/host/tests/grpc.rs',
		'apps/banto-hub/host/tests/integration.rs',
		'apps/banto-hub/core/src/stream.rs',
		'apps/banto-hub/src-tauri/src/lib.rs'
	]) {
		const j = pr([f]);
		assert.equal(j.run_rust, true, f);
		assert.equal(j.run_wasm, false, f);
		assert.doesNotMatch(j.rust_args, /banto-driver-wasm/, f);
		assert.match(j.rust_args, /(^| )-p banto-hub-host( |$)/, f);
	}
	// WASM に関わる host のソース・rust-wasm が走らせる試験・共通の補助・host の Cargo.toml。
	for (const f of [
		'apps/banto-hub/host/src/bin/banto_hub/wasm_plugins.rs',
		'apps/banto-hub/host/src/bin/banto-hub.rs',
		'apps/banto-hub/host/src/bin/banto_hub/win_service.rs',
		'apps/banto-hub/host/tests/t12_connection_test.rs',
		'apps/banto-hub/host/tests/t12_slmp_wasm/mod.rs',
		'apps/banto-hub/host/tests/t12_modbus_wasm_join/mod.rs',
		'apps/banto-hub/host/tests/t12_wasm_all_simulation/mod.rs',
		'apps/banto-hub/host/tests/t12_device_address/mod.rs',
		'apps/banto-hub/host/tests/slmp_wasm_live_q_range_write.rs',
		'apps/banto-hub/host/tests/modbus_wasm_live_917.rs',
		'apps/banto-hub/host/tests/common/mod.rs',
		'apps/banto-hub/host/Cargo.toml'
	]) {
		const j = pr([f]);
		assert.equal(j.run_wasm, true, f);
		// rust-wasm は archive を使うので、両方のパッケージが -p に入る。
		assert.match(j.rust_args, /(^| )-p banto-driver-wasm( |$)/, f);
		assert.match(j.rust_args, /(^| )-p banto-hub-host( |$)/, f);
	}
	// banto-driver-wasm 自身の変更は WASM の領域（-p は host も入る）。
	for (const f of [
		'crates/banto-driver-wasm/src/lib.rs',
		'crates/banto-driver-wasm/tests/manifest.json'
	]) {
		const j = pr([f]);
		assert.equal(j.run_wasm, true, f);
		assert.match(j.rust_args, /(^| )-p banto-driver-wasm( |$)/, f);
		assert.match(j.rust_args, /(^| )-p banto-hub-host( |$)/, f);
		assert.ok(j.rust_args.endsWith(WASM_FEATURES), f);
	}
	// 依存グラフで banto-driver-wasm / banto-drivers に届くだけの変更は走らない（-p にも入れない）。
	for (const f of [
		'crates/banto-driver-api/src/lib.rs',
		'crates/banto-driver-slmp/src/lib.rs',
		'crates/banto-driver-modbus/src/lib.rs',
		'crates/banto-drivers/src/lib.rs',
		'crates/banto-instance-lock/src/lib.rs',
		'crates/banto-rtsp/src/lib.rs'
	]) {
		const j = pr([f]);
		assert.equal(j.run_wasm, false, f);
		assert.doesNotMatch(j.rust_args, /banto-driver-wasm/, f);
		assert.ok(!j.rust_args.includes('--features'), f);
	}
	// workspace 全体（Cargo.lock・toolchain・.github）でも走らない。wasmtime を作らないよう除く。
	for (const f of ['Cargo.lock', 'rust-toolchain.toml', '.github/workflows/ci.yml']) {
		const j = pr([f]);
		assert.equal(j.run_wasm, false, f);
		assert.equal(j.rust_args, WS, f);
	}
	assert.equal(derive({ full: true }).run_wasm, false);
	assert.equal(derive({ rust_all: true }).run_wasm, false);
	assert.equal(derive({ wasm: true }).run_wasm, true);
	assert.equal(derive({}, ['banto-plc', 'banto-hub-host']).run_wasm, false);
	assert.equal(derive({}, ['banto-driver-wasm', 'banto-drivers']).run_wasm, false);
	assert.equal(derive({}, [], { manual: true }).run_wasm, true);
	// ほかのジョブの判定（driver-api など）には混ぜない。
	assert.equal(pr(['apps/banto-hub/host/src/bin/banto_hub/wasm_plugins.rs']).run_driver_api, false);
});

test('実グラフ: 共有 crate の変更は banto-drivers・banto-driver-wasm に届いても run_wasm は false（-p にも入らない）、banto-driver-wasm 自身だけ true', () => {
	const g = real();
	const run = (/** @type {string} */ f) =>
		classify({ event: 'pull_request', files: [f], graph: g }).jobs;
	for (const c of [
		'banto-tags',
		'banto-plc-address',
		'banto-driver-engine',
		'banto-drivers',
		'banto-driver-slmp'
	]) {
		const j = run(`crates/${c}/src/lib.rs`);
		assert.equal(j.run_wasm, false, c);
		assert.doesNotMatch(j.rust_args, /banto-driver-wasm/, c);
	}
	for (const c of ['banto-rtsp', 'banto-instance-lock', 'banto-tstore']) {
		assert.equal(run(`crates/${c}/src/lib.rs`).run_wasm, false, c);
	}
	const w = run('crates/banto-driver-wasm/src/lib.rs');
	assert.equal(w.run_wasm, true);
	assert.match(w.rust_args, /(^| )-p banto-driver-wasm( |$)/);
});

test('run_wasm: main への push・タグの push（full）は false。workflow_dispatch は true・features つき', () => {
	// docs だけの push は例外（Lint だけ。2026-11-23 #ci-speed）。
	for (const f of ['apps/banto-hub/host/src/lib.rs', 'apps/banto-hub/src/app.css']) {
		const r = classify({ event: 'push', files: [f], graph: G });
		assert.equal(r.jobs.run_wasm, false, f);
		assert.equal(r.jobs.rust_args, WS, f);
	}
	// WASM の周りのファイルを含む push は走る。
	const wp = classify({
		event: 'push',
		files: ['apps/banto-hub/host/tests/t12_connection_test.rs'],
		graph: G
	});
	assert.equal(wp.jobs.run_wasm, true);
	assert.equal(wp.jobs.rust_args, WS_WASM);
	// 手動の実行は、差分に関わらず真。
	for (const files of [null, ['docs/plan.md'], ['apps/banto-hub/src/app.css']]) {
		const r = classify({ event: 'workflow_dispatch', files, graph: G });
		assert.equal(r.jobs.run_wasm, true);
		assert.equal(r.jobs.rust_args, WS_WASM);
	}
});

test('#1409: run_wasm のときだけ rust_args の末尾に WASM の feature が付き、偽なら banto-driver-wasm を除く', () => {
	// 真: workspace 全体でも -p の列でも付く（host は run_wasm のとき -p に入っている）。
	assert.equal(derive({ full: true }, [], { manual: true }).rust_args, WS_WASM);
	const wasm = derive({ wasm: true, hub: true });
	assert.equal(wasm.run_wasm, true);
	assert.ok(wasm.rust_args.includes('-p banto-hub-host'));
	assert.ok(wasm.rust_args.includes('-p banto-driver-wasm'));
	assert.ok(wasm.rust_args.endsWith(WASM_FEATURES));
	// 偽: 付かない（wasmtime をビルドしない）。workspace 全体は除く、-p の列は列に入れない。
	assert.equal(derive({ full: true }).rust_args, WS);
	const viaDriver = derive({}, ['banto-drivers', 'banto-driver-wasm', 'banto-hub-host']);
	assert.equal(viaDriver.run_wasm, false);
	assert.ok(!viaDriver.rust_args.includes('banto-driver-wasm'), viaDriver.rust_args);
	assert.ok(!viaDriver.rust_args.includes('--features'), viaDriver.rust_args);
	const plain = derive({}, ['banto-plc']);
	assert.equal(plain.run_wasm, false);
	assert.ok(!plain.rust_args.includes('--features'), plain.rust_args);
	// rust_args を空白で区切って見る ci.yml の条件（-p banto-instance-lock など）が壊れない。
	assert.equal(derive({}, ['banto-instance-lock']).rust_args, '-p banto-instance-lock');
	// startsWith(rust_args, '--workspace') の条件は --exclude が付いても成り立つ。
	assert.ok(WS.startsWith('--workspace'));
});

// --- 画面だけの変更は Rust 系のジョブを走らせない（2026-11-22 オーナー決定）

const RUST_JOBS = [
	'run_rust',
	'run_wasm',
	'run_driver_api',
	'run_rust_db_source',
	'run_linux_clippy'
];

test('画面だけの変更（apps/*/src・フロントの設定）は frontend と E2E だけで、Rust 系は走らない', () => {
	const hub = [
		'apps/banto-hub/src/routes/tags/+page.svelte',
		'apps/banto-hub/src/lib/banto/foo.ts',
		'apps/banto-hub/src/app.css',
		'apps/banto-hub/package.json',
		'apps/banto-hub/vite.config.ts',
		'apps/banto-hub/vitest.config.ts',
		'apps/banto-hub/tsconfig.json'
	];
	for (const f of hub) {
		const r = classify({ event: 'pull_request', files: [f], graph: G });
		assert.equal(r.areas.frontend_hub, true, f);
		// vite.config.ts・package.json などはデモの組み立てにも効く（DEMO_PATHS）。
		const demo = DEMO_PATHS.some((re) => re.test(f));
		assert.deepEqual(
			r.jobs,
			{ ...NONE, run_frontend_hub: true, run_e2e_hub: true, run_e2e_demo_pages: demo },
			f
		);
		for (const k of RUST_JOBS) assert.equal(r.jobs[k], false, `${f} ${k}`);
		assert.equal(r.jobs.rust_args, '', f);
	}
	const chrono = [
		'apps/chronogazer/src/routes/+page.svelte',
		'apps/chronogazer/src/lib/foo.ts',
		'apps/chronogazer/package.json',
		'apps/chronogazer/vite.config.ts',
		'apps/chronogazer/tsconfig.json'
	];
	for (const f of chrono) {
		const r = classify({ event: 'pull_request', files: [f], graph: G });
		assert.equal(r.areas.frontend_chronogazer, true, f);
		assert.deepEqual(
			r.jobs,
			{
				...NONE,
				run_frontend_chronogazer: true,
				run_e2e_chronogazer: true,
				run_e2e_demo_pages: DEMO_PATHS.some((re) => re.test(f))
			},
			f
		);
	}
});

test('Rust が読むものは画面扱いにしない（static・src-tauri・core・host・installer・fixtures）', () => {
	for (const f of [
		'apps/chronogazer/static/x.html',
		'apps/chronogazer/static/legacy-db.html',
		'apps/chronogazer/src-tauri/tauri.conf.json',
		'apps/chronogazer/core/src/lib.rs',
		'apps/chronogazer/installer/src/main.rs',
		'apps/banto-hub/static/favicon.svg',
		'apps/banto-hub/src-tauri/tauri.conf.json',
		'apps/banto-hub/installer/src/main.rs',
		// banto-hub-core の bridge_load_fixtures.rs が読む。
		'apps/banto-hub/src/lib/banto/bridgeLoad.fixtures.json'
	]) {
		const r = classify({ event: 'pull_request', files: [f], graph: G });
		assert.equal(r.jobs.run_rust, true, f);
		assert.equal(r.areas.frontend_hub || r.areas.frontend_chronogazer, false, f);
	}
	// fixtures は Rust（banto-hub-core）と画面の vitest の両方。
	const j = pr(['apps/banto-hub/src/lib/banto/bridgeLoad.fixtures.json']);
	assert.equal(j.run_frontend_hub, true);
	assert.match(j.rust_args, /(^| )-p banto-hub-core( |$)/);
	// 画面 + Rust は和集合（Rust 側が勝つ）。
	const mix = pr(['apps/banto-hub/src/app.css', 'apps/banto-hub/core/src/stream.rs']);
	assert.equal(mix.run_rust, true);
	assert.equal(mix.run_frontend_hub, true);
});

test('Rust は apps/*/src（画面）を include_str! 等で読まない（RULES の例外以外）', (t) => {
	// 追跡している .rs を走査し、画面（apps/banto-hub/src・apps/chronogazer/src）を指す
	// include_str! / include_bytes! / include! が無いことを確かめる。
	// env!("CARGO_MANIFEST_DIR") 経由の読み方（bridge_load_fixtures.rs）は走査できないので、
	// RULES の例外に手で書いてある。
	const files = execFileSync('git', ['ls-files', '*.rs'], { cwd: REPO_ROOT, encoding: 'utf8' })
		.split('\n')
		.filter(Boolean);
	/** @type {string[]} */
	const found = [];
	for (const f of files) {
		const text = readFileSync(new URL(`../../${f}`, import.meta.url), 'utf8');
		for (const m of text.matchAll(/include_(?:str|bytes)!\(\s*"([^"]+)"|include!\(\s*"([^"]+)"/g)) {
			const lit = m[1] ?? m[2];
			const target = posix.normalize(posix.join(posix.dirname(f), lit));
			if (/^apps\/(banto-hub|chronogazer)\/src\//.test(target)) found.push(`${f} -> ${target}`);
		}
	}
	t.diagnostic(`include 系で画面を読む箇所: ${found.length}`);
	assert.deepEqual(found, []);
});

// --- root の Cargo.lock・Cargo.toml: workspace の中だけの差分なら変わったパッケージに絞る（2026-12-09）

/** 警報サーバー一式つきの固定グラフ（G の写しに足す。G 自体は他の表の期待を揺らさないため触らない）。 */
const GA = {
	packages: [
		...G.packages,
		{ name: 'banto-alarm', dir: 'crates/banto-alarm', deps: [] },
		{ name: 'banto-alarm-extra', dir: 'crates/banto-alarm-extra', deps: ['banto-alarm'] },
		{
			name: 'banto-alarm-server-core',
			dir: 'apps/banto-alarm-server/core',
			deps: ['banto-alarm']
		},
		{
			name: 'banto-alarm-server-host',
			dir: 'apps/banto-alarm-server/host',
			deps: ['banto-alarm-server-core']
		}
	]
};

/** `git diff -U1000000` の 1 ファイルぶん。`lines` は先頭 1 文字が ` `・`+`・`-`。 */
const gitDiff = (file, lines, header) => {
	const n = (c) => lines.filter((l) => l[0] === c).length;
	const oldN = n(' ') + n('-');
	const newN = n(' ') + n('+');
	return `diff --git a/${file} b/${file}\nindex 1111111..2222222 100644\n--- a/${file}\n+++ b/${file}\n${header ?? `@@ -1,${oldN} +1,${newN} @@`}\n${lines.join('\n')}\n`;
};

const LOCK_HEAD = [' # This file is automatically @generated by Cargo.', ' version = 4', ' '];
const lock = (...lines) => gitDiff('Cargo.lock', [...LOCK_HEAD, ...lines]);
const toml = (...lines) =>
	gitDiff('Cargo.toml', [
		' [workspace]',
		' resolver = "3"',
		' members = [',
		...lines,
		' ]',
		' ',
		' [workspace.dependencies]',
		' serde = "1"'
	]);
const EXT = [
	' [[package]]',
	' name = "serde"',
	' version = "1.0.200"',
	' source = "registry+https://github.com/rust-lang/crates.io-index"',
	' checksum = "abc"'
];
const WS_PKG = (/** @type {string} */ name, /** @type {string[]} */ deps = []) => [
	' [[package]]',
	` name = "${name}"`,
	' version = "0.1.0"',
	' dependencies = [',
	...deps,
	' ]'
];
const ADDED = (/** @type {string} */ name, /** @type {string[]} */ deps = []) =>
	WS_PKG(name, deps).map((l) => '+' + l.slice(1));

const PR_ALARM_FILES = [
	'apps/banto-alarm-server/core/src/lib.rs',
	'crates/banto-alarm/src/lib.rs',
	'Cargo.lock',
	'Cargo.toml'
];
const ALARM_ONLY = {
	...NONE,
	run_rust: true,
	rust_args:
		'-p banto-alarm -p banto-alarm-extra -p banto-alarm-server-core -p banto-alarm-server-host'
};
const cls = (files, cargoDiff, graph = GA) =>
	classify({ event: 'pull_request', files, graph, cargoDiff });

test('Cargo: 警報サーバーだけの典型の PR（lock の dependencies・members の 1 行）は警報のパッケージだけ', () => {
	const r = cls(
		PR_ALARM_FILES,
		lock(
			...WS_PKG('banto-alarm'),
			' ',
			' [[package]]',
			' name = "banto-alarm-server-core"',
			' version = "0.1.0"',
			' dependencies = [',
			'  "banto-alarm",',
			'+ "banto-tags",',
			' ]'
		) +
			toml(
				' "apps/banto-alarm-server/core",',
				'+"crates/banto-alarm-extra",',
				' "apps/banto-alarm-server/host",'
			)
	);
	// banto-tags は G にあるが、変わったのは core の塊（と members の extra）だけ。
	assert.deepEqual(r.jobs, ALARM_ONLY);
	assert.equal(r.areas.rust_all, false);
	assert.equal(r.jobs.run_e2e_hub, false);
	assert.equal(r.jobs.run_e2e_chronogazer, false);
	assert.equal(r.jobs.run_rust_db_source, false);
});

test('Cargo: workspace のパッケージだけ増えた lock は、そのパッケージと逆依存だけ', () => {
	const r = cls(
		['Cargo.lock', 'crates/banto-alarm-extra/src/lib.rs'],
		lock(...ADDED('banto-alarm-extra', ['+ "banto-alarm",']), ' ', ...EXT)
	);
	assert.deepEqual(r.crates.changed, ['banto-alarm-extra']);
	assert.deepEqual(r.jobs.rust_args, '-p banto-alarm-extra');
	assert.equal(r.areas.rust_all, false);
});

test('Cargo: 外部の crate の追加・版の変更・削除は rust_all', () => {
	const added = lock(...EXT.map((l) => '+' + l.slice(1)));
	const bumped = lock(
		' [[package]]',
		' name = "serde"',
		'-version = "1.0.199"',
		'+version = "1.0.200"',
		' source = "registry+https://github.com/rust-lang/crates.io-index"',
		'-checksum = "old"',
		'+checksum = "abc"'
	);
	const removed = lock(...EXT.map((l) => '-' + l.slice(1)));
	const git = lock(
		' [[package]]',
		' name = "foo"',
		' version = "0.1.0"',
		' source = "git+https://example.com/foo#abc"',
		'+ "bar",'
	);
	for (const d of [added, bumped, removed, git]) {
		const r = cls(['Cargo.lock'], d);
		assert.deepEqual(r.jobs, ALL_BUT_FRONTEND());
		assert.equal(r.areas.rust_all, true);
	}
});

test('Cargo: workspace の塊の版の行・先頭の version の行が変わったら rust_all', () => {
	const ver = lock(
		' [[package]]',
		' name = "banto-alarm"',
		'-version = "0.1.0"',
		'+version = "0.2.0"'
	);
	const head = gitDiff('Cargo.lock', ['-version = 3', '+version = 4']);
	assert.deepEqual(cls(['Cargo.lock'], ver).jobs, ALL_BUT_FRONTEND());
	assert.deepEqual(cls(['Cargo.lock'], head).jobs, ALL_BUT_FRONTEND());
});

test('Cargo: 外部の塊の dependencies の並びだけの変更も rust_all、workspace の塊なら絞る', () => {
	const ext = lock(
		' [[package]]',
		' name = "serde"',
		' version = "1.0.200"',
		' source = "registry+https://github.com/rust-lang/crates.io-index"',
		' checksum = "abc"',
		' dependencies = [',
		'+ "serde_derive",',
		' ]'
	);
	assert.deepEqual(cls(['Cargo.lock'], ext).jobs, ALL_BUT_FRONTEND());
	const ws = lock(...WS_PKG('banto-alarm', ['+ "serde",']));
	assert.deepEqual(cls(['Cargo.lock'], ws).crates.changed, ['banto-alarm']);
});

test('Cargo: グラフに無いパッケージ（path 依存の非 member・消された member）の塊は rust_all', () => {
	const d = lock(...ADDED('not-a-member'));
	assert.deepEqual(cls(['Cargo.lock'], d).jobs, ALL_BUT_FRONTEND());
});

test('Cargo.toml: members の 1 行の追加はそのパッケージ、消去・glob・members の外は rust_all', () => {
	const add = toml('+"crates/banto-alarm-extra",');
	const r = cls(['Cargo.toml', 'crates/banto-alarm-extra/src/lib.rs'], add);
	assert.deepEqual(r.crates.changed, ['banto-alarm-extra']);
	assert.equal(r.jobs.rust_args, '-p banto-alarm-extra');
	const cases = [
		toml('-"crates/banto-alarm-extra",'),
		toml('+"crates/*",'),
		toml('+"crates/not-in-graph",'),
		gitDiff('Cargo.toml', [
			' [workspace]',
			' members = [',
			' ]',
			' ',
			' [workspace.dependencies]',
			'-serde = "1"',
			'+serde = "2"'
		]),
		gitDiff('Cargo.toml', [
			' [workspace]',
			' members = [',
			' ]',
			' ',
			' [profile.release]',
			'-lto = false',
			'+lto = true'
		]),
		gitDiff('Cargo.toml', [' [workspace]', '-members = [', '+members = ["a"]', ' ]'])
	];
	for (const d of cases) {
		assert.deepEqual(cls(['Cargo.toml'], d).jobs, ALL_BUT_FRONTEND(), d);
	}
});

test('Cargo: 差分が無い・取れない・読めない・ファイルが合わない・グラフが無いときは rust_all', () => {
	const ok = lock(...WS_PKG('banto-alarm', ['+ "x",']));
	assert.deepEqual(cls(['Cargo.lock'], ok).crates.changed, ['banto-alarm']);
	for (const [files, d, g] of [
		[['Cargo.lock'], null, GA],
		[['Cargo.lock'], '', GA],
		[['Cargo.lock'], 'garbage\n', GA],
		[['Cargo.lock'], ok.replace('@@ ', '@@@@ \n@@ '), GA],
		[['Cargo.lock'], ok.replace(/^@@ .* @@$/m, '@@ unreadable @@'), GA],
		[['Cargo.lock'], ok.replace(/^@@ -1,(\d+) /m, (_, n) => `@@ -1,${Number(n) + 1} `), GA],
		[['Cargo.lock'], ok.replace(/ \+1,(\d+) @@/, (_, n) => ` +1,${Number(n) + 1} @@`), GA],
		[['Cargo.lock'], lock(' [[package]]', ' name = "banto-alarm"'), GA],
		[['Cargo.lock', 'Cargo.toml'], ok, GA],
		[['Cargo.lock'], ok + toml('+"crates/banto-alarm-extra",'), GA],
		[['Cargo.lock'], ok.replace(' [[package]]', '?[[package]]'), GA],
		[['Cargo.lock'], ok.replace('index', 'new file mode 100644\nindex'), GA],
		[['Cargo.lock'], ok, null]
	]) {
		const r = classify({ event: 'pull_request', files, graph: g, cargoDiff: d });
		assert.deepEqual(r.jobs, ALL_BUT_FRONTEND(), String(d));
		assert.ok(r.crates.fallback, 'summary に理由が出る');
	}
});

test('Cargo: 絞った Cargo のほかに proto などの rust_all の規則に当たるものがあれば rust_all のまま', () => {
	const ok = lock(...WS_PKG('banto-alarm', ['+ "x",']));
	const r = cls(['Cargo.lock', 'proto/tagserver/v1/tagserver.proto'], ok);
	assert.deepEqual(r.jobs, ALL_BUT_FRONTEND());
});

test('Cargo: main への push・PR 以外は cargoDiff があってもフル', () => {
	const ok = lock(...WS_PKG('banto-alarm', ['+ "x",']));
	for (const event of ['push', 'workflow_dispatch']) {
		const r = classify({ event, files: ['Cargo.lock'], graph: GA, cargoDiff: ok });
		assert.equal(r.areas.full, true);
		assert.equal(r.areas.rust_all, false);
		assert.ok(r.jobs.rust_args.startsWith('--workspace'));
	}
});
