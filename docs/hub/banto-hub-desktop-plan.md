# banto-hub アプリ／サービス運転計画（T14〜）

作成日: 2026-08-09
状態: **2026-12-18 共通運転バーをヘッダーに実装（#1210、§9.7 の冒頭。Windows 実機は未確認）。2026-12-03 試運転モード→ローカル管理モードの改名を反映（#1389）。計画確定。2026-10-24: §9.7 の T15-2 のプリフライトは R2b-5c で削除済み（注記）。2026-10-16: §11 の profile owner ACL を #626 の作り直し（保護された DACL・利用者のアカウントだけ・マシンの環境のルート）に合わせて注記を更新。T14・T15 完了。T16 詳細設計は [banto-hub-t16-design.md](banto-hub-t16-design.md)（P1〜P3 承認済み）。T16-0（薄いシェル `banto-hub-shell`）・T16-1（トレイ状態表示）マージ済み。T16-2 は T17（サービス管理・profile・mutex）依存のため後回し。2026-08-10: T17 詳細設計 [banto-hub-t17-design.md](banto-hub-t17-design.md) を追加し、同日オーナーが P1〜P6 を承認（設計確定）。同日 T17-0（`ServiceManager` trait / `MockServiceManager` / `WindowsServiceManager`、`apps/banto-hub/core/src/service_manager.rs`）を実装済み（既存 CLI 挙動不変、P4 Demand 化は T17-4）。T16-2 は同書 §4 / P5 の契約を消費する形で着手可（実機確認は後続）。続く `cursor/t17-1-profile-mutex-e3cb` で T17-1（profile path 一本化＋mutex/排他、`apps/banto-hub/core/src/profile_paths.rs`・`profile_lock.rs`）を実装済み（詳細は banto-hub-t17-design.md §8。3ホスト共通の絶対パス解決＋`HubRuntime::start`冒頭の profile 排他 - Windows は named mutex、非 Windows は flock 自体を排他の実体にする）。続く `cursor/t17-3-switch-txn-e3cb` で T17-3（Desktop↔Service 切替トランザクション、`apps/banto-hub/core/src/hub_health.rs`・`host_switch.rs`）を実装済み（詳細は banto-hub-t17-design.md §9。設計 §4 の `HubHealthProbe` を実装し、切替の各段階と失敗到達を `host_switch::HostSwitchEngine`/`SwitchPhase`/`FaultStage` で型として固定、T17-2 の Operators 権限確認は `can_operate_service: bool` のスタブで受け取る）。**2026-08-10: T17-1 Windows 実機検証済み**（[banto-hub-t17-design.md](banto-hub-t17-design.md) §8 — Session 0 サービス install/起動、profile mutex 二重起動拒否、SLMP `192.168.11.200:5200` で banto-hub 収集1本・PLC TCP 1本確認。`crates/banto-broker/examples/real_plc_verify.rs` を main 移植、`625401c`）。cross-session 時の mutex 診断（`Io` vs `AlreadyHeld`）改善は [improvement-plan.md](../improvement-plan.md) §6 バックログ。**2026-08-10: T17-2 スライス1〜2実装済み**（`service_operators` /
`service_elevated` / `service_install` / `banto-hub-elev.exe`、詳細は
[banto-hub-t17-design.md](banto-hub-t17-design.md) §10。Operators 委任の
実機受け入れの一部（Operators 作成・ACL・setup-operators 冪等）と
T16-2 配線は未了。詳細は同 §10）。**2026-08-10: profile ACL 追加スライス
実装済み**（固定アクション `grant-profile-acl`、詳細は
[banto-hub-t17-design.md](banto-hub-t17-design.md) §12。2026-10-16 に #626 で
昇格の境界として作り直し、`apps/banto-hub/core/src/profile_acl.rs` を
`profile_grant.rs` に置き換えた - 確かめてから辿らずに開いたハンドルへ保護された
DACL を書く。T16-2 実機検証で見つかった「LocalSystem 作成 profile が対話ユーザーから
readonly になる」既知ギャップ（下記本節・§16.3 参照）を、profile owner への
明示 DACL 付与（`Users` 全体には付与しない）で解消。`service-install` が
新規インストール時に自動実行する。同日実機で `grant-profile-acl`（UAC）
による owner Modify 付与と書き込み復旧を確認済み。サービス先行作成→
Desktop Hub 起動までのフル E2E は任意の追加確認）。
**2026-08-10: T17-4（P4「Demand 化」）
実装済み**（`service_install.rs::install` の既定起動種別を `AutoStart`
+遅延自動開始から `OnDemand`（手動）へ変更、上書きインストール時は
既存サービスへ触れず早期リターンして既存の起動種別を保持、詳細は
[banto-hub-t17-design.md](banto-hub-t17-design.md) §11。**同日実機で
`DEMAND_START` / OS 再起動後 Stopped / 手動 Start / 再 install 保持 /
AutoStart 巻き戻し防止 / UAC / 非管理者 Operators 委任を確認**）。進行中: T18-1（TAG-UX-C・TAG-P0-2 完了、TAG-P0-3 は **方針改定（運転中編集のキュー化 + 手動適用/キャンセル）** に基づき queue/apply/cancel 本体を実装済み・2026-08-12 に apply 時の per-resource フィンガープリントガードを追加、詳細は §9.3）。**2026-08-10:
T16-2 第一スライス実装済み**（`apps/banto-hub/src-tauri/src/lib.rs` に
サービス検出→接続／デスクトップ起動／native fallback の決定木を配線、
`apps/banto-hub/core/src/http_hub_health.rs` に T17-3 で deferred だった
実 HTTP `HubHealthProbe` を追加、`is_current_process_operator()` を
サービス開始/停止のトレイ操作可否ゲートに配線。詳細は
[banto-hub-t16-design.md](banto-hub-t16-design.md) §3「T16-2 第一スライス
実装メモ」。フルの `HostSwitchEngine`（T17-3）UI/切替ウィザードは対象外 -
実機での `WindowsServiceManager` 経路検証は未了）。**2026-08-10:
T16-2 第二スライス実装済み**（トレイ「サービスを開始/停止」を
`banto_hub_core::host_switch::HostSwitchEngine` による完了待ちへ配線し直し、
Desktop 引き継ぎ前に SCM `Stopped` かつ旧 health `Unreachable` を確認する
よう安全化。`BANTO_BIND` を navigate/probe 先ホストの解決にも反映
（`HttpHubHealthProbe::with_host`）。`is_current_process_admin()` を追加し、
ローカル `Administrators` も Operators と同様にトレイのサービス操作対象へ
含めた（本節 §8.3 の意図に合わせる）。詳細は
[banto-hub-t16-design.md](banto-hub-t16-design.md) §3「T16-2 第二スライス
実装メモ」・§5。**同日 Windows 実機でトレイ開始/停止の完了待ちを確認済み**）。**2026-08-10:
T16-2 第三スライス実装済み**（`GET /api/v1/openapi.json`の
`info.x-banto-hub-profile-id`拡張フィールドに応答 Hub 自身の profile-id を
埋め込み、`HttpHubHealthProbe`がワイヤ上で`expected_profile`と直接比較する
よう変更 - T16-2 第一スライスに残っていた最後の既知の gap を解消。詳細は
[banto-hub-t16-design.md](banto-hub-t16-design.md) §3「T16-2 第三スライス
実装メモ」・§5）。**2026-08-11: 切替ウィザード UI 実装済み**（`/status` の
Windows サービスカード、シェル`host_switch_*`/`set_service_autostart`
invoke、実`ShellDesktopControl`、自動起動 UAC。詳細は
[banto-hub-t16-design.md](banto-hub-t16-design.md) §3「切替ウィザード UI
実装メモ」。Windows 実機での UI 経路は当時未検証）。**2026-09-01: 上記 UI 経路の
Windows 実機検証完了**（Desktop→Service は2026-08-31、Service→Desktop 逆経路・
自動起動トグルの UAC 昇格・UAC キャンセル時の異常系は 2026-09-01 にオーナーが
実機確認。詳細は [banto-hub-t16-design.md](banto-hub-t16-design.md) §3）。§16.4 の `optNum` null 取りこぼしと §9 TAG-P0-1 本体（連続登録 `count.trim()` クラッシュ）はロジック側を修正済み。**2026-08-09（本 PR）: §16.3「banto-hub の Playwright/DOM テスト基盤を T18-1 へ前倒し」を実施し、`e2e/banto-hub.playwright.config.ts`（`pnpm e2e:banto-hub`）を新設。TAG-P0-1 の残受け入れ条件（実 DOM からの点数変更テスト）を `e2e/tests-banto-hub/banto-hub-tags-continuous.spec.ts` で満たし、DOM/E2E 側も含めて TAG-P0-1 は受け入れ条件を全て満たした（closed）。** 2026-08-09（本 PR、
`cursor/t18-1-form-dirty-e3cb`）: §9.4 TAG-UX-C のうち dirty 追跡と破棄確認
を実装（詳細は §9.4 TAG-UX-C の実装メモ）。続く `cursor/t18-1-drawer-busy-e3cb`
で同 §9.4 の「保存、削除、検証、登録、閉じるを Drawer 単位の busy 状態で
相互排他にする」も実装済み。続く `cursor/t18-1-tags-form-e3cb` で同 §9.4 の
「create / edit を `<form>` 化し、必須表示、Enter 送信、クライアント軽量
検証」も実装済み。続く `cursor/t18-1-tags-load-state-e3cb` で同 §9.4 の
「初期読込失敗、0件、検索結果0件、再読込中、stale 一覧を区別し、画面内に
再試行を置く」も実装済み。続く `cursor/t18-1-tags-delete-impact-e3cb` で
同 §9.4 の「削除前に演算タグ等の参照影響と完全な外部名を表示する」も
実装済み。続く `cursor/t18-1-tags-revision-e3cb` で同 §9.4 の
「revision / ETag で後勝ち上書きを防ぐ」の**検出**部分（`tags.revision` +
楽観ロック + HTTP 409）を実装済み — 競合時の差分表示 UI はその時点では
明示的にスコープ外として後回しにしていたが、続く
`cursor/t18-1-tags-conflict-diff-e3cb`（本 PR）でフィールド単位の差分表示 UI
（`tagConflictDiff.ts::diffFormRecords` +「サーバー最新を採用」/
「自分の内容で再保存」）を実装し、**TAG-UX-C は6点全て実装済み（完了）**。
TAG-P0-2 は T14-3 のバックエンド preflight（`preflight_transaction`）+
本 PR（`cursor/t18-1-tag-p0-2-e3cb`）のフォームでの `configuration` エラー
表示・実 DOM e2e で受け入れ条件を満たした（closed、詳細は §9.3 TAG-P0-2 の
実装メモ）。TAG-P0-3 は queue/apply/cancel 本体を実装済み・2026-08-12 に
apply 時の per-resource フィンガープリントガードを追加（詳細は §9.3）。
**2026-09-16（#378、v0.2.0-alpha.20）: TAG-UX-G のうち「狭幅で Tree を
折りたたみ／オーバーレイ化」を実装済み**（タグ登録・タグモニタの左ツリーを
≤900px でオフキャンバスへ退避。同節の 2026-09-16 追補参照。残りの
TAG-UX-G（コントラスト・キーボード操作の網羅・axe 検査）は未了）。
**2026-10-12（#392 A2、オーナー決定）: トレイは左クリックでウィンドウを戻し右クリックでメニュー（ChronoGazer と揃えた）、「アプリを終了」は共有の `QuitGate` で二重にしない。**
同日（#392 A2 レビュー）: 「アプリを終了」の同意から終了の確定までを、収集の開始（REST・MCP）と `CollectionController` の「終了の受付」の印で直列化した（印が立った後の開始は 409 で断る。docs/plan.md §5 #392）。
同日（#586、実装済み・Windows 実機の OS 終了は未確認）: デスクトップシェルが OS のサインアウト・シャットダウン（`RunEvent::Exit`）でも `RunningHub::shutdown`（収集の停止・最終 flush）を通るようにした。トレイの「アプリを終了」と後始末を共有してプロセスで 1 回に限り、2 つ目は先行の完了を待つ。待つ上限はトレイ 15 秒・OS の終了 5 秒。終了の開始後はホスト切替・「再試行」で新しい Hub を起動しない（§8.2）。
最終検証日(コード照合): 2026-09-16
最終検証日(Windows 実機): 2026-09-01（T17-1 Session 0・SLMP 収集は 2026-08-10、
[banto-hub-t17-design.md](banto-hub-t17-design.md) §8。切替ウィザード UI の
Desktop↔Service 全経路は 2026-08-31/09-01 に追加検証・完了、
[banto-hub-t16-design.md](banto-hub-t16-design.md) §3）
基準コミット: `625401c`（main、T17 Session 0 実機検証記録 + `real_plc_verify`
移植）。T18-1 は本 PR
（`apps/banto-hub/src/lib/banto/continuousRegistration.ts` の
`buildContinuousParams` 切り出しによる `count.trim()` クラッシュ修正 +
banto-hub 用 Playwright/DOM e2e 基盤の新設）で続行し、続く
`cursor/t18-1-form-dirty-e3cb` で TAG-UX-C の dirty 追跡・破棄確認
（create/edit/連続登録/CSVインポート Drawer、`formDirty.ts`、
`Drawer.svelte` の `onRequestClose`、`banto-hub-tags-dirty-confirm.spec.ts`）
を追加し、続く `cursor/t18-1-drawer-busy-e3cb` で Drawer busy 状態の
相互排他（`deleting` フラグの新設、各ボタンの `disabled` を `isDrawerBusy()`
に統一、`banto-hub-tags-busy.spec.ts`）を追加し、さらに続く
`cursor/t18-1-tags-form-e3cb` で create/edit Drawer の `<form>` 化・Enter
送信・必須項目の `required` 表示（`banto-hub-tags-form.spec.ts`）を追加し、
さらに続く `cursor/t18-1-tags-load-state-e3cb` で tags 一覧の初期読込失敗・
再読込中・stale・真の空・検索結果0件の区別（`loadError`、
`banto-hub-tags-load-state.spec.ts`）を追加し、さらに続く
`cursor/t18-1-tags-delete-impact-e3cb` で削除前の演算タグ参照影響・完全
外部名表示（`tagDeleteImpact.ts`、
`banto-hub-tags-delete-impact.spec.ts`）を追加し、さらに続く
`cursor/t18-1-tags-revision-e3cb` で `tags.revision` 列・楽観的ロック
（`TagInput::expected_revision`）・競合時 HTTP 409（`TagUpdateError`、
`RegistryMutationError::TagRevisionConflict`）・管理 UI 側の
`TagRevisionConflictError` ハンドリングを追加（差分表示 UI はその時点では
対象外）し、さらに続く `cursor/t18-1-tags-conflict-diff-e3cb`（本 PR）で
競合時の差分表示 UI（`tagConflictDiff.ts::diffFormRecords`、フィールド単位
の並列比較、「サーバー最新を採用」/「自分の内容で再保存」）を追加して
TAG-UX-C の4点目を完成させた（`banto-hub-tags-revision.spec.ts` を拡張）。
これにより **TAG-UX-C は6点全て実装済み（完了）**。
**2026-08-31**: ローカル管理モードとロックダウン（[tag-server-design.md](tag-server-design.md)
§5.6）のバックエンド・UI 実装完了。収集の開始・停止を状態ページ UI に
追加し（`collectionControlAdmin.ts`）、初回チェックリスト（§9.8）を
実機動線 `PLC接続→収集グループ→タグ登録→収集開始→モニタで値確認` に
見直した（オーナー指摘、実機での使用感から判明）。「全 PLC シミュレー
ション」は必須ステップから外れ、任意の副次操作として維持する（§9.6・
§9.8 を更新。接続単位のシミュレーション `PlcConnection.simulation` とは
別物で変更なし）。あわせてタグ名の一意性を全体一意→収集グループ内一意へ
緩和（migration `0011`、詳細は tag-server-design.md §4）。**2026-09-14**:
書き込み受付（write_enabled）の遷移時 OFF・自動リセット記述は 2026-09-09
オーナー決定（#340）で撤回。既定は有効、再起動で永続値を復元、遷移では
変えない。詳細は
[tag-server-design.md](tag-server-design.md) §6-6。**2026-09-15**（#335
追補、「外部出力を PLC への出力と勘違いしていた」）: §6.3「履歴と外部出力」の
出力ゲート（API キー経由の REST/WS/MQTT/gRPC が SIM 値・derived_simulation
値を既定除外・専用テスト出力 namespace・全 PLC SIM 中の通常 stream 強制終了）
を撤回し、外部への読み取り出力はシミュレーションで一切ゲートしない契約へ
改定（書き込みゲートは変更なし）。詳細は §6.3・
[tag-server-design.md](tag-server-design.md) §4.2。**2026-09-15**（#363、
v0.2.0-alpha.11）: §6.3・T15 受け入れ条件の「SIM／SIM 依存値への書き込みを
fail-closed で拒否する」も撤回。シミュレーションデバイスのタグへの外部
書き込みは PC 上の in-process シミュレータへ反映し、書いた番地は held として
ランプ波の更新対象から外れる（読み戻せる）。実機向けの護りはすべてそのまま
（撤回したのは「シミュレーション中は拒否」の1段だけ）。詳細は §6.3・
[tag-server-design.md](tag-server-design.md) §6。**2026-09-15**（#362、
v0.2.0-alpha.12）: 上記で効果を失っていた T15-3 テスト出力
（`TestOutputControl`、`POST /api/test-output/enable|disable`、status の
`test_output`、gRPC `StreamValues.test_output`／`ValueBatch.simulation`・
`run_id`）を機構ごと撤去した（撤去済み・経緯として保存）。詳細は §6.3・
T15 節。**2026-09-15**（#359 banto-hub 分）: 設定画面（`/settings`）を
`/settings/{appearance,account,connectivity,data,security}` のカテゴリ別
実ルートへ分割した（`/settings` は先頭の可視カテゴリへ 307 redirect、
ブックマーク互換は維持）。§9.7 の route 移設マトリクスが想定する運転/設定/
モニタ/外部連携/管理への app 全体再編とは別軸（詳細は同マトリクス直後の
追記参照）。chronogazer・relay-wright への展開は別 PR。**2026-09-15**
（v0.2.0-alpha.16）: TAG-UX-C を補強し、`Drawer.svelte`/`Modal.svelte` に
`dirty`/`onBlockedClose` を追加（未保存中は Esc・オーバーレイクリックで
閉じない）。あわせて接続 Drawer・収集グループ Drawer に元々無かった未保存
破棄確認（`isFormDirty` ベース）を追加した。詳細は §9.4 TAG-UX-C の
2026-09-15 追補。**2026-09-15**（#375、v0.2.0-alpha.17）: タグの「編集」
「連続登録」をモーダルの Drawer から**非モーダルの右ペイン**へ移した
（編集中も左ツリーと中央グリッドを操作できる。狭幅 ≤900px は従来どおり
オーバーレイ、構造体展開と CSV 取り込みはモーダルのまま）。詳細は §9.4
TAG-UX-C の 2026-09-15 追補その2。**2026-09-15**（#342 段階C、
v0.2.0-alpha.18）: タグの**新規作成フォームも非モーダルの右ペイン**へ移し、
演算タグの式欄に「一覧から挿入」（グリッドの行クリックで完全名をキャレット
位置へ挿入）を追加した。詳細は §9.4 TAG-UX-C の 2026-09-15 追補その3。
**2026-09-16**（#342 段階B、v0.2.0-alpha.19）: 演算タグの式欄に**セグメント
補完**（接続 → 収集グループ → タグを候補から辿る。組み込み関数も候補に出る）を
追加し、#342 は A/B/C の3段階すべて完了した。詳細は §9.4 TAG-UX-C の
2026-09-16 追補その4。**2026-09-16**（#378、v0.2.0-alpha.20）: 狭幅
（≤900px、サイドバーのオフキャンバスと同じ境界）でタグ登録・タグモニタの
**左ツリーをオフキャンバスへ退避**するようにした（400px でグリッドが操作
できなかった制約の解消）。詳細は §9.4 TAG-UX-G の 2026-09-16 追補。

関連: [tag-server-design.md](tag-server-design.md)、
[banto-hub-t16-design.md](banto-hub-t16-design.md)、
[banto-hub-t17-design.md](banto-hub-t17-design.md)、
[ux-plan.md](../archive/ux-plan.md)、
[banto-hub-operations.md](banto-hub-operations.md)、
[plan.md](../plan.md)、
[improvement-plan.md](../improvement-plan.md)、
[t5-handoff.md](../archive/t5-handoff.md)、
[apps/banto-hub/README.md](../../apps/banto-hub/README.md)

## 0. この計画の位置づけ

banto-hub は現在、axum + SQLite のヘッドレス単一 exe として、起動直後から
タグ収集を開始し、同じプロセスから管理 UI / REST / WebSocket / MQTT / gRPC
を提供する。コンソール起動と Windows サービス起動は既に同じ起動・停止処理を
共有しているが、配布と運用は常時サービスを中心に設計されている。

一方、初回導入時にはタグが未登録であり、PLC 技術者が次の順序で作業できる
ことが望ましい。

1. 一般ユーザー権限でアプリを起動する。
2. PLC 接続、収集グループ、タグを登録する。
3. 全 PLC シミュレーションで設定と画面を確認する。
4. 実機で立ち上げる。
5. 問題がなければ同じ設定を Windows サービスへ引き継ぎ、常時運転を始める。
6. 以後のサービス開始・停止・再起動・自動起動設定もアプリから行う。

本計画は、banto-hub の機能をアプリとサービスに二重実装せず、**共通 Hub
ランタイムを「アプリホスト」と「サービスホスト」の2つから駆動する**ための
設計・実装・UI/UX 改善を定義する。

T9〜T13 の既存 UX 改善は [ux-plan.md](../archive/ux-plan.md) が引き続き一次資料である。
本計画はその後続 T14〜T18 として扱い、T18 は5つの実装スライスへ分ける。

## 1. 2026-08-09 の合意済み方針

以下を本計画のベースラインとする。画面構成、文言、色、確認ダイアログ等の
詳細は §9 の決定記録と低忠実度仕様を正とする。運転 UI/UX 10項目とタグ登録
UI/UX 6項目は、いずれも 2026-08-09 に決定済みである。

| 項目                 | 方針                                                                       |
| -------------------- | -------------------------------------------------------------------------- |
| 機能本体             | アプリとサービスで同じ Hub ランタイム、タグ設定、管理 UI、外部 IF を使う   |
| 初回起動             | デスクトップアプリとして起動し、収集は開始しない                           |
| 設定                 | 収集停止中も PLC 接続、収集グループ、タグ、外部連携設定を編集できる        |
| 収集操作             | ユーザーが開始、停止、全 PLC シミュレーションを明示操作する                |
| 全体シミュレーション | 保存済みの接続別 `simulation` を書き換えない一時的な実行モードとする       |
| サービス移行         | アプリで設定・立ち上げ後、同じプロファイルをサービスへ排他的に引き継ぐ     |
| サービス自動起動     | 「Windows 起動時にサービスを自動起動する」をアプリから設定できるようにする |
| サービス操作         | Windows の設定画面やコマンドを使わず、アプリから開始・停止・再起動する     |
| UI                   | 現行の axum 配信管理 UI をデスクトップシェルでも共有する                   |
| 常駐表示             | ウィンドウをタスクトレイへ格納し、状態確認と安全な停止・終了を可能にする   |
| 排他                 | 同一プロファイルをデスクトップとサービスから同時に動かさない               |

## 2. 目的と非目的

### 2.1 目的

- PLC 技術者が PowerShell、SCM、ポート、環境変数を意識せず導入できる。
- アプリを開いただけでは実 PLC への接続を開始しない。
- タグ登録からシミュレーション、実機の立ち上げ、常時運転化までを1つの製品 UI で
  完結させる。
- サービス停止後もデスクトップシェル／タスクトレイから状態確認と再開ができる。
- 収集、書き込み、履歴、外部出力の安全規則を両ホストで同一に保つ。
- 現行の部分再構成基盤、REST / WS / MQTT / gRPC、認証、監査の安全不変条件を
  回帰させない。初版（2026-08-09時点）の公開操作では、決定どおり運転中の構成編集を
  ロックする方針だったが、**UX-5 改定（2026-08-11）により、運転中編集は拒否ではなく
  下書きキュー化 + 手動適用/キャンセルへ変更**した（§9.1・§9.3 TAG-P0-3 参照。実装済み）。

### 2.2 非目的

- 各ユーザーアプリへ banto-hub 本体を個別に複製すること。
- Windows サービスとデスクトップ収集を同一プロファイルで並行運転すること。
- SCADA、アラーム管理、帳票設計そのものを banto-hub へ追加すること。
- サービス登録・SCM 操作を LAN 向け HTTP API として公開すること。
- 現行 HTTP UI と同じ機能を持つ別のデスクトップ専用 UI を二重実装すること。

## 3. 現行実装と主なギャップ

