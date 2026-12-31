# 実装チェックリスト（毎セッション読み込み）

状態: **運用中**。[CLAUDE.md](../CLAUDE.md) から `@` インポートされ、セッション開始時とサブエージェントに必ず読み込まれる。
最終更新: 2026-12-05（§5 の `banto-tagclient` の見張りの行に、ChronoGazer の Hub 経由のつなぎが #1324 段 5 で消えたことを注記した。教訓は Sink・SCADA に残るので行は消さない）。前回: 2026-12-04（§5 の「handler の中で `await` をまたぐ副作用」の行を、banto の `serve` の層（ADR-0035）に任せる形に直した。banto#793）。前回: 2026-11-24（§1 に一括置換では引数の意味を signature で確かめさせることを追加。#1336）。前回: 2026-11-19（§2 に chronogazer のナビに閲覧公開の項目を足したら閲覧公開 E2E の許可リストにも足すことを追加。#1229）。2026-11-18（§4 に「docs のパスの一括置換から出荷済みの migration を外す」を追加。#1195）。2026-11-18（§5 に `beforeNavigate` が子から先に走り、ページの印が guard に間に合わないことを追加。#1190）。前回: 2026-11-17（§6 の spec のファイル名の順に #1164 の実例を追加）。前回: 2026-11-16（§4 に後の PR の未実装を理由にした仮の文言は後の PR で戻すことを追加。#1121 PR5 の実機確認）。同日（§6 に Auto-fix の知らせに答える前に毎回会話のコメントを読むことを追加。#1148）。前回: 2026-11-14（§6 に PR の本文を空のファイルで上書きしないこと・会話のコメントを `--paginate` で読むことを追加。#1127）。同日（§6 に積んだ PR の base を main へ付け替えてから下の PR の branch を消すことを追加。#1124）。同日（§2 にエスケープを含むリテラルの直しは差分の実際のバイトで確かめることを追加。#1124）。前回: 2026-11-12（§2 に依存の API 変更は Windows 以外の cfg の中の使用箇所も grep で当たることを追加。#1106 の sysinfo 0.40）。同日（§2 に Cargo.lock の差分を `name` 行だけで確かめない・main の lock を土台に対象だけ差し込むことを追加。#1105）。同日（§2 にコミット前に生成物が入っていないかを見ることを追加。#1099 の `.pyc`）。前回: 2026-11-10（§7 に ChronoGazer のインストーラの `PRODUCT_VERSION` をルートの版に揃えることを追加。#1086）。前回: 2026-11-09（§3 に受入スクリプトの空の観測と Hub の `/api/auth/*` の CSRF ヘッダーの 2 行を追加。#973 Hub 受入）。前回: 2026-11-07（§5 に SQLite の CHECK が NULL を通すことを追加。H2 の `hub_clock_sync`）。同日（§3 に非 silent NSIS の MessageBox の OK の ID・#32770 の同定・SCM の ImagePath のクォートの 3 行を追加。#973 lock-abort）。前回: 2026-11-06（§3 に親窓だけで待機を終えず子label/必要状態の準備を待つ確認を追加。#973 GUI probe）
2026-11-06（§5 にWindows拡張長prefix除去後の同一対象確認を追加。#1050）
2026-11-06（§6 に「head の push 前に PR 本文の対象範囲・検証欄を同期し、自動レビューが参照した本文・head を確認する」を追加。#1047）
2026-11-02（§2 に「脆弱性の対応の `cargo update -p <crate> --precise` でも無関係な依存が付け替わる。`Cargo.lock` の差分を全部読む」を追加。RUSTSEC-2026-0433、#1016）
2026-10-31（§2 に「インストーラの生成物の一致は描画後の installer.nsi で確かめる（setup.exe は再現しない）」を追加。#973 PR-3b）
2026-10-29（§2 に「クラウドのコンテナで `@banto/*` の lock を再生成しない（codeload が 403 で SSH の形になる）」を追加。波1＋banto v6.9.1）
2026-10-28（§2 に「Hub のサービスを実機で起動する前にデスクトップシェルが動いていないかを見る」を追加。S7 の準備 P-5）
2026-10-27（§2-5 に「svelte-check の失敗は環境と差分を分ける」、§5 に「保存済み設定との一致を要求・採用・表示のすべてで確かめる」、§6 に「`Closes` と `Refs` の使い分け」を追加。Codex の期間に踏んだもの）。2026-10-24（§2-7 に「embed-ui のビルドが画面の変更を拾わないことがある。`assets.rs` を `touch` する」を追加。R2b-6c）。2026-10-22（§3 に「`page.route` で保留した要求は `unroute` の前に流す」を追加。R2b-2d の E2E で後の `continue()` が "Route is already handled" で落ち、`describe.serial` のやり直しで先頭のテストまで巻き添えになった）。2026-10-22（§5 に「grep で旧い口を禁じるテストは、テストのモジュールを閉じ括弧までだけ飛ばす」を追加。R2b-2b で途中のテストのモジュールの後ろの入口を見落とした）。2026-10-21（§5 に「文の途中で future を捨てた sqlx のプールの `close()` を上限なしに `await` しない」を追加。サーバー側の `statement_timeout` の検証テストで 17 分止まった）。2026-10-21（§5 に「migration のテストは対象の版まで（`run_to(N)`）で流す」を追加。R2a-2a で `0024` のトリガを足したら、`crate::migrate` で最新まで流していた `0022` のテストの schema の一覧の比較が落ちた）
2026-10-20（§5 に「手動の時計を進めるテストは、前提を観測できるまで待つ」を追加。剪定と切り替え失敗のテストの Windows CI のフレーク）。2026-10-20（§2-7 に「手元の検証でも embed-ui の前に画面を建て直す」を追加。alpha.32 の実機の DB 複製での確認で、古い画面が埋め込まれた）。2026-10-20（§2-2 に「worktree ごとの `target` でディスクが埋まり、テストの出力が消えても終了コードは 0 に見えた」を追加）。2026-10-20（#661 の実機確認で踏んだ事故 5 件を §2・§3・§5 に追加。WebView2 の `window.url()`、release の Tauri の標準エラー出力、実機スクリプトの文字コードと `[y/N]`、GUI の画面遷移、同名の既存サービス）。2026-10-19（§2-2 の nextest の項を更新（続き: #ci-speed でテストのビルドを rust-test-build ジョブの nextest archive 1 回にまとめ、rust-test はそれを展開して実行するだけにした）: #ci-speed で CI のテストを rust ジョブから rust-test ジョブ（3 台のシャード）へ分けた。doctest は rust-test-build ジョブで archive 作成後に回す。rust ジョブは fmt / clippy のみで名前も「Rust (fmt / clippy)」に変えた）。2026-10-18（§2-3 に「共有 crate の公開 API の形を変えたら `cargo check --workspace --all-targets` で呼び出し側まで確かめる」を追加。#677 で `banto-hub-sink` の呼び出し側を見落として Windows CI がコンパイルエラーで落ちた）2026-10-17（§5 の「OPC UA 設定の有効化 PUT は初回起動に時間がかかる」を #634 に合わせて書き換えた。PUT は保存して起動を始めたらすぐ返り、起動の完了は `GET /api/opcua-status` で待つ。PUT の上限は他と同じ 10 秒に戻した）2026-10-16（§5 に「外から来た名前をパスに join する前に、Windows で別の場所を指しうるもの（`:`・予約名・末尾の `.` と空白）を断る」を追加。#626 の調査で、profile-id の `C:` が `Path::join` でドライブ相対のパスになり、昇格した `grant-profile-acl` が C: の今のフォルダを書き換えうる穴を見つけた）2026-10-16（§2 に「CI は cargo nextest で走る。プロセス内の直列化は効かないので、同時に走るとぶつかるテストは `.config/nextest.toml` の test-groups へ」を追加。CI の rust ジョブを cargo-nextest に替えたことに伴う）
2026-10-16（§2 に「新規ディレクトリ・ファイルを追加したら git add 後に ci-changes 分類テストを実行する」を追加。#632 で新設 interop/ の分類登録を忘れて changes と ci-gate が失敗した。網羅テストは git ls-files を見るため、追加ファイルをステージした後に実行する）
2026-10-16（§5 に「OPC UA 設定の有効化 PUT は起動完了を待つため長めの上限を明示する」を追加。PR #627 の Windows CI で初回起動が 10 秒を超え、起動経路には一時 RSA 鍵生成も含まれる）
2026-10-16（§2 に「Cargo の生成物は cargo/rustc/linker が動いていないことを確認してから掃除する」を追加。#201 の検証中、リンク中に `target/debug/examples` を消して欠けた object によりテストが失敗した）
2026-10-15（§5 に「ChronoGazer のシェルの終了・切り替え・復旧の判断はライフサイクルの表を通す。入り口を足したら表に行を足す」を追加。PR #608 で同じ辺りの競合の指摘が 1 件ずつ出続けた）
2026-10-15（§2 に「実機で Tauri のシェルを動かすときは試験専用の identifier でビルドする」を追加。#392 B2-4b の実機確認で、`APPDATA`・`LOCALAPPDATA` を差し替えても Tauri のデータの場所は隔離されず、オーナーの実データの場所に印を作った）
2026-10-14（§5 に「並行テストの時間切れは、書き手が終わっていないことと読み手の欠落とを分ける」を追加。#605 の CI）
2026-10-14（§5 に「`PlcConnection` の列を足すときは `RegistrySnapshot::load_connection` の SELECT も合わせる」を追加。#605）
2026-10-14（§5 に「handler の中で `await` をまたぐ副作用は接続の切断で捨てられる」を追加。#600 の全体監査 F1・F2・F4）
2026-10-13（§5 に「DB を触る背景タスクを `abort()` で止めない」を追加。ChronoGazer の保持期間の掃除。同日 #597 のレビューで「待ちを時間切れで落とすときは handle を手放さない」を追記）
2026-10-12（§5 に「反証で戻したファイルを `cp` で書き戻すと cargo が作り直さないことがある」を追加。#586）
2026-10-10（§5 に「時間切れになったテストの非同期処理は次のテストへ漏れる」を追加。#559、ChronoGazer の `setup.test.ts`）
2026-10-09（§2-7 に「`cargo test -p chronogazer-core` は `banto-serve` を embed-ui なしで作り直す」を追加）
2026-10-09（§2-8 の banto-industrial の E2E のポートに 8806（`pnpm e2e` の断線 E2E がスペックの中で起動・停止する開発用 PLC、R1-D の D-4）を足した）
2026-10-09（§2-8 の banto-hub の E2E のポートを 8799 から 8805 に直した。オーナーが 8799 を別の作業で使うため、オーナー決定）
2026-10-08（§5 に「SQLite で読み取りを挟む書き込みトランザクションは `BEGIN IMMEDIATE`」を追加。#527 のオーナーレビュー P2）
2026-10-07（§2-7/§2-8 に閲覧公開 E2E のポート 8804 を追記、#507）
2026-10-07（§2 に「`@banto/*` の git 依存を上げるとき `pnpm-lock.yaml` を手で書き換えない」を追加。#515 で lock の version が旧版のまま残った）
2026-10-05（§2-6 に「`sv migrate` は最後にルートの `pnpm run format`（= `prettier --write .`）を自動で走らせる」を追加。banto-hub の SvelteKit 3 移行で対象外の 4 ファイルが改行だけ書き換わった）
2026-10-04（§2 に「banto を上げるときの `cargo update -p banto-*` は無関係な crate を付け替える」を追加。banto v3.0.0 追従で `windows-sys`/`socket2` が降格された）
2026-09-25（§5 に「時間切れで見捨てた非同期処理の副作用は残る」を追加。#447 のオーナーレビュー）
2026-09-24（§2-8 の「E2E は同時に 1 本だけ」に「リポジトリをまたいでも」を追記。banto と banto-industrial の E2E が同じポートを使い、#234 と #429 の作業でぶつかった）
2026-09-24（relay-wright を main から外しタグ `archive/relay-wright-2026-09-24` に退避したのに合わせて §7 を更新）
2026-09-23（§2-8 に「E2E は worktree やエージェントが違っても同時に 1 本だけ」を追加（オーナー指示）。§3 に #399 の「開く遷移に `visibility` を載せると開いた直後は hidden」を追加）
2026-09-23（§2-7 に chronogazer の E2E 前の `dev_plc` example のビルドを追加。R1-C の C-4 で E2E の `webServer` が 2 つになった）
2026-09-23（§2-8 の「E2E は 1 回だけ」を「緑の確認は 1 回、反証は理由を書けば別」に直す。§5 の反証確認と構造的に衝突していた）
2026-09-21（§5 に #408 のオーナーレビューで出た 2 件を追加。読み取りと操作のキュー共有、非有限の浮動小数点）
2026-09-20（§2 に「prettier をリポジトリ全体にかけない」を追加。CRLF の作業ツリーで整形漏れと誤認しかけた）
2026-09-19（§6 をオーナーレビュー運用に更新。Copilot はクォータ上限で当面使えず、
レビューはオーナーが行う。#397 のレビューで出た 3 類型を自分の監査の観点として追加）
初版: 2026-09-17（#385 の Copilot レビュー 6 往復で繰り返し出た指摘を反映して新設。同日追記:
#387 で「失効対象の ID が同じ接続先のものか確認する」を追加 - #382 と同じ間違いの再発）

