# ネイティブ SLMP の時計合わせ（#1501 段 ①・#1505）

状態: **設計（2026-12-10 オーナー決定）**。段 ①-a〜①-d 実装済み〔2026-12-10、①-d は画面 #1509・hub の一巡の試験〕。実機（gx3sim の見本・R08）での受入は未。手順は [real-machine-clock-test-plan.md](../../testing/real-machine-clock-test-plan.md)（2026-12-17 に組み込みのドライバ用へ書き直し）。**特殊リレーの方式は、R08 で SM213 が ON のとき、時計が変わらないのに `ok` と報告することを確かめた（2026-12-17、[記録](../../testing/real-machine-clock-2026-12.md)）。SM213 が ON なら断り、合わせた後の読取りのずれが 5 秒を超えれば失敗にする直しを入れた（2026-12-17、§4.2）。直した版は、R08 で SM213 が ON の 5 回とも断り、OFF の 2 回とも合った**。

作成日: 2026-12-10

## 1. 背景と決めたこと

- 利用側のアプリ（生産ラインの管理）は、PLC の時計を 1 日 1 回 PC の時計に合わせることを前提にしている（利用側のアプリの受け渡し標準仕様 4.10）。今の時計合わせは WASM の SLMP ゲスト（`clock-v1`）にしかなく、`TRUSTED_PUBLIC_KEYS` が空なので製品の hub では使えない（#1162 の P-0a）。
- **#1501 は案 2（2026-12-10 オーナー）**: WASM は 2026-12-06 に凍結しているので、ネイティブの `crates/banto-driver-slmp` に時計合わせ（段 ①）とラベルの一括読み書き（段 ② 041C・段 ③ 141B）を移す。署名の本番鍵はこの Issue では扱わない。
- **#1505（2026-12-10 オーナー）**: 時計は PLC の回路が `DATEWR`・`DATERD` で扱い、PC は普通のデバイスで依頼と結果だけをやりとりする「回路とのやりとり」の方式を足す。特殊リレーを直に扱う今の方式は比べる元として残し、接続ごとに選ぶ。
- 時計合わせの口（`FrameConnection` の `supports_clock`・`set_clock_next`・`supports_clock_read`・`read_clock_next`）、スケジュール・監査・REST（`apps/banto-hub/core/src/clock_sync.rs`・`clock_read.rs`・`rest/clock_sync.rs`）は既にある。ネイティブの接続がこの口を実装すれば、そのまま乗る。

## 2. 待ちの表し方（段 ①-a）

今の engine（`crates/banto-driver-engine/src/lib.rs` の `set_clock`）は、ドライバが `ClockProgress::Send` を返すたびにすぐ送る。step と step の間に待ちを入れる手段が無く、step の上限は `MAX_CLOCK_STEPS=8`。回路の方式は完了のビットを時間を区切って読むので、次のように変える。

- `ClockProgress`（`non_exhaustive`）に **`SendAfter(Duration, Step)`** を足す。engine は待ってから送る。待っている間は送っていないので、応答の期限には数えない。WIT には足さない（WASM のアダプタは作らない）。
- 上限は 3 つにする: step の数 `MAX_CLOCK_STEPS` を 8 → **64**、待ちの合計 **`MAX_CLOCK_WAIT` = 12 秒**（回路の方式の完了の ON 待ちと OFF 待ちに、それぞれ最大 5 秒を許すため。2026-12-10 オーナーのレビューで 6 秒から直した）、1 回の待ち **`MAX_CLOCK_SINGLE_WAIT` = 1 秒**。どれかを超えたら、今の step の上限と同じ致命（接続を閉じる）にする。
- broker の外側の上限（`clock_job_limit`）は `64 × 2T + MAX_CLOCK_WAIT + 1 秒` にする（T は応答の期限）。
- ドライバに時刻の源は渡さない。時間切れは「待ちの回数 × 間隔」で数える（応答にかかった時間は含めない）。試験で結果が決まる。
- 時計の読取り（`MAX_CLOCK_READ_STEPS=4`）は変えない。
- `CivilTime` に、暦にある日付かを確かめ曜日（0=日曜）を返す純関数を足す（範囲外・暦に無い日付は `None`）。年は `DATEWR` の範囲 1980〜2079 だけを受け、外はドライバで断る（何も送らない）。