### 3.1 再利用できる基盤

- `apps/banto-hub/core/src/bin/banto-hub.rs` は、コンソールと Windows
  サービスの停止トリガーだけを分け、実処理を `hub_run::run` へ集約している。
- `hub_run::run` は DB、Collector、MQTT、gRPC、HTTP、静的 UI と安全な
  シャットダウン順序を1か所で構築している。
- `apps/banto-hub/src/lib/banto/setup.ts` は HTTP の認証・データ・SSE
  provider に固定されている。デスクトップ WebView が Hub の localhost URL を
  開けば、REST / SSE / WS を含む現行 UI をそのまま利用できる。
- SCM の停止要求は `win_service.rs` から `hub_run::run` の shutdown future
  へ接続済みである。
- `Collector::stop` は収集タスクを止め、tstore を flush できる。
- 接続単位のシミュレーションと、Modbus / SLMP の実 TCP シミュレータが既にある。
- T5-1 の Windows サービス、T5-2 の PerMachine NSIS、T5-3 の運用ガイド、
  T5-4 のソークハーネスは実装済みである。本計画はこれらを作り直さず、アプリから
  安全に管理できる制御面へ抽出・拡張する。
- crash 後再オープン、UTC offset 変更、read-while-write の堅牢性テストがあり、
  Desktop / Service 切替でも維持すべき回帰基盤として利用できる。

### 3.2 解消すべきギャップ

- `hub_run::run` は起動時に必ず `CollectorManager::rebuild()` を呼び、タグが
  あれば自動的に収集を開始する。
- 接続、収集グループ、タグの CRUD 後にも `rebuild()` が呼ばれるため、初回
  rebuild を省くだけでは「停止中」を維持できない。
- `rebuild()` はカタログ検証、revision 更新、PLC セッション同期、Collector
  起動・再構成を一つの責務として持つ。
- `CollectorManager::shutdown()` はプロセス終了用で、外部所有の SLMP broker
  セッションを再開可能な形で停止しない。
- 全体の運転状態、実機／全体 SIM モード、遷移中、実行ホストを表す API がない。
- 接続単位の `simulation` は DB 永続設定であり、一時的な全体オーバーライドでは
  ない。
- DB と tstore の既定パスが相対パスで、ユーザープロセスと LocalSystem
  サービスが同じデータを参照する保証がない。
- 現行インストーラは PerMachine + UAC 固定で、post-install 時にサービスを
  自動（遅延開始）として登録する。その場では開始しないが、次回 Windows 起動で
  設定前でも自動開始する。完了画面の標準チェックは別の前面プロセスを起動し得る。
  **2026-08-10（T17-4）解消済み** - 新規インストールの既定起動種別を
  `OnDemand`（手動）に変更し、OS 再起動だけでは開始しなくなった
  （詳細は [banto-hub-t17-design.md](banto-hub-t17-design.md) §11）。
- 現行管理 UI に収集全体の開始・停止、サービス状態、タスクトレイとの連携が
  ない。

## 4. 状態モデル

「どのプロセスが Hub を所有しているか」と「収集が何をしているか」を別の
状態として扱う。サービス停止と収集停止、自動起動 OFF と現在停止を混同しない
ためである。

### 4.1 実行ホスト

| 状態      | 意味                                                                                  |
| --------- | ------------------------------------------------------------------------------------- |
| `offline` | Hub ランタイムが動いていない                                                          |
| `desktop` | デスクトップシェルが Hub ランタイムを所有している                                     |
| `service` | Windows サービスが Hub ランタイムを所有し、シェルは管理クライアントとして接続している |

### 4.2 収集状態

| 状態       | 意味                                                      |
| ---------- | --------------------------------------------------------- |
| `stopped`  | UI / API / DB は利用可能だが、PLC 収集と値 publish は停止 |
| `starting` | 最新構成を検証し、実機または SIM の収集を開始中           |
| `running`  | 実機または全体 SIM で収集中                               |
| `stopping` | 書き込み遮断、flush、セッション切断を実行中               |
| `faulted`  | 開始・停止・切替に失敗し、安全側で停止している            |

`starting` / `running` は `configured` または `all_simulation` の実効モードを
持つ。`configured` は保存済み接続設定を使い、`all_simulation` は全物理 PLC
接続へ一時的に SIM を強制する。

### 4.3 遷移規則

- デスクトップホストは `stopped` で起動する。
- サービスプロセスが SCM により起動された場合は `configured` 収集を開始する。
  Windows 起動時にそのプロセスを起動するかは独立した SCM 起動種別で決まり、
  初期値は自動起動 OFF（手動）とする。全体 SIM は引き継がない。
- 実機／設定どおりの収集と全体 SIM の切替は必ず一度 `stopped` を経由する。
- 遷移は単一 controller で直列化し、多重クリック、HTTP、トレイ操作の競合を
  防ぐ。
- 遷移中は新しい開始・停止要求を重ねず、現在状態を返す冪等 API とする。
  ただし **#341（2026-09-14）で同じ直列化ロックを使うようになった構成の
  live 反映（`commit_catalog_and_apply_live`）の最中に来た開始・停止要求は、
  no-op にせず反映の完了を待ってから実行する** - 構成の反映は「収集の遷移」
  ではないうえ PLC へのダイヤルを含んで数秒かかりうるため、その間に来た
  運用者の「停止」を落としてはならない（`CollectionController::acquire_transition`）。
  冪等契約が効くのは相手が本物のライフサイクル遷移のときだけ。
- どの遷移でも書き込み受付を OFF にしない。
  （旧: どの遷移でも最初に書き込み受付を OFF へ戻す、としていた。2026-09-09
  オーナー決定 #340 で撤回。旧 test_output の OFF 連動は #362 で機構ごと
  撤去済み・経緯として保存）
- `faulted` から実機収集を自動再開しない。診断を表示し、ユーザーの明示操作を
  待つ。

## 5. 共通ランタイムの設計

### 5.1 ライブラリ化

現在 bin 配下にある composition root を `banto_hub_core` の再利用可能な
ランタイムへ抽出する。概念 API は次を想定する。

```rust
HubRuntime::start(config) -> Result<RunningHub>
RunningHub::local_addr()
RunningHub::collection_controller()
RunningHub::shutdown().await
```

既存のコンソール、Windows サービス、デスクトップシェルはこの API を呼ぶ
薄いホストとする。起動失敗は `expect` でプロセスを落とさず、UI で説明できる
構造化エラーとして返す。

### 5.2 制御面と収集面の分離

停止中も次を稼働させる。

- DB、認証、監査、設定
- タグレジストリとカタログ
- 管理 UI、REST、WebSocket、状態 API
- タグ、接続、収集グループの CRUD と構成検証

停止中の CRUD は提案構成全体をトランザクション前に preflight し、不正なら
DB へ保存しない。保存成功時は `configured_revision` だけを進め、PLC セッションや
Collector を開始しない。開始成功時に `running_revision` を追いつかせる。初版
（2026-08-09時点）では運転中の構成 CRUD を UI、単票／一括 API、直接 REST の
全経路で拒否する方針だったが、**UX-5 改定（2026-08-11）により pending change
queue へ保存し、明示操作でのみ適用/キャンセルする方式へ変更・実装済み**
（TAG-P0-3、§9.3 参照）。現行の部分再構成機構は、その「明示適用時の反映
エンジン」として使う（下書き一括反映の基盤という位置づけ自体は変わらない）。

**2026-09-09 オーナー決定 / 2026-09-14 実装（#341、v0.2.0-alpha.9）**: 上の
契約をローカル管理モードとロックダウンで分ける。

| 状態                           | CRUD の受付                  | 実行構成への反映                                                         |
| ------------------------------ | ---------------------------- | ------------------------------------------------------------------------ |
| ローカル管理（未ロックダウン） | 収集中でもそのまま受け付ける | preflight 合格後に**即時・無停止**反映。pending queue を経由しない       |
| ロックダウン済み               | pending queue へ保存         | 人が明示「適用」したときのみ反映。**適用も無停止**（収集停止要求は撤廃） |

ローカル管理は配線の誤りを直しながらタグを足す工程なので、変更のたびに収集停止・
適用・再開を挟む契約は工程と噛み合わない。運転中でも `configured_revision`
だけを進めて止まるのではなく、収集が `Running` なら同じ呼び出しの中で
`apply_config`（部分再構成）まで通して `running_revision` も追いつかせる。
詳細は [tag-server-design.md](tag-server-design.md) §4.3 の 2026-09-14 追補。

### 5.3 再開可能な収集 controller

収集 controller は次を1つの run context として所有し、開始・停止を繰り返せる
ようにする。

- `Collector`
- `HubSessions` の実効 PLC セッション
- `BrokerSimRegistry`
- MQTT の値 publish タスク
- computed 評価タスクの運転モード依存部分
- 現在値 cache と実効モード

停止時は、プロセス終了専用の `shutdown()` だけに依存せず、接続単位の remove
等を用いて controller 自体を再利用可能な状態へ戻す。

### 5.4 状態 API

`GET /api/v1/status` または専用 runtime status に、少なくとも次を追加する。

- `host_mode`: `desktop | service`
- `collection_state`
- `collection_mode`: `configured | all_simulation | null`
- `run_id`: 開始ごとに変わる非再利用 ID
- `transition_started_at`
- `last_runtime_error`
- 各接続の `configured_simulation`
- 各接続の `effective_simulation`
- 各値の `value_source`: `real | simulation | derived_simulation | internal`

収集開始、全体 SIM 開始、収集停止 API は admin 権限、CSRF、監査ログ、冪等性を
持たせる。SCM 操作はこの HTTP API へ含めない。

## 6. 全 PLC シミュレーション

### 6.1 実効オーバーライド

全体 SIM は DB の `plc_connections.simulation` を一括更新せず、現在の run
context にだけ適用する。

- 物理 PLC 接続: 実機へ接続せず、対応プロトコルのシミュレータへ接続する。
- 演算タグ: SIM 入力から通常どおり評価する。
- `mem` タグ: 通常どおり内部値を保持する。
- 停止、アプリ終了、サービス移行: 全体オーバーライドを破棄する。
- サービス再起動: 全体 SIM を復元せず `configured` で開始する。
- status / catalog / 外部出力: 保存設定と実効モードを区別する。

SLMP は broker が DB の接続行を見て実効接続先を先に決めるため、CollectorConfig
だけでなく broker session 同期にも同じ run mode を渡す。

### 6.2 対応範囲

現行シミュレータは主に数値／bit のランプ・トグルを提供し、文字列と任意範囲の
完全対応ではない。「全タグ」という表示を採用する場合は、登録済みアドレスと
データ型から値生成範囲を構築し、未対応タグを開始前に明示する必要がある。

UI 文言は、実際の意味に合わせて「全 PLC シミュレーション」とする。

### 6.3 履歴と外部出力

SIM データを実機履歴へ混入させない。全 PLC SIM だけでなく、保存済みの接続別
SIM と、その値に推移的に依存する演算タグにも同じ規則を適用する。初版は次で
確定する。

- Hub セッションで認証した管理画面用 REST / WS は SIM 値を返す。値 batch と
  catalog に `run_id`、`collection_mode`、`value_source`、接続ごとの
  `effective_simulation` を含め、実機値と識別できるようにする。
- 旧: 「API キーで利用する外部 REST / WS、MQTT、gRPC の通常出力は、SIM 値と
  `derived_simulation` 値を既定で除外する。混在運転では実機由来値だけを通常出力し、
  全 PLC SIM では通常出力を0件とする。」**2026-09-15 オーナー決定（#335 追補、
  「外部出力を PLC への出力と勘違いしていた」）で撤回** → 外部 REST / WS /
  gRPC / MQTT の**読み取り**出力もシミュレーションで一切ゲートしない。SIM 値・
  `derived_simulation` 値も常時配信し、呼び出し側は `value_source` /
  `collection_mode` で判別する（catalog は元々ゲート対象外）。
- 実機用 tstore へ SIM／SIM 依存サンプルを append しない。初版では SIM 履歴を
  永続化せず、停止後に通常の実機履歴へ混ざらないようにする。
- 旧: 「MQTT publish と gRPC の値 stream は全 PLC シミュレーション中の既定を
  OFF とする。切替時に既存 stream を能動終了し、設定済みの通常 topic /
  stream へ SIM 値を無印で流さない。」**2026-09-15 オーナー決定で撤回** →
  全 PLC シミュレーション中も通常 topic / stream は既存の接続を切断せず配信
  し続け、新規の subscribe/stream も通常どおり成立する。
- 旧: 「外部 IF を含む E2E 検証時だけ、現在の run context に限る『テスト出力』
  を明示有効化できる。専用 topic prefix / stream namespace、`simulation=true`、
  `run_id` を付け、MQTT は `retain=false` とする。停止、アプリ終了、サービス
  切替、サービス再起動で自動解除する。」**2026-09-15 オーナー決定で撤回** →
  上記のとおり通常出力がシミュレーションでゲートされなくなったため、この
  専用テスト出力機構（専用 topic/stream namespace・`simulation`/`run_id`
  メタデータ・MQTT の`retain=false`）は撤去した。**撤去済み（2026-09-15、
  #362。経緯として保存）**: `TestOutputControl`・enable/disable API
  （`POST /api/test-output/{enable,disable}`）・`GET /api/v1/status` の
  `test_output` 表示・gRPC `StreamValuesRequest.test_output`／
  `ValueBatch.simulation`/`run_id`（proto は `reserved` 化）をすべて機構
  ごと撤去した（v0.2.0-alpha.12）。管理 UI に該当トグルは元々無かった。
- 旧: 「SIM／SIM 依存値への REST / gRPC 書き込みは運転状態ゲートで拒否する。
  テスト出力を有効にしても書き込み安全規則は緩和しない。」**2026-09-15 オーナー
  決定（#363）で撤回** → シミュレーションデバイス（接続単位 `simulation: true`、
  および全シミュレーション運転中の接続）のタグへの外部書き込みは拒否せず、
  PC 上の in-process シミュレータへ反映する（実機が無い状態で SCADA 等の
  クライアントが書き込み経路まで試験できるようにするため）。書いた番地は
  シミュレータ側で held としてランプ波の更新対象から外れるので、そのまま
  読み戻せる。実機向けの護り（per-tag `writable`・API キーの `write` スコープ・
  レート制限とトリップ・値変換／レンジ検査・log-before-write 監査・
  `write_enabled`・収集停止中の fail-closed）は**すべてそのまま**適用する -
  撤回したのは「シミュレーション中は拒否」の1段だけ。監査の `detail` には
  `{"target":"simulator"}` / `{"target":"plc"}` が残る。

## 7. 安全規則

収集開始、停止、モード変更、デスクトップ／サービス切替では、次の順序を守る。

1. 新しい操作を直列化し、遷移状態を公開する。
2. 旧: 「test_output を OFF にする（T15-3、`CollectionController` が遷移の
   たびに `TestOutputControl::disable` する）」としていた手順。2026-09-15
   オーナー決定で `test_output` はどの出力経路にも効果を持たなくなり、
   #362（v0.2.0-alpha.12）で `TestOutputControl` 自体を機構ごと撤去した
   ため、この手順は無い（撤去済み・経緯として保存。番号は既存の他ステップ
   参照との整合のため詰めていない）。
   （旧: ここで書き込み受付も OFF にする、としていた。2026-09-09 オーナー決定 #340 で撤回
   - 書き込み受付は遷移で変えない）
3. MQTT 等の値消費・外部 publish を停止または停止状態へ遷移させる。
4. Collector を停止し、tstore を flush する。
5. broker セッションを切断する。
6. シミュレータを停止する。
7. 現在値を `Bad` / `null` 相当へ更新し、`stopped` を公開する。

追加の安全条件:

- 収集停止中は REST / gRPC 書き込みを fail-closed で拒否する。
- 書き込み経路（gate 8）は既存の broker セッションの non-spawning peek
  のみを使い、新規セッションを spawn しない（T15-4、2026-08-09 実装済み -
  `crate::hub::CollectorManager::write_broker_handle_peek`）。停止処理の
  step5（broker セッション切断）と書き込みリクエストの監査・レート制限
  区間が競合しても、実機へ意図しない新規 TCP 接続をダイヤルしない。
- SIM から configured へ戻す遷移も含め、書き込み受付は遷移で変えない。（旧: SIM
  から configured へ戻す際にも書き込み受付を自動復元しない、としていた。
  2026-09-09 オーナー決定 #340 で撤回。旧 test_output の OFF 連動は #362 で
  機構ごと撤去済み・経緯として保存）
- 同一プロファイルを名前付き mutex または同等の OS ロックで排他する。
- ポート競合だけを二重起動検知に使わない。
- サービス切替失敗時は停止状態へ戻し、実機収集を勝手に再開しない。
- サービス開始後は SCM の `Running` だけでなく、期待する profile / version の
  health endpoint まで確認する。

## 8. デスクトップシェル、タスクトレイ、サービス管理

### 8.1 薄いデスクトップシェル

デスクトップシェルは Hub の localhost URL を WebView で開き、静的 UI と API
を同じ axum origin から受け取る。Tauri の `frontendDist` と Hub UI を別々に
配布して API URL / CORS 分岐を増やす構成は採らない。

ただしサービスを停止すると axum UI 自体も消えるため、シェルには最小限の
ネイティブ fallback を持たせる。対象は「アプリ／サービス状態」「アプリで開く」
「サービス開始」「応答しないサービスの安全停止」「ログ／診断を開く」「再試行」
「終了」に限定し、タグ設定や運転画面を二重実装しない。

ネイティブ側の責務:

- 単一インスタンスと既存ウィンドウの再表示
- デスクトップ Hub の起動・安全終了
- 既存サービス検出と、その UI への接続
- タスクトレイとウィンドウ表示／非表示
- ローカル限定のサービス管理と UAC 昇格
- サービス停止後も残る最小 fallback の状態表示と再開操作
- profile / port / version を検証してから WebView を接続すること

fallback からホストを開始する前にも、SCM 状態、profile mutex、期待する port / version
を検証する。いずれかを確認できない場合、開始操作を隠して
「別の Banto Hub が使用中、または状態を確認できません」と診断だけを表示する。
別 port や別ホストへ自動で逃がさない。

外部 HTTP origin へ汎用の Tauri invoke 権限を与えない。サービス操作は LAN
ブラウザから呼べる REST API ではなく、ネイティブホストまたは入力を固定した
昇格ヘルパーで行う。

### 8.2 タスクトレイ

決定要件:

- 状態を `収集停止 / 設定どおり / 全 PLC シミュレーション / 異常停止` で
  識別できる。
- 「状態確認」「画面を開く」と、現在ホストに応じた安全側の「収集を停止」または
  「サービスを停止」、ホストに応じた「アプリを終了」または「管理画面を終了」を
  提供する。
- 開始と再起動はトレイへ置かず、preflight、実機／SIM 接続内訳、影響を表示できる
  本画面から実行する。
- 収集中にウィンドウを隠しても Hub は継続する。
- ウィンドウの `×` は常にトレイへ格納し、初回だけ
  「Banto Hub はタスクトレイで動作を続けます」と通知する。
- トレイのアイコンは**左クリックでウィンドウを戻し、右クリックでメニュー**を出す
  （ChronoGazer と揃える。2026-10-12 オーナー決定、#392 A2）。「アプリを終了」の確認中・
  終了処理中の 2 回目は無視する。
- デスクトップ所有時の「終了」は安全停止と flush 後にプロセスを終了する。
  **OS のサインアウト・シャットダウンでも同じ終了処理を通る**（#586、2026-10-12。以前は
  `RunEvent::Exit` を扱っておらず通らなかった）。トレイの「アプリを終了」と OS の終了の後始末は
  プロセスで 1 回だけ走り、後から来た方は先行の完了を待つ。待つ上限はトレイ 15 秒・OS の終了 5 秒
  （OS の経路ではダイアログを出さない）で、超えたら待たずに終了し、正常終了とは別の文言でログに残す。
  ホスト切替が Hub を止めている・起動している最中の終了は、その停止・起動の完了も同じ上限で待ち、
  終了の開始後は切替・「再試行」で新しい Hub を起動しない。切替そのものも終了が待つ: サービスを
  操作する前に終了が始まった切替は操作せずに取りやめ、操作を始めた切替は最後まで進める（#587 の
  レビュー。途中で止めるとサービスもアプリも止まりうるため）。アプリへの切替（サービスの停止）の途中で
  終了すると、サービスは止まったままアプリも終わる。サービス接続中・fallback の終了は
  サービスを止めない（SCM を呼ばない）。
- サービス接続時の「管理画面を終了」はサービスを停止しない。
- サービス稼働中の「サービスを停止」は、Hub Admin セッションと後述の Windows
  操作権限を双方確認できた場合だけ有効にする。認証できなければ運転画面を開く。

### 8.3 サービス管理

現行の CLI 向け `install()` / `uninstall()` から、次を `Result` で返す再利用
可能なローカル管理層を分離する。

- 登録状態、SCM 状態、起動種別、遅延自動開始の取得
- 登録、解除、開始、停止、再起動
- 自動起動 ON / OFF
- 遷移完了待ち、タイムアウト、health 確認
- UAC 拒否、SCM エラー、起動失敗時の安全側復旧

ユーザー向けには次を別項目として見せる。

- `Windows 起動時に Banto Hub サービスを自動起動する`
- `今すぐサービスを開始する`
- `サービスを停止する`
- `サービスを再起動する`
- `サービス登録を解除する`

「現在停止」と「次回 Windows 起動時も停止」を混同させない。自動起動は初期 OFF
とし、ON へ変更しても現在停止中のサービスをその場で開始しない。

通常画面のサービス操作は、Hub Admin と、Windows 管理者または専用ローカルグループ
`BantoHub Operators` のメンバーであることを双方要求する。インストーラはこの
グループを作成し、対話中の Windows ユーザーを追加する選択を既定 ON にする。

`BantoHub Operators` へ委任するのは対象サービスの状態／構成照会と、日常の
開始／停止（再起動は停止 + 開始）、入力を固定したローカル IPC だけとする。
Windows ACL では `SC_MANAGER_CONNECT` と対象サービスの `SERVICE_QUERY_STATUS`、
`SERVICE_QUERY_CONFIG`、`SERVICE_START`、`SERVICE_STOP` だけを許可し、
`SERVICE_CHANGE_CONFIG`、`DELETE`、`WRITE_DAC`、`WRITE_OWNER` は許可しない。
サービス構成変更、登録／解除、実行ファイル変更、サービス／ファイル ACL、
ローカルグループ変更、自動起動 ON / OFF は委任せず、Windows 管理者の UAC を
必須とする。実行結果は Hub ユーザーと Windows SID の双方を監査へ残す。

通常画面からの操作は、Hub が Hub Admin に対して発行する action / profile / expiry
固定の一回限り ticket を native shell が検証してから実行する。Windows 権限は
WebView / JavaScript の申告を信用せず、native プロセストークンと対象サービスの
DACL で判定する。LAN ブラウザには native bridge 自体を公開しない。

Hub 停止中は Hub Admin を検証できないため、native fallback に限り Windows 管理者
または `BantoHub Operators` のメンバーだけで状態確認、停止中サービスの開始、
Hub health が応答しない稼働中サービスの安全停止を許可する。設定変更、秘密情報の
表示、直接の再起動は許可しない。LAN ブラウザへ SCM 操作を公開せず、ユーザーに
PowerShell やサービス管理画面を使わせない。

## 9. UI/UX 決定台帳

本節は UI/UX の決定台帳である。日付、選択案、理由を本表と §10 の
UI/UX マイルストーンへ反映し、変更時は新しい決定記録を追記する。

| ID    | 優先度 | 論点                   | 選択肢                                           | 採用案                                              | 決定                                             |
| ----- | ------ | ---------------------- | ------------------------------------------------ | --------------------------------------------------- | ------------------------------------------------ |
| UX-1  | P0     | 運転方式の呼称         | アプリ／サービス、試運転／常時運転、完全自動     | ユーザー向けは「アプリ／サービス」                  | **決定（2026-08-09）**                           |
| UX-2  | P0     | 初回設定の案内         | 自由操作、固定ウィザード、進捗チェックリスト     | 既存画面へ案内する折りたたみ式チェックリスト        | **決定（2026-08-09）**                           |
| UX-3  | P0     | 開始・停止・SIM の配置 | 運転画面だけ、全画面共通バー、トレイだけ         | 共通運転バー + 詳細な「運転」画面                   | **決定（2026-08-09）**                           |
| UX-4  | P0     | 自動起動と現在操作     | 1スイッチ、別々の操作、モード選択に統合          | 自動起動設定と今すぐ開始／停止／再起動を分離        | **決定（2026-08-09）**                           |
| UX-5  | P0     | 運転中の構成編集       | 即時反映、編集ロック、下書き + 反映              | 運転中編集は下書きキュー化し、手動で適用/キャンセル | **改定決定（2026-08-11、旧 2026-08-09 を追補）** |
| UX-6  | P0     | SIM の履歴・外部出力   | 実機同様、全停止、分離 + 明示有効化              | 分離し、外部出力は明示有効化                        | **決定（2026-08-09）**                           |
| UX-7  | P0     | ウィンドウの `×`       | 終了、トレイ格納、毎回確認                       | 常にトレイ格納、初回だけ継続通知                    | **決定（2026-08-09）**                           |
| UX-8  | P1     | ナビゲーション         | 現行維持、運転／構成／モニタ中心、ウィザード中心 | 運転／設定／モニタ／外部連携／管理へ再編            | **決定（2026-08-09）**                           |
| UX-9  | P1     | トレイの操作範囲       | 全操作、状態・停止中心、開く／終了だけ           | 状態、開く、停止、終了。開始は本画面                | **決定（2026-08-09）**                           |
| UX-10 | P1     | サービス操作権限       | OS 管理者のみ、Hub admin + UAC、全ユーザー       | Hub admin + Windows 専用操作権限                    | **決定（2026-08-09）**                           |