このファイルは「同じミスを二度踏まないための表」。**実際に踏んだ事故だけを載せる**（一般論は書かない）。
新しい事故を踏んだら 1 行足し、直った項目は消さずに残す（再発の検出に使う）。

---

## 1. 実装をサブエージェントに委譲する前（指示書に必ず書く）

- [ ] **同じ作業ツリーで 2 つの実装エージェントを同時に走らせない**。片方の `git checkout` がもう片方のブランチを奪い、コミットが `main` に載る事故が起きた（2026-09-17）。`isolation: "worktree"` を使うか、順番に流す。

- [ ] **別の worktree のエージェントと `CARGO_TARGET_DIR` を共有しない**。同じ crate 名を 2 つのブランチで作ると、片方で足した公開の定数が「見つからない」（E0425）になった（古い成果物が残る。#1307、2026-11-22）。共有したら、疑わしいときは触った crate のソースを `touch` して作り直す。

- [ ] **ブランチを最初に切らせる**（`git checkout main && git pull --ff-only origin main` → `git switch -c ...` → `git status -sb` で確認）。main を汚させない。
- [ ] **試験のログは、その作業だけの新しい名前に書かせ、コマンドの終了を待ってから終了コードと件数を読ませる**。受け取った側も、PR に件数を書く前にログの時刻・終了コード・件数を自分で見る。スクラッチパッドは作業をまたいで残るので、同じ名前だと開始の直後に前の作業の「全部合格」を読む（2026-12-31、#1747。3 件失敗を「7,432 件合格」と PR に書いた）。
- [ ] **入れ子のサブエージェント禁止**と明記（Agent ツールを呼ばせない）。
- [ ] **`.claude/worktrees` に入らない**と明記（メイン checkout で作業させる）。
- [ ] **検証コマンドを順序つきで全部書く**（下の §2 をそのまま貼る）。書かなかったコマンドは実行されない。
- [ ] **やらないこと**を列挙する（スコープ外の改善を勝手にやらせない）。
- [ ] **「指示に答えが無い分岐は、変更せずに選択肢と推奨を報告して止まる」**と明記。
- [ ] 報告してほしい項目（PR 番号・判断表・迷った点）を列挙する。
- [ ] **同じ文字列の一括置換（例: ユーザー名の `admin`）を任せるときは、渡す先の引数の意味を関数の signature で確かめさせる**。名前の `admin` を替えるつもりで、ロールを受ける引数（`auth_config_apply_body` の `disabled_role` など）まで替えると、`Role::from_str` の失敗から既定へ落ちる経路の試験になり、試験は緑のまま意味が変わる（#1336、Codex の P2）。
- [ ] **Hub の REST のルートを足す・消すときは `apps/banto-hub/core/tests/snapshots/routes.txt` も直させる**（`rest::tests::api_keys::routes_snapshot_matches`。名前で絞ったテストでは落ちず CI で落ちた、#816）。
- [ ] **ChronoGazer の MCP のツールの引数・説明（上限の数を含む）を変えたら、`apps/chronogazer/core/tests/snapshots/mcp_tools_list.json` を `UPDATE_MCP_TOOLS_SNAPSHOT=1` で作り直させる**（`rest::mcp_tests::mcp_tools_list_snapshot_matches`。上限を 8 → 16 にした PR で、`colorSlot` の説明だけ変えて CI で落ちた、#1244）。
- [ ] **Hub の MCP のツールの引数・説明を変えたら、`apps/banto-hub/host/tests/snapshots/mcp_tools_list.json` を `UPDATE_MCP_TOOLS_SNAPSHOT=1` で作り直させる**（`cargo test -p banto-hub-host --test mcp tools_list_snapshot`。定義は `banto-hub-core`、照合は `banto-hub-host` にあるので、core の試験だけでは落ちず CI で落ちた、#1712）。
- [ ] 難易度でモデルを選ぶ（機械的 = haiku / 標準 = sonnet / 並行・安全・横断 = opus・fable）。CLAUDE.md の分担に従う。

## 2. 検証の順序（この順番で、全部）

- [ ] Windows で同じテストを変更して再ビルドするときは、前のテスト実行が終わるまで待つ。実行中の同名の exe を上書きできず、リンク時に `LNK1104` になる（#1232 段 4c）。

- [ ] JSON に丸め前の値を保存するときは、対象クレート単独で保存・再読込後の `f64::to_bits()` の一致を確かめる。#1574 では `serde_json` の `float_roundtrip` が他のクレート経由で有効になると、単独ビルドで起きる末尾のずれを見落とす。

- [ ] Windows の並列ビルドで rustc が `no resolution for an import` の内部エラーを出したら、同じ対象を `cargo test -j 2` でも確かめる。警報サーバー I3 の `e2e_plc_sim` は、インポートを変えずに再コンパイルできた。原因は未特定。