## 3. 接続の設定（段 ①-b）

SLMP の設定の schema に詳細の項目として足す。REST と画面は schema から作る汎用のフォームなので、追加の作業は要らない。

| キー                | 値・既定                                                                          |
| ------------------- | --------------------------------------------------------------------------------- |
| `clock_method`      | `none`（既定）／`handshake`（回路の方式）／`special_relay`                        |
| `clock_set_words`   | 合わせたい時刻のワード 7 点の先頭（例 `D3000`）                                   |
| `clock_request_bit` | 依頼のビット（例 `M1000`）                                                        |
| `clock_done_bit`    | 完了のビット（例 `M1001`）                                                        |
| `clock_error_bit`   | エラーのビット（任意）                                                            |
| `clock_read_words`  | 回路が毎スキャン `DATERD` で入れるワード 7 点の先頭（例 `D3010`）                 |
| `clock_timeout_ms`  | 完了の ON 待ち・OFF 待ちの各時間切れ。既定 3000、500〜5000（2026-12-10 オーナー） |

- ワード 7 点の並びは、年（4 桁）・月・日・時・分・秒・曜日（0=日曜）、BIN。
- 読みの間隔は 200 ms の定数。
- `clock_method` が無い・`none` の接続は、今どおり時計合わせを出さない（`notOffered`）。
- 検証は `SlmpDriver::validate_config`: 番地は `Address::parse_slmp` で読み、ワードはワードデバイスで 7 点が範囲に収まる、ビットはビットデバイスだけ（`D100.5` の形は断る）。`handshake` では `clock_set_words`・`clock_request_bit`・`clock_done_bit`・`clock_read_words` を必須にし、依頼と完了は別の番地、書く 7 点と読む 7 点は重ならないこと。手順が step の上限に収まることも確かめる。
- フラットな形の設定の更新の経路（`banto-tags` の `settings_from_flat`）で時計のキーが消えないかを段 ①-b で確かめる。

## 4. 手順と結果

### 4.1 回路の方式（`handshake`、iQ-R と Q で同じ）

成功と答えた後の `after` の読取りが PC と 5 秒を超えてずれていたら、Hub が `verificationFailed` にする（回路が完了を返しても時計が写っていない場合。§4.2 の末尾）。

時計合わせ:

1. 暦と曜日を確かめる。だめなら何も送らずに `rejected`。
2. 依頼・完了（とエラー）のビットを読む。どれかが ON のまま残っていたら、時刻のワードを書かずに `rejected`（前の回が結果不明で終わり、依頼だけが PLC に届いて残った場合に、新しい立ち上がりを作れず前の回の完了を今回の成功と取り違えないため。2026-12-10 オーナーのレビュー）。
3. ワード 7 点を書く。
4. 依頼のビットを ON にする。
5. 200 ms ごとに完了とエラーを読む（`SendAfter`）。
6. 依頼のビットを OFF にする。
7. 200 ms ごとに、完了が OFF に戻るまで読む。

待ちの配分: 5 と 7 はそれぞれ `clock_timeout_ms` までで、読む回数は `ceil(clock_timeout_ms / 200)`（200 で割り切れない値は切り上げ。最大 25 回ずつ）。6 の依頼の OFF は待たずにすぐ送る。手順の全体は最大でおよそ 2 + 25 + 1 + 25 = 53 step・待ちの合計 10 秒で、engine の上限（64 step・12 秒・1 回 1 秒）に収まる。既定（3000）と最大（5000）の両方で、ON 待ち・OFF 待ちのそれぞれの境目を試験する。この数え方は 1 回の確かめを 1 フレームで読める前提なので、ビットの読みは同じデバイスで最小から最大まで 64 点未満ならまとめて 1 回の 0401 にし、そうでなければ 1 点ずつ読む。設定から最悪の step の数（実際に送るフレームの数）を数え、engine の上限 64 を超える設定は検証で断る（例: 完了とエラーが別のデバイスで 5000 ms は 80 step になり断る。2026-12-10 オーナーのレビュー）。待ちの合計 10 秒は意図した待ちだけで、収集が止まる時間には各フレームの往復の時間も加わる。

結果:

- 完了が ON → 依頼を OFF → 完了が OFF に戻る → `ok`。
- エラーのビットが ON → 依頼を OFF にしてから **`circuitError`**（新しい結果。2026-12-10 オーナー）。
- 時間切れまでに完了もエラーも来ない → 依頼を OFF にしてから **`timeout`**（新しい結果）。
- 依頼を OFF にした後、完了が戻らない → `timeout`（合わせは済んだが完了が戻らない、と message に書く）。
- PLC の終了コード → `device`。依頼を ON にした後なら、依頼の OFF を 1 回だけ試してから返す。
- 短い応答などの致命 → engine が接続を閉じる（結果は今の分類で `unknown`）。次の回は、依頼か完了が ON のまま残っていれば時刻のワードを書かずに `rejected` になる。
- 自動では再送しない（今の時計合わせと同じ）。

実装で決めた細部（段 ①-b）:

- 結果は `ItemError::CircuitError`（エラーのビット）と `ItemError::TimedOut`（時間切れ）で返し、hub の `classify` が `circuitError`・`timeout` に写す。完了とエラーが同時に ON ならエラーを優先する。
- ビットの読みは、同じデバイスで最小から最大まで 64 点未満ならまとめて 1 回の 0401、そうでなければ 1 点ずつ読む。最悪の step の数が engine の上限 64 を超える設定は検証で断る（完了とエラーが別のデバイスで 5000 ms は 80 step になり断る。同じデバイスで近いかエラーなしなら 5000 ms でも 54 step）。
- 依頼の OFF の書込みが断られたときは、元の結果を返す（依頼が ON のまま残ると、次の回は手順 2 で `rejected`）。
- 依頼の OFF の応答を見てから message を組む（#1507 レビュー、2026-12-10 オーナー）。受理なら「依頼を OFF にしました」、断られたら「依頼の OFF は終了コード 0x…… で断られました。依頼は ON のまま残っている見込みです（自動では送り直しません。次の回は始める前の確かめで止まります）」。結果の種類（`circuitError`・`timeout`・`device`）は元の失敗のまま。`device` が元なら元の終了コードと OFF の終了コードの両方が message に残る。
- `clock_method` が `none` のとき、番地の欄は見ない。
- フラットな形の更新（MCP の `update_connection`）で時計のキーが消えていたので、slmp から slmp への更新では保存済みの `clock_*` を保つ。
- 接続の向け先（`host`・`port`・`transport`・`serial_port`・`station`・プロトコル）が変わる更新では、時計の設定（`clock_method` が `none` 以外）が残るなら Hub が保留の印（`hub_clock_sync.held_reason`・`held_at`、migration 0114）を立てる（#1507 レビュー、2026-12-10 オーナー）。拾うのは接続の書き込みがすべて通る `rest::preflight_transaction` の 1 か所（REST・MCP・保留キューの適用・取り込み）で、書き込みと同じトランザクション。保留中は定期も手動も何も送らず（前後の読取りも出さず）`rejected`「接続先が変わったので、時計の番地を確かめ直すまで時計合わせを止めています」、監査に残る。editor が時計合わせの設定を保存（`PUT .../clock-sync`）すると解け、監査の `releasedHold` に残る。GET は `hold: {reason, since, version}`（無ければ `null`）を返す（画面に出すのは段 ①-d）。保留の判定は向け先の版（`target_version`、印を立てるたびに 1 進む）に結び付ける（2026-12-10 オーナーの再レビュー）: 実行は「保留なし・版 v」を読んでからセッションを取り、取った後にもう一度「保留なし・版 v」を確かめてから送る（新しい向け先のセッションは印と版を書いた確定の後にしか張られない）。PUT は保留中、GET で見た版を `holdVersion` に添えたときだけ今の版と同じなら解き、違う・無ければ何も保存せずに 409（保留でなければ省いてよい）。名前・周期・時計の番地だけの変更では立てない。 画面のふつうの設定の保存は `holdVersion` を添えない（保留を解かない。保留中は 409）。設定を保存する意図と、新しい PLC への時計の書込みを再開する意図を分けるため（#1507 レビュー、2026-12-10 オーナー）。保留の表示と、時計の番地を確かめて解く明示の操作は段 ①-d で足す。保留中に `clock_*`（時計の方式・番地）だけが変わったときも、保留はそのままで `target_version` を進める（旧い番地で開いた確認の版では解けない。保留していない接続では立てない。#1509 レビュー）。`holdVersion` 付きの要求（保留を解く要求）は、保留が無いときも何も保存せずに 409 で断る（別の画面が先に解いた後の古い確認で定期を書き戻さない。#1509 レビュー）。