### 9.1 決定記録（2026-08-09）

- 運転方式のユーザー向け呼称は、目的名へ置き換えず **「アプリ」／「サービス」**
  とする。内部 API・ログでは技術識別子 `desktop` / `service` を使用してよい。
- 初回画面には、既存の各設定画面へ移動できる折りたたみ式の進捗チェックリストを
  表示する。順序は「PLC 接続 → 収集グループ → タグ登録 → SIM 確認 → 実機確認 →
  サービス設定」を基本とし、途中保存・前工程への戻りを許す（**2026-08-31
  に実機動線へ見直し済み** - 実際の実装は §9.6・§9.8 を参照。「SIM 確認 →
  実機確認」は「収集開始 → モニタで値確認」に置き換わった）。
- 全画面共通の運転バーで現在状態を常時表示し、詳細は「運転」画面へ集約する。
  停止中は「開始」「全 PLC シミュレーション」、運転中は「停止」を主操作とする。
  「開始」は保存済みの接続別 SIM 設定に従うため、直前に
  `実機 3接続 / SIM 1接続` のような実効内訳を表示する。
- 初版（2026-08-09時点）では、実機／SIM 運転中の PLC 接続、収集グループ、タグ構成の
  編集をロックし、「停止して編集」を案内する方針だったが、**UX-5 改定（2026-08-11）
  により、運転中の編集は pending change queue へ保存し、明示操作の「適用」または
  「キャンセル」で扱う方式へ変更・実装済み**（TAG-P0-3、§9.3 参照）。「停止して編集」
  への案内は行わない。**2026-09-09 オーナー決定（#341、2026-09-14 実装）**:
  この queue 化は**ロックダウン済みのときだけ**に限定する。ローカル管理中（未ロック
  ダウン）は運転中の編集をそのまま受け付け、即時・無停止で反映する。タグ画面の
  表編集モードも、停止中に加えてローカル管理中なら運転中でも有効にする。
- `docs/plan.md` §4c と `docs/hub/tag-server-design.md` が記載するオンライン部分再構成は、
  内部基盤として維持する。UI と直接 REST の運転中編集要求は、ローカル管理中ならその場で、
  ロックダウン済みなら pending queue の明示適用時に、いずれもこの部分再構成機構
  （`apply_config`）を呼ぶ形で反映する（#341、2026-09-14。どちらの経路でも収集は
  止めない）。
- タグ単票フォームは基本設定を常時表示し、高度設定を折りたたむ。
- タグ作成後は「登録して次へ」と「登録して閉じる」を分け、選択中の親と安全な
  共通値を保持する。接続／グループ、型、単位、スケーリング、しきい値は保持可能、
  名前、アドレス、式は毎回初期化し、`writable` は常に OFF へ戻す。タグ種別を
  変更した場合は `retain` も OFF へ戻す。
- 日常的な大量編集は、タグ複製と一括有効／移動を先行し、差分確認付き Grid 編集を
  次段階とする。
- CSV は新規登録と既存更新を分離し、更新前に差分プレビューを必須とする。
- タグ CSV とは別に、PLC 接続・収集グループを含む profile export / import を
  設ける。
- タグアドレスは自由入力を残し、プロトコル別候補、例、即時検証で補助する。
- サービスの現在操作と「Windows 起動時にサービスを自動起動する」は別項目とする。
  自動起動は初期 OFF とし、ON へ変更してもその場ではサービスを開始しない。
- 全 PLC シミュレーション中は管理画面用 REST / WS で値を確認できるが、実機履歴へ
  保存せず、運用向け MQTT / gRPC 出力は既定 OFF とする。接続別 SIM と、それに
  依存する演算タグにも同じ識別・除外規則を適用する。E2E 試験時だけ SIM metadata
  付き専用出力をその run context 内で明示有効化でき、停止時に解除する。
- ウィンドウの `×` は常にタスクトレイへ格納し、初回だけ収集継続を通知する。
  明示的な「アプリを終了」は、アプリ収集中なら停止と flush を確認してから行う。
  サービス運転中に管理画面を終了してもサービスは停止しない。
- 主要ナビゲーションを「運転」「設定」「モニタ」「外部連携」「管理」へ再編し、
  「設定」は PLC 接続→収集グループ→タグの順に並べる。
- トレイは状態、画面を開く、安全側の停止、ホストに応じた終了だけを提供する。
  開始と再起動は preflight と接続内訳を確認できる本画面に限定する。
- 通常画面のサービス操作は Hub Admin と Windows の専用ローカルグループ
  `BantoHub Operators`（または Windows 管理者）を双方要求する。専用グループへは
  日常の状態照会、開始／停止／再起動だけを委任し、登録解除、自動起動、ACL／
  グループ／実行バイナリ変更は UAC を必須とする。Hub 停止中の fallback は
  Windows 管理者または専用グループだけが操作できる。

> **2026-08-11 追補（オーナー指示）**: UX-5 の公開操作方針を改定する。運転中の
> 構成編集は「拒否（409）」ではなく「**下書きキューへ保存**」を標準とし、
> 実行構成への反映は人が任意タイミングで明示的に実行する。反映前の提案は
> **キャンセル可能**とし、キャンセル時は実行構成へ一切影響を与えない。既存の
> オンライン部分再構成基盤（`apply_config`）は、即時反映のためではなく
> 「明示適用時の反映エンジン」として用いる。

### 9.2 現行タグ登録 UI/UX の評価（2026-08-09）

#### 評価方法

- 基準コミット `cc255b4` のタグ画面、共通 Drawer / Tree / Grid、REST、
  一括登録、CSV、収集再構成をコード照合した。初回評価時の `8206fcf` から
  `cc255b4` までに対象 UI・タグ CRUD の製品コード変更はなく、評価結果は有効である。
- 一時 DB と内蔵 Modbus シミュレータを使って最新 UI をローカル起動し、初回
  アカウント作成、PLC 接続、収集グループ、単票タグ、連続登録、CSV 画面、
  不正アドレス、1280 / 1024 / 800 px 幅を実操作した。
- `vitest` は 2ファイル・150テスト成功、`svelte-check` は
  0 errors / 0 warnings だった。ただしタグ画面そのものの E2E、Drawer、Tree、
  連続登録 UI、大量件数、アクセシビリティの自動テストは現状ない。

#### 総合評価

| 視点                 | 評価 | 強み                                                                 | 主な不足                                                                         |
| -------------------- | ---- | -------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| 構造・一覧性         | ○    | 接続→グループのツリー、全高 Grid、右 Drawer は階層型タグ設定に適する | 外部公開名や詳細属性、現在の実行反映状態が一覧から分からない                     |
| 初回学習             | △    | 単票、連続、CSV の入口は一画面に集約                                 | PLC→グループ→タグ→値確認が別画面に分断され、次工程と親設定の引継ぎがない         |
| 単票登録             | △    | 種別に応じた項目切替、フィールド別サーバーエラー                     | 基本項目と高度項目が同列、専門語が多い、プロトコル別アドレス案内がない           |
| 連続・CSV            | △    | プレビュー→dry-run→all-or-nothing 登録は安全な土台                   | 連続点数の実行時不具合、複製・更新なし、16進／ビット連番と大量プレビューが弱い   |
| 安全性・信頼         | ×    | `writable` は既定 OFF、演算タグは強制 OFF                            | 不正構成でも「作成しました」と表示し、保存と Collector 反映を区別しない          |
| 誤操作防止           | △    | 削除確認、権限制御、SIM の文字付き警告                               | 未保存破棄、同時更新、保存／削除競合、運転中編集のサーバー側ロックがない         |
| キーボード・支援技術 | △    | label、dialog、Esc、Grid の基本 ARIA はある                          | Drawer のフォーカス、Tree/Grid 操作、エラー関連付け、読み取り専用詳細が不十分    |
| 狭い画面             | △    | Toolbar は折り返し、Drawer は幅上限を持つ                            | Sidebar 240px + Tree 280px が固定で、800px 幅では Grid がほぼ2列しか見えない     |
| 大量タグ             | △    | 一覧 Grid は行仮想化済み                                             | 全件取得／検索、ツリー集計、CSV/連続プレビュー全行 DOM、性能基準がない           |
| 実装基盤             | ○    | API・純関数・共通部品が分離され、一括 API のテストがある             | ページレベル状態機械と UI E2E がなく、実行時型不整合を静的検査で検出できていない |

#### 維持すべき長所

- Connection → Collection Group → Tag の概念をそのまま表す master-detail 構成。
- 一覧を閉じずに設定できる Drawer と、数千行でも DOM を抑える BantoGrid。
- `plc` / `computed` / `internal` ごとの配置制約と入力項目切替。
- viewer / editor / admin の権限制御と、書き込み許可の安全側既定。
- 連続登録・CSV の「クライアントプレビュー → サーバー dry-run → 本登録」と
  all-or-nothing の一括 API。
- CSV の UTF-8 BOM、引用符、改行、日本語、行番号付きエラーに対する純関数テスト。
- SIM を色だけでなく `⚠ SIM` の文字でも表す事故防止方針。

### 9.3 タグ登録 UI/UX の必須改善

以下は好みではなく、デスクトップアプリ公開前に解消すべき正しさ・安全性の問題と
する。

#### TAG-P0-1: 連続登録の点数変更を修正する

実画面で点数を `1` から `5` へ変更すると、`<input type="number">` の
`bind:value` が number を設定する一方、`continuousParams()` が
`form.count.trim()` を呼ぶため `TypeError: count.trim is not a function` が発生し、
画面は5と表示してもプレビューは1件のままになった。

対象: `apps/banto-hub/src/routes/(app)/tags/+page.svelte:444-523`

受け入れ条件:

- 点数 `1`、`2`、`1000` の入力値とプレビュー件数が常に一致する。
- `0`、負数、小数、非数、`1001` 以上は、人間可読なインラインエラーになる。
- 点数、開始番号、小数桁、スケーリング、しきい値を実 DOM から変更する
  コンポーネント／E2E テストを追加する。

> **2026-08-09 ロジック側は修正済み（T18-1）**: `form.count.trim()`
> クラッシュ本体を修正した。`ContinuousFormState`/`buildContinuousParams`
> を `apps/banto-hub/src/routes/(app)/tags/+page.svelte` から
> `apps/banto-hub/src/lib/banto/continuousRegistration.ts` へ切り出し、
> `count`/`startNumber`/`decimals` のパースを §16.4 で導入した
> `parseOptionalNumber`（`tagFormNumeric.ts`）経由にした（`.trim()` は
> `collectionGroupId`/`namePattern`/`startAddress` など string 保証
> フィールドにのみ残す）。単体テスト（`continuousRegistration.test.ts`）で
> 点数 `1`/`2`/`1000` の行数一致と `0`/負数/`1.5`/`1001` のエラー
> メッセージを確認済み（`pnpm --filter banto-hub check`/`test` 共にグリーン）。
>
> **2026-08-09（本 PR、T18-1 続き）: 実 DOM／E2E 側も完了、TAG-P0-1 は
> closed**。§16.3「banto-hub の Playwright/DOM テスト基盤を T18-1 へ前倒し」
> の一環で `e2e/banto-hub.playwright.config.ts`（`pnpm e2e:banto-hub`、
> chronogazer の `e2e/playwright.config.ts` と同型・ポート/一時DB/出力先を
> 分離）を新設し、実際に起動した `banto-hub`（`embed-ui`）バイナリに対して
> `e2e/tests-banto-hub/banto-hub-tags-continuous.spec.ts` が「点数 `1`/`2`/`1000` の
> 入力とプレビュー件数（`プレビュー（N件）`見出し）の一致」と「`0`/`-1`/
> `1.5`/`1001` それぞれで `.err` に人間可読なエラー文言が出ること」を実
> ブラウザ DOM から確認する。あわせて `e2e/tests-banto-hub/banto-hub-smoke.spec.ts`
> で初回セットアップ／ログイン・ログアウト／サイドバー遷移の smoke も追加
> した。受け入れ条件の3点（点数一致・エラー表示・実 DOM テスト）を全て
> 満たしたので、この項目のロジック/DOM 両方の TODO はここで完了とする。

#### TAG-P0-2: 「保存成功」と「実行可能」を一致させる

実画面で Modbus 接続配下へ SLMP 形式 `D100` を登録したところ、タグ画面は
「作成しました」と表示して DB に保存した。その後、別の状態画面にだけ
「タグ 誤設定タグ のアドレス D100 が不正」と表示され、既存 Collector は旧構成で
動き続けた。現状のタグ検証はアドレス非空までで、プロトコル別解析・演算式・DAG
検証が保存後の `rebuild()` に残り、`rebuild_and_notify()` の失敗を CRUD 応答へ
返していないためである。

対象:

- `crates/banto-tags/src/tag.rs:290`（入力検証）
- `crates/banto-collect/src/config.rs:306`（プロトコル別構成）
- `apps/banto-hub/core/src/rest.rs:1690`（再構成失敗の扱い）
- `apps/banto-hub/src/routes/(app)/tags/+page.svelte:282`（成功通知）

方針:

- 単票、連続、CSV、運転開始が同じ **全構成 preflight** を使用する。
- アドレス、データ型、占有範囲、スケーリング、演算式、参照、循環を、接続・
  グループ・タグ・CSV 行に紐付けて返す。
- preflight に失敗した提案構成は DB へ保存せず、保存成功した構成は必ず実行可能と
  する。不正な作業途中を残す下書きは将来の別機能とする。
- 停止中の保存は Collector を起動せず `configured_revision` だけを進める。
  運転開始時にも同じ preflight を再実行し、成功後に `running_revision` を
  追いつかせる。

受け入れ条件:

- 不正な Modbus / SLMP アドレスを登録して「成功」のみを表示しない。
- 演算タグの未解決参照・循環も、別画面へ移動せず該当フォームで確認できる。
- 検証失敗時に Collector、実行 revision、PLC セッションを変更しない。
- 保存済みだが未反映の場合は、解消まで残る状態表示と理由を出す。

> **位置づけ（2026-08-09 オーナー決定、§16.2 に本記録）**: TAG-P0-2 は偶発
> バグの修正ではなく、I1 CRUD の既存設計判断を覆す製品方針変更である。現行の
> `rebuild_and_notify`（`apps/banto-hub/core/src/rest.rs`）は設計上
> 「rebuild 失敗は CRUD 自体の失敗にしない — 失敗はログと `/api/v1/status` の
> `last_config_error` にのみ出す」（tag-server-design.md §4.3 のオンライン動的
> 変更モデルに由来）で実装されている。本項はこの「保存 → 非同期 rebuild →
> 失敗握り潰し」を、全構成 preflight による「保存前検証 → 保存成功＝実行可能を
> 保証」へ置き換える。詳細と関連文書への注記は §16.2 / §16.5 を参照。
>
> **実装メモ（2026-08-10、T14-3 + `cursor/t18-1-tag-p0-2-e3cb`、closed）**:
> バックエンド側は T14-3 でほぼ完了済みだった -
> 単票・連続・CSV・運転開始の全経路が同じトランザクション内 preflight
> （`preflight_transaction` → `build_catalog_from`/`computed::build_plan`/
> `build_config_from`、`apps/banto-hub/core/src/rest.rs`）を通り、失敗すると
> DB へのコミット前にロールバックする（422 validation、field は常に
> `"configuration"` — `preflight_api_error`）。単票 create の同保証は
> `apps/banto-hub/core/tests/t11_batch_tags.rs::single_invalid_address_rolls_back_the_db_and_configured_revision`
> で確認済み。残っていたギャップは UI 側のみ:
>
> 1. `tags/+page.svelte` の `applyFieldErrors` は preflight 失敗を
>    `createErrors`/`editErrors` マップへ `configuration` キーで入れていたが、
>    `tagFields` snippet はどの単票フィールドにも属さない `configuration`
>    キーを描画しておらず、成功トーストも出ない（`fieldErrors` を返した
>    呼び出し元は `toastStore.push` をスキップする）ためサイレント失敗に
>    近かった。`tagFields` の `form-grid` 直上に
>    `{#if errors.configuration}<p class="err" role="alert">{errors.configuration}</p>{/if}`
>    を追加し（create/edit 両方の form がこの1つの snippet を render する
>    ため1箇所で足りる）、加えてメッセージに「アドレス」を含む場合は
>    `errors.address`（未設定のときのみ）にも同じ文言をコピーしてアドレス
>    欄の直下にも出すようにした。
> 2. 実 DOM 受け入れが無かった: `e2e/tests-banto-hub/banto-hub-tags-p0-2-preflight.spec.ts`
>    を追加し、simulation modbus-tcp 接続配下に SLMP 形式 `D100` を
>    タグ登録 Drawer から送信して「成功トーストが出ない」「preflight
>    エラー（role=alert、`アドレス`/`不正` を含む）が画面内に見える」
>    「DB（`GET /api/tags`）にも一覧グリッドにも残らない」ことを確認する。
>    回帰として正当な Modbus 参照番号 `40010` での成功も同 spec に含めた。
>
> 受け入れ条件4点は全て満たしている:
>
> - 「不正な Modbus / SLMP アドレスを登録して『成功』のみを表示しない」:
>   本 PR の e2e で確認済み（上記）。
> - 「演算タグの未解決参照・循環も、別画面へ移動せず該当フォームで確認
>   できる」: `computed::build_plan` の失敗も同じ `preflight_snapshot` →
>   `preflight_api_error`（field="configuration"）経路を通るため、本 PR で
>   追加したフォーム表示がそのままカバーする（個別の e2e シナリオは本 PR
>   のスコープ外 - アドレス検証と同一コード経路のため追加の実装は無い）。
> - 「検証失敗時に Collector、実行 revision、PLC セッションを変更しない」:
>   preflight は DB コミット前に実行され失敗時はロールバックするため
>   （T14-3、`preflight_transaction` が呼ばれるのは `sqlx::Transaction` を
>   開いた後・commit する前）、そもそも構成が変わらず Collector の
>   rebuild 自体が起きない。
> - 「保存済みだが未反映の場合は、解消まで残る状態表示と理由を出す」:
>   この条件が想定していた状態（保存は成功したが rebuild が失敗し実行に
>   反映されない中間状態）は、全構成 preflight が「保存成功 = 実行可能」を
>   保証する設計変更そのものによって発生し得なくなった（状態表示を追加
>   したのではなく、その状態自体を無くした）。

#### TAG-P0-3: 運転中編集のキュー化と手動適用/キャンセル

UX-5（2026-08-11 追補）の決定を UI 表示だけで終わらせず、サーバー契約として固定
する。**2026-09-09 オーナー決定・2026-09-14 実装（#341）で、この契約は運転状態では
なくロックダウン状態で分かれるようになった**:

- **ローカル管理中（未ロックダウン）**: 運転中でも単票 CRUD・一括 API・CSV・直接 REST の
  編集要求をそのまま受け付け、preflight 合格後に**収集を止めずに即時**実行構成へ
  反映する（pending change queue を経由しない）。
- **ロックダウン済み**: 運転中の編集要求を「実行構成へ即時反映」せず
  **pending change queue** として保持する。反映は明示操作（適用）でのみ行い、
  適用前はキャンセルできる。**適用に収集の停止は要らない**（#341）。

（**旧契約（2026-08-11〜2026-09-08）**: ロックダウン状態によらず「運転中の編集は
すべて queue、適用には収集停止が必要（直接 API は 409）」。以下の受け入れ条件は
ロックダウン済み側の条件として読むこと。）

受け入れ条件（**2026-09-09 オーナー決定 / 2026-09-14 実装（#341）で改定**。
以下は**ロックダウン済み**のときの条件で、ローカル管理中は「収集中でも受け付けて
即時・無停止反映、pending queue を経由しない」が正）:

- ロックダウン済み + 運転中の編集要求は `pending_change` として保存され、`running_revision` と実行構成を変更しない。
- 画面は「未適用の変更あり（N件）」を常時表示し、`適用` と `キャンセル` を提供する。
- `適用` は明示操作時にのみ実行され、共有 preflight 成功時だけ `apply_run` される。
  **収集を止める必要はない**（2026-09-14 オーナー回答で `CollectionState::Stopped`
  要求＝ 409 `collection_edit_locked` を撤廃）。適用後も収集は `Running` のまま、
  run mode も変わらない。
- `キャンセル` は pending queue を破棄し、実行構成に変更を与えない。
- 適用処理は直列化され、切替競合で再構成を二重実行しない（`CollectionController`
  の `transition` ロック - start/stop/set_mode と同じもの）。

**実装状況（2026-08-12）**: 上記の queue/apply/cancel 本体は `37b665f`
（運転中編集を pending queue へ保存し管理 API を追加）・`ffbc7ac`（pending
change apply API と状態遷移を実装）で実装済み。**同日追加**: apply
時に対象リソース（`plc_connections`/`collection_groups` の
update/delete）の内容が enqueue 後に他経路で変更・削除されていないかを
再検証する **per-resource フィンガープリントガード**を追加した
（`pending_changes.base_fingerprint` — enqueue 時点で対象行を
`serde_json::to_string` した文字列を保存し、apply 直前に再取得・再比較
する）。あえてグローバルな `configured_revision` 比較にしていないのは、
`execute_pending_apply` の成功時に `commit_catalog_and_notify` が毎回
グローバル revision を進めるため、複数件を連続適用するフローと相性が
悪いから（詳細は `apps/banto-hub/core/src/rest.rs` の
`compute_pending_base_fingerprint` doc comment）。不一致時は該当の
pending change が `failed` になり、`failure_reason` に日本語の説明を
残す。あわせて、`failed` の提案もキャンセル可能にした（従来は `pending`
のみ）ので、コンフリクトで詰まった提案を破棄して再作成する復旧経路が
できた。`tags.*` は既存の `expectedRevision` 楽観ロック
（`TagUpdateError::RevisionConflict`）で個別にガードされているため、
本ガードの対象外のまま。

**追加実装（`claude/pending-requeue`、2026-08-14）**: `failed` の提案を
`pending` へ差し戻す「再試行（再キュー）」導線を追加した
（`PendingChangesService::requeue_pending`、`POST
/api/pending-changes/{id}/requeue`、status 画面「再試行」ボタン）。
`base_fingerprint`・`payload`・`base_configured_revision` はあえて
再計算せず据え置く — 据え置けば再 apply 時に上記フィンガープリント
ガードが同じ内容で再チェックされるため、一過性の失敗は再試行で回復でき、
enqueue 後に対象行が別経路で変わっている真のコンフリクトは再試行後も
安全に再度 fail する（黙って上書きしない）。**2026-09-14 追記（#341）**:
当時この節が例に挙げていた「収集稼働中の 409」は撤廃された（適用は収集を
止めずに通る）。現在の一過性失敗の典型は、同名タグが別経路で先に作られて
いた等の一意制約違反である。

### 9.4 タグ登録 UI/UX 改善パッケージ

#### TAG-UX-A: 初回導線と親設定の引継ぎ（P1）

- 初回チェックリストから PLC 作成→接続テスト→グループ作成→タグ作成→SIM
  値確認を連続導線にする。
- PLC 作成後は次のグループ、グループ作成後は次のタグへ進む CTA を表示する。
- ツリーで選択中の接続／グループを単票・連続登録へプリセットする。
- T13-3 の右クリック作成に加え、キーボード・タッチでも使える常時表示の作成操作を
  必ず用意する。
- 空状態を「データがありません」だけにせず、不足する前工程と移動ボタンを示す。

受け入れ条件:

- 空環境から最初の SIM 値確認まで、サイドバーを探索せず案内だけで完了できる。
- 作成した親 ID が次工程へ自動設定され、誤った `calc` / `mem` 配下を選ばない。
- 選択グループからタグを作る場合、グループの再選択を要求しない。

**2026-08-31 見直し**: 「接続テスト→…→SIM 値確認」の工程列は実機動線へ
見直し済み（現行は「PLC 作成→グループ作成→タグ作成→収集開始→モニタで
値確認」）。詳細・見直し理由は §9.6・§9.8 を参照。