1. [ ] **`cargo fmt --all --check`** — **一番忘れる。#385 はこれだけで CI が落ちた。**
2. [ ] `cargo test -p <触ったクレート>`
   - [ ] **CI はテストを cargo-nextest（テスト 1 件 = 1 プロセスで並列）で走らせる。rust-test-build ジョブが nextest archive を 1 回だけビルドし、rust-test ジョブがそれを 3 台のシャードで展開して `cargo-nextest nextest run --archive-file` で実行する**（2026-10-16、#ci-speed で 2026-10-19 に rust ジョブから分離しビルドを 1 回にまとめた。アーカイブはワークスペース直下へ展開する: `env!("CARGO_BIN_EXE_*")` がビルドした台の絶対パスを焼き込むため。doctest だけ並列の `rust-doctest` ジョブの `cargo test --doc`（2026-11-23 に rust-test-build から分離。シャードが待たないように、依存のキャッシュは読むだけで lib はもう 1 回ビルドする）。rust ジョブは fmt / clippy のみ）。ローカルでも `cargo nextest run` が使える。**`static LOCK: Mutex` の「同じプロセス内の直列化」はプロセスが別になるので効かない**。プロセスをまたいで共有するもの（名前付き mutex・固定ポート・固定パス）を使うテストを足したら、`.config/nextest.toml` の test-groups に入れる（洗い出した範囲と理由もそこ）。
   - [ ] **時間を見る試験が CI でだけときどき落ちたら、CPU の取り合いと決める前に、一時フォルダのディスクの待ちを測る**（`typeperf` の `Avg. Disk sec/Write` と `Current Disk Queue Length`）。`chronogazer_server` の停止の試験（上限 3 秒）は重い試験との取り合いに見えたが、CPU は 10〜15% で、Windows のランナーの C: が毎秒 400 回ほどの書き込みで頭打ちだった。単独で走らせても残り、TEMP / TMP を `runner.temp`（D:）の下の専用フォルダへ向けて直した。D: の既定の DACL には利用者本人の許可が無く、`banto-safe-root` の試験が落ちたので、DACL は利用者の Temp に合わせる（2026-12-23。計測は `.config/nextest.toml`）。
   - [ ] **worktree を分けると `target` も別になり、banto-hub-core のテストは 1 本 400MB 強 × 約 25 本で 1 つの `target` が 16GB に達する**。2 つ目の worktree で全体を回すとディスクが埋まり、`cargo test ... | grep` の出力が ENOSPC で消えたまま**パイプの終了コードは 0** に見えた（2026-10-20、グループ名の接続内一意化の作業）。走らせる前に `df -h` を見て、足りなければテストの対象を 1 本ずつビルド・実行・削除する。結果は `test result` の行が出たことで確かめ、終了コードだけで緑と読まない。
   - [ ] **容量を空けるための `target` 掃除は cargo/rustc/linker が動いていないことを確かめてから行う**。#201 の検証中、別リポジトリと共有した target の `debug/examples` をリンク中に削除し、必要な object がなくなってテストのリンクが失敗した（2026-10-16）。
3. [ ] `cargo clippy -p <触ったクレート> --all-targets -- -D warnings`
   - [ ] **共有 crate の公開 API の形（引数の型・`&self`→`&mut self`・戻り値・可視性）を変えたら、`cargo check --workspace --all-targets` で呼び出し側まで確かめる**（2026-10-18、#677）。`-p <触ったクレート>` に絞った検証は呼び出し側を見ない。`PinnedFile::read_to_end` を `&mut self` にしたとき、実装担当が「本番の呼び出し側は無い」と報告し、監査も通ったが、`banto-hub-sink` の設定の読み込みが使っていて Windows CI がコンパイルエラーで落ちた。呼び出し側の有無は報告を信じず grep と全体の check で確かめる。
   - [ ] **worktree に `node_modules` の junction（ルートの `node_modules` へ）を作ったら、`git worktree remove` の前に junction だけを外す**。2026-12-11（#1502 段 1a の後片付け）、junction を残したまま `git worktree remove` すると、junction をたどってルートの `node_modules` の中身まで消え（`.bin` も `apps/*/node_modules` も無くなり）、`pnpm install` も ENOENT で止まった。外すのは `[System.IO.Directory]::Delete(<junction>)` か `cmd /c rmdir <junction>`（`/s` を付けない）。壊れたら `node_modules` を退けて `pnpm install --frozen-lockfile`。ワークスペースのパッケージへのリンクもたどるので、**追跡しているファイルも消える**（`packages/demo-backend` の 18 ファイルが消え、段 2 の試験で `@banto-industrial/demo-backend` が解決できなくなって気づいた）。後で `git status` を見て `git checkout -- <path>` で戻す。
   - [ ] **`E0786 found invalid metadata files`（`banto_hub_core` や `test` でも）でビルドが止まったら、壊れたファイルを疑う前に `-j 4` で建て直す**。2026-12-11（#1502 段 1a）、`banto-hub-host` の試験のビルドが既定の並列度で何度も E0786 になり、`cargo clean -p banto-hub-core` でも直らず、`-j 4` で通った（並列の rustc が多すぎてメタデータを読み込めない）。
4. [ ] **`pnpm exec eslint <触った src と e2e>`** — **`pnpm --filter <app> check`（svelte-check）は ESLint を回さない。** CI には両方ある。
5. [ ] `pnpm --filter <app> check` → `pnpm --filter <app> test`
   - [ ] **svelte-check が落ちたら、環境が原因か差分が原因かを先に分ける**（同じ checkout で base を回して同じエラーが出るかを見る）。共有の node_modules が生成する tsconfig の `rootDirs` が別の checkout を指し、型検査が壊れたことがある（#886 は base でも同じ 12 エラー）。環境の失敗で確かめられなかったものは、成功とは報告せず「未確認（理由）」と書く。
   - [ ] `@banto/*` を上げた・足したら `node scripts/check-banto-optimize-deps.mjs`（`.svelte.ts` を持つパッケージが `vite.config.ts` の `optimizeDeps.exclude` から漏れていないか。漏れは `pnpm dev` だけが壊れ、build・E2E では出ない。CI の frontend-hub / frontend-chronogazer も実行、#478）
6. [ ] `pnpm exec prettier --write <編集した md/ts/svelte 全部>` → **整形後にもう一度 test と eslint**（整形が壊すことがある）
   - [ ] **`prettier --check .` をリポジトリ全体にかけない**（**`prettier --write .` は絶対にかけない**）。Windows の作業ツリーは CRLF なので、**main が CI で緑でもローカルでは 340 件の「差分あり」が出る**（CI は Linux/LF）。これを整形漏れと誤認して `--write .` を実行すると、**全ファイルの改行を書き換えた巨大な差分**になる。対象は**編集したファイルだけ**に絞る。全体を比べたいときは **`--end-of-line auto` を付ける**（2026-09-20: prettier 3.9.8 が整形結果を変えるかを調べて 340 件に当たった。**現行版で同じコマンドを回す対照**を取ったら同じ 340 件で、原因は版ではなく改行だった。**依存を上げる前後の比較は、必ず同じ条件で対照を取る**）。
   - [ ] **`npx sv migrate ...` は最後にルートの `pnpm run format`（= `prettier --write .`）を自分で走らせる**（`--no-install` でも止まらない）。2026-10-05 の banto-hub の SvelteKit 3 移行で、移行対象外の `.github/scripts/*.mjs`・`scripts/*.mjs` 4 ファイルが改行だけの差分になった。実行後は `git status --short` で対象アプリ外の変更を `git checkout --` で戻してからコミットする。
   - [ ] **新しいディレクトリやファイルを追加したら `git add` 後に `node --test .github/scripts/ci-changes.test.mjs` を実行する**。全ファイル網羅テストは `git ls-files` の一覧を判定するため、未追跡ファイルは見えず、ステージ後に初めて失敗する（#632 の `interop/opcua/`）。**workspace の crate の間に依存を足したときも**走らせる（実例のテストが本物の依存グラフで「この crate は対象に要らない」を確かめている。#1113 で banto-tags → banto-safe-root を足し、dev 依存の辺経由で #637 の実例に banto-tags が入った）。
   - [ ] **コミット前に `git status --short` と `git diff --cached --stat` で生成物（`__pycache__/`・`*.pyc` など）が入っていないかを見る**。#1099 で受入スクリプトの unit test が作った `.pyc` 2 件をサブエージェントがコミットし、監査でも見落としてそのままマージした（2026-11-12。`.gitignore` に足して取り除いた）。
   - [ ] **`\r\n` などのエスケープを含むリテラルを直したと報告されたら、差分で実際のバイトを見る（`git show <sha> | grep -n -B3 -A3 '^+$'`・`od -c`）**。#1124 で、HTTP の応答の `\r\n` が編集の道具（シェル経由の Python の置換）で本物の改行になり、ヘッダーが 1 行目で終わって Location が本文側に落ちた。試験は「エラーになる」だけを見ていたので緑のまま通り、報告も「直した」だった（2026-11-14）。
7. [ ] E2E の前に必ず: `pnpm --filter <app> build` → **`cargo build -p <bin の package> --bin <bin> --features embed-ui`**（**`--features embed-ui` を落とすと smoke が全滅する**）。bin の package は banto-hub が `banto-hub-host`（R1-7a で `banto-hub-core` から分けた）、ChronoGazer が `chronogazer-core`
   - [ ] **実機確認・手元の検証で `--features embed-ui` の exe を作るときも、先に `pnpm --filter <app> build` で画面を建て直す**。embed-ui は手元のビルド済みの画面をそのまま埋め込むので、建て直さないと古い版の画面で確かめることになる（2026-10-20、alpha.32 の DB 複製での確認で、alpha.31 の画面が設定パッケージ版 2 を「重複した name」で拒否した。`scripts/build-release.ps1` は既定で画面も建て直すので、`-SkipFrontend` を付けない通常のリリースビルドでは起きない）。
   - [ ] **画面を建て直した後の `--features embed-ui` のビルドが、画面の変更を拾わずに古い画面のまま終わることがある**（2026-10-24、R2b-6c: `pnpm --filter banto-hub build` の後の cargo のビルドが 0.84 秒で終わり、exe は古い画面のままだった）。`apps/banto-hub/core/src/assets.rs` を `touch` してから建て直し、ビルドが実際に走ったことを確かめる。
   - [ ] **`cargo test -p chronogazer-core` の後は `banto-serve` を `--features embed-ui` で建て直してから E2E**。`cargo test` は統合テストのために同じ `target/debug/banto-serve` を **embed-ui なしで**作り直す（2026-10-09、R1-D の D-4: `cargo test` の後の `pnpm e2e` が「フロントエンドが埋め込まれていません」で smoke から全滅した）
   - [ ] **chronogazer の E2E（`pnpm e2e`）は、加えて `cargo build -p chronogazer-core --example dev_plc`**（2 つ目の `webServer` = 開発用 PLC。R1-C の C-4 で追加。ビルドし忘れると `webServer` の起動で全体が落ちる）
   - [ ] **chronogazer の閲覧公開 E2E（`pnpm e2e:public-viewer`、#507）は `banto-serve` だけ**（上の chronogazer ビルドで足りる。`dev_plc` は不要。`BANTO_VIEWER_PUBLIC=1` の 2 台目をポート 8804 で起動）
   - [ ] **chronogazer のナビに `publicViewer: true` の項目を足したら、閲覧公開 E2E の許可リストにも足す**（`e2e/tests-public-viewer/public-viewer.spec.ts` の `ALLOWED` と `public-viewer-menubar.spec.ts`。リンクの数を数えているので落ちる。2026-11-19 #1229）