時計の読取り: ワード 7 点を 1 回読む。暦に無い値は `verificationFailed`。曜日のワードは見ない。

### 4.2 特殊リレーの方式（`special_relay`、比べる元）

ゲスト（`clock-v1`）と同じバイト列にする（`docs/hub/driver/banto-hub-driver-plugin-design.md` の H・H3）。ただし時計合わせの状態の読みは SM210〜SM213 の 4 点にする（ゲストは SM210〜SM211 の 2 点。下の SM213 の確かめのため。2026-12-17、#1162）。

- 時計合わせ: SM210〜SM213 を読む（SM210 が ON なら `rejected`。次に **SM213 が ON なら `rejected`**、何も書かない）→ SD210〜SD216 を書く → SM210 を ON → 100 ms ごとに最大 3 回の確かめの読み（SM210〜SM213。SM211 が ON なら `device`、SM210 が OFF でも確かめの読みのどれか 1 回でも SM213 が ON なら `verificationFailed`、SM210 が 3 回とも ON なら `verificationFailed`）。
  - SM213 の確かめ（2026-12-17、#1162）: R08 の実機で、SM213 が ON だと PLC が SD210〜SD216 を今の時計の値で上書きし続けるので、書いた時刻は残らず、SM210 は OFF に戻り SM211 も OFF のまま、ドライバは `ok` と答えていた（5/5 回。Hub の `after` にはずれが出ていた）。そのため始めに SM213 が ON なら断る（文言に、書いた時刻は上書きされること・何も書いていないこと・SM213 を OFF にするか `handshake` を使うことを入れる）。確かめの読みのどれか 1 回でも SM213 が ON になっていたら、時計が変わったかは分からないので `verificationFailed`。読みと読みの間だけ SM213 が ON になった場合は見分けられない。Hub から時計を**読む**には SM213 が ON である必要があるので、この方式で読みと合わせを両方使うには、読みのときだけ ON にする運用が要る（合わせるときは OFF）。
- 読取り: SM210〜SM213 を読み、SM213 が OFF か SM210 が ON なら `rejected`。その後 SD210〜SD216 を読む。
- **段 ① は iQ-R だけ**（2026-12-10 オーナー）。Q は `unsupported`。必要になったら後で足す。
- 実装（段 ①-c、`crates/banto-driver-slmp/src/clock/relay.rs`）: 送るバイト列は `crates/banto-driver-wasm/tests/slmp_h_clock.rs`（正常・SM210・SM211・終了コード）と `slmp_h3_clock_read.rs`（iQ-R の正常・SM213・SM210・暦）の期待値と同じで、単体の試験がそれを写して比べる。確かめの読みは 3 回とも `SendAfter` の 100 ms の後に送る（ゲストは待たずに送る。バイト列は同じ）。番地のキーと `clock_timeout_ms` は使わず、検証も番地を見ない（`clock_timeout_ms` の形だけは `none` と同じく確かめる）。
- Q の扱い: 設定の検証では断らず（後で `cpu_type` を変えても壊れない）、時計合わせ・読取りとも何も送らずに `unsupported`。ゲストは時計合わせは標準 Q で同じく `unsupported` だが、読取りは標準 Q の SD210〜SD213（BCD）を読む。ネイティブは読取りも Q で `unsupported`。

合わせた後の確かめは、hub の今の前後の読取り（`before`・`after`）を使う。2026-12-17（#1162）から、ドライバが `ok` と答えても、`after` が読めて PLC と PC の差（`offsetSeconds`）の絶対値が 5 秒（`AFTER_TOLERANCE_SECONDS`）を超えていたら、Hub は `verificationFailed`（文に残っているずれの秒数と、時計が合っていないこと）にして、監査の結果の列も `failed` にする。`after` が読めなかったときは `ok` のまま、文に「確かめていません」を足す。ドライバの結果が `ok` 以外のときは変えない。この見直しは Hub の `ClockSync::run` で行い、ドライバ・方式を問わない（`handshake` も同じ）。

## 5. 試験