#### TAG-UX-B: PLC 技術者向けフォーム（P1）

- 入力順を「タグ種別 → 接続／グループ → 名前 → アドレス → データ型」とする。
- 常用する基本設定と、「表示・スケーリング」「しきい値」「書き込み安全設定」等の
  詳細設定を `fieldset` / 折りたたみで分ける。
- `RawLo` 等は「入力下限 (RawLo)」のように日本語を先に表示する。
- 選択した接続プロトコルに合わせてアドレス例、対応デバイス、占有範囲、bit 指定を
  切り替え、入力中に共通 preflight を実行する。
- 保存前に最終外部名 `{connection}.{group}.{tag}`、実機／SIM、書き込み許可を
  固定領域で確認できるようにする。
- 作成後は「登録して次へ」と「登録して閉じる」を分け、連続作業では親設定と
  明示選択した共通値を保持する。

受け入れ条件:

- 通常の PLC タグは基本項目だけで登録できる。
- 詳細設定を閉じても値を失わず、詳細側エラー時は自動展開する。
- Modbus 選択時に `D100` を推奨例として表示しない。
- 書き込み許可の文言は「外部クライアントから PLC への書き込みを許可」とし、
  ON 時に安全上の影響を説明する。

#### TAG-UX-C: 未保存、競合、実行中操作（P1）

- create / edit を `<form>` 化し、必須表示、Enter 送信、クライアント軽量検証と
  サーバー検証を組み合わせる。
- dirty 状態を持ち、Esc、背景、`×`、別行選択、画面移動で同じ破棄確認を行う。
- 保存、削除、検証、登録、閉じるを Drawer 単位の busy 状態で相互排他にする。
- revision / ETag で後勝ち上書きを防ぎ、競合時は差分を表示する。
- 削除前に演算タグ等の参照影響と完全な外部名を表示する。
- 初期読込失敗、0件、検索結果0件、再読込中、stale 一覧を区別し、画面内に
  再試行を置く。

> **2026-08-09 一部実装（T18-1、`cursor/t18-1-form-dirty-e3cb`）: dirty
> 追跡と破棄確認、および busy 中の閉じる操作の抑止を実装済み。**
> `apps/banto-hub/src/lib/banto/formDirty.ts`（`isFormDirty` -
> `JSON.stringify` 比較、単体テスト `formDirty.test.ts`）を新設し、
> `Drawer.svelte` に `onRequestClose?: () => boolean` フックを追加した
> （Esc・オーバーレイクリック・`×` はすべてこのフック経由。`false` を
> 返せば `onclose` は呼ばれず開いたまま。未指定時は従来どおり即
> close で後方互換 - 呼び出し元は現状 `tags/+page.svelte` のみ）。
> `tags/+page.svelte` は create/edit/連続登録/CSVインポートの各 Drawer に
> ついて開いた時点のスナップショット（`*Baseline`）を保持し、
> `confirmDiscardIfNeeded()` が dirty なら `window.confirm` で破棄確認
> （確認文言は既存 `handleDelete` と同方式）する。この関数を
> Drawer の `onRequestClose`・別タグ行選択（`selectTag`）・他 Drawer を
> 開く操作（`openCreateDrawer` 等）・画面遷移（`beforeNavigate`）の
> すべてから共通で呼ぶことで「同じ破棄確認」を実現している。
> `creating`/`saving`/`validating`/`applyingContinuous`/`csvValidating`/
> `csvApplying` のいずれかが真の間は `confirmDiscardIfNeeded()` が
> 無条件に `false` を返し、確認すら出さず閉じる操作を止める（busy 中は
> 閉じられない）。実 DOM 受け入れは
> `e2e/tests-banto-hub/banto-hub-tags-dirty-confirm.spec.ts`
> （`pnpm e2e:banto-hub`）。
>
> **2026-08-09 追加実装（T18-1 続き、`cursor/t18-1-drawer-busy-e3cb`）:
> 3点目「保存、削除、検証、登録、閉じるを Drawer 単位の busy 状態で相互
> 排他にする」を実装済み。** それまで `handleDelete` に busy フラグが無く
> 連打可能で、各ボタンの `disabled` が自分のフラグだけを見ていたため
> Drawer 内で相互排他になっていなかった（保存中でも削除できる、削除中
> でも保存・×クローズができる等）。`deleting`（`$state`、
> creating/saving と同じ try/finally パターン）を追加し `isDrawerBusy()`
> の OR に含めた上で、edit の保存・削除、create の登録、連続登録の検証・
> 登録、CSV インポートの検証・登録・ファイル選択 (`<input type="file">`)
> の `disabled` を、それぞれ自前のフラグ参照から `isDrawerBusy()`
> （元の個別条件と組み合わせるべきもの — create の `groups.length === 0`、
> 連続登録/CSV の `!continuousValidatedFresh`/`!csvValidatedFresh` は維持）
> に統一した。これにより「今開いている Drawer で何か1つでも実行中なら、
> その Drawer 内の全アクションがブロックされる」が徹底される。実 DOM
> 受け入れは `e2e/tests-banto-hub/banto-hub-tags-busy.spec.ts`
> （`pnpm e2e:banto-hub`、`page.route` で `DELETE /api/tags/:id` を遅延させ、
> 削除実行中に保存ボタンが disabled かつ `×` でも確認さえ出さずに閉じ
> られないことを確認）。
>
> **2026-08-09 追加実装（T18-1 続き、`cursor/t18-1-tags-form-e3cb`）:
> 1点目「create / edit を `<form>` 化し、必須表示、Enter 送信、クライアント
> 軽量検証」を実装済み。** `tags/+page.svelte` の create・edit Drawer 内側
> （`tagFields` snippet を包む要素）を `<div class="drawer-section">` から
> `<form class="drawer-section" onsubmit={...}>`（onsubmit 内で
> `event.preventDefault()` してから create は `handleCreate()`、edit は
> `saveEdit()` を呼ぶ）に変更し、`login/+page.svelte` の既存パターンに
> 合わせた。「作成」「保存」ボタンは `type="submit"` にして `onclick` を
> 外した（`disabled` 条件は変更なし）。edit の「削除」は従来どおり
> `type="button"` と `onclick={handleDelete}` のまま維持し、submit させ
> ない（削除は別の非同期操作であり、フォーム送信の対象ではない）。
> `tagFields` 側は `name`・`collectionGroupId`（収集グループ）・
> `tagKind === 'plc'` 時の `address`・`tagKind === 'computed'` 時の
> `expression` に HTML `required` 属性と、`.required` クラス（CSS 追加
> のみ）を当てた `*` の視覚的な必須マークを付けた。他の数値・オプ
> ション項目（RawLo/RawHi/しきい値等）には付けていない — バックエンド
> 側で既に「未設定 = 送信しない」という設計（`toInput` の
> `parseOptionalNumber`）のため、クライアント側の必須表示はサーバーが
> 実際に必須とする項目だけに限る。continuous/csv Drawer はこの PR では
> 変更していない（対象外）。実 DOM 受け入れは
> `e2e/tests-banto-hub/banto-hub-tags-form.spec.ts`（`pnpm e2e:banto-hub`）
> で、create Drawer で必須項目入力後 Enter 送信でタグが作成されること、
> 名前を空にしたまま送信すると HTML5 制約検証で `POST /api/tags` 自体が
> 発生しないこと（`page.route` でカウント）、edit Drawer でも Enter 送信
> で保存できることを確認している。既存の busy/dirty/continuous/smoke の
> 4 spec も同じ実行で全て green のままであることを確認済み。
>
> **2026-08-09 追加実装（T18-1 続き、`cursor/t18-1-tags-load-state-e3cb`）:
> 6点目「初期読込失敗、0件、検索結果0件、再読込中、stale 一覧を区別し、
> 画面内に再試行を置く。通信失敗を『タグ0件』と表示しない」を実装済み。**
> それまで `tags/+page.svelte` は `loading` フラグしか持たず、`reload()`
> が失敗すると toast だけ出して `tags` はそのまま（初回失敗なら空配列の
> まま）だったため、「通信失敗」と「タグ0件」が画面上で区別できなかった。
> `monitor/+page.svelte` の `loadError`（`$state<string | null>`）と同じ
> パターンを持ち込み、`reload()` を「一旦ローカル変数
> (`nextGroups`/`nextConnections`/`nextTags`) に受けてから全部揃った時点で
> まとめて `groups`/`connections`/`tags` へ代入し、成功時のみ `loadError`
> を `null` に戻す。失敗時は代入をスキップして直前の一覧を保持
> （stale 維持）」という形に変更した。右ペインの表示は次の優先順位で
> 分岐する:
>
> 1. `loading && tags.length === 0 && !loadError` → 「読み込み中…」。
> 2. `loadError && tags.length === 0`（初回失敗、一覧なし）→
>    `.empty-state` に `.err` のエラー文言と `type="button"` の
>    「再試行」ボタンのみを表示し、空の BantoGrid も「タグがありません」
>    も出さない（受け入れ条件「通信失敗を『タグ0件』と表示しない」の
>    直接対応）。
> 3. それ以外（`tags.length > 0` または真の空）はまず `loading`/
>    `loadError` に応じたバナーを一覧の上に出し、その下で一覧本体を
>    出す: `loading` なら「再読込中…」（stale な一覧はそのまま表示を
>    継続）、`loadError` なら `.reload-banner`（エラー文言 + 再試行
>    ボタン + 「前回の読込内容を表示しています。」の note）を表示し、
>    stale な一覧を隠さない。`loading && loadError` が同時に成り得る
>    （再試行実行中）場合は `loading` を優先しバナーを一時的に隠す
>    （指示どおり）。
> 4. 一覧本体側は `tags.length === 0` なら「タグがありません。」
>    （真の空）、`filteredTags.length === 0`（検索/ツリーフィルタで0件）
>    なら `monitor/+page.svelte` と同趣旨の「条件に一致するタグが
>    ありません。」、それ以外は通常の `BantoGrid` を表示する。
>
> 実 DOM 受け入れは `e2e/tests-banto-hub/banto-hub-tags-load-state.spec.ts`
> （`pnpm e2e:banto-hub`）で、(1) `GET /api/tags` を `page.route` で
> abort させた初回失敗時に画面内エラー文言と「再試行」ボタンが見え、
> 「タグがありません」や `role="grid"` が出ないこと、(2) route を外して
> 「再試行」をクリックすると前提データの1件が一覧に表示されること、
> (3) 検索ボックスに一致しない文字列を入れると「条件に一致するタグが
> ありません。」（真の空の文言とは異なる）が出ることを確認している。
> トースト（`ToastHost.svelte`）も同じエラー文言を一時表示するため、
> 画面内バナーの検証は `.right-pane .err` に限定してトーストとの重複
> マッチを避けている。既存の busy/dirty/form/continuous/smoke の
> 5 spec も同じ実行で全て green のままであることを確認済み
> （計19 spec）。
>
> **2026-08-09 追加実装（T18-1 続き、`cursor/t18-1-tags-delete-impact-e3cb`）:
> 5点目「削除前に演算タグ等の参照影響と完全な外部名を表示する」を実装済み。**
> それまで `handleDelete` は `${selected.name} を削除しますか？`
> （タグ名のみ、外部名も参照影響も無し）で確認していた。フロントのみの
> 実装（新規 API/DB変更なし）で、`apps/banto-hub/src/lib/banto/tagDeleteImpact.ts`
> （純関数群、単体テスト `tagDeleteImpact.test.ts`）を新設した:
> `buildExternalName(conn, group, tag)` がバックエンド
> `hub.rs::build_catalog` の `format!("{}.{}.{}", ...)` と同じ規則で完全
> 外部名を組み立て、`findReferencingComputedTags(...)` がロード済み
> `tags` のうち `tagKind === 'computed'` かつ `expression` が削除対象の
> 外部名をタグ参照として含むものを探す（banto-expr のタグ参照は必ず3
> セグメントという文法制約 -
> `crates/banto-expr/src/parser.rs::parse_tag_ref_rest` - を単純化した
> 正規表現で近似し、前後の境界チェックで `a.b.c` が `a.b.c2` の一部として
> 誤マッチしないようにしている。完璧なレキサ移植はしていない — 実装
> 指示どおり「誤検出を減らす実用レベル」)。`formatDeleteConfirmMessage(...)`
> がこれらを `window.confirm` 用の複数行メッセージに整形する — 参照が無い
> 場合でも完全外部名は必ず出し、参照がある場合は参照元の演算タグの外部名
> 一覧と「削除すると参照が壊れ、サーバー側の検証で失敗し得る」旨の警告を
> 追加する。`tags/+page.svelte::handleDelete` はこれらを呼んで
> `window.confirm` の文言を差し替えただけで、削除処理自体
> （`deleteTag` 呼び出し、サーバー側 preflight による参照切れ拒否）は
> 変更していない — **クライアント側でハードブロックはせず、確認 OK なら
> 参照があっても従来どおり `deleteTag` を呼ぶ**（サーバーが拒否した場合は
> 既存の error toast で通知される、正しさの最終バックストップはサーバー
> 側 preflight のまま）。実 DOM 受け入れは
> `e2e/tests-banto-hub/banto-hub-tags-delete-impact.spec.ts`
> （`pnpm e2e:banto-hub`）で、演算タグ（`calc` 予約接続配下）を PLC タグを
> 参照する式で作成した上で、(1) 参照元が無いタグの削除確認に完全外部名が
> 出て「参照」の警告が出ないこと、(2) 参照元がある PLC タグの削除確認に
> 削除対象の完全外部名と参照元の演算タグの外部名が両方出ること、(3) その
> 確認を dismiss すればタグが残ることを確認している。
>
> **2026-08-09 追加実装（T18-1 続き、`cursor/t18-1-tags-revision-e3cb`）:
> 4点目「revision / ETag で後勝ち上書きを防ぐ」の前半（検出）を実装済み。
> 競合時の差分表示 UI（フィールド単位の並列比較）は明示的にスコープ外
> として後回しにした。** DB に
> `crates/banto-tags/migrations/0009_tags_revision.sql` で
> `tags.revision INTEGER NOT NULL DEFAULT 1` を追加し、
> `banto_tags::tag::TagService::update`/`update_tx` が成功する度に
> `revision = revision + 1` する楽観的ロックにした。
> `TagInput::expected_revision`（`#[serde(default)]`、`None` なら後方互換
> でチェック無し - relay-wright 等の既存クライアントは変更不要）に値を
> 渡すと `WHERE id = ? AND revision = ?` になり、0件更新でかつ行自体は
> 存在する場合を「他クライアントが先に更新した」競合として検出する。hub
> の REST 層（`update_tx` 経由、新設 `TagUpdateError::RevisionConflict(Tag)`）
> はこれを HTTP 409 + `error: "tag_revision_conflict"`・日本語 `message`・
> 現在の `tag` を含む JSON にマップする（`CollectionEditLocked` と同じ
> 409 パターン）。`relay-wright`/`banto-tags::TagService::update`（pool
> 版、relay-wright が使う公開シグネチャ）は互換のため
> `Result<Tag, BantoError>` を維持し、内部で競合を分かりやすい日本語
> メッセージの `BantoError::Other` に畳んでいる（relay-wright の UI・型は
> 変更していない）。管理 UI（`tags/+page.svelte::saveEdit`）は編集フォーム
> を開いた時点の `selected.revision` を `expectedRevision` として送り、
> `tagRegistryAdmin.ts` の新設 `TagRevisionConflictError`（`updateTag` が
> 409 + `tag_revision_conflict` を検出したときだけ投げる専用 Error、
> `current: Tag` を持つ）を受け取ったら **成功トーストは出さず**
> エラートーストでサーバーのメッセージを表示し、`selected`/`editForm`/
> `editBaseline` をサーバー最新の `Tag`（`err.current`）で上書きする
> （ローカルの未保存編集はここで破棄する - フィールド差分の並列表示は
> 本 PR のスコープ外と明記した通り作っていない）。`tags` 一覧配列内の
> 該当行も差し替える。検証は `cargo test -p banto-tags`（revision 関連
> 単体テスト7件追加、128件全て green）、`cargo test -p banto-hub-core --lib`
> （216件 green）、`cargo check -p relay-wright-core --tests`/
> `cargo check -p relay-wright --tests`（src-tauri 含め green、relay-wright
> は無変更コンパイル確認のみ）、`svelte-check`/`vitest run`（banto-hub、
> それぞれ 0 エラー・205件 green）。実 DOM 受け入れは
> `e2e/tests-banto-hub/banto-hub-tags-revision.spec.ts`
> （`pnpm e2e:banto-hub`）で、別経路（`page.request.put`）が先に
> `expectedRevision` 込みで更新して revision を進めた後、UI 側で保存すると
> 成功トーストが出ず競合メッセージが出ること、別経路側の値が黙って
> 上書きされないことを確認している。
>
> **2026-08-10 追加実装（T18-1 続き、`cursor/t18-1-tags-conflict-diff-e3cb`）:
> 4点目の残り「競合時は差分を表示する」を実装済み — これで TAG-UX-C は
> 6点全て実装済み（完了）。** 上記の検出（`selected`/`tags` をサーバー
> 最新に差し替え、`TagRevisionConflictError` を受け取る）はそのまま維持し、
> その後の挙動を「ローカル編集を黙って破棄してサーバー最新で上書き」から
> 「両方の値を並べて見せ、ユーザーに選ばせる」に変えた。フロントのみの
> 実装（新規 API/DB変更なし）:
>
> - 新設 `apps/banto-hub/src/lib/banto/tagConflictDiff.ts`
>   （`diffFormRecords(local, server, labels)`、単体テスト
>   `tagConflictDiff.test.ts` 7件）。`FormState` はページ内 private 型のため
>   ヘルパー自体は汎用（`Record<string, unknown>` 同士の比較）にしてあり、
>   `local`/`server` のキーの和集合を見て値が異なるフィールドだけ
>   `{ key, label, local, server }` として返す。値は表示用に正規化する
>   （`boolean` → 「オン」/「オフ」、空文字・`null`・`undefined` →
>   「（空）」）。`labels` に無いキーは `key` をそのままラベルとして使う。
> - `tags/+page.svelte::saveEdit` の競合分岐を変更: `editForm`
>   （ユーザーが送ろうとした値）はもう破棄せずそのまま残し、`editBaseline`
>   をサーバー最新値に差し替えて dirty のままにする（破棄確認の対象として
>   残す）。競合検出時点の `editForm` のスナップショット（`local`）と
>   サーバー最新値（`serverForm = formFromTag(err.current)`）を
>   `diffFormRecords` に渡し、結果を新設 `editConflict`
>   （`{ local, serverForm, serverTag, fields }`、`$state`）に保持する。
>   `collectionGroupId` は数値 ID のままだと差分表示で読みにくいため、
>   `conflictRecord()` でグループ名に変換してから比較する。フィールド
>   ラベル（日本語）はページ側の定数 `FIELD_LABELS` に持つ
>   （ヘルパー自体はフィールドの意味を知らない汎用実装のまま）。
> - edit Drawer の `<form>` 上部（`tagFields` の直前）に `editConflict` が
>   あれば競合パネルを表示する: 見出し「他のクライアントが先に更新して
>   います」、差分が1件以上あれば「項目｜あなたの入力｜サーバー最新」の表
>   （既存 `.preview-table` を流用）、差分が0件（内容は同じだが revision
>   だけ進んだ稀ケース）でも「内容は同じですが revision が進んでいます。」
>   と出す。ボタン2つ: 「サーバー最新を採用」（`resolveConflictWithServer`
>   - `editForm`/`editBaseline` をサーバー最新値に揃えてパネルを消す）と
>     「自分の内容で再保存」（`resolveConflictWithLocal` - `editForm` は
>     変更せず、`selected` が競合検出時に既にサーバー最新の revision を指す
>     ようになっている点を利用して `saveEdit()` を呼び直す。今度は
>     `expectedRevision` が最新値と一致するので通常どおり保存が通る）。
>     どちらのボタンも `isDrawerBusy()` 中は disabled にし、連打で
>     `saveEdit()` の二重実行を防ぐ。保存が成功した場合（競合パネル経由でも
>     通常の「保存」ボタン直接クリックでも）は `editConflict` をクリアする。
> - `selectTag`・`closeDrawer`・`openCreateDrawer`・`openContinuousDrawer`・
>   `openCsvDrawer`・`handleDelete` のいずれでも `editConflict = null` に
>   戻す（別タグを選ぶ・Drawer を閉じる・削除する、のいずれでも古い競合
>   パネルの状態を持ち越さない）。
>
> 検証は `svelte-check`（0エラー）、`vitest run`（banto-hub、212件 green -
> `tagConflictDiff.test.ts` 7件を含む）、`pnpm e2e:banto-hub`（26件 green）。
> 既存 `banto-hub-tags-revision.spec.ts` は挙動変更（ローカル編集を破棄せず
> パネルで選ばせる）に伴いアサーションを書き換えた
> （旧「保存直後にフォームがサーバー最新値に上書きされる」→ 新「保存直後は
> ローカル入力を保持したまま競合パネルが出る」）上で、差分パネルの表示
> （「あなたの入力」/「サーバー最新」の値）、「サーバー最新を採用」でフォーム
> がサーバー値になりパネルが消えること、そのまま保存し直せば成功すること、
> 2度目の競合で「自分の内容で再保存」を押すとローカルの入力が勝って
> revision が進むこと、の4テストに拡張した。
>
> **2026-09-15 追補（誤爆防止 - オーナー報告「設定中に操作ミスで閉じて
> しまい最初からやり直しになる」、v0.2.0-alpha.16）**: 2点目「dirty 状態を
> 持ち、Esc、背景、`×`、別行選択、画面移動で同じ破棄確認を行う」を、
> タグ編集 Drawer 以外の Drawer/Modal（接続・収集グループ）にも揃える形で
> 補強した。
>
> - `Drawer.svelte`/`Modal.svelte` に `dirty?: boolean`（既定 `false`）と
>   `onBlockedClose?: () => void` を追加した。`dirty` が `true` の間は
>   **Esc とオーバーレイクリックでは `requestClose()` を呼ばない**（＝
>   `onclose`/`onRequestClose` の確認自体が起きない）。`×` ボタン経由だけは
>   従来どおり - `onRequestClose` に確認を委ねたまま塞がない。ブロックされた
>   ことは `onBlockedClose` で呼び出し側へ伝え、案内（トースト）は呼び出し側
>   の責務にした（両コンポーネントとも banto-hub の型・ストアを import しない
>   規約のため）。3経路の判定自体は純関数
>   `apps/banto-hub/src/lib/components/drawerCloseGuard.ts::isCloseAllowed`
>   へ切り出し、単体テスト（`drawerCloseGuard.test.ts`）で固定した。
> - 調査で判明した事実: **`ConnectionDrawer.svelte`/
>   `CollectionGroupDrawer.svelte` にはこれまで未保存確認そのものが無かった**
>   （`onRequestClose` が `!isBusy()` のみ）。タグ編集 Drawer だけ
>   `confirmDiscardIfNeeded` で確認していたのに、接続・収集グループの
>   Drawer/Modal（新規作成ウィザード含む）は Esc・オーバーレイクリック・
>   `×` のどの経路でも未保存の入力を無確認で捨てていた。今回、両ファイルに
>   `tags/+page.svelte::createBaseline` と同じ流儀の `baseline`（開いた時点の
>   フォームスナップショット）を追加し、`isFormDirty(baseline, form)` を
>   `dirty` として `Drawer`/`Modal` へ渡すようにした。`onRequestClose` も
>   `!isBusy()` だけでなく `dirty` なら `window.confirm` で「変更を破棄
>   しますか？」の確認を出すよう改めた（`confirmDiscardIfNeeded` と同じ
>   文言・同じ順序）。3ステップの作成ウィザードでも `baseline` は開いた
>   時点のまま変わらないため、ステップを進めて入力するだけで自然に `dirty`
>   になる。保存成功後・pending queue プリフィル反映時は `baseline` も
>   一緒に差し替え、システム側の更新を未保存扱いにしないようにした。
> - タグ編集 Drawer 自体の破棄確認ロジック（`confirmDiscardIfNeeded`）は
>   変更していない - 今回追加したのは Esc・オーバーレイクリックの誤爆防止
>   （`dirty` prop 配線）だけ。
> - ペイン構成の見直し（右ペイン常設化）は別 issue のまま、今回は触っていない。
> - 検証は `svelte-check`（0エラー）、`vitest run`、実 DOM は
>   `e2e/tests-banto-hub/banto-hub-tags-drawer-accidental-close.spec.ts`
>   （タグ編集 Drawer の Esc・オーバーレイクリック・`×` 3経路、接続 Drawer の
>   Esc・オーバーレイクリック2経路）。