8. [ ] **緑の確認は 1 回だけ**（通るまで回し直さない）。**反証（修正を戻して落ちるかの確認、§5）は、理由を書けば別に回してよい**。`describe.serial` は最初の失敗で以降を skip するので、反証が複数本あると 1 回では取れない（#409 で 3 回実行した。2026-09-23 オーナー決定）。反証の実行は PR 本文に「何を戻して、どのテストが落ちたか」を書く。実行前に残プロセスが 0 で、ポートが空いていることを確認（Windows: `Get-Process <bin>` / POSIX: `pgrep -f <bin>`）。**同時に 2 つ走らせない**。**E2E は worktree やエージェントが違っても同時に 1 本だけ**（同じ固定ポートを取り合う。2026-09-23 オーナー指示）。**リポジトリをまたいでも**（banto の E2E は 8798 / 8799 / 4173、banto-industrial の E2E は 8798（chronogazer）/ 8805（banto-hub、2026-10-09 に 8799 から移した - オーナーが 8799 を別の作業で使うため）/ 8802 / 8803 / 8806（chronogazer の断線 E2E がスペックの中で起動・停止する開発用 PLC、2026-10-09）を使い、8798 が重なる。banto-industrial には閲覧公開の `pnpm e2e:public-viewer`（8804、2026-10-07 #507）もあり、`pnpm e2e` や他の E2E と同時に走らせない。2026-09-24 に #234 と #429 の作業でぶつかった）。失敗の詳細は `e2e/test-results-*/<test>/error-context.md`
9. [ ] `cargo deny check`（CI にある）
   - [ ] **banto の版を上げるときに `cargo update -p banto-core -p banto-storage -p banto-server -p banto-admin-services` を使わない**。タグを付け替えるだけのつもりでも、cargo は同時に無関係な crate を**再解決して降格する**（2026-10-04 の v3.0.0 追従で `windows-sys 0.61.2 → 0.60.2`・`socket2 0.6.4 → 0.5.10` が 10 か所以上付け替わった。#450/#465/#484 と同じ型）。`Cargo.lock` の banto 4 crate の `version`/`source`（コミット SHA はタグの `git rev-parse <tag>^{commit}`）を**手で書き換え**、`cargo metadata --locked` が通ることで確かめる。
   - [ ] **1 つの crate だけを上げる `cargo update -p <crate> --precise <版>` でも、`git diff Cargo.lock` を全部読む**。範囲で版を許す依存を cargo が選び直す（2026-11-02 の RUSTSEC-2026-0433 の対応で、`pulldown-cmark` を上げただけで `cssparser-macros` の依存が `syn 3.0.9 → 2.0.118` に変わった。`syn` の要求は `>=2,<4`）。無関係な行は手で戻し、`cargo metadata --locked` と `cargo deny check advisories` が通ることで確かめる。なお `cargo check -p prost-build` のように build 依存だけの crate を `-p` で指すと cargo がパニックする（`did not find features for`）ので、それを使うワークスペースの crate を指す。
   - [ ] **`Cargo.lock` の差分を `grep '^[-+]name'` だけで「無関係な付け替えなし」と判断しない**。版の増減は出るが、既存の package の `dependencies` の中の参照の付け替え（`"windows-sys 0.59.0"` → `"0.52.0"`、`getrandom 0.4.3` → `0.3.4` など）は `name` 行に出ない。2026-11-12 の #1105（banto-opcua v0.2.0）でこれを見落とし、Codex の P1 で直した。確実なのは、main の `Cargo.lock` を土台にして、対象の package（と新しく増えた package）の `[[package]]` 項目だけを新しい lock から差し込み、`cargo metadata --locked` と `cargo deny check` で確かめること。
   - [ ] **依存の API が変わる更新では、使用箇所を `git grep -n "<crate>::\|use <crate>"` で全部当たり、`#[cfg(not(windows))]`・`#[cfg(target_os = "linux")]` などの中にあるものも直す**。Windows のローカルの `cargo check`・clippy・nextest はそれらをコンパイルしないので、緑でも Linux の CI で落ちる。2026-11-12 の #1106（sysinfo 0.40 の `Result` 化）で、`system_info.rs` だけを直してローカルが緑になり、Linux 専用の `opcua_pki.rs` の `effective_uid()` が CI の 4 job で落ちた。
   - [ ] **`@banto/*` の git 依存を上げるとき `pnpm-lock.yaml` を手で書き換えない**（Cargo.lock と逆）。SHA・specifier だけ直すと `packages:` の `version:` が旧版のまま残り、pnpm は「lock は最新」と判断して再解決しない。ストアを再利用する `pnpm install --frozen-lockfile`（CI のキャッシュ復元・別 checkout）が `ERR_PNPM_UNEXPECTED_PKG_CONTENT_IN_STORE`（lock の 5.0.0 と実 manifest の 5.1.0 の食い違い）で落ちる。#515 のオーナーレビュー P2、2026-10-07。対処: `packages:`/`snapshots:` の `@banto/*` 項目を消してから `pnpm install --no-frozen-lockfile` で再生成し、各 `version:` が取得元の実 `package.json` と一致することを確認する。
   - [ ] **クラウドのコンテナで上の再生成をしない**。`codeload.github.com` が 403 を返すので、pnpm は `@banto/*` を `git+https://git@github.com:tyaro/banto.git`（`repo: git@github.com:...`、SSH）の形で解き直し、lock の形式ごと変わる（2026-10-29、波1＋banto v6.9.1）。そこでは codeload の形のまま SHA・specifier・`version:` の 3 つを**そろえて**書き換え、`version:` はタグの実 `package.json`（`git fetch --depth 1 <repo> <sha>` で読む）と一致させる。`grep -c 'git+https://git@' pnpm-lock.yaml` が 0 であることを確かめる。
10. [ ] **push したら、その head に対して CI の run が実際に起動したか確認する**（`gh run list --branch <branch> --limit 5`）。**PR がコンフリクトしていると GitHub はマージ ref を作れず、`on: pull_request` の CI / Supply Chain は起動しない**（Copilot のレビューは別イベントなので走り続け、気付きにくい）。起動していなければ `gh pr view <n> --json mergeable` を疑い、main を取り込んで解決する。**ローカルで緑でも、CI が走っていなければ緑ではない。**
11. [ ] **実機で Tauri のシェル（`src-tauri`）を動かす確認は、試験専用の identifier でビルドし、`CHRONOGAZER_ROOT` を作業用のフォルダに向ける**。`APPDATA`・`LOCALAPPDATA` の環境変数を差し替えても、Tauri の `app_local_data_dir()`・`app_data_dir()`・WebView2 のデータは Windows の既知のフォルダの API で解決されるので**隔離されない**（2026-10-15、#392 B2-4b の実機確認: 試験が旧データの案内の既読の印をオーナーの実際の `%LOCALAPPDATA%\dev.tyaro.chronogazer` に作った。オーナー許可で削除済み）。identifier はビルド時に `TAURI_CONFIG='{"identifier":"com.bantoworks.chronogazer.<試験名>"}'` で上書きする（#585 の A2 の実機確認と同じ）。終わったら試験用の identifier のフォルダ（`%APPDATA%`・`%LOCALAPPDATA%` の下）と作業用のルートを消す。
    - [ ] **Tauri のシェルを `cargo build` で直にリリースビルドするときは `--features tauri/custom-protocol` を付ける**（`cargo tauri build` は自分で付ける）。無いと tauri は開発のビルドとみなし、窓が同梱の UI ではなく `devUrl` を開く。#972 の `build-release-chronogazer.ps1` で落としかけた（Codex の指摘）。
12. [ ] **実機を確かめる前に、同じサービス名の本物がすでに入っていないかを見る**（`sc query <名前>`・`sc qc <名前>`）。入っていれば、止める・外す手順と戻し方を先に決めてから進める。作業用のルートに `service-install` すると、同じ名前の本物のサービスを上書きしうる（#661 の実機確認）。
13. [ ] **Hub のサービスを実機で起動する前に、デスクトップシェル（`banto-hub-shell.exe`）が動いていないかを見る**。インストーラの後にシェルが自動で起動し、`default` の profile のロックを握る。するとサービスはログを書かずに終了コード 2（`HUB_EXIT_PROFILE_LOCK_HELD`）で止まり、イベント 7024 の文面は「指定されたファイルが見つかりません」で原因を表さない。シェルをトレイから終了してから起動する（S7 の準備 P-5）。
14. [ ] **インストーラ（tauri-bundler/NSIS）の生成物が「変わらない」ことは、`<対象ディレクトリ>/nsis/x64/installer.nsi`（handlebars を描画した後の NSIS ソース。フックの一時パスと絶対パスだけ正規化して比べる）と、`!include` されるフックの git の差分で確かめる**。`*-setup.exe` の SHA-256 は同じソースから続けて 2 回作っても一致しないので比べない。また tauri-bundler は最初の実行で main の exe（`__TAURI_BUNDLE_TYPE`）を書き換えるので、1 回目と 2 回目で入力の exe も違う（#973 PR-3b で ChronoGazer の生成物の一致を確かめたときに踏んだ）。

## 3. E2E の罠（全部踏んだ）

