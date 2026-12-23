# SCADA Host 内の記録・警報履歴・帳票の配線案

2026-12-20 単一区間の照合は Host に接続済み。複数区間も temp-scada 側のローカル環境で結合確認済み。[#1209](https://github.com/tyaro/banto-industrial/issues/1209) のうち、[統合方針](scada-host-integration.md) を実現する Host 内の責務と処理順を示す。[製品構成](product-structure.md) に従い、ChronoGazer のプロセスや設定 DB は使わない。導入の判定と切り戻しは [受入計画](scada-host-acceptance.md) に分ける。

## 1. 所有権

照合した下流は temp-scada の [scada-host（beedd85a）](https://github.com/tyaro/temp-scada/tree/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-host/src)。以下の「追加」は今回の提案で、既存の crate をリンクするだけでは動かない。

| 対象                                   | 現在の所有者・実装                                                                                                                                                                                                                                                                                                                                                                                             | Host に追加する処理                                                                                                                    |
| -------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| Hub 購読、記録計画、値の正本、履歴照会 | [RecordingRuntime](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-host/src/recording_runtime.rs) が `scada_historian::SqliteStore` を開き、記録の Supervisor と履歴の読み手を用意する。[所有権の移譲](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-host/src/recording_runtime/owner.rs) は遷移ロック下で行う | 正本の確定済み範囲と実データを読み出す口を設ける。Host の画面・セッションごとに記録や購読を増やさない                                  |
| 帳票用の値                             | [StoreOwner](../crates/banto-historian/src/lib.rs) は書き手と保持の協調を要求する                                                                                                                                                                                                                                                                                                                              | Host が `banto_collect::committed::stage_day` に確定分を渡し、未公開の作業領域に日別 tstore を作る。SCADA の履歴画面は従来の正本を読む |
| 警報履歴・欠け・帳票の出来事           | [EventStore](../crates/banto-historian/src/events.rs) が SQLite と排他を持つ                                                                                                                                                                                                                                                                                                                                   | 置き場ごとに一度だけ開き、H3・締め・帳票で共有。現在警報と ACK は従来の警報サーバー経路に残す                                          |
| 帳票                                   | [banto-reports](../crates/banto-reports/src/lib.rs) が定義・計算・完成版・出力待ちを扱う                                                                                                                                                                                                                                                                                                                       | Host が専用 SQLite の移行と接続プール、操作者、権限、監査、保存先、出力タスクを持つ                                                    |

正本の `historian-store.json` にある `deploymentId`・`storeId`・`historianNamespace` を追加領域の管理情報と照合する。Project と記録計画の版、記録メンバーと信号の同一性から帳票用のタグ ID・グループ ID への対応を保存する。名称の再利用で別系列を連結しない。Project の切替時には旧作業を止め、所有権・権限・系列の対応を再確認してから公開する。

## 2. 起動、移行、停止

1. **既定は無効**。通常の SCADA 起動と記録開始の条件を維持する。有効化時は Host が正本とは別の保護した追加領域を固定し、プロセス間の排他を取る。同一領域を別 Host・プレビュー・別プロセスから開けなければ、後発の追加処理を起動しない。作業中のタスクも排他を保持する。
2. **停止中の移行**。旧データを整合した状態で退避し、識別子・形式・空き容量を確認。帳票 DB には Host 独自の移行番号で、タグ、所属履歴、[積算設定](../apps/chronogazer/core/migrations-sqlite/0111_recorder_tag_integration.sql)、[定義](../apps/chronogazer/core/migrations-sqlite/0112_report_definitions.sql)、[完成版](../apps/chronogazer/core/migrations-sqlite/0115_report_finals.sql)、[Excel](../apps/chronogazer/core/migrations-sqlite/0116_report_xlsx.sql)、[印刷](../apps/chronogazer/core/migrations-sqlite/0117_report_print.sql)、[1 日の始まり](../apps/chronogazer/core/migrations-sqlite/0119_report_day_starts.sql) の互換スキーマを用意する。各 DB の移行完了を確認してから機能を公開する。未知の新版・識別子不一致・移行失敗は管理者に通知し、正本の初期化や自動上書きをしない。
3. **起動**。[ChronoGazer の Engine](../apps/chronogazer/core/src/engine.rs) と同様に `DataPlace` と時計を固定し、`EventStore::open` で出来事専用の排他と移行を行う。未完了の取り込みを回復し、対象範囲の照合後に締め・保持・帳票を開始。H3 は出来事の置き場と資格が整えば値の記録開始を待たずに動かす。追加機能の障害は機能別に表示し、既存の記録と操作を継続する。
4. **停止**。新規の帳票操作・印刷引き取りと保持開始を閉じ、記録終了時は既存 Supervisor の停止・確定を待つ。取り込みは確定済みの境界まで進めるか、再開位置を残す。H3 の通信を止め、進行中のページ確定、締め、保持、帳票とファイル出力、読み出しを待つ。書き手を flush し、未配信の出来事は永続キューに残す。記録できない欠けが残れば `close_without_mark`、正常なら `EventStore::close` を使い、プールを閉じて最後に排他を解く。期限超過時は停止未完了を報告し、処理中の DB や排他を先に解放しない。

## 3. 確定データの取り込み、締めと保持

- [共通ロガーの取り込み口](../crates/banto-collect/src/committed.rs)には、正本の世代・確定位置、系列の対応、採取時刻、記録周期、値と品質を渡す。通知は読み出しのきっかけにだけ使い、最後に公開した位置の続きから順に読む。履歴画面の間引き結果や直近値から測定行を生成しない。[統合方針 §3](scada-host-integration.md) の日ごとの締め判定と照合を経て、派生ファイル群と再開位置を同じ世代として公開する。中断時は未公開分を破棄して正本から再生成する。
- [締め](../crates/banto-historian/src/archive.rs) は `archive::run_with_pass_notifications` を使う。起動時と締めの境界が変わったとき、現在から 1 時間前のローカル日付より古い日を対象にする。Host の `StoreOwner` は書き込み中・未 flush・取り込み途中・再構築中の日を除外し、片付けの可否を同じ書き手ロック内で再確認する。締めの通知は再点検の合図で、全日成功の保証には使わない。
- [保持](../crates/banto-historian/src/retention.rs) は `RetentionDays` と `spawn_holding` を使う。保持期限を過ぎ、2 段目の完成から 24 時間以上たち再読できた値の SQLite だけを退避し、退避から 30 日後に掃除する。出来事の SQLite は日別 Parquet 作成後も正本。帳票 DB、完成版、警報履歴、カーソルを値の再構築・退避に巻き込まない。

### 複数区間を一日分として公開する手順

1. Host は正本の計画版・対応表の版と適用範囲、各予定周期の観測か明示欠測を確認する。未公開世代の中に日別の空の専用ディレクトリ `root` を作り、書き手が専有する。
2. `day_part_dir(root, index)` が返す未作成の子ディレクトリに、既存の `stage_day` で区間ごとに対象日の 001 を転記する。添字は時系列順で 0 始まり。直下には `part-00000000` など予定した子だけを置き、公開記録や一時ファイルを混ぜない。
3. [統合方針 §6](scada-host-integration.md) の照合後、所有権と正本の最新性を再確認し、世代名・日全体の `DaySeal`・再開位置を一括で公開する。再開時も全区間を照合してから利用する。一部だけを切り替えず、失敗時は旧公開と再開位置を保つ。排他と公開切替は Host が担う。

### 正本の収集を優先するための保留限度（追加）

[SCADA 正本の保持処理](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-host/src/recording_runtime/retention.rs) が、プレビューと実行直前に通常の削除候補と未取り込み範囲を照合する。正本側に派生の最終公開位置を保存し、派生側の停止中も応答を待たずに判断する。重なる分だけを一時保留し、取り込み完了分は保留を解く。

保留中は正本側で定期的に監視し、**通常の保持期限からの経過時間が上限以上、保留分の合計容量が上限以上、正本の保存先の空き容量が下限以下**のいずれかに最初に達した時点で追加の保留を解除する。再起動で保留期間を延ばさず、同じ対象を再保留しない。各閾値は本番導入前に決める。

**空き容量の下限**は、監視・通知の最大遅延と、夜間を含む通知受領から管理者が保守を開始するまでの最長時間を足し、その間に必要な最大書込量に保守用の一時領域と安全余裕を加えて決める。書込量には正本の DB と WAL、同じボリュームの他用途、派生処理を抑制するまでの書き込みと抑制後も残る分を含める。

派生側の稼働にかかわらず正本側で空きを監視する。下限より高い予告値に達したら、派生の再構築や新規出力を抑え、空き・減少速度・対応期限を当番に通知する。解消まで再通知し、下限到達、通知失敗、対応期限超過のいずれかで責任者にも直ちに連絡する。期限を再通知で延ばさない。超過時は派生の書き込みを止め、正本の記録を優先して増設や他用途の退避で実際の空きを確保する。最大書込量や対応時間に上限を置けない場合、必要な空きや夜間の連絡・保守体制を確保できない場合は導入しない。

解除しても自動削除は行わない。[正本の保持手順 §2](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/docs/design/runtime/historian-retention-compaction.md) に従い、管理者が画面で削除期限を確認してから記録を停止し、段階削除後に再開する。通常の保持条件・時計の確認・対象の再照合を維持し、保持期限に達していない記録は削除しない。SQLite は空いたページを再利用するため、削除後もファイルの縮小やディスク空き容量の回復を前提にしない。

正本側に対象のストア・系列・期間、最終公開位置、解除理由と実際の削除範囲を残す。再開時は公開済み世代と照合し、未取得のまま失われ、退避からも戻せない範囲を「再構築不能」と表示する。証拠が不足して消失範囲を特定できない場合も、安全を確認できない期間の公開と帳票の固定を止める。記録なしとみなして空の世代で上書きせず、旧世代と既存の完成版を保持する。

## 4. 警報の引き取り（H3）

[AlarmClient](../crates/banto-historian/src/alarm_http.rs)（`alarm-http` feature）と [履歴の確定](../crates/banto-historian/src/events/alarm.rs) を共用する。[設定管理](../apps/chronogazer/core/src/alarm_feed.rs) と [巡回](../apps/chronogazer/core/src/alarm_poll.rs) は現在 ChronoGazer 側にあるため、Host 側に相当処理が要る。

1. 管理者が設備 ID、接続先、信頼する証明書、警報サーバーの `alarm.read` 専用キーを設定する。HTTPS を使い、平文例外はループバック IP に限る。キーは実行主体の保護領域に保存し、Project・ログ・画面に返さない。設備 ID・接続先・証明書の変更時は再入力する。同じ設備の復元時は設備 ID を保持し、別設備には別 ID を割り当てる。
2. 設備ごとに一つの巡回が `register_producer` → `alarm_cursor` → `fetch` → `Page::commit` を行う。`GET /api/v1/alarms/events` に初回は `after` なし、次回は確定済みの履歴 ID と通番を渡す。100 件ずつ古い順で、続きがあれば即時、通常は 5 秒間隔。通信失敗は最長 60 秒まで間隔を延ばす。認証拒否、応答不正、保存失敗を区別し、最終成功時刻とともに表示する。失敗時は位置を進めない。
3. 通信中は DB を握らず、確定時に要求時の履歴と版を再確認する。出来事・欠け・次の位置を同じ取引で保存する。設備 ID と発生元のイベント ID が同一で内容も同じなら重複保存しない。内容の衝突などで拒否した行は欠けに残す。保持切れは欠けた通番の両端を示す。履歴変更・位置の巻き戻りは旧履歴を閉じ、新しい履歴を開く。推定した日付範囲は実際の発生時刻と区別して表示する。

## 5. 帳票

[組み込みの前提](../crates/banto-reports/README.md) に従い、帳票 DB は外部キーを有効にして `banto_tags::migrate` を先に適用する。タグ削除は同じ取引で `reports::referrers_on` を確認し、参照中なら拒否する。`ReportService` で定義を保存し、締めの終了通知を `sweep::run` に渡す。これと `finals::xlsx::run` を DB ごとに一つずつ起動する。

- [計算](../crates/banto-reports/src/reports/compute.rs) と [ChronoGazer の読み出し](../apps/chronogazer/core/src/collect/report_reads.rs) に合わせ、`TsQuery::with_place(...).with_archive(...)` と所属履歴を使い、長い照会に同時実行数・期限を設ける。Host の `SystemZone` で日界を個別に UTC へ変換し、開始を含み終了を含まない。日報は 23・25 時間の日を許し、月報・年報は日・月の境界から直接計算する。UTC 正時にそろわない境界は既存の制限どおり拒否する。
- 取り込み待ちと実際の欠測を分ける。未照合の期間では固定を保留するため、[帳票巡回](../crates/banto-reports/src/reports/sweep.rs) に対象期間の準備判定を追加し、手動固定にも適用する。記録なしは空欄、一部欠けは印付き、未来は未到来とし、前値やゼロで補わない。欠測を含む自動固定は行わない。
- Host がログインと対象 Project の権限を毎回確認する。提案では閲覧者は照会・完成版取得、編集者以上は定義変更と手動固定、管理者は保存先・印刷設定を担当する。[手動固定](../crates/banto-reports/src/reports/finals.rs) には操作者、理由、定義版・完成版、確認 ID と欠測時の明示承認を渡す。元の変更は印を付け、作り直しは新しい版として監査する。
- [Excel 出力](../crates/banto-reports/src/reports/finals/xlsx.rs) は固定した内容から未出力分を処理し、同名ファイルを上書きしない。[印刷](../crates/banto-reports/src/reports/print.rs) は別途有効にした帳票の初版だけを 1 部予約する。Host は待ちを保持し、ログイン中の専用補助アプリとの受け渡しを追加する。管理者権限で `print::claim` から 1 件引き取り、そのトークンで `print::finish` に結果を渡す。引き取り後の結果不明は自動再送せず、管理者が確認する。