> **2026-09-15 追補その2（#375、v0.2.0-alpha.17、`feat/375-tag-edit-pane`）:
> タグの「編集」「連続登録」を非モーダルの右ペインへ移した（オーナー決定）。**
>
> - **モーダルだった理由**（当初）: 編集は「1件を開いて閉じる」一過性の操作
>   と捉えており、既存の汎用部品 `Drawer.svelte`（右からのスライドオーバー、
>   T13-1）をそのまま使うのが最小実装だった。フォーカスと注意を編集対象に
>   集めるという意味でも、モーダルは素直な選択だった。
> - **覆した理由**（2026-09-15 オーナー報告）: **編集中に左ツリーと中央
>   グリッドを見られない構造**そのものが問題だった。式や設定値を入力しながら
>   参照先タグの現在値・他グループの設定を確認できず、確認しようとする操作
>   （外側クリック）がそのまま閉じる操作になって入力をやり直す事故が起きて
>   いた。誤爆自体は上の 2026-09-15 追補（#376）で塞いだが、**「確認したければ
>   一度閉じるしかない」という制約はモーダルである限り残る**。ペインなら、
>   一度閉じることなく参照でき、#342 段階 C（ツリー／グリッドから式欄へ
>   タグ名を挿入）も既存のツリーとグリッドをそのまま使えるようになる
>   （3階層ツリーの新設が不要になる）。
> - **今回の範囲**: タグ画面の Drawer 4 モードのうち `edit` と `continuous`
>   だけをペイン化した。`struct`（構造体展開）と `csv`（CSV 取り込み）は
>   一過性のウィザードなのでモーダルのまま。接続 Drawer・収集グループ
>   Drawer・Sink グループ Drawer は型が固まってから別途判断する。
> - **レイアウト**: `SplitPane.svelte` は2ペイン固定の小さな部品のまま
>   改造しない（§9.5 / 2026-08-08 決定）。`right` スニペットの中身を
>   `.right-split`（横並び flex）で包み、その中に従来の `.right-pane`
>   （グリッド側、スタイル無改変）と `<aside class="edit-pane">` を置く。
>   ペインは `drawerMode === 'edit' || drawerMode === 'continuous'` の
>   ときだけ出し、それ以外はグリッドが従来どおりの幅を占める。幅は固定
>   （`drawerWidth` の既存値 = 編集 480px / 連続登録 640px）で、**リサイズ
>   可能スプリッタは今回入れない**（§9.5 の見送り判断のまま）。
>   **2026-09-16 追補（#378）**: リサイズの見送りはそのままだが、`SplitPane`
>   には**狭幅での左ペイン退避**（`narrow`/`leftOpen` prop）を足した — 上の
>   TAG-UX-G の 2026-09-16 追補を参照。
> - **非モーダル化で変わること**: オーバーレイを持たない／`role="dialog"`・
>   `aria-modal` を付けない（`<aside aria-label>` = `complementary`）／Esc で
>   閉じない／開いた瞬間にフォーカスを奪わない（`Drawer.svelte` の
>   `focusFirst` 相当は持ち込まない）。閉じるのはヘッダーの「閉じる」ボタン
>   （現行 Drawer の `×` と同じ役割・同じ `aria-label="閉じる"`）と、連続登録
>   の登録成功後だけ。
> - **変えないこと**: 未保存のまま別タグを選んだときは現行どおり
>   `selectTag` → `confirmDiscardIfNeeded()` の確認1枚で切り替える（「保存して
>   切り替え」を加えた3択にはしない）。`confirmDiscardIfNeeded` /
>   `isDrawerDirty` / `isDrawerBusy` のロジック、保存・検証・エラー表示・
>   式チェック（#342 段階 A）の各経路は無変更 — フォーム本体は snippet
>   （`editFormBody` / `continuousFormBody`）へ切り出して移動しただけ。
> - **狭幅**: ≤900px では従来どおりオーバーレイの Drawer へフォールバック
>   する。ブレークポイントは新設せず、サイドバーのオフキャンバス化（T19 S3-a
>   / UX-43、§9.10）と同じ `mobileNavStore.isNarrow`
>   （`NARROW_BREAKPOINT_QUERY = '(max-width: 900px)'`）を流用する。同じ
>   snippet をペイン側と Drawer 側の両方から呼ぶので、フォーム本体の
>   マークアップは1つだけ。
> - **E2E**: `edit`/`continuous` を掴んでいた既存スペックのロケータを
>   `role="dialog"` → `role="complementary"` に付け替えた（アクセシブル名は
>   Drawer 時代と同じ）。`banto-hub-tags-drawer-accidental-close.spec.ts` は
>   **消さず**、タグ編集 Drawer のケースをモーダルのまま残る**構造体登録
>   Drawer** へ付け替えて #376 の回帰ガードを維持した。非モーダルであること
>   自体（オーバーレイが無い／Esc で閉じない／狭幅フォールバック）は新規の
>   `e2e/tests-banto-hub/banto-hub-tags-edit-pane.spec.ts` で固定した。

> **2026-09-15 追補その3（#342 段階C、v0.2.0-alpha.18、
> `feat/342-stage-c-click-insert`）: 新規作成フォームも非モーダルの右ペインへ
> 移した（オーナー決定）。**
>
> - **理由**: 演算タグの式を書く場面が一番多いのは新規作成で、#342 段階Cの
>   「一覧から挿入」（グリッドの行クリックで完全名を式欄へ入れる、
>   [tag-server-design.md](tag-server-design.md) §4.2）は**フォームが
>   非モーダルでなければ成立しない**。追補その2で `edit`/`continuous` だけを
>   ペイン化した時点では `create` を中央モーダル（T19 S1-b / UX-31
>   「作成は前後関係を必要としない一方向の作業なので中央モーダルで集中
>   させる」）のまま残していたが、段階Cで前提が変わった。
> - **範囲**: 広幅では `create` も `edit`/`continuous` と同じ
>   `<aside class="edit-pane">` に出す（幅は現行どおり `drawerWidth` =
>   480px）。フォーム本体は `createFormBody` snippet へ切り出しただけで、
>   「登録して次へ」/「登録して閉じる」の挙動・複製元差分パネル・preflight
>   表示は無変更。`struct`/`csv` は引き続きモーダル。
> - **狭幅**: ≤900px では `create` だけ従来どおり**中央モーダル**
>   （`Modal.svelte`、`createInModal`）へフォールバックする
>   （`edit`/`continuous` の `<Drawer>` とは分ける） - その幅では UX-31 の
>   判断が引き続き有効なため。#376 の `dirty`/`onBlockedClose` の誤爆ガードも
>   そのまま効く。**UX-31 の台帳側（[banto-hub-t19-design.md](banto-hub-t19-design.md)
>   §2「オーナー決定」の表と「既存決定の上書き」）も、この「狭幅は中央
>   モーダル / 広幅は右ペイン」に合わせて上書き済み**（2026-09-16）。
> - **E2E**: create フォームを `role="dialog"` で掴んでいた既存スペック
>   （`banto-hub-tags-form` / `-onboarding-cta` / `-p0-2-preflight` /
>   `-expression-check` / `-duplicate` / `-db-source-group-and-tag`）を
>   追補その2と同じ作法で `role="complementary"` へ付け替えた。
>   「一覧から挿入」そのものは新規の
>   `e2e/tests-banto-hub/banto-hub-tags-expression-insert.spec.ts` で固定した。

> **2026-09-16 追補その4（#342 段階B、v0.2.0-alpha.19、
> `feat/342-stage-b-completion`）: 式欄のセグメント補完を追加した。**
>
> - **入ったもの**: 演算タグの式欄で、キャレット直前の字面から**接続名 →
>   収集グループ名 → タグ名**の候補をポップアップで出す。接続・グループを
>   確定すると**名前 + `.`** が入ってそのまま次の階層が開き、タグを確定すると
>   参照が完成して閉じる。確定は `Enter` / `Tab` / クリック、移動は `↑` `↓`。
>   組み込み関数（`if`/`min`/`max`/`abs`/`round`/`clamp`/`bit`）も第1セグメントの
>   候補に混ざり、確定すると `name(` が入る。**これで #342 は段階 A（式チェック
>   API）・B（セグメント補完）・C（一覧から挿入）の3段階すべてが揃った**。
> - **開く/閉じる**: 開くのはドットの入力・2文字以上の入力・`Ctrl+Space`・
>   `Ctrl+.`（`Ctrl+Space` は IME や Linux の入力切り替えに取られる環境があるため
>   併用）。IME 変換中は開かない。閉じるのは `Esc` / キャレット移動 / 外側
>   クリック・ページスクロール・リサイズ / フォーカス喪失 / トークンを終わらせる
>   文字の入力で、いずれも**次の実打鍵まで自動では開き直さない**。
> - **追補その3 との関係**: 「一覧から挿入」が**広幅の右ペイン限定**（グリッドの
>   行をクリックする操作なのでオーバーレイの下では成立しない）なのに対し、
>   **補完はキーボードだけで完結するので狭幅の中央モーダル / Drawer でも効く**。
>   `Esc` はポップアップが開いている間はポップアップだけを閉じ、追補その3の
>   「一覧から挿入」トグルは ON のまま残す。
> - **wire 追加**: `GET /api/tags/expression/functions`（`require_editor`）。
>   組み込み関数の表は `banto-expr` の1箇所（型検査が読むのと同じ表）を正とし、
>   それを API で UI へ配る。候補の出所・除外・関数表の配り方の詳細は
>   [tag-server-design.md](tag-server-design.md) §4.2。
> - **E2E**: `e2e/tests-banto-hub/banto-hub-tags-expression-completion.spec.ts`
>   （段階A の `-expression-check` と段階C の `-expression-insert` のあいだに
>   並ぶ命名）。フィクスチャの掃除は2つの spec で共有する
>   `e2e/tests-banto-hub/banto-hub-fixture-cleanup.ts` へ切り出した。

受け入れ条件:

- 未変更なら即時閉じ、変更済みなら破棄確認を出す。
- ボタン連打や保存／削除競合でも mutation は1回だけ実行される。
- 他セッション更新を黙って上書きしない。
- 通信失敗を「タグ0件」と表示しない。

#### TAG-UX-D: 複製、表形式編集、一括操作（P1〜P2）

- 最初に「このタグを複製」を追加し、型、単位、スケーリング、しきい値を引き継ぎ、
  名前とアドレスを変える日常作業を短縮する。
- 次に複数選択と一括有効化／無効化、グループ移動を追加する。一括削除は今回の
  決定範囲へ含めず、参照影響と復旧方法を別途決めるまでバックログとする。
- BantoGrid の既存セル編集・TSV 貼り付けは、全構成 preflight、差分確認、
  all-or-nothing API、停止中ロックを整備してから接続する。
- 連続登録を「デバイス番号連番」と「ワード内 bit 連番」に分け、SLMP の
  X/Y/B/W/SB/SW/DX/DY を含む基数・繰り上げをプロトコルパーサと共有する。

受け入れ条件:

- 複製は既存タグを上書きせず、保存前に差分と外部名を確認できる。
- `X1E → X1F → X20`、`D100.14 → D100.15 → D101.0` を正しく生成する。
- 一括操作前に対象件数と変更差分を表示し、一部だけ更新しない。

#### TAG-UX-E: 検索、一覧、読み取り専用詳細（P1）

- 名前・アドレスに加え、外部名、接続、グループ、型、有効、書き込み可、SIM を
  検索・絞り込み対象にする。
- ページ上部検索と Grid 列フィルターを同じ状態へ統合し、件数表示を一致させる。
- 列順、列幅、ソート、フィルター、Tree 幅／開閉をユーザー単位で保持する。
- viewer でも行から読み取り専用詳細を開けるようにする。
- 編集 Drawer 上部には外部名、接続、グループ、アドレス、実機／SIM を固定表示する。

#### TAG-UX-F: CSV と構成移送（P1〜P2）

- ネイティブ file input の英語表示に依存しない「CSV ファイルを選択」操作と、
  「テンプレートをダウンロード」を用意する。
- `新規追加` と `既存更新` を別モードにし、更新は追加／変更／変更なし／エラーの
  差分プレビュー後にだけ適用する。暗黙削除はしない。
- タグ CSV と、PLC 接続・グループ・タグ・関連設定を依存順に復元する profile
  export / import を別機能として明確に分ける。
- 移送物は実行中の「プロファイル」と区別して「構成パッケージ」と呼び、T17 が
  所有する。PLC 接続、収集グループ、タグ、MQTT / gRPC 等の非秘密設定を含め、
  ユーザー、パスワードハッシュ、API キー、セッション、監査ログ、履歴データ、
  MQTT 等の資格情報は既定で除外し、移行先で再入力する。
- import 前に製品／schema version、対象プロファイル、追加／変更／競合、
  資格情報の再入力項目を確認する。
- CSV のサイズ・行数上限、文字コード、チャンク／Worker 方針を定義し、
  プレビューを仮想化する。
- CSV 出力範囲を「全件」「現在の絞り込み」「選択行」から明示選択する。

受け入れ条件:

- Excel 上の実行番号とエラー行が一致し、エラー CSV を再ダウンロードできる。
- 空の別環境へ profile 1つで依存順に復元できる。
- 上限超過ファイルを解析開始前に理由付きで拒否する。

#### TAG-UX-G: アクセシビリティと狭幅表示（P1）

- Drawer は背景を inert にし、フォーカストラップ、先頭論理入力への初期フォーカス、
  閉じた後の起動元復帰、`prefers-reduced-motion` を実装する。
- 必須項目、ヒント、エラーを `required` / `aria-invalid` / `aria-describedby` で
  関連付け、エラー要約から該当入力へ移動できるようにする。
- Tree は正しい ARIA tree + 矢印/Home/End/Shift+F10 を実装するか、単純な
  nav + 入れ子リストへ変更する。
- Grid は純キーボードで選択開始・行編集・Grid 外への Tab 移動ができ、
  現在セルを支援技術へ通知する。暫定的に各行へ見える「詳細／編集」を置く。
- 検索と CSV ファイルに表示ラベル、件数に live region、読込領域に
  `aria-busy` を付ける。
- 通常文字4.5:1、UI 境界3:1を全テーマで満たし、0.7rem のヒント／SIM 表示を
  12〜14px 相当以上へ見直す。
- 1024px 以下では Sidebar と Tree を折りたたみ／オーバーレイ化し、Drawer は
  全幅とする。

> **2026-09-16 追補（#378、v0.2.0-alpha.20 — オーナー決定「狭幅ではツリー
> ペインをサイドバーと同じ型で退避する」）**: 上の最後の項目のうち **Tree の
> オーバーレイ化を実装した**（Sidebar の退避は T19 S3-a で実装済み）。
>
> - **境界はサイドバーと同じ `(max-width: 900px)`**（`mobileNav.svelte.ts` の
>   `NARROW_BREAKPOINT_QUERY`）。新しいブレークポイントは作らない。1024px は
>   上の計画時の目安で、実装はサイドバーと同じ境界に揃える。
> - **動き**: 狭幅ではツリーが画面外（`translateX(-100%)`）へ退避してグリッドが
>   全幅になり、右ペインのツールバーに出る「📁 ツリー」ボタンで開くと
>   グリッドの上に重なって出る。ノードを選ぶと自動で閉じる（`Sidebar.svelte`
>   のリンククリックと同じ「閉じる契機」）。Esc・バックドロップのクリックでも
>   閉じ、閉じたらフォーカスは開いたボタンへ戻る。閉じていても何で絞られて
>   いるかが分かるよう、ボタンの隣に現在の選択（接続名 / グループ名 /
>   「すべて」）を出す。
> - **実装箇所**: 退避は `SplitPane.svelte` に入れてタグ登録・タグモニタの
>   2画面で共有する。同部品は**アプリ非依存の規約を維持**し、狭幅かどうかは
>   `narrow` prop で受け取る（`mobileNavStore` を import しない）。追加 props は
>   `narrow` / `leftOpen`（`$bindable`）/ `leftLabel` / `leftId` /
>   `focusFallback`（ペインが退避して不活性になるとき、中にフォーカスが
>   あれば呼び出し側が返す要素へ逃がす）。
> - **z-index**: 退避パネル 610・バックドロップ 600 — `Drawer`/`Modal`(900)・
>   `CommandPalette`/`ToastHost`/`TreeContextMenu`(1000)・オフキャンバス
>   サイドバー(710/700) より**下**（`Sidebar.svelte` と同じ理由）。Esc も
>   この順で、手前のモーダルが開いていればそちらが先に閉じる。
> - **採らなかった案**: タブ切替（issue #378 案2）、狭幅で `leftWidth` を
>   縮めるだけ（案3）、リサイズ可能スプリッタ（§9.5 の 2026-08-08 見送りを
>   維持）。広幅の DOM・CSS は不変。
> - 受け入れは E2E `e2e/tests-banto-hub/banto-hub-viewport-tree-offcanvas.spec.ts`
>   （400x800 で行がクリックできること・開閉作法）で固定した。

受け入れ条件:

- キーボードだけで検索→行詳細→編集→保存→元行復帰を完遂できる。
- 1280×720、1024×768、800×600、125% / 150% 表示で主要操作が隠れない。
- axe 等の自動検査とスクリーンリーダーの手動シナリオを通す。

#### TAG-UX-H: 大量タグ性能と確認導線（P2）

- 接続・グループ・タグ件数を Map で1回集計し、Tree 構築を
  `O(T + G + C)` とする。
- 閾値を定めて一覧をサーバー paging / search / sort へ移行し、Tree と一括
  プレビューも仮想化する。
- T13-2 を完了し、モニタを同じ Tree と検索へ統合する。新規／変更タグを
  「確認対象」として値・品質・時刻へ1クリックで移動できるようにする。
- 選択グループだけを WS 購読できるようにし、全タグ更新ごとの全行走査を避ける。
- WS のバックプレッシャによる `1013` 切断を状態表示し、自動再接続、再購読、
  初期スナップショット受信まで旧値を現在値扱いしない。

受け入れ条件:

- 10,000タグ・500グループで初期操作可能まで2秒以内、検索 p95 100ms 以内を
  対象 PC の性能基準とする。
- 1,000件 dry-run / 適用を5秒以内とし、Collector 再構成は1回だけ行う。
- 10,000タグ時も、選択外グループの値更新でモニタ全体を再描画しない。
- 強制 `1013` 後に「切断中」を表示し、再接続後の初期スナップショットで
  Good / Bad / Stale と値を再同期する。

### 9.5 タグ UI/UX の決定事項

