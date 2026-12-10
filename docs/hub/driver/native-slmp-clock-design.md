# ネイティブ SLMP の時計合わせ（#1501 段 ①・#1505）

状態: **設計（2026-12-10 オーナー決定）**。段 ①-a 実装済み〔2026-12-10〕、①-b〜①-d は未実装。

作成日: 2026-12-10

## 1. 背景と決めたこと

- 利用側のアプリ（生産ラインの管理）は、PLC の時計を 1 日 1 回 PC の時計に合わせることを前提にしている（LEAPS の受け渡し標準仕様 4.10）。今の時計合わせは WASM の SLMP ゲスト（`clock-v1`）にしかなく、`TRUSTED_PUBLIC_KEYS` が空なので製品の hub では使えない（#1162 の P-0a）。
- **#1501 は案 2（2026-12-10 オーナー）**: WASM は 2026-12-06 に凍結しているので、ネイティブの `crates/banto-driver-slmp` に時計合わせ（段 ①）とラベルの一括読み書き（段 ② 041C・段 ③ 141B）を移す。署名の本番鍵はこの Issue では扱わない。
- **#1505（2026-12-10 オーナー）**: 時計は PLC の回路が `DATEWR`・`DATERD` で扱い、PC は普通のデバイスで依頼と結果だけをやりとりする「回路とのやりとり」の方式を足す。特殊リレーを直に扱う今の方式は比べる元として残し、接続ごとに選ぶ。
- 時計合わせの口（`FrameConnection` の `supports_clock`・`set_clock_next`・`supports_clock_read`・`read_clock_next`）、スケジュール・監査・REST（`apps/banto-hub/core/src/clock_sync.rs`・`clock_read.rs`・`rest/clock_sync.rs`）は既にある。ネイティブの接続がこの口を実装すれば、そのまま乗る。

## 2. 待ちの表し方（段 ①-a）

今の engine（`crates/banto-driver-engine/src/lib.rs` の `set_clock`）は、ドライバが `ClockProgress::Send` を返すたびにすぐ送る。step と step の間に待ちを入れる手段が無く、step の上限は `MAX_CLOCK_STEPS=8`。回路の方式は完了のビットを時間を区切って読むので、次のように変える。

- `ClockProgress`（`non_exhaustive`）に **`SendAfter(Duration, Step)`** を足す。engine は待ってから送る。待っている間は送っていないので、応答の期限には数えない。WIT には足さない（WASM のアダプタは作らない）。
- 上限は 3 つにする: step の数 `MAX_CLOCK_STEPS` を 8 → **64**、待ちの合計 **`MAX_CLOCK_WAIT` = 6 秒**、1 回の待ち **`MAX_CLOCK_SINGLE_WAIT` = 1 秒**。どれかを超えたら、今の step の上限と同じ致命（接続を閉じる）にする。
- broker の外側の上限（`clock_job_limit`）は `64 × 2T + MAX_CLOCK_WAIT + 1 秒` にする（T は応答の期限）。
- ドライバに時刻の源は渡さない。時間切れは「待ちの回数 × 間隔」で数える（応答にかかった時間は含めない）。試験で結果が決まる。
- 時計の読取り（`MAX_CLOCK_READ_STEPS=4`）は変えない。
- `CivilTime` に、暦にある日付かを確かめ曜日（0=日曜）を返す純関数を足す（範囲外・暦に無い日付は `None`）。年は `DATEWR` の範囲 1980〜2079 だけを受け、外はドライバで断る（何も送らない）。

## 3. 接続の設定（段 ①-b）

SLMP の設定の schema に詳細の項目として足す。REST と画面は schema から作る汎用のフォームなので、追加の作業は要らない。

| キー                | 値・既定                                                          |
| ------------------- | ----------------------------------------------------------------- |
| `clock_method`      | `none`（既定）／`handshake`（回路の方式）／`special_relay`        |
| `clock_set_words`   | 合わせたい時刻のワード 7 点の先頭（例 `D3000`）                   |
| `clock_request_bit` | 依頼のビット（例 `M1000`）                                        |
| `clock_done_bit`    | 完了のビット（例 `M1001`）                                        |
| `clock_error_bit`   | エラーのビット（任意）                                            |
| `clock_read_words`  | 回路が毎スキャン `DATERD` で入れるワード 7 点の先頭（例 `D3010`） |
| `clock_timeout_ms`  | 完了を待つ時間切れ。既定 3000、500〜5000（2026-12-10 オーナー）   |

- ワード 7 点の並びは、年（4 桁）・月・日・時・分・秒・曜日（0=日曜）、BIN。
- 読みの間隔は 200 ms の定数。
- `clock_method` が無い・`none` の接続は、今どおり時計合わせを出さない（`notOffered`）。
- 検証は `SlmpDriver::validate_config`: 番地は `Address::parse_slmp` で読み、ワードはワードデバイスで 7 点が範囲に収まる、ビットはビットデバイスだけ（`D100.5` の形は断る）。`handshake` では `clock_set_words`・`clock_request_bit`・`clock_done_bit`・`clock_read_words` を必須にし、依頼と完了は別の番地、書く 7 点と読む 7 点は重ならないこと。手順が step の上限に収まることも確かめる。
- フラットな形の設定の更新の経路（`banto-tags` の `settings_from_flat`）で時計のキーが消えないかを段 ①-b で確かめる。