- [ ] **MB_OK の MessageBox の OK ボタンの control ID は IDCANCEL（2）**。`WM_COMMAND(IDOK)` を送っても閉じない。子の Button を選び、`GetDlgCtrlID` で取った ID と hwnd を付けた BN_CLICKED で押す（#973 lock-abort、2026-11-07）。
- [ ] **`#32770` は MessageBox も NSIS の主窓も同じ class**（title も `Caption` が同じ）。pid・owner（`GetWindow(GW_OWNER)` 非 0）・子 Static の文面で同定する。非 silent の `.onInstFailed` は、失敗頁の主窓を閉じたときに呼ばれる（#973 lock-abort、2026-11-07）。
- [ ] **windows-service crate は空白の無い exe のパスをクォートせずに SCM へ登録する**。ImagePath の照合は、クォートありとなしの両方の形を受け付ける（#973 lock-abort、2026-11-07）。
- [ ] **親HWNDがvisibleになっただけで待機を終えず、子labelなど必要状態が揃うまで上限付きで待つ**。GUI probeで親窓が子labelより先に観測され、直後の子列挙が空になった（#973、2026-11-06）。
- [ ] **受入スクリプトの観測が空のとき、「期待と違わない」として通さない**。`Get-Acl`・`icacls`・`sc sdshow` の失敗や空の出力は例外にする。空のままだと「Administrators でない」「変わっていない」という誤った判定になる（#973 Hub 受入、#1084）。
- [ ] **Hub の `/api/auth/*` は CSRF のミドルウェアの内側にあり、GET・POST とも `X-Banto-Client` ヘッダーが要る**。受入スクリプトや curl で叩くときは付ける（#973 Hub 受入、#1084）。

- [ ] **banto の部品の DOM をクラスで数える・読むセレクタは、banto を上げると壊れる**。v7.0.0 の `@banto/charts` は文字サイズを測る隠しの `<text data-banto-font-probe>`（中身は `'0'`）を目盛と同じ `y-tick` のクラスで足すので、`text.y-tick` が `"0"` を拾った。`:not([data-banto-font-probe])` で外す。banto を上げる PR では E2E の結果を必ず見る（#1103、2026-11-12）。
- [ ] `BantoGrid` は行を仮想化していて **CI の描画窓は 20 行**。行を名前でクリックする前に検索ボックスかツリーで絞る。
- [ ] フィクスチャは `beforeAll` の先頭と `afterAll` の両方で掃除する（banto-hub は `banto-hub-fixture-cleanup.ts` の `cleanupFixtures`）。
- [ ] **スペックのファイル名は辞書順が実行順**。初回セットアップを行う `*smoke*` より後に来る名前にする（`workers: 1` / `fullyParallel: false`）。`m` は `s` より前に並ぶ: 2026-11-17 の #1164 で `banto-hub-menubar.spec.ts` が smoke より先に初回セットアップを済ませ、smoke が落ちた（spec のコメントは「smoke より後」と書いていた。名前を付けたら `ls` で並びを見る）。
- [ ] 狭幅の検証は `400x800`（ツリー退避）と `880x800`（ペインが出る狭幅）を使い分ける。
- [ ] **spec を別のページへ移すと、その spec が残す利用者ごとの保存（ドックの配置など）も移った先のページのものになり、後の spec に効く**。`afterAll` で消す。`/tags` の表の行は `getByRole('row')` だとログのパネルの行にも当たるので `[role="row"].row` で取る（#1255、`/monitor` の吸収で 3 本が CI で落ちた）。
- [ ] **E2E だけ落ちるときは実装のバグを疑う**（過去 2 回とも実バグだった）。テストを緩めない。
- [ ] **CI でだけ落ちるフレークは、まず失敗時のアーティファクト（`error-context.md` の DOM・`test-failed-1.png`・trace）で「落ちた瞬間の状態」を見る**。#399 は「共有 page の幅の戻し忘れ」と見立てられていたが、trace のビューポートは 400x800 のままで、実際は**製品のバグ**だった: サイドバーの `visibility` を**開く側でも** 0.2s 遷移させていたため、開いてから最初のアニメーションフレームが進むまで計算値が `hidden` のままになり、Esc の層判定（`escLayering.ts`）がサイドバーを見落とした。遅いランナーでしか踏まず、ローカルのキー入力では 20/20 通る。**開く遷移に `visibility` を載せない**（閉じる側だけ）。再現は「クリック → DOM 反映 → キー」を `page.evaluate` の 1 タスク内で行うと決定的に取れる（テスト 31b）。
- [ ] **REST の形を変えて E2E を一括で書き換えるときは、spec がどのアプリを叩くかを Playwright の設定（`e2e/*.playwright.config.ts` の `testDir` と起動するサーバー）で確かめる**。`/api/plc-connections` のような同じパスは ChronoGazer にもあり、`e2e/tests-public-viewer/` は ChronoGazer の REST（平らな形のまま）だった。パスの grep だけで対象を決めて書き換え、422 で落ちた（2026-10-24、#813）。
- [ ] **`page.route` で保留した要求は、`page.unroute` の前に `route.continue()` で流す**。`unroute` は保留中の要求を自分で処理するので、後から `continue()` すると `Route is already handled!` で落ちる。`describe.serial` の組では 1 本の失敗で組ごと最初からやり直すため、`beforeAll` の作成が名前の重複で断られ、先頭のテストまで赤に見える（2026-10-22、R2b-2d の 2.7）。
- [ ] **`describe.serial` の spec は、保存の PUT/POST の応答を `page.waitForResponse` で待ってから reload へ進み、作るデータの名前は実行ごとに一意にする**。入力欄の値だけ確かめて reload すると PUT が `ERR_ABORTED` になり保存前の値が返る。固定名だと serial の再試行（最初からやり直し・DB はそのまま）で同名が残り 422 になり、右ペインが閉じずに落ちる（tags.spec.ts、#1195 の CI、2026-11-18）。
- [ ] **実機確認のスクリプトで、外部の exe の出力は `[Console]::OutputEncoding` を UTF-8 にしてから読む**（Rust の exe は UTF-8 で出すが、PowerShell は既定のコードページで読んで文字化けし、文言の判定が外れる）。`[y/N]` を出すコマンドは標準入力で答えを渡す（渡さないと待ち続ける）。判定の NG は、製品の不具合とスクリプトの誤りを分けてから数える（#661 の 1 回目は 4 件が文字化けだった）。
- [ ] **broker の応答の後の再接続を待つ試験は、操作の前に `status_watch()` を取って `borrow_and_update()` し、`changed()` を待ってから `Connected` を待つ**。broker は応答を返した後で状態を `Reconnecting` にするので、「`Connected` を待つ」だけでは古い値で素通りし、次の書き込みが「現在未接続」で断られる（`frame_write.rs`、混んだときだけ失敗、2026-12-27）。
- [ ] **短い周期の収集を使う試験は、イベントの並びを比べるときに評価不能の知らせを考える**。100 ms 周期では PC が 250 ms 以上滞ると Hub の品質が stale になり、決まりどおり `unavailableStarted` / `unavailableEnded` が挟まる。順を比べる所ではこの 2 種類だけを除き、ほかの種類は残す（`e2e_plc_sim.rs`、2026-12-27）。

## 4. docs の同期（PR で docs を触ったら）

- [ ] 触った文書の冒頭 **`状態:` 行**と、あれば **`最終更新:`** を更新する。
- [ ] **`最終検証日(コード照合)` は進めない**（本文をコードと突き合わせた日であり、決定を書いただけでは進まない。#384 で 2 回指摘されたが理由を書いて却下した）。
- [ ] **決定を書いたら、同じ文書の中の表・分類も直す**（#384: §7 に追記しただけで移行表が `v2 候補` のまま矛盾）。
- [ ] **他の文書からの参照日**も直す（#384: plan.md の「README.md は 2026-09-06 更新」が古くなった）。
- [ ] 「現状ひとめ」に書くときは **方針決定なのか実装済みなのかを明示**する（#384: 3ドライバ構成が実装済みに読めた）。
- [ ] 索引（docs/README.md の表）の該当行も直す。
- [ ] **凍結・保留を決めたら、運用ガイドの「今後 ○○ も」という予告を消す**（#384: banto-hub-operations.md が凍結した relay-wright を案内し続けていた）。
- [ ] **docs のパスの一括置換から、出荷済みの migration（`*.sql`）を外す**。sqlx はコメントを含む SQL 全体を checksum にするので、コメントの 1 文字の変更でも既存の DB が `VersionMismatch` で起動しなくなる。空の DB から作るテストでは見つからない（#1195: docs のフォルダ分けで 18 本のコメントを書き換え、Codex の P1 で戻した。古いパスはそのまま残す）。
- [ ] **後の PR の未実装を理由にした仮の文言（画面・ダイアログ・ログ）は、その後の PR で必ず戻す**。設計書に「PR○ 完了後は〜」の注記があれば、後の PR の指示書に「この文言を戻す」を書く（#1121: PR3 のトレイの作り直しが、PR4 の自動の読み直しの前提で「ChronoGazer 側で新しい証明書を取得し接続設定を更新」と出し、PR4 の後も残って PR5 の実機確認で見つかった。URL から証明書を取って pin にする誤った操作を誘いかねなかった）。
- [ ] **API の口（パス・応答の形）を変えた PR は、デモの模擬（`apps/<app>/src/lib/demo/`）の応答も同じ PR で直す**（[docs/demo-pages-design.md](demo-pages-design.md) §3.6。模擬に無い口は 501 になり、デモだけが黙って壊れる）。

## 5. 設計の規律（レビューで繰り返し出た指摘）

- [ ] 自動出力は保存先が同一視する名前（例 `Ａ` と `ａ`）と、重複回避した名前の再衝突を試す。再試行待ちは稼働中と再起動時の時計の巻き戻しを試す（#1577）。

- [ ] ChronoGazer の共通の DB 移行を追加したら、通常・共通認証参加の両フォルダと `core/src/db.rs` の新規・既存 DB の移行履歴の期待値を確認する（#1232 段 5）。