| ID       | 優先度 | 論点                                   | 決定内容                                                                                                                                                                                                                                                                                                                                                                                         | 決定                   |
| -------- | ------ | -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------- |
| TAG-UX-1 | P1     | 単票フォームの情報量                   | 基本設定を常時表示し、高度設定を折りたたむ                                                                                                                                                                                                                                                                                                                                                       | **決定（2026-08-09）** |
| TAG-UX-2 | P1     | 作成後の流れ                           | 「登録して次へ」「登録して閉じる」を分け、親と共通値を保持                                                                                                                                                                                                                                                                                                                                       | **決定（2026-08-09）** |
| TAG-UX-3 | P1     | 日常的な大量編集                       | まず複製と一括有効／移動、次に差分確認付き Grid 編集                                                                                                                                                                                                                                                                                                                                             | **決定（2026-08-09）** |
| TAG-UX-4 | P1     | CSV 更新                               | 新規登録と更新を分離し、更新は差分プレビュー必須                                                                                                                                                                                                                                                                                                                                                 | **決定（2026-08-09）** |
| TAG-UX-5 | P1     | 構成の完全移送                         | タグ CSV とは別に profile export / import を設ける                                                                                                                                                                                                                                                                                                                                               | **決定（2026-08-09）** |
| TAG-UX-6 | P1     | アドレス入力                           | 自由入力を残し、プロトコル別候補・例・即時検証を補助する                                                                                                                                                                                                                                                                                                                                         | **決定（2026-08-09）** |
| TAG-UX-7 | P1     | 接続・収集グループの作成／再設定の動線 | 一覧ページの縦積みフォームをやめ、ダイアログ（Drawer）へ寄せる。新規はウィザード形式のステップ、再設定は同じ Drawer の単一フォーム。ツリーの右クリックからも同じ Drawer を開く                                                                                                                                                                                                                   | **決定（2026-08-27）** |
| TAG-UX-8 | P2     | 新規作成時の既定名                     | 名前欄を空で出さず `connection1` / `group1` のように連番をプリフィルする（既存名と衝突しない最小の連番）。そのまま保存でき、変更も自由                                                                                                                                                                                                                                                           | **決定（2026-08-27）** |
| TAG-UX-9 | P2     | ツリーの見た目                         | [kt_iot_hub](https://github.com/tyaro/kt_iot_hub) の `TagTree` を参考に、ノード種別アイコン・階層別の行背景・グループ行への設定周期のインライン表示・子が空のときの淡色行・枠線付きコンテナを採用する。**階層は接続→収集グループの2階層を維持**（タグの一覧と編集は右ペインの BantoGrid が担当するため、参考実装の3階層目は採らない）。実測周期と乖離バッジは管理系 API に実測値が無いため対象外 | **決定（2026-08-27）** |

既存 [ux-plan.md](../archive/ux-plan.md) の T13-2（モニタへのツリー適用）と T13-3
（ツリーからの右クリック作成）は、本計画のナビゲーション／初回導線と矛盾しない
よう同時に再確認する。

### 9.6 情報設計と画面遷移

初回導入は固定ウィザードへ閉じ込めず、既存画面を次工程へつなぐ。完了状態は
画面ローカル値でなくサーバー上の構成・検証結果から判定する。

```mermaid
flowchart LR
    A["初回起動<br/>収集停止"] --> B["PLC 接続<br/>登録・形式検証"]
    B --> C["収集グループ<br/>登録"]
    C --> D["タグ<br/>登録・preflight"]
    D --> E["収集開始<br/>実機へ接続"]
    E --> F["モニタ<br/>値・品質確認"]
    F --> G["サービス設定<br/>任意"]
    G --> H["サービス開始<br/>任意"]
    D -.->|"任意: 実機前の事前確認"| Z["全 PLC<br/>シミュレーション"]
    Z -.-> D
    E -->|"修正"| D
```

**2026-08-31 オーナー指摘による見直し**: 以前の図は「タグ登録」の直後に
「全 PLC シミュレーション」を必須ステップとして挟み、その後に「実機で
確認」を置いていたが、実機が目の前にある立ち上げではシミュレーションを
挟む必然性が無く、実態と乖離していた。実際の立ち上げの動線は「PLC 接続 →
収集グループ → タグ登録 → **収集開始** → **モニタで値確認**」で、収集開始
とモニタでの値確認そのものが実機接続の成否確認を兼ねる（旧「実機で
確認」ステップは独立した工程としては廃止）。「全 PLC シミュレーション」
は必須動線からは外れるが、実機の手前で構成を確認する**任意**の手段
としては引き続き利用できる（点線の任意経路として残した）。初回
チェックリスト（§9.8）の完了条件も同じ変更を反映済み。**接続単位の
シミュレーション**（`PlcConnection.simulation`、T9-2、接続 Drawer の
チェックボックス）はこの見直しと無関係で一切変更していない —
「全 PLC シミュレーション」（`RunMode::AllSimulation`）だけを必須動線
から外した区別であり、両者を混同しないこと。

主要ナビゲーションと現行 route の移設先:

| 項目     | 含む画面                                                               | 現行 route の扱い                                                    |
| -------- | ---------------------------------------------------------------------- | -------------------------------------------------------------------- |
| 運転     | 状態、開始／停止、全 PLC SIM、preflight、初回チェックリスト            | `/status` を新しい `/operation` へ統合し、旧 URL は redirect         |
| 設定     | PLC 接続、収集グループ、タグ、profile export / import                  | `/plc-connections`、`/collection-groups`、`/tags`                    |
| モニタ   | 現在値、品質、時刻、実効 SIM、確認対象                                 | `/monitor`                                                           |
| 外部連携 | REST / WS、MQTT、gRPC、API キー（旧: SIM テスト出力。#362 で撤去済み） | `/api-keys` と `/settings` の MQTT / gRPC 部分を再配置               |
| 管理     | サービス、ユーザー、監査、ログ、診断、アプリ設定                       | `/users`、`/audit-log`、`/write-audit` と `/settings` の残りを再配置 |

**2026-09-15 追記（#359）**: 上表の「外部連携」「管理」行が指す `/settings` の
MQTT/gRPC 部分・残り部分の再配置先は、本計画（運転/設定/モニタ/外部連携/管理の
5区分への app 全体再編）としては依然未定のまま。ただし `/settings` 自体は
#359 で `/settings/{appearance,account,connectivity,data,security}` の
カテゴリ別ルートに先に分割済み（MQTT/gRPC は `connectivity` へ、上表の
「管理」に相当する残り（アカウント・データ保持・構成パッケージ・ローカル管理
ロックダウン）は `account`/`data`/`security` へ）。この5カテゴリは本計画の
5区分とは無関係の別軸（`/settings` の中の内部分割）であり、本計画が実行される
ときは `/settings/{category}` 単位でこの表の行へ再配置する形になる想定。

共通運転バーは5区分の外側へ置き、どの route でも同じ位置と Tab 順序にする。
現在区分とページ名を文字で示し、権限のない区分／項目は表示しない。直接 URL には
`403 Forbidden` を返す。狭幅では区分を1つのメニューボタンへ畳むが、運転状態と
停止操作は畳まない。

### 9.7 共通運転バーと運転画面

> **2026-12-17 オーナー決定・2026-12-18 実装（#1210）**: 既存のヘッダーの中に、状態（アイコンと
> 文字。押すと状態画面）と、ボタンを 2 組だけ置く。1 つは「運転／停止」（収集の開始・停止）、
> もう 1 つは「サービス運転／サービス停止」（運用モードと設定モードの切り替え）。**全 PLC
> シミュレーションの開始は置かず、状態画面だけに残す**（運転中の警告と「停止」は出す）。
>
> - 運転／停止は管理者だけ。サービスの組はデスクトップのシェルの管理者だけで、必ず確認を挟む。
>   確認文・API・操作中の状態は状態画面と共有し、二重に操作できない。
> - Hub の状態を取れないときは「状態を取得できません」と出し、運転／停止を消す。サービス停止は
>   残す（サービスの Hub が応答しないときに設定モードへ戻す道）。
>   直前に全 PLC シミュレーションの運転中と分かっていたときは、今は不明と断った上で
>   「最終確認: 全PLCシミュレーション」を警告の色で残す。
> - 700px 以下では状態をアイコンだけにし、サービスの組は畳む（状態画面で操作する）。
> - 下の図にある実機／SIM の接続数は出さない。ホスト（アプリ／サービス）は文字では出さず、
>   シェルではサービスの組のどちらが出ているかで分かる。遠隔のブラウザでは出ない。
> - Windows 実機でのサービスの切り替えと、WebView2 での見え方は未確認。
>
> 以下は 2026-08-09 の計画の図と文で、食い違う所は上の決定が正。

共通運転バーは全画面の同じ位置に置き、色だけでなくアイコンと文字を併記する。

```text
┌ Banto Hub ─ アプリ ─ ⏸ 収集停止 ─ 実機 3 / SIM 1 ───────────────┐
│                           [開始] [全 PLC シミュレーション] [詳細] │
└───────────────────────────────────────────────────────────────────┘
```

```text
┌ Banto Hub ─ サービス ─ ▶ 設定どおり運転 ─ 実機 3 / SIM 1 ──────┐
│                                                   [停止] [詳細]  │
└───────────────────────────────────────────────────────────────────┘
```

運転中は共通バーに「停止」だけを表示し、開始／再起動を並べない。全 PLC SIM 中は
黄色だけに頼らず `⚠ 全 PLC シミュレーション` と「実機履歴・通常外部出力 OFF」を
常時表示する。

運転画面:

```text
┌ 現在状態 ─────────────────┐  ┌ 操作 ───────────────────────────┐
│ アプリ / 収集停止          │  │ [開始]                         │
│ 実機 3 / 接続別 SIM 1      │  │ [全 PLC シミュレーション]     │
│ 検証済 revision: 42        │  │                                │
│ 運転 revision: 40          │  │                                │
└────────────────────────────┘  └────────────────────────────────┘
┌ 構成 preflight / 警告 / 最終エラー ─────────────────────────────┐
│ ✓ 実行可能  または  ✕ タグ「温度1」: Modbus アドレスが不正      │
│                                               [問題箇所を開く]  │
└─────────────────────────────────────────────────────────────────┘
┌ 初回設定チェックリスト ───────────────────────────────────────────────┐
│ ✓ PLC 接続  ✓ 収集グループ  ● タグ登録  ○ 収集開始  ○ モニタで値確認 │
└─────────────────────────────────────────────────────────────────────┘
```

停止中の上図では「停止」を表示しない。運転中は逆に「開始」「全 PLC
シミュレーション」を表示せず、「停止」だけを主操作にする。

サービスカードは現在状態と次回 Windows 起動設定を視覚的に分離する。

```text
┌ Windows サービス ───────────────────────────────────────────────┐
│ 現在の状態: 停止                                                │
│ [サービスへ切り替えて開始]                                     │
│                                                                │
│ 次回 Windows 起動                                              │
│ □ Banto Hub サービスを自動起動する                             │
│ ※この設定を変更しても、現在のサービスは開始・停止しません。    │
└────────────────────────────────────────────────────────────────┘
```

- 現在の開始／停止／再起動は自動起動設定を変更せず、自動起動 ON / OFF も現在状態を
  変更しない。
- 自動起動の変更は Windows 管理者の UAC 前に理由と変更後の起動種別を表示する。
- 「サービスへ切り替えて開始」は Hub Admin、Windows 操作権限、preflight 成功、
  profile lock 解放をすべて満たす場合だけ有効にする。
- 運転中に「設定」を開いた場合は読み取り専用とし、ページ上部へ
  `収集中のため変更できません [停止して編集]` を表示する（**初版方針。UX-5
  改定（2026-08-11）により、実装は読み取り専用ロックではなく編集を pending
  change queue へ保存し「未適用の変更あり」+「適用」/「キャンセル」を表示する
  方式**、§9.3 TAG-P0-3 参照。さらに #341（2026-09-14）で、その queue 化は
  ロックダウン済みのときだけになった - ローカル管理中は運転中でもその場で保存・
  即時反映される）。

遷移中と異常停止は、操作不能の理由と回復操作を状態カード内へ残す。

```text
┌ 開始中 ─────────────────────────────────────────────────────────┐
│ 2/4 PLC セッションを準備中…   操作は完了まで利用できません     │
└────────────────────────────────────────────────────────────────┘
┌ 異常停止 ───────────────────────────────────────────────────────┐
│ profile が別の Banto Hub で使用されています                    │
│ [再検査] [ログ／診断] [問題箇所を開く]                         │
└────────────────────────────────────────────────────────────────┘
```

状態表示:

| 内部状態                 | 表示                    | アイコン | 操作                                |
| ------------------------ | ----------------------- | -------- | ----------------------------------- |
| `stopped`                | 収集停止                | ⏸        | 開始、全 PLC SIM                    |
| `starting`               | 開始中                  | ◌        | 操作無効、進捗と取消不能理由        |
| `running/configured`     | 設定どおり運転          | ▶        | 停止。実機／接続別 SIM 内訳を併記   |
| `running/all_simulation` | 全 PLC シミュレーション | ⚠        | 停止。履歴／外部出力 OFF を常時表示 |
| `stopping`               | 停止処理中              | ◌        | 操作無効、flush／切断段階を表示     |
| `faulted`                | 異常停止                | ✕        | 診断、ログ、再試行。自動開始しない  |

確認・エラー文言の基準:

- 「開始」は preflight 成功時だけ有効にし、実機／SIM 接続内訳をボタン直前に示す。
- 「全 PLC シミュレーション」は「実 PLC へ接続しない」「実機履歴と通常外部出力へ
  記録しない」を確認する。毎回の破壊的確認は不要だが、常時バナーを消せないようにする。
- 「停止」は「収集を停止します。履歴を flush し、PLC 接続と通常の外部出力を
  停止します」と表示する。
- 「サービスを停止」は「収集と Web 管理画面が停止します。再開は Banto Hub
  アプリから行えます」と表示する。
- 遷移失敗はトーストだけで終わらせず、状態カードへ原因、時刻、再試行、ログ導線を
  残す。

開始確認は技術用語だけにせず、接続先と出力影響を同じ順序で示す。

```text
┌ 設定どおり収集を開始しますか ─────────────────────────────────┐
│ 実 PLC: 3接続 / 接続別 SIM: 1接続                             │
│ 履歴: 実機由来値を記録 / 通常外部出力: 設定どおり             │
│ PLC 書き込み: OFF                                              │
│                                      [キャンセル] [開始]       │
└────────────────────────────────────────────────────────────────┘
┌ 全 PLC シミュレーションを開始しますか ────────────────────────┐
│ 実 PLC には接続しません。実機履歴と通常外部出力へ記録しません。│
│ 対応: 248タグ / 未対応: 2タグ [未対応タグを見る]               │
│                         [キャンセル] [SIM を開始]              │
└────────────────────────────────────────────────────────────────┘
```

### 9.8 初回チェックリストとタグ登録 Drawer

チェックリストは折りたたみ可能だが、未完了の間は「運転」画面上部に進捗を残す。
各行に `未着手 / 作業中 / 完了 / 要修正` と次の操作を表示し、完了行からも設定へ
戻れる。ページを訪れただけでは完了にせず、サーバー上の結果で判定する。

| 行             | 完了条件                                                                                  |
| -------------- | ----------------------------------------------------------------------------------------- |
| PLC 接続       | 有効な接続設定が保存され、プロトコル／アドレス形式検証に成功                              |
| 収集グループ   | 有効なグループが保存され、対象 PLC と周期が確定                                           |
| タグ登録       | 1件以上のタグ（`tagKind === "plc"`）が共通 preflight を通過                               |
| 収集開始       | `collectionMode === "configured"` かつ収集停止中でない（実 PLC へ接続を試みたことの証跡） |
| モニタで値確認 | モニタの現在値に `q === "good"` が1件以上ある（実機／SIM いずれの値でも達成できる）       |

**2026-08-31 見直し（オーナー指摘、実機での使用感から判明）**: 以前は
「SIM 確認」→「実機確認」の2行だったが、「実機確認」相当の判定
（`connections` の `status: "connected"`）は実際には収集グループ・
タグ登録・**収集開始**の後でないと達成不可能で、当時は収集開始の UI
導線自体が無かった（`POST /api/collection/start` は API 専用）ため事実上
どの画面からも完了できなかった。また「SIM 確認」という名前は「全 PLC
シミュレーションが必須」であるかのような誤解を招いていたが、判定条件
自体はシミュレーションかどうかを問わなかった。この2行を「収集開始」
「モニタで値確認」に置き換え、実機由来の値でも素直に完了することを
明確にした（実装は `apps/banto-hub/src/lib/banto/tagOnboarding.ts`）。
旧版にあった「サービス設定」行は本チェックリストの実装スコープには
含まれない（サービスへの切替導線は T16 切替ウィザード、§9.9・
[banto-hub-t16-design.md](banto-hub-t16-design.md) として別に存在する）。

タグ単票 Drawer:

```text
┌ 新しいタグ ─────────────────────────────────────────────────────┐
│ 基本設定                                                        │
│ タグ種別 [PLC ▼]  接続 / グループ [評価用PLC / 高速収集 ▼]     │
│ 名前       [温度1________________]                              │
│ アドレス   [40001_______________] [形式を確認 ✓]                │
│ データ型   [f32 ▼]                                              │
│                                                                │
│ 最終外部名: 評価用PLC.高速収集.温度1                            │
│ 実効接続: 実機 / 書き込み: 許可しない                           │
│                                                                │
│ ▸ 表示・スケーリング  ▸ しきい値  ▸ 書き込み安全設定           │
│ □ 外部クライアントから PLC への書き込みを許可する              │
│                                                                │
│                         [キャンセル] [登録して次へ] [登録して閉じる] │
└─────────────────────────────────────────────────────────────────┘
```

- 選択中の接続／グループを初期設定する。グループがなければ作成画面へのボタンを出す。
- 高度設定にエラーがあれば自動展開し、先頭エラーへフォーカスする。
- 「登録して次へ」は安全な共通値だけを保持し、名前、アドレス、式、`writable` を
  初期化する。
- プロトコル別の例と即時検証は補助であり、自由入力とサーバー共通 preflight を
  維持する。
- 運転中でも Drawer で編集は可能とする。**保存先は運転状態ではなくロック
  ダウン状態で決まる**（2026-09-09 オーナー決定・#341、2026-09-14 実装）:
  ローカル管理中（未ロックダウン）は運転中でもその場で保存され、収集を止めずに
  実行構成へ即時反映される。ロックダウン済みのときだけ pending queue へ
  保存し、画面に `未適用の変更` バッジ、`適用`、`キャンセル` を表示する
  （適用時も収集は止めない）。
  （**旧方針（2026-08-11〜2026-09-08）**: 運転中の保存先は常に pending queue
  で、実行構成へ即時反映する API は `409 Conflict` で拒否する、としていた。
  #341 でローカル管理中の 409/queue を撤回したため履歴として残す。）
- 未保存の変更がある状態で Drawer を閉じる、親を変える、別タグへ移る場合は、
  「変更を破棄」「編集を続ける」を確認する。
- 保存／削除／dry-run 中は Drawer と対象行を `aria-busy` にし、二重送信と競合操作を
  無効化する。成功後は作成行または元行へフォーカスを戻す。

### 9.9 タスクトレイと停止時 fallback

| 状態                     | トレイ操作                                        |
| ------------------------ | ------------------------------------------------- |
| アプリ・収集停止         | 状態、画面を開く、アプリを終了                    |
| アプリ・収集中           | 状態、画面を開く、収集を停止、アプリを終了        |
| サービス・運転中         | 状態、画面を開く、サービスを停止、管理画面を終了  |
| サービス・停止／到達不能 | 状態、fallback を開く、ログ／診断、管理画面を終了 |

トレイから開始／再起動は行わない。`×` はトレイ格納であり、アプリを終了する操作とは
分ける。初回通知後もトレイアイコンのツールチップへホストと収集状態を表示する。
「収集を停止」と「サービスを停止」を同じラベルにせず、サービス停止時には Web
管理画面も閉じることを確認する。サービス操作権限を確認できない場合は停止項目を
無効にし、運転画面でのログイン／権限確認へ案内する。

Hub 停止時の native fallback:

```text
┌ Banto Hub に接続できません ─────────────────────────────────────┐
│ サービス: 停止   アプリ: 停止   最終エラー: なし                │
│ [アプリで開く] [サービスを開始] [ログ／診断] [再試行] [終了]   │
└─────────────────────────────────────────────────────────────────┘
```

SCM が `RUNNING` なのに期待する Hub health が応答しない場合は、同じ画面を
`サービス: 実行中 / 管理画面: 応答なし` とし、Windows 操作権限確認後の
「サービスを停止」とログ／再試行だけを表示する。直接「再起動」は置かず、停止完了と
lock 解放を確認した後に開始画面へ遷移する。

fallback は fixed-function のローカル IPC だけを使い、任意コマンド、任意パス、LAN
アクセスを受け付けない。開始後は期待する profile / version の health を確認してから
通常 WebView へ切り替える。SCM が `STOPPED`、profile mutex が解放済み、旧 health が
消失したことを確認するまでアプリ Hub を開始しない。

`STOP_PENDING`、port 競合、別 version / profile の health 応答、mutex 所有者不明の
いずれかでは開始ボタンを隠し、次の安全側画面だけを表示する。別 port の Hub を
自動起動しない。

```text
┌ Banto Hub を開始できません ────────────────────────────────────┐
│ 別の Banto Hub が使用中、または状態を確認できません            │
│ profile: 工場A   port: 8722   mutex: 所有者不明                 │
│                         [ログ／診断] [再検査] [管理画面を終了] │
└────────────────────────────────────────────────────────────────┘
```

Windows 操作権限がない場合は開始／停止を表示せず、必要な
`BantoHub Operators` グループ名、管理者への依頼内容、診断情報のコピーだけを示す。
fallback を開いた時の初期フォーカスは見出し、失敗後はエラー要約、再検査後は
更新された状態へ移す。

### 9.10 キーボード、狭幅、ユーザビリティ受入

- キーボードだけで初回チェックリスト→PLC→グループ→タグ→SIM開始→モニタ→停止を
  完遂でき、Drawer を閉じると起動元へフォーカスが戻る。
- 状態変化とエラーは `aria-live`、処理中は `aria-busy`、無効操作には理由を付ける。
- 1024px 以下では Sidebar / Tree を折りたたみ、800px では Drawer と fallback を
  全幅にする。125% / 150% 表示でも主操作を横スクロールの外へ置かない。
- 主要操作は44px相当、通常文字4.5:1、境界3:1を全テーマで満たす。
- PLC 技術者が説明書、PowerShell、Windows サービス画面を使わず、空環境から30分
  以内に最初の SIM 値確認、停止、再開まで完遂できることを手動受入条件とする。
- 自動起動 ON / OFF × 現在のサービス Running / Stopped の4組合せで表示と操作を
  試験し、一方の変更がもう一方を変えないことを確認する。
- `×` でトレイへ格納してから、マウスとキーボードの双方で同じ状態の画面へ復帰できる。
- 一般ユーザー、`BantoHub Operators`、Windows 管理者、遠隔ブラウザの権限マトリクスを
  自動／手動試験し、許可されない操作を native IPC の直接呼出しでも実行できない。

## 10. マイルストーンと受け入れ条件

採番は T14 から開始し、T18 は §9 の決定に合わせて5サブスライスへ分ける。

### T14: ランタイム状態管理と制御面分離

- 共通ランタイムをライブラリ化する。
- 収集状態 enum と直列化 controller を追加する。
- 停止中 CRUD が PLC 接続を開始しないようにする。
- 単票、連続、CSV、運転開始で共有する全構成 preflight を追加する。
- 運転中の構成編集は pending queue として受け付け、反映は明示的な適用操作に限定する。
  （**2026-09-09 オーナー決定・#341 で改定**: ロックダウン済みのときだけ。ローカル管理中は
  運転中でもその場で受け付け、収集を止めずに即時反映する。）
- status と admin control API を追加する。
- 旧: 「状態遷移と test_output の OFF を連動させる」としていた（書き込み受付は
  遷移で変えない）。test_output 機構自体は #362（v0.2.0-alpha.12）で撤去済み
  - 経緯として保存。
    （旧: 状態遷移と書き込み受付 OFF を連動させる、としていた。2026-09-09 オーナー決定
    #340 で撤回）

受け入れ条件:

- タグ登録済みでもデスクトップ起動直後に PLC へ TCP 接続しない。
- 停止中に接続、収集グループ、タグを編集・検証できる。
- 不正アドレス、占有範囲、演算参照、循環を保存／運転開始前に同じ規則で検出する。
- **ロックダウン済みで**運転中の構成変更は pending queue へ保存され、適用実行までは
  実行構成を変えない。明示 `適用` でのみ反映を行い、`キャンセル` で破棄できる。
  適用に収集の停止は要らない（#341、2026-09-14）。
- **ローカル管理中（未ロックダウン）**は運転中の構成変更をその場で受け付け、preflight 合格後に
  収集を止めずに実行構成へ反映する（#341）。
  （**旧受入条件（2026-08-11〜2026-09-08）**: 「運転中の構成変更は pending queue へ保存
  され、適用実行までは実行構成を変えない」をロックダウン状態によらず要求していた。
  履歴として残す。）
- 保存成功した構成は検証済みであり、`configured_revision` と
  `running_revision` の差を識別できる。
- 開始・停止を繰り返して tstore が flush され、PLC セッションが残らない。
- 多重開始や開始・停止競合で Collector が二重起動しない。
- SCM がサービスプロセスを起動した後の `configured` 収集開始を維持する。Windows
  起動時にプロセス自体を起動するのは自動起動 ON の場合だけとする。

### T15: 全 PLC シミュレーション

- 非永続の全体 SIM オーバーライドを追加する。
- Modbus と broker 経由 SLMP の双方へ同じ実効モードを適用する。
- status / catalog / value batch に `run_id`、保存設定、実効 SIM、値 source を公開する。
- SIM の履歴、MQTT、gRPC、WS の方針を実装する。
- 登録済みアドレス／型の対応範囲を検証する。

受け入れ条件:

- 全体 SIM 開始時に実 PLC へ接続しない。
- 対応する全 PLC タグへ変化値が入り、演算タグがそれを入力に評価される。
- 停止後の configured 開始で保存済み接続先へ戻る。
- 全体切替で DB の接続別 `simulation` を書き換えない。
- サービス再起動で全体 SIM を再開しない。
- 未対応タグを開始前に人間可読な形で表示する。
- 全体 SIM 中の実機用 tstore、通常 MQTT topic、通常 gRPC 値 stream へ SIM 値を
  出力しない。
- 接続別 SIM と SIM に推移的に依存する演算タグも、実機用 tstore と通常外部出力へ
  混入しない。混在運転では実機由来値だけを通常出力する。
- Hub セッションの管理 UI REST / WS では SIM 値を識別表示できるが、API キーの
  通常 REST / WS では既定で除外される。
- テスト出力は専用 namespace、`simulation=true`、`run_id` 付きで、MQTT は
  `retain=false` とする。停止／終了／切替／サービス再起動後に必ず無効へ戻る。
- SIM 切替で既存 MQTT / gRPC stream を能動終了し、SIM／SIM 依存値への書き込みを
  fail-closed で拒否する。

**2026-09-15 オーナー決定（#335 追補）でこの受け入れ条件のうち出力ゲート関連
（「API キーの通常 REST / WS では既定で除外」「テスト出力は専用 namespace...」
「SIM 切替で既存 MQTT / gRPC stream を能動終了」）を撤回** - 詳細と現行の契約は
上記 §6.3「履歴と外部出力」を正とする（tstore 非永続化は撤回対象外、変更なし）。
以下は撤回前の実装メモとして履歴に残す。

**2026-09-15 オーナー決定（#363）で「SIM／SIM 依存値への書き込みを fail-closed で
拒否する」も撤回** - シミュレーションデバイスのタグへの外部書き込みは拒否せず
PC 上のシミュレータへ反映し、書いた番地は held としてランプ波の更新対象から
外れるので読み戻せる。実機向けの護り（per-tag `writable`・`write` スコープ・
レート制限・値検査・log-before-write・`write_enabled`・収集停止中の fail-closed）
はすべてそのまま。詳細は §6.3 と
`apps/banto-hub/core/src/write_path.rs` のモジュール doc comment
「撤去: 旧ゲート4」節を正とする。

実装メモ(T15-2、2026-08-09): 「未対応タグを開始前に人間可読な形で表示する」は
`crates/banto-collect/src/simulation.rs`の`classify_plc_tag`（Modbus/SLMP の
アドレス・データ型を現行シミュレータの値生成ウィンドウ`RAMP_ADDRESS_COUNT`と
照合）+ `CollectorManager::simulation_coverage_report`
（`apps/banto-hub/core/src/hub.rs`）+
`GET /api/collection/simulation-coverage`（`apps/banto-hub/core/src/rest.rs`、
admin 限定）として実装済み。プランどおり表示専用で、`start(AllSimulation)`自体は
未対応タグの有無に関わらずブロックしない。
**2026-10-24、R2b-5c で削除した**（シミュレーションが値の層に移り全タグが動くようになったため、`classify_plc_tag`・`simulation_coverage_report`・`GET /api/collection/simulation-coverage` はもう無い。[banto-hub-driver-sim-design.md](driver/banto-hub-driver-sim-design.md) §5）。

**T15-3 実装メモ（2026-08-09）**: テスト出力専用 namespace（上記「テスト出力は
専用 namespace...」の受け入れ条件部分）を実装した。**撤去済み（2026-09-15、
#362。経緯として保存）**: 2026-09-15 オーナー決定（#335 追補）で出力ゲート
自体が撤回されて以降 deprecated だったこの機構（`TestOutputControl`・REST の
`/api/test-output/*`・status の `test_output`・gRPC の `test_output`／
`simulation`／`run_id`）を、#362（v0.2.0-alpha.12）でコード・proto ごと
完全に撤去した。以下は撤去前の実装メモとして履歴に残す。

- 新規モジュール `crate::test_output::TestOutputControl`（`AtomicBool` +
  `AtomicU64` のみ、DB 非依存 - `write_control.rs` と同型だが
  `was_enabled_before_restart` に相当するものすら持たない、一切永続化しない
  設計）。`enable(run_id)`／`disable()`／`is_active_for(run_id)`／`status()`。
  `CollectionController` が `write_control` と同じ遷移点（`start_locked`／
  `stop_locked`／`set_mode_locked`）で `disable()` する - 停止／新規開始／
  モード切替のいずれでも必ず無効へ戻る。
- REST: `POST /api/test-output/enable`|`disable`（admin + CSRF + audit +
  `ResourceChanged`、`crate::rest::test_output_router`）。`enable` は収集が
  `Running` かつ `AllSimulation` でなければ 409
  `test_output_not_available`（現在の `CollectionStatusResponse` 付き）で
  拒否する。`GET /api/v1/status` に `test_output: { enabled, run_id }` を
  追加。
- MQTT（`crate::mqtt`）: `{prefix}/test/{run_id}/{connection}/{group}/{tag}`
  （`test_topic_for`）へ、`TestOutputControl` が現在の run_id に対して有効な
  間だけ `retain=false` で発行する（`PublishTarget` 列挙が通常/テスト出力の
  トピック・retain・payload 型をまとめて選ぶ）。ペイロードは
  `{v, q, t, simulation: true, run_id}`。通常トピックの `retain=true` は
  変更していない。
- gRPC（`crate::grpc`）: `StreamValuesRequest.test_output = true` で opt-in。
  `TestOutputControl` が現在の run_id に対して有効でなければ
  `FAILED_PRECONDITION test_output_disabled` で拒否する。有効なストリームの
  `ValueBatch` には `simulation = true` と一致する `run_id` を乗せる。
  テスト出力が無効化された・収集が停止した・run が切り替わったのいずれかで
  ストリームを能動終了する（`is_active_for` を250ms ごとに再検査する既存の
  評価ループへ相乗り）。既定（`test_output = false`）の挙動は PR #95
  （`AllSimulation` 中は `simulation_output_disabled`）を変更していない。
- proto（`proto/tagserver/v1/tagserver.proto`）:
  `StreamValuesRequest.test_output`（`bool`）、`ValueBatch.simulation`
  （`bool`）／`ValueBatch.run_id`（`optional uint64`）を追加（既存フィールドは
  変更なし - 後方互換）。
- テスト: `test_output.rs` の単体テスト（enable/disable/run_id 不一致）、
  `mqtt.rs`/`grpc.rs` の `eval_target`/`test_output_active_run_id` 単体
  テスト、`tests/mqtt.rs`/`tests/grpc.rs` の統合テスト（テスト出力トピック/
  ストリームの有効化前後の挙動、`retain=false` の確認、収集停止での
  自動無効化と再有効化拒否）。
- 対象外（このスライスでは未実装）: API キー REST/WS 経由のテスト出力、
  UI のトグル（T18）、通常トピックの retain 挙動変更、フラグの永続化。

**T15-4 実装メモ（2026-08-09）**: 書き込み経路（gate 8）の non-spawning
write peek を実装し、T15 を完了させた（§16.3「T15（全 PLC シミュレーション）」
の未決事項を解消）。

- `crate::broker_glue::HubSessions::write_handle_for(connection_id)`
  （`apps/banto-hub/core/src/broker_glue.rs`）: 既存の
  `banto_broker::SessionDirectory::handle`（元々 non-spawning）をそのまま
  委譲するだけの薄いラッパー。既存の`handle_for`（読み取り専用に絞る）と
  異なり、書き込み可能なフル `BrokerHandle` をそのまま返す。
- `crate::hub::CollectorManager::write_broker_handle_peek(connection_id)`
  （`apps/banto-hub/core/src/hub.rs`）: 上記を公開する。従来の
  `write_broker_handle`（`ensure_connection`、セッションが無ければ新規に
  spawn する）は書き込み経路からは呼ばなくなった（他の呼び出し元は現状
  なし・将来 ensure セマンティクスが必要な場合のために残置）。
- `crate::write_path::write_plc_tag`
  （`apps/banto-hub/core/src/write_path.rs`）: gate 8 の broker handle 取得を
  `write_broker_handle_peek` へ切替。セッションが無ければ(新規ダイヤルせず)
  `WriteRejection::WriteFailed`で fail closed する。
  - 閉じたレース: `execute_write`の gate 1〜7 は `.await` を挟む(レジストリ
    再読み込み・レート制限・監査行 insert)ため、`CollectionController::stop()`
    の `stop_and_join` がその間に完了しても、呼び出し前の一点でしか
    `CollectionState`を見ない外側の`CollectionNotRunning`ゲートはこれを
    検知できない。従来の`ensure_connection`はここでセッション消失を検知した
    瞬間に実機へ新規ダイヤルしてしまっていた - non-spawning peek への切替が
    多重防御としてこれを閉じる。
- テスト: 単体（`broker_glue::tests::write_handle_for_does_not_resurrect_a_stopped_session`、
  `stop_and_join`後に`write_handle_for`が`None`を返し
  `connection_count`が0のままであること、対照として`ensure_connection`が
  蘇らせること）+ 統合
  (`apps/banto-hub/core/tests/t15_write_peek.rs`、実`CollectionController`を
  `Running`のままにして直接`sessions.stop_and_join`を呼びレースを再現、
  書き込みが502 `write_failed`で失敗しかつ`connection_count() == 0`のまま
  であることを確認、および正常系でも peek 経由で書き込みが成功することの
  対照テスト)。

### T16: デスクトップシェルとタスクトレイ

- 現行 HTTP UI を表示する薄いデスクトップシェルを追加する。
- 単一インスタンス、トレイ、表示／非表示、安全終了を追加する。
- サービス検出時はデスクトップ収集を起動せず、その UI へ接続する。
- §9 で確定した共通運転 UI を実装する。

受け入れ条件:

- 通常起動で管理画面を開ける。
- `×` はトレイ格納となり初回だけ継続通知し、開始／再起動はトレイに表示しない。
- アプリ所有時の「アプリを終了」は確認後に flush とセッション切断を行う。
  サービス接続時の「管理画面を終了」と `×` はサービスを停止しない。
- 二重起動時は既存ウィンドウを表示する。
- サービス稼働中に同じ profile の Desktop Collector を起動しない。
- Hub 停止中でも native fallback から状態、開始、応答しないサービスの安全停止、
  ログ、再試行を利用できる。
  ただし profile / mutex / port / version を検証できない場合は開始を表示しない。

> **2026-08-09 追記**（[banto-hub-t16-design.md](banto-hub-t16-design.md) P2）:
> 上記のうち「Hub 停止中でも native fallback から…」の1条は、T17（サービス
> 管理・profile・mutex）に依存するため **T16-2（T17 後）の受入条件へ移す**。
> T16-0（薄いシェル本体: HubRuntime 埋め込み・WebView・トレイ最小2項目・
> 単一インスタンス・shutdown）はサービス非依存で、T17 を待たず着手・完了
> できる。T16-1（トレイ状態表示）も T16-0 の直後に着手可 - 詳細は
> banto-hub-t16-design.md §3 のサブスライス表を参照。

**T16-1 実装メモ（2026-08-09）**: デスクトップホスト（アプリがランタイムを
所有する場合）限定でトレイ状態表示・終了確認・初回継続通知を実装した
（サービス検出・native fallback は引き続き T16-2）。

- `apps/banto-hub/src-tauri/src/tray_status.rs`（新規）: 収集状態
  （`RuntimeStatus`）→ トレイ表示への変換だけを行う純粋関数
  （`status_label`/`tooltip_text`/`show_stop_item`）。Tauri 型に依存しないため
  Tauri アプリの外形なしに単体テストできる（実装指示どおり pure 関数を分離）。
  状態ラベルは desktop-plan §9.7 の表と同じ文言（収集停止／開始中／設定どおり
  運転／全 PLC シミュレーション／停止処理中／異常停止）。tooltip は
  `banto-hub — アプリ — {ラベル}`。「収集を停止」を出すのは
  Starting/Running/Stopping のみで、Faulted は出さない（開始をトレイに置かない
  のと同じ理由で、異常停止からの操作は本画面の診断へ誘導する）。
- `apps/banto-hub/src-tauri/src/lib.rs`: `AppState`に
  `controller: Mutex<Option<Arc<CollectionController>>>`を追加（`RunningHub`と
  別フィールド - `hub`は`quit`が`take()`で消費するのに対し、こちらは
  `.await`を挟まない同期ロックで足りるため）。`HubRuntime::start`成功後に
  `RunningHub::controller()`を保持し、`CollectionController::subscribe_status()`
  を購読するバックグラウンドタスク（`watch_collection_status`、
  `tauri::async_runtime::spawn`）が変化のたびに tray tooltip とメニュー
  （`build_tray_menu`、`TrayIcon::set_tooltip`/`set_menu`）を再構築する。
  監視タスクは tray 構築後に spawn する（構築前に状態変化が届いても適用先が
  無いため）。トレイメニューは desktop-plan §9.9 の3構成（起動失敗時は
  T16-0 と同じ「画面を開く」「アプリを終了」の2項目のみ、収集停止中は状態＋
  画面を開く＋アプリを終了、収集中は状態＋画面を開く＋収集を停止＋
  アプリを終了）。「収集を停止」は`CollectionController::stop()`を直接呼ぶ
  だけで、Hub REST を invoke 経由で二重実装しない。
- 終了確認（実装指示 3.）: `tauri-plugin-dialog`の`DialogExt`を Rust 側から
  直接呼ぶだけで、JS 側バインディングは使わない（capabilities への権限追加は
  不要 - 権限は webview からの invoke 経路にのみ効くため、
  `capabilities/default.json`は`core:default`のまま変更していない）。
  収集中は「収集を停止し、履歴を flush してから終了します」、停止中は短い
  確認文言。キャンセルなら`quit`（`RunningHub::shutdown` → `app.exit`）を
  一切呼ばない。
- 初回継続通知（実装指示 4.、UX-7）: `tauri-plugin-notification`の
  `NotificationExt`を同様に Rust 側から直接呼ぶ。既読フラグは
  `app.path().app_data_dir()`配下の`tray-hint-shown`ファイルへ永続化する
  （Hub 本体の DB/data_dir とは独立したシェル固有の状態）。フラグ解決・
  書き込み・通知表示のいずれかが失敗した場合は静かに諦める（通知が出ない方が
  「初回だけ」という意図を壊さない安全側）。
- 新規依存: `tauri-plugin-dialog`、`tauri-plugin-notification`（いずれも
  version `2`）。`cargo deny --all-features check licenses`で確認済み -
  新規追加分（`tauri-plugin`/`tauri-plugin-fs`/`tauri-plugin-dialog`/
  `tauri-plugin-notification`/`rfd`/`notify-rust`/`mac-notification-sys`/
  `tauri-winrt-notification`）はいずれも MIT/Apache-2.0 系で、既存の
  `deny.toml`の`allow`リストのままで green（`deny.toml`自体の変更は不要
  だった）。
- テスト: `tray_status`の単体テスト（状態×モードの全組合せに対する
  `status_label`/`tooltip_text`/`show_stop_item`）。
  `cargo clippy -p banto-hub-shell -- -D warnings`と
  `cargo test -p banto-hub-shell`が green（Tauri アプリの外形自体は Linux
  CI で GUI 実行できないため、T16-0 と同じくロジックの単体テストに留める）。
- 対象外（このスライスでは未実装）: サービス検出・native fallback・
  `BantoHub Operators`（T16-2/T17）、トレイからの開始・SIM 開始（設計どおり
  据え置き）。

**T16-2 第一スライス実装メモ（2026-08-10）**: T17 が確定・実装されたことを
受け、`apps/banto-hub/src-tauri/src/lib.rs`にサービス検出・接続と native
fallback を配線した。詳細は
[banto-hub-t16-design.md](banto-hub-t16-design.md) §3「T16-2 第一スライス
実装メモ」に記載（決定木、`HttpHubHealthProbe`の分類ロジック、Operators
ゲート、既知の gap）。要点のみここに転記する。

- `apps/banto-hub/core/src/http_hub_health.rs`（新規）: T17-3 で trait のみ
  だった`HubHealthProbe`の実 HTTP 実装。`std::net::TcpStream`で
  `GET /api/v1/openapi.json`を叩き、接続不可は`Unreachable`、非 openapi
  応答は`PortConflict`、期待 profile が解決できない/`profile.lock`が読めない
  場合は`WrongProfileOrVersion`/`MutexOwnerUnknown`、それ以外は`Healthy`と
  分類する（新規クレート依存なし）。
- `apps/banto-hub/src-tauri/src/lib.rs`: `decide_startup`が
  `#[cfg(windows)]`で`WindowsServiceManager::query_status()`→（`Running`なら）
  `HttpHubHealthProbe::probe`の順に判定し、`Healthy`ならデスクトップを
  起動せずサービスの localhost URL へ navigate する。`Stopped`/
  `NotInstalled`なら従来どおりデスクトップ起動を試みる。デスクトップ起動が
  失敗した場合、または SCM が`Running`だが health が芳しくない/遷移中の
  場合は`ShellView::Fallback`（SCM 状態・health 診断・起動エラーを保持）へ
  落ちる。
- fallback 画面は`ui/index.html`のプレースホルダをそのまま使い、
  `render_fallback`/`fallback_message`が診断文言を`window.eval`で書き込む。
  操作（サービス開始/停止/再試行）は webview のボタンではなくトレイ
  メニュー（`start_service`/`stop_service`/`retry`）に置いた - invoke 面は
  新設していない。
- `is_current_process_operator().unwrap_or(false)`を起動時に一度確定し
  （`AppState::can_operate_service`）、`tray_status::show_start_service_action`/
  `show_stop_service_action`（純粋関数、単体テストあり）でトレイ項目の
  表示可否を決める。
- 対象外（次スライスへ引き継ぎ）: フルの`HostSwitchEngine`（T17-3）
  UI/切替ウィザード、SCM `start`/`stop`完了待ちのポーリング、
  openapi 応答への profile-id 埋め込みによる厳密な所有権確認、
  Windows 実機での`WindowsServiceManager`経路の受け入れ確認。
- テスト: `cargo test -p banto-hub-core --lib hub_health`（`http_hub_health`
  含む）・`cargo test -p banto-hub-shell`・
  `cargo clippy -p banto-hub-core -p banto-hub-shell --all-targets -- -D warnings`
  が green（Windows 開発機で実行、`cargo fmt --all`適用済み）。

### T17: サービス管理、プロファイル、インストーラ

> **2026-08-10 追記**: T17 着手に必要な判断（profile path 一本化・
> Desktop↔Service 排他・`BantoHub Operators`/UAC helper 権限境界・
> インストーラの収集非開始保証・T16-2 への引き渡し契約・構成パッケージの
> 秘密除外リスト）を [banto-hub-t17-design.md](banto-hub-t17-design.md)
> に落とした。**同日オーナーが P1〜P6 を承認し設計確定**。同日 T17-0
> （`ServiceManager` trait 抽出、`service_manager.rs`、既存 CLI 挙動不変）
> を実装済み（詳細は同書 §7）。続く T17-1（profile path 一本化＋
> mutex/排他、`profile_paths.rs`・`profile_lock.rs`）も実装済み（詳細は
> 同書 §8）。続く T17-3（Desktop↔Service 切替トランザクション、
> `hub_health.rs`・`host_switch.rs`）も実装済み（詳細は同書 §9、#118
> マージ）。**2026-08-10 Windows 実機**: T17-1 の Session 0 mutex・SLMP
> 実 PLC 収集（TCP 1本）を同書 §8 で確認済み。`real_plc_verify` 例で
> フェーズ1/4（読取・同時セッション上限）も再確認。未了: T17-3 の実
> Desktop↔Service 切替（DB lock・PLC 競合）、T17-2（UAC/Operators）の
> 実機受け入れ。**2026-08-10: T17-4（P4「Demand 化」）実装済み**
> （`service_install.rs::install` の既定起動種別を `OnDemand` に変更、
> 上書きインストール時は既存サービス設定を保持、詳細は同書 §11。
> Windows 実機での `sc.exe qc BantoHub` 確認のみ未了）。T16-2 は同書
> §4 / P5 の引き渡し契約に従い、T17-0 API を消費する形で着手できる
> （実 HTTP probe・実切替配線は実機待ち）。

- T5-1 の `install` / `uninstall` / `run-service` と `win_service` から SCM
  管理層を抽出し、状態取得、開始、停止、再起動、自動起動切替へ拡張する。
- 入力を限定した UAC 昇格ヘルパーを追加する。
- Desktop / Service の切替トランザクションを実装する。
- モード非依存の絶対 profile path、ACL、旧パス移行を実装する。
- TAG-UX-5 の秘密情報を除外した構成パッケージ export / import を実装する。
- T5-2 の PerMachine NSIS と自動サービス登録を再設計し、インストール直後は
  収集を開始しない導線へ変更する。
- 自動起動と現在のサービス状態を別々に操作できるようにする。

受け入れ条件:

- Windows 設定画面や PowerShell なしで登録、開始、停止、再起動できる。
- Desktop で作成したタグを Service が同じ内容で読み取る。
- 切替中に同じ DB、ポート、PLC へ二重接続しない。
- UAC 拒否、起動失敗、タイムアウトで状態を壊さない。
- `BantoHub Operators` は日常の開始／停止／再起動を UAC なしで行えるが、
  登録／解除、自動起動、サービス構成、ACL／グループ／実行バイナリ変更は行えない。
- 通常画面では Hub Admin と Windows 操作権限の双方を要求し、viewer / editor、
  一般 Windows ユーザー、遠隔ブラウザは直接 API / native IPC でも迂回できない。
- Hub 停止中の fallback は Windows 管理者または `BantoHub Operators` だけが、
  停止中サービスの開始と応答しないサービスの安全停止を行える。設定変更、直接の
  再起動、秘密情報表示はできない。Windows SID を監査し、Hub 稼働中は Hub ユーザーも
  併記する。
- 初回インストール後は収集が始まらない。
- 現在 Running / Stopped × 自動起動 ON / OFF の4組合せで、一方の操作が他方を
  変えない。Windows 再起動後は自動起動 ON の場合だけサービスが開始する。
- アンインストールで DB と履歴を明示選択なしに削除しない。

### T18: UI/UX・タグ登録改善と運用検証

#### T18-1: 正しさと共通 UI 基盤（依存: T14）

- TAG-P0-1、フォーム／Drawer／Grid の状態管理、未保存、二重操作、
  キーボード／支援技術の共通基盤を修正し、実 DOM テストを追加する。

#### T18-2: 初回導線と単票登録（依存: T13-1、T14、T18-1）

- 導入チェックリスト、基本／高度フォーム、登録後の分岐、プロトコル別アドレス
  補助を実装する。T13-3 をここへ移管し、右クリックを補助操作、常時表示操作を
  主操作とする。

#### T18-3: 複製、一括操作、CSV 更新（依存: T14、T18-1）

- TAG-UX-3 / TAG-UX-4 に従い、複製、一括有効／移動、差分確認付き Grid 編集、
  CSV 新規／更新を段階実装する。TAG-UX-5 の構成パッケージは T17 が所有する。

#### T18-4: モニタと確認導線（依存: T13-1、T15、T18-2）

- T13-2 をここへ移管し、登録と同じ Tree、選択購読、再接続、初期スナップショット
  再同期、新規／変更タグの確認導線を実装する。`ux-plan.md` に T13-2 / T13-3 の
  移管記録を残し、二重管理を終える。

#### T18-5: 性能、総合 E2E、出荷検証（依存: T16、T17、T18-1〜4）

- 10,000タグ性能、狭幅／表示倍率、Windows のアプリ→サービス→アプリ往復を
  検証する。banto-hub のページ E2E を CI へ載せ、H5 の同アプリ残件を完了する。
- T5-4 / H7-① と共通の72時間ソークを一度だけ実行し、T5-5 の実 PLC
  サインオフとは別々に結果を記録する。
- 運用ガイド、README、設計書、全体計画を更新する。

受け入れ条件:

- 管理者権限、PowerShell、サービス管理画面なしで初回の立ち上げまで到達できる。
- 常時運転化で必要な UAC の理由が事前に表示される。
- サービス停止後もシェルから状態確認と再開ができる。
- 状態を色だけに依存せず文字とアイコンでも判別できる。
- PLC 作成→グループ作成→タグ登録→収集開始→モニタで値確認を、次工程の案内と
  親設定の引継ぎで完遂できる（**2026-08-31 見直し**: 旧「SIM 値確認」は
  「収集開始→モニタで値確認」に置き換え済み、§9.6・§9.8 参照）。
- チェックリストは画面訪問でなく、保存、preflight、モニタの `Good` 値と SIM 表示で
  完了判定する。
- 現行の全 route が「運転／設定／モニタ／外部連携／管理」のいずれかに割り当てられ、
  共通運転バーから現在のホスト／収集状態を常時確認できる。
- 単票、連続、CSV の不正構成で「成功」だけを表示しない。
- キーボードだけでタグ検索→詳細→編集→保存→元行復帰を完遂できる。
- 800×600〜1280×720、125% / 150% 表示で主要操作が隠れない。
- 10,000タグの性能基準と1,000件一括登録の時間基準を満たす。
- Desktop → Service → Desktop 切替後も停止前の最終サンプルを読め、
  二重 writer と二重 PLC 接続がない。
- 既存 Rust / Svelte テストと Windows パッケージングがグリーンである。

## 11. データプロファイルと移行

アプリと LocalSystem サービスが同じ絶対 profile path を排他的に利用する。ただし、
日常のサービス操作権限と profile ファイルの所有権は分離する。

- `%ProgramFiles%\BantoHub\`: `SYSTEM` / `Administrators` だけが変更できる。
  一般ユーザー、profile owner、`BantoHub Operators` は読み取り／実行だけとし、
  実行バイナリや昇格 helper を変更できない。
- `%ProgramData%\BantoHub\profiles\<profile-id>\`: `SYSTEM` / `Administrators` と、
  その profile をアプリで直接運転する明示的な Windows profile owner だけが変更できる。
- `BantoHub Operators`: SCM の日常操作権限だけを持ち、このグループであることを
  理由に DB、tstore、秘密情報へ変更権限を与えない。診断用ログは秘密情報を除いた
  read-only support view から確認する。
- その他の一般ユーザー: 書き込み不可。`Users` 全体へ権限を与えない。

インストーラは UAC 下で `BantoHub Operators` を作成し、対話中の Windows ユーザーを
追加する選択肢を既定 ON で表示する。同時に、選択した profile へそのユーザー固有の
owner ACL を設定する。グループ変更、profile owner 追加、ACL 変更は UAC を必要とする。

> **2026-08-10 実装済み**: 上記の profile owner ACL 設定は
> UAC helper の固定アクション `grant-profile-acl` として実装した。詳細は
> [banto-hub-t17-design.md](banto-hub-t17-design.md) §12 を参照。
>
> **2026-10-16 作り直し（#626、オーナー決定）**: 昇格した書き込みを呼び出し元が
> 任意の場所へ向けられた穴を塞ぐため、`apps/banto-hub/core/src/profile_grant.rs` に
> 置き換えた。profile の DACL は**保護された形**（親から継承しない。SYSTEM・
> Administrators のフル、profile owner ごとに「変更」、所有者は Administrators）に
> なり、この節の「`Users` 全体へ権限を与えない」は継承の読み取り（ProgramData の
> `Users` の読み取り）まで含めて満たす。owner は名前か SID で指定する**利用者の
> アカウント**だけで、既存の owner は引き継ぐ（足していく）。ルートはマシンの環境
> だけから決め、profile が使用中なら断る。詳細と既知の制限は t17-design §12
> 「#626 の作り直し」と運用ガイド §11。

デスクトップ Hub は profile owner の権限で DB を直接更新するため、profile owner は
ローカルデータを直接変更できる信頼済み管理者という脅威境界になる。ローカル利用者を
信頼できない環境では、profile owner を付与せずサービス／将来の特権 supervisor 経由に
限定する。Hub Admin の UI 認証を Windows ファイル ACL の代替とはみなさない。
権限不足時はアプリを半端に起動せず、管理者へ追加を依頼する案内を表示する。

候補構成:

```text
%ProgramData%\BantoHub\
├─ profiles\<profile-id>\
│  ├─ config\banto-hub.sqlite3
│  ├─ data\
│  └─ logs\
└─ shell\
   └─ non-secret-state\
```

移行規則:

- 旧 `./banto-hub.sqlite3` / `./data` を自動で黙って移動しない。
- 移行前に DB と tstore を停止・flush し、バックアップを作成する。
- 移行対象の各 tstore を明示的に検証し、`tstore_meta` がないファイルを
  query の通常読み飛ばしに任せない。作成中なら猶予後に再検査し、残存時は
  パスと件数を警告して移行を停止する。
- 移行元、移行先、使用 profile を UI とログに表示する。
- 失敗時は元データを保持し、安全側で停止する。
- アンインストール時のデータ削除は別チェックと確認を必要とする。

## 12. 検証計画

### 12.1 自動テスト

- 収集状態機械と競合要求の単体テスト
- 停止中 CRUD、全構成 preflight、catalog、revision、computed 検証
- configured / 全体 SIM / stopped の往復統合テスト
- Modbus / SLMP、直接接続 / broker 経路の双方
- 収集停止中は REST / gRPC 書き込みが fail-closed で拒否されること
  （`CollectionNotRunning` ゲート）の回帰。
  （旧: 書き込み受付 OFF、REST / gRPC fail-closed の回帰、としていた。2026-09-09
  オーナー決定 #340 で撤回 - 書き込み受付は遷移で変えなくなったため。旧
  test_output が遷移のたびに OFF へ戻ることの回帰は、機構自体が #362 で
  撤去されたため無い - 経緯として保存）
- 停止処理と書き込みリクエストが競合しても新規 TCP 接続を発生させないこと
  （T15-4、`apps/banto-hub/core/tests/t15_write_peek.rs`）
- MQTT / gRPC / WS の停止中・SIM 中の契約
- 接続別 SIM と SIM 依存演算タグの source 伝播、実機履歴／通常外部出力からの除外
- 旧: 「SIM テスト出力の専用 namespace、MQTT `retain=false`、run 終了時の
  自動解除」の検証項目。機構自体が #362（v0.2.0-alpha.12）で撤去されたため
  無い - 経緯として保存
- profile lock と二重起動
- tstore 作成／日次・構成ローテーションと raw / decimate / aggregate / catalog
  の並行問い合わせ、未初期化ファイルの猶予超過警告
- サービス管理層の状態遷移、タイムアウト、UAC helper 入力検証
- 一回限り service action ticket、Windows SID 検証、SCM DACL、profile ACL の境界試験
- タグ単票／連続／CSV のページ E2E、Drawer / Tree / Grid のアクセシビリティ
- WS `1013` 切断、再接続、再購読、初期スナップショット再同期
- 10,000タグ一覧と1,000件プレビュー／一括登録の性能テスト
- 既存 banto-hub core、フロント、ワークスペーステストの回帰

### 12.2 Windows 実機テスト

> **2026-08-10 部分確認済み**（[banto-hub-t17-design.md](banto-hub-t17-design.md)
> §8、[improvement-plan.md](../improvement-plan.md) §6）:
>
> - Session 0 サービス起動 + 同 profile Console 二重起動拒否（mutex、
>   **`AlreadyHeld` + owner 正規化済み** `c9a2d73`）
> - SLMP 実 PLC 読取・banto-hub 収集1本・PLC TCP Established 1本
>   （`real_plc_verify` フェーズ1/4、`192.168.11.200:5200`）
> - **Console→Service 手動切替**（同一 profile DB、Console 停止後 TCP 0 →
>   Service 起動後 TCP 1、二重接続なし — banto-hub-t17-design.md §8 末尾）
> - **未了**: `HostSwitchEngine` 自動切替、UAC/Operators（T17-2）、
>   初回インストール〜常時運転化の通し、OS 再起動×自動起動 4 組合せ 等

- 初回インストールからタグ登録、SIM、実機の立ち上げ、常時運転化
- デスクトップとサービスの往復切替
- OS 再起動、自動起動 ON / OFF
- 現在 Running / Stopped × 自動起動 ON / OFF の4組合せと、設定相互非干渉
- サービス停止中のシェル表示と再開
- ログオン／ログオフ、`×` からのトレイ復帰、ホスト別終了、Windows 終了時の安全停止
- UAC 拒否、サービス開始失敗、ポート競合、DB lock、PLC 断
- 一般ユーザー／profile owner／`BantoHub Operators`／Windows 管理者／遠隔ブラウザの
  許可・拒否マトリクス
- 既存 profile のアップグレードとデータ保持
- T5-4 / H7-① を兼ねる72時間ソークとメモリ／ファイルハンドル／PLC
  セッション監視
- T5-5 の実 PLC 互換、同時セッション、bit RMW、確認読みの最終サインオフ

## 13. 主なリスク

| リスク                      | 影響                               | 対策                                                                                                                          |
| --------------------------- | ---------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| `rebuild()` 責務分割の回帰  | 開始・将来反映時に接続が不要に瞬断 | 内部 `apply_config` 基盤を維持し、公開 CRUD ロックと状態別テストを追加                                                        |
| Desktop / Service 二重起動  | DB、ポート、PLC セッション競合     | profile mutex、SCM / health 確認、切替トランザクション                                                                        |
| profile path / ACL の誤り   | 設定不一致またはローカル改変       | 絶対パス、profile owner と SCM 権限の分離、移行バックアップ、権限テスト                                                       |
| 未初期化 tstore の黙示 skip | 移行後の履歴欠落を正常0件と誤認    | 移行 preflight、猶予後の再検査、パス付き health 警告                                                                          |
| SIM 履歴・外部出力混入      | 帳票・SCADA が模擬値を実績扱い     | source の推移伝播、実機系列から除外、`value_source`/`collection_mode` で判別（旧: 専用非 retain テスト出力。#362 で撤去済み） |
| 現行 SIM の範囲不足         | 「全 PLC」でも Bad 値が残る        | 登録構成から生成範囲を作り、未対応を開始前に表示                                                                              |
| サービス停止で Web UI 消失  | 再開操作ができない                 | サービス外のシェル／トレイを管理主体にする                                                                                    |
| UAC / SCM 失敗              | 切替が中途半端になる               | 限定 helper、タイムアウト、health 検証、安全側 rollback                                                                       |
| UI が状態を隠す             | 実機／SIM／停止を誤認する          | 共通運転表示、文字 + アイコン、確認文、監査ログ                                                                               |
| WebView 導入                | 配布サイズ、WebView2 依存が増える  | Windows 実機スパイク後に bundler 設定を確定                                                                                   |

## 14. 更新対象ドキュメント

実装と同じ PR で次を更新する。

- `docs/hub/tag-server-design.md`: プロセス構成、起動方針、状態 API、マイルストーン
- `docs/archive/ux-plan.md`: T13 残件との統合、UI/UX 決定記録
- `docs/hub/banto-hub-operations.md`: 初回導入、立ち上げ、常時運転、サービス管理
- `docs/plan.md`: T14〜の全体進捗
- `docs/improvement-plan.md`: H5（banto-hub E2E）・H7-①（72h soak 実行）の
  状態欄と Phase 4 記述（T18-5 が両者を完了させるため）
- `docs/archive/t5-handoff.md`: T5-4 / T5-5 の完了証跡と新計画への引継ぎ
- `README.md`: banto-hub の現行状態と共通 Hub／デスクトップシェルの関係
- `apps/banto-hub/README.md`: 起動方法、Desktop / Service、開発手順
- `CLAUDE.md`: 追加の規約が必要になった場合のみ

## 15. 実装運用

- 運転 UI/UX 10項目とタグ登録 UI/UX 6項目は 2026-08-09 に決定済みである。
  変更する場合は既存記録を
  上書きせず、新しい日付と理由を追記してから実装へ反映する。
- 1マイルストーン1 PRを基本とし、T18 のような大規模項目は1サブスライス1 PRと
  する。各 PR は CI グリーン後にオーナー判断でマージする。
- 複数エージェント実装は git worktree を分離し、同じ作業ツリーで branch を
  切り替えない。
- Markdown、TS、Svelte を編集したら対象ファイルへ Prettier を実行する。
- Windows サービス、UAC、トレイ、インストーラは Windows 実機で検証する。
- 設計判断と実施記録は日付付きで本書へ追記する。

## 16. レビュー反映（2026-08-09、上位モデル検証）

本節は、§0〜§15（2026-08-09、外部 AI 起案）に対する上位モデルのコード照合付き
検証レビューの反映である。improvement-plan.md §0 と同じ二段レビュー（外部 AI
起案 → 上位モデル検証）の運用に従い、§15 の方針どおり既存記録は上書きせず、
確認結果・追加のオーナー決定・着手前に確定すべき未決事項をここへ追記する。
基準は §0〜§15 と同じ `cc255b4`（作業ツリーで照合）。

### 16.1 検証サマリ

- §3 の現状分析（再利用基盤8主張 + ギャップ9主張）と §9.3 の TAG-P0-1 /
  TAG-P0-2 のバグ主張は、実コードとの照合で行番号・エラー文言まで一致し、
  誤りは実質ゼロだった。設計の方向性（共通ランタイム化、単一 controller
  直列化、2レビジョン、非永続 SIM オーバーライド、fail-closed、自動起動と
  現在状態の分離）は現行コードベースの安全設計（WriteControl の「起動時必ず
  OFF」、`apply_config` の停止→spawn 順序等）と整合している。
- 事実面の唯一の要訂正: §9.3 の「タグ検証はアドレス非空まで」は過小描写。
  実際は `validate_tag_input`（`crates/banto-tags/src/tag.rs`）が名前必須・
  最大長・dataType/tagKind 許可リスト・種別ごとの配置規則・decimals 範囲・
  string の stringLength・スケーリング4値の all-or-none・しきい値順序まで
  検証する。正確な表現は「**プロトコル別アドレス形式の検証だけが保存時に
  無い**」であり、TAG-P0-2 の核心（保存成功 ≠ 実行可能）は正しい。

### 16.2 追加のオーナー決定（2026-08-09）

- **TAG-P0-2 = I1 CRUD の設計判断を覆す製品方針変更**（§9.3 の位置づけ注記と
  対応）。現行 `rebuild_and_notify` の「rebuild 失敗は CRUD 自体の失敗に
  しない」（設計 §4.3 のオンライン動的変更モデルに由来）を、T14 の全構成
  preflight により「保存前 preflight → 保存成功＝実行可能を保証」モデルへ
  置き換える。保存成功時は rebuild 失敗が原理的に起きない構成だけを DB へ
  通す。この方針変更を tag-server-design.md §4.3 と plan.md §4c に日付付きで
  注記する（本 PR で実施、§16.5）。既存の `last_config_error` /
  `/api/v1/status` は、preflight を通した後に運転開始で顕在化する実行時
  エラー（PLC 断・実行時例外）の窓として引き続き使う。
- **§7 の二重起動防止 mutex を「`Global\` 名前空間 + profile ディレクトリの
  ファイルロック併用」と確定**する。命名は `Global\BantoHub.<profile-id>` を
  基本とする。ユーザーセッションと LocalSystem サービス（Session 0）は
  `Local\` 名前空間が分かれ、無指定では Desktop/Service 二重起動（§13 の最
  重要リスク）を検知できないため。§12.2 に「ユーザーセッション⇔サービス間の
  相互排他」を明示テスト項目として追加する。

### 16.3 着手前に計画へ確定すべき未決事項

いずれも計画の骨格を変えるものではないが、各マイルストーン着手前に決定記録を
追記して曖昧さを解消する。file:line は `cc255b4` 時点。

> **T14 の詳細設計（2026-08-09、上位モデル）**: 下記 T14 の6論点を現行コード
> 精密照合に基づき詳細設計へ落としたものを
> [banto-hub-t14-design.md](../archive/banto-hub-t14-design.md) に置く。主要判断（preflight
> 方式・broker stop-and-join の置き場・controller の所有権・MQTT トリガ・書き込み
> 連動・常駐タスク寿命）は同書 §1 に要約。**主要判断 P1〜P6 は 2026-08-09
> オーナー承認済み**で、T14-1 から着手可。T14-1〜T14-4 のサブスライスと受入条件は
> 同書 §12。

#### T14（ランタイム状態管理・制御面分離）

- **broker の per-connection stop-and-join API が要る**。`HubSessions::remove`
  （`broker_glue.rs`）は clone を落とすだけで broker タスク終了を保証せず、
  join できる `HubSessions::shutdown` は supervisor を消費する一回限りで再利用
  不能。§5.3 の「接続単位の remove 等で再利用可能へ戻す」を満たすには
  banto-broker 側に「remove して終了を待つ」新 API（または supervisor 再構築
  可能化）が必要で、これがどのマイルストーンにも現れていない。停止 step5 の
  完了条件を「broker タスクの join 完了」と定義し、セッション残留ゼロを TCP
  レベルで検証する。
- **rebuild() の分割と revision 消費者マトリクスの確定**。rebuild() を
  build+commit（catalog、停止中も実行）と apply（Collector、開始時のみ）へ
  分割する。既存の単一 revision 契約（WS `config_changed`、MQTT 全量再発行、
  REST/`status` の revision フィールド）が configured / running のどちらを見るか
  を表で確定する。`config_changed` は catalog 側 revision に紐付けるのが現行
  構造と最も整合的。
- **全構成 preflight の実現方式を決定**。検証の実体 `build_catalog` /
  `build_config`（`crates/banto-collect/src/config.rs`）・`computed::build_plan`
  は SqlitePool を直接読む。保存前の「提案構成」を検証するには SQLite
  savepoint 内で仮書き込み→検証→ロールバックするか、検証系を in-memory
  スナップショット入力へ pure 化するかのどちらかが必要。§3.2 のギャップ一覧に
  「build\_\* は DB を読む純粋でない関数」を追記して見積りずれを防ぐ。
- **hub_run 内の常駐タスク棚卸し**。computed 評価ループと tstore 剪定ループは
  停止ハンドルを持たない（コメントに「no graceful shutdown handle」明記）。
  全 `tokio::spawn` を「プロセス寿命（剪定）」「run-context 寿命（値 publish・
  computed の運転依存部分）」へ分類する表を追記する。MQTT は
  「settings.enabled は意向、collection_state が実効」の優先規則を明文化し、
  停止中の `$state`/LWT 発行有無を決める。
- **T14 を3〜4サブスライスへ分割**（例: T14-1 挙動不変のランタイム抽出 /
  T14-2 状態機械+再開可能 controller / T14-3 preflight+revision 分離 /
  T14-4 状態 API+編集ロック+書き込み連動）。変更対象が `rest.rs`（約4,800行）・
  `hub.rs`（約1,566行）と最大級で、1マイルストーン1PR では上位モデルの差分
  レビュー粒度を超える。§15 の「T18 のような大規模項目は1サブスライス1PR」を
  T14/T15/T17 にも適用すると明記する。

#### T15（全 PLC シミュレーション）

- **解消済み（T15-4、2026-08-09）**: 停止中・SIM 中の書き込み経路は既存
  セッション再利用のみ許可し、新規セッションを spawn しない。当時の
  `write_broker_handle → ensure_connection`（`hub.rs`、セッションが無ければ
  spawn する）を書き込み経路（gate 8）からは呼ばないよう
  `write_broker_handle_peek`（non-spawning peek、
  `crate::broker_glue::HubSessions::write_handle_for`）へ切替済み。§7 の
  追加安全条件に明記し、§12.1 に「停止処理と書き込みリクエストが競合しても
  新規 TCP 接続を発生させないこと」のテストを追加した（詳細は §10「T15: 全
  PLC シミュレーション」の「T15-4 実装メモ」参照）。

#### T16 / T17（デスクトップシェル・サービス管理・配布）

> **T16 の詳細設計（2026-08-09）**: 下記 T16/T17 論点のうち T16-0 着手に必要な
> P1〜P3（T0 再解釈・SCM fallback の T17 後送り・WebView は Hub localhost）を
> [banto-hub-t16-design.md](banto-hub-t16-design.md) に落とし、**同日承認済み**。
> T16-0 は T17 を待たず着手可。サービス検出／native fallback（T16-2）は T17 後。

- **desktop⇔service 切替の中間状態を追加**。実行ホストは offline/desktop/
  service の3値だが、切替は2プロセスと SCM を跨ぐため hub 内 controller の
  直列化では守れない。切替の各段階（desktop 停止確認 → サービス開始 →
  health 確認 → 接続切替）と各段階の失敗到達状態を表で定義し、進行状態は
  シェル（ネイティブ側）が所有する旨を明記する。
- **T16⇔T17 の依存を明示**（2026-08-09 決定: **T16 の SCM fallback 受入は
  T17 後へ移す**）。T16-0 はサービス非依存の薄いシェルのみ。あわせて
  T14〜T17 の依存 DAG と並行可能な組（T15⫫T16 基本部 等）を明記し、§15 の
  worktree 並行運用の根拠にする。詳細は
  [banto-hub-t16-design.md](banto-hub-t16-design.md) §1 P2 / §3。
- **一回限り ticket プロトコルを1節で確定**（鍵の所在、native⇔Hub の相互
  認証、replay 記録の所在、要求経路と Windows セッション束縛）。推奨は native
  がオフライン署名検証せず localhost の Hub へ ticket を提示して検証+消費する
  introspection 方式（replay 管理を Hub 単一箇所に閉じる）。ticket ID を監査に
  残す。
- **仮想サービスアカウント（`NT SERVICE\BantoHub`）の採否を T17 で評価**。
  PLC への TCP クライアントと localhost HTTP に SYSTEM は不要。加えて宣言
  （「profile owner は信頼済み管理者」）に依存しない技術的防御を §11 へ明記
  する: profile 配下パスの正規化とリパースポイント拒否、DB 由来のパス/bind/
  外部接続先を「信頼できない入力」として検証、式評価器の資源・機能制限。
- **制御 API の bind 区別と「CSRF」の具体化**（§5.4）。既定 `127.0.0.1` を
  明記し、LAN 公開時に運転制御 API を許可するか（許可なら TLS もしくは平文
  LAN では制御 API 拒否）をオーナー決定する。現行認証は bearer で cookie 不使用
  のため古典的 CSRF は成立せず、対策の実体は状態変更 API・WS ハンドシェイクでの
  Origin/Host 検証 + bearer 必須（cookie 認証を将来も不採用）である旨へ書き換える。
- **Windows トークンの落とし穴を §8.3 / §9.10 へ織り込む**。(1) Operators
  グループ追加はそのユーザーの既存ログオントークンに再ログオンまで載らない、
  (2) UAC split-token で Administrators SID が deny-only になり
  `CheckTokenMembership` の管理者判定が偽になる（`TokenLinkedToken` 考慮か、
  管理者は常に UAC 経路へ）。30分受入シナリオに再ログオン手順を含める。
- **配布まわりを T17 のスコープへ追加**。(1) コード署名方針の決定（証明書
  調達 or 未署名運用の明示的受容）— 未署名 NSIS+UAC ヘルパーは SmartScreen と
  「発行元不明」で §2 の「PowerShell を意識せず導入」目標と矛盾する。
  (2) WebView2 の Fixed Version 同梱可否のスパイク（オフライン工場 PC 前提）。
  (3) 自動アップデートは初版スコープ外なら「手動インストーラ上書きのみ、将来
  課題」と明記して意図的除外にする。
- **上書きインストール時は既存サービスの起動種別・自動起動設定を保持**する
  （新規インストールのみ「収集を開始しない・自動起動初期 OFF」を適用）。
  §11 に移行の実施主体（初回アプリ起動時の明示ウィザード）とタイミング
  （実行前にサービス停止を要求）を追記し、§12.2 の「既存 profile の
  アップグレード」テストの期待動作を確定する。

#### T18（UI/UX・タグ登録改善・検証）

- **banto-hub の Playwright / DOM テスト基盤を T18-1 の成果物へ前倒し**する。
  **解消済み（2026-08-09、T18-1 本 PR）**: `e2e/banto-hub.playwright.config.ts`
  （`pnpm e2e:banto-hub`、chronogazer の `e2e/playwright.config.ts` と同型 -
  ポート8799・一時DB env `BANTO_HUB_E2E_DB_DIR`・`e2e/test-results-banto-hub/`
  /`e2e/playwright-report-banto-hub/` で chronogazer 側と分離）を新設し、
  `e2e/tests-banto-hub/banto-hub-smoke.spec.ts`（初回セットアップ／ログイン・
  ログアウト／サイドバー遷移）と `e2e/tests-banto-hub/banto-hub-tags-continuous.spec.ts`
  （TAG-P0-1 の残受け入れ - 点数変更の実 DOM テスト）を追加、CI
  （`.github/workflows/ci.yml` の `e2e` ジョブ）にも
  `cargo build -p banto-hub-core --bin banto-hub --features embed-ui` +
  `pnpm e2e:banto-hub` を chronogazer 側の後段ステップとして搭載した。
  banto-hub 側 spec は `e2e/tests/`（chronogazer 用、テストファイルは
  無改変）ではなく専用の `e2e/tests-banto-hub/` に置く - chronogazer の
  `playwright.config.ts` は `testMatch` を絞っていないため、同じ
  `e2e/tests/` に置くと `pnpm e2e` がこの config の `webServer` ではなく
  自分の `webServer` に対して banto-hub 用 spec も実行してしまい、
  chronogazer 側の初回セットアップ（管理者アカウント作成）を先取りされて
  壊れる（実測済みの回帰）。ディレクトリ分離で chronogazer 側3ファイルを
  一切変更せずに解決した。T18-2〜4 はこの基盤の上にシナリオを追加していける。
  SCM DACL/ACL/SID
  境界試験は「`ServiceManager` trait のモック単体（§12.1）+ 実機 ACL 検証
  チェックリスト（§12.2）」へ再分類し、性能テストは CI では非ブロッキング
  の計測記録に留める。
- **route 移設マトリクス（旧 URL → 新 URL → redirect 有無）を確定**（現状
  明記は `/status → /operation` のみ。`/settings` 自体は #359（2026-09-15）で
  `/settings/{appearance,account,connectivity,data,security}` のカテゴリ別
  ルートに分割済み（`/settings` は先頭の可視カテゴリへ redirect）だが、
  本計画が想定する運転/設定/モニタ/外部連携/管理への再配置先は依然未定 -
  上の移設マトリクス表の「外部連携」「管理」行が触れる `/settings` の
  再配置とは別軸）。LAN
  ブラウザでの「管理 > サービス」は read-only 状態表示（停止操作が「できない
  理由」を示せる）とする。
- **受入の測定プロトコルを T18-5 前に1節追加**（数値自体は妥当なので変えない）:
  基準ハードウェア、「2秒」の起点イベントとコールド/ウォーム、検索 p95 の母集団
  （キーストロークか確定検索か）と測定点（API 応答かクライアント描画完了か）、
  30分試験の被験者条件と試行数、対象テーマの列挙と glass プリセットの最悪
  コントラスト点の測り方。
- **OS シャットダウン/ログオフ時の flush 設計を UX-7 の決定記録へ追記**する
  （§12.2 に試験項目はあるが §8/§9 に設計がない）。アプリホスト収集はユーザー
  セッションのプロセスで、ログオフ・OS シャットダウンで強制終了され flush 猶予を
  保証できない。`WM_QUERYENDSESSION` での安全停止+flush、猶予超過時の挙動
  （shutdown block reason 表示の可否）、「ログオフで収集が止まる」旨を運転画面
  とチェックリストで示す文言を定義する。

### 16.4 追加で確認された正しさバグ（TAG-P0-1 の対象拡大）

照合中に、計画未言及の同種バグを実コードで確認した。TAG-P0-1 の修正はこれらを
含めて設計する。

- **`optNum` の null 取りこぼし**（`apps/banto-hub/src/routes/(app)/tags/+page.svelte`
  の `optNum`）。Svelte 5 は number input をクリアすると `null` を設定するため
  `null === ''` が false → `Number(null)` = 0 となり、しきい値 H/HH/L/LL・
  スケーリング raw/eng を「空欄に戻した」つもりが **0 として黙って保存**される
  （表示は空欄・保存値は 0）。TAG-P0-1 の `count.trim()` と同じ「string 宣言
  フィールドへの number/null 混入」ファミリー（`FormState`/`ContinuousFormState`
  の数値系フィールド全体）であり、**修正は `count` 単独でなくこの族全体を対象**
  にする。
  > **2026-08-09 修正済み（T18-1、本 PR）**: `parseOptionalNumber`/
  > `toOptionalNumberOrNull`（`apps/banto-hub/src/lib/banto/tagFormNumeric.ts`）
  > へ純関数として抽出し、`null`/`undefined`/空白のみ/非有限数をすべて
  > 「未設定」（`undefined` または `null`）に正規化するよう修正した
  > （`optNum` は削除）。単票 create/update・連続登録の数値フィールド
  > （`stringLength`/`rawLo`・`rawHi`/`engLo`・`engHi`/`thresholdH`・`Hh`・
  > `L`・`Ll`）で使用。`count.trim()` 側（TAG-P0-1 本体・連続登録の点数検証）
  > は本 PR のスコープ外で別途対応する。
  > **追記（2026-08-09、別 PR で対応済み）**: `count.trim()` 本体側も修正した。
  > 詳細は §9 TAG-P0-1 の実装メモを参照。
- **連続登録 / CSV の dry-run も偽陽性**。dry-run は `TagService::create_batch`
  のレジストリ級検証＋重複名までで、プロトコル別アドレス解析・式コンパイルを
  行わない。よって Modbus 接続配下の SLMP 形式アドレスでも「検証OK: N件登録
  できます」→登録→rebuild 失敗が無通知、と単票と同じ穴が2段階フロー側にもある。
  TAG-P0-2 の「単票・連続・CSV・運転開始が同じ全構成 preflight を使う」方針で
  吸収されるが、既存の検証ボタンが偽の安心を与える点を明示する。

### 16.5 本 PR で実施した整合修正

計画マージ（PR #91）が新規1ファイル追加のみで、既存文書との整合手当てが
先送りされていたため、本 PR で以下を実施した（H8 規約「状態矛盾を放置しない」
に対応）。

- 本書 §14 の更新対象へ `docs/improvement-plan.md` を追加。
- `docs/hub/tag-server-design.md` §4.3 に、UX-5（初版は運転中編集ロック）と
  TAG-P0-2（I1 CRUD の rebuild 失敗握り潰しの置き換え）の日付付き注記を追加。
- `docs/plan.md` のヘッダ状態行と §4c に、本計画（T14〜T18）へのリンクを追加。

残件（本 PR のスコープ外、別 docs パスで扱う）: ~~`docs/plan.md` §4c の T5 行が
「72h soak 実行」を T5-5 に帰属させている一方、本書と t5-handoff.md は
T5-4=ソークハーネス / T5-5=実機サインオフと採番している。この T5-4/T5-5 の
soak 帰属を t5-handoff.md の定義へ統一する。~~ **解消済み（2026-09-01）**:
`docs/plan.md` §4c の T5 行を t5-handoff.md の定義（T5-4=ソークハーネス実装
＝実装済み／T5-5=実機での soak 実行 + 実機最終サインオフ＝残）へ統一した。