## 4. 手順と結果

### 4.1 回路の方式（`handshake`、iQ-R と Q で同じ）

時計合わせ:

1. 暦と曜日を確かめる。だめなら何も送らずに `rejected`。
2. 完了のビット（とエラーのビット）を読む。ON のまま残っていたら送らずに `rejected`。
3. ワード 7 点を書く。
4. 依頼のビットを ON にする。
5. 200 ms ごとに完了とエラーを読む（`SendAfter`）。
6. 依頼のビットを OFF にする。
7. 200 ms ごとに、完了が OFF に戻るまで読む。

結果:

- 完了が ON → 依頼を OFF → 完了が OFF に戻る → `ok`。
- エラーのビットが ON → 依頼を OFF にしてから **`circuitError`**（新しい結果。2026-12-10 オーナー）。
- 時間切れまでに完了もエラーも来ない → 依頼を OFF にしてから **`timeout`**（新しい結果）。
- 依頼を OFF にした後、完了が戻らない → `timeout`（合わせは済んだが完了が戻らない、と message に書く）。
- PLC の終了コード → `device`。依頼を ON にした後なら、依頼の OFF を 1 回だけ試してから返す。
- 短い応答などの致命 → engine が接続を閉じる（結果は今の分類で `unknown`）。次の回は完了が ON のままなら `rejected` になる。
- 自動では再送しない（今の時計合わせと同じ）。

時計の読取り: ワード 7 点を 1 回読む。暦に無い値は `verificationFailed`。曜日のワードは見ない。

### 4.2 特殊リレーの方式（`special_relay`、比べる元）

ゲスト（`clock-v1`）と同じバイト列にする（`docs/hub/driver/banto-hub-driver-plugin-design.md` の H・H3）。

- 時計合わせ: SM210〜SM211 を読む（SM210 が ON なら `rejected`）→ SD210〜SD216 を書く → SM210 を ON → 100 ms ごとに最大 3 回の確かめの読み（SM211 が ON なら `device`、SM210 が 3 回とも ON なら `verificationFailed`）。
- 読取り: SM210〜SM213 を読み、SM213 が OFF か SM210 が ON なら `rejected`。その後 SD210〜SD216 を読む。
- **段 ① は iQ-R だけ**（2026-12-10 オーナー）。Q は `unsupported`。必要になったら後で足す。

合わせた後の確かめは、hub の今の前後の読取り（`before`・`after`）をそのまま使う。

## 5. 試験

- ドライバの単体: 各分岐の送るフレームの列、待ちの値、step の上限。特殊リレーの方式はゲストの試験（`t12_slmp_wasm_clock`）と同じバイト列であること。
- engine: `SendAfter` の待ち（tokio の止めた時間）、待ちの合計・1 回の待ちの上限を超えたら致命で接続を閉じること、64 step の上限。
- hub の一巡: `banto_plc::slmp::simulator::Simulator` に回路役のタスクを添えて、tyaro/gx3-scan-monitor#18 の `samples/plc-clock-handshake.gx3` の 3 本の回路（`SM400` → `DATERD D3010`、`M1000` → `DATEWRP D3000`、`M1000` → `OUT M1001`）を模擬する。`ok` で D3010〜D3016 が合わせた時刻から進むこと、`rejected`・`timeout`・`circuitError` が監査に残ること。
- 実機に近い確かめ: gx3sim（`gx3sim --monitor samples/plc-clock-handshake.gx3 --slmp 5000 --slmp-write D3000-D3006 --slmp-write M1000`）に向ける試験は `#[ignore]` にし、環境変数で相手を指す。R08 の実機は #1162 で両方式を試す。

## 6. 段取り

| 段   | 内容                                                                                                                           | 受入                                                                              |
| ---- | ------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------- |
| ①-a  | `ClockProgress::SendAfter`、engine の待ちと 3 つの上限、broker の外側の上限、`CivilTime` の暦と曜日                            | engine と broker の試験が通る。WASM の時計の試験は変わらない                      |
| ①-b  | 回路の方式（設定のキー・検証・時計合わせと読取り）                                                                             | 単体と検証の表の試験                                                              |
| ①-c  | 特殊リレーの方式（iQ-R）                                                                                                       | ゲストとバイト列が一致する                                                        |
| ①-d  | hub: 結果 `timeout`・`circuitError` の分類と画面の表示、ネイティブの時計の一巡の試験、`clock_sync.rs` の説明（今はゲスト前提） | 模擬の一巡で `ok`、時刻が合わせた時刻から進む、`rejected`・`timeout` が監査に残る |
| 受入 | gx3sim の見本と R08 の実機（オーナー）                                                                                         | #1505 の受入の目安                                                                |

## 7. 未決・申し送り

- 待っている間（既定で最大およそ 6 秒）は、同じ接続の収集の読取りが止まる。時計合わせは 1 日 1 回なので許す（2026-12-10 オーナー、時間切れの既定 3 秒・上限 5 秒）。
- broker の外側の上限は、応答の期限 T = 5 秒で約 11 分になる。応答が返らない壊れた接続のときだけ届く上限。
- #1503（運用書込みの許可の範囲）は WASM の口の話なので、ネイティブに決まった後の扱いを段 ① の後で整理する。