- [ ] **確認後に再集計して保存するときは、了承した対象が一致するか照合する**。定義や保存版が同じでも、元データの訂正で「記録なし」の欄が入れ替わる。確認時の対象と違えば保存を止め、再確認を求める（#1576）。

- [ ] **復元を拒否したときに元の DB と付随ファイルが変わらないことを確かめる**。SQLite は読み取り専用でも WAL を読むときに `-shm` を作成・更新する。WAL が残る場合は保護した写しを使い、`-shm` の有無の両方で検査する。

- [ ] **Hub の排他ロックを取るテストは、プロセス ID と試験名を含む専用プロファイルを使う**。Windows の名前付き mutex は一時ディレクトリを分けても `default` で稼働中のサービスと競合する。HTTP の応答と照合にも同じプロファイルを使う。

- [ ] **SQLite の CHECK は NULL を偽と見なさない（NULL は通る）**。`hour BETWEEN 0 AND 23` だけでは `hour` が NULL の行が入る。必須にしたい列は `IS NOT NULL` を CHECK に書くか `NOT NULL` にし、NULL を入れて断られることを試験で確かめる（H2 の `hub_clock_sync`、2026-11-07。試験で初めて分かった）。

- [ ] **Windowsの拡張長prefixを外したら、通常表記で再解決して同じ対象に戻ることを確認する**。`app.` → `app` で別ファイルになり、`is_file` だけでは拒否できなかった（#1050、2026-11-06）。

