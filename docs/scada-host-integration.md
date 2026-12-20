# SCADA Host へのロガー・ヒストリアン・帳票の組み込み

2026-12-20 [#1209](https://github.com/tyaro/banto-industrial/issues/1209)。共通ロガーに日中の構成変更を含む複数区間の照合 API を実装（§6）。複数区間の Host への組み込みは temp-scada 側の別作業で、結合は未確認。§2 の調査基準は [temp-scada `beedd85a`](https://github.com/tyaro/temp-scada/tree/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6)。

Host の初回組み込みは [temp-scada #632](https://github.com/tyaro/temp-scada/pull/632)、日締め・公開は [#633](https://github.com/tyaro/temp-scada/pull/633)、単一区間の照合 API（§5）への接続は [#634](https://github.com/tyaro/temp-scada/pull/634) でマージ済み。

## 1. 決定済みの構成と今回の提案

**決定済み**。[製品の構成 §6](product-structure.md) に従い、SCADA Host にロガー、ヒストリアン、`banto-reports` を部品として組み込む。ロガーは tstore の書き手、ヒストリアンは締め・保持・読み出し・出来事と警報の引き取り、帳票は定義・集計・完成版・Excel・印刷待ちを担当する。ChronoGazer の起動や独立したヒストリアンサービスは不要。

**提案**。SCADA の記録計画・購読・周期採取と SQLite 履歴を維持する。帳票用 tstore は同じ Host 内で確定済みの記録から作り直せる派生データとする。Host が対象系列と期間を明示して有効にするまで既定で無効。帳票のための Hub 再購読、PLC への別接続、既存記録の二重書きは行わない。

```text
Hub → SCADA の記録用 SDK → Recorder → scada-historian の SQLite（正本）
                                     ├→ HistoryHost → 既存の履歴画面
                                     └→ 確定分の読み出し → 共通ロガー → 帳票用 tstore
                                                                         ↓
                                                      banto-historian → tsquery → banto-reports
```

下段は追加する経路。記録の確定を帳票側の処理待ちにせず、派生側の停止中も既存の記録・履歴照会を続ける。警報の長期履歴は警報サーバーからヒストリアンが別途引き取る。

SQLite を直接読めば派生分の容量は不要だが、帳票集計を全面的に変更し、締めや元データの変更判定も SCADA 向けに実装する必要がある。別購読なら既存の収集ループを使えるが、通信負荷が増え、採取時刻や欠測が SCADA の画面とずれる。派生案は保管領域と再生成の処理時間を要するが、SCADA と同じ観測を基に共通の集計・帳票を使える。

## 2. 現行の履歴で保存される意味

[RecordingRuntime](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-host/src/recording_runtime.rs) は記録 DB を開き、書き手を RecordingSupervisor に、履歴の読み手を HistoryHost に渡す。[ライブ表示](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-host/src/live_trend.rs) は確定後の通知を使うが、キュー超過で古い通知を落とす。取り込みの起点は正本のコミットとする。

- **系列と世代**。[保存形式 8](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-historian/src/store/schema.sql) は Hub 個体とタグの incarnation で系列を識別し、区間ごとの記述を segment に保存する。観測元の世代（Hub 個体・run・カタログ版・SDK 世代）、時計の `clock_epoch`、[記録管理の所有者世代](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-host/src/recording_epoch.rs) は別々の情報。同名タグの再作成や再接続で過去の属性を置き換えない。
- **品質と SIM**。値を持てるのは Good で由来が real・computed・internal・db の有限数値または真偽値。Bad・Stale・品質不明、SIM・派生 SIM の除外、未解決などは理由付きの無値として区別する。[SDK 側](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/docs/design/runtime/historian-sdk-source.md) で固定した由来との不一致を検出するとグループの記録自体が止まる場合もある。
- **時刻と欠測**。[Recorder](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-historian/src/recorder.rs) は単調時計で周期を管理し、採取完了時の UTC ミリ秒を `sample_time_ms` と `ingested_at_ms` に記録する。値の `source_time_ms` は別に残す。飛ばした周期の明示的な欠測区間 `[from,to)`、個々の無値、[範囲を確定できない unknownCoverage](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/docs/design/runtime/historian-coverage-projection.md) は別扱い。値があるだけで期間全体の連続性は証明できない。
- **確定と重複**。[SQLite の書き手](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-historian/src/store/mod.rs) は WAL・同期 FULL を使い、固定メンバーの 1 回分を原子的に確定する。同一 session・sequence の[再送](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/docs/design/runtime/historian-atomic-store.md) は論理内容が一致するときだけ同じ受領結果を返す。[履歴照会](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/crates/scada-historian/src/store/query/mod.rs) は系列ごとに採取時刻・session・sequence 順で、同じミリ秒の別観測を保持できる。

一方、[banto-collect の ExternalSource](../crates/banto-collect/src/external.rs) は最新値を自分の周期で再採取する。外部の Good は由来を問わず記録し、Stale や Bad は NULL になる。[tstore](../crates/banto-tstore/src/schema.rs) はグループごとに時刻を主キーとし、各列は REAL または NULL。[TsWriter](../crates/banto-tstore/src/writer.rs) は同時刻で後の行を優先し、現在のローカル日付でファイルを切り替える。append はバッファ受理で、書き込み失敗が続くと行を失い得る。このままでは過去の確定分の再生、観測の識別、欠測理由の復元を保証できない。

## 3. 確定分の取り込みと再生成（提案）

以下は両リポジトリで必要な拡張。正本の書き手と既存の収集 API は維持する。

1. **一貫した読み出し**。SCADA 側に、同じ読み取りスナップショットから対象範囲の観測・計画・世代・欠測証拠とコミット上限を取り出す口を設ける。公開の [履歴検索](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/docs/design/runtime/historian-query-snapshot.md) では観測元の内部世代を返さず、複数要求で同じ断面を再利用できない。保持処理と調整し、読み出し中に断面を維持できなければやり直す。
2. **共通ロガーの取り込み口**。周期採取を経由せず、確定済みの行を指定した日付・構成の作業領域へ書けるようにする。帳票の時刻は採取時刻。系列・segment と帳票のタグ・型の対応を版管理し、真偽値は型を残して 0/1 にする。無値は NULL とし、品質・由来・理由・各時刻・世代・欠測区間と元の観測 ID を同じ世代の付随記録に残す。集計で無値をゼロや前値で補わない。必要な区別を読み出し・集計まで保てない系列や期間は有効にしない。
3. **日ごとの締め判定**。初版では SCADA の記録側に、日ごとに対象系列・計画版・時刻範囲（開始を含み終了を除く）・確定位置・欠測証拠を固定し、締められるかを返す機能を新設する。`last_commit` だけでは判定しない。予定した採取がすべて記録済みか明示的な欠測なら、欠けを残して締められる。処理中の採取がある日や対象範囲を確定できない日は未確定とし、Host は公開を待つ。
4. **再開と公開**。配置とストアの ID、元の確定範囲、対応表の版を記録する。同一系列・session・sequence の同内容は一度だけ反映する。内容違い、または別観測が同一系列・同一採取時刻で衝突した場合は対象範囲の公開を止める。時刻をずらしたり後勝ちにしたりしない。書き込み完了・転記漏れゼロ・件数と内容の照合後にファイル群と進捗を一つの世代として公開する。中断時は未公開分を破棄し、最後の公開済み地点から再開する。
5. **旧履歴・遅着・復元**。既存履歴は移動せず、必要な証拠が残る指定期間だけ初回に取り込む。日をまたぐ遅着・時計の巻き戻りや、固定時と公開時の計画版・対応表の版違いがあれば、関係する日ごとに締め判定をやり直す。影響する日と締め済みの集計を別世代に再生成し、照合後に公開を再判定する。復元や正本の入れ替えで連続性を証明できなければ進捗を流用しない。完成帳票は維持して元データの変更を表示する。[保持による本文削除](https://github.com/tyaro/temp-scada/blob/beedd85a43966a2293f7dcda84f4f2f23ab5e4e6/docs/design/runtime/historian-retention-compaction.md) 後や旧形式で証拠が足りない範囲は再生成不可と明示する。必要な再生成期間を正本の保持期間内に収める。

## 4. 確定済みの履歴を転記する手順

1. Host は正本の読み取り範囲を固定し、配置・ストア、計画版、対応表の版、所有者世代、確定上限を記録する。時刻は UTC ミリ秒で渡し、日付の判定には対象日のオフセットを指定する。転記を実行する PC の現在時刻やタイムゾーンには合わせない。
2. [共通ロガー](../crates/banto-collect/src/committed.rs) の `stage_day` に未作成の作業ディレクトリ、対象日、`StoreConfig`、`Day` を渡す。作業ディレクトリの親は Host が専有し、通常の収集先や帳票の検索範囲から外す。日をまたぐ範囲は日ごとに分ける。
3. [日別の書き込み処理](../crates/banto-tstore/src/staged.rs) は新規ファイルに通常の時系列表と付随記録を同じトランザクションで作る。ファイルを閉じた後、`TsReader` で全行の採取時刻と値を照合し、付随記録も読み戻す。通常の `TsWriter` の周期処理や同時刻の上書きは使わない。
4. Host は固定した同じ断面から、転記する予定だった全件を `Day` として独立に組み立てる。`verify_day(dir, date, config, &expected)` で、未公開ファイルの構成・実績行・付随記録を照合する。日別の作業領域に通常検索が認識するデータファイルが指定日の 001 だけであることも確認する。同日の 002 や別日のファイルが混ざっていれば照合を拒否する。Host は照合開始から公開まで作業領域を専有し、照合済みのファイルだけを公開する。失敗・中断時に残った作業ディレクトリは再利用せず、新しい場所に再生成する。

`read_day` は付随記録を見るための API で、正本に対する照合は行わない。例えば共通欠測が転記入力から丸ごと抜けても、値の列は変わらないことがある。期待値を転記先の `read_day` から作ったり、同じ抽出漏れを含む転記入力を流用したりすると検出できない。正本の対象一覧と観測・欠測の識別子、件数を別途確認する。

転記と照合で各配列の入力順を固定する。例えば観測は確定位置と系列 ID、共通欠測は確定位置と対象系列 ID、対象一覧はセッション ID と系列 ID の順で取り出す。同内容の観測再送は初出だけを残す。順序以外にも、所有者世代・確定上限・時刻範囲・由来などの相違は照合失敗とする。部分日の一致から一日分の締めや公開を判断しない。

数値は `f64`、真偽値は `bit` の列に対応させ、記録周期と単位を一致させる。同じ系列・セッション・連番で全項目が同じ再送は取り除く。内容の違う再送、別観測との採取時刻の衝突、明示した欠測区間と観測の重複は拒否する。欠測は対象系列ごとに展開し、元のセッション ID・欠測 ID・確定位置・検出時刻を保持する。欠測範囲を確定できない系列は `unknown_coverage` で区別する。

Host は正本のセッションのメンバーと転記対象の対応表を照合し、対象となるセッション ID・系列 ID・区間 ID の組を `Day.session_members` に列挙する。対象期間に観測がなくても、転記対象の系列は一覧に含める。意図して対象外とした系列はそのセッションの一覧から外し、その系列の観測や欠測も渡さない。観測や欠測の行だけから対象を推定しない。

各セッションの共通欠測は、欠測 ID ごとに対象メンバー全員に 1 行ずつ渡す。対象の一部にしか行がない場合、一覧外の系列が含まれる場合、区間が異なる場合は保存前に拒否する。欠測自体が丸ごと渡されなかった場合の検出には、Host 側で正本との照合が必要。付随記録は対象一覧を含む形式 2 とし、一覧のない旧試作データは正本から作り直す。

除外理由を省略できるのは、品質が `Good` で由来が `Real`・`Computed`・`Internal`・`Db` のいずれかであり、型の合う有効値がある場合だけ。品質不良や模擬値などは対応する理由を添える。理由がない場合は作業ディレクトリを作る前に拒否し、理由を推測して補わない。

この処理の成功は転記と再読の確認までを示す。正本での確定判定、欠測を含む日ごとの締め、公開世代と再開位置の切り替えは Host 側で別途行う。初版は対象範囲の観測と付随記録をメモリー上に展開するため、本番向けには系列数・周期に応じた使用量の確認が必要。

## 5. 締めた日の公開と再開時の照合

1. Host は予定した各周期に観測か明示的な欠測があることを正本で確認する。締める日は §4 の `verify_day` に代えて `banto_collect::committed::verify_sealed_day(dir, date, config, &expected)` を呼ぶ。独立に取得した期待値との一致に加え、現地日の全体を対象とし、`unknown_coverage` が空で、対応表の各系列・区間と各セッションの対象メンバーに観測か明示的な欠測があることを要求する。
2. 成功時に返る `DaySeal` は、正規化した付随記録の SHA-256 で照合時の内容を識別する。Host は公開直前に正本の最新性と所有権を再確認し、世代名と serde で保存した `DaySeal` を一つの公開記録として原子的に置き換える。確定上限は `seal.commit_limit()` で取得できる。
3. 再開時は公開記録から世代名と `DaySeal` を復元し、指定の世代で `reopen_sealed_day(dir, date, config, &seal)` を呼ぶ。成功すると `Day` が返る。別の世代で実績行と付随記録のつじつまが合っていても、公開時と内容が違えば拒否する。照合に失敗したらその世代を使わず、再開位置も進めない。

### 当日の収集予定が 0 件のセッションを含む場合

[temp-scada #634](https://github.com/tyaro/temp-scada/pull/634) のレビューで、日をまたぐ短い区間に当日の収集予定がない場合も、上記の API が観測か欠測を要求することが分かった。この場合は公開前に `verify_sealed_day_with_windows(dir, date, config, &expected, &windows)`、再開時に `reopen_sealed_day_with_windows(dir, date, config, &seal, &windows)` を使う。`Day` と `DaySeal` の形式は共通だが、区間も SHA-256 の計算に含めるため、従来の API と混用できない。

Host は両時点で正本から独立に取得した全セッションの `SessionWindow { session_id: String, start_ms: i64, end_ms: i64 }` を時系列順に渡す。開始には前日以前でも実際の開始時刻を使う。終了は翌日 0 時で切ってもよいが、公開前と再開時で表現を揃える。現地日で切った半開区間 `[開始, 終了)` が重複も隙間もなく一日を覆う必要がある。

全対象を対応表とメンバーに残し、実開始時刻と対応する `period_ms` から当日の予定が 0 件と確認できる場合だけ、観測と欠測の両方がなくても許容する。例えば前日 23:59:59.500 開始、1 秒周期なら当日最初の予定は 00:00:00.500。00:00:00.200 または .500 終了なら 0 件、.600 終了なら観測か明示的な欠測が必要になる。予定した全周期の照合は引き続き Host が行う。

## 6. 日中に計画・対応表・周期・系列構成が変わる場合

Host は同じ確定断面から、構成ごとに `banto_collect::committed::DayPart<'a>` を時系列順に組み立てる。各区間に `config: &'a StoreConfig`、転記入力とは独立に取得した `expected: &'a Day`、全セッションの `windows: &'a [SessionWindow]` を渡す。配置・ストア・所有者世代・確定上限・UTC オフセットは全区間で共通とする。

各区間は半開区間で、現地日全体を隙間も重複もなく覆う。日中は実際のセッション境界でだけ分け、同じセッションを複数区間に割り当てない。前日からの継続と翌日への継続は日界でのみ許す。予定 0 件の扱いは §5 と同じで、対象を残し、未確定範囲は認めない。

観測・欠測の `commit_version` が異なる区間に重複した場合は拒否する。系列の追加・削除があっても、`series_id` と `(hub_instance_id, incarnation_id)` の一対一の対応は日内で維持する。

- 公開前は `verify_sealed_parts(root, date, &parts).await` で全区間を照合する。日全体の `DaySeal` には、各区間の正規化した付随記録とセッション範囲、グループ順・列順を含む `StoreConfig` 全項目を区間順に反映した SHA-256 を保存する。
- 再開時は正本から期待値を再構成し、`reopen_sealed_parts(root, date, &parts, &seal).await` に渡す。成功時は `Ok(())` が返る。§5 の単一区間 API は従来どおり使用できる。公開時と再開時で API を混用しない。

続きは [Host 内の配線](scada-host-wiring.md) と [段階別の受入と切り戻し](scada-host-acceptance.md)。