- ドライバの単体: 各分岐の送るフレームの列、待ちの値、step の上限。特殊リレーの方式はゲストの試験（`t12_slmp_wasm_clock`）と同じバイト列であること。
- engine: `SendAfter` の待ち（tokio の止めた時間）、待ちの合計・1 回の待ちの上限を超えたら致命で接続を閉じること、64 step の上限。
- hub の一巡: `banto_plc_write::slmp::simulator::Simulator` に回路役のタスクを添えて、tyaro/gx3-scan-monitor#18 の `samples/plc-clock-handshake.gx3` の 3 本の回路（`SM400` → `DATERD D3010`、`M1000` → `DATEWRP D3000`、`M1000` → `OUT M1001`）を模擬する。`ok` で D3010〜D3016 が合わせた時刻から進むこと、`rejected`・`timeout`・`circuitError` が監査に残ること。依頼を ON にした応答を失う → 再接続 → 手動でもう一度、のとき、時刻のワードを書かずに `rejected` になること（2026-12-10 オーナーのレビュー）。
  - 実装（段 ①-d2、`apps/banto-hub/host/tests/native_slmp_clock.rs`）: 回路役は `Simulator` の `set_word`・`get_bit` 等を 30 ms ごとに触るタスク（模擬の時計は毎スキャン 1 秒進み、D3010〜D3016 に出す。依頼の立ち上がりで D3000〜D3006 を写し、暦に無ければ M1002 を ON、M1001 は依頼に追従）。試験は `a_clock_sync_through_the_circuit_sets_the_plc_clock_and_is_audited`（`ok`・前後の読取り・監査）、`a_circuit_error_is_reported_and_the_request_goes_back_off`（`circuitError`）、`a_circuit_that_never_completes_times_out_and_the_request_goes_back_off`（`timeout`、`clock_timeout_ms` は下限の 500）、`a_request_left_on_rejects_without_writing_the_time_words`（依頼が ON のまま残ると書込みのフレームが 0 で `rejected`）。`ClockSync::set_local_now` で渡す時刻を固定する。`a_clock_sync_against_gx3sim_sets_the_clock` は `#[ignore]` で、`BANTO_GX3SIM_EXE`・`BANTO_GX3SIM_SAMPLE` があるときだけ、試験が自分で gx3sim を 127.0.0.1 に起動してその相手に場面 1 を走らせる（外から向け先は渡せない）。
- 実機に近い確かめ: gx3sim（`gx3sim --monitor samples/plc-clock-handshake.gx3 --slmp 5000 --slmp-write D3000-D3006 --slmp-write M1000`）を試験が自分で 127.0.0.1 に起動して走らせる試験は `#[ignore]` にし、環境変数で gx3sim の実行ファイルと見本を指す。R08 の実機は #1162 で両方式を試す。

## 6. 段取り

| 段   | 内容                                                                                                                           | 受入                                                                              |
| ---- | ------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------- |
| ①-a  | `ClockProgress::SendAfter`、engine の待ちと 3 つの上限、broker の外側の上限、`CivilTime` の暦と曜日                            | engine と broker の試験が通る。WASM の時計の試験は変わらない                      |
| ①-b  | 回路の方式（設定のキー・検証・時計合わせと読取り）                                                                             | 単体と検証の表の試験                                                              |
| ①-c  | 特殊リレーの方式（iQ-R）                                                                                                       | ゲストとバイト列が一致する                                                        |
| ①-d  | hub: 結果 `timeout`・`circuitError` の分類と画面の表示、ネイティブの時計の一巡の試験、`clock_sync.rs` の説明（今はゲスト前提） | 模擬の一巡で `ok`、時刻が合わせた時刻から進む、`rejected`・`timeout` が監査に残る |
| 受入 | gx3sim の見本と R08 の実機（オーナー）                                                                                         | #1505 の受入の目安                                                                |

## 7. 未決・申し送り

- 待っている間（最大でおよそ 10 秒）は、同じ接続の収集の読取りが止まる。時計合わせは 1 日 1 回なので許す（2026-12-10 オーナー、時間切れの既定 3 秒・上限 5 秒）。
- broker の外側の上限は、応答の期限 T = 5 秒で約 11 分になる。応答が返らない壊れた接続のときだけ届く上限。
- #1503（運用書込みの許可の範囲）は WASM の口の話なので、ネイティブに決まった後の扱いを段 ① の後で整理する。