- [ ] **エラーを「空」に潰さない**。「0 件でした」と「読めませんでした」を別の状態にする（#332 の 6 状態）。
- [ ] **1 件の事故で全体を止めない**。選んだタグの 1 つが消えた・名前が使えないなら、**それを一覧に出して残りは動かす**（#385 で 3 回出た）。
- [ ] **状態を別軸に保つ**。下位の失敗（購読）で上位の状態（接続の 6 状態）を書き換えない。ただし**ユーザーの導線は合流させる**（認証エラーなら手動キー入力に辿り着けること）。
- [ ] **「自動で再試行します」と書いたら、本当に再試行する経路があるか確かめる**（#385: 終端状態が再試行対象から漏れていて文言が嘘になった）。
- [ ] **「起こす条件」と「実際にやる条件」を 1 つの述語にする**（#385: `needs_retry` は起こすのに `must_restart...` が張り直さず空振り）。別々に状態を列挙しない。
- [ ] **判断は純関数に出して、状態の総当たりを表でテストする**（モックの足場が重い経路ほど効く）。
- [ ] **ChronoGazer のシェルの終了・切り替え・復旧の判断は、ライフサイクルの表（`apps/chronogazer/src-tauri/src/lifecycle.rs` の `step`）を通す。入り口を足したら表に行を足す**（`Event` に 1 つ・`step` に判断・テストの `transition_table` に全列の期待値を書き下した行・`all_events` に 1 つ）。入り口の側でその場で別の印を読んで確かめ直さない。PR #608 では判断が `QuitGate`・`ShellGate`・`RecoveryGate`・待ちの上限・`RunEvent::Exit` の扱いに散っていて、入り口を足すたびに確かめ方を書き直し、終了 × 移り変わり × 復旧の競合の指摘が 1 件ずつ出続けた（2026-10-15 オーナー決定で 1 つの状態機械に畳んだ）。
- [ ] **ロック順序を一方向に固定**し、doc に書く（#385: 操作ロック → 購読ロック。読み取り専用のポーリング経路はロックを取らない）。
- [ ] **バックグラウンドの見張り・ポーリングを足したら、次を必ず設計する**: 二重起動の防止 / 停止条件（親が落ちたら止まる）/ 停止と再開の競合 / **無駄撃ちの抑制**（変わりようのない安定状態で外部を叩かない）/ **飛行中の応答が新しい状態を巻き戻さない**こと。
- [ ] **見張りの「放置してよい状態」を状態名だけで決めない**。下位ライブラリは同じ状態名に別々の意味を載せる（`banto-tagclient` の `Reconnecting` は「transport の backoff 中」と「**要求セットが catalog と食い違ったまま**待ち続けている」の両方）。**分類（`last_error`）まで見る**。#383 実機: タグを 1 つ消したら購読全体が二度と戻らなくなった（当時の ChronoGazer の Hub 経由のつなぎは 2026-12-05 の #1324 段 5 で消えた。この教訓は `banto-tagclient` を使う Sink・SCADA に残る）。
- [ ] **非同期の書き戻しは、途中で割り込まれても消えないか**を確かめる（#385: 見張りの `hydrate` が未 flush の変更を握り潰した）。
- [ ] **平文の資格情報は、それを持つ層の外に出さない**（`SecretApiKey` より外へ `String` を返す口を作らない）。
- [ ] **書いた分岐が実際に到達するか確かめる**（#385: キー不在用の理由を書いたが、上流の `refresh_catalog()` が先に `AuthFailed` を返すため本番では一度も表示されなかった）。エラーの分類を足したら、**その分類が返る経路を 1 つ挙げられること**。
- [ ] **読み取りと操作で同じキューを共有しない**。読み取りに待ち時間の上限を掛けても**キュー内の要求数は減らない**ので、閲覧（viewer）のポーリングが操作（editor）の受付を塞ぐ（#408。C-2 の「投入に上限」と C-3a の「読み取りに上限」が結合して生まれた）。枠が空くのは**処理側が取り出したとき**だけにする。
- [ ] **時間切れで見捨てた非同期処理の副作用は残る**。`Promise.race` で上限を掛けても元の要求は続き、遅れて届いた応答の副作用（`AuthProvider.check()` は `401` で**その時点の**トークンを消す）は起きる。見捨てる処理は**副作用を持たない形**にし（読むだけの照合を自分で呼ぶ）、**その処理の中で `await` する要求すべてに**同じ `AbortSignal` を渡して止め（再レビューで、先に呼ぶ `/api/local-admin/status` に渡し忘れて、応答しない要求が確認のたびに積み重なった。テストで取得関数を丸ごと差し替えていたので見えなかった。本物の HTTP ヘルパーを通して `signal.aborted` を確かめる）、開始時の前提（トークン）が変わっていたら結果を使わない。#445（PR #447 のオーナーレビュー）: 遅れた `401` でトークンだけが消え、ログイン画面へ移らずに待ち続ける・ログインし直した新しいトークンまで消す、の 2 つ。
- [ ] **DB を触る背景タスクを `abort()` で止めない**。sqlx の `pool.acquire()` が新しい接続を開いている途中で future を落とすと、その接続は pool の外で生き残り（`Pool::close()` は待たない）、後で `sqlite3_close` が WAL を本体へ書き戻す。止めるのは合図で、DB 操作の途中では止めず、終わりを待つ。**待ちを時間切れで落とすときは `JoinHandle` を取り出して手放さない**（`&mut` で待ち、終わりが取れるまで持ち主に残す。取り出した handle を `timeout` ごと落とすとタスクが切り離され、もう一度の終了が掃除の途中でも「止まった」と素通りする。#597 の Codex レビュー P2）。2026-10-13、`startup_recovery` のテストで、終了の後に退けた DB の中身が SQLite に戻っていた（負荷時だけ。ChronoGazer の保持期間の掃除を終了で abort していた。`banto_historian::retention` の「止め方」）。
- [ ] **文の途中で future を捨てた sqlx のプールの `close()` を、テストでも本体でも上限なしに `await` しない**。捨てた文の接続は返却時に文の終わりを待つので、`close()` はサーバーが文を終えるまで戻らない（`statement_timeout` が無ければ文の長さだけ）。並行で流したテストでは、文が消えた後も戻らず 17 分止まったことがある（`statement_timeout` の検証テスト、2026-10-21）。サーバー側の結果は `pg_stat_activity` で見て、`close()` は裏で走らせるか上限を付ける。
- [ ] **handler の中で `await` をまたぐ副作用は、接続の切断で捨てられる**（hyper 1.x は応答を待つ間に相手の FIN を読むと、service の future を捨てる。`half_close: false`）。完結させたい後処理（listener の入れ替え・保存・失効・監査）を持つ書き込み（POST・PUT・PATCH・DELETE）は、**banto の `BoundServer::serve` を通せば一番外の層（`detach_writes`、ADR-0035）が別のタスクに切り離して最後まで走らせる**（panic は `500`）。`axum::serve` に直に渡す・`oneshot` で動かすと層は掛からないので、書き込みの口を公開する listener は必ず banto の `serve` を通す。#600 の全体監査（2026-10-14）: `PUT /api/settings/server` が古い LAN の listener を止めた後に切られると、slot が空のまま保存値は「公開」・監査の行も無く、setup の後の失効も飛びえた（当時は自前の `chronogazer_core::local_grant::run_detached` で切り離した。banto v11.1.0 の層に置き換えて 2026-12-04 に外した、[tyaro/banto#793](https://github.com/tyaro/banto/issues/793)）。テストは「lock を外から持って処理を決定的に止める → 書き込み側を閉じる → 応答なしで閉じられたのを確かめる → lock を放す → 結果を上限つきで待つ」の形にすると時間に頼らない。
- [ ] **時間切れになったテストの非同期処理は、次のテストへ漏れる**。vitest はテストを時間切れで失敗にしても、その中の `await`（`vi.resetModules()` 後の動的 `import`、偽のタイマーで予約した再試行）を止めない。負荷で動的 `import` が 5 秒を超えると、1 件目が時間切れになり、残った再試行が 2 件目の呼び出し回数を狂わせて連鎖で落ちる（全体実行のときだけ落ち、単独では通る）。動的 `import` するテストは `beforeAll` で一度温めて猶予を延ばし、`afterEach` で記録した `import` の決着を待ってからタイマーを消す。**「全体実行でだけ落ちる＝負荷のせい」と決めつけず、前のテストからの漏れを疑う**（#559。#554・#555 の作業で 2 回見て「負荷による一時的な失敗」と片付けていた）。
- [ ] **生の TCP で HTTP を送るテストは、ヘッダーと本文を 1 回の `write_all` で送る**。分けて送ると、本文を読まずに断る応答（401・403）の後、サーバーが閉じてから本文が届き、RST で応答ごと失われる（CI で 1 回だけ Os 10053）。確かめるときは、同じ要求を数千回繰り返す（直す前は数十回で 10054）。本文が大きいときは送りながら読む（`definitions.rs`）。
- [ ] **製品の短い時間の上限に当たるテストは、上限の応答だけをやり直す**。ワード列の読み書きは、受付から 100 ms 以内に始められないと `word_block_busy` を返す仕様で、PC の負荷が高いとテストの準備だけで超える。期待値や製品の上限は緩めず、その応答だけをやり直し、送った数と監査は毎回確かめる。やり直すと検証の意味が無くなるテストには使わない（2026-12-25、`rest/tests/word_range.rs`）
- [ ] **手動の時計を進めるテストは、「進める前に溜まっているはずの行」を固定の sleep で当てにせず、観測できる前提を上限つきで待つ**。`prune_while_running_keeps_the_file_held_by_a_failed_rotation` は、トリガーを付けた後に最初の標本が溜まる前に時計を進めると、切り替えの flush が空振りで成功して 1 日目のファイルが閉じられ、剪定が自前の接続の掴むファイルを消そうとして Windows CI で os error 32 になった（フレーク、再実行で通った）。`TsWriter::flush` が失敗するまで（= 失敗する行を持つまで）待ってから進める。
- [ ] **旧い要求を棄却するだけでは、未保存の変更の後の新しい要求が保存前の結果を再表示する**。診断のような保存済み設定に結び付いた結果は、**要求を出すとき・応答を採用するとき・表示するときのすべてで、保存済み設定と一致するか**を確かめる（[#886 の記録](https://github.com/tyaro/banto-industrial/pull/886#issuecomment-6440379658)）。
- [ ] **非有限の浮動小数点（NaN・±∞）は JSON で `null` になる**。品質フラグと食い違うので、**公開する形へ変換するときに正規化する**（#408）。
- [ ] **SQLite で、書き込みの前に読み取りを挟むトランザクションは `begin_with("BEGIN IMMEDIATE")` で始める**。素の `begin()`（`BEGIN DEFERRED`）は、読み取りでスナップショットを張った後に別の接続が書き込みを確定すると、WAL では書き込みが待たずに `SQLITE_BUSY_SNAPSHOT`（"database is locked"）で失敗し、REST は 500 になる。`busy_timeout` を長くしても効かない。別の行への書き込みでも起こる（#527 のオーナーレビュー P2、2026-10-08。理由の詳細は `apps/banto-hub/core/src/sink/service.rs` のモジュール doc、未対応の箇所は #528）。回帰テストはファイルの DB で接続を 2 つ開き、片方が書き込みを持ったままもう片方を始める形にすると決定的に落とせる。
- [ ] 回帰テストを書いたら、**直した箇所を戻すと本当に落ちるか**を 1 回確かめる（E2E での反証は §2-8 の「緑の確認」の回数に数えない）。
  - [ ] **反証の書き換え・書き戻しの後は、触ったファイルを `touch` してから cargo を回す**。退避した元のファイルを `cp` で書き戻した直後の `cargo test` が、作り直さずに**反証の版のまま**テストを走らせたことがある（#586: 書き戻した後も同じテストが落ち続け、`touch` してから回すと通った。原因は特定していない。cargo は更新時刻で作り直しを判断するので、その周辺と見ている）。逆向きに起きると「戻しても落ちない（= 反証にならない）」と誤読する。
- [ ] **キー・トークン・ID の失効や再利用は、必ず「同じ接続先のものか」を確かめてから**。連番 ID は接続先ごとに独立なので、別の接続先へ投げると無関係な第三者のものを失効させる。**#382（製品）と #387（確認ハーネス）で同じ間違いを 2 回した。**
- [ ] **`PlcConnection` に列を足すときは、`banto-tags` の `COLUMNS` だけでなく `banto-collect` の `RegistrySnapshot::load_connection` の SELECT も合わせる**。`FromRow` は名前で列を引くので、テーブルに列があっても SELECT から落とすと、preflight が「no column found for name」で 422 になる（#605。`load()` はサービス経由なので通り、トランザクション内の `load_connection` だけが落ち、hub の REST テストが 58 件落ちた）。
- [ ] **migration の適用テストは、対象の migration の版まで（`Migrator::run_to(N)`、または実ファイルの `include_str!`）で流す**。`crate::migrate`（最新まで）で流すと、後の migration が足した索引・トリガが schema の一覧（`sqlite_master`）の比較に混ざって落ちる（R2a-2a: `0024` のトリガで `migration_0022_*` が落ちた）。**`plc_connections`・`collection_groups`・`tags` を作り直す migration は、`0020`・`0024` のトリガを先に外して行を戻した後に作り直し、`sqlite_sequence` を引き継ぐ**（`0022`・`0023` の header。落とすと `ingest:#{id}` のキーが別の接続に通る、ingest-design §5.1）。
- [ ] **並行テストの時間切れは、書き手が終わっていないことと読み手の欠落とを分ける**。`banto-tsquery` の `concurrent_reads_during_writes_never_corrupt_or_error` は、読み手が壊れていなくても 50 flush が 10 秒に収まらないと「46 件で打ち切り」になる（windows-latest、#605 の CI run 38620658017）。上限はハング用にし、書き手が終わったあとの読みで全件が見えることを確かめる。
- [ ] **外から来た名前（profile-id など）をパスに join する前に、Windows で別の場所を指しうるものを断る**。Windows の `Path::join` は**ドライブの接頭辞を持つ要素（`C:`・`x:y`）で前を捨てる**ので、`root.join("profiles").join("C:")` は `C:`（C: の今のフォルダ = ドライブ相対）になる。`/`・`\`・`..` を断るだけでは足りない。`:`（代替データストリームも）・予約デバイス名（`NUL`・`COM1`、`nul.txt` も）・末尾の `.` と空白（Win32 の正規化で落ちる）も断り、昇格の境界では許可リスト（英数字・`_`・`-`）にする（#626、2026-10-16: `grant-profile-acl <user> C:` が昇格したプロセスの C: の今のフォルダを再帰で書き換えうる経路だった。`profile_paths::validate_profile_id`・`profile_grant::validate_strict_profile_id`）。
- [ ] **OPC UA の listener の起動は時間がかかる場合がある（初回 10 秒超）。起動の完了は `GET /api/opcua-status` で待つ**。`opcua_admin_settings_round_trip_and_reconfigure_listener` は Windows CI で初回 listener 起動が 10 秒を超えた（PR #627、run 38871877894）。起動経路には一時 RSA 鍵生成も含まれるが、タイムアウトの直接原因と確定したわけではない。#634（2026-10-17）で `PUT /api/opcua-settings` は保存して起動を始めたらすぐ返る形にしたので、**PUT の上限は他と同じ 10 秒**にし、起動済み（`running`）を状態の API のポーリングで待つ。その待ちにだけ長めの有限上限（60 秒、ハング検出用）を与え、`failed` なら理由を出して落とす。PUT の 200 を「listener が待ち受けている」と読まない（interop の `smoke.py` も同じ）。
- [ ] **WebSocket をサーバーから閉じるときは、close フレームを送り終えるまで送信のタスクを終わらせず、相手の close（か上限の時間）まで受信を読み捨ててからソケットを落とす**。読んでいないデータが受信バッファに残ったまま閉じると FIN ではなく RST になり、Windows のクライアントは届いていた close フレームを捨てる（#759 の 1009・1013 のテストが Windows の CI だけで落ちた。データの送信口を先に落とすと、空のキューで writer が抜けて close を送れない競合もあった）。
- [ ] **複数の worktree で同時にビルド・テストするときは、`CARGO_TARGET_DIR` を worktree ごとに分ける**。同じ target を共有すると成果物の名前が同じなので、別の worktree のソースで作ったテストのバイナリが走り、スナップショットの更新が別の worktree に書き込まれた（R2a-2e と R2a-2d の並行作業）。片方の掃除（`incremental` の削除）でもう片方のビルドも壊れる。
- [ ] **配布物（`scripts/build-release*.ps1`）は、その checkout 専用の `target-release` で作る（共有の `target` では作らない）**。cargo は自分のソースが変わっていなければ `target/release/<bin>.exe` を作り直さないので、別の worktree が同じ target に置いた exe がそのままインストーラに入る（2026-10-31、B3-5: 12:08 の別ブランチの `chronogazer-elev.exe` が入り、新規インストールの `service-install` が終了コード 2 で止まった）。exe を消す・`touch` する・時刻を見るだけでは足りない（ビルドと梱包の間に別の worktree が上書きできるし、時刻では出どころを証明できない）。2 本のスクリプトは常に `target-release`（これらのスクリプトだけが使う。worktree が `CARGO_TARGET_DIR` に向ける共有の `target` ではない）に作り、継承した `CARGO_TARGET_DIR` は警告して無視する。最初の 1 回はフルビルド。
- [ ] **Tauri（WebView2）の `setup` の中の `window.url()` は、最初の読み込みが確定する前だと `about:blank` を返す**。戻り先の URL として覚えると、後でそこへ移ったときに窓が真っ黒になる。URL は窓の設定（`useHttpsScheme` など）から組み立てるか、読み込み完了で覚え、`about:blank` は覚えない（#661 661-5、#706 e7bf3478）。
- [ ] **release の Tauri は `windows_subsystem = "windows"` で標準エラー出力が見えない**。`eprintln!` だけの失敗は release で消える。画面の更新・見張り・復旧の失敗は、プロファイルのログのファイルにも残す（#706 の `report_shell_error`）。
- [ ] **Tauri のプラグインを足す・上げるときは、init script が画面の標準の関数を差し替えないかを見る**（プラグインの `src/init-iife.js` と `js_init_script`）。`tauri-plugin-dialog` は登録しただけで `window.confirm` を Promise を返す関数に替え、同期の `if (!window.confirm(...)) return;` が常に通って、削除・未保存の破棄などが確認なしで実行された（ChronoGazer の #585 から v0.3.0-alpha.9 まで、2026-12-23 に #1628 の受入で発見）。ブラウザの E2E では見つからないので、デスクトップの本物の窓で、確認が出ること・取り消しで何も起きないことを確かめる。dialog の登録は `banto_desktop_tray::register_dialog` だけを使う。
- [ ] WebView2 の接続先を制限するときは、遷移の取消や HTTP 要求数だけでなく、禁止先で TCP 接続も数える。先行接続を含めて実窓で確認する（#1585、`lan_smoke`）。
- [ ] **GUI の画面遷移（`navigate`・窓の URL の切り替え）は、モックや偽の部品で全部通っても実機でしか分からなかった**。画面を変える経路は、実機で「止める・外から状態を変える・戻る」を一巡させる（#661 661-5 は単体テスト全緑・レビュー多数でも、サービス停止で窓が真っ黒だった）。
- [ ] **ソースを grep して「旧い口を使っていない」を固定するテストは、テストのコードを飛ばす範囲を「ファイルの末尾まで」と決めつけない**（2026-10-22、R2b-2b）。`registry_entrances.rs` は最初の `#[cfg(test)] mod … {` で走査をやめていたので、`write_path.rs` の途中のテストのモジュールの後ろにある本番の `TagService::new(` 3 か所が見えず、テストは緑のまま入口を取りこぼした。飛ばすのはそのモジュールの閉じ括弧までにし、途中のモジュールの後ろの呼び出しを見つけるテストを足す。
- [ ] Hub で保存済み接続を読むときは `CollectorManager::plc_connections()` など登録済みドライバーを使うサービスを渡す。検証専用でも `PlcConnectionService::new` を本番コードで呼ばない。`cargo test -p banto-hub-host --test registry_entrances` で確認する（#1589、DB 定義の検証）。
- [ ] **SvelteKit の `beforeNavigate` は onMount で登録されるので、子の部品のコールバックが親（ページ）より先に走る**（2026-11-18、#1190）。`@banto/forms` の `guardUnsavedChanges` は最初に走ったコールバックが登録簿の全体に答えるので、ページの `beforeNavigate` で立てた「黙る」印は子の guard（`HubImportDialog` など）に間に合わない。ページ内の `goto` は呼ぶ前に黙らせ、ページの `beforeNavigate` はテンプレートの先頭の部品（ChronoGazer の `NavigationGate.svelte`）から登録する。根本は tyaro/banto#675。 **banto v7.6.0（`isSamePage`・`isSamePath`）で解消。クエリで状態を持つページは guard に `isSamePage: isSamePath` を渡し、`NavigationGate` は外した（2026-11-18）。**

## 6. PR とマージの運用

- [ ] **ほかの PR の base になっている branch を消す前に、上に積んだ PR の base を `main` へ付け替える（`gh pr edit <n> --base main`）**。`gh pr merge --delete-branch` で下の PR の branch を消すと、上に積んだ PR は付け替わらずに閉じられ、base が無いので再オープンもできない（2026-11-14、#1124 のマージで #1125・#1126 が閉じた。消した branch を元の sha で push し直して再オープンし、付け替えてから消し直した）。付け替えた後は上の branch に `origin/main` を merge して push し、差分を自分の分だけにする。
- [ ] **PR の本文を取って直して `gh pr edit --body-file` で戻すときは、ファイルが空でないことを確かめてから戻す（`test -s <file> && gh pr edit ...`）**。#1127 で、本文の取得が通信の切断で失敗したのに気づかず、空のファイルで本文を上書きして消した（2026-11-14。会話に残っていた作成時の本文から書き直した）。
- [ ] **PR の会話のコメントは `gh api --paginate .../issues/<n>/comments` で読み、日時で絞る**。`--paginate` なしでは最初の 30 件しか返らず、往復の多い PR では新しい Codex CLI のレビューが見えない。#1127 で P1 2 件を見落として「指摘なし」と報告した（2026-11-14）。
- [ ] **Auto-fix の知らせ（Codex の「指摘なし」・CI・Codex のインライン）に答えるときは、毎回、返答の前に会話のコメントを読む**。知らせは Codex CLI のレビュー（`<!-- codex-cli-review:<sha> -->`、オーナー名義）を運ばない。#1148 で「Codex: 指摘なし」の知らせに CI だけを見て「残る指摘なし」と報告し、同じ頃に付いた Codex CLI の P2 を見落とした（2026-11-16）。
- [ ] **head の push 前に PR 本文の対象範囲・検証欄を最新の変更へ同期し、push 後は自動レビューが参照した本文・head を確認する**。push 直後のレビューが旧本文のスナップショットを取得し、実施済み検証・更新済み範囲を未対応と指摘した（2026-11-06、#1047）。
- [ ] **当面（2026-09-19 オーナー指示）、レビューはオーナーが行う。Copilot のレビューは要求しない。**クォータ上限で当面使えないため。**PR を出したら、CI 全緑と自分の監査結果を報告してオーナーのレビューを待つ**（マージ可否も同じくオーナー判断。この節の末尾を参照）。Copilot が復帰したら、下の 3 項目（要求・登録確認・push のたびに要求し直す）を戻す。
- [ ] **Copilot が「レビューした」かどうかは `state` ではなく本文で判断する**。クォータ上限のときも `state: COMMENTED` のレビューが 1 件付き、指摘 0 件に見える（本文が「unable to review ... reached their quota limit」）。`reviewRequests` も提出後は空になるので、要求が登録できなかったのか提出済みなのか区別できない。**`gh api repos/<owner>/<repo>/pulls/<n>/reviews --jq '.[].body' の先頭を必ず読む**。#394〜#397 の 4 本が、外部レビュー 0 のまま「Copilot レビュー済み」に見えていた（2026-09-19）。
- [ ] （Copilot 復帰後）**suppressed（折りたたみ）指摘も開いて読む**。#385 で見送った 1 件が、そのまま実機で再現した（#383 の `Reconnecting` 固まり）。
- [ ] （Copilot 復帰後）**push したら、CI の起動確認と一緒にレビューも要求し直す**（新しい head にはレビューが自動で付かない。要求を忘れて 45 分ポーリングした事故あり）。
- [ ] **オーナーに渡す前の自分の監査では、これまで漏れた層を必ず当たる**: **失敗経路での状態の落とし方**（成功を確かめる前にフラグを降ろしていないか）/ **識別子が変わったときの持ち越し**（別の接続先・別の対象に編集中の下書きを持ち込んでいないか）/ **「返ってこない」障害**（reject ではなく無応答。上限が無ければカウンタもループも止まる）。#397 のオーナーレビューで、この 3 つがそれぞれ 1 件ずつ出た（2026-09-19）。
- [ ] **レビューの指摘は、直す前に再現を確かめる**。#387 では「rustfmt 未整形」「コンパイルできない」「IPv6 の括弧が落ちる」の 3 件が誤りで、3 件目は指摘どおり直すと二重括弧の退行を入れるところだった。**却下するときは、実行したコマンドと結果を根拠として残す。**
- [ ] 指摘は **採る**か、**理由を書いて採らない**かのどちらか。却下はコミットメッセージと PR 本文に理由を残す。
- [ ] **CI 全緑 + 最新 head への指摘ゼロ**でマージ（squash）。指摘が残っている head でマージしない。
- [ ] **PR 本文の `Closes` は Issue 全体が完了するときだけ使い、一部なら `Refs` にする**。マージの承認は Issue の完了判断を含まない。#877 の `Closes #875` で対象外の残りがある Issue が自動で閉じ、#877 のマージ直後に再オープンした。
- [ ] PR 本文の「変更ファイル」表は**実際の差分と一致**させる（レビュー対応で増えたファイルを書き足す）。
- [ ] **マージの成立を確かめてからブランチを消す**。`gh api` は `unexpected EOF` で落ちることがあり、結果を見ずに削除すると **PR が未マージのままクローズされる**（2026-09-17 に #389 で実際に起きた）。`gh pr view <n> --json state,mergedAt` が `MERGED` であることを確認してから削除する。取り違えたときは、ローカルにコミットが残っていれば `git push origin <sha>:refs/heads/<branch>` → `gh pr reopen` → マージのやり直しで復旧できる。
- [ ] マージしたら: issue にコメント（完了範囲と残り）、docs の `状態:`、メモリの索引行を更新。

## 7. バージョン（banto-hub を変更したときだけ）

- [ ] **4 点セット**を同じ PR で揃える: ルート `Cargo.toml` / `apps/banto-hub/package.json` / `apps/banto-hub/installer/src/main.rs` / `CHANGELOG.md` → 最後に `cargo update -w`。
- [ ] **ルートの版を上げたら `apps/chronogazer/installer/src/main.rs` の `PRODUCT_VERSION` も揃える**。`scripts/build-release-chronogazer.ps1` はルートの版の名前で setup を探すので、ずれると生成の後に「インストーラが見つかりません」で止まる。通常の CI はこのスクリプトを実行しないので表に出ない（2026-11-10、alpha.2 に上げたまま alpha.1 が残り、#973 の受入の実 run で初めて分かった。#1086）。
- [ ] chronogazer の `tauri.conf.json` などの個別の版は 0.1.0 のまま（**bump も CHANGELOG も不要**）。relay-wright は
      2026-09-24 に main から外してタグ `archive/relay-wright-2026-09-24` に退避した
      ため対象外（復元時に再検討）。
